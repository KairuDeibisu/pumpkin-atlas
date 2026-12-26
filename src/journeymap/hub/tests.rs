use super::*;
use crate::journeymap::store::tests::{A, Folder, waypoint};

const B: &str = "550e8400-e29b-41d4-a716-446655440010";
const HERE: &str = "minecraft:overworld";
const ABOUT: About = About { visible: true, creative: false, alive: true };

/// What a game shows, as `ClientPacketHandler` and `WaypointStore` of the mod.
#[derive(Debug, Default)]
struct Game {
    own: Items,
    everyone: Items,
    groups: Vec<String>,
    pending: Items,
    chat: Vec<String>,
    failed: usize,
    messages: Vec<String>,
}

struct Test {
    hub: Hub,
    games: BTreeMap<String, Game>,
    _folder: Folder,
}

impl Test {
    fn new() -> Self {
        let folder = Folder::new();
        let hub = Hub::new(Store::open(&folder.0).unwrap());
        let mut test = Self { hub, games: BTreeMap::new(), _folder: folder };
        test.hub.set_projects([project("04EF")].into());
        test.join(A, "Ann", true);
        test.join(B, "Bob", false);
        test
    }
    fn join(&mut self, id: &str, name: &str, op: bool) {
        self.hub.join(id, name);
        self.hub.look(id, "world", HERE, op, true);
        self.hub.step(5);
        self.deliver();
    }
    fn deliver(&mut self) {
        for (id, what) in std::mem::take(&mut self.hub.out) {
            let game = self.games.entry(id).or_default();
            match what {
                What::Send(channel, data) => game.read(channel, &data),
                What::Chat(text) => game.chat.push(text),
                other => game.messages.push(format!("{other:?}")),
            }
        }
    }
    fn send(&mut self, id: &str, channel: &str, data: &[u8]) -> &mut Game {
        self.hub.receive(id, &format!("journeymap:{channel}"), data, ABOUT);
        self.deliver();
        self.games.get_mut(id).unwrap()
    }
    fn crud(&mut self, id: &str, action: u8, body: &[u8], kind: &str, user: &str) -> &mut Game {
        let mut out = vec![action];
        out.extend(body);
        [kind, user].iter().for_each(|part| text(&mut out, part));
        self.send(id, "waypoint_crud_req", &out)
    }
    fn save(&mut self, id: &str, item: &Value, kind: &str, user: &str) -> &mut Game {
        self.crud(id, 0, &bytes(item), kind, user)
    }
    fn options(&mut self, id: &str, json: &str) {
        let mut out = vec![42, 0, 0, 0, 1];
        text(&mut out, "");
        text(&mut out, json);
        self.send(id, "admin_save", &out);
    }
}

impl Game {
    fn read(&mut self, channel: &str, data: &[u8]) {
        let mut r = Reader(data);
        self.messages.push(channel.split_once(':').unwrap().1.into());
        let many = |r: &mut Reader| {
            let count = r.number().unwrap();
            (0..count).map(|_| r.nbt().unwrap()).map(|w| (guid(&w).into(), w)).collect::<Items>()
        };
        match channel {
            "journeymap:waypoint_scope_resp" => {
                let (kind, _) = (r.text().unwrap(), r.text().unwrap());
                let (groups, waypoints) = (many(&mut r), many(&mut r));
                match kind.as_str() {
                    "GLOBAL" => {
                        self.groups = groups.into_keys().collect();
                        self.everyone = waypoints;
                    }
                    "PENDING" => self.pending = waypoints,
                    _ => {
                        self.everyone.clear();
                        self.own = waypoints;
                    }
                }
            }
            "journeymap:waypoint_push" => {
                let gone = r.number().unwrap() == 1;
                let (kind, _) = (r.text().unwrap(), r.text().unwrap());
                let all = if kind == "GLOBAL" { &mut self.everyone } else { &mut self.own };
                all.extend(many(&mut r));
                let count = r.number().unwrap();
                assert_eq!(gone, count > 0);
                for _ in 0..count {
                    all.remove(&r.text().unwrap());
                }
            }
            "journeymap:waypoint_crud_resp" => {
                self.failed += usize::from(r.number() == Some(2));
                return;
            }
            _ => return,
        }
        assert!(r.0.is_empty(), "{channel} is too long");
    }
}

