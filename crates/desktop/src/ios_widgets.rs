//! App Group & Keychain bridge for the iOS/iPadOS Agent Widgets Extension (`group.io.theuth.ios`).
//!
//! Shares `<group.io.theuth.ios>/widgets/` with `WidgetExtension` (`io.theuth.ios.WidgetExtension`):
//!
//! ```text
//! <group.io.theuth.ios>/widgets/
//!   specs.json                       # synced [WidgetSpec] (widget picker options + layouts)
//!   snapshots/<widget_id>.json       # last-good WidgetSnapshot per widget
//!   push-token.json                  # WidgetKit push token written by TheuthWidgetPushHandler
//!   mailbox-config.json              # non-secret relay URL / engine_id / device_id
//!   pending-actions/<ts>-<id>.json   # fallback FIFO queue for deck_action taps
//!   pending-open-url.json            # open_url handoff written by OpenWidgetURLIntent
//! ```
//!
//! Pairing private keys are NEVER written to the App Group filesystem; `widget_credentials_sync`
//! forwards them directly to `TheuthWidgetBridge.saveKeychainCredentials` in the shared Keychain
//! access group (`$(AppIdentifierPrefix)io.theuth.ios`).
//!
//! Compiled on iOS (`target_os = "ios"`) and under `#[cfg(test)]` so host unit tests verify the
//! full JSON contract, atomic writes, FIFO action drain, pending URL consumption, and path safety.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Shared App Group identifier reused from `ShareExtension`.
pub const APP_GROUP_ID: &str = "group.io.theuth.ios";
/// Subdirectory under the App Group container owning widget specs, snapshots, and queues.
pub const WIDGETS_DIR_NAME: &str = "widgets";
pub const SPECS_FILE_NAME: &str = "specs.json";
pub const SNAPSHOTS_DIR_NAME: &str = "snapshots";
pub const PUSH_TOKEN_FILE_NAME: &str = "push-token.json";
pub const MAILBOX_CONFIG_FILE_NAME: &str = "mailbox-config.json";
pub const PENDING_ACTIONS_DIR_NAME: &str = "pending-actions";
pub const PENDING_OPEN_URL_FILE_NAME: &str = "pending-open-url.json";

/// Darwin notifications posted by `WidgetExtension`.
pub const DARWIN_PUSH_TOKEN_UPDATED: &str = "io.theuth.ios.widgetPushTokenUpdated";
pub const DARWIN_ACTION_QUEUED: &str = "io.theuth.ios.widgetActionQueued";
pub const DARWIN_OPEN_URL: &str = "io.theuth.ios.widgetOpenURL";

/// Tauri events emitted to the iOS webview.
pub const WIDGET_PUSH_TOKEN_EVENT: &str = "ios-widget-push-token";
pub const WIDGET_ACTION_QUEUED_EVENT: &str = "ios-widget-action-queued";
pub const WIDGET_OPEN_URL_EVENT: &str = "ios-widget-open-url";

/// Shared contract `WidgetSpec` (kept flexible on `layout`/`data` so engine additions pass through).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidgetSpec {
    pub id: String,
    pub name: String,
    #[serde(default = "default_rev")]
    pub rev: u64,
    #[serde(default)]
    pub families: Vec<String>,
    pub layout: Value,
    #[serde(default)]
    pub data: Option<Value>,
    #[serde(default)]
    pub refresh: Option<Value>,
    #[serde(default)]
    pub tap: Option<Value>,
    #[serde(default)]
    pub created_by: Option<String>,
    #[serde(default)]
    pub updated_ms: Option<i64>,
}

fn default_rev() -> u64 {
    1
}

/// Shared contract `WidgetSnapshot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidgetSnapshot {
    pub widget_id: String,
    #[serde(default = "default_rev")]
    pub rev: u64,
    pub generated_ms: i64,
    pub layout: Value,
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub stale_after_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tap: Option<Value>,
}

/// Persisted WidgetKit push token written by `TheuthWidgetPushHandler`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WidgetPushTokenRecord {
    pub token: String,
    pub app: String,
    pub topic: String,
    pub sandbox: bool,
    #[serde(default)]
    pub widget_ids: Vec<String>,
    pub updated_at_ms: i64,
}

/// Queued `deck_action` written by `DeckActionWidgetIntent` when relay uplink is unavailable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedWidgetAction {
    pub id: String,
    pub request_id: String,
    pub widget_id: String,
    pub deck: String,
    pub action: String,
    #[serde(default)]
    pub args: Option<Value>,
    pub created_at_ms: i64,
}

