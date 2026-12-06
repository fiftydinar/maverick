//! Wallpaper configuration and the single-output renderer shared by the WM,
//! greeter and lock screen.
//!
//! The WM adds per-output and per-workspace resolution on top of these types;
//! a greeter or lock screen has one screen and uses the base wallpaper.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use image::{RgbaImage, imageops};
use serde::{Deserialize, Serialize};

use crate::theme::{Raster, Rgba};

const DEFAULT_COLOR: &str = "#000000";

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

/// Which optional section overrides the base `[wallpaper]` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperTarget {
    Login,
    Lock,
}

impl WallpaperTarget {
    fn key(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Lock => "lock",
        }
    }
}

impl Wallpaper {
    /// Load the system wallpaper used by the greeter.
    ///
    /// `MAVERICK_WALLPAPER_CONFIG` exists for nested testing. The normal
    /// source is `/etc/maverick/config.toml`, so login can use the same
    /// `[wallpaper]` table as the WM; `/etc/maverick/wallpaper.toml` is
    /// accepted as a standalone fallback. `[login.wallpaper]` can override
    /// just the greeter's background.
    pub fn load_system_for(target: WallpaperTarget) -> Result<Self> {
        if let Some(path) = std::env::var_os("MAVERICK_WALLPAPER_CONFIG") {
            return Self::load_for(Path::new(&path), Some(target));
        }

        match Self::load_system_value()? {
            Some((value, path)) => Self::from_value(value, &path, Some(target)),
            None => Ok(Self::default()),
        }
    }

    /// Load the user's wallpaper, with the same `[wallpaper]` table the WM
    /// uses, plus an optional `[lock.wallpaper]` override. The system config is
    /// the base and the user's own file overrides only the keys it sets.
    pub fn load_user_for(target: WallpaperTarget) -> Result<Self> {
        if let Some(path) = std::env::var_os("MAVERICK_WALLPAPER_CONFIG") {
            return Self::load_for(Path::new(&path), Some(target));
        }

        let system = Self::load_system_value()?;
        let user_path = user_config_path().filter(|path| path.is_file());
        let user = match &user_path {
            Some(path) => read_value(path)?,
            None => None,
        };

        let merged = match (system, user) {
            (Some((system_value, system_path)), Some(user_value)) => {
                let origin = user_path.as_deref().unwrap_or(&system_path);
                Some((merge_values(system_value, user_value), origin.to_path_buf()))
            }
            (Some((system_value, system_path)), None) => Some((system_value, system_path)),
            (None, Some(user_value)) => Some((user_value, user_path.unwrap_or_default())),
            (None, None) => None,
        };

        match merged {
            Some((value, path)) => Self::from_value(value, &path, Some(target)),
            None => Ok(Self::default()),
        }
    }

    /// The system config as a raw TOML value, plus the path it came from.
    fn load_system_value() -> Result<Option<(toml::Value, PathBuf)>> {
        for path in [
            Path::new("/etc/maverick/config.toml"),
            Path::new("/etc/maverick/wallpaper.toml"),
        ] {
            if let Some(value) = read_value(path)? {
                return Ok(Some((value, path.to_path_buf())));
            }
        }
        Ok(None)
    }

    /// Parse either a full Maverick config or a standalone wallpaper table.
    pub fn load(path: &Path) -> Result<Self> {
        Self::load_for(path, None)
    }

