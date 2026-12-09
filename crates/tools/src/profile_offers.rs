//! 245: Pending `suggested_profile` offers from plugins (`plugin.yaml`) and MCP servers
//! (`mcp/*.json` or `mcp/config.yaml`).
//!
//! Offers persist in `<data_dir>/profiles/_offers.yaml` (prefixed with `_` so it can never
//! collide with a valid profile name `[a-z0-9][a-z0-9_-]*` and is ignored by profile YAML
//! listing). Offers are NEVER applied silently: no profile, agent, or loadout changes until
//! the owner explicitly accepts via [`accept_profile_offer`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::profiles::{Profile, normalize_profile, profiles_dir, put_profile_raw};

/// File name inside `<data_dir>/profiles/` storing pending, dismissed, and accepted offers.
pub const OFFERS_FILE: &str = "_offers.yaml";

/// One pending `suggested_profile` offer from an external plugin or MCP server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ProfileOffer {
    /// Deterministic offer identifier derived from `(source, content_sha256)`.
    pub id: String,
    /// Source that proposed this profile: `"plugin:<name>"` or `"mcp:<server>"`.
    pub source: String,
    /// Normalized suggested profile (same shape accepted by `profile_put`).
    pub profile: Profile,
    /// SHA-256 hex digest of the canonicalized `profile` JSON, used for deduplication.
    pub content_sha256: String,
    /// Unix timestamp in milliseconds when this offer was recorded.
    pub offered_at_ms: i64,
}

/// Outcome of calling [`record_profile_offer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OfferRecordOutcome {
    /// Newly recorded pending offer (written to `_offers.yaml`).
    Created(ProfileOffer),
    /// Identical `(source, content_sha256)` was already pending.
    AlreadyPending(ProfileOffer),
    /// Identical `(source, content_sha256)` was previously dismissed by the owner.
    AlreadyDismissed,
    /// Identical `(source, content_sha256)` was previously accepted by the owner.
    AlreadyAccepted,
}

/// Persisted contents of `<data_dir>/profiles/_offers.yaml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct OfferStore {
    /// Pending offers keyed by `ProfileOffer::id`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pending: BTreeMap<String, ProfileOffer>,
    /// Dedupe keys (`"<source>:<content_sha256>"`) dismissed by the owner.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    dismissed: BTreeSet<String>,
    /// Dedupe keys (`"<source>:<content_sha256>"`) accepted by the owner.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    accepted: BTreeSet<String>,
    /// Profile name -> source (`"plugin:<name>"` / `"mcp:<server>"`) for profiles currently
    /// created by accepting an offer (cleared if manually overwritten or deleted).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    accepted_profiles: BTreeMap<String, String>,
}

/// Process-local lock serializing read-modify-write updates to `_offers.yaml`.
fn offers_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Path to `<data_dir>/profiles/_offers.yaml`.
#[must_use]
pub fn offers_path(data_dir: &Path) -> PathBuf {
    profiles_dir(data_dir).join(OFFERS_FILE)
}

fn load_store(data_dir: &Path) -> Result<OfferStore, String> {
    let path = offers_path(data_dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(OfferStore::default()),
        Err(e) => return Err(format!("read profile offers: {e}")),
    };
    if raw.trim().is_empty() {
        return Ok(OfferStore::default());
    }
    serde_yaml::from_str(&raw).map_err(|e| format!("parse profile offers: {e}"))
}

fn save_store(data_dir: &Path, store: &OfferStore) -> Result<(), String> {
    let dir = profiles_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create profiles directory: {e}"))?;
    let path = offers_path(data_dir);
    let yaml =
        serde_yaml::to_string(store).map_err(|e| format!("serialize profile offers: {e}"))?;
    platform::files::write_atomic(&path, yaml.as_bytes())
        .map_err(|e| format!("write profile offers: {e}"))
}

/// Turn an arbitrary plugin or MCP server name into a valid fallback profile slug
/// (`[a-z0-9][a-z0-9_-]*`, max 64 chars) when `suggested_profile.name` is omitted.
#[must_use]
pub fn fallback_profile_name(source: &str) -> String {
    let raw = source
        .strip_prefix("plugin:")
        .or_else(|| source.strip_prefix("mcp:"))
        .unwrap_or(source);
    let mut slug = String::new();
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || lower == '-' || lower == '_' {
            slug.push(lower);
        } else {
            slug.push('-');
        }
    }
    let trimmed = slug.trim_matches(|c| c == '-' || c == '_');
    let mut out = if trimmed.is_empty() {
        "suggested".to_owned()
    } else {
        trimmed.to_owned()
    };
    out.truncate(64);
    out
}

/// Canonical content hash of a normalized [`Profile`].
fn content_sha256(profile: &Profile) -> Result<String, String> {
    let bytes = serde_json::to_vec(profile)
        .map_err(|e| format!("serialize suggested profile for hash: {e}"))?;
    Ok(platform::sha256::hex(&bytes))
}

fn dedupe_key(source: &str, sha256: &str) -> String {
    format!("{source}:{sha256}")
}

fn offer_id(source: &str, sha256: &str) -> String {
    let short = sha256.get(..12).unwrap_or(sha256);
    format!("{source}:{short}")
}

