//! 42 §6: Remote push notification registration plugin for the mobile Tauri shells.
//!
//! Exposes `plugin:push|register`, `plugin:push|unregister`, `plugin:push|status`, and
//! `plugin:push|ready`, and emits `push-token` and `push-tapped` events:
//! - **iOS**: pure Rust (`objc2`) APNs registration and `UNUserNotificationCenterDelegate` tap
//!   handling (foreground pushes stay silent by omitting `willPresentNotification`).
//! - **Android**: Kotlin `PushPlugin` + `TheuthMessagingService` (`android/`) using Firebase
//!   Installation IDs (FID) and notification channels `turns` and `needs_you` (foreground pushes
//!   stay silent by omitting `onMessageReceived`).
//! - **Desktop**: stub returning `null` / `{ supported: false, ... }`.

use tauri::{
    Runtime,
    plugin::{Builder, TauriPlugin},
};

#[cfg(desktop)]
mod desktop;
mod events;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(mobile)]
mod mobile;
mod models;

pub use models::*;

/// Initialize the `push` Tauri plugin (`plugin:push|register`, `unregister`, `status`, `ready`).
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    let builder = Builder::new("push");
    #[cfg(desktop)]
    let builder = builder.invoke_handler(tauri::generate_handler![
        desktop::register,
        desktop::unregister,
        desktop::status,
        desktop::ready,
    ]);
    #[cfg(mobile)]
    let builder = builder.invoke_handler(tauri::generate_handler![
        mobile::register,
        mobile::unregister,
        mobile::status,
        mobile::ready,
    ]);
    builder
        .setup(|_app, _api| {
            #[cfg(mobile)]
            mobile::init(_app, _api)?;
            Ok(())
        })
        .build()
}
