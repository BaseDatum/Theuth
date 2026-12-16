//! App Group container queue bridge for the iOS/iPadOS Share Extension (`group.io.theuth.ios`).
//!
//! The Share Extension runs in a separate process with a strict memory cap and cannot boot the
//! embedded engine or dial paired harnesses directly. Instead it copies any shared files and
//! atomically writes a durable JSON record under `<app-group>/share-queue/`:
//!
//! ```text
//! <group.io.theuth.ios>/share-queue/
//!   targets.json                         # synced by main app (main chat + desks + recent chats)
//!   items/<13-digit-ts>-<uuid>.json      # atomic FIFO queue entries written by Share Extension
//!   files/<uuid>/<stored_name>           # copied images, PDFs, and arbitrary files
//! ```
//!
//! Compiled on iOS (`target_os = "ios"`) and under `#[cfg(test)]` so host unit tests verify the
//! full encode/decode, FIFO ordering, file reading, path validation, ack cleanup, and Swift wire
//! compatibility without needing a simulator.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::{Deserialize, Serialize};

/// Shared App Group identifier bound to both `io.theuth.ios` and `io.theuth.ios.ShareExtension`.
pub const APP_GROUP_ID: &str = "group.io.theuth.ios";
/// Subdirectory inside the App Group container owning the share queue and target snapshot.
pub const QUEUE_DIR_NAME: &str = "share-queue";
/// Subdirectory holding one atomic JSON file per pending share item.
pub const ITEMS_DIR_NAME: &str = "items";
/// Subdirectory holding copied file payloads per item (`files/<item_id>/<stored_name>`).
pub const FILES_DIR_NAME: &str = "files";
/// Subdirectory where unparseable JSON items are quarantined so one bad file never blocks drain.
pub const CORRUPT_DIR_NAME: &str = "corrupt";
/// Atomic target-picker snapshot written by the main app and read by the Share Extension.
pub const TARGETS_FILE_NAME: &str = "targets.json";
/// Tauri event emitted to the webview when the Share Extension posts a Darwin notification or
/// when the app returns to the foreground.
pub const SHARE_QUEUE_EVENT: &str = "ios-share-queue-updated";
/// Darwin notification posted by the Share Extension after enqueuing an item (instant drain in
/// iPad Split View / Slide Over or while the app is still awake in its background grace period).
pub const DARWIN_NOTIFICATION_NAME: &str = "io.theuth.ios.shareQueueUpdated";
/// Wire schema version shared by Swift (`ShareModels.swift`), Rust, and TypeScript.
pub const SCHEMA_VERSION: u32 = 1;

fn default_version() -> u32 {
    SCHEMA_VERSION
}

/// Kind of chat destination presented in the Share Extension target picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareTargetKind {
    /// Fallback "Main chat" when `targets.json` has not been synced yet; resolves on drain to
    /// `theuth`'s desk (if supported) or the most recent top-level session.
    Default,
    /// A roster agent desk (e.g. `theuth`, the owner's main chat on a mesh/desktop hub).
    Desk,
    /// An existing chat session by UUID.
    Session,
    /// Start a fresh chat session on delivery.
    New,
}

/// One selectable destination in the Share Extension target picker and on each queued item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareTarget {
    pub id: String,
    pub kind: ShareTargetKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desk_name: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
}

/// Snapshot of available chat destinations synced from the main app to the Share Extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareTargetsSnapshot {
    #[serde(default = "default_version")]
    pub version: u32,
    pub updated_at_ms: i64,
    pub default_target_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_name: Option<String>,
    pub targets: Vec<ShareTarget>,
}

/// A shared web or app URL with optional page title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedUrl {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Metadata for a copied image, PDF, or file stored under `files/<item_id>/<stored_name>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedFile {
    pub stored_name: String,
    pub original_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub ext: String,
    pub bytes: u64,
    #[serde(default)]
    pub is_image: bool,
}

