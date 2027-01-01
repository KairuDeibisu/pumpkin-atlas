use crate::config::Config;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const DAY: u64 = 86_400_000;
pub type Chunk = (i32, i32);
pub const ID_COUNT: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Status {
    Planned,
    Building,
    Done,
    Abandoned,
}
impl Status {
    pub const VALUES: [&'static str; 4] = ["planned", "building", "done", "abandoned"];
    pub fn parse(input: &str) -> Result<Self, String> {
        match input.to_ascii_lowercase().as_str() {
            "planned" => Ok(Self::Planned),
            "building" => Ok(Self::Building),
            "done" => Ok(Self::Done),
            "abandoned" => Ok(Self::Abandoned),
            _ => Err("Status must be planned, building, done, or abandoned.".into()),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Planned => "PLANNED",
            Self::Building => "BUILDING",
            Self::Done => "DONE",
            Self::Abandoned => "ABANDONED",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    pub world: String,
    pub name: String,
    pub origin: Chunk,
    pub min: Chunk,
    pub max: Chunk,
}
impl Region {
    pub fn single(world: String, name: String, at: Chunk) -> Self {
        Self {
            world,
            name,
            origin: at,
            min: at,
            max: at,
        }
    }
    pub fn distance(&self, (x, z): Chunk) -> i64 {
        let (x, z) = (i64::from(x), i64::from(z));
        (i64::from(self.min.0) - x)
            .max(0)
            .max(x - i64::from(self.max.0))
            .max(
                (i64::from(self.min.1) - z)
                    .max(0)
                    .max(z - i64::from(self.max.1)),
            )
    }
    pub fn dimensions(&self) -> (u64, u64) {
        (
            (i64::from(self.max.0) - i64::from(self.min.0) + 1) as u64,
            (i64::from(self.max.1) - i64::from(self.min.1) + 1) as u64,
        )
    }
    pub fn reaches(&self) -> [i64; 4] {
        [
            i64::from(self.origin.0) - i64::from(self.min.0),
            i64::from(self.max.0) - i64::from(self.origin.0),
            i64::from(self.origin.1) - i64::from(self.min.1),
            i64::from(self.max.1) - i64::from(self.origin.1),
        ]
    }
    pub fn relocate(&self, world: String, name: String, origin: Chunk) -> Result<Self, String> {
        let [w, e, n, s] = self.reaches();
        Ok(Self {
            world,
            name,
            origin,
            min: (
                checked(i64::from(origin.0) - w)?,
                checked(i64::from(origin.1) - n)?,
            ),
            max: (
                checked(i64::from(origin.0) + e)?,
                checked(i64::from(origin.1) + s)?,
            ),
        })
    }
    pub fn center_blocks(&self) -> (i64, i64) {
        let center = |min, max| (i64::from(min) + i64::from(max) + 1) * 8;
        (
            center(self.min.0, self.max.0),
            center(self.min.1, self.max.1),
        )
    }
    /// The same size around another chunk. With an even size the middle is at the edge of it.
    pub fn recenter(&self, world: String, name: String, at: Chunk) -> Result<Self, String> {
        let (width, length) = self.dimensions();
        let side = |at: i32, size: u64| {
            let size = size as i64;
            let min = i64::from(at) - (size - 1) / 2;
            Ok::<_, String>((checked(min)?, checked(min + size - 1)?))
        };
        let (x, z) = (side(at.0, width)?, side(at.1, length)?);
        Ok(Self {
            world,
            name,
            origin: at,
            min: (x.0, z.0),
            max: (x.1, z.1),
        })
    }
    pub fn expand_radius(&self, radius: u32, cap: i64) -> Result<Self, String> {
        let radius = i64::from(radius);
        if radius == 0 || radius > cap {
            return Err(format!("Enter a chunk radius from 1 to {cap}."));
        }
        if self.reaches().into_iter().any(|reach| reach > radius) {
            return Err("That radius would remove chunks from the project.".into());
        }
        let (x, z) = (i64::from(self.origin.0), i64::from(self.origin.1));
        Ok(Self {
            min: (checked(x - radius)?, checked(z - radius)?),
            max: (checked(x + radius)?, checked(z + radius)?),
            ..self.clone()
        })
    }
    pub fn shrink(&self, facing: Facing, amount: u32, cap: i64) -> Result<Self, String> {
        if amount == 0 {
            return Err("Enter a positive number of chunks.".into());
        }
        let delta = i64::from(amount);
        let mut next = self.clone();
        match facing {
            Facing::North => next.min.1 = checked(i64::from(self.min.1) + delta)?,
            Facing::South => next.max.1 = checked(i64::from(self.max.1) - delta)?,
            Facing::East => next.max.0 = checked(i64::from(self.max.0) - delta)?,
            Facing::West => next.min.0 = checked(i64::from(self.min.0) + delta)?,
        }
        if next.min.0 > next.max.0 || next.min.1 > next.max.1 {
            return Err("Width and length must both remain at least one chunk.".into());
        }
        next.origin = (
            self.origin.0.clamp(next.min.0, next.max.0),
            self.origin.1.clamp(next.min.1, next.max.1),
        );
        let invalid = next
            .reaches()
            .into_iter()
            .zip(self.reaches())
            .any(|(new, old)| new > cap && new > old);
        if invalid {
            return Err(format!(
                "That resize would exceed the {cap}-chunk radius limit."
            ));
        }
        Ok(next)
    }
}
const MIN_CHUNK: i32 = i32::MIN / 16;
const MAX_CHUNK: i32 = i32::MAX / 16;
fn checked(n: i64) -> Result<i32, String> {
    if (i64::from(MIN_CHUNK)..=i64::from(MAX_CHUNK)).contains(&n) {
        Ok(n as i32)
    } else {
        Err("Chunk coordinates are out of range.".into())
    }
}
pub fn chunk_of(x: f64, z: f64) -> Chunk {
    (
        (x.floor() as i32).div_euclid(16),
        (z.floor() as i32).div_euclid(16),
    )
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Facing {
    North,
    East,
    South,
    West,
}
pub fn direction(yaw: f32) -> Facing {
    [Facing::South, Facing::West, Facing::North, Facing::East]
        [((yaw.rem_euclid(360.0) + 45.0) / 90.0).floor() as usize % 4]
}

pub fn valid_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit() && !b.is_ascii_uppercase()
            }
        })
}
pub fn world_uuid(name: &str, dimension: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"toolbelts-atlas-world-v1\0");
    digest.update(name.as_bytes());
    digest.update(b"\0");
    digest.update(dimension.as_bytes());
    let mut bytes: [u8; 16] = digest.finalize()[..16].try_into().expect("SHA-256 prefix");
    bytes[6] = (bytes[6] & 15) | 0x80;
    bytes[8] = (bytes[8] & 63) | 0x80;
    bytes
        .iter()
        .enumerate()
        .map(|(i, b)| {
            format!(
                "{}{:02x}",
                if [4, 6, 8, 10].contains(&i) { "-" } else { "" },
                b
            )
        })
        .collect()
}

