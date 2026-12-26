//! What JourneyMap's server side does with the messages of the mod. Nothing here talks to the
//! server: what to send is left in `out`.

use super::{
    options::Target,
    store::{
        DEATH_GROUP, DEFAULT_GROUP, GLOBAL_GROUP, Items, Pending, Record, Settings, Store,
        TEMP_GROUP, check, death_point, fresh_id, group,
    },
    wire::{Reader, nbt, number, text},
};
use crate::players::Rules;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const PROJECTS: &str = "atlas_projects";
/// The start of the ids of projects.
pub const PROJECT: &str = "00000000-0000-4000-8000-00000000";
/// Ticks after entering a world at which to greet a game that did not ask, as it may have been
/// loading and then forgot what it got.
const AGAIN: [u32; 2] = [80, 280];
/// The most to put into one message.
const PART: usize = 500_000;
const PER_PUSH: usize = 4096;

/// What the mod may send. It asks for nothing the server does not name.
const CHANNELS: [&str; 12] = [
    "journeymap:perm_req",
    "journeymap:admin_req",
    "journeymap:admin_save",
    "journeymap:mp_options_req",
    "journeymap:teleport_req",
    "journeymap:waypoint_query",
    "journeymap:waypoint_crud_req",
    "journeymap:waypoint_scope_req",
    "journeymap:waypoint_share_op",
    "journeymap:waypoint_settings_update",
    "journeymap:global_wp_visibility",
    "worldinfo:world_id",
];

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    Send(&'static str, Vec<u8>),
    Chat(String),
    Teleport { dimension: String, to: (f64, f64, f64) },
    /// Whether others see where this player is.
    Visible(bool),
}

/// About the player who sent something.
#[derive(Debug, Clone, Copy)]
pub struct About {
    pub visible: bool,
    pub creative: bool,
    pub alive: bool,
}

/// Whose waypoints a message is about.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Scope {
    Own,
    Everyone,
    Of(String),
}
impl Scope {
    fn new(kind: &str, user: &str) -> Self {
        match kind {
            "GLOBAL" => Self::Everyone,
            "USER" if !user.is_empty() => Self::Of(user.into()),
            _ => Self::Own,
        }
    }
}

/// In the order of `WaypointCrudActionType`.
#[derive(Debug, Clone, Copy)]
enum Action {
    Save,
    Delete,
    SaveGroup,
    DeleteGroup,
    Transfer,
    SaveAll,
}

/// A player whose game uses the server's waypoints.
#[derive(Default)]
struct Viewer {
    world: String,
    dimension: String,
    /// Ticks since entering the world, and whether the game asked for everything since.
    age: Option<u32>,
    asked: bool,
    op: bool,
    /// Whether to show projects.
    projects: bool,
    /// Whether the game looks at the waypoints of everyone, to change them.
    raw: bool,
    /// Whose choice of these waypoints the game shows.
    perspective: String,
    /// The groups and waypoints of everyone that the game has.
    sent: Option<(Items, Items)>,
    told: Option<(u64, bool, String)>,
    greeted: bool,
    /// Whether the game was told that it may only see the waypoints of everyone.
    hidden: bool,
    warned: bool,
}

pub struct Hub {
    pub store: Store,
    viewers: BTreeMap<String, Viewer>,
    projects: Items,
    /// Counts the changes of the settings.
    revision: u64,
    pub out: Vec<(String, What)>,
}

fn guid(item: &Value) -> &str {
    item["guid"].as_str().unwrap_or_default()
}
fn enabled(item: &Value) -> bool {
    item["settings"]["enable"] == true
}
fn list<'a>(out: &mut Vec<u8>, items: impl ExactSizeIterator<Item = &'a Value>) {
    number(out, items.len() as u32);
    items.for_each(|item| nbt(out, item));
}

fn can_teleport(option: &str, allowed: bool) -> bool {
    match option {
        "ALL" | "WAYPOINT_ONLY" | "GLOBAL_ONLY" => true,
        "NONE" => false,
        _ => allowed,
    }
}

fn can_transfer(from: &str, to: &str, groups: &Items) -> bool {
    let locked = |id: &str| {
        id == DEATH_GROUP
            || id != TEMP_GROUP && groups.get(id).is_some_and(|g| g["settings"]["locked"] == true)
    };
    to != from && to != "journeymap_all" && !locked(to) && !locked(from)
}

