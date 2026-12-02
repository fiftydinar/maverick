//! Plugin catalogue.
//!
//! A plugin here is a self-contained piece of behaviour that the config can
//! switch on or off and reorder. The bar modules are the first family; window
//! rules and the app menu provider will join them.
//!
//! The catalogue exists so that a mistyped module name is an error the user can
//! read at startup, and so `maverick --list-plugins` can tell them what is
//! actually available, rather than silently doing nothing.

/// What a plugin can attach to. Kept explicit so a module name cannot be put in
/// the wrong place in the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// A bar module.
    Bar,
    /// Window management behaviour.
    Wm,
}

#[derive(Debug, Clone, Copy)]
pub struct Plugin {
    pub name: &'static str,
    pub slot: Slot,
    pub description: &'static str,
    /// Not implemented yet, but reserved so the config does not break later.
    pub planned: bool,
}

pub const CATALOGUE: &[Plugin] = &[
    Plugin {
        name: "start",
        slot: Slot::Bar,
        description: "the start button that opens the launcher",
        planned: false,
    },
    Plugin {
        name: "appmenu",
        slot: Slot::Bar,
        description: "the focused application's own menu bar",
        planned: false,
    },
    Plugin {
        name: "launcher",
        slot: Slot::Bar,
        description: "application search, indexed when opened",
        planned: false,
    },
    Plugin {
        name: "workspaces",
        slot: Slot::Bar,
        description: "workspace pills, clickable",
        planned: false,
    },
    Plugin {
        name: "spacer",
        slot: Slot::Bar,
        description: "a flexible gap; two of them centre the group between them",
        planned: false,
    },
    Plugin {
        name: "status",
        slot: Slot::Bar,
        description: "Wi-Fi and Bluetooth indicators, only when the hardware exists",
        planned: false,
    },
    Plugin {
        name: "ethernet",
        slot: Slot::Bar,
        description: "wired network presence and link state",
        planned: false,
    },
    Plugin {
        name: "sound",
        slot: Slot::Bar,
        description: "default sink volume; click to mute",
        planned: false,
    },
    Plugin {
        name: "caffeine",
        slot: Slot::Bar,
        description: "keep the screen and DPMS awake until clicked again",
        planned: false,
    },
    Plugin {
        name: "dock",
        slot: Slot::Wm,
        description: "top/bottom/left/right dock, or a dock folded into a bar on the same edge",
        planned: false,
    },
    Plugin {
        name: "tray",
        slot: Slot::Bar,
        description: "StatusNotifierItem tray; hosts or attaches to an existing watcher",
        planned: false,
    },
    Plugin {
        name: "clock",
        slot: Slot::Bar,
        description: "date and time",
        planned: false,
    },
    Plugin {
        name: "layout",
        slot: Slot::Bar,
        description: "the current workspace's layout mode",
        planned: false,
    },
    Plugin {
        name: "rules",
        slot: Slot::Wm,
        description: "window rules: float, workspace, size, decoration",
        planned: true,
    },
    Plugin {
        name: "snap",
        slot: Slot::Wm,
        description: "drag a window to an edge to tile it",
        planned: true,
    },
    Plugin {
        name: "statusnotifier",
        slot: Slot::Bar,
        description: "StatusNotifierItem tray over D-Bus",
        planned: true,
    },
];

pub fn find(name: &str) -> Option<&'static Plugin> {
    CATALOGUE.iter().find(|plugin| plugin.name == name)
}

/// Report config names that do not exist. Called at startup so a typo is a
/// warning in the log instead of a module that quietly never appears.
pub fn report_unknown(names: &[String]) {
    for name in names {
        if find(name).is_none() {
            tracing::warn!(
                plugin = %name,
                "unknown plugin name; `maverick --list-plugins` shows what exists"
            );
        }
    }
}

pub fn describe() -> String {
    let mut out = String::from("Available plugins:\n");

    for plugin in CATALOGUE {
        out.push_str(&format!(
            "  {:<16} {:<4} {}{}\n",
            plugin.name,
            match plugin.slot {
                Slot::Bar => "bar",
                Slot::Wm => "wm",
            },
            plugin.description,
            if plugin.planned { " (planned)" } else { "" }
        ));
    }

    out
}
