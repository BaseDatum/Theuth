//! Core webhook receiver state, endpoint catalog, grant checks, rate limiters, and operations
//! shared by the HTTP handler, agent tools, owner RPC, and file watcher (design doc 231 §2, §4).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, SecondsFormat, Utc};
use governor::clock::{Clock as _, DefaultClock};
use governor::{DefaultDirectRateLimiter, Quota, RateLimiter};
use parking_lot::{Mutex, RwLock};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::attention::{ApprovalCard, SharedInbox};
use crate::endpoint::{
    self, BodySizeSpec, Endpoint, EndpointFile, HmacConfig, Scheme, generate_id, generate_secret,
    parse_bytes, render_yaml, sha256_hex, valid_endpoint_name, write_atomic,
};
use crate::grants::{self, Grant};
use crate::handler::RateLimitConfig;
use crate::press::HumanPress;
use crate::store::{EndpointCounters, EventRecord, Store};
use crate::wire::{Host, Inbound, Match, ReceiverStatus};

/// Approval status of an endpoint YAML file on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    /// File bytes match a MAC-verified grant in `webhooks.sqlite`.
    Approved,
    /// New file with no stored grant yet.
    Pending,
    /// File bytes changed since the stored grant, or the grant MAC failed verification.
    Changed,
    /// YAML failed parsing or validation.
    Invalid,
}

/// Wire view of one webhook endpoint (`events_list`, `events_endpoint_approve`, etc.).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EndpointView {
    /// Endpoint name (file stem).
    pub name: String,
    /// 16-char URL path id (`""` if invalid YAML).
    pub id: String,
    /// Full webhook URL (or `/<id>` if no public receiver host is configured yet).
    pub url: String,
    /// Verification scheme (`github`, `stripe`, `slack`, `standard`, `hmac`, `bearer`, or `""`).
    pub scheme: String,
    /// Vault secret name (never the secret value).
    pub secret: String,
    /// Whether the endpoint is enabled in its YAML file.
    pub enabled: bool,
    /// Human-readable note.
    pub note: String,
    /// Lowercase hex SHA-256 of the raw YAML file bytes.
    pub sha256: String,
    /// Current approval state.
    pub approval: ApprovalStatus,
    /// RFC 3339 approval timestamp (present when `approval == Approved`).
    pub approved_at: Option<String>,
    /// Approving client label (present when `approval == Approved`).
    pub approved_via: Option<String>,
    /// Parse/validation error when `approval == Invalid`.
    pub error: Option<String>,
    /// Per-endpoint traffic counters.
    pub counters: EndpointCounters,
}

/// Wire view of receiver share status + aggregate accepted bytes (`events_receiver_status`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ReceiverView {
    /// Public host (`events.<name>.<domain>`).
    pub host: String,
    /// Base URL (`https://events.<name>.<domain>`).
    pub url: String,
    /// Hosting engine id or name.
    pub engine: String,
    /// `"live"` | `"pending"` | `"offline"` | `"stopped"` | `"none"`.
    pub state: String,
    /// Underlying share id, if any.
    pub share_id: Option<String>,
    /// Total accepted webhook bytes across all endpoints.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub bytes: u64,
}

/// Secret value returned by `events_secret_reveal` (HumanPress-gated, never logged).
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SecretReveal {
    /// Endpoint name.
    pub name: String,
    /// Vault secret name.
    pub secret: String,
    /// Current plaintext secret value.
    pub value: String,
}

impl std::fmt::Debug for SecretReveal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretReveal")
            .field("name", &self.name)
            .field("secret", &self.secret)
            .field("value", &"<redacted>")
            .finish()
    }
}

/// Parameters for creating a new endpoint file (`event_endpoint_create`).
#[derive(Clone, Debug)]
pub struct CreateEndpointRequest {
    /// Endpoint name (`[a-z0-9][a-z0-9-]{0,31}`).
    pub name: String,
    /// Verification scheme.
    pub scheme: Scheme,
    /// Optional note.
    pub note: Option<String>,
    /// Optional vault secret name (defaults to `events.<name>`).
    pub secret: Option<String>,
    /// Generic HMAC configuration (required for `Scheme::Hmac`).
    pub hmac: Option<HmacConfig>,
    /// Optional `type_from` extractor (`header:<Name>` or `json:<path>`).
    pub type_from: Option<String>,
    /// Optional `id_from` extractor (`header:<Name>` or `json:<path>`).
    pub id_from: Option<String>,
    /// Optional CIDR allowlist.
    pub allow_ips: Option<Vec<String>>,
    /// Optional max body size (`"1MiB"`, `"512KiB"`, ceiling `5MiB`).
    pub max_body: Option<String>,
}

