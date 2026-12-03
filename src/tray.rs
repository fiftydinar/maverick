//! System tray, over D-Bus.
//!
//! Modern applications do not put an icon in an X tray window. They publish a
//! `org.kde.StatusNotifierItem` object on the session bus and register with
//! whatever owns `org.kde.StatusNotifierWatcher`; the host then draws the icon
//! itself from `IconName` or `IconPixmap` and calls back into the item when it
//! is clicked. That is what the GNOME AppIndicator extension does, and it is
//! what this does.
//!
//! The whole module is behind the `tray` feature. Without it, `TrayHost` is a
//! stub that reports no items, and `zbus` is not in the build at all.
//!
//! D-Bus is asynchronous and the WM is not, so the service runs on its own
//! thread with its own runtime. The bar asks [`TrayHost::snapshot`] for a cheap
//! copy of the current items and sends clicks back through a channel; nothing
//! in the WM's event loop ever waits on the bus.
//!
//! [`TrayItem`] and [`TrayClick`] are defined **here**, once, and not in each
//! backend. The bar is compiled against them in both builds, so two copies of
//! the struct meant a field added to the real one broke the stub build with an
//! error pointing at `bar.rs` rather than at the copy that was missed.

/// One tray icon, as the bar sees it.
///
/// Nothing fills this in the build without the `tray` feature, so every field
/// is unread there; the definition is shared so that adding a field cannot
/// break one build and not the other.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct TrayItem {
    /// The bus name the item registered with, which is also its identity.
    pub id: String,
    pub title: String,
    pub icon_name: String,
    /// Private icon directory the item publishes alongside `icon_name`.
    ///
    /// Electron and Chromium do not install their icons into a system theme,
    /// so they ship the directory with themselves and name it here.
    pub icon_theme_path: String,
    /// `com.canonical.dbusmenu` object path published as `Menu`, when present.
    pub menu_path: String,
    /// RGBA, premultiplied, decoded from `IconPixmap`.
    ///
    /// An `Arc` rather than a `Vec`: the bar clones the whole item list on every
    /// paint, and copying a 64x64 icon's bytes on each one is pure waste. The
    /// decoder also keeps the `Arc` it produced, so an unchanged icon is the
    /// same allocation and can be compared in constant time.
    pub icon_pixels: Option<(u32, u32, std::sync::Arc<[u8]>)>,
    pub needs_attention: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayClick {
    Activate,
    SecondaryActivate,
    ContextMenu,
    Scroll { delta: i32, horizontal: bool },
}

#[cfg(feature = "tray")]
mod sni;
#[cfg(feature = "tray")]
pub use sni::TrayHost;

#[cfg(not(feature = "tray"))]
mod off;
#[cfg(not(feature = "tray"))]
pub use off::TrayHost;