/// Content extracted from the iOS share sheet's `NSExtensionItem` attachments.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedPayload {
    #[serde(default)]
    pub urls: Vec<SharedUrl>,
    #[serde(default)]
    pub texts: Vec<String>,
    #[serde(default)]
    pub files: Vec<SharedFile>,
}

/// One durable queued share record written by the Share Extension and drained by the main app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedShareItem {
    #[serde(default = "default_version")]
    pub version: u32,
    pub id: String,
    /// Idempotency key passed to `send_input(..., id)` so retries across drops never duplicate.
    pub client_input_id: String,
    pub created_at_ms: i64,
    #[serde(default)]
    pub note: String,
    pub target: ShareTarget,
    pub payload: SharedPayload,
}

/// Validate a single path component (`item_id` or `stored_name`) against traversal or hidden names.
pub fn validate_segment(seg: &str) -> Result<(), String> {
    if seg.is_empty()
        || seg == "."
        || seg == ".."
        || seg.starts_with('.')
        || seg.contains('/')
        || seg.contains('\\')
        || seg.contains('\0')
    {
        return Err(format!("invalid share queue path segment: {seg:?}"));
    }
    Ok(())
}

/// Filesystem-backed App Group share queue rooted at `<container>/share-queue`.
#[derive(Debug, Clone)]
pub struct ShareQueueStore {
    root: PathBuf,
}

