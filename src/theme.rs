//! Vector theming.
//!
//! Every image in the WM is an SVG rasterised at the size and scale it is drawn
//! at. There is no bitmap asset anywhere, which is the point: a 1x PNG stretched
//! to 1.5x is exactly the blur this design is trying to avoid. Rasterising at
//! the target keeps edges sharp at any fractional scale.
//!
//! Rasterised images are cached by `(name, width, height)` because the same
//! title bar is redrawn on every damage event; re-running the SVG parser per
//! frame would be the one obvious way to make this slow.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use resvg::tiny_skia;

use crate::config::ThemeConfig;

/// A rasterised image, premultiplied RGBA8, ready for `put_image`.
#[derive(Debug, Clone)]
pub struct Raster {
    pub width: u16,
    pub height: u16,
    pub data: Vec<u8>,
}

impl Raster {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            width,
            height,
            data: vec![0; usize::from(width) * usize::from(height) * 4],
        }
    }

    pub(crate) fn pixmap(&mut self) -> Option<tiny_skia::PixmapMut<'_>> {
        tiny_skia::PixmapMut::from_bytes(
            &mut self.data,
            u32::from(self.width),
            u32::from(self.height),
        )
    }
}

/// RGBA colour, straight alpha (not premultiplied).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    /// Parse `#rrggbb` or `#rrggbbaa`. Anything else is a startup error naming
    /// the colour, because a silently black bar is hard to diagnose.
    pub fn parse(text: &str) -> Result<Self> {
        let hex = text.trim().trim_start_matches('#');
        let byte = |at: usize| -> Result<u8> {
            u8::from_str_radix(&hex[at..at + 2], 16)
                .with_context(|| format!("invalid colour {text:?}: not hexadecimal"))
        };

        match hex.len() {
            6 => Ok(Self {
                r: byte(0)?,
                g: byte(2)?,
                b: byte(4)?,
                a: 0xff,
            }),
            8 => Ok(Self {
                r: byte(0)?,
                g: byte(2)?,
                b: byte(4)?,
                a: byte(6)?,
            }),
            _ => anyhow::bail!("invalid colour {text:?}: expected #rrggbb or #rrggbbaa"),
        }
    }

    /// Same colour at a different opacity, used when no compositor is running.
    pub fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    fn to_tiny(self) -> tiny_skia::Color {
        tiny_skia::Color::from_rgba8(self.r, self.g, self.b, self.a)
    }
}

/// Where the theme's assets live, plus the colours from the config.
pub struct Theme {
    dir: Option<PathBuf>,
    cache: HashMap<(String, u16, u16), Raster>,
    pub bar_background: Rgba,
    pub bar_foreground: Rgba,
    pub menu_background: Rgba,
    pub menu_foreground: Rgba,
    pub accent: Rgba,
    pub corner_radius: u16,
}

impl Theme {
    pub fn load(config: &ThemeConfig, corner_radius: u16, composited: bool) -> Result<Self> {
        let dir = resolve_theme_dir(&config.name);
        if dir.is_none() {
            tracing::info!(
                theme = %config.name,
                "no theme directory found, drawing built-in vector shapes"
            );
        }

        let mut theme = Self {
            dir,
            cache: HashMap::new(),
            bar_background: Rgba::parse(&config.bar_background)?,
            bar_foreground: Rgba::parse(&config.bar_foreground)?,
            menu_background: Rgba::parse(&config.menu_background)?,
            menu_foreground: Rgba::parse(&config.menu_foreground)?,
            accent: Rgba::parse(&config.accent)?,
            corner_radius,
        };

        if !composited {
            theme.bar_background = theme.bar_background.with_alpha(0xff);
            theme.menu_background = theme.menu_background.with_alpha(0xff);
        }

        Ok(theme)
    }

    /// Rasterise `name` at exactly `width` x `height`. `scale` only matters for
    /// SVGs whose own size should be respected; a stretchable asset ignores it
    /// because the caller already multiplied the size by the output scale.
    pub fn image(&mut self, name: &str, width: u16, height: u16) -> Option<Raster> {
        if width == 0 || height == 0 {
            return None;
        }

        if let Some(cached) = self.cache.get(&(name.to_string(), width, height)) {
            return Some(cached.clone());
        }

        let mut raster = Raster::new(width, height);

        let drawn = self
            .dir
            .as_ref()
            .and_then(|dir| std::fs::read(dir.join(format!("{name}.svg"))).ok())
            .and_then(|bytes| self.render_svg(&bytes, &mut raster).ok());

        if drawn.is_none() {
            // No asset: draw the shape in code so the WM still has a usable
            // frame instead of an invisible window.
            self.draw_fallback(name, &mut raster);
        }

        // Bound the cache: a user dragging a title bar would otherwise
        // accumulate one raster per intermediate width.
        if self.cache.len() > 256 {
            self.cache.clear();
        }
        self.cache
            .insert((name.to_string(), width, height), raster.clone());

        Some(raster)
    }

    fn render_svg(&self, bytes: &[u8], raster: &mut Raster) -> Result<()> {
        let text = std::str::from_utf8(bytes).context("theme asset is not UTF-8")?;
        let options = resvg::usvg::Options::default();
        let tree =
            resvg::usvg::Tree::from_str(text, &options).context("cannot parse theme asset")?;

        let size = tree.size();
        if size.width() <= 0.0 || size.height() <= 0.0 {
            anyhow::bail!("theme asset has no size");
        }

        let sx = f32::from(raster.width) / size.width();
        let sy = f32::from(raster.height) / size.height();
        let transform = tiny_skia::Transform::from_scale(sx, sy);

        let mut pixmap = raster.pixmap().context("cannot map raster")?;
        resvg::render(&tree, transform, &mut pixmap);
        Ok(())
    }

