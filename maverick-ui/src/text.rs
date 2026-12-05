//! Text rasterised by the WM.
//!
//! The bar and the menus draw their own glyphs instead of asking the server for
//! a core font, for the same reason the theme is SVG: a bar glyph has to be
//! rendered at the output's scale factor. A core font would be one fixed pixel
//! size for the whole display.
//!
//! Coverage is Latin-style left-to-right shaping. Ligatures, bidi and complex
//! script shaping are not implemented; that is a known gap, recorded in
//! `docs/GAPS.md`, and it is why the font size is a render-time argument rather
//! than a cached bitmap.

use anyhow::{Result, anyhow};
use fontdue::{Font, FontSettings};

use crate::theme::{Raster, Rgba};

pub struct TextEngine {
    font: Font,
    bold: Option<Font>,
}

impl TextEngine {
    /// Load `family` by name, falling back to any sans-serif the system has.
    pub fn new(family: &str) -> Result<Self> {
        let mut database = fontdb::Database::new();
        database.load_system_fonts();

        let wanted = if family.is_empty() {
            vec![
                fontdb::Family::Name("Inter"),
                fontdb::Family::Name("Cantarell"),
                fontdb::Family::Name("Noto Sans"),
                fontdb::Family::Name("DejaVu Sans"),
                fontdb::Family::SansSerif,
            ]
        } else {
            vec![fontdb::Family::Name(family), fontdb::Family::SansSerif]
        };

        let font = load_font(&database, &wanted, fontdb::Weight::NORMAL)
            .ok_or_else(|| anyhow!("no usable font found (tried {wanted:?})"))?;
        let bold = load_font(&database, &wanted, fontdb::Weight::BOLD).filter(|bold| {
            // The query may return the regular face when the family has no
            // bold member; keeping it would silently draw regular text.
            bold.file_hash() != font.file_hash()
        });
        if bold.is_none() {
            tracing::debug!("no bold face for the selected family; using regular");
        }

        tracing::debug!("text engine ready");

        Ok(Self { font, bold })
    }

    fn font(&self, bold: bool) -> &Font {
        if bold {
            self.bold.as_ref().unwrap_or(&self.font)
        } else {
            &self.font
        }
    }

    /// Width and height of `text` at `px`, in pixels.
    pub fn measure(&self, text: &str, px: f32) -> (f32, f32) {
        measure_font(&self.font, text, px)
    }

    pub fn measure_bold(&self, text: &str, px: f32) -> (f32, f32) {
        measure_font(self.font(true), text, px)
    }

    /// Baseline that vertically centres a line of `px` text at `centre`.
    pub fn baseline_at(&self, centre: f32, px: f32) -> f32 {
        self.font
            .horizontal_line_metrics(px)
            .map_or(centre, |line| centre + (line.ascent - line.descent) / 2.0)
    }

    /// Baseline that centres the actual glyph bounds of `text` at `centre`.
    ///
    /// Line metrics include accents and leading, which makes short UI labels
    /// look low in a title bar. This uses the rasterised glyph boxes instead.
    pub fn baseline_for(&self, text: &str, centre: f32, px: f32) -> f32 {
        let mut top = f32::INFINITY;
        let mut bottom = f32::NEG_INFINITY;

        for ch in text.chars() {
            if ch.is_whitespace() {
                continue;
            }
            let (metrics, _) = self.font.rasterize(ch, px);
            if metrics.height == 0 {
                continue;
            }
            let glyph_top = -(metrics.height as f32) - metrics.ymin as f32;
            let glyph_bottom = -(metrics.ymin as f32);
            top = top.min(glyph_top);
            bottom = bottom.max(glyph_bottom);
        }

        if top.is_finite() && bottom.is_finite() {
            centre - (top + bottom) / 2.0
        } else {
            self.baseline_at(centre, px)
        }
    }

    /// Size of the box [`Self::draw_rotated_cw`] needs, in device pixels.
    pub fn rotated_size(&self, text: &str, px: f32) -> (u16, u16) {
        let (text_width, line_height, _) = rotated_parts(&self.font, text, px);
        (line_height, text_width)
    }

    /// Draw `text` rotated clockwise, with its top-left corner at `left`,
    /// `top`. Vertical bars use this so labels stay readable without making the
    /// bar as wide as its longest string.
    pub fn draw_rotated_cw(
        &self,
        raster: &mut Raster,
        text: &str,
        left: i32,
        top: i32,
        px: f32,
        colour: Rgba,
    ) {
        let (text_width, line_height, baseline) = rotated_parts(&self.font, text, px);

        let mut source = Raster::new(text_width, line_height);
        draw_font(&self.font, &mut source, text, 1.0, baseline, px, colour);
        if source.data.iter().all(|byte| *byte == 0) {
            return;
        }

        // Clockwise rotation: the horizontal advance becomes downward, and the
        // glyph's vertical extent becomes the target x axis.
        for sy in 0..i32::from(source.height) {
            for sx in 0..i32::from(source.width) {
                let offset = ((sy * i32::from(source.width) + sx) * 4) as usize;
                let alpha = source.data[offset + 3];
                if alpha == 0 {
                    continue;
                }

                let x = left + i32::from(source.height) - 1 - sy;
                let y = top + sx;
                if x < 0 || y < 0 || x >= i32::from(raster.width) || y >= i32::from(raster.height) {
                    continue;
                }

                let target = ((y * i32::from(raster.width) + x) * 4) as usize;
                composite(raster, target, &source.data[offset..offset + 4]);
            }
        }
    }

