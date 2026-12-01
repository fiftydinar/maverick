//! Everything that touches the X server.
//!
//! `x11rb` is used directly: the WM speaks the protocol itself, with no
//! toolkit, no Xlib and no xcb underneath. What lives here is the connection,
//! the interned atoms, the per-output scale table, the ARGB visual lookup and
//! the keysym/keycode map; the policy is in `wm`.

use std::collections::HashMap;

use anyhow::{Context, Result, anyhow};
use x11rb::connection::Connection;
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    self, AtomEnum, ConnectionExt as _, VisualClass, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// DPI that means "no scaling". Every `DPI` value is read as a multiple of it,
/// so 96 is 1.0, 144 is 1.5 and 192 is 2.0.
pub const BASE_DPI: f64 = 96.0;

pub mod atoms;

pub use atoms::Atoms;

/// One output, with the scale that output asks for. `scale` is 1.0 unless
/// something published a `DPI` property for it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Output {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    /// The RandR `DPI` output property, divided by [`BASE_DPI`].
    pub scale: f64,
    pub primary: bool,
}

impl Output {
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= i32::from(self.x)
            && py >= i32::from(self.y)
            && px < i32::from(self.x) + i32::from(self.width)
            && py < i32::from(self.y) + i32::from(self.height)
    }
}

/// Both directions of the keyboard mapping.
#[derive(Debug, Default)]
pub struct Keymap {
    pub sym_to_code: HashMap<u32, xproto::Keycode>,
    pub code_to_syms: HashMap<xproto::Keycode, (u32, u32)>,
}

pub struct X11 {
    pub conn: RustConnection,
    pub screen_num: usize,
    pub root: Window,
    pub atoms: Atoms,
    /// Depth and visual for windows that need an alpha channel: decorations with
    /// rounded corners and the bar. `None` when the server has no 32-bit
    /// TrueColor visual, in which case those windows are drawn opaque.
    pub argb: Option<(u8, u32)>,
    /// A colormap for the ARGB visual, created at startup.
    ///
    /// X11 requires `CWColormap` when a window's visual differs from its
    /// parent's, and the ARGB visual always differs from the root's. Without
    /// it the server answers `BadMatch` and the window is never created.
    pub argb_colormap: Option<u32>,
    pub width: u16,
    pub height: u16,
}

impl X11 {
    pub fn connect() -> Result<Self> {
        let (conn, screen_num) =
            RustConnection::connect(None).context("cannot open the X display (is DISPLAY set?)")?;

        let screen = &conn.setup().roots[screen_num];
        let root = screen.root;
        let width = screen.width_in_pixels;
        let height = screen.height_in_pixels;

        let atoms = Atoms::intern_all(&conn)?;
        let argb = find_argb_visual(&conn, screen_num);

        // A depth the screen lists is not proof that windows can be created
        // with it. Probe once, and fall back to the root depth with a message
        // rather than failing to start on a server that does not allow it.
        let (argb, argb_colormap) = match argb {
            Some((depth, visual)) => match probe_argb(&conn, root, depth, visual) {
                Ok(colormap) => (Some((depth, visual)), Some(colormap)),
                Err(err) => {
                    tracing::warn!(
                        depth,
                        visual,
                        %err,
                        "no usable 32-bit visual; frames and the bar will be opaque"
                    );
                    (None, None)
                }
            },
            None => {
                tracing::warn!("no 32-bit visual; frames and the bar will be opaque");
                (None, None)
            }
        };

        Ok(Self {
            conn,
            screen_num,
            root,
            atoms,
            argb,
            argb_colormap,
            width,
            height,
        })
    }

    /// Depth to create frame and bar windows with: 32 when an alpha channel
    /// is available, else the root depth.
    pub fn frame_depth(&self) -> u8 {
        match self.argb {
            Some((depth, _)) => depth,
            None => self.conn.setup().roots[self.screen_num].root_depth,
        }
    }

    /// Visual to match [`Self::frame_depth`]. Zero means CopyFromParent.
    pub fn frame_visual(&self) -> u32 {
        self.argb.map_or(0, |(_, visual)| visual)
    }

    pub fn flush(&self) {
        let _ = self.conn.flush();
    }

    /// Take `SUBSTRUCTURE_REDIRECT` on the root. This one call decides whether
    /// we are *the* window manager: it fails with `BadAccess` when another WM
    /// already holds it, which is what stops two WMs fighting over a display.
    pub fn acquire_wm(&self) -> Result<()> {
        use x11rb::protocol::xproto::{ChangeWindowAttributesAux, EventMask};

        let aux = ChangeWindowAttributesAux::new().event_mask(
            EventMask::SUBSTRUCTURE_REDIRECT
                | EventMask::SUBSTRUCTURE_NOTIFY
                | EventMask::PROPERTY_CHANGE
                | EventMask::STRUCTURE_NOTIFY
                | EventMask::FOCUS_CHANGE
                | EventMask::KEY_PRESS
                | EventMask::BUTTON_PRESS
                | EventMask::POINTER_MOTION
                | EventMask::EXPOSURE,
        );

        self.conn
            .change_window_attributes(self.root, &aux)?
            .check()
            .map_err(|err| {
                anyhow!(
                    "cannot become the window manager: {err}. Another window manager is running."
                )
            })
    }

