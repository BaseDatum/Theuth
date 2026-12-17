//! Update and startup stage slots for remote nodes (STAGE CONTRACT v2).
//!
//! While an engine is updating or restarting and unreachable on `/h/{id}`, it posts
//! signed stage updates here and the owner's devices poll them.
//!
//! Slots are keyed by `stage_id = base64url_nopad(sha256(engine_mldsa_pub_bytes))` (43 chars)
//! using the engine's existing FIPS 204 ML-DSA-65 link-3 identity (`<data_dir>/link/identity.mldsa`).
//! The relay stays blind to pairings and creates no new keys:
//!
//! - `POST /stage/v1/{stage_id}`: enforces a per-IP token-bucket rate limit (`429`), authenticates
//!   the engine's ML-DSA-65 pubkey against `stage_id`, verifies its signature over
//!   `theuth/stage/v1\n{stage_id}\n{seq}\n{payload_hash}`, enforces monotonic `seq`, stores the
//!   latest [`MAX_HISTORY`] records and latest `readers` allowlist, and responds `204` (`403` on
//!   auth failure, `409` on stale/replayed `seq`, `503` on cap).
//! - `POST /stage/v1/{stage_id}/read`: enforces the per-IP token-bucket rate limit (`429`), checks
//!   `at` within ±120 s and verifies the device's ML-DSA-65 signature over
//!   `theuth/stage-read/v1\n{stage_id}\n{at}` (`403` on failure without revealing slot existence),
//!   returns `404` when the slot is absent or expired (before checking `readers`), returns `403`
//!   when `sha256(device_pubkey)` is not in `readers`, or `200` JSON with
//!   `Cache-Control: no-store`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    CACHE_CONTROL, RETRY_AFTER,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::push::limits::TokenBucket;

/// How long a stage slot lives from its last accepted post (24 hours).
pub const TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// Maximum number of stage records retained per `stage_id` (newest first).
pub const MAX_HISTORY: usize = 20;
/// Maximum number of authorized reader hashes per post.
pub const MAX_READERS: usize = 32;
/// Maximum HTTP request body size for stage endpoints (32 KiB).
pub const MAX_BODY_BYTES: usize = 32 * 1024;
/// Allowed clock skew on read requests (±120 s).
pub const READ_CLOCK_SKEW_SECS: u64 = 120;
/// Default cap on simultaneous stage slots; posts past it answer 503.
pub const DEFAULT_MAX_ENTRIES: usize = 4096;
/// Default cap on total tracked slot bytes; posts past it answer 503.
pub const DEFAULT_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Default per-IP token-bucket burst for `/stage/v1/*`.
pub const DEFAULT_RATE_BURST: f64 = 30.0;
/// Default per-IP token-bucket refill rate (tokens per second) for `/stage/v1/*`.
pub const DEFAULT_RATE_PER_SEC: f64 = 1.0;
/// Default cap on simultaneously tracked per-IP rate-limit buckets.
pub const DEFAULT_MAX_IP_BUCKETS: usize = 65_536;
/// Minimum interval between opportunistic sweeps of idle full IP buckets.
const IP_BUCKET_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Domain-separation prefix for `POST /stage/v1/{stage_id}` signatures.
pub const STAGE_POST_TAG: &[u8] = b"theuth/stage/v1\n";
/// Domain-separation prefix for `POST /stage/v1/{stage_id}/read` signatures.
pub const STAGE_READ_TAG: &[u8] = b"theuth/stage-read/v1\n";

/// `base64url_nopad(32 bytes)`.
const HASH_B64_LEN: usize = 43;
/// Maximum byte length of `version` / `target_version`.
const MAX_VERSION_LEN: usize = 128;
/// Maximum byte length of `error`.
const MAX_ERROR_LEN: usize = 1024;

/// Lifecycle stage reported by an engine during remote update and startup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// Downloading the target release archive.
    Downloading,
    /// Installing the verified release binary.
    Installing,
    /// Handing off to the newly installed binary.
    Restarting,
    /// Early startup before mesh/sessions/UI-server initialization.
    Starting,
    /// RPC server is up and serving requests.
    Ready,
    /// Update or startup failed (`error` must be set).
    Failed,
}

/// One stage record emitted by an engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageRec {
    /// Current lifecycle stage.
    pub stage: Stage,
    /// Running engine version.
    pub version: String,
    /// Target version when updating, or `null`.
    pub target_version: Option<String>,
    /// Failure description; set if and only if `stage == Stage::Failed`.
    pub error: Option<String>,
    /// Engine wall-clock timestamp in Unix milliseconds.
    pub at_ms: u64,
}

impl StageRec {
    fn is_valid(&self) -> bool {
        if self.version.is_empty() || self.version.len() > MAX_VERSION_LEN {
            return false;
        }
        if let Some(target) = self.target_version.as_deref()
            && (target.is_empty() || target.len() > MAX_VERSION_LEN)
        {
            return false;
        }
        match self.stage {
            Stage::Failed => self
                .error
                .as_deref()
                .is_some_and(|e| !e.is_empty() && e.len() <= MAX_ERROR_LEN),
            _ => self.error.is_none(),
        }
    }
}

/// Request body for `POST /stage/v1/{stage_id}`.
#[derive(Deserialize)]
struct PostRequest {
    v: u8,
    seq: u64,
    rec: StageRec,
    readers: Vec<String>,
    pubkey: String,
    sig: String,
}

/// Request body for `POST /stage/v1/{stage_id}/read`.
#[derive(Deserialize)]
struct ReadRequest {
    device_pubkey: String,
    at: u64,
    sig: String,
}

/// Response body for `POST /stage/v1/{stage_id}/read` (`200 OK`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadResponse {
    /// The 43-char `stage_id` (`base64url_nopad(sha256(engine_mldsa_pub))`).
    pub stage_id: String,
    /// Most recently posted stage record (`history[0]`).
    pub last: StageRec,
    /// Stage history, newest first, at most [`MAX_HISTORY`] entries.
    pub history: Vec<StageRec>,
    /// Relay Unix timestamp in milliseconds when the slot was last updated.
    pub updated_ms: u64,
}

struct Slot {
    last_seq: u64,
    history: VecDeque<StageRec>,
    readers: HashSet<[u8; 32]>,
    updated_at: Instant,
    updated_ms: u64,
    bytes: usize,
}

#[derive(Default)]
struct Store {
    slots: HashMap<[u8; 32], Slot>,
    total_bytes: usize,
}

impl Store {
    fn prune_expired(&mut self, ttl: Duration) {
        self.slots.retain(|_, slot| {
            if slot.updated_at.elapsed() < ttl {
                true
            } else {
                self.total_bytes = self.total_bytes.saturating_sub(slot.bytes);
                false
            }
        });
    }
}

struct IpLimiter {
    buckets: HashMap<IpAddr, TokenBucket>,
    last_sweep: Instant,
}

impl IpLimiter {
    fn new(now: Instant) -> Self {
        Self {
            buckets: HashMap::new(),
            last_sweep: now,
        }
    }

    fn prune_idle(&mut self, rate_per_sec: f64, burst: f64, now: Instant) {
        self.buckets
            .retain(|_, b| !b.is_full(rate_per_sec, burst, now));
        self.last_sweep = now;
    }

