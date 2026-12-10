//! Replicated vault-backed OAuth credential store for remote HTTP MCP servers
//! (design doc 05 §3.3, 67 §5.4).
//!
//! Each server's `rmcp` [`StoredCredentials`] JSON lives in the encrypted vault
//! under `oauth/mcp.<server>` (or a deterministic 64-byte hash for names over
//! 60 bytes) via [`crate::secrets::oauth_grants`]. Writes use the vault's
//! versioned CAS precondition (`set_if_version`), and only the hub engine
//! ([`::oauth::is_hub`]) may refresh, update, or clear runtime credentials.
//!
//! When no vault is installed (tests, slimmer plugin sets) or a server name
//! contains characters outside `[A-Za-z0-9_.-]`, storage falls back to a local
//! mode-0600 file `<data_dir>/oauth/mcp/<server>.json` ([`FileStore`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use rmcp::transport::auth::{
    AuthError, CredentialRefreshGuard, CredentialStore, StoredCredentials,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Proactive hub-side refresh margin: 5 minutes ahead of expiry (well before
/// `rmcp`'s 30 s `REFRESH_BUFFER_SECS` so refreshed tokens replicate before any
/// non-hub peer enters the refresh window).
pub(super) const PROACTIVE_REFRESH_MARGIN_SECS: u64 = 5 * 60;

/// Per-server mutexes serializing concurrent hub refreshes (default connection,
/// per-env overlay connections, proactive refresher).
static REFRESH_LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// Server names we have already warned about falling back to [`FileStore`] due
/// to characters outside `[A-Za-z0-9_.-]`.
static WARNED_INVALID_NAMES: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

fn refresh_lock(server: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = REFRESH_LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(
        map.entry(server.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

fn warn_invalid_name_once(server: &str) {
    let mut warned = WARNED_INVALID_NAMES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if warned.insert(server.to_owned()) {
        tracing::warn!(
            server = %server,
            "mcp oauth: server name has characters outside [A-Za-z0-9_.-]; falling back to local file store"
        );
    }
}

/// Vault grant namespace for `server` (stored under `oauth/<ns>`).
///
/// Returns `None` when `server` is empty or contains characters outside
/// `[A-Za-z0-9_.-]` (which vault `valid_name` rejects). Names up to 60 bytes
/// map to `mcp.<server>`; longer valid names map deterministically to a 64-byte
/// `mcp.<first-43>.<sha256_hex_16>` key.
pub(super) fn vault_ns(server: &str) -> Option<String> {
    if server.is_empty()
        || !server
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    {
        return None;
    }
    if server.len() <= 60 {
        Some(format!("mcp.{server}"))
    } else {
        let digest = hex::encode(Sha256::digest(server.as_bytes()));
        // All bytes are ASCII, so slicing at byte 43 is always a char boundary.
        // 4 ("mcp.") + 43 + 1 (".") + 16 = 64 bytes (vault valid_name max).
        Some(format!("mcp.{}.{}", &server[..43], &digest[..16]))
    }
}

/// Whether the credential store is used for an interactive user `/login` or
/// for runtime MCP connections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StoreMode {
    /// Interactive `/login <server>`: any engine may save initial credentials
    /// (which replicate via the vault to the hub and all peers).
    Login,
    /// Runtime connection / proactive refresher: only the hub engine may
    /// refresh, update, or clear shared vault credentials.
    Runtime,
}

/// Vault-backed `rmcp` [`CredentialStore`] with local [`FileStore`] fallback.
pub(super) struct McpCredStore {
    server: String,
    fallback_path: PathBuf,
    mode: StoreMode,
}

impl McpCredStore {
    /// Store for an interactive `/login <server>` flow (writes allowed on any engine).
    pub(super) fn login(server: String, fallback_path: PathBuf) -> Self {
        Self {
            server,
            fallback_path,
            mode: StoreMode::Login,
        }
    }

    /// Store for runtime MCP connections and hub-side proactive refresh
    /// (refresh / save / clear gated to the hub engine).
    pub(super) fn runtime(server: String, fallback_path: PathBuf) -> Self {
        Self {
            server,
            fallback_path,
            mode: StoreMode::Runtime,
        }
    }

    fn file_store(&self) -> FileStore {
        FileStore::new(self.fallback_path.clone())
    }

    /// Resolve the vault backend and grant namespace, if vault storage applies.
    /// Logs once and returns `None` if `self.server` has invalid vault chars.
    fn vault_target(&self) -> Option<(Arc<dyn ::oauth::Grants>, String)> {
        let grants = crate::secrets::oauth_grants()?;
        match vault_ns(&self.server) {
            Some(ns) => Some((grants, ns)),
            None => {
                warn_invalid_name_once(&self.server);
                None
            }
        }
    }
}

/// One JSON file. Used as fallback when no vault is installed or when a server
/// name contains characters outside `[A-Za-z0-9_.-]`.
pub(super) struct FileStore {
    path: PathBuf,
}

impl FileStore {
    pub(super) fn new(path: PathBuf) -> FileStore {
        FileStore { path }
    }
}

fn store_err(e: impl std::fmt::Display) -> AuthError {
    AuthError::CredentialStoreError(e.to_string())
}

#[async_trait::async_trait]
impl CredentialStore for FileStore {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str(&text).map(Some).map_err(store_err),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(store_err(e)),
        }
    }

    /// Write-then-rename, owner-only ([`platform::files::write_private`]).
    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(store_err)?;
        }
        let json = serde_json::to_string_pretty(&credentials).map_err(store_err)?;
        platform::files::write_private(&self.path, json.as_bytes()).map_err(store_err)
    }

    async fn clear(&self) -> Result<(), AuthError> {
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(store_err(e)),
            _ => Ok(()),
        }
    }
}

