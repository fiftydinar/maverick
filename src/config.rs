//! Configuration.
//!
//! One TOML file, deserialised straight into these types. Every field has a
//! default, so an empty file is a valid configuration and a user only writes
//! what they want to change. Unknown keys are rejected: a typo in a config file
//! that silently does nothing is worse than a startup error that names it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub general: General,
    pub bar: Bar,
    pub decorations: Decorations,
    pub layouts: Layouts,
    pub dock: Dock,
    pub keys: Vec<KeyBinding>,
    pub plugins: Plugins,
    pub theme: ThemeConfig,
    pub wallpaper: Wallpaper,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct General {
    /// Number of workspaces. Each one remembers its own layout mode.
    pub workspaces: u8,
    /// Layout a new workspace starts in.
    pub default_layout: LayoutMode,
    /// Focus follows the pointer without a click. Off by default: a window
    /// changes focus and stacking only when it is clicked, as most desktops do.
    pub focus_follows_mouse: bool,
    /// Raise a window when it takes focus.
    pub raise_on_focus: bool,
    /// Gap between tiled windows and between a window and the work area.
    pub inner_gap: u16,
    pub outer_gap: u16,
    /// `super` modifiers that the WM eats while a binding is active.
    pub mod_key: ModKey,
}

impl Default for General {
    fn default() -> Self {
        Self {
            workspaces: 4,
            default_layout: LayoutMode::Stacking,
            focus_follows_mouse: false,
            raise_on_focus: true,
            inner_gap: 6,
            outer_gap: 6,
            mod_key: ModKey::Super,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutMode {
    Stacking,
    Tiling,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ModKey {
    Super,
    Alt,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layouts {
    pub tiling: Tiling,
    pub stacking: Stacking,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tiling {
    /// Share of the work area the master column takes.
    pub master_ratio: f32,
    /// Windows in the master column before the rest go to the stack.
    pub master_count: u8,
    /// New windows go to the master column instead of the stack.
    pub insert_at_master: bool,
}

impl Default for Tiling {
    fn default() -> Self {
        Self {
            master_ratio: 0.6,
            master_count: 1,
            insert_at_master: false,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Stacking {
    /// Cascade step for windows that do not place themselves.
    pub cascade_step: i16,
    /// Keep new windows inside the work area.
    pub clamp_to_work_area: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Bar {
    pub enabled: bool,
    /// Height in logical pixels. Multiplied by the output scale before drawing.
    pub height: u16,
    pub margin: u16,
    /// Left to right. Modules that are not listed are not loaded, which is how
    /// a module gets disabled without editing code.
    pub modules: Vec<String>,
    /// Per-module settings, keyed by module name.
    pub module_options: BTreeMap<String, toml::Value>,
    /// Font family for the bar and menus. Empty means the built-in default.
    pub font: String,
    pub font_size: f32,
}

impl Default for Bar {
    fn default() -> Self {
        Self {
            enabled: true,
            height: 32,
            margin: 0,
            // Two spacers put the clock in the centre and the status group on
            // the right edge; see `bar::layout_modules`.
            modules: vec![
                "start".into(),
                "appmenu".into(),
                "workspaces".into(),
                "spacer".into(),
                "clock".into(),
                "spacer".into(),
                "ethernet".into(),
                "sound".into(),
                "status".into(),
                "caffeine".into(),
                "tray".into(),
            ],
            module_options: BTreeMap::new(),
            font: String::new(),
            font_size: 11.5,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Decorations {
    pub enabled: bool,
    /// Title bar height in logical pixels.
    pub title_height: u16,
    /// Extra logical pixels on each side, for a shadow or a grip.
    pub side: u16,
    pub bottom: u16,
    /// Corner radius in logical pixels, applied to the frame's alpha channel.
    pub corner_radius: u16,
    /// Show the title text.
    pub show_title: bool,
    pub buttons: Vec<Button>,
}

impl Default for Decorations {
    fn default() -> Self {
        Self {
            enabled: true,
            title_height: 34,
            // The frame owns this band, so a pointer press here reaches the WM
            // and starts a resize. One pixel was unusably precise.
            side: 7,
            bottom: 7,
            corner_radius: 9,
            show_title: true,
            buttons: vec![
                Button::Close,
                Button::Maximize,
                Button::Minimize,
                Button::Pin,
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Button {
    Minimize,
    Maximize,
    Close,
    /// Always-on-top toggle, drawn on the far left of the title bar.
    Pin,
}

/// The bottom dock: pinned applications and open windows.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Dock {
    pub enabled: bool,
    /// Which edge the dock sits on. `left` is the Ubuntu-like centred column.
    pub position: DockPosition,
    /// Thickness in logical pixels.
    pub height: u16,
    /// Icon edge in logical pixels.
    pub icon_size: u16,
    /// Applications that stay in the dock whether or not they are running,
    /// written as a desktop id, a name, or an executable.
    pub pinned: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DockPosition {
    #[default]
    Bottom,
    Left,
    /// Inside the bar, centred; the separate dock window is not shown.
    Top,
}

impl Default for Dock {
    fn default() -> Self {
        Self {
            enabled: true,
            position: DockPosition::Bottom,
            height: 64,
            icon_size: 46,
            pinned: Vec::new(),
        }
    }
}

/// Root backgrounds, with the same options GNOME exposes but keyed by output
/// and workspace as well.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Wallpaper {
    pub enabled: bool,
    /// Base wallpaper, used when no output/workspace override supplies one.
    pub image: Option<String>,
    pub color: Option<String>,
    pub gradient: Option<WallpaperGradient>,
    pub scaling: WallpaperScaling,
    /// `all` uses this one scaling for every wallpaper; `per-wallpaper` lets
    /// each override pick its own.
    pub scaling_range: WallpaperScalingRange,
    /// Keyed by RandR monitor name, e.g. `DP-1`; `primary` also works.
    pub outputs: BTreeMap<String, WallpaperSpec>,
    /// Keyed by the user-visible workspace number, 1-based.
    pub workspaces: BTreeMap<String, WallpaperSpec>,
    /// Per-workspace, per-output overrides: `[wallpaper.workspace_outputs.2]`.
    pub workspace_outputs: BTreeMap<String, BTreeMap<String, WallpaperSpec>>,
}

impl Default for Wallpaper {
    fn default() -> Self {
        Self {
            enabled: false,
            image: None,
            color: None,
            gradient: None,
            scaling: WallpaperScaling::Zoom,
            scaling_range: WallpaperScalingRange::All,
            outputs: BTreeMap::new(),
            workspaces: BTreeMap::new(),
            workspace_outputs: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct WallpaperSpec {
    pub image: Option<String>,
    pub color: Option<String>,
    pub gradient: Option<WallpaperGradient>,
    pub scaling: Option<WallpaperScaling>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct WallpaperGradient {
    pub from: String,
    pub to: String,
    /// Degrees: 0 is left-to-right, 90 is top-to-bottom.
    pub angle: f32,
}

impl Default for WallpaperGradient {
    fn default() -> Self {
        Self {
            from: "#000000".into(),
            to: "#000000".into(),
            angle: 90.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum WallpaperScaling {
    None,
    Scaled,
    Stretched,
    #[default]
    Zoom,
    Centered,
    Spanned,
    Mosaic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum WallpaperScalingRange {
    #[default]
    All,
    PerWallpaper,
}

/// A pinned dock entry, after the desktop file behind it was resolved.
#[derive(Debug, Clone)]
pub struct DockEntry {
    /// Desktop id: the file name without `.desktop`.
    pub id: String,
    pub name: String,
    pub exec: String,
    /// First Exec argument, used when a window publishes no `StartupWMClass`.
    pub executable: String,
    pub icon: String,
    pub wm_class: Option<String>,
}

impl DockEntry {
    /// The key used to match a running window to this entry.
    pub fn key(&self) -> String {
        self.wm_class.as_deref().unwrap_or(&self.id).to_lowercase()
    }

    /// Resolve a config string into an entry. An application with no desktop
    /// file still gets an entry, so a typo is visible in the dock rather than
    /// silently missing.
    pub fn resolve(query: &str) -> Self {
        Self::resolve_from(query, &crate::desktop::all())
    }

    /// Resolve against an index the caller already built.
    pub fn resolve_from(query: &str, entries: &[crate::desktop::DesktopEntry]) -> Self {
        match crate::desktop::resolve_in(entries, query) {
            Some(entry) => Self {
                id: entry.id,
                name: entry.name,
                exec: entry.exec,
                executable: entry.executable,
                icon: entry.icon,
                wm_class: entry.wm_class,
            },
            None => Self {
                id: query.to_string(),
                name: query.to_string(),
                exec: query.to_string(),
                executable: query.to_string(),
                icon: query.to_string(),
                wm_class: None,
            },
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct KeyBinding {
    /// For example `super+Return` or `super+shift+q`.
    pub keys: String,
    /// For example `spawn:foot`, `close`, `layout:tiling`, `workspace:2`.
    pub action: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Plugins {
    /// Modules that are allowed to load. Empty means "everything the bar and
    /// the WM ship", so enabling one plugin does not silently disable others.
    pub enabled: Vec<String>,
    pub disabled: Vec<String>,
}

impl Plugins {
    pub fn is_enabled(&self, name: &str) -> bool {
        if self.disabled.iter().any(|d| d == name) {
            return false;
        }
        self.enabled.is_empty() || self.enabled.iter().any(|e| e == name)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeConfig {
    /// Directory containing `theme.toml` and SVG assets, or a name looked up
    /// under the XDG and system theme directories.
    pub name: String,
    /// Optional per-user overrides for the theme's `[colors]` palette. Colours
    /// are `#rrggbb` or `#rrggbbaa`; unspecified fields come from `theme.toml`
    /// and then the built-in palette.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_foreground: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub menu_background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub menu_foreground: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border: Option<String>,
    /// Optional multiplier for the bar background's alpha, from 0.0 to 1.0.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_opacity: Option<f32>,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            name: "maverick".into(),
            bar_background: None,
            bar_foreground: None,
            menu_background: None,
            menu_foreground: None,
            accent: None,
            border: None,
            background_opacity: None,
        }
    }
}

impl Config {
    /// `$XDG_CONFIG_HOME/maverick/config.toml`, else
    /// `$HOME/.config/maverick/config.toml`.
    pub fn default_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
        Some(base.join("maverick").join("config.toml"))
    }

    pub fn load(path: Option<&Path>) -> Result<Self> {
        let path = match path {
            Some(path) => path.to_path_buf(),
            None => match Self::default_path() {
                Some(path) => path,
                None => return Ok(Self::default()),
            },
        };

        let mut config = if !path.exists() {
            tracing::info!(path = %path.display(), "no config file, using defaults");
            Self::default()
        } else {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("cannot read {}", path.display()))?;

            toml::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))?
        };

        config.apply_dock_state();
        Ok(config)
    }

    /// Pins changed at runtime live in their own file, so rewriting the user's
    /// hand-written `config.toml` cannot drop comments or formatting.
    fn dock_state_path() -> Option<PathBuf> {
        Self::default_path().map(|path| path.with_file_name("dock.toml"))
    }

    fn apply_dock_state(&mut self) {
        let Some(path) = Self::dock_state_path() else {
            return;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        match toml::from_str::<DockState>(&text) {
            Ok(state) if !state.pinned.is_empty() => self.dock.pinned = state.pinned,
            Ok(_) => {}
            Err(err) => tracing::warn!(path = %path.display(), %err, "cannot parse dock state"),
        }
    }

    /// Persist the current pinned list. Called after a dock pin changes.
    pub fn save_dock_pins(&self) -> Result<()> {
        let Some(path) = Self::dock_state_path() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }

        let state = DockState {
            pinned: self.dock.pinned.clone(),
        };
        let text = toml::to_string(&state).context("cannot serialise dock state")?;
        std::fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))?;
        Ok(())
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct DockState {
    pinned: Vec<String>,
}

/// The default key bindings, used when the config file does not define `keys`.
pub fn default_keys(mod_key: ModKey) -> Vec<KeyBinding> {
    let m = match mod_key {
        ModKey::Super => "super",
        ModKey::Alt => "alt",
    };

    let bindings = [
        ("Return", "spawn:foot"),
        ("d", "launcher"),
        ("q", "close"),
        ("Space", "layout:toggle"),
        ("1", "workspace:1"),
        ("2", "workspace:2"),
        ("3", "workspace:3"),
        ("4", "workspace:4"),
        ("h", "focus:left"),
        ("l", "focus:right"),
        ("j", "focus:down"),
        ("k", "focus:up"),
        ("shift+h", "move:left"),
        ("shift+l", "move:right"),
        ("shift+j", "move:down"),
        ("shift+k", "move:up"),
        ("ctrl+h", "resize:left"),
        ("ctrl+l", "resize:right"),
        ("ctrl+j", "resize:down"),
        ("ctrl+k", "resize:up"),
        ("f", "fullscreen:toggle"),
        ("r", "reload"),
    ];

    bindings
        .iter()
        .map(|(keys, action)| KeyBinding {
            keys: format!("{m}+{keys}"),
            action: (*action).to_string(),
        })
        .collect()
}
