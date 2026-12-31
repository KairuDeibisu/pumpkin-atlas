//! Shows players on the map of those who have the mod Xaero's Minimap, as its server side does.
//!
//! The mod only shows them once told which world this is, which it also needs to take waypoints
//! from a server. Nothing goes to Xaero's World Map: it shows the players of the minimap, but would
//! start a new empty map if told the world.

use crate::player_id;
use pumpkin_plugin_api::Player;
use std::{collections::BTreeMap, sync::Mutex};

pub const CHANNEL: &str = "xaerominimap:main";
/// Games keep their waypoints by this number, so it must stay the same.
const WORLD: i32 = 0x4174_6C61;
const VERSION: i32 = 3;

/// Whose mod is there, and what it was told.
static VIEWERS: Mutex<BTreeMap<String, Viewer>> = Mutex::new(BTreeMap::new());

#[derive(Default)]
struct Viewer {
    has_mod: bool,
    sent: BTreeMap<String, Vec<u8>>,
}

fn viewers<T>(f: impl FnOnce(&mut BTreeMap<String, Viewer>) -> T) -> T {
    f(&mut VIEWERS.lock().unwrap_or_else(|e| e.into_inner()))
}

fn numbered(kind: u8, value: i32) -> Vec<u8> {
    [&[kind][..], &value.to_be_bytes()].concat()
}
fn hello() -> Vec<u8> {
    numbered(1, VERSION)
}

fn tracked(removed: bool, id: &[u8]) -> Vec<u8> {
    let mut out = vec![2, 10, 1, 0, 1, b'r', removed.into(), 11, 0, 1, b'i', 0, 0, 0, 4];
    out.extend(id);
    out
}
/// Where a player is, as NBT.
pub fn place(id: &[u8], (x, y, z): (f64, f64, f64), dimension: &str) -> Vec<u8> {
    let mut out = tracked(false, id);
    for (name, value) in [(b'x', x), (b'y', y), (b'z', z)] {
        out.extend([6, 0, 1, name]);
        out.extend(value.to_be_bytes());
    }
    out.extend([8, 0, 1, b'd']);
    out.extend((dimension.len() as u16).to_be_bytes());
    out.extend(dimension.as_bytes());
    out.push(0);
    out
}
fn gone(id: &[u8]) -> Vec<u8> {
    let mut out = tracked(true, id);
    out.push(0);
    out
}

impl Viewer {
    /// `start` is soon after entering a world, where the mod may have forgotten all.
    fn update(&mut self, start: bool, spots: BTreeMap<String, Vec<u8>>) -> Vec<Vec<u8>> {
        let mut messages = Vec::new();
        if start {
            self.sent.clear();
            messages.extend([numbered(0, WORLD), hello(), vec![3]]);
        }
        let left = self.sent.keys().filter(|id| !spots.contains_key(*id));
        messages.extend(left.map(|id| gone(&crate::players::uuid_bytes(id))));
        let moved = spots.iter().filter(|(id, spot)| self.sent.get(*id) != Some(spot));
        messages.extend(moved.map(|(_, spot)| spot.clone()));
        self.sent = spots;
        messages
    }
}

pub fn assume(id: &str) {
    viewers(|v| v.entry(id.into()).or_default().has_mod = true);
}
pub fn forget(id: &str) {
    viewers(|v| v.remove(id));
}
pub fn has_mod(id: &str) -> bool {
    viewers(|v| v.get(id).is_some_and(|viewer| viewer.has_mod))
}
pub fn anyone() -> bool {
    viewers(|v| v.values().any(|viewer| viewer.has_mod))
}

/// For who is online when Atlas is loaded again. The mod answers with its version.
pub async fn resume(players: &[Player]) {
    for player in players {
        if let Some(java) = player.as_java() {
            java.send_custom_payload(CHANNEL.into(), hello()).await;
        }
    }
}
pub fn receive(player: &Player, data: &[u8]) {
    if data == hello() {
        assume(&player_id(player));
    }
}

pub fn update(id: &str, start: bool, spots: BTreeMap<String, Vec<u8>>) -> Vec<Vec<u8>> {
    viewers(|v| v.entry(id.into()).or_default().update(start, spots))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journeymap::wire::Reader;
    use serde_json::json;

    const ID: [u8; 16] = [0x55, 0x0E, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 2, 0xFF, 0xFF, 0xFF, 0xFF];

    #[test]
    fn layout() {
        let bytes = place(&ID, (1.5, 64.0, -2.0), "minecraft:the_nether");
        assert_eq!(bytes[0], 2);
        let id = json!([0x550E_8400, 1, 2, -1]);
        let want = json!({
            "r": false, "i": id, "x": 1.5, "y": 64.0, "z": -2.0, "d": "minecraft:the_nether",
        });
        assert_eq!(Reader(&bytes[1..]).nbt(), Some(want));
        assert_eq!(Reader(&gone(&ID)[1..]).nbt(), Some(json!({ "r": true, "i": id })));
        assert_eq!(hello(), [1, 0, 0, 0, 3]);
    }

    #[test]
    fn only_moves_are_sent() {
        let mut viewer = Viewer::default();
        let kinds = |messages: Vec<Vec<u8>>| messages.iter().map(|m| m[0]).collect::<Vec<_>>();
        let id = "550e8400-e29b-41d4-a716-446655440000";
        let at = |x| BTreeMap::from([(id.to_owned(), place(&ID, (x, 0.0, 0.0), "minecraft:overworld"))]);
        assert_eq!(kinds(viewer.update(true, at(1.0))), [0, 1, 3, 2]);
        assert!(viewer.update(false, at(1.0)).is_empty());
        assert_eq!(kinds(viewer.update(false, at(2.0))), [2]);
        assert_eq!(kinds(viewer.update(true, at(2.0))), [0, 1, 3, 2]);
        let left = viewer.update(false, BTreeMap::new());
        assert_eq!(left, [gone(&crate::players::uuid_bytes(id))]);
        assert!(viewer.update(false, BTreeMap::new()).is_empty());
    }
}
