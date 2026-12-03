//! Minimal graphical greeter for greetd.
//!
//! greetd owns PAM, the session and the X server lifetime. This process only
//! draws the login UI, talks the length-prefixed JSON protocol and asks greetd
//! to start the selected session.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use anyhow::{Context, Result};
use maverick_ui::text::TextEngine;
use maverick_ui::theme::{Raster, Rgba, Theme, ThemeConfig};
use maverick_ui::wallpaper::{Wallpaper, WallpaperRenderer, WallpaperTarget};
use serde::{Deserialize, Serialize};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    ConnectionExt as _, CreateWindowAux, EventMask, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;

const DEFAULT_SESSION: &str = "maverick";

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request {
    CreateSession { username: String },
    PostAuthMessageResponse { response: Option<String> },
    StartSession { cmd: Vec<String>, env: Vec<String> },
    CancelSession,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Response {
    Success,
    Error {
        error_type: ErrorType,
        description: String,
    },
    AuthMessage {
        auth_message_type: AuthMessageType,
        auth_message: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ErrorType {
    Error,
    AuthError,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum AuthMessageType {
    Visible,
    Secret,
    Info,
    Error,
    #[serde(other)]
    Other,
}

struct Greetd {
    stream: UnixStream,
}

impl Greetd {
    fn connect() -> Result<Self> {
        let path = std::env::var("GREETD_SOCK").context("GREETD_SOCK is not set")?;
        let stream = UnixStream::connect(path).context("cannot connect to greetd")?;
        Ok(Self { stream })
    }

    fn request(&mut self, request: &Request) -> Result<Response> {
        let body = serde_json::to_vec(request)?;
        let length = u32::try_from(body.len()).context("greetd message too large")?;
        self.stream.write_all(&length.to_ne_bytes())?;
        self.stream.write_all(&body)?;
        self.stream.flush()?;

        let mut length = [0u8; 4];
        self.stream.read_exact(&mut length)?;
        let length = u32::from_ne_bytes(length) as usize;
        let mut body = vec![0u8; length];
        self.stream.read_exact(&mut body)?;
        serde_json::from_slice(&body).context("cannot decode greetd response")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Username,
    Password,
}

struct Login {
    username: String,
    password: String,
    field: Field,
    message: String,
    session: String,
    greetd: Option<Greetd>,
}

impl Login {
    fn new() -> Self {
        Self {
            username: String::new(),
            password: String::new(),
            field: Field::Username,
            message: String::new(),
            session: session_command(),
            greetd: None,
        }
    }

    fn enter(&mut self) {
        match self.field {
            Field::Username => self.create_session(),
            Field::Password => self.answer_auth(),
        }
    }

    fn create_session(&mut self) {
        if self.username.is_empty() {
            self.message = "Enter a username".into();
            return;
        }
        let mut greetd = match Greetd::connect() {
            Ok(greetd) => greetd,
            Err(err) => {
                self.message = format!("{err:#}");
                return;
            }
        };
        let request = Request::CreateSession {
            username: self.username.clone(),
        };
        match greetd.request(&request) {
            Ok(response) => {
                self.greetd = Some(greetd);
                self.handle_response(response);
            }
            Err(err) => self.message = format!("{err:#}"),
        }
    }

    fn answer_auth(&mut self) {
        let Some(greetd) = self.greetd.as_mut() else {
            self.message = "No authentication session".into();
            return;
        };
        let request = Request::PostAuthMessageResponse {
            response: Some(self.password.clone()),
        };
        match greetd.request(&request) {
            Ok(response) => {
                self.password.clear();
                self.handle_response(response);
            }
            Err(err) => self.message = format!("{err:#}"),
        }
    }

    fn handle_response(&mut self, response: Response) {
        match response {
            Response::Success => self.start_session(),
            Response::Error {
                error_type,
                description,
            } => {
                if matches!(error_type, ErrorType::AuthError) {
                    self.password.clear();
                }
                self.message = description;
                self.field = Field::Password;
            }
            Response::AuthMessage {
                auth_message_type,
                auth_message,
            } => {
                self.message = auth_message;
                self.field = Field::Password;
                if matches!(
                    auth_message_type,
                    AuthMessageType::Secret | AuthMessageType::Visible
                ) {
                    self.password.clear();
                }
            }
        }
    }

    fn cancel(&mut self) {
        if let Some(greetd) = self.greetd.as_mut() {
            let _ = greetd.request(&Request::CancelSession);
        }
        self.greetd = None;
    }

    fn start_session(&mut self) {
        let Some(mut greetd) = self.greetd.take() else {
            self.message = "No greetd session".into();
            return;
        };
        let request = Request::StartSession {
            cmd: vec![self.session.clone()],
            env: vec![
                "XDG_SESSION_TYPE=x11".into(),
                "XDG_SESSION_DESKTOP=maverick".into(),
                "DESKTOP_SESSION=maverick".into(),
                "XDG_CURRENT_DESKTOP=Maverick".into(),
            ],
        };
        match greetd.request(&request) {
            Ok(Response::Success) => std::process::exit(0),
            Ok(Response::Error { description, .. }) => self.message = description,
            Ok(_) => self.message = "Unexpected greetd response".into(),
            Err(err) => self.message = format!("{err:#}"),
        }
    }
}

fn session_command() -> String {
    let path = "/usr/share/xsessions/maverick.desktop";
    let Ok(text) = fs::read_to_string(path) else {
        return DEFAULT_SESSION.into();
    };
    text.lines()
        .find_map(|line| line.strip_prefix("Exec="))
        .map(str::trim)
        .filter(|exec| !exec.is_empty())
        .unwrap_or(DEFAULT_SESSION)
        .to_string()
}

struct App {
    width: u16,
    height: u16,
    scale: f64,
    theme: Theme,
    text: TextEngine,
    wallpaper: Wallpaper,
    background: WallpaperRenderer,
    login: Login,
}

impl App {
    fn new(width: u16, height: u16, scale: f64) -> Result<Self> {
        let theme = Theme::load(&ThemeConfig::default(), (9.0 * scale).round() as u16, false)?;
        let text = TextEngine::new("")?;
        let wallpaper = Wallpaper::load_system_for(WallpaperTarget::Login).unwrap_or_else(|err| {
            tracing::warn!(%err, "cannot load system wallpaper, using the theme background");
            Wallpaper::default()
        });
        Ok(Self {
            width,
            height,
            scale,
            theme,
            text,
            wallpaper,
            background: WallpaperRenderer::default(),
            login: Login::new(),
        })
    }

    fn draw(&mut self) -> Result<Raster> {
        let width = f32::from(self.width);
        let height = f32::from(self.height);
        let use_wallpaper = self.wallpaper.enabled && self.wallpaper.has_source();
        let mut canvas = if use_wallpaper {
            let mut canvas = self
                .background
                .render(&self.wallpaper, self.width, self.height);
            fill_rounded(
                &mut canvas,
                0.0,
                0.0,
                width,
                height,
                0.0,
                Rgba {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 0x55,
                },
            );
            canvas
        } else {
            self.theme
                .image("menu", self.width, self.height)
                .unwrap_or_else(|| Raster::new(self.width, self.height))
        };
        let scale = self.scale as f32;
        let field_width = (width * 0.34).clamp(260.0 * scale, 460.0 * scale);
        let field_height = 48.0 * scale;
        let left = (width - field_width) / 2.0;
        let title_px = 34.0 * scale;
        let label_px = 12.0 * scale;
        let value_px = 16.0 * scale;

        let (title_width, _) = self.text.measure_bold("Maverick", title_px);
        let title_baseline = self.text.baseline_for("Maverick", height * 0.28, title_px);
        self.text.draw_bold(
            &mut canvas,
            "Maverick",
            (width - title_width) / 2.0,
            title_baseline,
            title_px,
            self.theme.bar_foreground,
        );

        let username_y = height * 0.43;
        let username = self.login.username.clone();
        let username_focused = self.login.field == Field::Username;
        self.draw_field(
            &mut canvas,
            "Username",
            &username,
            left,
            username_y,
            field_width,
            field_height,
            label_px,
            value_px,
            username_focused,
        );

        let password_y = username_y + field_height + 18.0 * scale;
        let password = "*".repeat(self.login.password.chars().count());
        let password_focused = self.login.field == Field::Password;
        self.draw_field(
            &mut canvas,
            "Password",
            &password,
            left,
            password_y,
            field_width,
            field_height,
            label_px,
            value_px,
            password_focused,
        );

        if !self.login.message.is_empty() {
            let px = 12.0;
            let (message_width, _) = self.text.measure(&self.login.message, px);
            let baseline =
                self.text
                    .baseline_for(&self.login.message, password_y + field_height + 32.0, px);
            self.text.draw(
                &mut canvas,
                &self.login.message,
                (width - message_width) / 2.0,
                baseline,
                px,
                self.theme.menu_foreground.with_alpha(0xc0),
            );
        }

        let hint = "Enter to continue  ·  Tab to switch  ·  Esc to quit";
        let px = 11.0 * scale;
        let (hint_width, _) = self.text.measure(hint, px);
        let baseline = self.text.baseline_for(hint, height - 34.0 * scale, px);
        self.text.draw(
            &mut canvas,
            hint,
            (width - hint_width) / 2.0,
            baseline,
            px,
            self.theme.menu_foreground.with_alpha(0x80),
        );

        Ok(canvas)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_field(
        &mut self,
        canvas: &mut Raster,
        label: &str,
        value: &str,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        label_px: f32,
        value_px: f32,
        focused: bool,
    ) {
        let colour = if focused {
            self.theme.hover_background
        } else {
            self.theme.hover_background.with_alpha(0x18)
        };
        fill_rounded(canvas, x, y, width, height, height / 2.0, colour);

        let scale = self.scale as f32;
        let label_colour = self.theme.menu_foreground.with_alpha(0x90);
        self.text.draw(
            canvas,
            label,
            x + 18.0 * scale,
            self.text.baseline_for(label, y + 15.0 * scale, label_px),
            label_px,
            label_colour,
        );
        self.text.draw(
            canvas,
            value,
            x + 18.0 * scale,
            self.text
                .baseline_for(value, y + height - 14.0 * scale, value_px),
            value_px,
            self.theme.bar_foreground,
        );
    }
}

fn fill_rounded(
    canvas: &mut Raster,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    radius: f32,
    colour: Rgba,
) {
    let Some(path) = maverick_ui::theme::rounded_rect(x, y, width, height, radius) else {
        return;
    };
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let mut paint = resvg::tiny_skia::Paint::default();
    paint.set_color(resvg::tiny_skia::Color::from_rgba8(
        colour.r, colour.g, colour.b, colour.a,
    ));
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        resvg::tiny_skia::FillRule::Winding,
        resvg::tiny_skia::Transform::identity(),
        None,
    );
}

fn put_rgba(
    conn: &RustConnection,
    window: Window,
    depth: u8,
    width: u16,
    height: u16,
    pixels: &[u8],
) -> Result<()> {
    let gc = conn.generate_id()?;
    conn.create_gc(gc, window, &x11rb::protocol::xproto::CreateGCAux::new())?;

    let max_bytes = conn.maximum_request_bytes().saturating_sub(1024).max(4);
    let max_pixels = (max_bytes / 4).max(1);
    let width = usize::from(width);
    let height = usize::from(height);

    let mut col = 0;
    while col < width {
        let cols = (width - col).min(max_pixels);
        let rows = (max_pixels / cols).max(1);
        let mut row = 0;
        while row < height {
            let chunk_rows = (height - row).min(rows);
            let mut data = Vec::with_capacity(cols * chunk_rows * 4);
            for y in row..row + chunk_rows {
                for x in col..col + cols {
                    let at = (y * width + x) * 4;
                    data.push(pixels[at + 2]);
                    data.push(pixels[at + 1]);
                    data.push(pixels[at]);
                    data.push(pixels[at + 3]);
                }
            }
            conn.put_image(
                x11rb::protocol::xproto::ImageFormat::Z_PIXMAP,
                window,
                gc,
                cols as u16,
                chunk_rows as u16,
                col as i16,
                row as i16,
                0,
                depth,
                &data,
            )?;
            row += chunk_rows;
        }
        col += cols;
    }

    conn.free_gc(gc)?;
    conn.flush()?;
    Ok(())
}

fn xft_dpi(conn: &RustConnection, root: Window) -> Option<f64> {
    let reply = conn
        .get_property(
            false,
            root,
            x11rb::protocol::xproto::AtomEnum::RESOURCE_MANAGER,
            x11rb::protocol::xproto::AtomEnum::STRING,
            0,
            1 << 20,
        )
        .ok()?
        .reply()
        .ok()?;
    let text = std::str::from_utf8(&reply.value).ok()?;
    text.lines().find_map(|line| {
        let value = line.trim().strip_prefix("Xft.dpi:")?;
        value.trim().parse::<f64>().ok().filter(|dpi| *dpi > 0.0)
    })
}

fn display_scale(conn: &RustConnection, screen: &x11rb::protocol::xproto::Screen) -> f64 {
    let dpi = xft_dpi(conn, screen.root)
        .or_else(|| std::env::var("XFT_DPI").ok()?.parse().ok())
        .or_else(|| {
            std::env::var("GDK_SCALE")
                .ok()?
                .parse::<f64>()
                .ok()
                .map(|s| s * 96.0)
        })
        .or_else(|| {
            let mm = screen.width_in_millimeters;
            (mm > 0).then(|| f64::from(screen.width_in_pixels) * 25.4 / f64::from(mm))
        })
        .unwrap_or(96.0);
    (dpi / 96.0).clamp(1.0, 4.0)
}

fn key_to_char(
    keysyms: &[u32],
    min_keycode: u8,
    per_keycode: u8,
    keycode: u8,
    state: u16,
) -> Option<char> {
    let shift = u32::from(state & 1);
    let offset =
        usize::from(keycode.checked_sub(min_keycode)?) * usize::from(per_keycode) + shift as usize;
    let keysym = *keysyms.get(offset)?;
    match keysym {
        0x20..=0x7e => char::from_u32(keysym),
        _ => None,
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("maverick-login: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    use tracing_subscriber::EnvFilter;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .try_init();

    let (conn, screen_num) = RustConnection::connect(None).context("cannot open the X display")?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let width = screen.width_in_pixels;
    let height = screen.height_in_pixels;
    let depth = screen.root_depth;

    let window = conn.generate_id()?;
    conn.create_window(
        depth,
        window,
        root,
        0,
        0,
        width,
        height,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new()
            .background_pixel(0)
            .override_redirect(1)
            .event_mask(EventMask::EXPOSURE | EventMask::KEY_PRESS | EventMask::KEY_RELEASE),
    )?;
    let title = b"maverick-login";
    conn.change_property(
        x11rb::protocol::xproto::PropMode::REPLACE,
        window,
        x11rb::protocol::xproto::AtomEnum::WM_NAME,
        x11rb::protocol::xproto::AtomEnum::STRING,
        8,
        title.len() as u32,
        title,
    )?;
    conn.map_window(window)?;
    conn.set_input_focus(
        x11rb::protocol::xproto::InputFocus::POINTER_ROOT,
        window,
        x11rb::CURRENT_TIME,
    )?;
    conn.flush()?;

    let min_keycode = conn.setup().min_keycode;
    let count = conn.setup().max_keycode - min_keycode + 1;
    let mapping = conn.get_keyboard_mapping(min_keycode, count)?.reply()?;
    let scale = display_scale(&conn, screen);
    let mut app = App::new(width, height, scale)?;

    loop {
        let event = conn.wait_for_event()?;
        match event {
            Event::Expose(event) if event.window == window => {
                let canvas = app.draw()?;
                put_rgba(&conn, window, depth, width, height, &canvas.data)?;
            }
            Event::KeyPress(event) if event.event == window => {
                let keycode = event.detail;
                let state = event.state;
                let sym = keycode
                    .checked_sub(min_keycode)
                    .and_then(|offset| {
                        mapping
                            .keysyms
                            .get(usize::from(offset) * usize::from(mapping.keysyms_per_keycode))
                    })
                    .copied()
                    .unwrap_or(0);
                match sym {
                    0xff1b => {
                        app.login.cancel();
                        break;
                    }
                    0xff0d => app.login.enter(),
                    0xff09 => {
                        app.login.field = match app.login.field {
                            Field::Username => Field::Password,
                            Field::Password => Field::Username,
                        }
                    }
                    0xff08 => match app.login.field {
                        Field::Username => {
                            app.login.username.pop();
                        }
                        Field::Password => {
                            app.login.password.pop();
                        }
                    },
                    _ => {
                        if let Some(ch) = key_to_char(
                            &mapping.keysyms,
                            min_keycode,
                            mapping.keysyms_per_keycode,
                            keycode,
                            state.into(),
                        ) {
                            match app.login.field {
                                Field::Username => app.login.username.push(ch),
                                Field::Password => app.login.password.push(ch),
                            }
                        }
                    }
                }
                let canvas = app.draw()?;
                put_rgba(&conn, window, depth, width, height, &canvas.data)?;
            }
            _ => {}
        }
    }

    let _ = conn.destroy_window(window);
    conn.flush()?;
    Ok(())
}