/// Pending URL handoff written by `OpenWidgetURLIntent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWidgetOpenUrl {
    pub url: String,
    pub created_at_ms: i64,
}

/// Non-secret relay mailbox config persisted in the App Group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WidgetMailboxConfig {
    pub engine_id: String,
    pub device_id: String,
    pub relay_url: String,
    pub updated_at_ms: i64,
}

/// Sensitive pairing credentials stored ONLY in the shared iOS Keychain access group.
#[derive(Clone, Serialize, Deserialize)]
pub struct WidgetMailboxCredentials {
    pub engine_id: String,
    pub device_id: String,
    pub device_pub_b64: String,
    pub device_priv_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox_key_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox_token_b64: Option<String>,
    pub relay_url: String,
}

impl std::fmt::Debug for WidgetMailboxCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WidgetMailboxCredentials")
            .field("engine_id", &self.engine_id)
            .field("device_id", &self.device_id)
            .field("device_priv_b64", &"<redacted>")
            .field("has_mailbox_key", &self.mailbox_key_b64.is_some())
            .field("has_mailbox_token", &self.mailbox_token_b64.is_some())
            .field("relay_url", &self.relay_url)
            .finish()
    }
}

/// Validate a single filename/id segment against path traversal or hidden names.
pub fn validate_segment(seg: &str) -> Result<(), String> {
    if seg.is_empty()
        || seg == "."
        || seg == ".."
        || seg.starts_with('.')
        || seg.contains('/')
        || seg.contains('\\')
        || seg.contains('\0')
    {
        return Err(format!("invalid widget path segment: {seg:?}"));
    }
    Ok(())
}

/// Filesystem handle rooted at `<container>/widgets/`.
pub struct WidgetAppGroupStore {
    root: PathBuf,
}

impl WidgetAppGroupStore {
    pub fn from_container(container: impl AsRef<Path>) -> Self {
        Self {
            root: container.as_ref().join(WIDGETS_DIR_NAME),
        }
    }

    pub fn specs_path(&self) -> PathBuf {
        self.root.join(SPECS_FILE_NAME)
    }

    pub fn snapshots_dir(&self) -> PathBuf {
        self.root.join(SNAPSHOTS_DIR_NAME)
    }

    pub fn push_token_path(&self) -> PathBuf {
        self.root.join(PUSH_TOKEN_FILE_NAME)
    }

    pub fn mailbox_config_path(&self) -> PathBuf {
        self.root.join(MAILBOX_CONFIG_FILE_NAME)
    }

    pub fn pending_actions_dir(&self) -> PathBuf {
        self.root.join(PENDING_ACTIONS_DIR_NAME)
    }

    pub fn pending_open_url_path(&self) -> PathBuf {
        self.root.join(PENDING_OPEN_URL_FILE_NAME)
    }

    fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
        let dir = path
            .parent()
            .ok_or_else(|| format!("missing parent directory for {}", path.display()))?;
        fs::create_dir_all(dir).map_err(|e| format!("create widget dir {}: {e}", dir.display()))?;
        let nonce: u64 = rand::random();
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
        let tmp = dir.join(format!(".{name}.{nonce:016x}.tmp"));
        fs::write(&tmp, bytes).map_err(|e| format!("write temp widget file: {e}"))?;
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("commit widget file {}: {e}", path.display())
        })
    }

    pub fn write_specs(&self, specs: &[WidgetSpec]) -> Result<(), String> {
        for s in specs {
            validate_segment(&s.id)?;
        }
        let bytes =
            serde_json::to_vec(specs).map_err(|e| format!("serialize widget specs: {e}"))?;
        Self::write_atomic(&self.specs_path(), &bytes)
    }

    pub fn read_specs(&self) -> Result<Vec<WidgetSpec>, String> {
        let path = self.specs_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let bytes = fs::read(&path).map_err(|e| format!("read widget specs: {e}"))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("parse widget specs: {e}"))
    }

    pub fn write_snapshot(&self, snapshot: &WidgetSnapshot) -> Result<(), String> {
        validate_segment(&snapshot.widget_id)?;
        let path = self
            .snapshots_dir()
            .join(format!("{}.json", snapshot.widget_id));
        let bytes =
            serde_json::to_vec(snapshot).map_err(|e| format!("serialize widget snapshot: {e}"))?;
        Self::write_atomic(&path, &bytes)
    }

    pub fn read_snapshot(&self, widget_id: &str) -> Result<Option<WidgetSnapshot>, String> {
        validate_segment(widget_id)?;
        let path = self.snapshots_dir().join(format!("{widget_id}.json"));
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(&path).map_err(|e| format!("read widget snapshot: {e}"))?;
        let snap =
            serde_json::from_slice(&bytes).map_err(|e| format!("parse widget snapshot: {e}"))?;
        Ok(Some(snap))
    }

    pub fn read_push_token(&self) -> Result<Option<WidgetPushTokenRecord>, String> {
        let path = self.push_token_path();
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(&path).map_err(|e| format!("read widget push token: {e}"))?;
        let rec =
            serde_json::from_slice(&bytes).map_err(|e| format!("parse widget push token: {e}"))?;
        Ok(Some(rec))
    }

    pub fn write_mailbox_config(&self, cfg: &WidgetMailboxConfig) -> Result<(), String> {
        let bytes =
            serde_json::to_vec(cfg).map_err(|e| format!("serialize mailbox config: {e}"))?;
        Self::write_atomic(&self.mailbox_config_path(), &bytes)
    }

    pub fn list_pending_actions(&self) -> Result<Vec<QueuedWidgetAction>, String> {
        let dir = self.pending_actions_dir();
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut items = Vec::new();
        let entries = fs::read_dir(&dir).map_err(|e| format!("read widget actions dir: {e}"))?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if name_str.starts_with('.') || !name_str.ends_with(".json") {
                continue;
            }
            if let Ok(bytes) = fs::read(entry.path())
                && let Ok(action) = serde_json::from_slice::<QueuedWidgetAction>(&bytes)
            {
                items.push(action);
            }
        }
        items.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(items)
    }

    pub fn ack_action(&self, action_id: &str) -> Result<bool, String> {
        validate_segment(action_id)?;
        let dir = self.pending_actions_dir();
        if !dir.exists() {
            return Ok(false);
        }
        let suffix = format!("-{action_id}.json");
        let exact = format!("{action_id}.json");
        let mut removed = false;
        let entries = fs::read_dir(&dir).map_err(|e| format!("read widget actions dir: {e}"))?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if name_str == exact || name_str.ends_with(&suffix) {
                if let Err(e) = fs::remove_file(entry.path())
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    return Err(format!("remove widget action {name_str}: {e}"));
                }
                removed = true;
            }
        }
        Ok(removed)
    }

    pub fn take_pending_open_url(&self) -> Result<Option<PendingWidgetOpenUrl>, String> {
        let path = self.pending_open_url_path();
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(&path).map_err(|e| format!("read pending widget url: {e}"))?;
        let _ = fs::remove_file(&path);
        let rec = serde_json::from_slice::<PendingWidgetOpenUrl>(&bytes)
            .map_err(|e| format!("parse pending widget url: {e}"))?;
        Ok(Some(rec))
    }
}

// ---------------------------------------------------------------------------
// iOS App Group resolution, Darwin notification observers, ObjC WidgetBridge
// ---------------------------------------------------------------------------

#[cfg(target_os = "ios")]
mod ios_native {
    use std::ffi::{CString, c_void};
    use std::path::PathBuf;
    use std::sync::OnceLock;

    use objc2::msg_send;
    use objc2::runtime::{AnyClass, Bool};
    use objc2_foundation::{NSData, NSFileManager, NSString};
    use tauri::{AppHandle, Emitter as _};

    use super::{
        APP_GROUP_ID, DARWIN_ACTION_QUEUED, DARWIN_OPEN_URL, DARWIN_PUSH_TOKEN_UPDATED,
        WIDGET_ACTION_QUEUED_EVENT, WIDGET_OPEN_URL_EVENT, WIDGET_PUSH_TOKEN_EVENT,
        WidgetAppGroupStore, WidgetMailboxCredentials,
    };

    pub(crate) fn store() -> Result<WidgetAppGroupStore, String> {
        let group_id = NSString::from_str(APP_GROUP_ID);
        let url = NSFileManager::defaultManager()
            .containerURLForSecurityApplicationGroupIdentifier(&group_id)
            .ok_or_else(|| {
                format!(
                    "App Group container `{APP_GROUP_ID}` unavailable (check provisioning entitlements)"
                )
            })?;
        let path_ns = url.path().ok_or_else(|| {
            format!("App Group container `{APP_GROUP_ID}` has no filesystem path")
        })?;
        Ok(WidgetAppGroupStore::from_container(PathBuf::from(
            path_ns.to_string(),
        )))
    }

