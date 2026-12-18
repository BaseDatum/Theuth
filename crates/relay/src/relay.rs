//! Relay state and the two socket loops (design doc 31 §4.2, §4.5, §5.1).
//!
//! One task per socket. A device socket is *parked* until its harness
//! registers, then owns one `conn` on that harness's [`Uplink`]. The copy
//! path is header-in-place, payload as a [`Bytes`] slice, `try_send` into
//! the peer's bounded queue; no locks per frame beyond a `DashMap` shard read.

use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message, WebSocket, close_code};
use bytes::Bytes;
use dashmap::DashMap;
use tokio::sync::{Notify, mpsc};
use tokio::time::{self, Interval, MissedTickBehavior, Sleep};
use tokio_util::sync::CancellationToken;

use crate::frame::{self, reason};
use crate::push::{Push, PushMetrics};
use crate::record;

/// WebSocket subprotocol for link-1 (classical Noise).
pub const PROTOCOL: &str = "theuth-link-1";
/// WebSocket subprotocol for link-2 (post-quantum hybrid Noise, design 241).
pub const PROTOCOL_V2: &str = "theuth-link-2";
/// WebSocket subprotocol for link-3 (post-quantum hybrid confidentiality + ML-DSA-65 auth, design 241).
pub const PROTOCOL_V3: &str = "theuth-link-3";
const NOISE: &str = "Noise_NK_25519_AESGCM_SHA256";
const NOISE_V2: &str = "Noise_NKpsk2_25519_AESGCM_SHA256";
/// ML-KEM-768 (FIPS 203) encapsulation key length in bytes.
const MLKEM768_PK_LEN: usize = 1184;
/// ML-KEM-768 (FIPS 203) ciphertext length in bytes.
const MLKEM768_CT_LEN: usize = 1088;
/// Version byte prefixed to the v2 uplink pre-HELLO payload (`0x02 ‖ mlkem_pub[1184]`).
const PRE_HELLO_V2: u8 = 0x02;
/// HKDF-SHA256 info label for the v2 uplink PSK (contract §4.1).
const HKDF_INFO_UPLINK: &[u8] = b"uplink";
/// Scratch buffer for v2 Noise messages (msg1 = 1,137B; ≥ 2,048B per contract §3.3 C).
const V2_NOISE_BUF: usize = 2048;
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const PING_EVERY: Duration = Duration::from_secs(30);
const PONG_TIMEOUT: Duration = Duration::from_secs(15);
const DEVICE_IDLE: Duration = Duration::from_secs(600);
const UPLINK_QUEUE: usize = 4096;
const CONN_QUEUE: usize = 256;
const RATE_PER_SEC: f64 = 10.0;
const RATE_BURST: f64 = 30.0;

/// Plain-text counters for `/metrics`.
#[derive(Default)]
pub struct Metrics {
    /// Open WebSockets (uplinks + devices).
    pub sockets: AtomicU64,
    /// Device sockets waiting for their harness.
    pub parked: AtomicU64,
    /// Binary DATA frames relayed (both directions).
    pub frames_total: AtomicU64,
    /// DATA payload bytes relayed.
    pub bytes_total: AtomicU64,
    /// CLOSE frames sent, by reason.
    pub close_reason: [AtomicU64; reason::COUNT],
    /// Upgrades refused with 429.
    pub rate_limited: AtomicU64,
    /// Upgrades refused with 403 (same-origin without a valid cookie).
    pub cookie_rejected: AtomicU64,
    /// Push notification counters (contract §3.6).
    pub push: PushMetrics,
}

impl Metrics {
    fn frame(&self, len: usize) {
        self.frames_total.fetch_add(1, Ordering::Relaxed);
        self.bytes_total.fetch_add(len as u64, Ordering::Relaxed);
    }

