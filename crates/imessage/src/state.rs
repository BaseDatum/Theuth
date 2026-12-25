//! Persistent state, handle normalization, allowlist, thread bindings, and echo suppression.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::contract::{IMessageConfig, IMessageConfigPatch, ThreadBinding, strings};

const DEFAULT_SENT_IDS_CAP: usize = 512;
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Normalize an iMessage handle to `mailto:<lowercase>` or `tel:+<digits>`.
pub fn normalize_handle(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(strings::ERR_INVALID_HANDLE.into());
    }

    if trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"mailto:"))
    {
        return normalize_email(&trimmed[7..]);
    }

    if trimmed.contains('@') {
        return normalize_email(trimmed);
    }

    let phone_part = if trimmed
        .as_bytes()
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"tel:"))
    {
        &trimmed[4..]
    } else {
        trimmed
    };

    let stripped: String = phone_part
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '.' | '(' | ')'))
        .collect();
    if stripped.is_empty() {
        return Err(strings::ERR_INVALID_HANDLE.into());
    }

    let phone = if stripped.bytes().all(|b| b.is_ascii_digit()) {
        format!("+{stripped}")
    } else {
        stripped
    };

    let Some(digits) = phone.strip_prefix('+') else {
        return Err(strings::ERR_INVALID_HANDLE.into());
    };
    if (7..=15).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
        Ok(format!("tel:{phone}"))
    } else {
        Err(strings::ERR_INVALID_HANDLE.into())
    }
}

fn normalize_email(raw_email: &str) -> Result<String, String> {
    if raw_email.chars().any(char::is_whitespace) {
        return Err(strings::ERR_INVALID_HANDLE.into());
    }
    let lowered = raw_email.to_ascii_lowercase();
    let Some((local, domain)) = lowered.split_once('@') else {
        return Err(strings::ERR_INVALID_HANDLE.into());
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return Err(strings::ERR_INVALID_HANDLE.into());
    }
    Ok(format!("mailto:{lowered}"))
}

/// Mask an Apple ID email for display (e.g. `alice@example.com` -> `a***@example.com`).
#[must_use]
pub fn mask_apple_id(email: &str) -> String {
    let trimmed = email.trim();
    let stripped = if trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"mailto:"))
    {
        &trimmed[7..]
    } else {
        trimmed
    };
    let Some((local, domain)) = stripped.split_once('@') else {
        return "***".into();
    };
    let Some(first) = local.chars().next() else {
        return "***".into();
    };
    if domain.is_empty() {
        return "***".into();
    }
    format!("{first}***@{domain}")
}

/// Bounded FIFO window of sent message GUIDs for echo suppression.
#[derive(Debug)]
pub struct SentIds {
    order: VecDeque<String>,
    set: HashSet<String>,
    cap: usize,
}

impl Default for SentIds {
    fn default() -> Self {
        Self::new(DEFAULT_SENT_IDS_CAP)
    }
}

impl SentIds {
    /// Create a bounded FIFO window of `cap` sent GUIDs.
    #[must_use]
    pub fn new(cap: usize) -> Self {
        Self {
            order: VecDeque::with_capacity(cap),
            set: HashSet::with_capacity(cap),
            cap,
        }
    }

    /// Record a sent GUID, evicting the oldest if at capacity.
    pub fn insert(&mut self, guid: String) {
        if self.cap == 0 || self.set.contains(&guid) {
            return;
        }
        while self.order.len() >= self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
        self.set.insert(guid.clone());
        self.order.push_back(guid);
    }

    /// Whether `guid` was recently sent by this channel.
    #[must_use]
    pub fn contains(&self, guid: &str) -> bool {
        self.set.contains(guid)
    }
}