    fn allow(
        &mut self,
        ip: IpAddr,
        rate_per_sec: f64,
        burst: f64,
        cap: usize,
        now: Instant,
    ) -> Result<(), u64> {
        if !self.buckets.is_empty()
            && now.saturating_duration_since(self.last_sweep) >= IP_BUCKET_SWEEP_INTERVAL
        {
            self.prune_idle(rate_per_sec, burst, now);
        }

        if let Some(bucket) = self.buckets.get_mut(&ip) {
            return bucket.take(rate_per_sec, burst, now);
        }

        if self.buckets.len() >= cap {
            self.prune_idle(rate_per_sec, burst, now);
            if self.buckets.len() >= cap {
                return Err(1);
            }
        }

        let mut bucket = TokenBucket::new(burst, now);
        let res = bucket.take(rate_per_sec, burst, now);
        self.buckets.insert(ip, bucket);
        res
    }
}

/// Bounded, lazily expired in-memory store for engine stage slots.
pub struct Stages {
    store: Mutex<Store>,
    ttl: Duration,
    max_entries: usize,
    max_bytes: usize,
    proxy_hops: usize,
    ip_limiter: Mutex<IpLimiter>,
    rate_burst: f64,
    rate_per_sec: f64,
    max_ip_buckets: usize,
    #[cfg(test)]
    clock_override_s: Option<Arc<std::sync::atomic::AtomicU64>>,
}

impl Default for Stages {
    fn default() -> Self {
        Self {
            store: Mutex::default(),
            ttl: TTL,
            max_entries: DEFAULT_MAX_ENTRIES,
            max_bytes: DEFAULT_MAX_BYTES,
            proxy_hops: 0,
            ip_limiter: Mutex::new(IpLimiter::new(Instant::now())),
            rate_burst: DEFAULT_RATE_BURST,
            rate_per_sec: DEFAULT_RATE_PER_SEC,
            max_ip_buckets: DEFAULT_MAX_IP_BUCKETS,
            #[cfg(test)]
            clock_override_s: None,
        }
    }
}

impl Stages {
    /// Configure trusted proxy hops used when resolving the client IP from `X-Forwarded-For`.
    pub fn with_proxy_hops(mut self, proxy_hops: usize) -> Self {
        self.proxy_hops = proxy_hops;
        self
    }

    /// Construct a store with custom TTL and entry/byte caps (tests).
    #[cfg(test)]
    pub fn with_limits(ttl: Duration, max_entries: usize, max_bytes: usize) -> Self {
        Self {
            ttl,
            max_entries,
            max_bytes,
            ..Self::default()
        }
    }

    /// Override per-IP rate-limit burst, refill rate (tokens/s), and tracked-IP cap (tests).
    #[cfg(test)]
    pub fn with_rate_limit(mut self, burst: f64, rate_per_sec: f64, max_ip_buckets: usize) -> Self {
        self.rate_burst = burst;
        self.rate_per_sec = rate_per_sec;
        self.max_ip_buckets = max_ip_buckets;
        self
    }

    /// Override the Unix-seconds clock used for read `at` freshness checks (tests).
    #[cfg(test)]
    pub fn with_clock_s(mut self, clock: Arc<std::sync::atomic::AtomicU64>) -> Self {
        self.clock_override_s = Some(clock);
        self
    }

    fn now_s(&self) -> u64 {
        #[cfg(test)]
        if let Some(clock) = &self.clock_override_s {
            return clock.load(std::sync::atomic::Ordering::Relaxed);
        }
        unix_now_s()
    }

    fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ip_limiter(&self) -> std::sync::MutexGuard<'_, IpLimiter> {
        self.ip_limiter.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn allow_ip(&self, ip: IpAddr) -> Result<(), u64> {
        self.allow_ip_at(ip, Instant::now())
    }

    fn allow_ip_at(&self, ip: IpAddr, now: Instant) -> Result<(), u64> {
        self.ip_limiter().allow(
            ip,
            self.rate_per_sec,
            self.rate_burst,
            self.max_ip_buckets,
            now,
        )
    }

    #[cfg(test)]
    fn ip_bucket_len(&self) -> usize {
        self.ip_limiter().buckets.len()
    }
}

/// Preflight handler for `OPTIONS /stage/v1/{stage_id}/read`.
///
/// Consumes no rate-limit tokens and performs no verification; CORS headers are
/// attached by [`read_cors_middleware`].
async fn read_stage_preflight() -> Response {
    StatusCode::NO_CONTENT.into_response()
}

/// Attach CORS headers to every response on `/stage/v1/{stage_id}/read` (including
/// `OPTIONS` preflight, `200`, `400`, `403`, `404`, `413`, and `429`).
async fn read_cors_middleware(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("POST"),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("content-type"),
    );
    resp
}

/// The stage routes, merged into `main`'s router.
pub fn routes(stages: Arc<Stages>) -> Router {
    Router::new()
        .route(
            "/stage/v1/{stage_id}",
            post(post_stage).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
        )
        .route(
            "/stage/v1/{stage_id}/read",
            post(read_stage)
                .options(read_stage_preflight)
                .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
                .layer(middleware::from_fn(read_cors_middleware)),
        )
        .with_state(stages)
}

