//! The `StatusNotifierWatcher` implementation.
//!
//! Applications register themselves here; this owns the name
//! `org.kde.StatusNotifierWatcher` and answers the interface the tray items
//! expect.
//!
//! # Why this is event-driven
//!
//! The obvious shape is a timer: every so often, read every item's properties
//! and republish. That is what this used to do, and it cost six D-Bus round
//! trips plus a full `IconPixmap` decode per item every 700 ms — forever, on an
//! idle desktop, for icons that had not changed.
//!
//! Instead, one match rule on the bus receives `PropertiesChanged` for every
//! item, and an item is re-read only when it says it changed. A click and a
//! 30-second safety net are the only other things that wake the loop, so an
//! idle desktop costs nothing beyond that one timer. The safety net exists
//! because not every implementation emits `PropertiesChanged` reliably.
//!
//! Two bus situations are handled:
//!
//! * **Owned** — nobody else has `org.kde.StatusNotifierWatcher`, so this owns
//!   it and registrations arrive as method calls.
//! * **Secondary** — a shell (GNOME, usually, when Maverick runs nested) already
//!   owns the name. The watcher supports several hosts, so this registers as
//!   one, reads the item list, and watches registration traffic for the senders
//!   that path-only registrations lose.
//!
//! Everything below runs on the tray thread. The WM sees only
//! [`TrayHost::snapshot`] and [`TrayHost::click`], neither of which blocks.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use super::{TrayClick, TrayItem};
use crate::appmenu::MenuEntry;

/// The interface every tray item implements.
const IFACE: &str = "org.kde.StatusNotifierItem";

/// How long before every item is re-read regardless of signals.
///
/// Only a safety net: an implementation that never emits `PropertiesChanged`
/// would otherwise leave a stale icon on screen forever.
const RECONCILE: Duration = Duration::from_secs(30);

/// One thing that happened. Everything the tray reacts to, including the WM's
/// own clicks, arrives on a single channel so the loop has one source.
enum Event {
    /// An item announced itself. Only ever sent in owned mode.
    Registered(String),
    /// `PropertiesChanged` arrived for this item id.
    Changed(String),
    /// A bus name left, so anything it published is gone.
    OwnerGone(String),
    Click {
        id: String,
        click: TrayClick,
        x: i32,
        y: i32,
    },
    /// Activate one item of a fetched `com.canonical.dbusmenu` menu.
    MenuActivate { id: String, item_id: i32 },
    /// The safety net fired.
    Reconcile,
}

/// What the tray thread and the WM share.
#[derive(Default)]
struct Shared {
    items: Vec<TrayItem>,
    /// Incremented whenever the item list changes, so the bar can skip a
    /// repaint when nothing moved.
    generation: AtomicU64,
    /// A context menu fetched from DBusMenu, waiting for the bar.
    menu: Option<(String, Vec<MenuEntry>)>,
    menu_generation: AtomicU64,
}

impl Shared {
    fn publish(&mut self, items: Vec<TrayItem>) {
        if self.items.len() != items.len()
            || self
                .items
                .iter()
                .zip(&items)
                .any(|(before, after)| !same(before, after))
        {
            self.generation.fetch_add(1, Ordering::Relaxed);
        }
        self.items = items;
    }