    pub fn load_for(path: &Path, target: Option<WallpaperTarget>) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let value: toml::Value =
            toml::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))?;
        Self::from_value(value, path, target)
    }

    fn from_value(
        value: toml::Value,
        path: &Path,
        target: Option<WallpaperTarget>,
    ) -> Result<Self> {
        let table = value
            .as_table()
            .with_context(|| format!("{} is not a TOML table", path.display()))?;
        let base = table.get("wallpaper").cloned();
        let is_full_config = table.keys().any(|key| {
            matches!(
                key.as_str(),
                "general"
                    | "bar"
                    | "decorations"
                    | "layouts"
                    | "dock"
                    | "keys"
                    | "plugins"
                    | "theme"
                    | "login"
                    | "lock"
            )
        });
        let overlay = target
            .and_then(|target| table.get(target.key()))
            .and_then(|section| section.get("wallpaper"))
            .cloned();

        let mut wallpaper = if let Some(wallpaper) = base {
            wallpaper
                .try_into()
                .with_context(|| format!("invalid [wallpaper] in {}", path.display()))?
        } else if is_full_config {
            Self::default()
        } else {
            value
                .try_into()
                .with_context(|| format!("invalid wallpaper config in {}", path.display()))?
        };

        if let (Some(target), Some(overlay)) = (target, overlay) {
            let overlay: WallpaperOverride = overlay.try_into().with_context(|| {
                format!("invalid [{}.wallpaper] in {}", target.key(), path.display())
            })?;
            wallpaper.apply_override(&overlay);
        }

        Ok(wallpaper)
    }

    fn apply_override(&mut self, overlay: &WallpaperOverride) {
        if let Some(enabled) = overlay.enabled {
            self.enabled = enabled;
        }
        if let Some(image) = &overlay.image {
            self.image = Some(image.clone());
        }
        if let Some(color) = &overlay.color {
            self.color = Some(color.clone());
        }
        if let Some(gradient) = &overlay.gradient {
            self.gradient = Some(gradient.clone());
        }
        if let Some(scaling) = overlay.scaling {
            self.scaling = scaling;
        }
    }

    /// Whether this config names something to draw. `enabled = true` on its
    /// own still falls back to the theme background rather than black.
    pub fn has_source(&self) -> bool {
        self.image
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
            || self.gradient.is_some()
            || self
                .color
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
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

/// Optional override for login or lock screen backgrounds. Every field is
/// optional so a target can replace just the image or just the scaling.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct WallpaperOverride {
    pub enabled: Option<bool>,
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

/// Caches decoded images while one screen or the WM draws.
#[derive(Default)]
pub struct WallpaperRenderer {
    images: HashMap<PathBuf, RgbaImage>,
}

impl WallpaperRenderer {
    /// Render the base wallpaper at exactly `width` x `height`. Per-output and
    /// per-workspace overrides are applied by the WM before calling its own
    /// renderer; a greeter or lock screen has only one surface.
    pub fn render(&mut self, config: &Wallpaper, width: u16, height: u16) -> Raster {
        let mut canvas = Raster::new(width, height);
        fill_solid(&mut canvas, resolve_colour(config.color.as_deref()));
        if !config.enabled {
            return canvas;
        }

        let scaling = match config.scaling {
            WallpaperScaling::Spanned => WallpaperScaling::Zoom,
            scaling => scaling,
        };
        let image = config
            .image
            .as_deref()
            .filter(|value| !value.trim().is_empty());

        if let Some(path) = image {
            if let Some(image) = self.load(path) {
                draw_image(&mut canvas, image, scaling);
            } else if let Some(gradient) = config.gradient.as_ref() {
                draw_gradient(&mut canvas, gradient);
            }
        } else if let Some(gradient) = config.gradient.as_ref() {
            draw_gradient(&mut canvas, gradient);
        }

        canvas
    }

    fn load(&mut self, path: &str) -> Option<&RgbaImage> {
        let path = expand_home(path);
        if !self.images.contains_key(&path) {
            match image::open(&path) {
                Ok(image) => {
                    self.images.insert(path.clone(), image.to_rgba8());
                    if self.images.len() > 8 {
                        self.images.retain(|key, _| key == &path);
                    }
                }
                Err(err) => {
                    tracing::warn!(path = %path.display(), %err, "cannot load wallpaper");
                    return None;
                }
            }
        }
        self.images.get(&path)
    }
}

fn resolve_colour(value: Option<&str>) -> Rgba {
    value
        .and_then(|value| Rgba::parse(value).ok())
        .or_else(|| Rgba::parse(DEFAULT_COLOR).ok())
        .unwrap_or(Rgba {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        })
}

fn fill_solid(canvas: &mut Raster, colour: Rgba) {
    for pixel in canvas.data.chunks_exact_mut(4) {
        pixel[0] = colour.r;
        pixel[1] = colour.g;
        pixel[2] = colour.b;
        pixel[3] = colour.a;
    }
}

fn put(canvas: &mut Raster, x: i32, y: i32, colour: Rgba) {
    if x < 0 || y < 0 || x >= i32::from(canvas.width) || y >= i32::from(canvas.height) {
        return;
    }
    let offset = ((y * i32::from(canvas.width) + x) * 4) as usize;
    canvas.data[offset] = colour.r;
    canvas.data[offset + 1] = colour.g;
    canvas.data[offset + 2] = colour.b;
    canvas.data[offset + 3] = colour.a;
}

fn draw_gradient(canvas: &mut Raster, gradient: &WallpaperGradient) {
    let from = resolve_colour(Some(&gradient.from));
    let to = resolve_colour(Some(&gradient.to));
    let angle = f32::to_radians(gradient.angle);
    let (dx, dy) = (angle.cos(), angle.sin());
    let width = f32::from(canvas.width);
    let height = f32::from(canvas.height);
    let corners = [(0.0, 0.0), (width, 0.0), (0.0, height), (width, height)];
    let projections: Vec<f32> = corners.iter().map(|(x, y)| x * dx + y * dy).collect();
    let min = projections.iter().copied().fold(f32::INFINITY, f32::min);
    let max = projections
        .iter()
        .copied()
        .fold(f32::NEG_INFINITY, f32::max);
    let span = (max - min).max(1.0);

    for y in 0..canvas.height {
        for x in 0..canvas.width {
            let t = ((f32::from(x) * dx + f32::from(y) * dy) - min) / span;
            let t = t.clamp(0.0, 1.0);
            put(
                canvas,
                i32::from(x),
                i32::from(y),
                Rgba {
                    r: lerp(from.r, to.r, t),
                    g: lerp(from.g, to.g, t),
                    b: lerp(from.b, to.b, t),
                    a: 255,
                },
            );
        }
    }
}

fn lerp(from: u8, to: u8, t: f32) -> u8 {
    (f32::from(from) + (f32::from(to) - f32::from(from)) * t).round() as u8
}

fn draw_image(canvas: &mut Raster, image: &RgbaImage, scaling: WallpaperScaling) {
    let (iw, ih) = image.dimensions();
    if iw == 0 || ih == 0 {
        return;
    }
    let (width, height) = (u32::from(canvas.width), u32::from(canvas.height));

    match scaling {
        WallpaperScaling::Stretched => {
            if (iw, ih) == (width, height) {
                blit_image(canvas, image, 0, 0);
            } else {
                let resized =
                    imageops::resize(image, width, height, imageops::FilterType::Triangle);
                blit_image(canvas, &resized, 0, 0);
            }
        }
        WallpaperScaling::Scaled => {
            let scale = (width as f32 / iw as f32).min(height as f32 / ih as f32);
            let (nw, nh) = sized(iw, ih, scale);
            let x = (i32::from(canvas.width) - nw as i32) / 2;
            let y = (i32::from(canvas.height) - nh as i32) / 2;
            if (nw, nh) == (iw, ih) {
                blit_image(canvas, image, x, y);
            } else {
                let resized = imageops::resize(image, nw, nh, imageops::FilterType::Triangle);
                blit_image(canvas, &resized, x, y);
            }
        }
        WallpaperScaling::Zoom | WallpaperScaling::Spanned => {
            let scale = (width as f32 / iw as f32).max(height as f32 / ih as f32);
            let (nw, nh) = sized(iw, ih, scale);
            let x = (i32::from(canvas.width) - nw as i32) / 2;
            let y = (i32::from(canvas.height) - nh as i32) / 2;
            if (nw, nh) == (iw, ih) {
                blit_image(canvas, image, x, y);
            } else {
                let resized = imageops::resize(image, nw, nh, imageops::FilterType::Triangle);
                blit_image(canvas, &resized, x, y);
            }
        }
        WallpaperScaling::Centered => {
            blit_image(
                canvas,
                image,
                (i32::from(canvas.width) - iw as i32) / 2,
                (i32::from(canvas.height) - ih as i32) / 2,
            );
        }
        WallpaperScaling::None => {
            blit_image(canvas, image, 0, 0);
        }
        WallpaperScaling::Mosaic => {
            let mut y = 0;
            while y < i32::from(canvas.height) {
                let mut x = 0;
                while x < i32::from(canvas.width) {
                    blit_image(canvas, image, x, y);
                    x += iw as i32;
                }
                y += ih as i32;
            }
        }
    }
}

fn sized(width: u32, height: u32, scale: f32) -> (u32, u32) {
    (
        (width as f32 * scale).round().max(1.0) as u32,
        (height as f32 * scale).round().max(1.0) as u32,
    )
}

fn blit_image(canvas: &mut Raster, image: &RgbaImage, x: i32, y: i32) {
    let (iw, ih) = image.dimensions();
    for row in 0..ih as i32 {
        let ty = y + row;
        if ty < 0 || ty >= i32::from(canvas.height) {
            continue;
        }
        for col in 0..iw as i32 {
            let tx = x + col;
            if tx < 0 || tx >= i32::from(canvas.width) {
                continue;
            }
            let pixel = image.get_pixel(col as u32, row as u32);
            blend(canvas, tx, ty, pixel.0);
        }
    }
}

fn blend(canvas: &mut Raster, x: i32, y: i32, pixel: [u8; 4]) {
    if x < 0 || y < 0 || x >= i32::from(canvas.width) || y >= i32::from(canvas.height) {
        return;
    }
    let offset = ((y * i32::from(canvas.width) + x) * 4) as usize;
    let alpha = u32::from(pixel[3]);
    if alpha == 255 {
        canvas.data[offset] = pixel[0];
        canvas.data[offset + 1] = pixel[1];
        canvas.data[offset + 2] = pixel[2];
        canvas.data[offset + 3] = 255;
        return;
    }
    if alpha == 0 {
        return;
    }
    let inverse = 255 - alpha;
    canvas.data[offset] =
        ((u32::from(pixel[0]) * alpha + u32::from(canvas.data[offset]) * inverse) / 255) as u8;
    canvas.data[offset + 1] =
        ((u32::from(pixel[1]) * alpha + u32::from(canvas.data[offset + 1]) * inverse) / 255) as u8;
    canvas.data[offset + 2] =
        ((u32::from(pixel[2]) * alpha + u32::from(canvas.data[offset + 2]) * inverse) / 255) as u8;
    canvas.data[offset + 3] = 255;
}

pub(crate) fn user_config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("maverick").join("config.toml"))
}

