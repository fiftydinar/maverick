//! The focused application's menu bar, over D-Bus.
//!
//! X11 has no protocol for a global menu bar, which is why it is usually
//! reported as impossible. It is not: GTK has published one over D-Bus since
//! 2.32, and both GTK 3 and GTK 4 still do.
//!
//! A `GtkApplication` that calls `gtk_application_set_menubar()` exports its
//! `GMenuModel` as an `org.gtk.Menus` object, and stamps the bus name and the
//! object paths onto **every one of its toplevel windows** as X11 properties:
//!
//! | property | meaning |
//! | --- | --- |
//! | `_GTK_UNIQUE_BUS_NAME` | the `:1.N` name to call |
//! | `_GTK_APPLICATION_OBJECT_PATH` | the `org.gtk.Actions` object |
//! | `_GTK_MENUBAR_OBJECT_PATH` | the `org.gtk.Menus` object for the menubar |
//! | `_GTK_APP_MENU_OBJECT_PATH` | the same for the app menu, when there is one |
//!
//! See `gtk/gtkapplication-x11.c`, `gtk_application_impl_x11_handle_window_realize`,
//! in both the `gtk-3-24` and the `main` branches: the same six properties, set
//! the same way. So a window manager that reads two strings off the focused
//! window and speaks `org.gtk.Menus` gets a real `File -> New` hierarchy without
//! patching a single application — which is what GNOME Shell, Unity and the
//! various appmenu applets do.
//!
//! What is dead is the *Unity* registrar, `com.canonical.AppMenu.Registrar`: it
//! needed patched toolkits and never got real adoption. `org.gtk.Menus` is
//! implemented by GIO itself and asks nothing of the application beyond setting
//! a menubar, which is how GTK applications are written anyway.
//!
//! # No toolkit is involved
//!
//! `org.gtk.Menus` is a *name on the bus*, not a library. Nothing here links
//! `libgtk`, `libQt` or any other toolkit: the menu model is read as D-Bus
//! variants by the pure-Rust `zbus`, and the window properties are read as X11
//! properties by `x11rb`. The protocol is named after GTK because GTK is where
//! it came from, not because GTK is needed to speak it — the same way
//! `org.freedesktop.*` needs no freedesktop code.
//!
//! The transport is behind the `appmenu` feature, which is what pulls in D-Bus.
//! Without it this module compiles to a stub and `zbus` is not in the build.

use x11rb::protocol::xproto::Window;

use crate::x11::X11;

/// Where the focused application publishes its menus.
///
/// Read from the window, never guessed: the object paths are application
/// specific (`/org/gnome/Nautilus/menus/menubar`) and only the application
/// knows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The unique connection name, so that a different process which later
    /// owns the same well-known name cannot be mistaken for this one.
    pub bus_name: String,
    /// Object path of the `org.gtk.Menus` object holding the menu bar.
    pub menubar_path: String,
    /// Object path of the `org.gtk.Actions` object the entries name.
    pub actions_path: String,
}

impl Target {
    /// The menus the given window's application publishes, if any.
    ///
    /// A window whose application set no menubar carries no
    /// `_GTK_MENUBAR_OBJECT_PATH` at all — GTK clears the property rather than
    /// writing an empty one — so its absence is the answer, not an error.
    pub fn read(x11: &X11, window: Window) -> Option<Self> {
        let bus_name = property(x11, window, x11.atoms.gtk_unique_bus_name)?;

        // The menubar is the real hierarchy; the app menu is the flat list GTK
        // publishes for a shell's own menu. Prefer the former, fall back to the
        // latter so that an application with only an app menu still shows
        // something.
        let menubar_path = property(x11, window, x11.atoms.gtk_menubar_object_path)
            .or_else(|| property(x11, window, x11.atoms.gtk_app_menu_object_path))?;

        let actions_path = property(x11, window, x11.atoms.gtk_application_object_path)
            .unwrap_or_else(|| application_path(&menubar_path).to_string());

        Some(Self {
            bus_name,
            menubar_path,
            actions_path,
        })
    }
}

/// A `UTF8_STRING` property, or `None` when it is absent or empty.
fn property(x11: &X11, window: Window, property: u32) -> Option<String> {
    let value = x11.get_string(window, property)?;
    let value = value.trim_end_matches('\0');
    (!value.is_empty()).then(|| value.to_string())
}

/// Every published menu lives under the application's own object, so the
/// actions path is recoverable from the menu path when the property is missing.
fn application_path(menubar_path: &str) -> &str {
    menubar_path
        .split("/menus/")
        .next()
        .filter(|prefix| !prefix.is_empty())
        .unwrap_or("/org/gtk/Application")
}