    fn closed(&self, r: u8) {
        if let Some(c) = self.close_reason.get(r as usize) {
            c.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Increments a gauge for its lifetime.
struct Gauge<'a>(&'a AtomicU64);

impl<'a> Gauge<'a> {
    fn new(g: &'a AtomicU64) -> Self {
        g.fetch_add(1, Ordering::Relaxed);
        Self(g)
    }
}

impl Drop for Gauge<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Outbound uplink frame; the uplink loop prepends the 5-byte header.
pub enum UpOut {
    /// Device conn opened (`0x01 OPEN`).
    Open(u32),
    /// Channel-layer data (`0x02 DATA`).
    Data(u32, Bytes),
    /// Conn closed (`0x03 CLOSE`).
    Close(u32, u8),
    /// Push token permanently gone (`0x06 PUSH_GONE`, `conn = 0`, payload = `tag[8] ‖ reason:u8`).
    PushGone([u8; 8], u8),
}

/// One device conn on an uplink. The map owns the only sender of the
/// per-conn DATA queue, so removing the conn ends the device's `rx`;
/// `reason` (shared with the device task) says why. Default `HARNESS_GONE`:
/// the only path that drops a sender without storing a reason first is
/// [`Uplink::kill`].
struct Conn {
    tx: mpsc::Sender<Bytes>,
    reason: Arc<AtomicU8>,
}

/// A registered harness uplink.
pub struct Uplink {
    tx: mpsc::Sender<UpOut>,
    conns: DashMap<u32, Conn>,
    next: AtomicU32,
    gone: CancellationToken,
    /// Engine capabilities parsed from NK HELLO msg2 payload (bit 0 = `CAP_PUSH_GONE`).
    caps: u8,
}

impl Uplink {
    /// Number of live conns.
    pub fn conn_count(&self) -> usize {
        self.conns.len()
    }

    fn alloc(&self) -> u32 {
        loop {
            let c = self.next.fetch_add(1, Ordering::Relaxed);
            if c != 0 {
                return c;
            }
        }
    }

    /// Remove `conn`, recording why its device should be told.
    fn close_conn(&self, conn: u32, r: u8) -> bool {
        match self.conns.remove(&conn) {
            Some((_, c)) => {
                c.reason.store(r, Ordering::Release);
                true
            }
            None => false,
        }
    }

    /// Tear down: cancel, then drop every conn with `HARNESS_GONE`. Cancel
    /// happens-before `clear`, so a device inserting afterwards sees it.
    fn kill(&self) {
        if self.gone.is_cancelled() {
            return;
        }
        self.gone.cancel();
        self.conns.clear();
    }
}

struct Bucket {
    tokens: f64,
    at: Instant,
}

/// Shared relay state.
pub struct Relay {
    /// Harness id → live uplink.
    pub uplinks: DashMap<[u8; 32], Arc<Uplink>>,
    parked: DashMap<[u8; 32], Arc<Notify>>,
    buckets: DashMap<IpAddr, Bucket>,
    /// Counters.
    pub metrics: Arc<Metrics>,
    /// Push router, provider senders, and `/push/v1` server/client.
    pub push: Arc<Push>,
    /// `--max-conns`.
    pub max_conns: usize,
    /// Cancelled on SIGINT/SIGTERM.
    pub shutdown: CancellationToken,
}

impl Relay {
    /// Empty state with push disabled (used in non-push unit tests).
    #[cfg(test)]
    pub fn new(max_conns: usize) -> Self {
        Self::with_push(max_conns, Arc::new(Push::disabled()))
    }

    /// Construct relay state with the configured push subsystem.
    pub fn with_push(max_conns: usize, push: Arc<Push>) -> Self {
        Self {
            uplinks: DashMap::new(),
            parked: DashMap::new(),
            buckets: DashMap::new(),
            metrics: Arc::new(Metrics::default()),
            push,
            max_conns,
            shutdown: CancellationToken::new(),
        }
    }

    /// NK HELLO msg1 capability byte advertised to connecting engines (contract §2.2).
    pub fn push_caps(&self) -> u8 {
        if self.push.can_push() {
            frame::CAP_PUSH
        } else {
            0
        }
    }

    /// Per-IP token bucket (10/s, burst 30) for new sockets.
    pub fn allow(&self, ip: IpAddr) -> bool {
        let now = Instant::now();
        if self.buckets.len() > 100_000 {
            // ponytail: prune only under pressure; a bucket idle 3 s is full again anyway.
            self.buckets
                .retain(|_, b| now.duration_since(b.at) < Duration::from_secs(3));
        }
        let mut b = self.buckets.entry(ip).or_insert(Bucket {
            tokens: RATE_BURST,
            at: now,
        });
        b.tokens =
            (b.tokens + now.duration_since(b.at).as_secs_f64() * RATE_PER_SEC).min(RATE_BURST);
        b.at = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            true
        } else {
            self.metrics.rate_limited.fetch_add(1, Ordering::Relaxed);
            false
        }
    }

    /// Cancel every socket loop; each closes its peer with CLOSE 4 / PRESENCE 0.
    pub fn stop(&self) {
        self.shutdown.cancel();
    }

    /// `/metrics` body.
    pub fn render_metrics(&self) -> String {
        use std::fmt::Write;
        let m = &self.metrics;
        let conns: usize = self.uplinks.iter().map(|u| u.conn_count()).sum();
        let mut s = String::with_capacity(256);
        let _ = writeln!(s, "sockets {}", m.sockets.load(Ordering::Relaxed));
        let _ = writeln!(s, "uplinks {}", self.uplinks.len());
        let _ = writeln!(s, "conns {conns}");
        let _ = writeln!(s, "parked {}", m.parked.load(Ordering::Relaxed));
        let _ = writeln!(s, "frames_total {}", m.frames_total.load(Ordering::Relaxed));
        let _ = writeln!(s, "bytes_total {}", m.bytes_total.load(Ordering::Relaxed));
        for (i, c) in m.close_reason.iter().enumerate() {
            let _ = writeln!(s, "close_reason_{i} {}", c.load(Ordering::Relaxed));
        }
        let _ = writeln!(s, "rate_limited {}", m.rate_limited.load(Ordering::Relaxed));
        let _ = writeln!(
            s,
            "cookie_rejected {}",
            m.cookie_rejected.load(Ordering::Relaxed)
        );
        let p = &m.push;
        let _ = writeln!(s, "push_frames {}", p.frames.load(Ordering::Relaxed));
        let _ = writeln!(s, "push_sent_apns {}", p.sent_apns.load(Ordering::Relaxed));
        let _ = writeln!(
            s,
            "push_sent_apns_widgets {}",
            p.sent_apns_widgets.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            s,
            "push_widget_coalesced {}",
            p.widget_coalesced.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            s,
            "push_widget_budget_dropped {}",
            p.widget_budget_dropped.load(Ordering::Relaxed)
        );
        let _ = writeln!(s, "push_sent_fcm {}", p.sent_fcm.load(Ordering::Relaxed));
        let _ = writeln!(s, "push_gone {}", p.gone.load(Ordering::Relaxed));
        let _ = writeln!(s, "push_failed {}", p.failed.load(Ordering::Relaxed));
        let _ = writeln!(s, "push_dropped {}", p.dropped.load(Ordering::Relaxed));
        let _ = writeln!(s, "push_rejected {}", p.rejected.load(Ordering::Relaxed));
        let _ = writeln!(s, "push_no_route {}", p.no_route.load(Ordering::Relaxed));
        let _ = writeln!(s, "push_forwarded {}", p.forwarded.load(Ordering::Relaxed));
        let _ = writeln!(
            s,
            "push_rate_limited {}",
            p.rate_limited.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            s,
            "push_served_204 {}",
            p.served_204.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            s,
            "push_served_400 {}",
            p.served_400.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            s,
            "push_served_401 {}",
            p.served_401.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            s,
            "push_served_403 {}",
            p.served_403.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            s,
            "push_served_404 {}",
            p.served_404.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            s,
            "push_served_410 {}",
            p.served_410.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            s,
            "push_served_413 {}",
            p.served_413.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            s,
            "push_served_429 {}",
            p.served_429.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            s,
            "push_served_502 {}",
            p.served_502.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            s,
            "push_served_503 {}",
            p.served_503.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            s,
            "push_served_508 {}",
            p.served_508.load(Ordering::Relaxed)
        );
        let _ = writeln!(s, "push_callers {}", self.push.distinct_callers_last_hour());
        let _ = writeln!(s, "push_upstream_ok {}", self.push.upstream_ok());
        s
    }

    fn register(&self, id: [u8; 32], up: Arc<Uplink>) {
        if let Some(old) = self.uplinks.insert(id, up) {
            old.kill();
        }
        if let Some((_, n)) = self.parked.remove(&id) {
            n.notify_waiters();
        }
    }

    /// Kill `up` and unregister it if it is still the live one for `id`.
    fn drop_uplink(&self, id: &[u8; 32], up: &Arc<Uplink>) {
        up.kill();
        self.uplinks.remove_if(id, |_, cur| Arc::ptr_eq(cur, up));
    }

    /// The live (not killed) uplink for `id`.
    fn live(&self, id: &[u8; 32]) -> Option<Arc<Uplink>> {
        self.uplinks
            .get(id)
            .filter(|u| !u.gone.is_cancelled())
            .map(|u| Arc::clone(&u))
    }

    fn parked_notify(&self, id: &[u8; 32]) -> Arc<Notify> {
        self.parked.entry(*id).or_default().clone()
    }
}

/// Keepalive and idle timers of one socket.
struct Timers {
    ping: Interval,
    pong: Pin<Box<Sleep>>,
    awaiting_pong: bool,
    idle: Pin<Box<Sleep>>,
}

impl Timers {
    async fn new() -> Self {
        let mut ping = time::interval(PING_EVERY);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ping.tick().await;
        Self {
            ping,
            pong: Box::pin(time::sleep(PONG_TIMEOUT)),
            awaiting_pong: false,
            idle: Box::pin(time::sleep(DEVICE_IDLE)),
        }
    }

    /// Send a ping and arm the pong deadline; `false` when the socket is gone.
    async fn send_ping(&mut self, ws: &mut WebSocket) -> bool {
        if ws.send(Message::Ping(Bytes::new())).await.is_err() {
            return false;
        }
        self.awaiting_pong = true;
        self.pong
            .as_mut()
            .reset(time::Instant::now() + PONG_TIMEOUT);
        true
    }

    fn touched(&mut self) {
        self.idle.as_mut().reset(time::Instant::now() + DEVICE_IDLE);
    }
}

async fn close(ws: &mut WebSocket, code: u16) {
    let _ = ws
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: "".into(),
        })))
        .await;
}

