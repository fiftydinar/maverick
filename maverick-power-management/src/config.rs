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
    pub fn default_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
        Some(base.join("maverick").join("power.toml"))
    }

    pub fn load(path: Option<&Path>) -> Result<Self> {
        let path = match path {
            Some(path) => path.to_path_buf(),
            None => match Self::default_path() {
                Some(path) => path,
                None => return Ok(Self::default()),
            },
        };
        if !path.exists() {
            return Ok(Self::default());
        }

        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let value: toml::Value =
            toml::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))?;
        let table = value
            .as_table()
            .with_context(|| format!("{} is not a TOML table", path.display()))?;

        if let Some(power) = table.get("power") {
            return power
                .clone()
                .try_into()
                .with_context(|| format!("invalid [power] in {}", path.display()));
        }

        value
            .try_into()
            .with_context(|| format!("invalid power config in {}", path.display()))
    }

    pub fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.poll_secs.max(1))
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
}
