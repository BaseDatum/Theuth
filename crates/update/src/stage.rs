//! Engine-side relay stage reporter implementing STAGE CONTRACT v2.
//!
//! Posts signed lifecycle stage updates (`downloading`, `installing`,
//! `restarting`, `starting`, `ready`, `failed`) to `POST /stage/v1/{stage_id}`
//! on the engine's configured relay uplink so remote clients (e.g. a phone
//! whose only node is updating) can poll progress across a restart.
//!
//! Cryptography:
//! - Uses the engine's existing ML-DSA-65 link identity (`<data_dir>/link/identity.mldsa`).
//! - `stage_id = base64url_nopad(sha256(engine_mldsa_pub_bytes))` (43 chars).
//! - Signature: FIPS 204 ML-DSA-65 via `pqsig::SigningKey::sign_tagged` over
//!   `"theuth/stage/v1\n" || stage_id || "\n" || seq || "\n" || sha256_b64url(canonical_json({rec, readers}))`.
//!
//! Delivery guarantees:
//! - Strictly best-effort: each post has a 2 s timeout, at most one post is in
//!   flight at a time, and when multiple updates arrive while one is in flight,
//!   the newest record wins.
//! - Reporting never blocks or delays startup or RPC handlers.
//! - When no ML-DSA identity exists or no relay is configured, the reporter is
//!   a no-op.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use runtime::Runtime;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use sqlx::Row as _;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tokio::sync::Notify;

/// Domain-separation prefix for STAGE CONTRACT v2 signatures.
pub const STAGE_SIGN_TAG: &[u8] = b"theuth/stage/v1\n";

/// Per-request timeout for best-effort relay stage posts.
pub const STAGE_POST_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum number of reader hashes included per stage post (STAGE CONTRACT v2).
pub const MAX_READERS: usize = 32;

/// Lifecycle stages reported to the relay (STAGE CONTRACT v2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// Downloading the release archive.
    Downloading,
    /// Staging and atomically swapping the new binary or bundle.
    Installing,
    /// Draining and restarting into the newly installed release.
    Restarting,
    /// Early startup before mesh, sessions, or RPC/UI server init.
    Starting,
    /// RPC listener is bound and serving requests.
    Ready,
    /// Update failed; `error` carries the diagnostic reason.
    Failed,
}

impl Stage {
    /// Wire string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Downloading => "downloading",
            Self::Installing => "installing",
            Self::Restarting => "restarting",
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }
}

/// Inner `rec` object in `POST /stage/v1/{stage_id}`.
///
/// All five fields are always serialized (with `null` for `None`) so canonical
/// JSON signing is unambiguous across implementations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageRec {
    /// Current lifecycle stage.
    pub stage: Stage,
    /// Running engine product version.
    pub version: String,
    /// Target release version when updating, else `None`.
    pub target_version: Option<String>,
    /// Error message (populated iff `stage == Stage::Failed`).
    pub error: Option<String>,
    /// Unix timestamp in milliseconds when the record was created.
    pub at_ms: u64,
}

/// Signed request body for `POST /stage/v1/{stage_id}` (STAGE CONTRACT v2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagePostBody {
    /// Envelope schema version (always `1`).
    pub v: u8,
    /// Strictly monotonic per-engine sequence number.
    pub seq: u64,
    /// Stage record payload.
    pub rec: StageRec,
    /// Owner device reader key hashes (`base64url_nopad(sha256(device_mldsa_pub))`, max 32).
    pub readers: Vec<String>,
    /// Engine's ML-DSA-65 public key (`base64url_nopad`, 1,952 bytes).
    pub pubkey: String,
    /// ML-DSA-65 signature over the STAGE CONTRACT v2 signing input (`base64url_nopad`).
    pub sig: String,
}

/// Compute `stage_id = base64url_nopad(sha256(pubkey_bytes))` (43 chars).
pub fn stage_id_for_pubkey(pubkey_bytes: &[u8]) -> String {
    let digest = Sha256::digest(pubkey_bytes);
    URL_SAFE_NO_PAD.encode(digest)
}