async fn send_device(ws: &mut WebSocket, op: u8, payload: &[u8]) -> bool {
    ws.send(Message::Binary(frame::encode_device(op, payload)))
        .await
        .is_ok()
}

/// Close code for a read error: tungstenite's size cap → 1009, anything else 1002.
fn error_code(e: &axum::Error) -> u16 {
    if e.to_string().contains("too long") {
        close_code::SIZE
    } else {
        close_code::PROTOCOL
    }
}

/// Serve one harness uplink: NK (v1) or NKpsk2 (v2) registration, then demux frames by conn.
pub async fn uplink(relay: Arc<Relay>, id: [u8; 32], v2: bool, mut ws: WebSocket) {
    let _sockets = Gauge::new(&relay.metrics.sockets);
    let m = &relay.metrics;

    let hello_res = if v2 {
        hello_v2(&id, relay.push_caps(), &mut ws).await
    } else {
        hello(&id, relay.push_caps(), &mut ws).await
    };
    let Some((up, mut rx)) = hello_res else {
        return;
    };
    relay.register(id, up.clone());
    tracing::debug!(id = %base64url(&id), v2, caps = up.caps, "uplink registered");
    let mut t = Timers::new().await;

    loop {
        tokio::select! {
            _ = up.gone.cancelled() => { close(&mut ws, close_code::AWAY).await; break }
            _ = relay.shutdown.cancelled() => { close(&mut ws, close_code::AWAY).await; break }
            out = rx.recv() => {
                let Some(out) = out else { break };
                let f = match out {
                    UpOut::Open(c) => frame::encode_uplink(frame::OPEN, c, &[]),
                    UpOut::Data(c, p) => { m.frame(p.len()); frame::encode_uplink(frame::DATA, c, &p) }
                    UpOut::Close(c, r) => { m.closed(r); frame::encode_uplink(frame::CLOSE, c, &[r]) }
                    UpOut::PushGone(tag, r) => {
                        let mut p = [0u8; 9];
                        p[..8].copy_from_slice(&tag);
                        p[8] = r;
                        frame::encode_uplink(frame::PUSH_GONE, 0, &p)
                    }
                };
                if ws.send(Message::Binary(f)).await.is_err() { break }
            }
            msg = ws.recv() => match msg {
                Some(Ok(Message::Binary(b))) => {
                    let Some(f) = frame::decode_uplink(&b) else { close(&mut ws, close_code::PROTOCOL).await; break };
                    match f.op {
                        frame::DATA => {
                            m.frame(f.payload.len());
                            let full = match up.conns.get(&f.conn) {
                                Some(c) => c.tx.try_send(f.payload).is_err(),
                                None => false,
                            };
                            if full && up.close_conn(f.conn, reason::QUEUE_FULL) {
                                m.closed(reason::QUEUE_FULL);
                                let f = frame::encode_uplink(frame::CLOSE, f.conn, &[reason::QUEUE_FULL]);
                                if ws.send(Message::Binary(f)).await.is_err() { break }
                            }
                        }
                        frame::CLOSE => {
                            let r = f.payload.first().copied().unwrap_or(reason::NORMAL);
                            up.close_conn(f.conn, r);
                        }
                        frame::PUSH => {
                            if f.conn != 0 {
                                close(&mut ws, close_code::PROTOCOL).await;
                                break;
                            }
                            m.push.frames.fetch_add(1, Ordering::Relaxed);
                            if f.payload.len() < 8 {
                                m.push.rejected.fetch_add(1, Ordering::Relaxed);
                            } else {
                                let tag: [u8; 8] = f.payload[..8].try_into().expect("8 bytes");
                                let raw = f.payload.slice(8..);
                                match record::decode(&raw) {
                                    Ok(rec) => {
                                        let back = (up.caps & frame::CAP_PUSH_GONE != 0)
                                            .then(|| up.tx.clone());
                                        relay.push.dispatch_uplink(
                                            tag,
                                            rec,
                                            raw,
                                            back,
                                            Arc::clone(&relay.metrics),
                                        );
                                    }
                                    Err(_) => {
                                        m.push.rejected.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            }
                        }
                        _ => { close(&mut ws, close_code::PROTOCOL).await; break }
                    }
                }
                Some(Ok(Message::Pong(_))) => t.awaiting_pong = false,
                Some(Ok(Message::Ping(_))) => {}
                Some(Ok(Message::Text(_))) => { close(&mut ws, close_code::PROTOCOL).await; break }
                Some(Ok(Message::Close(_))) | None => break,
                Some(Err(e)) => { close(&mut ws, error_code(&e)).await; break }
            },
            _ = t.ping.tick() => if !t.send_ping(&mut ws).await { break },
            _ = &mut t.pong, if t.awaiting_pong => break,
        }
    }
    relay.drop_uplink(&id, &up);
    tracing::debug!(id = %base64url(&id), "uplink gone");
}

/// NK registration: send msg1 (with 1-byte relay `caps`), verify msg2 (reading optional 1-byte
/// engine `caps`) within 10 s. Returns the new uplink and its outbound queue receiver; `None`
/// after closing the socket.
async fn hello(
    id: &[u8; 32],
    relay_caps: u8,
    ws: &mut WebSocket,
) -> Option<(Arc<Uplink>, mpsc::Receiver<UpOut>)> {
    let mut prologue = Vec::with_capacity(13 + 43);
    prologue.extend_from_slice(PROTOCOL.as_bytes());
    prologue.extend_from_slice(base64url(id).as_bytes());
    let params = NOISE.parse().ok()?;
    let hs = snow::Builder::new(params)
        .remote_public_key(id)
        .and_then(|b| b.prologue(&prologue))
        .and_then(|b| b.build_initiator());
    let mut hs = match hs {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(error = %e, "noise init");
            close(ws, close_code::ERROR).await;
            return None;
        }
    };
    let mut buf = [0u8; 128];
    let n = hs.write_message(&[relay_caps], &mut buf).ok()?;
    ws.send(Message::Binary(frame::encode_uplink(
        frame::HELLO,
        0,
        &buf[..n],
    )))
    .await
    .ok()?;

    let msg2 = match time::timeout(HELLO_TIMEOUT, ws.recv()).await {
        Ok(Some(Ok(Message::Binary(b)))) => b,
        Ok(Some(Ok(Message::Close(_)))) | Ok(None) => return None,
        Ok(Some(Err(e))) => {
            close(ws, error_code(&e)).await;
            return None;
        }
        Ok(Some(Ok(_))) => {
            close(ws, close_code::PROTOCOL).await;
            return None;
        }
        Err(_) => {
            close(ws, close_code::POLICY).await;
            return None;
        }
    };
    let engine_caps = match frame::decode_uplink(&msg2) {
        Some(f) if f.op == frame::HELLO && f.conn == 0 => {
            match hs.read_message(&f.payload, &mut buf) {
                Ok(n) if hs.is_handshake_finished() => Some(if n >= 1 { buf[0] } else { 0 }),
                _ => None,
            }
        }
        _ => None,
    };
    let Some(caps) = engine_caps else {
        close(ws, close_code::POLICY).await;
        return None;
    };
    let (tx, rx) = mpsc::channel(UPLINK_QUEUE);
    let up = Arc::new(Uplink {
        tx,
        conns: DashMap::new(),
        next: AtomicU32::new(1),
        gone: CancellationToken::new(),
        caps,
    });
    Some((up, rx))
}

/// Link-2 prologue (88 bytes, contract §4.1):
/// `b"theuth-link-2" (13B) ‖ ASCII(base64url_nopad(id)) (43B) ‖ SHA-256(mlkem_pub) (32B)`.
fn prologue_v2(id: &[u8; 32], mlkem_pub: &[u8; MLKEM768_PK_LEN]) -> [u8; 88] {
    use sha2::{Digest as _, Sha256};

    let mut out = [0u8; 88];
    let id_b64 = base64url(id);
    debug_assert_eq!(PROTOCOL_V2.len(), 13);
    debug_assert_eq!(id_b64.len(), 43);
    out[..13].copy_from_slice(PROTOCOL_V2.as_bytes());
    out[13..56].copy_from_slice(id_b64.as_bytes());
    out[56..88].copy_from_slice(&Sha256::digest(mlkem_pub));
    out
}

/// RFC 5869 HKDF-SHA256 with 32-byte output (contract §3.2, §4.1).
fn hkdf_sha256_32(salt: &[u8], ikm: &[u8], info: &[u8]) -> zeroize::Zeroizing<[u8; 32]> {
    use hmac::{Hmac, KeyInit as _, Mac as _};
    use sha2::Sha256;
    use zeroize::Zeroizing;

    type HmacSha256 = Hmac<Sha256>;

    let mut extract = HmacSha256::new_from_slice(salt).expect("HMAC accepts any key length");
    extract.update(ikm);
    let prk = Zeroizing::new(extract.finalize().into_bytes());

    let mut expand = HmacSha256::new_from_slice(&prk).expect("HMAC accepts any key length");
    expand.update(info);
    expand.update(&[0x01]);
    let okm = Zeroizing::new(expand.finalize().into_bytes());
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&okm);
    out
}

