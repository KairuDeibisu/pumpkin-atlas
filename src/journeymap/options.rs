//! The settings of the mod's screen "Server Admin", with the names and values it uses.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

type Values = BTreeMap<String, String>;

enum Kind {
    Flag(bool),
    Whole(i32, i32, i32),
    /// One of these, by default the first.
    One(&'static [&'static str]),
}
use Kind::{Flag, One, Whole};

const WHO: Kind = One(&["ALL", "OPS", "NONE"]);

/// What each dimension can have its own values for.
const DIMENSION: &[(&str, Kind)] = &[
    ("minimapEnabled", Flag(true)),
    ("hideCoordinates", Flag(false)),
    ("globalWaypointsOnly", Flag(false)),
    ("teleport", One(&["OPS", "NONE", "ALL", "WAYPOINT_ONLY", "GLOBAL_ONLY"])),
    ("teleportEnabled", Flag(false)),
    ("crossDimTeleport", Flag(true)),
    ("surfaceRenderRange", Whole(0, 32, 0)),
    ("caveRenderRange", Whole(0, 32, 0)),
    ("surfaceMapping", WHO),
    ("topoMapping", WHO),
    ("biomeMapping", WHO),
    ("caveMapping", WHO),
    ("radarEnabled", WHO),
    ("playerRadarEnabled", Flag(true)),
    ("playerRadarNamesEnabled", Flag(true)),
    ("villagerRadarEnabled", Flag(true)),
    ("animalRadarEnabled", Flag(true)),
    ("mobRadarEnabled", Flag(true)),
];
/// Those of the whole server. Unlike in the mod, `useWorldId` is off by default, as turning it on
/// moves everyone to a new and empty map, and hidden players and spectators are hidden from all.
const GLOBAL: &[(&str, Kind)] = &[
    ("journeymapEnabled", Flag(true)),
    ("useWorldId", Flag(false)),
    ("viewOnlyServerProperties", Flag(true)),
    ("allowMultiplayerSettings", WHO),
    ("worldPlayerRadar", WHO),
    ("worldPlayerRadarUpdateTime", Whole(1, 20, 5)),
    ("seeUndergroundPlayers", WHO),
    ("hideOps", Flag(false)),
    ("opsSeeHiddenPlayers", Flag(false)),
    ("hideSpectators", Flag(true)),
    ("allowDeathPoints", Flag(true)),
    ("showInGameBeacons", Flag(true)),
    ("allowWaypoints", Flag(true)),
    ("playersManageGlobalWaypoints", Flag(false)),
    ("waypointTeleportOnly", Flag(false)),
    ("radarLateralDistance", Whole(16, 512, 512)),
    ("radarVerticalDistance", Whole(8, 320, 320)),
    ("maxAnimalsData", Whole(1, 128, 128)),
    ("maxAmbientCreaturesData", Whole(1, 128, 128)),
    ("maxMobsData", Whole(1, 128, 128)),
    ("maxPlayersData", Whole(1, 128, 128)),
    ("maxVillagersData", Whole(1, 128, 128)),
];
const ENABLED: &[(&str, Kind)] = &[("enabled", Flag(false))];
/// What the mod resolves for each player to all or none.
const RESOLVED: [&str; 6] =
    ["worldPlayerRadar", "radarEnabled", "surfaceMapping", "topoMapping", "biomeMapping", "caveMapping"];
const DIMENSIONS: usize = 64;

