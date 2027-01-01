mod commands;
mod config;
mod direction;
mod journeymap;
mod menu;
mod model;
mod players;
mod server_waypoint;
mod sidebar;
mod state;
mod storage;
mod xaero;

use commands::{ADMIN, Commands, DISCOVER, MANAGE, MODERATE, SCOREBOARD, VOTE};
use pumpkin_plugin_api::{
    Context, EventHandler, Player, Plugin, PluginMetadata, Server,
    command::Command,
    events::{
        EventPriority, EventRef, PlayerChangedWorldEvent, PlayerJoinEvent, PlayerLeaveEvent,
        PlayerMoveEvent, PlayerTeleportEvent,
    },
    permission::{Permission, PermissionDefault, PermissionLevel},
    permissions, register_plugin, scheduler,
    text::TextComponent,
    uuid,
};
use state::{Location, STATE, State, with};
use std::{
    path::Path,
    sync::atomic::{AtomicU32, Ordering},
};
use storage::now;

static SAVE_TASK: AtomicU32 = AtomicU32::new(u32::MAX);
static EXPIRY_TASK: AtomicU32 = AtomicU32::new(u32::MAX);
static PLAYERS_TASK: AtomicU32 = AtomicU32::new(u32::MAX);
static MAP_TASK: AtomicU32 = AtomicU32::new(u32::MAX);
const MAP_TICKS: u32 = 5;
struct Atlas;
impl Plugin for Atlas {
    fn new() -> Self {
        Self
    }
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "Atlas".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["Toolbelts".into()],
            description: "Chunk projects, discovery, voting, and a personal sidebar".into(),
            dependencies: vec![],
            permissions: vec![
                permissions::FS_READ_DATA.into(),
                permissions::FS_WRITE_DATA.into(),
            ],
        }
    }
    async fn on_load(&self, context: Context) -> Result<(), String> {
        let data = context.get_data_folder();
        let state = State::open(Path::new(&data))?;
        *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(state);
        journeymap::open(Path::new(&data));
        for (node, description, default) in [
            (
                "Atlas:use",
                "Access the Atlas command",
                PermissionDefault::Allow,
            ),
            (
                DISCOVER,
                "Discover Atlas projects",
                PermissionDefault::Allow,
            ),
            (
                MANAGE,
                "Manage your Atlas projects",
                PermissionDefault::Allow,
            ),
            (VOTE, "Vote on Atlas projects", PermissionDefault::Allow),
            (
                SCOREBOARD,
                "Enable a personal Atlas sidebar",
                PermissionDefault::Allow,
            ),
            (
                MODERATE,
                "Manage the Atlas projects of others with /project admin",
                PermissionDefault::Op(PermissionLevel::Two),
            ),
            (
                journeymap::NODE,
                "Change the server settings and the waypoints of others in JourneyMap",
                PermissionDefault::Op(PermissionLevel::Two),
            ),
            (
                ADMIN,
                "Manage all Atlas projects and configuration",
                PermissionDefault::Op(PermissionLevel::Four),
            ),
        ] {
            context.register_permission(&Permission {
                node: node.into(),
                description: description.into(),
                default,
                children: vec![],
            })?;
        }
        context.register_event_handler(Join, EventPriority::Lowest, false);
        context.register_event_handler(Leave, EventPriority::Lowest, false);
        context.register_event_handler(Move, EventPriority::Lowest, false);
        context.register_event_handler(Teleport, EventPriority::Lowest, false);
        context.register_event_handler(WorldChange, EventPriority::Lowest, false);
        context.register_event_handler(menu::Click, EventPriority::Normal, true);
        context.register_event_handler(menu::Drag, EventPriority::Normal, true);
        context.register_event_handler(menu::Close, EventPriority::Normal, false);
        context.register_event_handler(journeymap::Register, EventPriority::Lowest, false);
        context.register_event_handler(journeymap::Payload, EventPriority::Lowest, false);
        context.register_event_handler(journeymap::Death, EventPriority::Lowest, false);
        context
            .register_command(
                Command::new(
                    &["project".into(), "proj".into(), "p".into()],
                    "Atlas project management and discovery",
                )
                .execute(Commands)
                .then(commands::command_node()),
                "Atlas:use".into(),
            )
            .await;
        let online = context.get_server().get_all_players();
        journeymap::resume(&online).await;
        xaero::resume(&online).await;
        server_waypoint::resume(&online).await;
        for p in &online {
            joined(p).await;
        }
        SAVE_TASK.store(
            scheduler::schedule_repeating_task(40, 40, |server| async move {
                storage_tick();
                journeymap::tick(&server).await;
                server_waypoint::tick(&server).await;
            }),
            Ordering::Relaxed,
        );
        PLAYERS_TASK.store(
            scheduler::schedule_repeating_task(1, 1, |server| async move {
                players::tick(&server).await;
                direction::tick(&server);
            }),
            Ordering::Relaxed,
        );
        MAP_TASK.store(
            scheduler::schedule_repeating_task(
                MAP_TICKS.into(),
                MAP_TICKS.into(),
                |server| async move { journeymap::step(&server, MAP_TICKS).await },
            ),
            Ordering::Relaxed,
        );
        EXPIRY_TASK.store(
            scheduler::schedule_repeating_task(1200, 1200, |server| async move {
                let time = now();
                let checked = with(|s| {
                    if time.saturating_sub(s.last_check) >= s.config.interval {
                        s.last_check = time;
                        s.expire(time);
                        s.confirmations.retain(|_, until| *until > time);
                        s.cooldowns.retain(|_, until| *until > time);
                        return Ok(true);
                    }
                    Ok(false)
                });
                // Projects may have expired where players stand.
                if checked.unwrap_or(false) {
                    sidebar::refresh_all(&server).await;
                }
            }),
            Ordering::Relaxed,
        );
        Ok(())
    }
    async fn on_unload(&self, context: Context) -> Result<(), String> {
        for task in [&SAVE_TASK, &EXPIRY_TASK, &PLAYERS_TASK, &MAP_TASK] {
            let id = task.swap(u32::MAX, Ordering::Relaxed);
            if id != u32::MAX {
                scheduler::cancel_task(id);
            }
        }
        menu::close_all(&context.get_server()).await;
        for p in context.get_server().get_all_players() {
            sidebar::hide(&p);
        }
        journeymap::close();
        state::flush();
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if state.as_ref().is_some_and(State::has_dirty) {
            tracing::error!(
                "Atlas shut down with unsaved changes. See the preceding storage error."
            );
        }
        state.take();
        Ok(())
    }
}

