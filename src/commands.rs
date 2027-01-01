use crate::{
    config::Config,
    menu::{self, Listing},
    model::{self, Facing, Project, Region, Status, format_id, id},
    sidebar,
    state::{Location, State, with},
    storage::now,
};
use pumpkin_plugin_api::{
    Player, Server,
    command::{
        Arg, ArgumentType, CommandError, CommandSender, CommandSuggestion, CommandSuggestions,
        ConsumedArgs, StringType, SuggestionRequest,
    },
    commands::{CommandHandler, CommandSuggestionHandler},
    text::TextComponent,
    uuid,
};
use std::collections::{BTreeMap, BTreeSet};

pub const DISCOVER: &str = "Atlas:discover";
pub const MANAGE: &str = "Atlas:manage";
pub const ADMIN: &str = "Atlas:admin";
pub const MODERATE: &str = "Atlas:moderate";
/// What `/project admin` can do to the projects of others.
const MODERATED: [&str; 9] = [
    "modify", "delete", "renew", "place", "recenter", "expand", "shrink", "pin", "unpin",
];
pub const VOTE: &str = "Atlas:vote";
pub const SCOREBOARD: &str = "Atlas:scoreboard";
pub const CONFIRM_MS: u64 = 30_000;
pub struct Commands;

#[derive(Clone)]
struct Caller {
    uuid: Option<String>,
    name: String,
    discover: bool,
    manage: bool,
    admin: bool,
    moderate: bool,
    /// Used `/project admin`, so owners do not matter.
    acting: bool,
    vote: bool,
    scoreboard: bool,
    location: Option<Location>,
    facing: Facing,
    worlds: BTreeMap<String, String>,
}
impl Caller {
    async fn new(sender: &CommandSender, server: &Server) -> Self {
        let player = sender.as_player();
        let console = sender.is_console();
        let admin = console || sender.has_permission(ADMIN.into()).await;
        let discover = admin || sender.has_permission(DISCOVER.into()).await;
        let manage = admin || sender.has_permission(MANAGE.into()).await;
        let moderate = admin || sender.has_permission(MODERATE.into()).await;
        let vote = admin || sender.has_permission(VOTE.into()).await;
        let scoreboard = admin || sender.has_permission(SCOREBOARD.into()).await;
        Self {
            uuid: player.as_ref().map(crate::player_id),
            name: player
                .as_ref()
                .map(Player::get_name)
                .unwrap_or_else(|| "Console".into()),
            discover,
            manage,
            admin,
            moderate,
            acting: false,
            vote,
            scoreboard,
            location: player.as_ref().map(crate::location),
            facing: player
                .as_ref()
                .map(|p| model::direction(p.get_yaw()))
                .unwrap_or(Facing::South),
            worlds: worlds(server, |name, dimension| format!("{name} ({dimension})")),
        }
    }
    fn player(&self) -> Result<&str, String> {
        self.uuid
            .as_deref()
            .ok_or("This command requires a player.".into())
    }
    fn position(&self) -> Result<&Location, String> {
        self.location
            .as_ref()
            .ok_or("This command requires a player in a world.".into())
    }
    fn acting(&self) -> Self {
        Self {
            acting: true,
            manage: true,
            ..self.clone()
        }
    }
    fn permitted(&self, p: bool) -> Result<(), String> {
        p.then_some(())
            .ok_or("You do not have permission for this command.".into())
    }
    fn owns(&self, p: &Project) -> bool {
        self.admin || self.acting || self.uuid.as_deref() == Some(&p.owner_uuid)
    }
    fn owner(&self, p: &Project) -> Result<(), String> {
        if self.owns(p) {
            Ok(())
        } else {
            Err("You must own this project.".into())
        }
    }
}

/// Describes every world by the id that projects store.
pub fn worlds(
    server: &Server,
    describe: impl Fn(String, String) -> String,
) -> BTreeMap<String, String> {
    let describe = |world: pumpkin_plugin_api::world::World| {
        let (name, dimension) = (world.get_name(), world.get_dimension());
        (model::world_uuid(&name, &dimension), describe(name, dimension))
    };
    server.get_all_worlds().into_iter().map(describe).collect()
}

#[derive(Default)]
struct Outcome {
    lines: Vec<String>,
    affected: Vec<Region>,
    refresh_self: bool,
}
impl Outcome {
    fn line(line: impl Into<String>) -> Self {
        Self {
            lines: vec![line.into()],
            ..Default::default()
        }
    }
    fn lines(lines: Vec<String>) -> Self {
        Self {
            lines,
            ..Default::default()
        }
    }
}

impl CommandHandler for Commands {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        let raw = match args.get_value("input") {
            Arg::Simple(s) | Arg::Msg(s) => s,
            _ => String::new(),
        };
        let (parts, quoted) = lex(&raw).map_err(error)?;
        let caller = Caller::new(&sender, &server).await;
        let verb = parts.first().map(|p| p.to_ascii_lowercase()).unwrap_or_default();
        if matches!(verb.as_str(), "list" | "dashboard")
            && let Some(player) = sender.as_player().filter(|p| p.as_java().is_some())
        {
            let list = with(|s| listing(s, &caller, &verb, &parts[1..])).map_err(error)?;
            menu::open(&player, list).await;
            return Ok(1);
        }
        let entropy = if parts
            .first()
            .is_some_and(|p| p.eq_ignore_ascii_case("start"))
        {
            uuid::generate().high
        } else {
            0
        };
        let result = if parts
            .first()
            .is_some_and(|p| p.eq_ignore_ascii_case("reload"))
        {
            caller.permitted(caller.admin).map_err(error)?;
            if parts.len() != 1 {
                return Err(error("Usage: /project reload".into()));
            }
            let recipient = caller.uuid.clone();
            pumpkin_plugin_api::scheduler::schedule_delayed_task(1, move |server| async move {
                let reload = with(|s| Ok(s.disks.root().to_owned()))
                    .and_then(|dir| Config::load(&dir))
                    .and_then(|config| {
                        with(|s| {
                            s.reload(config);
                            Ok(())
                        })
                    });
                let notice = match reload {
                    Ok(()) => {
                        sidebar::refresh_all(&server).await;
                        "Atlas configuration reloaded.".to_owned()
                    }
                    Err(error) => format!("Atlas reload failed: {error}"),
                };
                if let Some(player) = recipient
                    .as_deref()
                    .and_then(uuid::parse)
                    .and_then(|id| server.get_player_by_uuid(id))
                {
                    player.send_system_message(TextComponent::text(&notice), false);
                } else {
                    tracing::info!("{notice}");
                }
            });
            Outcome::line("Atlas configuration reload queued.")
        } else {
            with(|s| run(s, &caller, &parts, &quoted, now(), entropy)).map_err(error)?
        };
        for line in result.lines {
            sender.send_message(TextComponent::text(&line));
        }
        if !result.affected.is_empty() {
            sidebar::refresh_affected(&server, &result.affected).await;
        }
        if result.refresh_self {
            if let Some(p) = sender.as_player() {
                sidebar::refresh(&p, true);
            }
        }
        Ok(1)
    }
}
fn error(e: String) -> CommandError {
    CommandError::CommandFailed(TextComponent::text(&e))
}