pub fn id(input: &str) -> Result<u16, String> {
    if input.len() != 4 || !input.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Project IDs have exactly four hexadecimal characters.".into());
    }
    u16::from_str_radix(input, 16).map_err(|_| "Invalid project ID.".into())
}
pub fn format_id(id: u16) -> String {
    format!("{id:04X}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub owner_uuid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
    pub title: String,
    pub description: String,
    pub status: Status,
    pub previous_status: Option<Status>,
    pub placed: bool,
    pub world: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world_name: Option<String>,
    pub origin_chunk_x: Option<i32>,
    pub origin_chunk_z: Option<i32>,
    pub min_chunk_x: Option<i32>,
    pub max_chunk_x: Option<i32>,
    pub min_chunk_z: Option<i32>,
    pub max_chunk_z: Option<i32>,
    pub created: u64,
    pub updated: u64,
    pub renewed: u64,
    pub renew_by: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub voters: BTreeSet<String>,
    /// Always listed first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
}
impl Project {
    pub fn new(owner: String, name: String, title: String, now: u64, cfg: &Config) -> Self {
        let mut p = Self {
            owner_uuid: owner,
            owner_name: Some(name),
            title,
            description: String::new(),
            status: Status::Planned,
            previous_status: None,
            placed: false,
            world: None,
            world_name: None,
            origin_chunk_x: None,
            origin_chunk_z: None,
            min_chunk_x: None,
            max_chunk_x: None,
            min_chunk_z: None,
            max_chunk_z: None,
            created: now,
            updated: now,
            renewed: now,
            renew_by: None,
            voters: BTreeSet::new(),
            pinned: false,
        };
        p.set_deadline(now, cfg);
        p
    }
    pub fn region(&self) -> Option<Region> {
        if !self.placed {
            return None;
        }
        Some(Region {
            world: self.world.clone()?,
            name: self.world_name.clone().unwrap_or_default(),
            origin: (self.origin_chunk_x?, self.origin_chunk_z?),
            min: (self.min_chunk_x?, self.min_chunk_z?),
            max: (self.max_chunk_x?, self.max_chunk_z?),
        })
    }
    pub fn place(&mut self, r: Region) {
        self.placed = true;
        self.world = Some(r.world);
        self.world_name = Some(r.name);
        (self.origin_chunk_x, self.origin_chunk_z) = (Some(r.origin.0), Some(r.origin.1));
        (self.min_chunk_x, self.min_chunk_z) = (Some(r.min.0), Some(r.min.1));
        (self.max_chunk_x, self.max_chunk_z) = (Some(r.max.0), Some(r.max.1));
    }
    pub fn validate(&self) -> Result<(), String> {
        if !valid_uuid(&self.owner_uuid) || self.voters.iter().any(|id| !valid_uuid(id)) {
            return Err("invalid owner or voter UUID".into());
        }
        if self.title.trim().is_empty()
            || self.title.chars().count() > 4096
            || self.description.chars().count() > 65536
            || self.title.chars().any(char::is_control)
            || self
                .description
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t')
        {
            return Err("invalid title or description".into());
        }
        if self.created == 0
            || self.updated < self.created
            || self.renewed < self.created
            || self.renewed > self.updated
            || self.updated > 253_402_300_799_999
            || self
                .renew_by
                .is_some_and(|t| t < self.renewed || t > 253_402_300_799_999)
        {
            return Err("invalid timestamps".into());
        }
        if self.previous_status.is_some_and(|s| {
            self.status != Status::Abandoned || matches!(s, Status::Abandoned | Status::Done)
        }) || self.status == Status::Done && self.renew_by.is_some()
            || self.status == Status::Abandoned
                && self.previous_status.is_none()
                && self.renew_by.is_some()
        {
            return Err("invalid abandonment or renewal state".into());
        }
        let coords = [
            self.origin_chunk_x,
            self.origin_chunk_z,
            self.min_chunk_x,
            self.max_chunk_x,
            self.min_chunk_z,
            self.max_chunk_z,
        ];
        if self.placed {
            let r = self
                .region()
                .ok_or("missing placed world, origin or bounds")?;
            if !valid_uuid(&r.world)
                || coords
                    .iter()
                    .any(|c| c.is_none_or(|n| !(MIN_CHUNK..=MAX_CHUNK).contains(&n)))
                || r.reaches().iter().any(|n| *n < 0)
            {
                return Err("invalid world or chunk bounds".into());
            }
        } else if self.world.is_some()
            || self.world_name.is_some()
            || coords.iter().any(Option::is_some)
        {
            return Err("unplaced project includes a world or coordinates".into());
        }
        Ok(())
    }
    fn set_deadline(&mut self, now: u64, cfg: &Config) {
        self.renew_by = (!cfg.exempt.contains(&self.status) && self.status != Status::Abandoned)
            .then(|| now.saturating_add(cfg.period));
    }
    pub fn touch(&mut self, now: u64, cfg: &Config) {
        self.updated = now.max(self.updated);
        if cfg.auto_renew && self.status != Status::Abandoned && !cfg.exempt.contains(&self.status)
        {
            self.renewed = self.updated;
            self.set_deadline(self.updated, cfg);
        }
    }
    pub fn set_status(&mut self, status: Status, now: u64, cfg: &Config) {
        let needs_deadline = self.status == Status::Abandoned
            || cfg.exempt.contains(&self.status)
            || self.renew_by.is_none();
        self.status = status;
        self.previous_status = None;
        self.updated = now.max(self.updated);
        if status == Status::Abandoned || cfg.exempt.contains(&status) {
            self.renew_by = None;
        } else if needs_deadline || cfg.auto_renew {
            self.renewed = self.updated;
            self.set_deadline(self.updated, cfg);
        }
    }
    pub fn expire(&mut self, now: u64, cfg: &Config) -> bool {
        if self.status != Status::Abandoned
            && !cfg.exempt.contains(&self.status)
            && self.renew_by.is_some_and(|d| d <= now)
        {
            self.previous_status = Some(self.status);
            self.status = Status::Abandoned;
            self.updated = now.max(self.updated);
            true
        } else {
            false
        }
    }
    /// Abandoned because nobody renewed it, not by choice.
    pub fn expired(&self) -> bool {
        self.status == Status::Abandoned && self.previous_status.is_some()
    }
    pub fn renew(&mut self, now: u64, cfg: &Config) -> Result<(), String> {
        self.expire(now, cfg);
        let status = self.previous_status.unwrap_or(self.status);
        if status == Status::Abandoned {
            return Err(
                "Manually abandoned projects must be assigned an active status first.".into(),
            );
        }
        if cfg.exempt.contains(&status) {
            return Err("This project is exempt from renewal.".into());
        }
        self.status = status;
        self.previous_status = None;
        self.updated = now.max(self.updated);
        self.renewed = self.updated;
        self.set_deadline(self.updated, cfg);
        Ok(())
    }
    pub fn reconcile_config(&mut self, now: u64, cfg: &Config) {
        if self.status != Status::Abandoned {
            if cfg.exempt.contains(&self.status) {
                self.renew_by = None;
            } else if self.renew_by.is_none() {
                self.updated = self.updated.max(now);
                self.renewed = self.updated;
                self.set_deadline(self.updated, cfg);
            }
        }
    }
}

// One entry per coarse tile, with an oversized set to bound per-project index memory.
const TILE: i64 = 64;
const TILE_CAP: i64 = 64;
fn tiles(region: &Region) -> ((i64, i64), (i64, i64)) {
    (
        (
            i64::from(region.min.0).div_euclid(TILE),
            i64::from(region.min.1).div_euclid(TILE),
        ),
        (
            i64::from(region.max.0).div_euclid(TILE),
            i64::from(region.max.1).div_euclid(TILE),
        ),
    )
}
#[derive(Default)]
struct Spatial {
    tiles: BTreeMap<(i64, i64), BTreeSet<u16>>,
    large: BTreeSet<u16>,
}
impl Spatial {
    fn update(&mut self, id: u16, r: &Region, add: bool) {
        let ((x, z), (end_x, end_z)) = tiles(r);
        if (end_x - x + 1) * (end_z - z + 1) > TILE_CAP {
            if add {
                self.large.insert(id);
            } else {
                self.large.remove(&id);
            }
        } else {
            for x in x..=end_x {
                for z in z..=end_z {
                    if add {
                        self.tiles.entry((x, z)).or_default().insert(id);
                    } else if let Some(ids) = self.tiles.get_mut(&(x, z)) {
                        ids.remove(&id);
                        if ids.is_empty() {
                            self.tiles.remove(&(x, z));
                        }
                    }
                }
            }
        }
    }
    fn candidates(&self, (x, z): Chunk, r: i64) -> BTreeSet<u16> {
        let mut ids = self.large.clone();
        let (x, z) = (i64::from(x), i64::from(z));
        let (x0, x1) = ((x - r).div_euclid(TILE), (x + r).div_euclid(TILE));
        let (z0, z1) = ((z - r).div_euclid(TILE), (z + r).div_euclid(TILE));
        for x in x0..=x1 {
            for (_, members) in self.tiles.range((x, z0)..=(x, z1)) {
                ids.extend(members);
            }
        }
        ids
    }
}

pub struct Projects {
    pub rows: BTreeMap<u16, Project>,
    pub owners: BTreeMap<String, BTreeSet<u16>>,
    titles: BTreeMap<String, BTreeSet<u16>>,
    worlds: BTreeMap<String, Spatial>,
    deadlines: BTreeSet<(u64, u16)>,
    free: Vec<u16>,
    slots: Vec<usize>,
}
impl Projects {
    pub fn from_rows(rows: BTreeMap<u16, Project>) -> Self {
        let mut this = Self {
            rows: BTreeMap::new(),
            owners: BTreeMap::new(),
            titles: BTreeMap::new(),
            worlds: BTreeMap::new(),
            deadlines: BTreeSet::new(),
            free: (0..=u16::MAX).collect(),
            slots: (0..ID_COUNT).collect(),
        };
        for (id, p) in rows {
            this.put(id, p);
        }
        this
    }
    pub fn allocate(&self, random: u64) -> Result<u16, String> {
        if self.free.is_empty() {
            return Err("All 65,536 project IDs are in use.".into());
        }
        Ok(self.free[(random % self.free.len() as u64) as usize])
    }
    pub fn check_title(&self, title: &str, current: Option<u16>) -> Result<(), String> {
        let taken = self
            .titles
            .get(&title.trim().to_lowercase())
            .is_some_and(|ids| ids.iter().any(|&id| Some(id) != current));
        if taken {
            return Err("That project title is already in use. Choose a unique title.".into());
        }
        Ok(())
    }
    pub fn put(&mut self, id: u16, p: Project) {
        if let Some(old) = self.rows.remove(&id) {
            self.index(id, &old, false);
        } else {
            let slot = self.slots[id as usize];
            self.free.swap_remove(slot);
            if let Some(&other) = self.free.get(slot) {
                self.slots[other as usize] = slot;
            }
            self.slots[id as usize] = usize::MAX;
        }
        self.index(id, &p, true);
        self.rows.insert(id, p);
    }
    pub fn remove(&mut self, id: u16) -> Option<Project> {
        let old = self.rows.remove(&id)?;
        self.index(id, &old, false);
        self.slots[id as usize] = self.free.len();
        self.free.push(id);
        Some(old)
    }
    fn index(&mut self, id: u16, p: &Project, add: bool) {
        let title = p.title.trim().to_lowercase();
        if add {
            self.titles.entry(title).or_default().insert(id);
        } else if let Some(ids) = self.titles.get_mut(&title) {
            ids.remove(&id);
            if ids.is_empty() {
                self.titles.remove(&title);
            }
        }
        if add {
            self.owners
                .entry(p.owner_uuid.clone())
                .or_default()
                .insert(id);
        } else if let Some(ids) = self.owners.get_mut(&p.owner_uuid) {
            ids.remove(&id);
            if ids.is_empty() {
                self.owners.remove(&p.owner_uuid);
            }
        }
        if let Some(r) = p.region() {
            let spatial = self.worlds.entry(r.world.clone()).or_default();
            spatial.update(id, &r, add);
            if spatial.tiles.is_empty() && spatial.large.is_empty() {
                self.worlds.remove(&r.world);
            }
        }
        if let Some(d) = p.renew_by.filter(|_| p.status != Status::Abandoned) {
            if add {
                self.deadlines.insert((d, id));
            } else {
                self.deadlines.remove(&(d, id));
            }
        }
    }
    pub fn expire(&mut self, now: u64, cfg: &Config) -> bool {
        let mut changed = false;
        let due: Vec<_> = self.deadlines.range(..=(now, u16::MAX)).copied().collect();
        for (deadline, id) in due {
            self.deadlines.remove(&(deadline, id));
            if let Some(p) = self.rows.get_mut(&id) {
                changed |= p.expire(now, cfg);
            }
        }
        changed
    }
    pub fn nearby(&self, world: &str, chunk: Chunk, radius: i64) -> Vec<(i64, u16)> {
        let Some(index) = self.worlds.get(world) else {
            return vec![];
        };
        let mut matches: Vec<_> = index
            .candidates(chunk, radius)
            .into_iter()
            .filter_map(|id| {
                let r = self.rows.get(&id)?.region()?;
                let d = r.distance(chunk);
                (d <= radius).then_some((d, id))
            })
            .collect();
        matches.sort_unstable();
        matches
    }
}
