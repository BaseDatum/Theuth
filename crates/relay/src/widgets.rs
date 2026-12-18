//! Encrypted widget snapshot mailbox on the relay (T-822).
//!
//! Stores only opaque end-to-end encrypted blobs keyed by `(engine_id, device_id, auth_token)` and
//! `widget_id`. The relay never holds the encryption key and cannot read or forge snapshots.
//!
//! ## Wire contract (shared with `crates/link/src/widgets.rs` and `WidgetMailboxClient.swift`)
//!
//! Engine and paired device derive from their X25519 pairing shared secret (`dh`):
//! - `enc_key    = HKDF-SHA256(salt = "theuth-widget-v1", ikm = dh, info = "theuth/widget-mailbox/v1")` (32 B, never leaves engine/device)
//! - `auth_token = HKDF-SHA256(salt = "theuth-widget-v1", ikm = dh, info = "theuth/widget-mailbox-auth/v1")` (32 B, base64url no-pad)
//!
//! The relay derives its internal stateless bucket key as:
//! `slot_key = SHA-256("theuth-widget-mailbox/1\0" || engine_id || "\0" || device_id || "\0" || auth_token)`
//!
//! Because `slot_key` commits to `auth_token`:
//! - No setup handshake or state persistence is needed across relay restarts.
//! - An unauthenticated caller guessing `(engine_id, device_id)` with a different token hashes into
//!   a separate bucket and cannot read, overwrite, or squat on the legitimate mailbox.
//!
//! ## HTTP routes
//! - `PUT /widgets/v1/mailbox/{device_id}/{widget_id}`
//!   - Headers: `Authorization: Bearer <b64url(auth_token)>`, `X-Theuth-Engine: <engine_id>`
//!   - Body: raw encrypted binary envelope (`29..=65536` bytes), `application/octet-stream`
//!   - Response: `204 No Content`, `ETag: "<hex>"`, `Cache-Control: no-store`
//! - `DELETE /widgets/v1/mailbox/{device_id}/{widget_id}`
//!   - Same headers → `204 No Content`
//! - `GET /widgets/v1/mailbox/{device_id}/{widget_id}` (also serves `{widget_id} = "specs"`)
//!   - Headers: `Authorization: Bearer <b64url(auth_token)>`, `X-Theuth-Engine: <engine_id>`,
//!     optional `If-None-Match: "<etag>"`
//!   - Response: `200 OK` raw encrypted bytes (`ETag`, `X-Theuth-Updated-Ms`, `Cache-Control: no-store`),
//!     `304 Not Modified`, or `404 Not Found`
//! - `GET /widgets/v1/mailbox/{device_id}` (optional `?include=data`)
//!   - Headers: `Authorization: Bearer <b64url(auth_token)>`, `X-Theuth-Engine: <engine_id>`
//!   - Response: `200 OK` JSON `{ "widgets": [{ "widget_id", "etag", "updated_ms", "size", "ciphertext_b64"? }] }`

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Path, Query, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_NONE_MATCH};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use base64::Engine as _;
use bytes::Bytes;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::App;

/// Domain-separation prefix for the relay's internal stateless mailbox bucket key.
pub const MAILBOX_SLOT_DOMAIN: &[u8] = b"theuth-widget-mailbox/1\0";
/// Request header carrying the 43-char base64url engine public key (`Engine.id`).
pub const HDR_ENGINE: &str = "x-theuth-engine";
/// Response header carrying Unix milliseconds when the snapshot was stored on the relay.
pub const HDR_UPDATED_MS: &str = "x-theuth-updated-ms";

