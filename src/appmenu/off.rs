//! The build without D-Bus.
//!
//! Same API as the real provider, so nothing else has to know which build it is
//! in. Report no menu: there is no bus connection, so there is nothing to
//! report, and a menu that lied about itself would be worse than no menu.

use anyhow::Result;

use super::{MenuEntry, MenuTarget, Target};

pub struct AppMenuHost;

impl AppMenuHost {
    pub fn start() -> Result<Self> {
        tracing::info!("built without the `appmenu` feature; no global menu bar");
        Ok(Self)
    }

    pub fn entries(&self) -> Vec<MenuEntry> {
        Vec::new()
    }

    pub fn generation(&self) -> u64 {
        0
    }

    pub fn set_target(&self, _target: Option<Target>) {}

    pub fn activate(&self, _action: &str, _target: Option<MenuTarget>) {}
}
