//! Sync over the mesh (67 §5.1): on every connected peer a `theuth/records/2`
//! (or legacy `theuth/records/1`) stream carries length-delimited frames
//! (`tokio_util` `LengthDelimitedCodec`), each one tag byte + payload:
//!
//! - `0` ([`TAG_HELLO`]) = [`Hello`] with the sender's origin and version vector
//! - `1` ([`TAG_BATCH`]) = a [`ChangeBatch`] (live fan-out, and `records/1` catch-up)
//! - `2` ([`TAG_NEG_MSG`]) = Negentropy reconciliation message (`records/2` only)
//! - `3` ([`TAG_NEED_IDS`]) = initiator's requested item IDs (`records/2` only)
//! - `4` ([`TAG_REPAIR`]) = chunked repair changes (`records/2` only)
//! - `5` ([`TAG_REPAIR_DONE`]) = end of repair phase (`records/2` only)
//!
//! On `theuth/records/2`, both sides exchange `Hello`, run Negentropy
//! range-based set reconciliation once per connection over `(col_clock +
//! tombstone)`, exchange chunked repair changes (`apply_repair`, no
//! whole-state snapshot path), and then enter live mode where new local and
//! relayed batches fan out deduplicated by peer version vectors.
//!
//! Mixed-version meshes: dialers try `theuth/records/2` first and immediately
//! fall back to `theuth/records/1` when opening or the pre-Hello handshake
//! fails; acceptors serve both ALPNs.
//!
//! Both ends dial on `Connected`, so a pair may race two streams; `claim_stream`
//! deterministically keeps the canonical direction (lower `origin` dials,
//! higher accepts). Errors end the stream; the dialer backs off 1 s → 60 s and
//! reconnects. A lagging feed receiver is treated as an error for the same
//! reason. Local writes never wait on a stream: capture publishes to a
//! broadcast channel and moves on.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures::{SinkExt as _, StreamExt as _};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio_util::codec::{Framed, LengthDelimitedCodec};

use crate::engine::Engine;
use crate::reconcile;
use crate::types::{ByteStream, Change, ChangeBatch, PeerEvent, PeerId, Transport};
use crate::{ALPN_RECORDS, ALPN_RECORDS2};

const TAG_HELLO: u8 = 0;
const TAG_BATCH: u8 = 1;
pub(crate) const TAG_NEG_MSG: u8 = 2;
pub(crate) const TAG_NEED_IDS: u8 = 3;
pub(crate) const TAG_REPAIR: u8 = 4;
pub(crate) const TAG_REPAIR_DONE: u8 = 5;

pub(crate) const PROTO_RECORDS1: u8 = 1;
pub(crate) const PROTO_RECORDS2: u8 = 2;

const MAX_FRAME: usize = 64 * 1024 * 1024;
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// Minimum healthy stream lifetime before reconnect backoff resets to [`BACKOFF_MIN`].
const MIN_HEALTHY_CONN: Duration = Duration::from_secs(10);
/// Flush batched catch-up frames every N batches (and at catch-up end).
const CATCHUP_FLUSH_EVERY: usize = 32;

/// One active stream registered for a remote replica origin.
pub(crate) struct ActiveStream {
    epoch: u64,
    link: PeerId,
    is_dialer: bool,
    protocol: u8,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    repair_tx: Option<tokio::sync::mpsc::UnboundedSender<Vec<Change>>>,
}

impl ActiveStream {
    pub(crate) fn is_records2(&self) -> bool {
        self.protocol == PROTO_RECORDS2
    }

    pub(crate) fn send_repair(&self, changes: Vec<Change>) {
        if let Some(tx) = &self.repair_tx {
            let _ = tx.send(changes);
        }
    }
}

struct ClaimedStream {
    _guard: StreamGuard,
    cancel_rx: tokio::sync::oneshot::Receiver<()>,
    repair_rx: Option<tokio::sync::mpsc::UnboundedReceiver<Vec<Change>>>,
    learned_at: u64,
}

struct StreamGuard {
    engine: Arc<Engine>,
    remote: PeerId,
    epoch: u64,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let mut map = self.engine.active_streams.lock();
        if map.get(&self.remote).is_some_and(|s| s.epoch == self.epoch) {
            map.remove(&self.remote);
            drop(map);
            self.engine.stream_closed.notify_waiters();
        }
    }
}

fn jittered(base: Duration) -> Duration {
    let ms = base.as_millis() as i64;
    let permille = (uuid::Uuid::new_v4().as_u128() % 401) as i64 - 200; // -20%..=+20%
    Duration::from_millis((ms + ms * permille / 1000).max(1) as u64)
}

