//! Shows players on the map of those who have the mod JourneyMap, as its server side does. Those with
//! Xaero's Minimap see the same players.
//!
//! `journeymap:perm_req` turns on the radar for the whole world, which the mod turns off again in
//! every new world. `journeymap:player_loc` then lists where players are, and
//! `journeymap:remove_player` tells who left.

use crate::{
    journeymap::{self, options::Options, wire::{number, text}},
    player_id,
    state::with,
    xaero,
};
use pumpkin_plugin_api::{
    Player, Server,
    common::{BlockPos, GameMode},
    wit::pumpkin::plugin::status_effect::StatusEffectType,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

/// Ticks after entering a world at which to send all again, as the mod may still be loading.
const START: [u32; 3] = [0, 80, 280];
/// Ticks between sending everyone again, in case the mod could not place someone.
const REPEAT: u32 = 200;
/// The sky light under the open sky.
const SKY: u8 = 15;

static VIEWS: Mutex<BTreeMap<String, View>> = Mutex::new(BTreeMap::new());

/// Who may see whom.
#[derive(Default)]
pub struct Rules {
    pub options: Options,
    pub ops: BTreeSet<String>,
    pub hide_underground: BTreeSet<String>,
}

struct Spot {
    world: String,
    dimension: String,
    /// Hidden from all but operators who may see hidden players.
    hidden: bool,
    underground: bool,
    place: Vec<u8>,
    /// The same for Xaero's Minimap.
    xaero: Vec<u8>,
}

/// Ticks since entering a world, once told.
#[derive(Default)]
struct Age(String, Option<u32>);

impl Age {
    /// Whether to start over, and whether to send all again.
    fn pass(&mut self, world: &str, ticks: u32) -> (bool, bool) {
        if self.0 != world {
            *self = Self(world.into(), None);
        }
        let old = self.1;
        let age = old.map_or(0, |age| age.wrapping_add(ticks));
        self.1 = Some(age);
        let start = START.iter().any(|at| old.is_none_or(|old| old < *at) && age >= *at);
        (start, start || old.is_some_and(|old| old / REPEAT != age / REPEAT))
    }
}

/// What the mod of a player was told.
#[derive(Default)]
struct View {
    age: Age,
    sent: BTreeMap<String, Vec<u8>>,
    /// For Xaero's Minimap.
    xaero: Age,
}

type Message = (&'static str, Vec<u8>);

pub fn uuid_bytes(id: &str) -> Vec<u8> {
    let hex: String = id.chars().filter(|c| *c != '-').collect();
    u128::from_str_radix(&hex, 16).unwrap_or_default().to_be_bytes().into()
}

fn radar() -> Message {
    let mut out = vec![42, 0]; // no administrator
    text(&mut out, "{}"); // the defaults of the mod, which allow the radar
    out.extend([0, 0]); // no server side for waypoints
    ("journeymap:perm_req", out)
}

fn invisible(id: &str) -> Vec<u8> {
    [vec![0], uuid_bytes(id)].concat()
}

/// A turn in 256 parts.
fn angle(degrees: f32) -> u8 {
    (degrees * 256.0 / 360.0) as i32 as u8
}

fn place(id: &str, entity: u32, (x, y, z): (f64, f64, f64), yaw: f32, pitch: f32) -> Vec<u8> {
    let mut out = vec![1];
    out.extend(uuid_bytes(id));
    number(&mut out, entity);
    for value in [x, y, z] {
        out.extend(value.to_be_bytes());
    }
    out.extend([angle(yaw), angle(pitch)]);
    out
}

impl View {
    /// `spots` has who may be seen. `greet` is for games that Atlas has no server side for.
    fn update(
        &mut self,
        world: &str,
        ticks: u32,
        greet: bool,
        spots: &BTreeMap<&str, &Spot>,
        online: impl Fn(&str) -> bool,
    ) -> Vec<Message> {
        let (start, all) = self.age.pass(world, ticks);
        let mut messages = Vec::new();
        if start && greet {
            messages.push(radar());
        }

        let mut entries = Vec::new();
        self.sent.retain(|id, _| {
            if !online(id) {
                messages.push(("journeymap:remove_player", uuid_bytes(id)));
                return false;
            }
            let shown = spots.contains_key(id.as_str());
            // The mod keeps the world it first saw someone in, until they are invisible once.
            if all || !shown {
                entries.push(invisible(id));
            }
            shown
        });
        for (&id, spot) in spots {
            if all || self.sent.get(id) != Some(&spot.place) {
                entries.push(spot.place.clone());
                self.sent.insert(id.into(), spot.place.clone());
            }
        }
        if !entries.is_empty() {
            let mut out = Vec::new();
            number(&mut out, entries.len() as u32);
            out.extend(entries.concat());
            messages.push(("journeymap:player_loc", out));
        }
        messages
    }
}

impl Rules {
    fn spot(&self, player: &Player, id: &str) -> Spot {
        let world = player.get_world();
        let dimension = world.get_dimension();
        let entity = player.as_entity();
        let refuses = with(|s| Ok(s.players.get(id).and_then(|p| p.location_shown) == Some(false)));
        let hides = self.hide_underground.contains(id);
        let asked = hides || !self.options.allows("seeUndergroundPlayers", false);
        let underground = asked && dimension != "minecraft:the_nether" && {
            let (x, y, z) = entity.get_eye_position();
            let (x, y, z) = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
            world.get_sky_light(BlockPos { x, y, z }) < SKY
        };
        Spot {
            world: format!("{} {dimension}", world.get_name()),
            hidden: refuses.unwrap_or(true)
                || hides && underground
                || player.is_sneaking()
                || entity.is_invisible()
                || player.has_effect(StatusEffectType::Invisibility)
                || self.options.flag("hideSpectators")
                    && player.get_gamemode() == GameMode::Spectator
                || self.options.flag("hideOps") && self.ops.contains(id),
            underground,
            xaero: xaero::place(&uuid_bytes(id), player.get_position(), &dimension),
            dimension,
            place: place(
                id,
                entity.get_id(),
                player.get_position(),
                player.get_yaw(),
                player.get_pitch(),
            ),
        }
    }
    /// Who one player may see, as `ServerEventHandler.sendPlayerTrackingData` of the mod.
    fn seen<'a>(&self, id: &str, spots: &'a BTreeMap<String, Spot>) -> BTreeMap<&'a str, &'a Spot> {
        let (own, op) = (&spots[id], self.ops.contains(id));
        if !self.options.radar(&own.dimension, op) {
            return BTreeMap::new();
        }
        let all = op && self.options.flag("opsSeeHiddenPlayers");
        let underground = self.options.allows("seeUndergroundPlayers", op);
        let seen = |(other, spot): &(&String, &Spot)| {
            *other != id
                && spot.world == own.world
                && (underground || !spot.underground)
                && (all || !spot.hidden)
        };
        spots.iter().filter(seen).map(|(id, spot)| (id.as_str(), spot)).collect()
    }
}

pub fn forget(id: &str) {
    VIEWS.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
}

/// Tells everyone's mod who moved, as often as set. Called each tick.
pub async fn tick(server: &Server) {
    static WAITED: AtomicU64 = AtomicU64::new(0);
    let ticks = WAITED.fetch_add(1, Ordering::Relaxed) + 1;
    if !journeymap::anyone() && !xaero::anyone() {
        return;
    }
    let rules = journeymap::rules();
    if ticks < rules.options.whole("worldPlayerRadarUpdateTime") {
        return;
    }
    WAITED.store(0, Ordering::Relaxed);
    let ticks = u32::try_from(ticks).unwrap_or(REPEAT);
    let players: BTreeMap<_, _> =
        server.get_all_players().into_iter().map(|p| (player_id(&p), p)).collect();
    let spots: BTreeMap<_, _> =
        players.iter().map(|(id, player)| (id.clone(), rules.spot(player, id))).collect();
    for (id, player) in &players {
        let greet = !journeymap::connected(id);
        let journeymap = !greet || journeymap::external::has_mod(id);
        let xaero = xaero::has_mod(id);
        if !journeymap && !xaero {
            continue;
        }
        let Some(java) = player.as_java() else {
            continue;
        };
        let (seen, world) = (rules.seen(id, &spots), &spots[id].world);
        let messages = {
            let mut views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
            let view = views.entry(id.clone()).or_default();
            let mut messages = Vec::new();
            if journeymap {
                messages = view.update(world, ticks, greet, &seen, |id| spots.contains_key(id));
            }
            if xaero {
                let (start, _) = view.xaero.pass(world, ticks);
                let seen = seen.iter().map(|(id, spot)| ((*id).into(), spot.xaero.clone()));
                let new = xaero::update(id, start, seen.collect());
                messages.extend(new.into_iter().map(|message| (xaero::CHANNEL, message)));
            }
            messages
        };
        for (channel, message) in messages {
            java.send_custom_payload(channel.into(), message).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "550e8400-e29b-41d4-a716-446655440000";
    const B: &str = "550e8400-e29b-41d4-a716-446655440010";

    fn at(id: &str, world: &str, x: f64, hidden: bool) -> (String, Spot) {
        let place = place(id, 300, (x, 64.0, -2.5), -90.0, 45.0);
        let dimension = "minecraft:overworld".into();
        (id.into(), Spot { world: world.into(), dimension, hidden, underground: false, place, xaero: vec![] })
    }
    fn channels(messages: &[Message]) -> Vec<&str> {
        messages.iter().map(|(channel, _)| channel.split_once(':').unwrap().1).collect()
    }

    #[test]
    fn layout() {
        let bytes = place(A, 300, (1.0, 64.0, -2.5), -90.0, 45.0);
        assert_eq!(bytes.len(), 1 + 16 + 2 + 24 + 2);
        assert_eq!(bytes[..3], [1, 0x55, 0x0E]);
        assert_eq!(bytes[17..19], [0xAC, 0x02]);
        assert_eq!(bytes[19..27], 1.0f64.to_be_bytes());
        assert_eq!(bytes[43..], [192, 32]);
        assert_eq!(radar().1, [42, 0, 2, b'{', b'}', 0, 0]);
    }

    #[test]
    fn only_moves_are_sent() {
        let mut view = View::default();
        let rules = Rules::default();
        let mut go = |spots: Vec<(String, Spot)>, world: &str| {
            let spots: BTreeMap<_, _> = spots.into_iter().collect();
            let seen = rules.seen(A, &spots);
            let messages = view.update(world, 5, true, &seen, |id| spots.contains_key(id));
            let last = messages.last().map_or(0, |(_, bytes)| bytes[0]);
            (channels(&messages).join(" "), last)
        };
        let a = || at(A, "w", 0.0, false);
        assert_eq!(go(vec![a(), at(B, "w", 1.0, false)], "w"), ("perm_req player_loc".into(), 1));
        assert_eq!(go(vec![a(), at(B, "w", 1.0, false)], "w"), (String::new(), 0));
        assert_eq!(go(vec![a(), at(B, "w", 2.0, false)], "w"), ("player_loc".into(), 1));
        assert_eq!(go(vec![a(), at(B, "w", 3.0, true)], "w"), ("player_loc".into(), 1));
        assert_eq!(go(vec![a(), at(B, "w", 4.0, true)], "w"), (String::new(), 0));
        assert_eq!(go(vec![a(), at(B, "w", 5.0, false)], "w"), ("player_loc".into(), 1));
        // Followed into another world: invisible once, then there again.
        assert_eq!(go(vec![at(A, "v", 0.0, false), at(B, "v", 5.0, false)], "v"), ("perm_req player_loc".into(), 2));
        assert_eq!(go(vec![at(A, "v", 0.0, false), at(B, "w", 5.0, false)], "v"), ("player_loc".into(), 1));
        assert_eq!(go(vec![at(A, "v", 0.0, false), at(B, "v", 5.0, false)], "v"), ("player_loc".into(), 1));
        assert_eq!(go(vec![at(A, "v", 0.0, false)], "v").0, "remove_player");
        assert_eq!(go(vec![at(A, "v", 0.0, false)], "v"), (String::new(), 0));
    }

    #[test]
    fn sends_all_again() {
        let spots: BTreeMap<_, _> =
            [at(A, "w", 0.0, false), at(B, "w", 1.0, false)].into_iter().collect();
        for ticks in [1, 5, 20] {
            let (mut view, rules) = (View::default(), Rules::default());
            let mut sent = vec![];
            for round in 0..=(400 / ticks) {
                let seen = rules.seen(A, &spots);
                if !view.update("w", ticks, false, &seen, |_| true).is_empty() {
                    sent.push(round * ticks);
                }
            }
            assert_eq!(sent, [0, 80, 200, 280, 400], "every {ticks}");
        }
    }

    #[test]
    fn who_is_seen() {
        let mut spots: BTreeMap<_, _> =
            [at(A, "w", 0.0, false), at(B, "w", 1.0, true)].into_iter().collect();
        let mut rules = Rules::default();
        let mut sees = |json: &str, op: bool, underground: bool, hidden: bool| {
            rules.options.save(journeymap::options::Target::Global, json).unwrap();
            rules.ops = if op { [A.to_owned()].into() } else { BTreeSet::new() };
            let spot = spots.get_mut(B).unwrap();
            (spot.underground, spot.hidden) = (underground, hidden);
            !rules.seen(A, &spots).is_empty()
        };
        assert!(sees("{}", false, true, false) && !sees("{}", true, false, true));
        let json = r#"{"opsSeeHiddenPlayers":"true","seeUndergroundPlayers":"OPS"}"#;
        assert!(sees(json, true, true, true) && !sees(json, false, false, true));
        assert!(!sees(json, false, true, false) && sees(json, false, false, false));
        let json = r#"{"worldPlayerRadar":"OPS"}"#;
        assert!(sees(json, true, false, false) && !sees(json, false, false, false));
    }
}
