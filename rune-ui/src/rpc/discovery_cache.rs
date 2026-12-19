//! Bounded LRU cache for SHA-256-verified OpenRPC discovery documents
//! (port of `rpc/discovery-cache.ts`).

use std::sync::{Arc, Mutex, OnceLock};

use serde_json::json;

use crate::rpc::discovery::{Capabilities, DiscoveryDocument};

const ENTRY_VERSION: u32 = 1;
const DEFAULT_MAX_ENTRIES: usize = 3;

/// Build a collision-free cache key from `rpc.capabilities` without any URLs or tokens.
/// Includes `schemaHash`, wire protocol major/minor, and ordered plugin list so an engine
/// switch, upgrade, or plugin change never reuses a stale document.
pub fn discovery_cache_key(capabilities: &Capabilities) -> String {
    let plugins: Vec<&str> = capabilities
        .plugins
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    json!([
        ENTRY_VERSION,
        capabilities.schema_hash,
        capabilities.protocol_version.major,
        capabilities.protocol_version.minor,
        plugins,
    ])
    .to_string()
}

/// Bounded in-memory LRU cache of verified [`DiscoveryDocument`]s.
///
/// Reconnects to the same engine hit memory synchronously and skip `rpc.discover`.
pub struct DiscoveryCache {
    max_entries: usize,
    entries: Vec<(String, Arc<DiscoveryDocument>)>,
}

impl Default for DiscoveryCache {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ENTRIES)
    }
}

impl DiscoveryCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            entries: Vec::new(),
        }
    }

    /// Synchronous LRU lookup; promotes hit to most-recently-used.
    pub fn get(&mut self, key: &str) -> Option<Arc<DiscoveryDocument>> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(pos);
        let doc = entry.1.clone();
        self.entries.push(entry);
        Some(doc)
    }

    /// Insert a verified document and evict the oldest entry when above `max_entries`.
    pub fn set(&mut self, key: String, doc: Arc<DiscoveryDocument>) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries.remove(pos);
        }
        self.entries.push((key, doc));
        while self.entries.len() > self.max_entries {
            self.entries.remove(0);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Process-wide discovery cache shared across reconnects and RPC client instances.
pub fn shared_discovery_cache() -> &'static Mutex<DiscoveryCache> {
    static CACHE: OnceLock<Mutex<DiscoveryCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(DiscoveryCache::default()))
}