fn storage_tick() {
    state::flush();
}
pub fn player_id(p: &Player) -> String {
    uuid::to_string(p.get_id())
}
pub fn location(p: &Player) -> Location {
    let world = p.get_world();
    let name = world.get_name();
    let dim = world.get_dimension();
    let (x, _, z) = p.get_position();
    Location {
        world: model::world_uuid(&name, &dim),
        name: format!("{name} ({dim})"),
        chunk: model::chunk_of(x, z),
    }
}

async fn joined(p: &Player) {
    let id = player_id(p);
    let name = p.get_name();
    let time = now();
    let warnings = with(|s| {
        let entry = s.players.entry(id.clone()).or_default();
        if entry.name.as_ref() != Some(&name) {
            entry.name = Some(name);
            s.player_changed();
        }
        s.expire(time);
        if s.config.join_renew {
            s.renew_owned(&id, time);
        }
        if s.config.warn == 0 {
            return Ok(vec![]);
        }
        Ok(s.projects
            .owners
            .get(&id)
            .into_iter()
            .flatten()
            .filter_map(|id| {
                let project = &s.projects.rows[id];
                if project.status == model::Status::Abandoned
                    || s.config.exempt.contains(&project.status)
                {
                    return None;
                }
                let remaining = project.renew_by?.saturating_sub(time);
                (remaining > 0 && remaining <= s.config.warn).then(|| {
                    format!(
                        "{} expires in {}",
                        model::format_id(*id),
                        commands::duration(remaining)
                    )
                })
            })
            .collect::<Vec<_>>())
    })
    .unwrap_or_default();
    if !warnings.is_empty()
        && (p.has_permission(DISCOVER.into()).await || p.has_permission(ADMIN.into()).await)
    {
        for warning in warnings.into_iter().take(10) {
            p.send_system_message(
                TextComponent::text(&format!("Atlas: {warning}. Use /project renew <id>.")),
                false,
            );
        }
    }
    if sidebar::allowed(p).await {
        sidebar::refresh(p, true);
    }
}
struct Join;
impl EventHandler<PlayerJoinEvent> for Join {
    async fn handle(&self, _: Server, event: EventRef<'_, PlayerJoinEvent>) {
        if let Ok(e) = event.get() {
            joined(&e.player).await;
        }
    }
}
struct Leave;
impl EventHandler<PlayerLeaveEvent> for Leave {
    async fn handle(&self, _: Server, event: EventRef<'_, PlayerLeaveEvent>) {
        if let Ok(e) = event.get() {
            sidebar::hide(&e.player);
            let id = player_id(&e.player);
            journeymap::leave(&id);
            xaero::forget(&id);
            server_waypoint::forget(&id);
            players::forget(&id);
            menu::forget(&id);
            let _ = with(|s| {
                s.positions.remove(&id);
                s.confirmations.retain(|(owner, _), _| owner != &id);
                Ok(())
            });
        }
    }
}
struct Move;
impl EventHandler<PlayerMoveEvent> for Move {
    async fn handle(&self, _: Server, event: EventRef<'_, PlayerMoveEvent>) {
        if let Ok(e) = event.get() {
            if e.cancelled {
                return;
            }
            let from = model::chunk_of(e.from_position.0, e.from_position.2);
            let to = model::chunk_of(e.to_position.0, e.to_position.2);
            if from != to {
                transition(&e.player, Some(to)).await;
            }
        }
    }
}
struct Teleport;
impl EventHandler<PlayerTeleportEvent> for Teleport {
    async fn handle(&self, _: Server, event: EventRef<'_, PlayerTeleportEvent>) {
        if let Ok(e) = event.get() {
            if !e.cancelled {
                let id = e.player.get_id();
                scheduler::schedule_delayed_task(1, move |server| async move {
                    if let Some(p) = server.get_player_by_uuid(id) {
                        transition(&p, None).await;
                    }
                });
            }
        }
    }
}
struct WorldChange;
impl EventHandler<PlayerChangedWorldEvent> for WorldChange {
    async fn handle(&self, _: Server, event: EventRef<'_, PlayerChangedWorldEvent>) {
        if let Ok(e) = event.get() {
            if !e.cancelled {
                transition(&e.player, None).await;
            }
        }
    }
}
async fn transition(p: &Player, target: Option<model::Chunk>) {
    let id = player_id(p);
    let enabled = with(|s| Ok(s.scoreboard(&id))).unwrap_or(false);
    if !enabled {
        return;
    }
    let mut position = location(p);
    if let Some(target) = target {
        position.chunk = target;
    }
    if sidebar::allowed(p).await {
        sidebar::refresh_at(p, position, false);
    } else {
        sidebar::hide(p);
    }
}

register_plugin!(Atlas);

#[cfg(test)]
mod tests;
