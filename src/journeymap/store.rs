//! What JourneyMap keeps on the server: the settings, the waypoints of everyone and each player's
//! own. Waypoints are kept as the mod sends them.

use super::options::Options;
use crate::{model::valid_uuid, storage::atomic};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    hash::{BuildHasher, RandomState},
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub const GLOBAL_GROUP: &str = "journeymap_global_default";
pub const DEATH_GROUP: &str = "journeymap_death";
pub const DEFAULT_GROUP: &str = "journeymap_default";
pub const TEMP_GROUP: &str = "journeymap_temp";
/// What one player, or the whole server, may keep. Some thousand waypoints.
const LIMIT: usize = 2_000_000;
const PENDING: usize = 256;

/// By their ids.
pub type Items = BTreeMap<String, Value>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub waypoint: Value,
    pub from: String,
    pub from_name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub groups: Items,
    pub waypoints: Items,
    pub pending: BTreeMap<String, Pending>,
}

fn size(items: &Items) -> usize {
    items.iter().map(|(id, item)| id.len() + weight(item)).sum()
}
/// About the length as text.
fn weight(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len() + 3,
        Value::Array(values) => values.iter().map(weight).sum::<usize>() + 2,
        Value::Object(map) => map.iter().map(|(k, v)| k.len() + 4 + weight(v)).sum::<usize>() + 2,
        _ => 8,
    }
}

impl Record {
    pub fn put(&mut self, group: bool, item: Value) -> Result<(), String> {
        let id = check(group, &item)?.to_owned();
        let (items, limit) = match group {
            true => (&mut self.groups, LIMIT / 4), // these always go in one message
            false => (&mut self.waypoints, LIMIT),
        };
        let used = size(items) - items.get(&id).map_or(0, |old| id.len() + weight(old));
        if used + id.len() + weight(&item) > limit {
            return Err("There are too many waypoints.".into());
        }
        items.insert(id, item);
        Ok(())
    }
    /// Returns whether there was still room.
    pub fn offer(&mut self, id: &str, pending: Pending) -> bool {
        let room = self.pending.len() < PENDING || self.pending.contains_key(id);
        if room {
            self.pending.insert(id.into(), pending);
        }
        room
    }
}

/// What each player set in the mod.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub name: String,
    pub accept_shares: bool,
    pub notify: bool,
    pub blocked: BTreeSet<String>,
    pub hide_underground: bool,
    /// Waypoints and groups of everyone that this player turned off.
    pub disabled_waypoints: BTreeSet<String>,
    pub disabled_groups: BTreeSet<String>,
    /// Whether the game uses the server's waypoints right now, for when Atlas is loaded again.
    pub connected: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            name: String::new(),
            accept_shares: true,
            notify: true,
            blocked: BTreeSet::new(),
            hide_underground: false,
            disabled_waypoints: BTreeSet::new(),
            disabled_groups: BTreeSet::new(),
            connected: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shared {
    pub options: Options,
    pub world_id: Option<String>,
    pub everyone: Record,
    pub players: BTreeMap<String, Settings>,
}

struct Kept {
    record: Record,
    dirty: bool,
}

#[derive(Default)]
pub struct Store {
    root: PathBuf,
    pub shared: Shared,
    dirty: bool,
    records: BTreeMap<String, Kept>,
    error: Option<String>,
}

/// Checks what the mod could not read either. Returns the id.
pub fn check(group: bool, item: &Value) -> Result<&str, String> {
    let text = |key: &str| item[key].as_str().filter(|v| v.len() <= 1024);
    let flags = |keys: &[&str]| keys.iter().all(|key| item["settings"][key].is_boolean());
    let whole = |value: &Value| value.is_i64();
    let common = text("name").is_some()
        && text("modId").is_some()
        && item["icon"]["resourceLocation"].is_string()
        && flags(&["enable", "showDeviation"]);
    let own = if group {
        flags(&["locked"]) && item["settings"]["display"].is_object()
    } else {
        text("origin").is_some()
            && text("groupId").is_some()
            && ["x", "y", "z"].iter().all(|key| whole(&item["pos"][key]))
            && whole(&item["color"])
            && flags(&["persistent"])
    };
    match text("guid").filter(|id| !id.is_empty() && id.len() <= 128) {
        Some(id) if common && own => Ok(id),
        _ => Err("It cannot be read.".into()),
    }
}

pub fn fresh_id() -> String {
    let part = || u128::from(RandomState::new().hash_one(0));
    let id = (part() << 64 | part()) & !(0xF << 76 | 3 << 62) | 4 << 76 | 2 << 62;
    let hex = format!("{id:032x}");
    [&hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]].join("-")
}

