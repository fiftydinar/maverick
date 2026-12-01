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

#[cfg(feature = "tray")]
mod sni;
#[cfg(feature = "tray")]
pub use sni::TrayItem;
#[cfg(feature = "tray")]
pub use sni::{TrayClick, TrayHost};

#[cfg(not(feature = "tray"))]
mod off;
#[cfg(not(feature = "tray"))]
pub use off::{TrayClick, TrayHost};