    fn take(&mut self, id: &str) {
        let before = self.items.len();
        self.items.retain(|item| item.id != id);
        if self.items.len() != before {
            self.generation.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn publish_menu(&mut self, id: String, entries: Vec<MenuEntry>) {
        self.menu = Some((id, entries));
        self.menu_generation.fetch_add(1, Ordering::Relaxed);
    }

    fn take_menu(&mut self) -> Option<(String, Vec<MenuEntry>)> {
        self.menu.take()
    }
}

/// Whether two readings describe the same icon.
///
/// The pixels are compared by pointer, not by content: [`TrayState::pixmap`]
/// hands out the same `Arc` for identical bytes, so a shared allocation is
/// exactly "the content did not change". Comparing only the dimensions — which
/// an earlier version did — meant an icon that redrew itself at the same size,
/// such as a battery emptying, never reached the screen.
fn same(before: &TrayItem, after: &TrayItem) -> bool {
    before.id == after.id
        && before.title == after.title
        && before.icon_name == after.icon_name
        && before.icon_theme_path == after.icon_theme_path
        && before.menu_path == after.menu_path
        && before.needs_attention == after.needs_attention
        && match (&before.icon_pixels, &after.icon_pixels) {
            (None, None) => true,
            (Some((bw, bh, bp)), Some((aw, ah, ap))) => bw == aw && bh == ah && Arc::ptr_eq(bp, ap),
            _ => false,
        }
}

#[derive(Clone)]
pub struct TrayHost {
    shared: Arc<Mutex<Shared>>,
    /// Clicks go straight into the tray thread's queue. Sending never blocks:
    /// the channel is unbounded, and a click the thread cannot process yet is
    /// worth queuing anyway.
    events: UnboundedSender<Event>,
}

impl TrayHost {
    /// Own the watcher name, or attach to the one that already exists. Never
    /// blocks and never fails: the connection is established on the tray
    /// thread, and a tray that cannot start is an empty tray, not a broken
    /// session.
    pub fn start() -> Result<Self> {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (events, receiver) = mpsc::unbounded_channel();
        let thread_shared = Arc::clone(&shared);
        let thread_events = events.clone();

        std::thread::Builder::new()
            .name("maverick-tray".into())
            .spawn(move || {
                if let Err(err) = run(thread_shared, thread_events, receiver) {
                    tracing::warn!(%err, "system tray unavailable");
                }
            })
            .map_err(|err| {
                tracing::warn!(%err, "cannot spawn the tray thread; the tray stays empty");
                err
            })
            .ok();

        Ok(Self { shared, events })
    }

    pub fn snapshot(&self) -> Vec<TrayItem> {
        self.shared
            .lock()
            .map(|shared| shared.items.clone())
            .unwrap_or_default()
    }

    /// Generation counter, so the bar can repaint only on change.
    pub fn generation(&self) -> u64 {
        self.shared
            .lock()
            .map(|shared| shared.generation.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    pub fn click(&self, index: usize, click: TrayClick, x: i32, y: i32) {
        let id = self
            .shared
            .lock()
            .ok()
            .and_then(|shared| shared.items.get(index).map(|item| item.id.clone()));

        if let Some(id) = id {
            tracing::debug!(%id, ?click, x, y, "tray SNI click");
            let _ = self.events.send(Event::Click { id, click, x, y });
        }
    }

    /// Take a DBusMenu tree fetched for the last context-menu click.
    pub fn take_menu(&self) -> Option<(String, Vec<MenuEntry>)> {
        self.shared.lock().ok()?.take_menu()
    }

    /// Deliver a click to one DBusMenu item.
    pub fn menu_event(&self, id: &str, item_id: i32) {
        let _ = self.events.send(Event::MenuActivate {
            id: id.to_string(),
            item_id,
        });
    }
}

fn run(
    shared: Arc<Mutex<Shared>>,
    events: UnboundedSender<Event>,
    receiver: UnboundedReceiver<Event>,
) -> Result<()> {
    // zbus runs on tokio, so the thread gets a tokio runtime rather than a
    // private executor. Current-thread is enough: the tray has one job.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the tray runtime")?;

    runtime.block_on(drive(shared, events, receiver))
}

async fn drive(
    shared: Arc<Mutex<Shared>>,
    events: UnboundedSender<Event>,
    mut receiver: UnboundedReceiver<Event>,
) -> Result<()> {
    let mut state = TrayState::default();
    loop {
        let takeover = match own_watcher(Arc::clone(&shared), events.clone()).await {
            Ok(connection) => {
                tracing::info!("system tray watcher running");
                spawn_event_sources(&events);
                serve(&connection, &shared, &mut state, &mut receiver, None).await
            }
            Err(err) => {
                tracing::info!(
                    %err,
                    "another StatusNotifierWatcher owns the name; attaching as a host"
                );
                let connection = zbus::connection::Builder::session()
                    .method_timeout(Duration::from_secs(2))
                    .build()
                    .await
                    .context("cannot connect to the session bus")?;

                let watcher = StatusNotifierWatcherProxy::new(&connection)
                    .await
                    .context("cannot reach the existing StatusNotifierWatcher")?;

                let host = connection
                    .unique_name()
                    .map(|name| name.as_str().to_string())
                    .unwrap_or_else(|| "maverick".to_string());
                if let Err(err) = watcher.register_status_notifier_host(&host).await {
                    tracing::debug!(%err, "cannot register as a StatusNotifier host");
                }

                spawn_event_sources(&events);
                spawn_registration_monitor(events.clone());

                tracing::info!("system tray attached to the existing watcher");
                serve(
                    &connection,
                    &shared,
                    &mut state,
                    &mut receiver,
                    Some(watcher),
                )
                .await
            }
        };

        if !takeover {
            return Ok(());
        }

        // The other watcher left. Try to take the name over on the next pass;
        // the item cache stays, so icons do not blink while ownership moves.
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Start the bus subscriptions and the safety-net timer.
///
/// Each stream runs in its own task with its own connection: a `MessageStream`
/// borrows the connection it came from, so giving each task an owned one keeps
/// the streams free of lifetimes and lets them be driven concurrently.
fn spawn_event_sources(events: &UnboundedSender<Event>) {
    // Item properties changed. This is what replaces polling.
    let property_events = events.clone();
    tokio::spawn(async move {
        let Ok(connection) = zbus::Connection::session().await else {
            tracing::debug!("cannot open the property subscription connection");
            return;
        };
        let Ok(rule) = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.DBus.Properties")
            .member("PropertiesChanged")
            .build()
        else {
            tracing::debug!("cannot build the property change rule");
            return;
        };
        let Ok(mut stream) = zbus::MessageStream::for_match_rule(rule, &connection, None).await
        else {
            tracing::debug!("cannot subscribe to item property changes");
            return;
        };

        while let Some(Ok(message)) = stream.next().await {
            // Every property change on the bus arrives on this rule, so the
            // interface is checked before the item is re-read.
            let interface = message
                .body()
                .deserialize::<(String, HashMap<String, zbus::OwnedVariant>, Vec<String>)>()
                .map(|(interface, _, _)| interface)
                .unwrap_or_default();
            if interface != IFACE {
                continue;
            }

            // `header()` builds a value tied to the message, so it is bound
            // before its fields are read.
            let header = message.header();
            let (Some(sender), Some(path)) = (header.sender(), header.path()) else {
                continue;
            };

            let _ = property_events.send(Event::Changed(format!("{sender}{path}")));
        }
    });

    // A bus name left: drop everything it published.
    let owner_events = events.clone();
    tokio::spawn(async move {
        let Ok(connection) = zbus::Connection::session().await else {
            return;
        };
        let Ok(dbus) = zbus::fdo::DBusProxy::new(&connection).await else {
            return;
        };
        let Ok(mut stream) = dbus.receive_name_owner_changed().await else {
            return;
        };

        while let Some(signal) = stream.next().await {
            let Ok(args) = signal.args() else { continue };

            // `Optional` is D-Bus's stand-in for null: a name that went away
            // arrives as none, and the signal itself fills that in.
            if args.new_owner().is_some() {
                continue;
            }

            let _ = owner_events.send(Event::OwnerGone(args.name().to_string()));
        }
    });

    // The safety net.
    let tick_events = events.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(RECONCILE);
        // The first tick completes immediately; the reconcile at startup makes
        // that one redundant.
        ticker.tick().await;
        loop {
            ticker.tick().await;
            if tick_events.send(Event::Reconcile).is_err() {
                return;
            }
        }
    });
}

/// Own `org.kde.StatusNotifierWatcher` and serve the interface.
async fn own_watcher(
    shared: Arc<Mutex<Shared>>,
    events: UnboundedSender<Event>,
) -> Result<zbus::Connection> {
    let watcher = Watcher {
        shared: Arc::clone(&shared),
        events,
    };

    zbus::connection::Builder::session()
        .name("org.kde.StatusNotifierWatcher")
        .serve_at("/StatusNotifierWatcher", watcher)
        .build()
        .await
        .context("cannot own org.kde.StatusNotifierWatcher")
}

/// In secondary mode, watch registration calls for the sender that a path-only
/// registration loses.
fn spawn_registration_monitor(events: UnboundedSender<Event>) {
    tokio::spawn(async move {
        let Ok(connection) = zbus::Connection::session().await else {
            tracing::debug!("cannot open the tray monitor connection");
            return;
        };
        let Ok(rule) = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::MethodCall)
            .interface("org.kde.StatusNotifierWatcher")
            .member("RegisterStatusNotifierItem")
            .path("/StatusNotifierWatcher")
            .build()
        else {
            tracing::debug!("cannot build the tray monitor rule");
            return;
        };
        let Ok(monitor) = zbus::fdo::MonitoringProxy::new(&connection).await else {
            tracing::debug!("cannot open the monitoring interface");
            return;
        };
        if let Err(err) = monitor.become_monitor(&[rule], 0).await {
            tracing::debug!(%err, "cannot become a bus monitor for tray registration");
            return;
        }

        tracing::debug!("tray registration monitor running");
        let mut stream = zbus::MessageStream::from(connection);
        while let Some(Ok(message)) = stream.next().await {
            let header = message.header();
            let Some(sender) = header.sender().map(ToString::to_string) else {
                continue;
            };
            let Ok(argument) = message.body().deserialize::<String>() else {
                continue;
            };
            // A path-only registration carries no service name; the sender is
            // the service.
            let id = if argument.starts_with('/') {
                format!("{sender}{argument}")
            } else {
                normalize_id(argument)
            };
            let _ = events.send(Event::Registered(id));
        }
    });
}

/// A decoded icon, kept so an unchanged one costs nothing.
///
/// The hash is of the raw bytes the item sent; the pixels are the result of
/// decoding them. An icon whose hash matches is handed back as the same `Arc`,
/// which is what lets the bar compare two readings in one instruction.
struct CachedPixmap {
    hash: u64,
    width: u32,
    height: u32,
    pixels: Arc<[u8]>,
}

/// State the tray thread keeps between events.
///
/// Both maps cache the *bus*, not the screen: the proxy keeps the destination
/// and path validation it already did, and the pixmap map keeps the decoded
/// bytes so an unchanged icon costs neither an allocation nor a per-pixel
/// premultiply.
#[derive(Default)]
struct TrayState {
    proxies: HashMap<String, zbus::Proxy<'static>>,
    pixmaps: HashMap<String, CachedPixmap>,
    /// Path-only registrations resolved to their owning bus name.
    resolved: HashMap<String, String>,
    /// Every id an item has announced, whether or not it could be read.
    ///
    /// An item often registers before its object is ready to be introspected,
    /// so the first read can fail. Keeping the announcement means the reconcile
    /// retries it; deriving the retry list from what is on screen would lose
    /// that item forever.
    announced: Vec<String>,
}

impl TrayState {
    async fn proxy(
        &mut self,
        connection: &zbus::Connection,
        id: &str,
    ) -> Result<zbus::Proxy<'static>> {
        if let Some(proxy) = self.proxies.get(id) {
            return Ok(proxy.clone());
        }

        let (service, path) = split_id(id);
        let proxy = zbus::Proxy::new(
            connection,
            service.to_string(),
            path.to_string(),
            IFACE.to_string(),
        )
        .await
        .with_context(|| format!("cannot reach {id}"))?;

        self.proxies.insert(id.to_string(), proxy.clone());
        Ok(proxy)
    }

    fn announce(&mut self, id: &str) {
        if !self.announced.iter().any(|known| known == id) {
            self.announced.push(id.to_string());
        }
    }

    fn forget(&mut self, id: &str) {
        self.proxies.remove(id);
        self.pixmaps.remove(id);
        self.announced.retain(|known| known != id);
    }

    /// Read one item. One `GetAll` round trip, not six `Get` calls.
    async fn read(&mut self, connection: &zbus::Connection, id: &str) -> Result<TrayItem> {
        let _proxy = self.proxy(connection, id).await?;
        let (service, path) = split_id(id);
        let properties_proxy =
            zbus::Proxy::new(connection, service, path, "org.freedesktop.DBus.Properties").await?;

        let reply = properties_proxy.call_method("GetAll", &(IFACE,)).await?;
        let properties: HashMap<String, zbus::OwnedVariant> = reply
            .body()
            .deserialize()
            .context("cannot decode the item's properties")?;

        let title = text(&properties, "Title").unwrap_or_default();
        let icon_name = text(&properties, "IconName").unwrap_or_default();
        let icon_theme_path = text(&properties, "IconThemePath").unwrap_or_default();
        let menu_path = object_path(&properties, "Menu").unwrap_or_default();
        let status = text(&properties, "Status").unwrap_or_else(|| "Active".to_string());
        let item_id = text(&properties, "Id").unwrap_or_else(|| split_id(id).0.to_string());

        let icon_pixels = properties
            .get("IconPixmap")
            .and_then(|value| self.pixmap(id, value));

        Ok(TrayItem {
            id: id.to_string(),
            title: if title.is_empty() { item_id } else { title },
            icon_name,
            icon_theme_path,
            menu_path,
            icon_pixels,
            needs_attention: status.eq_ignore_ascii_case("NeedsAttention"),
        })
    }

    /// Decode `a(iiay)` into premultiplied RGBA, reusing the previous result
    /// when the bytes are unchanged.
    fn pixmap(&mut self, id: &str, value: &zbus::OwnedVariant) -> Option<(u32, u32, Arc<[u8]>)> {
        let array = value.downcast_ref::<zbus::Array>().ok()?;

        // Find the largest entry, which is the sharpest one on offer.
        let mut best: Option<(u32, u32, u64)> = None;
        for entry in array.iter() {
            let Ok(structure) = entry.downcast_ref::<zbus::Structure>() else {
                continue;
            };
            let fields = structure.fields();

            let (Some(width), Some(height), Some(bytes)) = (
                fields
                    .first()
                    .and_then(|field| i32::try_from(field.clone()).ok()),
                fields
                    .get(1)
                    .and_then(|field| i32::try_from(field.clone()).ok()),
                fields
                    .get(2)
                    .and_then(|field| field.downcast_ref::<zbus::Array>().ok()),
            ) else {
                continue;
            };

            let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
                continue;
            };
            if width == 0 || height == 0 {
                continue;
            }

            let hash = fnv(&bytes);
            if best.as_ref().is_none_or(|(seen_width, seen_height, _)| {
                width * height > seen_width * seen_height
            }) {
                best = Some((width, height, hash));
            }
        }

        let (width, height, hash) = best?;

        // The same bytes and the same size: hand back the allocation the bar is
        // already holding, so `same` compares in one instruction and the
        // per-pixel work is skipped entirely.
        if let Some(cached) = self.pixmaps.get(id)
            && cached.hash == hash
            && cached.width == width
            && cached.height == height
        {
            return Some((width, height, Arc::clone(&cached.pixels)));
        }

        let pixels = Arc::from(decode(&array, width, height)?);
        self.pixmaps.insert(
            id.to_string(),
            CachedPixmap {
                hash,
                width,
                height,
                pixels: Arc::clone(&pixels),
            },
        );
        Some((width, height, pixels))
    }
}

/// A string property.
fn text(properties: &HashMap<String, zbus::OwnedVariant>, key: &str) -> Option<String> {
    String::try_from(properties.get(key)?.try_clone().ok()?).ok()
}

fn object_path(properties: &HashMap<String, zbus::OwnedVariant>, key: &str) -> Option<String> {
    let value = properties.get(key)?.try_clone().ok()?;
    let path = zbus::OwnedObjectPath::try_from(value).ok()?;
    let path = path.to_string();
    (!path.is_empty() && path != "/").then_some(path)
}

/// FNV-1a over the raw bytes of a pixmap entry.
///
/// Cheap enough to run on every change: one exclusive-or and one multiply per
/// byte, against three integer divisions per pixel for the decode it guards.
fn fnv(bytes: &zbus::Array) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for pixel in bytes.iter() {
        let Ok(byte) = pixel.downcast_ref::<u8>() else {
            continue;
        };
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Turn the entry sized `width` by `height` into premultiplied RGBA.
fn decode(array: &zbus::Array, width: u32, height: u32) -> Option<Vec<u8>> {
    let needed = (width * height * 4) as usize;

    for entry in array.iter() {
        let structure = entry.downcast_ref::<zbus::Structure>().ok()?;
        let fields = structure.fields();

        let entry_width = fields
            .first()
            .and_then(|field| i32::try_from(field.clone()).ok())?;
        let entry_height = fields
            .get(1)
            .and_then(|field| i32::try_from(field.clone()).ok())?;
        if entry_width != width as i32 || entry_height != height as i32 {
            continue;
        }

        let bytes = fields.get(2)?.downcast_ref::<zbus::Array>().ok()?;
        let mut argb = Vec::with_capacity(needed);
        for pixel in bytes.iter() {
            argb.push(pixel.downcast_ref::<u8>().ok()?);
        }
        if argb.len() < needed {
            return None;
        }

        // SNI sends ARGB in network byte order: A R G B.
        let mut premultiplied = Vec::with_capacity(needed);
        for px in argb.chunks_exact(4) {
            let (a, r, g, b) = (px[0], px[1], px[2], px[3]);
            premultiplied.push(((u32::from(r) * u32::from(a)) / 255) as u8);
            premultiplied.push(((u32::from(g) * u32::from(a)) / 255) as u8);
            premultiplied.push(((u32::from(b) * u32::from(a)) / 255) as u8);
            premultiplied.push(a);
        }

        return Some(premultiplied);
    }

    None
}

/// The event loop. Everything the tray does arrives here.
async fn serve<'a>(
    connection: &'a zbus::Connection,
    shared: &Arc<Mutex<Shared>>,
    state: &mut TrayState,
    events: &mut UnboundedReceiver<Event>,
    watcher: Option<StatusNotifierWatcherProxy<'a>>,
) -> bool {
    // The opening read, so the tray is populated before the first event.
    if let Some(watcher) = &watcher {
        let ids = watcher_ids(connection, watcher, state).await;
        reconcile(connection, shared, state, ids).await;
    }

    while let Some(event) = events.recv().await {
        match event {
            Event::Registered(id) => {
                // Recorded first: a read that fails now still has to be retried
                // by the next reconcile.
                state.announce(&id);
                read_and_publish(connection, shared, state, id).await;
            }
            Event::Changed(id) => {
                state.announce(&id);
                read_and_publish(connection, shared, state, id).await;
            }
            Event::OwnerGone(name) => {
                if name == "org.kde.StatusNotifierWatcher" && watcher.is_some() {
                    tracing::info!("the other StatusNotifierWatcher left; taking over");
                    return true;
                }
                // A name is a prefix of an id only up to the slash, so
                // `:1.42` does not take `:1.420`'s icon with it.
                let prefix = format!("{name}/");
                let gone: Vec<String> = state
                    .announced
                    .iter()
                    .filter(|id| id.starts_with(&prefix))
                    .cloned()
                    .collect();
                for id in &gone {
                    state.forget(id);
                }
                if let Ok(mut shared) = shared.lock() {
                    for id in &gone {
                        shared.take(id);
                    }
                }
            }
            Event::Click { id, click, x, y } => {
                if matches!(click, TrayClick::ContextMenu) {
                    if open_dbus_menu(connection, shared, &id).await {
                        continue;
                    }
                    if let Ok(mut shared) = shared.lock() {
                        shared.publish_menu(id.clone(), Vec::new());
                    }
                }
                if let Err(err) = call_item(connection, &id, click, x, y).await {
                    tracing::debug!(%err, id, "tray click not delivered");
                }
            }
            Event::MenuActivate { id, item_id } => {
                if let Err(err) = call_menu_event(connection, &id, item_id).await {
                    tracing::debug!(%err, id, "tray menu item not delivered");
                }
            }
            Event::Reconcile => {
                let ids = match &watcher {
                    // Secondary: the watcher knows the full list, including any
                    // item whose registration we missed entirely.
                    Some(watcher) => watcher_ids(connection, watcher, state).await,
                    // Owned: nothing else knows the list, so retry everything
                    // that announced itself, read or not.
                    None => state.announced.clone(),
                };
                reconcile(connection, shared, state, ids).await;
            }
        }
    }

    false
}

/// Ask the watcher which items exist, resolving the path-only ones.
async fn watcher_ids(
    connection: &zbus::Connection,
    watcher: &StatusNotifierWatcherProxy<'_>,
    state: &mut TrayState,
) -> Vec<String> {
    let Ok(raw) = watcher.registered_status_notifier_items().await else {
        tracing::debug!("cannot read the tray item list");
        return Vec::new();
    };

    let mut ids = Vec::with_capacity(raw.len());
    for entry in raw {
        if !entry.starts_with('/') {
            ids.push(normalize_id(entry));
            continue;
        }
        if let Some(known) = state.resolved.get(&entry) {
            ids.push(format!("{known}{entry}"));
            continue;
        }
        // Path-only: the watcher's list drops the sender, so ask the bus.
        if let Some(service) = resolve_path(connection, &entry).await {
            state.resolved.insert(entry.clone(), service.clone());
            ids.push(format!("{service}{entry}"));
        }
    }

    ids
}

/// Find the unique bus name that owns a `StatusNotifierItem` at `path`.
///
/// Only unique names are asked: a well-known name would auto-start every
/// service on the bus, which is the hang this avoids.
async fn resolve_path(connection: &zbus::Connection, path: &str) -> Option<String> {
    let dbus = zbus::fdo::DBusProxy::new(connection).await.ok()?;
    let mut names: Vec<String> = dbus
        .list_names()
        .await
        .ok()?
        .into_iter()
        .map(|name| name.to_string())
        .filter(|name| name.starts_with(':'))
        .collect();

    names.sort_by_key(|name| unique_number(name));

    for name in names.into_iter().rev().take(16) {
        if connection
            .call_method(
                Some(name.as_str()),
                path,
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &(IFACE, "Id"),
            )
            .await
            .is_ok()
        {
            return Some(name);
        }
    }

    None
}

/// Re-read the given ids and publish the result.
async fn reconcile(
    connection: &zbus::Connection,
    shared: &Arc<Mutex<Shared>>,
    state: &mut TrayState,
    ids: Vec<String>,
) {
    let mut items = Vec::with_capacity(ids.len());
    for id in ids {
        match state.read(connection, &id).await {
            Ok(item) => items.push(item),
            // A vanished item is dropped, which is what an unregistered tray
            // icon looks like from here.
            Err(err) => {
                tracing::debug!(%err, id, "tray item went away");
                state.forget(&id);
            }
        }
    }

    if let Ok(mut shared) = shared.lock() {
        shared.publish(items);
    }
}

/// Read one item and merge it into what is on screen.
async fn read_and_publish(
    connection: &zbus::Connection,
    shared: &Arc<Mutex<Shared>>,
    state: &mut TrayState,
    id: String,
) {
    let item = match state.read(connection, &id).await {
        Ok(item) => item,
        Err(err) => {
            tracing::debug!(%err, id, "cannot read a tray item");
            return;
        }
    };

    if let Ok(mut shared) = shared.lock() {
        let mut items = shared.items.clone();
        items.retain(|existing| existing.id != item.id);
        items.push(item);
        shared.publish(items);
    }
}

async fn open_dbus_menu(
    connection: &zbus::Connection,
    shared: &Arc<Mutex<Shared>>,
    id: &str,
) -> bool {
    let menu_path = shared.lock().ok().and_then(|shared| {
        shared
            .items
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.menu_path.clone())
    });
    let Some(menu_path) = menu_path.filter(|path| !path.is_empty()) else {
        return false;
    };

