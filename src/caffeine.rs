//! "Caffeine" — keep the display awake.
//!
//! Two independent mechanisms can blank a desktop: the core X screen saver and
//! DPMS. Both are saved before inhibition and restored on toggle-off, so
//! caffeine does not permanently rewrite the session's timeouts.

use anyhow::{Context, Result};
use x11rb::protocol::dpms::{ConnectionExt as _, DPMSMode};
use x11rb::protocol::xproto::{Blanking, ConnectionExt as _, Exposures};

use crate::x11::X11;

#[derive(Debug, Default)]
pub struct Caffeine {
    enabled: bool,
    screen: Option<(u16, u16, Blanking, Exposures)>,
    dpms: Option<(u16, u16, u16)>,
}

impl Caffeine {
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn toggle(&mut self, x11: &X11) -> Result<()> {
        if self.enabled {
            self.restore(x11)?;
        } else {
            self.inhibit(x11)?;
        }
        tracing::info!(enabled = self.enabled, "caffeine toggled");
        Ok(())
    }

    fn inhibit(&mut self, x11: &X11) -> Result<()> {
        if let Ok(reply) = x11
            .conn
            .get_screen_saver()
            .context("get_screen_saver send")?
            .reply()
            .context("get_screen_saver reply")
        {
            self.screen = Some((
                reply.timeout,
                reply.interval,
                reply.prefer_blanking,
                reply.allow_exposures,
            ));
        }
        // Timeout zero disables the screen saver; prefer not blanking even if a
        // server interprets zero as "use the default again".
        x11.conn
            .set_screen_saver(0, 0, Blanking::NOT_PREFERRED, Exposures::DEFAULT)?;

        let dpms_available = x11
            .conn
            .dpms_get_version(1, 1)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some();
        if dpms_available
            && let Ok(cookie) = x11.conn.dpms_get_timeouts()
            && let Ok(reply) = cookie.reply()
        {
            self.dpms = Some((
                reply.standby_timeout,
                reply.suspend_timeout,
                reply.off_timeout,
            ));
            let _ = x11.conn.dpms_enable();
            let _ = x11.conn.dpms_force_level(DPMSMode::ON);
            let _ = x11.conn.dpms_set_timeouts(0, 0, 0);
        }

        self.enabled = true;
        x11.flush();
        Ok(())
    }

    fn restore(&mut self, x11: &X11) -> Result<()> {
        if let Some((timeout, interval, blanking, exposures)) = self.screen.take() {
            x11.conn
                .set_screen_saver(timeout as i16, interval as i16, blanking, exposures)?;
        }

        if let Some((standby, suspend, off)) = self.dpms.take() {
            let _ = x11.conn.dpms_set_timeouts(standby, suspend, off);
        }

        self.enabled = false;
        x11.flush();
        Ok(())
    }
}