/// How long an encrypted snapshot lives without a refresh (24 hours).
pub const TTL: Duration = Duration::from_secs(24 * 3600);
/// Minimum valid ciphertext size: `1B version + 12B nonce + 16B AEAD tag`.
pub const MIN_SNAPSHOT_BYTES: usize = 1 + 12 + 16;
/// Maximum encrypted snapshot size (64 KiB).
pub const MAX_SNAPSHOT_BYTES: usize = 65_536;
/// Maximum number of widgets stored per device mailbox (including optional `"specs"` entry).
pub const MAX_WIDGETS_PER_MAILBOX: usize = 32;
/// Maximum active device mailboxes held in memory at once.
pub const MAX_MAILBOXES: usize = 4096;
/// Exact `base64url_nopad` length of a 32-byte key/token.
const B64_32_LEN: usize = 43;
/// Maximum segment length for `device_id` and `widget_id`.
const MAX_SEGMENT_LEN: usize = 64;
/// Per-IP mailbox request rate (requests/sec) and burst (accommodates full 32-widget sync bursts).
const MAILBOX_RATE_PER_SEC: f64 = 30.0;
const MAILBOX_RATE_BURST: f64 = 120.0;

struct IpBucket {
    tokens: f64,
    at: Instant,
}

/// Derive the internal stateless 32-byte mailbox bucket key from `(engine_id, device_id, auth_token)`.
pub fn derive_slot_key(engine_id: &str, device_id: &str, auth_token: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(MAILBOX_SLOT_DOMAIN);
    h.update(engine_id.as_bytes());
    h.update(b"\0");
    h.update(device_id.as_bytes());
    h.update(b"\0");
    h.update(auth_token);
    h.finalize().into()
}

fn decode_b64_32(s: &str) -> Option<[u8; 32]> {
    if s.len() != B64_32_LEN {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s)
        .ok()?;
    bytes.try_into().ok()
}

fn is_valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_SEGMENT_LEN
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn bearer_32(headers: &HeaderMap) -> Option<[u8; 32]> {
    let raw = headers.get(AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, tok) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    decode_b64_32(tok.trim())
}

fn engine_id_header(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(HDR_ENGINE)?.to_str().ok()?.trim();
    decode_b64_32(raw)?;
    Some(raw)
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn compute_etag(ciphertext: &[u8]) -> String {
    let digest = Sha256::digest(ciphertext);
    hex::encode(&digest[..16])
}

fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    if_none_match.split(',').any(|part| {
        let p = part.trim();
        let p = p.strip_prefix("W/").unwrap_or(p).trim();
        let p = p
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(p);
        p == "*" || p == etag
    })
}

fn no_store(status: StatusCode, body: impl IntoResponse) -> Response {
    let mut r = (status, body).into_response();
    r.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

struct SnapshotEntry {
    ciphertext: Bytes,
    etag: String,
    updated_ms: u64,
    written_at: Instant,
}

struct DeviceMailbox {
    widgets: HashMap<String, SnapshotEntry>,
}

/// Metrics for `/metrics` rendering.
#[derive(Default)]
pub struct WidgetMailboxMetrics {
    /// Successful snapshot PUTs.
    pub puts: AtomicU64,
    /// Successful snapshot GETs (200 OK).
    pub gets: AtomicU64,
    /// Conditional GETs answered 304 Not Modified.
    pub not_modified: AtomicU64,
    /// Snapshot DELETEs.
    pub deletes: AtomicU64,
}

/// In-memory store of encrypted per-device widget snapshots.
#[derive(Default)]
pub struct WidgetMailboxes {
    boxes: Mutex<HashMap<[u8; 32], DeviceMailbox>>,
    ip_buckets: DashMap<IpAddr, IpBucket>,
    ttl: Option<Duration>,
    /// Counters exposed on `/metrics`.
    pub metrics: WidgetMailboxMetrics,
}

impl WidgetMailboxes {
    /// Construct a mailbox store with a custom TTL (tests).
    #[cfg(test)]
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            boxes: Mutex::default(),
            ip_buckets: DashMap::new(),
            ttl: Some(ttl),
            metrics: WidgetMailboxMetrics::default(),
        }
    }

    /// Per-IP token bucket (30/s, burst 120) for `/widgets/v1/*`.
    pub fn allow(&self, ip: IpAddr) -> bool {
        let now = Instant::now();
        if self.ip_buckets.len() > 16_384 {
            self.ip_buckets
                .retain(|_, b| now.duration_since(b.at) < Duration::from_secs(10));
        }
        let mut b = self.ip_buckets.entry(ip).or_insert(IpBucket {
            tokens: MAILBOX_RATE_BURST,
            at: now,
        });
        b.tokens = (b.tokens + now.duration_since(b.at).as_secs_f64() * MAILBOX_RATE_PER_SEC)
            .min(MAILBOX_RATE_BURST);
        b.at = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    fn ttl(&self) -> Duration {
        self.ttl.unwrap_or(TTL)
    }

    /// Return `(active_mailboxes, active_snapshots)` counts for `/metrics`.
    pub fn counts(&self) -> (usize, usize) {
        let ttl = self.ttl();
        let g = self.boxes.lock().unwrap_or_else(|e| e.into_inner());
        let mut mailboxes = 0usize;
        let mut snapshots = 0usize;
        for mb in g.values() {
            let live = mb
                .widgets
                .values()
                .filter(|e| e.written_at.elapsed() < ttl)
                .count();
            if live > 0 {
                mailboxes += 1;
                snapshots += live;
            }
        }
        (mailboxes, snapshots)
    }

    /// Append plain-text counters to `/metrics`.
    pub fn render_metrics(&self, out: &mut String) {
        use std::fmt::Write;
        let (mailboxes, snapshots) = self.counts();
        let _ = writeln!(out, "widget_mailbox_mailboxes {mailboxes}");
        let _ = writeln!(out, "widget_mailbox_snapshots {snapshots}");
        let _ = writeln!(
            out,
            "widget_mailbox_puts {}",
            self.metrics.puts.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            out,
            "widget_mailbox_gets {}",
            self.metrics.gets.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            out,
            "widget_mailbox_not_modified {}",
            self.metrics.not_modified.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            out,
            "widget_mailbox_deletes {}",
            self.metrics.deletes.load(Ordering::Relaxed)
        );
    }
}