pub fn tokenize(input: &str) -> Result<Vec<String>, String> {
    lex(input).map(|(words, _)| words)
}
fn lex(input: &str) -> Result<(Vec<String>, BTreeSet<usize>), String> {
    if input.len() > 8192 || input.chars().any(char::is_control) {
        return Err("Command input is too long or contains a control character.".into());
    }
    let mut out = Vec::new();
    let mut text = String::new();
    let mut active = false;
    let mut quoted = false;
    let mut quoted_tokens = BTreeSet::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if matches!(chars.peek(), Some('\\' | '"')) => {
                text.push(chars.next().expect("peeked"));
                active = true;
            }
            '"' => {
                if !active {
                    quoted_tokens.insert(out.len());
                }
                quoted = !quoted;
                active = true;
            }
            c if c.is_whitespace() && !quoted => {
                if active {
                    out.push(std::mem::take(&mut text));
                    active = false;
                }
            }
            c => {
                text.push(c);
                active = true;
            }
        }
    }
    if quoted {
        return Err("Close the quoted argument with a double quote.".into());
    }
    if active {
        out.push(text);
    }
    Ok((out, quoted_tokens))
}
fn positive(input: &str) -> Result<usize, String> {
    input
        .parse::<usize>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or("Page must be a positive integer.".into())
}
fn page_arg(args: &[String], usage: &str) -> Result<usize, String> {
    match args {
        [] => Ok(1),
        [p] => positive(p),
        _ => Err(format!("Usage: {usage}")),
    }
}
fn checked_text(text: &str, max: usize, allow_empty: bool) -> Result<String, String> {
    let text = text.trim();
    if (!allow_empty && text.is_empty()) || text.chars().count() > max || text.contains('§') {
        return Err(if allow_empty {
            format!("Use up to {max} characters without formatting codes. Use \"\" to clear.")
        } else {
            format!("Use a nonblank title of up to {max} characters without formatting codes.")
        });
    }
    Ok(text.into())
}
fn row<'a>(s: &'a State, key: &str) -> Result<(u16, &'a Project), String> {
    let id = id(key)?;
    Ok((
        id,
        s.projects
            .rows
            .get(&id)
            .ok_or_else(|| format!("Project {} was not found.", format_id(id)))?,
    ))
}
fn replace(s: &mut State, id: u16, p: Project, msg: String, regions: Vec<Region>) -> Outcome {
    s.projects.put(id, p);
    s.project_changed();
    Outcome {
        affected: regions,
        ..Outcome::line(msg)
    }
}