/// Compute canonical compact JSON (object keys sorted lexicographically at
/// every nesting level, no whitespace).
pub fn canonical_json(value: &serde_json::Value) -> String {
    fn write_canonical(v: &serde_json::Value, out: &mut String) {
        match v {
            serde_json::Value::Object(map) => {
                let sorted: BTreeMap<&str, &serde_json::Value> =
                    map.iter().map(|(k, val)| (k.as_str(), val)).collect();
                out.push('{');
                for (i, (k, val)) in sorted.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(k).expect("string key serializes"));
                    out.push(':');
                    write_canonical(val, out);
                }
                out.push('}');
            }
            serde_json::Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_canonical(item, out);
                }
                out.push(']');
            }
            other => {
                out.push_str(&serde_json::to_string(other).expect("json primitive serializes"));
            }
        }
    }

    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

/// Build the canonical payload `{rec, readers}` hash:
/// `base64url_nopad(sha256(canonical_json({"rec": rec, "readers": readers})))`.
pub fn payload_hash_b64url(rec: &StageRec, readers: &[String]) -> String {
    let val = serde_json::json!({
        "rec": rec,
        "readers": readers,
    });
    let canon = canonical_json(&val);
    let digest = Sha256::digest(canon.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

/// Build the signing body after [`STAGE_SIGN_TAG`]:
/// `"{stage_id}\n{seq}\n{sha256_b64url(canonical_json({rec, readers}))}"`.
pub fn stage_signing_body(stage_id: &str, seq: u64, rec: &StageRec, readers: &[String]) -> String {
    let hash = payload_hash_b64url(rec, readers);
    format!("{stage_id}\n{seq}\n{hash}")
}

/// Build and sign a STAGE CONTRACT v2 post body with `sk`.
pub fn sign_stage_post(
    sk: &pqsig::SigningKey,
    seq: u64,
    rec: StageRec,
    readers: Vec<String>,
) -> (String, StagePostBody) {
    let vk = sk.verifying_key();
    let pk_bytes = vk.to_bytes();
    let stage_id = stage_id_for_pubkey(&pk_bytes);
    let pubkey = URL_SAFE_NO_PAD.encode(pk_bytes);
    let signing_body = stage_signing_body(&stage_id, seq, &rec, &readers);
    let sig = sk
        .sign_tagged(STAGE_SIGN_TAG, signing_body.as_bytes())
        .to_b64url();
    let body = StagePostBody {
        v: 1,
        seq,
        rec,
        readers,
        pubkey,
        sig,
    };
    (stage_id, body)
}

/// Verify a signed [`StagePostBody`] against `stage_id` per STAGE CONTRACT v2.
pub fn verify_stage_post(stage_id: &str, body: &StagePostBody) -> Result<(), pqsig::PqError> {
    if body.v != 1 {
        return Err(pqsig::PqError::InvalidEncoding);
    }
    let vk = pqsig::VerifyingKey::from_b64url(&body.pubkey)?;
    if stage_id_for_pubkey(&vk.to_bytes()) != stage_id {
        return Err(pqsig::PqError::VerifyFailed);
    }
    let sig = pqsig::Signature::from_b64url(&body.sig)?;
    let signing_body = stage_signing_body(stage_id, body.seq, &body.rec, &body.readers);
    vk.verify_tagged(STAGE_SIGN_TAG, signing_body.as_bytes(), &sig)
}

/// Convert a configured relay origin (`wss://...`, `ws://...`, `https://...`,
/// `http://...`) into an HTTP(S) base URL with no trailing slash.
pub fn relay_http_base(relay: &str) -> Option<String> {
    let trimmed = relay.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let converted = if let Some(rest) = trimmed.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("ws://") {
        format!("http://{rest}")
    } else if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        trimmed.to_owned()
    } else {
        return None;
    };
    // Ensure valid URL with host.
    let parsed = url::Url::parse(&converted).ok()?;
    parsed.host_str()?;
    Some(converted)
}

/// Read the engine's existing ML-DSA-65 link identity (`<data_dir>/link/identity.mldsa`)
/// without creating or modifying any files. Returns `None` if absent or invalid.
pub fn load_engine_mldsa_key(data_dir: &Path) -> Option<pqsig::SigningKey> {
    let path = data_dir.join("link").join("identity.mldsa");
    let bytes = std::fs::read(&path).ok()?;
    let seed: [u8; pqsig::SEED_LEN] = bytes.as_slice().try_into().ok()?;
    Some(pqsig::SigningKey::from_seed(&seed))
}

/// Read owner device ML-DSA-65 reader hashes from `<data_dir>/link.sqlite`
/// (`devices.mldsa_pub` where `revoked_ms IS NULL`) and `<data_dir>/mesh.sqlite`
/// (`peer_pq_keys.mldsa_pk`), returning up to [`MAX_READERS`] deduplicated,
/// sorted `base64url_nopad(sha256(mldsa_pub_bytes))` strings.
pub async fn collect_readers(data_dir: &Path) -> Vec<String> {
    let mut hashes: BTreeSet<String> = BTreeSet::new();

    // 1. Paired owner devices in `<data_dir>/link.sqlite`.
    let link_db = data_dir.join("link.sqlite");
    if link_db.is_file()
        && let Ok(pool) = open_readonly_sqlite(&link_db).await
    {
        if let Ok(rows) = sqlx::query(
            "SELECT mldsa_pub FROM devices WHERE revoked_ms IS NULL AND mldsa_pub IS NOT NULL",
        )
        .fetch_all(&pool)
        .await
        {
            for row in rows {
                if let Ok(Some(b64_pub)) = row.try_get::<Option<String>, _>("mldsa_pub")
                    && let Ok(raw) = URL_SAFE_NO_PAD.decode(b64_pub.trim().as_bytes())
                    && raw.len() == pqsig::PK_LEN
                {
                    hashes.insert(stage_id_for_pubkey(&raw));
                }
            }
        }
        pool.close().await;
    }

    // 2. Owner mesh peer ML-DSA-65 keys in `<data_dir>/mesh.sqlite` (`peer_pq_keys`).
    let mesh_db = data_dir.join("mesh.sqlite");
    if mesh_db.is_file()
        && let Ok(pool) = open_readonly_sqlite(&mesh_db).await
    {
        if let Ok(rows) = sqlx::query("SELECT mldsa_pk FROM peer_pq_keys")
            .fetch_all(&pool)
            .await
        {
            for row in rows {
                if let Ok(raw) = row.try_get::<Vec<u8>, _>("mldsa_pk")
                    && raw.len() == pqsig::PK_LEN
                {
                    hashes.insert(stage_id_for_pubkey(&raw));
                }
            }
        }
        pool.close().await;
    }

    hashes.into_iter().take(MAX_READERS).collect()
}

async fn open_readonly_sqlite(path: &Path) -> anyhow::Result<sqlx::SqlitePool> {
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .create_if_missing(false)
        .busy_timeout(Duration::from_millis(500));
    Ok(SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await?)
}

/// Transport sink for stage posts (production HTTP client or test double).
#[async_trait::async_trait]
pub trait StageSink: Send + Sync {
    /// Post `body` to `POST {relay_base}/stage/v1/{stage_id}`.
    async fn post_stage(&self, stage_id: &str, body: StagePostBody) -> anyhow::Result<()>;
}

/// Production HTTP [`StageSink`] posting JSON to `{relay_http_base}/stage/v1/{stage_id}`.
pub struct HttpStageSink {
    client: reqwest::Client,
    relay_base: String,
}

impl HttpStageSink {
    /// Create a new HTTP stage sink targeting `relay_base` (`https://...` or `http://...`).
    pub fn new(relay_base: String) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(STAGE_POST_TIMEOUT)
            .timeout(STAGE_POST_TIMEOUT)
            .user_agent(format!("theuth/{}", platform::version::get()))
            .build()?;
        Ok(Self { client, relay_base })
    }
}