fn bytes(item: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    nbt(&mut out, item);
    out
}
fn string(value: &str) -> Vec<u8> {
    let mut out = Vec::new();
    text(&mut out, value);
    out
}
fn project(id: &str) -> (String, Value) {
    let id = format!("{PROJECT}{id}");
    (id.clone(), waypoint(&id, PROJECTS))
}
fn keys(items: &Items) -> Vec<&str> {
    items.keys().map(String::as_str).collect()
}

#[test]
fn games_move_their_waypoints_here() {
    let mut t = Test::new();
    let first = t.games[B].messages.clone();
    assert_eq!(first[..2], ["register", "perm_req"]);
    t.crud(B, 2, &bytes(&group("mine", "Mine", "", false)), "SELF", "");
    for i in 0..300 {
        t.save(B, &waypoint(&format!("w{i}"), "mine"), "SELF", "");
    }
    assert_eq!((t.games[B].own.len(), t.games[B].failed), (300, 0));
    // A new world: the game forgets all and asks again.
    t.games.insert(B.into(), Game::default());
    let game = t.send(B, "perm_req", &[]);
    assert_eq!((game.own.len(), game.everyone.len()), (300, 1));
    assert_eq!(game.groups, [PROJECTS, GLOBAL_GROUP]);
    t.crud(B, 1, &string("w7"), "SELF", "");
    let all: Vec<_> = ["a", "b"].iter().flat_map(|id| bytes(&waypoint(id, "mine"))).collect();
    t.crud(B, 5, &[vec![2], all].concat(), "SELF", "");
    let game = t.crud(B, 4, &[string("a"), string(DEFAULT_GROUP)].concat(), "SELF", "");
    assert_eq!((game.own.len(), &game.own["a"]["groupId"]), (301, &DEFAULT_GROUP.into()));
    t.crud(B, 3, &[string("mine"), vec![1]].concat(), "SELF", "");
    assert_eq!(keys(&t.hub.store.record(B).unwrap().waypoints), ["a"]);
    assert!(t.hub.store.record(A).unwrap().waypoints.is_empty());
}

#[test]
fn large_lists_come_in_parts() {
    let mut t = Test::new();
    for i in 0..2000 {
        let mut item = waypoint(&format!("w{i}"), DEFAULT_GROUP);
        item["description"] = "x".repeat(400).into();
        t.hub.store.edit(B).unwrap().put(false, item).unwrap();
    }
    t.games.insert(B.into(), Game::default());
    let mut out = Vec::new();
    ["SELF", ""].iter().for_each(|part| text(&mut out, part));
    t.hub.receive(B, "journeymap:waypoint_scope_req", &out, ABOUT);
    let size = |(_, what): &(String, What)| match what {
        What::Send(_, data) => data.len(),
        _ => 0,
    };
    assert!(t.hub.out.iter().map(size).max().unwrap() < PART + 2000);
    t.deliver();
    assert_eq!(t.games[B].own.len(), 2000);
}

