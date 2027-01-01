use crate::{
    config::Config,
    model::{Chunk, Projects},
    storage::{Disk, Preference, now},
};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::Mutex,
};

pub static STATE: Mutex<Option<State>> = Mutex::new(None);

pub struct State {
    pub config: Config,
    pub projects: Projects,
    pub players: BTreeMap<String, Preference>,
    pub positions: HashMap<String, Location>,
    pub confirmations: HashMap<(String, u16), u64>,
    pub cooldowns: HashMap<String, u64>,
    /// The project that an arrow shows to a player.
    pub directions: HashMap<String, u16>,
    pub disks: Disk,
    pub last_check: u64,
    dirty_projects: bool,
    dirty_players: bool,
    pub last_save_error: Option<String>,
}
#[derive(Clone, PartialEq, Eq)]
pub struct Location {
    pub world: String,
    pub name: String,
    pub chunk: Chunk,
}
impl State {
    pub fn open(path: &Path) -> Result<Self, String> {
        let disks = Disk::open(path)?;
        let config = Config::load(path)?;
        let (mut projects, players) = disks.load()?;
        let time = now();
        let mut dirty = false;
        for project in projects.values_mut() {
            let old = project.renew_by;
            project.reconcile_config(time, &config);
            dirty |= old != project.renew_by;
        }
        let mut state = Self {
            config,
            projects: Projects::from_rows(projects),
            players,
            positions: HashMap::new(),
            confirmations: HashMap::new(),
            cooldowns: HashMap::new(),
            directions: HashMap::new(),
            disks,
            last_check: time,
            dirty_projects: dirty,
            dirty_players: false,
            last_save_error: None,
        };
        state.expire(time);
        Ok(state)
    }
    pub fn project_changed(&mut self) {
        self.dirty_projects = true;
    }
    pub fn player_changed(&mut self) {
        self.dirty_players = true;
    }
    pub fn expire(&mut self, time: u64) {
        self.dirty_projects |= self.projects.expire(time, &self.config);
    }
    /// Renews what this player owns, also if it expired. Returns how many were, and were not.
    pub fn renew_owned(&mut self, owner: &str, time: u64) -> (usize, usize) {
        let ids = self.projects.owners.get(owner).cloned().unwrap_or_default();
        let (mut count, mut skipped) = (0, 0);
        for id in ids {
            let mut p = self.projects.rows[&id].clone();
            if p.renew(time, &self.config).is_ok() {
                self.projects.put(id, p);
                self.project_changed();
                count += 1;
            } else {
                skipped += 1;
            }
        }
        (count, skipped)
    }
    pub fn scoreboard(&self, id: &str) -> bool {
        self.players
            .get(id)
            .and_then(|p| p.scoreboard_enabled)
            .unwrap_or(self.config.scoreboard_default)
    }
    pub fn reload(&mut self, cfg: Config) {
        let time = now();
        let mut rows = std::mem::take(&mut self.projects.rows);
        for project in rows.values_mut() {
            project.reconcile_config(time, &cfg);
        }
        self.config = cfg;
        self.projects = Projects::from_rows(rows);
        self.project_changed();
        self.expire(time);
    }
}

pub fn with<T>(f: impl FnOnce(&mut State) -> Result<T, String>) -> Result<T, String> {
    let mut lock = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(lock.as_mut().ok_or("Atlas is unavailable.")?)
}

// WASM/WASI Preview 2 has no filesystem worker API. This serialized scheduled
// writer coalesces mutations, takes owned snapshots, then releases the state lock.
pub fn flush() {
    let Ok((disk, p, u)) = with(|s| {
        Ok((
            s.disks.clone(),
            s.dirty_projects.then(|| s.projects.rows.clone()),
            s.dirty_players.then(|| s.players.clone()),
        ))
    }) else {
        return;
    };
    if p.is_none() && u.is_none() {
        return;
    }
    let projects = p.map(|rows| disk.save_projects(rows));
    let players = u.map(|rows| disk.save_players(rows));
    let _ = with(|s| {
        if projects.as_ref().is_some_and(Result::is_ok) {
            s.dirty_projects = false;
        }
        if players.as_ref().is_some_and(Result::is_ok) {
            s.dirty_players = false;
        }
        let failure = projects
            .and_then(Result::err)
            .or_else(|| players.and_then(Result::err));
        if let Some(error) = &failure {
            if s.last_save_error.as_ref() != Some(error) {
                tracing::error!("Atlas could not save pending changes: {error}. It will retry.");
            }
        }
        s.last_save_error = failure;
        Ok(())
    });
}

impl State {
    pub fn has_dirty(&self) -> bool {
        self.dirty_players || self.dirty_projects
    }
}
