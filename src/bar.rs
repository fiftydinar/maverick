//! The top bar, its modules, and the launcher.
//!
//! The bar is a `_NET_WM_WINDOW_TYPE_DOCK` window owned by the WM. It publishes
//! `_NET_WM_STRUT_PARTIAL`, so tiled and maximized windows stop below it, and it
//! is drawn entirely by us: an SVG background rasterised at the output scale,
//! then glyphs at the same scale.
//!
//! Modules are trait objects picked by name from the config, so enabling,
//! disabling and reordering them is a config edit and not a code change.
//! Everything a module reads comes through [`ModuleCtx`], which is what keeps
//! the bar from holding a reference back into the WM.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use x11rb::protocol::xproto::{
    ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, Window,
};

use crate::config::{Config, LayoutMode};
use crate::decor::blit;
use crate::text::TextEngine;
use crate::theme::{Raster, Theme};
use crate::wm::{BarContext, Wm};
use crate::x11::X11;

/// Horizontal padding a text module keeps on each side, in logical pixels.
const PADDING: f64 = 8.0;
/// Glyph box for status icons, in logical pixels.
const GLYPH: f64 = 16.0;
/// How many launcher rows are shown at once.
const MENU_ROWS: usize = 10;

pub trait Module {
    fn name(&self) -> &'static str;

    /// Width wanted, in device pixels.
    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16;

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, width: u16);

    /// True when the module's visible state changed and the bar must repaint.
    fn update(&mut self, _now: SystemTime) -> bool {
        false
    }

    fn click(&mut self, _offset: i32, _width: u16, _ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        None
    }

    /// Images this module needs drawn, keyed by name, rasterised at `size`.
    ///
    /// A module cannot rasterise by itself: the theme needs `&mut`, and the
    /// tray needs its own icon cache. Collecting them once per paint keeps both
    /// out of the draw path.
    fn glyphs(&self, _size: u16) -> Vec<(String, Raster)> {
        Vec::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickAction {
    ToggleLauncher,
    FocusWorkspace(usize),
    /// Open the focused application's menu at one of its top-level entries.
    /// `offset` is that button's left edge inside the module, in device pixels,
    /// so the popup can be hung under the button that was clicked.
    OpenAppMenu {
        entry: usize,
        offset: i32,
    },
}

pub struct ModuleCtx<'a> {
    pub text: &'a TextEngine,
    pub theme: &'a Theme,
    pub bar: &'a BarContext,
    pub scale: f64,
    pub height: i32,
    pub clock: String,
    /// Which mouse button started the click, for modules that have more than
    /// one action per item.
    pub tray_button: crate::tray::TrayClick,
    /// Theme assets rasterised this frame, so modules that only hold `&Theme`
    /// can still draw them. Rasterising needs `&mut Theme` and happens once in
    /// [`Bar::paint`].
    pub glyphs: &'a HashMap<String, Raster>,
    /// Top-level entries of the focused application's menu bar, ready to draw.
    /// Empty when the application publishes none.
    pub appmenu: &'a [crate::appmenu::MenuEntry],
}

pub struct Bar {
    window: Window,
    /// Which output this bar belongs to. Everything it draws is scaled by that
    /// output's own factor, so a bar on a 1x monitor is not drawn at 2x.
    output_index: usize,
    height_px: u16,
    scale: f64,
    modules: Vec<Box<dyn Module>>,
    /// Width each module got in the last layout, so hit testing and drawing
    /// agree even for content-sized modules.
    widths: Vec<u16>,
    menu: Option<Menu>,
    /// The focused application's menu bar, and the model behind it.
    appmenu: AppMenuState,
    /// The open cascade for one of that menu bar's entries.
    popup: Option<crate::popup::Popup>,
    /// Which top-level entry the open cascade belongs to, so a second click on
    /// the same button closes it instead of reopening it.
    popup_entry: Option<usize>,
    last_paint: Option<SystemTime>,
    geometry: (i16, i16, u16, u16),
}

/// The focused application's menu, and where it comes from.
///
/// The bar owns this rather than the `appmenu` module: a module is a renderer
/// that reads a snapshot out of [`ModuleCtx`], and the popup needs the same tree
/// the module draws. Keeping the provider here is what lets both see one model.
struct AppMenuState {
    host: crate::appmenu::AppMenuHost,
    /// The application whose menu is loaded, read off the focused window.
    target: Option<crate::appmenu::Target>,
    /// The window `target` was read from, so it is only re-read on focus change.
    window: Option<Window>,
    entries: Vec<crate::appmenu::MenuEntry>,
    /// The provider's generation at the last read, so a repaint only happens on
    /// a real change.
    generation: u64,
}

impl AppMenuState {
    fn new() -> Self {
        Self {
            // Starting never fails: an unavailable bus leaves an empty menu.
            host: crate::appmenu::AppMenuHost::start()
                .expect("AppMenuHost::start is infallible by construction"),
            target: None,
            window: None,
            entries: Vec::new(),
            generation: 0,
        }
    }
}