fn run(
    s: &mut State,
    c: &Caller,
    argv: &[String],
    quoted: &BTreeSet<usize>,
    time: u64,
    entropy: u64,
) -> Result<Outcome, String> {
    s.expire(time);
    let verb = argv
        .first()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "help".into());
    let args = argv.get(1..).unwrap_or_default();
    match verb.as_str() {
        "help" => Ok(paginate(
            help(c),
            page_arg(args, "/project help [page]")?,
            s.config.per_page,
            "Atlas help",
        )),
        "tutorial" => tutorial(c, page_arg(args, "/project tutorial [page]")?),
        "admin" => {
            c.permitted(c.moderate)?;
            let verb = args.first().map(|v| v.to_ascii_lowercase()).unwrap_or_default();
            let all = args.get(1).is_some_and(|v| v.eq_ignore_ascii_case("all"));
            if !MODERATED.contains(&verb.as_str()) || verb == "renew" && all {
                return Err(format!(
                    "Usage: /project admin {} <id>",
                    MODERATED.join("|")
                ));
            }
            // What it answers names the command to use.
            let (plain, admin) = (format!("/project {verb}"), format!("/project admin {verb}"));
            match run(s, &c.acting(), args, &BTreeSet::new(), time, entropy) {
                Ok(mut done) => {
                    for line in &mut done.lines {
                        *line = line.replace(&plain, &admin);
                    }
                    Ok(done)
                }
                Err(e) => Err(e.replace(&plain, &admin)),
            }
        }
        "save-status" => {
            c.permitted(c.admin)?;
            if !args.is_empty() {
                return Err("Usage: /project save-status".into());
            }
            if let Some(failure) = &s.last_save_error {
                return Ok(Outcome::line(format!(
                    "Atlas has unsaved changes. Last write error: {failure}"
                )));
            }
            Ok(Outcome::line(if s.has_dirty() {
                "Atlas changes are queued for saving."
            } else {
                "Atlas has no queued saves."
            }))
        }
        "start" => {
            c.permitted(c.manage)?;
            let owner = c.player()?;
            let title = checked_text(&args.join(" "), s.config.title_limit, false)?;
            s.projects.check_title(&title, None)?;
            if s.projects
                .owners
                .get(owner)
                .is_some_and(|ids| ids.len() >= s.config.owner_limit)
            {
                return Err(format!(
                    "You already own the maximum of {} projects.",
                    s.config.owner_limit
                ));
            }
            let id = s.projects.allocate(entropy)?;
            let p = Project::new(owner.into(), c.name.clone(), title.clone(), time, &s.config);
            Ok(replace(
                s,
                id,
                p,
                format!(
                    "Started {} — {title}. Use /project place {} when ready.",
                    format_id(id),
                    format_id(id)
                ),
                vec![],
            ))
        }
        "place" | "recenter" | "expand" | "shrink" => {
            c.permitted(c.manage)?;
            let loc = c.position()?;
            let size_arg = match verb.as_str() {
                "expand" => " <radius>",
                "shrink" => " <chunks>",
                _ => "",
            };
            let (key, amount) = match (verb.as_str(), args) {
                ("place" | "recenter", [key]) => (key, None),
                ("expand" | "shrink", [key, n]) => (
                    key,
                    Some(
                        n.parse::<u32>()
                            .map_err(|_| format!("Enter a positive integer for{}.", size_arg))?,
                    ),
                ),
                _ => {
                    return Err(format!("Usage: /project {verb} <id>{size_arg}"));
                }
            };
            let (id, p) = row(s, key)?;
            c.owner(p)?;
            let mut p = p.clone();
            let old = p.region();
            let next = if let Some(amount) = amount {
                let r = old
                    .as_ref()
                    .ok_or("Place the project before resizing it.")?;
                if r.world != loc.world || r.distance(loc.chunk) != 0 {
                    return Err(
                        "Stand inside the project in the same world before resizing it.".into(),
                    );
                }
                if verb == "expand" {
                    let expanded = r.expand_radius(amount, s.config.max_radius)?;
                    if expanded == *r {
                        return Ok(Outcome::line(format!(
                            "Project {} already has a {amount}-chunk radius.",
                            format_id(id)
                        )));
                    }
                    expanded
                } else {
                    r.shrink(c.facing, amount, s.config.max_radius)?
                }
            } else if verb == "recenter" {
                let r = old
                    .as_ref()
                    .ok_or("Place the project before recentering it.")?;
                r.recenter(loc.world.clone(), loc.name.clone(), loc.chunk)?
            } else if let Some(r) = old.as_ref() {
                r.relocate(loc.world.clone(), loc.name.clone(), loc.chunk)?
            } else {
                Region::single(loc.world.clone(), loc.name.clone(), loc.chunk)
            };
            let outside = verb == "shrink" && next.distance(loc.chunk) > 0;
            p.place(next.clone());
            p.touch(time, &s.config);
            let (w, l) = next.dimensions();
            let msg = if verb == "recenter" {
                let (x, z) = next.center_blocks();
                format!("Project {} is now centered at X {x}, Z {z}.", format_id(id))
            } else {
                format!("Project {} is now {w}×{l} chunks.", format_id(id))
            };
            let mut out = replace(s, id, p, msg, old.into_iter().chain([next]).collect());
            if outside {
                out.lines
                    .push("The resized project no longer includes your current chunk.".into());
            }
            Ok(out)
        }
        "modify" => {
            c.permitted(c.manage)?;
            let [field, key, value @ ..] = args else {
                return Err("Usage: /project modify title|desc|status <id> <value>".into());
            };
            if value.is_empty() {
                return Err("Supply a value. Use an empty quoted description to clear it.".into());
            }
            let (id, p) = row(s, key)?;
            c.owner(p)?;
            let mut p = p.clone();
            let value = value.join(" ");
            let mut affected = vec![];
            match field.to_ascii_lowercase().as_str() {
                "title" => {
                    let title = checked_text(&value, s.config.title_limit, false)?;
                    if title != p.title {
                        s.projects.check_title(&title, Some(id))?;
                    }
                    p.title = title;
                    p.touch(time, &s.config);
                    affected.extend(p.region());
                }
                "desc" => {
                    p.description = checked_text(&value, s.config.desc_limit, true)?;
                    p.touch(time, &s.config);
                }
                "status" => {
                    p.set_status(Status::parse(&value)?, time, &s.config);
                    affected.extend(p.region());
                }
                _ => return Err("Choose title, desc, or status.".into()),
            }
            Ok(replace(
                s,
                id,
                p,
                format!("Updated project {}.", format_id(id)),
                affected,
            ))
        }
        "renew" => {
            c.permitted(c.manage)?;
            let [key] = args else {
                return Err("Usage: /project renew <id|all>".into());
            };
            if key.eq_ignore_ascii_case("all") {
                let (count, skipped) = s.renew_owned(c.player()?, time);
                return Ok(Outcome::line(format!(
                    "Renewed {count} projects. Skipped {skipped}."
                )));
            }
            let (id, p) = row(s, key)?;
            c.owner(p)?;
            let mut p = p.clone();
            p.renew(time, &s.config)?;
            let affected = p.region().into_iter().collect();
            Ok(replace(
                s,
                id,
                p,
                format!("Renewed project {}.", format_id(id)),
                affected,
            ))
        }
        "delete" => {
            c.permitted(c.manage)?;
            let (key, confirm) = match args {
                [key] => (key, false),
                [key, word] if word.eq_ignore_ascii_case("confirm") => (key, true),
                _ => return Err("Usage: /project delete <id> [confirm]".into()),
            };
            let (id, p) = row(s, key)?;
            // Checked again when confirming, as the owner may be back by then.
            if !p.expired() {
                c.owner(p)?;
            }
            let region = p.region();
            let who = c.uuid.clone().unwrap_or_else(|| "console".into());
            s.confirmations.retain(|_, expiry| *expiry > time);
            if !confirm {
                s.confirmations.insert((who, id), time + CONFIRM_MS);
                return Ok(Outcome::line(format!(
                    "Permanently delete {}? Run /project delete {} confirm within 30 seconds.",
                    format_id(id),
                    format_id(id)
                )));
            }
            if s.confirmations.remove(&(who, id)).is_none() {
                return Err("No current confirmation. Run delete without confirm first.".into());
            }
            s.confirmations.retain(|(_, target), _| *target != id);
            s.projects.remove(id);
            s.project_changed();
            Ok(Outcome {
                affected: region.into_iter().collect(),
                ..Outcome::line(format!("Deleted {}.", format_id(id)))
            })
        }
        "vote" | "unvote" => {
            c.permitted(c.vote)?;
            let voter = c.player()?;
            let [key] = args else {
                return Err(format!("Usage: /project {verb} <id>"));
            };
            let (id, p) = row(s, key)?;
            let mut p = p.clone();
            let changed = if verb == "vote" {
                p.voters.insert(voter.into())
            } else {
                p.voters.remove(voter)
            };
            if !changed {
                return Ok(Outcome::line(if verb == "vote" {
                    "You already voted for this project."
                } else {
                    "You have no vote on this project."
                }));
            }
            let votes = p.voters.len();
            Ok(replace(
                s,
                id,
                p,
                format!("{} now has {votes} votes.", format_id(id)),
                vec![],
            ))
        }
        "scoreboard" => {
            c.permitted(c.scoreboard)?;
            let user = c.player()?.to_owned();
            let value = match args {
                [] => !s.scoreboard(&user),
                [v] if v.eq_ignore_ascii_case("on") => true,
                [v] if v.eq_ignore_ascii_case("off") => false,
                _ => return Err("Usage: /project scoreboard [on|off]".into()),
            };
            s.players.entry(user).or_default().scoreboard_enabled = Some(value);
            s.player_changed();
            Ok(Outcome {
                refresh_self: true,
                ..Outcome::line(if value {
                    "Atlas scoreboard enabled."
                } else {
                    "Atlas scoreboard disabled."
                })
            })
        }
        "pin" | "unpin" => {
            if !c.acting {
                return Err(format!("Usage: /project admin {verb} <id>"));
            }
            let [key] = args else {
                return Err(format!("Usage: /project {verb} <id>"));
            };
            let (id, p) = row(s, key)?;
            let pin = verb == "pin";
            let name = format!("{} [{}]", clean(&p.title), format_id(id));
            if p.pinned == pin {
                let state = if pin { "already" } else { "not" };
                return Ok(Outcome::line(format!("{name} is {state} pinned.")));
            }
            let mut p = p.clone();
            p.pinned = pin;
            let affected = p.region().into_iter().collect();
            let done = if pin { "Pinned" } else { "Unpinned" };
            Ok(replace(s, id, p, format!("{done} {name}."), affected))
        }
        "direction" => {
            c.permitted(c.discover)?;
            let user = c.player()?.to_owned();
            match args {
                [word, key] if word.eq_ignore_ascii_case("set") => {
                    let (id, p) = row(s, key)?;
                    p.region().ok_or("This project is not placed.")?;
                    let line = format!(
                        "Direction set to {} [{}]. Stop with /project direction clear.",
                        clean(&p.title),
                        format_id(id)
                    );
                    s.directions.insert(user, id);
                    Ok(Outcome::line(line))
                }
                [word] if word.eq_ignore_ascii_case("clear") => {
                    Ok(Outcome::line(if s.directions.remove(&user).is_some() {
                        "Direction cleared."
                    } else {
                        "You have no direction set."
                    }))
                }
                _ => Err("Usage: /project direction set <id> · /project direction clear".into()),
            }
        }
        "waypoints" => {
            c.permitted(c.discover)?;
            let user = c.player()?.to_owned();
            crate::journeymap::resend(&user);
            crate::server_waypoint::resend(&user);
            let preference = s.players.entry(user).or_default();
            let value = match args {
                [] => preference.waypoints_enabled == Some(false),
                [v] if v.eq_ignore_ascii_case("on") => true,
                [v] if v.eq_ignore_ascii_case("off") => false,
                _ => return Err("Usage: /project waypoints [on|off]".into()),
            };
            preference.waypoints_enabled = Some(value);
            s.player_changed();
            Ok(Outcome::line(if value {
                "Project waypoints enabled. They appear in JourneyMap, and in Xaero's Minimap with the Server Waypoint mod."
            } else {
                "Project waypoints disabled."
            }))
        }
        "location" => {
            let user = c.player()?.to_owned();
            let preference = s.players.entry(user).or_default();
            let value = match args {
                [] => preference.location_shown == Some(false),
                [v] if v.eq_ignore_ascii_case("on") => true,
                [v] if v.eq_ignore_ascii_case("off") => false,
                _ => return Err("Usage: /project location [on|off]".into()),
            };
            preference.location_shown = Some(value);
            s.player_changed();
            Ok(Outcome::line(if value {
                "Your location is shown to players with JourneyMap or Xaero's Minimap."
            } else {
                "Your location is hidden from JourneyMap and Xaero's Minimap."
            }))
        }
        "info" | "center" => {
            c.permitted(c.discover)?;
            let (key, full) = match args {
                [key] => (key, false),
                [key, option] if verb == "info" && option.eq_ignore_ascii_case("full") => {
                    (key, true)
                }
                _ if verb == "info" => return Err("Usage: /project info <id> [full]".into()),
                _ => return Err("Usage: /project center <id>".into()),
            };
            let (id, p) = row(s, key)?;
            if verb == "center" {
                let region = p.region().ok_or("This project is not placed.")?;
                let (x, z) = region.center_blocks();
                let world = c
                    .worlds
                    .get(&region.world)
                    .filter(|name| !name.is_empty())
                    .map(String::as_str)
                    .unwrap_or_else(|| {
                        if region.name.is_empty() {
                            &region.world
                        } else {
                            &region.name
                        }
                    });
                return Ok(Outcome::line(format!(
                    "Project {} center in {}: X {x}, Z {z}",
                    format_id(id),
                    clean(world)
                )));
            }
            Ok(Outcome::lines(info(s, c, id, p, time, full)))
        }
        "list" | "dashboard" => {
            let list = listing(s, c, &verb, args)?;
            Ok(results(s, list.ids, list.page, &list.title, result_row))
        }
        "nearby" | "here" => {
            c.permitted(c.discover)?;
            let pos = c.position()?;
            let (radius, page) = if verb == "here" {
                (0, page_arg(args, "/project here [page]")?)
            } else {
                let radius = if let Some(r) = args.first() {
                    r.parse::<i64>()
                        .ok()
                        .filter(|r| (0..=s.config.nearby_max).contains(r))
                        .ok_or_else(|| {
                            format!("Radius must be 0–{} chunks.", s.config.nearby_max)
                        })?
                } else {
                    s.config.nearby_default
                };
                (
                    radius,
                    page_arg(
                        args.get(1..).unwrap_or_default(),
                        "/project nearby [radius] [page]",
                    )?,
                )
            };
            let ids = s
                .projects
                .nearby(&pos.world, pos.chunk, radius)
                .into_iter()
                .map(|(_, id)| id)
                .collect();
            Ok(results(
                s,
                ids,
                page,
                if verb == "here" {
                    "Projects here"
                } else {
                    "Nearby projects"
                },
                result_row,
            ))
        }
        "search" => {
            c.permitted(c.discover)?;
            let query = Query::parse(args, quoted, s, c)?;
            if let Some(user) = c.uuid.as_ref() {
                if s.cooldowns.get(user).is_some_and(|until| *until > time) {
                    return Err("Please wait before searching again.".into());
                }
                s.cooldowns.insert(user.clone(), time + s.config.cooldown);
            }
            let ids = query.run(s);
            if ids.is_empty() && query.page == 1 {
                return Ok(Outcome::line("No projects found."));
            }
            let mut result = results(s, ids, query.page, "Project search", search_row);
            if result.lines.len() > 1 {
                result.lines.push("Details: /project info <id>".into());
            }
            Ok(result)
        }
        _ => Err("Unknown command. Use /project help.".into()),
    }
}