    pub(crate) fn reload_widgets(kind: Option<&str>) {
        let Some(cls) = AnyClass::get(c"TheuthWidgetBridge") else {
            return;
        };
        unsafe {
            match kind {
                Some(k) if !k.is_empty() => {
                    let ns = NSString::from_str(k);
                    let _: () = msg_send![cls, reloadKind: &*ns];
                }
                _ => {
                    let _: () = msg_send![cls, reloadAll];
                }
            }
        }
    }

    pub(crate) fn sync_current_push_token() {
        if let Some(cls) = AnyClass::get(c"TheuthWidgetBridge") {
            unsafe {
                let _: () = msg_send![cls, syncCurrentPushToken];
            }
        }
    }

    pub(crate) fn save_keychain_credentials(
        creds: &WidgetMailboxCredentials,
    ) -> Result<(), String> {
        let json = serde_json::to_vec(creds)
            .map_err(|e| format!("serialize widget mailbox credentials: {e}"))?;
        let Some(cls) = AnyClass::get(c"TheuthWidgetBridge") else {
            return Err("TheuthWidgetBridge class unavailable".to_owned());
        };
        let ns_data = NSData::with_bytes(&json);
        let ok: Bool = unsafe { msg_send![cls, saveKeychainCredentials: &*ns_data] };
        if ok.as_bool() {
            Ok(())
        } else {
            Err("failed to persist widget mailbox credentials in shared Keychain".to_owned())
        }
    }

    pub(crate) fn delete_keychain_credentials() -> Result<(), String> {
        let Some(cls) = AnyClass::get(c"TheuthWidgetBridge") else {
            return Ok(());
        };
        let _: Bool = unsafe { msg_send![cls, deleteKeychainCredentials] };
        Ok(())
    }

    type CFNotificationCenterRef = *mut c_void;
    type CFStringRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFNotificationCallback = unsafe extern "C" fn(
        center: CFNotificationCenterRef,
        observer: *mut c_void,
        name: CFStringRef,
        object: *const c_void,
        user_info: CFDictionaryRef,
    );

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const CF_NOTIFICATION_SUSPENSION_BEHAVIOR_DELIVER_IMMEDIATELY: isize = 4;

    unsafe extern "C" {
        fn CFNotificationCenterGetDarwinNotifyCenter() -> CFNotificationCenterRef;
        fn CFNotificationCenterAddObserver(
            center: CFNotificationCenterRef,
            observer: *const c_void,
            call_back: CFNotificationCallback,
            name: CFStringRef,
            object: *const c_void,
            suspension_behavior: isize,
        );
        fn CFNotificationCenterRemoveObserver(
            center: CFNotificationCenterRef,
            observer: *const c_void,
            name: CFStringRef,
            object: *const c_void,
        );
        fn CFStringCreateWithCString(
            alloc: CFAllocatorRef,
            c_str: *const std::ffi::c_char,
            encoding: u32,
        ) -> CFStringRef;
        fn CFRelease(cf: *const c_void);
    }

    static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
    static TOKEN_OBSERVER: u8 = 0;
    static ACTION_OBSERVER: u8 = 0;
    static URL_OBSERVER: u8 = 0;

    fn handle_pending_open_url(app: &AppHandle) {
        let Ok(st) = store() else { return };
        let Ok(Some(pending)) = st.take_pending_open_url() else {
            return;
        };
        if let Ok(parsed) = tauri::Url::parse(&pending.url)
            && let Some(route) = crate::deep_link_route(&parsed)
        {
            let _ = app.emit("navigate", route);
            return;
        }
        let _ = app.emit(WIDGET_OPEN_URL_EVENT, pending.url);
    }

    unsafe extern "C" fn on_push_token(
        _center: CFNotificationCenterRef,
        _observer: *mut c_void,
        _name: CFStringRef,
        _object: *const c_void,
        _user_info: CFDictionaryRef,
    ) {
        if let Some(app) = APP_HANDLE.get() {
            let _ = app.emit(WIDGET_PUSH_TOKEN_EVENT, ());
        }
    }

    unsafe extern "C" fn on_action_queued(
        _center: CFNotificationCenterRef,
        _observer: *mut c_void,
        _name: CFStringRef,
        _object: *const c_void,
        _user_info: CFDictionaryRef,
    ) {
        if let Some(app) = APP_HANDLE.get() {
            let _ = app.emit(WIDGET_ACTION_QUEUED_EVENT, ());
        }
    }