    match fetch_dbus_menu(connection, id, &menu_path).await {
        Ok(entries) => {
            tracing::debug!(id, count = entries.len(), "tray DBusMenu layout");
            if let Ok(mut shared) = shared.lock() {
                shared.publish_menu(id.to_string(), entries);
            }
            true
        }
        Err(err) => {
            tracing::debug!(%err, id, "cannot read the tray item's DBusMenu");
            false
        }
    }
}

async fn fetch_dbus_menu(
    connection: &zbus::Connection,
    id: &str,
    menu_path: &str,
) -> Result<Vec<MenuEntry>> {
    let (service, _) = split_id(id);
    let proxy = zbus::Proxy::new(connection, service, menu_path, "com.canonical.dbusmenu").await?;
    let reply = proxy
        .call_method("GetLayout", &(0i32, -1i32, &[] as &[&str]))
        .await?;
    let (_revision, layout): (u32, DbusLayout) = reply.body().deserialize()?;
    Ok(layout
        .2
        .iter()
        .filter_map(dbus_menu_entry)
        .collect::<Vec<_>>())
}

type DbusLayout = (
    i32,
    HashMap<String, zbus::OwnedVariant>,
    Vec<zbus::OwnedVariant>,
);

fn dbus_menu_entry(value: &zbus::OwnedVariant) -> Option<MenuEntry> {
    let structure = zbus::Structure::try_from(value.try_clone().ok()?).ok()?;
    let fields = structure.fields();
    let id = fields.first().and_then(|value| i32::try_from(value).ok())?;
    let properties = fields
        .get(1)
        .and_then(|value| HashMap::<String, zbus::OwnedVariant>::try_from(value.clone()).ok())
        .unwrap_or_default();
    let children = fields
        .get(2)
        .and_then(|value| Vec::<zbus::OwnedVariant>::try_from(value.clone()).ok())
        .unwrap_or_default();

    let kind = text_property(&properties, "type").unwrap_or_default();
    if kind == "separator" {
        return Some(MenuEntry::Separator);
    }
    if property_false(&properties, "visible") {
        return None;
    }

    let label = text_property(&properties, "label").unwrap_or_default();
    let children: Vec<MenuEntry> = children.iter().filter_map(dbus_menu_entry).collect();
    let (label, mnemonic) = crate::appmenu::label_and_mnemonic(&label);

    Some(MenuEntry::Item {
        label,
        mnemonic,
        action: children.is_empty().then(|| id.to_string()),
        target: None,
        submenu: children,
    })
}