/// Persistent non-secret channel state (`config.json` + `threads.json`) in `<data_dir>/imessage/`.
#[derive(Debug)]
pub struct IMessageState {
    /// `<data_dir>/imessage/`.
    pub data_dir: PathBuf,
    /// Live configuration (merged from `config.yaml` and persisted overrides).
    pub config: IMessageConfig,
    /// `chat_id` → bound session.
    pub threads: BTreeMap<String, ThreadBinding>,
    /// Sent GUIDs for echo suppression.
    pub sent_ids: SentIds,
    /// Outbound message count since startup.
    pub sent_count: u64,
    /// Inbound message count since startup.
    pub received_count: u64,
}

impl IMessageState {
    /// Load state from `data_dir` (`config.json` + `threads.json`).
    #[must_use]
    pub fn load(data_dir: &Path) -> Self {
        let config_path = data_dir.join("config.json");
        let config = fs::read_to_string(&config_path)
            .ok()
            .and_then(|s| serde_json::from_str::<IMessageConfig>(&s).ok())
            .unwrap_or_default();

        let threads_path = data_dir.join("threads.json");
        let threads = fs::read_to_string(&threads_path)
            .ok()
            .and_then(|s| serde_json::from_str::<BTreeMap<String, ThreadBinding>>(&s).ok())
            .unwrap_or_default();

        Self {
            data_dir: data_dir.to_path_buf(),
            config,
            threads,
            sent_ids: SentIds::new(DEFAULT_SENT_IDS_CAP),
            sent_count: 0,
            received_count: 0,
        }
    }

    /// Load state from `data_dir` and authoritatively overlay every key present in `patch`
    /// (deserialized from `config.yaml`), including present-but-empty or null values.
    #[must_use]
    pub fn load_with_patch(data_dir: &Path, patch: &IMessageConfigPatch) -> Self {
        let mut st = Self::load(data_dir);
        let before = st.config.clone();

        if let Some(enabled) = patch.enabled {
            st.config.enabled = enabled;
        }
        if let Some(mock) = patch.mock {
            st.config.mock = mock;
        }
        if let Some(ref owner_opt) = patch.owner {
            match owner_opt.as_deref().map(str::trim) {
                None | Some("") => {
                    st.config.owner.clear();
                }
                Some(raw) => {
                    if let Ok(norm) = normalize_handle(raw) {
                        st.config.owner = norm.clone();
                        st.config.allowed.retain(|h| h != &norm);
                    }
                }
            }
        }
        if let Some(ref allowed_opt) = patch.allowed {
            match allowed_opt {
                None => st.config.allowed.clear(),
                Some(list) => {
                    let mut merged = Vec::new();
                    for raw in list {
                        if let Ok(norm) = normalize_handle(raw)
                            && norm != st.config.owner
                            && !merged.contains(&norm)
                        {
                            merged.push(norm);
                        }
                    }
                    st.config.allowed = merged;
                }
            }
        }
        if let Some(ref handle_opt) = patch.self_handle {
            st.config.self_handle = match handle_opt.as_deref().map(str::trim) {
                None | Some("") => None,
                Some(h) => Some(normalize_handle(h).unwrap_or_else(|_| h.to_owned())),
            };
        }
        if let Some(ref cmd_opt) = patch.baa_signer_cmd {
            match cmd_opt.as_deref().map(str::trim) {
                None | Some("") => {
                    st.config.baa_signer_cmd = None;
                }
                Some(cmd) => {
                    st.config.baa_signer_cmd = Some(cmd.to_owned());
                    if patch.baa_signer_url.is_none() {
                        st.config.baa_signer_url = None;
                    }
                }
            }
        }
        if let Some(ref url_opt) = patch.baa_signer_url {
            match url_opt.as_deref().map(str::trim) {
                None | Some("") => {
                    st.config.baa_signer_url = None;
                }
                Some(url) => {
                    st.config.baa_signer_url = Some(url.to_owned());
                    if patch.baa_signer_cmd.is_none() {
                        st.config.baa_signer_cmd = None;
                    }
                }
            }
        }

        if st.config != before && data_dir.join("config.json").is_file() {
            let _ = st.save_config();
        }
        st
    }

    /// Load state from `data_dir` and overlay settings from `cfg` authoritatively.
    #[must_use]
    pub fn load_with_config(data_dir: &Path, cfg: &IMessageConfig) -> Self {
        Self::load_with_patch(data_dir, &IMessageConfigPatch::from_config(cfg))
    }