/// Read one `OP_HELLO` (`conn = 0`) frame before `deadline`; closes the socket on failure.
async fn recv_hello_payload(ws: &mut WebSocket, deadline: time::Instant) -> Option<Bytes> {
    let raw = match time::timeout_at(deadline, ws.recv()).await {
        Ok(Some(Ok(Message::Binary(b)))) => b,
        Ok(Some(Ok(Message::Close(_)))) | Ok(None) => return None,
        Ok(Some(Err(e))) => {
            close(ws, error_code(&e)).await;
            return None;
        }
        Ok(Some(Ok(_))) => {
            close(ws, close_code::PROTOCOL).await;
            return None;
        }
        Err(_) => {
            close(ws, close_code::POLICY).await;
            return None;
        }
    };
    match frame::decode_uplink(&raw) {
        Some(f) if f.op == frame::HELLO && f.conn == 0 => Some(f.payload),
        _ => {
            close(ws, close_code::POLICY).await;
            None
        }
    }
}

/// Link-2 `NKpsk2` registration (design 241, contract §3.3 C, §4.1):
/// read engine pre-HELLO (`0x02 ‖ mlkem_pub[1184]`), encapsulate ML-KEM-768,
/// send `Noise_NKpsk2_25519_AESGCM_SHA256` msg 1 (`ct[1088] ‖ [relay_caps]`),
/// verify msg 2 (reading optional 1-byte engine `caps`) within [`HELLO_TIMEOUT`].
async fn hello_v2(
    id: &[u8; 32],
    relay_caps: u8,
    ws: &mut WebSocket,
) -> Option<(Arc<Uplink>, mpsc::Receiver<UpOut>)> {
    use ml_kem::{Encapsulate as _, EncapsulationKey768};

    let deadline = time::Instant::now() + HELLO_TIMEOUT;
    let pre = recv_hello_payload(ws, deadline).await?;
    if pre.len() != 1 + MLKEM768_PK_LEN || pre[0] != PRE_HELLO_V2 {
        close(ws, close_code::POLICY).await;
        return None;
    }
    let mlkem_pub: &[u8; MLKEM768_PK_LEN] = (&pre[1..]).try_into().expect("checked 1184 bytes");
    let Ok(ek_key) = ml_kem::Key::<EncapsulationKey768>::try_from(mlkem_pub.as_slice()) else {
        close(ws, close_code::POLICY).await;
        return None;
    };
    let Ok(ek) = EncapsulationKey768::new(&ek_key) else {
        close(ws, close_code::POLICY).await;
        return None;
    };

    let (ct, ss) = ek.encapsulate();
    let psk = hkdf_sha256_32(PROTOCOL_V2.as_bytes(), ss.as_slice(), HKDF_INFO_UPLINK);
    let prologue = prologue_v2(id, mlkem_pub);

    let params = NOISE_V2.parse().ok()?;
    let hs = snow::Builder::new(params)
        .remote_public_key(id)
        .and_then(|b| b.prologue(&prologue))
        .and_then(|b| b.psk(2, &psk))
        .and_then(|b| b.build_initiator());
    let mut hs = match hs {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(error = %e, "noise v2 init");
            close(ws, close_code::ERROR).await;
            return None;
        }
    };

    let mut payload1 = [0u8; MLKEM768_CT_LEN + 1];
    payload1[..MLKEM768_CT_LEN].copy_from_slice(ct.as_slice());
    payload1[MLKEM768_CT_LEN] = relay_caps;

    let mut buf = [0u8; V2_NOISE_BUF];
    let n = hs.write_message(&payload1, &mut buf).ok()?;
    ws.send(Message::Binary(frame::encode_uplink(
        frame::HELLO,
        0,
        &buf[..n],
    )))
    .await
    .ok()?;

    let msg2 = recv_hello_payload(ws, deadline).await?;
    let engine_caps = match hs.read_message(&msg2, &mut buf) {
        Ok(n) if hs.is_handshake_finished() => Some(if n >= 1 { buf[0] } else { 0 }),
        _ => None,
    };
    drop(hs);
    let Some(caps) = engine_caps else {
        close(ws, close_code::POLICY).await;
        return None;
    };

    let (tx, rx) = mpsc::channel(UPLINK_QUEUE);
    let up = Arc::new(Uplink {
        tx,
        conns: DashMap::new(),
        next: AtomicU32::new(1),
        gone: CancellationToken::new(),
        caps,
    });
    Some((up, rx))
}

/// Serve one device socket: park until the harness is online, then relay.
pub async fn device(relay: Arc<Relay>, id: [u8; 32], mut ws: WebSocket) {
    let _sockets = Gauge::new(&relay.metrics.sockets);
    let mut t = Timers::new().await;
    loop {
        let Some(up) = parked(&relay, &id, &mut ws, &mut t).await else {
            return;
        };
        if !online(&relay, &id, up, &mut ws, &mut t).await {
            return;
        }
    }
}