fn text_property(properties: &HashMap<String, zbus::OwnedVariant>, key: &str) -> Option<String> {
    String::try_from(properties.get(key)?.try_clone().ok()?).ok()
}

fn property_false(properties: &HashMap<String, zbus::OwnedVariant>, key: &str) -> bool {
    properties
        .get(key)
        .and_then(|value| bool::try_from(value.try_clone().ok()?).ok())
        == Some(false)
}

async fn call_menu_event(connection: &zbus::Connection, id: &str, item_id: i32) -> Result<()> {
    let (service, path) = split_id(id);
    let menu_path = {
        let proxy = zbus::Proxy::new(connection, service, path, IFACE).await?;
        proxy
            .get_property::<zbus::OwnedObjectPath>("Menu")
            .await
            .ok()
            .map(|path| path.to_string())
    };
    let Some(menu_path) = menu_path else {
        return Ok(());
    };

    let proxy = zbus::Proxy::new(connection, service, menu_path, "com.canonical.dbusmenu").await?;
    let data = zbus::Variant::from(0i32);
    let _ = proxy
        .call_method("Event", &(item_id, "clicked", data, 0u32))
        .await;
    Ok(())
}

async fn call_item(
    connection: &zbus::Connection,
    id: &str,
    click: TrayClick,
    x: i32,
    y: i32,
) -> Result<()> {
    let (service, path) = split_id(id);
    let proxy = zbus::Proxy::new(connection, service, path, IFACE).await?;

    match click {
        TrayClick::Activate => {
            let _ = proxy.call_method("Activate", &(x, y)).await;
        }
        TrayClick::SecondaryActivate => {
            let _ = proxy.call_method("SecondaryActivate", &(x, y)).await;
        }
        TrayClick::ContextMenu => {
            let _ = proxy.call_method("ContextMenu", &(x, y)).await;
        }
        TrayClick::Scroll { delta, horizontal } => {
            let orientation = if horizontal { "horizontal" } else { "vertical" };
            let _ = proxy.call_method("Scroll", &(delta, orientation)).await;
        }
    }

    Ok(())
}

