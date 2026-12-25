//! Live `models.dev` catalog projection, 3-layer merge, disk cache, metadata, and diffing.
//!
//! Pure data and local file I/O only — no network or async runtime (design 02 §1, 256 D1).
//! The HTTP fetcher, periodic scheduler, and file watcher live in `crates/agent/src/catalog_refresh.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Catalog, Provider};

/// Upstream models.dev catalog JSON endpoint (default when `agent.model_catalog.url` is unset).
pub const DEFAULT_MODELS_DEV_URL: &str = "https://models.dev/api.json";

/// Cached trimmed models.dev catalog filename under `<data_dir>`.
pub const MODELS_DEV_FILE: &str = "models.dev.json";

/// Fetch metadata sidecar filename under `<data_dir>`.
pub const MODELS_DEV_META_FILE: &str = "models.dev.meta.json";

/// Maximum accepted response body size when fetching models.dev (32 MiB).
pub const MAX_CATALOG_BYTES: usize = 32 * 1024 * 1024;

/// Minimum routable providers required in a remote `models.dev` fetch before replacing the cache.
pub const MIN_FETCHED_PROVIDERS: usize = 5;

/// Minimum total models required in a remote `models.dev` fetch before replacing the cache.
pub const MIN_FETCHED_MODELS: usize = 20;

/// Which base catalog layer is currently active beneath user `models.json`.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CatalogSource {
    /// Compiled-in `crates/models/data/models.json` offline fallback.
    #[default]
    Bundled,
    /// Runtime-fetched `<data_dir>/models.dev.json`.
    Fetched,
}

/// Outcome of a successful conditional GET refresh against `models.dev`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CatalogRefreshOutcome {
    /// A new catalog payload was fetched and persisted.
    Updated,
    /// Upstream answered `304 Not Modified` (or the fetched snapshot had no model changes).
    NotModified,
}

/// Models added and removed for a single provider across a catalog refresh.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ProviderCatalogDiff {
    /// Provider id (`anthropic`, `openai`, ...).
    pub provider: String,
    /// Model ids added to this provider, sorted lexicographically.
    pub added: Vec<String>,
    /// Model ids removed from this provider, sorted lexicographically.
    pub removed: Vec<String>,
}

/// Persisted sidecar metadata in `<data_dir>/models.dev.meta.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CatalogMeta {
    /// Last successful fetch or `304 Not Modified` confirmation (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched_at_ms: Option<u64>,
    /// Last fetch attempt timestamp, whether succeeded or failed (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_attempt_at_ms: Option<u64>,
    /// Last HTTP `ETag` returned by `models.dev` for conditional `If-None-Match` GETs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// Last HTTP `Last-Modified` header returned by `models.dev` for conditional
    /// `If-Modified-Since` GETs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    /// Error from the most recent failed refresh; cleared on the next success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Timestamp of `last_error` (Unix ms); cleared on the next success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_at_ms: Option<u64>,
    /// Timestamp when a refresh last changed at least one model (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_changed_at_ms: Option<u64>,
    /// Per-provider additions and removals from the last refresh that changed models.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub last_diff: Vec<ProviderCatalogDiff>,
}

/// `<data_dir>/models.dev.json`.
pub fn fetched_path(data_dir: &Path) -> PathBuf {
    data_dir.join(MODELS_DEV_FILE)
}

/// `<data_dir>/models.dev.meta.json`.
pub fn meta_path(data_dir: &Path) -> PathBuf {
    data_dir.join(MODELS_DEV_META_FILE)
}

const EMPTY_CATALOG_ERR: &str = "models.dev catalog is empty";

fn trim_models_dev_map(
    all: BTreeMap<String, serde_json::Value>,
) -> Result<BTreeMap<String, Provider>, String> {
    let mut kept = BTreeMap::new();
    for (id, value) in all {
        if !crate::ROUTABLE.contains(&id.as_str()) {
            continue;
        }
        let mut p = Provider::deserialize(&value).map_err(|e| format!("provider {id}: {e}"))?;
        if p.id.is_empty() {
            p.id = id.clone();
        }
        if id == "opencode" {
            p.models
                .retain(|mid, _| crate::zen_override(mid) != Some(None));
        }
        for (mid, m) in &mut p.models {
            let raw_m = &value["models"][mid.as_str()];
            m.image = raw_m["modalities"]["input"]
                .as_array()
                .is_some_and(|inputs| inputs.iter().any(|v| v == "image"));
            m.protocol = Some(match (id.as_str(), crate::zen_override(mid)) {
                ("opencode", Some(Some(proto))) => proto,
                _ => crate::Protocol::from_npm(
                    raw_m["provider"]["npm"]
                        .as_str()
                        .or_else(|| value["npm"].as_str()),
                ),
            });
            m.canonical = raw_m["canonical_model_id"].as_str().map(str::to_owned);
        }
        if !p.models.is_empty() {
            kept.insert(id, p);
        }
    }
    crate::populate_cache_write_1h(&mut kept);
    if kept.is_empty() || kept.values().all(|p| p.models.is_empty()) {
        return Err(EMPTY_CATALOG_ERR.to_owned());
    }
    Ok(kept)
}