/// Result of creating a new endpoint file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateEndpointResult {
    /// Endpoint name.
    pub name: String,
    /// Generated 16-char URL id.
    pub id: String,
    /// Endpoint URL (full URL if receiver host is known, else `/<id>`).
    pub url: String,
    /// Vault secret name.
    pub secret: String,
    /// Whether a fresh secret was generated into the vault.
    pub secret_created: bool,
    /// Approval status string (`"pending approval"`).
    pub status: String,
    /// Path to the written YAML file.
    pub path: String,
}

/// Errors produced by [`WebhookService`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WebhooksError {
    /// Endpoint or event does not exist.
    #[error("{0}")]
    NotFound(String),
    /// Invalid arguments or YAML.
    #[error("{0}")]
    Invalid(String),
    /// Endpoint already exists.
    #[error("endpoint {0} already exists")]
    Exists(String),
    /// Action requires a human owner press.
    #[error("this action requires a human press from an authenticated owner client")]
    NotAPress,
    /// File hash changed since the UI loaded it.
    #[error("endpoint {0} changed on disk; review it again before approving")]
    Stale(String),
    /// Vault or host is unavailable/sealed.
    #[error("{0}")]
    Unavailable(String),
    /// Storage or internal failure.
    #[error("{0}")]
    Internal(String),
}

impl WebhooksError {
    /// JSON-RPC error code.
    pub fn code(&self) -> i32 {
        match self {
            Self::NotAPress => -32002,
            Self::NotFound(_) => -32004,
            Self::Exists(_) => -32006,
            Self::Stale(_) => -32007,
            Self::Unavailable(_) => -32001,
            Self::Invalid(_) => -32602,
            Self::Internal(_) => -32000,
        }
    }
}

/// Result of looking up an endpoint by URL id for an inbound HTTP request.
pub(crate) enum EndpointLookup {
    /// Known, validly approved, and enabled.
    Active(Arc<Endpoint>),
    /// Known by id and has a stored grant, but the vault/grants key is unavailable so the grant
    /// cannot be verified yet (maps to 503 so senders retry once unlocked).
    VaultUnavailable {
        /// Endpoint name for counter attribution.
        name: String,
    },
    /// Known by id, but inactive (unapproved, changed, or disabled).
    Inactive {
        /// Endpoint name for counter attribution.
        name: String,
        /// Rejection counter reason key.
        reason: &'static str,
    },
    /// Unknown id.
    NotFound,
}

#[derive(Clone, Debug)]
struct LoadedEntry {
    name: String,
    sha256: String,
    endpoint: Option<Arc<Endpoint>>,
    approval: ApprovalStatus,
    approved_at: Option<String>,
    approved_via: Option<String>,
    error: Option<String>,
    /// True when a stored grant row exists, but the vault/grants key was unavailable during reload.
    grant_unverified: bool,
}

#[derive(Default)]
struct EndpointTable {
    by_name: BTreeMap<String, LoadedEntry>,
    by_id: HashMap<String, String>,
}