impl Kind {
    fn default(&self) -> String {
        match self {
            Flag(value) => value.to_string(),
            Whole(_, _, value) => value.to_string(),
            One(values) => values[0].into(),
        }
    }
    fn read(&self, value: &Value) -> Option<String> {
        let text = match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        match self {
            Flag(_) => text.parse::<bool>().ok().map(|v| v.to_string()),
            Whole(min, max, _) => {
                text.parse::<i32>().ok().map(|v| v.clamp(*min, *max).to_string())
            }
            One(values) => values.contains(&text.as_str()).then_some(text),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target<'a> {
    Global,
    Default,
    Dimension(&'a str),
}
impl<'a> Target<'a> {
    pub fn new(kind: i32, dimension: &'a str) -> Option<Self> {
        match kind {
            1 => Some(Self::Global),
            2 => Some(Self::Default),
            3 => Some(Self::Dimension(dimension)),
            _ => None, // 4 are those of other mods, which there are none of
        }
    }
    fn fields(self) -> impl Iterator<Item = &'static (&'static str, Kind)> {
        let own = if self == Self::Global { GLOBAL } else { ENABLED };
        own.iter().chain(DIMENSION)
    }
}

/// Only what was saved. The rest is as by default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    global: Values,
    default: Values,
    dimensions: BTreeMap<String, Values>,
}

impl Options {
    fn get(&self, target: Target, name: &str) -> String {
        let values = match target {
            Target::Global => &self.global,
            Target::Default => &self.default,
            Target::Dimension(name) => self.dimensions.get(name).unwrap_or(&self.default),
        };
        let kind = target.fields().find(|(field, _)| *field == name).map(|(_, kind)| kind);
        // Checked again, as the file may have been edited.
        let value = values.get(name).zip(kind);
        let value = value.and_then(|(value, kind)| kind.read(&Value::String(value.clone())));
        value.unwrap_or_else(|| kind.map(Kind::default).unwrap_or_default())
    }
    pub fn flag(&self, name: &str) -> bool {
        self.get(Target::Global, name) == "true"
    }
    pub fn whole(&self, name: &str) -> u64 {
        self.get(Target::Global, name).parse().unwrap_or_default()
    }
    pub fn allows(&self, name: &str, op: bool) -> bool {
        allows(&self.get(Target::Global, name), op)
    }
    /// Where the values for a dimension come from.
    fn source<'a>(&self, dimension: &'a str) -> Target<'a> {
        let target = Target::Dimension(dimension);
        if self.get(target, "enabled") == "true" { target } else { Target::Global }
    }
    /// The value for a dimension, which is that of the server unless it has its own.
    pub fn at(&self, dimension: &str, name: &str) -> String {
        self.get(self.source(dimension), name)
    }
    /// Whether to tell this player where others are.
    pub fn radar(&self, dimension: &str, op: bool) -> bool {
        self.allows("worldPlayerRadar", op)
            && allows(&self.at(dimension, "radarEnabled"), op)
            && self.at(dimension, "playerRadarEnabled") == "true"
    }
    pub fn global_only(&self, dimension: &str, op: bool) -> bool {
        !op && self.at(dimension, "globalWaypointsOnly") == "true"
    }

    /// All values, as the screen reads them.
    pub fn show(&self, target: Target) -> String {
        let show = |(name, _): &(&str, Kind)| ((*name).into(), self.get(target, name).into());
        Value::Object(target.fields().map(show).collect()).to_string()
    }
    /// Takes over what the screen sends. Returns whether anything changed.
    pub fn save(&mut self, target: Target, json: &str) -> Result<bool, String> {
        let new: Map<String, Value> = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let mut values = Values::new();
        for (name, kind) in target.fields() {
            let value = new.get(*name).and_then(|value| kind.read(value));
            values.insert((*name).into(), value.unwrap_or_else(|| self.get(target, name)));
        }
        let old = match target {
            Target::Global => &mut self.global,
            Target::Default => &mut self.default,
            Target::Dimension(name) => {
                let known = self.dimensions.contains_key(name);
                if !name.contains(':') || name.len() > 256 || !known && self.dimensions.len() >= DIMENSIONS {
                    return Err(format!("unknown dimension {name}"));
                }
                self.dimensions.entry(name.into()).or_default()
            }
        };
        let changed = *old != values;
        *old = values;
        Ok(changed)
    }

    /// The values for one player, as `PermissionsManager.buildPermissions` of the mod.
    pub fn permissions(&self, dimension: &str, op: bool) -> String {
        let mut map = Map::new();
        for (name, _) in GLOBAL {
            map.insert((*name).into(), self.get(Target::Global, name).into());
        }
        for (name, _) in DIMENSION {
            map.insert((*name).into(), self.at(dimension, name).into());
        }
        for name in RESOLVED {
            let allowed = map[name].as_str().is_some_and(|value| allows(value, op));
            map.insert(name.into(), if allowed { "ALL" } else { "NONE" }.into());
        }
        let settings = self.allows("allowMultiplayerSettings", op);
        map.insert("allowMultiplayerSettings".into(), if settings { "ALL" } else { "NONE" }.into());
        if op {
            map.insert("journeymapEnabled".into(), "true".into());
            map.insert("globalWaypointsOnly".into(), "false".into());
        }
        Value::Object(map).to_string()
    }
}

