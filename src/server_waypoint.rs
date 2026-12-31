//! Shows placed projects in Xaero's Minimap to those who also have the mod Server Waypoint, 4.1.
//!
//! Xaero's Minimap takes no waypoints from servers itself. The mod Server Waypoint asks for lists of
//! them, saying which it has, and copies them into the minimap. Only lists that changed are sent.
//!
//! With Xaero's World Map, the minimap shows the waypoints of the map that is open, and that takes a
//! while to load. Copied too early, they end up in one that is never shown. The mod only finds the
//! right one for the world the player is in, so it is told to copy them again in every new world.
//! Players without the mod are sent nothing.

use crate::{
    commands,
    journeymap::{external::{self, Waypoint}, fresh_id, wire::Reader},
    player_id,
    players::uuid_bytes,
    state::with,
};
use pumpkin_plugin_api::{Player, Server};
use std::{collections::BTreeMap, sync::Mutex};

const HELLO: &str = "server_waypoint:client_handshake";
const ANSWER: &str = "server_waypoint:server_handshake";
const PART: &str = "server_waypoint:message_chunk";
const VERSION: i32 = 3;
/// Games keep a copy of the lists by this number.
const SERVER: i32 = 0x4174_6C61;
const PART_SIZE: usize = 24 * 1024;
const LIST: &str = "Atlas Projects";
/// Checks after entering a world until the maps have loaded, about 8 seconds.
const LOADED: u32 = 4;
/// Instead of a revision: the list is gone.
const GONE: i32 = -2;

// Kinds of messages.
const DATA: i32 = 0;
const UPDATE_REQUEST: i32 = 1;
const EDIT_REQUEST: i32 = 2;
const EDIT_RESULT: i32 = 3;
const COLLECTION: i32 = 8;

const SHARED: u8 = 0;
const PRIVATE: u8 = 1;
const PERMISSION_DENIED: u8 = 9;

/// The revisions of the lists in each dimension.
type Known = BTreeMap<String, BTreeMap<String, i32>>;

/// The game of who asked for the lists.
#[derive(Default)]
struct Viewer {
    known: Known,
    world: String,
    checks: u32,
    copied: bool,
}

static VIEWERS: Mutex<BTreeMap<String, Viewer>> = Mutex::new(BTreeMap::new());

fn viewers<T>(f: impl FnOnce(&mut BTreeMap<String, Viewer>) -> T) -> T {
    f(&mut VIEWERS.lock().unwrap_or_else(|e| e.into_inner()))
}

fn int(out: &mut Vec<u8>, value: i32) {
    out.extend(value.to_be_bytes());
}
fn text(out: &mut Vec<u8>, text: &str) {
    int(out, text.len() as i32);
    out.extend(text.as_bytes());
}

fn checksum(data: &[u8]) -> u32 {
    !data.iter().fold(u32::MAX, |sum, byte| {
        (0..8).fold(sum ^ u32::from(*byte), |sum, _| sum >> 1 ^ (0xEDB8_8320 * (sum & 1)))
    })
}

/// A message in parts.
fn parts(kind: i32, data: &[u8]) -> Vec<Vec<u8>> {
    let id = uuid_bytes(&fresh_id());
    let chunks: Vec<_> = data.chunks(PART_SIZE).collect();
    let part = |(index, chunk): (usize, &&[u8])| {
        let mut out = id.clone();
        for value in [kind, index as i32, chunks.len() as i32] {
            int(&mut out, value);
        }
        out.push(0); // not compressed
        int(&mut out, data.len() as i32);
        out.extend(checksum(data).to_be_bytes());
        out.extend((chunk.len() as u16).to_be_bytes());
        out.extend(*chunk);
        out
    };
    chunks.iter().enumerate().map(part).collect()
}

/// The kind and content of a message, if it is whole. Requests are small.
fn whole(part: &[u8]) -> Option<(i32, &[u8])> {
    let (head, data) = part.split_at_checked(16 + 12 + 1 + 8 + 2)?;
    let mut head = Reader(&head[16..]);
    let (kind, index, count, compressed) = (head.int()?, head.int()?, head.int()?, head.flag()?);
    ((index, count, compressed) == (0, 1, false)).then_some((kind, data))
}

impl Reader<'_> {
    /// A text with its length in four bytes.
    fn long_text(&mut self) -> Option<String> {
        String::from_utf8(self.list(Self::byte)?).ok()
    }
}

fn known(data: &mut Reader) -> Option<Known> {
    let list = |r: &mut Reader| Some((r.long_text()?, r.int()?));
    let dimension = |r: &mut Reader| Some((r.long_text()?, r.list(list)?.into_iter().collect()));
    Some(data.list(dimension)?.into_iter().collect())
}

/// Up to two letters to show on the map.
fn initials(name: &str) -> String {
    let words = name.split_whitespace();
    let letters = words.filter_map(|word| word.chars().find(|c| c.is_alphanumeric()));
    let letters: String = letters.take(2).flat_map(char::to_uppercase).collect();
    if letters.is_empty() { "P".into() } else { letters }
}

