//! Cold-start event buffering for `push-token` and `push-tapped` (design 42).
//!
//! Native APNs/FCM callbacks can fire before the webview mounts and attaches its global
//! `listen('push-token', ...)` and `listen('push-tapped', ...)` listeners. Until the frontend
//! invokes `plugin:push|ready`, [`EventBuffer`] retains only the latest pending token and a
//! pending tap flag without emitting. When `ready` runs, any pending `push-token` is flushed
//! first, followed by any pending `push-tapped`, and all subsequent events emit immediately.

use std::sync::Mutex;

#[cfg(mobile)]
use tauri::{AppHandle, Emitter, Runtime};

#[cfg(any(mobile, test))]
use crate::models::{EVENT_PUSH_TAPPED, EVENT_PUSH_TOKEN};
use crate::models::PushTokenPayload;

#[derive(Default)]
struct BufferState {
    ready: bool,
    pending_token: Option<PushTokenPayload>,
    pending_tap: bool,
}

/// An event ready to be emitted to Tauri's global event bus.
#[cfg_attr(not(any(mobile, test)), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OutgoingEvent {
    /// Emit `push-token` with the platform registration payload.
    Token(PushTokenPayload),
    /// Emit `push-tapped` with `{}`.
    Tapped,
}

/// Thread-safe cold-start event gate shared by the mobile push backends.
#[derive(Default)]
pub(crate) struct EventBuffer {
    inner: Mutex<BufferState>,
}

