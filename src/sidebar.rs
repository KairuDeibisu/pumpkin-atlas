use crate::{
    commands::{SCOREBOARD, clean},
    location,
    model::Region,
    player_id,
    state::{Location, with},
};
use pumpkin_plugin_api::{
    Player, Server,
    scoreboard::{BedrockDisplaySlot, BedrockSortOrder, DisplaySlot, NumberFormat, RenderType},
    text::TextComponent,
};
use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex},
};

const OBJECTIVE: &str = "atlas_projects";
const LIMIT: usize = 15;
const WIDTH: usize = 40;
struct Shown {
    title: String,
    entries: Vec<String>,
    previous: Option<String>,
}
static SHOWN: LazyLock<Mutex<BTreeMap<String, Shown>>> = LazyLock::new(Default::default);

fn truncate(s: &str, units: usize) -> String {
    let mut used = 0;
    s.chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= units
        })
        .collect()
}
pub fn entries(mut titles: Vec<(u16, String)>) -> Vec<String> {
    titles.sort_by_cached_key(|(id, title)| (title.to_lowercase(), *id));
    let excess = titles.len().saturating_sub(LIMIT - 1);
    let take = if titles.len() > LIMIT {
        LIMIT - 1
    } else {
        LIMIT
    };
    let mut names: Vec<String> = titles
        .into_iter()
        .take(take)
        .map(|(_, s)| clean(&s).replace('\u{200b}', ""))
        .collect();
    if excess > 1 {
        names.push(format!("+{excess} more"));
    }
    let mut output: Vec<String> = vec![];
    for name in names {
        let base = truncate(&name, WIDTH);
        let mut unique = base.clone();
        let mut suffix = 0;
        while output.contains(&unique) {
            suffix += 1;
            unique = format!(
                "{}{}",
                truncate(&base, WIDTH - suffix),
                "\u{200b}".repeat(suffix)
            );
        }
        output.push(unique);
    }
    output
}

