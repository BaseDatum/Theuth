//! Persistence (`PersistConfig`, `StorageBackend`, `MemoryStorage`, `FileStorage`),
//! `prepare_document` (`onMissingType: drop | placeholder`), and canonical `stable_json`
//! mirroring `@danfessler/trellis` `workspace.ts` 1:1.
//! Owned by lane `trellis-persist-keys`.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::model::{LayoutDocument, MissingTypePolicy, ViewTypeDefinition};

/// Default debounce delay (in milliseconds) used by `@danfessler/trellis` `workspace.ts:3635`.
pub const PERSIST_DEBOUNCE_MS: f64 = 120.0;

static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq)]
pub struct PersistConfig {
    pub key: String,
    pub version: Option<serde_json::Value>,
}

impl PersistConfig {
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            version: None,
        }
    }

    pub fn with_version(mut self, version: impl Into<serde_json::Value>) -> Self {
        let v = version.into();
        self.version = if v.is_null() { None } else { Some(v) };
        self
    }
}

/// Abstract key-value storage backend (replaces `window.localStorage` in Rust).
pub trait StorageBackend: Send + Sync {
    fn get_item(&self, key: &str) -> Option<String>;
    fn set_item(&mut self, key: &str, value: &str);
    fn remove_item(&mut self, key: &str);
}

#[derive(Clone, Debug, Default)]
pub struct MemoryStorage {
    pub map: HashMap<String, String>,
}

impl MemoryStorage {
    pub fn new() -> Self {
        Self::default()
    }
}

impl StorageBackend for MemoryStorage {
    fn get_item(&self, key: &str) -> Option<String> {
        self.map.get(key).cloned()
    }

    fn set_item(&mut self, key: &str, value: &str) {
        self.map.insert(key.to_string(), value.to_string());
    }

    fn remove_item(&mut self, key: &str) {
        self.map.remove(key);
    }
}

/// JSON-file-backed storage in the app's config/state directory.
///
/// Writes atomically via a unique sibling `.tmp` file + `rename` so readers never observe
/// partial writes. Skips all disk I/O when `rune::is_headless()` is true so headless `--scene`
/// / `--snap` runs remain hermetic.
#[derive(Clone, Debug)]
pub struct FileStorage {
    pub dir: PathBuf,
}

impl FileStorage {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Deterministically and injectively map an arbitrary storage key to a safe `.json` path
    /// inside `self.dir` (no path traversal or separator collisions).
    pub fn path_for(&self, key: &str) -> PathBuf {
        let encoded = encode_key_filename(key);
        self.dir.join(format!("{encoded}.json"))
    }

    /// Resolve the on-disk JSON path for `key` so host adapters can perform async disk I/O.
    pub fn path_for_key(&self, key: &str) -> PathBuf {
        self.path_for(key)
    }
}