#[async_trait::async_trait]
impl CredentialStore for McpCredStore {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        let Some((grants, ns)) = self.vault_target() else {
            return self.file_store().load().await;
        };
        if let Some(msg) = crate::secrets::sealed() {
            return Err(AuthError::CredentialStoreError(msg));
        }
        match grants.load(&ns) {
            Some((_, text)) => serde_json::from_str(&text).map(Some).map_err(store_err),
            None => Ok(None),
        }
    }

    async fn acquire_refresh_guard(&self) -> Result<Option<CredentialRefreshGuard>, AuthError> {
        if self.mode == StoreMode::Runtime && !::oauth::is_hub() {
            return Err(AuthError::CredentialStoreError(format!(
                "{}: token expiring; the hub engine refreshes it — retry shortly",
                self.server
            )));
        }
        let guard = refresh_lock(&self.server).lock_owned().await;
        Ok(Some(CredentialRefreshGuard::new(guard)))
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        if self.mode == StoreMode::Runtime && !::oauth::is_hub() {
            return Err(AuthError::CredentialStoreError(format!(
                "{}: only the hub engine may update shared credentials",
                self.server
            )));
        }
        let Some((grants, ns)) = self.vault_target() else {
            return self.file_store().save(credentials).await;
        };
        if let Some(msg) = crate::secrets::sealed() {
            return Err(AuthError::CredentialStoreError(msg));
        }
        let json = serde_json::to_string_pretty(&credentials).map_err(store_err)?;
        // CAS retry loop matching `oauth::Store::save`: a racing writer moves the version once.
        for _ in 0..2 {
            let expected = grants.load(&ns).map(|(v, _)| v);
            if grants
                .store(&ns, &json, expected)
                .await
                .map_err(store_err)?
            {
                return Ok(());
            }
        }
        Err(AuthError::CredentialStoreError(format!(
            "{}: credentials changed twice while saving; retry",
            self.server
        )))
    }

    async fn clear(&self) -> Result<(), AuthError> {
        if self.mode == StoreMode::Runtime && !::oauth::is_hub() {
            return Err(AuthError::CredentialStoreError(format!(
                "{}: only the hub engine may clear shared credentials",
                self.server
            )));
        }
        let Some((grants, ns)) = self.vault_target() else {
            return self.file_store().clear().await;
        };
        if let Some(msg) = crate::secrets::sealed() {
            return Err(AuthError::CredentialStoreError(msg));
        }
        grants.remove(&ns).await.map_err(store_err)
    }
}

/// Whether stored OAuth credentials exist for `server` (in the vault or as a
/// legacy/fallback file in `auth_dir`).
pub(super) fn has_credentials(server: &str, auth_dir: &Path) -> bool {
    if let (Some(grants), Some(ns)) = (crate::secrets::oauth_grants(), vault_ns(server))
        && grants.load(&ns).is_some()
    {
        return true;
    }
    auth_dir.join(format!("{server}.json")).exists()
}