fn no_store(status: StatusCode, body: impl IntoResponse) -> Response {
    let mut r = (status, body).into_response();
    r.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn rate_limited(retry_after: u64) -> Response {
    let mut r = no_store(StatusCode::TOO_MANY_REQUESTS, "rate limited");
    if let Ok(v) = HeaderValue::from_str(&retry_after.to_string()) {
        r.headers_mut().insert(RETRY_AFTER, v);
    }
    r
}

fn b64url_nopad(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn decode_hash32(s: &str) -> Option<[u8; 32]> {
    if s.len() != HASH_B64_LEN {
        return None;
    }
    let v = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s)
        .ok()?;
    v.try_into().ok()
}

fn unix_now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn rec_bytes(rec: &StageRec) -> usize {
    std::mem::size_of::<StageRec>()
        + rec.version.len()
        + rec.target_version.as_ref().map_or(0, String::len)
        + rec.error.as_ref().map_or(0, String::len)
}

fn slot_bytes(history: &VecDeque<StageRec>, readers_len: usize) -> usize {
    32 + std::mem::size_of::<Slot>()
        + history.iter().map(rec_bytes).sum::<usize>()
        + readers_len * 32
}

/// RFC 8785 (JCS) canonical JSON serialization (object keys sorted by UTF-16 code units,
/// arrays preserve order, compact form).
fn jcs(v: &serde_json::Value) -> String {
    use serde_json::Value;
    fn put(v: &Value, out: &mut String) {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
                out.push('{');
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(k.clone()).to_string());
                    out.push(':');
                    put(&m[k], out);
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    put(x, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    put(v, &mut out);
    out
}

/// `base64url_nopad(sha256(canonical_json({rec, readers})))`.
pub(crate) fn payload_hash_b64url(rec: &StageRec, readers: &[String]) -> String {
    let canonical = jcs(&serde_json::json!({
        "rec": rec,
        "readers": readers,
    }));
    let digest: [u8; 32] = Sha256::digest(canonical.as_bytes()).into();
    b64url_nopad(&digest)
}

/// Signing body (following [`STAGE_POST_TAG`]) for `POST /stage/v1/{stage_id}`.
pub(crate) fn post_signing_body(
    stage_id: &str,
    seq: u64,
    rec: &StageRec,
    readers: &[String],
) -> String {
    let hash = payload_hash_b64url(rec, readers);
    format!("{stage_id}\n{seq}\n{hash}")
}

/// Signing body (following [`STAGE_READ_TAG`]) for `POST /stage/v1/{stage_id}/read`.
pub(crate) fn read_signing_body(stage_id: &str, at: u64) -> String {
    format!("{stage_id}\n{at}")
}

async fn post_stage(
    State(stages): State<Arc<Stages>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(stage_id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let ip = crate::client_ip(&headers, addr, stages.proxy_hops);
    if let Err(retry_after) = stages.allow_ip(ip) {
        return rate_limited(retry_after);
    }
    let Some(stage_id_bytes) = decode_hash32(&stage_id) else {
        return no_store(StatusCode::BAD_REQUEST, "malformed stage_id");
    };
    let Ok(req) = serde_json::from_slice::<PostRequest>(&body) else {
        return no_store(StatusCode::BAD_REQUEST, "malformed stage payload");
    };
    if req.v != 1 || !req.rec.is_valid() || req.readers.len() > MAX_READERS {
        return no_store(StatusCode::BAD_REQUEST, "invalid stage payload");
    }
    let mut reader_set = HashSet::with_capacity(req.readers.len());
    for r in &req.readers {
        let Some(h) = decode_hash32(r) else {
            return no_store(StatusCode::BAD_REQUEST, "malformed reader hash");
        };
        reader_set.insert(h);
    }

    let Ok(vk) = pqsig::VerifyingKey::from_b64url(&req.pubkey) else {
        return no_store(StatusCode::FORBIDDEN, "");
    };
    if vk.sha256() != stage_id_bytes {
        return no_store(StatusCode::FORBIDDEN, "");
    }
    let Ok(sig) = pqsig::Signature::from_b64url(&req.sig) else {
        return no_store(StatusCode::FORBIDDEN, "");
    };
    let sign_body = post_signing_body(&stage_id, req.seq, &req.rec, &req.readers);
    if vk
        .verify_tagged(STAGE_POST_TAG, sign_body.as_bytes(), &sig)
        .is_err()
    {
        return no_store(StatusCode::FORBIDDEN, "");
    }

    let mut store = stages.store();
    store.prune_expired(stages.ttl);

    let now_inst = Instant::now();
    let now_ms = unix_now_ms();

    if let Some(slot) = store.slots.get(&stage_id_bytes) {
        if req.seq <= slot.last_seq {
            return no_store(StatusCode::CONFLICT, "stale seq");
        }
        let dropped_bytes = if slot.history.len() >= MAX_HISTORY {
            slot.history.back().map_or(0, rec_bytes)
        } else {
            0
        };
        let old_slot_bytes = slot.bytes;
        let new_slot_bytes = old_slot_bytes - dropped_bytes - slot.readers.len() * 32
            + rec_bytes(&req.rec)
            + reader_set.len() * 32;
        let new_total = store
            .total_bytes
            .saturating_sub(old_slot_bytes)
            .saturating_add(new_slot_bytes);
        if new_total > stages.max_bytes {
            return no_store(StatusCode::SERVICE_UNAVAILABLE, "busy");
        }
        let slot = store
            .slots
            .get_mut(&stage_id_bytes)
            .expect("slot checked present");
        slot.last_seq = req.seq;
        slot.history.push_front(req.rec);
        slot.history.truncate(MAX_HISTORY);
        slot.readers = reader_set;
        slot.updated_at = now_inst;
        slot.updated_ms = now_ms;
        slot.bytes = new_slot_bytes;
        debug_assert_eq!(slot.bytes, slot_bytes(&slot.history, slot.readers.len()));
        store.total_bytes = new_total;
        no_store(StatusCode::NO_CONTENT, ())
    } else {
        if store.slots.len() >= stages.max_entries {
            return no_store(StatusCode::SERVICE_UNAVAILABLE, "busy");
        }
        let mut history = VecDeque::with_capacity(1);
        history.push_front(req.rec);
        let bytes = slot_bytes(&history, reader_set.len());
        let new_total = store.total_bytes.saturating_add(bytes);
        if new_total > stages.max_bytes {
            return no_store(StatusCode::SERVICE_UNAVAILABLE, "busy");
        }
        store.slots.insert(
            stage_id_bytes,
            Slot {
                last_seq: req.seq,
                history,
                readers: reader_set,
                updated_at: now_inst,
                updated_ms: now_ms,
                bytes,
            },
        );
        store.total_bytes = new_total;
        no_store(StatusCode::NO_CONTENT, ())
    }
}

async fn read_stage(
    State(stages): State<Arc<Stages>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(stage_id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let ip = crate::client_ip(&headers, addr, stages.proxy_hops);
    if let Err(retry_after) = stages.allow_ip(ip) {
        return rate_limited(retry_after);
    }
    let Some(stage_id_bytes) = decode_hash32(&stage_id) else {
        return no_store(StatusCode::BAD_REQUEST, "malformed stage_id");
    };
    let Ok(req) = serde_json::from_slice::<ReadRequest>(&body) else {
        return no_store(StatusCode::BAD_REQUEST, "malformed read payload");
    };

    if stages.now_s().abs_diff(req.at) > READ_CLOCK_SKEW_SECS {
        return no_store(StatusCode::FORBIDDEN, "");
    }
    let Ok(device_vk) = pqsig::VerifyingKey::from_b64url(&req.device_pubkey) else {
        return no_store(StatusCode::FORBIDDEN, "");
    };
    let Ok(sig) = pqsig::Signature::from_b64url(&req.sig) else {
        return no_store(StatusCode::FORBIDDEN, "");
    };
    let sign_body = read_signing_body(&stage_id, req.at);
    if device_vk
        .verify_tagged(STAGE_READ_TAG, sign_body.as_bytes(), &sig)
        .is_err()
    {
        return no_store(StatusCode::FORBIDDEN, "");
    }

    let mut store = stages.store();
    let expired = store
        .slots
        .get(&stage_id_bytes)
        .is_some_and(|slot| slot.updated_at.elapsed() >= stages.ttl);
    if expired {
        if let Some(removed) = store.slots.remove(&stage_id_bytes) {
            store.total_bytes = store.total_bytes.saturating_sub(removed.bytes);
        }
        return no_store(StatusCode::NOT_FOUND, "");
    }
    let Some(slot) = store.slots.get(&stage_id_bytes) else {
        return no_store(StatusCode::NOT_FOUND, "");
    };

    if !slot.readers.contains(&device_vk.sha256()) {
        return no_store(StatusCode::FORBIDDEN, "");
    }

    let resp = ReadResponse {
        stage_id,
        last: slot
            .history
            .front()
            .expect("slot always has at least one record")
            .clone(),
        history: slot.history.iter().cloned().collect(),
        updated_ms: slot.updated_ms,
    };
    no_store(StatusCode::OK, axum::Json(resp))
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use axum::body::Body;
    use axum::http::header::ACCESS_CONTROL_ALLOW_CREDENTIALS;
    use tower::ServiceExt;

    use super::*;
    use crate::App;
    use crate::relay::Relay;

    const DEFAULT_PEER: SocketAddr =
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7)), 4242);

    fn keypair(seed_byte: u8) -> (pqsig::SigningKey, pqsig::VerifyingKey, String) {
        let sk = pqsig::SigningKey::from_seed(&[seed_byte; pqsig::SEED_LEN]);
        let vk = sk.verifying_key();
        let id = b64url_nopad(&vk.sha256());
        (sk, vk, id)
    }

    fn default_app() -> App {
        App {
            relay: Arc::new(Relay::new(64)),
            web: None,
            oauth: Arc::new(crate::oauth_do::DoOauth::new(None)),
            claims: Arc::default(),
            widgets: Arc::default(),
            proxy_hops: 0,
            tls: false,
        }
    }

    fn router_default() -> Router {
        crate::build_router(default_app())
    }

    fn router(stages: Stages) -> Router {
        crate::build_router_with_stages(default_app(), Arc::new(stages))
    }

    async fn call_raw_from_xff(
        r: &Router,
        peer: SocketAddr,
        xff: Option<&str>,
        uri: &str,
        body: Vec<u8>,
    ) -> (StatusCode, HeaderMap, String) {
        let mut builder = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(xff) = xff {
            builder = builder.header("x-forwarded-for", xff);
        }
        let mut req = builder.body(Body::from(body)).unwrap();
        req.extensions_mut().insert(ConnectInfo(peer));
        let res = r.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
    }

    async fn call_raw_from(
        r: &Router,
        peer: SocketAddr,
        uri: &str,
        body: Vec<u8>,
    ) -> (StatusCode, HeaderMap, String) {
        call_raw_from_xff(r, peer, None, uri, body).await
    }

    async fn call_json_from(
        r: &Router,
        peer: SocketAddr,
        uri: &str,
        body: serde_json::Value,
    ) -> (StatusCode, HeaderMap, String) {
        call_raw_from(r, peer, uri, body.to_string().into_bytes()).await
    }

    async fn call_raw(r: &Router, uri: &str, body: Vec<u8>) -> (StatusCode, HeaderMap, String) {
        call_raw_from(r, DEFAULT_PEER, uri, body).await
    }

    async fn call_json(
        r: &Router,
        uri: &str,
        body: serde_json::Value,
    ) -> (StatusCode, HeaderMap, String) {
        call_raw(r, uri, body.to_string().into_bytes()).await
    }

    fn rec(
        stage: Stage,
        version: &str,
        target: Option<&str>,
        error: Option<&str>,
        at_ms: u64,
    ) -> StageRec {
        StageRec {
            stage,
            version: version.to_owned(),
            target_version: target.map(str::to_owned),
            error: error.map(str::to_owned),
            at_ms,
        }
    }

    fn signed_post(
        engine_sk: &pqsig::SigningKey,
        stage_id: &str,
        seq: u64,
        rec: &StageRec,
        readers: &[String],
    ) -> serde_json::Value {
        let vk = engine_sk.verifying_key();
        let sign_body = post_signing_body(stage_id, seq, rec, readers);
        let sig = engine_sk.sign_tagged(STAGE_POST_TAG, sign_body.as_bytes());
        serde_json::json!({
            "v": 1,
            "seq": seq,
            "rec": rec,
            "readers": readers,
            "pubkey": vk.to_b64url(),
            "sig": sig.to_b64url(),
        })
    }

    fn signed_read(device_sk: &pqsig::SigningKey, stage_id: &str, at: u64) -> serde_json::Value {
        let vk = device_sk.verifying_key();
        let sign_body = read_signing_body(stage_id, at);
        let sig = device_sk.sign_tagged(STAGE_READ_TAG, sign_body.as_bytes());
        serde_json::json!({
            "device_pubkey": vk.to_b64url(),
            "at": at,
            "sig": sig.to_b64url(),
        })
    }

    #[tokio::test]
    async fn post_read_roundtrip_and_history_cap() {
        let r = router_default();
        let (eng_sk, _eng_vk, stage_id) = keypair(0x11);
        let (dev_sk, _dev_vk, dev_id) = keypair(0x22);
        let (dev2_sk, _dev2_vk, dev2_id) = keypair(0x23);
        let readers = vec![dev_id.clone()];
        let post_uri = format!("/stage/v1/{stage_id}");
        let read_uri = format!("/stage/v1/{stage_id}/read");

        // Verify canonical JSON ordering matches RFC 8785 ({readers, rec:{at_ms,error,stage,target_version,version}}).
        let sample = rec(Stage::Starting, "2.43.0", Some("2.44.0"), None, 42);
        let canonical = jcs(&serde_json::json!({ "rec": &sample, "readers": &readers }));
        assert_eq!(
            canonical,
            format!(
                r#"{{"readers":["{dev_id}"],"rec":{{"at_ms":42,"error":null,"stage":"starting","target_version":"2.44.0","version":"2.43.0"}}}}"#
            )
        );

        let stages_cycle = [
            Stage::Downloading,
            Stage::Installing,
            Stage::Restarting,
            Stage::Starting,
            Stage::Ready,
            Stage::Failed,
        ];
        // Post 25 updates to prove history is capped at 20 and ordered newest-first.
        for seq in 1u64..=25 {
            let st = stages_cycle[(seq as usize - 1) % stages_cycle.len()];
            let err = (st == Stage::Failed).then_some("checksum mismatch");
            let entry = rec(
                st,
                &format!("2.43.{seq}"),
                Some("2.44.0"),
                err,
                1_700_000_000_000 + seq,
            );
            let body = signed_post(&eng_sk, &stage_id, seq, &entry, &readers);
            let (status, headers, _) = call_json(&r, &post_uri, body).await;
            assert_eq!(status, StatusCode::NO_CONTENT);
            assert_eq!(
                headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
                Some("no-store")
            );
        }

        let (status, headers, body) =
            call_json(&r, &read_uri, signed_read(&dev_sk, &stage_id, unix_now_s())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let got: ReadResponse = serde_json::from_str(&body).unwrap();
        assert_eq!(got.stage_id, stage_id);
        assert_eq!(got.history.len(), MAX_HISTORY);
        assert_eq!(got.last, got.history[0]);
        assert_eq!(got.last.version, "2.43.25");
        assert_eq!(got.history.last().unwrap().version, "2.43.6");
        assert!(got.updated_ms > 0);
        // Verify strict newest-first order across all 20 entries.
        for (idx, item) in got.history.iter().enumerate() {
            let expected_seq = 25 - idx as u64;
            assert_eq!(item.version, format!("2.43.{expected_seq}"));
            assert_eq!(item.at_ms, 1_700_000_000_000 + expected_seq);
        }

        // Latest post replaces readers set: dev2 gains access and dev1 loses access.
        let latest = rec(Stage::Ready, "2.44.0", None, None, 1_700_000_000_026);
        assert_eq!(
            call_json(
                &r,
                &post_uri,
                signed_post(&eng_sk, &stage_id, 26, &latest, &[dev2_id])
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        let now = unix_now_s();
        assert_eq!(
            call_json(&r, &read_uri, signed_read(&dev_sk, &stage_id, now))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call_json(&r, &read_uri, signed_read(&dev2_sk, &stage_id, now))
                .await
                .0,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn mismatched_pubkey_or_bad_sig_is_403_and_stores_nothing() {
        let r = router(Stages::default());
        let (eng_sk, _eng_vk, stage_id) = keypair(0x31);
        let (other_sk, _other_vk, _other_id) = keypair(0x32);
        let (dev_sk, _dev_vk, dev_id) = keypair(0x33);
        let readers = vec![dev_id];
        let post_uri = format!("/stage/v1/{stage_id}");
        let read_uri = format!("/stage/v1/{stage_id}/read");
        let entry = rec(Stage::Starting, "2.43.0", None, None, 1_700_000_000_000);

        // 1. Pubkey whose sha256 != stage_id (even with a valid signature under other_sk).
        let wrong_key_body = signed_post(&other_sk, &stage_id, 1, &entry, &readers);
        assert_eq!(
            call_json(&r, &post_uri, wrong_key_body).await.0,
            StatusCode::FORBIDDEN
        );

        // 2. Right pubkey, tampered signature.
        let mut bad_sig_body = signed_post(&eng_sk, &stage_id, 1, &entry, &readers);
        let mut sig_bytes = pqsig::Signature::from_b64url(bad_sig_body["sig"].as_str().unwrap())
            .unwrap()
            .to_bytes();
        sig_bytes[0] ^= 0x01;
        bad_sig_body["sig"] = serde_json::Value::String(b64url_nopad(&sig_bytes));
        assert_eq!(
            call_json(&r, &post_uri, bad_sig_body).await.0,
            StatusCode::FORBIDDEN
        );

        // 3. Right pubkey + signature, tampered payload after signing.
        let mut tampered_rec_body = signed_post(&eng_sk, &stage_id, 1, &entry, &readers);
        tampered_rec_body["rec"]["version"] = serde_json::Value::String("9.9.9".to_owned());
        assert_eq!(
            call_json(&r, &post_uri, tampered_rec_body).await.0,
            StatusCode::FORBIDDEN
        );

        // Nothing was stored: reading returns 404.
        assert_eq!(
            call_json(&r, &read_uri, signed_read(&dev_sk, &stage_id, unix_now_s()))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn post_with_tampered_seq_is_403_and_stores_nothing() {
        let r = router(Stages::default());
        let (eng_sk, _, stage_id) = keypair(0x34);
        let (dev_sk, _, dev_id) = keypair(0x35);
        let readers = vec![dev_id];
        let post_uri = format!("/stage/v1/{stage_id}");
        let read_uri = format!("/stage/v1/{stage_id}/read");
        let entry1 = rec(Stage::Starting, "2.43.0", None, None, 1_700_000_000_001);

        // Tamper `seq` after signing on an empty slot -> 403 and nothing stored.
        let mut tampered = signed_post(&eng_sk, &stage_id, 1, &entry1, &readers);
        tampered["seq"] = serde_json::json!(2);
        let (status, headers, _) = call_json(&r, &post_uri, tampered).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert_eq!(
            call_json(&r, &read_uri, signed_read(&dev_sk, &stage_id, unix_now_s()))
                .await
                .0,
            StatusCode::NOT_FOUND
        );

        // Store a legitimate seq=1 post, then tamper seq=2 -> 3: 403 and stored seq stays at 1.
        assert_eq!(
            call_json(
                &r,
                &post_uri,
                signed_post(&eng_sk, &stage_id, 1, &entry1, &readers)
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        let entry2 = rec(Stage::Ready, "2.44.0", None, None, 1_700_000_000_002);
        let mut tampered_update = signed_post(&eng_sk, &stage_id, 2, &entry2, &readers);
        tampered_update["seq"] = serde_json::json!(3);
        assert_eq!(
            call_json(&r, &post_uri, tampered_update).await.0,
            StatusCode::FORBIDDEN
        );
        let (status, _, body) =
            call_json(&r, &read_uri, signed_read(&dev_sk, &stage_id, unix_now_s())).await;
        assert_eq!(status, StatusCode::OK);
        let got: ReadResponse = serde_json::from_str(&body).unwrap();
        assert_eq!(got.history.len(), 1);
        assert_eq!(got.last, entry1);
        // Legitimate seq=2 still succeeds, proving last_seq was not bumped by the tampered post.
        assert_eq!(
            call_json(
                &r,
                &post_uri,
                signed_post(&eng_sk, &stage_id, 2, &entry2, &readers)
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
    }

    #[tokio::test]
    async fn post_with_tampered_readers_is_403_and_stores_nothing() {
        let r = router(Stages::default());
        let (eng_sk, _, stage_id) = keypair(0x36);
        let (dev_sk, _, dev_id) = keypair(0x37);
        let (attacker_sk, _, attacker_id) = keypair(0x38);
        let post_uri = format!("/stage/v1/{stage_id}");
        let read_uri = format!("/stage/v1/{stage_id}/read");
        let entry = rec(Stage::Starting, "2.43.0", None, None, 1_700_000_000_010);

        // 1. Replace the authorized reader after signing -> 403.
        let mut replaced =
            signed_post(&eng_sk, &stage_id, 1, &entry, std::slice::from_ref(&dev_id));
        replaced["readers"] = serde_json::json!([attacker_id]);
        let (status, headers, _) = call_json(&r, &post_uri, replaced).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );

        // 2. Append an extra reader after signing -> 403.
        let mut added = signed_post(&eng_sk, &stage_id, 1, &entry, std::slice::from_ref(&dev_id));
        added["readers"] = serde_json::json!([dev_id, attacker_id]);
        assert_eq!(
            call_json(&r, &post_uri, added).await.0,
            StatusCode::FORBIDDEN
        );

        // Nothing was stored for either reader -> 404.
        let now = unix_now_s();
        assert_eq!(
            call_json(&r, &read_uri, signed_read(&dev_sk, &stage_id, now))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call_json(&r, &read_uri, signed_read(&attacker_sk, &stage_id, now))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn stale_or_replayed_seq_is_409() {
        let r = router(Stages::default());
        let (eng_sk, _, stage_id) = keypair(0x41);
        let (dev_sk, _, dev_id) = keypair(0x42);
        let readers = vec![dev_id];
        let post_uri = format!("/stage/v1/{stage_id}");
        let read_uri = format!("/stage/v1/{stage_id}/read");

        let e5 = rec(Stage::Downloading, "2.43.0", Some("2.44.0"), None, 100);
        assert_eq!(
            call_json(
                &r,
                &post_uri,
                signed_post(&eng_sk, &stage_id, 5, &e5, &readers)
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );

        // Exact replay (seq == 5) -> 409.
        assert_eq!(
            call_json(
                &r,
                &post_uri,
                signed_post(&eng_sk, &stage_id, 5, &e5, &readers)
            )
            .await
            .0,
            StatusCode::CONFLICT
        );

        // Older seq (seq < 5) -> 409.
        let e4 = rec(Stage::Starting, "2.43.0", None, None, 101);
        assert_eq!(
            call_json(
                &r,
                &post_uri,
                signed_post(&eng_sk, &stage_id, 4, &e4, &readers)
            )
            .await
            .0,
            StatusCode::CONFLICT
        );

        // Higher seq (seq > 5) -> 204.
        let e6 = rec(Stage::Installing, "2.43.0", Some("2.44.0"), None, 102);
        assert_eq!(
            call_json(
                &r,
                &post_uri,
                signed_post(&eng_sk, &stage_id, 6, &e6, &readers)
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );

        let (status, _, body) =
            call_json(&r, &read_uri, signed_read(&dev_sk, &stage_id, unix_now_s())).await;
        assert_eq!(status, StatusCode::OK);
        let got: ReadResponse = serde_json::from_str(&body).unwrap();
        assert_eq!(got.history.len(), 2);
        assert_eq!(got.last.stage, Stage::Installing);
    }

    #[tokio::test]
    async fn unauthorized_reader_bad_sig_or_stale_at_is_403() {
        let r = router(Stages::default());
        let (eng_sk, _, stage_id) = keypair(0x51);
        let (allowed_sk, _, allowed_id) = keypair(0x52);
        let (stranger_sk, _, _stranger_id) = keypair(0x53);
        let post_uri = format!("/stage/v1/{stage_id}");
        let read_uri = format!("/stage/v1/{stage_id}/read");

        let entry = rec(Stage::Restarting, "2.43.0", Some("2.44.0"), None, 200);
        assert_eq!(
            call_json(
                &r,
                &post_uri,
                signed_post(&eng_sk, &stage_id, 1, &entry, &[allowed_id])
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );

        let now = unix_now_s();

        // 1. Device not in readers -> 403.
        let (s_stranger, _, b_stranger) =
            call_json(&r, &read_uri, signed_read(&stranger_sk, &stage_id, now)).await;
        assert_eq!(s_stranger, StatusCode::FORBIDDEN);
        assert!(b_stranger.is_empty());

        // 2. Allowed device with tampered signature -> 403 with identical empty body.
        let mut bad_sig = signed_read(&allowed_sk, &stage_id, now);
        let mut sig_bytes = pqsig::Signature::from_b64url(bad_sig["sig"].as_str().unwrap())
            .unwrap()
            .to_bytes();
        sig_bytes[0] ^= 0x01;
        bad_sig["sig"] = serde_json::Value::String(b64url_nopad(&sig_bytes));
        let (s_badsig, _, b_badsig) = call_json(&r, &read_uri, bad_sig).await;
        assert_eq!(s_badsig, StatusCode::FORBIDDEN);
        assert_eq!(b_badsig, b_stranger);

        // 3. Allowed device with stale `at` (past -120 s) -> 403.
        let (s_old, _, b_old) = call_json(
            &r,
            &read_uri,
            signed_read(
                &allowed_sk,
                &stage_id,
                now.saturating_sub(READ_CLOCK_SKEW_SECS + 5),
            ),
        )
        .await;
        assert_eq!(s_old, StatusCode::FORBIDDEN);
        assert_eq!(b_old, b_stranger);

        // 4. Allowed device with future `at` (past +120 s) -> 403.
        let (s_future, _, b_future) = call_json(
            &r,
            &read_uri,
            signed_read(&allowed_sk, &stage_id, now + READ_CLOCK_SKEW_SECS + 5),
        )
        .await;
        assert_eq!(s_future, StatusCode::FORBIDDEN);
        assert_eq!(b_future, b_stranger);

        // 5. Allowed device with valid signature & fresh `at` -> 200.
        assert_eq!(
            call_json(&r, &read_uri, signed_read(&allowed_sk, &stage_id, now))
                .await
                .0,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn ttl_expiry_gives_404() {
        let r = router(Stages::with_limits(
            Duration::ZERO,
            DEFAULT_MAX_ENTRIES,
            DEFAULT_MAX_BYTES,
        ));
        let (eng_sk, _, stage_id) = keypair(0x61);
        let (dev_sk, _, dev_id) = keypair(0x62);
        let (stranger_sk, _, _) = keypair(0x63);
        let post_uri = format!("/stage/v1/{stage_id}");
        let read_uri = format!("/stage/v1/{stage_id}/read");

        let entry = rec(Stage::Ready, "2.44.0", None, None, 300);
        assert_eq!(
            call_json(
                &r,
                &post_uri,
                signed_post(&eng_sk, &stage_id, 1, &entry, std::slice::from_ref(&dev_id))
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );

        let now = unix_now_s();
        // Expired slot returns 404 for both authorized reader and non-reader (before reader check).
        assert_eq!(
            call_json(&r, &read_uri, signed_read(&dev_sk, &stage_id, now))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call_json(&r, &read_uri, signed_read(&stranger_sk, &stage_id, now))
                .await
                .0,
            StatusCode::NOT_FOUND
        );

        // After expiry, a new post with seq 1 is accepted again.
        assert_eq!(
            call_json(
                &r,
                &post_uri,
                signed_post(&eng_sk, &stage_id, 1, &entry, &[dev_id])
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
    }

    #[tokio::test]
    async fn unknown_engine_gives_404() {
        let r = router(Stages::default());
        let (_eng_sk, _, stage_id) = keypair(0x71);
        let (dev_sk, _, _) = keypair(0x72);
        let read_uri = format!("/stage/v1/{stage_id}/read");

        let (status, headers, body) =
            call_json(&r, &read_uri, signed_read(&dev_sk, &stage_id, unix_now_s())).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.is_empty());
        assert_eq!(
            headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
    }

    #[tokio::test]
    async fn entry_and_byte_caps_give_503() {
        // 1. Entry cap = 1.
        let r_entries = router(Stages::with_limits(TTL, 1, DEFAULT_MAX_BYTES));
        let (eng1_sk, _, id1) = keypair(0x81);
        let (eng2_sk, _, id2) = keypair(0x82);
        let (_dev_sk, _, dev_id) = keypair(0x83);
        let entry = rec(Stage::Starting, "2.43.0", None, None, 400);

        assert_eq!(
            call_json(
                &r_entries,
                &format!("/stage/v1/{id1}"),
                signed_post(&eng1_sk, &id1, 1, &entry, std::slice::from_ref(&dev_id))
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        // Second distinct engine hits entry cap -> 503.
        assert_eq!(
            call_json(
                &r_entries,
                &format!("/stage/v1/{id2}"),
                signed_post(&eng2_sk, &id2, 1, &entry, std::slice::from_ref(&dev_id))
            )
            .await
            .0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        // Updating the already-stored engine still succeeds.
        assert_eq!(
            call_json(
                &r_entries,
                &format!("/stage/v1/{id1}"),
                signed_post(&eng1_sk, &id1, 2, &entry, std::slice::from_ref(&dev_id))
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );

        // 2. Byte cap smaller than one slot -> 503 on insert.
        let r_bytes = router(Stages::with_limits(TTL, DEFAULT_MAX_ENTRIES, 64));
        assert_eq!(
            call_json(
                &r_bytes,
                &format!("/stage/v1/{id1}"),
                signed_post(&eng1_sk, &id1, 1, &entry, std::slice::from_ref(&dev_id))
            )
            .await
            .0,
            StatusCode::SERVICE_UNAVAILABLE
        );

        // 3. Byte cap that fits one record but rejects a larger second record on update -> 503.
        let mut h = VecDeque::new();
        h.push_front(entry.clone());
        let one_slot_bytes = slot_bytes(&h, 1);
        let r_grow = router(Stages::with_limits(
            TTL,
            DEFAULT_MAX_ENTRIES,
            one_slot_bytes + 16,
        ));
        assert_eq!(
            call_json(
                &r_grow,
                &format!("/stage/v1/{id1}"),
                signed_post(&eng1_sk, &id1, 1, &entry, std::slice::from_ref(&dev_id))
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        let big_fail = rec(
            Stage::Failed,
            "2.43.0",
            Some("2.44.0"),
            Some(&"x".repeat(512)),
            401,
        );
        assert_eq!(
            call_json(
                &r_grow,
                &format!("/stage/v1/{id1}"),
                signed_post(&eng1_sk, &id1, 2, &big_fail, &[dev_id])
            )
            .await
            .0,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn body_over_32kib_and_schema_violations_rejected() {
        let r = router(Stages::default());
        let (eng_sk, _, stage_id) = keypair(0x91);
        let (_, _, dev_id) = keypair(0x92);
        let post_uri = format!("/stage/v1/{stage_id}");

        // Over 32 KiB -> 413 Payload Too Large.
        let huge = vec![b' '; MAX_BODY_BYTES + 1];
        assert_eq!(
            call_raw(&r, &post_uri, huge).await.0,
            StatusCode::PAYLOAD_TOO_LARGE
        );

        // `error` set on non-failed stage -> 400.
        let bad_non_failed = rec(Stage::Ready, "2.43.0", None, Some("should not be set"), 500);
        assert_eq!(
            call_json(
                &r,
                &post_uri,
                signed_post(
                    &eng_sk,
                    &stage_id,
                    1,
                    &bad_non_failed,
                    std::slice::from_ref(&dev_id)
                )
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );

        // `error` missing on `failed` stage -> 400.
        let bad_failed = rec(Stage::Failed, "2.43.0", None, None, 501);
        assert_eq!(
            call_json(
                &r,
                &post_uri,
                signed_post(
                    &eng_sk,
                    &stage_id,
                    2,
                    &bad_failed,
                    std::slice::from_ref(&dev_id)
                )
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );

        // Too many readers (> 32) -> 400.
        let too_many_readers: Vec<String> = (0..=MAX_READERS).map(|_| dev_id.clone()).collect();
        let ok_rec = rec(Stage::Starting, "2.43.0", None, None, 502);
        assert_eq!(
            call_json(
                &r,
                &post_uri,
                signed_post(&eng_sk, &stage_id, 3, &ok_rec, &too_many_readers)
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn stage_posts_rate_limited_per_ip_429() {
        let r = router(Stages::default().with_rate_limit(3.0, 0.0, DEFAULT_MAX_IP_BUCKETS));
        let (eng_sk, _, stage_id) = keypair(0xa1);
        let (dev_sk, _, dev_id) = keypair(0xa2);
        let readers = vec![dev_id];
        let post_uri = format!("/stage/v1/{stage_id}");
        let read_uri = format!("/stage/v1/{stage_id}/read");

        let ip_a = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)), 4001);
        let ip_b = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 20)), 4002);

        // Exhaust ip_a's burst of 3 across both routes (post, read, post).
        let e1 = rec(Stage::Downloading, "2.43.0", Some("2.44.0"), None, 601);
        assert_eq!(
            call_json_from(
                &r,
                ip_a,
                &post_uri,
                signed_post(&eng_sk, &stage_id, 1, &e1, &readers)
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call_json_from(
                &r,
                ip_a,
                &read_uri,
                signed_read(&dev_sk, &stage_id, unix_now_s())
            )
            .await
            .0,
            StatusCode::OK
        );
        let e2 = rec(Stage::Installing, "2.43.0", Some("2.44.0"), None, 602);
        assert_eq!(
            call_json_from(
                &r,
                ip_a,
                &post_uri,
                signed_post(&eng_sk, &stage_id, 2, &e2, &readers)
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );

        // 4th request from ip_a on POST /stage/v1/{stage_id} -> 429 before body parse or verify.
        let (status_post, headers_post, _) =
            call_raw_from(&r, ip_a, &post_uri, b"{not json".to_vec()).await;
        assert_eq!(status_post, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            headers_post
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );

        // 5th request from ip_a on POST /stage/v1/{stage_id}/read -> 429 before body parse or verify.
        let (status_read, headers_read, _) =
            call_raw_from(&r, ip_a, &read_uri, b"{not json".to_vec()).await;
        assert_eq!(status_read, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            headers_read
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );

        // Meanwhile, a different IP (ip_b) still succeeds on both routes.
        let e3 = rec(Stage::Ready, "2.44.0", None, None, 603);
        assert_eq!(
            call_json_from(
                &r,
                ip_b,
                &post_uri,
                signed_post(&eng_sk, &stage_id, 3, &e3, &readers)
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call_json_from(
                &r,
                ip_b,
                &read_uri,
                signed_read(&dev_sk, &stage_id, unix_now_s())
            )
            .await
            .0,
            StatusCode::OK
        );

        // With proxy_hops=1, rate limiting keys on the trusted X-Forwarded-For client IP.
        let r_proxy = router(Stages::default().with_proxy_hops(1).with_rate_limit(
            1.0,
            0.0,
            DEFAULT_MAX_IP_BUCKETS,
        ));
        let proxy_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);
        let (s1, _, _) = call_raw_from_xff(
            &r_proxy,
            proxy_peer,
            Some("198.51.100.31"),
            &post_uri,
            b"{}".to_vec(),
        )
        .await;
        assert_eq!(s1, StatusCode::BAD_REQUEST);
        let (s2, h2, _) = call_raw_from_xff(
            &r_proxy,
            proxy_peer,
            Some("198.51.100.31"),
            &post_uri,
            b"{}".to_vec(),
        )
        .await;
        assert_eq!(s2, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            h2.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let (s3, _, _) = call_raw_from_xff(
            &r_proxy,
            proxy_peer,
            Some("198.51.100.32"),
            &post_uri,
            b"{}".to_vec(),
        )
        .await;
        assert_eq!(s3, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn stage_ip_bucket_map_is_bounded() {
        // 1. Over HTTP: distinct IPs past cap get 429 (Cache-Control: no-store) and map never exceeds cap.
        let cap = 3;
        let stages_http = Arc::new(Stages::default().with_rate_limit(2.0, 0.0, cap));
        let r = crate::build_router_with_stages(default_app(), Arc::clone(&stages_http));
        let (_, _, stage_id) = keypair(0xb1);
        let post_uri = format!("/stage/v1/{stage_id}");

        for octet in 1u8..=3 {
            let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, octet)), 5000);
            let (status, _, _) = call_raw_from(&r, peer, &post_uri, b"{}".to_vec()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
        assert_eq!(stages_http.ip_bucket_len(), cap);

        for octet in 4u8..=8 {
            let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, octet)), 5000);
            let (status, headers, _) = call_raw_from(&r, peer, &post_uri, b"{}".to_vec()).await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(
                headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
                Some("no-store")
            );
            assert!(stages_http.ip_bucket_len() <= cap);
        }
        assert_eq!(stages_http.ip_bucket_len(), cap);

        // 2. Idle full buckets are pruned both when hitting the cap and on periodic sweep.
        let stages = Stages::default().with_rate_limit(2.0, 1.0, 4);
        let t0 = Instant::now();
        for octet in 1u8..=4 {
            let ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, octet));
            assert!(stages.allow_ip_at(ip, t0).is_ok());
        }
        assert_eq!(stages.ip_bucket_len(), 4);

        // At cap with all buckets non-full, a 5th IP is refused without growing the map.
        let ip5 = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 5));
        assert!(stages.allow_ip_at(ip5, t0).is_err());
        assert_eq!(stages.ip_bucket_len(), 4);

        // Once idle buckets refill back to full (burst=2, rate=1/s -> 1 token refilled in 1 s),
        // hitting the cap prunes them and admits the new IP.
        let t1 = t0 + Duration::from_secs(2);
        assert!(stages.allow_ip_at(ip5, t1).is_ok());
        assert_eq!(stages.ip_bucket_len(), 1);

        // Below cap, the periodic opportunistic sweep also prunes idle full buckets.
        let ip6 = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 6));
        let t2 = t1 + IP_BUCKET_SWEEP_INTERVAL + Duration::from_secs(2);
        assert!(stages.allow_ip_at(ip6, t2).is_ok());
        assert_eq!(stages.ip_bucket_len(), 1);
    }

    async fn call_options_from(
        r: &Router,
        peer: SocketAddr,
        uri: &str,
        origin: &str,
    ) -> (StatusCode, HeaderMap, String) {
        let mut req = Request::builder()
            .method("OPTIONS")
            .uri(uri)
            .header("origin", origin)
            .header("access-control-request-method", "POST")
            .header("access-control-request-headers", "content-type")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(peer));
        let res = r.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
    }

    fn assert_read_cors_headers(headers: &HeaderMap) {
        assert_eq!(
            headers
                .get(ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok()),
            Some("*")
        );
        assert_eq!(
            headers
                .get(ACCESS_CONTROL_ALLOW_METHODS)
                .and_then(|v| v.to_str().ok()),
            Some("POST")
        );
        assert_eq!(
            headers
                .get(ACCESS_CONTROL_ALLOW_HEADERS)
                .and_then(|v| v.to_str().ok()),
            Some("content-type")
        );
        assert!(headers.get(ACCESS_CONTROL_ALLOW_CREDENTIALS).is_none());
    }

    #[derive(Deserialize)]
    struct StageReadVector {
        device_seed_hex: String,
        engine_seed_hex: String,
        engine_pub_b64url: String,
        stage_id: String,
        at: u64,
        body: serde_json::Value,
    }

    #[tokio::test]
    async fn ts_vector_read_roundtrip_and_auth_and_cors() {
        let fixture: StageReadVector =
            serde_json::from_str(include_str!("../tests/fixtures/stage_read_vector.json"))
                .expect("valid stage_read_vector.json fixture");

        let eng_seed: [u8; pqsig::SEED_LEN] = hex::decode(&fixture.engine_seed_hex)
            .unwrap()
            .try_into()
            .unwrap();
        let eng_sk = pqsig::SigningKey::from_seed(&eng_seed);
        let eng_vk = eng_sk.verifying_key();
        assert_eq!(eng_vk.to_b64url(), fixture.engine_pub_b64url);
        assert_eq!(b64url_nopad(&eng_vk.sha256()), fixture.stage_id);

        let dev_seed: [u8; pqsig::SEED_LEN] = hex::decode(&fixture.device_seed_hex)
            .unwrap()
            .try_into()
            .unwrap();
        let dev_sk = pqsig::SigningKey::from_seed(&dev_seed);
        let dev_vk = dev_sk.verifying_key();
        assert_eq!(
            fixture.body["device_pubkey"].as_str(),
            Some(dev_vk.to_b64url().as_str())
        );
        let dev_id = b64url_nopad(&dev_vk.sha256());

        let clock = Arc::new(AtomicU64::new(fixture.at));
        let r = router(Stages::default().with_clock_s(Arc::clone(&clock)));
        let post_uri = format!("/stage/v1/{}", fixture.stage_id);
        let read_uri = format!("/stage/v1/{}/read", fixture.stage_id);

        let entry = rec(
            Stage::Restarting,
            "2.44.0",
            Some("2.44.1"),
            None,
            1_700_000_000_123,
        );
        let (post_status, post_headers, _) = call_json(
            &r,
            &post_uri,
            signed_post(&eng_sk, &fixture.stage_id, 1, &entry, &[dev_id]),
        )
        .await;
        assert_eq!(post_status, StatusCode::NO_CONTENT);
        assert!(post_headers.get(ACCESS_CONTROL_ALLOW_ORIGIN).is_none());

        // 1. Exact TS-produced body at matching clock -> 200 OK with record and CORS headers.
        let (status, headers, resp_body) = call_json(&r, &read_uri, fixture.body.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert_read_cors_headers(&headers);
        let got: ReadResponse = serde_json::from_str(&resp_body).unwrap();
        assert_eq!(got.stage_id, fixture.stage_id);
        assert_eq!(got.last, entry);
        assert_eq!(got.history, vec![entry]);
        assert!(got.updated_ms > 0);

        // 2. Same TS-produced body with clock outside ±120 s (past +120 s) -> 403 + CORS.
        clock.store(fixture.at + READ_CLOCK_SKEW_SECS + 1, Ordering::Relaxed);
        let (stale_future_status, stale_future_headers, _) =
            call_json(&r, &read_uri, fixture.body.clone()).await;
        assert_eq!(stale_future_status, StatusCode::FORBIDDEN);
        assert_read_cors_headers(&stale_future_headers);

        // 3. Same TS-produced body with clock outside ±120 s (past -120 s) -> 403 + CORS.
        clock.store(
            fixture.at.saturating_sub(READ_CLOCK_SKEW_SECS + 1),
            Ordering::Relaxed,
        );
        let (stale_past_status, stale_past_headers, _) =
            call_json(&r, &read_uri, fixture.body.clone()).await;
        assert_eq!(stale_past_status, StatusCode::FORBIDDEN);
        assert_read_cors_headers(&stale_past_headers);

        // 4. Another device's key at matching clock -> 403 + CORS.
        clock.store(fixture.at, Ordering::Relaxed);
        let (other_dev_sk, _, _) = keypair(0x99);
        let (other_status, other_headers, _) = call_json(
            &r,
            &read_uri,
            signed_read(&other_dev_sk, &fixture.stage_id, fixture.at),
        )
        .await;
        assert_eq!(other_status, StatusCode::FORBIDDEN);
        assert_read_cors_headers(&other_headers);

        // 5. Unknown stage_id -> 404 + CORS.
        let (_, _, unknown_stage_id) = keypair(0x9a);
        let unknown_read_uri = format!("/stage/v1/{unknown_stage_id}/read");
        let (unknown_status, unknown_headers, _) = call_json(
            &r,
            &unknown_read_uri,
            signed_read(&dev_sk, &unknown_stage_id, fixture.at),
        )
        .await;
        assert_eq!(unknown_status, StatusCode::NOT_FOUND);
        assert_read_cors_headers(&unknown_headers);
    }

    #[tokio::test]
    async fn read_route_cors_preflight_and_error_responses() {
        let r = router(Stages::default().with_rate_limit(1.0, 0.0, DEFAULT_MAX_IP_BUCKETS));
        let (_, _, stage_id) = keypair(0xc1);
        let (dev_sk, _, _) = keypair(0xc2);
        let post_uri = format!("/stage/v1/{stage_id}");
        let read_uri = format!("/stage/v1/{stage_id}/read");
        let peer_a = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 41)), 5100);
        let peer_b = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 42)), 5101);

        // Multiple OPTIONS preflights from peer_a must succeed with CORS headers and consume 0 rate-limit tokens.
        for origin in [
            "tauri://localhost",
            "https://tauri.localhost",
            "tauri://localhost",
        ] {
            let (status, headers, body) = call_options_from(&r, peer_a, &read_uri, origin).await;
            assert_eq!(status, StatusCode::NO_CONTENT);
            assert!(body.is_empty());
            assert_read_cors_headers(&headers);
        }

        // First POST from peer_a still gets its 1 token (answers 404, not 429) and carries CORS headers.
        let (s1, h1, _) = call_json_from(
            &r,
            peer_a,
            &read_uri,
            signed_read(&dev_sk, &stage_id, unix_now_s()),
        )
        .await;
        assert_eq!(s1, StatusCode::NOT_FOUND);
        assert_read_cors_headers(&h1);

        // Second POST from peer_a hits 429 and still carries CORS headers.
        let (s2, h2, _) = call_raw_from(&r, peer_a, &read_uri, b"{}".to_vec()).await;
        assert_eq!(s2, StatusCode::TOO_MANY_REQUESTS);
        assert_read_cors_headers(&h2);

        // POST /stage/v1/{stage_id} must NOT carry CORS headers and must NOT answer OPTIONS.
        let (post_opt_status, post_opt_headers, _) =
            call_options_from(&r, peer_b, &post_uri, "tauri://localhost").await;
        assert_eq!(post_opt_status, StatusCode::METHOD_NOT_ALLOWED);
        assert!(post_opt_headers.get(ACCESS_CONTROL_ALLOW_ORIGIN).is_none());

        let (post_status, post_headers, _) =
            call_raw_from(&r, peer_b, &post_uri, b"{}".to_vec()).await;
        assert_eq!(post_status, StatusCode::BAD_REQUEST);
        assert!(post_headers.get(ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
    }
}