/// Most votes first.
fn votes_order(s: &State, id: u16) -> (std::cmp::Reverse<usize>, u16) {
    (std::cmp::Reverse(s.projects.rows[&id].voters.len()), id)
}
/// The place by votes, from 1. Pinning a project doesn't change it.
pub fn rank(s: &State, id: u16) -> usize {
    let own = votes_order(s, id);
    1 + s.projects.rows.keys().filter(|other| votes_order(s, **other) < own).count()
}
/// Otherwise keeps the order.
fn pinned_first(s: &State, ids: &mut [u16]) {
    ids.sort_by_key(|id| !s.projects.rows[id].pinned);
}
/// The projects that `list` or `dashboard` shows.
fn listing(s: &State, c: &Caller, verb: &str, args: &[String]) -> Result<Listing, String> {
    c.permitted(c.discover)?;
    if verb == "dashboard" {
        let page = page_arg(args, "/project dashboard [page]")?;
        let mut ids = s.projects.rows.keys().copied().collect::<Vec<_>>();
        ids.sort_unstable_by_key(|id| votes_order(s, *id));
        pinned_first(s, &mut ids);
        return Ok(Listing {
            title: "Atlas dashboard · most votes".into(),
            ids,
            page,
            ranked: true,
        });
    }
    let (owner, page) = match args {
        [] => (c.player()?.to_owned(), 1),
        [arg] if arg.bytes().all(|b| b.is_ascii_digit()) && !arg.is_empty() => {
            (c.player()?.to_owned(), positive(arg)?)
        }
        [owner] => (owner_lookup(s, owner)?, 1),
        [owner, p] => (owner_lookup(s, owner)?, positive(p)?),
        _ => return Err("Usage: /project list [player] [page]".into()),
    };
    let mut ids: Vec<_> = s.projects.owners.get(&owner).into_iter().flatten().copied().collect();
    pinned_first(s, &mut ids);
    Ok(Listing {
        title: format!("Projects by {}", owner_name(s, &owner, None)),
        ids,
        page,
        ranked: false,
    })
}

pub fn owner_name(s: &State, owner: &str, p: Option<&Project>) -> String {
    s.players
        .get(owner)
        .and_then(|p| p.name.clone())
        .or_else(|| p.and_then(|p| p.owner_name.clone()))
        .unwrap_or_else(|| owner.to_owned())
}
fn owner_lookup(s: &State, input: &str) -> Result<String, String> {
    let normalized = input.to_ascii_lowercase();
    if model::valid_uuid(&normalized) {
        return Ok(normalized);
    }
    let mut matches: BTreeSet<String> = s
        .players
        .iter()
        .filter(|(_, p)| {
            p.name
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(input))
        })
        .map(|(id, _)| id.clone())
        .collect();
    for (owner, ids) in &s.projects.owners {
        if s.players.get(owner).and_then(|p| p.name.as_ref()).is_none()
            && ids.iter().any(|id| {
                s.projects.rows[id]
                    .owner_name
                    .as_deref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(input))
            })
        {
            matches.insert(owner.clone());
        }
    }
    match matches.len() {
        0 => Err("Unknown player. Use a known player name or UUID.".into()),
        1 => Ok(matches.into_iter().next().expect("one match")),
        _ => Err("That player name is ambiguous. Use the UUID.".into()),
    }
}
fn result_row(s: &State, id: u16, p: &Project) -> String {
    format!(
        "{} · {} · {} · {} · {} votes{}",
        format_id(id),
        clean(&p.title),
        owner_name(s, &p.owner_uuid, Some(p)),
        p.status.name(),
        p.voters.len(),
        if p.pinned { " · Pinned" } else { "" }
    )
}
fn search_row(_: &State, id: u16, p: &Project) -> String {
    format!(
        "{}  {} · {}",
        format_id(id),
        clean(&p.title),
        status_label(p.status)
    )
}
fn results(
    s: &State,
    mut ids: Vec<u16>,
    page: usize,
    title: &str,
    render: fn(&State, u16, &Project) -> String,
) -> Outcome {
    pinned_first(s, &mut ids);
    let total = ids.len();
    let pages = total.div_ceil(s.config.per_page).max(1);
    if page > pages {
        return Outcome::line(format!(
            "{title}: page {page} is out of range. {total} results across {pages} pages."
        ));
    }
    let mut lines = vec![format!("{title} — page {page}/{pages} · {total} results")];
    for id in ids
        .into_iter()
        .skip((page - 1) * s.config.per_page)
        .take(s.config.per_page)
    {
        lines.push(render(s, id, &s.projects.rows[&id]));
    }
    if total == 0 {
        lines.push("No projects found.".into());
    }
    Outcome::lines(lines)
}
fn paginate(lines: Vec<String>, page: usize, per: usize, title: &str) -> Outcome {
    let pages = lines.len().div_ceil(per).max(1);
    if page > pages {
        return Outcome::line(format!("{title}: page {page} is out of range (1–{pages})."));
    }
    Outcome::lines(
        std::iter::once(format!("{title} — page {page}/{pages}"))
            .chain(lines.into_iter().skip((page - 1) * per).take(per))
            .collect(),
    )
}
pub fn clean(s: &str) -> String {
    s.chars().filter(|c| *c != '§' && !c.is_control()).collect()
}
fn timestamp(t: u64) -> String {
    chrono::DateTime::from_timestamp_millis(t as i64)
        .map(|value| value.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| "Unknown".into())
}
pub fn duration(ms: u64) -> String {
    let secs = ms / 1000;
    format!(
        "{}d {}h {}m",
        secs / 86400,
        secs / 3600 % 24,
        secs / 60 % 60
    )
}
pub fn status_label(status: Status) -> &'static str {
    match status {
        Status::Planned => "Planned",
        Status::Building => "Building",
        Status::Done => "Done",
        Status::Abandoned => "Abandoned",
    }
}
fn info(s: &State, c: &Caller, id: u16, p: &Project, time: u64, full: bool) -> Vec<String> {
    let owner = clean(&owner_name(s, &p.owner_uuid, Some(p)));
    let votes = p.voters.len();
    let mut lines = vec![
        format!("{} [{}]", clean(&p.title), format_id(id)),
        format!(
            "{} · Owned by {owner} · {votes} {}",
            status_label(p.status),
            if votes == 1 { "vote" } else { "votes" }
        ),
    ];
    if !p.description.is_empty() {
        lines.push(format!("Description: {}", clean(&p.description)));
    }
    if let Some(r) = p.region() {
        let world = c.worlds.get(&r.world).cloned().unwrap_or_else(|| {
            format!(
                "{} (unavailable)",
                if r.name.is_empty() { &r.world } else { &r.name }
            )
        });
        let (w, l) = r.dimensions();
        let world = clean(&world);
        lines.push(format!("{world} · {w}×{l} chunks"));
        if full {
            lines.extend([
                format!("World UUID: {}", r.world),
                format!("Origin chunk: {}, {}", r.origin.0, r.origin.1),
                format!(
                    "Bounds: X {} to {}, Z {} to {} · {} total chunks",
                    r.min.0,
                    r.max.0,
                    r.min.1,
                    r.max.1,
                    u128::from(w) * u128::from(l)
                ),
            ]);
        }
    } else {
        lines.push("Not placed".into());
    }
    lines.push(match (p.status, p.previous_status, p.renew_by) {
        (Status::Abandoned, Some(prev), _) if !full => {
            format!(
                "Expired · Anyone can delete it · Renew to restore {}",
                status_label(prev)
            )
        }
        (Status::Abandoned, Some(prev), until) => format!(
            "Expired{} · Renew to restore {}",
            until
                .map(|d| format!(" {}", timestamp(d)))
                .unwrap_or_default(),
            status_label(prev)
        ),
        (Status::Abandoned, None, _) => "Manually abandoned · No renewal deadline".into(),
        (_, _, _) if s.config.exempt.contains(&p.status) => "Exempt from expiration".into(),
        (_, _, Some(until)) if !full => {
            format!("Renew in {}", duration(until.saturating_sub(time)))
        }
        (_, _, Some(until)) => format!(
            "Renew by: {} · {} remaining",
            timestamp(until),
            duration(until.saturating_sub(time))
        ),
        _ => "No active renewal deadline".into(),
    });
    if full {
        lines.extend([
            format!("Owner UUID: {}", p.owner_uuid),
            format!("Created: {}", timestamp(p.created)),
            format!("Updated: {}", timestamp(p.updated)),
            format!("Last renewed: {}", timestamp(p.renewed)),
        ]);
    } else {
        lines.push(format!("More: /project info {} full", format_id(id)));
    }
    lines
}

