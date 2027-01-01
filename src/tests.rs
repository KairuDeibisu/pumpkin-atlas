use super::*;
use crate::{
    commands::tokenize,
    config::Config,
    model::{self as m, Facing, Project, Projects, Region, Status},
    storage::Disk,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
const OWNER: &str = "550e8400-e29b-41d4-a716-446655440000";
const W: &str = "550e8400-e29b-41d4-a716-446655440001";
const W2: &str = "550e8400-e29b-41d4-a716-446655440002";
const T: u64 = 1_800_000_000_000;
static SEQ: AtomicUsize = AtomicUsize::new(0);
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "atlas-tests-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn config() -> Config {
    Config::load(&Scratch::new().0).unwrap()
}
fn project(cfg: &Config) -> Project {
    Project::new(OWNER.into(), "Player".into(), "Station".into(), T, cfg)
}
fn region() -> Region {
    Region::single(W.into(), "world (minecraft:overworld)".into(), (-1, -2))
}

#[test]
fn ids_include_zero_and_allocate_without_collisions_or_infinite_retries() {
    assert_eq!(m::id("a3f9"), Ok(0xA3F9));
    assert_eq!(m::format_id(3), "0003");
    assert!(m::id("abc").is_err());
    assert!(m::id("GGGG").is_err());
    let cfg = config();
    let mut state = Projects::from_rows(BTreeMap::new());
    for _ in 0..65536 {
        let id = state.allocate(0).unwrap();
        assert!(!state.rows.contains_key(&id));
        state.put(id, project(&cfg));
    }
    assert!(state.allocate(0).is_err());
    state.remove(0).unwrap();
    assert_eq!(state.allocate(271), Ok(0));
}

#[test]
fn radius_expansion_directional_shrink_and_relocation_preserve_bounds() {
    assert_eq!(m::chunk_of(-0.1, -16.1), (-1, -2));
    for (yaw, facing) in [
        (0., Facing::South),
        (90., Facing::West),
        (180., Facing::North),
        (-90., Facing::East),
        (45., Facing::West),
        (-45., Facing::South),
    ] {
        assert_eq!(m::direction(yaw), facing);
    }
    let r = region().expand_radius(3, 16).unwrap();
    assert_eq!(r.reaches(), [3; 4]);
    assert_eq!(r.min, (-4, -5));
    assert_eq!(r.max, (2, 1));
    assert_eq!(r.center_blocks(), (-8, -24));
    for (facing, index) in [
        (Facing::West, 0),
        (Facing::East, 1),
        (Facing::North, 2),
        (Facing::South, 3),
    ] {
        let mut expected = r.reaches();
        expected[index] -= 1;
        let shrunk = r.shrink(facing, 1, 16).unwrap();
        assert_eq!(shrunk.reaches(), expected);
        assert!(shrunk.expand_radius(2, 16).is_err());
        assert_eq!(shrunk.expand_radius(3, 16).unwrap(), r);
    }
    let moved = r.relocate(W2.into(), "nether".into(), (21, 10)).unwrap();
    assert_eq!(moved.reaches(), r.reaches());
    assert_eq!(moved.dimensions(), (7, 7));
    assert_ne!(moved.world, r.world);
    assert_eq!(r.expand_radius(16, 16).unwrap().dimensions(), (33, 33));
    assert!(r.expand_radius(0, 16).is_err());
    assert!(r.expand_radius(17, 16).is_err());
    assert!(r.expand_radius(u32::MAX, 16).is_err());
    let reduced = r.shrink(Facing::West, 4, 2).unwrap();
    assert_eq!(reduced.origin.0, reduced.min.0);
    assert_eq!(reduced.center_blocks(), (24, -24));
    assert!(r.shrink(Facing::East, 7, 16).is_err());
    let edge = r
        .relocate(W2.into(), "edge".into(), (i32::MAX / 16 - 3, 0))
        .unwrap();
    assert!(edge.expand_radius(4, 16).is_err());
}

#[test]
fn indexed_distance_matches_brute_force_for_overlapping_and_large_regions() {
    let cfg = config();
    let mut s = Projects::from_rows(BTreeMap::new());
    for id in 0..1600 {
        let mut p = project(&cfg);
        let mut r = Region::single(
            if id % 3 == 0 { W2 } else { W }.into(),
            "world".into(),
            (i32::from(id % 71) - 36, i32::from(id % 91) - 46),
        );
        let size = if id % 200 == 0 { 900 } else { 16 };
        r.min.0 -= size;
        r.min.1 -= size;
        r.max.0 += size;
        r.max.1 += size;
        p.place(r);
        s.put(id, p);
    }
    for world in [W, W2] {
        for loc in [(-66, -3), (0, 0), (70, 65), (800, -750)] {
            for radius in [0, 5, 25, 512] {
                let mut reference: Vec<_> = s
                    .rows
                    .iter()
                    .filter_map(|(id, p)| {
                        let r = p.region().unwrap();
                        let d = r.distance(loc);
                        (r.world == world && d <= radius).then_some((d, *id))
                    })
                    .collect();
                reference.sort_unstable();
                assert_eq!(s.nearby(world, loc, radius), reference);
            }
        }
    }
    let previous = s.remove(0).unwrap().region().unwrap();
    assert!(
        !s.nearby(&previous.world, previous.origin, 0)
            .iter()
            .any(|(_, id)| *id == 0)
    );
}

