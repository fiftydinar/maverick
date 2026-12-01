//! Window decorations.
//!
//! A frame is a real X window that the client is reparented into. Its title bar
//! is an SVG rasterised at the output's scale, so on a 1.5x output the
//! decoration is drawn at 1.5x with vector edges instead of being a 1x bitmap
//! stretched.
//!
//! Sizes in the config are logical pixels; [`DecorMetrics::scaled`] turns them
//! into the device pixels for the output the window sits on.

use anyhow::Result;
use x11rb::protocol::xproto::Window;

use crate::client::Client;
use crate::config::{Button, Decorations};
use crate::text::TextEngine;
use crate::theme::{Raster, Rgba, Theme};
use crate::x11::X11;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecorMetrics {
    pub title_height: u16,
    pub side: u16,
    pub bottom: u16,
    pub radius: u16,
}

impl DecorMetrics {
    pub const NONE: Self = Self {
        title_height: 0,
        side: 0,
        bottom: 0,
        radius: 0,
    };

    pub fn from_config(config: &Decorations) -> Self {
        Self {
            title_height: config.title_height,
            side: config.side,
            bottom: config.bottom,
            radius: config.corner_radius,
        }
    }

    /// Device pixels for an output scale.
    pub fn scaled(self, scale: f64) -> Self {
        let px = |value: u16| ((f64::from(value) * scale).round() as u16).max(1);
        Self {
            title_height: if self.title_height == 0 {
                0
            } else {
                px(self.title_height)
            },
            side: px(self.side),
            bottom: px(self.bottom),
            radius: if self.radius == 0 { 0 } else { px(self.radius) },
        }
    }

    /// Total frame size for a client of `width` x `height`.
    pub fn frame_size(&self, width: u16, height: u16) -> (u16, u16) {
        (
            width.saturating_add(self.side * 2),
            height
                .saturating_add(self.title_height)
                .saturating_add(self.bottom),
        )
    }

    /// Where the client sits inside the frame.
    pub fn client_offset(&self) -> (i16, i16) {
        (self.side as i16, self.title_height as i16)
    }

    pub fn is_empty(&self) -> bool {
        self.title_height == 0 && self.side == 0 && self.bottom == 0
    }
}

/// Draw a complete frame into the frame window.
///
/// Everything is composed into one buffer and uploaded once: background, the
/// buttons, then the title. Uploading three times would tear within the frame
/// on a slow connection.
pub fn draw_frame(
    x11: &X11,
    theme: &mut Theme,
    text: &TextEngine,
    metrics: DecorMetrics,
    client: &Client,
    frame: Window,
    width: u16,
    height: u16,
    focused: bool,
    buttons: &[Button],
    show_title: bool,
    font_size: f32,
) -> Result<()> {
    if width == 0 || height == 0 {
        return Ok(());
    }

    let mut canvas = Raster::new(width, height);

    // Background. The asset is stretched to the frame size, which is what a
    // vector title bar is for: one SVG, any width, no tiling seam.
    if let Some(background) = theme.image("title", width, height) {
        blit(&mut canvas, &background, 0, 0, 1.0);
    }

    // Button strip on the right, right to left, in the order the config lists.
    let button_size = metrics.title_height.saturating_sub(2 * metrics.side.max(1));
    let mut button_x = i32::from(width) - i32::from(metrics.side) - i32::from(button_size);

    for button in buttons {
        let name = match button {
            Button::Close => "button-close",
            Button::Maximize => "button-maximize",
            Button::Minimize => "button-minimize",
        };

        if let Some(image) = theme.image(name, button_size, button_size) {
            let colour = if focused { 1.0 } else { 0.55 };
            blit(
                &mut canvas,
                &image,
                button_x,
                i32::from(metrics.side),
                colour,
            );
        }

        button_x -= i32::from(button_size) + i32::from(metrics.side.max(1));
    }

    if show_title && !client.title.is_empty() && metrics.title_height > 0 {
        let px = font_size * (f64::from(metrics.title_height) / 30.0).max(0.6) as f32;
        let (text_width, _) = text.measure(&client.title, px);

        let available = (button_x - i32::from(metrics.side)).max(0) as f32;
        let title = if text_width > available {
            ellipsize(text, &client.title, px, available)
        } else {
            client.title.clone()
        };

        let ascent = px * 0.75;
        let baseline = f64::from(metrics.side)
            + f64::from(metrics.title_height) / 2.0
            + f64::from(ascent) / 2.0;

        let colour = if focused {
            theme.bar_foreground
        } else {
            theme.bar_foreground.with_alpha(0xa0)
        };

        text.draw(
            &mut canvas,
            &title,
            (f64::from(metrics.side) + 8.0 * f64::from(metrics.side).max(1.0).min(2.0)) as f32,
            baseline as f32,
            px,
            colour,
        );
    }

    let depth = x11.frame_depth();
    x11.put_rgba(frame, depth, width, height, &canvas.data)?;

    Ok(())
}

