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
use std::ffi::CString;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use resvg::tiny_skia;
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
/// `strftime` format used by the clock when the config does not name one.
const DEFAULT_CLOCK_FORMAT: &str = "%a %d %b %H:%M";
/// Duration of the small press pulse shown on bar modules.
const CLICK_FLASH_DURATION: Duration = Duration::from_millis(180);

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
    /// Run a shell command (a status icon that controls hardware).
    Run(String),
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
    /// Margin between the output's top edge and the bar, in device pixels.
    margin_px: u16,
    scale: f64,
    modules: Vec<Box<dyn Module>>,
    /// Width each module got in the last layout, so hit testing and drawing
    /// agree even for content-sized modules. A spacer stores the gap it
    /// absorbed, not the zero it measured.
    widths: Vec<u16>,
    /// Left edge of each module in the last layout. The centre group is not a
    /// sum of the widths before it, so the offsets have to be kept explicitly.
    positions: Vec<i32>,
    /// The `strftime` format the clock is rendered with.
    clock_format: String,
    menu: Option<Menu>,
    /// The focused application's menu bar, and the model behind it.
    appmenu: AppMenuState,
    /// The open cascade for one of that menu bar's entries.
    popup: Option<crate::popup::Popup>,
    /// What opened the cascade, so a second click on the same app-menu button
    /// closes it, and a launcher context click knows which desktop entry it is
    /// acting on.
    popup_source: Option<PopupSource>,
    last_paint: Option<SystemTime>,
    click_flash: Option<ClickFlash>,
    geometry: (i16, i16, u16, u16),
}

/// What an open popup belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PopupSource {
    /// A top-level entry of the focused application's menu bar.
    AppMenu(usize),
    /// A launcher row's context menu, holding an index into `Menu::entries`.
    Launcher(usize),
}

/// A short pulse at the last activated position in the bar.
struct ClickFlash {
    point: (i32, i32),
    started: Instant,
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
        let bar_clock_format = clock_format(wm.config.bar.module_options.get("clock"));

