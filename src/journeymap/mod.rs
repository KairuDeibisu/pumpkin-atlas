//! The server side of the mod JourneyMap, version 6: its settings, waypoints and players on maps.
//!
//! Atlas projects are waypoints of everyone. Players without the mod are sent nothing.

pub mod external;
pub mod hub;
pub mod options;
mod store;
pub mod wire;

use crate::{commands, player_id, players::Rules, server_waypoint, state::with, xaero};
use hub::{About, Hub, What};
use pumpkin_plugin_api::{
    EventHandler, Player, Server,
    common::GameMode,
    events::{EventRef, PlayerCustomPayloadEvent, PlayerDeathEvent, PlayerRegisterChannelEvent},
    text::TextComponent,
};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use store::Store;
pub use store::fresh_id;

pub const NODE: &str = "Atlas:journeymap";
/// Only versions with waypoints on servers read this one.
const MARK: &str = "journeymap:waypoint_crud_resp";
const REQUEST: &str = "journeymap:waypoint_crud_req";

static HUB: Mutex<Option<Hub>> = Mutex::new(None);
static SENDING: AtomicBool = AtomicBool::new(false);

fn hub<T>(f: impl FnOnce(&mut Hub) -> T) -> Option<T> {
    HUB.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(f)
}

pub fn connected(id: &str) -> bool {
    hub(|hub| hub.connected(id)).unwrap_or(false)
}
pub fn anyone() -> bool {
    external::anyone() || hub(|hub| hub.anyone()).unwrap_or(false)
}
pub fn rules() -> Rules {
    hub(|hub| hub.rules()).unwrap_or_default()
}

/// Opens the store. Without it, games keep their own waypoints.
pub fn open(root: &Path) {
    match Store::open(root) {
        Ok(store) => {
            *HUB.lock().unwrap_or_else(|e| e.into_inner()) = Some(Hub::new(store));
        }
        Err(e) => tracing::error!("Atlas cannot keep waypoints for JourneyMap: {e}"),
    }
}
pub fn close() {
    let hub = HUB.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(mut hub) = hub {
        hub.store.save(|_| false);
        if hub.store.dirty() {
            tracing::error!("Atlas shut down with unsaved waypoints. See the preceding error.");
        }
    }
}

/// For who is online when Atlas is loaded again, as mods only say what they read when joining.
pub async fn resume(players: &[Player]) {
    let online: Vec<_> = players.iter().map(player_id).collect();
    let known = hub(|hub| hub.resume(&online)).unwrap_or_default();
    for (player, id) in players.iter().zip(&online) {
        if known.contains(id) {
            hub(|hub| hub.join(id, &player.get_name()));
            look(player).await;
        } else {
            external::assume(id);
        }
    }
}
pub fn leave(id: &str) {
    external::forget(id);
    hub(|hub| hub.leave(id));
}
/// Sends the projects again.
pub fn resend(id: &str) {
    external::resend(id);
    hub(|hub| hub.forget_sent(id));
}

async fn look(player: &Player) {
    let id = player_id(player);
    let op = player.has_permission(NODE.into()).await;
    let shown = with(|s| Ok(s.players.get(&id).and_then(|p| p.waypoints_enabled)));
    let projects = shown.unwrap_or_default() != Some(false) && external::allowed(player).await;
    let world = player.get_world();
    let (name, dimension) = (world.get_name(), world.get_dimension());
    hub(|hub| hub.look(&id, &name, &dimension, op, projects));
}

/// Every few ticks: greets who entered a world, and saves.
pub async fn step(server: &Server, ticks: u32) {
    if hub(|hub| hub.idle()).unwrap_or(true) {
        return;
    }
    for player in server.get_all_players() {
        let id = player_id(&player);
        let world = player.get_world();
        let (name, dimension) = (world.get_name(), world.get_dimension());
        if hub(|hub| hub.moved(&id, &name, &dimension)).unwrap_or(false) {
            look(&player).await;
        }
    }
    hub(|hub| {
        hub.step(ticks);
        hub.save();
    });
    pump(server).await;
}

/// Tells everyone's mod what changed.
pub async fn tick(server: &Server) {
    if hub(|hub| hub.anyone()).unwrap_or(false) {
        let worlds = commands::worlds(server, |_, dimension| dimension);
        let projects = with(|s| Ok(external::items(s, &worlds))).unwrap_or_default();
        hub(|hub| hub.set_projects(projects));
        for player in server.get_all_players() {
            if connected(&player_id(&player)) {
                look(&player).await;
            }
        }
        hub(Hub::refresh);
        pump(server).await;
    }
    external::tick(server).await;
}