/// Item ids are `<bus name><path>`; the path starts at the first `/`.
fn split_id(id: &str) -> (&str, &str) {
    match id.find('/') {
        Some(at) => (&id[..at], &id[at..]),
        None => (id, "/StatusNotifierItem"),
    }
}

fn normalize_id(id: String) -> String {
    if id.contains('/') {
        id
    } else {
        format!("{id}/StatusNotifierItem")
    }
}

/// Numeric part of a unique bus name, for sorting `:1.99` before `:1.100`.
fn unique_number(name: &str) -> u64 {
    name.rsplit('.')
        .next()
        .and_then(|part| part.parse().ok())
        .unwrap_or(0)
}

struct Watcher {
    shared: Arc<Mutex<Shared>>,
    /// Registrations are handed to the loop rather than read here: the loop
    /// owns the caches, and an interface method must not wait on the bus.
    events: UnboundedSender<Event>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    /// An item announcing itself. `service` is either a bus name, a path, or
    /// both concatenated, depending on the toolkit.
    fn register_status_notifier_item(
        &self,
        service: String,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        // The spec is not followed uniformly: KDE sends a bus name, Ayatana
        // sends a path, Electron sends both. Normalise to `<bus><path>`.
        let id = if service.starts_with('/') {
            let sender = header
                .sender()
                .map(|name| name.to_string())
                .unwrap_or_default();
            format!("{sender}{service}")
        } else if let Some(at) = service.find('/') {
            format!("{}{}", &service[..at], &service[at..])
        } else {
            format!("{service}/StatusNotifierItem")
        };

        tracing::info!(id, "tray item registered");
        let _ = self.events.send(Event::Registered(id));
        Ok(())
    }