    /// Persist `config.json` atomically at mode `0600`.
    pub fn save_config(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&self.config)
            .map_err(|e| format!("serialize config.json: {e}"))?;
        write_atomic_0600(&self.data_dir.join("config.json"), &bytes)
    }

    /// Persist `threads.json` atomically at mode `0600`.
    pub fn save_threads(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&self.threads)
            .map_err(|e| format!("serialize threads.json: {e}"))?;
        write_atomic_0600(&self.data_dir.join("threads.json"), &bytes)
    }

    /// Directory holding hydrated `imsg` protocol files (`<data_dir>/imessage/runtime/`).
    #[must_use]
    pub fn runtime_dir(&self) -> PathBuf {
        self.data_dir.join("runtime")
    }

    /// Directory holding downloaded inbound attachments (`<data_dir>/imessage/inbox/`).
    #[must_use]
    pub fn inbox_dir(&self) -> PathBuf {
        self.data_dir.join("inbox")
    }

    /// Whether `normalized_handle` is the owner or in `allowed`.
    #[must_use]
    pub fn is_authorized(&self, normalized_handle: &str) -> bool {
        (!self.config.owner.is_empty() && normalized_handle == self.config.owner)
            || self.config.allowed.iter().any(|h| h == normalized_handle)
    }

    /// Whether `normalized_handle` is the configured owner.
    #[must_use]
    pub fn is_owner(&self, normalized_handle: &str) -> bool {
        !self.config.owner.is_empty() && normalized_handle == self.config.owner
    }

    /// Validate, normalize, and persist the owner handle.
    pub fn set_owner(&mut self, raw: &str) -> Result<String, String> {
        let norm = normalize_handle(raw)?;
        self.config.owner = norm.clone();
        self.config.allowed.retain(|h| h != &norm);
        self.save_config()?;
        Ok(norm)
    }

    /// Validate, normalize, and add `raw` to the allowed list.
    pub fn allow(&mut self, raw: &str) -> Result<String, String> {
        let norm = normalize_handle(raw)?;
        if !self.config.owner.is_empty() && norm == self.config.owner {
            return Err(strings::ERR_OWNER_IS_ALREADY_OWNER.into());
        }
        if !self.config.allowed.iter().any(|h| h == &norm) {
            self.config.allowed.push(norm.clone());
        }
        self.save_config()?;
        Ok(norm)
    }

    /// Validate, normalize, and remove `raw` from the allowed list.
    pub fn remove_allowed(&mut self, raw: &str) -> Result<String, String> {
        let norm = normalize_handle(raw)?;
        let before = self.config.allowed.len();
        self.config.allowed.retain(|h| h != &norm);
        if self.config.allowed.len() == before {
            return Err(strings::ERR_HANDLE_NOT_ALLOWED.into());
        }
        self.save_config()?;
        Ok(norm)
    }

    /// Set (or clear when empty) the SEP BAA signer URL or local command and save `config.json`.
    pub fn set_baa_signer(&mut self, signer: &str) -> Result<(), String> {
        let trimmed = signer.trim();
        if trimmed.is_empty() {
            self.config.baa_signer_cmd = None;
            self.config.baa_signer_url = None;
        } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            self.config.baa_signer_url = Some(trimmed.to_owned());
            self.config.baa_signer_cmd = None;
        } else {
            self.config.baa_signer_cmd = Some(trimmed.to_owned());
            self.config.baa_signer_url = None;
        }
        self.save_config()
    }

    /// Bind `chat_id` to `session` and save `threads.json`.
    pub fn bind_thread(
        &mut self,
        chat_id: &str,
        session: &str,
        chat_kind: &str,
        title: Option<String>,
        now_ms: u64,
    ) -> Result<(), String> {
        self.threads.insert(
            chat_id.to_owned(),
            ThreadBinding {
                chat_id: chat_id.to_owned(),
                session: session.to_owned(),
                chat_kind: chat_kind.to_owned(),
                title,
                updated_ms: now_ms,
            },
        );
        self.save_threads()
    }

    /// Remove the thread binding for `chat_id` and save `threads.json`.
    pub fn unbind_thread(&mut self, chat_id: &str) -> Result<bool, String> {
        let removed = self.threads.remove(chat_id).is_some();
        if removed {
            self.save_threads()?;
        }
        Ok(removed)
    }

    /// Session bound to `chat_id`, if any.
    #[must_use]
    pub fn session_for_chat(&self, chat_id: &str) -> Option<&str> {
        self.threads.get(chat_id).map(|b| b.session.as_str())
    }

    /// Thread binding for `session`, if any.
    #[must_use]
    pub fn chat_for_session(&self, session: &str) -> Option<&ThreadBinding> {
        self.threads.values().find(|b| b.session == session)
    }
}