impl ShareQueueStore {
    /// Construct a store rooted inside an App Group container directory.
    pub fn from_container(container_root: impl AsRef<Path>) -> Self {
        Self {
            root: container_root.as_ref().join(QUEUE_DIR_NAME),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn items_dir(&self) -> PathBuf {
        self.root.join(ITEMS_DIR_NAME)
    }

    fn files_dir(&self) -> PathBuf {
        self.root.join(FILES_DIR_NAME)
    }

    fn corrupt_dir(&self) -> PathBuf {
        self.root.join(CORRUPT_DIR_NAME)
    }

    fn targets_path(&self) -> PathBuf {
        self.root.join(TARGETS_FILE_NAME)
    }

    /// Canonical filename for a queued item (`<13-digit-ts>-<id>.json`), sorting naturally in FIFO order.
    pub fn item_filename(created_at_ms: i64, id: &str) -> String {
        let ts = created_at_ms.max(0) as u64;
        format!("{ts:013}-{id}.json")
    }

    /// Atomically enqueue an item and its accompanying files (mirrors Swift `ShareQueueStore.enqueue`).
    pub fn enqueue_item(
        &self,
        item: &QueuedShareItem,
        files: &[(&str, &[u8])],
    ) -> Result<PathBuf, String> {
        validate_segment(&item.id)?;
        let items_dir = self.items_dir();
        fs::create_dir_all(&items_dir).map_err(|e| format!("create share items dir: {e}"))?;

        if !files.is_empty() {
            let item_files = self.files_dir().join(&item.id);
            fs::create_dir_all(&item_files).map_err(|e| format!("create share files dir: {e}"))?;
            for (name, bytes) in files {
                validate_segment(name)?;
                let dst = item_files.join(name);
                fs::write(&dst, bytes).map_err(|e| format!("write share file {name}: {e}"))?;
            }
        }

        let json = serde_json::to_vec_pretty(item)
            .map_err(|e| format!("serialize queued share item: {e}"))?;
        let final_name = Self::item_filename(item.created_at_ms, &item.id);
        let tmp_path = items_dir.join(format!(".tmp-{}.json", item.id));
        let final_path = items_dir.join(final_name);
        fs::write(&tmp_path, &json).map_err(|e| format!("write temp share item: {e}"))?;
        fs::rename(&tmp_path, &final_path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!("commit share item: {e}")
        })?;
        Ok(final_path)
    }

    /// List all pending share items in FIFO order. Unparseable `.json` files are quarantined under
    /// `corrupt/` so a single malformed file never stalls delivery of valid items.
    pub fn list_items(&self) -> Result<Vec<QueuedShareItem>, String> {
        let items_dir = self.items_dir();
        if !items_dir.exists() {
            return Ok(Vec::new());
        }
        let mut paths = Vec::new();
        let entries = fs::read_dir(&items_dir).map_err(|e| format!("read share items dir: {e}"))?;
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if name_str.starts_with('.') || !name_str.ends_with(".json") {
                continue;
            }
            paths.push((name_str.to_owned(), entry.path()));
        }
        paths.sort_by(|a, b| a.0.cmp(&b.0));

        let mut items = Vec::with_capacity(paths.len());
        for (name, path) in paths {
            let bytes = match fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!(file = %name, error = %e, "skipping unreadable share queue file");
                    continue;
                }
            };
            match serde_json::from_slice::<QueuedShareItem>(&bytes) {
                Ok(item) => {
                    if validate_segment(&item.id).is_ok() {
                        items.push(item);
                    } else {
                        tracing::warn!(file = %name, id = %item.id, "quarantining share item with invalid id");
                        self.quarantine(&path, &name);
                    }
                }
                Err(e) => {
                    tracing::warn!(file = %name, error = %e, "quarantining corrupt share queue item");
                    self.quarantine(&path, &name);
                }
            }
        }
        Ok(items)
    }

    fn quarantine(&self, path: &Path, name: &str) {
        let corrupt = self.corrupt_dir();
        if fs::create_dir_all(&corrupt).is_ok() {
            let _ = fs::rename(path, corrupt.join(name));
        }
    }

    /// Read a queued file attachment as standard base64 for RPC `put_attachment`.
    pub fn read_file_base64(&self, item_id: &str, stored_name: &str) -> Result<String, String> {
        validate_segment(item_id)?;
        validate_segment(stored_name)?;
        let path = self.files_dir().join(item_id).join(stored_name);
        let bytes = fs::read(&path)
            .map_err(|e| format!("read queued attachment {item_id}/{stored_name}: {e}"))?;
        Ok(BASE64_STANDARD.encode(bytes))
    }

    /// Acknowledge delivery of `item_id`: deletes its JSON record and its `files/<item_id>/` dir.
    /// Idempotent — returns `Ok(false)` when already removed.
    pub fn ack_item(&self, item_id: &str) -> Result<bool, String> {
        validate_segment(item_id)?;
        let mut removed = false;
        let items_dir = self.items_dir();
        if items_dir.exists() {
            let suffix = format!("-{item_id}.json");
            let exact = format!("{item_id}.json");
            let entries =
                fs::read_dir(&items_dir).map_err(|e| format!("read share items dir: {e}"))?;
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                if name_str == exact || name_str.ends_with(&suffix) {
                    if let Err(e) = fs::remove_file(entry.path())
                        && e.kind() != std::io::ErrorKind::NotFound
                    {
                        return Err(format!("remove share item {name_str}: {e}"));
                    }
                    removed = true;
                }
            }
        }
        let files_dir = self.files_dir().join(item_id);
        if files_dir.exists() {
            if let Err(e) = fs::remove_dir_all(&files_dir)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(format!("remove share files for {item_id}: {e}"));
            }
            removed = true;
        }
        Ok(removed)
    }

    /// Atomically persist the target-picker snapshot for the Share Extension to read.
    pub fn write_targets(&self, snapshot: &ShareTargetsSnapshot) -> Result<(), String> {
        fs::create_dir_all(&self.root).map_err(|e| format!("create share queue root: {e}"))?;
        let json = serde_json::to_vec_pretty(snapshot)
            .map_err(|e| format!("serialize share targets: {e}"))?;
        let nonce: u64 = rand::random();
        let tmp_path = self.root.join(format!(".targets.{nonce:016x}.tmp"));
        let final_path = self.targets_path();
        fs::write(&tmp_path, &json).map_err(|e| format!("write temp share targets: {e}"))?;
        fs::rename(&tmp_path, &final_path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!("commit share targets: {e}")
        })?;
        Ok(())
    }

    /// Read the synced target snapshot, returning `Ok(None)` when not yet written.
    pub fn read_targets(&self) -> Result<Option<ShareTargetsSnapshot>, String> {
        let path = self.targets_path();
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(&path).map_err(|e| format!("read share targets: {e}"))?;
        let snapshot = serde_json::from_slice::<ShareTargetsSnapshot>(&bytes)
            .map_err(|e| format!("parse share targets: {e}"))?;
        Ok(Some(snapshot))
    }
}