/// Read a TOML file if it exists.
pub(crate) fn read_value(path: &Path) -> Result<Option<toml::Value>> {
    if !path.is_file() {
        return Ok(None);
    }
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let value =
        toml::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))?;
    Ok(Some(value))
}

/// Deep-merge `overlay` onto `base`: tables merge, everything else replaces.
pub(crate) fn merge_values(base: toml::Value, overlay: toml::Value) -> toml::Value {
    match (base, overlay) {
        (toml::Value::Table(mut base), toml::Value::Table(overlay)) => {
            for (key, value) in overlay {
                match base.remove(&key) {
                    Some(existing) => {
                        base.insert(key, merge_values(existing, value));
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

fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return Path::new(&home).join(rest);
    }
    PathBuf::from(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_wallpaper_config_parses() {
        let wallpaper: Wallpaper = toml::from_str(
            r##"
enabled = true
color = "#203040"
scaling = "stretched"
"##,
        )
        .unwrap();

        assert!(wallpaper.enabled);
        assert!(wallpaper.has_source());
        assert_eq!(wallpaper.color.as_deref(), Some("#203040"));
        assert_eq!(wallpaper.scaling, WallpaperScaling::Stretched);
    }

    #[test]
    fn full_config_extracts_only_the_wallpaper_table() {
        let value: toml::Value = toml::from_str(
            r##"
[general]
workspaces = 6

[wallpaper]
enabled = true
gradient = { from = "#000000", to = "#ffffff", angle = 45 }
"##,
        )
        .unwrap();

        let wallpaper = Wallpaper::from_value(value, Path::new("config.toml"), None).unwrap();
        assert!(wallpaper.enabled);
        assert_eq!(wallpaper.gradient.unwrap().angle, 45.0);
    }

    #[test]
    fn full_config_without_wallpaper_leaves_it_disabled() {
        let value: toml::Value = toml::from_str(
            r##"
[general]
workspaces = 6
"##,
        )
        .unwrap();

        let wallpaper = Wallpaper::from_value(value, Path::new("config.toml"), None).unwrap();
        assert!(!wallpaper.enabled);
    }

    #[test]
    fn login_and_lock_overrides_replace_only_their_fields() {
        let value: toml::Value = toml::from_str(
            r##"
[wallpaper]
enabled = true
image = "/wallpapers/wm.jpg"
scaling = "zoom"

[login.wallpaper]
image = "/wallpapers/login.jpg"

[lock.wallpaper]
color = "#102030"
scaling = "stretched"
"##,
        )
        .unwrap();

        let login = Wallpaper::from_value(
            value.clone(),
            Path::new("config.toml"),
            Some(WallpaperTarget::Login),
        )
        .unwrap();
        assert_eq!(login.image.as_deref(), Some("/wallpapers/login.jpg"));
        assert_eq!(login.scaling, WallpaperScaling::Zoom);

        let lock =
            Wallpaper::from_value(value, Path::new("config.toml"), Some(WallpaperTarget::Lock))
                .unwrap();
        assert_eq!(lock.image.as_deref(), Some("/wallpapers/wm.jpg"));
        assert_eq!(lock.color.as_deref(), Some("#102030"));
        assert_eq!(lock.scaling, WallpaperScaling::Stretched);
    }

    #[test]
    fn renderer_fills_a_solid_colour_without_an_image() {
        let wallpaper = Wallpaper {
            enabled: true,
            color: Some("#804020".into()),
            ..Default::default()
        };
        let raster = WallpaperRenderer::default().render(&wallpaper, 4, 2);

        assert_eq!(raster.data[..4], [0x80, 0x40, 0x20, 0xff]);
        assert_eq!(raster.data.len(), 4 * 2 * 4);
    }

    #[test]
    fn the_user_wallpaper_overrides_only_the_keys_it_sets() {
        let system: toml::Value = toml::from_str(
            r##"
[wallpaper]
enabled = true
image = "/system.jpg"
scaling = "zoom"
"##,
        )
        .unwrap();
        let user: toml::Value = toml::from_str(
            r##"
[wallpaper]
scaling = "stretched"
"##,
        )
        .unwrap();

        let wallpaper =
            Wallpaper::from_value(merge_values(system, user), Path::new("test"), None).unwrap();

        assert!(wallpaper.enabled);
        assert_eq!(wallpaper.image.as_deref(), Some("/system.jpg"));
        assert_eq!(wallpaper.scaling, WallpaperScaling::Stretched);
    }
}