fn is_raw_models_dev(all: &BTreeMap<String, serde_json::Value>) -> bool {
    all.iter().any(|(id, value)| {
        !crate::ROUTABLE.contains(&id.as_str())
            || value.get("npm").is_some()
            || value
                .get("models")
                .and_then(serde_json::Value::as_object)
                .is_some_and(|models| {
                    models
                        .values()
                        .any(|model| model.get("modalities").is_some())
                })
    })
}

fn provider_model_ids<'a>(catalog: &'a Catalog, provider: &str) -> BTreeSet<&'a str> {
    catalog
        .providers
        .get(provider)
        .map(|p| p.models.keys().map(String::as_str).collect())
        .unwrap_or_default()
}

/// Project raw `models.dev/api.json` text into the routable `BTreeMap<String, Provider>`.
///
/// Shared by the runtime fetcher and `crates/models/src/bin/trim.rs` (design 256 D2):
/// - keeps only providers in [`crate::ROUTABLE`];
/// - excludes `opencode` models where [`crate::zen_override`] returns `Some(None)`;
/// - sets `Model::image` from `modalities.input` containing `"image"`;
/// - sets `Model::protocol` from `zen_override` (on `opencode`) or `Protocol::from_npm`;
/// - sets `Model::canonical` from `canonical_model_id`;
/// - populates 1-hour cache-write rates for Anthropic models;
/// - rejects empty results (0 providers or 0 models total) with `"models.dev catalog is empty"`.
pub fn trim_models_dev(raw: &str) -> Result<BTreeMap<String, Provider>, String> {
    let all: BTreeMap<String, serde_json::Value> =
        serde_json::from_str(raw).map_err(|e| format!("parse models.dev catalog: {e}"))?;
    trim_models_dev_map(all)
}

/// Validate that a remote `models.dev` fetch contains enough routable providers and models
/// to safely replace `<data_dir>/models.dev.json`.
pub fn validate_fetched_catalog(providers: &BTreeMap<String, Provider>) -> Result<(), String> {
    let provider_count = providers.len();
    let model_count: usize = providers.values().map(|p| p.models.len()).sum();
    if provider_count == 0 || model_count == 0 {
        return Err(EMPTY_CATALOG_ERR.to_owned());
    }
    if provider_count < MIN_FETCHED_PROVIDERS || model_count < MIN_FETCHED_MODELS {
        return Err(format!(
            "models.dev catalog too small ({provider_count} providers, {model_count} models; need at least {MIN_FETCHED_PROVIDERS} providers and {MIN_FETCHED_MODELS} models)"
        ));
    }
    Ok(())
}

/// Parse `<data_dir>/models.dev.json`, accepting either the trimmed `BTreeMap<String, Provider>`
/// written by theuth OR a raw `models.dev/api.json` dropped manually by a user (design 256 D3).
///
/// Rejects malformed JSON and empty catalogs (`"models.dev catalog is empty"`).
pub fn parse_fetched_file(raw: &str) -> Result<BTreeMap<String, Provider>, String> {
    let all: BTreeMap<String, serde_json::Value> =
        serde_json::from_str(raw).map_err(|e| format!("parse models.dev.json: {e}"))?;
    if is_raw_models_dev(&all) {
        return trim_models_dev_map(all);
    }
    let mut providers: BTreeMap<String, Provider> =
        serde_json::from_str(raw).map_err(|e| format!("parse models.dev.json: {e}"))?;
    providers.retain(|_, p| !p.models.is_empty());
    if providers.is_empty() {
        return Err(EMPTY_CATALOG_ERR.to_owned());
    }
    crate::populate_cache_write_1h(&mut providers);
    Ok(providers)
}

/// Load `<data_dir>/models.dev.json` if present and valid; logs a warning and returns `None`
/// if unreadable, malformed, truncated, or empty so the caller falls back to `BUNDLED`.
pub fn load_fetched_overlay(data_dir: &Path) -> Option<BTreeMap<String, Provider>> {
    let path = fetched_path(data_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "ignoring unreadable models.dev.json"
            );
            return None;
        }
    };
    match parse_fetched_file(&text) {
        Ok(map) => Some(map),
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "ignoring invalid models.dev.json"
            );
            None
        }
    }
}

