use crate::model::{DAY, Status};
use serde_yaml::Value;
use std::{collections::BTreeSet, fs, path::Path};

#[derive(Clone)]
pub struct Config {
    pub period: u64,
    pub warn: u64,
    pub interval: u64,
    pub exempt: BTreeSet<Status>,
    pub auto_renew: bool,
    pub join_renew: bool,
    pub max_radius: i64,
    pub per_page: usize,
    pub cooldown: u64,
    pub nearby_default: i64,
    pub nearby_max: i64,
    pub title_limit: usize,
    pub desc_limit: usize,
    pub owner_limit: usize,
    pub scoreboard_default: bool,
    pub scoreboard_title: String,
}

impl Config {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let path = dir.join("config.yml");
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let seed = include_str!("../config.yml");
                fs::write(&path, seed).map_err(|e| e.to_string())?;
                seed.into()
            }
            Err(e) => return Err(format!("config.yml: {e}")),
        };
        let yaml: Value = serde_yaml::from_str(&text).map_err(|e| format!("config.yml: {e}"))?;
        if !yaml.is_mapping() {
            return Err("config.yml must contain a mapping.".into());
        }
        for (key, value) in yaml.as_mapping().expect("checked") {
            if !value.is_mapping() {
                tracing::warn!("Atlas: config section {key:?} is invalid; using defaults for it");
            }
        }
        let get = |group: &str, key: &str| yaml.get(group).and_then(|v| v.get(key));
        let number = |group: &str, key: &str, default: u64, min: u64, max: u64| {
            field(get(group, key), group, key, default, |v| {
                v.as_u64().filter(|n| (min..=max).contains(n))
            })
        };
        let boolean = |group: &str, key: &str, default: bool| {
            field(get(group, key), group, key, default, Value::as_bool)
        };
        let period = number("renew", "period-days", 30, 1, 3650);
        let warn = number("renew", "warn-days", 3, 0, 3650);
        let max_nearby = number("nearby", "max-radius", 25, 0, 4096);
        let nearby_default = number("nearby", "default-radius", 5, 0, 4096);
        let score_title = field(
            get("scoreboard", "title"),
            "scoreboard",
            "title",
            "Atlas Projects".into(),
            |v| {
                v.as_str()
                    .filter(|s| {
                        !s.trim().is_empty()
                            && s.chars().count() <= 32
                            && !s.chars().any(char::is_control)
                    })
                    .map(str::to_owned)
            },
        );
        let mut exempt = field(
            get("renew", "exempt-statuses"),
            "renew",
            "exempt-statuses",
            BTreeSet::new(),
            |v| {
                v.as_sequence()?
                    .iter()
                    .map(|s| Status::parse(s.as_str()?).ok())
                    .collect()
            },
        );
        exempt.insert(Status::Done);
        if warn > period {
            tracing::warn!(
                "Atlas: renew.warn-days exceeds period-days; limiting the warning window to the period"
            );
        }
        if nearby_default > max_nearby {
            tracing::warn!(
                "Atlas: nearby.default-radius exceeds max-radius; using the configured maximum"
            );
        }
        Ok(Self {
            period: period * DAY,
            warn: warn.min(period) * DAY,
            interval: number("renew", "check-interval-minutes", 10, 1, 1440) * 60_000,
            exempt,
            auto_renew: boolean("renew", "auto-renew-on-modify", true),
            join_renew: boolean("renew", "auto-renew-on-join", true),
            max_radius: number("size", "max-radius", 16, 0, 32768) as i64,
            per_page: number("search", "results-per-page", 10, 1, 100) as usize,
            cooldown: number("search", "cooldown-seconds", 2, 0, 3600) * 1000,
            nearby_default: nearby_default.min(max_nearby) as i64,
            nearby_max: max_nearby as i64,
            title_limit: number("limits", "max-title-length", 32, 1, 256) as usize,
            desc_limit: number("limits", "max-description-length", 256, 0, 4096) as usize,
            owner_limit: number("limits", "max-projects-per-player", 10, 1, 65536) as usize,
            scoreboard_default: boolean("scoreboard", "default-enabled", true),
            scoreboard_title: score_title,
        })
    }
}

fn field<T>(
    value: Option<&Value>,
    group: &str,
    key: &str,
    default: T,
    parse: impl FnOnce(&Value) -> Option<T>,
) -> T {
    if let Some(value) = value {
        if let Some(result) = parse(value) {
            return result;
        }
        tracing::warn!("Atlas: invalid config value for {group}.{key}; using its default");
    }
    default
}
