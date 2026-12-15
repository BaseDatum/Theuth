//! Mobile plugin registration: links the Swift `CallPlugin` on iOS.

use serde::de::DeserializeOwned;
use tauri::{AppHandle, Runtime, plugin::PluginApi};

#[cfg(target_os = "ios")]
tauri::ios_plugin_binding!(init_plugin_call);

pub(crate) fn init<R: Runtime, C: DeserializeOwned>(
    _app: &AppHandle<R>,
    api: PluginApi<R, C>,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "ios")]
    api.register_ios_plugin(init_plugin_call)?;
    #[cfg(not(target_os = "ios"))]
    let _ = api;
    Ok(())
}