/// The lists by dimension. The mod tells waypoints apart by name, and titles are unique.
fn lists<'a>(waypoints: impl Iterator<Item = &'a Waypoint>) -> BTreeMap<String, Vec<u8>> {
    let mut dimensions: BTreeMap<_, (i32, Vec<u8>)> = BTreeMap::new();
    for waypoint in waypoints {
        let (count, out) = dimensions.entry(waypoint.dimension.clone()).or_default();
        *count += 1;
        text(out, &waypoint.name);
        text(out, &waypoint.name); // as shown
        text(out, &initials(&waypoint.name));
        let (x, y, z) = waypoint.position;
        for value in [x, y, z, waypoint.colour as i32] {
            int(out, value);
        }
        out.extend([0, 0, 0]); // no direction, and only shown nearby
        int(out, 0); // no keywords
        text(out, &waypoint.description);
        out.push(0); // no icon
    }
    let list = |(dimension, (count, waypoints)): (String, (i32, Vec<u8>))| {
        (dimension, [&count.to_be_bytes()[..], &waypoints].concat())
    };
    dimensions.into_iter().map(list).collect()
}

/// The same for the same list, also after a restart.
fn revision(list: &[u8]) -> i32 {
    (checksum(list) as i32 & i32::MAX).max(1)
}

/// What changed. The game then has only `lists`.
fn update(known: &mut Known, lists: &BTreeMap<String, Vec<u8>>) -> Vec<Vec<u8>> {
    let mut changed = Vec::new();
    let mut now = Known::new();
    for (dimension, list) in lists {
        let revision = revision(list);
        let old = known.remove(dimension).unwrap_or_default();
        let mut entries = Vec::new();
        for (name, _) in old.iter().filter(|(name, _)| *name != LIST) {
            entries.push((name.as_str(), GONE, &[0; 4][..]));
        }
        if old.get(LIST) != Some(&revision) {
            entries.push((LIST, revision, list));
        }
        if !entries.is_empty() {
            let mut out = Vec::new();
            text(&mut out, dimension);
            int(&mut out, entries.len() as i32);
            for (name, revision, waypoints) in entries {
                text(&mut out, name);
                text(&mut out, name);
                int(&mut out, revision);
                out.extend(waypoints);
            }
            changed.push(out);
        }
        now.insert(dimension.clone(), [(LIST.to_owned(), revision)].into());
    }
    for dimension in std::mem::replace(known, now).into_keys() {
        let mut out = Vec::new();
        text(&mut out, &dimension);
        int(&mut out, 0);
        changed.push(out);
    }
    changed
}

impl Viewer {
    /// What to send now, which may be that nothing changed. The mod then copies all again.
    fn check(&mut self, world: &str, lists: &BTreeMap<String, Vec<u8>>) -> Option<Vec<Vec<u8>>> {
        if self.world != world {
            (self.world, self.checks, self.copied) = (world.into(), 0, false);
        }
        self.checks = self.checks.saturating_add(1);
        if self.checks <= LOADED {
            return None;
        }
        let again = !std::mem::replace(&mut self.copied, true);
        let changed = update(&mut self.known, lists);
        (again || !changed.is_empty()).then_some(changed)
    }
}

fn updates(changed: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut out = vec![SHARED, 0];
    int(&mut out, changed.len() as i32);
    out.extend(changed.concat());
    parts(DATA, &out)
}

/// Projects can only be changed with `/project`.
fn refusal(request: &mut Reader) -> Option<Vec<Vec<u8>>> {
    let mut out = vec![request.byte()?];
    int(&mut out, request.int()?);
    int(&mut out, request.int()?);
    out.push(PERMISSION_DENIED);
    for _ in 0..3 {
        text(&mut out, &request.long_text()?);
    }
    out.push(0);
    int(&mut out, 0);
    Some(parts(EDIT_RESULT, &out))
}

async fn send(player: &Player, channel: &str, messages: Vec<Vec<u8>>) {
    if let Some(java) = player.as_java() {
        for message in messages {
            java.send_custom_payload(channel.into(), message).await;
        }
    }
}
async fn answer(player: &Player) {
    let mut out = Vec::new();
    int(&mut out, VERSION);
    int(&mut out, SERVER);
    out.push(0); // not compressed
    send(player, ANSWER, vec![out]).await;
}

pub fn forget(id: &str) {
    viewers(|v| v.remove(id));
}

/// Has the lists copied again.
pub fn resend(id: &str) {
    viewers(|v| v.get_mut(id).map(|viewer| viewer.copied = false));
}

/// For who is online when Atlas is loaded again. The mod then asks for the lists.
pub async fn resume(players: &[Player]) {
    for player in players {
        answer(player).await;
    }
}