#[async_trait::async_trait]
impl StageSink for HttpStageSink {
    async fn post_stage(&self, stage_id: &str, body: StagePostBody) -> anyhow::Result<()> {
        let url = format!("{}/stage/v1/{stage_id}", self.relay_base);
        let resp = self.client.post(&url).json(&body).send().await?;
        let status = resp.status();
        if status.is_success() {
            Ok(())
        } else {
            anyhow::bail!("POST {url}: HTTP {status}");
        }
    }
}

/// Source of owner reader key hashes (read from sqlite in prod, injectable in tests).
#[async_trait::async_trait]
pub trait ReaderSource: Send + Sync {
    /// Return up to [`MAX_READERS`] `base64url_nopad(sha256(device_mldsa_pub))` hashes.
    async fn readers(&self) -> Vec<String>;
}

struct SqliteReaderSource {
    data_dir: PathBuf,
}

#[async_trait::async_trait]
impl ReaderSource for SqliteReaderSource {
    async fn readers(&self) -> Vec<String> {
        collect_readers(&self.data_dir).await
    }
}

/// Static reader list for tests.
pub struct StaticReaderSource(pub Vec<String>);

#[async_trait::async_trait]
impl ReaderSource for StaticReaderSource {
    async fn readers(&self) -> Vec<String> {
        self.0.iter().take(MAX_READERS).cloned().collect()
    }
}

