use crate::model::{Project, format_id, id, valid_uuid};
use serde::{
    Deserialize, Serialize,
    de::{self, MapAccess, Visitor},
};
use std::{
    collections::BTreeMap,
    fmt, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn unique_map<'de, D, V>(de: D) -> Result<BTreeMap<String, V>, D::Error>
where
    D: serde::Deserializer<'de>,
    V: Deserialize<'de>,
{
    struct Map<V>(std::marker::PhantomData<V>);
    impl<'de, V: Deserialize<'de>> Visitor<'de> for Map<V> {
        type Value = BTreeMap<String, V>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("object with unique keys")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut result = BTreeMap::new();
            while let Some((key, value)) = map.next_entry::<String, V>()? {
                if result.insert(key.clone(), value).is_some() {
                    return Err(de::Error::custom(format!("duplicate key {key}")));
                }
            }
            Ok(result)
        }
    }
    de.deserialize_map(Map(std::marker::PhantomData))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectFile {
    schema_version: u32,
    #[serde(deserialize_with = "unique_map")]
    projects: BTreeMap<String, Project>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preference {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scoreboard_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waypoints_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location_shown: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayerFile {
    schema_version: u32,
    #[serde(deserialize_with = "unique_map")]
    players: BTreeMap<String, Preference>,
}
fn projects(bytes: &[u8]) -> Result<BTreeMap<u16, Project>, String> {
    let f: ProjectFile = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if f.schema_version != 1 {
        return Err(format!("unsupported schema version {}", f.schema_version));
    }
    f.projects
        .into_iter()
        .map(|(key, p)| {
            let number = id(&key)?;
            if key != format_id(number) {
                return Err(format!("project {key} is not a canonical uppercase ID"));
            }
            p.validate().map_err(|e| format!("project {key}: {e}"))?;
            Ok((number, p))
        })
        .collect()
}
fn players(bytes: &[u8]) -> Result<BTreeMap<String, Preference>, String> {
    let f: PlayerFile = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if f.schema_version != 1 {
        return Err(format!("unsupported schema version {}", f.schema_version));
    }
    for (key, value) in &f.players {
        if !valid_uuid(key)
            || value
                .name
                .as_ref()
                .is_some_and(|s| s.len() > 256 || s.chars().any(char::is_control))
        {
            return Err(format!("invalid player entry {key}"));
        }
    }
    Ok(f.players)
}

#[derive(Clone)]
pub struct Disk {
    root: PathBuf,
}

impl Disk {
    pub fn open(root: &Path) -> Result<Self, String> {
        let disk = Self { root: root.into() };
        fs::create_dir_all(root.join("data")).map_err(|e| e.to_string())?;
        fs::create_dir_all(root.join("backups")).map_err(|e| e.to_string())?;
        Ok(disk)
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn load(&self) -> Result<(BTreeMap<u16, Project>, BTreeMap<String, Preference>), String> {
        let p = self.read(
            "projects",
            projects,
            br#"{"schema_version":1,"projects":{}}"#,
        )?;
        let u = self.read("players", players, br#"{"schema_version":1,"players":{}}"#)?;
        Ok((p, u))
    }
    fn data(&self, name: &str) -> PathBuf {
        self.root.join("data").join(format!("{name}.json"))
    }
    fn slot(&self, name: &str, index: usize) -> PathBuf {
        self.root
            .join("backups")
            .join(format!("{name}.{index}.json"))
    }
    fn fallback(&self, name: &str) -> PathBuf {
        self.root.join("data").join(format!("{name}.previous"))
    }
    fn read<T>(
        &self,
        name: &str,
        parse: fn(&[u8]) -> Result<T, String>,
        empty: &[u8],
    ) -> Result<T, String> {
        let path = self.data(name);
        match fs::read(&path) {
            Ok(bytes) => parse(&bytes).map_err(|e| {
                format!(
                    "{}: {e}. Original preserved; restore a validated backup.",
                    path.display()
                )
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut had_backup = false;
                for backup in
                    std::iter::once(self.fallback(name)).chain((0..3).map(|i| self.slot(name, i)))
                {
                    match fs::read(&backup) {
                        Ok(bytes) => {
                            had_backup = true;
                            if let Ok(value) = parse(&bytes) {
                                atomic(&path, &bytes, &self.fallback(name))
                                    .map_err(|e| e.to_string())?;
                                tracing::warn!(
                                    "Atlas recovered missing {} from {}",
                                    path.display(),
                                    backup.display()
                                );
                                return Ok(value);
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => return Err(format!("{}: {e}", backup.display())),
                    }
                }
                if had_backup {
                    return Err(format!("No valid backups for {}", path.display()));
                }
                let value = parse(empty)?;
                atomic(&path, empty, &self.fallback(name)).map_err(|e| e.to_string())?;
                Ok(value)
            }
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
    pub fn save_projects(&self, rows: BTreeMap<u16, Project>) -> Result<(), String> {
        let document = ProjectFile {
            schema_version: 1,
            projects: rows.into_iter().map(|(id, p)| (format_id(id), p)).collect(),
        };
        self.save("projects", &document, |bytes| projects(bytes).is_ok())
    }
    pub fn save_players(&self, rows: BTreeMap<String, Preference>) -> Result<(), String> {
        let document = PlayerFile {
            schema_version: 1,
            players: rows,
        };
        self.save("players", &document, |bytes| players(bytes).is_ok())
    }
    fn save<T: Serialize>(
        &self,
        name: &str,
        doc: &T,
        valid: fn(&[u8]) -> bool,
    ) -> Result<(), String> {
        let bytes = serde_json::to_vec(doc).map_err(|e| e.to_string())?;
        let path = self.data(name);
        if let Ok(previous) = fs::read(&path) {
            if !valid(&previous) {
                return Err(format!(
                    "{} became invalid; refusing to overwrite it",
                    path.display()
                ));
            }
            for slot in (1..3).rev() {
                if let Ok(copy) = fs::read(self.slot(name, slot - 1)) {
                    if valid(&copy) {
                        let dest = self.slot(name, slot);
                        atomic(&dest, &copy, &dest.with_extension("previous"))
                            .map_err(|e| e.to_string())?;
                    }
                }
            }
            let dest = self.slot(name, 0);
            atomic(&dest, &previous, &dest.with_extension("previous"))
                .map_err(|e| e.to_string())?;
        }
        atomic(&path, &bytes, &self.fallback(name)).map_err(|e| format!("{}: {e}", path.display()))
    }
}

pub fn atomic(path: &Path, bytes: &[u8], fallback: &Path) -> io::Result<()> {
    let temp = path.with_extension("tmp");
    let mut file = fs::File::create(&temp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    match fs::rename(&temp, path) {
        Ok(()) => {}
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::Unsupported | io::ErrorKind::AlreadyExists
            ) && path.exists() =>
        {
            // Keep the previous version recoverable if interrupted between renames.
            if fallback.exists() {
                fs::remove_file(fallback)?;
            }
            fs::rename(path, fallback)?;
            if let Err(error) = fs::rename(&temp, path) {
                let _ = fs::rename(fallback, path);
                return Err(error);
            }
            let _ = fs::remove_file(fallback);
        }
        Err(error) => return Err(error),
    }
    // WASI may not permit directory sync. The file itself was synced before the rename.
    if let Some(parent) = path.parent() {
        let _ = fs::File::open(parent).and_then(|f| f.sync_all());
    }
    Ok(())
}
