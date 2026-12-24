//! Live `models.dev` catalog projection, 3-layer merge, disk cache, metadata, and diffing.
//!
//! Pure data and local file I/O only — no network or async runtime (design 02 §1, 255 D1).
//! The HTTP fetcher, periodic scheduler, and file watcher live in `crates/agent/src/catalog_refresh.rs`.
//!
//! **FROZEN CONTRACT (L1 owns implementation of `todo!()` bodies).**

use std::collections::BTreeMap;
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

/// Project raw `models.dev/api.json` text into the routable `BTreeMap<String, Provider>`.
///
/// Shared by the runtime fetcher and `crates/models/src/bin/trim.rs` (design 255 D2):
/// - keeps only providers in [`crate::ROUTABLE`];
/// - excludes `opencode` models where [`crate::zen_override`] returns `Some(None)`;
/// - sets `Model::image` from `modalities.input` containing `"image"`;
/// - sets `Model::protocol` from `zen_override` (on `opencode`) or `Protocol::from_npm`;
/// - sets `Model::canonical` from `canonical_model_id`;
/// - populates 1-hour cache-write rates for Anthropic models;
/// - rejects empty results (0 providers or 0 models total) with `"models.dev catalog is empty"`.
pub fn trim_models_dev(raw: &str) -> Result<BTreeMap<String, Provider>, String> {
    todo!("L1: implement trim_models_dev")
}

/// Parse `<data_dir>/models.dev.json`, accepting either the trimmed `BTreeMap<String, Provider>`
/// written by theuth OR a raw `models.dev/api.json` dropped manually by a user (design 255 D3).
///
/// Rejects malformed JSON and empty catalogs (`"models.dev catalog is empty"`).
pub fn parse_fetched_file(raw: &str) -> Result<BTreeMap<String, Provider>, String> {
    todo!("L1: implement parse_fetched_file")
}

/// Load `<data_dir>/models.dev.json` if present and valid; logs a warning and returns `None`
/// if unreadable, malformed, truncated, or empty so the caller falls back to `BUNDLED`.
pub fn load_fetched_overlay(data_dir: &Path) -> Option<BTreeMap<String, Provider>> {
    todo!("L1: implement load_fetched_overlay")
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
/// Design 255 D4:
/// - for each `(pid, mut p)` in `fetched`, skip if `p.models.is_empty()` (keep bundled fallback);
/// - if `p.id.is_empty()`, fill `pid`;
/// - if `base` has `existing`, keep `existing.name` / `existing.env` when `p` leaves them empty;
/// - replace `base[pid]` with `p` so both upstream additions and upstream removals apply.
pub fn apply_fetched_layer(
    base: &mut BTreeMap<String, Provider>,
    fetched: BTreeMap<String, Provider>,
) {
    todo!("L1: implement apply_fetched_layer")
}

/// Atomically write the trimmed `models.dev` catalog to `<data_dir>/models.dev.json`.
pub fn write_fetched_catalog(
    data_dir: &Path,
    providers: &BTreeMap<String, Provider>,
) -> Result<(), String> {
    todo!("L1: implement write_fetched_catalog")
}

/// Read `<data_dir>/models.dev.meta.json`; returns [`CatalogMeta::default`] if missing or invalid
/// (logging a warning on corrupt JSON).
pub fn read_meta(data_dir: &Path) -> CatalogMeta {
    todo!("L1: implement read_meta")
}

/// Atomically write `<data_dir>/models.dev.meta.json`.
pub fn write_meta(data_dir: &Path, meta: &CatalogMeta) -> Result<(), String> {
    todo!("L1: implement write_meta")
}

/// Compute sorted per-provider added/removed model ids between `before` and `after`.
///
/// Account alias blocks (`Catalog::alias_of(pid).is_some()`) and providers with no changes
/// are omitted. Output is sorted by `provider`.
pub fn diff_catalogs(before: &Catalog, after: &Catalog) -> Vec<ProviderCatalogDiff> {
    todo!("L1: implement diff_catalogs")
}

/// Compute sorted `(added, removed)` model ids for one `provider` between `before` and `after`.
pub fn diff_provider(
    before: &Catalog,
    after: &Catalog,
    provider: &str,
) -> (Vec<String>, Vec<String>) {
    todo!("L1: implement diff_provider")
}