/// Does what is due, in order.
async fn pump(server: &Server) {
    if SENDING.swap(true, Ordering::Relaxed) {
        return; // whoever is sending goes on with these
    }
    loop {
        let batch = hub(|hub| std::mem::take(&mut hub.out)).unwrap_or_default();
        if batch.is_empty() {
            break;
        }
        let players: BTreeMap<_, _> =
            server.get_all_players().into_iter().map(|p| (player_id(&p), p)).collect();
        for (id, what) in batch {
            if let Some(player) = players.get(&id) {
                perform(server, player, &id, what).await;
            }
        }
    }
    SENDING.store(false, Ordering::Relaxed);
}

async fn perform(server: &Server, player: &Player, id: &str, what: What) {
    let say = |text: &str| player.send_system_message(TextComponent::text(text), false);
    match what {
        What::Send(channel, message) => {
            if let Some(java) = player.as_java() {
                java.send_custom_payload(channel.into(), message).await;
            }
        }
        What::Chat(text) => say(&text),
        What::Visible(visible) => {
            let _ = with(|s| {
                s.players.entry(id.into()).or_default().location_shown = Some(visible);
                s.player_changed();
                Ok(())
            });
        }
        What::Teleport { dimension, to: (x, y, z) } => {
            let here = player.get_world();
            let same = here.get_dimension() == dimension;
            let there = if same {
                Some(here)
            } else {
                server.get_all_worlds().into_iter().find(|w| w.get_dimension() == dimension)
            };
            let Some(there) = there else {
                return say(&format!("Could not get world for Dimension {dimension}"));
            };
            tracing::info!("{} teleported to {x} {y} {z} {dimension}", player.get_name());
            let y = if same { y } else { y + 0.5 };
            player.teleport((x, y, z), None, None, there).await;
        }
    }
}

/// Mods say which channels they read when joining.
pub struct Register;
impl EventHandler<PlayerRegisterChannelEvent> for Register {
    async fn handle(&self, _: Server, event: EventRef<'_, PlayerRegisterChannelEvent>) {
        let Ok(e) = event.get() else {
            return;
        };
        let id = player_id(&e.player);
        if e.channel == MARK {
            hub(|hub| hub.join(&id, &e.player.get_name()));
        } else if e.channel == external::CHANNEL {
            external::assume(&id);
        } else if e.channel == xaero::CHANNEL {
            xaero::assume(&id);
        }
    }
}

pub struct Payload;
impl EventHandler<PlayerCustomPayloadEvent> for Payload {
    async fn handle(&self, server: Server, event: EventRef<'_, PlayerCustomPayloadEvent>) {
        let Ok(e) = event.get() else {
            return;
        };
        if e.channel == xaero::CHANNEL {
            return xaero::receive(&e.player, &e.data);
        }
        if e.channel.starts_with("server_waypoint:") {
            return server_waypoint::receive(&e.player, &e.channel, &e.data).await;
        }
        if !e.channel.starts_with("journeymap:") && e.channel != "worldinfo:world_id" {
            return;
        }
        let id = player_id(&e.player);
        if !connected(&id) {
            return;
        }
        // Permissions may just have changed. There can be hundreds of these requests at once.
        if e.channel != REQUEST {
            look(&e.player).await;
        }
        let visible = with(|s| Ok(s.players.get(&id).and_then(|p| p.location_shown)));
        let about = About {
            visible: visible.unwrap_or_default() != Some(false),
            creative: e.player.get_gamemode() == GameMode::Creative,
            alive: e.player.get_health() > 0.0,
        };
        hub(|hub| hub.receive(&id, &e.channel, &e.data, about));
        pump(&server).await;
    }
}

pub struct Death;
impl EventHandler<PlayerDeathEvent> for Death {
    async fn handle(&self, server: Server, event: EventRef<'_, PlayerDeathEvent>) {
        if let Ok(e) = event.get()
            && !e.cancelled
        {
            let (x, y, z) = e.player.get_position();
            let at = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
            let dimension = e.player.get_world().get_dimension();
            hub(|hub| hub.died(&player_id(&e.player), &dimension, at));
            pump(&server).await;
        }
    }
}