    /// Draw `text` with its baseline at `baseline_y`, starting at `x`.
    ///
    /// Blending is source-over onto a premultiplied RGBA buffer, which is the
    /// format `put_rgba` hands to the server.
    pub fn draw(
        &self,
        raster: &mut Raster,
        text: &str,
        x: f32,
        baseline_y: f32,
        px: f32,
        colour: Rgba,
    ) {
        draw_font(&self.font, raster, text, x, baseline_y, px, colour);
    }

    pub fn draw_bold(
        &self,
        raster: &mut Raster,
        text: &str,
        x: f32,
        baseline_y: f32,
        px: f32,
        colour: Rgba,
    ) {
        draw_font(self.font(true), raster, text, x, baseline_y, px, colour);
    }
}

fn load_font(
    database: &fontdb::Database,
    wanted: &[fontdb::Family<'_>],
    weight: fontdb::Weight,
) -> Option<Font> {
    let query = fontdb::Query {
        families: wanted,
        weight,
        stretch: fontdb::Stretch::Normal,
        style: fontdb::Style::Normal,
    };

    let id = database.query(&query)?;
    let (bytes, index) = database.with_face_data(id, |data, index| (data.to_vec(), index))?;
    tracing::debug!(index, weight = weight.0, "font face loaded");
    Font::from_bytes(bytes, FontSettings::default()).ok()
}

fn measure_font(font: &Font, text: &str, px: f32) -> (f32, f32) {
    let mut width = 0.0f32;
    let mut height = 0.0f32;

    for ch in text.chars() {
        let (metrics, _) = font.rasterize(ch, px);
        width += metrics.advance_width;
        height = height.max(metrics.height as f32);
    }

    let ascent = font
        .horizontal_line_metrics(px)
        .map_or(px, |line| line.ascent);

    (width, height.max(ascent))
}

fn draw_font(
    font: &Font,
    raster: &mut Raster,
    text: &str,
    x: f32,
    baseline_y: f32,
    px: f32,
    colour: Rgba,
) {
    let mut pen = x;
    let width = i32::from(raster.width);
    let height = i32::from(raster.height);

    for ch in text.chars() {
        let (metrics, coverage) = font.rasterize(ch, px);

        let left = pen.round() as i32 + metrics.xmin;
        let top = baseline_y.round() as i32 - metrics.height as i32 - metrics.ymin;

        for row in 0..metrics.height {
            let y = top + row as i32;
            if y < 0 || y >= height {
                continue;
            }

            for col in 0..metrics.width {
                let x = left + col as i32;
                if x < 0 || x >= width {
                    continue;
                }

                let alpha = coverage[row * metrics.width + col];
                if alpha == 0 {
                    continue;
                }

                let offset = ((y * width + x) * 4) as usize;
                blend(raster, offset, colour, alpha);
            }
        }

        pen += metrics.advance_width;
    }
}

/// Rotated glyph block dimensions and the baseline used to draw it before
/// rotation.
fn rotated_parts(font: &Font, text: &str, px: f32) -> (u16, u16, f32) {
    let (text_width, _) = measure_font(font, text, px);
    let line = font.horizontal_line_metrics(px);
    let ascent = line.map_or(px, |line| line.ascent);
    let descent = line.map_or(0.0, |line| line.descent);
    let width = (text_width.ceil() as u16).saturating_add(2).max(1);
    let height = ((ascent - descent).ceil() as u16).saturating_add(2).max(1);
    let baseline = ascent + 1.0;
    (width, height, baseline)
}

/// Source-over a premultiplied RGBA pixel onto a premultiplied destination.
fn composite(raster: &mut Raster, target: usize, source: &[u8]) {
    let alpha = u32::from(source[3]);
    if alpha == 0 {
        return;
    }
    let inv = 255 - alpha;
    for (channel, source_channel) in source.iter().take(3).enumerate() {
        raster.data[target + channel] = (u32::from(*source_channel)
            + u32::from(raster.data[target + channel]) * inv / 255)
            .min(255) as u8;
    }
    raster.data[target + 3] =
        (alpha + u32::from(raster.data[target + 3]) * inv / 255).min(255) as u8;
}

/// Source-over composite of `colour` with extra `coverage`, onto premultiplied
/// destination bytes.
fn blend(raster: &mut Raster, offset: usize, colour: Rgba, coverage: u8) {
    let src_a = (u32::from(colour.a) * u32::from(coverage)) / 255;
    if src_a == 0 {
        return;
    }

    let inv = 255 - src_a;
    let sr = u32::from(colour.r) * src_a / 255;
    let sg = u32::from(colour.g) * src_a / 255;
    let sb = u32::from(colour.b) * src_a / 255;

    let data = &mut raster.data;
    data[offset] = ((sr + u32::from(data[offset]) * inv / 255).min(255)) as u8;
    data[offset + 1] = ((sg + u32::from(data[offset + 1]) * inv / 255).min(255)) as u8;
    data[offset + 2] = ((sb + u32::from(data[offset + 2]) * inv / 255).min(255)) as u8;
    data[offset + 3] = ((src_a + u32::from(data[offset + 3]) * inv / 255).min(255)) as u8;
}