/// Remove stored OAuth credentials for `server` from both the vault (when
/// installed) and any legacy/fallback file in `auth_dir`. Used by `/logout`.
pub(super) async fn remove_credentials(server: &str, auth_dir: &Path) -> Result<(), String> {
    if let (Some(grants), Some(ns)) = (crate::secrets::oauth_grants(), vault_ns(server)) {
        if let Some(msg) = crate::secrets::sealed() {
            return Err(msg);
        }
        grants.remove(&ns).await?;
    }
    let path = auth_dir.join(format!("{server}.json"));
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("remove tokens: {e}")),
        _ => Ok(()),
    }
}

/// Import any existing `<auth_dir>/<server>.json` credential files into the
/// vault as `oauth/mcp.<server>` (when no vault row exists yet) and rename each
/// imported file to `<server>.json.migrated`. Mirrors `oauth::Store::migrate_files`.
///
/// Returns `true` when migration is complete (no vault errors occurred), `false`
/// when the vault is not yet installed, is sealed, or returned a write error so
/// the caller can retry later.
pub(super) async fn migrate_files(auth_dir: &Path) -> bool {
    if crate::secrets::sealed().is_some() {
        return false;
    }
    let Some(grants) = crate::secrets::oauth_grants() else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(auth_dir) else {
        return true;
    };
    let mut all_ok = true;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(server) = path
            .file_name()
            .and_then(|f| f.to_str())
            .and_then(|f| f.strip_suffix(".json"))
        else {
            continue;
        };
        let Some(ns) = vault_ns(server) else {
            warn_invalid_name_once(server);
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if serde_json::from_str::<StoredCredentials>(&text).is_err() {
            continue;
        }
        let stored = match grants.load(&ns) {
            Some(_) => Ok(true),
            None => grants.store(&ns, &text, None).await,
        };
        match stored {
            Ok(_) => {
                let mut moved = path.as_os_str().to_owned();
                moved.push(".migrated");
                if let Err(e) = std::fs::rename(&path, &moved) {
                    tracing::warn!("{}: rename after migration: {e}", path.display());
                } else {
                    tracing::info!("mcp oauth: {server} grant moved into the vault (oauth/{ns})");
                }
            }
            Err(e) => {
                tracing::warn!("mcp oauth: migrating {server}: {e}");
                all_ok = false;
            }
        }
    }
    all_ok
}

/// Minimal view of `StoredCredentials` JSON for checking proactive refresh eligibility
/// without adding a direct `oauth2` crate dependency to `tools`.
#[derive(Deserialize)]
struct StoredProbe {
    #[serde(default)]
    token_received_at: Option<u64>,
    #[serde(default)]
    token_response: Option<TokenProbe>,
}

