//! The build without D-Bus.
//!
//! Same API as the real one, so nothing else has to know which build it is in.
//! Reporting no items is the honest answer: there is no bus connection, so
//! there is nothing to report.

use anyhow::Result;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct TrayItem {
    pub id: String,
    pub title: String,
    pub icon_name: String,
    /// RGBA, premultiplied, as published by the item.
    pub icon_pixels: Option<(u32, u32, Vec<u8>)>,
    pub needs_attention: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayClick {
    Activate,
    SecondaryActivate,
    ContextMenu,
}

pub struct TrayHost;

impl TrayHost {
    pub fn start() -> Result<Self> {
        tracing::info!("built without the `tray` feature; no system tray");
        Ok(Self)
    }

    pub fn generation(&self) -> u64 {
        0
    }

    pub fn snapshot(&self) -> Vec<TrayItem> {
        Vec::new()
    }

    pub fn click(&self, _index: usize, _click: TrayClick) {}

    pub fn available(&self) -> bool {
        false
    }
}