    /// Read every output and the scale it asks for.
    ///
    /// The scale comes from the RandR output property `DPI`, the same property
    /// the patched GTK and Qt builds read, so the bar, the decorations and the
    /// clients agree on what 1x means. Servers that do not publish it (stock
    /// Xorg) yield 1.0 per output and the WM behaves as on a single-scale
    /// display.
    pub fn outputs(&self) -> Vec<Output> {
        let mut outputs = self.outputs_from_monitors().unwrap_or_default();

        if outputs.is_empty() {
            // No RandR 1.5 monitors: one output over the whole root, scaled by
            // whatever the display-wide hint says.
            let scale = self.display_scale().unwrap_or(1.0);
            outputs.push(Output {
                x: 0,
                y: 0,
                width: self.width,
                height: self.height,
                scale,
                primary: true,
            });
        }

        if !outputs.iter().any(|o| o.primary) {
            if let Some(first) = outputs.first_mut() {
                first.primary = true;
            }
        }

        outputs
    }

    fn outputs_from_monitors(&self) -> Option<Vec<Output>> {
        let reply = self
            .conn
            .randr_get_monitors(self.root, true)
            .ok()?
            .reply()
            .ok()?;

        let mut outputs = Vec::with_capacity(reply.monitors.len());
        for monitor in &reply.monitors {
            let scale = monitor
                .outputs
                .iter()
                .find_map(|&output| self.output_scale(output))
                .unwrap_or(1.0);

            outputs.push(Output {
                x: monitor.x,
                y: monitor.y,
                width: monitor.width,
                height: monitor.height,
                scale,
                primary: monitor.primary,
            });
        }

        Some(outputs)
    }

    /// The `DPI` property of one output, as a scale factor.
    fn output_scale(&self, output: randr::Output) -> Option<f64> {
        let reply = self
            .conn
            .randr_get_output_property(
                output,
                self.atoms.dpi,
                AtomEnum::INTEGER,
                0,
                1,
                false,
                false,
            )
            .ok()?
            .reply()
            .ok()?;

        // A property of the wrong type is not a scale, and guessing would be
        // worse than falling back to 1.0.
        if reply.format != 32 || reply.num_items != 1 || reply.type_ != u32::from(AtomEnum::INTEGER)
        {
            return None;
        }

        let dpi = i32::from_le_bytes([reply.data[0], reply.data[1], reply.data[2], reply.data[3]]);
        if dpi <= 0 {
            return None;
        }

        Some(f64::from(dpi) / BASE_DPI)
    }

    /// Display-wide fallback: `Xft.dpi` from the resource database. Only used
    /// when no output publishes `DPI`.
    fn display_scale(&self) -> Option<f64> {
        let res = self
            .conn
            .get_property(
                false,
                self.root,
                AtomEnum::RESOURCE_MANAGER,
                AtomEnum::STRING,
                0,
                8192,
            )
            .ok()?
            .reply()
            .ok()?;

        let text = String::from_utf8_lossy(&res.value);
        for line in text.lines() {
            let Some(rest) = line.trim().strip_prefix("Xft.dpi:") else {
                continue;
            };
            let dpi: f64 = rest.trim().parse().ok()?;
            if dpi > 0.0 {
                return Some(dpi / BASE_DPI);
            }
        }

        None
    }

    /// The scale of the output the point falls on, else of the primary output.
    pub fn scale_at(&self, outputs: &[Output], px: i32, py: i32) -> f64 {
        outputs
            .iter()
            .find(|o| o.contains(px, py))
            .or_else(|| outputs.iter().find(|o| o.primary))
            .or_else(|| outputs.first())
            .map_or(1.0, |o| o.scale)
    }

