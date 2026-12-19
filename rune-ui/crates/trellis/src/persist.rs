//! Persistence (`PersistConfig`, `StorageBackend`, `MemoryStorage`, `FileStorage`),
//! `prepare_document` (`onMissingType: drop | placeholder`), and canonical `stable_json`
//! mirroring `@danfessler/trellis` `workspace.ts` 1:1.
//! Owned by lane `trellis-persist-keys`.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::model::{LayoutDocument, MissingTypePolicy, ViewTypeDefinition};

#[derive(Clone, Debug, PartialEq)]
pub struct PersistConfig {
    pub key: String,
    pub version: Option<serde_json::Value>,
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
#[derive(Clone, Debug)]
pub struct FileStorage {
    pub dir: PathBuf,
}

impl FileStorage {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }
}

impl StorageBackend for FileStorage {
    fn get_item(&self, key: &str) -> Option<String> {
        todo!("trellis-persist-keys: FileStorage::get_item")
    }
    fn set_item(&mut self, key: &str, value: &str) {
        todo!("trellis-persist-keys: FileStorage::set_item")
    }
    fn remove_item(&mut self, key: &str) {
        todo!("trellis-persist-keys: FileStorage::remove_item")
    }
}

/// Load a persisted `LayoutDocument`, returning `None` on missing key, invalid JSON,
/// `schema != 1`, or `version` mismatch.
pub fn load_persisted(
    storage: &dyn StorageBackend,
    config: &PersistConfig,
) -> Option<LayoutDocument> {
    todo!("trellis-persist-keys: load_persisted")
}

pub fn save_persisted(
    storage: &mut dyn StorageBackend,
    config: &PersistConfig,
    doc: &LayoutDocument,
) {
    todo!("trellis-persist-keys: save_persisted")
}

/// Sanitize `input` and apply `missing_policy` (`Drop` closes unknown view types;
/// `Placeholder` keeps them so the workspace renders `view_placeholder`).
pub fn prepare_document(
    input: LayoutDocument,
    known_types: &std::collections::BTreeMap<String, ViewTypeDefinition>,
    missing_policy: MissingTypePolicy,
) -> LayoutDocument {
    todo!("trellis-persist-keys: prepare_document")
}

/// Key-sorted deterministic JSON encoding used by `ReusePolicy::Params` (`stableJson`).
pub fn stable_json(value: &serde_json::Value) -> String {
    todo!("trellis-persist-keys: stable_json")
}