impl Bar {
    /// A bar for one output, placed along that output's top edge.
    pub fn new(wm: &mut Wm, output_index: usize) -> Result<Self> {
        let scale = output_scale(wm, output_index);
        let height_px = scaled_height(wm.config.bar.height, scale);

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
                    EventMask::EXPOSURE | EventMask::BUTTON_PRESS | EventMask::PROPERTY_CHANGE,
                ),
        )?;

        wm.x11.set_atoms(
            window,
            wm.x11.atoms.net_wm_window_type,
            &[wm.x11.atoms.net_wm_window_type_dock],
        )?;
        wm.x11
            .set_string(window, wm.x11.atoms.net_wm_name, "maverick bar")?;
        wm.x11
            .set_cardinals(window, wm.x11.atoms.maverick_bar, &[1])?;

        wm.x11.conn.map_window(window)?;

        let modules = build_modules(&wm.config);
        let count = modules.len();

        let mut bar = Self {
            window,
            output_index,
            height_px,
            scale,
            modules,
            widths: vec![0; count],
            menu: None,
            appmenu: AppMenuState::new(),
            popup: None,
            popup_entry: None,
            last_paint: None,
            geometry: (0, 0, wm.x11.width, height_px),
        };

        bar.place(wm, wm.config.bar.margin)?;
        bar.publish_strut(&wm.x11)?;
        bar.paint(wm)?;

        Ok(bar)
    }

    fn place(&mut self, wm: &Wm, margin_logical: u16) -> Result<()> {
        let margin = ((f64::from(margin_logical) * self.scale).round() as i16).max(0);

        // Along its own output's top edge, no wider than that output. A bar that
        // spans the root would be drawn at one density across two monitors.
        let (ox, oy, ow) = wm
            .outputs
            .get(self.output_index)
            .map(|output| (output.x, output.y, output.width))
            .unwrap_or((0, 0, wm.x11.width));

        let x = ox + margin;
        let y = oy + margin;
        let width = ow.saturating_sub((margin * 2) as u16);

        self.geometry = (x, y, width, self.height_px);

        wm.x11.conn.configure_window(
            self.window,
            &ConfigureWindowAux::new()
                .x(i32::from(x))
                .y(i32::from(y))
                .width(u32::from(width))
                .height(u32::from(self.height_px)),
        )?;

        Ok(())
    }

    /// Reserve the bar's height so tiled windows start below it.
    fn publish_strut(&self, x11: &X11) -> Result<()> {
        let (x, y, width, height) = self.geometry;
        let top = u32::from(y.max(0) as u16) + u32::from(height);

        let strut = [
            0,
            0,
            top,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            u32::from(x.max(0) as u16),
            u32::from(x.max(0) as u16) + u32::from(width),
        ];

        x11.set_cardinals(self.window, x11.atoms.net_wm_strut_partial, &strut)?;
        Ok(())
    }

    pub fn on_outputs_changed(&mut self, wm: &mut Wm) -> Result<()> {
        if self.output_index >= wm.outputs.len() {
            return Ok(());
        }

        self.scale = output_scale(wm, self.output_index);
        self.height_px = scaled_height(wm.config.bar.height, self.scale);

        self.place(wm, wm.config.bar.margin)?;
        self.publish_strut(&wm.x11)?;
        self.paint(wm)?;
        Ok(())
    }

    /// Destroy the bar's windows. Called when its output goes away.
    pub fn destroy(&mut self, x11: &X11) {
        self.close_launcher(x11);
        self.close_appmenu(x11);
        let _ = x11.conn.destroy_window(self.window);
        x11.flush();
    }

    /// Which output this bar is on.
    pub fn output_index(&self) -> usize {
        self.output_index
    }

    pub fn contains(&self, window: Window) -> bool {
        window == self.window
            || self.menu.as_ref().is_some_and(|menu| menu.window == window)
            || self
                .popup
                .as_ref()
                .is_some_and(|popup| popup.contains(window))
    }

    /// Height the bar reserves at the top, in device pixels.
    pub fn reserved_top(&self) -> u16 {
        u16::try_from(i32::from(self.geometry.1.max(0)) + i32::from(self.height_px))
            .unwrap_or(self.height_px)
    }

    pub fn launcher_open(&self) -> bool {
        self.menu.is_some()
    }

    /// Open or close the launcher. The desktop index is built here, on request,
    /// never in the background.
    pub fn toggle_launcher(&mut self, x11: &X11) {
        // The launcher and the application menu are two popups over the same
        // bar; only one of them may be open.
        self.close_appmenu(x11);

        if self.menu.is_some() {
            self.close_launcher(x11);
            return;
        }

        let width = (420.0 * self.scale).round() as u16;
        let height = ((MENU_ROWS as f64 + 1.5) * 22.0 * self.scale).round() as u16;
        let (x, y, ..) = self.geometry;

        match Menu::open(
            x11,
            (x, y + self.height_px as i16, width, height),
            self.scale,
        ) {
            Ok(menu) => self.menu = Some(menu),
            Err(err) => tracing::warn!(%err, "cannot open the launcher"),
        }
    }

    fn close_launcher(&mut self, x11: &X11) {
        if let Some(menu) = self.menu.take() {
            let _ = x11.conn.destroy_window(menu.window);
            x11.flush();
        }
    }

    fn close_appmenu(&mut self, x11: &X11) {
        self.popup_entry = None;
        if let Some(mut popup) = self.popup.take() {
            popup.close(x11);
        }
    }

    /// True when the application menu cascade is open.
    pub fn popup_open(&self) -> bool {
        self.popup.is_some()
    }

    /// Close the cascade, if one is open. A click outside the bar does this.
    pub fn close_popup(&mut self, x11: &X11) {
        if self.popup.is_some() {
            self.close_appmenu(x11);
        }
    }

    /// Re-read which application is focused and what it publishes.
    ///
    /// The target costs three property reads on the focused window, so it is
    /// only re-read when focus actually moves. The model itself is refreshed by
    /// the provider's own thread, and its generation counter says when the
    /// result is different from what is on screen.
    ///
    /// Returns true when the model changed, which means an open cascade is
    /// showing a tree that no longer exists.
    fn refresh_appmenu(&mut self, wm: &Wm) -> bool {
        let focused = wm.focus;
        let mut changed = false;

        if focused != self.appmenu.window {
            self.appmenu.window = focused;

            let target = focused.and_then(|window| crate::appmenu::Target::read(&wm.x11, window));

            if target != self.appmenu.target {
                self.appmenu.host.set_target(target.clone());
                self.appmenu.target = target;
                changed = true;
            }
        }

        let generation = self.appmenu.host.generation();
        if generation != self.appmenu.generation {
            self.appmenu.generation = generation;
            self.appmenu.entries = self.appmenu.host.entries();
            changed = true;
        }

        changed
    }

    /// Open the popup for one top-level entry of the application's menu bar,
    /// hung under the button that was clicked.
    fn open_appmenu(&mut self, wm: &mut Wm, entry: usize, anchor: (i16, i16)) -> Result<()> {
        // Only one popup may hang off the bar at a time.
        self.close_launcher(&wm.x11);

        // Clicking the same button again closes the menu, which is what every
        // menu bar does.
        if self.popup.is_some() && self.popup_entry == Some(entry) {
            self.close_appmenu(&wm.x11);
            return Ok(());
        }

        self.close_appmenu(&wm.x11);

        let Some(item) = self.appmenu.entries.get(entry) else {
            return Ok(());
        };

        let entries = item.submenu().to_vec();
        if entries.is_empty() {
            return Ok(());
        }

        match crate::popup::Popup::open(
            &wm.x11,
            &mut wm.theme,
            &wm.text,
            anchor,
            entries,
            self.scale,
        ) {
            Ok(popup) => {
                self.popup = Some(popup);
                self.popup_entry = Some(entry);
            }
            Err(err) => tracing::warn!(%err, "cannot open the application menu"),
        }

        Ok(())
    }

    /// Render the open cascade. Called on every bar paint, and after a click
    /// opened another level.
    fn paint_popup(&self, wm: &mut Wm) -> Result<()> {
        let Some(popup) = self.popup.as_ref() else {
            return Ok(());
        };

        for (window, width, height, canvas) in popup.render(&mut wm.theme, &wm.text) {
            wm.x11
                .put_rgba(window, wm.x11.frame_depth(), width, height, &canvas.data)?;
        }

        Ok(())
    }

    /// A click inside the cascade.
    fn click_popup(&mut self, wm: &mut Wm, window: Window, y: i32) -> Result<()> {
        let Some(mut popup) = self.popup.take() else {
            return Ok(());
        };

        let outcome = popup.click(&wm.x11, &mut wm.theme, &wm.text, window, y);

        match outcome {
            Ok(crate::popup::Outcome::Activate { action, target }) => {
                // The application runs its own action. Nothing here knows what
                // "New Window" means, which is the point of the protocol.
                tracing::debug!(action, "menu action");
                self.appmenu.host.activate(&action, target);
                self.popup_entry = None;
                popup.close(&wm.x11);
            }
            Ok(crate::popup::Outcome::Changed) => {
                self.popup = Some(popup);
                self.paint_popup(wm)?;
                wm.x11.flush();
            }
            Ok(crate::popup::Outcome::Ignored) => {
                self.popup = Some(popup);
            }
            Err(err) => {
                self.popup_entry = None;
                popup.close(&wm.x11);
                return Err(err);
            }
        }

        Ok(())
    }

    /// Feed a key to the launcher. `ch` is the printable character the key
    /// produces, if any. Returns true when the key was consumed.
    pub fn handle_menu_input(&mut self, x11: &X11, keycode: u8, ch: Option<char>) -> bool {
        let Some(menu) = self.menu.as_mut() else {
            return false;
        };

        match menu.handle_key(keycode, ch) {
            MenuKey::Close => {
                self.close_launcher(x11);
                true
            }
            MenuKey::Run => {
                let command = menu.selected_command();
                self.close_launcher(x11);
                if let Some(command) = command {
                    let _ = std::process::Command::new("sh")
                        .arg("-c")
                        .arg(command)
                        .spawn();
                }
                true
            }
            MenuKey::Changed | MenuKey::Ignored => true,
        }
    }

    pub fn tick(&mut self, wm: &mut Wm) -> Result<()> {
        let now = SystemTime::now();
        let mut dirty = false;

        for module in &mut self.modules {
            if module.update(now) {
                dirty = true;
            }
        }

        // A different application is focused, or the focused one changed its own
        // menu: either way the bar shows something stale, and an open cascade is
        // showing a tree that no longer exists.
        if self.refresh_appmenu(wm) {
            self.close_appmenu(&wm.x11);
            dirty = true;
        }

        let stale = self
            .last_paint
            .map(|last| now.duration_since(last).unwrap_or_default() > Duration::from_secs(5))
            .unwrap_or(true);

        if dirty || stale {
            self.paint(wm)?;
        }

        Ok(())
    }

    pub fn click(
        &mut self,
        wm: &mut Wm,
        window: Window,
        x: i32,
        y: i32,
        button: crate::tray::TrayClick,
    ) -> Result<()> {
        // A click on the cascade belongs to it, not to the bar behind it.
        if self
            .popup
            .as_ref()
            .is_some_and(|popup| popup.contains(window))
        {
            return self.click_popup(wm, window, y);
        }

        if self.menu.as_ref().is_some_and(|menu| menu.window == window) {
            let command = self.menu.as_mut().and_then(|menu| menu.click(x));
            if let Some(command) = command {
                self.close_launcher(&wm.x11);
                let _ = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(command)
                    .spawn();
            }
            return Ok(());
        }

        let Some((index, offset, width)) = self.hit_test(x) else {
            // A click on the bar but outside every module: dismiss the menu,
            // the same as a click anywhere else on the desktop.
            self.close_appmenu(&wm.x11);
            return Ok(());
        };

        let context = wm.bar_context();
        let glyphs = self.rasterise_glyphs(&mut wm.theme);
        let clock = current_clock();

        let ctx = ModuleCtx {
            text: &wm.text,
            theme: &wm.theme,
            bar: &context,
            scale: self.scale,
            height: i32::from(self.height_px),
            clock,
            tray_button: button,
            glyphs: &glyphs,
            appmenu: &self.appmenu.entries,
        };

        let action = self.modules[index].click(offset, width, &ctx);

        match action {
            Some(ClickAction::ToggleLauncher) => {
                self.toggle_launcher(&wm.x11);
                self.paint(wm)?;
            }
            Some(ClickAction::FocusWorkspace(index)) => {
                wm.focus_workspace(index);
            }
            Some(ClickAction::OpenAppMenu { entry, offset }) => {
                // The button's left edge on the screen: everything to its left
                // in the bar, plus its offset inside the module.
                let before: i32 = self.widths[..index]
                    .iter()
                    .map(|width| i32::from(*width))
                    .sum();

                let anchor = (
                    i32::from(self.geometry.0) + before + offset,
                    i32::from(self.geometry.1) + i32::from(self.height_px),
                );

                self.open_appmenu(wm, entry, (anchor.0 as i16, anchor.1 as i16))?;
            }
            None => {
                // Any other click on the bar dismisses an open menu.
                self.close_appmenu(&wm.x11);
            }
        }

        Ok(())
    }

    fn hit_test(&self, x: i32) -> Option<(usize, i32, u16)> {
        let mut cursor = 0i32;

        for (index, width) in self.widths.iter().enumerate() {
            let width_i32 = i32::from(*width);
            if x >= cursor && x < cursor + width_i32 {
                return Some((index, x - cursor, *width));
            }
            cursor += width_i32;
        }

        None
    }

    fn rasterise_glyphs(&self, theme: &mut Theme) -> HashMap<String, Raster> {
        let mut glyphs = HashMap::new();
        let size = (GLYPH * self.scale).round() as u16;
        if size == 0 {
            return glyphs;
        }

        for module in &self.modules {
            for (name, raster) in module.glyphs(size) {
                glyphs.insert(name, raster);
            }
        }

        let logo = (GLYPH * 1.4 * self.scale).round() as u16;
        if logo > 0
            && let Some(image) = theme.image("start", logo, logo)
        {
            glyphs.insert("start".to_string(), image);
        }

        for name in ["start", "status-wifi", "status-bluetooth"] {
            if let Some(image) = theme.image(name, size, size) {
                glyphs.insert(name.to_string(), image);
            }
        }

        glyphs
    }

    pub fn paint(&mut self, wm: &mut Wm) -> Result<()> {
        let width = self.geometry.2;
        let height = self.height_px;

        if width == 0 || height == 0 {
            return Ok(());
        }

        let mut canvas = match wm.theme.image("bar", width, height) {
            Some(background) => background,
            None => Raster::new(width, height),
        };

        let context = wm.bar_context();
        let glyphs = self.rasterise_glyphs(&mut wm.theme);
        let clock = current_clock();

        let ctx = ModuleCtx {
            text: &wm.text,
            theme: &wm.theme,
            bar: &context,
            scale: self.scale,
            height: i32::from(height),
            clock,
            tray_button: crate::tray::TrayClick::Activate,
            glyphs: &glyphs,
            appmenu: &self.appmenu.entries,
        };

        let mut cursor = 0i32;
        self.widths.resize(self.modules.len(), 0);

        for (index, module) in self.modules.iter().enumerate() {
            let wanted = module.measure(&ctx);
            self.widths[index] = wanted;
            module.draw(&ctx, &mut canvas, cursor, wanted);
            cursor += i32::from(wanted);
        }

        wm.x11.put_rgba(
            self.window,
            wm.x11.frame_depth(),
            width,
            height,
            &canvas.data,
        )?;

        if let Some(menu) = self.menu.as_mut() {
            let menu_canvas = menu.render(&mut wm.theme, &wm.text);
            let (_, _, menu_width, menu_height) = menu.geometry;
            wm.x11.put_rgba(
                menu.window,
                wm.x11.frame_depth(),
                menu_width,
                menu_height,
                &menu_canvas.data,
            )?;
        }

        self.paint_popup(wm)?;

        self.last_paint = Some(SystemTime::now());
        wm.x11.flush();
        Ok(())
    }
}