#[derive(Clone, Debug)]
struct PendingPost {
    stage: Stage,
    version: String,
    target_version: Option<String>,
    error: Option<String>,
}

struct ReporterInner {
    sk: pqsig::SigningKey,
    seq: AtomicU64,
    seq_file: Option<PathBuf>,
    pending: Mutex<Option<PendingPost>>,
    notify: Notify,
    timeout: Duration,
}

/// Best-effort, non-blocking, coalescing engine stage reporter.
///
/// Cloning is cheap (`Arc`). A no-op reporter (`StageReporter::noop()`) is used
/// when no ML-DSA identity or relay URL is configured.
#[derive(Clone)]
pub struct StageReporter {
    inner: Option<Arc<ReporterInner>>,
}

impl Default for StageReporter {
    fn default() -> Self {
        Self::noop()
    }
}

impl StageReporter {
    /// A no-op reporter that silently drops all stage reports.
    pub fn noop() -> Self {
        Self { inner: None }
    }

    /// True when this reporter is armed with an ML-DSA identity and a sink.
    pub fn is_active(&self) -> bool {
        self.inner.is_some()
    }

    /// Construct a reporter from `rt` (`rt.data_dir` and `link:` config section).
    /// Returns a no-op reporter when `link.enabled` is false, `link.relay` is
    /// empty/invalid, or `<data_dir>/link/identity.mldsa` is missing.
    pub fn from_runtime(rt: &Runtime) -> Self {
        let enabled = rt
            .config
            .extract_inner::<bool>("link.enabled")
            .unwrap_or(false);
        if !enabled {
            return Self::noop();
        }
        let relay = rt
            .config
            .extract_inner::<String>("link.relay")
            .unwrap_or_else(|_| "wss://relay.theuth.io".to_owned());
        let Some(relay_base) = relay_http_base(&relay) else {
            return Self::noop();
        };
        let Some(sk) = load_engine_mldsa_key(&rt.data_dir) else {
            tracing::debug!("stage reporter: no link/identity.mldsa; disabled");
            return Self::noop();
        };
        let Ok(sink) = HttpStageSink::new(relay_base) else {
            return Self::noop();
        };
        let seq_file = rt.data_dir.join("updates").join("stage_seq");
        Self::with_sink(
            sk,
            Arc::new(sink),
            Arc::new(SqliteReaderSource {
                data_dir: rt.data_dir.clone(),
            }),
            Some(seq_file),
            STAGE_POST_TIMEOUT,
        )
    }

    /// Construct a reporter backed by a custom [`StageSink`] and [`ReaderSource`]
    /// (for deterministic tests and custom transports).
    pub fn with_sink(
        sk: pqsig::SigningKey,
        sink: Arc<dyn StageSink>,
        readers: Arc<dyn ReaderSource>,
        seq_file: Option<PathBuf>,
        timeout: Duration,
    ) -> Self {
        let initial_seq = load_initial_seq(seq_file.as_deref());
        let inner = Arc::new(ReporterInner {
            sk,
            seq: AtomicU64::new(initial_seq),
            seq_file,
            pending: Mutex::new(None),
            notify: Notify::new(),
            timeout,
        });
        spawn_worker(Arc::clone(&inner), sink, readers);
        Self { inner: Some(inner) }
    }