fn allows(value: &str, op: bool) -> bool {
    value == "ALL" || value == "OPS" && op
}

#[cfg(test)]
mod tests {
    use super::*;
    const HERE: &str = "minecraft:overworld";

    fn read(json: &str) -> Map<String, Value> {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn saves_and_shows() {
        let mut o = Options::default();
        let shown = read(&o.show(Target::Global));
        assert_eq!(shown.len(), GLOBAL.len() + DIMENSION.len());
        assert_eq!((&shown["useWorldId"], &shown["maxMobsData"]), (&"false".into(), &"128".into()));
        assert_eq!(read(&o.show(Target::Default))["enabled"], "false");
        let new = r#"{"configVersion":"6.0.12","worldPlayerRadar":"OPS","maxMobsData":"900",
            "radarEnabled":"MAYBE","hideOps":true,"unknown":"x"}"#;
        assert_eq!(o.save(Target::Global, new), Ok(true));
        assert_eq!(o.save(Target::Global, new), Ok(false));
        let shown = read(&o.show(Target::Global));
        assert_eq!(shown["worldPlayerRadar"], "OPS");
        assert_eq!(shown["maxMobsData"], "128");
        assert_eq!(shown["radarEnabled"], "ALL");
        assert!(o.flag("hideOps") && !shown.contains_key("unknown"));
        assert!(o.save(Target::Global, "[]").is_err());
        assert!(o.save(Target::Dimension("x"), "{}").is_err());
        let copy: Options = serde_json::from_str(&serde_json::to_string(&o).unwrap()).unwrap();
        assert_eq!(copy, o);
    }

    #[test]
    fn a_dimension_overrides_once_enabled() {
        let mut o = Options::default();
        let caves = |o: &Options, op| read(&o.permissions(HERE, op))["caveMapping"].clone();
        o.save(Target::Dimension(HERE), r#"{"caveMapping":"OPS"}"#).unwrap();
        assert_eq!(caves(&o, false), "ALL");
        o.save(Target::Dimension(HERE), r#"{"enabled":"true"}"#).unwrap();
        assert_eq!((caves(&o, false), caves(&o, true)), ("NONE".into(), "ALL".into()));
        assert_eq!(read(&o.permissions("minecraft:the_end", false))["caveMapping"], "ALL");
        o.save(Target::Dimension(HERE), r#"{"playerRadarEnabled":"false"}"#).unwrap();
        assert!(!o.radar(HERE, true) && o.radar("minecraft:the_end", false));
    }

    #[test]
    fn operators_are_exempt() {
        let mut o = Options::default();
        o.save(
            Target::Global,
            r#"{"journeymapEnabled":"false","globalWaypointsOnly":"true","worldPlayerRadar":"OPS"}"#,
        )
        .unwrap();
        for op in [false, true] {
            let p = read(&o.permissions(HERE, op));
            assert_eq!(p["journeymapEnabled"], op.to_string());
            assert_eq!(p["globalWaypointsOnly"], (!op).to_string());
            assert_eq!((o.global_only(HERE, op), o.radar(HERE, op)), (!op, op));
        }
    }
}
