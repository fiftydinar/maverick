//! XEmbed system tray manager.
//!
//! Modern applications use StatusNotifierItem; older GTK2 programs and Wine
//! still put a child window into `_NET_SYSTEM_TRAY_S<screen>`. This owns that
//! selection, reparents those clients into the tray strip and lays them out at
//! the tray icon size.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use anyhow::{Context, Result};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux,
    ConnectionExt as _, CreateWindowAux, EventMask, PropMode, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;

#[derive(Clone)]
pub struct XEmbedHost {
    commands: Sender<Geometry>,
    count: Arc<AtomicUsize>,
    generation: Arc<AtomicU64>,
}

#[derive(Clone, Copy, Debug)]
struct Geometry {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
    background: u32,
    vertical: bool,
    bar: Window,
    bar_x: i16,
    bar_y: i16,
}

impl XEmbedHost {
    pub fn start() -> Self {
        let (commands, receiver) = mpsc::channel();
        let count = Arc::new(AtomicUsize::new(0));
        let generation = Arc::new(AtomicU64::new(0));
        let thread_count = Arc::clone(&count);
        let thread_generation = Arc::clone(&generation);
        if let Err(err) = std::thread::Builder::new()
            .name("maverick-xembed".into())
            .spawn(move || {
                if let Err(err) = run(receiver, thread_count, thread_generation) {
                    tracing::debug!(%err, "XEmbed tray unavailable");
                }
            })
        {
            tracing::warn!(%err, "cannot spawn the XEmbed tray thread");
        }
        Self {
            commands,
            count,
            generation,
        }
    }

