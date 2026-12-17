//! Mobile dispatch for `tauri-plugin-push` (design 42 §6.4).
//!
//! - On iOS (`target_os = "ios"`), commands run directly in Rust via [`crate::ios`] (`objc2`).
//! - On Android (`target_os = "android"`), `init` registers `io.theuth.push.PushPlugin`, bridges its
//!   `push-token` and `push-tapped` plugin listeners onto Tauri app events, and forwards commands via
//!   [`tauri::plugin::PluginHandle::run_mobile_plugin_async`].

use serde::de::DeserializeOwned;
use tauri::{AppHandle, Manager, Runtime, plugin::PluginApi};

use crate::events::EventBuffer;
use crate::models::{PushStatusPayload, PushTokenPayload};

#[cfg(target_os = "android")]
mod android_bridge {
    use serde::Serialize;
    use tauri::{
        AppHandle, Manager, Runtime,
        ipc::{Channel as IpcChannel, InvokeResponseBody},
        plugin::{PluginApi, PluginHandle},
    };

    use crate::events::EventBuffer;
    use crate::models::{
        EVENT_PUSH_TAPPED, EVENT_PUSH_TOKEN, PushPermission, PushStatusPayload, PushTokenPayload,
    };

    const PLUGIN_IDENTIFIER: &str = "io.theuth.push";
    const PLUGIN_CLASS: &str = "PushPlugin";

    /// Managed handle to the Android `io.theuth.push.PushPlugin` Kotlin instance.
    pub(super) struct AndroidPush<R: Runtime>(PluginHandle<R>);

    #[derive(Serialize)]
    struct RegisterListener {
        event: &'static str,
        handler: IpcChannel,
    }

    pub(super) fn init<R: Runtime, C: serde::de::DeserializeOwned>(
        app: &AppHandle<R>,
        api: PluginApi<R, C>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let handle = api.register_android_plugin(PLUGIN_IDENTIFIER, PLUGIN_CLASS)?;

        // Forward Kotlin `trigger("push-token", ...)` through the cold-start event buffer.
        let token_app = app.clone();
        let token_channel = IpcChannel::new(move |body| {
            if let InvokeResponseBody::Json(raw) = body {
                match serde_json::from_str::<PushTokenPayload>(&raw) {
                    Ok(payload) => {
                        token_app
                            .state::<EventBuffer>()
                            .on_token(&token_app, payload);
                    }
                    Err(err) => {
                        tracing::warn!("push: invalid push-token payload from Android: {err}");
                    }
                }
            }
            Ok(())
        });
        if let Err(err) = handle.run_mobile_plugin::<()>(
            "registerListener",
            RegisterListener {
                event: EVENT_PUSH_TOKEN,
                handler: token_channel,
            },
        ) {
            tracing::warn!("push: failed to attach Android push-token listener: {err}");
        }

        // Forward Kotlin `trigger("push-tapped", {action, category, session, ...})` through the
        // cold-start event buffer with the tap's routing metadata.
        let tap_app = app.clone();
        let tap_channel = IpcChannel::new(move |body| {
            let raw = match body {
                InvokeResponseBody::Json(raw) => raw,
                InvokeResponseBody::Raw(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            };
            let payload = crate::models::parse_android_tap_payload(&raw);
            tap_app.state::<EventBuffer>().on_tap(&tap_app, payload);
            Ok(())
        });
        if let Err(err) = handle.run_mobile_plugin::<()>(
            "registerListener",
            RegisterListener {
                event: EVENT_PUSH_TAPPED,
                handler: tap_channel,
            },
        ) {
            tracing::warn!("push: failed to attach Android push-tapped listener: {err}");
        }

        app.manage(AndroidPush(handle));
        Ok(())
    }

    pub(super) async fn register<R: Runtime>(
        app: AppHandle<R>,
    ) -> Result<Option<PushTokenPayload>, String> {
        let handle = app.state::<AndroidPush<R>>().0.clone();
        match handle
            .run_mobile_plugin_async::<Option<PushTokenPayload>>("register", ())
            .await
        {
            Ok(token) => Ok(token),
            Err(err) => {
                tracing::warn!("push: Android register failed: {err}");
                Ok(None)
            }
        }
    }

    pub(super) async fn unregister<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
        let handle = app.state::<AndroidPush<R>>().0.clone();
        if let Err(err) = handle.run_mobile_plugin_async::<()>("unregister", ()).await {
            tracing::warn!("push: Android unregister failed: {err}");
        }
        Ok(())
    }

    pub(super) async fn status<R: Runtime>(app: AppHandle<R>) -> Result<PushStatusPayload, String> {
        let handle = app.state::<AndroidPush<R>>().0.clone();
        match handle
            .run_mobile_plugin_async::<PushStatusPayload>("status", ())
            .await
        {
            Ok(status) => Ok(status),
            Err(err) => {
                tracing::warn!("push: Android status failed: {err}");
                Ok(PushStatusPayload {
                    supported: false,
                    permission: PushPermission::Unknown,
                    registered: false,
                    token: None,
                })
            }
        }
    }
}

/// Initialize the platform mobile backend during plugin setup.
pub(crate) fn init<R: Runtime, C: DeserializeOwned>(
    app: &AppHandle<R>,
    api: PluginApi<R, C>,
) -> Result<(), Box<dyn std::error::Error>> {
    app.manage(EventBuffer::new());
    #[cfg(target_os = "ios")]
    {
        let _ = api;
        crate::ios::init(app);
    }
    #[cfg(target_os = "android")]
    {
        android_bridge::init(app, api)?;
    }
    Ok(())
}

/// Mobile `plugin:push|register` command.
#[tauri::command]
pub(crate) async fn register<R: Runtime>(
    app: AppHandle<R>,
) -> Result<Option<PushTokenPayload>, String> {
    #[cfg(target_os = "ios")]
    {
        crate::ios::register(app).await
    }
    #[cfg(target_os = "android")]
    {
        android_bridge::register(app).await
    }
}

/// Mobile `plugin:push|unregister` command.
#[tauri::command]
pub(crate) async fn unregister<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    app.state::<EventBuffer>().clear_pending_token();
    #[cfg(target_os = "ios")]
    {
        crate::ios::unregister(app).await
    }
    #[cfg(target_os = "android")]
    {
        android_bridge::unregister(app).await
    }
}

/// Mobile `plugin:push|status` command.
#[tauri::command]
pub(crate) async fn status<R: Runtime>(app: AppHandle<R>) -> Result<PushStatusPayload, String> {
    #[cfg(target_os = "ios")]
    {
        crate::ios::status(app).await
    }
    #[cfg(target_os = "android")]
    {
        android_bridge::status(app).await
    }
}

/// Mobile `plugin:push|ready` command: marks frontend listeners attached and flushes buffered
/// cold-start `push-token` then `push-tapped` events.
#[tauri::command]
pub(crate) fn ready<R: Runtime>(app: AppHandle<R>) {
    app.state::<EventBuffer>().ready(&app);
}
