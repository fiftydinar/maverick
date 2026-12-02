//! A cascading menu drawn by the window manager.
//!
//! This is the drawing half of the global menu bar. It knows nothing about
//! D-Bus: it is handed a tree of [`MenuEntry`] and paints it, one
//! override-redirect window per level, exactly like the bar and the launcher —
//! an SVG background rasterised at the output's scale, then glyphs at the same
//! scale. No toolkit, no foreign windows, no client-side widgets.
//!
//! A level is opened at a position the caller picks; a row with a nested menu
//! opens the next level to its right, or to the left when there is no room, and
//! a click on a leaf reports the action so the caller can invoke it. Only one
//! cascade is ever open, so moving to another row of a parent level closes the
//! levels to its right.

use anyhow::Result;
use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, EventMask, Window};

use crate::appmenu::{MenuEntry, MenuTarget};
use crate::text::TextEngine;
use crate::theme::{Raster, Theme};
use crate::x11::X11;

/// Row height, in logical pixels.
const ROW: f64 = 27.0;
/// A group break is a gap, not a full row.
const BREAK: f64 = 8.0;
/// Horizontal padding inside a level.
const PADDING: f64 = 14.0;
/// Text size, in logical pixels.
const FONT: f64 = 12.0;
/// Space reserved on the right of a row that opens a submenu.
const ARROW: f64 = 16.0;
/// A level is never narrower than this, in logical pixels.
const MIN_WIDTH: f64 = 130.0;

/// What a click on the menu asked for.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// A submenu opened or closed; the result must be redrawn.
    Changed,
    /// A leaf was chosen. The caller invokes the action.
    Activate {
        action: String,
        target: Option<MenuTarget>,
    },
    /// A click inside the menu that led nowhere, such as on a break.
    Ignored,
}

struct Level {
    window: Window,
    geometry: (i16, i16, u16, u16),
    entries: Vec<MenuEntry>,
}

/// An open cascade. Empty means closed.
pub struct Popup {
    levels: Vec<Level>,
    scale: f64,
    flash: Option<(Window, (i32, i32), std::time::Instant)>,
    close_at: Option<std::time::Instant>,
}

impl Popup {
    /// Open a first level at `anchor`.
    pub fn open(
        x11: &X11,
        theme: &mut Theme,
        text: &TextEngine,
        anchor: (i16, i16),
        entries: Vec<MenuEntry>,
        scale: f64,
    ) -> Result<Self> {
        // A context menu can be anchored anywhere, including the bottom of the
        // screen. Keep its first level inside the output instead of running off
        // it, exactly as a submenu would be flipped.
        let (width, height) = measure(&entries, scale, text);
        let x = i32::from(anchor.0)
            .min(i32::from(x11.width) - i32::from(width))
            .max(0);
        let y = i32::from(anchor.1)
            .min(i32::from(x11.height) - i32::from(height))
            .max(0);
        let anchor = (x as i16, y as i16);

        let level = level_at(x11, theme, text, entries, anchor, scale)?;

        Ok(Self {
            levels: vec![level],
            scale,
            flash: None,
            close_at: None,
        })
    }

    /// True when the window is one of the cascade's own levels.
    pub fn contains(&self, window: Window) -> bool {
        self.levels.iter().any(|level| level.window == window)
    }

    /// Destroy every level.
    pub fn close(&mut self, x11: &X11) {
        while let Some(level) = self.levels.pop() {
            let _ = x11.conn.destroy_window(level.window);
        }
        x11.flush();
    }

    /// Destroy the levels to the right of `keep`, which stays open.
    fn truncate(&mut self, x11: &X11, keep: usize) {
        while self.levels.len() > keep + 1 {
            if let Some(level) = self.levels.pop() {
                let _ = x11.conn.destroy_window(level.window);
            }
        }
        x11.flush();
    }