impl Hub {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            viewers: BTreeMap::new(),
            projects: Items::new(),
            revision: 0,
            out: Vec::new(),
        }
    }
    pub fn connected(&self, id: &str) -> bool {
        self.viewers.contains_key(id)
    }
    fn op(&self, id: &str) -> bool {
        self.viewers.get(id).is_some_and(|viewer| viewer.op)
    }
    fn send(&mut self, id: &str, channel: &'static str, message: Vec<u8>) {
        self.out.push((id.into(), What::Send(channel, message)));
    }
    fn chat(&mut self, id: &str, message: &str) {
        self.out.push((id.into(), What::Chat(message.into())));
    }

    /// For who joined with the mod.
    pub fn join(&mut self, id: &str, name: &str) {
        let known = self.store.shared.players.contains_key(id);
        let settings = self.store.settings(id);
        settings.name = name.into();
        settings.connected = true;
        let viewer = Viewer { perspective: id.into(), ..Viewer::default() };
        self.viewers.entry(id.into()).or_insert(viewer);
        if !known {
            let ops: Vec<_> =
                self.viewers.iter().filter(|(_, v)| v.op).map(|(id, _)| id.clone()).collect();
            ops.iter().for_each(|op| self.send_scopes(op));
        }
    }
    pub fn leave(&mut self, id: &str) {
        if self.viewers.remove(id).is_some() {
            self.store.settings(id).connected = false;
        }
    }
    /// Notes what may have changed about a player.
    pub fn look(&mut self, id: &str, world: &str, dimension: &str, op: bool, projects: bool) {
        if let Some(viewer) = self.viewers.get_mut(id) {
            if viewer.world != world || viewer.dimension != dimension {
                viewer.world = world.into();
                viewer.dimension = dimension.into();
                (viewer.age, viewer.asked) = (None, false);
            }
            viewer.op = op;
            viewer.projects = projects;
        }
    }
    /// Whether this player is in another world than before.
    pub fn moved(&self, id: &str, world: &str, dimension: &str) -> bool {
        self.viewers.get(id).is_some_and(|v| v.world != world || v.dimension != dimension)
    }
    /// Greets who needs it, some ticks later.
    pub fn step(&mut self, ticks: u32) {
        let mut due = Vec::new();
        for (id, viewer) in self.viewers.iter_mut().filter(|(_, v)| !v.world.is_empty()) {
            let old = viewer.age;
            let age = old.map_or(0, |age| age.saturating_add(ticks));
            viewer.age = Some(age);
            let again = |at: &u32| old.is_some_and(|old| old < *at) && age >= *at;
            if old.is_none() || !viewer.asked && AGAIN.iter().any(again) {
                due.push(id.clone());
            }
        }
        due.iter().for_each(|id| self.greet(id));
    }
    pub fn anyone(&self) -> bool {
        !self.viewers.is_empty()
    }
    pub fn idle(&self) -> bool {
        self.viewers.is_empty() && self.out.is_empty() && !self.store.dirty()
    }
    pub fn save(&mut self) {
        let viewers = &self.viewers;
        self.store.save(|id| viewers.contains_key(id));
    }
    /// Of those online, returns whose games use the server's waypoints.
    pub fn resume(&mut self, online: &[String]) -> Vec<String> {
        for (id, settings) in &mut self.store.shared.players {
            settings.connected &= online.contains(id);
        }
        self.store.changed();
        let players = self.store.shared.players.iter();
        players.filter(|(_, s)| s.connected).map(|(id, _)| id.clone()).collect()
    }
    pub fn forget_sent(&mut self, id: &str) {
        if let Some(viewer) = self.viewers.get_mut(id) {
            viewer.sent = None;
        }
    }
    pub fn rules(&self) -> Rules {
        let hide_underground = |(id, s): (&String, &Settings)| {
            (s.hide_underground && self.connected(id)).then(|| id.clone())
        };
        Rules {
            options: self.store.shared.options.clone(),
            ops: self.viewers.iter().filter(|(_, v)| v.op).map(|(id, _)| id.clone()).collect(),
            hide_underground: self.store.shared.players.iter().filter_map(hide_underground).collect(),
        }
    }
    pub fn set_projects(&mut self, projects: Items) {
        self.projects = projects;
    }

    /// Tells the game that there is a server side, after which it moves its own waypoints here.
    /// It may be loading and then forgets this, but says so if it knows what it may send.
    fn greet(&mut self, id: &str) {
        self.send(id, "minecraft:register", CHANNELS.join("\0").into_bytes());
        self.answer(id);
    }
    /// Sends the permissions and all waypoints.
    fn answer(&mut self, id: &str) {
        self.permissions(id);
        self.scope(id, "SELF", "");
        let pending = self.store.record(id).is_ok_and(|record| !record.pending.is_empty());
        if let Some(viewer) = self.viewers.get_mut(id)
            && !std::mem::replace(&mut viewer.greeted, true)
            && pending
        {
            self.notify(id, "", None);
        }
    }
    fn permissions(&mut self, id: &str) {
        let Some(viewer) = self.viewers.get_mut(id) else {
            return;
        };
        viewer.told = Some((self.revision, viewer.op, viewer.dimension.clone()));
        let mut out = vec![42, u8::from(viewer.op)];
        let options = &self.store.shared.options;
        text(&mut out, &options.permissions(&viewer.dimension, viewer.op));
        out.extend([1, 1]); // there is a server side, which has the waypoints
        self.send(id, "journeymap:perm_req", out);
        self.send_scopes(id);
    }
    fn send_scopes(&mut self, id: &str) {
        let op = self.op(id);
        let mut scopes = vec![("SELF", "My Waypoints", "", false)];
        if !self.global_only(id) {
            scopes.push(("PENDING", "Pending Waypoints", id, false));
        }
        if self.manages(id) {
            scopes.push(("GLOBAL", "Global Waypoints", "", true));
        }
        let others = self.store.shared.players.iter().filter(|(other, _)| op && *other != id);
        scopes.extend(others.map(|(id, s)| ("USER", s.name.as_str(), id.as_str(), true)));
        let mut out = Vec::new();
        number(&mut out, scopes.len() as u32);
        for (kind, name, user, admin) in scopes {
            [kind, name, user].iter().for_each(|part| text(&mut out, part));
            out.push(admin.into());
        }
        self.send(id, "journeymap:waypoint_scopes", out);
    }
    fn global_only(&self, id: &str) -> bool {
        let options = &self.store.shared.options;
        self.viewers.get(id).is_some_and(|v| options.global_only(&v.dimension, v.op))
    }
    fn manages(&self, id: &str) -> bool {
        self.op(id) || self.store.shared.options.flag("playersManageGlobalWaypoints")
    }

    /// The groups and waypoints of everyone for a player.
    fn view(&self, viewer: &Viewer) -> (Items, Items) {
        let everyone = &self.store.shared.everyone;
        let settings = self.store.shared.players.get(&viewer.perspective);
        let show = |items: &Items, off: fn(&Settings) -> &BTreeSet<String>| {
            let off = settings.map(off).filter(|_| !viewer.raw);
            let items = items.iter().filter(|(_, item)| viewer.raw || enabled(item));
            let show = |(id, item): (&String, &Value)| {
                let mut item = item.clone();
                if off.is_some_and(|off| off.contains(id)) {
                    item["settings"]["enable"] = false.into();
                }
                (id.clone(), item)
            };
            items.map(show).collect::<Items>()
        };
        let mut groups = everyone.groups.clone();
        let mut waypoints = everyone.waypoints.clone();
        if viewer.projects && !self.projects.is_empty() {
            let name = "Atlas Projects";
            groups.insert(PROJECTS.into(), group(PROJECTS, name, "Changed with /project", true));
            waypoints.extend(self.projects.clone());
        }
        (show(&groups, |s| &s.disabled_groups), show(&waypoints, |s| &s.disabled_waypoints))
    }
    /// Brings all games up to date with the settings and the waypoints of everyone.
    pub fn refresh(&mut self) {
        let ids: Vec<_> = self.viewers.keys().cloned().collect();
        for id in ids {
            let viewer = &self.viewers[&id];
            if !viewer.greeted {
                continue;
            }
            let now = (self.revision, viewer.op, viewer.dimension.clone());
            if viewer.told.as_ref() != Some(&now) {
                self.permissions(&id);
                if self.viewers[&id].hidden != self.global_only(&id) {
                    self.scope(&id, "SELF", "");
                }
            }
            self.sync(&id);
        }
    }
    fn sync(&mut self, id: &str) {
        let Some(viewer) = self.viewers.get(id) else {
            return;
        };
        let (groups, waypoints) = self.view(viewer);
        match &viewer.sent {
            Some((old, had)) if *old == groups => {
                let new = |(id, item): &(&String, &Value)| had.get(*id) != Some(*item);
                let new: Vec<_> =
                    waypoints.iter().filter(new).map(|(_, item)| item.clone()).collect();
                let gone = had.keys().filter(|id| !waypoints.contains_key(*id));
                let gone: Vec<_> = gone.cloned().collect();
                self.push(id, "GLOBAL", "", &new);
                self.push_gone(id, "GLOBAL", "", &gone);
            }
            _ => {
                let waypoints: Vec<_> = waypoints.values().cloned().collect();
                self.send_scope(id, "GLOBAL", "", &groups, &waypoints);
            }
        }
        self.viewers.get_mut(id).expect("seen above").sent = Some((groups, waypoints));
    }
    fn send_scope(&mut self, id: &str, kind: &str, user: &str, groups: &Items, all: &[Value]) {
        let mut out = Vec::new();
        text(&mut out, kind);
        text(&mut out, user);
        list(&mut out, groups.values());
        let mut parts = Vec::new();
        let mut size = out.len();
        let mut count = 0;
        for waypoint in all {
            let start = parts.len();
            nbt(&mut parts, waypoint);
            size += parts.len() - start;
            if size > PART {
                parts.truncate(start);
                break;
            }
            count += 1;
        }
        number(&mut out, count as u32);
        out.extend(parts);
        self.send(id, "journeymap:waypoint_scope_resp", out);
        self.push(id, kind, user, &all[count..]);
    }
    /// Adds or replaces waypoints.
    fn push(&mut self, id: &str, kind: &str, user: &str, waypoints: &[Value]) {
        let mut rest = waypoints;
        while !rest.is_empty() {
            let (mut parts, mut count) = (Vec::new(), 0);
            while count < rest.len().min(PER_PUSH) && parts.len() < PART {
                nbt(&mut parts, &rest[count]);
                count += 1;
            }
            let mut out = vec![0];
            text(&mut out, kind);
            text(&mut out, user);
            number(&mut out, count as u32);
            out.extend(parts);
            number(&mut out, 0);
            self.send(id, "journeymap:waypoint_push", out);
            rest = &rest[count..];
        }
    }
    fn push_gone(&mut self, id: &str, kind: &str, user: &str, gone: &[String]) {
        for gone in gone.chunks(PER_PUSH) {
            let mut out = vec![1];
            text(&mut out, kind);
            text(&mut out, user);
            number(&mut out, 0);
            number(&mut out, gone.len() as u32);
            gone.iter().for_each(|id| text(&mut out, id));
            self.send(id, "journeymap:waypoint_push", out);
        }
    }
    fn notify(&mut self, id: &str, sender: &str, waypoint: Option<&Value>) {
        let mut out = Vec::new();
        text(&mut out, sender);
        out.push(waypoint.is_some().into());
        if let Some(waypoint) = waypoint {
            nbt(&mut out, waypoint);
        }
        self.send(id, "journeymap:waypoint_notification", out);
    }

    /// Sends the waypoints that a game asks for, with those of everyone where it needs them.
    fn scope(&mut self, id: &str, kind: &str, user: &str) {
        let scope = Scope::new(kind, user);
        let allowed = match &scope {
            Scope::Own => true,
            Scope::Everyone => self.manages(id),
            Scope::Of(_) => self.op(id),
        };
        if !allowed || !self.connected(id) {
            return self.send_scope(id, kind, user, &Items::new(), &[]);
        }
        let viewer = self.viewers.get_mut(id).expect("connected");
        viewer.raw = scope == Scope::Everyone;
        if viewer.raw || kind == "SELF" {
            viewer.perspective = id.into();
        }
        if let Scope::Of(user) = &scope {
            viewer.perspective = user.clone();
        }
        if kind != "PENDING" {
            viewer.sent = None;
        }
        if scope == Scope::Everyone {
            return self.sync(id);
        }
        let owner = if let Scope::Of(user) = &scope { user } else { id };
        let hidden = kind == "SELF" && self.global_only(id);
        if kind == "SELF" {
            self.viewers.get_mut(id).expect("connected").hidden = hidden;
        }
        let (groups, waypoints): (Items, Vec<Value>) = match self.store.record(owner) {
            Ok(_) if hidden => Default::default(),
            Ok(record) if kind == "PENDING" => {
                let show = |pending: &Pending| {
                    let mut waypoint = pending.waypoint.clone();
                    waypoint["pendingFrom"] = pending.from_name.clone().into();
                    waypoint["pendingFromUuid"] = pending.from.clone().into();
                    waypoint
                };
                (Items::new(), record.pending.values().map(show).collect())
            }
            Ok(record) => (record.groups.clone(), record.waypoints.values().cloned().collect()),
            Err(_) => {
                self.warn(id, "The waypoints cannot be read. Please tell an administrator.");
                Default::default()
            }
        };
        self.send_scope(id, kind, user, &groups, &waypoints);
        if kind != "PENDING" {
            self.sync(id);
        }
    }
    /// Says it once, as many messages may fail for the same reason.
    fn warn(&mut self, id: &str, message: &str) {
        if let Some(viewer) = self.viewers.get_mut(id)
            && !std::mem::replace(&mut viewer.warned, true)
        {
            self.chat(id, message);
        }
    }

    /// Handles a message of the mod. Those that are too short or wrong are ignored.
    pub fn receive(&mut self, id: &str, channel: &str, data: &[u8], about: About) {
        if !self.connected(id) {
            return;
        }
        let mut r = Reader(data);
        let handled = match channel.strip_prefix("journeymap:").unwrap_or(channel) {
            "perm_req" => {
                self.viewers.get_mut(id).expect("connected").asked = true;
                self.answer(id);
                Some(())
            }
            "worldinfo:world_id" => {
                self.world_id(id);
                Some(())
            }
            "admin_req" => self.show_options(id, &mut r),
            "admin_save" => self.save_options(id, &mut r),
            "mp_options_req" => self.own_options(id, &mut r, about),
            "teleport_req" => self.teleport(id, &mut r, about),
            "waypoint_query" => match r.number() {
                Some(0) => {
                    self.show_settings(id);
                    Some(())
                }
                Some(1) => {
                    self.share_targets(id);
                    Some(())
                }
                _ => None,
            },
            "waypoint_scope_req" => r.text().zip(r.text()).map(|(kind, user)| {
                self.scope(id, &kind, &user);
            }),
            "waypoint_crud_req" => self.crud(id, &mut r),
            "waypoint_share_op" => self.share(id, &mut r),
            "waypoint_settings_update" => r.flag().zip(r.flag()).map(|(accept, notify)| {
                let settings = self.store.settings(id);
                (settings.accept_shares, settings.notify) = (accept, notify);
                self.show_settings(id);
            }),
            "global_wp_visibility" => self.visibility(id, &mut r),
            _ => Some(()),
        };
        if handled.is_none() {
            tracing::debug!("Atlas: {channel} from {id} cannot be read");
        }
    }

    fn world_id(&mut self, id: &str) {
        if !self.store.shared.options.flag("useWorldId") {
            return;
        }
        if self.store.shared.world_id.is_none() {
            self.store.shared.world_id = Some(fresh_id());
            self.store.changed();
        }
        let mut out = vec![0, 42];
        text(&mut out, self.store.shared.world_id.as_deref().unwrap_or_default());
        self.send(id, "worldinfo:world_id", out);
    }

    fn show_options(&mut self, id: &str, r: &mut Reader) -> Option<()> {
        r.byte()?;
        let (kind, dimension) = (r.int()?, r.text()?);
        if !self.op(id) && !self.store.shared.options.flag("viewOnlyServerProperties") {
            self.refuse_options(id);
            return Some(());
        }
        let Some(target) = Target::new(kind, &dimension) else {
            return Some(());
        };
        let mut out = vec![42];
        out.extend(kind.to_be_bytes());
        text(&mut out, &dimension);
        text(&mut out, &self.store.shared.options.show(target));
        self.send(id, "journeymap:admin_req", out);
        Some(())
    }
    fn refuse_options(&mut self, id: &str) {
        self.chat(id, "You do not have permission to modify Journeymap's server options!");
    }
    fn save_options(&mut self, id: &str, r: &mut Reader) -> Option<()> {
        r.byte()?;
        let (kind, dimension, json) = (r.int()?, r.text()?, r.text()?);
        if !self.op(id) {
            self.refuse_options(id);
            return Some(());
        }
        let target = Target::new(kind, &dimension)?;
        match self.store.shared.options.save(target, &json) {
            Ok(false) => {}
            Ok(true) => {
                let name = &self.store.shared.players[id].name;
                tracing::info!("Atlas: {name} changed JourneyMap's settings ({target:?})");
                self.store.changed();
                self.revision += 1;
                self.refresh();
            }
            Err(e) => self.chat(id, &format!("JourneyMap's settings were not saved: {e}.")),
        }
        Some(())
    }
    fn own_options(&mut self, id: &str, r: &mut Reader, about: About) -> Option<()> {
        if !self.store.shared.options.allows("allowMultiplayerSettings", self.op(id)) {
            return Some(());
        }
        r.byte();
        let json = r.text().unwrap_or_default();
        if json.is_empty() {
            let mut options = Map::new();
            // Atlas has no overlay of loaded chunks.
            for kind in ["Entity", "Block", "Full", "Inaccessible"] {
                options.insert(format!("loadedChunks{kind}"), "false".into());
            }
            let hide = self.store.shared.players[id].hide_underground;
            options.insert("visible".into(), about.visible.to_string().into());
            options.insert("hideSelfUnderground".into(), hide.to_string().into());
            let mut out = vec![42];
            text(&mut out, &Value::Object(options).to_string());
            self.send(id, "journeymap:mp_options_req", out);
            return Some(());
        }
        let options: Map<String, Value> = serde_json::from_str(&json).ok()?;
        let flag = |name: &str| match options.get(name)? {
            Value::Bool(value) => Some(*value),
            value => value.as_str()?.parse().ok(),
        };
        if let Some(hide) = flag("hideSelfUnderground") {
            self.store.settings(id).hide_underground = hide;
        }
        if let Some(visible) = flag("visible").filter(|visible| *visible != about.visible) {
            self.out.push((id.into(), What::Visible(visible)));
        }
        Some(())
    }

    /// As `PacketHandler.handleTeleportPacket` and `JourneyMapTeleport.attemptTeleport`.
    fn teleport(&mut self, id: &str, r: &mut Reader, about: About) -> Option<()> {
        let to = (r.double()?, r.double()?, r.double()?);
        let mut dimension = r.text()?;
        let waypoint = if r.flag()? { Some(r.text()?) } else { None };
        let limit = |value: f64, most: f64| value.is_finite() && value.abs() <= most;
        (limit(to.0, 3e7) && limit(to.1, 1e5) && limit(to.2, 3e7)).then_some(())?;

        let viewer = &self.viewers[id];
        let options = &self.store.shared.options;
        let (op, here) = (viewer.op, viewer.dimension.clone());
        let free = op || about.creative;
        let option = options.at(&here, "teleport");
        if !can_teleport(&option, free) {
            return Some(());
        }
        if let Some(waypoint) = waypoint {
            let everyone = self.store.shared.everyone.waypoints.get(&waypoint);
            let everyone =
                everyone.or_else(|| self.projects.get(&waypoint).filter(|_| viewer.projects));
            let own = everyone.is_none();
            let everyone = everyone.cloned();
            if own && option == "GLOBAL_ONLY" && !op {
                return Some(());
            }
            let waypoint = match everyone {
                Some(waypoint) => waypoint,
                None => self.store.record(id).ok()?.waypoints.get(&waypoint)?.clone(),
            };
            let first = waypoint["dimensions"][0].as_str();
            dimension = waypoint["pos"]["dimension"].as_str().or(first)?.into();
        } else if option != "ALL" && !free {
            return Some(());
        }
        let options = &self.store.shared.options;
        let there = options.at(&dimension, "teleport");
        let message = if option == "NONE" || there == "NONE" {
            "Server has disabled JourneyMap teleport usage."
        } else if !free && !(can_teleport(&option, op) && can_teleport(&there, op)) {
            "Server has disabled JourneyMap teleport usage for your current or destination dimension."
        } else if !about.alive {
            "Cannot teleport when dead."
        } else if dimension != here && !op && !options.flag("crossDimTeleport") {
            "Server disabled cross dimension teleport."
        } else {
            self.out.push((id.into(), What::Teleport { dimension, to }));
            return Some(());
        };
        self.chat(id, message);
        Some(())
    }

    fn crud(&mut self, id: &str, r: &mut Reader) -> Option<()> {
        let mut saved = Vec::new();
        let mut names = (String::new(), String::new());
        let mut with_waypoints = false;
        let action = match r.number()? {
            0 => Action::Save,
            1 => Action::Delete,
            2 => Action::SaveGroup,
            3 => Action::DeleteGroup,
            4 => Action::Transfer,
            5 => Action::SaveAll,
            _ => return None,
        };
        match action {
            Action::Save | Action::SaveGroup => saved.push(r.nbt()?),
            Action::SaveAll => {
                let count = r.number()? as usize;
                (count <= r.0.len()).then_some(())?;
                saved = (0..count).map(|_| r.nbt()).collect::<Option<_>>()?;
            }
            Action::Delete => names.0 = r.text()?,
            Action::DeleteGroup => (names.0, with_waypoints) = (r.text()?, r.flag()?),
            Action::Transfer => names = (r.text()?, r.text()?),
        }
        let (kind, user) = (r.text()?, r.text()?);
        let scope = Scope::new(&kind, &user);
        let saves = matches!(action, Action::Save | Action::SaveGroup | Action::SaveAll);
        if kind == "SELF" && self.global_only(id) {
            // The game keeps no copy of what it moves here, so this is not lost.
            if saves {
                let record = self.store.edit(id).ok()?;
                for item in saved {
                    let _ = record.put(matches!(action, Action::SaveGroup), item);
                }
            }
            return Some(());
        }
        let result = self.change(id, &scope, action, &mut saved, &names, with_waypoints);
        let error = result.err();
        self.result(id, action, &kind, &names.0, &saved, error.as_deref());
        if let Some(error) = error {
            tracing::debug!("Atlas: {action:?} of a waypoint from {id} failed: {error}");
            if scope == Scope::Own {
                self.warn(id, &format!("A waypoint was not saved. {error}"));
            } else {
                self.chat(id, &format!("The waypoint was not changed. {error}"));
                self.scope(id, &kind, &user);
            }
            return Some(());
        }
        let group = matches!(action, Action::SaveGroup | Action::DeleteGroup);
        let gone = matches!(action, Action::Delete).then(|| vec![names.0.clone()]);
        match &scope {
            Scope::Everyone => self.refresh(),
            Scope::Of(user) if group => {
                self.scope(id, "USER", user);
                if self.connected(user) {
                    self.scope(user, "SELF", "");
                }
            }
            Scope::Of(_) | Scope::Own => {
                let changed: Vec<_> = match action {
                    Action::Save | Action::SaveAll => saved,
                    Action::Transfer => {
                        let owner = if let Scope::Of(user) = &scope { user } else { id };
                        let record = self.store.record(owner).ok()?;
                        record.waypoints.get(&names.0).cloned().into_iter().collect()
                    }
                    _ => vec![],
                };
                let mut to = vec![(id.to_owned(), kind.as_str(), user.as_str())];
                if let Scope::Of(user) = &scope
                    && self.connected(user)
                {
                    to.push((user.clone(), "SELF", ""));
                } else if scope == Scope::Own {
                    to[0] = (id.into(), "SELF", "");
                }
                for (id, kind, user) in to {
                    self.push(&id, kind, user, &changed);
                    if let Some(gone) = &gone {
                        self.push_gone(&id, kind, user, gone);
                    }
                }
            }
        }
        Some(())
    }
    /// Makes the change. Of several waypoints, `saved` keeps those that could be saved.
    fn change(
        &mut self,
        id: &str,
        scope: &Scope,
        action: Action,
        saved: &mut Vec<Value>,
        (name, target): &(String, String),
        with_waypoints: bool,
    ) -> Result<(), String> {
        let everyone = *scope == Scope::Everyone;
        let record: &mut Record = match scope {
            Scope::Own => self.store.edit(id)?,
            Scope::Of(user) if self.op(id) => self.store.edit(user)?,
            Scope::Everyone if self.manages(id) => {
                self.store.changed();
                &mut self.store.shared.everyone
            }
            _ => return Err("You do not have permission.".into()),
        };
        let project = |id: &str| id == PROJECTS || id.starts_with(PROJECT);
        if everyone && (project(name) || saved.iter().any(|item| project(guid(item)))) {
            return Err("Projects are changed with /project.".into());
        }
        let default = if everyone { GLOBAL_GROUP } else { DEFAULT_GROUP };
        match action {
            Action::Save => record.put(false, saved[0].clone())?,
            Action::SaveGroup => record.put(true, saved[0].clone())?,
            Action::SaveAll => {
                let mut error = Err("There are none.".into());
                saved.retain(|item| match record.put(false, item.clone()) {
                    Ok(()) => true,
                    Err(e) => {
                        error = Err(e);
                        false
                    }
                });
                if saved.is_empty() {
                    return error;
                }
            }
            Action::Delete => {
                record.waypoints.remove(name);
            }
            Action::DeleteGroup => {
                let kept = everyone && name == GLOBAL_GROUP;
                if !kept {
                    record.groups.remove(name);
                }
                if with_waypoints || kept {
                    record.waypoints.retain(|_, waypoint| waypoint["groupId"] != **name);
                } else if everyone {
                    let of = record.waypoints.values_mut().filter(|w| w["groupId"] == **name);
                    of.for_each(|waypoint| waypoint["groupId"] = default.into());
                }
            }
            Action::Transfer => {
                if let Some(waypoint) = record.waypoints.get_mut(name) {
                    let from = waypoint["groupId"].as_str().unwrap_or_default();
                    if project(target) || !can_transfer(from, target, &record.groups) {
                        let error = "Cannot transfer a waypoint into or out of a locked group.";
                        return Err(error.into());
                    }
                    waypoint["groupId"] = target.as_str().into();
                }
            }
        }
        Ok(())
    }
    fn result(
        &mut self,
        id: &str,
        action: Action,
        scope: &str,
        name: &str,
        saved: &[Value],
        error: Option<&str>,
    ) {
        let mut out = Vec::new();
        let start = |out: &mut Vec<u8>, kind: u32| {
            number(out, kind);
            number(out, action as u32);
        };
        if let Some(error) = error {
            start(&mut out, 2);
            text(&mut out, error);
        } else if matches!(action, Action::Save | Action::SaveGroup | Action::SaveAll) {
            start(&mut out, 0);
            match (action, saved) {
                (Action::Save | Action::SaveGroup, [item]) => nbt(&mut out, item),
                _ => nbt(&mut out, &Value::Object(Map::new())),
            }
        } else {
            start(&mut out, 1);
            text(&mut out, name);
        }
        text(&mut out, scope);
        self.send(id, "journeymap:waypoint_crud_resp", out);
    }

    /// Turns a waypoint of everyone on or off for one player.
    fn visibility(&mut self, id: &str, r: &mut Reader) -> Option<()> {
        let (item, is_group, off, user) = (r.text()?, r.flag()?, r.flag()?, r.text()?);
        let everyone = &self.store.shared.everyone;
        let known = |item: &str| match is_group {
            true => everyone.groups.contains_key(item) || item == PROJECTS,
            false => everyone.waypoints.contains_key(item) || self.projects.contains_key(item),
        };
        let target = if user.is_empty() { id } else { user.as_str() };
        if !known(&item) || target != id && !self.op(id) {
            return Some(());
        }
        let settings = self.store.shared.players.get_mut(target)?;
        let list = match is_group {
            true => &mut settings.disabled_groups,
            false => &mut settings.disabled_waypoints,
        };
        list.retain(|item| known(item));
        if off {
            list.insert(item);
        } else {
            list.remove(&item);
        }
        self.store.changed();
        if let Some(viewer) = self.viewers.get_mut(id).filter(|_| target != id) {
            viewer.perspective = target.into();
        }
        self.refresh();
        Some(())
    }

    fn show_settings(&mut self, id: &str) {
        let players = &self.store.shared.players;
        let settings = &players[id];
        let mut out = vec![settings.accept_shares.into(), settings.notify.into()];
        out.extend((settings.blocked.len() as i32).to_be_bytes());
        for blocked in &settings.blocked {
            text(&mut out, blocked);
            text(&mut out, players.get(blocked).map_or(blocked, |s| &s.name));
        }
        self.send(id, "journeymap:waypoint_settings_resp", out);
    }
    fn share_targets(&mut self, id: &str) {
        let mut out = Vec::new();
        let players = &self.store.shared.players;
        out.extend((players.len() as i32 - 1).to_be_bytes());
        for (other, settings) in players.iter().filter(|(other, _)| *other != id) {
            text(&mut out, other);
            text(&mut out, &settings.name);
            out.push((settings.accept_shares && !settings.blocked.contains(id)).into());
        }
        self.send(id, "journeymap:waypoint_share_targets_resp", out);
    }
    fn share(&mut self, id: &str, r: &mut Reader) -> Option<()> {
        match r.number()? {
            0 => {
                let waypoints = r.list(Reader::nbt)?;
                let (targets, all) = (r.list(Reader::text)?, r.flag()?);
                self.offer(id, &waypoints, &targets, all);
            }
            kind @ (1 | 2) => {
                let ids = r.list(Reader::text)?;
                let record = self.store.edit(id).ok()?;
                let mut full = false;
                for pending in &ids {
                    let Some(mut offer) = record.pending.get(pending).cloned() else {
                        continue;
                    };
                    if kind == 1 {
                        let own = [DEFAULT_GROUP, DEATH_GROUP, TEMP_GROUP];
                        let group = offer.waypoint["groupId"].as_str().unwrap_or_default();
                        if !record.groups.contains_key(group) && !own.contains(&group) {
                            offer.waypoint["groupId"] = DEFAULT_GROUP.into();
                        }
                        if record.put(false, offer.waypoint).is_err() {
                            full = true;
                            continue;
                        }
                    }
                    record.pending.remove(pending);
                }
                if full {
                    self.chat(id, "There are too many waypoints.");
                }
                self.scope(id, "SELF", "");
                self.scope(id, "PENDING", id);
            }
            kind @ (3 | 4) => {
                let other = r.text()?;
                crate::model::valid_uuid(&other).then_some(())?;
                if kind == 3 {
                    self.store.settings(id).blocked.insert(other.clone());
                    self.store.edit(id).ok()?.pending.retain(|_, offer| offer.from != other);
                } else {
                    self.store.settings(id).blocked.remove(&other);
                }
                self.scope(id, "PENDING", id);
            }
            _ => return None,
        }
        Some(())
    }
    fn offer(&mut self, id: &str, waypoints: &[Value], targets: &[String], all: bool) {
        let players = &self.store.shared.players;
        let from_name = players[id].name.clone();
        let accepts = |(other, settings): &(&String, &Settings)| {
            *other != id
                && (all || targets.contains(other))
                && settings.accept_shares
                && !settings.blocked.contains(id)
        };
        let targets: Vec<_> =
            players.iter().filter(accepts).map(|(id, s)| (id.clone(), s.notify)).collect();
        let waypoints: Vec<_> = waypoints.iter().filter(|w| check(false, w).is_ok()).collect();
        for (target, notify) in targets {
            let Ok(record) = self.store.edit(&target) else {
                continue;
            };
            let mut reached = false;
            for waypoint in &waypoints {
                let pending = Pending {
                    waypoint: (*waypoint).clone(),
                    from: id.into(),
                    from_name: from_name.clone(),
                };
                reached |= record.offer(guid(waypoint), pending);
            }
            if reached && self.connected(&target) {
                let single = if let [one] = waypoints[..] { Some(one) } else { None };
                self.notify(&target, if notify { &from_name } else { "" }, single);
                self.scope(&target, "PENDING", &target);
            }
        }
    }

    /// Marks where a player died, which the mod leaves to the server.
    pub fn died(&mut self, id: &str, dimension: &str, at: (i32, i32, i32)) {
        if !self.connected(id) || !self.store.shared.options.flag("allowDeathPoints") {
            return;
        }
        let waypoint = death_point(dimension, at);
        let saved = self.store.edit(id).and_then(|record| record.put(false, waypoint.clone()));
        match saved {
            Ok(()) if self.global_only(id) => {}
            Ok(()) => self.push(id, "SELF", "", &[waypoint]),
            Err(e) => self.warn(id, &format!("The place of your death was not saved. {e}")),
        }
    }
}

#[cfg(test)]
mod tests;
