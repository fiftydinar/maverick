//! Launching clients into the display this WM manages.
//!
//! A window manager can only manage its own X11 display, so a client it starts
//! has to render through X11. That is automatic in a clean X11 session, but a
//! nested session (Xephyr started from a Wayland desktop, for example) inherits
//! the parent's toolkit backends: `GDK_BACKEND=wayland` with the host's
//! `wayland-0` socket still visible is enough for a GTK application to open on
//! the host desktop, outside the WM, instead of inside it.
//!
//! These variables are therefore cleared or pinned for every child. Clients
//! still choose their own rendering; only the connection they use to reach a
//! display is fixed, which is the one thing the WM must control.

use std::process::Command;

/// Connection-level variables that would point a child at another session.
const REMOVE: &[&str] = &["WAYLAND_DISPLAY", "WAYLAND_SOCKET"];

/// Variables that pin the common toolkits to X11, even when the parent session
/// set them to Wayland.
const FORCE: &[(&str, &str)] = &[
    ("GDK_BACKEND", "x11"),
    ("QT_QPA_PLATFORM", "xcb"),
    ("CLUTTER_BACKEND", "x11"),
    ("SDL_VIDEODRIVER", "x11"),
    ("MOZ_ENABLE_WAYLAND", "0"),
    ("ELECTRON_OZONE_PLATFORM_HINT", "x11"),
    ("XDG_SESSION_TYPE", "x11"),
];

/// Run a shell command as a child of the session.
pub fn command(line: &str) {
    let mut command = Command::new("sh");
    command.arg("-c").arg(line);

    for name in REMOVE {
        command.env_remove(name);
    }
    for (name, value) in FORCE {
        command.env(name, value);
    }

    if let Err(err) = command.spawn() {
        tracing::warn!(%err, command = %line, "cannot spawn client");
    }
}
