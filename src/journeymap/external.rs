//! Shows placed projects to versions of the mod JourneyMap that have no waypoints on servers.
//!
//! The mod reads a waypoint, an action and whether to announce it from `journeymap:waypoint`. It
//! forgets these waypoints in every new world, ignores one at a place that already has one, and
//! deletes by name. Players without the mod are sent nothing.

use crate::{
    commands::{self, clean},
    model::{Project, Status, format_id},
    player_id,
    state::{State, with},
};
use super::{
    hub::{PROJECT, PROJECTS},
    store::{Items, icon},
    wire::text,
};
use pumpkin_plugin_api::{Player, Server};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
};

pub const CHANNEL: &str = "journeymap:waypoint";
/// The height is unknown, as projects are areas of chunks.
const HEIGHT: i32 = 64;
/// Checks after entering a world at which to send all again, as the mod may still be loading and
/// then forgets what it got.
const RESEND: [u8; 3] = [0, 2, 7];

static VIEWERS: Mutex<BTreeMap<String, Viewer>> = Mutex::new(BTreeMap::new());

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waypoint {
    pub id: u16,
    pub name: String,
    pub description: String,
    pub dimension: String,
    pub position: (i32, i32, i32),
    pub colour: u32,
}

/// What the mod of a player was told.
#[derive(Default)]
struct Viewer {
    has_mod: bool,
    world: String,
    checks: u8,
    sent: BTreeMap<u16, Waypoint>,
}

fn colour(status: Status) -> u32 {
    match status {
        Status::Planned => 0x55AAFF,
        Status::Building => 0xFFAA00,
        Status::Done => 0x55FF55,
        Status::Abandoned => 0xAAAAAA,
    }
}

/// All projects placed in a world that exists. `worlds` maps their ids to dimensions.
pub fn waypoints(s: &State, worlds: &BTreeMap<String, String>) -> BTreeMap<u16, Waypoint> {
    let mut taken = BTreeSet::new();
    let describe = |(&id, project): (&u16, &Project)| {
        let region = project.region()?;
        let dimension = worlds.get(&region.world)?.clone();
        let (x, z) = region.center_blocks();
        let (x, z) = (i32::try_from(x).ok()?, i32::try_from(z).ok()?);
        let mut y = HEIGHT;
        while !taken.insert((dimension.clone(), x, y, z)) {
            y += 1;
        }
        let owner = commands::owner_name(s, &project.owner_uuid, Some(project));
        Some((
            id,
            Waypoint {
                id,
                name: clean(&project.title),
                description: format!(
                    "{} · {} · {}",
                    format_id(id),
                    commands::status_label(project.status),
                    clean(&owner)
                ),
                dimension,
                position: (x, y, z),
                colour: colour(project.status),
            },
        ))
    };
    s.projects.rows.iter().filter_map(describe).collect()
}

fn message(waypoint: &serde_json::Value, action: &str) -> Vec<u8> {
    let mut out = Vec::new();
    text(&mut out, &waypoint.to_string());
    text(&mut out, action);
    out.push(0); // not announced in chat
    out
}

impl Waypoint {
    fn create(&self) -> Vec<u8> {
        let (x, y, z) = self.position;
        let waypoint = json!({
            "version": "1",
            "guid": format!("{PROJECT}{}", format_id(self.id)),
            "groupId": "journeymap_default",
            "modId": "atlas",
            "name": self.name,
            "description": self.description,
            "pos": { "x": x, "y": y, "z": z, "primaryDimension": self.dimension },
            "dimensions": [self.dimension],
            "color": self.colour,
            "origin": "external",
            "icon": { "id": "journeymap:textures/waypoint/icon/waypoint-icon.png" },
            "settings": { "enable": true, "persistent": false, "showInWorld": false },
        });
        message(&waypoint, "create")
    }

    /// The same for the mod's waypoints on servers.
    fn item(&self) -> Value {
        let (x, y, z) = self.position;
        json!({
            "version": "1",
            "guid": format!("{PROJECT}{}", format_id(self.id)),
            "groupId": PROJECTS,
            "modId": "atlas",
            "origin": "atlas",
            "name": self.name,
            "description": self.description,
            "pos": { "x": x, "y": y, "z": z, "dimension": self.dimension },
            "dimensions": [self.dimension],
            "color": self.colour,
            "icon": icon("waypoint-icon", self.colour),
            "settings": {
                "enable": true, "showDeviation": false, "persistent": false, "showInWorld": false,
            },
        })
    }

    fn delete(&self) -> Vec<u8> {
        message(&json!({ "name": self.name, "origin": "external" }), "delete")
    }
}

pub fn items(s: &State, worlds: &BTreeMap<String, String>) -> Items {
    let item = |(id, waypoint): (u16, Waypoint)| {
        (format!("{PROJECT}{}", format_id(id)), waypoint.item())
    };
    waypoints(s, worlds).into_iter().map(item).collect()
}

impl Viewer {
    /// The messages that bring the mod up to date.
    fn update(&mut self, world: &str, now: BTreeMap<u16, Waypoint>) -> Vec<Vec<u8>> {
        if self.world != world {
            self.world = world.into();
            self.checks = 0;
        }
        let all = RESEND.contains(&self.checks);
        self.checks = self.checks.saturating_add(1);
        let gone = self.sent.iter().filter(|(id, old)| now.get(id) != Some(old));
        let mut messages: Vec<_> = gone.map(|(_, old)| old.delete()).collect();
        let new = now.iter().filter(|(id, new)| all || self.sent.get(id) != Some(new));
        messages.extend(new.map(|(_, new)| new.create()));
        self.sent = now;
        messages
    }
}

