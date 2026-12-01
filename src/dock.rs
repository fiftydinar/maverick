//! The bottom dock: pinned applications and open windows, with icons.
//!
//! The dock is a `_NET_WM_WINDOW_TYPE_DOCK` window owned by the WM, laid out at
//! the bottom of the primary output. It reserves its height with
//! `_NET_WM_STRUT_PARTIAL`, so tiled and maximized windows stop above it.
//!
//! Items come from two places: the pinned list in the config, and the windows
//! that are currently running. A running window that matches a pinned entry
//! replaces it rather than appearing twice, which is what makes a dock usable.
//! Matching is on the window class against the pinned entry's `StartupWMClass`
//! or its desktop id, both lowercased.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::Result;
use resvg::tiny_skia;
use x11rb::protocol::xproto::{
    ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, Window,
};

use crate::client::{Client, Kind};
use crate::config::{Dock as DockConfig, DockEntry};
use crate::decor::blit;
use crate::icons::{IconCache, placeholder};
use crate::theme::Raster;
use crate::wm::Wm;
use crate::x11::X11;

/// Gap between items, in logical pixels.
const ITEM_GAP: f64 = 6.0;
/// Inset from the bottom edge of the output, in logical pixels.
const BOTTOM_INSET: f64 = 8.0;
/// How long a click pulse lasts, matching the bar.
const CLICK_FLASH_DURATION: Duration = Duration::from_millis(180);

/// One button in the dock.
#[derive(Debug, Clone)]
pub struct Item {
    /// What the item represents: the desktop id for a pinned app, the window
    /// class for a running one.
    pub key: String,
    pub title: String,
    /// Present for a pinned entry, used when the app is not running.
    pub exec: Option<String>,
    /// Present when the app is running.
    pub window: Option<Window>,
    /// Icon name from the desktop file, or the window class.
    pub icon: Option<String>,
    pub focused: bool,
}

impl Item {
    fn running(&self) -> bool {
        self.window.is_some()
    }
}

pub struct Dock {
    window: Window,
    /// Which output this dock belongs to: its scale, its bottom edge, its strut.
    output_index: usize,
    height_px: u16,
    icon_px: u16,
    scale: f64,
    items: Vec<Item>,
    /// Window rectangles from the last paint, for hit testing.
    slots: Vec<(i32, i32, Window, Option<String>)>,
    geometry: (i16, i16, u16, u16),
    focused_class: Option<String>,
    click_flash: Option<ClickFlash>,
}

/// A brief expanding accent pulse at the last dock click.
struct ClickFlash {
    point: (i32, i32),
    started: Instant,
}

impl Dock {
    /// A dock for one output, placed along that output's bottom edge.
    pub fn new(wm: &mut Wm, output_index: usize) -> Result<Self> {
        let config = wm.config.dock.clone();
        let scale = output_scale(wm, output_index);
        let height_px = scaled(config.height, scale);
        let icon_px = scaled(config.icon_size, scale);

        let window = wm.x11.create_window(
            wm.x11.root,
            wm.x11.frame_depth(),
            wm.x11.frame_visual(),
            0,
            0,
            wm.x11.width,
            height_px,
            &CreateWindowAux::new()
                .background_pixel(0)
                .override_redirect(1)
                .event_mask(
                    EventMask::EXPOSURE
                        | EventMask::BUTTON_PRESS
                        | EventMask::BUTTON_RELEASE
                        | EventMask::POINTER_MOTION
                        | EventMask::LEAVE_WINDOW,
                ),
        )?;

        wm.x11.set_atoms(
            window,
            wm.x11.atoms.net_wm_window_type,
            &[wm.x11.atoms.net_wm_window_type_dock],
        )?;
        wm.x11
            .set_string(window, wm.x11.atoms.net_wm_name, "maverick dock")?;
        wm.x11
            .set_cardinals(window, wm.x11.atoms.maverick_dock, &[1])?;
        wm.x11.conn.map_window(window)?;

        let mut dock = Self {
            window,
            output_index,
            height_px,
            icon_px,
            scale,
            items: Vec::new(),
            slots: Vec::new(),
            geometry: (0, 0, wm.x11.width, height_px),
            focused_class: None,
            click_flash: None,
        };

        dock.rebuild(&wm.config.dock, wm);
        dock.place(wm)?;
        dock.publish_strut(&wm.x11)?;
        dock.paint(wm)?;

        Ok(dock)
    }

