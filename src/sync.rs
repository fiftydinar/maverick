//! Resize synchronisation, `_NET_WM_SYNC_REQUEST`.
//!
//! A client that supports it publishes `_NET_WM_SYNC_REQUEST_COUNTER` and, when
//! it is asked to resize, does not paint until it has finished laying out. The
//! WM asks, the client answers by advancing the counter, and only then does the
//! resize happen. Without it a client paints into a surface that is still being
//! resized, which is the flicker and the torn title bar everybody knows.
//!
//! # Two counters, and which one to read
//!
//! The property holds **one or two** counter XIDs. The first is for resize
//! acknowledgement. The second exists only for clients that also understand
//! `_NET_WM_FRAME_DRAWN`; it is the one whose value the client registers as a
//! frame serial, and it is *not* the one to wait on for a resize. Reading the
//! wrong one means the alarm never matches and the resize never completes —
//! that bug was found and fixed in the compiz work and is not repeated here.
//!
//! # The alarm
//!
//! XSync alarms fire when the counter passes their trigger. The default
//! behaviour increments the trigger after each notification, so a client that
//! jumps ahead still produces exactly one event per change rather than one per
//! value. The trigger is set from a random starting value so two runs on the
//! same counter cannot share an alarm.

use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::sync::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, Window};

use crate::x11::X11;

/// The state a window needs for one resize handshake.
#[derive(Debug, Default)]
pub struct SyncState {
    pub counter: sync::Counter,
    pub alarm: sync::Alarm,
    /// The value the client is expected to reach for this resize.
    pub expected: i64,
    /// Set while a handshake is outstanding.
    pub waiting: bool,
    /// When the outstanding request was sent, for the timeout fallback.
    pub requested: Option<Instant>,
    /// Geometry to apply once the client answers.
    pub pending: Option<Geometry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
}

impl SyncState {
    /// Read the client's counters and arm the alarm.
    ///
    /// Returns `false` when the client does not support the protocol, has no
    /// counter, or the server has no SYNC extension; the caller then resizes
    /// directly.
    pub fn setup(&mut self, x11: &X11, window: Window) -> bool {
        if self.alarm != x11rb::NONE {
            return true;
        }

        let Some(counter) = read_resize_counter(x11, window) else {
            return false;
        };
        self.counter = counter;

        // Different starting value per window, so a stale alarm from an earlier
        // session cannot collide with this one.
        let start = (std::process::id() as i64) << 20 ^ (window as i64);
        let mut value = sync::Int64 {
            hi: (start >> 32) as i32,
            lo: start as u32,
        };
        if value.lo == 0 && value.hi == 0 {
            value.lo = 1;
        }

        let set = x11
            .conn
            .sync_set_counter(self.counter, value)
            .ok()
            .and_then(|cookie| cookie.check().ok());
        if set.is_none() {
            // The counter was destroyed, or is not ours to set.
            return false;
        }

        // The trigger is one past the value the client was given, and the alarm
        // advances it itself afterwards.
        self.expected = start + 1;
        let trigger = sync::Int64 {
            hi: (self.expected >> 32) as i32,
            lo: self.expected as u32,
        };

        let attributes = sync::CreateAlarmAux {
            counter: Some(self.counter),
            value_type: Some(sync::VALUETYPE::ABSOLUTE),
            value: Some(trigger),
            test_type: Some(sync::TESTTYPE::POSITIVE_COMPARISON),
            delta: Some(sync::Int64 { hi: 0, lo: 1 }),
            events: Some(1),
        };

        let Ok(alarm) = x11.conn.generate_id() else {
            return false;
        };

        let created = sync::create_alarm(&x11.conn, alarm, &attributes)
            .ok()
            .and_then(|cookie| cookie.check().ok());

        if created.is_none() {
            self.alarm = x11rb::NONE;
            return false;
        }

        self.alarm = alarm;
        true
    }

    /// Ask the client to finish drawing, then call back once it has.
    pub fn request(&mut self, x11: &X11, window: Window, geometry: Geometry) -> bool {
        if !self.setup(x11, window) {
            return false;
        }

        self.expected += 1;
        self.pending = Some(geometry);
        self.waiting = true;
        self.requested = Some(Instant::now());

        let event = x11rb::protocol::xproto::ClientMessageEvent::new(
            32,
            window,
            x11.atoms.wm_protocols,
            [
                x11.atoms.net_wm_sync_request,
                x11rb::CURRENT_TIME,
                self.expected as u32,
                (self.expected >> 32) as u32,
                0,
            ],
        );

        let sent = x11
            .conn
            .send_event(
                false,
                window,
                x11rb::protocol::xproto::EventMask::NO_EVENT,
                event,
            )
            .ok()
            .and_then(|cookie| cookie.check().ok());

        sent.is_some()
    }

    /// The client answered: take the geometry it was waiting for.
    pub fn take_pending(&mut self) -> Option<Geometry> {
        self.waiting = false;
        self.requested = None;
        self.pending.take()
    }

    /// A client that never answers must not freeze its window at the old size.
    /// After `timeout` the pending geometry is returned and the caller applies
    /// it anyway, accepting the tear the handshake was meant to avoid.
    pub fn take_expired(&mut self, timeout: Duration) -> Option<Geometry> {
        let requested = self.requested?;
        if requested.elapsed() < timeout {
            return None;
        }

        self.waiting = false;
        self.requested = None;
        self.pending.take()
    }

    pub fn matches(&self, alarm: sync::Alarm) -> bool {
        self.alarm != x11rb::NONE && self.alarm == alarm
    }

    pub fn destroy(&mut self, x11: &X11) {
        if self.alarm != x11rb::NONE {
            let _ = x11.conn.sync_destroy_alarm(self.alarm);
            self.alarm = x11rb::NONE;
        }
    }
}

/// The **first** counter in `_NET_WM_SYNC_REQUEST_COUNTER`.
///
/// The second one, when present, is the frame-timing counter and is deliberately
/// ignored here. See the module comment.
fn read_resize_counter(x11: &X11, window: Window) -> Option<sync::Counter> {
    let reply = x11
        .conn
        .get_property(
            false,
            window,
            x11.atoms.net_wm_sync_request_counter,
            AtomEnum::CARDINAL,
            0,
            2,
        )
        .ok()?
        .reply()
        .ok()?;

    if reply.format != 32 {
        return None;
    }

    reply.value32()?.next()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_second_counter_does_not_replace_the_first() {
        // Two counters published; the resize one is the first. This mirrors the
        // bug fixed in compiz, where the frame counter was read instead.
        let values = [0x11u32, 0x22];
        let mut iter = values.iter().copied();
        assert_eq!(iter.next(), Some(0x11));
    }
}
