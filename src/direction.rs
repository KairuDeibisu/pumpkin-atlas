//! `/project direction`: an arrow above the hotbar that points to the center of a project.

use crate::{
    commands::clean,
    menu::{dimension, line},
    model::{Project, Region},
    state::with,
};
use pumpkin_plugin_api::{Server, common::NamedColor, text::TextComponent, uuid};
use std::{collections::HashMap, sync::Mutex};

/// Ticks between looking where players face.
const EVERY: u32 = 2;
/// Ticks after which the game would begin to fade the text.
const REPEAT: u32 = 20;
/// Blocks from the center at which someone has arrived.
const ARRIVED: f64 = 5.0;
/// From straight ahead to the right.
const ARROWS: [&str; 8] = ["⬆", "⬈", "➡", "⬊", "⬇", "⬋", "⬅", "⬉"];

/// What a player sees, and for how many ticks.
static SHOWN: Mutex<Option<HashMap<String, (Hint, u32)>>> = Mutex::new(None);

#[derive(Clone, Debug, PartialEq)]
enum Hint {
    Ahead(&'static str, String, u64),
    Elsewhere(String, String),
    Arrived(String),
    /// Cleared, or the project is gone.
    Nothing,
}

/// `dx` and `dz` lead from the player to the target. A yaw of 0 is south, 90 is west.
fn arrow(dx: f64, dz: f64, yaw: f32) -> &'static str {
    let turn = (-dx).atan2(dz).to_degrees() - f64::from(yaw);
    ARROWS[(turn.rem_euclid(360.0) / 45.0).round() as usize % 8]
}

fn hint(p: &Project, region: &Region, world: &str, (x, z): (f64, f64), yaw: f32) -> Hint {
    let title = clean(&p.title);
    if region.world != world {
        return Hint::Elsewhere(title, dimension(&region.name));
    }
    let center = region.center_blocks();
    let (dx, dz) = (center.0 as f64 - x, center.1 as f64 - z);
    let distance = dx.hypot(dz);
    if distance <= ARRIVED {
        Hint::Arrived(title)
    } else {
        Hint::Ahead(arrow(dx, dz, yaw), title, distance.round() as u64)
    }
}

fn text(hint: &Hint) -> TextComponent {
    match hint {
        Hint::Ahead(arrow, title, distance) => line(&format!("{arrow} "), NamedColor::Gold)
            .add_child(line(title, NamedColor::White))
            .add_child(line(&format!("  {distance} blocks"), NamedColor::Gray)),
        Hint::Elsewhere(title, world) => line(title, NamedColor::White)
            .add_child(line(&format!("  in {world}"), NamedColor::Gray)),
        Hint::Arrived(title) => line(&format!("You have arrived at {title}"), NamedColor::Green),
        Hint::Nothing => TextComponent::text(""),
    }
}

pub fn tick(server: &Server) {
    let mut guard = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let shown = guard.get_or_insert_default();
    let mut targets: HashMap<_, _> = with(|s| {
        Ok(s.directions.iter().map(|(player, id)| (player.clone(), Some(*id))).collect())
    })
    .unwrap_or_default();
    // Those who still see an arrow but have no target anymore.
    for id in shown.keys() {
        targets.entry(id.clone()).or_insert(None);
    }
    for (id, target) in targets {
        let Some(player) = uuid::parse(&id).and_then(|id| server.get_player_by_uuid(id)) else {
            shown.remove(&id);
            continue;
        };
        let age = shown.get(&id).map(|(_, age)| age + 1);
        if target.is_some() && age.is_some_and(|age| age % EVERY != 0) {
            shown.entry(id).and_modify(|(_, age)| *age += 1);
            continue;
        }
        let at = player.get_position();
        let world = crate::location(&player).world;
        let next = target
            .and_then(|target| {
                with(|s| {
                    Ok(s.projects.rows.get(&target).and_then(|p| {
                        Some(hint(p, &p.region()?, &world, (at.0, at.2), player.get_yaw()))
                    }))
                })
                .ok()
                .flatten()
            })
            .unwrap_or(Hint::Nothing);
        let same = shown.get(&id).is_some_and(|(hint, _)| *hint == next);
        if !same || age.is_none_or(|age| age >= REPEAT) {
            player.show_actionbar(text(&next));
            if matches!(next, Hint::Arrived(_) | Hint::Nothing) {
                // Arriving is said once and then left to fade.
                shown.remove(&id);
                _ = with(|s| Ok(s.directions.remove(&id)));
            } else {
                shown.insert(id, (next, 0));
            }
        } else {
            shown.entry(id).and_modify(|(_, age)| *age += 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows() {
        // Facing south: south is ahead, west to the right, north behind, east to the left.
        let around = [(0.0, 9.0), (-9.0, 9.0), (-9.0, 0.0), (-9.0, -9.0), (0.0, -9.0), (9.0, -9.0), (9.0, 0.0), (9.0, 9.0)];
        assert_eq!(around.map(|(x, z)| arrow(x, z, 0.0)), ARROWS);
        assert_eq!(arrow(-9.0, 0.0, 90.0), "⬆");
        assert_eq!(arrow(0.0, -9.0, -180.0), "⬆");
        assert_eq!(arrow(9.0, 0.0, 630.0), "⬆");
        assert_eq!(arrow(1.0, 9.0, 0.0), "⬆");
    }
}