struct Query {
    text: String,
    title_only: bool,
    owner: Option<String>,
    status: Option<Status>,
    world: Option<String>,
    near: Option<Location>,
    page: usize,
}
impl Query {
    fn parse(
        args: &[String],
        quoted: &BTreeSet<usize>,
        s: &State,
        c: &Caller,
    ) -> Result<Self, String> {
        if args.is_empty() {
            return Err("Usage: /project search <text> [-t] [-p <player>] [-s <status>] [-w <world>] [-n] [--page <n>]".into());
        }
        let mut q = Self {
            text: String::new(),
            title_only: false,
            owner: None,
            status: None,
            world: None,
            near: None,
            page: 1,
        };
        let mut words = vec![];
        let mut flags = BTreeSet::new();
        let mut args = args.iter().enumerate();
        while let Some((index, arg)) = args.next() {
            if quoted.contains(&(index + 1)) {
                words.push(arg.as_str());
                continue;
            }
            if arg == "--" {
                words.extend(args.map(|(_, word)| word.as_str()));
                break;
            }
            if arg.starts_with('-') && !flags.insert(arg.as_str()) {
                return Err(format!("Repeated flag {arg}."));
            }
            let mut value = || {
                args.next()
                    .filter(|(index, value)| {
                        !value.is_empty()
                            && (quoted.contains(&(index + 1)) || !value.starts_with('-'))
                    })
                    .map(|(_, value)| value)
                    .ok_or_else(|| format!("{arg} requires a value."))
            };
            match arg.as_str() {
                "-t" => q.title_only = true,
                "-n" => q.near = Some(c.position()?.clone()),
                "-p" => q.owner = Some(owner_lookup(s, value()?)?),
                "-s" => q.status = Some(Status::parse(value()?)?),
                "-w" => q.world = Some(value()?.to_lowercase()),
                "--page" => q.page = positive(value()?)?,
                _ if arg.starts_with('-') => return Err(format!("Unknown search flag {arg}.")),
                _ => words.push(arg.as_str()),
            }
        }
        q.text = words.join(" ").to_lowercase();
        Ok(q)
    }
    fn run(&self, s: &State) -> Vec<u16> {
        let candidates: Vec<_> = if let Some(pos) = &self.near {
            s.projects
                .nearby(&pos.world, pos.chunk, s.config.nearby_default)
                .into_iter()
                .map(|(_, id)| id)
                .collect()
        } else if let Some(owner) = &self.owner {
            s.projects
                .owners
                .get(owner)
                .into_iter()
                .flatten()
                .copied()
                .collect()
        } else {
            s.projects.rows.keys().copied().collect()
        };
        candidates
            .into_iter()
            .filter(|id| {
                let p = &s.projects.rows[id];
                (p.title.to_lowercase().contains(&self.text)
                    || !self.title_only && p.description.to_lowercase().contains(&self.text))
                    && self
                        .owner
                        .as_ref()
                        .is_none_or(|owner| owner == &p.owner_uuid)
                    && self.status.is_none_or(|status| status == p.status)
                    && self.world.as_ref().is_none_or(|w| {
                        p.world.as_ref() == Some(w)
                            || p.world_name.as_ref().is_some_and(|name| {
                                let name = name.to_lowercase();
                                name == *w
                                    || name.split_once(" (").is_some_and(|(world, dimension)| {
                                        world == w || dimension.trim_end_matches(')') == w
                                    })
                            })
                    })
            })
            .collect()
    }
}