/// One entry of a `GMenuModel`, in the shape a menu draws from.
#[cfg_attr(not(feature = "appmenu"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq)]
pub enum MenuEntry {
    /// A break between groups.
    Separator,
    Item {
        /// The label with its mnemonic marker already resolved, so a drawing
        /// module never has to know about the underscore convention.
        label: String,
        /// The mnemonics character from the label, when there is one.
        mnemonic: Option<char>,
        /// The `org.gtk.Actions` action name, such as `app.new-window`. `None`
        /// for a heading that only opens a submenu.
        action: Option<String>,
        /// The action's parameter, passed back untouched when it is invoked.
        target: Option<MenuTarget>,
        /// The nested menu, or empty when this is a leaf.
        submenu: Vec<MenuEntry>,
    },
}

impl MenuEntry {
    pub fn label(&self) -> &str {
        match self {
            Self::Separator => "",
            Self::Item { label, .. } => label,
        }
    }

    pub fn action(&self) -> Option<&str> {
        match self {
            Self::Separator => None,
            Self::Item { action, .. } => action.as_deref(),
        }
    }

    pub fn target(&self) -> Option<&MenuTarget> {
        match self {
            Self::Separator => None,
            Self::Item { target, .. } => target.as_ref(),
        }
    }

    pub fn submenu(&self) -> &[MenuEntry] {
        match self {
            Self::Separator => &[],
            Self::Item { submenu, .. } => submenu,
        }
    }

    pub fn mnemonic(&self) -> Option<char> {
        match self {
            Self::Separator => None,
            Self::Item { mnemonic, .. } => *mnemonic,
        }
    }

    /// True for an entry that only opens a nested menu.
    pub fn is_folder(&self) -> bool {
        match self {
            Self::Separator => false,
            Self::Item { submenu, .. } => !submenu.is_empty(),
        }
    }
}

/// The type an action parameter carries.
///
/// A `GVariant` in a build that can read menus. The stub build defines it as the
/// unit type so that `MenuEntry` compiles with and without D-Bus; no entry ever
/// exists there, so the difference cannot be observed.
#[cfg(feature = "appmenu")]
pub type MenuTarget = zbus::OwnedVariant;
#[cfg(not(feature = "appmenu"))]
pub type MenuTarget = ();

#[cfg(feature = "appmenu")]
mod dbus;
#[cfg(feature = "appmenu")]
pub use dbus::AppMenuHost;

#[cfg(not(feature = "appmenu"))]
mod off;
#[cfg(not(feature = "appmenu"))]
pub use off::AppMenuHost;

/// Split a GTK label into what is drawn and which character is the mnemonic.
///
/// GTK marks the mnemonic with a single underscore and a literal underscore with
/// two, so `_File` draws as `File` with `F` underlined and `A__B` draws as
/// `A_B`. Drawing the raw label would show the underscores, which is what a menu
/// bar with no toolkit awareness usually gets wrong.
#[cfg_attr(not(feature = "appmenu"), allow(dead_code))]
pub fn label_and_mnemonic(raw: &str) -> (String, Option<char>) {
    let mut drawn = String::with_capacity(raw.len());
    let mut mnemonic = None;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch != '_' {
            drawn.push(ch);
            continue;
        }

        if chars.peek() == Some(&'_') {
            // A literal underscore.
            chars.next();
            drawn.push('_');
            continue;
        }

        // A mnemonic marker; the first one wins, later ones are still marks.
        if mnemonic.is_none()
            && let Some(&next) = chars.peek()
        {
            mnemonic = Some(next);
        }
    }

    (drawn, mnemonic)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mnemonic_underscore_is_not_drawn() {
        assert_eq!(label_and_mnemonic("_File"), ("File".into(), Some('F')));
        assert_eq!(
            label_and_mnemonic("_New _Window"),
            ("New Window".into(), Some('N'))
        );
    }

    #[test]
    fn a_doubled_underscore_is_a_literal_one() {
        // `__` is an escaped underscore and marks no mnemonic, so this label
        // has none at all.
        assert_eq!(label_and_mnemonic("Save __As"), ("Save _As".into(), None));

        // With a real marker in front of it, both rules apply at once.
        assert_eq!(
            label_and_mnemonic("_Save __As"),
            ("Save _As".into(), Some('S'))
        );
    }

    #[test]
    fn a_label_without_a_marker_is_unchanged() {
        assert_eq!(label_and_mnemonic("Quit"), ("Quit".into(), None));
        assert_eq!(label_and_mnemonic(""), (String::new(), None));
    }

    #[test]
    fn the_actions_path_is_recovered_from_the_menu_path() {
        assert_eq!(
            application_path("/org/gnome/Nautilus/menus/menubar"),
            "/org/gnome/Nautilus"
        );
        assert_eq!(
            application_path("/org/gtk/Application/menus/menubar2"),
            "/org/gtk/Application"
        );
        assert_eq!(application_path("/menus/menubar"), "/org/gtk/Application");
    }
}
