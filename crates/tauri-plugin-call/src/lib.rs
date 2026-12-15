//! CallKit-backed iOS Talk plugin (`crates/tauri-plugin-call`).
//!
//! On iOS, this crate compiles and links the Swift `CallKitManager` +
//! `CallAudioEngine` + `NWPathMonitor` package and exposes a direct C-ABI FFI
//! surface (`native`) so `crates/desktop/src/ios_call.rs` drives CallKit and
//! full-duplex audio **without touching `WKWebView`**.
//!
//! CallKit only, everywhere on iOS (`includesCallsInRecents = false`). No CN
//! detection, no LiveCommunicationKit, no web-audio fallback.

use tauri::{
    Runtime,
    plugin::{Builder, TauriPlugin},
};

#[cfg(mobile)]
mod mobile;
pub mod models;
#[cfg(target_os = "ios")]
pub mod native;

/// Register the `call` plugin on the Tauri mobile builder.
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("call")
        .setup(|_app, _api| {
            #[cfg(mobile)]
            mobile::init(_app, _api)?;
            Ok(())
        })
        .build()
}