/// Scale of one output, or of the desktop when the table is empty.
fn output_scale(wm: &Wm, output_index: usize) -> f64 {
    wm.outputs
        .get(output_index)
        .map_or(1.0, |output| output.scale)
}

fn scaled_height(logical: u16, scale: f64) -> u16 {
    ((f64::from(logical) * scale).round() as u16).max(8)
}

/// Build the module list from the config, in the configured order.
fn build_modules(config: &Config) -> Vec<Box<dyn Module>> {
    let mut modules: Vec<Box<dyn Module>> = Vec::new();

    for name in &config.bar.modules {
        if !config.plugins.is_enabled(name) {
            tracing::info!(module = %name, "module disabled by configuration");
            continue;
        }

        let options = config.bar.module_options.get(name);

        let module: Option<Box<dyn Module>> = match name.as_str() {
            "start" => Some(Box::new(StartModule)),
            "appmenu" => Some(Box::new(AppMenuModule)),
            "launcher" => Some(Box::new(LauncherModule)),
            "workspaces" => Some(Box::new(WorkspacesModule)),
            "spacer" => Some(Box::new(SpacerModule)),
            "status" => Some(Box::new(StatusModule::new())),
            "tray" => Some(Box::new(TrayModule::new())),
            "clock" => Some(Box::new(ClockModule::new(options))),
            "layout" => Some(Box::new(LayoutModule)),
            other => {
                tracing::warn!(module = other, "unknown module, skipping");
                None
            }
        };

        if let Some(module) = module {
            tracing::debug!(module = module.name(), "bar module loaded");
            modules.push(module);
        }
    }

    modules
}

