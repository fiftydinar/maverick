//! The `StatusNotifierWatcher` implementation.
//!
//! Applications register themselves here; this owns the name
//! `org.kde.StatusNotifierWatcher` and answers the interface the tray items
//! expect. Their properties are polled on a timer by the same thread, because a
//! `PropertiesChanged` subscription per item would be a lot of machinery for a
//! handful of icons that change when the user changes a volume or a network.
//!
//! Everything below runs on the tray thread. The WM sees only
//! [`TrayHost::snapshot`] and [`TrayHost::click`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};

/// How often the item properties are re-read.
const REFRESH: Duration = Duration::from_millis(700);

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct TrayItem {
    /// The bus name the item registered with, which is also its identity.
    pub id: String,
    pub title: String,
    pub icon_name: String,
    /// Private directory Electron/Chromium publishes for `icon_name`.
    pub icon_theme_path: String,
    /// RGBA, premultiplied, decoded from `IconPixmap`.
    pub icon_pixels: Option<(u32, u32, Vec<u8>)>,
    pub needs_attention: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayClick {
    Activate,
    SecondaryActivate,
    ContextMenu,
}

/// What the tray thread and the WM share.
#[derive(Default)]
struct Shared {
    items: Vec<TrayItem>,
    /// Incremented whenever the item list changes, so the bar can skip a
    /// repaint when nothing moved.
    generation: AtomicU64,
    /// Clicks queued by the WM, drained by the tray thread.
    clicks: Mutex<Vec<(String, TrayClick)>>,
}

impl Shared {
    fn publish(&mut self, items: Vec<TrayItem>) {
        if self.items.len() != items.len()
            || self.items.iter().zip(&items).any(|(a, b)| {
                a.id != b.id
                    || a.title != b.title
                    || a.icon_name != b.icon_name
                    || a.icon_theme_path != b.icon_theme_path
                    || a.needs_attention != b.needs_attention
                    || a.icon_pixels.as_ref().map(|(w, h, _)| (*w, *h))
                        != b.icon_pixels.as_ref().map(|(w, h, _)| (*w, *h))
            })
        {
            self.generation.fetch_add(1, Ordering::Relaxed);
        }
        self.items = items;
    }
}

pub struct TrayHost {
    shared: Arc<Mutex<Shared>>,
    /// `None` when the thread could not be spawned, which leaves an empty tray
    /// rather than a failed WM.
    _thread: Option<std::thread::JoinHandle<()>>,
}

impl TrayHost {
    /// Own the watcher name and start polling. Never blocks and never fails:
    /// the connection is established on the tray thread, and a tray that cannot
    /// start is an empty tray, not a broken session.
    pub fn start() -> Result<Self> {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let thread_shared = Arc::clone(&shared);

        let thread = std::thread::Builder::new()
            .name("maverick-tray".into())
            .spawn(move || {
                if let Err(err) = run(thread_shared) {
                    tracing::warn!(%err, "system tray unavailable");
                }
            })
            .map_err(|err| {
                tracing::warn!(%err, "cannot spawn the tray thread; the tray stays empty");
                err
            })
            .ok();

        Ok(Self {
            shared,
            _thread: thread,
        })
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

    pub fn click(&self, index: usize, click: TrayClick) {
        let Ok(shared) = self.shared.lock() else {
            return;
        };

        let Some(id) = shared.items.get(index).map(|item| item.id.clone()) else {
            return;
        };

        let Ok(mut clicks) = shared.clicks.lock() else {
            return;
        };

        clicks.push((id, click));
    }
}

fn run(shared: Arc<Mutex<Shared>>) -> Result<()> {
    zbus::block_on(async move {
        let watcher = Watcher {
            shared: Arc::clone(&shared),
        };

        match zbus::connection::Builder::session()
            .name("org.kde.StatusNotifierWatcher")
            .serve_at("/StatusNotifierWatcher", watcher)
            .build()
            .await
        {
            Ok(connection) => {
                tracing::info!("system tray watcher running");
                run_owned(connection, shared).await;
                Ok(())
            }
            Err(err) => {
                tracing::info!(
                    %err,
                    "another StatusNotifierWatcher owns the name; attaching as a host"
                );
                run_secondary(shared).await
            }
        }
    })
}

async fn run_owned(connection: zbus::Connection, shared: Arc<Mutex<Shared>>) {
    loop {
        // Sleep in small steps so a click is delivered promptly instead of
        // waiting out the whole refresh interval.
        for _ in 0..14 {
            std::thread::sleep(REFRESH / 14);
            deliver_clicks(&connection, &shared).await;
        }

        if let Err(err) = refresh(&connection, &shared).await {
            tracing::debug!(%err, "tray refresh failed");
        }
    }
}

/// Become a second host of an existing watcher.
///
/// A session has one `org.kde.StatusNotifierWatcher`, usually taken by GNOME
/// Shell when Maverick runs nested inside it. The watcher can have several
/// hosts; this one reads the registered item list and polls the items, so the
/// same tray appears in both desktops.
async fn run_secondary(shared: Arc<Mutex<Shared>>) -> Result<()> {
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

    tracing::info!("system tray attached to the existing watcher");
    let mut path_owners = std::collections::HashMap::new();
    // Path-only items that were already registered before Maverick started
    // have no "fresh" name to probe. Scan for them on a separate connection so
    // an unresponsive old service cannot delay the tray loop.
    let (path_request, path_requests) = std::sync::mpsc::channel::<Vec<String>>();
    let (path_found, path_results) = std::sync::mpsc::channel::<(String, String)>();

    // A watcher's item list loses the sender of a path-only registration.
    // Watching the registration call itself recovers it, which is what Electron
    // and Ayatana need.
    let monitor_found = path_found.clone();
    let _ = std::thread::Builder::new()
        .name("maverick-tray-monitor".into())
        .spawn(move || {
            zbus::block_on(async move {
                use futures_util::TryStreamExt;

                let connection = match zbus::Connection::session().await {
                    Ok(connection) => connection,
                    Err(err) => {
                        tracing::debug!(%err, "cannot open the tray monitor connection");
                        return;
                    }
                };
                let rule = match zbus::MatchRule::builder()
                    .msg_type(zbus::message::Type::MethodCall)
                    .interface("org.kde.StatusNotifierWatcher")
                    .member("RegisterStatusNotifierItem")
                    .path("/StatusNotifierWatcher")
                    .build()
                {
                    Ok(rule) => rule,
                    Err(err) => {
                        tracing::debug!(%err, "cannot build the tray monitor rule");
                        return;
                    }
                };
                let monitor = match zbus::fdo::MonitoringProxy::new(&connection).await {
                    Ok(monitor) => monitor,
                    Err(err) => {
                        tracing::debug!(%err, "cannot open the monitoring interface");
                        return;
                    }
                };
                if let Err(err) = monitor.become_monitor(&[rule], 0).await {
                    tracing::debug!(%err, "cannot become a bus monitor for tray registration");
                    return;
                }

                tracing::debug!("tray registration monitor running");
                let mut stream = zbus::MessageStream::from(connection);
                while let Some(message) = stream.try_next().await.ok().flatten() {
                    let Some(sender) = message.header().sender().map(ToString::to_string) else {
                        continue;
                    };
                    let Ok(arg) = message.body().deserialize::<String>() else {
                        continue;
                    };
                    if arg.starts_with('/') {
                        tracing::debug!(path = %arg, service = %sender, "monitor saw a tray path");
                        let _ = monitor_found.send((arg, sender));
                    }
                }
            });
        });

    let _ = std::thread::Builder::new()
        .name("maverick-tray-resolve".into())
        .spawn(move || {
            zbus::block_on(async move {
                let Ok(connection) = zbus::connection::Builder::session()
                    .method_timeout(Duration::from_millis(100))
                    .build()
                    .await
                else {
                    return;
                };
                tracing::debug!("tray path resolver started");
                while let Ok(paths) = path_requests.recv() {
                    tracing::debug!(?paths, "tray resolver batch");
                    let mut names = list_names(&connection).await.unwrap_or_default();
                    names.sort_by_key(|name| unique_number(name));
                    names.reverse();

                    let mut outstanding = paths;
                    for name in names.iter().take(16) {
                        let mut index = 0;
                        while index < outstanding.len() {
                            let path = &outstanding[index];
                            if service_has_item(&connection, name, path).await {
                                let path = outstanding.remove(index);
                                tracing::debug!(
                                    path = %path,
                                    service = %name,
                                    "resolved existing tray item path"
                                );
                                let _ = path_found.send((path, name.clone()));
                            } else {
                                index += 1;
                            }
                        }
                        if outstanding.is_empty() {
                            break;
                        }
                    }
                }
            });
        });
    let mut requested_paths: std::collections::HashSet<String> = std::collections::HashSet::new();

    loop {
        for _ in 0..14 {
            std::thread::sleep(REFRESH / 14);
            deliver_clicks(&connection, &shared).await;
        }

        let raw_ids = match watcher.registered_status_notifier_items().await {
            Ok(ids) => ids,
            Err(err) => {
                tracing::debug!(%err, "cannot read the tray item list");
                continue;
            }
        };
        let mut unresolved = Vec::new();
        for raw in &raw_ids {
            if raw.starts_with('/') && !path_owners.contains_key(raw) {
                unresolved.push(raw.clone());
            }
        }

        let mut background_resolved = false;
        while let Ok((path, service)) = path_results.try_recv() {
            path_owners.insert(path, service);
            background_resolved = true;
        }

        let missing: Vec<String> = unresolved
            .into_iter()
            .filter(|path| !path_owners.contains_key(path) && !requested_paths.contains(path))
            .collect();
        if !missing.is_empty() {
            requested_paths.extend(missing.iter().cloned());
            let _ = path_request.send(missing);
        }

        let ids = tray_ids(&raw_ids, &path_owners);
        if background_resolved || !ids.is_empty() {
            if let Err(err) = refresh_ids(&connection, &shared, ids.clone()).await {
                tracing::debug!(%err, "tray refresh failed");
            }
        }
    }
}

fn tray_ids(
    raw_ids: &[String],
    path_owners: &std::collections::HashMap<String, String>,
) -> Vec<String> {
    let mut ids = Vec::with_capacity(raw_ids.len());
    for raw in raw_ids {
        if raw.starts_with('/') {
            if let Some(service) = path_owners.get(raw) {
                ids.push(format!("{service}{raw}"));
            }
        } else {
            ids.push(normalize_id(raw.clone()));
        }
    }
    ids
}

/// Numeric part of a unique bus name, for sorting `:1.99` before `:1.100`.
fn unique_number(name: &str) -> u64 {
    name.rsplit('.')
        .next()
        .and_then(|part| part.parse().ok())
        .unwrap_or(0)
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

/// Turn the watcher's mixed ids into `<bus name><path>`.
///
/// Ayatana/GTK items register a path only; the watcher's property loses the
/// sender, so those paths are resolved once by asking every bus name whether
/// it owns a StatusNotifierItem at that path.
async fn list_names(connection: &zbus::Connection) -> Option<Vec<String>> {
    let proxy = zbus::fdo::DBusProxy::new(connection).await.ok()?;
    let names = proxy.list_names().await.ok()?;
    Some(
        names
            .into_iter()
            .map(|name| name.to_string())
            // Path-only registrations come from a unique connection name.
            // Scanning well-known names would auto-start every service on the
            // bus, which is exactly the hang this avoids.
            .filter(|name| name.starts_with(':'))
            .collect(),
    )
}

async fn service_has_item(connection: &zbus::Connection, service: &str, path: &str) -> bool {
    connection
        .call_method(
            Some(service),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.kde.StatusNotifierItem", "Id"),
        )
        .await
        .is_ok()
}

fn normalize_id(id: String) -> String {
    if id.contains('/') {
        id
    } else {
        format!("{id}/StatusNotifierItem")
    }
}

/// Pop one click at a time so a slow item cannot stall the others.
async fn deliver_clicks(connection: &zbus::Connection, shared: &Arc<Mutex<Shared>>) {
    loop {
        let next = {
            let Ok(shared) = shared.lock() else { return };
            let Ok(mut clicks) = shared.clicks.lock() else {
                return;
            };
            clicks.pop()
        };

        let Some((id, click)) = next else { return };

        if let Err(err) = call_item(connection, &id, click).await {
            tracing::debug!(%err, id, "tray click not delivered");
        }
    }
}

async fn call_item(connection: &zbus::Connection, id: &str, click: TrayClick) -> Result<()> {
    let (service, path) = split_id(id);
    let proxy = zbus::Proxy::new(connection, service, path, "org.kde.StatusNotifierItem").await?;

    match click {
        TrayClick::Activate => {
            let _ = proxy.call_method("Activate", &(0i32, 0i32)).await;
        }
        TrayClick::SecondaryActivate => {
            let _ = proxy.call_method("SecondaryActivate", &(0i32, 0i32)).await;
        }
        TrayClick::ContextMenu => {
            let _ = proxy.call_method("ContextMenu", &(0i32, 0i32)).await;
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

struct Watcher {
    shared: Arc<Mutex<Shared>>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    /// An item announcing itself. `service` is either a bus name, a path, or
    /// both concatenated, depending on the toolkit.
    async fn register_status_notifier_item(
        &self,
        service: String,
        #[zbus(connection)] connection: &zbus::Connection,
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

        let item = read_item(connection, &id).await.ok();
        if let Ok(mut shared) = self.shared.lock() {
            if let Some(item) = item {
                let mut items = shared.items.clone();
                items.retain(|existing| existing.id != item.id);
                items.push(item);
                shared.publish(items);
            }
        }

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

/// Re-read every item's properties.
async fn refresh(connection: &zbus::Connection, shared: &Arc<Mutex<Shared>>) -> Result<()> {
    let ids: Vec<String> = {
        let Ok(shared) = shared.lock() else {
            return Ok(());
        };
        shared.items.iter().map(|item| item.id.clone()).collect()
    };

    refresh_ids(connection, shared, ids).await
}

async fn refresh_ids(
    connection: &zbus::Connection,
    shared: &Arc<Mutex<Shared>>,
    ids: Vec<String>,
) -> Result<()> {
    let mut items = Vec::with_capacity(ids.len());
    for id in ids {
        match read_item(connection, &id).await {
            Ok(item) => items.push(item),
            // A vanished item is dropped, which is what an unregistered tray
            // icon looks like from here.
            Err(err) => tracing::debug!(%err, id, "tray item went away"),
        }
    }

    if let Ok(mut shared) = shared.lock() {
        shared.publish(items);
    }

    Ok(())
}

async fn read_item(connection: &zbus::Connection, id: &str) -> Result<TrayItem> {
    let (service, path) = split_id(id);

    let proxy = zbus::Proxy::new(connection, service, path, "org.kde.StatusNotifierItem").await?;

    let title: String = proxy
        .get_property("Title")
        .await
        .unwrap_or_else(|_| String::new());

    let icon_name: String = proxy
        .get_property("IconName")
        .await
        .unwrap_or_else(|_| String::new());

    let icon_theme_path: String = proxy
        .get_property("IconThemePath")
        .await
        .unwrap_or_else(|_| String::new());

    let status: String = proxy
        .get_property("Status")
        .await
        .unwrap_or_else(|_| "Active".to_string());

    let item_id: String = proxy
        .get_property("Id")
        .await
        .unwrap_or_else(|_| service.to_string());

    // IconPixmap is `a(iiay)`: array of (width, height, ARGB32 bytes). The
    // signature is awkward to decode into a Rust type, so it is fetched as a
    // variant and walked.
    let icon_pixels = proxy
        .get_property::<zbus::OwnedVariant>("IconPixmap")
        .await
        .ok()
        .and_then(|value| decode_pixmap(&value));

    Ok(TrayItem {
        id: id.to_string(),
        title: if title.is_empty() { item_id } else { title },
        icon_name,
        icon_theme_path,
        icon_pixels,
        needs_attention: status.eq_ignore_ascii_case("NeedsAttention"),
    })
}

/// Decode `a(iiay)` into premultiplied RGBA, taking the largest entry.
fn decode_pixmap(value: &zbus::OwnedVariant) -> Option<(u32, u32, Vec<u8>)> {
    let array = value.downcast_ref::<zbus::Array>().ok()?;

    let mut best: Option<(u32, u32, Vec<u8>)> = None;

    for entry in array.iter() {
        let structure = entry.downcast_ref::<zbus::Structure>().ok()?;
        let fields = structure.fields();

        let width = fields
            .first()?
            .downcast_ref::<i32>()
            .ok()
            .map(u32::try_from)?;
        let height = fields
            .get(1)?
            .downcast_ref::<i32>()
            .ok()
            .map(u32::try_from)?;
        let bytes = fields.get(2)?.downcast_ref::<zbus::Array>().ok()?;

        let width = width.ok()?;
        let height = height.ok()?;
        if width == 0 || height == 0 {
            continue;
        }

        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for px in bytes.iter() {
            let channel = px.downcast_ref::<u8>().ok()?;
            rgba.push(channel);
        }
        if rgba.len() < (width * height * 4) as usize {
            continue;
        }

        // SNI sends ARGB in network byte order: A R G B.
        let mut premultiplied = Vec::with_capacity(rgba.len());
        for px in rgba.chunks_exact(4) {
            let (a, r, g, b) = (px[0], px[1], px[2], px[3]);
            premultiplied.push(((u32::from(r) * u32::from(a)) / 255) as u8);
            premultiplied.push(((u32::from(g) * u32::from(a)) / 255) as u8);
            premultiplied.push(((u32::from(b) * u32::from(a)) / 255) as u8);
            premultiplied.push(a);
        }

        let better = best.as_ref().map(|(w, _, _)| width > *w).unwrap_or(true);
        if better {
            best = Some((width, height, premultiplied));
        }
    }

    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_ids_normalise_bus_names_and_keep_paths() {
        assert_eq!(
            split_id("org.example.Item/StatusNotifierItem"),
            ("org.example.Item", "/StatusNotifierItem")
        );
        assert_eq!(split_id(":1.42"), (":1.42", "/StatusNotifierItem"));
    }

    #[test]
    fn watcher_ids_become_bus_name_plus_path() {
        assert_eq!(
            normalize_id(":1.42".to_string()),
            ":1.42/StatusNotifierItem"
        );
        assert_eq!(
            normalize_id("org.example.Item/StatusNotifierItem".to_string()),
            "org.example.Item/StatusNotifierItem"
        );
    }

    #[test]
    fn path_owners_are_used_only_for_path_ids() {
        let raw = vec![
            ":1.42".to_string(),
            "org.example.Item".to_string(),
            "/org/ayatana/NotificationItem/example".to_string(),
        ];
        let mut owners = std::collections::HashMap::new();
        owners.insert(
            "/org/ayatana/NotificationItem/example".to_string(),
            ":1.99".to_string(),
        );

        assert_eq!(
            tray_ids(&raw, &owners),
            vec![
                ":1.42/StatusNotifierItem",
                "org.example.Item/StatusNotifierItem",
                ":1.99/org/ayatana/NotificationItem/example",
            ]
        );
    }

    #[test]
    fn unique_bus_names_sort_numerically() {
        assert!(unique_number(":1.100") > unique_number(":1.99"));
        assert_eq!(unique_number("org.example"), 0);
    }
}