    unsafe extern "C" fn on_open_url(
        _center: CFNotificationCenterRef,
        _observer: *mut c_void,
        _name: CFStringRef,
        _object: *const c_void,
        _user_info: CFDictionaryRef,
    ) {
        if let Some(app) = APP_HANDLE.get() {
            handle_pending_open_url(app);
        }
    }

    fn add_observer(name: &str, token: *const u8, cb: CFNotificationCallback) {
        let Ok(c_name) = CString::new(name) else {
            return;
        };
        unsafe {
            let center = CFNotificationCenterGetDarwinNotifyCenter();
            if center.is_null() {
                return;
            }
            let cf_name = CFStringCreateWithCString(
                std::ptr::null(),
                c_name.as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            );
            if cf_name.is_null() {
                return;
            }
            CFNotificationCenterAddObserver(
                center,
                token.cast(),
                cb,
                cf_name,
                std::ptr::null(),
                CF_NOTIFICATION_SUSPENSION_BEHAVIOR_DELIVER_IMMEDIATELY,
            );
            CFRelease(cf_name);
        }
    }

    fn remove_observer(name: &str, token: *const u8) {
        let Ok(c_name) = CString::new(name) else {
            return;
        };
        unsafe {
            let center = CFNotificationCenterGetDarwinNotifyCenter();
            if center.is_null() {
                return;
            }
            let cf_name = CFStringCreateWithCString(
                std::ptr::null(),
                c_name.as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            );
            if cf_name.is_null() {
                return;
            }
            CFNotificationCenterRemoveObserver(center, token.cast(), cf_name, std::ptr::null());
            CFRelease(cf_name);
        }
    }

    pub(crate) fn init(app: &AppHandle) {
        if APP_HANDLE.set(app.clone()).is_err() {
            return;
        }
        add_observer(
            DARWIN_PUSH_TOKEN_UPDATED,
            &raw const TOKEN_OBSERVER,
            on_push_token,
        );
        add_observer(
            DARWIN_ACTION_QUEUED,
            &raw const ACTION_OBSERVER,
            on_action_queued,
        );
        add_observer(DARWIN_OPEN_URL, &raw const URL_OBSERVER, on_open_url);
        sync_current_push_token();
        handle_pending_open_url(app);
    }

    pub(crate) fn notify_resumed(app: &AppHandle) {
        sync_current_push_token();
        handle_pending_open_url(app);
        let _ = app.emit(WIDGET_PUSH_TOKEN_EVENT, ());
        let _ = app.emit(WIDGET_ACTION_QUEUED_EVENT, ());
    }

    pub(crate) fn shutdown() {
        remove_observer(DARWIN_PUSH_TOKEN_UPDATED, &raw const TOKEN_OBSERVER);
        remove_observer(DARWIN_ACTION_QUEUED, &raw const ACTION_OBSERVER);
        remove_observer(DARWIN_OPEN_URL, &raw const URL_OBSERVER);
    }
}