/// Shared webhook runtime service.
pub struct WebhookService {
    events_dir: PathBuf,
    store: Store,
    vault: RwLock<Option<Arc<secrets::Vault>>>,
    grants_key: tokio::sync::RwLock<Option<Zeroizing<[u8; 32]>>>,
    host: RwLock<Arc<dyn Host>>,
    table: RwLock<EndpointTable>,
    rate_limit: RateLimitConfig,
    limiters: Mutex<HashMap<String, Arc<DefaultDirectRateLimiter>>>,
    /// In-memory per-endpoint rejection counters merged on read (zero SQLite writes on rejection).
    rejected_counts: Mutex<HashMap<String, HashMap<&'static str, u64>>>,
    /// Last vault secret version persisted to `endpoint_meta` per endpoint (post-verification only).
    observed_versions: Mutex<HashMap<String, u32>>,
    /// Serializes endpoint YAML file + grant mutations (`create_endpoint`, `approve_endpoint`, `set_enabled`).
    mutation_lock: tokio::sync::Mutex<()>,
    inbox: SharedInbox,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl WebhookService {
    /// Create a new [`WebhookService`].
    pub fn new(events_dir: PathBuf, store: Store, host: Arc<dyn Host>) -> Self {
        Self {
            events_dir,
            store,
            vault: RwLock::new(None),
            grants_key: tokio::sync::RwLock::new(None),
            host: RwLock::new(host),
            table: RwLock::new(EndpointTable::default()),
            rate_limit: RateLimitConfig::default(),
            limiters: Mutex::new(HashMap::new()),
            rejected_counts: Mutex::new(HashMap::new()),
            observed_versions: Mutex::new(HashMap::new()),
            mutation_lock: tokio::sync::Mutex::new(()),
            inbox: SharedInbox::default(),
            clock: Arc::new(platform::time::now_ms),
        }
    }

    /// Override the clock function (primarily for deterministic unit tests).
    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> u64 + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    /// Override the per-endpoint token bucket parameters (primarily for tests).
    pub fn with_rate_limit(mut self, rate_limit: RateLimitConfig) -> Self {
        self.rate_limit = rate_limit;
        self
    }

    /// Directory containing `<name>.yaml` endpoint files.
    pub fn events_dir(&self) -> &Path {
        &self.events_dir
    }

    /// Underlying SQLite store.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Shared attention inbox for pending/changed approval cards.
    pub fn inbox(&self) -> SharedInbox {
        self.inbox.clone()
    }

    /// Current time in Unix milliseconds.
    pub fn now_ms(&self) -> u64 {
        (self.clock)()
    }

    /// Current vault handle, if attached.
    pub fn vault(&self) -> Option<Arc<secrets::Vault>> {
        self.vault.read().clone()
    }

    /// Current [`Host`] implementation.
    pub fn host(&self) -> Arc<dyn Host> {
        self.host.read().clone()
    }

    /// Swap the [`Host`] implementation (e.g. during engine integration).
    pub fn set_host(&self, host: Arc<dyn Host>) {
        *self.host.write() = host;
    }

    /// Attach the secrets vault, load or initialize `events/grants-key`, and reload endpoints.
    pub async fn attach_vault(&self, vault: Arc<secrets::Vault>) -> anyhow::Result<()> {
        *self.vault.write() = Some(vault.clone());
        if !vault.is_sealed() {
            let key = grants::load_or_create_key(&vault).await?;
            *self.grants_key.write().await = Some(key);
        }
        self.reload_all().await
    }

    /// Ensure we hold the 32-byte grants MAC key (loading/creating from vault if needed).
    async fn ensure_grants_key(&self) -> Result<Zeroizing<[u8; 32]>, WebhooksError> {
        if let Some(k) = self.grants_key.read().await.clone() {
            return Ok(k);
        }
        let vault = self.vault().ok_or_else(|| {
            WebhooksError::Unavailable("secrets vault is not attached".to_owned())
        })?;
        if vault.is_sealed() {
            return Err(WebhooksError::Unavailable(
                "secrets vault is sealed".to_owned(),
            ));
        }
        let key = grants::load_or_create_key(&vault)
            .await
            .map_err(|e| WebhooksError::Internal(format!("grants key: {e}")))?;
        *self.grants_key.write().await = Some(key.clone());
        Ok(key)
    }

    /// Re-scan `<events_dir>/*.yaml`, re-verify grants against raw file bytes, and refresh
    /// attention cards.
    pub async fn reload_all(&self) -> anyhow::Result<()> {
        let grants_map = self.store.list_grants().await?;
        let key = self.grants_key.read().await.clone();
        let now_ms = self.now_ms();

        let mut table = EndpointTable::default();
        let mut cards = BTreeMap::new();
        let mut seen_ids: HashMap<String, String> = HashMap::new();

        let entries = match std::fs::read_dir(&self.events_dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *self.table.write() = table;
                self.limiters.lock().clear();
                self.rejected_counts.lock().clear();
                self.observed_versions.lock().clear();
                if let Ok(mut inbox) = self.inbox.lock() {
                    inbox.replace_all(cards);
                }
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };

        let mut files: Vec<(String, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if fname.starts_with('.') {
                continue;
            }
            let Some(stem) = fname.strip_suffix(".yaml") else {
                continue;
            };
            files.push((stem.to_owned(), path));
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));

        for (name, path) in files {
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "webhooks: cannot read endpoint file");
                    continue;
                }
            };
            let sha256 = sha256_hex(&bytes);
            match parse_bytes(&name, &bytes) {
                Ok(ep) => {
                    let allow_ips: Vec<String> =
                        ep.allow_ips.iter().map(ToString::to_string).collect();
                    if let Some(other) = seen_ids.get(&ep.id) {
                        let err = format!(
                            "duplicate endpoint id {:?} (already used by {other})",
                            ep.id
                        );
                        cards.insert(
                            name.clone(),
                            ApprovalCard {
                                name: name.clone(),
                                endpoint_id: ep.id.clone(),
                                scheme: ep.scheme.as_str().to_owned(),
                                secret: ep.secret.clone(),
                                allow_ips,
                                sha256: sha256.clone(),
                                changed: false,
                                error: Some(err.clone()),
                                at_ms: now_ms,
                            },
                        );
                        table.by_name.insert(
                            name.clone(),
                            LoadedEntry {
                                name,
                                sha256,
                                endpoint: None,
                                approval: ApprovalStatus::Invalid,
                                approved_at: None,
                                approved_via: None,
                                error: Some(err),
                                grant_unverified: false,
                            },
                        );
                        continue;
                    }
                    seen_ids.insert(ep.id.clone(), name.clone());

                    let (approval, approved_at, approved_via, grant_unverified) =
                        classify_grant(key.as_deref(), grants_map.get(&name), &name, &sha256);

                    if !grant_unverified && approval != ApprovalStatus::Approved {
                        cards.insert(
                            name.clone(),
                            ApprovalCard {
                                name: name.clone(),
                                endpoint_id: ep.id.clone(),
                                scheme: ep.scheme.as_str().to_owned(),
                                secret: ep.secret.clone(),
                                allow_ips,
                                sha256: sha256.clone(),
                                changed: approval == ApprovalStatus::Changed,
                                error: None,
                                at_ms: now_ms,
                            },
                        );
                    }

                    table.by_id.insert(ep.id.clone(), name.clone());
                    table.by_name.insert(
                        name.clone(),
                        LoadedEntry {
                            name,
                            sha256,
                            endpoint: Some(Arc::new(ep)),
                            approval,
                            approved_at,
                            approved_via,
                            error: None,
                            grant_unverified,
                        },
                    );
                }
                Err(err) => {
                    cards.insert(
                        name.clone(),
                        ApprovalCard {
                            name: name.clone(),
                            endpoint_id: String::new(),
                            scheme: String::new(),
                            secret: String::new(),
                            allow_ips: Vec::new(),
                            sha256: sha256.clone(),
                            changed: false,
                            error: Some(err.clone()),
                            at_ms: now_ms,
                        },
                    );
                    table.by_name.insert(
                        name.clone(),
                        LoadedEntry {
                            name,
                            sha256,
                            endpoint: None,
                            approval: ApprovalStatus::Invalid,
                            approved_at: None,
                            approved_via: None,
                            error: Some(err),
                            grant_unverified: false,
                        },
                    );
                }
            }
        }

        let live_names: HashSet<String> = table.by_name.keys().cloned().collect();
        *self.table.write() = table;
        self.limiters.lock().retain(|k, _| live_names.contains(k));
        self.rejected_counts
            .lock()
            .retain(|k, _| live_names.contains(k));
        self.observed_versions
            .lock()
            .retain(|k, _| live_names.contains(k));
        if let Ok(mut inbox) = self.inbox.lock() {
            inbox.replace_all(cards);
        }
        Ok(())
    }

    /// Look up endpoint name by URL id (even if inactive), for rejection counter attribution.
    pub(crate) fn endpoint_name_by_id(&self, id: &str) -> Option<String> {
        self.table.read().by_id.get(id).cloned()
    }

    /// Increment an in-memory per-endpoint rejection counter (never touches SQLite on the hot path).
    pub(crate) fn record_rejected(&self, endpoint: &str, reason: &'static str) {
        let mut map = self.rejected_counts.lock();
        *map.entry(endpoint.to_owned())
            .or_default()
            .entry(reason)
            .or_insert(0) += 1;
    }

    fn merge_rejected_for(&self, endpoint: &str, counters: &mut EndpointCounters) {
        let map = self.rejected_counts.lock();
        if let Some(reasons) = map.get(endpoint) {
            for (&reason, &count) in reasons {
                *counters.rejected.entry(reason.to_owned()).or_insert(0) += count;
            }
        }
    }

    fn merge_all_rejected(&self, counters: &mut BTreeMap<String, EndpointCounters>) {
        let map = self.rejected_counts.lock();
        for (ep, reasons) in map.iter() {
            let entry = counters.entry(ep.clone()).or_default();
            for (&reason, &count) in reasons {
                *entry.rejected.entry(reason.to_owned()).or_insert(0) += count;
            }
        }
    }

    /// Look up an active (approved + enabled) endpoint by URL id.
    pub(crate) fn lookup_active_by_id(&self, id: &str) -> EndpointLookup {
        let g = self.table.read();
        let Some(name) = g.by_id.get(id) else {
            return EndpointLookup::NotFound;
        };
        let Some(entry) = g.by_name.get(name) else {
            return EndpointLookup::NotFound;
        };
        let Some(ep) = &entry.endpoint else {
            return EndpointLookup::Inactive {
                name: entry.name.clone(),
                reason: "invalid",
            };
        };
        if entry.grant_unverified {
            return EndpointLookup::VaultUnavailable {
                name: entry.name.clone(),
            };
        }
        if entry.approval != ApprovalStatus::Approved {
            return EndpointLookup::Inactive {
                name: entry.name.clone(),
                reason: "unapproved",
            };
        }
        if !ep.enabled {
            return EndpointLookup::Inactive {
                name: entry.name.clone(),
                reason: "disabled",
            };
        }
        EndpointLookup::Active(ep.clone())
    }

    /// Check the per-endpoint token bucket; returns `Err(retry_after_secs)` when limited.
    pub(crate) fn check_rate_limit(&self, endpoint: &str) -> Result<(), u64> {
        let limiter = {
            let mut map = self.limiters.lock();
            map.entry(endpoint.to_owned())
                .or_insert_with(|| {
                    let quota = Quota::per_minute(self.rate_limit.per_minute)
                        .allow_burst(self.rate_limit.burst);
                    Arc::new(RateLimiter::direct(quota))
                })
                .clone()
        };
        match limiter.check() {
            Ok(()) => Ok(()),
            Err(nu) => {
                let wait = nu.wait_time_from(DefaultClock::default().now());
                let secs = u64::try_from(wait.as_millis().div_ceil(1000))
                    .unwrap_or(u64::MAX)
                    .max(1);
                Err(secs)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn limiter_names(&self) -> Vec<String> {
        self.limiters.lock().keys().cloned().collect()
    }

    /// Read-only resolution of when `endpoint`'s secret was rotated to its current version.
    ///
    /// Never writes to SQLite (safe to call before signature verification). Prefers the current
    /// version's `updated` RFC 3339 timestamp from `vault.list()`, falling back to a read-only
    /// `store.get_rotated_ms` lookup.
    pub(crate) async fn resolve_rotated_ms(
        &self,
        vault: &secrets::Vault,
        endpoint: &Endpoint,
    ) -> Option<u64> {
        let vault_info = vault.list().into_iter().find(|s| s.name == endpoint.secret);
        if let Some(info) = vault_info
            && let Ok(dt) = DateTime::parse_from_rfc3339(&info.updated)
            && let Ok(ms) = u64::try_from(dt.timestamp_millis())
        {
            return Some(ms);
        }
        self.store
            .get_rotated_ms(&endpoint.name)
            .await
            .ok()
            .flatten()
    }

    /// Persist the observed vault secret version ONLY after signature verification has succeeded,
    /// and only when the version changed since our last in-memory observation.
    pub(crate) async fn record_secret_version(
        &self,
        vault: &secrets::Vault,
        endpoint: &Endpoint,
        now_ms: u64,
    ) {
        let Some(info) = vault.list().into_iter().find(|s| s.name == endpoint.secret) else {
            return;
        };
        let needs_update = {
            let cache = self.observed_versions.lock();
            cache.get(&endpoint.name).copied() != Some(info.current)
        };
        if needs_update
            && self
                .store
                .observe_secret_version(&endpoint.name, info.current, now_ms)
                .await
                .is_ok()
        {
            self.observed_versions
                .lock()
                .insert(endpoint.name.clone(), info.current);
        }
    }

    // ---- High-level operations (tools + RPC) ----

    /// Create a new endpoint YAML file, generate its secret in the vault if absent, file the
    /// approval card, and return the URL and `"pending approval"`.
    pub async fn create_endpoint(
        &self,
        req: CreateEndpointRequest,
    ) -> Result<CreateEndpointResult, WebhooksError> {
        let _guard = self.mutation_lock.lock().await;
        if !valid_endpoint_name(&req.name) {
            return Err(WebhooksError::Invalid(format!(
                "invalid endpoint name {:?}; expected [a-z0-9][a-z0-9-]{{0,31}}",
                req.name
            )));
        }
        let target_path = self.events_dir.join(format!("{}.yaml", req.name));
        if target_path.exists() {
            return Err(WebhooksError::Exists(req.name));
        }

        let id = generate_id();
        let secret_name = req
            .secret
            .clone()
            .unwrap_or_else(|| format!("events.{}", req.name));
        let max_body = req
            .max_body
            .clone()
            .map(BodySizeSpec::Text)
            .unwrap_or_else(|| BodySizeSpec::Text("1MiB".to_owned()));

        let file = EndpointFile {
            id: id.clone(),
            scheme: req.scheme,
            secret: secret_name.clone(),
            grace: "24h".to_owned(),
            max_body,
            allow_ips: req.allow_ips.unwrap_or_default(),
            enabled: true,
            note: req.note.clone().unwrap_or_default(),
            hmac: req.hmac,
            type_from: req.type_from,
            id_from: req.id_from,
        };

        let yaml = render_yaml(&file).map_err(WebhooksError::Invalid)?;
        // Validate completely before touching the vault or disk.
        let _ep = parse_bytes(&req.name, yaml.as_bytes()).map_err(WebhooksError::Invalid)?;

        // Create secret in vault if absent.
        let mut secret_created = false;
        if let Some(vault) = self.vault()
            && !vault.is_sealed()
            && vault.get(&secret_name, 0).is_none()
        {
            let generated = generate_secret(req.scheme);
            let note = if file.note.is_empty() {
                format!("Webhook secret for {}", req.name)
            } else {
                file.note.clone()
            };
            vault
                .set(&secret_name, &generated, Some(&note), "webhooks")
                .await
                .map_err(WebhooksError::Internal)?;
            secret_created = true;
        }

        let path = write_atomic(&self.events_dir, &req.name, &yaml)
            .map_err(|e| WebhooksError::Internal(format!("write endpoint file: {e}")))?;

        self.reload_all()
            .await
            .map_err(|e| WebhooksError::Internal(format!("reload endpoints: {e}")))?;

        let status = self.host().receiver_status().await;
        let url = format_endpoint_url(&status, &id);

        Ok(CreateEndpointResult {
            name: req.name,
            id,
            url,
            secret: secret_name,
            secret_created,
            status: "pending approval".to_owned(),
            path: path.display().to_string(),
        })
    }

    /// List all endpoints with approval status, URL, and counters.
    pub async fn list_endpoints(&self) -> Result<Vec<EndpointView>, WebhooksError> {
        let mut counters = self
            .store
            .all_counters()
            .await
            .map_err(|e| WebhooksError::Internal(e.to_string()))?;
        self.merge_all_rejected(&mut counters);
        let receiver = self.host().receiver_status().await;
        let entries: Vec<LoadedEntry> = self.table.read().by_name.values().cloned().collect();
        Ok(entries
            .into_iter()
            .map(|e| entry_to_view(&e, &receiver, counters.get(&e.name)))
            .collect())
    }

    /// Approve an endpoint file (HumanPress-gated).
    ///
    /// When no receiver share is live yet, also calls `Host::receiver_ensure`.
    pub async fn approve_endpoint(
        &self,
        name: &str,
        expected_sha256: Option<&str>,
        press: &HumanPress,
    ) -> Result<EndpointView, WebhooksError> {
        let _guard = self.mutation_lock.lock().await;
        if !valid_endpoint_name(name) {
            return Err(WebhooksError::Invalid(format!(
                "invalid endpoint name {name:?}"
            )));
        }
        let path = self.events_dir.join(format!("{name}.yaml"));
        let bytes = std::fs::read(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                WebhooksError::NotFound(format!("no endpoint named {name}"))
            } else {
                WebhooksError::Internal(format!("read {}: {e}", path.display()))
            }
        })?;
        let ep = parse_bytes(name, &bytes).map_err(WebhooksError::Invalid)?;
        if let Some(want) = expected_sha256
            && want != ep.sha256
        {
            return Err(WebhooksError::Stale(name.to_owned()));
        }

        let key = self.ensure_grants_key().await?;
        let approved_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        let grant = grants::sign_grant(&key, &ep.name, &ep.sha256, &approved_at, press.client())
            .map_err(|e| WebhooksError::Internal(format!("sign grant: {e}")))?;
        self.store
            .put_grant(&grant)
            .await
            .map_err(|e| WebhooksError::Internal(format!("store grant: {e}")))?;

        self.reload_all()
            .await
            .map_err(|e| WebhooksError::Internal(format!("reload endpoints: {e}")))?;

        // Design §2: when no receiver share is live, also create it through share::receiver::ensure.
        let receiver = self.host().receiver_status().await;
        if receiver.state != "live"
            && receiver.state != "pending"
            && let Err(e) = self.host().receiver_ensure(press.owner_press(), None).await
        {
            tracing::warn!(endpoint = %name, error = %e, "webhooks: receiver_ensure after approve failed");
        }

        self.get_endpoint_view(name).await
    }

    /// Enable or disable an endpoint.
    ///
    /// Flips only `enabled` in memory from the already-read `prev_bytes`, writes those exact bytes,
    /// and if `prev_bytes` held a valid MAC'd grant, re-signs the grant ONLY for that exact new
    /// hash (preserving `approved_at` and `approved_via`). An unapproved or concurrently modified
    /// file can NEVER receive a grant via this method.
    pub async fn set_enabled(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<EndpointView, WebhooksError> {
        let _guard = self.mutation_lock.lock().await;
        if !valid_endpoint_name(name) {
            return Err(WebhooksError::Invalid(format!(
                "invalid endpoint name {name:?}"
            )));
        }
        let path = self.events_dir.join(format!("{name}.yaml"));
        let prev_bytes = std::fs::read(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                WebhooksError::NotFound(format!("no endpoint named {name}"))
            } else {
                WebhooksError::Internal(format!("read {}: {e}", path.display()))
            }
        })?;
        self.set_enabled_from_bytes(name, enabled, &prev_bytes)
            .await
    }

    /// Inner helper for [`Self::set_enabled`]: operates strictly on the caller-supplied
    /// `prev_bytes` and aborts with [`WebhooksError::Stale`] if the file on disk changed since
    /// `prev_bytes` was read (preventing TOCTOU grant signing for unreviewed edits).
    pub(crate) async fn set_enabled_from_bytes(
        &self,
        name: &str,
        enabled: bool,
        prev_bytes: &[u8],
    ) -> Result<EndpointView, WebhooksError> {
        let path = self.events_dir.join(format!("{name}.yaml"));
        let prev_sha = sha256_hex(prev_bytes);

        let key = self.grants_key.read().await.clone();
        let existing_grant = self
            .store
            .get_grant(name)
            .await
            .map_err(|e| WebhooksError::Internal(e.to_string()))?;
        if existing_grant.is_some() && key.is_none() {
            return Err(WebhooksError::Unavailable(
                "secrets vault is unavailable; cannot update approved endpoint".to_owned(),
            ));
        }
        let was_approved = match (&key, &existing_grant) {
            (Some(k), Some(g)) => grants::verify_grant(k, g, name, &prev_sha),
            _ => false,
        };

        // Flip `enabled` strictly in memory from the already-verified `prev_bytes`.
        let (new_bytes, ep) = endpoint::rewrite_enabled_bytes(name, prev_bytes, enabled)
            .map_err(WebhooksError::Invalid)?;

        // Guard against an external edit landing between verification and write.
        let disk_bytes = std::fs::read(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                WebhooksError::NotFound(format!("no endpoint named {name}"))
            } else {
                WebhooksError::Internal(format!("read {}: {e}", path.display()))
            }
        })?;
        if disk_bytes != prev_bytes {
            return Err(WebhooksError::Stale(name.to_owned()));
        }

        let new_yaml = std::str::from_utf8(&new_bytes)
            .map_err(|e| WebhooksError::Internal(format!("utf8: {e}")))?;
        write_atomic(&self.events_dir, name, new_yaml)
            .map_err(|e| WebhooksError::Internal(format!("write {}: {e}", path.display())))?;

        if was_approved && let (Some(k), Some(prev_g)) = (key.as_deref(), existing_grant.as_ref()) {
            let updated_grant = grants::sign_grant(
                k,
                &ep.name,
                &ep.sha256,
                &prev_g.approved_at,
                &prev_g.approved_via,
            )
            .map_err(|e| WebhooksError::Internal(format!("re-sign grant: {e}")))?;
            self.store
                .put_grant(&updated_grant)
                .await
                .map_err(|e| WebhooksError::Internal(e.to_string()))?;
        }

        self.reload_all()
            .await
            .map_err(|e| WebhooksError::Internal(e.to_string()))?;

        self.get_endpoint_view(name).await
    }

    /// Reveal the current signing secret for an endpoint (HumanPress-gated, Approved endpoints only).
    pub async fn reveal_secret(
        &self,
        name: &str,
        _press: &HumanPress,
    ) -> Result<SecretReveal, WebhooksError> {
        let secret_name = {
            let g = self.table.read();
            let entry = g
                .by_name
                .get(name)
                .ok_or_else(|| WebhooksError::NotFound(format!("no endpoint named {name}")))?;
            if entry.grant_unverified {
                return Err(WebhooksError::Unavailable(
                    "secrets vault is unavailable; endpoint approval cannot be verified".to_owned(),
                ));
            }
            if entry.approval != ApprovalStatus::Approved {
                return Err(WebhooksError::Invalid(format!(
                    "endpoint {name} must be approved before revealing its secret"
                )));
            }
            let ep = entry.endpoint.as_ref().ok_or_else(|| {
                WebhooksError::Invalid(format!("endpoint {name} has invalid YAML"))
            })?;
            ep.secret.clone()
        };
        let vault = self.vault().ok_or_else(|| {
            WebhooksError::Unavailable("secrets vault is not attached".to_owned())
        })?;
        if vault.is_sealed() {
            return Err(WebhooksError::Unavailable(
                "secrets vault is sealed".to_owned(),
            ));
        }
        let val = vault.get(&secret_name, 0).ok_or_else(|| {
            WebhooksError::NotFound(format!("secret {secret_name} not found in vault"))
        })?;
        Ok(SecretReveal {
            name: name.to_owned(),
            secret: secret_name,
            value: (*val).clone(),
        })
    }

    /// List recent webhook events.
    pub async fn list_events(
        &self,
        endpoint: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<EventRecord>, WebhooksError> {
        self.store
            .list_events(endpoint, limit.unwrap_or(50))
            .await
            .map_err(|e| WebhooksError::Internal(e.to_string()))
    }

    /// Dry-run an already persisted event against matching routines (nothing fires).
    pub async fn dry_run(
        &self,
        event_id: &str,
        routine: Option<String>,
    ) -> Result<Vec<Match>, WebhooksError> {
        let ev = self.load_inbound(event_id).await?;
        self.host()
            .dispatch(ev, true, routine)
            .await
            .map_err(WebhooksError::Internal)
    }

    /// Replay a persisted event against a single named routine.
    pub async fn replay(
        &self,
        event_id: &str,
        routine: String,
    ) -> Result<Vec<Match>, WebhooksError> {
        if routine.trim().is_empty() {
            return Err(WebhooksError::Invalid(
                "routine name cannot be empty".to_owned(),
            ));
        }
        let ev = self.load_inbound(event_id).await?;
        self.host()
            .dispatch(ev, false, Some(routine))
            .await
            .map_err(WebhooksError::Internal)
    }

    /// Current receiver share status plus aggregate accepted bytes.
    pub async fn receiver_status(&self) -> ReceiverView {
        let st = self.host().receiver_status().await;
        let bytes = self.store.total_bytes().await.unwrap_or(0);
        receiver_to_view(st, bytes)
    }

    /// Enable / ensure the permanent receiver share (HumanPress-gated; clears any off intent).
    pub async fn receiver_enable(
        &self,
        press: &HumanPress,
        name: Option<String>,
    ) -> Result<ReceiverView, WebhooksError> {
        let st = self
            .host()
            .receiver_enable(press.owner_press(), name)
            .await
            .map_err(WebhooksError::Unavailable)?;
        let bytes = self.store.total_bytes().await.unwrap_or(0);
        Ok(receiver_to_view(st, bytes))
    }

    /// Stop the permanent receiver share(s) and keep them off until explicitly re-enabled.
    pub async fn receiver_disable(&self) -> Result<ReceiverView, WebhooksError> {
        let st = self
            .host()
            .receiver_disable()
            .await
            .map_err(WebhooksError::Unavailable)?;
        let bytes = self.store.total_bytes().await.unwrap_or(0);
        Ok(receiver_to_view(st, bytes))
    }

    async fn load_inbound(&self, event_id: &str) -> Result<Inbound, WebhooksError> {
        let stored = self
            .store
            .get_event(event_id)
            .await
            .map_err(|e| WebhooksError::Internal(e.to_string()))?
            .ok_or_else(|| WebhooksError::NotFound(format!("no event with id {event_id}")))?;
        let body: serde_json::Value =
            serde_json::from_slice(&stored.body).unwrap_or(serde_json::Value::Null);
        Ok(Inbound {
            endpoint: stored.record.endpoint,
            event_type: stored.record.event_type,
            event_id: stored.record.id,
            delivery_id: stored.record.delivery_id,
            received_ms: stored.record.received_ms,
            body,
        })
    }

    async fn get_endpoint_view(&self, name: &str) -> Result<EndpointView, WebhooksError> {
        let entry = self
            .table
            .read()
            .by_name
            .get(name)
            .cloned()
            .ok_or_else(|| WebhooksError::NotFound(format!("no endpoint named {name}")))?;
        let mut counters = self
            .store
            .get_counters(name)
            .await
            .map_err(|e| WebhooksError::Internal(e.to_string()))?;
        self.merge_rejected_for(name, &mut counters);
        let receiver = self.host().receiver_status().await;
        Ok(entry_to_view(&entry, &receiver, Some(&counters)))
    }
}

