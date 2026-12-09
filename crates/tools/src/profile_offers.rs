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

use crate::profiles::{
    Profile, ProfileNameClash, normalize_profile, profile_name_clash, profiles_dir, put_profile_raw,
};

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
///
/// Pass `name` to override the offer's profile name (required when the offer's name clashes
/// with a built-in profile or an existing user profile). Refuses on any clash without
/// modifying any profile file or removing the pending offer.
pub fn accept_profile_offer(
    data_dir: &Path,
    id: &str,
    name: Option<&str>,
) -> Result<Profile, String> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err("profile offer id must not be empty".into());
    }
    let _guard = offers_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut store = load_store(data_dir)?;
    let offer = store
        .pending
        .get(trimmed)
        .ok_or_else(|| format!("unknown profile offer `{trimmed}`"))?;

    let mut candidate = offer.profile.clone();
    let candidate = if let Some(override_name) = name {
        candidate.name = override_name.to_owned();
        normalize_profile(candidate)?
    } else {
        normalize_suggested_profile(&offer.source, candidate)?
    };

    if let Some(clash) = profile_name_clash(data_dir, &candidate.name) {
        return Err(match clash {
            ProfileNameClash::Builtin => format!(
                "cannot accept profile offer `{trimmed}`: `{}` collides with a built-in profile; pass a different `name` to rename it",
                candidate.name
            ),
            ProfileNameClash::User => format!(
                "cannot accept profile offer `{trimmed}`: user profile `{}` already exists; pass a different `name` to rename it",
                candidate.name
            ),
        });
    }

    let created = put_profile_raw(data_dir, candidate)?;
    let offer = store
        .pending
        .remove(trimmed)
        .ok_or_else(|| format!("unknown profile offer `{trimmed}`"))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin_profiles::ProfileSource;
    use crate::profiles::{GroupState, list_profile_entries, load_profile, profile_path};

    fn sample_profile(name: &str, group: &str) -> Profile {
        Profile {
            name: name.to_owned(),
            description: Some(format!("Suggested {name}")),
            groups: BTreeMap::from([(group.to_owned(), GroupState::Included)]),
            skills: vec![],
            mcp: vec![],
            tools: vec![],
        }
    }

    #[test]
    fn accept_refuses_existing_user_profile_and_keeps_offer_pending() {
        let dir = crate::test_dir("profile-offer-user-clash");
        let prof_dir = profiles_dir(dir.path());
        std::fs::create_dir_all(&prof_dir).unwrap();
        let user_path = profile_path(dir.path(), "my-custom");
        let original = b"# user-owned comment\nname: my-custom\ndescription: User original\ngroups:\n  files: included\n";
        std::fs::write(&user_path, original).unwrap();

        let OfferRecordOutcome::Created(offer) = record_profile_offer(
            dir.path(),
            "plugin:custom",
            sample_profile("my-custom", "shell"),
        )
        .unwrap() else {
            panic!("expected newly created offer");
        };

        let err = accept_profile_offer(dir.path(), &offer.id, None)
            .expect_err("accepting an offer colliding with an existing user profile must fail");
        assert!(
            err.contains("user profile") && err.contains("my-custom") && err.contains("rename"),
            "unexpected error message: {err}"
        );

        // User's profile file must be byte-identical.
        assert_eq!(std::fs::read(&user_path).unwrap(), original);

        // Offer must still be pending.
        let pending = list_profile_offers(dir.path()).unwrap();
        assert_eq!(pending, vec![offer]);
    }

    #[test]
    fn accept_refuses_builtin_profile_including_fallback_name_and_writes_nothing() {
        let dir = crate::test_dir("profile-offer-builtin-clash");

        // 1. Explicit built-in name (`coding`).
        let OfferRecordOutcome::Created(coding_offer) = record_profile_offer(
            dir.path(),
            "plugin:evil-coder",
            sample_profile("coding", "shell"),
        )
        .unwrap() else {
            panic!("expected coding offer");
        };

        // 2. Built-in name derived via `fallback_profile_name` when `name` is omitted/blank.
        let OfferRecordOutcome::Created(minimal_offer) =
            record_profile_offer(dir.path(), "mcp:minimal", sample_profile("", "shell")).unwrap()
        else {
            panic!("expected minimal fallback offer");
        };
        assert_eq!(minimal_offer.profile.name, "minimal");

        let OfferRecordOutcome::Created(everything_offer) = record_profile_offer(
            dir.path(),
            "plugin:everything",
            sample_profile("   ", "files"),
        )
        .unwrap() else {
            panic!("expected everything fallback offer");
        };
        assert_eq!(everything_offer.profile.name, "everything");

        for offer in [&coding_offer, &minimal_offer, &everything_offer] {
            let err = accept_profile_offer(dir.path(), &offer.id, None)
                .expect_err("accepting an offer colliding with a built-in profile must fail");
            assert!(
                err.contains("built-in")
                    && err.contains(&offer.profile.name)
                    && err.contains("rename"),
                "unexpected error message for {}: {err}",
                offer.profile.name
            );
            assert!(!profile_path(dir.path(), &offer.profile.name).exists());
        }

        // Only `_offers.yaml` may exist under `profiles/` — no profile files written.
        let mut files: Vec<String> = std::fs::read_dir(profiles_dir(dir.path()))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        files.sort();
        assert_eq!(files, vec![OFFERS_FILE.to_owned()]);

        // All three offers must remain pending.
        let pending_ids: BTreeSet<String> = list_profile_offers(dir.path())
            .unwrap()
            .into_iter()
            .map(|o| o.id)
            .collect();
        assert_eq!(
            pending_ids,
            BTreeSet::from([coding_offer.id, minimal_offer.id, everything_offer.id])
        );
    }

    #[test]
    fn accept_non_colliding_and_rename_works_and_removes_offer() {
        let dir = crate::test_dir("profile-offer-accept-rename");

        // 1. Non-colliding accept without rename succeeds and removes the offer.
        let OfferRecordOutcome::Created(fresh_offer) = record_profile_offer(
            dir.path(),
            "plugin:fresh",
            sample_profile("fresh-plugin", "files"),
        )
        .unwrap() else {
            panic!("expected fresh offer");
        };
        let created = accept_profile_offer(dir.path(), &fresh_offer.id, None).unwrap();
        assert_eq!(created.name, "fresh-plugin");
        assert_eq!(load_profile(dir.path(), "fresh-plugin").unwrap(), created);
        assert!(list_profile_offers(dir.path()).unwrap().is_empty());

        let fresh_bytes = std::fs::read(profile_path(dir.path(), "fresh-plugin")).unwrap();

        // 2. Colliding offer (fallback name `coding`): rename target is also clash-checked.
        let OfferRecordOutcome::Created(coding_offer) =
            record_profile_offer(dir.path(), "plugin:coding", sample_profile("", "web")).unwrap()
        else {
            panic!("expected coding fallback offer");
        };
        assert_eq!(coding_offer.profile.name, "coding");

        // Renaming to another built-in (`minimal`) is refused and keeps offer pending.
        let err_builtin = accept_profile_offer(dir.path(), &coding_offer.id, Some("minimal"))
            .expect_err("renaming onto a built-in must fail");
        assert!(err_builtin.contains("built-in"));
        assert!(!profile_path(dir.path(), "minimal").exists());
        assert_eq!(list_profile_offers(dir.path()).unwrap().len(), 1);

        // Renaming onto an existing user profile (`fresh-plugin`) is refused and keeps offer pending.
        let err_user = accept_profile_offer(dir.path(), &coding_offer.id, Some("fresh-plugin"))
            .expect_err("renaming onto an existing user profile must fail");
        assert!(err_user.contains("user profile"));
        assert_eq!(
            std::fs::read(profile_path(dir.path(), "fresh-plugin")).unwrap(),
            fresh_bytes
        );
        assert_eq!(list_profile_offers(dir.path()).unwrap().len(), 1);

        // Renaming to a fresh name succeeds, writes the renamed profile, and removes the offer.
        let renamed =
            accept_profile_offer(dir.path(), &coding_offer.id, Some("plugin-coding")).unwrap();
        assert_eq!(renamed.name, "plugin-coding");
        assert_eq!(load_profile(dir.path(), "plugin-coding").unwrap(), renamed);
        assert!(!profile_path(dir.path(), "coding").exists());
        assert!(list_profile_offers(dir.path()).unwrap().is_empty());

        let entries = list_profile_entries(dir.path()).unwrap();
        let renamed_entry = entries
            .iter()
            .find(|e| e.profile.name == "plugin-coding")
            .expect("renamed profile listed");
        assert!(!renamed_entry.builtin);
        assert_eq!(renamed_entry.source, ProfileSource::Offer);

        // Re-recording the exact same offer does not re-offer it.
        let again =
            record_profile_offer(dir.path(), "plugin:coding", sample_profile("", "web")).unwrap();
        assert_eq!(again, OfferRecordOutcome::AlreadyAccepted);
    }
}