#[cfg(target_os = "ios")]
pub(crate) use ios_native::{init, notify_resumed, shutdown};

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn widget_specs_sync(
    specs: Vec<WidgetSpec>,
    snapshots: Option<Vec<WidgetSnapshot>>,
) -> Result<(), String> {
    let st = ios_native::store()?;
    st.write_specs(&specs)?;
    if let Some(snaps) = snapshots {
        for snap in snaps {
            st.write_snapshot(&snap)?;
        }
    }
    ios_native::reload_widgets(None);
    Ok(())
}

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn widget_credentials_sync(
    credentials: Option<WidgetMailboxCredentials>,
) -> Result<(), String> {
    match credentials {
        Some(creds) => {
            let now_ms = chrono::Utc::now().timestamp_millis();
            let cfg = WidgetMailboxConfig {
                engine_id: creds.engine_id.clone(),
                device_id: creds.device_id.clone(),
                relay_url: creds.relay_url.clone(),
                updated_at_ms: now_ms,
            };
            ios_native::store()?.write_mailbox_config(&cfg)?;
            ios_native::save_keychain_credentials(&creds)?;
            Ok(())
        }
        None => ios_native::delete_keychain_credentials(),
    }
}

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn widget_push_token_read() -> Result<Option<WidgetPushTokenRecord>, String> {
    ios_native::sync_current_push_token();
    ios_native::store()?.read_push_token()
}

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn widget_actions_list() -> Result<Vec<QueuedWidgetAction>, String> {
    ios_native::store()?.list_pending_actions()
}

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn widget_actions_ack(action_id: String) -> Result<bool, String> {
    ios_native::store()?.ack_action(&action_id)
}

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn widget_reload(kind: Option<String>) -> Result<(), String> {
    ios_native::reload_widgets(kind.as_deref());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_container(label: &str) -> PathBuf {
        let nonce: u64 = rand::random();
        let dir = std::env::temp_dir().join(format!("theuth-ios-widgets-{label}-{nonce:016x}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn specs_and_snapshots_roundtrip_and_reject_traversal() {
        let dir = temp_container("specs");
        let store = WidgetAppGroupStore::from_container(&dir);

        let spec = WidgetSpec {
            id: "w_01JFKTEST".into(),
            name: "Cost today".into(),
            rev: 2,
            families: vec!["small".into(), "medium".into()],
            layout: json!({
                "type": "Metric",
                "label": "Today",
                "value": "{{cost.today}}",
                "delta": "-18%",
                "trend": "down"
            }),
            data: Some(json!({ "deck": "agent-costs", "key": "cost" })),
            refresh: Some(json!({ "min_interval_secs": 900 })),
            tap: Some(json!({ "open": "theuth://costs" })),
            created_by: Some("sess-1".into()),
            updated_ms: Some(1_765_920_000_000),
        };
        store.write_specs(std::slice::from_ref(&spec)).unwrap();
        assert_eq!(store.read_specs().unwrap(), vec![spec]);

        let snap = WidgetSnapshot {
            widget_id: "w_01JFKTEST".into(),
            rev: 2,
            generated_ms: 1_765_920_000_000,
            layout: json!({ "type": "Text", "text": "ok", "style": "body" }),
            data: json!({ "cost": { "today": "$4.82" } }),
            stale_after_ms: Some(3_600_000),
            tap: None,
        };
        store.write_snapshot(&snap).unwrap();
        assert_eq!(store.read_snapshot("w_01JFKTEST").unwrap(), Some(snap));

        // Traversal rejected
        assert!(store.read_snapshot("../secret").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_actions_fifo_ack_and_pending_url_take() {
        let dir = temp_container("actions");
        let store = WidgetAppGroupStore::from_container(&dir);
        fs::create_dir_all(store.pending_actions_dir()).unwrap();

        let a2 = QueuedWidgetAction {
            id: "wa_second".into(),
            request_id: "req-2".into(),
            widget_id: "w_1".into(),
            deck: "tasks".into(),
            action: "triage".into(),
            args: Some(json!({ "scope": "urgent" })),
            created_at_ms: 2_000,
        };
        let a1 = QueuedWidgetAction {
            id: "wa_first".into(),
            request_id: "req-1".into(),
            widget_id: "w_1".into(),
            deck: "costs".into(),
            action: "refresh".into(),
            args: None,
            created_at_ms: 1_000,
        };
        fs::write(
            store
                .pending_actions_dir()
                .join("0000000002000-wa_second.json"),
            serde_json::to_vec(&a2).unwrap(),
        )
        .unwrap();
        fs::write(
            store
                .pending_actions_dir()
                .join("0000000001000-wa_first.json"),
            serde_json::to_vec(&a1).unwrap(),
        )
        .unwrap();

        let list = store.list_pending_actions().unwrap();
        assert_eq!(list, vec![a1, a2.clone()]);
        assert!(store.ack_action("wa_first").unwrap());
        assert!(!store.ack_action("wa_first").unwrap());
        assert_eq!(store.list_pending_actions().unwrap(), vec![a2]);

        // Pending open URL consumed once
        fs::write(
            store.pending_open_url_path(),
            serde_json::to_vec(&PendingWidgetOpenUrl {
                url: "theuth://decks/front-page".into(),
                created_at_ms: 5_000,
            })
            .unwrap(),
        )
        .unwrap();
        let taken = store.take_pending_open_url().unwrap().unwrap();
        assert_eq!(taken.url, "theuth://decks/front-page");
        assert!(store.take_pending_open_url().unwrap().is_none());

        // Push token read
        let rec = WidgetPushTokenRecord {
            token: "aa".repeat(32),
            app: "io.theuth.ios".into(),
            topic: "io.theuth.ios.push-type.widgets".into(),
            sandbox: true,
            widget_ids: vec!["w_1".into()],
            updated_at_ms: 9_000,
        };
        fs::write(store.push_token_path(), serde_json::to_vec(&rec).unwrap()).unwrap();
        assert_eq!(store.read_push_token().unwrap(), Some(rec));

        let _ = fs::remove_dir_all(&dir);
    }
}