fn classify_grant(
    key: Option<&[u8; 32]>,
    grant: Option<&Grant>,
    name: &str,
    sha256: &str,
) -> (ApprovalStatus, Option<String>, Option<String>, bool) {
    match grant {
        None => (ApprovalStatus::Pending, None, None, false),
        Some(g) => match key {
            None => (ApprovalStatus::Pending, None, None, true),
            Some(k) if grants::verify_grant(k, g, name, sha256) => (
                ApprovalStatus::Approved,
                Some(g.approved_at.clone()),
                Some(g.approved_via.clone()),
                false,
            ),
            Some(_) => (ApprovalStatus::Changed, None, None, false),
        },
    }
}

fn format_endpoint_url(status: &ReceiverStatus, id: &str) -> String {
    if id.is_empty() {
        return String::new();
    }
    if status.url_base.is_empty() {
        format!("/{id}")
    } else {
        format!("{}/{id}", status.url_base.trim_end_matches('/'))
    }
}

fn entry_to_view(
    entry: &LoadedEntry,
    receiver: &ReceiverStatus,
    counters: Option<&EndpointCounters>,
) -> EndpointView {
    let (id, scheme, secret, enabled, note) = match &entry.endpoint {
        Some(ep) => (
            ep.id.clone(),
            ep.scheme.as_str().to_owned(),
            ep.secret.clone(),
            ep.enabled,
            ep.note.clone(),
        ),
        None => (
            String::new(),
            String::new(),
            String::new(),
            false,
            String::new(),
        ),
    };
    let url = format_endpoint_url(receiver, &id);
    EndpointView {
        name: entry.name.clone(),
        id,
        url,
        scheme,
        secret,
        enabled,
        note,
        sha256: entry.sha256.clone(),
        approval: entry.approval,
        approved_at: entry.approved_at.clone(),
        approved_via: entry.approved_via.clone(),
        error: entry.error.clone(),
        counters: counters.cloned().unwrap_or_default(),
    }
}

fn receiver_to_view(st: ReceiverStatus, bytes: u64) -> ReceiverView {
    ReceiverView {
        host: st.host,
        url: st.url_base,
        engine: st.engine,
        state: st.state,
        share_id: st.share_id,
        bytes,
    }
}