#[derive(Deserialize)]
struct TokenProbe {
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    refresh_token: Option<String>,
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Returns `Some(version)` when `server` has stored credentials with a refresh
/// token whose access token has fewer than `margin_secs` remaining.
/// `version` is the vault row version (`0` for file fallback) so callers can
/// reset error backoff when a fresh login lands.
pub(super) fn due_for_refresh(server: &str, auth_dir: &Path, margin_secs: u64) -> Option<u32> {
    if crate::secrets::sealed().is_some() {
        return None;
    }
    let (version, text) = match (crate::secrets::oauth_grants(), vault_ns(server)) {
        (Some(grants), Some(ns)) => grants.load(&ns)?,
        _ => (
            0,
            std::fs::read_to_string(auth_dir.join(format!("{server}.json"))).ok()?,
        ),
    };
    let probe: StoredProbe = serde_json::from_str(&text).ok()?;
    let tok = probe.token_response?;
    let rt = tok.refresh_token.as_deref()?;
    if rt.is_empty() {
        return None;
    }
    let expires_in = tok.expires_in?;
    let received_at = probe.token_received_at?;
    let elapsed = now_epoch_secs().saturating_sub(received_at);
    let remaining = expires_in.saturating_sub(elapsed);
    (remaining < margin_secs).then_some(version)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::borrow::Cow;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rmcp::transport::auth::{AuthorizationManager, AuthorizationMetadata};

    use super::*;

    /// In-memory `oauth::Grants` implementation with versioned CAS semantics.
    #[derive(Default)]
    pub(crate) struct MemGrants {
        rows: Mutex<HashMap<String, (u32, String)>>,
    }

    impl MemGrants {
        pub(crate) fn version(&self, ns: &str) -> Option<u32> {
            self.rows.lock().unwrap().get(ns).map(|(v, _)| *v)
        }

        /// The stored grant JSON of `ns` (empty when none).
        pub(crate) fn load_json(&self, ns: &str) -> String {
            self.rows
                .lock()
                .unwrap()
                .get(ns)
                .map(|(_, j)| j.clone())
                .unwrap_or_default()
        }
    }

    #[async_trait::async_trait]
    impl ::oauth::Grants for MemGrants {
        fn load(&self, ns: &str) -> Option<(u32, String)> {
            self.rows.lock().unwrap().get(ns).cloned()
        }

        async fn store(&self, ns: &str, json: &str, expected: Option<u32>) -> Result<bool, String> {
            let mut rows = self.rows.lock().unwrap();
            let current = rows.get(ns).map(|(v, _)| *v);
            if current != expected {
                return Ok(false);
            }
            let next = current.unwrap_or(0) + 1;
            rows.insert(ns.to_owned(), (next, json.to_owned()));
            Ok(true)
        }

        async fn remove(&self, ns: &str) -> Result<(), String> {
            self.rows.lock().unwrap().remove(ns);
            Ok(())
        }
    }

    struct SealedSecrets(String);

    impl crate::secrets::Secrets for SealedSecrets {
        fn expand(&self, _args: &mut serde_json::Value) -> Result<usize, String> {
            Err(self.0.clone())
        }

        fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
            Cow::Borrowed(text)
        }

        fn redact_value(&self, _v: &mut serde_json::Value) {}

        fn sealed(&self) -> Option<String> {
            Some(self.0.clone())
        }
    }

    fn sample_creds(
        client_id: &str,
        access: &str,
        refresh: Option<&str>,
        expires_in: Option<u64>,
        received_at: Option<u64>,
    ) -> StoredCredentials {
        let mut token = serde_json::json!({
            "access_token": access,
            "token_type": "Bearer",
        });
        if let Some(rt) = refresh {
            token["refresh_token"] = serde_json::json!(rt);
        }
        if let Some(exp) = expires_in {
            token["expires_in"] = serde_json::json!(exp);
        }
        serde_json::from_value(serde_json::json!({
            "client_id": client_id,
            "token_response": token,
            "granted_scopes": ["read"],
            "token_received_at": received_at,
            "issuer": "https://auth.example.com",
        }))
        .expect("valid StoredCredentials JSON")
    }

    #[tokio::test]
    async fn vault_store_load_save_clear_round_trip() {
        let grants = Arc::new(MemGrants::default());
        let _grants_guard = crate::secrets::test_grants_override(grants.clone()).with_hub(true);
        let _secrets = crate::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("linear.json");

        let login = McpCredStore::login("linear".into(), path.clone());
        let runtime = McpCredStore::runtime("linear".into(), path.clone());

        assert!(runtime.load().await.unwrap().is_none());
        assert!(!has_credentials("linear", dir.path()));

        let creds = sample_creds(
            "cid-1",
            "tok-1",
            Some("ref-1"),
            Some(3600),
            Some(now_epoch_secs()),
        );
        login.save(creds).await.unwrap();
        assert_eq!(grants.version("mcp.linear"), Some(1));
        assert!(!path.exists(), "vault store must not write local file");
        assert!(has_credentials("linear", dir.path()));

        let loaded = runtime.load().await.unwrap().expect("loaded from vault");
        assert_eq!(loaded.client_id, "cid-1");

        // Hub runtime store can update via CAS and bump version 1 -> 2.
        let creds2 = sample_creds(
            "cid-1",
            "tok-2",
            Some("ref-2"),
            Some(3600),
            Some(now_epoch_secs()),
        );
        runtime.save(creds2).await.unwrap();
        assert_eq!(grants.version("mcp.linear"), Some(2));

        // Hub runtime store can clear.
        runtime.clear().await.unwrap();
        assert!(runtime.load().await.unwrap().is_none());
        assert!(!has_credentials("linear", dir.path()));
    }