/// Wait for a live uplink. `None` when the socket is finished (closed by us or the device).
async fn parked(
    relay: &Relay,
    id: &[u8; 32],
    ws: &mut WebSocket,
    t: &mut Timers,
) -> Option<Arc<Uplink>> {
    let m = &relay.metrics;
    let mut announced = false;
    loop {
        if let Some(up) = relay.live(id) {
            return Some(up);
        }
        // Register interest before the second lookup so a registration
        // between the two cannot be missed.
        let notified = relay.parked_notify(id).notified_owned();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if let Some(up) = relay.live(id) {
            return Some(up);
        }
        if !announced {
            if !send_device(ws, frame::PRESENCE, &[0]).await {
                return None;
            }
            announced = true;
        }
        let _parked = Gauge::new(&m.parked);
        tokio::select! {
            _ = &mut notified => continue,
            _ = relay.shutdown.cancelled() => { close(ws, close_code::AWAY).await; return None }
            msg = ws.recv() => match msg {
                Some(Ok(Message::Binary(b))) => {
                    match frame::decode_device(&b).map(|f| f.op) {
                        Some(frame::DATA) => {
                            m.closed(reason::REFUSED);
                            send_device(ws, frame::CLOSE, &[reason::REFUSED]).await;
                            close(ws, close_code::NORMAL).await;
                        }
                        _ => close(ws, close_code::PROTOCOL).await,
                    }
                    return None;
                }
                Some(Ok(Message::Pong(_))) => t.awaiting_pong = false,
                Some(Ok(Message::Ping(_))) => {}
                Some(Ok(Message::Text(_))) => { close(ws, close_code::PROTOCOL).await; return None }
                Some(Ok(Message::Close(_))) | None => return None,
                Some(Err(e)) => { close(ws, error_code(&e)).await; return None }
            },
            _ = t.ping.tick() => if !t.send_ping(ws).await { return None },
            _ = &mut t.pong, if t.awaiting_pong => return None,
            _ = &mut t.idle => {
                m.closed(reason::IDLE);
                send_device(ws, frame::CLOSE, &[reason::IDLE]).await;
                close(ws, close_code::NORMAL).await;
                return None;
            }
        }
    }
}

/// Own one conn on `up` until it ends. `true` → re-park (harness gone); `false` → socket finished.
async fn online(
    relay: &Relay,
    id: &[u8; 32],
    up: Arc<Uplink>,
    ws: &mut WebSocket,
    t: &mut Timers,
) -> bool {
    let m = &relay.metrics;
    if up.conn_count() >= relay.max_conns {
        m.closed(reason::REFUSED);
        send_device(ws, frame::CLOSE, &[reason::REFUSED]).await;
        close(ws, close_code::NORMAL).await;
        return false;
    }
    let conn = up.alloc();
    let (tx, mut rx) = mpsc::channel(CONN_QUEUE);
    let why = Arc::new(AtomicU8::new(reason::HARNESS_GONE));
    up.conns.insert(
        conn,
        Conn {
            tx,
            reason: why.clone(),
        },
    );
    if up.gone.is_cancelled() {
        up.conns.remove(&conn);
        return true;
    }
    if up.tx.try_send(UpOut::Open(conn)).is_err() {
        up.conns.remove(&conn);
        relay.drop_uplink(id, &up);
        return true;
    }
    if !send_device(ws, frame::PRESENCE, &[1]).await {
        if up.close_conn(conn, reason::NORMAL) {
            let _ = up.tx.try_send(UpOut::Close(conn, reason::NORMAL));
        }
        return false;
    }

    // Some(r): device side ended, harness hears CLOSE r. None: harness side ended (or shutdown).
    let device_ended: Option<u8> = loop {
        tokio::select! {
            _ = relay.shutdown.cancelled() => {
                m.closed(reason::HARNESS_GONE);
                send_device(ws, frame::CLOSE, &[reason::HARNESS_GONE]).await;
                send_device(ws, frame::PRESENCE, &[0]).await;
                close(ws, close_code::AWAY).await;
                break None;
            }
            item = rx.recv() => match item {
                Some(p) => {
                    t.touched();
                    if !send_device(ws, frame::DATA, &p).await { break Some(reason::NORMAL) }
                }
                None => {
                    let r = why.load(Ordering::Acquire);
                    m.closed(r);
                    if !send_device(ws, frame::CLOSE, &[r]).await { return false }
                    // 4: the uplink died; 5: the hub sent HUB_MOVED before it left (69 decision
                    // 6). Either way the device stays parked for the next registration.
                    if reason::reparks(r) { return true }
                    close(ws, close_code::NORMAL).await;
                    break None;
                }
            },
            msg = ws.recv() => match msg {
                Some(Ok(Message::Binary(b))) => {
                    t.touched();
                    match frame::decode_device(&b) {
                        Some(f) if f.op == frame::DATA => {
                            // Full or the uplink task is gone: kill it; the harness reconnects and
                            // this socket re-parks when its conn queue closes with HARNESS_GONE.
                            if up.tx.try_send(UpOut::Data(conn, f.payload)).is_err() {
                                relay.drop_uplink(id, &up);
                            }
                        }
                        _ => { close(ws, close_code::PROTOCOL).await; break Some(reason::NORMAL) }
                    }
                }
                Some(Ok(Message::Pong(_))) => t.awaiting_pong = false,
                Some(Ok(Message::Ping(_))) => {}
                Some(Ok(Message::Text(_))) => { close(ws, close_code::PROTOCOL).await; break Some(reason::NORMAL) }
                Some(Ok(Message::Close(_))) | None => break Some(reason::NORMAL),
                Some(Err(e)) => { close(ws, error_code(&e)).await; break Some(reason::NORMAL) }
            },
            _ = t.ping.tick() => if !t.send_ping(ws).await { break Some(reason::NORMAL) },
            _ = &mut t.pong, if t.awaiting_pong => break Some(reason::NORMAL),
            _ = &mut t.idle => {
                m.closed(reason::IDLE);
                send_device(ws, frame::CLOSE, &[reason::IDLE]).await;
                close(ws, close_code::NORMAL).await;
                break Some(reason::IDLE);
            }
        }
    };
    if let Some(r) = device_ended
        && up.close_conn(conn, r)
    {
        let _ = up.tx.try_send(UpOut::Close(conn, r));
    }
    false
}