// ------------------------------------------------------------------- modules

/// The start button: the top-left button that opens the launcher.
///
/// This is deliberately not the clock. The clock shows the time and nothing
/// else; the button is where a start menu belongs.
struct StartModule;

impl Module for StartModule {
    fn name(&self) -> &'static str {
        "start"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let glyph = (GLYPH * 1.4 * ctx.scale).round() as u16;
        glyph + (PADDING * ctx.scale) as u16 * 2
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, width: u16) {
        let size = (GLYPH * 1.4 * ctx.scale).round() as u16;
        let padding = (PADDING * ctx.scale) as i32;

        // Centre the glyph inside the module rather than pinning it left, so a
        // wider module (a taller bar) does not leave the logo stranded.
        let glyph_x = x + padding + ((i32::from(width) - padding * 2 - i32::from(size)) / 2).max(0);
        let y = (i32::from(canvas.height) - i32::from(size)) / 2;

        if let Some(image) = ctx.glyphs.get("start") {
            blit(canvas, image, glyph_x, y, 1.0);
        } else {
            // No theme asset: a plain accent square stands in, which is
            // recognisable as a button even without the logo.
            let accent = ctx.theme.accent;
            for row in 0..i32::from(size) {
                for col in 0..i32::from(size) {
                    let px = glyph_x + col;
                    let py = y + row;
                    if px < 0
                        || py < 0
                        || px >= i32::from(canvas.width)
                        || py >= i32::from(canvas.height)
                    {
                        continue;
                    }
                    let offset = ((py * i32::from(canvas.width) + px) * 4) as usize;
                    canvas.data[offset] = accent.r;
                    canvas.data[offset + 1] = accent.g;
                    canvas.data[offset + 2] = accent.b;
                    canvas.data[offset + 3] = 0xff;
                }
            }
        }
    }

    fn click(&mut self, _offset: i32, _width: u16, _ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        Some(ClickAction::ToggleLauncher)
    }
}