    /// Some items register a host instead; nothing needs to happen, because we
    /// are the host.
    fn register_status_notifier_host(&self, _service: String) {}

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.shared
            .lock()
            .map(|shared| shared.items.iter().map(|item| item.id.clone()).collect())
            .unwrap_or_default()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }
}

#[zbus::proxy(
    interface = "org.kde.StatusNotifierWatcher",
    default_service = "org.kde.StatusNotifierWatcher",
    default_path = "/StatusNotifierWatcher"
)]
trait StatusNotifierWatcher {
    fn register_status_notifier_host(&self, service: &str) -> zbus::Result<()>;

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> zbus::Result<Vec<String>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(title: &str, pixels: Option<(u32, u32, Arc<[u8]>)>) -> TrayItem {
        TrayItem {
            id: "org.example/StatusNotifierItem".into(),
            title: title.into(),
            icon_name: String::new(),
            icon_theme_path: String::new(),
            menu_path: String::new(),
            icon_pixels: pixels,
            needs_attention: false,
        }
    }

    /// An icon that redraws itself at the same size has to reach the screen.
    ///
    /// Comparing dimensions only — which is what this did before — meant a
    /// battery emptying or a transfer progressing never repainted.
    #[test]
    fn changed_pixels_are_a_change_even_at_the_same_size() {
        let before = item("battery", Some((2, 2, Arc::from(vec![0u8; 16]))));
        let after = item("battery", Some((2, 2, Arc::from(vec![255u8; 16]))));

        assert!(!same(&before, &after));
    }