/// base64url without padding.
pub fn base64url(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::net::SocketAddr;

    use axum::http::HeaderValue;
    use futures::{SinkExt, StreamExt};
    use ml_kem::{Decapsulate as _, Kem as _, KeyExport as _, MlKem768};
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    use crate::push::{Push, PushConfig};
    use crate::{App, build_router};

    type Ws = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    async fn spawn_test_relay(with_push_cap: bool) -> (SocketAddr, Arc<Relay>) {
        let push = if with_push_cap {
            let cfg = PushConfig {
                push_upstream: "http://127.0.0.1:1".into(),
                ..Default::default()
            };
            Arc::new(Push::from_config(cfg).expect("valid push config"))
        } else {
            Arc::new(Push::disabled())
        };
        let relay = Arc::new(Relay::with_push(64, push));
        let app = App {
            relay: relay.clone(),
            web: None,
            oauth: Arc::new(crate::oauth_do::DoOauth::new(None)),
            claims: Arc::default(),
            widgets: Arc::default(),
            proxy_hops: 0,
            tls: false,
        };
        let router = build_router(app);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        (addr, relay)
    }

    async fn ws_connect(url: &str, protocols: &str) -> (Ws, Option<String>) {
        let mut req = url.into_client_request().unwrap();
        req.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_str(protocols).unwrap(),
        );
        let (ws, resp) = tokio_tungstenite::connect_async(req).await.unwrap();
        let selected = resp
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        (ws, selected)
    }

    fn gen_x25519() -> (snow::Keypair, [u8; 32], String) {
        let kp = snow::Builder::new(NOISE.parse().unwrap())
            .generate_keypair()
            .unwrap();
        let id: [u8; 32] = kp.public.as_slice().try_into().unwrap();
        let b64 = base64url(&id);
        (kp, id, b64)
    }

    async fn wait_registered(relay: &Relay, id: &[u8; 32]) -> Arc<Uplink> {
        let deadline = time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(u) = relay.live(id) {
                return u;
            }
            assert!(
                time::Instant::now() < deadline,
                "uplink did not register in time"
            );
            time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn expect_policy_close(ws: &mut Ws) {
        let next = time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("relay did not close in time");
        match next {
            Some(Ok(WsMessage::Close(Some(cf)))) => {
                assert_eq!(cf.code, CloseCode::Policy, "expected 1008 Policy close");
            }
            other => panic!("expected Policy close frame, got {other:?}"),
        }
    }

    #[test]
    fn hkdf_sha256_32_matches_rfc5869_vector() {
        // RFC 5869 Appendix A.1 (Test Case 1): SHA-256, first 32 bytes of OKM.
        let ikm = [0x0bu8; 22];
        let salt: [u8; 13] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c,
        ];
        let info: [u8; 10] = [0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9];
        let okm = hkdf_sha256_32(&salt, &ikm, &info);
        assert_eq!(
            hex::encode(okm),
            "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf"
        );
    }

    #[test]
    fn prologue_v2_layout_matches_contract() {
        use sha2::{Digest as _, Sha256};

        let id = [0x42u8; 32];
        let mlkem_pub = [0x7au8; MLKEM768_PK_LEN];
        let p = prologue_v2(&id, &mlkem_pub);
        assert_eq!(p.len(), 88);
        assert_eq!(&p[..13], b"theuth-link-2");
        assert_eq!(&p[13..56], base64url(&id).as_bytes());
        assert_eq!(&p[56..88], Sha256::digest(mlkem_pub).as_slice());
    }

    #[test]
    fn link2_vectors_fixture_agrees_with_relay() {
        use ml_kem::{B32, EncapsulationKey768};

        const FIXTURE: &str = include_str!("../../link/tests/fixtures/link2_vectors.json");
        let v: serde_json::Value = serde_json::from_str(FIXTURE).expect("valid fixture JSON");

        assert_eq!(v["protocol_v2"].as_str(), Some(PROTOCOL_V2));

        let resp_x25519_pub: [u8; 32] = hex::decode(v["resp_x25519_pub"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(base64url(&resp_x25519_pub), v["resp_id"].as_str().unwrap());

        let resp_mlkem_pub: [u8; MLKEM768_PK_LEN] =
            hex::decode(v["resp_mlkem_pub"].as_str().unwrap())
                .unwrap()
                .try_into()
                .unwrap();
        let ek_key = ml_kem::Key::<EncapsulationKey768>::try_from(resp_mlkem_pub.as_slice())
            .expect("valid key length");
        let ek = EncapsulationKey768::new(&ek_key).expect("valid ML-KEM-768 pubkey");

        let m_bytes: [u8; 32] = hex::decode(v["m"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let m_arr: B32 = m_bytes.into();
        let (ct, ss) = ek.encapsulate_deterministic(&m_arr);
        assert_eq!(hex::encode(ct.as_slice()), v["ct"].as_str().unwrap());
        assert_eq!(hex::encode(ss.as_slice()), v["mlkem_ss"].as_str().unwrap());

        let pro = prologue_v2(&resp_x25519_pub, &resp_mlkem_pub);
        assert_eq!(hex::encode(pro), v["prologue_v2"].as_str().unwrap());

        let uplink_psk = hkdf_sha256_32(PROTOCOL_V2.as_bytes(), ss.as_slice(), HKDF_INFO_UPLINK);
        assert_eq!(
            hex::encode(uplink_psk),
            v["handshake_psk_uplink"].as_str().unwrap()
        );
    }

    /// Complete an in-process engine-side `Noise_NKpsk2` responder handshake against the relay.
    async fn engine_v2_handshake(
        ws: &mut Ws,
        x25519_priv: &[u8],
        id: &[u8; 32],
        engine_caps_payload: &[u8],
        tamper_ct: bool,
    ) -> Result<u8, ()> {
        let (dk, ek) = MlKem768::generate_keypair();
        let ek_bytes = ek.to_bytes();
        let mlkem_pub: [u8; MLKEM768_PK_LEN] = ek_bytes.as_slice().try_into().unwrap();

        // 1. Send pre-HELLO: 0x02 ‖ mlkem_pub[1184]
        let mut pre = Vec::with_capacity(1 + MLKEM768_PK_LEN);
        pre.push(PRE_HELLO_V2);
        pre.extend_from_slice(&mlkem_pub);
        ws.send(WsMessage::Binary(frame::encode_uplink(
            frame::HELLO,
            0,
            &pre,
        )))
        .await
        .unwrap();

        // 2. Receive NKpsk2 msg 1 (OP_HELLO, conn = 0)
        let Some(Ok(WsMessage::Binary(raw1))) = ws.next().await else {
            return Err(());
        };
        let f1 = frame::decode_uplink(&raw1).unwrap();
        assert_eq!((f1.op, f1.conn), (frame::HELLO, 0));
        // 32(e) + 1089(ct || relay_caps) + 16(tag) = 1137 bytes
        assert_eq!(f1.payload.len(), 1137);

        // 3. Engine-side Noise_NKpsk2 responder
        let prologue = prologue_v2(id, &mlkem_pub);
        let mut hs = snow::Builder::new(NOISE_V2.parse().unwrap())
            .local_private_key(x25519_priv)
            .unwrap()
            .prologue(&prologue)
            .unwrap()
            .build_responder()
            .unwrap();

        let mut buf = [0u8; V2_NOISE_BUF];
        let n1 = hs.read_message(&f1.payload, &mut buf).map_err(|_| ())?;
        assert_eq!(n1, MLKEM768_CT_LEN + 1);
        let mut ct_bytes = [0u8; MLKEM768_CT_LEN];
        ct_bytes.copy_from_slice(&buf[..MLKEM768_CT_LEN]);
        let relay_caps = buf[MLKEM768_CT_LEN];

        if tamper_ct {
            ct_bytes[0] ^= 0x01;
        }
        let ss = dk.decapsulate_slice(&ct_bytes).unwrap();
        let psk = hkdf_sha256_32(PROTOCOL_V2.as_bytes(), ss.as_slice(), HKDF_INFO_UPLINK);
        hs.set_psk(2, psk.as_slice()).unwrap();

        let n2 = hs.write_message(engine_caps_payload, &mut buf).unwrap();
        assert!(hs.is_handshake_finished());
        ws.send(WsMessage::Binary(frame::encode_uplink(
            frame::HELLO,
            0,
            &buf[..n2],
        )))
        .await
        .unwrap();

        Ok(relay_caps)
    }

    #[tokio::test]
    async fn v2_uplink_nkpsk2_handshake_caps_and_device_relay() {
        let (addr, relay) = spawn_test_relay(true).await;
        let (kp, id, id_b64) = gen_x25519();

        // Offer [theuth-link-2, theuth-link-1] -> server must select theuth-link-2
        let (mut up_ws, selected) = ws_connect(
            &format!("ws://{addr}/h/{id_b64}?role=harness"),
            "theuth-link-2, theuth-link-1",
        )
        .await;
        assert_eq!(selected.as_deref(), Some(PROTOCOL_V2));

        let relay_caps =
            engine_v2_handshake(&mut up_ws, &kp.private, &id, &[frame::CAP_PUSH_GONE], false)
                .await
                .expect("v2 handshake should succeed");
        assert_eq!(relay_caps, frame::CAP_PUSH);

        let up = wait_registered(&relay, &id).await;
        assert_eq!(up.caps, frame::CAP_PUSH_GONE);

        // Device socket offering [theuth-link-2, theuth-link-1] also negotiates theuth-link-2
        // and exchanges opaque OP_DATA frames through the v2-registered uplink.
        let (mut dev_ws, dev_selected) = ws_connect(
            &format!("ws://{addr}/h/{id_b64}"),
            "theuth-link-2, theuth-link-1",
        )
        .await;
        assert_eq!(dev_selected.as_deref(), Some(PROTOCOL_V2));

        // Device gets PRESENCE(1); uplink gets OPEN(conn)
        let Some(Ok(WsMessage::Binary(pres))) = dev_ws.next().await else {
            panic!("expected PRESENCE");
        };
        let pf = frame::decode_device(&pres).unwrap();
        assert_eq!((pf.op, &pf.payload[..]), (frame::PRESENCE, &[1u8][..]));

        let Some(Ok(WsMessage::Binary(open_raw))) = up_ws.next().await else {
            panic!("expected OPEN");
        };
        let of = frame::decode_uplink(&open_raw).unwrap();
        assert_eq!(of.op, frame::OPEN);
        let conn = of.conn;

        // Device -> uplink -> device opaque DATA roundtrip (v2 IKpsk2 msg1 size: 1185B)
        let opaque = vec![0xab; 1185];
        dev_ws
            .send(WsMessage::Binary(frame::encode_device(
                frame::DATA,
                &opaque,
            )))
            .await
            .unwrap();
        let Some(Ok(WsMessage::Binary(up_data))) = up_ws.next().await else {
            panic!("expected DATA on uplink");
        };
        let df = frame::decode_uplink(&up_data).unwrap();
        assert_eq!(
            (df.op, df.conn, &df.payload[..]),
            (frame::DATA, conn, &opaque[..])
        );

        up_ws
            .send(WsMessage::Binary(frame::encode_uplink(
                frame::DATA,
                conn,
                b"reply",
            )))
            .await
            .unwrap();
        let Some(Ok(WsMessage::Binary(dev_data))) = dev_ws.next().await else {
            panic!("expected DATA on device");
        };
        let rf = frame::decode_device(&dev_data).unwrap();
        assert_eq!((rf.op, &rf.payload[..]), (frame::DATA, &b"reply"[..]));

        // Also check push-disabled relay advertises 0 and empty engine caps defaults to 0.
        let (addr2, relay2) = spawn_test_relay(false).await;
        let (kp2, id2, id2_b64) = gen_x25519();
        let (mut up_ws2, sel2) = ws_connect(
            &format!("ws://{addr2}/h/{id2_b64}?role=harness"),
            PROTOCOL_V2,
        )
        .await;
        assert_eq!(sel2.as_deref(), Some(PROTOCOL_V2));
        let relay_caps2 = engine_v2_handshake(&mut up_ws2, &kp2.private, &id2, &[], false)
            .await
            .unwrap();
        assert_eq!(relay_caps2, 0);
        let up2 = wait_registered(&relay2, &id2).await;
        assert_eq!(up2.caps, 0);
    }

    #[tokio::test]
    async fn v1_uplink_fallback_and_unknown_subprotocol_rejected() {
        let (addr, relay) = spawn_test_relay(true).await;
        let (kp, id, id_b64) = gen_x25519();

        // Client offering ONLY theuth-link-1 still completes classical NK.
        let (mut ws, selected) =
            ws_connect(&format!("ws://{addr}/h/{id_b64}?role=harness"), PROTOCOL).await;
        assert_eq!(selected.as_deref(), Some(PROTOCOL));

        let mut prologue = PROTOCOL.as_bytes().to_vec();
        prologue.extend_from_slice(id_b64.as_bytes());
        let mut hs = snow::Builder::new(NOISE.parse().unwrap())
            .local_private_key(&kp.private)
            .unwrap()
            .prologue(&prologue)
            .unwrap()
            .build_responder()
            .unwrap();

        let Some(Ok(WsMessage::Binary(msg1))) = ws.next().await else {
            panic!("expected link-1 HELLO msg1");
        };
        let f1 = frame::decode_uplink(&msg1).unwrap();
        assert_eq!((f1.op, f1.conn), (frame::HELLO, 0));
        let mut buf = [0u8; 128];
        let n1 = hs.read_message(&f1.payload, &mut buf).unwrap();
        assert_eq!(n1, 1);
        assert_eq!(buf[0], frame::CAP_PUSH);

        let n2 = hs.write_message(&[frame::CAP_PUSH_GONE], &mut buf).unwrap();
        ws.send(WsMessage::Binary(frame::encode_uplink(
            frame::HELLO,
            0,
            &buf[..n2],
        )))
        .await
        .unwrap();

        let up = wait_registered(&relay, &id).await;
        assert_eq!(up.caps, frame::CAP_PUSH_GONE);

        // Device offering only theuth-link-1 also succeeds.
        let (_dev_ws, dev_sel) = ws_connect(&format!("ws://{addr}/h/{id_b64}"), PROTOCOL).await;
        assert_eq!(dev_sel.as_deref(), Some(PROTOCOL));

        // Unknown subprotocol is rejected with HTTP 400.
        let mut bad_req = format!("ws://{addr}/h/{id_b64}?role=harness")
            .into_client_request()
            .unwrap();
        bad_req.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static("theuth-link-99"),
        );
        let err = tokio_tungstenite::connect_async(bad_req)
            .await
            .expect_err("unknown subprotocol must fail upgrade");
        match err {
            tokio_tungstenite::tungstenite::Error::Http(resp) => {
                assert_eq!(resp.status(), axum::http::StatusCode::BAD_REQUEST);
            }
            other => panic!("expected HTTP 400 error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn v2_tampered_ct_fails_handshake_and_does_not_register() {
        let (addr, relay) = spawn_test_relay(false).await;
        let (kp, id, id_b64) = gen_x25519();

        let (mut ws, selected) = ws_connect(
            &format!("ws://{addr}/h/{id_b64}?role=harness"),
            "theuth-link-2, theuth-link-1",
        )
        .await;
        assert_eq!(selected.as_deref(), Some(PROTOCOL_V2));

        let _ = engine_v2_handshake(&mut ws, &kp.private, &id, &[frame::CAP_PUSH_GONE], true)
            .await
            .expect("responder still emits msg2 under implicit-rejection ss");

        // Relay must reject msg2 AEAD tag with Policy (1008) and never register the uplink.
        expect_policy_close(&mut ws).await;
        assert!(relay.live(&id).is_none());
    }

    #[tokio::test]
    async fn v2_malformed_pre_hello_rejected() {
        let (addr, relay) = spawn_test_relay(false).await;
        let (_, ek) = MlKem768::generate_keypair();
        let valid_pk = ek.to_bytes();

        let cases: Vec<(&str, u8, u32, Vec<u8>)> = vec![
            ("empty payload", frame::HELLO, 0, vec![]),
            ("version byte only", frame::HELLO, 0, vec![PRE_HELLO_V2]),
            ("undersize (1183B key)", frame::HELLO, 0, {
                let mut v = vec![PRE_HELLO_V2];
                v.extend_from_slice(&valid_pk.as_slice()[..MLKEM768_PK_LEN - 1]);
                v
            }),
            ("oversize (1185B key)", frame::HELLO, 0, {
                let mut v = vec![PRE_HELLO_V2];
                v.extend_from_slice(valid_pk.as_slice());
                v.push(0x00);
                v
            }),
            ("wrong version 0x01", frame::HELLO, 0, {
                let mut v = vec![0x01];
                v.extend_from_slice(valid_pk.as_slice());
                v
            }),
            ("invalid mlkem coefficients (all 0xff)", frame::HELLO, 0, {
                let mut v = vec![PRE_HELLO_V2];
                v.extend_from_slice(&[0xffu8; MLKEM768_PK_LEN]);
                v
            }),
            ("wrong opcode OP_DATA", frame::DATA, 0, {
                let mut v = vec![PRE_HELLO_V2];
                v.extend_from_slice(valid_pk.as_slice());
                v
            }),
            ("non-zero conn", frame::HELLO, 1, {
                let mut v = vec![PRE_HELLO_V2];
                v.extend_from_slice(valid_pk.as_slice());
                v
            }),
        ];

        for (label, op, conn, payload) in cases {
            let (_kp, id, id_b64) = gen_x25519();
            let (mut ws, selected) =
                ws_connect(&format!("ws://{addr}/h/{id_b64}?role=harness"), PROTOCOL_V2).await;
            assert_eq!(selected.as_deref(), Some(PROTOCOL_V2), "{label}");

            ws.send(WsMessage::Binary(frame::encode_uplink(op, conn, &payload)))
                .await
                .unwrap();
            expect_policy_close(&mut ws).await;
            assert!(
                relay.live(&id).is_none(),
                "case `{label}` must not register"
            );
        }
    }

    #[tokio::test]
    async fn v2_wrong_x25519_key_rejected() {
        let (addr, relay) = spawn_test_relay(false).await;
        let (_kp_url, id_url, id_b64) = gen_x25519();
        let (kp_wrong, _, _) = gen_x25519();

        let (mut ws, _) =
            ws_connect(&format!("ws://{addr}/h/{id_b64}?role=harness"), PROTOCOL_V2).await;
        // Responder with wrong X25519 private key fails to decrypt msg1.
        let res = engine_v2_handshake(&mut ws, &kp_wrong.private, &id_url, &[], false).await;
        assert!(res.is_err());
        // Sending garbage msg2 causes relay to reject with Policy and not register.
        ws.send(WsMessage::Binary(frame::encode_uplink(
            frame::HELLO,
            0,
            &[0u8; 49],
        )))
        .await
        .unwrap();
        expect_policy_close(&mut ws).await;
        assert!(relay.live(&id_url).is_none());
    }

    #[tokio::test]
    async fn v3_subprotocol_negotiation_and_5279b_opaque_frame_forwarding() {
        let (addr, relay) = spawn_test_relay(true).await;
        let (kp, id, id_b64) = gen_x25519();

        // Offer [theuth-link-3, theuth-link-2, theuth-link-1] -> server selects theuth-link-3
        // and runs existing NKpsk2 hello_v2 on the uplink.
        let (mut up_ws, selected) = ws_connect(
            &format!("ws://{addr}/h/{id_b64}?role=harness"),
            "theuth-link-3, theuth-link-2, theuth-link-1",
        )
        .await;
        assert_eq!(selected.as_deref(), Some(PROTOCOL_V3));

        let relay_caps =
            engine_v2_handshake(&mut up_ws, &kp.private, &id, &[frame::CAP_PUSH_GONE], false)
                .await
                .expect("v3 uplink NKpsk2 handshake should succeed");
        assert_eq!(relay_caps, frame::CAP_PUSH);

        let up = wait_registered(&relay, &id).await;
        assert_eq!(up.caps, frame::CAP_PUSH_GONE);

        // Device socket offering [theuth-link-3, theuth-link-2, theuth-link-1] negotiates v3.
        let (mut dev_ws, dev_selected) = ws_connect(
            &format!("ws://{addr}/h/{id_b64}"),
            "theuth-link-3, theuth-link-2, theuth-link-1",
        )
        .await;
        assert_eq!(dev_selected.as_deref(), Some(PROTOCOL_V3));

        let Some(Ok(WsMessage::Binary(pres))) = dev_ws.next().await else {
            panic!("expected PRESENCE");
        };
        let pf = frame::decode_device(&pres).unwrap();
        assert_eq!((pf.op, &pf.payload[..]), (frame::PRESENCE, &[1u8][..]));

        let Some(Ok(WsMessage::Binary(open_raw))) = up_ws.next().await else {
            panic!("expected OPEN");
        };
        let of = frame::decode_uplink(&open_raw).unwrap();
        assert_eq!(of.op, frame::OPEN);
        let conn = of.conn;

        // Forward a 5,279-byte frame (EngineAuth/DeviceAuth PK_PRESENT=1 encrypted size) both ways.
        let dev_auth: Vec<u8> = (0..5279).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
        dev_ws
            .send(WsMessage::Binary(frame::encode_device(
                frame::DATA,
                &dev_auth,
            )))
            .await
            .unwrap();
        let Some(Ok(WsMessage::Binary(up_data))) = up_ws.next().await else {
            panic!("expected 5279B DATA on uplink");
        };
        let df = frame::decode_uplink(&up_data).unwrap();
        assert_eq!(
            (df.op, df.conn, &df.payload[..]),
            (frame::DATA, conn, &dev_auth[..])
        );

        let eng_auth: Vec<u8> = (0..5279).map(|i| ((i * 17 + 3) & 0xff) as u8).collect();
        up_ws
            .send(WsMessage::Binary(frame::encode_uplink(
                frame::DATA,
                conn,
                &eng_auth,
            )))
            .await
            .unwrap();
        let Some(Ok(WsMessage::Binary(dev_data))) = dev_ws.next().await else {
            panic!("expected 5279B DATA on device");
        };
        let rf = frame::decode_device(&dev_data).unwrap();
        assert_eq!((rf.op, &rf.payload[..]), (frame::DATA, &eng_auth[..]));
    }
}