/// The focused application's menu bar.
///
/// The entries come from `org.gtk.Menus` — see `src/appmenu.rs` for where they
/// are read, and why that needs no toolkit anywhere in the loop. This module is
/// only the renderer: it draws the top-level entries as buttons, and a click on
/// one asks the bar to hang that entry's popup beneath it.
struct AppMenuModule;

/// Each top-level button as `(entry index, width)`, in device pixels.
///
/// `measure`, `draw` and `click` all go through this, so the three agree by
/// construction instead of by three copies of the same arithmetic. Group breaks
/// are skipped but their indices are kept, because a click has to name the entry
/// it opened.
fn appmenu_buttons(
    entries: &[crate::appmenu::MenuEntry],
    scale: f64,
    text: &TextEngine,
) -> Vec<(usize, i32)> {
    let px = 10.0 * scale as f32;
    let padding = (PADDING * scale).round() as i32;

    entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| match entry {
            crate::appmenu::MenuEntry::Separator => None,
            crate::appmenu::MenuEntry::Item { label, .. } => Some((
                index,
                text.measure(label, px).0.round() as i32 + padding * 2,
            )),
        })
        .collect()
}

impl Module for AppMenuModule {
    fn name(&self) -> &'static str {
        "appmenu"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let width: i32 = appmenu_buttons(ctx.appmenu, ctx.scale, ctx.text)
            .iter()
            .map(|(_, width)| *width)
            .sum();
        width.max(0) as u16
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, _width: u16) {
        let px = 10.0 * ctx.scale as f32;
        let baseline = ctx.height as f32 / 2.0 + px * 0.36;
        let padding = (PADDING * ctx.scale).round() as i32;
        let mut cursor = x;

        for (index, width) in appmenu_buttons(ctx.appmenu, ctx.scale, ctx.text) {
            let Some(entry) = ctx.appmenu.get(index) else {
                continue;
            };

            ctx.text.draw(
                canvas,
                entry.label(),
                (cursor + padding) as f32,
                baseline,
                px,
                ctx.theme.bar_foreground,
            );

            cursor += width;
        }
    }

    fn click(&mut self, offset: i32, _width: u16, ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        let mut cursor = 0i32;

        for (index, width) in appmenu_buttons(ctx.appmenu, ctx.scale, ctx.text) {
            if offset >= cursor && offset < cursor + width {
                return Some(ClickAction::OpenAppMenu {
                    entry: index,
                    offset: cursor,
                });
            }
            cursor += width;
        }

        None
    }
}