fn ellipsize(text: &TextEngine, value: &str, px: f32, available: f32) -> String {
    let ellipsis = "…";
    let mut out = String::new();

    for ch in value.chars() {
        let mut candidate = out.clone();
        candidate.push(ch);

        let (width, _) = text.measure(&format!("{candidate}{ellipsis}"), px);
        if width > available {
            break;
        }

        out = candidate;
    }

    out.push_str(ellipsis);
    out
}

/// Copy `source` onto `target` at (`x`, `y`), multiplying alpha by `opacity`.
///
/// Source-over, both premultiplied, so no unpremultiply round trip is needed.
pub fn blit(target: &mut Raster, source: &Raster, x: i32, y: i32, opacity: f32) {
    let tw = i32::from(target.width);
    let th = i32::from(target.height);
    let sw = i32::from(source.width);
    let sh = i32::from(source.height);

    for row in 0..sh {
        let ty = y + row;
        if ty < 0 || ty >= th {
            continue;
        }

        for col in 0..sw {
            let tx = x + col;
            if tx < 0 || tx >= tw {
                continue;
            }

            let src_at = ((row * sw + col) * 4) as usize;
            let dst_at = ((ty * tw + tx) * 4) as usize;

            let mut sa = source.data[src_at + 3];
            let mut sr = source.data[src_at];
            let mut sg = source.data[src_at + 1];
            let mut sb = source.data[src_at + 2];

            if opacity < 1.0 {
                let factor = (opacity.clamp(0.0, 1.0) * 255.0) as u32;
                sa = ((u32::from(sa) * factor) / 255) as u8;
                sr = ((u32::from(sr) * factor) / 255) as u8;
                sg = ((u32::from(sg) * factor) / 255) as u8;
                sb = ((u32::from(sb) * factor) / 255) as u8;
            }

            if sa == 0 {
                continue;
            }

            let inv = 255 - u32::from(sa);
            target.data[dst_at] =
                (u32::from(sr) + u32::from(target.data[dst_at]) * inv / 255) as u8;
            target.data[dst_at + 1] =
                (u32::from(sg) + u32::from(target.data[dst_at + 1]) * inv / 255) as u8;
            target.data[dst_at + 2] =
                (u32::from(sb) + u32::from(target.data[dst_at + 2]) * inv / 255) as u8;
            target.data[dst_at + 3] =
                (u32::from(sa) + u32::from(target.data[dst_at + 3]) * inv / 255) as u8;
        }
    }
}

/// Colour helper used by the bar and the decorations.
pub fn blend_colour(a: Rgba, b: Rgba, factor: f32) -> Rgba {
    let factor = factor.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * factor) as u8;
    Rgba {
        r: mix(a.r, b.r),
        g: mix(a.g, b.g),
        b: mix(a.b, b.b),
        a: mix(a.a, b.a),
    }
}

/// Placeholder for the client mask, kept here so callers do not need to know
/// which X call implements it.
pub fn client_area_offset(metrics: DecorMetrics) -> (i16, i16) {
    metrics.client_offset()
}