    /// The decoder hands back the same allocation for unchanged bytes, so the
    /// comparison above does not re-decode to decide.
    #[test]
    fn identical_pixels_are_not_a_change() {
        let pixels: Arc<[u8]> = Arc::from(vec![7u8; 16]);
        let before = item("battery", Some((2, 2, Arc::clone(&pixels))));
        let after = item("battery", Some((2, 2, Arc::clone(&pixels))));

        assert!(same(&before, &after));
    }

    #[test]
    fn a_title_change_is_a_change() {
        assert!(!same(&item("one", None), &item("two", None)));
    }

    #[test]
    fn ids_split_at_the_first_slash() {
        assert_eq!(
            split_id(":1.42/StatusNotifierItem"),
            (":1.42", "/StatusNotifierItem")
        );
        assert_eq!(split_id(":1.42"), (":1.42", "/StatusNotifierItem"));
    }

    #[test]
    fn a_bare_name_gets_the_default_path() {
        assert_eq!(normalize_id(":1.5".into()), ":1.5/StatusNotifierItem");
        assert_eq!(
            normalize_id(":1.5/org/ayatana/NotificationItem/x".into()),
            ":1.5/org/ayatana/NotificationItem/x"
        );
    }

    /// `:1.99` must sort before `:1.100`, which string order gets wrong.
    #[test]
    fn unique_names_sort_numerically() {
        let mut names = vec![":1.100", ":1.99", ":1.9"];
        names.sort_by_key(|name| unique_number(name));
        assert_eq!(names, vec![":1.9", ":1.99", ":1.100"]);
    }