struct LauncherModule;

impl Module for LauncherModule {
    fn name(&self) -> &'static str {
        "launcher"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let px = 10.0 * ctx.scale as f32;
        ctx.text.measure("Applications", px).0 as u16 + (PADDING * ctx.scale) as u16 * 2
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, width: u16) {
        let _ = width;
        let px = 10.0 * ctx.scale as f32;
        let baseline = ctx.height as f32 / 2.0 + px * 0.36;
        let padding = (PADDING * ctx.scale) as i32;

        ctx.text.draw(
            canvas,
            "Applications",
            (x + padding) as f32,
            baseline,
            px,
            ctx.theme.bar_foreground,
        );
    }

    fn click(&mut self, _offset: i32, _width: u16, _ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        Some(ClickAction::ToggleLauncher)
    }
}

struct WorkspacesModule;

impl Module for WorkspacesModule {
    fn name(&self) -> &'static str {
        "workspaces"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        ((18.0 * ctx.scale) as u16).saturating_mul(ctx.bar.workspaces as u16)
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, width: u16) {
        let _ = width;
        let pill = (18.0 * ctx.scale) as i32;
        let px = 9.0 * ctx.scale as f32;

        for index in 0..ctx.bar.workspaces {
            let label = (index + 1).to_string();
            let text_width = ctx.text.measure(&label, px).0;
            let centre = x + index as i32 * pill + pill / 2;
            let baseline = ctx.height as f32 / 2.0 + px * 0.36;

            let colour = if index == ctx.bar.current_workspace {
                ctx.theme.accent
            } else {
                ctx.theme.bar_foreground.with_alpha(0x90)
            };

            ctx.text.draw(
                canvas,
                &label,
                centre as f32 - text_width / 2.0,
                baseline,
                px,
                colour,
            );
        }
    }

    fn click(&mut self, offset: i32, _width: u16, ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        let pill = (18.0 * ctx.scale) as i32;
        let index = (offset / pill.max(1)).max(0) as usize;
        (index < ctx.bar.workspaces).then_some(ClickAction::FocusWorkspace(index))
    }
}

struct LayoutModule;

impl Module for LayoutModule {
    fn name(&self) -> &'static str {
        "layout"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let px = 9.0 * ctx.scale as f32;
        ctx.text.measure(layout_label(ctx.bar.layout), px).0 as u16
            + (PADDING * ctx.scale) as u16 * 2
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, width: u16) {
        let _ = width;
        let px = 9.0 * ctx.scale as f32;
        let baseline = ctx.height as f32 / 2.0 + px * 0.36;
        let padding = (PADDING * ctx.scale) as i32;

        ctx.text.draw(
            canvas,
            layout_label(ctx.bar.layout),
            (x + padding) as f32,
            baseline,
            px,
            ctx.theme.bar_foreground.with_alpha(0xb0),
        );
    }
}

fn layout_label(mode: LayoutMode) -> &'static str {
    match mode {
        LayoutMode::Stacking => "stacking",
        LayoutMode::Tiling => "tiling",
    }
}

/// Measures zero and draws nothing. Between two modules it pushes what follows
/// to the right; in the default config it separates the left group from the
/// right group.
struct SpacerModule;

impl Module for SpacerModule {
    fn name(&self) -> &'static str {
        "spacer"
    }

    fn measure(&self, _ctx: &ModuleCtx<'_>) -> u16 {
        0
    }

    fn draw(&self, _ctx: &ModuleCtx<'_>, _canvas: &mut Raster, _x: i32, _width: u16) {}
}

/// Wi-Fi and Bluetooth indicators, present only when the hardware is.
///
/// Detection is a filesystem check rather than a background service: a wireless
/// interface appears as `/sys/class/net/*/wireless`, an adapter as
/// `/sys/class/bluetooth/hci0`.
struct StatusModule {
    wifi: bool,
    bluetooth: bool,
}