#[derive(Deserialize, Default)]
struct ListQuery {
    include: Option<String>,
}

#[derive(Serialize)]
struct ListResponse {
    widgets: Vec<WidgetIndexEntry>,
}

#[derive(Serialize)]
struct WidgetIndexEntry {
    widget_id: String,
    etag: String,
    updated_ms: u64,
    size: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    ciphertext_b64: Option<String>,
}

/// Axum routes for `/widgets/v1/mailbox/*`, merged into `main`'s router.
pub fn routes() -> Router<App> {
    Router::new()
        .route("/widgets/v1/mailbox/{device_id}", get(list_mailbox))
        .route(
            "/widgets/v1/mailbox/{device_id}/{widget_id}",
            get(get_snapshot).put(put_snapshot).delete(delete_snapshot),
        )
}

fn resolve_slot(
    device_id: &str,
    headers: &HeaderMap,
) -> Result<[u8; 32], (StatusCode, &'static str)> {
    if !is_valid_segment(device_id) {
        return Err((StatusCode::BAD_REQUEST, "malformed device_id"));
    }
    let Some(auth_token) = bearer_32(headers) else {
        return Err((StatusCode::UNAUTHORIZED, "missing bearer token"));
    };
    let Some(engine_id) = engine_id_header(headers) else {
        return Err((StatusCode::UNAUTHORIZED, "missing engine id"));
    };
    Ok(derive_slot_key(engine_id, device_id, &auth_token))
}