#[test]
fn everyones_waypoints_need_permission() {
    let mut t = Test::new();
    t.save(B, &waypoint("w", GLOBAL_GROUP), "GLOBAL", "");
    assert_eq!(t.games[B].failed, 1);
    assert!(!t.games[A].everyone.contains_key("w"));
    t.save(A, &waypoint("w", GLOBAL_GROUP), "GLOBAL", "");
    assert!(t.games[B].everyone.contains_key("w"));
    let mut off = waypoint("w", GLOBAL_GROUP);
    off["settings"]["enable"] = false.into();
    t.save(A, &off, "GLOBAL", "");
    assert!(!t.games[B].everyone.contains_key("w"));
    let game = t.send(A, "waypoint_scope_req", &[string("GLOBAL"), string("")].concat());
    assert!(game.everyone.contains_key("w"), "to turn it on again");
    // Those of others.
    t.save(B, &waypoint("b", DEFAULT_GROUP), "USER", A);
    assert_eq!(t.games[B].failed, 2);
    t.save(A, &waypoint("b", DEFAULT_GROUP), "USER", B);
    assert!(t.games[B].own.contains_key("b"));
    t.save(A, &waypoint("b", DEFAULT_GROUP), "USER", "../x");
    assert_eq!(t.games[A].failed, 1);
    t.options(B, r#"{"playersManageGlobalWaypoints":"true"}"#);
    assert_eq!(t.games[B].chat.last().unwrap(), "You do not have permission to modify Journeymap's server options!");
    t.options(A, r#"{"playersManageGlobalWaypoints":"true"}"#);
    t.save(B, &waypoint("v", GLOBAL_GROUP), "GLOBAL", "");
    assert!(t.games[A].everyone.contains_key("v"));
}

#[test]
fn projects_are_not_changed_from_the_map() {
    let mut t = Test::new();
    let (id, item) = project("04EF");
    t.save(A, &item, "GLOBAL", "");
    t.crud(A, 1, &string(&id), "GLOBAL", "");
    t.crud(A, 3, &[string(PROJECTS), vec![1]].concat(), "GLOBAL", "");
    t.crud(A, 4, &[string(&id), string(GLOBAL_GROUP)].concat(), "GLOBAL", "");
    assert_eq!((t.games[A].failed, keys(&t.games[A].everyone)), (4, vec![id.as_str()]));
    // But each player may turn one off.
    t.send(B, "global_wp_visibility", &[string(&id), vec![0, 1], string("")].concat());
    assert_eq!(t.games[B].everyone[&id]["settings"]["enable"], false);
    assert_eq!(t.games[A].everyone[&id]["settings"]["enable"], true);
    t.hub.set_projects([project("AAAA")].into());
    t.hub.refresh();
    t.deliver();
    assert_eq!(keys(&t.games[B].everyone), [project("AAAA").0]);
    t.hub.look(B, "world", HERE, false, false);
    t.hub.refresh();
    t.deliver();
    assert!(t.games[B].everyone.is_empty() && t.games[B].groups == [GLOBAL_GROUP]);
}

#[test]
fn sharing() {
    let mut t = Test::new();
    let offer = |id: &str, to: &str| {
        let item = bytes(&waypoint(id, "unknown"));
        [vec![0, 0, 0, 0, 1], item, vec![0, 0, 0, 1], string(to), vec![0]].concat()
    };
    let answer = |kind: u8, id: &str| [vec![kind, 0, 0, 0, 1], string(id)].concat();
    t.send(A, "waypoint_share_op", &offer("one", B));
    t.send(A, "waypoint_share_op", &offer("two", B));
    assert_eq!(keys(&t.games[B].pending), ["one", "two"]);
    assert_eq!(t.games[B].pending["one"]["pendingFrom"], "Ann");
    assert!(t.games[B].messages.contains(&"waypoint_notification".into()));
    let game = t.send(B, "waypoint_share_op", &answer(1, "one"));
    assert_eq!((keys(&game.own), keys(&game.pending)), (vec!["one"], vec!["two"]));
    assert_eq!(game.own["one"]["groupId"], DEFAULT_GROUP);
    assert!(t.send(B, "waypoint_share_op", &answer(2, "two")).pending.is_empty());
    t.send(A, "waypoint_share_op", &offer("three", B));
    assert!(t.send(B, "waypoint_share_op", &[vec![3], string(A)].concat()).pending.is_empty());
    t.send(A, "waypoint_share_op", &offer("four", B));
    t.send(B, "waypoint_share_op", &[vec![4], string(A)].concat());
    t.send(B, "waypoint_settings_update", &[0, 0]);
    t.send(A, "waypoint_share_op", &offer("five", B));
    assert!(t.games[B].pending.is_empty());
    t.send(B, "waypoint_settings_update", &[1, 1]);
    t.send(A, "waypoint_share_op", &offer("six", B));
    assert_eq!(keys(&t.games[B].pending), ["six"]);
}

#[test]
fn teleports_follow_the_settings() {
    let mut t = Test::new();
    t.save(B, &waypoint("b", DEFAULT_GROUP), "SELF", "");
    let to = |waypoint: Option<&str>| {
        let mut out = [1f64, 64.0, 2.0].map(f64::to_be_bytes).concat();
        text(&mut out, HERE);
        out.push(waypoint.is_some().into());
        waypoint.iter().for_each(|id| text(&mut out, id));
        out
    };
    let mut went = |id: &str, option: &str, waypoint: Option<&str>| {
        t.options(A, &format!(r#"{{"teleport":"{option}"}}"#));
        t.games.get_mut(id).unwrap().messages.clear();
        let game = t.send(id, "teleport_req", &to(waypoint));
        game.messages.iter().any(|m| m.starts_with("Teleport"))
    };
    let project = project("04EF").0;
    assert!(went(A, "OPS", None) && !went(B, "OPS", None) && !went(B, "OPS", Some("b")));
    assert!(went(B, "WAYPOINT_ONLY", Some("b")) && !went(B, "WAYPOINT_ONLY", None));
    assert!(!went(B, "GLOBAL_ONLY", Some("b")) && went(B, "GLOBAL_ONLY", Some(&project)));
    assert!(went(B, "ALL", None) && !went(B, "ALL", Some("missing")));
    assert!(!went(A, "NONE", None));
}

#[test]
fn hidden_waypoints_are_kept() {
    let mut t = Test::new();
    t.save(B, &waypoint("b", DEFAULT_GROUP), "SELF", "");
    t.options(A, r#"{"globalWaypointsOnly":"true"}"#);
    assert!(t.games[B].own.is_empty());
    t.save(B, &waypoint("late", DEFAULT_GROUP), "SELF", "");
    t.hub.died(B, HERE, (0, 0, 0));
    t.crud(B, 1, &string("b"), "SELF", "");
    t.deliver();
    assert!(t.games[B].own.is_empty());
    t.options(A, r#"{"globalWaypointsOnly":"false"}"#);
    assert_eq!(t.games[B].own.len(), 3);
}

#[test]
fn asks_and_greetings() {
    let mut t = Test::new();
    let count = |t: &mut Test, ticks: u32| {
        let games = &mut t.games;
        games.get_mut(B).unwrap().messages.clear();
        for _ in 0..ticks / 5 {
            t.hub.step(5);
        }
        t.deliver();
        t.games[B].messages.iter().filter(|m| *m == "perm_req").count()
    };
    assert_eq!((count(&mut t, 60), count(&mut t, 60), count(&mut t, 400)), (0, 1, 1));
    t.hub.look(B, "nether", "minecraft:the_nether", false, true);
    assert_eq!(count(&mut t, 5), 1);
    t.send(B, "perm_req", &[]);
    assert_eq!(count(&mut t, 400), 0);
    t.hub.leave(B);
    assert!(!t.hub.store.shared.players[B].connected);
    assert_eq!(t.hub.resume(&[A.into(), B.into()]), [A]);
}

#[test]
fn broken_messages_do_nothing() {
    let mut t = Test::new();
    let before = t.hub.store.shared.clone();
    for channel in CHANNELS.iter().filter(|c| !c.ends_with("perm_req")) {
        for length in 0..12 {
            for byte in [0, 1, 5, 42, 0xFF] {
                t.hub.receive(B, channel, &vec![byte; length], ABOUT);
            }
        }
    }
    let mut after = t.hub.store.shared.clone();
    let bob = after.players.get_mut(B).unwrap();
    (bob.accept_shares, bob.notify) = (true, true);
    assert_eq!(after, before);
    assert!(t.hub.store.record(B).unwrap().waypoints.is_empty());
}
