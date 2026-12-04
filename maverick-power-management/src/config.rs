//! Power policy configuration.
//!
//! Kept in its own file because the WM does not need to know about idle
//! timers, suspend or backlight policy.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PowerConfig {
    /// Seconds without input before the lock screen is started.
    pub idle_lock_secs: u64,
    /// Seconds without input before the display is switched off. Zero disables
    /// DPMS blanking.
    pub idle_dpms_secs: u64,
    pub suspend_on_lid: bool,
    pub suspend_on_low_battery: bool,
    pub low_battery_percent: u8,
    pub lock_command: String,
    pub suspend_command: String,
    pub poll_secs: u64,
}

impl Default for PowerConfig {
    fn default() -> Self {
        Self {
            idle_lock_secs: 5 * 60,
            idle_dpms_secs: 10 * 60,
            suspend_on_lid: true,
            suspend_on_low_battery: true,
            low_battery_percent: 5,
            lock_command: "maverick-lockscreen".into(),
            suspend_command: "systemctl suspend".into(),
            poll_secs: 2,
        }
    }
}

impl PowerConfig {
    /// System-wide defaults shipped by a distribution.
    pub const SYSTEM_PATH: &'static str = "/etc/maverick/power.toml";

    pub fn default_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
        Some(base.join("maverick").join("power.toml"))
    }

    /// Load the system config, then overlay the user's on top of it.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let system = read_toml(Path::new(Self::SYSTEM_PATH))?;

        let user_path = path.map(Path::to_path_buf).or_else(Self::default_path);
        let user = match user_path.as_deref() {
            Some(path) => read_toml(path)?,
            None => None,
        };

        let merged = match (system, user) {
            (Some(system), Some(user)) => Some(merge_tables(system, user)),
            (Some(system), None) => Some(system),
            (None, Some(user)) => Some(user),
            (None, None) => None,
        };

        match merged {
            Some(value) => Self::from_value(value, "merged power configuration"),
            None => Ok(Self::default()),
        }
    }

    fn from_value(value: toml::Value, origin: &str) -> Result<Self> {
        let table = value
            .as_table()
            .with_context(|| format!("{origin} is not a TOML table"))?;

        if let Some(power) = table.get("power") {
            return power
                .clone()
                .try_into()
                .with_context(|| format!("invalid [power] in {origin}"));
        }

        value
            .try_into()
            .with_context(|| format!("invalid power config in {origin}"))
    }

    pub fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.poll_secs.max(1))
    }
}

/// Read a TOML file if it exists.
fn read_toml(path: &Path) -> Result<Option<toml::Value>> {
    if !path.exists() {
        return Ok(None);
    }
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let value =
        toml::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))?;
    Ok(Some(value))
}

/// Deep-merge `overlay` onto `base`: tables merge, everything else replaces.
fn merge_tables(base: toml::Value, overlay: toml::Value) -> toml::Value {
    match (base, overlay) {
        (toml::Value::Table(mut base), toml::Value::Table(overlay)) => {
            for (key, value) in overlay {
                match base.remove(&key) {
                    Some(existing) => {
                        base.insert(key, merge_tables(existing, value));
                    }
                    None => {
                        base.insert(key, value);
                    }
                }
            }
            toml::Value::Table(base)
        }
        (_, overlay) => overlay,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_config_extracts_the_power_table() {
        let value: toml::Value = toml::from_str(
            r#"
[general]
workspaces = 4

[power]
idle_lock_secs = 60
idle_dpms_secs = 120
low_battery_percent = 7
"#,
        )
        .unwrap();
        let table = value.as_table().unwrap();
        let config: PowerConfig = table.get("power").unwrap().clone().try_into().unwrap();
        assert_eq!(config.idle_lock_secs, 60);
        assert_eq!(config.idle_dpms_secs, 120);
        assert_eq!(config.low_battery_percent, 7);
    }

    #[test]
    fn an_empty_file_keeps_the_defaults() {
        let config: PowerConfig = toml::from_str("").unwrap();
        assert_eq!(config.idle_lock_secs, 300);
        assert_eq!(config.idle_dpms_secs, 600);
        assert!(config.suspend_on_lid);
    }

    #[test]
    fn the_user_values_override_only_the_keys_they_set() {
        let system: toml::Value =
            toml::from_str("idle_lock_secs = 30\nidle_dpms_secs = 90\n").unwrap();
        let user: toml::Value = toml::from_str("idle_lock_secs = 60\n").unwrap();

        let config = PowerConfig::from_value(merge_tables(system, user), "test").unwrap();

        assert_eq!(config.idle_lock_secs, 60);
        assert_eq!(config.idle_dpms_secs, 90);
    }
}
