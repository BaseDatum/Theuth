//! iOS audio Live Activity: the Dynamic Island / Lock Screen activity with the app icon that runs
//! while the app's audio session is in use (owner ask 2026-12-18).
//!
//! The state machine and ActivityKit calls live in Swift (`gen/apple/Sources/desktop/
//! LiveAudioActivityBridge.swift`, model in `gen/apple/WidgetExtension/LiveAudioActivityModel.swift`).
//! This module is the Rust side of that bridge:
//! - `ios_live_activity_set`: the web view's one audio-session hook (`ui/src/lib/speech.ts` →
//!   `ui/src/lib/ios-live-activity.ts`) reports which holder owns the session (source `web`);
//! - `claim_call` / `release_call`: the native CallKit call (`ios_call.rs`, source `call`);
//! - the Stop button calls back into `on_stop`, which ends a CallKit call and tells the web view to
//!   stop its holders (`ios-live-activity-stop`). The native read-aloud player stops in Swift.

#![cfg(target_os = "ios")]

use std::ffi::c_void;
use std::sync::OnceLock;

use objc2::msg_send;
use objc2::runtime::AnyClass;
use objc2_foundation::NSString;
use parking_lot::Mutex;
use tauri::{AppHandle, Emitter as _};

/// Event the web view listens to (`ios-live-activity.ts`): the user pressed Stop on the activity.
pub(crate) const STOP_EVENT: &str = "ios-live-activity-stop";

static APP: OnceLock<AppHandle> = OnceLock::new();
/// Chat session of the CallKit call in flight, for the activity's tap target.
static CALL_SESSION: Mutex<Option<String>> = Mutex::new(None);

fn bridge() -> Option<&'static AnyClass> {
    AnyClass::get(c"TheuthLiveActivityBridge")
}

/// Set (`mode = Some`) or release (`None`) `source`'s claim on the activity. No-op without the bridge.
fn claim(source: &str, mode: Option<&str>, session: Option<&str>, title: Option<&str>) {
    let Some(cls) = bridge() else {
        return;
    };
    let source = NSString::from_str(source);
    let mode = NSString::from_str(mode.unwrap_or(""));
    let session = NSString::from_str(session.unwrap_or(""));
    let title = NSString::from_str(title.unwrap_or(""));
    unsafe {
        let _: () =
            msg_send![cls, claimSource: &*source, mode: &*mode, session: &*session, title: &*title];
    }
}

/// The Stop button (`StopTheuthAudioIntent` → `TheuthLiveActivityBridge.requestStop`), on the main thread.
unsafe extern "C" fn on_stop() {
    tracing::info!("ios_live_activity: Stop pressed");
    let _ = crate::ios_call::call_stop();
    if let Some(app) = APP.get() {
        let _ = app.emit(STOP_EVENT, ());
    }
}

/// Register the Stop callback and end activities a killed process left behind.
pub(crate) fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
    let Some(cls) = bridge() else {
        return;
    };
    let handler: unsafe extern "C" fn() = on_stop;
    let ptr = handler as *const c_void;
    unsafe {
        let _: () = msg_send![cls, setupWithStopHandler: ptr];
    }
}

/// App exit: drop every claim and end the activity.
pub(crate) fn shutdown() {
    if let Some(cls) = bridge() {
        unsafe {
            let _: () = msg_send![cls, endAll];
        }
    }
}

/// A CallKit call is starting for `session`.
pub(crate) fn claim_call(session: &str) {
    *CALL_SESSION.lock() = Some(session.to_owned());
    claim("call", Some("call"), Some(session), None);
}

/// CallKit activated the audio session again (after a hold, or the first activation).
pub(crate) fn resume_call() {
    let session = CALL_SESSION.lock().clone();
    if let Some(session) = session {
        claim("call", Some("call"), Some(&session), None);
    }
}

/// The call's audio stopped (deactivated or ended).
pub(crate) fn release_call(ended: bool) {
    if ended {
        *CALL_SESSION.lock() = None;
    }
    claim("call", None, None, None);
}

/// The web view's audio-session holders changed: `mode` is the winning holder (`talk`, `dictate`,
/// `record`, `speak`, or `call` while a native call owns the session), `None` when nothing holds it.
#[tauri::command]
pub fn ios_live_activity_set(mode: Option<String>, session: Option<String>, title: Option<String>) {
    claim(
        "web",
        mode.as_deref().filter(|m| !m.is_empty()),
        session.as_deref(),
        title.as_deref(),
    );
}