    /// Shapes drawn in code, used when the theme has no SVG for something.
    fn draw_fallback(&self, name: &str, raster: &mut Raster) {
        if matches!(name, "button-close" | "button-maximize" | "button-minimize") {
            self.draw_button_glyph(name, raster);
            return;
        }

        let (colour, radius) = match name {
            "bar" => (self.bar_background, 0),
            "menu" => (self.menu_background, self.corner_radius),
            "title" => (self.bar_background, self.corner_radius),
            _ => (self.bar_background, 0),
        };

        let Some(mut pixmap) = raster.pixmap() else {
            return;
        };

        let width = pixmap.width() as f32;
        let height = pixmap.height() as f32;

        let mut paint = tiny_skia::Paint::default();
        paint.set_color(colour.to_tiny());
        paint.anti_alias = true;

        let rect = tiny_skia::Rect::from_xywh(0.0, 0.0, width, height);
        let Some(rect) = rect else { return };

        if radius == 0 {
            pixmap.fill_rect(rect, &paint, tiny_skia::Transform::identity(), None);
            return;
        }

        let r = f32::from(radius).min(width / 2.0).min(height / 2.0);
        let Some(path) = rounded_rect(0.0, 0.0, width, height, r) else {
            return;
        };

        pixmap.fill_path(
            &path,
            &paint,
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
            None,
        );
    }

    /// A close, maximise or minimise glyph drawn as strokes, so the buttons are
    /// still readable without a theme installed. The old fallback filled the
    /// whole button with the foreground colour, which looked like three grey
    /// squares.
    fn draw_button_glyph(&self, name: &str, raster: &mut Raster) {
        let Some(mut pixmap) = raster.pixmap() else {
            return;
        };

        let width = pixmap.width() as f32;
        let height = pixmap.height() as f32;
        let short = width.min(height);
        let inset = (short * 0.30).max(2.0);
        let (x0, y0) = (inset, inset);
        let (x1, y1) = (width - inset, height - inset);

        let mut paint = tiny_skia::Paint::default();
        paint.set_color(self.bar_foreground.to_tiny());
        paint.anti_alias = true;

        let stroke = tiny_skia::Stroke {
            width: (short * 0.09).max(1.0),
            line_cap: tiny_skia::LineCap::Round,
            line_join: tiny_skia::LineJoin::Round,
            ..Default::default()
        };

        let mut builder = tiny_skia::PathBuilder::new();
        match name {
            "button-close" => {
                builder.move_to(x0, y0);
                builder.line_to(x1, y1);
                builder.move_to(x1, y0);
                builder.line_to(x0, y1);
            }
            "button-minimize" => {
                let y = (y0 + y1) / 2.0;
                builder.move_to(x0, y);
                builder.line_to(x1, y);
            }
            "button-maximize" => {
                builder.move_to(x0, y0);
                builder.line_to(x1, y0);
                builder.line_to(x1, y1);
                builder.line_to(x0, y1);
                builder.close();
            }
            _ => return,
        }

        let Some(path) = builder.finish() else {
            return;
        };

        pixmap.stroke_path(
            &path,
            &paint,
            &stroke,
            tiny_skia::Transform::identity(),
            None,
        );
    }
}

/// A rounded rectangle as a path. tiny-skia has no rounded-rect type, so the
/// arcs are emitted as quadratics, which is visually identical at these radii.
fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w / 2.0).min(h / 2.0);
    let (x0, y0, x1, y1) = (x, y, x + w, y + h);

    let mut builder = tiny_skia::PathBuilder::new();
    builder.move_to(x0 + r, y0);
    builder.line_to(x1 - r, y0);
    builder.quad_to(x1, y0, x1, y0 + r);
    builder.line_to(x1, y1 - r);
    builder.quad_to(x1, y1, x1 - r, y1);
    builder.line_to(x0 + r, y1);
    builder.quad_to(x0, y1, x0, y1 - r);
    builder.line_to(x0, y0 + r);
    builder.quad_to(x0, y0, x0 + r, y0);
    builder.close();
    builder.finish()
}

fn resolve_theme_dir(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.is_dir() {
        return Some(candidate.to_path_buf());
    }

    let mut roots = Vec::new();
    if let Some(config) = std::env::var_os("XDG_CONFIG_HOME") {
        roots.push(PathBuf::from(config).join("maverick").join("themes"));
    } else if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".config/maverick/themes"));
    }
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        roots.push(PathBuf::from(data).join("maverick/themes"));
    } else if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".local/share/maverick/themes"));
    }
    roots.push(PathBuf::from("/usr/local/share/maverick/themes"));
    roots.push(PathBuf::from("/usr/share/maverick/themes"));

    // Running straight from a checkout (`target/release/maverick`) should use
    // the SVGs in `themes/` without an install step. An installed binary hits
    // the `../share` candidate or the system paths above.
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        for relative in ["themes", "../../themes", "../share/maverick/themes"] {
            roots.push(exe_dir.join(relative));
        }
    }

    for root in roots {
        let dir = root.join(name);
        if dir.is_dir() {
            return Some(dir);
        }
    }

    None
}
