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
pub struct TrayItem {
    /// The bus name the item registered with, which is also its identity.
    pub id: String,
    pub title: String,
    pub icon_name: String,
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
                a.id != b.id || a.title != b.title || a.needs_attention != b.needs_attention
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
        let Some(item) = shared.items.get(index) else {
            return;
        };
        let id = item.id.clone();
        drop(shared);

        if let Ok(mut clicks) = self
            .shared
            .lock()
            .map(|s| s.clicks.lock().unwrap_or_else(|e| e.into_inner()))
        {
            clicks.push((id, click));
        }
    }

    pub fn available(&self) -> bool {
        true
    }
}

fn run(shared: Arc<Mutex<Shared>>) -> Result<()> {
    zbus::block_on(async move {
        let watcher = Watcher {
            shared: Arc::clone(&shared),
        };

        let connection = zbus::connection::Builder::session()?
            .name("org.kde.StatusNotifierWatcher")?
            .serve_at("/StatusNotifierWatcher", watcher)?
            .build()
            .await
            .context("cannot own org.kde.StatusNotifierWatcher")?;

        tracing::info!("system tray watcher running");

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
    })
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

    let proxy = zbus::Proxy::builder(connection)
        .destination(service)?
        .path(path)?
        .interface("org.kde.StatusNotifierItem")?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;

    let title: String = proxy
        .get_property("Title")
        .await
        .unwrap_or_else(|_| String::new());

    let icon_name: String = proxy
        .get_property("IconName")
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
        .get_property::<zbus::zvariant::OwnedValue>("IconPixmap")
        .await
        .ok()
        .and_then(|value| decode_pixmap(&value));

    Ok(TrayItem {
        id: id.to_string(),
        title: if title.is_empty() { item_id } else { title },
        icon_name,
        icon_pixels,
        needs_attention: status.eq_ignore_ascii_case("NeedsAttention"),
    })
}

/// Decode `a(iiay)` into premultiplied RGBA, taking the largest entry.
fn decode_pixmap(value: &zbus::zvariant::OwnedValue) -> Option<(u32, u32, Vec<u8>)> {
    let array = value.downcast_ref::<zbus::zvariant::Array>().ok()?;

    let mut best: Option<(u32, u32, Vec<u8>)> = None;

    for entry in array.iter() {
        let structure = entry.downcast_ref::<zbus::zvariant::Structure>().ok()?;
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
        let bytes = fields
            .get(2)?
            .downcast_ref::<zbus::zvariant::Array>()
            .ok()?;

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