impl StatusModule {
    fn new() -> Self {
        Self {
            wifi: detect_wifi(),
            bluetooth: detect_bluetooth(),
        }
    }
}

fn detect_wifi() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        path.join("wireless").exists() || path.join("phy80211").exists()
    })
}

fn detect_bluetooth() -> bool {
    Path::new("/sys/class/bluetooth/hci0").exists()
}

impl Module for StatusModule {
    fn name(&self) -> &'static str {
        "status"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let count = u16::from(self.wifi) + u16::from(self.bluetooth);
        count.saturating_mul((GLYPH * ctx.scale) as u16)
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, width: u16) {
        let _ = width;
        let size = (GLYPH * ctx.scale).round() as u16;
        let y = (i32::from(canvas.height) - i32::from(size)) / 2;
        let mut cursor = x;

        for (present, name) in [
            (self.wifi, "status-wifi"),
            (self.bluetooth, "status-bluetooth"),
        ] {
            if !present {
                continue;
            }
            if let Some(image) = ctx.glyphs.get(name) {
                blit(canvas, image, cursor, y, 1.0);
            }
            cursor += i32::from(size);
        }
    }

    fn update(&mut self, _now: SystemTime) -> bool {
        let wifi = detect_wifi();
        let bluetooth = detect_bluetooth();

        if wifi != self.wifi || bluetooth != self.bluetooth {
            self.wifi = wifi;
            self.bluetooth = bluetooth;
            return true;
        }
        false
    }
}

/// System tray, StatusNotifierItem over D-Bus.
///
/// Items are not windows: the host asks each item for its icon and draws it
/// here, then calls back into the item when it is clicked. That is why this
/// draws rather than hosting foreign windows, and why the icons scale with the
/// output like everything else in the bar.
struct TrayModule {
    host: crate::tray::TrayHost,
    count: usize,
    generation: u64,
    /// Icon rectangles from the last paint, for hit testing.
    slots: Vec<(i32, i32, usize)>,
}

impl TrayModule {
    fn new() -> Self {
        Self {
            // Starting never fails: an unavailable bus leaves an empty tray.
            host: crate::tray::TrayHost::start()
                .expect("TrayHost::start is infallible by construction"),
            count: 0,
            generation: 0,
            slots: Vec::new(),
        }
    }
}

impl Module for TrayModule {
    fn name(&self) -> &'static str {
        "tray"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let cell = (GLYPH * ctx.scale).round() as u16;
        cell.saturating_mul(self.count as u16)
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, width: u16) {
        let _ = width;
        let cell = (GLYPH * ctx.scale).round() as u16;
        let y = (i32::from(canvas.height) - i32::from(cell)) / 2;

        for (index, _) in self.slots.iter().enumerate() {
            let px = x + index as i32 * i32::from(cell);
            if let Some(image) = ctx.glyphs.get(&format!("tray-{index}")) {
                blit(canvas, image, px, y, 1.0);
            }
        }
    }

    fn update(&mut self, _now: SystemTime) -> bool {
        let generation = self.host.generation();
        if generation == self.generation {
            return false;
        }

        self.generation = generation;
        self.count = self.host.snapshot().len();
        true
    }

    fn click(&mut self, offset: i32, _width: u16, ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        let cell = (GLYPH * ctx.scale) as i32;
        let index = (offset / cell.max(1)).max(0) as usize;

        if index >= self.count {
            return None;
        }

        // Left activates, middle asks for the secondary action, right opens the
        // item's own menu. All three are the item's decision; the bar only
        // reports which button was used.
        self.host.click(index, ctx.tray_button);
        None
    }

    fn glyphs(&self, size: u16) -> Vec<(String, Raster)> {
        let items = self.host.snapshot();
        let mut cache = crate::icons::IconCache::new();
        let mut out = Vec::with_capacity(items.len());

        for (index, item) in items.iter().enumerate() {
            let raster = item
                .icon_pixels
                .as_ref()
                .and_then(|(width, height, pixels)| {
                    crate::icons::from_rgba(pixels, *width, *height, size)
                })
                .or_else(|| cache.themed(&item.icon_name, size));

            if let Some(raster) = raster {
                out.push((format!("tray-{index}"), raster));
            }
        }

        out
    }
}

struct ClockModule {
    last: String,
}

impl ClockModule {
    /// The format is fixed to `%H:%M` for now; the config key is accepted so a
    /// later version can honour it without a config break.
    fn new(options: Option<&toml::Value>) -> Self {
        if let Some(format) = options
            .and_then(|value| value.get("format"))
            .and_then(|value| value.as_str())
            && format != "%H:%M"
        {
            tracing::info!(format, "clock format is not implemented yet, using %H:%M");
        }

        Self {
            last: String::new(),
        }
    }
}