    fn place(&mut self, wm: &Wm) -> Result<()> {
        // Along its own output's bottom edge, inset so the icons do not sit on
        // the very edge of the panel.
        let inset = (BOTTOM_INSET * self.scale).round() as i32;

        let (ox, oy, ow, oh) = wm
            .outputs
            .get(self.output_index)
            .map(|output| (output.x, output.y, output.width, output.height))
            .unwrap_or((0, 0, wm.x11.width, wm.x11.height));

        let y = i16::try_from(i32::from(oy) + i32::from(oh) - i32::from(self.height_px) - inset)
            .unwrap_or(0);

        self.geometry = (ox, y, ow, self.height_px);

        wm.x11.conn.configure_window(
            self.window,
            &ConfigureWindowAux::new()
                .x(i32::from(ox))
                .y(i32::from(y))
                .width(u32::from(ow))
                .height(u32::from(self.height_px)),
        )?;

        Ok(())
    }

    fn publish_strut(&self, x11: &X11) -> Result<()> {
        let (x, y, width, _) = self.geometry;
        let bottom = u32::from(x11.height) - u32::from(y.max(0) as u16);

        let strut = [
            0,
            0,
            0,
            bottom,
            0,
            0,
            0,
            0,
            u32::from(x.max(0) as u16),
            u32::from(x.max(0) as u16) + u32::from(width),
            0,
            0,
        ];

        x11.set_cardinals(self.window, x11.atoms.net_wm_strut_partial, &strut)?;
        Ok(())
    }

    pub fn contains(&self, window: Window) -> bool {
        window == self.window
    }

    /// Height the dock reserves at the bottom, in device pixels. It includes
    /// the inset below the icons: the dock's top edge, not the icons, is what a
    /// maximized or tiled window must stop above.
    pub fn reserved(&self) -> u16 {
        let inset = (BOTTOM_INSET * self.scale).round().max(0.0) as u16;
        self.height_px.saturating_add(inset)
    }

    /// Destroy the dock's window. Called when its output goes away.
    pub fn destroy(&mut self, x11: &X11) {
        let _ = x11.conn.destroy_window(self.window);
        x11.flush();
    }

    /// Which output this dock is on.
    pub fn output_index(&self) -> usize {
        self.output_index
    }

    pub fn on_outputs_changed(&mut self, wm: &mut Wm) -> Result<()> {
        if self.output_index >= wm.outputs.len() {
            return Ok(());
        }

        self.scale = output_scale(wm, self.output_index);
        self.height_px = scaled(wm.config.dock.height, self.scale);
        self.icon_px = scaled(wm.config.dock.icon_size, self.scale);

        self.place(wm)?;
        self.publish_strut(&wm.x11)?;
        self.paint(wm)?;
        Ok(())
    }