        let mut bar = Self {
            window,
            output_index,
            height_px,
            margin_px: 0,
            scale,
            modules,
            widths: vec![0; count],
            positions: vec![0; count],
            clock_format: bar_clock_format,
            menu: None,
            appmenu: AppMenuState::new(),
            popup: None,
            popup_source: None,
            last_paint: None,
            click_flash: None,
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

        self.margin_px = margin.max(0) as u16;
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

    /// Height the bar reserves from its output's top edge, in device pixels.
    /// This is relative to the output, not a root coordinate: adding the
    /// output's own y again would push windows far down on a second monitor.
    pub fn reserved_top(&self) -> u16 {
        self.height_px.saturating_add(self.margin_px)
    }

    pub fn launcher_open(&self) -> bool {
        self.menu.is_some()
    }

    /// The WM uses a short poll interval while this pulse is animating.
    pub fn animation_active(&self) -> bool {
        self.click_flash
            .as_ref()
            .is_some_and(|flash| flash.started.elapsed() < CLICK_FLASH_DURATION)
    }

    /// The launcher window, when it is open.
    pub fn menu_window(&self) -> Option<Window> {
        self.menu.as_ref().map(|menu| menu.window)
    }

    /// Follow the pointer over the launcher. Returns true when it repainted.
    pub fn menu_hover(&mut self, wm: &mut Wm, window: Window, y: i32) -> Result<bool> {
        let Some(menu) = self.menu.as_mut() else {
            return Ok(false);
        };

        if menu.window != window || !menu.hover(y) {
            return Ok(false);
        }

        self.paint(wm)?;
        Ok(true)
    }

    /// Scroll the launcher result list by wheel clicks.
    pub fn scroll(&mut self, wm: &mut Wm, delta: isize) -> Result<bool> {
        let Some(menu) = self.menu.as_mut() else {
            return Ok(false);
        };

        if !menu.scroll_by(delta) {
            return Ok(false);
        }

        self.paint(wm)?;
        Ok(true)
    }

    /// The pointer left the launcher: clear the highlight.
    pub fn menu_leave(&mut self, wm: &mut Wm, window: Window) -> Result<bool> {
        let Some(menu) = self.menu.as_mut() else {
            return Ok(false);
        };

        if menu.window != window || !menu.leave() {
            return Ok(false);
        }

        self.paint(wm)?;
        Ok(true)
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
        self.popup_source = None;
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
                if let Some(target) = &target {
                    tracing::debug!(
                        window = ?focused,
                        bus = %target.bus_name,
                        path = %target.menubar_path,
                        "focused application publishes a global GTK menu"
                    );
                } else if let Some(window) = focused {
                    tracing::debug!(
                        window,
                        "focused application has no org.gtk.Menus menu properties"
                    );
                }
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

    /// GTK may set its menu properties after the window has already gained
    /// focus. Force a fresh read when one of those properties changes.
    pub fn appmenu_properties_changed(&mut self, wm: &Wm, window: Window) -> bool {
        if self.appmenu.window != Some(window) {
            return false;
        }

        self.appmenu.window = None;
        self.appmenu.target = None;
        self.appmenu.host.set_target(None);
        self.appmenu.entries.clear();
        self.appmenu.generation = self.appmenu.host.generation();
        let _ = self.refresh_appmenu(wm);
        true
    }

    /// Open the popup for one top-level entry of the application's menu bar,
    /// hung under the button that was clicked.
    fn open_appmenu(&mut self, wm: &mut Wm, entry: usize, anchor: (i16, i16)) -> Result<()> {
        // Only one popup may hang off the bar at a time.
        self.close_launcher(&wm.x11);

        // Clicking the same button again closes the menu, which is what every
        // menu bar does.
        if self.popup.is_some() && self.popup_source == Some(PopupSource::AppMenu(entry)) {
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
                self.popup_source = Some(PopupSource::AppMenu(entry));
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

    /// Open the context menu for one launcher row: open it, run one of its
    /// desktop actions, or pin it to the dock.
    fn open_launcher_context(&mut self, wm: &mut Wm, y: i32, anchor: (i16, i16)) -> Result<()> {
        let Some((index, entry, pinned)) = self.menu.as_ref().and_then(|menu| {
            let index = menu.entry_index_at(y)?;
            let entry = menu.entries.get(index)?.clone();
            let pinned = wm.is_pinned(&entry.id);
            Some((index, entry, pinned))
        }) else {
            return Ok(());
        };

        let mut entries = vec![popup_item("Open", "launcher.open")];
        for action in &entry.actions {
            entries.push(popup_item(
                action.name.clone(),
                format!("launcher.action.{}", action.id),
            ));
        }
        entries.push(crate::appmenu::MenuEntry::Separator);
        entries.push(if pinned {
            popup_item("Remove from Dock", "launcher.unpin")
        } else {
            popup_item("Add to Dock", "launcher.pin")
        });

        self.close_appmenu(&wm.x11);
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
                self.popup_source = Some(PopupSource::Launcher(index));
            }
            Err(err) => tracing::warn!(%err, "cannot open the launcher context menu"),
        }

        Ok(())
    }

    fn activate_launcher_context(&mut self, wm: &mut Wm, index: usize, action: &str) {
        let Some(entry) = self
            .menu
            .as_ref()
            .and_then(|menu| menu.entries.get(index))
            .cloned()
        else {
            return;
        };

        if action == "launcher.open" {
            crate::spawn::command(&entry.exec);
        } else if action == "launcher.pin" {
            if let Err(err) = wm.set_pinned(&entry.id, true) {
                tracing::warn!(%err, id = %entry.id, "cannot pin the application");
            }
        } else if action == "launcher.unpin" {
            if let Err(err) = wm.set_pinned(&entry.id, false) {
                tracing::warn!(%err, id = %entry.id, "cannot unpin the application");
            }
        } else if let Some(id) = action.strip_prefix("launcher.action.")
            && let Some(action) = entry.actions.iter().find(|action| action.id == id)
        {
            crate::spawn::command(&action.exec);
        }
    }

    /// A click inside the cascade.
    fn click_popup(
        &mut self,
        wm: &mut Wm,
        window: Window,
        y: i32,
        _button: crate::tray::TrayClick,
    ) -> Result<()> {
        let Some(mut popup) = self.popup.take() else {
            return Ok(());
        };

        let outcome = popup.click(&wm.x11, &mut wm.theme, &wm.text, window, y);

        match outcome {
            Ok(crate::popup::Outcome::Activate { action, target }) => {
                match self.popup_source {
                    Some(PopupSource::Launcher(index)) => {
                        self.activate_launcher_context(wm, index, &action);
                    }
                    Some(PopupSource::AppMenu(_)) => {
                        // The application runs its own action. Nothing here
                        // knows what "New Window" means, which is the point of
                        // the protocol.
                        tracing::debug!(action, "menu action");
                        self.appmenu.host.activate(&action, target);
                    }
                    None => {}
                }
                self.popup_source = None;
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
                self.popup_source = None;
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
                    crate::spawn::command(&command);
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

        if self.animation_active() {
            dirty = true;
        } else if self.click_flash.is_some() {
            self.click_flash = None;
            dirty = true;
        }

        let stale = self
            .last_paint
            .map(|last| now.duration_since(last).unwrap_or_default() > Duration::from_secs(30))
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
            return self.click_popup(wm, window, y, button);
        }

        if let Some(anchor) = self
            .menu
            .as_ref()
            .filter(|menu| menu.window == window)
            .map(|menu| (menu.geometry.0 + x as i16, menu.geometry.1 + y as i16))
        {
            if button != crate::tray::TrayClick::Activate {
                self.open_launcher_context(wm, y, anchor)?;
                return Ok(());
            }

            self.close_appmenu(&wm.x11);
            let command = self.menu.as_mut().and_then(|menu| menu.click(y));
            if let Some(command) = command {
                self.close_launcher(&wm.x11);
                crate::spawn::command(&command);
            }
            return Ok(());
        }

        let Some((index, offset, width)) = self.hit_test(x) else {
            // A click on the bar but outside every module: dismiss the menu,
            // the same as a click anywhere else on the desktop.
            self.close_appmenu(&wm.x11);
            return Ok(());
        };

        // The tray owns left/middle/right (activate, secondary, context menu).
        // Every other module treats only the primary button as a click; right
        // click is reserved for a real context menu later.
        if button != crate::tray::TrayClick::Activate && self.modules[index].name() != "tray" {
            self.close_appmenu(&wm.x11);
            return Ok(());
        }

        let context = wm.bar_context();
        let glyphs = self.rasterise_glyphs(&mut wm.theme);
        let clock = current_clock(&self.clock_format);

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
        let should_flash = action.is_some() || self.modules[index].name() == "tray";
        if should_flash {
            self.click_flash = Some(ClickFlash {
                point: (x, y),
                started: Instant::now(),
            });
        }

        match action {
            Some(ClickAction::ToggleLauncher) => {
                self.toggle_launcher(&wm.x11);
            }
            Some(ClickAction::FocusWorkspace(index)) => {
                wm.focus_workspace(index);
            }
            Some(ClickAction::Run(command)) => {
                crate::spawn::command(&command);
            }
            Some(ClickAction::OpenAppMenu { entry, offset }) => {
                // The button's left edge on the screen: the module's offset in
                // the bar, plus its offset inside the module.
                let left = self.positions.get(index).copied().unwrap_or(0);

                let anchor = (
                    i32::from(self.geometry.0) + left + offset,
                    i32::from(self.geometry.1) + i32::from(self.height_px),
                );

                self.open_appmenu(wm, entry, (anchor.0 as i16, anchor.1 as i16))?;
            }
            None => {
                // Any other click on the bar dismisses an open menu.
                self.close_appmenu(&wm.x11);
            }
        }

        if should_flash {
            self.paint(wm)?;
        }

        Ok(())
    }

    fn hit_test(&self, x: i32) -> Option<(usize, i32, u16)> {
        for (index, width) in self.widths.iter().enumerate() {
            let left = self.positions.get(index).copied().unwrap_or(0);
            let width_i32 = i32::from(*width);
            if x >= left && x < left + width_i32 {
                return Some((index, x - left, *width));
            }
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

        // Only the status glyphs render at the plain glyph size. The start
        // logo has its own, larger box above; overwriting it here made it draw
        // off-centre inside that box.
        for name in ["status-wifi", "status-bluetooth"] {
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

        let mut canvas = Raster::new(width, height);
        if let Some(background) = wm.theme.image("bar", width, height) {
            blit(&mut canvas, &background, 0, 0, wm.theme.background_opacity);
        }

        let context = wm.bar_context();
        let glyphs = self.rasterise_glyphs(&mut wm.theme);
        let clock = current_clock(&self.clock_format);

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

        self.widths.resize(self.modules.len(), 0);

        for (index, module) in self.modules.iter().enumerate() {
            self.widths[index] = module.measure(&ctx);
        }

        let spacers: Vec<bool> = self
            .modules
            .iter()
            .map(|module| module.name() == "spacer")
            .collect();

        self.positions = layout_modules(&mut self.widths, &spacers, i32::from(width));

        for (index, module) in self.modules.iter().enumerate() {
            let x = self.positions[index];
            module.draw(&ctx, &mut canvas, x, self.widths[index]);
        }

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

/// A brief expanding accent pulse at a bar click location.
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

/// Scale of one output, or of the desktop when the table is empty.
fn output_scale(wm: &Wm, output_index: usize) -> f64 {
    wm.outputs
        .get(output_index)
        .map_or(1.0, |output| output.scale)
}

fn scaled_height(logical: u16, scale: f64) -> u16 {
    ((f64::from(logical) * scale).round() as u16).max(8)
}

/// Place the modules along the bar.
///
/// A spacer is a flexible gap, not a zero-width module. One spacer pushes
/// everything after it to the right edge. Two or more spacers put the group
/// between the first and the last one at the exact centre of the bar, and the
/// group after the last one at the right edge. That is enough to describe the
/// usual left / centre / right layout without a second config key.
///
/// The widths of the spacer modules are rewritten to the gaps they absorbed,
/// so hit testing uses the same geometry as drawing.
fn layout_modules(widths: &mut [u16], spacers: &[bool], bar_width: i32) -> Vec<i32> {
    let count = widths.len();
    let mut positions = vec![0i32; count];
    if count == 0 {
        return positions;
    }

    let spacer_indices: Vec<usize> = (0..count)
        .filter(|&index| spacers.get(index).copied().unwrap_or(false))
        .collect();

    let sum = |start: usize, end: usize, widths: &[u16]| -> i32 {
        (start..end).map(|index| i32::from(widths[index])).sum()
    };

    match spacer_indices.as_slice() {
        [] => {
            let mut x = 0;
            for index in 0..count {
                positions[index] = x;
                x += i32::from(widths[index]);
            }
        }
        [spacer] => {
            let mut x = 0;
            for index in 0..*spacer {
                positions[index] = x;
                x += i32::from(widths[index]);
            }
            let left_end = x;

            let right_width = sum(spacer + 1, count, widths);
            let right_start = (bar_width - right_width).max(left_end);

            positions[*spacer] = left_end;
            widths[*spacer] = (right_start - left_end).max(0) as u16;

            let mut x = right_start;
            for index in spacer + 1..count {
                positions[index] = x;
                x += i32::from(widths[index]);
            }
        }
        _ => {
            let first = spacer_indices[0];
            let last = *spacer_indices.last().unwrap();

            let mut x = 0;
            for index in 0..first {
                positions[index] = x;
                x += i32::from(widths[index]);
            }
            let left_end = x;

            let centre_width = sum(first + 1, last, widths);
            let right_width = sum(last + 1, count, widths);
            let centre_start = ((bar_width - centre_width) / 2).max(left_end);
            let right_start = (bar_width - right_width).max(centre_start + centre_width);

            positions[first] = left_end;
            widths[first] = (centre_start - left_end).max(0) as u16;

            let mut x = centre_start;
            for index in first + 1..last {
                positions[index] = x;
                x += i32::from(widths[index]);
            }

            positions[last] = x;
            widths[last] = (right_start - x).max(0) as u16;

            let mut x = right_start;
            for index in last + 1..count {
                positions[index] = x;
                x += i32::from(widths[index]);
            }
        }
    }

    positions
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
    bluetooth_on: bool,
}

impl StatusModule {
    fn new() -> Self {
        Self {
            wifi: detect_wifi(),
            bluetooth: detect_bluetooth(),
            bluetooth_on: bluetooth_enabled(),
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

/// Whether the Bluetooth radio is unblocked, from the rfkill switches.
fn bluetooth_enabled() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/rfkill") else {
        return true;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let kind = std::fs::read_to_string(path.join("type")).unwrap_or_default();
        if kind.trim() != "bluetooth" {
            continue;
        }

        let blocked = |name: &str| {
            std::fs::read_to_string(path.join(name))
                .map(|value| value.trim() != "0")
                .unwrap_or(false)
        };
        if blocked("soft") || blocked("hard") {
            return false;
        }
    }

    // No rfkill node: trust the adapter's existence.
    true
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
                let opacity = if name == "status-bluetooth" && !self.bluetooth_on {
                    0.4
                } else {
                    1.0
                };
                blit(canvas, image, cursor, y, opacity);
            }
            cursor += i32::from(size);
        }
    }

    fn update(&mut self, _now: SystemTime) -> bool {
        let wifi = detect_wifi();
        let bluetooth = detect_bluetooth();
        let bluetooth_on = bluetooth_enabled();

        if wifi != self.wifi || bluetooth != self.bluetooth || bluetooth_on != self.bluetooth_on {
            self.wifi = wifi;
            self.bluetooth = bluetooth;
            self.bluetooth_on = bluetooth_on;
            return true;
        }
        false
    }

    fn click(&mut self, offset: i32, _width: u16, ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        let cell = (GLYPH * ctx.scale).round().max(1.0) as i32;
        let index = (offset / cell).max(0) as usize;

        let mut present = Vec::new();
        if self.wifi {
            present.push("wifi");
        }
        if self.bluetooth {
            present.push("bluetooth");
        }

        match present.get(index) {
            Some(&"bluetooth") => Some(ClickAction::Run("rfkill toggle bluetooth".to_string())),
            _ => None,
        }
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
    format: String,
}

impl ClockModule {
    fn new(options: Option<&toml::Value>) -> Self {
        Self {
            last: String::new(),
            format: clock_format(options),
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
        let now = current_clock(&self.format);
        if now != self.last {
            self.last = now;
            return true;
        }
        false
    }
}

/// The `strftime` format the clock uses, from `[bar.module_options.clock]`.
fn clock_format(options: Option<&toml::Value>) -> String {
    options
        .and_then(|value| value.get("format"))
        .and_then(|value| value.as_str())
        .filter(|format| !format.is_empty())
        .unwrap_or(DEFAULT_CLOCK_FORMAT)
        .to_string()
}

/// Local time, formatted with `strftime` so the date and the time share one
/// config key. `localtime_r` rather than a timezone crate: one libc call is
/// cheaper than a dependency and honours the user's locale.
fn current_clock(format: &str) -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as libc::time_t)
        .unwrap_or(0);

    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::localtime_r(&seconds, &mut tm) };
    if result.is_null() {
        return String::new();
    }

    let Ok(format) = CString::new(format) else {
        return String::new();
    };

    let mut buffer = [0u8; 128];
    let len = unsafe {
        libc::strftime(
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            format.as_ptr(),
            &tm,
        )
    };

    if len == 0 {
        return String::new();
    }

    String::from_utf8_lossy(&buffer[..len]).into_owned()
}

// ------------------------------------------------------------------ launcher

/// One leaf of a popup built by the bar rather than by the application.
fn popup_item(label: impl Into<String>, action: impl Into<String>) -> crate::appmenu::MenuEntry {
    crate::appmenu::MenuEntry::Item {
        label: label.into(),
        action: Some(action.into()),
        target: None,
        submenu: Vec::new(),
    }
}

struct Menu {
    window: Window,
    entries: Vec<crate::desktop::DesktopEntry>,
    /// Every entry matching the query, not just the visible page.
    filtered: Vec<usize>,
    /// First visible result, in `filtered` indices.
    scroll: usize,
    /// The highlighted result, in `filtered` indices. `None` means nothing is
    /// highlighted, which is what the menu shows until the pointer is over a
    /// row or the keyboard moves.
    selected: Option<usize>,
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
                .event_mask(
                    EventMask::EXPOSURE
                        | EventMask::BUTTON_PRESS
                        | EventMask::POINTER_MOTION
                        | EventMask::LEAVE_WINDOW,
                ),
        )?;

        x11.set_cardinals(window, x11.atoms.maverick_launcher, &[1])?;
        x11.conn.map_window(window)?;
        x11.flush();

        // Built here: opening the menu is the request for this index.
        let entries = crate::desktop::all();
        let filtered = (0..entries.len()).collect();

        Ok(Self {
            window,
            entries,
            filtered,
            scroll: 0,
            selected: None,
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
            .filter(|(_, entry)| {
                query.is_empty()
                    || entry.name.to_lowercase().contains(&query)
                    || entry.id.to_lowercase().contains(&query)
            })
            .map(|(index, _)| index)
            .collect();
        self.scroll = 0;
        self.selected = None;
    }

    /// Keep the selected result inside the visible window.
    fn ensure_visible(&mut self) {
        let Some(selected) = self.selected else {
            return;
        };

        if selected < self.scroll {
            self.scroll = selected;
        } else if selected >= self.scroll + MENU_ROWS {
            self.scroll = selected + 1 - MENU_ROWS;
        }

        let max_scroll = self.filtered.len().saturating_sub(MENU_ROWS);
        self.scroll = self.scroll.min(max_scroll);
    }

    /// Scroll the result list by `delta` rows. Returns true when it moved.
    fn scroll_by(&mut self, delta: isize) -> bool {
        let max_scroll = self.filtered.len().saturating_sub(MENU_ROWS);
        if max_scroll == 0 {
            return false;
        }

        let next = if delta < 0 {
            self.scroll.saturating_sub(delta.unsigned_abs())
        } else {
            self.scroll.saturating_add(delta as usize)
        }
        .min(max_scroll);

        let changed = next != self.scroll;
        self.scroll = next;
        changed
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
                if !self.filtered.is_empty() {
                    let current = self.selected.unwrap_or(self.scroll);
                    self.selected = Some(current.saturating_sub(1));
                    self.ensure_visible();
                }
                MenuKey::Changed
            }
            // Down
            116 => {
                if !self.filtered.is_empty() {
                    let current = self.selected.unwrap_or(self.scroll);
                    let next = (current + 1).min(self.filtered.len() - 1);
                    self.selected = Some(next);
                    self.ensure_visible();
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
        let index = *self.filtered.get(self.selected.unwrap_or(self.scroll))?;
        self.entries.get(index).map(|entry| entry.exec.clone())
    }

    /// Row under a y coordinate inside the menu, excluding the search field.
    fn row_at(&self, y: i32) -> Option<usize> {
        let row_height = (22.0 * self.scale).round() as i32;
        if y < row_height {
            return None;
        }

        let row = (y / row_height - 1).max(0) as usize;
        let index = self.scroll + row;
        (index < self.filtered.len()).then_some(index)
    }

    /// Follow the pointer. Returns true when the highlight moved.
    fn hover(&mut self, y: i32) -> bool {
        let row = self.row_at(y);
        let changed = row != self.selected;
        self.selected = row;
        changed
    }

    /// The pointer left the menu: nothing is highlighted until it comes back.
    fn leave(&mut self) -> bool {
        let changed = self.selected.is_some();
        self.selected = None;
        changed
    }

    fn click(&mut self, y: i32) -> Option<String> {
        let row = self.row_at(y)?;
        self.selected = Some(row);
        self.selected_command()
    }

    /// Index into `entries` of the row under `y`, for opening its context menu.
    fn entry_index_at(&self, y: i32) -> Option<usize> {
        let row = self.row_at(y)?;
        self.filtered.get(row).copied()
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

        // The search field is always taking keys while the launcher is open;
        // show a caret so that is visible even before the first character.
        let (query_width, _) = text.measure(&query, px);
        let caret_x = if self.query.is_empty() {
            padding
        } else {
            padding + query_width.round() as i32 + 2
        };
        let caret_height = (px * 1.1).round().max(2.0) as i32;
        let caret_width = (2.0 * self.scale).round().max(1.0) as i32;
        fill_rect(
            &mut canvas,
            caret_x,
            (row_height - caret_height) / 2,
            caret_width,
            caret_height,
            theme.accent,
        );

        if !self.query.is_empty() {
            let count = format!("{}", self.filtered.len());
            let small = px * 0.85;
            let (count_width, _) = text.measure(&count, small);
            let right = width as i32 - padding - (10.0 * self.scale) as i32;
            text.draw(
                &mut canvas,
                &count,
                (right - count_width.round() as i32) as f32,
                baseline,
                small,
                theme.menu_foreground.with_alpha(0x90),
            );
        }

        for (offset, index) in self
            .filtered
            .iter()
            .enumerate()
            .skip(self.scroll)
            .take(MENU_ROWS)
        {
            let Some(entry) = self.entries.get(*index) else {
                continue;
            };

            let row = offset.saturating_sub(self.scroll);
            let y = (row as i32 + 1) * row_height;
            let baseline = y as f32 + row_height as f32 / 2.0 + px * 0.36;

            let colour = if self.selected == Some(*index) {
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

        if self.filtered.len() > MENU_ROWS {
            let margin = (6.0 * self.scale).round().max(3.0) as i32;
            let track_width = (4.0 * self.scale).round().max(2.0) as i32;
            let track_x = width as i32 - margin - track_width;
            let track_y = row_height + (4.0 * self.scale) as i32;
            let track_height = height as i32 - track_y - (4.0 * self.scale) as i32;
            let thumb_height = ((MENU_ROWS as f32 / self.filtered.len() as f32)
                * track_height as f32)
                .max(16.0 * self.scale as f32) as i32;
            let max_scroll = self.filtered.len() - MENU_ROWS;
            let thumb_y = track_y
                + ((track_height - thumb_height) as f32 * self.scroll as f32 / max_scroll as f32)
                    as i32;

            fill_rect(
                &mut canvas,
                track_x,
                track_y,
                track_width,
                track_height,
                theme.bar_foreground.with_alpha(0x28),
            );
            fill_rect(
                &mut canvas,
                track_x,
                thumb_y,
                track_width,
                thumb_height,
                theme.accent.with_alpha(0xb0),
            );
        }

        canvas
    }
}

/// Fill an axis-aligned rectangle in a canvas.
fn fill_rect(
    canvas: &mut Raster,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    colour: crate::theme::Rgba,
) {
    if width <= 0 || height <= 0 {
        return;
    }

    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let Some(rect) = tiny_skia::Rect::from_xywh(x as f32, y as f32, width as f32, height as f32)
    else {
        return;
    };

    let mut paint = tiny_skia::Paint::default();
    paint.set_color(tiny_skia::Color::from_rgba8(
        colour.r, colour.g, colour.b, colour.a,
    ));
    paint.anti_alias = true;
    pixmap.fill_rect(rect, &paint, tiny_skia::Transform::identity(), None);
}

#[cfg(test)]
mod tests {
    use super::layout_modules;

    #[test]
    fn two_spacers_centre_the_middle_group() {
        let mut widths = vec![50, 0, 40, 0, 20];
        let spacers = [false, true, false, true, false];

        let positions = layout_modules(&mut widths, &spacers, 200);

        assert_eq!(positions, vec![0, 50, 80, 120, 180]);
        assert_eq!(widths, vec![50, 30, 40, 60, 20]);
    }

    #[test]
    fn one_spacer_pushes_the_right_group_to_the_edge() {
        let mut widths = vec![50, 0, 20];
        let spacers = [false, true, false];

        let positions = layout_modules(&mut widths, &spacers, 200);

        assert_eq!(positions, vec![0, 50, 180]);
        assert_eq!(widths, vec![50, 130, 20]);
    }

    #[test]
    fn no_spacer_is_sequential() {
        let mut widths = vec![50, 40];
        let spacers = [false, false];

        let positions = layout_modules(&mut widths, &spacers, 200);

        assert_eq!(positions, vec![0, 50]);
        assert_eq!(widths, vec![50, 40]);
    }
}