/// Brings one game up to date.
async fn bring(player: &Player, worlds: &BTreeMap<String, String>) {
    let id = player_id(player);
    let shown = with(|s| Ok(s.players.get(&id).and_then(|p| p.waypoints_enabled)));
    let lists = if shown.unwrap_or_default() != Some(false) && external::allowed(player).await {
        with(|s| Ok(lists(external::waypoints(s, worlds).values()))).unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    let world = crate::location(player).world;
    if let Some(changed) = viewers(|v| v.get_mut(&id)?.check(&world, &lists)) {
        send(player, PART, updates(&changed)).await;
    }
}

pub async fn tick(server: &Server) {
    if viewers(|v| v.is_empty()) {
        return;
    }
    let worlds = commands::worlds(server, |_, dimension| dimension);
    for player in server.get_all_players() {
        if viewers(|v| v.contains_key(&player_id(&player))) {
            bring(&player, &worlds).await;
        }
    }
}

pub async fn receive(player: &Player, channel: &str, data: &[u8]) {
    if channel == HELLO {
        forget(&player_id(player));
        return answer(player).await; // with another version, the mod tells the player
    }
    let Some((kind, data)) = whole(data).filter(|_| channel == PART) else {
        return;
    };
    let mut data = Reader(data);
    match kind {
        UPDATE_REQUEST => match data.byte() {
            Some(SHARED) => {
                let Some(known) = known(&mut data) else { return };
                viewers(|v| {
                    let viewer = v.entry(player_id(player)).or_default();
                    (viewer.known, viewer.copied) = (known, false);
                });
            }
            Some(PRIVATE) => send(player, PART, parts(COLLECTION, &[PRIVATE, 0])).await,
            _ => {}
        },
        EDIT_REQUEST => {
            if let Some(refusal) = refusal(&mut data) {
                send(player, PART, refusal).await;
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waypoint(id: u16, name: &str, dimension: &str) -> Waypoint {
        Waypoint {
            id,
            name: name.into(),
            description: "Süd".into(),
            dimension: dimension.into(),
            position: (-8, 64, 24),
            colour: 0xFFAA00,
        }
    }

    #[test]
    fn message_parts() {
        assert_eq!(checksum(b"123456789"), 0xCBF4_3926);
        let data: Vec<u8> = (0..60_000).map(|i| i as u8).collect();
        let parts = parts(DATA, &data);
        assert_eq!(parts.iter().map(Vec::len).collect::<Vec<_>>(), [24_615, 24_615, 10_887]);
        assert_eq!(parts.iter().flat_map(|p| &p[39..]).copied().collect::<Vec<_>>(), data);
        assert!(parts.iter().all(|p| p[..16] == parts[0][..16] && whole(p).is_none()));
        let small = super::parts(UPDATE_REQUEST, &[0, 0, 0, 0, 0]);
        assert_eq!(whole(&small[0]), Some((UPDATE_REQUEST, &[0; 5][..])));
        assert_eq!(whole(&small[0][..30]), None);
    }

    #[test]
    fn letters() {
        let all = ["Old Mill of X", "\"süd\"", "ß", "!?", ""].map(initials);
        assert_eq!(all, ["OM", "S", "SS", "P", "P"]);
    }

    #[test]
    fn only_changes_are_sent() {
        let (here, there) = ("minecraft:overworld", "minecraft:the_nether");
        let all = [waypoint(1, "A", here), waypoint(2, "C", here), waypoint(3, "B", there)];
        let both = lists(all.iter());
        let mut request = Vec::new();
        int(&mut request, 2);
        for dimension in [here, "minecraft:the_end"] {
            text(&mut request, dimension);
            int(&mut request, 1);
            text(&mut request, "Old");
            int(&mut request, 7);
        }
        let mut known = known(&mut Reader(&request)).unwrap();
        let changed = update(&mut known, &both);
        assert_eq!(changed.len(), 3);
        let mut read = Reader(&changed[0]);
        assert_eq!((read.long_text().as_deref(), read.int()), (Some(here), Some(2)));
        for want in [("Old", GONE, 0), (LIST, revision(&both[here]), 2)] {
            let (name, _, revision) = (read.long_text().unwrap(), read.long_text(), read.int());
            assert_eq!((name.as_str(), revision, read.int()), (want.0, Some(want.1), Some(want.2)));
        }
        assert_eq!(read.long_text().as_deref(), Some("A"));
        assert_eq!(changed[2].len(), 4 + "minecraft:the_end".len() + 4);

        assert!(update(&mut known, &both).is_empty());

        let mut viewer = Viewer { known: known.clone(), ..Viewer::default() };
        let mut sent = |world: &str, lists| {
            let checks = (0..7).map(|_| viewer.check(world, lists).map(|changed| changed.len()));
            checks.collect::<Vec<_>>()
        };
        let once = [None, None, None, None, Some(0), None, None];
        assert_eq!((sent("w", &both), sent("v", &both)), (once.into(), once.into()));
        assert_eq!(sent("v", &BTreeMap::new())[..2], [Some(2), None]);

        let one = lists(all[..2].iter());
        assert_eq!(update(&mut known, &one).len(), 1);
        assert!(update(&mut known, &one).is_empty());
        assert_eq!(update(&mut known, &BTreeMap::new()).len(), 1);
        assert!(known.is_empty());
    }
}
