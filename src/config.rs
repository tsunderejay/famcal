//! `config.toml` for famcal: which calendar groups `sync` pulls into
//! the caches (everything enabled by default) and sync window defaults.
//!
//! ```toml
//! [groups]
//! events = true       # timed/all-day events (+ birthdays below)
//! birthdays = true    # birthday/anniversary groups, as all-day events
//! shopping = true
//! tasks = true
//! notes = true        # memos
//! trips = true
//! recipes = true
//! images = true       # family photo + avatar into <cache>/images/
//
//! [sync]
//! days-back = 31
//! days-forward = 183
//! ```
//!
//! Precedence: CLI flags > config file > built-in defaults. A missing
//! file means defaults; an invalid file is a hard error.

use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub groups: Option<GroupsCfg>,
    pub sync: Option<SyncCfg>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupsCfg {
    pub events: Option<bool>,
    pub birthdays: Option<bool>,
    pub shopping: Option<bool>,
    pub tasks: Option<bool>,
    pub notes: Option<bool>,
    pub trips: Option<bool>,
    pub recipes: Option<bool>,
    pub images: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct SyncCfg {
    pub days_back: Option<i64>,
    pub days_forward: Option<i64>,
}

/// Resolved on/off switches for every syncable group (all on by default).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupToggles {
    pub events: bool,
    pub birthdays: bool,
    pub shopping: bool,
    pub task: bool,
    pub memo: bool,
    pub trip: bool,
    pub recipes: bool,
    pub images: bool,
}

impl Default for GroupToggles {
    fn default() -> Self {
        GroupToggles {
            events: true,
            birthdays: true,
            shopping: true,
            task: true,
            memo: true,
            trip: true,
            recipes: true,
            images: true,
        }
    }
}

impl GroupToggles {
    pub fn enabled_for_entry_kind(&self, group_key: &str) -> bool {
        match group_key {
            "shopping" => self.shopping,
            "task" => self.task,
            "memo" => self.memo,
            "trip" => self.trip,
            "recipes" => self.recipes,
            _ => true,
        }
    }
}

impl Config {
    pub fn group_toggles(&self) -> GroupToggles {
        let g = self.groups.as_ref();
        let pick = |f: &dyn Fn(&GroupsCfg) -> Option<bool>| g.and_then(f).unwrap_or(true);
        GroupToggles {
            events: pick(&|c| c.events),
            birthdays: pick(&|c| c.birthdays),
            shopping: pick(&|c| c.shopping),
            task: pick(&|c| c.tasks),
            memo: pick(&|c| c.notes),
            trip: pick(&|c| c.trips),
            recipes: pick(&|c| c.recipes),
            images: pick(&|c| c.images),
        }
    }

    pub fn days_back(&self) -> Option<i64> {
        self.sync.as_ref().and_then(|s| s.days_back)
    }

    pub fn days_forward(&self) -> Option<i64> {
        self.sync.as_ref().and_then(|s| s.days_forward)
    }
}

/// Load config; missing file -> all defaults. Parse/validation errors
/// are hard errors naming the file.
pub fn load_config(path: &Path) -> Result<Config, String> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read config at {}: {e}", path.display()))?;
    if text.trim().is_empty() {
        return Ok(Config::default());
    }
    let cfg: Config =
        toml::from_str(&text).map_err(|e| format!("invalid config at {}: {e}", path.display()))?;
    if let Some(d) = cfg.days_back() {
        if d < 0 {
            return Err(format!(
                "invalid config at {}: sync.days-back must be >= 0",
                path.display()
            ));
        }
    }
    if let Some(d) = cfg.days_forward() {
        if d < 0 {
            return Err(format!(
                "invalid config at {}: sync.days-forward must be >= 0",
                path.display()
            ));
        }
    }
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_all_enabled() {
        let t = Config::default().group_toggles();
        assert!(
            t.events
                && t.birthdays
                && t.shopping
                && t.task
                && t.memo
                && t.trip
                && t.recipes
                && t.images
        );
    }

    #[test]
    fn partial_toml_toggles() {
        let cfg: Config =
            toml::from_str("[groups]\nshopping = false\nimages = false\n[sync]\ndays-back = 7\n")
                .unwrap();
        let t = cfg.group_toggles();
        assert!(!t.shopping);
        assert!(!t.images);
        assert!(t.events && t.memo && t.recipes);
        assert_eq!(cfg.days_back(), Some(7));
        assert_eq!(cfg.days_forward(), None);
        assert!(!t.enabled_for_entry_kind("shopping"));
        assert!(t.enabled_for_entry_kind("memo"));
    }

    #[test]
    fn unknown_keys_and_negative_days_rejected() {
        assert!(toml::from_str::<Config>("[groups]\nbogus = true\n").is_err());
        let dir = std::env::temp_dir().join(format!("famcal-cfg-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("config.toml");
        std::fs::write(&bad, "[sync]\ndays-back = -1\n").unwrap();
        let err = load_config(&bad).unwrap_err();
        assert!(err.contains("days-back"), "err: {err}");
        std::fs::write(&bad, "this is [not toml").unwrap();
        assert!(load_config(&bad).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_is_default() {
        let cfg = load_config(Path::new("/nonexistent/famcal/config.toml")).unwrap();
        assert!(cfg.group_toggles().shopping);
    }
}
