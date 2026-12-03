//! The build without D-Bus.
//!
//! Same API as the real one, so nothing else has to know which build it is in.
//! Reporting no items is the honest answer: there is no bus connection, so
//! there is nothing to report.
//!
//! The item and click types are declared once in [`super`], not here. Two
//! copies of a struct that the bar reads in both builds is what let a field
//! added to the real one compile in the `tray` build and fail in this one.

use anyhow::Result;

use super::{TrayClick, TrayItem};

#[derive(Clone)]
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

    pub fn click(&self, _index: usize, _click: TrayClick, _x: i32, _y: i32) {}

    pub fn take_menu(&self) -> Option<(String, Vec<crate::appmenu::MenuEntry>)> {
        None
    }

    pub fn menu_event(&self, _id: &str, _item_id: i32) {}
}