impl EventBuffer {
    /// Create a new unready buffer with no pending events.
    #[cfg_attr(not(any(mobile, test)), allow(dead_code))]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Emit `push-token` immediately if the frontend is ready, or retain it as the latest pending token.
    #[cfg_attr(not(any(mobile, test)), allow(dead_code))]
    pub(crate) fn emit_or_buffer_token<F>(&self, payload: PushTokenPayload, mut emit: F)
    where
        F: FnMut(OutgoingEvent),
    {
        let to_emit = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.ready {
                Some(payload)
            } else {
                st.pending_token = Some(payload);
                None
            }
        };
        if let Some(payload) = to_emit {
            emit(OutgoingEvent::Token(payload));
        }
    }

    /// Emit `push-tapped` immediately if the frontend is ready, or record a pending tap.
    #[cfg_attr(not(any(mobile, test)), allow(dead_code))]
    pub(crate) fn emit_or_buffer_tap<F>(&self, mut emit: F)
    where
        F: FnMut(OutgoingEvent),
    {
        let should_emit = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.ready {
                true
            } else {
                st.pending_tap = true;
                false
            }
        };
        if should_emit {
            emit(OutgoingEvent::Tapped);
        }
    }

    /// Mark frontend listeners attached and flush buffered `push-token` then `push-tapped`.
    #[cfg_attr(not(any(mobile, test)), allow(dead_code))]
    pub(crate) fn mark_ready<F>(&self, mut emit: F)
    where
        F: FnMut(OutgoingEvent),
    {
        let (pending_token, pending_tap) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.ready = true;
            (st.pending_token.take(), std::mem::take(&mut st.pending_tap))
        };
        if let Some(payload) = pending_token {
            emit(OutgoingEvent::Token(payload));
        }
        if pending_tap {
            emit(OutgoingEvent::Tapped);
        }
    }

    /// Drop any buffered token that has not yet been flushed (used on `unregister`).
    #[cfg_attr(not(any(mobile, test)), allow(dead_code))]
    pub(crate) fn clear_pending_token(&self) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.pending_token = None;
    }

    #[cfg(mobile)]
    fn dispatch<R: Runtime>(app: &AppHandle<R>, event: OutgoingEvent) {
        match event {
            OutgoingEvent::Token(payload) => {
                let _ = app.emit(EVENT_PUSH_TOKEN, payload);
            }
            OutgoingEvent::Tapped => {
                let _ = app.emit(EVENT_PUSH_TAPPED, serde_json::json!({}));
            }
        }
    }

    /// Emit or buffer a `push-token` event through the Tauri [`AppHandle`].
    #[cfg(mobile)]
    pub(crate) fn on_token<R: Runtime>(&self, app: &AppHandle<R>, payload: PushTokenPayload) {
        self.emit_or_buffer_token(payload, |event| Self::dispatch(app, event));
    }

    /// Emit or buffer a `push-tapped` event through the Tauri [`AppHandle`].
    #[cfg(mobile)]
    pub(crate) fn on_tap<R: Runtime>(&self, app: &AppHandle<R>) {
        self.emit_or_buffer_tap(|event| Self::dispatch(app, event));
    }

    /// Mark the frontend ready and flush buffered events through the Tauri [`AppHandle`].
    #[cfg(mobile)]
    pub(crate) fn ready<R: Runtime>(&self, app: &AppHandle<R>) {
        self.mark_ready(|event| Self::dispatch(app, event));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{FAMILY_APNS, FAMILY_FCM};

    fn apns_token(byte_hex: &str) -> PushTokenPayload {
        PushTokenPayload {
            family: FAMILY_APNS,
            token: byte_hex.repeat(32),
            app: "io.theuth.ios".into(),
            sandbox: true,
        }
    }

    fn fcm_token(fid: &str) -> PushTokenPayload {
        PushTokenPayload {
            family: FAMILY_FCM,
            token: fid.into(),
            app: "io.theuth.android".into(),
            sandbox: false,
        }
    }

    #[test]
    fn buffers_until_ready_and_flushes_token_then_tap() {
        let buf = EventBuffer::new();
        let mut emitted = Vec::new();

        // Tap arrives BEFORE token during cold start; neither emits before ready.
        buf.emit_or_buffer_tap(|ev| emitted.push(ev));
        buf.emit_or_buffer_token(apns_token("aa"), |ev| emitted.push(ev));
        // Second tap and rotated token arrive before ready: latest token wins, tap stays coalesced.
        buf.emit_or_buffer_tap(|ev| emitted.push(ev));
        buf.emit_or_buffer_token(apns_token("bb"), |ev| emitted.push(ev));

        assert!(emitted.is_empty(), "must not emit before ready");

        // Flush order: push-token first, then push-tapped.
        buf.mark_ready(|ev| emitted.push(ev));
        assert_eq!(
            emitted,
            vec![
                OutgoingEvent::Token(apns_token("bb")),
                OutgoingEvent::Tapped,
            ]
        );

        // Calling ready again is a no-op.
        emitted.clear();
        buf.mark_ready(|ev| emitted.push(ev));
        assert!(emitted.is_empty());
    }

    #[test]
    fn emits_immediately_after_ready() {
        let buf = EventBuffer::new();
        let mut emitted = Vec::new();

        buf.mark_ready(|ev| emitted.push(ev));
        assert!(emitted.is_empty());

        buf.emit_or_buffer_tap(|ev| emitted.push(ev));
        buf.emit_or_buffer_token(fcm_token("fid-1"), |ev| emitted.push(ev));
        buf.emit_or_buffer_token(fcm_token("fid-2"), |ev| emitted.push(ev));
        buf.emit_or_buffer_tap(|ev| emitted.push(ev));

        assert_eq!(
            emitted,
            vec![
                OutgoingEvent::Tapped,
                OutgoingEvent::Token(fcm_token("fid-1")),
                OutgoingEvent::Token(fcm_token("fid-2")),
                OutgoingEvent::Tapped,
            ]
        );
    }

    #[test]
    fn ready_flushes_tap_only_or_token_only() {
        let tap_only = EventBuffer::new();
        let mut emitted = Vec::new();
        tap_only.emit_or_buffer_tap(|ev| emitted.push(ev));
        tap_only.mark_ready(|ev| emitted.push(ev));
        assert_eq!(emitted, vec![OutgoingEvent::Tapped]);

        let token_only = EventBuffer::new();
        emitted.clear();
        token_only.emit_or_buffer_token(fcm_token("fid-only"), |ev| emitted.push(ev));
        token_only.mark_ready(|ev| emitted.push(ev));
        assert_eq!(emitted, vec![OutgoingEvent::Token(fcm_token("fid-only"))]);
    }

    #[test]
    fn clear_pending_token_drops_buffered_token_but_keeps_tap() {
        let buf = EventBuffer::new();
        let mut emitted = Vec::new();

        buf.emit_or_buffer_token(apns_token("cc"), |ev| emitted.push(ev));
        buf.emit_or_buffer_tap(|ev| emitted.push(ev));
        buf.clear_pending_token();

        buf.mark_ready(|ev| emitted.push(ev));
        assert_eq!(emitted, vec![OutgoingEvent::Tapped]);
    }

    #[test]
    fn event_constants_used_for_dispatch() {
        assert_eq!(EVENT_PUSH_TOKEN, "push-token");
        assert_eq!(EVENT_PUSH_TAPPED, "push-tapped");
    }
}