impl Module for ClockModule {
    fn name(&self) -> &'static str {
        "clock"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let px = 10.0 * ctx.scale as f32;
        ctx.text.measure(&ctx.clock, px).0 as u16 + (PADDING * ctx.scale) as u16 * 2
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, width: u16) {
        let _ = width;
        let px = 10.0 * ctx.scale as f32;
        let baseline = ctx.height as f32 / 2.0 + px * 0.36;
        let padding = (PADDING * ctx.scale) as i32;

        ctx.text.draw(
            canvas,
            &ctx.clock,
            (x + padding) as f32,
            baseline,
            px,
            ctx.theme.bar_foreground,
        );
    }

    fn update(&mut self, _now: SystemTime) -> bool {
        let now = current_clock();
        if now != self.last {
            self.last = now;
            return true;
        }
        false
    }
}

/// Local time. `localtime_r` rather than a timezone crate: the format is fixed,
/// and one libc call is cheaper than a dependency.
fn current_clock() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as libc::time_t)
        .unwrap_or(0);

    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::localtime_r(&seconds, &mut tm) };
    if result.is_null() {
        return String::new();
    }

    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

// ------------------------------------------------------------------ launcher

struct Menu {
    window: Window,
    entries: Vec<crate::desktop::DesktopEntry>,
    filtered: Vec<usize>,
    selected: usize,
    query: String,
    scale: f64,
    geometry: (i16, i16, u16, u16),
}

enum MenuKey {
    Close,
    Run,
    Changed,
    Ignored,
}

impl Menu {
    fn open(x11: &X11, geometry: (i16, i16, u16, u16), scale: f64) -> Result<Self> {
        let (x, y, width, height) = geometry;

        let window = x11.create_window(
            x11.root,
            x11.frame_depth(),
            x11.frame_visual(),
            x,
            y,
            width,
            height,
            &CreateWindowAux::new()
                .background_pixel(0)
                .override_redirect(1)
                .event_mask(EventMask::EXPOSURE | EventMask::BUTTON_PRESS),
        )?;

        x11.set_cardinals(window, x11.atoms.maverick_launcher, &[1])?;
        x11.conn.map_window(window)?;
        x11.flush();

        // Built here: opening the menu is the request for this index.
        let entries = crate::desktop::all();
        let filtered = (0..entries.len()).take(MENU_ROWS).collect();

        Ok(Self {
            window,
            entries,
            filtered,
            selected: 0,
            query: String::new(),
            scale,
            geometry,
        })
    }

    fn refilter(&mut self) {
        let query = self.query.to_lowercase();
        self.filtered = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| query.is_empty() || entry.name.to_lowercase().contains(&query))
            .map(|(index, _)| index)
            .take(MENU_ROWS)
            .collect();
        self.selected = 0;
    }

    fn handle_key(&mut self, keycode: u8, ch: Option<char>) -> MenuKey {
        match keycode {
            // Escape
            9 => MenuKey::Close,
            // Return
            36 => MenuKey::Run,
            // Backspace
            22 => {
                self.query.pop();
                self.refilter();
                MenuKey::Changed
            }
            // Up
            111 => {
                self.selected = self.selected.saturating_sub(1);
                MenuKey::Changed
            }
            // Down
            116 => {
                if !self.filtered.is_empty() {
                    self.selected = (self.selected + 1).min(self.filtered.len() - 1);
                }
                MenuKey::Changed
            }
            _ => {
                if let Some(ch) = ch
                    && !ch.is_control()
                {
                    self.query.push(ch);
                    self.refilter();
                    return MenuKey::Changed;
                }
                MenuKey::Ignored
            }
        }
    }

    fn selected_command(&self) -> Option<String> {
        let index = *self.filtered.get(self.selected)?;
        self.entries.get(index).map(|entry| entry.exec.clone())
    }

    fn click(&mut self, y: i32) -> Option<String> {
        let row_height = (22.0 * self.scale).round() as i32;
        if y < row_height {
            return None;
        }

        let row = (y / row_height - 1).max(0) as usize;
        if row >= self.filtered.len() {
            return None;
        }

        self.selected = row;
        self.selected_command()
    }

    /// Render the menu into a buffer. The caller uploads it, because the menu
    /// has no connection of its own.
    fn render(&mut self, theme: &mut Theme, text: &TextEngine) -> Raster {
        let (_, _, width, height) = self.geometry;

        let mut canvas = match theme.image("menu", width, height) {
            Some(background) => background,
            None => Raster::new(width, height),
        };

        let row_height = (22.0 * self.scale).round() as i32;
        let padding = (PADDING * self.scale) as i32;
        let px = 10.0 * self.scale as f32;

        let baseline = row_height as f32 / 2.0 + px * 0.36;
        let query = if self.query.is_empty() {
            "Type to search…".to_string()
        } else {
            self.query.clone()
        };

        let colour = if self.query.is_empty() {
            theme.menu_foreground.with_alpha(0x80)
        } else {
            theme.menu_foreground
        };

        text.draw(&mut canvas, &query, padding as f32, baseline, px, colour);

        for (row, index) in self.filtered.iter().enumerate() {
            let Some(entry) = self.entries.get(*index) else {
                continue;
            };

            let y = (row as i32 + 1) * row_height;
            let baseline = y as f32 + row_height as f32 / 2.0 + px * 0.36;

            let colour = if row == self.selected {
                theme.accent
            } else {
                theme.menu_foreground
            };

            text.draw(
                &mut canvas,
                &entry.name,
                padding as f32,
                baseline,
                px,
                colour,
            );
        }

        canvas
    }
}