/// As `ServerWaypointFactoryImpl.createServerWaypoint` of the mod. Games replace the name.
pub fn death_point(dimension: &str, (x, y, z): (i32, i32, i32)) -> Value {
    json!({
        "name": "jm.waypoint.deathpoint",
        "version": "1",
        "modId": "journeymap",
        "guid": fresh_id(),
        "origin": "journeymap",
        "groupId": DEATH_GROUP,
        "pos": { "x": x, "y": y, "z": z, "dimension": dimension },
        "color": 0xFFFFFF,
        "icon": icon("waypoint-death-icon", 0xFFFFFF),
        "settings": { "enable": true, "showDeviation": false, "persistent": true },
        "dimensions": [dimension],
    })
}
pub fn icon(name: &str, colour: u32) -> Value {
    json!({
        "resourceLocation": format!("journeymap:textures/waypoint/icon/{name}.png"),
        "color": colour,
        "opacity": 1.0,
        "textureWidth": 16,
        "textureHeight": 16,
        "rotation": 0,
    })
}
pub fn group(id: &str, name: &str, description: &str, locked: bool) -> Value {
    json!({
        "name": name,
        "version": "1",
        "modId": "journeymap",
        "guid": id,
        "description": description,
        "icon": icon("waypoint-icon", 0xFFFFFF),
        "settings": {
            "enable": true, "showDeviation": false, "locked": locked, "persistent": true,
            "display": {},
        },
    })
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    let name = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| name(&e)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(name(&e)),
    }
}

impl Store {
    pub fn open(root: &Path) -> Result<Self, String> {
        for dir in ["data/waypoints", "backups/waypoints"] {
            fs::create_dir_all(root.join(dir)).map_err(|e| e.to_string())?;
        }
        let mut store = Self { root: root.into(), ..Self::default() };
        store.shared = store.load("journeymap")?;
        let everyone = &mut store.shared.everyone;
        everyone.groups.entry(GLOBAL_GROUP.into()).or_insert_with(|| {
            let text = |key: &str| format!("jm.waypoint.groups.global.{key}");
            group(GLOBAL_GROUP, &text("name"), &text("description"), false)
        });
        Ok(store)
    }
    fn path(&self, folder: &str, name: &str) -> PathBuf {
        self.root.join(folder).join(format!("{name}.json"))
    }
    /// Reads a file and keeps a copy of it, or takes that copy if the file is gone or broken. What
    /// cannot be read is an error, so that nothing is ever written over it.
    fn load<T: DeserializeOwned + Default>(&self, name: &str) -> Result<T, String> {
        let (path, backup) = (self.path("data", name), self.path("backups", name));
        let error = match read(&path) {
            Ok(Some(value)) => {
                let copied = fs::read(&path)
                    .and_then(|bytes| atomic(&backup, &bytes, &backup.with_extension("previous")));
                if let Err(e) = copied {
                    tracing::warn!("Atlas: no backup of {}: {e}", path.display());
                }
                return Ok(value);
            }
            Ok(None) => None,
            Err(e) => Some(e),
        };
        for copy in [path.with_extension("previous"), backup] {
            if let Ok(Some(value)) = read(&copy) {
                if error.is_some() {
                    fs::rename(&path, path.with_extension("broken")).map_err(|e| e.to_string())?;
                }
                tracing::warn!("Atlas: restored {} from {}", path.display(), copy.display());
                return Ok(value);
            }
        }
        error.map_or_else(|| Ok(T::default()), Err)
    }

    pub fn changed(&mut self) {
        self.dirty = true;
    }
    pub fn settings(&mut self, id: &str) -> &mut Settings {
        self.dirty = true;
        self.shared.players.entry(id.into()).or_default()
    }
    fn kept(&mut self, id: &str) -> Result<&mut Kept, String> {
        if !valid_uuid(id) {
            return Err("There is no such player.".into());
        }
        if !self.records.contains_key(id) {
            let record = self.load(&format!("waypoints/{id}")).inspect_err(|e| {
                tracing::error!("Atlas cannot read waypoints: {e}. The file is left as it is.");
            })?;
            self.records.insert(id.into(), Kept { record, dirty: false });
        }
        Ok(self.records.get_mut(id).expect("inserted"))
    }
    pub fn record(&mut self, id: &str) -> Result<&Record, String> {
        self.kept(id).map(|kept| &kept.record)
    }
    /// For changing it, which is then saved.
    pub fn edit(&mut self, id: &str) -> Result<&mut Record, String> {
        let kept = self.kept(id)?;
        kept.dirty = true;
        Ok(&mut kept.record)
    }