// ---------------------------------------------------------------------------
// iOS App Group resolution, Darwin notification observer, and Tauri commands
// ---------------------------------------------------------------------------

#[cfg(target_os = "ios")]
mod ios_native {
    use std::ffi::{CString, c_void};
    use std::path::PathBuf;
    use std::sync::OnceLock;

    use objc2_foundation::{NSFileManager, NSString};
    use tauri::{AppHandle, Emitter as _};

    use super::{
        APP_GROUP_ID, DARWIN_NOTIFICATION_NAME, SHARE_QUEUE_EVENT, ShareQueueStore,
    };

    /// Resolve the shared App Group container directory for `group.io.theuth.ios`.
    pub(crate) fn store() -> Result<ShareQueueStore, String> {
        let group_id = NSString::from_str(APP_GROUP_ID);
        let url = NSFileManager::defaultManager()
            .containerURLForSecurityApplicationGroupIdentifier(&group_id)
            .ok_or_else(|| {
                format!(
                    "App Group container `{APP_GROUP_ID}` unavailable (check provisioning entitlements)"
                )
            })?;
        let path_ns = url
            .path()
            .ok_or_else(|| format!("App Group container `{APP_GROUP_ID}` has no filesystem path"))?;
        Ok(ShareQueueStore::from_container(PathBuf::from(
            path_ns.to_string(),
        )))
    }

    // CoreFoundation Darwin notification center bindings (public Apple API).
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

    /// Global `AppHandle` for the process-lifetime Darwin notification observer.
    static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
    /// Sentinel pointer identifying our observer registration to CoreFoundation.
    static OBSERVER_TOKEN: u8 = 0;

    unsafe extern "C" fn darwin_callback(
        _center: CFNotificationCenterRef,
        _observer: *mut c_void,
        _name: CFStringRef,
        _object: *const c_void,
        _user_info: CFDictionaryRef,
    ) {
        if let Some(app) = APP_HANDLE.get() {
            let _ = app.emit(SHARE_QUEUE_EVENT, ());
        }
    }

    /// Install the Darwin notification observer so shares made while the app is live (e.g. iPad
    /// Split View) trigger immediate queue drain without waiting for a foreground transition.
    pub(crate) fn init(app: &AppHandle) {
        if APP_HANDLE.set(app.clone()).is_err() {
            return;
        }
        let Ok(c_name) = CString::new(DARWIN_NOTIFICATION_NAME) else {
            return;
        };
        // SAFETY: CoreFoundation public API; `OBSERVER_TOKEN` is a static sentinel address and
        // `cf_name` is released immediately after registration (CoreFoundation retains it).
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
                (&raw const OBSERVER_TOKEN).cast(),
                darwin_callback,
                cf_name,
                std::ptr::null(),
                CF_NOTIFICATION_SUSPENSION_BEHAVIOR_DELIVER_IMMEDIATELY,
            );
            CFRelease(cf_name);
        }
    }

    /// Unregister the Darwin notification observer on exit.
    pub(crate) fn shutdown() {
        let Ok(c_name) = CString::new(DARWIN_NOTIFICATION_NAME) else {
            return;
        };
        // SAFETY: matches `init` registration using the same static sentinel pointer.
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
            CFNotificationCenterRemoveObserver(
                center,
                (&raw const OBSERVER_TOKEN).cast(),
                cf_name,
                std::ptr::null(),
            );
            CFRelease(cf_name);
        }
    }

    /// Notify the webview to check the App Group share queue (called on app resume/focus).
    pub(crate) fn notify_changed(app: &AppHandle) {
        let _ = app.emit(SHARE_QUEUE_EVENT, ());
    }
}