async fn put_snapshot(
    State(app): State<App>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path((device_id, widget_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if !app
        .widgets
        .allow(crate::client_ip(&headers, addr, app.proxy_hops))
    {
        return no_store(StatusCode::TOO_MANY_REQUESTS, "rate limited");
    }
    if !is_valid_segment(&widget_id) {
        return no_store(StatusCode::BAD_REQUEST, "malformed widget_id");
    }
    let slot_key = match resolve_slot(&device_id, &headers) {
        Ok(k) => k,
        Err((code, msg)) => return no_store(code, msg),
    };

    let bytes = match axum::body::to_bytes(body, MAX_SNAPSHOT_BYTES).await {
        Ok(b) => b,
        Err(_) => return no_store(StatusCode::PAYLOAD_TOO_LARGE, "snapshot exceeds 64 KiB"),
    };
    if bytes.len() < MIN_SNAPSHOT_BYTES {
        return no_store(StatusCode::BAD_REQUEST, "ciphertext too short");
    }

    let etag = compute_etag(&bytes);
    let updated_ms = unix_ms();
    let ttl = app.widgets.ttl();

    let mut map = app.widgets.boxes.lock().unwrap_or_else(|e| e.into_inner());
    if map.len() >= MAX_MAILBOXES {
        map.retain(|_, mb| {
            mb.widgets.retain(|_, e| e.written_at.elapsed() < ttl);
            !mb.widgets.is_empty()
        });
    }
    if !map.contains_key(&slot_key) && map.len() >= MAX_MAILBOXES {
        return no_store(StatusCode::SERVICE_UNAVAILABLE, "mailbox capacity reached");
    }

    let mb = map.entry(slot_key).or_insert_with(|| DeviceMailbox {
        widgets: HashMap::new(),
    });
    mb.widgets.retain(|_, e| e.written_at.elapsed() < ttl);
    if !mb.widgets.contains_key(&widget_id) && mb.widgets.len() >= MAX_WIDGETS_PER_MAILBOX {
        return no_store(StatusCode::CONFLICT, "too many widgets in mailbox");
    }
    mb.widgets.insert(
        widget_id,
        SnapshotEntry {
            ciphertext: bytes,
            etag: etag.clone(),
            updated_ms,
            written_at: Instant::now(),
        },
    );
    drop(map);

    app.widgets.metrics.puts.fetch_add(1, Ordering::Relaxed);
    let mut res = no_store(StatusCode::NO_CONTENT, ());
    if let Ok(v) = HeaderValue::from_str(&format!("\"{etag}\"")) {
        res.headers_mut().insert(ETAG, v);
    }
    res
}

async fn delete_snapshot(
    State(app): State<App>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path((device_id, widget_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !app
        .widgets
        .allow(crate::client_ip(&headers, addr, app.proxy_hops))
    {
        return no_store(StatusCode::TOO_MANY_REQUESTS, "rate limited");
    }
    if !is_valid_segment(&widget_id) {
        return no_store(StatusCode::BAD_REQUEST, "malformed widget_id");
    }
    let slot_key = match resolve_slot(&device_id, &headers) {
        Ok(k) => k,
        Err((code, msg)) => return no_store(code, msg),
    };

    let mut map = app.widgets.boxes.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mb) = map.get_mut(&slot_key) {
        mb.widgets.remove(&widget_id);
        if mb.widgets.is_empty() {
            map.remove(&slot_key);
        }
    }
    drop(map);

    app.widgets.metrics.deletes.fetch_add(1, Ordering::Relaxed);
    no_store(StatusCode::NO_CONTENT, ())
}

async fn get_snapshot(
    State(app): State<App>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path((device_id, widget_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !app
        .widgets
        .allow(crate::client_ip(&headers, addr, app.proxy_hops))
    {
        return no_store(StatusCode::TOO_MANY_REQUESTS, "rate limited");
    }
    if !is_valid_segment(&widget_id) {
        return no_store(StatusCode::BAD_REQUEST, "malformed widget_id");
    }
    let slot_key = match resolve_slot(&device_id, &headers) {
        Ok(k) => k,
        Err((code, msg)) => return no_store(code, msg),
    };
    let ttl = app.widgets.ttl();

    let mut map = app.widgets.boxes.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mb) = map.get_mut(&slot_key) else {
        return no_store(StatusCode::NOT_FOUND, "");
    };
    let Some(entry) = mb.widgets.get(&widget_id) else {
        return no_store(StatusCode::NOT_FOUND, "");
    };
    if entry.written_at.elapsed() >= ttl {
        mb.widgets.remove(&widget_id);
        if mb.widgets.is_empty() {
            map.remove(&slot_key);
        }
        return no_store(StatusCode::NOT_FOUND, "");
    }

    let etag = entry.etag.clone();
    let updated_ms = entry.updated_ms;
    let ciphertext = entry.ciphertext.clone();
    drop(map);

    if let Some(inm) = headers.get(IF_NONE_MATCH).and_then(|v| v.to_str().ok())
        && etag_matches(inm, &etag)
    {
        app.widgets
            .metrics
            .not_modified
            .fetch_add(1, Ordering::Relaxed);
        let mut res = no_store(StatusCode::NOT_MODIFIED, ());
        if let Ok(v) = HeaderValue::from_str(&format!("\"{etag}\"")) {
            res.headers_mut().insert(ETAG, v);
        }
        return res;
    }

    app.widgets.metrics.gets.fetch_add(1, Ordering::Relaxed);
    let mut res = no_store(StatusCode::OK, ciphertext);
    res.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("\"{etag}\"")) {
        res.headers_mut().insert(ETAG, v);
    }
    if let Ok(v) = HeaderValue::from_str(&updated_ms.to_string()) {
        res.headers_mut()
            .insert(HeaderName::from_static(HDR_UPDATED_MS), v);
    }
    res
}

async fn list_mailbox(
    State(app): State<App>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(device_id): Path<String>,
    Query(query): Query<ListQuery>,
    headers: HeaderMap,
) -> Response {
    if !app
        .widgets
        .allow(crate::client_ip(&headers, addr, app.proxy_hops))
    {
        return no_store(StatusCode::TOO_MANY_REQUESTS, "rate limited");
    }
    let slot_key = match resolve_slot(&device_id, &headers) {
        Ok(k) => k,
        Err((code, msg)) => return no_store(code, msg),
    };
    let include_data = query
        .include
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("data"));
    let ttl = app.widgets.ttl();

    let mut map = app.widgets.boxes.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mb) = map.get_mut(&slot_key) else {
        return no_store(StatusCode::NOT_FOUND, "");
    };
    mb.widgets.retain(|_, e| e.written_at.elapsed() < ttl);
    let mut widgets: Vec<WidgetIndexEntry> = mb
        .widgets
        .iter()
        .map(|(id, e)| WidgetIndexEntry {
            widget_id: id.clone(),
            etag: e.etag.clone(),
            updated_ms: e.updated_ms,
            size: e.ciphertext.len(),
            ciphertext_b64: include_data
                .then(|| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&e.ciphertext)),
        })
        .collect();
    if mb.widgets.is_empty() {
        map.remove(&slot_key);
    }
    drop(map);

    widgets.sort_by(|a, b| a.widget_id.cmp(&b.widget_id));
    app.widgets.metrics.gets.fetch_add(1, Ordering::Relaxed);
    no_store(StatusCode::OK, axum::Json(ListResponse { widgets }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::extract::Request;
    use axum::extract::connect_info::MockConnectInfo;
    use tower::ServiceExt;

    use super::*;
    use crate::relay::Relay;

    fn b64(b: &[u8]) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
    }

    struct TestCreds {
        engine_id: String,
        device_id: String,
        auth_b64: String,
    }

    fn creds(seed: u8) -> TestCreds {
        let engine_pub = [seed; 32];
        let device_pub = [seed.wrapping_add(1); 32];
        let auth_token = [seed.wrapping_add(2); 32];
        TestCreds {
            engine_id: b64(&engine_pub),
            device_id: b64(&device_pub)[..8].to_owned(),
            auth_b64: b64(&auth_token),
        }
    }

    fn router(ttl: Option<Duration>) -> (Router, Arc<WidgetMailboxes>) {
        let widgets = Arc::new(match ttl {
            Some(t) => WidgetMailboxes::with_ttl(t),
            None => WidgetMailboxes::default(),
        });
        let app = App {
            relay: Arc::new(Relay::new(64)),
            web: None,
            oauth: Arc::new(crate::oauth_do::DoOauth::new(None)),
            claims: Arc::default(),
            widgets: widgets.clone(),
            proxy_hops: 0,
            tls: false,
        };
        let r = routes()
            .with_state(app)
            .layer(MockConnectInfo(SocketAddr::from(([198, 51, 100, 9], 4242))));
        (r, widgets)
    }

    async fn send_req(
        r: &Router,
        method: &str,
        uri: &str,
        bearer: Option<&str>,
        engine_id: Option<&str>,
        if_none_match: Option<&str>,
        body: Vec<u8>,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(tok) = bearer {
            builder = builder.header(AUTHORIZATION, format!("Bearer {tok}"));
        }
        if let Some(eng) = engine_id {
            builder = builder.header(HDR_ENGINE, eng);
        }
        if let Some(inm) = if_none_match {
            builder = builder.header(IF_NONE_MATCH, inm);
        }
        let req = builder.body(Body::from(body)).unwrap();
        let res = r.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, headers, bytes.to_vec())
    }

    #[tokio::test]
    async fn put_get_overwrite_etag_304_specs_list_and_delete() {
        let (r, store) = router(None);
        let c = creds(0x10);
        let uri = format!("/widgets/v1/mailbox/{}/w_01JTEST", c.device_id);

        // Missing before first PUT
        let (st, _, _) = send_req(
            &r,
            "GET",
            &uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            vec![],
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        // PUT opaque encrypted bytes (v1 + 12B nonce + payload + 16B tag)
        let blob1 = vec![0x01; 64];
        let (st, hdrs, _) = send_req(
            &r,
            "PUT",
            &uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            blob1.clone(),
        )
        .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        assert_eq!(hdrs.get(CACHE_CONTROL).unwrap(), "no-store");
        let etag1 = hdrs.get(ETAG).unwrap().to_str().unwrap().to_owned();

        // GET with matching auth_token + X-Theuth-Engine succeeds
        let (st, hdrs, body) = send_req(
            &r,
            "GET",
            &uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            vec![],
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body, blob1);
        assert_eq!(hdrs.get(ETAG).unwrap().to_str().unwrap(), etag1);
        assert!(hdrs.get(HDR_UPDATED_MS).is_some());

        // Conditional GET with matching ETag -> 304 Not Modified
        let (st, _, body) = send_req(
            &r,
            "GET",
            &uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            Some(&etag1),
            vec![],
        )
        .await;
        assert_eq!(st, StatusCode::NOT_MODIFIED);
        assert!(body.is_empty());

        // Overwrite keeps only latest snapshot and changes ETag
        let blob2 = vec![0x02; 80];
        let (st, hdrs, _) = send_req(
            &r,
            "PUT",
            &uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            blob2.clone(),
        )
        .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        let etag2 = hdrs.get(ETAG).unwrap().to_str().unwrap().to_owned();
        assert_ne!(etag1, etag2);

        // Old ETag now returns 200 with latest blob
        let (st, _, body) = send_req(
            &r,
            "GET",
            &uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            Some(&etag1),
            vec![],
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body, blob2);

        // Reserved "specs" entry works identically for WidgetSpec index sync
        let specs_uri = format!("/widgets/v1/mailbox/{}/specs", c.device_id);
        let specs_blob = vec![0x01; 48];
        let (st, _, _) = send_req(
            &r,
            "PUT",
            &specs_uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            specs_blob.clone(),
        )
        .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        let (st, _, body) = send_req(
            &r,
            "GET",
            &specs_uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            vec![],
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body, specs_blob);

        // Index GET with ?include=data returns sorted entries with ciphertext_b64
        let list_uri = format!("/widgets/v1/mailbox/{}?include=data", c.device_id);
        let (st, _, body) = send_req(
            &r,
            "GET",
            &list_uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            vec![],
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["widgets"].as_array().unwrap().len(), 2);
        assert_eq!(v["widgets"][0]["widget_id"], "specs");
        assert_eq!(v["widgets"][1]["widget_id"], "w_01JTEST");
        assert_eq!(v["widgets"][1]["size"], 80);
        assert_eq!(v["widgets"][1]["ciphertext_b64"], b64(&blob2));

        // DELETE removes entries
        for u in [&uri, &specs_uri] {
            let (st, _, _) = send_req(
                &r,
                "DELETE",
                u,
                Some(&c.auth_b64),
                Some(&c.engine_id),
                None,
                vec![],
            )
            .await;
            assert_eq!(st, StatusCode::NO_CONTENT);
        }
        let (st, _, _) = send_req(
            &r,
            "GET",
            &uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            vec![],
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(store.counts(), (0, 0));
    }

    #[tokio::test]
    async fn isolates_unauthenticated_squatters_enforces_size_caps_expiry_and_widget_cap() {
        let (r, _) = router(None);
        let c = creds(0x40);
        let attacker = creds(0x80);
        let uri = format!("/widgets/v1/mailbox/{}/w_alpha", c.device_id);
        let legit_blob = vec![0x01; 48];
        let poison_blob = vec![0x09; 48];

        // Missing auth or missing engine header -> 401
        let (st, _, _) = send_req(
            &r,
            "PUT",
            &uri,
            None,
            Some(&c.engine_id),
            None,
            legit_blob.clone(),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        let (st, _, _) = send_req(
            &r,
            "PUT",
            &uri,
            Some(&c.auth_b64),
            None,
            None,
            legit_blob.clone(),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        // Attacker writing to same (engine_id, device_id) with wrong bearer token lands in isolated slot
        // and CANNOT overwrite or poison the legitimate mailbox.
        let (st, _, _) = send_req(
            &r,
            "PUT",
            &uri,
            Some(&attacker.auth_b64),
            Some(&c.engine_id),
            None,
            poison_blob,
        )
        .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        let (st, _, _) = send_req(
            &r,
            "GET",
            &uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            vec![],
        )
        .await;
        assert_eq!(
            st,
            StatusCode::NOT_FOUND,
            "legit token must never see attacker's slot"
        );

        // Legitimate PUT succeeds and cannot be read with wrong token or wrong engine_id
        let (st, _, _) = send_req(
            &r,
            "PUT",
            &uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            legit_blob.clone(),
        )
        .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        let (st, _, body) = send_req(
            &r,
            "GET",
            &uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            vec![],
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body, legit_blob);
        let (st, _, _) = send_req(
            &r,
            "GET",
            &uri,
            Some(&c.auth_b64),
            Some(&attacker.engine_id),
            None,
            vec![],
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        // Too short -> 400; oversize (> 64 KiB) -> 413
        let (st, _, _) = send_req(
            &r,
            "PUT",
            &uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            vec![0x01; MIN_SNAPSHOT_BYTES - 1],
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let (st, _, _) = send_req(
            &r,
            "PUT",
            &uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            vec![0x01; MAX_SNAPSHOT_BYTES + 1],
        )
        .await;
        assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);

        // TTL expiry -> 404
        let (r_exp, _) = router(Some(Duration::ZERO));
        let (st, _, _) = send_req(
            &r_exp,
            "PUT",
            &uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            legit_blob.clone(),
        )
        .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        let (st, _, _) = send_req(
            &r_exp,
            "GET",
            &uri,
            Some(&c.auth_b64),
            Some(&c.engine_id),
            None,
            vec![],
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        // Max widgets per mailbox (32): 33rd widget rejected with 409, overwrite of existing allowed.
        let (r_cap, _) = router(None);
        let c_cap = creds(0x90);
        for i in 0..MAX_WIDGETS_PER_MAILBOX {
            let u = format!("/widgets/v1/mailbox/{}/w_{i}", c_cap.device_id);
            let (st, _, _) = send_req(
                &r_cap,
                "PUT",
                &u,
                Some(&c_cap.auth_b64),
                Some(&c_cap.engine_id),
                None,
                legit_blob.clone(),
            )
            .await;
            assert_eq!(st, StatusCode::NO_CONTENT, "widget {i}");
        }
        let over_u = format!("/widgets/v1/mailbox/{}/w_overflow", c_cap.device_id);
        let (st, _, _) = send_req(
            &r_cap,
            "PUT",
            &over_u,
            Some(&c_cap.auth_b64),
            Some(&c_cap.engine_id),
            None,
            legit_blob.clone(),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);
        let existing_u = format!("/widgets/v1/mailbox/{}/w_0", c_cap.device_id);
        let (st, _, _) = send_req(
            &r_cap,
            "PUT",
            &existing_u,
            Some(&c_cap.auth_b64),
            Some(&c_cap.engine_id),
            None,
            legit_blob,
        )
        .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
    }
}