    /// Handle a click at `y` inside `window`.
    pub fn click(
        &mut self,
        x11: &X11,
        theme: &mut Theme,
        text: &TextEngine,
        window: Window,
        x: i32,
        y: i32,
    ) -> Result<Outcome> {
        let Some(level_index) = self.levels.iter().position(|level| level.window == window) else {
            return Ok(Outcome::Ignored);
        };

        let Some(row) = self.row_at(level_index, y) else {
            return Ok(Outcome::Ignored);
        };

        // Everything below is owned so the borrow of the level ends before any
        // window is created or destroyed.
        let entry = &self.levels[level_index].entries[row.index];
        let folder = entry.is_folder();
        let submenu = entry.submenu().to_vec();
        let action = entry.action().map(str::to_string);
        let target = entry.target().cloned();
        let row_y = row.y;

        if folder {
            // The cascade is a single path: anything to the right is replaced.
            self.truncate(x11, level_index);

            let (width, height) = measure(&submenu, self.scale, text);
            let anchor = self.anchor_for(level_index, row_y, width, height, x11);
            let level = level_at(x11, theme, text, submenu, anchor, self.scale)?;
            self.levels.push(level);

            return Ok(Outcome::Changed);
        }

        match action {
            Some(action) => {
                self.flash = Some((window, (x, y), std::time::Instant::now()));
                self.close_at =
                    Some(std::time::Instant::now() + std::time::Duration::from_millis(360));
                Ok(Outcome::Activate { action, target })
            }
            None => Ok(Outcome::Ignored),
        }
    }

    /// Paint every level. The caller uploads, because a level has no connection
    /// of its own.
    pub fn render(&self, theme: &mut Theme, text: &TextEngine) -> Vec<(Window, u16, u16, Raster)> {
        self.levels
            .iter()
            .map(|level| {
                let (window, width, height, mut canvas) = paint(theme, text, level, self.scale);
                if let Some((flash_window, (x, y), started)) = self.flash
                    && flash_window == window
                {
                    let progress = started.elapsed().as_secs_f32() / 0.360;
                    if progress < 1.0 {
                        crate::bar::draw_click_flash(
                            &mut canvas,
                            (x, y),
                            self.scale,
                            progress,
                            theme.accent,
                        );
                    }
                }
                (window, width, height, canvas)
            })
            .collect()
    }

    pub fn animation_pending(&self) -> bool {
        self.flash.is_some() || self.close_at.is_some()
    }

    pub fn flash_active(&self) -> bool {
        self.flash.is_some_and(|(_, _, started)| {
            started.elapsed() < std::time::Duration::from_millis(360)
        })
    }

    pub fn close_due(&self) -> bool {
        self.close_at
            .is_some_and(|at| std::time::Instant::now() >= at)
    }

    /// Which row of a level a y coordinate falls on, in device pixels.
    fn row_at(&self, level_index: usize, y: i32) -> Option<Row> {
        let entries = &self.levels[level_index].entries;
        let mut top = 0i32;

        for (index, entry) in entries.iter().enumerate() {
            let height = row_height(entry, self.scale);
            if y >= top && y < top + height {
                // A break is not a row: a click on it does nothing.
                return matches!(entry, MenuEntry::Item { .. }).then_some(Row { index, y: top });
            }
            top += height;
        }

        None
    }

    /// Where a submenu of the given level goes: beside the row, flipped to the
    /// other side when it would run off the screen.
    fn anchor_for(
        &self,
        level_index: usize,
        row_y: i32,
        width: u16,
        height: u16,
        x11: &X11,
    ) -> (i16, i16) {
        let (level_x, level_y, level_width, _) = self.levels[level_index].geometry;
        let screen_width = i32::from(x11.width);
        let screen_height = i32::from(x11.height);

        let mut x = i32::from(level_x) + i32::from(level_width);
        if x + i32::from(width) > screen_width {
            x = i32::from(level_x) - i32::from(width);
        }

        let mut y = i32::from(level_y) + row_y;
        if y + i32::from(height) > screen_height {
            y = screen_height - i32::from(height);
        }

        (x.max(0) as i16, y.max(0) as i16)
    }
}