    pub fn count(&self) -> usize {
        self.count.load(Ordering::Relaxed)
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_geometry(
        &self,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
        background: u32,
        vertical: bool,
        bar: Window,
        bar_x: i16,
        bar_y: i16,
    ) {
        let _ = self.commands.send(Geometry {
            x,
            y,
            width,
            height,
            background,
            vertical,
            bar,
            bar_x,
            bar_y,
        });
    }
}

struct Atoms {
    selection: Atom,
    opcode: Atom,
    xembed: Atom,
    net_wm_icon: Atom,
    net_wm_pid: Atom,
}

struct Tray {
    conn: RustConnection,
    window: Window,
    overlay: Window,
    overlay_gc: x11rb::protocol::xproto::Gcontext,
    atoms: Atoms,
    geometry: Geometry,
    clients: Vec<Embedded>,
    generation: Arc<AtomicU64>,
    count: Arc<AtomicUsize>,
}

struct Embedded {
    window: Window,
    icon: Vec<u32>,
    x: i32,
    y: i32,
    size: u16,
}

fn atom(conn: &RustConnection, name: &str) -> Result<Atom> {
    Ok(conn
        .intern_atom(false, name.as_bytes())?
        .reply()
        .context("cannot intern atom")?
        .atom)
}

fn run(
    receiver: mpsc::Receiver<Geometry>,
    count: Arc<AtomicUsize>,
    generation: Arc<AtomicU64>,
) -> Result<()> {
    let (conn, screen_num) = RustConnection::connect(None).context("cannot open the X display")?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;

    let selection = atom(&conn, &format!("_NET_SYSTEM_TRAY_S{screen_num}"))?;
    let manager = atom(&conn, "MANAGER")?;
    let opcode = atom(&conn, "_NET_SYSTEM_TRAY_OPCODE")?;
    let xembed = atom(&conn, "_XEMBED")?;
    let net_wm_icon = atom(&conn, "_NET_WM_ICON")?;
    let net_wm_pid = atom(&conn, "_NET_WM_PID")?;
    let orientation = atom(&conn, "_NET_SYSTEM_TRAY_ORIENTATION")?;

    if conn.get_selection_owner(selection)?.reply()?.owner != x11rb::NONE {
        tracing::debug!("another XEmbed tray manager is running");
        return Ok(());
    }

    let window = conn.generate_id()?;
    conn.create_window(
        screen.root_depth,
        window,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(0)
            .event_mask(
                EventMask::SUBSTRUCTURE_NOTIFY
                    | EventMask::SUBSTRUCTURE_REDIRECT
                    | EventMask::STRUCTURE_NOTIFY,
            ),
    )?;
    let title = b"maverick xembed tray";
    conn.change_property(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        8,
        title.len() as u32,
        title,
    )?;
    conn.change_property(
        PropMode::REPLACE,
        window,
        orientation,
        AtomEnum::CARDINAL,
        32,
        1,
        &0u32.to_ne_bytes(),
    )?;
    let overlay = conn.generate_id()?;
    conn.create_window(
        screen.root_depth,
        overlay,
        window,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(0),
    )?;
    let overlay_gc = conn.generate_id()?;
    conn.create_gc(
        overlay_gc,
        overlay,
        &x11rb::protocol::xproto::CreateGCAux::new(),
    )?;
    conn.set_selection_owner(window, selection, x11rb::CURRENT_TIME)?;
    if conn.get_selection_owner(selection)?.reply()?.owner != window {
        let _ = conn.destroy_window(window);
        return Ok(());
    }
    conn.send_event(
        false,
        root,
        EventMask::STRUCTURE_NOTIFY,
        ClientMessageEvent::new(
            32,
            root,
            manager,
            [x11rb::CURRENT_TIME, selection, window, 0, 0],
        ),
    )?;
    conn.flush()?;

    let mut tray = Tray {
        conn,
        window,
        overlay,
        overlay_gc,
        atoms: Atoms {
            selection,
            opcode,
            xembed,
            net_wm_icon,
            net_wm_pid,
        },
        geometry: Geometry {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            background: 0,
            vertical: false,
            bar: x11rb::NONE,
            bar_x: 0,
            bar_y: 0,
        },
        clients: Vec::new(),
        generation,
        count,
    };

    tracing::info!("XEmbed tray manager running");
    let mut last_shape = std::time::Instant::now();
    loop {
        while let Ok(geometry) = receiver.try_recv() {
            if let Err(err) = tray.set_geometry(geometry) {
                tracing::debug!(%err, "XEmbed geometry update failed");
            }
        }
        let mut handled = false;
        while let Some(event) = tray.conn.poll_for_event()? {
            handled = true;
            if let Err(err) = tray.handle(event) {
                // A tray client can disappear between the event and the
                // request that reads it. That must not tear down the manager
                // and release the screen selection to another host.
                tracing::debug!(%err, "XEmbed event failed");
            }
        }
        if last_shape.elapsed() >= Duration::from_millis(500) {
            tray.refresh_input_shapes();
            last_shape = std::time::Instant::now();
        }
        if !handled {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Tray {
    fn refresh_input_shapes(&self) {
        for item in &self.clients {
            let input = [x11rb::protocol::xproto::Rectangle {
                x: 0,
                y: 0,
                width: item.size,
                height: item.size,
            }];
            self.shape(SK::INPUT, item.window, &input);
        }
        self.shape(SK::INPUT, self.overlay, &[]);
        let _ = self.conn.flush();
    }

    fn shape(&self, kind: SK, window: Window, rectangles: &[x11rb::protocol::xproto::Rectangle]) {
        if let Err(err) = self.conn.shape_rectangles(
            SO::SET,
            kind,
            x11rb::protocol::xproto::ClipOrdering::UNSORTED,
            window,
            0,
            0,
            rectangles,
        ) {
            tracing::debug!(%err, "XEmbed shape request failed");
        }
    }

    fn set_geometry(&mut self, geometry: Geometry) -> Result<()> {
        let changed = self.geometry.x != geometry.x
            || self.geometry.y != geometry.y
            || self.geometry.width != geometry.width
            || self.geometry.height != geometry.height
            || self.geometry.background != geometry.background
            || self.geometry.vertical != geometry.vertical
            || self.geometry.bar != geometry.bar
            || self.geometry.bar_x != geometry.bar_x
            || self.geometry.bar_y != geometry.bar_y;
        self.geometry = geometry;
        if !changed {
            return Ok(());
        }
        self.conn.configure_window(
            self.window,
            &ConfigureWindowAux::new()
                .x(i32::from(geometry.x))
                .y(i32::from(geometry.y))
                .width(u32::from(geometry.width))
                .height(u32::from(geometry.height)),
        )?;
        self.conn.configure_window(
            self.overlay,
            &ConfigureWindowAux::new()
                .x(0)
                .y(0)
                .width(u32::from(geometry.width))
                .height(u32::from(geometry.height)),
        )?;
        for window in [self.window, self.overlay] {
            self.conn.change_window_attributes(
                window,
                &ChangeWindowAttributesAux::new().background_pixel(geometry.background),
            )?;
        }
        self.layout()?;
        Ok(())
    }

    fn handle(&mut self, event: Event) -> Result<()> {
        match event {
            Event::ClientMessage(event)
                if event.type_ == self.atoms.opcode
                    && event.window == self.window
                    && event.data.as_data32()[1] == 0 =>
            {
                self.embed(event.data.as_data32()[2])?;
            }
            Event::MotionNotify(event)
                if self.clients.iter().any(|item| item.window == event.event) =>
            {
                self.forward_motion(event.root_x, event.root_y, event.time, event.state.into())?;
            }
            Event::LeaveNotify(event)
                if self.clients.iter().any(|item| item.window == event.event) =>
            {
                self.forward_leave(&event)?;
            }
            Event::DestroyNotify(event) => self.remove(event.window)?,
            Event::PropertyNotify(event) if event.atom == self.atoms.net_wm_icon => {
                let icon = self.read_icon(event.window);
                if let Some(item) = self
                    .clients
                    .iter_mut()
                    .find(|item| item.window == event.window)
                {
                    item.icon = icon;
                }
                self.paint()?;
            }
            Event::SelectionClear(event) if event.selection == self.atoms.selection => {
                tracing::warn!("lost the XEmbed tray selection");
            }
            _ => {}
        }
        self.conn.flush()?;
        Ok(())
    }

    fn cardinal(&self, window: Window, property: Atom) -> Option<u32> {
        self.conn
            .get_property(false, window, property, AtomEnum::CARDINAL, 0, 1)
            .ok()?
            .reply()
            .ok()?
            .value32()?
            .next()
    }

    /// Wine hosts every tray icon in `explorer.exe`, and that window carries
    /// Wine's own icon. The real application icon is on a nearby top-level
    /// window; the process id is the only link Wine leaves between them.
    fn nearest_app_icon(&self, client: Window) -> Option<Vec<u32>> {
        let client_pid = self.cardinal(client, self.atoms.net_wm_pid)?;
        let mut best: Option<(u32, Vec<u32>)> = None;
        self.scan_app_icons(
            self.conn.setup().roots[0].root,
            client,
            client_pid,
            0,
            &mut best,
        );
        best.map(|(_, icon)| icon)
    }

    fn scan_app_icons(
        &self,
        parent: Window,
        client: Window,
        client_pid: u32,
        depth: usize,
        best: &mut Option<(u32, Vec<u32>)>,
    ) {
        if depth > 4 {
            return;
        }
        let Ok(cookie) = self.conn.query_tree(parent) else {
            return;
        };
        let Ok(tree) = cookie.reply() else {
            return;
        };

        for window in tree.children {
            if window == client {
                continue;
            }
            if let Some(pid) = self.cardinal(window, self.atoms.net_wm_pid) {
                let distance = client_pid.abs_diff(pid);
                if distance <= 256 {
                    let icon = self.read_icon(window);
                    if !icon.is_empty() && best.as_ref().is_none_or(|(seen, _)| distance < *seen) {
                        *best = Some((distance, icon));
                    }
                }
            }
            self.scan_app_icons(window, client, client_pid, depth + 1, best);
        }
    }

    fn read_icon(&self, client: Window) -> Vec<u32> {
        self.conn
            .get_property(
                false,
                client,
                self.atoms.net_wm_icon,
                AtomEnum::CARDINAL,
                0,
                1 << 20,
            )
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .and_then(|reply| reply.value32().map(|values| values.collect()))
            .unwrap_or_default()
    }

    fn embed(&mut self, client: Window) -> Result<()> {
        if client == x11rb::NONE || self.clients.iter().any(|item| item.window == client) {
            return Ok(());
        }
        let attributes = self.conn.get_window_attributes(client)?.reply()?;
        if attributes.class == WindowClass::INPUT_ONLY {
            return Ok(());
        }
        let icon = self
            .nearest_app_icon(client)
            .filter(|icon| !icon.is_empty())
            .unwrap_or_else(|| self.read_icon(client));
        self.conn
            .change_window_attributes(client, &ChangeWindowAttributesAux::new().border_pixel(0))?;
        self.conn.reparent_window(client, self.window, 0, 0)?;
        self.conn.change_window_attributes(
            client,
            &ChangeWindowAttributesAux::new().event_mask(
                EventMask::STRUCTURE_NOTIFY
                    | EventMask::PROPERTY_CHANGE
                    | EventMask::POINTER_MOTION
                    | EventMask::LEAVE_WINDOW,
            ),
        )?;
        self.conn.map_window(client)?;
        self.conn.send_event(
            false,
            client,
            EventMask::NO_EVENT,
            ClientMessageEvent::new(
                32,
                client,
                self.atoms.xembed,
                [x11rb::CURRENT_TIME, 0, 0, self.window, 0],
            ),
        )?;
        self.clients.push(Embedded {
            window: client,
            icon,
            x: 0,
            y: 0,
            size: 1,
        });
        self.publish_count();
        self.layout()?;
        self.conn.flush()?;
        Ok(())
    }

    fn forward_motion(&self, root_x: i16, root_y: i16, time: u32, state: u16) -> Result<()> {
        if self.geometry.bar == x11rb::NONE {
            return Ok(());
        }
        let forwarded = x11rb::protocol::xproto::MotionNotifyEvent {
            response_type: x11rb::protocol::xproto::MOTION_NOTIFY_EVENT,
            detail: 0.into(),
            sequence: 0,
            time,
            root: self.conn.setup().roots[0].root,
            event: self.geometry.bar,
            child: x11rb::NONE,
            root_x,
            root_y,
            event_x: root_x.saturating_sub(self.geometry.bar_x),
            event_y: root_y.saturating_sub(self.geometry.bar_y),
            state: state.into(),
            same_screen: true,
        };
        self.conn.send_event(
            false,
            self.geometry.bar,
            EventMask::POINTER_MOTION,
            forwarded,
        )?;
        Ok(())
    }

    fn forward_leave(&self, event: &x11rb::protocol::xproto::LeaveNotifyEvent) -> Result<()> {
        if self.geometry.bar == x11rb::NONE {
            return Ok(());
        }
        let forwarded = x11rb::protocol::xproto::LeaveNotifyEvent {
            response_type: x11rb::protocol::xproto::LEAVE_NOTIFY_EVENT,
            detail: event.detail,
            sequence: 0,
            time: event.time,
            root: self.conn.setup().roots[0].root,
            event: self.geometry.bar,
            child: x11rb::NONE,
            root_x: event.root_x,
            root_y: event.root_y,
            event_x: 0,
            event_y: 0,
            state: event.state,
            mode: event.mode,
            same_screen_focus: event.same_screen_focus,
        };
        self.conn
            .send_event(false, self.geometry.bar, EventMask::LEAVE_WINDOW, forwarded)?;
        Ok(())
    }

    fn remove(&mut self, window: Window) -> Result<()> {
        if self.clients.iter().any(|item| item.window == window) {
            self.clients.retain(|item| item.window != window);
            self.publish_count();
            self.layout()?;
        }
        Ok(())
    }

    fn publish_count(&self) {
        self.count.store(self.clients.len(), Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    fn layout(&mut self) -> Result<()> {
        let count = self.clients.len();
        let geometry = self.geometry;
        if count == 0 {
            let _ = self.conn.unmap_window(self.overlay);
            let _ = self.conn.unmap_window(self.window);
            self.conn.flush()?;
            return Ok(());
        }
        let horizontal = !geometry.vertical;
        let (along, thickness) = if horizontal {
            (geometry.width, geometry.height)
        } else {
            (geometry.height, geometry.width)
        };
        let gap = 2u16;
        let available = along.saturating_sub(gap.saturating_mul(count.saturating_sub(1) as u16));
        let icon = thickness.min(available / count as u16).clamp(8, 32);
        let span = count as u32 * u32::from(icon) + count.saturating_sub(1) as u32 * u32::from(gap);
        let start = if horizontal {
            (i32::from(geometry.width) - span as i32) / 2
        } else {
            (i32::from(geometry.height) - span as i32) / 2
        }
        .max(0);

        for (index, item) in self.clients.iter_mut().enumerate() {
            let along = start + index as i32 * (i32::from(icon) + i32::from(gap));
            let (x, y) = if horizontal {
                (along, (i32::from(geometry.height) - i32::from(icon)) / 2)
            } else {
                ((i32::from(geometry.width) - i32::from(icon)) / 2, along)
            };
            let _ = self.conn.configure_window(
                item.window,
                &ConfigureWindowAux::new()
                    .x(x)
                    .y(y)
                    .width(u32::from(icon))
                    .height(u32::from(icon))
                    .border_width(0),
            );
            item.x = x;
            item.y = y;
            item.size = icon;
        }
        self.shape(SK::INPUT, self.overlay, &[]);
        for item in &self.clients {
            let input = [x11rb::protocol::xproto::Rectangle {
                x: 0,
                y: 0,
                width: item.size,
                height: item.size,
            }];
            self.shape(SK::INPUT, item.window, &input);
        }

        let bounds: Vec<x11rb::protocol::xproto::Rectangle> = self
            .clients
            .iter()
            .map(|item| x11rb::protocol::xproto::Rectangle {
                x: item.x as i16,
                y: item.y as i16,
                width: item.size,
                height: item.size,
            })
            .collect();
        for window in [self.window, self.overlay] {
            self.shape(SK::BOUNDING, window, &bounds);
        }
        self.conn.map_window(self.window)?;
        if self.clients.iter().all(|item| !item.icon.is_empty()) {
            self.conn.map_window(self.overlay)?;
            self.conn.configure_window(
                self.overlay,
                &ConfigureWindowAux::new().stack_mode(x11rb::protocol::xproto::StackMode::ABOVE),
            )?;
            self.paint()?;
        } else {
            let _ = self.conn.unmap_window(self.overlay);
        }
        self.conn.flush()?;
        Ok(())
    }

    fn paint(&mut self) -> Result<()> {
        let _ = self.conn.clear_area(false, self.overlay, 0, 0, 0, 0);
        for item in &self.clients {
            let Some(raster) = crate::icons::from_net_wm_icon(&item.icon, item.size) else {
                continue;
            };
            let mut data = Vec::with_capacity(usize::from(item.size) * usize::from(item.size) * 4);
            for pixel in raster.data.chunks_exact(4) {
                data.push(pixel[2]);
                data.push(pixel[1]);
                data.push(pixel[0]);
                data.push(0);
            }
            let _ = self.conn.put_image(
                x11rb::protocol::xproto::ImageFormat::Z_PIXMAP,
                self.overlay,
                self.overlay_gc,
                item.size,
                item.size,
                item.x as i16,
                item.y as i16,
                0,
                self.conn.setup().roots[0].root_depth,
                &data,
            );
        }
        self.conn.flush()?;
        Ok(())
    }
}