    /// Recompute the item list from the pinned config and the running windows.
    pub fn rebuild(&mut self, config: &DockConfig, wm: &Wm) {
        let mut items: Vec<Item> = Vec::new();
        let mut claimed: HashSet<Window> = HashSet::new();

        for query in &config.pinned {
            let entry = DockEntry::resolve(query);
            let key = entry.key();
            let mut item = Item {
                key: key.clone(),
                title: entry.name.clone(),
                exec: Some(entry.exec.clone()),
                window: None,
                icon: Some(entry.icon.clone()),
                focused: false,
            };

            // A pinned app that is running takes the running window instead of
            // being drawn twice.
            for client in &wm.clients {
                if client.kind == Kind::Dock || client.kind == Kind::Desktop {
                    continue;
                }
                if !matches_entry(&entry, client) {
                    continue;
                }
                item.window = Some(client.window);
                item.focused = client.focused;
                claimed.insert(client.window);
                break;
            }

            items.push(item);
        }

        let mut running: Vec<&Client> = wm
            .clients
            .iter()
            .filter(|client| client.kind != Kind::Dock && client.kind != Kind::Desktop)
            .filter(|client| !claimed.contains(&client.window))
            .collect();
        running.sort_by_key(|client| client.window);

        // One index for every running window that is not already a pinned app,
        // so its desktop file can supply the real icon instead of relying on
        // the window class being an icon name.
        let desktop_entries = crate::desktop::all();

        for client in running {
            let entry =
                crate::desktop::for_window(&desktop_entries, &client.class, &client.instance);
            let fallback_icon = if client.class.is_empty() {
                client.instance.clone()
            } else {
                client.class.clone()
            };

            items.push(Item {
                key: entry
                    .map(|entry| entry.id.to_lowercase())
                    .unwrap_or_else(|| client.class.to_lowercase()),
                title: if !client.title.is_empty() {
                    client.title.clone()
                } else if let Some(entry) = entry {
                    entry.name.clone()
                } else {
                    client.class.clone()
                },
                exec: None,
                window: Some(client.window),
                icon: entry
                    .map(|entry| entry.icon.clone())
                    .filter(|icon| !icon.is_empty())
                    .or(Some(fallback_icon)),
                focused: client.focused,
            });
        }

        self.items = items;
        self.focused_class = self
            .items
            .iter()
            .find(|item| item.focused)
            .map(|item| item.key.clone());
    }

    pub fn paint(&mut self, wm: &mut Wm) -> Result<()> {
        let (_, _, width, height) = self.geometry;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let mut canvas = Raster::new(width, height);
        self.slots.clear();

        let focused = wm
            .clients
            .iter()
            .find(|client| client.focused)
            .map(|client| client.window);

        let icon_px = i32::from(self.icon_px);
        let gap = (ITEM_GAP * self.scale).round() as i32;
        let count = self.items.len() as i32;

        let total = count * icon_px + (count - 1).max(0) * gap;
        let mut cursor = (i32::from(width) - total) / 2;
        let top = (i32::from(height) - icon_px) / 2;

        let mut cache = IconCache::new();

        for index in 0..self.items.len() {
            let item = self.items[index].clone();

            let raster = item
                .window
                .and_then(|window| cache.window_icon(&wm.x11, window, self.icon_px))
                .or_else(|| {
                    item.icon
                        .as_deref()
                        .and_then(|name| cache.themed(name, self.icon_px))
                })
                .unwrap_or_else(|| {
                    let initial = first_letter(&item.title);
                    placeholder(self.icon_px, wm.theme.accent, &wm.text, &initial)
                });

            // Dim what is not running, so a pinned-but-closed app reads as a
            // launcher rather than an open window.
            let opacity = if item.running() { 1.0 } else { 0.7 };
            blit(&mut canvas, &raster, cursor, top, opacity);

            // Indicator: a bar under the icon, wider when focused.
            let indicator_width = if item.focused {
                icon_px * 2 / 3
            } else if item.running() {
                icon_px / 3
            } else {
                0
            };

            if indicator_width > 0 {
                let colour = if item.focused {
                    wm.theme.accent
                } else {
                    wm.theme.bar_foreground
                };

                let x0 = cursor + (icon_px - indicator_width) / 2;
                let y0 = i32::from(height) - 3;

                for y in y0..(y0 + 2).min(i32::from(height)) {
                    for x in x0..(x0 + indicator_width).min(i32::from(width)) {
                        if x < 0 || y < 0 {
                            continue;
                        }
                        let offset = ((y * i32::from(width) + x) * 4) as usize;
                        canvas.data[offset] = colour.r;
                        canvas.data[offset + 1] = colour.g;
                        canvas.data[offset + 2] = colour.b;
                        canvas.data[offset + 3] = 0xff;
                    }
                }
            }

            self.slots.push((
                cursor,
                icon_px,
                item.window.unwrap_or(x11rb::NONE),
                item.exec.clone(),
            ));

            cursor += icon_px + gap;
        }

        let _ = focused;

        if let Some(flash) = self.click_flash.as_ref() {
            let progress =
                flash.started.elapsed().as_secs_f32() / CLICK_FLASH_DURATION.as_secs_f32();
            if progress < 1.0 {
                draw_click_flash(
                    &mut canvas,
                    flash.point,
                    self.scale,
                    progress,
                    wm.theme.accent,
                );
            }
        }

        wm.x11.put_rgba(
            self.window,
            wm.x11.frame_depth(),
            width,
            height,
            &canvas.data,
        )?;
        wm.x11.flush();

        Ok(())
    }