/// Whether `<data_dir>/models.dev.json` currently loads as a valid live overlay.
pub fn active_source(data_dir: &Path) -> CatalogSource {
    if load_fetched_overlay(data_dir).is_some() {
        CatalogSource::Fetched
    } else {
        CatalogSource::Bundled
    }
}

/// Apply Layer 2 (`fetched`) over Layer 1 (`base` = bundled) before Layer 3 (`user` `models.json`).
///
/// Design 256 D4:
/// - for each `(pid, mut p)` in `fetched`, skip if `p.models.is_empty()` (keep bundled fallback);
/// - if `p.id.is_empty()`, fill `pid`;
/// - if `base` has `existing`, keep `existing.name` / `existing.env` when `p` leaves them empty;
/// - replace `base[pid]` with `p` so both upstream additions and upstream removals apply.
pub fn apply_fetched_layer(
    base: &mut BTreeMap<String, Provider>,
    fetched: BTreeMap<String, Provider>,
) {
    for (pid, mut p) in fetched {
        if p.models.is_empty() {
            continue;
        }
        if p.id.is_empty() {
            p.id = pid.clone();
        }
        if let Some(existing) = base.get(&pid) {
            if p.name.is_empty() {
                p.name = existing.name.clone();
            }
            if p.env.is_empty() {
                p.env = existing.env.clone();
            }
        }
        base.insert(pid, p);
    }
}

/// Atomically write the trimmed `models.dev` catalog to `<data_dir>/models.dev.json`.
pub fn write_fetched_catalog(
    data_dir: &Path,
    providers: &BTreeMap<String, Provider>,
) -> Result<(), String> {
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let mut text = serde_json::to_string_pretty(providers).map_err(|e| e.to_string())?;
    text.push('\n');
    platform::files::write_atomic(&fetched_path(data_dir), text.as_bytes())
        .map_err(|e| e.to_string())
}

/// Read `<data_dir>/models.dev.meta.json`; returns [`CatalogMeta::default`] if missing or invalid
/// (logging a warning on corrupt JSON).
pub fn read_meta(data_dir: &Path) -> CatalogMeta {
    let path = meta_path(data_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return CatalogMeta::default(),
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "ignoring unreadable models.dev.meta.json"
            );
            return CatalogMeta::default();
        }
    };
    match serde_json::from_str(&text) {
        Ok(meta) => meta,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "ignoring invalid models.dev.meta.json"
            );
            CatalogMeta::default()
        }
    }
}

/// Atomically write `<data_dir>/models.dev.meta.json`.
pub fn write_meta(data_dir: &Path, meta: &CatalogMeta) -> Result<(), String> {
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let mut text = serde_json::to_string_pretty(meta).map_err(|e| e.to_string())?;
    text.push('\n');
    platform::files::write_atomic(&meta_path(data_dir), text.as_bytes()).map_err(|e| e.to_string())
}

/// Compute sorted per-provider added/removed model ids between `before` and `after`.
///
/// Account alias blocks (`Catalog::alias_of(pid).is_some()`) and providers with no changes
/// are omitted. Output is sorted by `provider`.
pub fn diff_catalogs(before: &Catalog, after: &Catalog) -> Vec<ProviderCatalogDiff> {
    let mut providers: BTreeSet<&str> = BTreeSet::new();
    for pid in before.providers.keys() {
        if before.alias_of(pid).is_none() && after.alias_of(pid).is_none() {
            providers.insert(pid.as_str());
        }
    }
    for pid in after.providers.keys() {
        if before.alias_of(pid).is_none() && after.alias_of(pid).is_none() {
            providers.insert(pid.as_str());
        }
    }
    let mut out = Vec::new();
    for pid in providers {
        let (added, removed) = diff_provider(before, after, pid);
        if !added.is_empty() || !removed.is_empty() {
            out.push(ProviderCatalogDiff {
                provider: pid.to_owned(),
                added,
                removed,
            });
        }
    }
    out
}

/// Compute sorted `(added, removed)` model ids for one `provider` between `before` and `after`.
pub fn diff_provider(
    before: &Catalog,
    after: &Catalog,
    provider: &str,
) -> (Vec<String>, Vec<String>) {
    let before_ids = provider_model_ids(before, provider);
    let after_ids = provider_model_ids(after, provider);
    let added = after_ids
        .difference(&before_ids)
        .copied()
        .map(str::to_owned)
        .collect();
    let removed = before_ids
        .difference(&after_ids)
        .copied()
        .map(str::to_owned)
        .collect();
    (added, removed)
}
