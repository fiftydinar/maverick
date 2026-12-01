//! `.desktop` files.
//!
//! The launcher and the dock both need the same thing: the applications the
//! system has, what to call them, how to start them, and which icon to use.
//! That is one parser, here, so the two cannot disagree.

use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct DesktopEntry {
    /// File name without `.desktop`, which is what `StartupWMClass` and window
    /// instances usually match.
    pub id: String,
    pub name: String,
    pub exec: String,
    pub icon: String,
    /// `StartupWMClass`, when the application publishes one. That is the exact
    /// answer to "which window belongs to this desktop file".
    pub wm_class: Option<String>,
}

/// Every application the system advertises, sorted by name.
pub fn all() -> Vec<DesktopEntry> {
    let mut entries = Vec::new();

    for root in roots() {
        let Ok(dir) = std::fs::read_dir(&root) else {
            continue;
        };

        for file in dir.flatten() {
            let path = file.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("desktop") {
                continue;
            }
            let Some(entry) = parse_file(&path) else {
                continue;
            };
            entries.push(entry);
        }
    }

    entries.sort_by_key(|entry| entry.name.to_lowercase());
    entries.dedup_by(|a, b| a.id == b.id);
    entries
}

/// Resolve one application by desktop id, by name, or by executable.
///
/// All three are accepted because a config file is written by hand and the user
/// may not know the exact id. An exact id wins, then a case-insensitive name,
/// then an executable whose path ends with the same stem.
pub fn resolve(query: &str) -> Option<DesktopEntry> {
    let needle = query.to_lowercase();
    let entries = all();

    if let Some(found) = entries
        .iter()
        .find(|entry| entry.id.to_lowercase() == needle)
    {
        return Some(found.clone());
    }
    if let Some(found) = entries
        .iter()
        .find(|entry| entry.name.to_lowercase() == needle)
    {
        return Some(found.clone());
    }
    if let Some(found) = entries.iter().find(|entry| {
        let program = entry
            .exec
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_lowercase();
        program == needle
    }) {
        return Some(found.clone());
    }

    entries
        .iter()
        .find(|entry| entry.name.to_lowercase().contains(&needle))
        .cloned()
}

fn roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();

    if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".local/share/applications"));
    }
    if let Some(dirs) = std::env::var_os("XDG_DATA_DIRS") {
        for dir in std::env::split_paths(&dirs) {
            roots.push(dir.join("applications"));
        }
    } else {
        roots.push(PathBuf::from("/usr/local/share/applications"));
        roots.push(PathBuf::from("/usr/share/applications"));
    }

    roots
}

fn parse_file(path: &PathBuf) -> Option<DesktopEntry> {
    let text = std::fs::read_to_string(path).ok()?;

    let mut name = None;
    let mut exec = None;
    let mut icon = String::new();
    let mut wm_class = None;
    let mut hidden = false;

    for line in text.lines() {
        if let Some(value) = line.strip_prefix("Name=") {
            name = Some(value.trim().to_string());
        } else if let Some(value) = line.strip_prefix("Exec=") {
            exec = Some(strip_placeholders(value));
        } else if let Some(value) = line.strip_prefix("Icon=") {
            icon = value.trim().to_string();
        } else if let Some(value) = line.strip_prefix("StartupWMClass=") {
            let value = value.trim();
            if !value.is_empty() {
                wm_class = Some(value.to_string());
            }
        } else if line.trim() == "NoDisplay=true" || line.trim() == "Hidden=true" {
            hidden = true;
        }
    }

    if hidden {
        return None;
    }

    let id = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_string();

    Some(DesktopEntry {
        id,
        name: name?,
        exec: exec?,
        icon,
        wm_class,
    })
}

/// Drop the `%f`/`%U` field codes a `.desktop` `Exec` may carry.
fn strip_placeholders(exec: &str) -> String {
    exec.split_whitespace()
        .filter(|part| !part.starts_with('%'))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_codes_are_removed_from_exec() {
        assert_eq!(strip_placeholders("foot %U"), "foot");
        assert_eq!(
            strip_placeholders("firefox --new-window %u"),
            "firefox --new-window"
        );
        assert_eq!(strip_placeholders("thunar %F"), "thunar");
    }
}
