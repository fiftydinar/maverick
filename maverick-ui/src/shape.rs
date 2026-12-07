//! X Shape masks with superellipse-cornered rectangles.

use anyhow::Result;
use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{ClipOrdering, Rectangle, Window};

/// The Meego launcher icon uses this superellipse exponent. The old value of
/// four had visibly square shoulders; 2.65 is the fitted value from the
/// Inkscape reference and reads as the same family of curve.
pub const SQUIRCLE_EXPONENT: f64 = 2.65;

/// Per-corner radii, in device pixels. Zero means a square corner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Corners {
    pub top_left: u16,
    pub top_right: u16,
    pub bottom_right: u16,
    pub bottom_left: u16,
}

impl Corners {
    /// Top-left, top-right, bottom-right, bottom-left, for the drawing paths.
    pub fn radii(self) -> [f32; 4] {
        [
            f32::from(self.top_left),
            f32::from(self.top_right),
            f32::from(self.bottom_right),
            f32::from(self.bottom_left),
        ]
    }

    pub fn all(radius: u16) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: radius,
            bottom_left: radius,
        }
    }

    /// A surface hanging from the bar: the bar-side edge stays square, the
    /// opposite edge is rounded.
    pub fn top_square_bottom(radius: u16) -> Self {
        Self {
            top_left: 0,
            top_right: 0,
            bottom_right: radius,
            bottom_left: radius,
        }
    }

    /// A surface sitting on top of the bar.
    pub fn bottom_square_top(radius: u16) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: 0,
            bottom_left: 0,
        }
    }

    /// A surface attached to a parent on its left side.
    pub fn left_square_right(radius: u16) -> Self {
        Self {
            top_left: 0,
            top_right: radius,
            bottom_right: radius,
            bottom_left: 0,
        }
    }

    /// A surface attached to a parent on its right side.
    pub fn right_square_left(radius: u16) -> Self {
        Self {
            top_left: radius,
            top_right: 0,
            bottom_right: 0,
            bottom_left: radius,
        }
    }
}

/// The outer corner radius for an attached menu or popup. The Meego reference
/// is rounder than a conventional 6-8 px card without turning the whole menu
/// into a capsule.
pub fn attached_radius(width: u16, height: u16, scale: f64) -> u16 {
    let proportional = (f64::from(width.min(height)) * 0.14).round();
    let minimum = (18.0 * scale).round();
    proportional.max(minimum).max(1.0) as u16
}

/// Clip `window` to a rectangle with per-corner superellipse corners.
pub fn squircle_window<C: Connection>(
    conn: &C,
    window: Window,
    width: u16,
    height: u16,
    corners: Corners,
) -> Result<()> {
    if width == 0 || height == 0 {
        return Ok(());
    }

    let w = u32::from(width);
    let h = u32::from(height);
    let clamp = |radius: u16| u32::from(radius).min(w / 2).min(h / 2);
    let top_left = clamp(corners.top_left);
    let top_right = clamp(corners.top_right);
    let bottom_right = clamp(corners.bottom_right);
    let bottom_left = clamp(corners.bottom_left);

    let mut rectangles = Vec::with_capacity(usize::from(height));
    if top_left == 0 && top_right == 0 && bottom_right == 0 && bottom_left == 0 {
        rectangles.push(Rectangle {
            x: 0,
            y: 0,
            width,
            height,
        });
    } else {
        for y in 0..h {
            let top_edge = y;
            let bottom_edge = h - 1 - y;
            let left = corner_inset(top_edge, top_left).max(corner_inset(bottom_edge, bottom_left));
            let right =
                corner_inset(top_edge, top_right).max(corner_inset(bottom_edge, bottom_right));
            let width = w.saturating_sub(left + right);
            if width > 0 {
                rectangles.push(Rectangle {
                    x: left as i16,
                    y: y as i16,
                    width: width as u16,
                    height: 1,
                });
            }
        }
    }

    conn.shape_rectangles(
        shape::SO::SET,
        shape::SK::BOUNDING,
        ClipOrdering::UNSORTED,
        window,
        0,
        0,
        &rectangles,
    )?;
    conn.shape_rectangles(
        shape::SO::SET,
        shape::SK::CLIP,
        ClipOrdering::UNSORTED,
        window,
        0,
        0,
        &rectangles,
    )?;
    conn.flush()?;
    Ok(())
}