struct Row {
    index: usize,
    /// Top of the row inside its level, in device pixels.
    y: i32,
}

/// Height one entry occupies, in device pixels.
fn row_height(entry: &MenuEntry, scale: f64) -> i32 {
    let logical = match entry {
        MenuEntry::Separator => BREAK,
        MenuEntry::Item { .. } => ROW,
    };
    (logical * scale).round().max(1.0) as i32
}

/// The size a level needs, in device pixels.
fn measure(entries: &[MenuEntry], scale: f64, text: &TextEngine) -> (u16, u16) {
    let padding = (PADDING * scale).round() as i32;
    let arrow = (ARROW * scale).round() as i32;
    let font = (FONT * scale) as f32;

    let mut width = (MIN_WIDTH * scale).round() as i32;
    let mut height = 0i32;

    for entry in entries {
        height += row_height(entry, scale);

        if let MenuEntry::Item { label, submenu, .. } = entry {
            let text_width = text.measure(label, font).0.round() as i32;
            let reserve = if submenu.is_empty() { 0 } else { arrow };
            width = width.max(text_width + reserve + padding * 2);
        }
    }

    (width.max(1) as u16, height.max(1) as u16)
}

/// Create one level's window, paint it, and map it once it has content.
fn level_at(
    x11: &X11,
    theme: &mut Theme,
    text: &TextEngine,
    entries: Vec<MenuEntry>,
    anchor: (i16, i16),
    scale: f64,
) -> Result<Level> {
    let (width, height) = measure(&entries, scale, text);

    let window = x11.create_window(
        x11.root,
        x11.frame_depth(),
        x11.frame_visual(),
        anchor.0,
        anchor.1,
        width,
        height,
        &CreateWindowAux::new()
            .background_pixel(0)
            .override_redirect(1)
            .backing_store(x11rb::protocol::xproto::BackingStore::ALWAYS)
            .event_mask(EventMask::EXPOSURE | EventMask::BUTTON_PRESS),
    )?;

    x11.set_cardinals(window, x11.atoms.maverick_appmenu, &[1])?;

    let level = Level {
        window,
        geometry: (anchor.0, anchor.1, width, height),
        entries,
    };

    // Uploaded before the map, so the level never appears empty.
    let (_, width, height, canvas) = paint(theme, text, &level, scale);
    x11.put_rgba(window, x11.frame_depth(), width, height, &canvas.data)?;
    x11.conn.map_window(window)?;
    x11.flush();

    Ok(level)
}

fn paint(
    theme: &mut Theme,
    text: &TextEngine,
    level: &Level,
    scale: f64,
) -> (Window, u16, u16, Raster) {
    let (_, _, width, height) = level.geometry;

    let mut canvas = match theme.image("menu", width, height) {
        Some(background) => background,
        None => Raster::new(width, height),
    };

    let padding = (PADDING * scale) as f32;
    let font = (FONT * scale) as f32;
    let row = (ROW * scale) as f32;
    let arrow = (ARROW * scale) as f32;

    let mut top = 0i32;

    for entry in &level.entries {
        let entry_height = row_height(entry, scale);

        let MenuEntry::Item { label, submenu, .. } = entry else {
            // A break is drawn as a gap: it reads the same and needs no colour
            // the theme may not define.
            top += entry_height;
            continue;
        };

        let baseline = top as f32 + row / 2.0 + font * 0.36;
        text.draw(
            &mut canvas,
            label,
            padding,
            baseline,
            font,
            theme.menu_foreground,
        );

        if !submenu.is_empty() {
            // A plain ">" rather than a fancy chevron: it is in every font the
            // user may have chosen, and a missing glyph is worse than a plain
            // one.
            let x = f32::from(width) - padding - arrow;
            text.draw(
                &mut canvas,
                ">",
                x,
                baseline,
                font,
                theme.menu_foreground.with_alpha(0x90),
            );
        }

        top += entry_height;
    }

    (level.window, width, height, canvas)
}