    /// Enqueue a stage update (non-blocking; overwrites any un-sent older
    /// update so newest wins). `error` is kept iff `stage == Stage::Failed`.
    pub fn report(
        &self,
        stage: Stage,
        version: impl Into<String>,
        target_version: Option<String>,
        error: Option<String>,
    ) {
        let Some(inner) = &self.inner else {
            return;
        };
        let normalized_error = if stage == Stage::Failed {
            Some(
                error
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "update failed".to_owned()),
            )
        } else {
            None
        };
        let item = PendingPost {
            stage,
            version: version.into(),
            target_version,
            error: normalized_error,
        };
        if let Ok(mut guard) = inner.pending.lock() {
            *guard = Some(item);
        }
        inner.notify.notify_one();
    }

    /// Convenience wrapper using the running binary's product version.
    pub fn report_current(
        &self,
        stage: Stage,
        target_version: Option<String>,
        error: Option<String>,
    ) {
        self.report(stage, platform::version::get(), target_version, error);
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn load_initial_seq(seq_file: Option<&Path>) -> u64 {
    let persisted = seq_file
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    // Seed with at least `now_unix_ms()` so a fresh boot after restart always
    // beats the previous process's sequence numbers even without a seq file,
    // while `persisted` protects against backwards wall-clock jumps.
    persisted.max(now_unix_ms())
}

fn next_seq(inner: &ReporterInner) -> u64 {
    let now = now_unix_ms();
    let mut cur = inner.seq.load(Ordering::SeqCst);
    let next = loop {
        let candidate = cur.max(now).saturating_add(1);
        match inner
            .seq
            .compare_exchange(cur, candidate, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => break candidate,
            Err(observed) => cur = observed,
        }
    };
    if let Some(path) = &inner.seq_file {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, next.to_string());
    }
    next
}

fn spawn_worker(
    inner: Arc<ReporterInner>,
    sink: Arc<dyn StageSink>,
    readers: Arc<dyn ReaderSource>,
) {
    tokio::spawn(async move {
        loop {
            let next = {
                let mut guard = inner.pending.lock().unwrap_or_else(|e| e.into_inner());
                guard.take()
            };
            let Some(item) = next else {
                inner.notify.notified().await;
                continue;
            };

            let seq = next_seq(&inner);
            let rec = StageRec {
                stage: item.stage,
                version: item.version,
                target_version: item.target_version,
                error: item.error,
                at_ms: now_unix_ms(),
            };
            let stage = item.stage;
            let post_fut = async {
                let reader_list = readers.readers().await;
                let (stage_id, body) = sign_stage_post(&inner.sk, seq, rec, reader_list);
                sink.post_stage(&stage_id, body).await
            };

            match tokio::time::timeout(inner.timeout, post_fut).await {
                Ok(Ok(())) => {
                    tracing::debug!(
                        stage = stage.as_str(),
                        seq,
                        "stage reporter: posted to relay"
                    );
                }
                Ok(Err(e)) => {
                    tracing::debug!(
                        stage = stage.as_str(),
                        seq,
                        "stage reporter: relay post failed: {e:#}"
                    );
                }
                Err(_) => {
                    tracing::debug!(
                        stage = stage.as_str(),
                        seq,
                        "stage reporter: relay post timed out"
                    );
                }
            }
        }
    });
}

/// Runtime extension slot holding the active [`StageReporter`] for this engine.
#[derive(Clone, Default)]
struct StageReporterSlot(Arc<OnceLock<StageReporter>>);

/// Install `reporter` on `rt` (first install wins). Returns the active reporter.
pub fn install_stage_reporter(rt: &Runtime, reporter: StageReporter) -> StageReporter {
    let slot = rt.extension(StageReporterSlot::default);
    let _ = slot.0.set(reporter);
    slot.0.get().cloned().unwrap_or_else(StageReporter::noop)
}

/// Retrieve the installed [`StageReporter`] on `rt`, lazily constructing one
/// from `rt` if none was installed yet.
pub fn stage_reporter(rt: &Runtime) -> StageReporter {
    let slot = rt.extension(StageReporterSlot::default);
    slot.0
        .get_or_init(|| StageReporter::from_runtime(rt))
        .clone()
}

/// Report an engine lifecycle stage (`starting`, `ready`, etc.) through the
/// runtime's [`StageReporter`]. Safe and non-blocking even when no relay or
/// ML-DSA key is configured.
pub fn report_lifecycle(rt: &Runtime, stage: Stage) {
    stage_reporter(rt).report_current(stage, None, None);
}