    #[tokio::test]
    async fn non_hub_runtime_store_suppresses_refresh_before_http_and_fails_softly() {
        let grants = Arc::new(MemGrants::default());
        let mut grants_guard = crate::secrets::test_grants_override(grants.clone());
        let _secrets = crate::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote.json");

        // Seed an expired grant (received 2 hours ago, expires_in 60 s) with a refresh token.
        let expired = sample_creds(
            "client-1",
            "expired-access-token",
            Some("rotating-refresh-token"),
            Some(60),
            Some(now_epoch_secs().saturating_sub(7200)),
        );
        McpCredStore::login("remote".into(), path.clone())
            .save(expired)
            .await
            .unwrap();

        // Bind a real loopback listener to prove ZERO HTTP refresh requests are sent.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let probe = tokio::spawn(async move {
            while let Ok((_sock, _)) = listener.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
            }
        });

        grants_guard.set_hub(false);
        let mut manager = AuthorizationManager::new(format!("http://{addr}/mcp"))
            .await
            .unwrap();
        let meta: AuthorizationMetadata = serde_json::from_value(serde_json::json!({
            "authorization_endpoint": format!("http://{addr}/authorize"),
            "token_endpoint": format!("http://{addr}/token"),
            "issuer": "https://auth.example.com",
        }))
        .unwrap();
        manager.set_metadata(meta);
        manager.set_credential_store(McpCredStore::runtime("remote".into(), path));
        assert!(manager.initialize_from_store().await.unwrap());

        let err = manager.get_access_token().await.unwrap_err();
        probe.abort();

        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "non-hub must never contact the token endpoint"
        );
        match err {
            AuthError::CredentialStoreError(msg) => {
                assert!(
                    msg.contains("hub"),
                    "expected hub-refresh message, got: {msg}"
                );
            }
            other => panic!("expected soft CredentialStoreError, got {other:?}"),
        }
        // Grant must remain intact in the vault.
        assert_eq!(grants.version("mcp.remote"), Some(1));
    }

    #[tokio::test]
    async fn non_hub_login_store_allows_save_while_runtime_refuses_save_and_clear() {
        let grants = Arc::new(MemGrants::default());
        let _grants_guard = crate::secrets::test_grants_override(grants.clone()).with_hub(false);
        let _secrets = crate::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("linear.json");

        let login = McpCredStore::login("linear".into(), path.clone());
        let runtime = McpCredStore::runtime("linear".into(), path);

        let creds = sample_creds(
            "cid-1",
            "tok-1",
            Some("ref-1"),
            Some(3600),
            Some(now_epoch_secs()),
        );
        login
            .save(creds.clone())
            .await
            .expect("non-hub interactive login may save initial grant");
        assert_eq!(grants.version("mcp.linear"), Some(1));

        // Runtime save and clear are refused on non-hub.
        assert!(matches!(
            runtime.save(creds).await,
            Err(AuthError::CredentialStoreError(_))
        ));
        assert!(matches!(
            runtime.clear().await,
            Err(AuthError::CredentialStoreError(_))
        ));
        assert!(matches!(
            runtime.acquire_refresh_guard().await,
            Err(AuthError::CredentialStoreError(_))
        ));
        assert_eq!(
            grants.version("mcp.linear"),
            Some(1),
            "shared grant must remain untouched"
        );
    }

    #[tokio::test]
    async fn sealed_vault_returns_credential_store_error_not_none() {
        let grants = Arc::new(MemGrants::default());
        let _grants_guard = crate::secrets::test_grants_override(grants).with_hub(true);
        let _sealed_guard = crate::secrets::test_override(Arc::new(SealedSecrets(
            "the vault is sealed on sky-cloud — unlock it".into(),
        )));
        let dir = tempfile::tempdir().unwrap();
        let runtime = McpCredStore::runtime("linear".into(), dir.path().join("linear.json"));

        match runtime.load().await {
            Err(AuthError::CredentialStoreError(msg)) => {
                assert!(msg.contains("sealed"), "got: {msg}");
            }
            other => panic!("expected CredentialStoreError while sealed, got: {other:?}"),
        }
        assert!(
            !migrate_files(dir.path()).await,
            "migration must defer while vault is sealed"
        );
    }

    #[tokio::test]
    async fn migration_imports_legacy_file_and_renames_to_migrated() {
        let grants = Arc::new(MemGrants::default());
        let _grants_guard = crate::secrets::test_grants_override(grants.clone()).with_hub(true);
        let _secrets = crate::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();

        let linear_path = dir.path().join("linear.json");
        let existing_path = dir.path().join("existing.json");
        let invalid_path = dir.path().join("bad name!.json");
        let already_migrated = dir.path().join("old.json.migrated");

        let linear_creds = sample_creds(
            "cid-linear",
            "tok-linear",
            Some("ref-linear"),
            Some(3600),
            Some(100),
        );
        let legacy_existing =
            sample_creds("cid-old", "tok-old", Some("ref-old"), Some(3600), Some(100));
        let vault_existing =
            sample_creds("cid-new", "tok-new", Some("ref-new"), Some(3600), Some(200));

        std::fs::write(
            &linear_path,
            serde_json::to_string_pretty(&linear_creds).unwrap(),
        )
        .unwrap();
        std::fs::write(
            &existing_path,
            serde_json::to_string_pretty(&legacy_existing).unwrap(),
        )
        .unwrap();
        std::fs::write(
            &invalid_path,
            serde_json::to_string_pretty(&linear_creds).unwrap(),
        )
        .unwrap();
        std::fs::write(&already_migrated, "{}").unwrap();

        // Pre-populate `existing` in the vault so migration must NOT overwrite it.
        McpCredStore::login("existing".into(), existing_path.clone())
            .save(vault_existing)
            .await
            .unwrap();

        assert!(migrate_files(dir.path()).await);

        // `linear.json` imported into `mcp.linear` and renamed to `linear.json.migrated`.
        assert!(!linear_path.exists());
        assert!(dir.path().join("linear.json.migrated").exists());
        let loaded = McpCredStore::runtime("linear".into(), linear_path)
            .load()
            .await
            .unwrap()
            .expect("migrated grant in vault");
        assert_eq!(loaded.client_id, "cid-linear");

        // `existing.json` renamed to `.migrated` without overwriting the newer vault row.
        assert!(!existing_path.exists());
        assert!(dir.path().join("existing.json.migrated").exists());
        let kept = McpCredStore::runtime("existing".into(), existing_path)
            .load()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kept.client_id, "cid-new");
        assert_eq!(grants.version("mcp.existing"), Some(1));

        // Invalid-name file is left untouched for the FileStore fallback.
        assert!(invalid_path.exists());
        assert!(!dir.path().join("bad name!.json.migrated").exists());
        assert!(already_migrated.exists());
    }

    #[tokio::test]
    async fn invalid_server_name_falls_back_to_file_store() {
        let grants = Arc::new(MemGrants::default());
        let _grants_guard = crate::secrets::test_grants_override(grants.clone()).with_hub(true);
        let _secrets = crate::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("my server!.json");

        assert!(vault_ns("my server!").is_none());
        assert!(vault_ns("foo/bar").is_none());
        assert!(vault_ns("").is_none());

        let store = McpCredStore::login("my server!".into(), path.clone());
        let creds = sample_creds("cid-fs", "tok-fs", None, None, None);
        store.save(creds).await.unwrap();

        assert!(
            path.exists(),
            "invalid vault name must fall back to FileStore"
        );
        assert!(grants.rows.lock().unwrap().is_empty());
        assert!(has_credentials("my server!", dir.path()));

        let loaded = McpCredStore::runtime("my server!".into(), path.clone())
            .load()
            .await
            .unwrap()
            .expect("loaded from fallback file");
        assert_eq!(loaded.client_id, "cid-fs");

        remove_credentials("my server!", dir.path()).await.unwrap();
        assert!(!path.exists());
        assert!(!has_credentials("my server!", dir.path()));
    }

    #[test]
    fn long_server_name_hashes_within_64_char_vault_limit() {
        assert_eq!(vault_ns("linear").as_deref(), Some("mcp.linear"));

        let sixty = "a".repeat(60);
        let ns60 = vault_ns(&sixty).unwrap();
        assert_eq!(ns60.len(), 64);
        assert_eq!(ns60, format!("mcp.{sixty}"));

        let long_a = format!("{}alpha", "x".repeat(60));
        let long_b = format!("{}bravo", "x".repeat(60));
        let ns_a = vault_ns(&long_a).unwrap();
        let ns_b = vault_ns(&long_b).unwrap();
        assert_eq!(ns_a.len(), 64);
        assert_eq!(ns_b.len(), 64);
        assert_ne!(ns_a, ns_b);
        assert!(ns_a.starts_with("mcp."));
        assert!(
            ns_a.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        );
    }

    #[tokio::test]
    async fn due_for_refresh_checks_expiry_and_refresh_token() {
        let grants = Arc::new(MemGrants::default());
        let _grants_guard = crate::secrets::test_grants_override(grants).with_hub(true);
        let _secrets = crate::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();
        let now = now_epoch_secs();

        // Expiring in 120s (< 300s margin) with refresh token -> due (version 1).
        McpCredStore::login("soon".into(), dir.path().join("soon.json"))
            .save(sample_creds("c", "a", Some("r"), Some(120), Some(now)))
            .await
            .unwrap();
        assert_eq!(
            due_for_refresh("soon", dir.path(), PROACTIVE_REFRESH_MARGIN_SECS),
            Some(1)
        );

        // Expiring in 3600s (> 300s margin) -> not due.
        McpCredStore::login("fresh".into(), dir.path().join("fresh.json"))
            .save(sample_creds("c", "a", Some("r"), Some(3600), Some(now)))
            .await
            .unwrap();
        assert_eq!(
            due_for_refresh("fresh", dir.path(), PROACTIVE_REFRESH_MARGIN_SECS),
            None
        );

        // Expiring in 10s without refresh token -> not due.
        McpCredStore::login("no_rt".into(), dir.path().join("no_rt.json"))
            .save(sample_creds("c", "a", None, Some(10), Some(now)))
            .await
            .unwrap();
        assert_eq!(
            due_for_refresh("no_rt", dir.path(), PROACTIVE_REFRESH_MARGIN_SECS),
            None
        );
    }

    #[tokio::test]
    async fn hub_runtime_store_refreshes_and_saves_new_token_to_vault() {
        use axum::{Json, Router, routing::post};

        let grants = Arc::new(MemGrants::default());
        let mut grants_guard = crate::secrets::test_grants_override(grants.clone());
        let _secrets = crate::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote.json");

        // Seed an expired grant with a refresh token.
        let expired = sample_creds(
            "client-1",
            "expired-access",
            Some("old-refresh"),
            Some(60),
            Some(now_epoch_secs().saturating_sub(7200)),
        );
        McpCredStore::login("remote".into(), path.clone())
            .save(expired)
            .await
            .unwrap();
        assert_eq!(grants.version("mcp.remote"), Some(1));

        // Fake OAuth token endpoint serving a rotated token pair.
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let app = Router::new().route(
            "/token",
            post(move || {
                let hits_srv = Arc::clone(&hits_srv);
                async move {
                    hits_srv.fetch_add(1, Ordering::SeqCst);
                    Json(serde_json::json!({
                        "access_token": "fresh-access-token",
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "refresh_token": "rotated-refresh-token",
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        grants_guard.set_hub(true);
        let mut manager = AuthorizationManager::new(format!("http://{addr}/mcp"))
            .await
            .unwrap();
        // Use an unfiltered reqwest::Client so loopback HTTP is allowed (matching `connect()`).
        manager.with_client(reqwest::Client::new()).unwrap();
        let meta: AuthorizationMetadata = serde_json::from_value(serde_json::json!({
            "authorization_endpoint": format!("http://{addr}/authorize"),
            "token_endpoint": format!("http://{addr}/token"),
            "issuer": "https://auth.example.com",
        }))
        .unwrap();
        manager.set_metadata(meta);
        manager.set_credential_store(McpCredStore::runtime("remote".into(), path.clone()));
        assert!(manager.initialize_from_store().await.unwrap());

        let token = manager.get_access_token().await.unwrap();
        srv.abort();

        assert_eq!(token, "fresh-access-token");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            grants.version("mcp.remote"),
            Some(2),
            "refreshed grant must be saved into the vault via CAS"
        );

        // A non-hub peer reading the replicated vault immediately sees the fresh token
        // without contacting the token endpoint.
        grants_guard.set_hub(false);
        let mut peer_mgr = AuthorizationManager::new(format!("http://{addr}/mcp"))
            .await
            .unwrap();
        peer_mgr.set_credential_store(McpCredStore::runtime("remote".into(), path));
        assert_eq!(
            peer_mgr.get_access_token().await.unwrap(),
            "fresh-access-token"
        );
    }
}