    #[allow(clippy::too_many_arguments)]
    /// Create a window and **wait for the server to accept it**.
    ///
    /// The `.check()` is not optional: a window that failed to be created is
    /// otherwise invisible to us, and every later request against its id fails
    /// with `BadWindow` far away from the cause. That is exactly what happened
    /// the first time this WM was run against a server, and the Xvfb session
    /// test caught it.
    pub fn create_window(
        &self,
        parent: Window,
        depth: u8,
        visual: u32,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
        aux: &xproto::CreateWindowAux,
    ) -> Result<Window> {
        let id = self.conn.generate_id()?;

        // A window whose visual differs from its parent's must carry a
        // colormap; the ARGB visual always does. Merging it here keeps every
        // caller from having to remember.
        let mut aux = *aux;
        if visual != 0 {
            aux.colormap = self.argb_colormap;
        }

        self.conn
            .create_window(
                depth,
                id,
                parent,
                x,
                y,
                width,
                height,
                0,
                WindowClass::INPUT_OUTPUT,
                visual,
                &aux,
            )
            .context("cannot create a window")?
            .check()
            .with_context(|| {
                format!(
                    "the server refused a {width}x{height} window at depth {depth} with visual {visual}"
                )
            })?;

        Ok(id)
    }

    /// Rasterise an RGBA buffer into a drawable.
    ///
    /// This is the only image path in the WM: SVG is rendered by us into a
    /// premultiplied RGBA buffer at the target scale, and that buffer goes to
    /// the server unchanged. Nothing is ever upscaled by the server.
    pub fn put_rgba(
        &self,
        drawable: u32,
        depth: u8,
        width: u16,
        height: u16,
        pixels: &[u8],
    ) -> Result<()> {
        let gc = self.conn.generate_id()?;
        self.conn
            .create_gc(gc, drawable, &xproto::CreateGCAux::new())?;

        // X wants BGRA byte order on little-endian for a 32-bit visual.
        let mut data = Vec::with_capacity(pixels.len());
        for px in pixels.chunks_exact(4) {
            data.push(px[2]);
            data.push(px[1]);
            data.push(px[0]);
            data.push(px[3]);
        }

        self.conn.put_image(
            xproto::ImageFormat::Z_PIXMAP,
            drawable,
            gc,
            width,
            height,
            0,
            0,
            0,
            depth,
            &data,
        )?;

        self.conn.free_gc(gc)?;
        Ok(())
    }

    pub fn set_atoms(&self, window: Window, property: u32, values: &[u32]) -> Result<()> {
        self.conn.change_property32(
            xproto::PropMode::REPLACE,
            window,
            property,
            AtomEnum::ATOM,
            values,
        )?;
        Ok(())
    }

    /// Set a 32-bit property with an explicit type.
    ///
    /// ICCCM defines `WM_STATE` as a property of type `WM_STATE`, not
    /// `CARDINAL`; a client that reads it by type, and `xprop` itself, see a
    /// property it cannot decode when the type is wrong.
    pub fn set_property32_typed(
        &self,
        window: Window,
        property: u32,
        type_: u32,
        values: &[u32],
    ) -> Result<()> {
        self.conn
            .change_property32(xproto::PropMode::REPLACE, window, property, type_, values)?;
        Ok(())
    }

    pub fn set_cardinals(&self, window: Window, property: u32, values: &[u32]) -> Result<()> {
        self.conn.change_property32(
            xproto::PropMode::REPLACE,
            window,
            property,
            AtomEnum::CARDINAL,
            values,
        )?;
        Ok(())
    }

    pub fn set_string(&self, window: Window, property: u32, value: &str) -> Result<()> {
        self.conn.change_property8(
            xproto::PropMode::REPLACE,
            window,
            property,
            self.atoms.utf8_string,
            value.as_bytes(),
        )?;
        Ok(())
    }

    pub fn get_string(&self, window: Window, property: u32) -> Option<String> {
        let reply = self
            .conn
            .get_property(false, window, property, AtomEnum::ANY, 0, 4096)
            .ok()?
            .reply()
            .ok()?;
        if reply.value.is_empty() {
            return None;
        }
        Some(String::from_utf8_lossy(&reply.value).into_owned())
    }

    pub fn get_cardinals(&self, window: Window, property: u32) -> Option<Vec<u32>> {
        let reply = self
            .conn
            .get_property(false, window, property, AtomEnum::ANY, 0, 1024)
            .ok()?
            .reply()
            .ok()?;
        Some(reply.value32()?.collect())
    }

    /// The keyboard mapping, in both directions.
    ///
    /// Bindings are written as keysyms (`super+Return`) because keycodes differ
    /// between layouts. The reverse map is what turns a key press into the
    /// character the launcher needs to insert.
    pub fn keymap(&self) -> Result<Keymap> {
        let setup = self.conn.setup();
        let min = setup.min_keycode;
        let max = setup.max_keycode;
        let count = max - min + 1;

        let reply = self
            .conn
            .get_keyboard_mapping(min, count)?
            .reply()
            .context("cannot read the keyboard mapping")?;

        let per_code = usize::from(reply.keysyms_per_keycode).max(1);
        let mut sym_to_code = HashMap::new();
        let mut code_to_syms = HashMap::new();

        for (index, chunk) in reply.keysyms.chunks(per_code).enumerate() {
            let keycode = min + index as u8;

            let unshifted = chunk.first().copied().unwrap_or(0);
            let shifted = chunk.get(1).copied().unwrap_or(unshifted);
            code_to_syms.insert(keycode, (unshifted, shifted));

            for &keysym in chunk {
                // First match wins: the lower group is the layout in use.
                sym_to_code.entry(keysym).or_insert(keycode);
            }
        }

        Ok(Keymap {
            sym_to_code,
            code_to_syms,
        })
    }