fn encode_key_filename(key: &str) -> String {
    if key.is_empty() {
        // `%empty` can never be produced by byte-level `%XX` encoding, preserving injectivity.
        return "%empty".to_string();
    }
    let mut out = String::with_capacity(key.len());
    for (idx, &b) in key.as_bytes().iter().enumerate() {
        let safe = b.is_ascii_alphanumeric()
            || b == b'-'
            || b == b'_'
            || (b == b'.' && idx > 0);
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

impl StorageBackend for FileStorage {
    fn get_item(&self, key: &str) -> Option<String> {
        if rune::is_headless() {
            return None;
        }
        std::fs::read_to_string(self.path_for(key)).ok()
    }

    fn set_item(&mut self, key: &str, value: &str) {
        if rune::is_headless() {
            return;
        }
        if std::fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let target = self.path_for(key);
        let stem = encode_key_filename(key);
        let pid = std::process::id();
        let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = self.dir.join(format!(".{stem}.{pid}.{seq}.tmp"));
        if std::fs::write(&tmp, value.as_bytes()).is_ok() {
            if std::fs::rename(&tmp, &target).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    fn remove_item(&mut self, key: &str) {
        if rune::is_headless() {
            return;
        }
        let _ = std::fs::remove_file(self.path_for(key));
    }
}

/// Optional debounced save coordinator mirroring `workspace.ts:3625` (`120 ms` debounce timer).
#[derive(Clone, Debug)]
pub struct PersistDebouncer {
    pub debounce_ms: f64,
    pending_doc: Option<LayoutDocument>,
    scheduled_at_ms: Option<f64>,
}

impl Default for PersistDebouncer {
    fn default() -> Self {
        Self::new(PERSIST_DEBOUNCE_MS)
    }
}

impl PersistDebouncer {
    pub fn new(debounce_ms: f64) -> Self {
        Self {
            debounce_ms: debounce_ms.max(0.0),
            pending_doc: None,
            scheduled_at_ms: None,
        }
    }

    /// Record a new document snapshot to be flushed after `debounce_ms` of quiet time.
    pub fn schedule(&mut self, doc: LayoutDocument, now_ms: f64) {
        self.pending_doc = Some(doc);
        self.scheduled_at_ms = Some(now_ms);
    }

    /// Cancel any pending unsaved write (e.g. on `Workspace::reset` or `destroy`).
    pub fn cancel(&mut self) {
        self.pending_doc = None;
        self.scheduled_at_ms = None;
    }

    pub fn is_pending(&self) -> bool {
        self.pending_doc.is_some()
    }

    /// If the debounce window has elapsed, take and return the pending `LayoutDocument`
    /// without invoking synchronous storage I/O.
    pub fn take_due(&mut self, now_ms: f64) -> Option<LayoutDocument> {
        let at = self.scheduled_at_ms?;
        if now_ms - at < self.debounce_ms {
            return None;
        }
        self.scheduled_at_ms = None;
        self.pending_doc.take()
    }

    /// Flush to `storage` once `now_ms - scheduled_at_ms >= debounce_ms`. Returns `true` if flushed.
    pub fn poll(
        &mut self,
        now_ms: f64,
        storage: &mut dyn StorageBackend,
        config: &PersistConfig,
    ) -> bool {
        if let Some(doc) = self.take_due(now_ms) {
            save_persisted(storage, config, &doc);
            true
        } else {
            false
        }
    }

    /// Immediately write any queued document regardless of elapsed time.
    pub fn flush_now(
        &mut self,
        storage: &mut dyn StorageBackend,
        config: &PersistConfig,
    ) -> bool {
        self.scheduled_at_ms = None;
        if let Some(doc) = self.pending_doc.take() {
            save_persisted(storage, config, &doc);
            true
        } else {
            false
        }
    }
}

#[inline]
fn normalize_version(v: Option<&serde_json::Value>) -> Option<&serde_json::Value> {
    v.filter(|val| !val.is_null())
}

fn versions_match(a: Option<&serde_json::Value>, b: Option<&serde_json::Value>) -> bool {
    match (normalize_version(a), normalize_version(b)) {
        (None, None) => true,
        (Some(va), Some(vb)) => {
            if let (Some(na), Some(nb)) = (va.as_f64(), vb.as_f64()) {
                na == nb
            } else {
                va == vb
            }
        }
        _ => false,
    }
}

/// Load a persisted `LayoutDocument`, returning `None` on missing key, invalid JSON,
/// `schema != 1`, or `version` mismatch.
pub fn load_persisted(
    storage: &dyn StorageBackend,
    config: &PersistConfig,
) -> Option<LayoutDocument> {
    let raw = storage.get_item(&config.key)?;
    let parsed: LayoutDocument = serde_json::from_str(&raw).ok()?;
    if parsed.schema != 1 {
        return None;
    }
    if !versions_match(config.version.as_ref(), parsed.version.as_ref()) {
        return None;
    }
    Some(parsed)
}

/// Load a persisted `LayoutDocument` with an optional schema/version migration hook.
///
/// When the stored JSON parses as valid JSON but fails the strict `schema == 1` or `version`
/// match, `migrate` receives the raw parsed `serde_json::Value` and may return a migrated
/// `LayoutDocument` (whose `schema` must be `1`).
pub fn load_persisted_with_migrate<F>(
    storage: &dyn StorageBackend,
    config: &PersistConfig,
    migrate: F,
) -> Option<LayoutDocument>
where
    F: FnOnce(serde_json::Value) -> Option<LayoutDocument>,
{
    let raw = storage.get_item(&config.key)?;
    let raw_val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    if let Ok(parsed) = serde_json::from_value::<LayoutDocument>(raw_val.clone()) {
        if parsed.schema == 1 && versions_match(config.version.as_ref(), parsed.version.as_ref()) {
            return Some(parsed);
        }
    }
    let migrated = migrate(raw_val)?;
    if migrated.schema != 1 {
        return None;
    }
    Some(migrated)
}

/// Serialize and persist `doc` under `config.key`, mirroring `workspace.ts:3630`:
/// `{ ...doc, version: config.version ?? doc.version }`.
pub fn save_persisted(
    storage: &mut dyn StorageBackend,
    config: &PersistConfig,
    doc: &LayoutDocument,
) {
    let mut out = doc.clone();
    out.schema = 1;
    out.version = normalize_version(config.version.as_ref())
        .or_else(|| normalize_version(doc.version.as_ref()))
        .cloned();
    if let Ok(json) = serde_json::to_string(&out) {
        storage.set_item(&config.key, &json);
    }
}

/// Remove any persisted document stored under `config.key` (mirrors `Workspace::reset`).
pub fn clear_persisted(storage: &mut dyn StorageBackend, config: &PersistConfig) {
    storage.remove_item(&config.key);
}

/// Sanitize `input` and apply `missing_policy` (`Drop` closes unknown view types;
/// `Placeholder` keeps them so the workspace renders `view_placeholder`).
/// Mirrors `prepare(input)` in `workspace.ts:3651-3661` 1:1.
pub fn prepare_document(
    input: LayoutDocument,
    known_types: &BTreeMap<String, ViewTypeDefinition>,
    missing_policy: MissingTypePolicy,
) -> LayoutDocument {
    let mut drop_ids: Vec<String> = Vec::new();
    if matches!(missing_policy, MissingTypePolicy::Drop) {
        for (id, record) in &input.views {
            if !known_types.contains_key(&record.view_type) {
                drop_ids.push(id.clone());
            }
        }
    }
    let mut result = crate::sanitize::sanitize(input, |_| true);
    for id in &drop_ids {
        result = crate::document::close_view(&result, id);
    }
    crate::document::sync_uid_counter(&result);
    result
}

/// Key-sorted deterministic JSON encoding used by `ReusePolicy::Params` (`stableJson`).
/// Mirrors `workspace.ts:5205-5209` 1:1, sorting object keys lexicographically even if
/// `serde_json/preserve_order` is active in the workspace.
pub fn stable_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => serde_json::to_string(value).unwrap_or_default(),
        serde_json::Value::Array(items) => {
            let mut out = String::from("[");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&stable_json(item));
            }
            out.push(']');
            out
        }
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = String::from("{");
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let encoded_key = serde_json::to_string(k).unwrap_or_default();
                out.push_str(&encoded_key);
                out.push(':');
                out.push_str(&stable_json(&map[*k]));
            }
            out.push('}');
            out
        }
    }
}
