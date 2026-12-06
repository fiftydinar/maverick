//! The pointer cursor, shared by the WM, the greeter and the lock screen.
//!
//! Those three are separate X clients, so each has to set the cursor on the
//! window it owns; yserver's built-in default is used otherwise. The preferred
//! source is the theme's `cursors_scalable` SVG (as shipped by Breeze Light),
//! rasterised here at the requested size so the cursor follows the same
//! vector-at-any-scale rule as the rest of the UI. Themes without scalable
//! cursors fall back to their Xcursor raster.

use anyhow::{Context, Result};
use serde::Deserialize;
use x11rb::connection::Connection;
use x11rb::protocol::render::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConnectionExt as _, CreateGCAux, ImageFormat, Window,
};

const DEFAULT_THEME: &str = "Breeze_Light";
const DEFAULT_SIZE: u32 = 24;

#[derive(Deserialize)]
struct ScalableFrame {
    filename: String,
    hotspot_x: f64,
    hotspot_y: f64,
    nominal_size: f64,
}

/// Install the configured cursor on `target`. Bitmaps are allocated on
/// `drawable` (normally the root window) to identify the screen.
pub fn install<C: Connection>(conn: &C, target: Window, drawable: Window) -> Result<()> {
    let requested = std::env::var("XCURSOR_SIZE")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(DEFAULT_SIZE);
    install_with_size(conn, target, drawable, requested)
}

/// Install the configured cursor at an explicit pixel size. Callers pass the
/// output scale (24 × DPI/96) so the pointer grows with per-monitor scaling.
pub fn install_with_size<C: Connection>(
    conn: &C,
    target: Window,
    drawable: Window,
    requested: u32,
) -> Result<()> {
    let theme_name = std::env::var("XCURSOR_THEME").unwrap_or_else(|_| DEFAULT_THEME.to_string());
    let requested = requested.max(1);
    let theme = xcursor::CursorTheme::load(&theme_name);

    if let Some(directory) = theme.load_scalable("left_ptr") {
        match install_scalable(conn, target, drawable, &directory, requested) {
            Ok(()) => {
                tracing::info!(theme = %theme_name, size = requested, "installed the scalable cursor");
                return Ok(());
            }
            Err(err) => {
                tracing::warn!(%err, "cannot load the scalable cursor, falling back to Xcursor")
            }
        }
    }

    let path = theme
        .load_icon("left_ptr")
        .with_context(|| format!("cursor theme {theme_name:?} has no left_ptr"))?;
    install_xcursor(conn, target, drawable, &path, requested)?;
    tracing::info!(theme = %theme_name, "installed the Xcursor fallback");
    Ok(())
}

fn install_scalable<C: Connection>(
    conn: &C,
    target: Window,
    drawable: Window,
    directory: &std::path::Path,
    requested: u32,
) -> Result<()> {
    let metadata = std::fs::read_to_string(directory.join("metadata.json"))
        .with_context(|| format!("cannot read {}/metadata.json", directory.display()))?;
    let frames: Vec<ScalableFrame> = serde_json::from_str(&metadata)
        .with_context(|| format!("cannot parse {}/metadata.json", directory.display()))?;
    let frame = frames
        .first()
        .context("the scalable cursor has no frames")?;

    let svg_path = directory.join(&frame.filename);
    let svg = std::fs::read_to_string(&svg_path)
        .with_context(|| format!("cannot read {}", svg_path.display()))?;
    let tree = resvg::usvg::Tree::from_str(&svg, &resvg::usvg::Options::default())
        .with_context(|| format!("cannot parse {}", svg_path.display()))?;

    let scale = f64::from(requested) / frame.nominal_size.max(1.0);
    let width = (tree.size().width() * scale as f32).round().max(1.0) as u32;
    let height = (tree.size().height() * scale as f32).round().max(1.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)
        .context("cannot allocate the cursor raster")?;
    let mut canvas = pixmap.as_mut();
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale as f32, scale as f32),
        &mut canvas,
    );

    // tiny-skia stores premultiplied RGBA; Render ARGB32 on a little-endian
    // server wants premultiplied BGRA (0xAARRGGBB).
    let mut data = Vec::with_capacity(pixmap.data().len());
    for pixel in pixmap.data().chunks_exact(4) {
        data.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
    }

    let xhot = (frame.hotspot_x * scale)
        .round()
        .clamp(0.0, f64::from(width - 1)) as u16;
    let yhot = (frame.hotspot_y * scale)
        .round()
        .clamp(0.0, f64::from(height - 1)) as u16;
    upload(conn, target, drawable, width, height, &data, xhot, yhot)
}

fn install_xcursor<C: Connection>(
    conn: &C,
    target: Window,
    drawable: Window,
    path: &std::path::Path,
    requested: u32,
) -> Result<()> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let images = xcursor::parser::parse_xcursor(&bytes).context("cannot parse the cursor file")?;
    let image = images
        .iter()
        .min_by_key(|image| (i64::from(image.size) - i64::from(requested)).abs())
        .context("the cursor file has no images")?;
    // `pixels_rgba` keeps the file's native byte order, which is the same
    // little-endian premultiplied ARGB32 a Render picture expects.
    upload(
        conn,
        target,
        drawable,
        image.width,
        image.height,
        &image.pixels_rgba,
        image.xhot as u16,
        image.yhot as u16,
    )
}

#[allow(clippy::too_many_arguments)]
fn upload<C: Connection>(
    conn: &C,
    target: Window,
    drawable: Window,
    width: u32,
    height: u32,
    data: &[u8],
    xhot: u16,
    yhot: u16,
) -> Result<()> {
    let pixmap = conn.generate_id()?;
    conn.create_pixmap(32, pixmap, drawable, width as u16, height as u16)?;
    let gc = conn.generate_id()?;
    conn.create_gc(gc, pixmap, &CreateGCAux::new())?;
    conn.put_image(
        ImageFormat::Z_PIXMAP,
        pixmap,
        gc,
        width as u16,
        height as u16,
        0,
        0,
        0,
        32,
        data,
    )?;
    conn.free_gc(gc)?;

    let formats = conn.render_query_pict_formats()?.reply()?.formats;
    let format = formats
        .iter()
        .find(|format| {
            format.type_ == render::PictType::DIRECT
                && format.depth == 32
                && format.direct.red_mask == 0xff
                && format.direct.green_mask == 0xff
                && format.direct.blue_mask == 0xff
                && format.direct.alpha_mask == 0xff
        })
        .context("the server has no ARGB32 picture format")?;

    let picture = conn.generate_id()?;
    conn.render_create_picture(picture, pixmap, format.id, &render::CreatePictureAux::new())?;
    let cursor = conn.generate_id()?;
    conn.render_create_cursor(cursor, picture, xhot, yhot)?;
    conn.render_free_picture(picture)?;
    conn.free_pixmap(pixmap)?;
    conn.change_window_attributes(target, &ChangeWindowAttributesAux::new().cursor(cursor))?;
    conn.flush()?;
    Ok(())
}