pub fn forget(id: &str) {
    VIEWERS.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
}

pub fn has_mod(id: &str) -> bool {
    let viewers = VIEWERS.lock().unwrap_or_else(|e| e.into_inner());
    viewers.get(id).is_some_and(|viewer| viewer.has_mod)
}

pub fn anyone() -> bool {
    let viewers = VIEWERS.lock().unwrap_or_else(|e| e.into_inner());
    viewers.values().any(|viewer| viewer.has_mod)
}

/// Sends all again, as the mod also forgets them when its options were open.
pub fn resend(id: &str) {
    let mut viewers = VIEWERS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(viewer) = viewers.get_mut(id) {
        viewer.checks = 0;
    }
}

/// Tells everyone's mod what changed.
pub async fn tick(server: &Server) {
    let players = server.get_all_players();
    let mut worlds = None;
    for player in players {
        let id = player_id(&player);
        if super::connected(&id) {
            continue;
        }
        let preference = with(|s| Ok(s.players.get(&id).and_then(|p| p.waypoints_enabled)))
            .unwrap_or_default();
        // Whoever turned them on says to have the mod.
        if !has_mod(&id) && preference != Some(true) {
            continue;
        }
        let Some(java) = player.as_java() else {
            continue;
        };
        let shown = preference != Some(false) && allowed(&player).await;
        let worlds = worlds.get_or_insert_with(|| commands::worlds(server, |_, dimension| dimension));
        let now = if shown {
            with(|s| Ok(waypoints(s, worlds))).unwrap_or_default()
        } else {
            BTreeMap::new()
        };
        let world = crate::location(&player).world;
        let messages = {
            let mut viewers = VIEWERS.lock().unwrap_or_else(|e| e.into_inner());
            viewers.entry(id).or_default().update(&world, now)
        };
        for message in messages {
            java.send_custom_payload(CHANNEL.into(), message).await;
        }
    }
}

pub async fn allowed(player: &Player) -> bool {
    player.has_permission(commands::DISCOVER.into()).await
        || player.has_permission(commands::ADMIN.into()).await
}

/// For who is online when Atlas is loaded again, as mods only say so when joining. Games ignore
/// messages of mods they do not have.
pub fn assume(id: &str) {
    let mut viewers = VIEWERS.lock().unwrap_or_else(|e| e.into_inner());
    viewers.entry(id.into()).or_default().has_mod = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waypoint(id: u16, name: &str) -> Waypoint {
        Waypoint {
            id,
            name: name.into(),
            description: String::new(),
            dimension: "minecraft:overworld".into(),
            position: (8, 64, i32::from(id)),
            colour: 0xFFAA00,
        }
    }
    fn set(all: &[Waypoint]) -> BTreeMap<u16, Waypoint> {
        all.iter().map(|w| (w.id, w.clone())).collect()
    }
    /// Reads a message as the mod does.
    fn read(message: &[u8]) -> (serde_json::Value, String) {
        let mut at = 0;
        let mut text = || {
            let (mut length, mut shift) = (0, 0);
            loop {
                let byte = message[at];
                at += 1;
                length |= usize::from(byte & 0x7F) << shift;
                shift += 7;
                if byte < 0x80 {
                    break;
                }
            }
            at += length;
            String::from_utf8(message[at - length..at].to_vec()).unwrap()
        };
        let (waypoint, action) = (text(), text());
        assert_eq!(message[at..], [0]);
        (serde_json::from_str(&waypoint).unwrap(), action)
    }
    fn actions(messages: &[Vec<u8>]) -> Vec<String> {
        let show = |m: &Vec<u8>| {
            let (waypoint, action) = read(m);
            format!("{action} {}", waypoint["name"].as_str().unwrap())
        };
        messages.iter().map(show).collect()
    }

    #[test]
    fn create_message() {
        let (json, action) = read(&waypoint(0x04EF, "Bahnhof \"Süd\"").create());
        assert_eq!(action, "create");
        assert_eq!(json["name"], "Bahnhof \"Süd\"");
        assert_eq!(json["guid"], "00000000-0000-4000-8000-0000000004EF");
        assert_eq!(json["pos"]["z"], 0x04EF);
        assert_eq!(json["pos"]["primaryDimension"], "minecraft:overworld");
        assert_eq!(json["settings"]["persistent"], false);
    }

    #[test]
    fn only_changes_are_sent() {
        let mut viewer = Viewer::default();
        let (a, b) = (waypoint(1, "A"), waypoint(2, "B"));
        let both = set(&[a.clone(), b.clone()]);
        let mut sent = Vec::new();
        for _ in 0..12 {
            sent.push(viewer.update("w", both.clone()).len());
        }
        assert_eq!(sent, [2, 0, 2, 0, 0, 0, 0, 2, 0, 0, 0, 0]);
        let renamed = set(&[waypoint(1, "C"), b.clone()]);
        assert_eq!(actions(&viewer.update("w", renamed)), ["delete A", "create C"]);
        assert_eq!(actions(&viewer.update("w", set(std::slice::from_ref(&b)))), ["delete C"]);
        assert_eq!(actions(&viewer.update("v", set(&[b]))), ["create B"]);
        assert_eq!(actions(&viewer.update("v", set(&[]))), ["delete B"]);
    }
}