fn tutorial_pages(c: &Caller) -> Vec<(&'static str, &'static [&'static str])> {
    let mut pages: Vec<(&str, &[&str])> = vec![(
        "What is Atlas?",
        &[
            "Atlas is a shared map of player projects, like farms, towns, and build plans.",
            "A project can cover several chunks. Projects may overlap and provide no land protection.",
        ],
    )];
    if c.discover {
        pages.push((
            "Explore projects",
            &[
                "Start with /project dashboard to see projects ranked by community votes.",
                "Look for something specific with /project search railway.",
                "Pick a project ID and use /project info <id> to see who owns it and what they're building.",
            ],
        ));
        if c.uuid.is_some() {
            pages.push((
                "Explore where you stand",
                &[
                    "Use /project nearby to find builds around you.",
                    "Walk into an area and use /project here to see every project covering your chunk.",
                    "Use /project center <id> to find the center coordinates of a placed project.",
                ],
            ));
        }
    }
    if c.manage && c.uuid.is_some() {
        pages.push((
            "Share your own build",
            &[
                "Start a project with a unique title, for example /project start Central Station.",
                "Keep the ID Atlas gives you. Stand at the site and use /project place <id>.",
                "Atlas marks one chunk to start. Use /project expand <id> 3 inside it to cover a 7×7 square.",
            ],
        ));
        pages.push((
            "Keep your project current",
            &[
                "Add a description so visitors know what you're making.",
                "Mark progress with /project modify status <id> building or done.",
                "Your projects renew when you join. Once the time in /project info <id> is up, anyone can delete them.",
            ],
        ));
    }
    if c.vote && c.uuid.is_some() {
        pages.push((
            "Support builds you like",
            &[
                "Use /project vote <id> to support a project. Each player gets one vote per project.",
                "Votes move projects up the dashboard so other players can find popular builds.",
            ],
        ));
    }
    if c.scoreboard && c.uuid.is_some() {
        pages.push((
            "See projects as you travel",
            &[
                "The sidebar lists the projects covering the chunk you're standing in.",
                "It hides when you leave those bounds. Use /project scoreboard off or on to set your preference.",
            ],
        ));
    }
    pages
}

fn tutorial(c: &Caller, page: usize) -> Result<Outcome, String> {
    let pages = tutorial_pages(c);
    let count = pages.len();
    let (title, body) = pages.get(page - 1).ok_or_else(|| {
        format!("Tutorial page {page} is out of range. Choose a page from 1 to {count}.")
    })?;
    let mut lines = vec![format!("Atlas tutorial {page}/{count} · {title}")];
    lines.extend(body.iter().map(|line| (*line).to_owned()));
    if page < count {
        lines.push(format!("Next: /project tutorial {}", page + 1));
    } else {
        lines.push("Command reference: /project help".into());
    }
    Ok(Outcome::lines(lines))
}

fn help(c: &Caller) -> Vec<String> {
    let mut lines = vec![
        "/project help [page] · Aliases: /proj, /p".into(),
        "/project tutorial [page] · Learn how Atlas works".into(),
        "/project location [on|off] · show yourself in JourneyMap and Xaero's Minimap".into(),
    ];
    if c.discover {
        lines.extend(
            [
                "/project info <id> [full] · /project list [player] [page] (Atlas:discover)",
                "/project center <id> · show the center X/Z of a placed project",
                "/project search <text> [-t] [-p player] [-s status] [-w world] [-n] [--page n]",
                "/project nearby [radius] [page] · /project here [page]",
                "/project dashboard [page] · ranked by votes",
                "/project direction set <id> · /project direction clear · arrow to a project",
                "/project waypoints [on|off] · show projects in JourneyMap and Xaero's Minimap",
            ]
            .map(str::to_owned),
        );
    }
    if c.manage {
        lines.extend(
            [
                "/project start <title> · /project place <id> (Atlas:manage)",
                "/project recenter <id> · move the center to where you stand",
                "/project expand <id> <radius> · grow a square around the origin",
                "/project shrink <id> <chunks> · shrink the boundary you face",
                "/project modify title|desc|status <id> <value>",
                "/project renew <id|all> · /project delete <id> [confirm]",
            ]
            .map(str::to_owned),
        );
    }
    if c.vote {
        lines.push("/project vote <id> · /project unvote <id> (Atlas:vote)".into());
    }
    if c.scoreboard {
        lines.push("/project scoreboard [on|off] (Atlas:scoreboard)".into());
    }
    if c.moderate {
        lines.extend(
            [
                "/project admin modify title|desc|status <id> <value> (Atlas:moderate)",
                "/project admin delete <id> [confirm] · projects of others",
                "/project admin pin|unpin <id> · keep a project at the top of every list",
                "/project admin renew|place|recenter <id> · /project admin expand|shrink <id> <n>",
            ]
            .map(str::to_owned),
        );
    }
    if c.admin {
        lines.push(
            "/project reload · /project save-status · manage any project (Atlas:admin)".into(),
        );
    }
    lines
}

pub struct Suggestions;
impl CommandSuggestionHandler for Suggestions {
    async fn suggest(
        &self,
        sender: CommandSender,
        server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let caller = Caller::new(&sender, &server).await;
        let input = request.remaining.as_str();
        let (head, offset) = completion_boundary(input);
        let partial = input[offset..].trim_start_matches('"').to_ascii_lowercase();
        let values = tokenize(head)
            .ok()
            .and_then(|words| with(|s| Ok(suggest(s, &caller, &words))).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|v| v.to_ascii_lowercase().starts_with(&partial))
            .take(100)
            .map(|v| CommandSuggestion {
                value: if v.contains(' ') {
                    format!("\"{v}\"")
                } else {
                    v
                },
                tooltip: None,
            })
            .collect();
        CommandSuggestions {
            start: request.start.saturating_add(offset as u32),
            length: (input.len() - offset) as u32,
            values,
        }
    }
}
fn completion_boundary(input: &str) -> (&str, usize) {
    let mut quote = false;
    let mut escaped = false;
    let mut start = 0;
    for (offset, c) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
        } else if c == '"' {
            quote = !quote;
        } else if !quote && c.is_whitespace() {
            start = offset + c.len_utf8();
        }
    }
    (&input[..start], start)
}
fn suggest(s: &State, c: &Caller, words: &[String]) -> Vec<String> {
    let to_vec = |items: &[&str]| items.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
    let names = || {
        let mut names: BTreeSet<_> = s.players.values().filter_map(|p| p.name.clone()).collect();
        names.extend(
            s.projects
                .rows
                .values()
                .filter_map(|p| p.owner_name.clone()),
        );
        names.into_iter().collect()
    };
    let ids = |management: bool| -> Vec<String> {
        s.projects
            .rows
            .iter()
            .filter(|(_, p)| !management || c.owns(p))
            .map(|(id, _)| format_id(*id))
            .collect()
    };
    let placed = || {
        let rows = s.projects.rows.iter().filter(|(_, p)| p.placed);
        rows.map(|(&id, _)| format_id(id)).collect::<Vec<_>>()
    };
    let Some(verb) = words.first().map(|v| v.to_ascii_lowercase()) else {
        let mut options = to_vec(&["help", "tutorial"]);
        if c.uuid.is_some() {
            options.push("location".into());
        }
        if c.discover {
            options.extend(to_vec(&["info", "center", "list", "search", "dashboard"]));
        }
        if c.discover && c.uuid.is_some() {
            options.extend(to_vec(&["nearby", "here", "waypoints", "direction"]));
        }
        if c.manage {
            options.extend(to_vec(&["renew", "delete", "modify"]));
            if c.uuid.is_some() {
                options.extend(to_vec(&["start", "place", "recenter", "expand", "shrink"]));
            }
        }
        if c.vote && c.uuid.is_some() {
            options.extend(to_vec(&["vote", "unvote"]));
        }
        if c.scoreboard && c.uuid.is_some() {
            options.push("scoreboard".into());
        }
        if c.moderate {
            options.push("admin".into());
        }
        if c.admin {
            options.extend(to_vec(&["reload", "save-status"]));
        }
        options.sort_unstable();
        return options;
    };
    if verb == "admin" && c.moderate {
        return match words.get(1) {
            None => to_vec(&MODERATED),
            Some(verb) if MODERATED.contains(&verb.to_ascii_lowercase().as_str()) => {
                let mut values = suggest(s, &c.acting(), &words[1..]);
                values.retain(|value| value != "all");
                values
            }
            Some(_) => vec![],
        };
    }
    match (verb.as_str(), words.len()) {
        ("tutorial", 1) => (1..=tutorial_pages(c).len())
            .map(|page| page.to_string())
            .collect(),
        ("modify", 1) if c.manage => to_vec(&["title", "desc", "status"]),
        ("modify", 2) if c.manage => ids(true),
        ("modify", 3)
            if c.manage
                && words[1].eq_ignore_ascii_case("status")
                && id(&words[2])
                    .ok()
                    .and_then(|id| s.projects.rows.get(&id))
                    .is_some_and(|p| c.owns(p)) =>
        {
            to_vec(&Status::VALUES)
        }
        ("place" | "recenter" | "expand" | "shrink", 1) if c.manage && c.uuid.is_some() => ids(true),
        ("pin" | "unpin", 1) if c.acting => {
            let rows = s.projects.rows.iter();
            let may = rows.filter(|(_, p)| p.pinned == (verb == "unpin"));
            may.map(|(id, _)| format_id(*id)).collect()
        }
        ("delete", 1) if c.manage => {
            let rows = s.projects.rows.iter();
            let may = rows.filter(|(_, p)| c.owns(p) || p.expired());
            may.map(|(id, _)| format_id(*id)).collect()
        }
        ("delete", 2)
            if c.manage
                && id(&words[1]).ok().is_some_and(|id| {
                    let who = c.uuid.clone().unwrap_or_else(|| "console".into());
                    s.projects.rows.get(&id).is_some_and(|p| c.owns(p) || p.expired())
                        && s.confirmations
                            .get(&(who, id))
                            .is_some_and(|expires| *expires > now())
                }) =>
        {
            to_vec(&["confirm"])
        }
        ("renew", 1) if c.manage => {
            let mut v = ids(true);
            if c.uuid.is_some() {
                v.insert(0, "all".into());
            }
            v
        }
        ("info", 1) if c.discover => ids(false),
        ("info", 2) if c.discover => to_vec(&["full"]),
        ("center", 1) if c.discover => placed(),
        ("direction", 1) if c.discover && c.uuid.is_some() => to_vec(&["set", "clear"]),
        ("direction", 2)
            if c.discover && c.uuid.is_some() && words[1].eq_ignore_ascii_case("set") =>
        {
            placed()
        }
        ("vote" | "unvote", 1) if c.vote && c.uuid.is_some() => ids(false),
        ("list", 1) if c.discover => names(),
        ("scoreboard", 1) if c.scoreboard && c.uuid.is_some() => to_vec(&["on", "off"]),
        ("location", 1) if c.uuid.is_some() => to_vec(&["on", "off"]),
        ("waypoints", 1) if c.discover && c.uuid.is_some() => to_vec(&["on", "off"]),
        ("search", _) if c.discover => match words.last().map(String::as_str) {
            Some("-p") => names(),
            Some("-s") => to_vec(&Status::VALUES),
            Some("-w") => {
                let mut worlds: BTreeSet<_> = c.worlds.values().cloned().collect();
                worlds.extend(
                    s.projects
                        .rows
                        .values()
                        .filter_map(|p| p.world_name.clone()),
                );
                worlds.into_iter().collect()
            }
            _ => ["-t", "-p", "-s", "-w", "-n", "--page"]
                .into_iter()
                .filter(|flag| {
                    (*flag != "-n" || c.uuid.is_some()) && !words.iter().any(|word| word == flag)
                })
                .map(str::to_owned)
                .collect(),
        },
        _ => vec![],
    }
}
pub fn command_node() -> pumpkin_plugin_api::command::CommandNode {
    pumpkin_plugin_api::command::CommandNode::argument(
        "input",
        &ArgumentType::String(StringType::Greedy),
    )
    .suggest(Suggestions)
    .execute(Commands)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
    };
    const ALICE: &str = "550e8400-e29b-41d4-a716-446655440000";
    const BOB: &str = "550e8400-e29b-41d4-a716-446655440010";
    const WORLD: &str = "550e8400-e29b-41d4-a716-446655440100";
    const T: u64 = 1_900_000_000_000;
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "atlas-commands-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn caller(id: &str, name: &str) -> Caller {
        Caller {
            uuid: Some(id.into()),
            name: name.into(),
            discover: true,
            manage: true,
            admin: false,
            moderate: false,
            acting: false,
            vote: true,
            scoreboard: true,
            location: Some(Location {
                world: WORLD.into(),
                name: "test (minecraft:overworld)".into(),
                chunk: (0, 0),
            }),
            facing: Facing::East,
            worlds: BTreeMap::new(),
        }
    }
    fn call(s: &mut State, c: &Caller, input: &str, time: u64) -> Result<Outcome, String> {
        let (parts, quoted) = lex(input)?;
        run(s, c, &parts, &quoted, time, 0)
    }

    #[test]
    fn ownership_confirmation_and_votes_are_enforced() {
        let tmp = Temp::new();
        let mut s = State::open(&tmp.0).unwrap();
        let alice = caller(ALICE, "Alice");
        let mut bob = caller(BOB, "Bob");
        call(&mut s, &alice, "start New Town", T).unwrap();
        assert!(call(&mut s, &bob, "place 0000", T).is_err());
        call(&mut s, &alice, "place 0000", T).unwrap();
        assert!(call(&mut s, &alice, "delete 0000 confirm", T).is_err());
        call(&mut s, &alice, "delete 0000", T).unwrap();
        bob.admin = true;
        assert!(call(&mut s, &bob, "delete 0000 confirm", T).is_err());
        call(&mut s, &bob, "modify title 0000 Central Station", T).unwrap();
        call(&mut s, &alice, "start Farm", T).unwrap();
        let second = *s.projects.rows.keys().next_back().unwrap();
        call(&mut s, &bob, &format!("vote {}", format_id(second)), T).unwrap();
        call(&mut s, &bob, &format!("vote {}", format_id(second)), T).unwrap();
        assert_eq!(s.projects.rows[&second].voters.len(), 1);
        let dash = call(&mut s, &alice, "dashboard", T).unwrap();
        assert!(dash.lines[1].contains("Farm"));
        call(&mut s, &alice, "delete 0000 confirm", T + 1).unwrap();
        assert!(!s.projects.rows.contains_key(&0));
        call(&mut s, &alice, &format!("delete {}", format_id(second)), T).unwrap();
        assert!(
            call(
                &mut s,
                &alice,
                &format!("delete {} confirm", format_id(second)),
                T + CONFIRM_MS
            )
            .is_err()
        );
    }

    #[test]
    fn moderators_manage_projects_of_others() {
        let tmp = Temp::new();
        let mut s = State::open(&tmp.0).unwrap();
        let alice = caller(ALICE, "Alice");
        let mut bob = caller(BOB, "Bob");
        call(&mut s, &alice, "start Farm", T).unwrap();
        assert!(call(&mut s, &bob, "admin modify title 0000 Mill", T).is_err());
        assert!(suggest(&s, &bob, &["admin".into()]).is_empty());
        bob.moderate = true;
        assert!(call(&mut s, &bob, "modify title 0000 Mill", T).is_err());
        for command in [
            "modify title 0000 Old Mill",
            "modify desc 0000 \"\"",
            "MODIFY status 0000 building",
            "place 0000",
            "expand 0000 2",
            "shrink 0000 1",
            "renew 0000",
        ] {
            call(&mut s, &bob, &format!("admin {command}"), T).unwrap();
        }
        let p = &s.projects.rows[&0];
        assert_eq!((p.title.as_str(), p.owner_uuid.as_str()), ("Old Mill", ALICE));
        for command in ["admin", "admin reload", "admin start X", "admin renew all", "reload"] {
            assert!(call(&mut s, &bob, command, T).is_err(), "{command}");
        }
        let ids = suggest(&s, &bob, &["admin".into(), "renew".into()]);
        assert_eq!(ids, ["0000"]);
        let ask = call(&mut s, &bob, "admin delete 0000", T).unwrap();
        assert!(ask.lines[0].contains("/project admin delete 0000 confirm"));
        assert!(call(&mut s, &bob, "delete 0000 confirm", T).is_err());
        call(&mut s, &bob, "admin delete 0000 confirm", T).unwrap();
        assert!(s.projects.rows.is_empty());
    }

    #[test]
    fn anyone_deletes_expired_projects() {
        let tmp = Temp::new();
        let mut s = State::open(&tmp.0).unwrap();
        let (alice, bob) = (caller(ALICE, "Alice"), caller(BOB, "Bob"));
        call(&mut s, &alice, "start Farm", T).unwrap();
        let delete = |s: &mut State, time| {
            call(s, &bob, "delete 0000", time)?;
            call(s, &bob, "delete 0000 confirm", time)
        };
        assert!(delete(&mut s, T).is_err());
        call(&mut s, &alice, "modify status 0000 abandoned", T).unwrap();
        assert!(delete(&mut s, T).is_err(), "abandoned by choice");
        call(&mut s, &alice, "modify status 0000 building", T).unwrap();
        let later = T + s.config.period;
        assert!(delete(&mut s, later - 1).is_err());
        call(&mut s, &bob, "delete 0000", later).unwrap();
        assert_eq!(s.projects.rows[&0].status, Status::Abandoned);
        assert_eq!(suggest(&s, &bob, &["delete".into()]), ["0000"]);
        assert!(call(&mut s, &bob, "modify title 0000 Mine", later).is_err());
        s.renew_owned(ALICE, later);
        assert!(call(&mut s, &bob, "delete 0000 confirm", later).is_err());
        let later = later + s.config.period;
        delete(&mut s, later).unwrap();
        assert!(s.projects.rows.is_empty());
    }

    #[test]
    fn joining_renews_what_one_owns() {
        let tmp = Temp::new();
        let mut s = State::open(&tmp.0).unwrap();
        let (alice, bob) = (caller(ALICE, "Alice"), caller(BOB, "Bob"));
        for title in ["Planned", "Done", "Dropped"] {
            call(&mut s, &alice, &format!("start {title}"), T).unwrap();
        }
        call(&mut s, &bob, "start Other", T).unwrap();
        let id = |s: &State, title: &str| {
            let found = s.projects.rows.iter().find(|(_, p)| p.title == title);
            *found.unwrap().0
        };
        let (done, dropped) = (id(&s, "Done"), id(&s, "Dropped"));
        let status = |id, to| format!("modify status {} {to}", format_id(id));
        call(&mut s, &alice, &status(done, "done"), T).unwrap();
        call(&mut s, &alice, &status(dropped, "abandoned"), T).unwrap();
        let later = T + s.config.period + 1;
        s.expire(later);
        assert_eq!(s.renew_owned(ALICE, later), (1, 2));
        let at = |title| s.projects.rows[&id(&s, title)].clone();
        assert_eq!(at("Planned").status, Status::Planned);
        assert_eq!(at("Planned").renew_by, Some(later + s.config.period));
        assert_eq!(at("Done").status, Status::Done);
        assert_eq!(at("Dropped").status, Status::Abandoned);
        assert_eq!(at("Other").status, Status::Abandoned);
    }

    #[test]
    fn location_is_shown_until_turned_off() {
        let tmp = Temp::new();
        let mut s = State::open(&tmp.0).unwrap();
        let alice = caller(ALICE, "Alice");
        let mut steps = vec![];
        for command in ["location", "location", "location OFF", "location on"] {
            call(&mut s, &alice, command, T).unwrap();
            steps.push(s.players[ALICE].location_shown);
        }
        assert_eq!(steps, [Some(false), Some(true), Some(false), Some(true)]);
        assert!(call(&mut s, &alice, "location maybe", T).is_err());
    }

    #[test]
    fn waypoints_are_on_until_turned_off() {
        let tmp = Temp::new();
        let mut s = State::open(&tmp.0).unwrap();
        let mut alice = caller(ALICE, "Alice");
        let mut steps = vec![];
        for command in ["waypoints", "waypoints", "waypoints OFF", "waypoints on"] {
            call(&mut s, &alice, command, T).unwrap();
            steps.push(s.players[ALICE].waypoints_enabled);
        }
        assert_eq!(steps, [Some(false), Some(true), Some(false), Some(true)]);
        assert!(call(&mut s, &alice, "waypoints maybe", T).is_err());
        alice.discover = false;
        assert!(call(&mut s, &alice, "waypoints off", T).is_err());
    }

    #[test]
    fn center_uses_current_bounds_and_titles_are_unique_across_owners() {
        let tmp = Temp::new();
        let mut s = State::open(&tmp.0).unwrap();
        let alice = caller(ALICE, "Alice");
        let bob = caller(BOB, "Bob");
        call(&mut s, &alice, "start Main Farm", T).unwrap();
        assert!(
            matches!(call(&mut s, &bob, "start main farm", T), Err(e) if e.contains("already in use"))
        );
        assert!(matches!(call(&mut s, &bob, "center 0000", T), Err(e) if e.contains("not placed")));
        call(&mut s, &alice, "place 0000", T).unwrap();
        call(&mut s, &alice, "expand 0000 3", T).unwrap();
        assert_eq!(s.projects.rows[&0].region().unwrap().reaches(), [3; 4]);
        assert!(call(&mut s, &alice, "expand 0000 2", T).is_err());
        call(&mut s, &alice, "shrink 0000 1", T).unwrap();
        let mut console = caller(BOB, "Bob");
        console.uuid = None;
        console.location = None;
        let result = call(&mut s, &console, "center 0000", T).unwrap();
        assert!(result.lines[0].contains("test (minecraft:overworld): X 0, Z 8"));
        assert_eq!(suggest(&s, &console, &["center".into()]), ["0000"]);
        console.discover = false;
        assert!(call(&mut s, &console, "center 0000", T).is_err());
        call(&mut s, &bob, "start Another Farm", T).unwrap();
        let other = format_id(*s.projects.rows.keys().next_back().unwrap());
        assert!(call(&mut s, &bob, &format!("modify title {other} MAIN FARM"), T).is_err());
        call(&mut s, &alice, "modify title 0000 MAIN FARM", T).unwrap();
        call(&mut s, &alice, "modify title 0000 Railway", T).unwrap();
        call(&mut s, &bob, &format!("modify title {other} Main Farm"), T).unwrap();
        call(&mut s, &bob, &format!("delete {other}"), T).unwrap();
        call(&mut s, &bob, &format!("delete {other} confirm"), T).unwrap();
        call(&mut s, &alice, "start Main Farm", T).unwrap();
    }

    #[test]
    fn command_limit_is_atomic_and_lowering_it_does_not_block_existing_projects() {
        let tmp = Temp::new();
        let s = Arc::new(Mutex::new(State::open(&tmp.0).unwrap()));
        let workers: Vec<_> = (0..16)
            .map(|i| {
                let s = s.clone();
                std::thread::spawn(move || {
                    call(
                        &mut s.lock().unwrap(),
                        &caller(ALICE, "Alice"),
                        &format!("start Project {i}"),
                        T,
                    )
                    .is_ok()
                })
            })
            .collect();
        let count = workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .filter(|value| *value)
            .count();
        assert_eq!(count, 10);
        let mut s = s.lock().unwrap();
        s.config.owner_limit = 1;
        assert!(call(&mut s, &caller(ALICE, "Alice"), "start Another project", T).is_err());
        let id = *s.projects.rows.keys().next().unwrap();
        call(
            &mut s,
            &caller(ALICE, "Alice"),
            &format!("modify desc {} \"\"", format_id(id)),
            T,
        )
        .unwrap();
    }

    #[test]
    fn recentering_keeps_the_size() {
        let at = |chunk| {
            let region = Region { min: (0, 0), max: (4, 1), ..Region::single("a".into(), "a".into(), (1, 1)) };
            region.recenter("b".into(), "b".into(), chunk).unwrap()
        };
        let moved = at((-10, 20));
        assert_eq!((moved.min, moved.max, moved.origin), ((-12, 20), (-8, 21), (-10, 20)));
        assert_eq!((moved.world.as_str(), moved.dimensions()), ("b", (5, 2)));
        assert_eq!(at((0, 0)).center_blocks().0, 8);
    }
    #[test]
    fn tutorial_walks_through_available_features_one_page_at_a_time() {
        let tmp = Temp::new();
        let mut s = State::open(&tmp.0).unwrap();
        let mut player = caller(ALICE, "Alice");
        let intro = call(&mut s, &player, "tutorial", T).unwrap();
        assert_eq!(intro.lines[0], "Atlas tutorial 1/7 · What is Atlas?");
        assert_eq!(intro.lines.last().unwrap(), "Next: /project tutorial 2");
        let page = call(&mut s, &player, "tutorial 4", T).unwrap();
        assert!(page.lines[0].contains("Share your own build"));
        assert!(
            page.lines
                .iter()
                .any(|line| line.contains("/project place <id>"))
        );
        assert!(call(&mut s, &player, "tutorial 8", T).is_err());
        assert!(call(&mut s, &player, "tutorial 0", T).is_err());
        player.manage = false;
        let pages = suggest(&s, &player, &["tutorial".into()]);
        assert_eq!(pages, ["1", "2", "3", "4", "5"]);
        let page = call(&mut s, &player, "tutorial 5", T).unwrap();
        assert!(page.lines[0].contains("See projects as you travel"));
        assert_eq!(
            page.lines.last().unwrap(),
            "Command reference: /project help"
        );
    }

    #[test]
    fn search_and_info_use_compact_output_with_full_details_on_request() {
        let tmp = Temp::new();
        let mut s = State::open(&tmp.0).unwrap();
        let alice = caller(ALICE, "Alice");
        call(&mut s, &alice, "start Central Station", T).unwrap();
        let unplaced = call(&mut s, &alice, "info 0000", T).unwrap();
        assert!(unplaced.lines.iter().any(|line| line == "Not placed"));
        assert!(
            !unplaced
                .lines
                .iter()
                .any(|line| line.starts_with("Description:"))
        );
        call(&mut s, &alice, "place 0000", T).unwrap();
        call(&mut s, &alice, "modify desc 0000 Main railway station", T).unwrap();
        let info = call(&mut s, &alice, "info 0000", T).unwrap();
        assert_eq!(info.lines[0], "Central Station [0000]");
        assert!(
            info.lines
                .iter()
                .any(|line| line.contains("Main railway station"))
        );
        assert!(info.lines.iter().any(|line| line.ends_with("1×1 chunks")));
        assert!(!info.lines.join(" ").contains(ALICE));
        let full = call(&mut s, &alice, "info 0000 full", T).unwrap();
        for detail in [
            "World UUID:",
            "Origin chunk:",
            "Bounds:",
            "Created:",
            "Updated:",
            "Last renewed:",
            "Renew by:",
            ALICE,
        ] {
            assert!(
                full.lines.iter().any(|line| line.contains(detail)),
                "{detail}"
            );
        }
        let search = call(&mut s, &alice, "search Central", T).unwrap();
        assert_eq!(
            search.lines[1..],
            [
                "0000  Central Station · Planned",
                "Details: /project info <id>"
            ]
        );
        let next_search = T + s.config.cooldown;
        let empty = call(&mut s, &alice, "search Absent", next_search).unwrap();
        assert_eq!(empty.lines, ["No projects found."]);
    }

    #[test]
    fn filters_cooldown_and_location_checks_operate_on_valid_requests() {
        let tmp = Temp::new();
        let mut s = State::open(&tmp.0).unwrap();
        let alice = caller(ALICE, "Alice");
        call(&mut s, &alice, "start Central Station", T).unwrap();
        call(&mut s, &alice, "place 0000", T).unwrap();
        assert!(call(&mut s, &alice, "search -p", T).is_err());
        assert!(call(&mut s, &alice, "search -x", T).is_err());
        assert!(call(&mut s, &alice, "search -p Alice --page 0", T).is_err());
        let result = call(&mut s, &alice, "search -p Alice -s planned -n", T).unwrap();
        assert!(result.lines[1].contains("Central Station"));
        assert!(call(&mut s, &alice, "search -t Central", T).is_err());
        let time = T + s.config.cooldown;
        assert!(
            call(
                &mut s,
                &alice,
                "search \"Central Station\" -t --page 2",
                time
            )
            .unwrap()
            .lines[0]
                .contains("out of range")
        );
        call(&mut s, &alice, "expand 0000 3", time).unwrap();
        let mut away = caller(ALICE, "Alice");
        away.location.as_mut().unwrap().chunk = (4, 0);
        assert!(call(&mut s, &away, "shrink 0000 1", time).is_err());
        away.location.as_mut().unwrap().chunk = (3, 0);
        assert!(
            call(&mut s, &away, "shrink 0000 1", time).unwrap().lines[1]
                .contains("no longer includes")
        );
    }
}
