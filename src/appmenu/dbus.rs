//! The `org.gtk.Menus` client.
//!
//! GIO exports a `GMenuModel` as a graph of numbered menus, grouped by group
//! id. `Start(groups)` returns every menu in the groups asked for; a link inside
//! an entry points at a `(group, menu)` pair, and a link into a group we have
//! not asked about yet costs one more round trip. A menubar with one nested
//! `File -> New` is therefore two calls, and a flat one is a single call.
//!
//! The interface, as declared by GIO's own exporter (`gio/gmenuexporter.c`):
//!
//! ```text
//! Start(au groups) -> a(uuaa{sv}) content
//! End(au groups)
//! Changed(a(uuuuaa{sv}) changes)
//! ```
//!
//! Each content triple is `(group, menu, entries)`, and each entry is a
//! dictionary of attributes — `label`, `action`, `target` — plus links whose
//! names carry a `:` prefix, `:submenu` and `:section`, each a `(uu)` pair.
//! Actions are invoked through `org.gtk.Actions.Activate(s, av, a{sv})`.
//!
//! The model is re-read on a timer rather than by subscribing to `Changed`: that
//! signal carries a delta which would have to be merged into a local copy of the
//! model, and one read a second while an application is focused is cheaper than
//! a model that can drift out of step with the application it describes.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use zbus::OwnedVariant;

use super::{MenuEntry, MenuTarget, Target, label_and_mnemonic};

/// How often the model is re-read while an application is focused. It changes
/// when the application does — an undo item turning grey — and a second of lag
/// on that is invisible.
const REFRESH: Duration = Duration::from_secs(1);
/// Granularity of the command loop, so a click waits at most this long.
const TICK: Duration = Duration::from_millis(100);
/// Round trips the link graph may cost before following it stops.
const MAX_GROUPS: usize = 32;
/// How deep the built menu may nest before submenus stop being followed. A
/// malformed model can link a menu to itself; this is what ends the walk.
const MAX_DEPTH: usize = 4;

/// One entry dictionary exactly as it arrives off the bus.
type Dict = HashMap<String, OwnedVariant>;

/// What `org.gtk.Menus.Start` returns: `(group, menu, entries)` per menu.
type StartReply = Vec<(u32, u32, Vec<Dict>)>;

/// What the thread and the WM share.
#[derive(Default)]
struct Shared {
    entries: Vec<MenuEntry>,
    /// Bumped on every change, so the bar can skip a repaint when nothing did.
    generation: AtomicU64,
}

enum Command {
    /// The application the focused window belongs to, or `None` when nothing
    /// focused publishes a menu.
    Target(Option<Target>),
    Activate {
        action: String,
        target: Option<MenuTarget>,
    },
}

pub struct AppMenuHost {
    shared: Arc<Mutex<Shared>>,
    commands: Sender<Command>,
    /// `None` when the thread could not be spawned, which leaves an empty menu
    /// rather than a failed WM.
    _thread: Option<std::thread::JoinHandle<()>>,
}

impl AppMenuHost {
    pub fn start() -> Result<Self> {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (commands, requests) = std::sync::mpsc::channel();

        let thread_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("maverick-appmenu".into())
            .spawn(move || {
                if let Err(err) = run(thread_shared, requests) {
                    tracing::warn!(%err, "the application menu is unavailable");
                }
            })
            .map_err(|err| {
                tracing::warn!(%err, "cannot spawn the menu thread; the menu stays empty");
                err
            })
            .ok();

        Ok(Self {
            shared,
            commands,
            _thread: thread,
        })
    }

    /// What the focused application publishes, as of the last read.
    pub fn entries(&self) -> Vec<MenuEntry> {
        self.shared
            .lock()
            .map(|shared| shared.entries.clone())
            .unwrap_or_default()
    }