    /// The character a key produces, if it produces one.
    pub fn char_for(&self, keymap: &Keymap, keycode: u8, shifted: bool) -> Option<char> {
        let (unshifted, shift) = *keymap.code_to_syms.get(&keycode)?;
        let keysym = if shifted { shift } else { unshifted };

        if (0x20..=0x7e).contains(&keysym) {
            return char::from_u32(keysym);
        }
        // Latin-1 keysyms are offset by 0x0100_0000.
        if (0x0100_0000..=0x0100_00ff).contains(&keysym) {
            return char::from_u32(keysym - 0x0100_0000);
        }

        None
    }

    pub fn send_client_message(&self, window: Window, type_: u32, data: [u32; 5]) -> Result<()> {
        use xproto::ClientMessageEvent;

        let event = ClientMessageEvent::new(32, window, type_, data);
        self.conn.send_event(
            false,
            self.root,
            xproto::EventMask::SUBSTRUCTURE_REDIRECT | xproto::EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )?;
        Ok(())
    }

    /// Ask a client to close itself, the polite way, then kill it if the client
    /// does not listen.
    pub fn ask_close(&self, window: Window) -> Result<()> {
        let protocols = self
            .conn
            .get_property(
                false,
                window,
                self.atoms.wm_protocols,
                AtomEnum::ATOM,
                0,
                32,
            )
            .ok()
            .and_then(|c| c.reply().ok());

        let supports_delete = protocols
            .as_ref()
            .and_then(|reply| reply.value32())
            .map(|mut atoms| atoms.any(|atom| atom == self.atoms.wm_delete_window))
            .unwrap_or(false);

        if supports_delete {
            let event = xproto::ClientMessageEvent::new(
                32,
                window,
                self.atoms.wm_protocols,
                [self.atoms.wm_delete_window, x11rb::CURRENT_TIME, 0, 0, 0],
            );
            self.conn
                .send_event(false, window, xproto::EventMask::NO_EVENT, event)?;
        } else {
            if let Ok(cookie) = self.conn.kill_client(window) {
                let _ = cookie.check();
            }
        }

        Ok(())
    }
}

/// Create and destroy a 1x1 ARGB window, returning its colormap on success.
///
/// X11 requires `CWColormap` when a window's visual differs from its parent's,
/// and it also refuses depths the screen root does not offer for windows. Both
/// failures are `BadMatch` and both are silent unless checked, so this asks the
/// server directly instead of assuming.
fn probe_argb(
    conn: &RustConnection,
    root: Window,
    depth: u8,
    visual: u32,
) -> std::result::Result<u32, String> {
    let colormap = conn
        .generate_id()
        .map_err(|err| format!("cannot allocate a colormap id: {err}"))?;

    conn.create_colormap(xproto::ColormapAlloc::NONE, colormap, root, visual)
        .map_err(|err| format!("cannot request a colormap: {err}"))?
        .check()
        .map_err(|err| format!("the server refused a colormap for visual {visual}: {err}"))?;

    let probe = conn
        .generate_id()
        .map_err(|err| format!("cannot allocate a window id: {err}"))?;

    let aux = xproto::CreateWindowAux::new()
        .override_redirect(1)
        .colormap(Some(colormap));

    let created = conn
        .create_window(
            depth,
            probe,
            root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &aux,
        )
        .map_err(|err| format!("cannot request a window: {err}"))?
        .check();

    if let Err(err) = created {
        let _ = conn.free_colormap(colormap);
        return Err(format!(
            "the server refused a window at depth {depth} with visual {visual}: {err}"
        ));
    }

    let _ = conn.destroy_window(probe);
    let _ = conn.flush();

    Ok(colormap)
}

/// Find a 32-bit TrueColor visual, which is what a window with an alpha channel
/// needs.
fn find_argb_visual(conn: &RustConnection, screen_num: usize) -> Option<(u8, u32)> {
    let screen = &conn.setup().roots[screen_num];

    for depth in &screen.allowed_depths {
        if depth.depth != 32 {
            continue;
        }
        for visual in &depth.visuals {
            if visual.class == VisualClass::TRUE_COLOR {
                return Some((depth.depth, visual.visual_id));
            }
        }
    }

    None
}