/// Validate and normalize a `suggested_profile` entry for `source` (`plugin:<name>` or
/// `mcp:<server>`). If `profile.name` is blank, defaults to [`fallback_profile_name`].
pub fn normalize_suggested_profile(source: &str, mut profile: Profile) -> Result<Profile, String> {
    if profile.name.trim().is_empty() {
        profile.name = fallback_profile_name(source);
    }
    normalize_profile(profile)
}

/// Record a `suggested_profile` from `source` (`"plugin:<name>"` or `"mcp:<server>"`) as a
/// pending offer in `<data_dir>/profiles/_offers.yaml`.
///
/// Deduplication rules:
/// - If `(source, content_sha256)` was already dismissed or accepted, does nothing.
/// - If `(source, content_sha256)` is already pending, returns the existing offer without
///   rewriting.
/// - If `source` had a *different* older pending offer, replaces that older pending offer
///   with the new content.
/// - NEVER creates a profile or mutates any agent or session loadout.
pub fn record_profile_offer(
    data_dir: &Path,
    source: &str,
    suggested: Profile,
) -> Result<OfferRecordOutcome, String> {
    let source = source.trim();
    if source.is_empty() {
        return Err("profile offer source must not be empty".into());
    }
    let normalized = normalize_suggested_profile(source, suggested)?;
    let sha = content_sha256(&normalized)?;
    let key = dedupe_key(source, &sha);
    let id = offer_id(source, &sha);

    let _guard = offers_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut store = load_store(data_dir)?;

    if store.dismissed.contains(&key) {
        return Ok(OfferRecordOutcome::AlreadyDismissed);
    }
    if store.accepted.contains(&key) {
        return Ok(OfferRecordOutcome::AlreadyAccepted);
    }
    if let Some(existing) = store.pending.get(&id) {
        return Ok(OfferRecordOutcome::AlreadyPending(existing.clone()));
    }

    // Replace any superseded pending offer from the same source.
    store.pending.retain(|_, o| o.source != source);

    let offer = ProfileOffer {
        id: id.clone(),
        source: source.to_owned(),
        profile: normalized,
        content_sha256: sha,
        offered_at_ms: chrono::Utc::now().timestamp_millis(),
    };
    store.pending.insert(id, offer.clone());
    save_store(data_dir, &store)?;
    Ok(OfferRecordOutcome::Created(offer))
}

/// List all pending profile offers, ordered deterministically by `(offered_at_ms, id)`.
pub fn list_profile_offers(data_dir: &Path) -> Result<Vec<ProfileOffer>, String> {
    let _guard = offers_lock().lock().unwrap_or_else(|e| e.into_inner());
    let store = load_store(data_dir)?;
    let mut offers: Vec<ProfileOffer> = store.pending.into_values().collect();
    offers.sort_by(|a, b| {
        a.offered_at_ms
            .cmp(&b.offered_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(offers)
}

/// Accept a pending profile offer by `id`: creates `<data_dir>/profiles/<name>.yaml` through
/// the exact same validation/write path as `put_profile`, records the offer as accepted so it
/// is not re-offered for the same source+content, and returns the normalized [`Profile`].
pub fn accept_profile_offer(data_dir: &Path, id: &str) -> Result<Profile, String> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err("profile offer id must not be empty".into());
    }
    let _guard = offers_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut store = load_store(data_dir)?;
    let offer = store
        .pending
        .remove(trimmed)
        .ok_or_else(|| format!("unknown profile offer `{trimmed}`"))?;
    let created = put_profile_raw(data_dir, offer.profile)?;
    let key = dedupe_key(&offer.source, &offer.content_sha256);
    store.accepted.insert(key);
    store
        .accepted_profiles
        .insert(created.name.clone(), offer.source);
    save_store(data_dir, &store)?;
    Ok(created)
}

/// Dismiss a pending profile offer by `id`: removes it from pending offers and records
/// `(source, content_sha256)` in the dismissed set so the same offer is not re-offered.
pub fn dismiss_profile_offer(data_dir: &Path, id: &str) -> Result<(), String> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err("profile offer id must not be empty".into());
    }
    let _guard = offers_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut store = load_store(data_dir)?;
    let offer = store
        .pending
        .remove(trimmed)
        .ok_or_else(|| format!("unknown profile offer `{trimmed}`"))?;
    let key = dedupe_key(&offer.source, &offer.content_sha256);
    store.dismissed.insert(key);
    save_store(data_dir, &store)?;
    Ok(())
}

/// Return the set of profile names currently originating from accepted offers.
pub(crate) fn accepted_profile_names(data_dir: &Path) -> BTreeSet<String> {
    let _guard = offers_lock().lock().unwrap_or_else(|e| e.into_inner());
    load_store(data_dir)
        .map(|s| s.accepted_profiles.into_keys().collect())
        .unwrap_or_default()
}

/// Clear offer-origin tracking for `name` when the user manually edits or deletes it.
pub(crate) fn clear_accepted_profile_origin(data_dir: &Path, name: &str) {
    let _guard = offers_lock().lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(mut store) = load_store(data_dir)
        && store.accepted_profiles.remove(name).is_some()
    {
        let _ = save_store(data_dir, &store);
    }
}