#[cfg(target_os = "ios")]
pub(crate) use ios_native::{init, notify_changed, shutdown};

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn share_queue_list() -> Result<Vec<QueuedShareItem>, String> {
    ios_native::store()?.list_items()
}

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn share_queue_read_file(item_id: String, stored_name: String) -> Result<String, String> {
    ios_native::store()?.read_file_base64(&item_id, &stored_name)
}

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn share_queue_ack(item_id: String) -> Result<bool, String> {
    ios_native::store()?.ack_item(&item_id)
}

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn share_targets_sync(snapshot: ShareTargetsSnapshot) -> Result<(), String> {
    ios_native::store()?.write_targets(&snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_container(label: &str) -> PathBuf {
        let nonce: u64 = rand::random();
        let dir = std::env::temp_dir().join(format!("theuth-share-queue-{label}-{nonce:016x}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_target() -> ShareTarget {
        ShareTarget {
            id: "desk:theuth".into(),
            kind: ShareTargetKind::Desk,
            engine_id: Some("engine-mac".into()),
            session_id: Some("0196a1b2-c3d4-7000-8000-000000000001".into()),
            desk_name: Some("theuth".into()),
            title: "theuth".into(),
            subtitle: Some("Main chat".into()),
        }
    }

    fn sample_item(id: &str, created_at_ms: i64, note: &str) -> QueuedShareItem {
        QueuedShareItem {
            version: SCHEMA_VERSION,
            id: id.into(),
            client_input_id: format!("client-{id}"),
            created_at_ms,
            note: note.into(),
            target: sample_target(),
            payload: SharedPayload {
                urls: vec![SharedUrl {
                    url: "https://example.com/article".into(),
                    title: Some("An Example Article".into()),
                }],
                texts: vec!["Key takeaway".into()],
                files: vec![SharedFile {
                    stored_name: "01_report.pdf".into(),
                    original_name: "Quarterly Report.pdf".into(),
                    mime_type: Some("application/pdf".into()),
                    ext: "pdf".into(),
                    bytes: 11,
                    is_image: false,
                }],
            },
        }
    }

    #[test]
    fn enqueue_list_fifo_read_file_and_ack_cleans_everything() {
        let root = temp_container("fifo");
        let store = ShareQueueStore::from_container(&root);

        assert!(store.list_items().unwrap().is_empty());

        let second = sample_item("item-b", 1_734_313_602_000, "remind me Friday");
        let first = sample_item("item-a", 1_734_313_601_000, "Save this for later");

        // Enqueue out of timestamp order to verify lexicographical FIFO ordering.
        store
            .enqueue_item(&second, &[("01_report.pdf", b"%PDF-second")])
            .unwrap();
        store
            .enqueue_item(&first, &[("01_report.pdf", b"%PDF-first!")])
            .unwrap();

        let listed = store.list_items().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, "item-a");
        assert_eq!(listed[1].id, "item-b");
        assert_eq!(listed[0].note, "Save this for later");
        assert_eq!(listed[1].note, "remind me Friday");

        let b64 = store.read_file_base64("item-a", "01_report.pdf").unwrap();
        let decoded = BASE64_STANDARD.decode(b64).unwrap();
        assert_eq!(decoded, b"%PDF-first!");

        // Ack removes only item-a and its files dir; item-b stays durable.
        assert!(store.ack_item("item-a").unwrap());
        assert!(!store.ack_item("item-a").unwrap()); // idempotent
        assert!(!store.root().join("files/item-a").exists());

        let remaining = store.list_items().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, "item-b");
        assert!(store.root().join("files/item-b/01_report.pdf").exists());

        assert!(store.ack_item("item-b").unwrap());
        assert!(store.list_items().unwrap().is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn targets_snapshot_atomic_roundtrip() {
        let root = temp_container("targets");
        let store = ShareQueueStore::from_container(&root);

        assert_eq!(store.read_targets().unwrap(), None);

        let snap = ShareTargetsSnapshot {
            version: SCHEMA_VERSION,
            updated_at_ms: 1_734_313_700_000,
            default_target_id: "desk:theuth".into(),
            engine_name: Some("Studio Mac".into()),
            targets: vec![
                sample_target(),
                ShareTarget {
                    id: "new".into(),
                    kind: ShareTargetKind::New,
                    engine_id: Some("engine-mac".into()),
                    session_id: None,
                    desk_name: None,
                    title: "New chat".into(),
                    subtitle: Some("Start a fresh conversation".into()),
                },
            ],
        };
        store.write_targets(&snap).unwrap();
        assert_eq!(store.read_targets().unwrap(), Some(snap));

        // No stray temp files left behind.
        let names: Vec<String> = fs::read_dir(store.root())
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        assert_eq!(names, vec!["targets.json"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_item_is_quarantined_without_blocking_valid_items() {
        let root = temp_container("corrupt");
        let store = ShareQueueStore::from_container(&root);

        let valid = sample_item("good-1", 1_734_313_605_000, "Save this for later");
        store.enqueue_item(&valid, &[]).unwrap();

        let bad_path = store.root().join("items/0000000000001-bad.json");
        fs::write(&bad_path, b"{not valid json").unwrap();

        // Hidden temp file (simulating in-flight atomic write) must be ignored, not quarantined.
        let tmp_path = store.root().join("items/.tmp-inflight.json");
        fs::write(&tmp_path, b"partial").unwrap();

        let listed = store.list_items().unwrap();
        assert_eq!(listed, vec![valid]);
        assert!(!bad_path.exists());
        assert!(store.root().join("corrupt/0000000000001-bad.json").exists());
        assert!(tmp_path.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_path_traversal_segments() {
        let root = temp_container("traversal");
        let store = ShareQueueStore::from_container(&root);

        for bad in ["", ".", "..", "../secret", "a/b", "a\\b", ".hidden", "a\0b"] {
            assert!(validate_segment(bad).is_err(), "expected err for {bad:?}");
            assert!(store.read_file_base64(bad, "ok.png").is_err());
            assert!(store.read_file_base64("ok-id", bad).is_err());
            assert!(store.ack_item(bad).is_err());
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_exact_swift_wire_json_format() {
        // Matches the JSON encoded by `ShareExtension/Shared/ShareModels.swift`.
        let swift_json = r#"{
          "version": 1,
          "id": "E621E1F8-C36C-495A-93FC-0C247A3E6E5F",
          "client_input_id": "A1234567-89AB-CDEF-0123-456789ABCDEF",
          "created_at_ms": 1765849500123,
          "note": "Save this for later",
          "target": {
            "id": "default",
            "kind": "default",
            "title": "Main chat",
            "subtitle": "theuth"
          },
          "payload": {
            "urls": [
              { "url": "https://theuth.io/docs", "title": "theuth docs" }
            ],
            "texts": [],
            "files": [
              {
                "stored_name": "01_photo.jpg",
                "original_name": "IMG_0042.JPG",
                "mime_type": "image/jpeg",
                "ext": "jpg",
                "bytes": 48210,
                "is_image": true
              }
            ]
          }
        }"#;

        let parsed: QueuedShareItem = serde_json::from_str(swift_json).unwrap();
        assert_eq!(parsed.version, 1);
        assert_eq!(parsed.target.kind, ShareTargetKind::Default);
        assert_eq!(parsed.target.engine_id, None);
        assert_eq!(parsed.payload.urls.len(), 1);
        assert_eq!(parsed.payload.urls[0].title.as_deref(), Some("theuth docs"));
        assert_eq!(parsed.payload.files.len(), 1);
        assert!(parsed.payload.files[0].is_image);
        assert_eq!(parsed.payload.files[0].ext, "jpg");
    }
}