    /// A click inside the dock. Returns a command to spawn when a pinned entry
    /// that is not running was clicked.
    pub fn click(&mut self, x: i32, y: i32) -> Option<Click> {
        for (left, width, window, exec) in &self.slots {
            if x < *left || x >= *left + *width {
                continue;
            }

            self.click_flash = Some(ClickFlash {
                point: (x, y),
                started: Instant::now(),
            });

            if *window != x11rb::NONE {
                return Some(Click::Focus(*window));
            }

            if let Some(exec) = exec {
                return Some(Click::Spawn(exec.clone()));
            }
        }

        None
    }

    pub fn animation_active(&self) -> bool {
        self.click_flash
            .as_ref()
            .is_some_and(|flash| flash.started.elapsed() < CLICK_FLASH_DURATION)
    }

    /// Repaint while the pulse is running, and once more to clear it.
    pub fn tick(&mut self, wm: &mut Wm) -> Result<()> {
        if self.animation_active() {
            return self.paint(wm);
        }
        if self.click_flash.take().is_some() {
            return self.paint(wm);
        }
        Ok(())
    }
}

fn draw_click_flash(
    canvas: &mut Raster,
    point: (i32, i32),
    scale: f64,
    progress: f32,
    accent: crate::theme::Rgba,
) {
    let progress = progress.clamp(0.0, 1.0);
    let alpha = (72.0 * (1.0 - progress)) as u8;
    let radius = ((3.0 + 9.0 * progress) * scale as f32).max(1.0);
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let Some(path) = tiny_skia::PathBuilder::from_circle(point.0 as f32, point.1 as f32, radius)
    else {
        return;
    };

    let mut paint = tiny_skia::Paint::default();
    paint.set_color(tiny_skia::Color::from_rgba8(
        accent.r, accent.g, accent.b, alpha,
    ));
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        tiny_skia::Transform::identity(),
        None,
    );
}

#[derive(Debug, Clone)]
pub enum Click {
    Focus(Window),
    Spawn(String),
}

/// Scale of one output, or of the desktop when the table is empty.
fn output_scale(wm: &Wm, output_index: usize) -> f64 {
    wm.outputs
        .get(output_index)
        .map_or(1.0, |output| output.scale)
}

fn scaled(logical: u16, scale: f64) -> u16 {
    ((f64::from(logical) * scale).round() as u16).max(1)
}

fn first_letter(value: &str) -> String {
    value
        .chars()
        .find(|ch| ch.is_alphanumeric())
        .map(|ch| ch.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

/// Whether a running window belongs to a pinned entry.
fn matches_entry(entry: &DockEntry, client: &Client) -> bool {
    let class = client.class.to_lowercase();

    if let Some(wm_class) = &entry.wm_class
        && !wm_class.is_empty()
        && class == wm_class.to_lowercase()
    {
        return true;
    }

    if !class.is_empty() && class == entry.key() {
        return true;
    }

    // Electron and several other toolkits report the desktop id as the instance.
    let instance = client.instance.to_lowercase();
    !instance.is_empty() && instance == entry.key()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_of_a_name_skips_leading_punctuation() {
        assert_eq!(first_letter("Thunar"), "T");
        assert_eq!(first_letter("_gnome-terminal"), "G");
        assert_eq!(first_letter(""), "?");
    }

    #[test]
    fn a_dock_height_scales_with_the_output() {
        assert_eq!(scaled(52, 1.0), 52);
        assert_eq!(scaled(52, 1.5), 78);
        assert_eq!(scaled(52, 2.0), 104);
        assert_eq!(scaled(0, 2.0), 1);
    }
}