    /// Changes whenever [`Self::entries`] would return something different.
    pub fn generation(&self) -> u64 {
        self.shared
            .lock()
            .map(|shared| shared.generation.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// Point the provider at another application, or at none.
    pub fn set_target(&self, target: Option<Target>) {
        let _ = self.commands.send(Command::Target(target));
    }

    /// Ask the application to run one of its own actions.
    pub fn activate(&self, action: &str, target: Option<MenuTarget>) {
        let _ = self.commands.send(Command::Activate {
            action: action.to_string(),
            target,
        });
    }
}

fn run(shared: Arc<Mutex<Shared>>, commands: Receiver<Command>) -> Result<()> {
    zbus::block_on(async move {
        let connection = zbus::Connection::session()
            .await
            .context("cannot connect to the session bus")?;

        let mut target: Option<Target> = None;
        // `None` until the first read, so the opening read always happens.
        let mut signature: Option<String> = None;
        let mut last = Instant::now();
        let mut needs_read = true;

        loop {
            loop {
                match commands.try_recv() {
                    Ok(Command::Target(next)) => {
                        if next != target {
                            target = next;
                            signature = None;
                            needs_read = true;
                        }
                    }
                    Ok(Command::Activate {
                        action,
                        target: value,
                    }) => {
                        if let Some(current) = &target
                            && let Err(err) = activate(&connection, current, &action, value).await
                        {
                            tracing::debug!(%err, action, "menu action not delivered");
                        }
                        // An action usually changes the menu it came from.
                        signature = None;
                        needs_read = true;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            }

            if needs_read || last.elapsed() >= REFRESH {
                let entries = match &target {
                    Some(target) => match fetch(&connection, target).await {
                        Ok(entries) => Some(entries),
                        Err(err) => {
                            tracing::debug!(
                                %err,
                                bus = %target.bus_name,
                                path = %target.menubar_path,
                                "cannot fetch the focused application's global menu"
                            );
                            None
                        }
                    },
                    None => Some(Vec::new()),
                };

                // A failed read keeps whatever is on screen: an application can
                // be briefly between menus, and blinking would be worse.
                if let Some(entries) = entries {
                    publish(&shared, entries, &mut signature);
                }

                last = Instant::now();
                needs_read = false;
            }

            std::thread::sleep(TICK);
        }
    })
}

fn publish(shared: &Arc<Mutex<Shared>>, entries: Vec<MenuEntry>, signature: &mut Option<String>) {
    let next = shape(&entries);
    if signature.as_deref() == Some(next.as_str()) {
        return;
    }
    *signature = Some(next);

    let Ok(mut shared) = shared.lock() else {
        return;
    };
    shared.entries = entries;
    shared.generation.fetch_add(1, Ordering::Relaxed);
}

/// A cheap description of the tree, used only to notice that it changed.
fn shape(entries: &[MenuEntry]) -> String {
    let mut out = String::new();
    for entry in entries {
        match entry {
            MenuEntry::Separator => out.push('\u{1}'),
            MenuEntry::Item {
                label,
                action,
                submenu,
                ..
            } => {
                out.push('\u{2}');
                out.push_str(label);
                out.push('\u{3}');
                out.push_str(action.as_deref().unwrap_or(""));
                out.push('\u{4}');
                out.push_str(&shape(submenu));
            }
        }
    }
    out
}

// ------------------------------------------------------------------ the wire

/// Walk the whole menu graph into a tree, asking for each group once.
async fn fetch(connection: &zbus::Connection, target: &Target) -> Result<Vec<MenuEntry>> {
    let proxy = zbus::Proxy::new(
        connection,
        target.bus_name.as_str(),
        target.menubar_path.as_str(),
        "org.gtk.Menus",
    )
    .await
    .context("cannot reach the menu object")?;

    let mut menus: HashMap<(u32, u32), Vec<RawEntry>> = HashMap::new();
    let mut wanted: BTreeSet<u32> = BTreeSet::from([0]);

    for _ in 0..MAX_GROUPS {
        if wanted.is_empty() {
            break;
        }

        let groups: Vec<u32> = wanted.iter().copied().collect();
        wanted.clear();

        let content: StartReply = proxy
            .call("Start", &(groups,))
            .await
            .context("cannot read the menu model")?;

        for (group, menu, entries) in content {
            menus.insert(
                (group, menu),
                entries.iter().map(RawEntry::from_dict).collect(),
            );
        }

        // A link can point into a group we have not asked about yet; that is
        // the second round trip a nested submenu costs.
        for entries in menus.values() {
            for entry in entries {
                for nested in [entry.submenu, entry.section].into_iter().flatten() {
                    if !menus.keys().any(|(seen, _)| *seen == nested.0) {
                        wanted.insert(nested.0);
                    }
                }
            }
        }
    }

    Ok(build(&menus, (0, 0), 0))
}

/// One entry, decoded into plain Rust so the graph walk below can be tested
/// without a bus.
#[derive(Debug, Clone, Default, PartialEq)]
struct RawEntry {
    label: Option<String>,
    action: Option<String>,
    target: Option<MenuTarget>,
    /// `:submenu` — a nested menu.
    submenu: Option<(u32, u32)>,
    /// `:section` — a group of items that belongs to the parent menu.
    section: Option<(u32, u32)>,
}

impl RawEntry {
    fn from_dict(dict: &Dict) -> Self {
        Self {
            label: dict.get("label").and_then(text),
            action: dict.get("action").and_then(text),
            target: dict.get("target").and_then(|value| value.try_clone().ok()),
            submenu: dict.get(":submenu").and_then(link),
            section: dict.get(":section").and_then(link),
        }
    }
}

/// A string attribute.
fn text(value: &OwnedVariant) -> Option<String> {
    String::try_from(value.try_clone().ok()?).ok()
}

/// A link, which is always a `(group, menu)` pair.
fn link(value: &OwnedVariant) -> Option<(u32, u32)> {
    let owned = value.try_clone().ok()?;
    let pair: (u32, u32) = owned.try_into().ok()?;
    Some(pair)
}

/// One menu of the graph, and everything reachable from it.
fn build(
    menus: &HashMap<(u32, u32), Vec<RawEntry>>,
    id: (u32, u32),
    depth: usize,
) -> Vec<MenuEntry> {
    let Some(entries) = menus.get(&id) else {
        return Vec::new();
    };

    let mut out = Vec::new();

    for entry in entries {
        // A section is not itself an item: its items belong to this menu, with
        // a break between consecutive sections. This is how GTK groups a
        // menubar into groups of related commands.
        if let Some(section) = entry.section {
            let nested = build(menus, section, depth + 1);
            if nested.is_empty() {
                continue;
            }
            break_before(&mut out);
            out.extend(nested);
            continue;
        }

        let submenu = match entry.submenu {
            Some(submenu) if depth < MAX_DEPTH => build(menus, submenu, depth + 1),
            _ => Vec::new(),
        };

        let action = entry.action.clone();

        // GIO encodes a separator as an item carrying nothing at all: no label,
        // no action, no links.
        if entry.label.is_none() && action.is_none() && submenu.is_empty() {
            break_before(&mut out);
            continue;
        }

        let (label, mnemonic) = label_and_mnemonic(entry.label.as_deref().unwrap_or_default());

        out.push(MenuEntry::Item {
            label,
            mnemonic,
            action,
            target: entry.target.clone(),
            submenu,
        });
    }

    // A break at either end of a menu is noise.
    while matches!(out.last(), Some(MenuEntry::Separator)) {
        out.pop();
    }
    let leading = out
        .iter()
        .take_while(|entry| matches!(entry, MenuEntry::Separator))
        .count();
    out.drain(..leading);

    out
}

/// Add a group break, unless the menu is empty or already ends in one. Two
/// breaks in a row would draw as a double gap; one at the start would be a gap
/// under the top edge.
fn break_before(out: &mut Vec<MenuEntry>) {
    if !out.is_empty() && !matches!(out.last(), Some(MenuEntry::Separator)) {
        out.push(MenuEntry::Separator);
    }
}

async fn activate(
    connection: &zbus::Connection,
    target: &Target,
    action: &str,
    value: Option<MenuTarget>,
) -> Result<()> {
    let proxy = zbus::Proxy::new(
        connection,
        target.bus_name.as_str(),
        target.actions_path.as_str(),
        "org.gtk.Actions",
    )
    .await?;

    // `av`: nothing, or the one parameter the action was declared with.
    let parameters: Vec<OwnedVariant> = value.into_iter().collect();
    let platform: HashMap<String, OwnedVariant> = HashMap::new();

    proxy
        .call_method("Activate", &(action, parameters, platform))
        .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str, action: Option<&str>) -> RawEntry {
        RawEntry {
            label: Some(label.into()),
            action: action.map(Into::into),
            ..RawEntry::default()
        }
    }

    fn folder(label: &str, menu: (u32, u32)) -> RawEntry {
        RawEntry {
            label: Some(label.into()),
            submenu: Some(menu),
            ..RawEntry::default()
        }
    }

    fn section(menu: (u32, u32)) -> RawEntry {
        RawEntry {
            section: Some(menu),
            ..RawEntry::default()
        }
    }

    fn leaf(label: &str) -> MenuEntry {
        let (label, mnemonic) = label_and_mnemonic(label);
        MenuEntry::Item {
            label,
            mnemonic,
            action: None,
            target: None,
            submenu: Vec::new(),
        }
    }

    #[test]
    fn sections_are_inlined_with_a_break_between_them() {
        let menus = HashMap::from([
            ((0, 0), vec![section((0, 1)), section((0, 2))]),
            ((0, 1), vec![item("_File", None)]),
            ((0, 2), vec![item("_Edit", None)]),
        ]);

        assert_eq!(
            build(&menus, (0, 0), 0),
            vec![leaf("_File"), MenuEntry::Separator, leaf("_Edit")]
        );
    }

    #[test]
    fn a_nested_submenu_is_walked() {
        let menus = HashMap::from([
            ((0, 0), vec![folder("_File", (0, 1))]),
            (
                (0, 1),
                vec![folder("_New", (0, 2)), item("_Quit", Some("app.quit"))],
            ),
            ((0, 2), vec![item("_Document", Some("app.new-document"))]),
        ]);

        let tree = build(&menus, (0, 0), 0);
        assert_eq!(tree.len(), 1);
        assert!(tree[0].is_folder());
        assert_eq!(tree[0].submenu().len(), 2);
        assert_eq!(tree[0].submenu()[1].action(), Some("app.quit"));
        assert_eq!(tree[0].submenu()[0].submenu()[0].label(), "Document");
        assert_eq!(
            tree[0].submenu()[0].submenu()[0].action(),
            Some("app.new-document")
        );
    }

    #[test]
    fn a_separator_entry_becomes_one_break_and_never_starts_a_menu() {
        let menus = HashMap::from([(
            (0, 0),
            vec![
                RawEntry::default(),
                item("_File", None),
                RawEntry::default(),
                RawEntry::default(),
                item("_Edit", None),
                RawEntry::default(),
            ],
        )]);

        assert_eq!(
            build(&menus, (0, 0), 0),
            vec![leaf("_File"), MenuEntry::Separator, leaf("_Edit")]
        );
    }

    #[test]
    fn a_self_link_stops_at_the_depth_cap() {
        let menus = HashMap::from([((0, 0), vec![folder("_Loop", (0, 0))])]);

        let tree = build(&menus, (0, 0), 0);
        let mut depth = 0;
        let mut node = &tree[0];
        while let Some(next) = node.submenu().first() {
            depth += 1;
            node = next;
        }
        assert_eq!(depth, MAX_DEPTH);
    }

    #[test]
    fn a_missing_menu_is_empty_rather_than_a_panic() {
        let menus = HashMap::from([((0, 0), vec![folder("_Gone", (7, 7))])]);
        let tree = build(&menus, (0, 0), 0);
        assert_eq!(tree.len(), 1);
        assert!(!tree[0].is_folder());
    }

    #[test]
    fn the_shape_changes_only_when_the_menu_does() {
        let one = vec![leaf("File")];
        let mut two = one.clone();
        if let MenuEntry::Item { action, .. } = &mut two[0] {
            *action = Some("app.quit".into());
        }

        assert_eq!(shape(&one), shape(&one.clone()));
        assert_ne!(shape(&one), shape(&two));
    }
}