/// 182 M2a: peers this process has caught up with — every batch their
/// `Hello` said they held has landed here (or `records/2` reconciliation
/// completed).
static CAUGHT_UP: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);

/// 182 M2a: this process holds everything `peer` held when one of its
/// streams opened (its first sync since the start is complete) — and no
/// change it received waits parked for a table whose plugin has not attached
/// yet (those land at `attach`).
pub fn caught_up_with(peer: &str) -> bool {
    CAUGHT_UP.lock().contains(peer) && AWAITING.lock().is_empty() && SETTLING.lock().is_empty()
}

/// 254 P5: tables attached with [`crate::Engine::attach_deferred`] whose reconciliation has not
/// finished: their remote changes still park. Unlike [`AWAITING`], not drained by [`plugins_started`].
static SETTLING: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);

/// `tables` are attached and their reconciliation runs in the background.
pub(crate) fn settling(tables: &[String]) {
    SETTLING.lock().extend(tables.iter().cloned());
}

/// A deferred attach of `tables` failed before it registered them.
pub(crate) fn settle_failed(tables: &[String]) {
    let mut settling = SETTLING.lock();
    for t in tables {
        settling.remove(t);
    }
}

/// 182: tables with changes parked before their plugin attached; emptied by
/// each `attach` and, for tables no plugin here attaches, by [`plugins_started`].
static AWAITING: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);

/// Every plugin has started: later parks for an unattached table are not awaited.
static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A change of `table` parked before its plugin attached.
pub(crate) fn await_attach(table: &str) {
    if !STARTED.load(std::sync::atomic::Ordering::Relaxed) {
        AWAITING.lock().insert(table.to_owned());
    }
}

/// `tables` attached; their parked changes were retried.
pub(crate) fn attached(tables: &[&str]) {
    let mut awaiting = AWAITING.lock();
    let mut settling = SETTLING.lock();
    for t in tables {
        awaiting.remove(*t);
        settling.remove(*t);
    }
}

/// The engine started every plugin: a table still unattached has no plugin
/// here — its parked changes wait out the TTL and no longer hold the first sync.
pub fn plugins_started() {
    STARTED.store(true, std::sync::atomic::Ordering::Relaxed);
    let left: Vec<String> = AWAITING.lock().drain().collect();
    if !left.is_empty() {
        tracing::info!("replica: no plugin here attaches {left:?}; their changes stay parked");
    }
}

/// Note `remote` caught up once our version vector covers what its `Hello`
/// announced (our own origin aside). `true` once it has.
async fn note_caught_up(
    engine: &Engine,
    remote: &PeerId,
    wanted: &HashMap<PeerId, u64>,
) -> anyhow::Result<bool> {
    let have = engine.store.version_vector().await?;
    let done = wanted
        .iter()
        .all(|(o, s)| *o == engine.origin || have.get(o).copied().unwrap_or(0) >= *s);
    if done && CAUGHT_UP.lock().insert(remote.0.clone()) {
        tracing::info!("replica: caught up with {remote}");
    }
    Ok(done)
}

/// Note `link` caught up after `theuth/records/2` reconciliation finishes.
fn note_reconcile_caught_up(link: &PeerId) {
    if CAUGHT_UP.lock().insert(link.0.clone()) {
        tracing::info!("replica: caught up with {link} (reconciled)");
    }
}

/// First frame each way.
#[derive(Serialize, Deserialize)]
struct Hello {
    origin: PeerId,
    version_vector: HashMap<PeerId, u64>,
}

/// Distinguishes a pre-Hello failure on `theuth/records/2` (which triggers
/// immediate fallback to `theuth/records/1`) from a post-Hello stream error.
pub(crate) enum StreamV2Error {
    BeforeHello(anyhow::Error),
    Other(anyhow::Error),
}

impl From<anyhow::Error> for StreamV2Error {
    fn from(e: anyhow::Error) -> Self {
        Self::Other(e)
    }
}