    pub fn dirty(&self) -> bool {
        self.dirty || self.records.values().any(|kept| kept.dirty)
    }
    /// Writes what changed, and forgets the players who are not in `online`.
    pub fn save(&mut self, online: impl Fn(&str) -> bool) {
        let write = |path: PathBuf, bytes: Result<Vec<u8>, serde_json::Error>| {
            let saved = bytes.map_err(|e| e.to_string()).and_then(|bytes| {
                atomic(&path, &bytes, &path.with_extension("previous")).map_err(|e| e.to_string())
            });
            saved.map_err(|e| format!("{}: {e}", path.display()))
        };
        let mut error = None;
        if self.dirty {
            match write(self.path("data", "journeymap"), serde_json::to_vec(&self.shared)) {
                Ok(()) => self.dirty = false,
                Err(e) => error = Some(e),
            }
        }
        let folder = self.root.join("data/waypoints");
        for (id, kept) in self.records.iter_mut().filter(|(_, kept)| kept.dirty) {
            match write(folder.join(format!("{id}.json")), serde_json::to_vec(&kept.record)) {
                Ok(()) => kept.dirty = false,
                Err(e) => error = Some(e),
            }
        }
        self.records.retain(|id, kept| kept.dirty || online(id));
        if let Some(error) = &error
            && self.error.as_ref() != Some(error)
        {
            tracing::error!("Atlas could not save waypoints: {error}. It will retry.");
        }
        self.error = error;
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    pub const A: &str = "550e8400-e29b-41d4-a716-446655440000";
    static COUNT: AtomicU32 = AtomicU32::new(0);

    pub struct Folder(pub PathBuf);
    impl Folder {
        pub fn new() -> Self {
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let name = format!("atlas-store-{}-{count}", std::process::id());
            Self(std::env::temp_dir().join(name))
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub fn waypoint(id: &str, group: &str) -> Value {
        let mut value = death_point("minecraft:overworld", (1, 64, -5));
        value["guid"] = id.into();
        value["name"] = id.into();
        value["groupId"] = group.into();
        value
    }

    #[test]
    fn kept_on_disk() {
        let folder = Folder::new();
        let mut store = Store::open(&folder.0).unwrap();
        store.edit(A).unwrap().put(false, waypoint("w", "g")).unwrap();
        store.edit(A).unwrap().put(true, group("g", "Mine", "", false)).unwrap();
        store.settings(A).notify = false;
        store.save(|_| false);
        assert!(!store.dirty() && store.records.is_empty());
        let mut store = Store::open(&folder.0).unwrap();
        assert!(!store.shared.players[A].notify);
        let record = store.record(A).unwrap().clone();
        assert_eq!(record.waypoints["w"], waypoint("w", "g"));
        assert_eq!(record.groups["g"]["name"], "Mine");
        assert!(store.record("../../etc/passwd").is_err());
    }

    #[test]
    fn broken_files_are_restored_or_left() {
        let folder = Folder::new();
        let mut store = Store::open(&folder.0).unwrap();
        store.edit(A).unwrap().put(false, waypoint("w", "g")).unwrap();
        store.save(|_| false);
        store.record(A).unwrap(); // makes the backup
        store.save(|_| false);
        let path = folder.0.join(format!("data/waypoints/{A}.json"));
        fs::write(&path, "{ broken").unwrap();
        assert!(store.record(A).unwrap().waypoints.contains_key("w"));
        assert_eq!(fs::read(path.with_extension("broken")).unwrap(), b"{ broken");
        store.save(|_| false);
        fs::write(&path, "{ again").unwrap();
        fs::write(folder.0.join(format!("backups/waypoints/{A}.json")), "x").unwrap();
        assert!(store.edit(A).is_err());
        store.save(|_| true);
        assert_eq!(fs::read(&path).unwrap(), b"{ again");
    }

    #[test]
    fn limits_and_checks() {
        let mut record = Record::default();
        let mut big = waypoint("big", "g");
        big["description"] = "x".repeat(LIMIT).into();
        assert!(record.put(false, big).is_err());
        for key in ["guid", "name", "pos", "color", "icon", "settings", "groupId"] {
            let mut item = waypoint("w", "g");
            item.as_object_mut().unwrap().remove(key);
            assert!(record.put(false, item).is_err(), "{key}");
        }
        record.put(false, waypoint("w", "g")).unwrap();
        assert!(record.put(true, waypoint("w", "g")).is_err());
        let id = fresh_id();
        assert!(valid_uuid(&id) && id.as_bytes()[14] == b'4' && id != fresh_id());
        assert!(b"89ab".contains(&id.as_bytes()[19]));
    }
}