pub(crate) fn write_atomic_0600(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }

    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("state");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

    let write_result = (|| -> Result<(), String> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| format!("open temp file {}: {e}", tmp_path.display()))?;
        file.write_all(bytes)
            .map_err(|e| format!("write temp file {}: {e}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("sync temp file {}: {e}", tmp_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("chmod temp file {}: {e}", tmp_path.display()))?;
        }
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "rename {} -> {}: {e}",
            tmp_path.display(),
            path.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use figment::providers::Format as _;
    use tempfile::tempdir;

    #[test]
    fn normalize_handle_handles_emails_phones_and_rejects_bad_input() {
        assert_eq!(
            normalize_handle("Alice@Example.COM").unwrap(),
            "mailto:alice@example.com"
        );
        assert_eq!(
            normalize_handle("  MAILTO:Bob@Example.org  ").unwrap(),
            "mailto:bob@example.org"
        );
        assert_eq!(
            normalize_handle("+1 (555) 123-4567").unwrap(),
            "tel:+15551234567"
        );
        assert_eq!(
            normalize_handle("tel:1555.123.4567").unwrap(),
            "tel:+15551234567"
        );
        assert_eq!(
            normalize_handle("TEL:+44 20 7946 0958").unwrap(),
            "tel:+442079460958"
        );

        assert_eq!(
            normalize_handle(""),
            Err(strings::ERR_INVALID_HANDLE.into())
        );
        assert_eq!(
            normalize_handle("   "),
            Err(strings::ERR_INVALID_HANDLE.into())
        );
        assert_eq!(
            normalize_handle("@example.com"),
            Err(strings::ERR_INVALID_HANDLE.into())
        );
        assert_eq!(
            normalize_handle("alice@"),
            Err(strings::ERR_INVALID_HANDLE.into())
        );
        assert_eq!(
            normalize_handle("alice bob@example.com"),
            Err(strings::ERR_INVALID_HANDLE.into())
        );
        assert_eq!(
            normalize_handle("mailto:a@b@c"),
            Err(strings::ERR_INVALID_HANDLE.into())
        );
        assert_eq!(
            normalize_handle("123456"),
            Err(strings::ERR_INVALID_HANDLE.into())
        );
        assert_eq!(
            normalize_handle("+1234567890123456"),
            Err(strings::ERR_INVALID_HANDLE.into())
        );
        assert_eq!(
            normalize_handle("not-a-handle"),
            Err(strings::ERR_INVALID_HANDLE.into())
        );
    }

    #[test]
    fn mask_apple_id_masks_local_part() {
        assert_eq!(mask_apple_id("alice@example.com"), "a***@example.com");
        assert_eq!(mask_apple_id("mailto:bob@icloud.com"), "b***@icloud.com");
        assert_eq!(mask_apple_id("MAILTO:x@y.io"), "x***@y.io");
        assert_eq!(mask_apple_id("no-at-sign"), "***");
        assert_eq!(mask_apple_id("@example.com"), "***");
    }

    #[test]
    fn sent_ids_fifo_evicts_oldest() {
        let mut ids = SentIds::new(3);
        ids.insert("g1".into());
        ids.insert("g2".into());
        ids.insert("g3".into());
        // Duplicate insert must not evict g1.
        ids.insert("g2".into());
        assert!(ids.contains("g1"));
        assert!(ids.contains("g2"));
        assert!(ids.contains("g3"));

        ids.insert("g4".into());
        assert!(!ids.contains("g1"));
        assert!(ids.contains("g2"));
        assert!(ids.contains("g3"));
        assert!(ids.contains("g4"));
    }

    #[test]
    fn state_persists_owner_allowlist_and_threads_with_0600_mode() {
        let dir = tempdir().unwrap();
        let mut state = IMessageState::load(dir.path());
        assert!(!state.is_authorized("mailto:owner@example.com"));

        assert_eq!(
            state.allow("Friend@Example.com").unwrap(),
            "mailto:friend@example.com"
        );
        assert_eq!(
            state.set_owner("OWNER@Example.com").unwrap(),
            "mailto:owner@example.com"
        );
        // Setting an already-allowed handle as owner removes it from allowed.
        assert_eq!(
            state.set_owner("friend@example.com").unwrap(),
            "mailto:friend@example.com"
        );
        assert!(state.config.allowed.is_empty());

        // Allowing the owner fails with ERR_OWNER_IS_ALREADY_OWNER.
        assert_eq!(
            state.allow("mailto:friend@example.com"),
            Err(strings::ERR_OWNER_IS_ALREADY_OWNER.into())
        );
        assert_eq!(
            state.allow("+1 (555) 010-2000").unwrap(),
            "tel:+15550102000"
        );
        assert!(state.is_authorized("mailto:friend@example.com"));
        assert!(state.is_authorized("tel:+15550102000"));
        assert!(!state.is_authorized("mailto:stranger@example.com"));

        state
            .bind_thread(
                "tel:+15550102000",
                "sess-123",
                "dm",
                None,
                1_700_000_000_000,
            )
            .unwrap();
        assert_eq!(state.session_for_chat("tel:+15550102000"), Some("sess-123"));
        assert_eq!(
            state
                .chat_for_session("sess-123")
                .map(|b| b.chat_id.as_str()),
            Some("tel:+15550102000")
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let cfg_mode = fs::metadata(dir.path().join("config.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let thr_mode = fs::metadata(dir.path().join("threads.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(cfg_mode, 0o600);
            assert_eq!(thr_mode, 0o600);
        }

        // Reload from disk and verify persistence.
        let mut reloaded = IMessageState::load(dir.path());
        assert_eq!(reloaded.config.owner, "mailto:friend@example.com");
        assert_eq!(reloaded.config.allowed, vec!["tel:+15550102000"]);
        assert_eq!(
            reloaded.session_for_chat("tel:+15550102000"),
            Some("sess-123")
        );

        assert_eq!(
            reloaded.remove_allowed("tel:+15550102000").unwrap(),
            "tel:+15550102000"
        );
        assert_eq!(
            reloaded.remove_allowed("tel:+15550102000"),
            Err(strings::ERR_HANDLE_NOT_ALLOWED.into())
        );
        assert!(reloaded.unbind_thread("tel:+15550102000").unwrap());
        assert!(!reloaded.unbind_thread("tel:+15550102000").unwrap());
        assert!(reloaded.session_for_chat("tel:+15550102000").is_none());
    }

    #[test]
    fn set_baa_signer_distinguishes_url_and_cmd_and_clears() {
        let dir = tempdir().unwrap();
        let mut st = IMessageState::load(dir.path());
        st.set_baa_signer("https://baa.internal/sign").unwrap();
        assert_eq!(
            st.config.baa_signer_url.as_deref(),
            Some("https://baa.internal/sign")
        );
        assert_eq!(st.config.baa_signer_cmd, None);

        st.set_baa_signer("/usr/local/bin/baa-signer").unwrap();
        assert_eq!(
            st.config.baa_signer_cmd.as_deref(),
            Some("/usr/local/bin/baa-signer")
        );
        assert_eq!(st.config.baa_signer_url, None);

        st.set_baa_signer("   ").unwrap();
        assert_eq!(st.config.baa_signer_cmd, None);
        assert_eq!(st.config.baa_signer_url, None);
    }

    #[test]
    fn config_yaml_present_empty_owner_and_allowed_revoke_access() {
        let dir = tempdir().unwrap();
        let mut st = IMessageState::load(dir.path());
        st.set_owner("owner@example.com").unwrap();
        st.allow("+15551234567").unwrap();
        st.config.self_handle = Some("mailto:bot@example.com".into());
        st.save_config().unwrap();

        // Omitting keys preserves persisted config.json values.
        let omitted_patch: IMessageConfigPatch = figment::Figment::new()
            .merge(figment::providers::Yaml::string(
                "imessage:\n  enabled: true\n",
            ))
            .extract_inner("imessage")
            .unwrap();
        let kept = IMessageState::load_with_patch(dir.path(), &omitted_patch);
        assert_eq!(kept.config.owner, "mailto:owner@example.com");
        assert_eq!(kept.config.allowed, vec!["tel:+15551234567"]);
        assert_eq!(
            kept.config.self_handle.as_deref(),
            Some("mailto:bot@example.com")
        );

        // Present-but-empty owner and allowed in config.yaml authoritatively revoke access.
        let cleared_patch: IMessageConfigPatch = figment::Figment::new()
            .merge(figment::providers::Yaml::string(
                "imessage:\n  owner: \"\"\n  allowed: []\n",
            ))
            .extract_inner("imessage")
            .unwrap();
        let cleared = IMessageState::load_with_patch(dir.path(), &cleared_patch);
        assert!(cleared.config.owner.is_empty());
        assert!(cleared.config.allowed.is_empty());
        assert!(!cleared.is_authorized("mailto:owner@example.com"));
        assert!(!cleared.is_authorized("tel:+15551234567"));
        // Unrelated omitted key (self_handle) is preserved.
        assert_eq!(
            cleared.config.self_handle.as_deref(),
            Some("mailto:bot@example.com")
        );

        // Reloading config.json without overlay confirms revocation persisted to disk.
        let reloaded = IMessageState::load(dir.path());
        assert!(reloaded.config.owner.is_empty());
        assert!(reloaded.config.allowed.is_empty());
    }

    #[test]
    fn config_yaml_clearing_baa_signer_with_null_or_empty_persists() {
        let dir = tempdir().unwrap();
        let mut st = IMessageState::load(dir.path());
        st.set_baa_signer("https://baa.internal/sign").unwrap();

        // Explicit YAML null (`~`) clears baa_signer_url and persists to config.json.
        let null_patch: IMessageConfigPatch = figment::Figment::new()
            .merge(figment::providers::Yaml::string(
                "imessage:\n  baa_signer_cmd: ~\n  baa_signer_url: ~\n",
            ))
            .extract_inner("imessage")
            .unwrap();
        let cleared = IMessageState::load_with_patch(dir.path(), &null_patch);
        assert_eq!(cleared.config.baa_signer_cmd, None);
        assert_eq!(cleared.config.baa_signer_url, None);

        let reloaded = IMessageState::load(dir.path());
        assert_eq!(reloaded.config.baa_signer_cmd, None);
        assert_eq!(reloaded.config.baa_signer_url, None);

        // Setting a command and later clearing via empty string also persists.
        let mut st2 = IMessageState::load(dir.path());
        st2.set_baa_signer("/usr/local/bin/baa-signer").unwrap();
        let empty_patch: IMessageConfigPatch = figment::Figment::new()
            .merge(figment::providers::Yaml::string(
                "imessage:\n  baa_signer_cmd: \"\"\n",
            ))
            .extract_inner("imessage")
            .unwrap();
        let cleared2 = IMessageState::load_with_patch(dir.path(), &empty_patch);
        assert_eq!(cleared2.config.baa_signer_cmd, None);
        assert_eq!(IMessageState::load(dir.path()).config.baa_signer_cmd, None);
    }
}