impl Engine {
    /// Start syncing over `transport`: accept both `theuth/records/2` and
    /// `theuth/records/1` streams, dial every connected peer now and on each
    /// `Connected` (trying `records/2` first and falling back to `records/1`).
    pub fn register_transport(self: &Arc<Self>, transport: Arc<dyn Transport>) {
        *self.transport.lock() = Some(transport.clone());
        self.set_mesh_engine();

        // Accept `theuth/records/2` (range-based set reconciliation).
        let engine = self.clone();
        let t = transport.clone();
        tokio::spawn(async move {
            loop {
                match t.accept(ALPN_RECORDS2).await {
                    Ok((peer, stream)) => {
                        let engine = engine.clone();
                        tokio::spawn(async move {
                            match run_stream_v2(&engine, stream, &peer, false).await {
                                Ok(()) => {}
                                Err(StreamV2Error::BeforeHello(e)) => {
                                    tracing::debug!(
                                        "replica: records/2 stream from {peer} closed before hello: {e:#}"
                                    );
                                }
                                Err(StreamV2Error::Other(e)) => {
                                    tracing::warn!(
                                        "replica: records/2 stream from {peer} ended: {e:#}"
                                    );
                                }
                            }
                        });
                    }
                    Err(e) => {
                        tracing::warn!("replica: accept records/2: {e:#}");
                        tokio::time::sleep(BACKOFF_MIN).await;
                    }
                }
            }
        });

        // Accept `theuth/records/1` (mixed-version compatibility).
        let engine = self.clone();
        let t = transport.clone();
        tokio::spawn(async move {
            loop {
                match t.accept(ALPN_RECORDS).await {
                    Ok((peer, stream)) => {
                        let engine = engine.clone();
                        tokio::spawn(async move {
                            if let Err(e) = run_stream_v1(&engine, stream, &peer, false).await {
                                tracing::warn!("replica: stream from {peer} ended: {e:#}");
                            }
                        });
                    }
                    Err(e) => {
                        tracing::warn!("replica: accept: {e:#}");
                        tokio::time::sleep(BACKOFF_MIN).await;
                    }
                }
            }
        });

        let engine = self.clone();
        tokio::spawn(async move {
            let mut events = transport.subscribe();
            let mut dialers: HashMap<PeerId, tokio::task::JoinHandle<()>> = HashMap::new();
            let ensure = |dialers: &mut HashMap<PeerId, tokio::task::JoinHandle<()>>,
                          peer: PeerId| {
                if dialers.get(&peer).is_some_and(|h| !h.is_finished()) {
                    return;
                }
                let (engine, t) = (engine.clone(), transport.clone());
                let p = peer.clone();
                dialers.insert(peer, tokio::spawn(async move { dial(engine, t, p).await }));
            };
            for p in transport.peers() {
                ensure(&mut dialers, p);
            }
            loop {
                match events.recv().await {
                    Ok(PeerEvent::Connected(p)) => ensure(&mut dialers, p),
                    Ok(PeerEvent::Disconnected(p)) => {
                        if let Some(h) = dialers.remove(&p) {
                            h.abort();
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        for p in transport.peers() {
                            ensure(&mut dialers, p);
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    /// `true` once per (remote, batch): records that `remote` holds it.
    pub(crate) fn mark_sent(&self, remote: &PeerId, batch: &ChangeBatch) -> bool {
        let now = crate::engine::now_ms();
        let mut vv = self.remote_vv.lock();
        let peer = vv.entry(remote.clone()).or_default();
        peer.last_seen_ms = peer.last_seen_ms.max(now);
        let held = peer.vv.entry(batch.origin.clone()).or_insert(0);
        if batch.seq > *held {
            *held = batch.seq;
            true
        } else {
            false
        }
    }

    /// Advance `remote`'s known version vector with `covered` (used after
    /// `records/2` reconciliation finishes so pruning and live dedupe know
    /// `remote` has our state as of `Hello`).
    fn merge_remote_vv(&self, remote: &PeerId, covered: &HashMap<PeerId, u64>) {
        let now = crate::engine::now_ms();
        let mut vv = self.remote_vv.lock();
        let peer = vv.entry(remote.clone()).or_default();
        peer.last_seen_ms = peer.last_seen_ms.max(now);
        for (origin, &seq) in covered {
            let held = peer.vv.entry(origin.clone()).or_insert(0);
            if seq > *held {
                *held = seq;
            }
        }
    }

    /// A `Hello` is authoritative about what `remote` holds: replace, never
    /// merge, so an over-estimate from a failed send cannot starve the peer.
    #[cfg(test)]
    pub(crate) fn learn(&self, remote: &PeerId, theirs: &HashMap<PeerId, u64>) {
        self.learn_at(remote, theirs, crate::engine::now_ms());
    }

    /// [`Self::learn`] with an explicit `last_seen_ms` (for boot reload and tests).
    /// Preserves any previously recorded highest protocol version for `remote`.
    pub(crate) fn learn_at(
        &self,
        remote: &PeerId,
        theirs: &HashMap<PeerId, u64>,
        last_seen_ms: u64,
    ) {
        let mut rv = self.remote_vv.lock();
        let prev_proto = rv.get(remote).map_or(0, |rp| rp.protocol);
        rv.insert(
            remote.clone(),
            crate::engine::RemotePeer {
                vv: theirs.clone(),
                last_seen_ms,
                protocol: prev_proto,
            },
        );
    }

    /// Record `protocol` as at least the highest negotiated protocol for `remote`.
    pub(crate) fn note_peer_protocol(&self, remote: &PeerId, protocol: u8) {
        let mut rv = self.remote_vv.lock();
        let entry = rv.entry(remote.clone()).or_default();
        entry.protocol = entry.protocol.max(protocol);
    }

    /// True while an active sync stream is already open on transport peer `link`.
    fn has_active_link(&self, link: &PeerId) -> bool {
        self.active_streams.lock().values().any(|s| &s.link == link)
    }

    /// Claim the single active sync stream slot for `remote`, resolving simultaneous dual-dials
    /// deterministically (lower `origin` dials; higher accepts) so a duplicate stream never
    /// overwrites `remote_vv`. Returns `None` when an already-canonical stream holds the slot.
    fn claim_stream(
        self: &Arc<Self>,
        remote: &PeerId,
        link: &PeerId,
        is_dialer: bool,
        theirs_vv: &HashMap<PeerId, u64>,
        protocol: u8,
    ) -> Option<ClaimedStream> {
        let mut active = self.active_streams.lock();
        if let Some(existing) = active.get_mut(remote) {
            let want_dialer = self.origin < *remote;
            if existing.is_dialer != is_dialer && existing.is_dialer == want_dialer {
                // Existing stream is already the canonical direction: drop this duplicate cleanly
                // without touching `remote_vv`.
                return None;
            }
            if let Some(cancel) = existing.cancel.take() {
                let _ = cancel.send(());
            }
        }
        let epoch = self
            .stream_gen
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (repair_tx, repair_rx) = if protocol == PROTO_RECORDS2 {
            let (rtx, rrx) = tokio::sync::mpsc::unbounded_channel();
            (Some(rtx), Some(rrx))
        } else {
            (None, None)
        };
        active.insert(
            remote.clone(),
            ActiveStream {
                epoch,
                link: link.clone(),
                is_dialer,
                protocol,
                cancel: Some(tx),
                repair_tx,
            },
        );
        // Atomically replace `remote_vv` while holding `active_streams` so no racing stream can
        // clobber it out of order.
        let now = crate::engine::now_ms();
        self.learn_at(remote, theirs_vv, now);
        self.note_peer_protocol(remote, protocol);
        Some(ClaimedStream {
            _guard: StreamGuard {
                engine: self.clone(),
                remote: remote.clone(),
                epoch,
            },
            cancel_rx: rx,
            repair_rx,
            learned_at: now,
        })
    }
}

async fn dial(engine: Arc<Engine>, t: Arc<dyn Transport>, peer: PeerId) {
    let mut backoff = BACKOFF_MIN;
    loop {
        if engine.has_active_link(&peer) {
            let notified = engine.stream_closed.notified();
            if engine.has_active_link(&peer) {
                notified.await;
                backoff = BACKOFF_MIN;
                continue;
            }
        }
        let started = tokio::time::Instant::now();
        let mut fallback_v1 = false;
        match t.open(&peer, ALPN_RECORDS2).await {
            Ok(stream) => match run_stream_v2(&engine, stream, &peer, true).await {
                Ok(()) => {
                    if started.elapsed() >= MIN_HEALTHY_CONN {
                        backoff = BACKOFF_MIN;
                    }
                }
                Err(StreamV2Error::BeforeHello(e)) => {
                    tracing::debug!(
                        "replica: {peer} failed records/2 handshake ({e:#}); falling back to records/1"
                    );
                    fallback_v1 = true;
                }
                Err(StreamV2Error::Other(e)) => {
                    tracing::warn!("replica: records/2 stream to {peer} ended: {e:#}");
                    if started.elapsed() >= MIN_HEALTHY_CONN {
                        backoff = BACKOFF_MIN;
                    }
                }
            },
            Err(e) => {
                tracing::debug!(
                    "replica: open records/2 {peer} failed ({e:#}); falling back to records/1"
                );
                fallback_v1 = true;
            }
        }
        if fallback_v1 && !engine.has_active_link(&peer) {
            let v1_started = tokio::time::Instant::now();
            match t.open(&peer, ALPN_RECORDS).await {
                Ok(stream) => {
                    if let Err(e) = run_stream_v1(&engine, stream, &peer, true).await {
                        tracing::warn!("replica: stream to {peer} ended: {e:#}");
                    }
                    if v1_started.elapsed() >= MIN_HEALTHY_CONN {
                        backoff = BACKOFF_MIN;
                    }
                }
                Err(e) => tracing::debug!("replica: open {peer}: {e:#}"),
            }
        }
        if engine.has_active_link(&peer) {
            backoff = BACKOFF_MIN;
            continue;
        }
        tokio::time::sleep(jittered(backoff)).await;
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

pub(crate) fn frame(tag: u8, body: &[u8]) -> Bytes {
    let mut b = BytesMut::with_capacity(1 + body.len());
    b.extend_from_slice(&[tag]);
    b.extend_from_slice(body);
    b.freeze()
}

/// The `theuth/records/2` protocol on one stream, opened or accepted:
/// `Hello` → Negentropy range-based set reconciliation → live fan-out.
pub(crate) async fn run_stream_v2(
    engine: &Arc<Engine>,
    stream: Box<dyn ByteStream>,
    link: &PeerId,
    is_dialer: bool,
) -> Result<(), StreamV2Error> {
    let codec = LengthDelimitedCodec::builder()
        .max_frame_length(MAX_FRAME)
        .new_codec();
    let framed = Framed::new(stream, codec);
    let (mut sink, mut inbound) = framed.split();
    // Subscribe before Hello and before building the reconciliation state so
    // nothing committed during reconciliation can fall between them.
    let mut feed = engine.subscribe();

    let hello = Hello {
        origin: engine.origin.clone(),
        version_vector: engine
            .store
            .version_vector()
            .await
            .map_err(StreamV2Error::Other)?,
    };
    let hello_frame = frame(
        TAG_HELLO,
        &postcard::to_allocvec(&hello).map_err(|e| StreamV2Error::Other(e.into()))?,
    );
    let ((), first) = tokio::try_join!(
        async {
            sink.send(hello_frame)
                .await
                .map_err(|e| StreamV2Error::BeforeHello(e.into()))?;
            Ok::<(), StreamV2Error>(())
        },
        async {
            let first = inbound
                .next()
                .await
                .ok_or_else(|| StreamV2Error::BeforeHello(anyhow::anyhow!("closed before hello")))?
                .map_err(|e| StreamV2Error::BeforeHello(e.into()))?;
            Ok::<BytesMut, StreamV2Error>(first)
        }
    )?;
    if first.first() != Some(&TAG_HELLO) {
        return Err(StreamV2Error::BeforeHello(anyhow::anyhow!(
            "expected hello, got {:?}",
            first.first()
        )));
    }
    let theirs: Hello =
        postcard::from_bytes(&first[1..]).map_err(|e| StreamV2Error::BeforeHello(e.into()))?;
    let remote = theirs.origin.clone();

    let Some(ClaimedStream {
        _guard,
        mut cancel_rx,
        repair_rx,
        learned_at,
    }) = engine.claim_stream(
        &remote,
        link,
        is_dialer,
        &theirs.version_vector,
        PROTO_RECORDS2,
    )
    else {
        tracing::debug!(
            "replica: dropping duplicate records/2 stream for {remote} (canonical already active)"
        );
        return Ok(());
    };
    let mut repair_rx = repair_rx.expect("records/2 stream always has repair channel");
    if let Err(e) = engine
        .store
        .save_peer_vv(&remote, &theirs.version_vector, learned_at)
        .await
    {
        tracing::warn!("replica: persist peer_vv for {remote}: {e:#}");
    }
    if let Err(e) = engine
        .store
        .record_peer_proto(&remote, PROTO_RECORDS2)
        .await
    {
        tracing::warn!("replica: persist peer_proto for {remote}: {e:#}");
    }

    // Phase 1: range-based set reconciliation once per connection (no whole-state snapshot path).
    let summary = tokio::select! {
        res = reconcile::reconcile_stream(engine, &remote, is_dialer, &mut sink, &mut inbound) => {
            Some(res.map_err(StreamV2Error::Other)?)
        }
        _ = &mut cancel_rx => None,
    };
    let Some(summary) = summary else {
        return Ok(());
    };
    if summary.sent > 0 || summary.received > 0 {
        tracing::info!(
            "replica: reconciled with {remote} (sent={} received={})",
            summary.sent,
            summary.received
        );
    }

    note_reconcile_caught_up(link);
    engine.merge_remote_vv(&remote, &hello.version_vector);
    let snapshot = engine.remote_vv.lock().get(&remote).cloned();
    if let Some(rp) = snapshot
        && let Err(e) = engine
            .store
            .save_peer_vv(&remote, &rp.vv, rp.last_seen_ms)
            .await
    {
        tracing::warn!("replica: persist peer_vv after reconcile for {remote}: {e:#}");
    }

    // Phase 2: live fan-out (identical to records/1 live mode).
    let reader = async {
        while let Some(item) = inbound.next().await {
            let bytes = item?;
            match bytes.first() {
                Some(&TAG_BATCH) => {
                    let batch: ChangeBatch = postcard::from_bytes(&bytes[1..])?;
                    let advanced = engine.mark_sent(&remote, &batch);
                    engine.apply(&batch).await?;
                    if advanced
                        && let Err(e) = engine
                            .store
                            .upsert_peer_vv_entry(
                                &remote,
                                &batch.origin,
                                batch.seq,
                                crate::engine::now_ms(),
                            )
                            .await
                    {
                        tracing::warn!("replica: persist peer_vv entry for {remote}: {e:#}");
                    }
                }
                Some(&TAG_REPAIR) => {
                    let chunk: reconcile::RepairChunk = postcard::from_bytes(&bytes[1..])?;
                    engine.count_reconciled_received(&chunk.changes);
                    engine
                        .apply_repair_from(&chunk.changes, Some(&remote))
                        .await?;
                }
                Some(&TAG_HELLO) => {}
                other => anyhow::bail!("bad frame tag {other:?}"),
            }
        }
        Ok::<(), anyhow::Error>(())
    };

    let writer = async {
        loop {
            tokio::select! {
                res = feed.recv() => match res {
                    Ok(batch) => {
                        // Synthetic seq=0 notifications (from `apply_repair`) are
                        // for local projections only and are never broadcast.
                        if batch.seq == 0 {
                            continue;
                        }
                        if engine.mark_sent(&remote, &batch) {
                            if batch.origin != engine.origin {
                                engine.count_relayed(&batch.changes);
                            }
                            sink.send(frame(TAG_BATCH, &postcard::to_allocvec(&batch)?))
                                .await?;
                            if let Err(e) = engine
                                .store
                                .upsert_peer_vv_entry(
                                    &remote,
                                    &batch.origin,
                                    batch.seq,
                                    crate::engine::now_ms(),
                                )
                                .await
                            {
                                tracing::warn!("replica: persist peer_vv entry for {remote}: {e:#}");
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        anyhow::bail!("feed lagged by {n}; resyncing")
                    }
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                },
                maybe_repair = repair_rx.recv() => match maybe_repair {
                    Some(changes) => {
                        reconcile::send_repair_changes(engine, &mut sink, changes).await?;
                    }
                    None => return Ok(()),
                },
            }
        }
    };

    tokio::select! {
        r = reader => r.map_err(StreamV2Error::Other),
        w = writer => w.map_err(StreamV2Error::Other),
        _ = cancel_rx => Ok(()),
    }
}

/// The legacy `theuth/records/1` protocol on one stream, opened or accepted;
/// `link` is the transport's peer (the mesh engine id), `Hello.origin` the
/// replica's. Kept unchanged for mixed-version meshes.
pub(crate) async fn run_stream_v1(
    engine: &Arc<Engine>,
    stream: Box<dyn ByteStream>,
    link: &PeerId,
    is_dialer: bool,
) -> anyhow::Result<()> {
    let codec = LengthDelimitedCodec::builder()
        .max_frame_length(MAX_FRAME)
        .new_codec();
    let framed = Framed::new(stream, codec);
    let (mut sink, mut inbound) = framed.split();
    // Subscribe before snapshotting the vector so nothing falls between them.
    let mut feed = engine.subscribe();
    let mut v1_repair_feed = engine.subscribe_v1_repairs();

    let hello = Hello {
        origin: engine.origin.clone(),
        version_vector: engine.store.version_vector().await?,
    };
    let hello_frame = frame(TAG_HELLO, &postcard::to_allocvec(&hello)?);
    let ((), first) = tokio::try_join!(
        async {
            sink.send(hello_frame).await?;
            Ok::<(), anyhow::Error>(())
        },
        async {
            let first = inbound
                .next()
                .await
                .ok_or_else(|| anyhow::anyhow!("closed before hello"))??;
            Ok::<BytesMut, anyhow::Error>(first)
        }
    )?;
    anyhow::ensure!(first.first() == Some(&TAG_HELLO), "expected hello");
    let theirs: Hello = postcard::from_bytes(&first[1..])?;
    let remote = theirs.origin.clone();
    let Some(ClaimedStream {
        _guard,
        cancel_rx,
        learned_at,
        ..
    }) = engine.claim_stream(
        &remote,
        link,
        is_dialer,
        &theirs.version_vector,
        PROTO_RECORDS1,
    )
    else {
        tracing::debug!(
            "replica: dropping duplicate stream for {remote} (canonical already active)"
        );
        return Ok(());
    };
    if let Err(e) = engine
        .store
        .save_peer_vv(&remote, &theirs.version_vector, learned_at)
        .await
    {
        tracing::warn!("replica: persist peer_vv for {remote}: {e:#}");
    }
    if let Err(e) = engine
        .store
        .record_peer_proto(&remote, PROTO_RECORDS1)
        .await
    {
        tracing::warn!("replica: persist peer_proto for {remote}: {e:#}");
    }
    let caught = note_caught_up(engine, link, &theirs.version_vector).await?;

    // Run reader and writer concurrently so large bidirectional catch-up batches never deadlock
    // on QUIC/TCP stream flow-control windows.
    let reader = async {
        let mut caught = caught;
        while let Some(item) = inbound.next().await {
            let bytes = item?;
            match bytes.first() {
                Some(&TAG_BATCH) => {
                    let batch: ChangeBatch = postcard::from_bytes(&bytes[1..])?;
                    let advanced = engine.mark_sent(&remote, &batch);
                    engine.apply(&batch).await?;
                    if advanced
                        && let Err(e) = engine
                            .store
                            .upsert_peer_vv_entry(
                                &remote,
                                &batch.origin,
                                batch.seq,
                                crate::engine::now_ms(),
                            )
                            .await
                    {
                        tracing::warn!("replica: persist peer_vv entry for {remote}: {e:#}");
                    }
                    if !caught {
                        caught = note_caught_up(engine, link, &theirs.version_vector).await?;
                    }
                }
                Some(&TAG_HELLO) => {}
                other => anyhow::bail!("bad frame tag {other:?}"),
            }
        }
        Ok::<(), anyhow::Error>(())
    };

    let writer = async {
        // Catch-up: everything we hold above what they hold, in seq order per origin. A peer whose
        // point lies below the oldest batch still held of some origin (a newcomer, an engine away
        // longer than the prune) cannot be rebuilt from batches: it gets the whole state first as
        // one batch, then the tail (whose columns then lose LWW to the same clocks — no partial rows).
        let mut behind = false;
        for (origin, seq) in &hello.version_vector {
            let after = theirs.version_vector.get(origin).copied().unwrap_or(0);
            if *seq > after
                && engine
                    .store
                    .oldest_seq(origin)
                    .await?
                    .is_some_and(|oldest| after + 1 < oldest)
            {
                behind = true;
            }
        }
        let mut fed = 0usize;
        if behind && let Some(batch) = engine.snapshot_batch().await? {
            tracing::info!(
                "replica: {remote} is behind the pruned outbox; sent a snapshot of {} change(s) as seq {}",
                batch.changes.len(),
                batch.seq
            );
            if engine.mark_sent(&remote, &batch) {
                sink.feed(frame(TAG_BATCH, &postcard::to_allocvec(&batch)?))
                    .await?;
                fed += 1;
            }
        }
        for (origin, seq) in &hello.version_vector {
            let after = theirs.version_vector.get(origin).copied().unwrap_or(0);
            if *seq <= after {
                continue;
            }
            for bytes in engine.store.batches_after(origin, after).await? {
                let batch: ChangeBatch = postcard::from_bytes(&bytes)?;
                if engine.mark_sent(&remote, &batch) {
                    if batch.origin != engine.origin {
                        engine.count_relayed(&batch.changes);
                    }
                    sink.feed(frame(TAG_BATCH, &bytes)).await?;
                    fed += 1;
                    if fed.is_multiple_of(CATCHUP_FLUSH_EVERY) {
                        sink.flush().await?;
                    }
                }
            }
        }
        if fed > 0 {
            sink.flush().await?;
            let snapshot = engine.remote_vv.lock().get(&remote).cloned();
            if let Some(rp) = snapshot
                && let Err(e) = engine
                    .store
                    .save_peer_vv(&remote, &rp.vv, rp.last_seen_ms)
                    .await
            {
                tracing::warn!("replica: persist peer_vv after catch-up for {remote}: {e:#}");
            }
        }

        loop {
            tokio::select! {
                res = feed.recv() => match res {
                    Ok(batch) => {
                        if batch.seq == 0 {
                            continue;
                        }
                        if engine.mark_sent(&remote, &batch) {
                            if batch.origin != engine.origin {
                                engine.count_relayed(&batch.changes);
                            }
                            sink.send(frame(TAG_BATCH, &postcard::to_allocvec(&batch)?))
                                .await?;
                            if let Err(e) = engine
                                .store
                                .upsert_peer_vv_entry(
                                    &remote,
                                    &batch.origin,
                                    batch.seq,
                                    crate::engine::now_ms(),
                                )
                                .await
                            {
                                tracing::warn!("replica: persist peer_vv entry for {remote}: {e:#}");
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        anyhow::bail!("feed lagged by {n}; resyncing")
                    }
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                },
                res = v1_repair_feed.recv() => match res {
                    Ok(batch) => {
                        if engine.mark_sent(&remote, &batch) {
                            engine.count_relayed(&batch.changes);
                            sink.send(frame(TAG_BATCH, &postcard::to_allocvec(&batch)?))
                                .await?;
                            if let Err(e) = engine
                                .store
                                .upsert_peer_vv_entry(
                                    &remote,
                                    &batch.origin,
                                    batch.seq,
                                    crate::engine::now_ms(),
                                )
                                .await
                            {
                                tracing::warn!("replica: persist peer_vv entry for {remote}: {e:#}");
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        anyhow::bail!("v1 repair feed lagged by {n}; resyncing")
                    }
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                },
            }
        }
    };

    tokio::select! {
        r = reader => r,
        w = writer => w,
        _ = cancel_rx => Ok(()),
    }
}

#[cfg(test)]
mod sync_unit_tests {
    use super::*;
    use sqlx::Row as _;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    async fn test_node() -> (Arc<Engine>, sqlx::SqlitePool, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(&dir.path().join("replica.sqlite"))
            .await
            .unwrap();
        let opts = SqliteConnectOptions::new()
            .filename(dir.path().join("app.sqlite"))
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE items (id TEXT PRIMARY KEY, body TEXT, hlc TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        engine.attach(&pool, &["items"]).await.unwrap();
        (engine, pool, dir)
    }

    /// P0: bidirectional large catch-up over a tiny flow-control window (4 KiB duplex) must
    /// complete cleanly without deadlocking (previously both sides blocked inside `framed.send`
    /// while neither drained `framed.next`).
    #[tokio::test]
    async fn bidirectional_catchup_does_not_deadlock_on_small_window() {
        let (ea, pa, _da) = test_node().await;
        let (eb, pb, _db) = test_node().await;

        let payload = "x".repeat(4096);
        for i in 0..40 {
            sqlx::query("INSERT INTO items (id, body) VALUES (?, ?)")
                .bind(format!("a-{i}"))
                .bind(&payload)
                .execute(&pa)
                .await
                .unwrap();
            ea.capture(&pa, &["items".to_owned()]).await.unwrap();
            sqlx::query("INSERT INTO items (id, body) VALUES (?, ?)")
                .bind(format!("b-{i}"))
                .bind(&payload)
                .execute(&pb)
                .await
                .unwrap();
            eb.capture(&pb, &["items".to_owned()]).await.unwrap();
        }

        // 4 KiB buffer is far smaller than the ~160 KiB each side pushes during catch-up.
        let (sa, sb) = tokio::io::duplex(4096);
        let ta = tokio::spawn({
            let ea = ea.clone();
            let link = PeerId("b".into());
            async move { run_stream_v1(&ea, Box::new(sa), &link, true).await }
        });
        let tb = tokio::spawn({
            let eb = eb.clone();
            let link = PeerId("a".into());
            async move { run_stream_v1(&eb, Box::new(sb), &link, false).await }
        });

        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let ca: i64 = sqlx::query("SELECT COUNT(*) FROM items")
                    .fetch_one(&pa)
                    .await
                    .unwrap()
                    .get(0);
                let cb: i64 = sqlx::query("SELECT COUNT(*) FROM items")
                    .fetch_one(&pb)
                    .await
                    .unwrap()
                    .get(0);
                if ca == 80 && cb == 80 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("bidirectional catch-up deadlocked on small window");

        ta.abort();
        tb.abort();
    }

    /// P0: simultaneous dual streams between the same pair must deduplicate to the single
    /// canonical stream without letting the duplicate overwrite `remote_vv`.
    #[tokio::test]
    async fn duplicate_stream_is_deduplicated_without_clobbering_remote_vv() {
        let (ea, _pa, _da) = test_node().await;
        let (eb, _pb, _db) = test_node().await;
        // Pick (lo, hi) so `lo.origin < hi.origin` deterministically.
        let (lo, hi) = if ea.origin < eb.origin {
            (ea, eb)
        } else {
            (eb, ea)
        };
        let mut vv_hi = HashMap::new();
        vv_hi.insert(lo.origin.clone(), 42);
        // Canonical stream on `lo` is `is_dialer = true`.
        let _claimed = lo
            .claim_stream(
                &hi.origin,
                &PeerId("hi".into()),
                true,
                &vv_hi,
                PROTO_RECORDS2,
            )
            .expect("canonical dialer claims slot");

        // A stale duplicate inbound stream (`is_dialer = false`) announcing seq=0 must be
        // rejected without clobbering `remote_vv[hi][lo] == 42`.
        let stale_vv = HashMap::new();
        assert!(
            lo.claim_stream(
                &hi.origin,
                &PeerId("hi".into()),
                false,
                &stale_vv,
                PROTO_RECORDS2
            )
            .is_none(),
            "non-canonical duplicate stream must be rejected"
        );
        assert_eq!(
            lo.remote_vv
                .lock()
                .get(&hi.origin)
                .and_then(|rp| rp.vv.get(&lo.origin))
                .copied(),
            Some(42),
            "remote_vv must not be overwritten by rejected duplicate stream"
        );
    }
}
