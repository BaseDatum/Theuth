//! Desktop stub for `tauri-plugin-push` (design 42 §6.4).
//!
//! Desktop builds use local OS notifications and never register for APNs/FCM remote push.
//! Commands succeed with no-op / unsupported values so callers never error.

use crate::models::{PushPermission, PushStatusPayload, PushTokenPayload};

/// Status payload reported on desktop platforms where remote push is unsupported.
pub(crate) fn unsupported_status() -> PushStatusPayload {
    PushStatusPayload {
        supported: false,
        permission: PushPermission::Unknown,
        registered: false,
        token: None,
    }
}

/// Desktop `plugin:push|register` stub: always returns `None` (`null`).
#[tauri::command]
pub(crate) fn register() -> Option<PushTokenPayload> {
    None
}

/// Desktop `plugin:push|unregister` stub: no-op returning `()` (`null`).
#[tauri::command]
pub(crate) fn unregister() {}

/// Desktop `plugin:push|status` stub: reports `supported: false`.
#[tauri::command]
pub(crate) fn status() -> PushStatusPayload {
    unsupported_status()
}

/// Desktop `plugin:push|ready` stub: no-op returning `()` (`null`).
#[tauri::command]
pub(crate) fn ready() {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn desktop_commands_match_contract() {
        assert_eq!(register(), None);
        assert_eq!(serde_json::to_value(register()).unwrap(), json!(null));

        let () = unregister();
        let () = ready();

        let st = status();
        assert!(!st.supported);
        assert_eq!(st.permission, PushPermission::Unknown);
        assert!(!st.registered);
        assert!(st.token.is_none());
        assert_eq!(
            serde_json::to_value(&st).unwrap(),
            json!({
                "supported": false,
                "permission": "unknown",
                "registered": false,
                "token": null,
            })
        );
    }
}