pub async fn refresh_all(server: &Server) {
    for player in server.get_all_players() {
        if allowed(&player).await {
            refresh(&player, true);
        } else {
            hide(&player);
        }
    }
}
pub async fn refresh_affected(server: &Server, areas: &[Region]) {
    let ids = with(|s| {
        Ok(s.positions
            .iter()
            .filter(|(_, p)| {
                areas
                    .iter()
                    .any(|r| r.world == p.world && r.distance(p.chunk) == 0)
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>())
    })
    .unwrap_or_default();
    for id in ids {
        if let Some(p) =
            pumpkin_plugin_api::uuid::parse(&id).and_then(|id| server.get_player_by_uuid(id))
        {
            if allowed(&p).await {
                refresh(&p, true);
            } else {
                hide(&p);
            }
        }
    }
}

pub fn refresh(p: &Player, force: bool) {
    refresh_at(p, location(p), force);
}
pub fn refresh_at(p: &Player, pos: Location, force: bool) {
    let id = player_id(p);
    let snapshot = with(|s| {
        if !force && s.positions.get(&id) == Some(&pos) {
            return Ok(None);
        }
        s.positions.insert(id.clone(), pos.clone());
        let data = if s.scoreboard(&id) {
            s.projects
                .nearby(&pos.world, pos.chunk, 0)
                .into_iter()
                .map(|(_, id)| (id, s.projects.rows[&id].title.clone()))
                .collect()
        } else {
            Vec::new()
        };
        Ok(Some((s.config.scoreboard_title.clone(), entries(data))))
    })
    .ok()
    .flatten();
    let Some((title, rows)) = snapshot else {
        return;
    };
    if rows.is_empty() {
        hide(p);
        return;
    }
    let old = SHOWN.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    let next = if let Some(java) = p.as_java() {
        let board = java.get_scoreboard();
        let active = board.get_objective_at_slot(DisplaySlot::Sidebar);
        match old {
            Some(previous) => {
                // If another plugin took the sidebar, leave it alone until Atlas is
                // hidden or the player explicitly toggles the preference again.
                if active.as_deref() == Some(OBJECTIVE)
                    && (previous.title != title || previous.entries != rows)
                {
                    if previous.title != title {
                        board.update_objective(
                            OBJECTIVE,
                            TextComponent::text(&clean(&title)),
                            RenderType::Integer,
                            Some(NumberFormat::Blank),
                        );
                    }
                    for line in &previous.entries {
                        if !rows.contains(line) {
                            board.remove_score(line, OBJECTIVE);
                        }
                    }
                    for (i, line) in rows.iter().enumerate() {
                        let score = (LIMIT - i) as i32;
                        if previous.entries.get(i) != Some(line) {
                            board.update_score(line, OBJECTIVE, score, None);
                        }
                    }
                }
                if active.as_deref() == Some(OBJECTIVE) {
                    Some(Shown {
                        title,
                        entries: rows,
                        previous: previous.previous,
                    })
                } else {
                    Some(previous)
                }
            }
            None => {
                if board.has_objective(OBJECTIVE) {
                    board.remove_objective(OBJECTIVE);
                }
                board.add_objective(
                    OBJECTIVE,
                    TextComponent::text(&clean(&title)),
                    RenderType::Integer,
                    Some(NumberFormat::Blank),
                );
                for (i, line) in rows.iter().enumerate() {
                    board.update_score(line, OBJECTIVE, (LIMIT - i) as i32, None);
                }
                board.set_display_slot(DisplaySlot::Sidebar, OBJECTIVE);
                Some(Shown {
                    title,
                    entries: rows,
                    previous: active,
                })
            }
        }
    } else if let Some(bedrock) = p.as_bedrock() {
        let board = bedrock.get_scoreboard();
        // Bedrock exposes no active display-slot getter. Avoid taking over a
        // sidebar when any other objective is present, and only remove our own.
        if board.get_objectives().iter().any(|name| name != OBJECTIVE) {
            if old.is_some() {
                board.remove_objective(OBJECTIVE);
            }
            None
        } else {
            if old.is_none() || !board.has_objective(OBJECTIVE) {
                board.add_objective(OBJECTIVE, &clean(&title), BedrockSortOrder::Descending);
                board.set_display_slot(BedrockDisplaySlot::Sidebar, OBJECTIVE);
            } else if old.as_ref().is_some_and(|v| v.title != title) {
                board.update_objective(OBJECTIVE, &clean(&title), BedrockSortOrder::Descending);
            }
            if let Some(old) = &old {
                for line in &old.entries {
                    if !rows.contains(line) {
                        board.remove_score(line, OBJECTIVE);
                    }
                }
            }
            for (i, line) in rows.iter().enumerate() {
                if old.as_ref().is_none_or(|v| v.entries.get(i) != Some(line)) {
                    board.update_score(line, OBJECTIVE, (LIMIT - i) as i32);
                }
            }
            Some(Shown {
                title,
                entries: rows,
                previous: None,
            })
        }
    } else {
        None
    };
    if let Some(next) = next {
        SHOWN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, next);
    }
}

pub fn hide(p: &Player) {
    let entry = SHOWN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&player_id(p));
    let Some(entry) = entry else { return };
    if let Some(java) = p.as_java() {
        let board = java.get_scoreboard();
        let owns = board.get_objective_at_slot(DisplaySlot::Sidebar).as_deref() == Some(OBJECTIVE);
        board.remove_objective(OBJECTIVE);
        if owns {
            if let Some(previous) = entry.previous.filter(|name| board.has_objective(name)) {
                board.set_display_slot(DisplaySlot::Sidebar, &previous);
            } else {
                board.clear_display_slot(DisplaySlot::Sidebar);
            }
        }
    } else if let Some(bedrock) = p.as_bedrock() {
        bedrock.get_scoreboard().remove_objective(OBJECTIVE);
    }
}

pub async fn allowed(p: &Player) -> bool {
    p.has_permission(SCOREBOARD.to_owned()).await
        || p.has_permission(crate::commands::ADMIN.to_owned()).await
}
