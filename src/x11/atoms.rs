//! Interned atoms.
//!
//! One interned copy per name, kept for the life of the WM. A typo in a name is
//! a silently different atom at runtime, so the list is generated from a single
//! table and every consumer refers to a field, never a literal.

use anyhow::{Context, Result};
use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

fn intern(conn: &RustConnection, name: &str) -> Result<u32> {
    let cookie = conn
        .intern_atom(false, name.as_bytes())
        .with_context(|| format!("cannot intern atom {name}"))?;

    let reply = cookie
        .reply()
        .with_context(|| format!("cannot intern atom {name}"))?;

    Ok(reply.atom)
}

macro_rules! atoms {
    ($($field:ident => $name:literal),* $(,)?) => {
        /// Every atom the WM may touch. Not all are read yet, and which ones
        /// are is a property of the current feature set rather than of this
        /// table, so the table is kept whole.
        #[derive(Debug, Clone, Copy)]
        #[allow(dead_code)]
        pub struct Atoms {
            $(pub $field: u32,)*
        }

        impl Atoms {
            pub fn intern_all(conn: &RustConnection) -> Result<Self> {
                Ok(Self {
                    $($field: intern(conn, $name)?,)*
                })
            }
        }
    };
}

atoms! {
    // --- protocol basics -------------------------------------------------
    utf8_string => "UTF8_STRING",
    wm_protocols => "WM_PROTOCOLS",
    wm_delete_window => "WM_DELETE_WINDOW",
    wm_take_focus => "WM_TAKE_FOCUS",
    wm_state => "WM_STATE",
    wm_change_state => "WM_CHANGE_STATE",
    wm_client_leader => "WM_CLIENT_LEADER",

    // --- per-output scale -------------------------------------------------
    // The convention shared with the patched GTK/Qt builds and with the
    // phoenix, XLibre and yserver servers: a 32-bit INTEGER where 96 means 1x.
    dpi => "DPI",

    // --- root window management ------------------------------------------
    net_supported => "_NET_SUPPORTED",
    net_supporting_wm_check => "_NET_SUPPORTING_WM_CHECK",
    net_wm_name => "_NET_WM_NAME",
    net_client_list => "_NET_CLIENT_LIST",
    net_client_list_stacking => "_NET_CLIENT_LIST_STACKING",
    net_active_window => "_NET_ACTIVE_WINDOW",
    net_close_window => "_NET_CLOSE_WINDOW",
    net_number_of_desktops => "_NET_NUMBER_OF_DESKTOPS",
    net_current_desktop => "_NET_CURRENT_DESKTOP",
    net_desktop_names => "_NET_DESKTOP_NAMES",
    net_desktop_geometry => "_NET_DESKTOP_GEOMETRY",
    net_desktop_viewport => "_NET_DESKTOP_VIEWPORT",
    net_showing_desktop => "_NET_SHOWING_DESKTOP",
    net_workarea => "_NET_WORKAREA",
    net_wm_desktop => "_NET_WM_DESKTOP",

    // --- window state -----------------------------------------------------
    net_wm_state => "_NET_WM_STATE",
    net_wm_state_fullscreen => "_NET_WM_STATE_FULLSCREEN",
    net_wm_state_maximized_vert => "_NET_WM_STATE_MAXIMIZED_VERT",
    net_wm_state_maximized_horz => "_NET_WM_STATE_MAXIMIZED_HORZ",
    net_wm_state_hidden => "_NET_WM_STATE_HIDDEN",
    net_wm_state_above => "_NET_WM_STATE_ABOVE",
    net_wm_state_below => "_NET_WM_STATE_BELOW",
    net_wm_state_sticky => "_NET_WM_STATE_STICKY",
    net_wm_state_modal => "_NET_WM_STATE_MODAL",
    net_wm_state_shaded => "_NET_WM_STATE_SHADED",
    net_wm_state_skip_taskbar => "_NET_WM_STATE_SKIP_TASKBAR",
    net_wm_state_skip_pager => "_NET_WM_STATE_SKIP_PAGER",
    net_wm_state_demands_attention => "_NET_WM_STATE_DEMANDS_ATTENTION",

    // --- window type ------------------------------------------------------
    net_wm_window_type => "_NET_WM_WINDOW_TYPE",
    net_wm_window_type_desktop => "_NET_WM_WINDOW_TYPE_DESKTOP",
    net_wm_window_type_dock => "_NET_WM_WINDOW_TYPE_DOCK",
    net_wm_window_type_toolbar => "_NET_WM_WINDOW_TYPE_TOOLBAR",
    net_wm_window_type_menu => "_NET_WM_WINDOW_TYPE_MENU",
    net_wm_window_type_utility => "_NET_WM_WINDOW_TYPE_UTILITY",
    net_wm_window_type_splash => "_NET_WM_WINDOW_TYPE_SPLASH",
    net_wm_window_type_dialog => "_NET_WM_WINDOW_TYPE_DIALOG",
    net_wm_window_type_normal => "_NET_WM_WINDOW_TYPE_NORMAL",
    net_wm_window_type_dropdown_menu => "_NET_WM_WINDOW_TYPE_DROPDOWN_MENU",
    net_wm_window_type_popup_menu => "_NET_WM_WINDOW_TYPE_POPUP_MENU",
    net_wm_window_type_tooltip => "_NET_WM_WINDOW_TYPE_TOOLTIP",
    net_wm_window_type_notification => "_NET_WM_WINDOW_TYPE_NOTIFICATION",
    net_wm_window_type_combo => "_NET_WM_WINDOW_TYPE_COMBO",
    net_wm_window_type_dnd => "_NET_WM_WINDOW_TYPE_DND",

    // --- struts, frames, geometry ----------------------------------------
    net_wm_strut => "_NET_WM_STRUT",
    net_wm_strut_partial => "_NET_WM_STRUT_PARTIAL",
    net_frame_extents => "_NET_FRAME_EXTENTS",
    net_request_frame_extents => "_NET_REQUEST_FRAME_EXTENTS",
    motif_wm_hints => "_MOTIF_WM_HINTS",
    gtk_frame_extents => "_GTK_FRAME_EXTENTS",
    // Set by GTK on every toplevel window of a GtkApplication: the bus name and
    // the object paths its menus are published under. See `src/appmenu.rs`.
    gtk_unique_bus_name => "_GTK_UNIQUE_BUS_NAME",
    gtk_application_object_path => "_GTK_APPLICATION_OBJECT_PATH",
    gtk_menubar_object_path => "_GTK_MENUBAR_OBJECT_PATH",
    gtk_app_menu_object_path => "_GTK_APP_MENU_OBJECT_PATH",
    net_wm_icon => "_NET_WM_ICON",
    net_wm_pid => "_NET_WM_PID",
    net_wm_user_time => "_NET_WM_USER_TIME",
    net_wm_user_time_window => "_NET_WM_USER_TIME_WINDOW",
    net_wm_allowed_actions => "_NET_WM_ALLOWED_ACTIONS",
    net_wm_moveresize => "_NET_WM_MOVERESIZE",
    net_wm_opacity => "_NET_WM_WINDOW_OPACITY",

    // --- resize synchronisation ------------------------------------------
    net_wm_sync_request => "_NET_WM_SYNC_REQUEST",
    net_wm_sync_request_counter => "_NET_WM_SYNC_REQUEST_COUNTER",

    // --- frame timing (advertised only while we answer them) --------------
    net_wm_frame_drawn => "_NET_WM_FRAME_DRAWN",
    net_wm_frame_timings => "_NET_WM_FRAME_TIMINGS",

    // --- system tray (XEmbed) --------------------------------------------
    net_system_tray => "_NET_SYSTEM_TRAY",
    net_system_tray_opcode => "_NET_SYSTEM_TRAY_OPCODE",
    net_system_tray_orientation => "_NET_SYSTEM_TRAY_ORIENTATION",
    net_system_tray_visual => "_NET_SYSTEM_TRAY_VISUAL",
    xembed => "_XEMBED",
    xembed_info => "_XEMBED_INFO",

    // --- maverick's own ------------------------------------------------
    // Set on the WM's bar and menu windows, so applets and tooling can find
    // them without matching on window class.
    maverick_bar => "_MAVERICK_BAR",
    maverick_dock => "_MAVERICK_DOCK",
    maverick_launcher => "_MAVERICK_LAUNCHER",
    maverick_appmenu => "_MAVERICK_APPMENU",
    maverick_run => "_MAVERICK_RUN",
}