#[test]
fn expiry_restores_only_automatic_abandonment() {
    let cfg = config();
    let mut p = project(&cfg);
    assert!(!p.placed);
    assert_eq!(p.renew_by, Some(T + cfg.period));
    p.set_status(Status::Building, T, &cfg);
    let end = p.renew_by.unwrap();
    assert!(p.expire(end, &cfg));
    assert!(!p.expire(end + 1, &cfg));
    assert_eq!(p.previous_status, Some(Status::Building));
    p.touch(end + 2, &cfg);
    assert_eq!(p.status, Status::Abandoned);
    p.renew(end + 3, &cfg).unwrap();
    assert_eq!(p.status, Status::Building);
    assert!(p.previous_status.is_none());
    p.set_status(Status::Done, end + 4, &cfg);
    assert!(p.renew_by.is_none());
    assert!(p.renew(end + 5, &cfg).is_err());
    p.set_status(Status::Abandoned, end + 6, &cfg);
    assert!(p.renew(end + 7, &cfg).is_err());
    p.set_status(Status::Planned, end + 8, &cfg);
    assert_eq!(p.renew_by, Some(end + 8 + cfg.period));
}

#[test]
fn storage_refuses_corrupt_or_duplicate_files_preserves_and_recovers_backups() {
    let scratch = Scratch::new();
    let disk = Disk::open(&scratch.0).unwrap();
    assert!(disk.load().unwrap().0.is_empty());
    let mut p = project(&config());
    p.place(region());
    p.voters.insert(OWNER.into());
    disk.save_projects(BTreeMap::from([(0, p.clone())]))
        .unwrap();
    disk.save_projects(BTreeMap::from([(0, p)])).unwrap();
    assert_eq!(
        disk.load().unwrap().0[&0].voters,
        BTreeSet::from([OWNER.into()])
    );
    let file = scratch.0.join("data/projects.json");
    let corrupt = br#"{"schema_version":1,"projects":{"A3F9":null,"A3F9":null}}"#;
    fs::write(&file, corrupt).unwrap();
    assert!(disk.load().is_err());
    assert_eq!(fs::read(&file).unwrap(), corrupt);
    fs::write(&file, br#"{"schema_version":2,"projects":{}}"#).unwrap();
    assert!(disk.load().is_err());
    fs::remove_file(&file).unwrap();
    assert_eq!(disk.load().unwrap().0[&0].title, "Station");
}

#[test]
fn quotes_and_scoreboard_duplicates_overflow_are_preserved() {
    assert_eq!(
        tokenize("modify desc 0000 \"\"").unwrap(),
        ["modify", "desc", "0000", ""]
    );
    assert_eq!(
        tokenize("search \"Central Station\" -p \"User Name\" --page 2").unwrap(),
        [
            "search",
            "Central Station",
            "-p",
            "User Name",
            "--page",
            "2"
        ]
    );
    assert!(tokenize("search \"not closed").is_err());
    let projects = |count| (0..count).map(|id| (id, "🚂".repeat(25), model::Status::Done, false)).collect();
    let rows = sidebar::entries(projects(18));
    assert_eq!(rows.len(), 15);
    assert_eq!(rows[13], "§7+6 more");
    assert!(rows[1..13].iter().all(|row| row.starts_with("§a🚂")));
    assert!(rows.iter().all(|row| row.encode_utf16().count() <= 40));
    assert_eq!(rows.iter().collect::<BTreeSet<_>>().len(), 15);
    assert_eq!(sidebar::entries(projects(13)).len(), 15);
    assert_eq!(sidebar::entries(projects(1)).len(), 3);
    assert!(sidebar::entries(vec![]).is_empty());
    let status = |status| sidebar::entries(vec![(0, "Tower".into(), status, false)])[1].clone();
    assert_eq!(
        [model::Status::Planned, model::Status::Building, model::Status::Done, model::Status::Abandoned].map(status),
        ["§bTower", "§6Tower", "§aTower", "§8Tower"]
    );
}