    /// A departing bus name takes only its own items with it.
    ///
    /// A plain prefix test would match `:1.420` against `:1.42` and delete an
    /// icon belonging to an application that is still running.
    #[test]
    fn an_owner_leaving_matches_only_up_to_the_slash() {
        let owners = [":1.42/StatusNotifierItem", ":1.420/StatusNotifierItem"];
        let name = ":1.42";
        let prefix = format!("{name}/");

        let gone: Vec<&str> = owners
            .iter()
            .copied()
            .filter(|id| id.starts_with(&prefix))
            .collect();

        assert_eq!(gone, vec![":1.42/StatusNotifierItem"]);
    }

    /// An announcement is remembered even when the first read fails.
    ///
    /// Items routinely register before their object is introspectable. If the
    /// retry list were derived from what is on screen instead, the failed read
    /// would leave the item out of it and the icon would never appear — which
    /// is what owned mode used to do while secondary mode recovered.
    #[test]
    fn an_announcement_survives_a_failed_read() {
        let mut state = TrayState::default();
        state.announce(":1.42/StatusNotifierItem");

        // Nothing was published, and the id is still there to be retried.
        assert_eq!(state.announced, vec![":1.42/StatusNotifierItem"]);

        // Announcing twice must not retry twice.
        state.announce(":1.42/StatusNotifierItem");
        assert_eq!(state.announced.len(), 1);
    }

    /// A departing owner clears its announcement, so it is not retried forever.
    #[test]
    fn forgetting_an_owner_stops_the_retry() {
        let mut state = TrayState::default();
        state.announce(":1.42/StatusNotifierItem");
        state.announce(":1.420/StatusNotifierItem");

        let prefix = ":1.42/";
        let gone: Vec<String> = state
            .announced
            .iter()
            .filter(|id| id.starts_with(prefix))
            .cloned()
            .collect();
        for id in &gone {
            state.forget(id);
        }

        assert_eq!(state.announced, vec![":1.420/StatusNotifierItem"]);
    }
}