/// Clip a window to a ring just inside its squircle contour. Used by the
/// close ghost that survives after the real frame has gone.
pub fn squircle_ring<C: Connection>(
    conn: &C,
    window: Window,
    width: u16,
    height: u16,
    radius: u16,
    inset: u16,
    thickness: u16,
) -> Result<()> {
    if width == 0 || height == 0 || thickness == 0 {
        return Ok(());
    }
    let w = u32::from(width);
    let h = u32::from(height);
    let radius = u32::from(radius).min(w / 2).min(h / 2);
    let outer = u32::from(inset);
    let inner = outer + u32::from(thickness);
    let mut rectangles = Vec::with_capacity(usize::from(height) * 2);

    for y in 0..h {
        let Some((outer_left, outer_right)) = span(y, w, h, outer, radius) else {
            continue;
        };
        if let Some((inner_left, inner_right)) = span(y, w, h, inner, radius) {
            if inner_left > outer_left {
                rectangles.push(Rectangle {
                    x: outer_left as i16,
                    y: y as i16,
                    width: (inner_left - outer_left) as u16,
                    height: 1,
                });
            }
            if inner_right < outer_right {
                rectangles.push(Rectangle {
                    x: inner_right as i16,
                    y: y as i16,
                    width: (outer_right - inner_right) as u16,
                    height: 1,
                });
            }
        } else {
            rectangles.push(Rectangle {
                x: outer_left as i16,
                y: y as i16,
                width: (outer_right - outer_left) as u16,
                height: 1,
            });
        }
    }

    conn.shape_rectangles(
        shape::SO::SET,
        shape::SK::BOUNDING,
        ClipOrdering::UNSORTED,
        window,
        0,
        0,
        &rectangles,
    )?;
    conn.shape_rectangles(
        shape::SO::SET,
        shape::SK::CLIP,
        ClipOrdering::UNSORTED,
        window,
        0,
        0,
        &rectangles,
    )?;
    Ok(())
}

/// Make an override-redirect decoration window click-through. The shape
/// extension keeps the ring visible but gives it an empty input region.
pub fn ignore_input<C: Connection>(conn: &C, window: Window) -> Result<()> {
    conn.shape_rectangles(
        shape::SO::SET,
        shape::SK::INPUT,
        ClipOrdering::UNSORTED,
        window,
        0,
        0,
        &[],
    )?;
    Ok(())
}

fn span(y: u32, width: u32, height: u32, inset: u32, radius: u32) -> Option<(u32, u32)> {
    if inset * 2 >= height || y < inset || y >= height - inset {
        return None;
    }
    let edge = (y - inset).min(height - inset - 1 - y);
    let corner = corner_inset(edge, radius);
    let left = inset + corner;
    let right = width.saturating_sub(inset + corner);
    (right > left).then_some((left, right))
}

/// Clip a window with the same radius on every corner.
pub fn squircle_corners<C: Connection>(
    conn: &C,
    window: Window,
    width: u16,
    height: u16,
    radius: u16,
) -> Result<()> {
    squircle_window(conn, window, width, height, Corners::all(radius))
}

fn corner_inset(edge: u32, radius: u32) -> u32 {
    if radius == 0 || edge >= radius {
        return 0;
    }
    let radius_f = f64::from(radius);
    let q = f64::from(radius - edge) / radius_f;
    (radius_f * (1.0 - (1.0 - q.powf(SQUIRCLE_EXPONENT)).powf(1.0 / SQUIRCLE_EXPONENT))).round()
        as u32
}
