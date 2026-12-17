//! The `theuth/sessions/1` protocol on one stream (68 §6), shaped like
//! `replica::sync`: both sides send [`Msg::Hello`] with the origins they hold
//! (own log head, applied cursors); each then answers per origin — chunked
//! [`Msg::SnapshotChunk`] frames when the peer has no cursor for it or when we
//! hold no log to replay (a relayed origin, or our log pruned past their
//! cursor), else [`Msg::Log`] rows after their cursor — and stays live: own rows as
//! the store logs them, other origins' rows as we apply them (relay), acks
//! back for every batch. The lower id of a pair dials, so a pair normally
//! has one stream and rows arrive in order; a relay beside the direct link
//! or a reconnect overlap may still deliver ahead, which the per-origin
//! reorder buffer absorbs. 183 R1 (E-M3): `Hello` carries the sender's agent
//! schema; a peer on an older one (or none) is shipped no log row or
//! snapshot, and its cursors do not move, until it reconnects current.
//!
//! After the `Hello`s the stream is two halves run side by side: a reader
//! that applies and acks what arrives, and a writer that ships (catch-up,
//! then live). Neither waits on the other — a catch-up one way never stops
//! the other way's rows from being read (both sides shipping a backlog
//! larger than the transport's window at once used to wedge the stream
//! forever). A shipping failure of one origin is reported and retried on
//! [`HARNESS_RETRY`]; a broken stream, a gap, or a row that fails to apply
//! ends the stream (the row's origin is then asked for a snapshot) and the
//! dialer resynchronizes. Every failure is logged at WARN, rate-limited per
//! (peer, phase, kind), and kept for [`Node::sync_status`].

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use agent::AgentEvent;
use agent::store::Store;
use anyhow::Context as _;
use bytes::{Buf as _, BytesMut};
use futures::{SinkExt as _, StreamExt as _};
use kameo::actor::ActorRef;
use parking_lot::Mutex;
use replica::{ByteStream, PeerId};
use runtime::{Runtime, SessionId};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf, ReadHalf, WriteHalf};
use tokio::sync::{Notify, Semaphore, broadcast, mpsc};
use tokio_util::codec::{Framed, FramedRead, FramedWrite, LengthDelimitedCodec};
use tracing::instrument::WithSubscriber as _;

use crate::apply::{Applied, apply_log_row_offloaded};
use crate::snapshot;
use crate::types::{
    CAP_CHUNKED_SNAPSHOT, CAP_ROW_CHUNKS, FRAME_CAP, LogRow, MAX_FRAME, Msg, PeerSync,
    SnapshotCursor, SnapshotProgress, SnapshotState, schema_behind, schema_label,
};

/// Rows per [`Msg::Log`] frame during catch-up (and per log page read);
/// also how many rows of a relayed origin may wait behind a gap.
pub const BATCH_ROWS: usize = 5000;
/// Changeset bytes per [`Msg::Log`] frame during catch-up for legacy peers
/// without [`CAP_ROW_CHUNKS`]: small frames keep a slow link moving (a single
/// bigger row still goes alone).
pub const BATCH_BYTES: usize = 4 * 1024 * 1024;
/// Largest changeset one log row may carry (in a legacy [`Msg::Log`] frame or
/// reassembled from [`Msg::LogChunk`] frames); a bigger row (a fork of a long
/// session) is shipped as a snapshot instead.
pub const ROW_MAX: usize = MAX_FRAME - 1024 * 1024;
/// Length-delimited codec prefix bytes (`u32` big-endian) reserved when sizing
/// capped frames so both the frame body and wire record stay `<= FRAME_CAP`.
const FRAME_PREFIX_LEN: usize = 4;
/// Conservative upper bound on per-`LogRow` postcard framing bytes (seq +
/// epoch + three length varints = 30 B max).
const ROW_WIRE_OVERHEAD: usize = 64;
/// Headroom reserved for postcard cursor/table metadata in `Msg::SnapshotChunk`
/// when talking to a [`CAP_ROW_CHUNKS`] peer so snapshot chunks also stay
/// within [`FRAME_CAP`].
const SNAPSHOT_CHUNK_HEADROOM: usize = 16 * 1024;
/// Maximum queued inbound payload bytes waiting between the stream reader task
/// and the SQLite applier task so the reader keeps draining the transport
/// while SQLite applies the current batch without unbounded memory growth.
const INBOUND_APPLY_BYTES: usize = 16 * 1024 * 1024;
/// Maximum queued inbound items waiting between reader and applier.
const INBOUND_APPLY_ITEMS: usize = 64;
/// Relay feed depth before a slow stream re-checks the relayed origins.
const RELAY_CAPACITY: usize = 1024;
/// How long a gap before out-of-order rows may stay open before the stream resyncs.
const GAP_WAIT: Duration = Duration::from_secs(10);
/// Outbox re-check period while harness rows remain (139 R2 D3); also when
/// an origin whose shipping failed is retried.
const HARNESS_RETRY: Duration = Duration::from_secs(60);
/// How often a waiting send checks whether the transport took any byte.
const SEND_TICK: Duration = Duration::from_secs(1);
/// No byte taken by the peer for this long ends the stream.
const SEND_STALL: Duration = Duration::from_secs(300);
/// No byte taken for this long: a WARN (peer, phase, bytes, seconds), once per stall.
const SEND_WARN: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });
/// Repeats of one failure (peer, phase, kind) log at most this often.
const REPORT_EVERY: Duration = Duration::from_secs(10 * 60);
/// Failures to apply the same row before a snapshot of its origin is asked for.
const APPLY_TRIES: u32 = 3;
/// At most one snapshot asked per origin this often; else retried from the cursor.
const RESNAP_EVERY: Duration = Duration::from_secs(6 * 3600);
/// Initial snapshot circuit-breaker backoff after a failed or interrupted
/// snapshot attempt (doubles on consecutive failures up to
/// [`SNAPSHOT_BACKOFF_MAX`], resets on completion).
const SNAPSHOT_BACKOFF_MIN: Duration = Duration::from_secs(60);
/// Maximum snapshot circuit-breaker backoff (30 minutes).
const SNAPSHOT_BACKOFF_MAX: Duration = Duration::from_secs(30 * 60);
/// Maximum in-flight `snapshot_id`s retained per `(remote, origin)` pair so
/// repeated stream breaks before the first chunk ack cannot grow
/// [`Node::issued_snapshots`] without bound.
const MAX_ISSUED_SNAPSHOTS_PER_PAIR: usize = 2;
/// Emit a chunked-snapshot INFO progress log every N acked chunks.
const SNAPSHOT_PROGRESS_CHUNKS: u64 = 25;
/// Or every 30 s, whichever comes first.
const SNAPSHOT_PROGRESS_INTERVAL: Duration = Duration::from_secs(30);

/// One `theuth/sessions/1` stream, framed (see [`crate::events::framed`]).
pub type Stream = Framed<Box<dyn ByteStream>, LengthDelimitedCodec>;

/// Where a sessions stream failed; the context of a stream's error and
/// part of the rate-limit key of its report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Phase {
    /// Opening the stream.
    Open,
    /// The `Hello` exchange.
    Hello,
    /// Shipping what the peer missed while away.
    CatchUp,
    /// Shipping our rows live.
    Ship,
    /// Building or sending a snapshot.
    Snapshot,
    /// The harness outbox (139 R2).
    Harness,
    /// Reading a frame.
    Receive,
    /// Applying a peer's row or snapshot.
    Apply,
    /// Rows missing before rows that arrived ahead.
    Gap,
    /// The stream as a whole.
    Stream,
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Open => "open",
            Self::Hello => "hello",
            Self::CatchUp => "catch-up",
            Self::Ship => "ship",
            Self::Snapshot => "snapshot",
            Self::Harness => "harness",
            Self::Receive => "receive",
            Self::Apply => "apply",
            Self::Gap => "gap resync",
            Self::Stream => "stream",
        })
    }
}

/// A send on the stream failed or stalled: the stream is gone, unlike a
/// failure to build what one origin needs.
#[derive(Debug)]
struct Broken(String);

impl fmt::Display for Broken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "stream broken: {}", self.0)
    }
}

impl std::error::Error for Broken {}

/// `e` with phase `p`, unless it already names one.
fn phased(e: anyhow::Error, p: Phase) -> anyhow::Error {
    if e.downcast_ref::<Phase>().is_some() {
        e
    } else {
        e.context(p)
    }
}

/// What every stream of this engine shares: the store, who we are, the
/// relay feed of applied foreign rows, and what each peer is known to hold.
pub struct Node {
    /// The durable store.
    pub store: Store,
    /// Our origin (`Store::engine`); empty on a lone engine, which never ships.
    pub me: PeerId,
    rt: Option<Runtime>,
    /// Rows of other origins applied here, for streams to forward.
    relay: broadcast::Sender<(PeerId, LogRow)>,
    /// `ShipNow`: every stream re-checks the log.
    kick: Notify,
    /// Per remote, the highest seq per origin it holds (its `Hello`, then
    /// advanced by what went each way).
    held: Mutex<HashMap<PeerId, HashMap<PeerId, u64>>>,
    /// `(session, epoch)` pairs already warned about as stale.
    stale_logged: Mutex<HashSet<(String, u32)>>,
    /// Per origin: applies of its rows and snapshots are serialized so a
    /// multi-part snapshot cannot interleave with newer log rows.
    origins: Mutex<HashMap<PeerId, Arc<tokio::sync::Mutex<()>>>>,
    /// Per origin: rows that arrived ahead of the cursor, and since when.
    pending: Mutex<HashMap<PeerId, Ahead>>,
    /// Origins whose cursor the next `Hello` omits, which asks the peer for
    /// a snapshot (it supersedes a row that keeps failing to apply); taken
    /// by that `Hello`, so one request each.
    resnap: Mutex<HashSet<PeerId>>,
    /// Per origin: the row that last failed to apply here ([`Node::apply_failed`]).
    fails: Mutex<HashMap<PeerId, Fails>>,
    /// Per remote: the sync-status surface ([`Node::sync_status`]).
    status: Mutex<HashMap<PeerId, Track>>,
    /// Failure reports: `(peer, phase, kind)` → when last logged, repeats since.
    reports: Mutex<HashMap<ReportKey, (Instant, u64)>>,
    /// `sessions.harness_outbox_ttl_secs`: an outbox row older than this is dropped (139 R2 D3).
    harness_ttl: Duration,
    /// 183 R1 (E-M3): this binary's agent schema version, sent in `Hello`.
    schema: AtomicU32,
    /// Protocol capability bitmask advertised in `Hello`.
    caps: AtomicU32,
    /// On-disk path to `sessions.sqlite` for opening dedicated read-snapshot
    /// connections without touching `Store::write` (seeded from `rt.data_dir()`
    /// when a runtime is present, or resolved once lazily otherwise).
    db_path: Mutex<Option<std::path::PathBuf>>,
    /// Sender side: highest seq per `(remote, origin)` actually confirmed by
    /// `remote` via `Msg::Hello` or `Msg::Ack` (distinct from `held`, which
    /// also advances optimistically when sending).
    peer_confirmed: Mutex<HashMap<(PeerId, PeerId), u64>>,
    /// Sender side: per-`(remote, origin)` durable chunked-snapshot resume
    /// cursor reported by `remote` via `Msg::Hello` or `Msg::SnapshotAck`.
    peer_snapshot_resumes: Mutex<HashMap<(PeerId, PeerId), SnapshotCursor>>,
    /// Sender side: per-`(remote, origin)` most-recently-issued `snapshot_id`s
    /// (oldest at the front, newest at the back, bounded to
    /// [`MAX_ISSUED_SNAPSHOTS_PER_PAIR`]). Only a `snapshot_id` present for
    /// `(remote, origin)` is accepted for resume, preventing cross-sender or
    /// post-restart (e.g. post-VACUUM) rowid mismatches.
    issued_snapshots: Mutex<HashMap<(PeerId, PeerId), VecDeque<u64>>>,
    /// Sender side: per-`remote` active or resumable chunked-snapshot log pin
    /// for our own origin (`self.me`), holding back `prune` from deleting
    /// `session_log` below `start_seq` while the snapshot progresses or waits
    /// for a reconnect within [`crate::prune::SNAPSHOT_PIN_TTL`].
    snapshot_pins: Mutex<HashMap<PeerId, SnapshotPin>>,
    /// Sender side: per-`(remote, origin)` circuit breaker backing off
    /// exponentially when snapshot attempts fail, time out, or go unacked.
    snapshot_backoff: Mutex<HashMap<(PeerId, PeerId), SnapshotBackoff>>,
    /// `(min, max)` bounds for [`Self::snapshot_backoff`].
    snapshot_backoff_bounds: Mutex<(Duration, Duration)>,
    /// Sender side: cumulative progress for an in-progress or resumable
    /// chunked snapshot run keyed by `(remote, origin)` so progress survives
    /// reconnects on the same `snapshot_id`.
    snapshot_runs: Mutex<HashMap<(PeerId, PeerId), SnapshotRun>>,
    /// Sender side: the chunked-snapshot stream whose progress `PeerSync.snapshot`
    /// shows, per remote; a [`SnapshotProgressGuard`] only fails its own.
    snapshot_display: Mutex<HashMap<PeerId, u64>>,
    /// Source of [`Self::snapshot_display`] stream ids.
    snapshot_streams: AtomicU64,
    /// Tests: synthetic forward offset applied to `Instant::now()` when
    /// evaluating chunked-snapshot pin TTLs.
    #[cfg(test)]
    snapshot_pin_clock_offset: Mutex<Duration>,
    /// Tests: override [`crate::prune::SNAPSHOT_PIN_MAX_ROWS`] when `Some`.
    #[cfg(test)]
    snapshot_pin_max_rows: Mutex<Option<i64>>,
    /// Tests: origins whose shipping fails on purpose.
    #[cfg(test)]
    fail_ship: Mutex<HashSet<PeerId>>,
    /// Tests: number of snapshot builds/streams started on this node.
    #[cfg(test)]
    snapshot_builds: AtomicU64,
    /// Tests: number of circuit-breaker WARN logs emitted on this node.
    #[cfg(test)]
    snapshot_warns: AtomicU64,
    /// Tests: number of missing-`CAP_CHUNKED_SNAPSHOT` refusal WARNs emitted.
    #[cfg(test)]
    upgrade_required_warns: AtomicU64,
    /// Tests: override `snapshot::PART_BYTES` when non-zero.
    #[cfg(test)]
    snapshot_part_bytes: AtomicU64,
    /// Tests: override `snapshot::CHUNK_MAX_ROWS` when non-zero.
    #[cfg(test)]
    snapshot_chunk_max_rows: AtomicU64,
    /// Tests: override `snapshot::CHUNK_TIME_BUDGET` when `Some`.
    #[cfg(test)]
    snapshot_chunk_time_budget: Mutex<Option<Duration>>,
    /// Tests: override `snapshot::READ_TX_MAX_LIFETIME` when `Some`.
    #[cfg(test)]
    snapshot_read_tx_max_lifetime: Mutex<Option<Duration>>,
    /// Tests: artificial delay per row batch during snapshot extraction.
    #[cfg(test)]
    snapshot_per_row_delay: Mutex<Option<Duration>>,
    /// Tests: total `Msg::SnapshotChunk` frames sent by this node.
    #[cfg(test)]
    snapshot_chunks_sent: AtomicU64,
    /// Tests: per-chunk extraction stats recorded for every `Msg::SnapshotChunk`
    /// sent by this node.
    #[cfg(test)]
    snapshot_chunk_stats: Mutex<Vec<ChunkStat>>,
    /// Tests: `(table_idx, last_rowid)` of every `Msg::SnapshotChunk` sent.
    #[cfg(test)]
    snapshot_sent_cursors: Mutex<Vec<(u16, i64)>>,
    /// Tests: initial resume cursor used whenever a chunked snapshot resumes.
    #[cfg(test)]
    snapshot_resumed_from: Mutex<Vec<SnapshotCursor>>,
    /// Tests: optional hook invoked after each `Msg::SnapshotAck` on sender.
    #[cfg(test)]
    on_snapshot_chunk_ack: Mutex<Option<ChunkAckHook>>,
    /// Tests: `(tag, encoded_len)` of every frame written through `Out::put`.
    #[cfg(test)]
    frames_sent: Mutex<Vec<(u8, usize)>>,
    /// Tests: number of sync streams entered on this node.
    #[cfg(test)]
    stream_starts: AtomicU64,
    /// Tests: override [`SEND_STALL`] when `Some`.
    #[cfg(test)]
    send_stall_override: Mutex<Option<Duration>>,
    /// Tests: artificial delay inside `receive_log` to simulate a slow SQLite apply.
    #[cfg(test)]
    apply_delay: Mutex<Option<Duration>>,
}

/// Tests: per-chunk extraction stats observed on the sender.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
struct ChunkStat {
    rows: usize,
    bytes: usize,
    elapsed: Duration,
}

/// Cumulative sender-side progress for one chunked snapshot run (`snapshot_id`),
/// preserved across reconnect resumes until the run finishes or is replaced.
#[derive(Clone, Debug)]
struct SnapshotRun {
    snapshot_id: u64,
    chunks_acked: u64,
    rows_sent: u64,
    rows_acked: u64,
    rows_total_est: Option<u64>,
    started_at: Instant,
    started_rfc3339: String,
    last_ack: Option<String>,
    /// Last acked chunk ([`Node::pin_now`]); a run idle for
    /// [`crate::prune::SNAPSHOT_PIN_TTL`] can no longer resume and is pruned.
    last_progress: Instant,
}

/// Tests: hook called with `(chunk_no, cursor, done)` after each acked chunk.
#[cfg(test)]
type ChunkAckHook = Arc<dyn Fn(u64, &SnapshotCursor, bool) + Send + Sync>;

/// Sender-side prune-floor pin for an in-progress or resumable chunked
/// snapshot of our own origin (`Node::me`).
#[derive(Clone, Copy, Debug)]
struct SnapshotPin {
    start_seq: u64,
    last_progress: Instant,
    replaying: bool,
}

/// Keeps `SnapshotPin::replaying` armed while post-snapshot `ship_log` runs so
/// intermediate `Msg::Ack`s advance the pin instead of dropping it mid-replay.
struct ReplayPinGuard<'a> {
    node: &'a Node,
    remote: &'a PeerId,
    active: bool,
}

impl<'a> ReplayPinGuard<'a> {
    fn start(node: &'a Node, remote: &'a PeerId) -> Self {
        node.set_snapshot_replaying(remote, true);
        Self {
            node,
            remote,
            active: true,
        }
    }

    fn finish(mut self) {
        self.active = false;
        self.node.clear_snapshot_pin(self.remote);
    }
}

impl Drop for ReplayPinGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            self.node.set_snapshot_replaying(self.remote, false);
        }
    }
}

/// Sender-side circuit breaker state for `(remote, origin)` snapshot attempts.
#[derive(Clone, Debug)]
struct SnapshotBackoff {
    failures: u32,
    delay: Duration,
    next_allowed: Instant,
    last_warned_delay: Option<Duration>,
    /// Snapshot `current_to_seq` that must be confirmed by `Msg::Ack`,
    /// `Msg::SnapshotAck`, or `Msg::Hello` before this circuit breaker resets.
    target_seq: u64,
}

/// Rows from one origin that arrived ahead of the cursor, keyed by seq, and when the first did.
type Ahead = (Instant, BTreeMap<u64, LogRow>);

/// A failure report's rate-limit key: peer, phase, the error with its digits dropped.
type ReportKey = (PeerId, Phase, String);

/// An origin's row failing to apply: its seq, failures of it in a row, and
/// when a snapshot of the origin was last asked for.
#[derive(Default)]
struct Fails {
    seq: u64,
    count: u32,
    asked: Option<Instant>,
}

/// One remote's entry of the sync-status surface; `streams` counts the
/// live streams with it (a reconnect may overlap the old one).
#[derive(Default)]
struct Track {
    streams: u32,
    sync: PeerSync,
}

fn now_text() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn upgrade_required_text(remote: &PeerId) -> String {
    let id8: String = remote.0.chars().take(8).collect();
    format!("peer {id8} does not support chunked snapshots; upgrade it to v2.42.2 or later")
}

impl Node {
    /// A node over `store`; `rt` publishes `AgentEvent`s when present;
    /// `harness_ttl` bounds how long a harness row waits for its owner.
    pub fn new(store: Store, rt: Option<Runtime>, harness_ttl: Duration) -> Arc<Self> {
        let me = PeerId(store.engine().to_owned());
        let db_path = rt
            .as_ref()
            .map(|r| r.data_dir.join("sessions.sqlite"))
            .filter(|p| p.exists());
        Arc::new(Self {
            store,
            me,
            rt,
            relay: broadcast::channel(RELAY_CAPACITY).0,
            kick: Notify::new(),
            held: Mutex::default(),
            stale_logged: Mutex::default(),
            origins: Mutex::default(),
            pending: Mutex::default(),
            resnap: Mutex::default(),
            fails: Mutex::default(),
            status: Mutex::default(),
            reports: Mutex::default(),
            harness_ttl,
            schema: AtomicU32::new(agent::store::SESSIONS_WIRE_SCHEMA),
            caps: AtomicU32::new(CAP_CHUNKED_SNAPSHOT | CAP_ROW_CHUNKS),
            db_path: Mutex::new(db_path),
            peer_confirmed: Mutex::default(),
            peer_snapshot_resumes: Mutex::default(),
            issued_snapshots: Mutex::default(),
            snapshot_pins: Mutex::default(),
            snapshot_backoff: Mutex::default(),
            snapshot_backoff_bounds: Mutex::new((SNAPSHOT_BACKOFF_MIN, SNAPSHOT_BACKOFF_MAX)),
            snapshot_runs: Mutex::default(),
            snapshot_display: Mutex::default(),
            snapshot_streams: AtomicU64::new(0),
            #[cfg(test)]
            snapshot_pin_clock_offset: Mutex::new(Duration::ZERO),
            #[cfg(test)]
            snapshot_pin_max_rows: Mutex::default(),
            #[cfg(test)]
            fail_ship: Mutex::default(),
            #[cfg(test)]
            snapshot_builds: AtomicU64::new(0),
            #[cfg(test)]
            snapshot_warns: AtomicU64::new(0),
            #[cfg(test)]
            upgrade_required_warns: AtomicU64::new(0),
            #[cfg(test)]
            snapshot_part_bytes: AtomicU64::new(0),
            #[cfg(test)]
            snapshot_chunk_max_rows: AtomicU64::new(0),
            #[cfg(test)]
            snapshot_chunk_time_budget: Mutex::default(),
            #[cfg(test)]
            snapshot_read_tx_max_lifetime: Mutex::default(),
            #[cfg(test)]
            snapshot_per_row_delay: Mutex::default(),
            #[cfg(test)]
            snapshot_chunks_sent: AtomicU64::new(0),
            #[cfg(test)]
            snapshot_chunk_stats: Mutex::default(),
            #[cfg(test)]
            snapshot_sent_cursors: Mutex::default(),
            #[cfg(test)]
            snapshot_resumed_from: Mutex::default(),
            #[cfg(test)]
            on_snapshot_chunk_ack: Mutex::default(),
            #[cfg(test)]
            frames_sent: Mutex::default(),
            #[cfg(test)]
            stream_starts: AtomicU64::new(0),
            #[cfg(test)]
            send_stall_override: Mutex::default(),
            #[cfg(test)]
            apply_delay: Mutex::default(),
        })
    }

    fn schema(&self) -> u32 {
        self.schema.load(Ordering::Relaxed)
    }

    fn caps(&self) -> u32 {
        self.caps.load(Ordering::Relaxed)
    }

    fn send_stall(&self) -> Duration {
        #[cfg(test)]
        {
            self.send_stall_override.lock().unwrap_or(SEND_STALL)
        }
        #[cfg(not(test))]
        {
            SEND_STALL
        }
    }

    /// Tests: pretend to be a binary on agent schema `v` from the next stream on.
    #[cfg(test)]
    pub(crate) fn set_schema(&self, v: u32) {
        self.schema.store(v, Ordering::Relaxed);
    }

    /// Tests: override the capability bitmask advertised in `Hello`.
    #[cfg(test)]
    pub(crate) fn set_caps(&self, caps: u32) {
        self.caps.store(caps, Ordering::Relaxed);
    }

    /// Tests: `(tag, encoded_len)` of every frame written through `Out::put`.
    #[cfg(test)]
    pub(crate) fn frames_sent(&self) -> Vec<(u8, usize)> {
        self.frames_sent.lock().clone()
    }

    /// Tests: clear recorded outbound frame sizes.
    #[cfg(test)]
    pub(crate) fn clear_frames_sent(&self) {
        self.frames_sent.lock().clear();
    }

    /// Tests: count of sync streams started on this node.
    #[cfg(test)]
    pub(crate) fn stream_starts(&self) -> u64 {
        self.stream_starts.load(Ordering::Relaxed)
    }

    /// Tests: override [`SEND_STALL`] on this node.
    #[cfg(test)]
    pub(crate) fn set_send_stall(&self, stall: Duration) {
        *self.send_stall_override.lock() = Some(stall);
    }

    /// Tests: inject an artificial delay per `receive_log` call.
    #[cfg(test)]
    pub(crate) fn set_apply_delay(&self, delay: Duration) {
        *self.apply_delay.lock() = Some(delay);
    }

    /// Tests: override the snapshot circuit-breaker `(min, max)` backoff bounds.
    #[cfg(test)]
    pub(crate) fn set_snapshot_backoff(&self, min: Duration, max: Duration) {
        *self.snapshot_backoff_bounds.lock() = (min, max);
    }

    /// Tests: override `snapshot::PART_BYTES` when streaming snapshots.
    #[cfg(test)]
    pub(crate) fn set_snapshot_part_bytes(&self, bytes: usize) {
        self.snapshot_part_bytes
            .store(bytes as u64, Ordering::Relaxed);
    }

    /// Tests: override `snapshot::CHUNK_MAX_ROWS` for chunked snapshots.
    #[cfg(test)]
    pub(crate) fn set_snapshot_chunk_max_rows(&self, rows: usize) {
        self.snapshot_chunk_max_rows
            .store(rows as u64, Ordering::Relaxed);
    }

    /// Tests: override `snapshot::CHUNK_TIME_BUDGET` for chunked snapshots.
    #[cfg(test)]
    pub(crate) fn set_snapshot_chunk_time_budget(&self, budget: Duration) {
        *self.snapshot_chunk_time_budget.lock() = Some(budget);
    }

    /// Tests: override `snapshot::READ_TX_MAX_LIFETIME` for snapshot read txs.
    #[cfg(test)]
    pub(crate) fn set_snapshot_read_tx_max_lifetime(&self, cap: Duration) {
        *self.snapshot_read_tx_max_lifetime.lock() = Some(cap);
    }

    /// Tests: inject an artificial per-row delay during snapshot extraction.
    #[cfg(test)]
    pub(crate) fn set_snapshot_per_row_delay(&self, delay: Duration) {
        *self.snapshot_per_row_delay.lock() = Some(delay);
    }

    /// Authoritatively replace `remote`'s reported durable resume cursors from `Hello`.
    fn learn_peer_snapshot_resumes(&self, remote: &PeerId, resumes: &[(PeerId, SnapshotCursor)]) {
        let mut map = self.peer_snapshot_resumes.lock();
        map.retain(|(r, _), _| r != remote);
        for (origin, cursor) in resumes {
            map.insert((remote.clone(), origin.clone()), cursor.clone());
        }
    }

    /// Update (or clear on `None`) `remote`'s durable resume cursor for `origin`.
    fn record_peer_snapshot_resume(
        &self,
        remote: &PeerId,
        origin: &PeerId,
        cursor: Option<SnapshotCursor>,
    ) {
        let mut map = self.peer_snapshot_resumes.lock();
        let key = (remote.clone(), origin.clone());
        match cursor {
            Some(c) => {
                map.insert(key, c);
            }
            None => {
                map.remove(&key);
            }
        }
    }

    fn peer_snapshot_resume(&self, remote: &PeerId, origin: &PeerId) -> Option<SnapshotCursor> {
        self.peer_snapshot_resumes
            .lock()
            .get(&(remote.clone(), origin.clone()))
            .cloned()
    }

    fn record_issued_snapshot(&self, remote: &PeerId, origin: &PeerId, snapshot_id: u64) {
        let mut map = self.issued_snapshots.lock();
        let ids = map.entry((remote.clone(), origin.clone())).or_default();
        if let Some(pos) = ids.iter().position(|&sid| sid == snapshot_id) {
            ids.remove(pos);
        }
        ids.push_back(snapshot_id);
        while ids.len() > MAX_ISSUED_SNAPSHOTS_PER_PAIR {
            ids.pop_front();
        }
    }

    fn is_issued_snapshot(&self, remote: &PeerId, origin: &PeerId, snapshot_id: u64) -> bool {
        self.issued_snapshots
            .lock()
            .get(&(remote.clone(), origin.clone()))
            .is_some_and(|ids| ids.contains(&snapshot_id))
    }

    fn retain_issued_snapshot(&self, remote: &PeerId, origin: &PeerId, snapshot_id: u64) {
        let mut map = self.issued_snapshots.lock();
        let key = (remote.clone(), origin.clone());
        if let Some(ids) = map.get_mut(&key) {
            ids.retain(|&sid| sid == snapshot_id);
            if ids.is_empty() {
                map.remove(&key);
            }
        }
    }

    fn clear_issued_snapshots(&self, remote: &PeerId, origin: &PeerId) {
        self.issued_snapshots
            .lock()
            .remove(&(remote.clone(), origin.clone()));
    }

    fn clear_snapshot_backoff(&self, remote: &PeerId, origin: &PeerId) {
        self.snapshot_backoff
            .lock()
            .remove(&(remote.clone(), origin.clone()));
    }

    fn pin_now(&self) -> Instant {
        #[cfg(test)]
        {
            Instant::now() + *self.snapshot_pin_clock_offset.lock()
        }
        #[cfg(not(test))]
        {
            Instant::now()
        }
    }

    /// Pin `session_log` pruning at or below `start_seq` for an active or
    /// resumable chunked snapshot of `self.me` to `remote`, refreshing its
    /// progress timestamp.
    pub(crate) fn pin_snapshot(&self, remote: &PeerId, start_seq: u64) {
        let now = self.pin_now();
        self.snapshot_pins.lock().insert(
            remote.clone(),
            SnapshotPin {
                start_seq,
                last_progress: now,
                replaying: false,
            },
        );
    }

    fn set_snapshot_replaying(&self, remote: &PeerId, replaying: bool) {
        if let Some(pin) = self.snapshot_pins.lock().get_mut(remote) {
            pin.replaying = replaying;
            if replaying {
                pin.last_progress = self.pin_now();
            }
        }
    }

    /// Clear `remote`'s chunked-snapshot prune pin once its snapshot (and
    /// post-snapshot log replay) is finished.
    pub(crate) fn clear_snapshot_pin(&self, remote: &PeerId) {
        self.snapshot_pins.lock().remove(remote);
    }

    /// Minimum `start_seq` pinned by active or resumable chunked snapshots of
    /// `self.me`, dropping any pin idle for at least `ttl` or whose gap from
    /// `head` exceeds `max_pin_rows`.
    pub(crate) fn snapshot_pin_floor(
        &self,
        head: i64,
        ttl: Duration,
        max_pin_rows: i64,
    ) -> Option<i64> {
        #[cfg(test)]
        let max_pin_rows = self.snapshot_pin_max_rows.lock().unwrap_or(max_pin_rows);
        let now = self.pin_now();
        let mut expired: Vec<(PeerId, u64, Duration)> = Vec::new();
        let mut exceeded: Vec<(PeerId, u64, i64)> = Vec::new();
        let floor = {
            let mut pins = self.snapshot_pins.lock();
            pins.retain(|remote, pin| {
                let idle = now.saturating_duration_since(pin.last_progress);
                if idle >= ttl {
                    expired.push((remote.clone(), pin.start_seq, idle));
                    return false;
                }
                let start_seq = i64::try_from(pin.start_seq).unwrap_or(i64::MAX);
                let gap = head.saturating_sub(start_seq);
                if gap > max_pin_rows {
                    exceeded.push((remote.clone(), pin.start_seq, gap));
                    return false;
                }
                true
            });
            pins.values()
                .map(|p| i64::try_from(p.start_seq).unwrap_or(i64::MAX))
                .min()
        };
        for (remote, start_seq, idle) in expired {
            tracing::info!(
                "sessions: expired chunked snapshot log pin for {remote} at start_seq {start_seq} \
                 after {} s without progress (ttl {} s)",
                idle.as_secs(),
                ttl.as_secs(),
            );
        }
        for (remote, start_seq, gap) in exceeded {
            tracing::warn!(
                "sessions: dropping chunked snapshot log pin for {remote} at start_seq {start_seq}: \
                 log gap {gap} rows exceeds safety ceiling {max_pin_rows} rows (head {head}); \
                 snapshot will restart from zero if not yet finished",
            );
        }
        floor
    }

    /// Drop `snapshot_runs` entries idle for [`crate::prune::SNAPSHOT_PIN_TTL`]:
    /// their resume window is gone, so they would only leak.
    fn prune_snapshot_runs(&self) {
        let now = self.pin_now();
        self.snapshot_runs.lock().retain(|_, r| {
            now.saturating_duration_since(r.last_progress) < crate::prune::SNAPSHOT_PIN_TTL
        });
    }

    /// Tests: advance the synthetic clock used to check chunked-snapshot pin TTLs.
    #[cfg(test)]
    pub(crate) fn advance_snapshot_pin_clock(&self, by: Duration) {
        *self.snapshot_pin_clock_offset.lock() += by;
    }

    /// Tests: override [`crate::prune::SNAPSHOT_PIN_MAX_ROWS`].
    #[cfg(test)]
    pub(crate) fn set_snapshot_pin_max_rows(&self, max_rows: i64) {
        *self.snapshot_pin_max_rows.lock() = Some(max_rows);
    }

    /// Tests: inspect `remote`'s currently pinned `start_seq`, if any.
    #[cfg(test)]
    pub(crate) fn snapshot_pin(&self, remote: &PeerId) -> Option<u64> {
        self.snapshot_pins.lock().get(remote).map(|p| p.start_seq)
    }

    /// Cached on-disk `sessions.sqlite` path for dedicated read-snapshot
    /// connections (resolved once if not already seeded from `Runtime::data_dir`).
    async fn snapshot_db_path(&self) -> anyhow::Result<std::path::PathBuf> {
        if let Some(p) = self.db_path.lock().clone() {
            return Ok(p);
        }
        let resolved = snapshot::resolve_db_path(&self.store).await?;
        *self.db_path.lock() = Some(resolved.clone());
        Ok(resolved)
    }

    /// Record what `remote` authoritatively holds from its `Hello`, resetting
    /// any snapshot circuit breaker whose `target_seq` is now confirmed.
    fn learn_confirmed_hello(&self, remote: &PeerId, theirs: &[(PeerId, u64)]) {
        let mut confirmed = self.peer_confirmed.lock();
        confirmed.retain(|(r, _), _| r != remote);
        for (origin, seq) in theirs {
            confirmed.insert((remote.clone(), origin.clone()), *seq);
            if *origin == self.me {
                let mut pins = self.snapshot_pins.lock();
                if let Some(pin) = pins.get_mut(remote)
                    && *seq > pin.start_seq
                {
                    if pin.replaying {
                        pin.start_seq = *seq;
                        pin.last_progress = self.pin_now();
                    } else {
                        pins.remove(remote);
                    }
                }
            }
        }
        let mut map = self.snapshot_backoff.lock();
        for (origin, seq) in theirs {
            if map
                .get(&(remote.clone(), origin.clone()))
                .is_some_and(|e| *seq >= e.target_seq)
            {
                map.remove(&(remote.clone(), origin.clone()));
            }
        }
    }

    /// Record a `Msg::Ack { origin, seq }` from `remote`, resetting any
    /// snapshot circuit breaker whose `target_seq` is now covered. Returns
    /// `true` if `seq` strictly advanced `remote`'s confirmed cursor (or
    /// confirmed an initial cursor for `origin`).
    fn record_confirmed_ack(&self, remote: &PeerId, origin: &PeerId, seq: u64) -> bool {
        let key = (remote.clone(), origin.clone());
        let mut confirmed = self.peer_confirmed.lock();
        let prev = confirmed.get(&key).copied();
        let advanced = prev.is_none_or(|p| seq > p);
        confirmed.insert(key.clone(), prev.map_or(seq, |p| p.max(seq)));
        let mut map = self.snapshot_backoff.lock();
        if map.get(&key).is_some_and(|e| seq >= e.target_seq) {
            map.remove(&key);
        }
        if *origin == self.me {
            let mut pins = self.snapshot_pins.lock();
            if let Some(pin) = pins.get_mut(remote)
                && seq > pin.start_seq
            {
                if pin.replaying {
                    pin.start_seq = seq;
                    pin.last_progress = self.pin_now();
                } else {
                    pins.remove(remote);
                }
            }
        }
        advanced
    }

    /// Remaining circuit-breaker backoff for snapshotting `origin` to `remote`,
    /// or `None` if an attempt is allowed now.
    fn snapshot_backoff_remaining(&self, remote: &PeerId, origin: &PeerId) -> Option<Duration> {
        let map = self.snapshot_backoff.lock();
        let entry = map.get(&(remote.clone(), origin.clone()))?;
        entry.next_allowed.checked_duration_since(Instant::now())
    }

    /// Record a failed, timed-out, or interrupted snapshot attempt: double the
    /// backoff delay (min → max) and log one `WARN` per backoff step rather
    /// than per attempt.
    fn record_snapshot_failure(
        &self,
        remote: &PeerId,
        origin: &PeerId,
        target_seq: u64,
        reason: &str,
    ) {
        let (min, max) = *self.snapshot_backoff_bounds.lock();
        let (failures, delay, warn) = {
            let mut map = self.snapshot_backoff.lock();
            let entry = map
                .entry((remote.clone(), origin.clone()))
                .or_insert_with(|| SnapshotBackoff {
                    failures: 0,
                    delay: min,
                    next_allowed: Instant::now(),
                    last_warned_delay: None,
                    target_seq,
                });
            entry.failures = entry.failures.saturating_add(1);
            entry.delay = if entry.failures == 1 {
                min
            } else {
                entry.delay.saturating_mul(2).min(max)
            };
            entry.next_allowed = Instant::now() + entry.delay;
            entry.target_seq = target_seq;
            let should_warn = entry.last_warned_delay != Some(entry.delay);
            if should_warn {
                entry.last_warned_delay = Some(entry.delay);
            }
            (entry.failures, entry.delay, should_warn)
        };
        if warn {
            self.emit_snapshot_backoff_warn(remote, origin, failures, delay, reason);
        } else {
            tracing::debug!(
                "sessions: snapshot of {origin} to {remote} failed (attempt {failures}, {reason}); \
                 backoff remains {} s [{}]",
                delay.as_secs(),
                self.cursors_line(remote)
            );
        }
    }

    fn emit_snapshot_backoff_warn(
        &self,
        remote: &PeerId,
        origin: &PeerId,
        failures: u32,
        delay: Duration,
        reason: &str,
    ) {
        #[cfg(test)]
        self.snapshot_warns.fetch_add(1, Ordering::Relaxed);
        tracing::warn!(
            "sessions: snapshot of {origin} to {remote} failed (attempt {failures}, {reason}); \
             backing off {} s before next snapshot attempt [{}]",
            delay.as_secs(),
            self.cursors_line(remote)
        );
    }

    /// Wake every stream to ship whatever is unshipped.
    pub fn kick(&self) {
        self.kick.notify_waiters();
    }

    /// Every origin we hold rows for and how far: our committed log head,
    /// then every applied cursor. Our own origin is offered even at head 0
    /// when we own sessions (a migrated store that has not written since:
    /// its peers bootstrap from a snapshot current to seq 0); a cursor row
    /// at 0 is likewise "held" — the row exists only once a snapshot landed.
    /// Origins in `omit` are left out: the peer answers with a snapshot.
    async fn held_here(&self, omit: &HashSet<PeerId>) -> anyhow::Result<Vec<(PeerId, u64)>> {
        let mut out = Vec::new();
        let head = u64::try_from(self.store.log_head()).unwrap_or(0);
        if head > 0 || self.store.owns_sessions().await? {
            out.push((self.me.clone(), head));
        }
        for c in self.store.cursors().await? {
            if c.peer.is_empty()
                && c.origin != self.me.0
                && !omit.contains(&PeerId(c.origin.clone()))
            {
                out.push((PeerId(c.origin), u64::try_from(c.seq).unwrap_or(0)));
            }
        }
        Ok(out)
    }

    /// Row `seq` of `origin` failed to apply: what the stream's error says
    /// happens next. The same seq failing [`APPLY_TRIES`] times asks for a
    /// snapshot of the origin, at most once per [`RESNAP_EVERY`]; otherwise
    /// the next stream retries from the cursor (the dialer backs off).
    fn apply_failed(&self, origin: &PeerId, seq: u64) -> String {
        let mut fails = self.fails.lock();
        let f = fails.entry(origin.clone()).or_default();
        if f.seq == seq {
            f.count += 1;
        } else {
            (f.seq, f.count) = (seq, 1);
        }
        if f.count < APPLY_TRIES {
            return format!(
                "failure {} of {APPLY_TRIES}; the next stream retries from the cursor",
                f.count
            );
        }
        if f.asked.is_some_and(|t| t.elapsed() < RESNAP_EVERY) {
            return format!(
                "failed {} times; a snapshot of {origin} was asked less than {} h ago, so the \
                 next stream retries from the cursor",
                f.count,
                RESNAP_EVERY.as_secs() / 3600
            );
        }
        (f.asked, f.count) = (Some(Instant::now()), 0);
        self.resnap.lock().insert(origin.clone());
        format!("failed {APPLY_TRIES} times; the next hello asks for a snapshot of {origin}")
    }

    /// Our applied cursor for `origin`; `None` when no snapshot or row of it
    /// ever landed here.
    async fn cursor(&self, origin: &PeerId) -> anyhow::Result<Option<u64>> {
        Ok(self
            .store
            .cursors()
            .await?
            .into_iter()
            .find(|c| c.origin == origin.0 && c.peer.is_empty())
            .map(|c| u64::try_from(c.seq).unwrap_or(0)))
    }

    /// A `Hello` is authoritative about what `remote` holds: replace.
    fn learn(&self, remote: &PeerId, theirs: &[(PeerId, u64)]) {
        self.held
            .lock()
            .insert(remote.clone(), theirs.iter().cloned().collect());
    }

    /// Record that `remote` holds `origin` up to `seq`.
    fn mark(&self, remote: &PeerId, origin: &PeerId, seq: u64) {
        let mut held = self.held.lock();
        let slot = held
            .entry(remote.clone())
            .or_default()
            .entry(origin.clone())
            .or_insert(0);
        *slot = (*slot).max(seq);
    }

    fn holds(&self, remote: &PeerId, origin: &PeerId) -> u64 {
        self.held
            .lock()
            .get(remote)
            .and_then(|m| m.get(origin))
            .copied()
            .unwrap_or(0)
    }

    /// The snapshot requests a `Hello` to `remote` carries: of `remote`'s
    /// own origin, or of an origin its last `Hello` said it holds. The rest
    /// stay pending for a peer that can answer them.
    fn take_resnap(&self, remote: &PeerId) -> HashSet<PeerId> {
        let holds: HashSet<PeerId> = self
            .held
            .lock()
            .get(remote)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let mut resnap = self.resnap.lock();
        let (asked, rest) = std::mem::take(&mut *resnap)
            .into_iter()
            .partition(|o| o == remote || holds.contains(o));
        *resnap = rest;
        asked
    }

    fn origin_lock(&self, origin: &PeerId) -> Arc<tokio::sync::Mutex<()>> {
        self.origins
            .lock()
            .entry(origin.clone())
            .or_default()
            .clone()
    }

    /// The pending row right after `cursor`, if any; drops what fell behind.
    fn take_pending(&self, origin: &PeerId, cursor: u64) -> Option<LogRow> {
        let mut pending = self.pending.lock();
        let (_, map) = pending.get_mut(origin)?;
        while map.first_key_value().is_some_and(|(s, _)| *s <= cursor) {
            map.pop_first();
        }
        let next = map.remove(&(cursor + 1));
        if map.is_empty() {
            pending.remove(origin);
        }
        next
    }

    async fn publish(&self, ev: AgentEvent) {
        if let Some(rt) = &self.rt {
            rt.publish(ev).await;
        }
    }

    async fn owner_changed(&self, session: SessionId, owner: String, epoch: u32) {
        let here = owner == self.me.0;
        self.publish(AgentEvent::SessionOwnerChanged {
            session,
            owner,
            epoch,
            here,
            moved_from: None,
        })
        .await;
    }

    fn track(&self, remote: &PeerId, f: impl FnOnce(&mut PeerSync)) {
        f(&mut self.status.lock().entry(remote.clone()).or_default().sync);
    }

    /// The sync-status surface: one entry per peer a stream ran with since
    /// start, plus an empty one for every `connected` peer without one.
    /// In memory only (no store read).
    pub fn sync_status(&self, connected: &[PeerId]) -> Vec<PeerSync> {
        let head = u64::try_from(self.store.log_head()).unwrap_or(0);
        let status = self.status.lock();
        let mut out: Vec<PeerSync> = status
            .iter()
            .map(|(p, t)| (p, t.sync.clone()))
            .chain(
                connected
                    .iter()
                    .filter(|p| !status.contains_key(*p))
                    .map(|p| (p, PeerSync::default())),
            )
            .map(|(p, mut s)| {
                s.peer = p.0.clone();
                s.head = head;
                s.behind_out = s.acked.map(|a| head.saturating_sub(a));
                s.behind_in = s
                    .peer_head
                    .map(|h| h.saturating_sub(s.applied.unwrap_or(0)));
                s
            })
            .collect();
        out.sort_by(|a, b| a.peer.cmp(&b.peer));
        out
    }

    /// The `mesh_peers` text for `peer` ([`PeerSync::line`]).
    pub fn peer_note(&self, peer: &str) -> Option<String> {
        self.sync_status(&[])
            .into_iter()
            .find(|s| s.peer == peer)
            .map(|s| s.line())
    }

    /// Our position against `remote`'s, for a log line.
    fn cursors_line(&self, remote: &PeerId) -> String {
        let s = self
            .sync_status(&[])
            .into_iter()
            .find(|s| s.peer == remote.0)
            .unwrap_or_default();
        let num = |v: Option<u64>| v.map_or_else(|| "?".to_owned(), |v| v.to_string());
        format!(
            "our head {}, {remote} acked {}; we applied {} of its {}",
            s.head,
            num(s.acked),
            num(s.applied),
            num(s.peer_head)
        )
    }

    /// Log a sessions-stream failure with `remote` at WARN and keep it for
    /// the status surface. The first of a (peer, phase, kind) logs at once,
    /// repeats at most every [`REPORT_EVERY`] with how many were held back;
    /// `then` says what happens next.
    pub(crate) fn report(&self, remote: &PeerId, phase: Phase, err: &anyhow::Error, then: &str) {
        let phase_name = phase.to_string();
        let text = err
            .chain()
            .map(ToString::to_string)
            .filter(|c| *c != phase_name)
            .collect::<Vec<_>>()
            .join(": ");
        self.track(remote, |s| {
            s.last_error = Some(format!("{phase}: {text}"));
            s.last_error_at = Some(now_text());
        });
        let kind: String = text
            .chars()
            .filter(|c| !c.is_ascii_digit())
            .take(120)
            .collect();
        let held_back = {
            use std::collections::hash_map::Entry;
            match self.reports.lock().entry((remote.clone(), phase, kind)) {
                Entry::Occupied(mut seen) => {
                    let (at, n) = seen.get_mut();
                    if at.elapsed() < REPORT_EVERY {
                        *n += 1;
                        return;
                    }
                    *at = Instant::now();
                    std::mem::take(n)
                }
                Entry::Vacant(first) => {
                    first.insert((Instant::now(), 0));
                    0
                }
            }
        };
        let again = if held_back > 0 {
            format!(" ({held_back} more like it since the last report)")
        } else {
            String::new()
        };
        tracing::warn!(
            "sessions: {phase} with {remote} failed: {text} [{}]; {then}{again}",
            self.cursors_line(remote)
        );
    }

    /// A stream with `remote` finished: report how (an error at WARN with its
    /// phase, a clean close at INFO), rate-limited as [`Node::report`].
    fn ended(&self, remote: &PeerId, r: &anyhow::Result<()>) {
        match r {
            Err(e) => {
                let phase = e.downcast_ref::<Phase>().copied().unwrap_or(Phase::Stream);
                self.report(remote, phase, e, "the stream ended; the dialer resyncs");
            }
            Ok(()) => tracing::info!(
                "sessions: stream with {remote} closed by the peer [{}]",
                self.cursors_line(remote)
            ),
        }
    }
}

/// While alive: a stream with `remote` is up (status surface).
struct Up<'a> {
    node: &'a Node,
    remote: PeerId,
}

impl<'a> Up<'a> {
    fn new(node: &'a Node, remote: &PeerId) -> Self {
        let mut status = node.status.lock();
        let t = status.entry(remote.clone()).or_default();
        t.streams += 1;
        if !t.sync.up {
            t.sync.up = true;
            t.sync.since = Some(now_text());
        }
        Self {
            node,
            remote: remote.clone(),
        }
    }
}

impl Drop for Up<'_> {
    fn drop(&mut self) {
        let mut status = self.node.status.lock();
        if let Some(t) = status.get_mut(&self.remote) {
            t.streams = t.streams.saturating_sub(1);
            if t.streams == 0 {
                t.sync.up = false;
                t.sync.since = Some(now_text());
            }
        }
    }
}

/// The stream under the codec, counting the bytes the transport took: the
/// writer's progress, which the stall timer watches.
struct Counted {
    inner: Box<dyn ByteStream>,
    written: Arc<AtomicU64>,
}

impl AsyncRead for Counted {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Counted {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let r = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = &r {
            self.written.fetch_add(*n as u64, Ordering::Relaxed);
        }
        r
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Serves any bytes already buffered in `Framed::read_buf` during the `Hello`
/// exchange before delegating to `inner`, so `FramedRead` always wakes and
/// decodes pipelined frames immediately instead of waiting for new I/O.
struct PrependRead<R> {
    prefix: BytesMut,
    inner: R,
}

impl<R: AsyncRead + Unpin> AsyncRead for PrependRead<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if !self.prefix.is_empty() {
            let n = self.prefix.len().min(buf.remaining());
            buf.put_slice(&self.prefix[..n]);
            self.prefix.advance(n);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

type InboundStream = FramedRead<PrependRead<ReadHalf<Counted>>, LengthDelimitedCodec>;
type OutboundSink = FramedWrite<WriteHalf<Counted>, LengthDelimitedCodec>;

/// Split `framed` over a [`Counted`] stream into independent read/write codec
/// halves (preserving any already-buffered bytes), plus its outbound byte counter.
fn split_counted(framed: Stream) -> (OutboundSink, InboundStream, Arc<AtomicU64>) {
    let written = Arc::new(AtomicU64::new(0));
    let parts = framed.into_parts();
    let (read_half, write_half) = tokio::io::split(Counted {
        inner: parts.io,
        written: written.clone(),
    });
    let inbound = FramedRead::new(
        PrependRead {
            prefix: parts.read_buf,
            inner: read_half,
        },
        LengthDelimitedCodec::builder()
            .max_frame_length(MAX_FRAME)
            .new_codec(),
    );
    let mut sink = FramedWrite::new(
        write_half,
        LengthDelimitedCodec::builder()
            .max_frame_length(MAX_FRAME)
            .new_codec(),
    );
    sink.write_buffer_mut().extend_from_slice(&parts.write_buf);
    (sink, inbound, written)
}

/// Non-blocking coalescing queue of cumulative [`Msg::Ack`] replies per origin
/// so the applier/reader never blocks on outbound backpressure when sending acks.
#[derive(Default)]
struct AckQueue {
    pending: Mutex<HashMap<PeerId, u64>>,
    notify: Notify,
}

impl AckQueue {
    fn push(&self, origin: PeerId, seq: u64) {
        let mut map = self.pending.lock();
        let slot = map.entry(origin).or_insert(0);
        *slot = (*slot).max(seq);
        drop(map);
        self.notify.notify_one();
    }

    fn take_all(&self) -> Vec<(PeerId, u64)> {
        let mut map = self.pending.lock();
        if map.is_empty() {
            return Vec::new();
        }
        map.drain().collect()
    }
}

/// Coalesced persistence slot for `session_cursors(me, remote)` advanced by
/// incoming `Msg::Ack` / final `Msg::SnapshotAck`, so the stream reader never
/// blocks on the SQLite write connection.
#[derive(Default)]
struct PendingCursor {
    seq: Mutex<Option<u64>>,
    notify: Notify,
}

impl PendingCursor {
    fn set(&self, seq: u64) {
        let mut slot = self.seq.lock();
        *slot = Some(slot.map_or(seq, |cur| cur.max(seq)));
        drop(slot);
        self.notify.notify_one();
    }

    fn take(&self) -> Option<u64> {
        self.seq.lock().take()
    }
}

/// Aborts a spawned child task if the owning future is dropped before
/// explicitly completing it.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The writing half of a stream, and the replies (acks) the applier queued for
/// it; replies go out ahead of every frame the writer sends.
struct Out {
    node: Arc<Node>,
    remote: PeerId,
    sink: OutboundSink,
    /// Control replies (`SnapshotAck`, `HarnessAck`) queued without blocking.
    control_replies: mpsc::UnboundedReceiver<Msg>,
    /// Coalesced cumulative `Msg::Ack` replies queued without blocking.
    ack_queue: Arc<AckQueue>,
    /// Chunked-snapshot acks forwarded from the reading half.
    snap_acks: mpsc::Receiver<(PeerId, SnapshotCursor, bool)>,
    /// Peer's advertised capability bitmask from its `Hello`.
    peer_caps: u32,
    /// Whether this stream has already warned that the peer lacks
    /// [`CAP_CHUNKED_SNAPSHOT`].
    warned_no_chunked: bool,
    /// Bytes the transport took on this stream ([`Counted`]).
    written: Arc<AtomicU64>,
}

impl Out {
    fn peer_supports_chunked(&self) -> bool {
        (self.peer_caps & CAP_CHUNKED_SNAPSHOT) != 0
            && (self.node.caps() & CAP_CHUNKED_SNAPSHOT) != 0
    }

    fn peer_supports_row_chunks(&self) -> bool {
        (self.peer_caps & CAP_ROW_CHUNKS) != 0 && (self.node.caps() & CAP_ROW_CHUNKS) != 0
    }

    /// Flush all queued control replies and coalesced log acks.
    async fn drain_replies(&mut self) -> anyhow::Result<()> {
        while let Ok(reply) = self.control_replies.try_recv() {
            self.put(&reply).await?;
        }
        for (origin, seq) in self.ack_queue.take_all() {
            self.put(&Msg::Ack { origin, seq }).await?;
        }
        Ok(())
    }

    /// Send the queued replies, then `msg`.
    async fn send(&mut self, msg: Msg) -> anyhow::Result<()> {
        self.drain_replies().await?;
        self.put(&msg).await
    }

    /// Wait for the peer's [`Msg::SnapshotAck`] matching `(origin, expected, expected_done)`
    /// while continuing to drain outbound replies so bidirectional sync never deadlocks.
    async fn wait_snapshot_ack(
        &mut self,
        origin: &PeerId,
        expected: &SnapshotCursor,
        expected_done: bool,
    ) -> anyhow::Result<()> {
        let stall = self.node.send_stall();
        let deadline = tokio::time::Instant::now() + stall;
        loop {
            self.drain_replies().await?;
            tokio::select! {
                biased;
                Some(reply) = self.control_replies.recv() => {
                    self.put(&reply).await?;
                }
                () = self.ack_queue.notify.notified() => {
                    self.drain_replies().await?;
                }
                ack = self.snap_acks.recv() => {
                    let Some((ack_origin, ack_cursor, ack_done)) = ack else {
                        return Err(Broken("stream closed while waiting for snapshot chunk ack".into()).into());
                    };
                    if ack_origin == *origin
                        && ack_cursor == *expected
                        && ack_done == expected_done
                    {
                        return Ok(());
                    }
                }
                () = tokio::time::sleep_until(deadline) => {
                    return Err(Broken(format!(
                        "the peer did not acknowledge a snapshot chunk for {} s",
                        stall.as_secs()
                    ))
                    .into());
                }
            }
        }
    }

    /// One frame. Over [`MAX_FRAME`] (or over [`FRAME_CAP`] for log/chunk
    /// frames when [`CAP_ROW_CHUNKS`] is negotiated) is refused before it
    /// reaches the codec (an error of what was being shipped, not of the
    /// stream). The timer is for no progress, not for the frame: while the
    /// transport takes bytes a frame may take as long as the link needs. No
    /// byte for [`SEND_WARN`] is reported; for [`SEND_STALL`], or a failed
    /// send, the stream is [`Broken`].
    async fn put(&mut self, msg: &Msg) -> anyhow::Result<()> {
        let frame = msg.encode()?;
        let len = frame.len();
        anyhow::ensure!(
            len <= MAX_FRAME,
            "a frame of {len} bytes (tag {}) is over the {MAX_FRAME}-byte limit",
            msg.tag()
        );
        if self.peer_supports_row_chunks() && matches!(msg, Msg::Log { .. } | Msg::LogChunk { .. })
        {
            anyhow::ensure!(
                len <= FRAME_CAP,
                "a frame of {len} bytes (tag {}) exceeds FRAME_CAP ({FRAME_CAP})",
                msg.tag()
            );
        }
        #[cfg(test)]
        self.node.frames_sent.lock().push((msg.tag(), len));
        let phase = match msg {
            Msg::Log { .. } | Msg::LogChunk { .. } => Phase::Ship,
            Msg::Snapshot { .. } | Msg::SnapshotChunk { .. } => Phase::Snapshot,
            Msg::Harness { .. } => Phase::Harness,
            Msg::Ack { .. } | Msg::HarnessAck { .. } | Msg::SnapshotAck { .. } => Phase::Receive,
            _ => Phase::Stream,
        };
        let stall = self.node.send_stall();
        let mut seen = (self.written.load(Ordering::Relaxed), Instant::now());
        let mut warned = false;
        let send = self.sink.send(frame);
        tokio::pin!(send);
        loop {
            match tokio::time::timeout(SEND_TICK, &mut send).await {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(e)) => return Err(Broken(e.to_string()).into()),
                Err(_) => {}
            }
            let written = self.written.load(Ordering::Relaxed);
            if written != seen.0 {
                (seen, warned) = ((written, Instant::now()), false);
                continue;
            }
            let idle = seen.1.elapsed();
            if idle >= stall {
                return Err(
                    Broken(format!("the peer took no byte for {} s", stall.as_secs())).into(),
                );
            }
            if idle >= SEND_WARN && !warned {
                warned = true;
                self.node.report(
                    &self.remote,
                    phase,
                    &anyhow::anyhow!(
                        "no byte of a {len}-byte frame (tag {}) taken for {} s, waiting for the \
                         peer to read; {written} bytes sent on this stream",
                        msg.tag(),
                        idle.as_secs(),
                    ),
                    &format!(
                        "still waiting; the stream ends after {} s without progress",
                        stall.as_secs()
                    ),
                );
            }
        }
    }
}

/// RAII guard for one outbound snapshot attempt: records a circuit-breaker
/// failure on drop unless [`Self::disarm`] was called (once durable progress
/// is confirmed), so both errors and `tokio::select!` cancellation (peer
/// closed before chunk 1 ack) back off.
struct SnapshotAttemptGuard {
    node: Arc<Node>,
    remote: PeerId,
    origin: PeerId,
    target_seq: u64,
    done: bool,
    reason: &'static str,
}

impl SnapshotAttemptGuard {
    fn new(node: &Arc<Node>, remote: &PeerId, origin: &PeerId, target_seq: u64) -> Self {
        Self {
            node: node.clone(),
            remote: remote.clone(),
            origin: origin.clone(),
            target_seq,
            done: false,
            reason: "stream closed before completion",
        }
    }

    fn set_reason(&mut self, reason: &'static str) {
        self.reason = reason;
    }

    /// Durable progress was confirmed (e.g. at least one chunk acked); do not
    /// trip the circuit breaker if the stream later drops.
    fn disarm(&mut self) {
        self.done = true;
    }
}

impl Drop for SnapshotAttemptGuard {
    fn drop(&mut self) {
        if !self.done {
            self.node.record_snapshot_failure(
                &self.remote,
                &self.origin,
                self.target_seq,
                self.reason,
            );
        }
    }
}

/// RAII guard keeping `PeerSync.snapshot` accurate across errors and task
/// cancellations: if a running chunked snapshot ends without calling
/// [`Self::finish`], its displayed state transitions from `"running"` to
/// `"failed"` and stays visible until the next snapshot starts. Keyed by
/// its stream: an older stream ending after a newer one started to the same
/// remote leaves the newer one's `"running"` alone.
struct SnapshotProgressGuard {
    node: Arc<Node>,
    remote: PeerId,
    stream: u64,
    finished: bool,
}

impl SnapshotProgressGuard {
    fn start(node: &Arc<Node>, remote: &PeerId, progress: SnapshotProgress) -> Self {
        let stream = node.snapshot_streams.fetch_add(1, Ordering::Relaxed);
        node.snapshot_display.lock().insert(remote.clone(), stream);
        node.track(remote, |s| {
            s.snapshot = Some(progress);
        });
        Self {
            node: node.clone(),
            remote: remote.clone(),
            stream,
            finished: false,
        }
    }

    fn finish(&mut self) {
        self.finished = true;
    }
}

impl Drop for SnapshotProgressGuard {
    fn drop(&mut self) {
        let mine = {
            let mut display = self.node.snapshot_display.lock();
            let mine = display.get(&self.remote) == Some(&self.stream);
            if mine {
                display.remove(&self.remote);
            }
            mine
        };
        if mine && !self.finished {
            self.node.track(&self.remote, |s| {
                if let Some(snap) = s.snapshot.as_mut()
                    && snap.state == SnapshotState::Running
                {
                    snap.state = SnapshotState::Failed;
                }
            });
        }
    }
}

/// A shipping result: `Ok(true)` shipped; `Ok(false)` skipped (e.g. circuit
/// breaker active) or non-stream failure reported (the stream goes on, the
/// caller retries); a broken stream is the stream's error, with `phase`.
fn survive(
    node: &Node,
    remote: &PeerId,
    phase: Phase,
    r: anyhow::Result<()>,
) -> anyhow::Result<bool> {
    survive_bool(node, remote, phase, r.map(|()| true))
}

fn survive_bool(
    node: &Node,
    remote: &PeerId,
    phase: Phase,
    r: anyhow::Result<bool>,
) -> anyhow::Result<bool> {
    match r {
        Ok(shipped) => Ok(shipped),
        Err(e) if e.downcast_ref::<Broken>().is_some() => Err(phased(e, phase)),
        Err(e) => {
            node.report(
                remote,
                phase,
                &e,
                "the stream goes on; retried every minute",
            );
            Ok(false)
        }
    }
}

/// The symmetric protocol on one stream to `remote`, opened or accepted.
pub async fn run_stream(
    node: &Arc<Node>,
    remote: PeerId,
    stream: Box<dyn ByteStream>,
) -> anyhow::Result<()> {
    run_stream_tracked(node, remote, stream).await.0
}

/// [`run_stream`] also returning `true` when at least one `Msg::Ack` advanced
/// a cursor (either direction) during the stream's lifetime.
pub(crate) async fn run_stream_tracked(
    node: &Arc<Node>,
    remote: PeerId,
    stream: Box<dyn ByteStream>,
) -> (anyhow::Result<()>, bool) {
    run(node, remote, crate::events::framed(stream), None).await
}

/// [`run_stream`] on an accepted stream whose first frame (their `Hello`)
/// the dispatcher already read to tell shipping from an events subscription.
pub async fn run_from(
    node: &Arc<Node>,
    remote: PeerId,
    framed: Stream,
    first: Msg,
) -> anyhow::Result<()> {
    run(node, remote, framed, Some(first)).await.0
}

/// [`stream`], its end reported ([`Node::ended`]).
async fn run(
    node: &Arc<Node>,
    remote: PeerId,
    framed: Stream,
    first: Option<Msg>,
) -> (anyhow::Result<()>, bool) {
    if node.me.0.is_empty() {
        return (
            Err(anyhow::anyhow!("lone engine (no engine id): nothing ships")),
            false,
        );
    }
    let progressed = Arc::new(AtomicBool::new(false));
    let r = stream(node, &remote, framed, first, &progressed).await;
    node.ended(&remote, &r);
    (r, progressed.load(Ordering::Relaxed))
}

async fn stream(
    node: &Arc<Node>,
    remote: &PeerId,
    mut framed: Stream,
    first: Option<Msg>,
    progressed: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    #[cfg(test)]
    node.stream_starts.fetch_add(1, Ordering::Relaxed);
    // Subscribe before reading the cursors so nothing falls between.
    let mut relay = node.relay.subscribe();
    let mut log = node.store.log_watch();
    log.mark_unchanged();
    let mut harness = node.store.harness_watch();
    harness.mark_unchanged();
    let mut retry = tokio::time::interval(HARNESS_RETRY);
    retry.tick().await;

    let ours_schema = node.schema();
    let ours_caps = node.caps();
    // A snapshot request goes out with one `Hello` that can answer it (see
    // `apply_failed`, `take_resnap`).
    let asked = node.take_resnap(remote);
    for origin in &asked {
        let _ = snapshot::clear_resume(&node.store, origin).await;
    }
    let ours = node.held_here(&asked).await.context(Phase::Hello)?;
    let snapshot_resumes = if (ours_caps & CAP_CHUNKED_SNAPSHOT) != 0 {
        let db_path = node.snapshot_db_path().await.context(Phase::Hello)?;
        snapshot::load_resumes(&node.store, Some(&db_path), Some(remote))
            .await
            .context(Phase::Hello)?
    } else {
        Vec::new()
    };
    framed
        .send(
            Msg::Hello {
                cursors: ours.clone(),
                schema: Some(ours_schema),
                caps: ours_caps,
                snapshot_resumes,
            }
            .encode()?,
        )
        .await
        .context(Phase::Hello)?;
    let first = match first {
        Some(m) => m,
        None => Msg::decode(
            &framed
                .next()
                .await
                .ok_or_else(|| anyhow::anyhow!("closed before hello"))
                .context(Phase::Hello)?
                .context(Phase::Hello)?,
        )
        .context(Phase::Hello)?,
    };
    let Msg::Hello {
        cursors: theirs,
        schema,
        caps: peer_caps,
        snapshot_resumes: peer_resumes,
    } = first
    else {
        return Err(
            anyhow::anyhow!("expected hello, got frame {}", first.tag()).context(Phase::Hello)
        );
    };
    node.learn(remote, &theirs);
    node.learn_confirmed_hello(remote, &theirs);
    node.learn_peer_snapshot_resumes(remote, &peer_resumes);
    let acked = theirs.iter().find(|(o, _)| *o == node.me).map(|(_, s)| *s);
    if let Some(seq) = acked {
        node.store
            .set_cursor(&node.me.0, &remote.0, i64::try_from(seq)?)
            .await
            .context(Phase::Hello)?;
    }
    // 183 R1 (E-M3): a peer on an older agent schema (or a pre-183 one,
    // which reports none) cannot apply the 53+ `sessions`/`messages`
    // columns: `sqlite3changeset_apply` skips such a table yet its cursor
    // would advance. So no log row or snapshot goes to it on this stream,
    // and no cursor of its moves; its next `Hello` (after it upgrades)
    // restarts shipping from the cursors it still holds. Harness frames
    // carry no rows and still flow. The held peer sees our newer schema in
    // our `Hello` and says so on its side.
    let hold = schema_behind(schema, ours_schema);
    let held_by_peer = schema.is_some_and(|v| v > ours_schema);
    if hold {
        tracing::warn!(
            "sessions: holding log for {remote}: its agent schema {} < ours {ours_schema}; \
             nothing of ours ships to it until it is upgraded",
            schema_label(schema),
        );
    }
    if held_by_peer {
        tracing::warn!(
            "sessions: {remote} holds its log from us: its agent schema {} > ours {ours_schema}; \
             nothing of its sessions arrives here until this engine is upgraded",
            schema_label(schema),
        );
    }
    let upgrade_required =
        ((peer_caps & CAP_CHUNKED_SNAPSHOT) == 0).then(|| upgrade_required_text(remote));
    node.track(remote, |s| {
        s.last_hello = Some(now_text());
        s.schema = schema;
        s.held = hold;
        s.held_by_peer = held_by_peer;
        s.acked = Some(acked.unwrap_or(0));
        s.applied = ours.iter().find(|(o, _)| o == remote).map(|(_, s)| *s);
        s.peer_head = theirs.iter().find(|(o, _)| o == remote).map(|(_, s)| *s);
        s.upgrade_required = upgrade_required;
    });
    let _up = Up::new(node, remote);

    let (sink, inbound, written) = split_counted(framed);
    let ack_queue = Arc::new(AckQueue::default());
    let (control_tx, control_rx) = mpsc::unbounded_channel();
    let (snap_acks_tx, snap_acks_rx) = mpsc::channel(64);
    let (work_tx, work_rx) = mpsc::channel(INBOUND_APPLY_ITEMS);
    let apply_budget = Arc::new(Semaphore::new(INBOUND_APPLY_BYTES));
    let peer_cursor = Arc::new(PendingCursor::default());
    let mut out = Out {
        node: node.clone(),
        remote: remote.clone(),
        sink,
        control_replies: control_rx,
        ack_queue: ack_queue.clone(),
        snap_acks: snap_acks_rx,
        peer_caps,
        warned_no_chunked: false,
        written,
    };

    // Run reader, applier, and writer as three independent concurrent tasks:
    // - `reader` continuously drains the transport and reassembles `LogChunk`s
    //   without touching SQLite or blocking on outbound backpressure;
    // - `applier` runs SQLite applies (`block_in_place` safe) without freezing
    //   `reader` or `writer`, and posts coalesced non-blocking `Msg::Ack`s;
    // - `writer` ships catch-up/live frames (capped at `FRAME_CAP` for capable
    //   peers) and prioritizes replies between every frame/chunk.
    let mut reader_task = AbortOnDrop(tokio::spawn(
        {
            let node = node.clone();
            let remote = remote.clone();
            let progressed = progressed.clone();
            let peer_cursor = peer_cursor.clone();
            async move {
                read_loop(
                    &node,
                    &remote,
                    inbound,
                    work_tx,
                    apply_budget,
                    snap_acks_tx,
                    peer_cursor,
                    &progressed,
                )
                .await
            }
        }
        .with_current_subscriber(),
    ));
    let mut applier_task = AbortOnDrop(tokio::spawn(
        {
            let node = node.clone();
            let remote = remote.clone();
            let progressed = progressed.clone();
            async move {
                apply_loop(
                    &node,
                    &remote,
                    work_rx,
                    ack_queue,
                    control_tx,
                    peer_cursor,
                    &progressed,
                )
                .await
            }
        }
        .with_current_subscriber(),
    ));
    let mut writer_task = AbortOnDrop(tokio::spawn(
        {
            let node = node.clone();
            let remote = remote.clone();
            async move {
            // Origins whose shipping failed on this stream: retried on `retry`,
            // their live relay skipped meanwhile.
            let mut failed: HashSet<PeerId> = HashSet::new();
            // Catch-up: every origin we hold above what they hold (none while holding).
            for (origin, seq) in ours.iter().filter(|_| !hold) {
                let after = theirs.iter().find(|(o, _)| o == origin).map(|(_, s)| *s);
                if after.is_some_and(|a| a >= *seq) {
                    continue;
                }
                if !survive_bool(
                    &node,
                    &remote,
                    Phase::CatchUp,
                    catch_up(&node, &remote, &mut out, origin, after).await,
                )? {
                    failed.insert(origin.clone());
                }
            }
            // 139 R2 D3: whatever waited for this peer while the link was down.
            survive(
                &node,
                &remote,
                Phase::Harness,
                flush_harness(&node, &remote, &mut out).await,
            )?;
            loop {
                out.drain_replies()
                    .await
                    .map_err(|e| phased(e, Phase::Receive))?;
                tokio::select! {
                    biased;
                    Some(reply) = out.control_replies.recv() => out.put(&reply).await.map_err(|e| phased(e, Phase::Receive))?,
                    () = out.ack_queue.notify.notified() => out.drain_replies().await.map_err(|e| phased(e, Phase::Receive))?,
                    changed = log.changed() => {
                        changed?;
                        if !hold && !survive_bool(&node, &remote, Phase::Ship, ship_own(&node, &remote, &mut out).await)? {
                            failed.insert(node.me.clone());
                        }
                    }
                    () = node.kick.notified() => {
                        if !hold && !survive_bool(&node, &remote, Phase::Ship, ship_own(&node, &remote, &mut out).await)? {
                            failed.insert(node.me.clone());
                        }
                    }
                    changed = harness.changed() => {
                        changed?;
                        survive(&node, &remote, Phase::Harness, flush_harness(&node, &remote, &mut out).await)?;
                    }
                    _ = retry.tick() => {
                        survive(&node, &remote, Phase::Harness, flush_harness(&node, &remote, &mut out).await)?;
                        for origin in failed.clone().iter().filter(|_| !hold) {
                            let after = (*origin == node.me).then(|| node.holds(&remote, origin));
                            if survive_bool(&node, &remote, Phase::CatchUp, catch_up(&node, &remote, &mut out, origin, after).await)? {
                                failed.remove(origin);
                            }
                        }
                    }
                    relayed = relay.recv() => match relayed {
                        Ok((origin, row)) => {
                            if hold || origin == remote || failed.contains(&origin) {
                                continue;
                            }
                            let (phase, r) = match node.holds(&remote, &origin) {
                                // They have nothing of this origin yet: bootstrap them.
                                0 => (Phase::Snapshot, send_snapshot(&node, &remote, &origin, &mut out).await),
                                held if held < row.seq => {
                                    let sent = send_relayed_row(&node, &remote, &mut out, &origin, row).await;
                                    (Phase::Ship, sent.map(|()| true))
                                }
                                _ => (Phase::Ship, Ok(true)),
                            };
                            if !survive_bool(&node, &remote, phase, r)? {
                                failed.insert(origin);
                            }
                        }
                        // Relayed rows were missed: every relayed origin they hold
                        // less of than we do gets a snapshot (none on a pair).
                        Err(broadcast::error::RecvError::Lagged(_)) if !hold => {
                            let held = node.held_here(&HashSet::new()).await.context(Phase::Ship)?;
                            for (origin, seq) in held.iter().filter(|(o, _)| *o != node.me && *o != remote) {
                                if node.holds(&remote, origin) < *seq
                                    && !survive_bool(&node, &remote, Phase::Snapshot, send_snapshot(&node, &remote, origin, &mut out).await)?
                                {
                                    failed.insert(origin.clone());
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => return Ok(()),
                    },
                }
            }
        }
        }
        .with_current_subscriber(),
    ));

    tokio::select! {
        r = &mut reader_task.0 => {
            let res = r.context("reader task panicked")?;
            match res {
                Ok(()) => {
                    // Clean EOF: drain any already-received work in `applier`
                    // before ending the stream.
                    (&mut applier_task.0)
                        .await
                        .context("applier task panicked")?
                }
                Err(e) => Err(e),
            }
        }
        r = &mut applier_task.0 => {
            let res = r.context("applier task panicked")?;
            match res {
                // `apply_loop` only exits `Ok(())` when `work_tx` was dropped
                // by `read_loop`; await `reader_task` so a `read_loop` error is
                // never masked by `apply_loop` racing to exit cleanly.
                Ok(()) => (&mut reader_task.0)
                    .await
                    .context("reader task panicked")?,
                Err(e) => Err(e),
            }
        }
        r = &mut writer_task.0 => r.context("writer task panicked")?,
    }
}

/// Bounded in-memory reassembly state for one in-flight [`Msg::LogChunk`] row
/// on a single stream; dropped automatically when the stream ends or breaks.
struct InflightChunk {
    origin: PeerId,
    seq: u64,
    prev_seq: Option<u64>,
    session_id: String,
    epoch: u32,
    hlc: String,
    total_len: usize,
    buf: Vec<u8>,
}

/// Decoded inbound work handed from `read_loop` to `apply_loop`.
enum InboundWork {
    Log {
        origin: PeerId,
        rows: Vec<LogRow>,
        prev_seq: Option<u64>,
        direct: bool,
        _permit: tokio::sync::OwnedSemaphorePermit,
    },
    SnapshotChunk {
        origin: PeerId,
        next_cursor: SnapshotCursor,
        tables: Vec<(String, Vec<u8>)>,
        done: bool,
        _permit: tokio::sync::OwnedSemaphorePermit,
    },
    Harness {
        session: String,
        kind: String,
        id: String,
        text: String,
        wrapped: String,
        _permit: tokio::sync::OwnedSemaphorePermit,
    },
    HarnessAck {
        id: String,
        error: Option<String>,
    },
}

/// Acquire a byte-budget permit from `budget` (clamped to `1..=INBOUND_APPLY_BYTES`
/// so a single reassembled row up to `ROW_MAX` never deadlocks).
async fn acquire_apply_permit(
    budget: &Arc<Semaphore>,
    bytes: usize,
) -> anyhow::Result<tokio::sync::OwnedSemaphorePermit> {
    let permits = u32::try_from(bytes.clamp(1, INBOUND_APPLY_BYTES)).unwrap_or(u32::MAX);
    budget
        .clone()
        .acquire_many_owned(permits)
        .await
        .map_err(|_| anyhow::anyhow!("inbound apply budget closed"))
}

/// The reading half: continuously drains `inbound`, handles fast-path control
/// acks in memory, reassembles [`Msg::LogChunk`] rows (at most one in flight,
/// verified by SHA-256), and forwards SQLite work to [`apply_loop`].
#[allow(clippy::too_many_arguments)]
async fn read_loop(
    node: &Arc<Node>,
    remote: &PeerId,
    mut inbound: InboundStream,
    work_tx: mpsc::Sender<InboundWork>,
    apply_budget: Arc<Semaphore>,
    snap_acks: mpsc::Sender<(PeerId, SnapshotCursor, bool)>,
    peer_cursor: Arc<PendingCursor>,
    progressed: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let mut warned_legacy_rx = false;
    let mut inflight: Option<InflightChunk> = None;
    while let Some(bytes) = inbound.next().await {
        let msg = Msg::decode(&bytes.context(Phase::Receive)?).context(Phase::Receive)?;
        match msg {
            Msg::Hello { .. } => {}
            Msg::Log { origin, rows } => {
                let Some(last) = rows.last().map(|r| r.seq) else {
                    continue;
                };
                if origin == node.me {
                    continue;
                }
                node.mark(remote, &origin, last);
                if origin == *remote {
                    node.track(remote, |s| {
                        s.peer_head = Some(s.peer_head.unwrap_or(0).max(last))
                    });
                }
                let payload_bytes: usize = rows.iter().map(|r| r.changeset.len()).sum();
                let permit = acquire_apply_permit(&apply_budget, payload_bytes)
                    .await
                    .context(Phase::Receive)?;
                if work_tx
                    .send(InboundWork::Log {
                        direct: origin == *remote,
                        origin,
                        rows,
                        prev_seq: None,
                        _permit: permit,
                    })
                    .await
                    .is_err()
                {
                    return Ok(());
                }
            }
            Msg::LogChunk {
                origin,
                seq,
                prev_seq,
                session_id,
                epoch,
                hlc,
                offset,
                total_len,
                sha256,
                bytes,
            } => {
                if total_len > u64::try_from(ROW_MAX).unwrap_or(u64::MAX) {
                    return Err(anyhow::anyhow!(
                        "LogChunk of {origin} seq {seq} declares total_len {total_len} > ROW_MAX ({ROW_MAX})"
                    )
                    .context(Phase::Receive));
                }
                let total_len = usize::try_from(total_len).context(Phase::Receive)?;
                let offset = usize::try_from(offset).context(Phase::Receive)?;
                let end = offset
                    .checked_add(bytes.len())
                    .filter(|&e| e <= total_len)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "LogChunk of {origin} seq {seq} out of bounds (offset {offset}, len {}, total {total_len})",
                            bytes.len()
                        )
                    })
                    .context(Phase::Receive)?;
                if total_len > 0 && bytes.is_empty() {
                    return Err(anyhow::anyhow!(
                        "empty LogChunk for non-empty row {origin} seq {seq}"
                    )
                    .context(Phase::Receive));
                }
                if offset == 0 {
                    if inflight.is_some() {
                        return Err(anyhow::anyhow!(
                            "interleaved LogChunk of {origin} seq {seq} while another row is in flight"
                        )
                        .context(Phase::Receive));
                    }
                    let mut buf = Vec::with_capacity(total_len.min(FRAME_CAP));
                    buf.extend_from_slice(&bytes);
                    inflight = Some(InflightChunk {
                        origin,
                        seq,
                        prev_seq,
                        session_id,
                        epoch,
                        hlc,
                        total_len,
                        buf,
                    });
                } else {
                    let cur = inflight
                        .as_mut()
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "unexpected continuation LogChunk of {origin} seq {seq} at offset {offset}"
                            )
                        })
                        .context(Phase::Receive)?;
                    if cur.origin != origin
                        || cur.seq != seq
                        || cur.epoch != epoch
                        || cur.total_len != total_len
                        || cur.buf.len() != offset
                    {
                        return Err(anyhow::anyhow!(
                            "mismatched continuation LogChunk of {origin} seq {seq} at offset {offset} \
                             (expected {} seq {} offset {})",
                            cur.origin,
                            cur.seq,
                            cur.buf.len()
                        )
                        .context(Phase::Receive));
                    }
                    cur.buf.extend_from_slice(&bytes);
                }
                if end < total_len {
                    if sha256.is_some() {
                        return Err(anyhow::anyhow!(
                            "non-final LogChunk carried sha256 (offset {offset}, end {end}, total {total_len})"
                        )
                        .context(Phase::Receive));
                    }
                    continue;
                }
                let cur = inflight.take().expect("inflight chunk present");
                let expected_sha = sha256
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "final LogChunk of {} seq {} missing sha256",
                            cur.origin,
                            cur.seq
                        )
                    })
                    .context(Phase::Receive)?;
                let actual_sha: [u8; 32] = Sha256::digest(&cur.buf).into();
                if actual_sha != expected_sha {
                    return Err(anyhow::anyhow!(
                        "LogChunk sha256 mismatch for {} seq {} ({} bytes)",
                        cur.origin,
                        cur.seq,
                        cur.total_len
                    )
                    .context(Phase::Receive));
                }
                if cur.origin == node.me {
                    continue;
                }
                node.mark(remote, &cur.origin, cur.seq);
                if cur.origin == *remote {
                    node.track(remote, |s| {
                        s.peer_head = Some(s.peer_head.unwrap_or(0).max(cur.seq))
                    });
                }
                let row = LogRow {
                    seq: cur.seq,
                    session_id: cur.session_id,
                    epoch: cur.epoch,
                    changeset: cur.buf,
                    hlc: cur.hlc,
                };
                let permit = acquire_apply_permit(&apply_budget, row.changeset.len())
                    .await
                    .context(Phase::Receive)?;
                if work_tx
                    .send(InboundWork::Log {
                        direct: cur.origin == *remote,
                        origin: cur.origin,
                        rows: vec![row],
                        prev_seq: cur.prev_seq,
                        _permit: permit,
                    })
                    .await
                    .is_err()
                {
                    return Ok(());
                }
            }
            Msg::Snapshot { origin, .. } => {
                if !warned_legacy_rx {
                    warned_legacy_rx = true;
                    let msg = upgrade_required_text(remote);
                    node.track(remote, |s| {
                        if s.upgrade_required.is_none() {
                            s.upgrade_required = Some(msg.clone());
                        }
                    });
                    tracing::warn!(
                        "sessions: refusing legacy Msg::Snapshot of {origin} from {remote}: \
                         peer lacks CAP_CHUNKED_SNAPSHOT; {msg}"
                    );
                }
            }
            Msg::SnapshotChunk {
                origin,
                next_cursor,
                tables,
                done,
            } => {
                let payload_bytes: usize = tables.iter().map(|(_, b)| b.len()).sum();
                let permit = acquire_apply_permit(&apply_budget, payload_bytes)
                    .await
                    .context(Phase::Receive)?;
                if work_tx
                    .send(InboundWork::SnapshotChunk {
                        origin,
                        next_cursor,
                        tables,
                        done,
                        _permit: permit,
                    })
                    .await
                    .is_err()
                {
                    return Ok(());
                }
            }
            Msg::SnapshotAck {
                origin,
                cursor,
                done,
            } => {
                progressed.store(true, Ordering::Relaxed);
                node.record_peer_snapshot_resume(remote, &origin, (!done).then(|| cursor.clone()));
                if done {
                    node.mark(remote, &origin, cursor.start_seq);
                    node.record_confirmed_ack(remote, &origin, cursor.start_seq);
                    if origin == node.me {
                        node.track(remote, |s| {
                            s.acked = Some(s.acked.unwrap_or(0).max(cursor.start_seq))
                        });
                        peer_cursor.set(cursor.start_seq);
                    }
                }
                let _ = snap_acks.send((origin, cursor, done)).await;
            }
            Msg::Ack { origin, seq } => {
                node.mark(remote, &origin, seq);
                if node.record_confirmed_ack(remote, &origin, seq) {
                    progressed.store(true, Ordering::Relaxed);
                }
                if origin == node.me {
                    node.track(remote, |s| s.acked = Some(s.acked.unwrap_or(0).max(seq)));
                    peer_cursor.set(seq);
                }
            }
            Msg::Harness {
                session,
                kind,
                id,
                text,
                wrapped,
                ..
            } => {
                let payload_bytes = text.len() + wrapped.len();
                let permit = acquire_apply_permit(&apply_budget, payload_bytes)
                    .await
                    .context(Phase::Receive)?;
                if work_tx
                    .send(InboundWork::Harness {
                        session,
                        kind,
                        id,
                        text,
                        wrapped,
                        _permit: permit,
                    })
                    .await
                    .is_err()
                {
                    return Ok(());
                }
            }
            Msg::HarnessAck { id, error } => {
                if work_tx
                    .send(InboundWork::HarnessAck { id, error })
                    .await
                    .is_err()
                {
                    return Ok(());
                }
            }
            other => tracing::debug!(
                "sessions: frame {} from {remote} has no handler on this stream",
                other.tag()
            ),
        }
    }
    Ok(())
}

/// The SQLite applying task: drains decoded work from [`read_loop`] and
/// persists coalesced peer ack cursors without blocking the stream reader or
/// writer tasks.
async fn apply_loop(
    node: &Arc<Node>,
    remote: &PeerId,
    mut work_rx: mpsc::Receiver<InboundWork>,
    ack_queue: Arc<AckQueue>,
    control_replies: mpsc::UnboundedSender<Msg>,
    peer_cursor: Arc<PendingCursor>,
    progressed: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let flush_cursor = |node: Arc<Node>, remote: PeerId, peer_cursor: Arc<PendingCursor>| async move {
        if let Some(seq) = peer_cursor.take() {
            node.store
                .set_cursor(&node.me.0, &remote.0, i64::try_from(seq)?)
                .await
                .context(Phase::Receive)?;
        }
        anyhow::Ok(())
    };
    loop {
        flush_cursor(node.clone(), remote.clone(), peer_cursor.clone()).await?;
        let item = tokio::select! {
            biased;
            () = peer_cursor.notify.notified() => {
                flush_cursor(node.clone(), remote.clone(), peer_cursor.clone()).await?;
                continue;
            }
            work = work_rx.recv() => match work {
                Some(w) => w,
                None => break,
            },
        };
        match item {
            InboundWork::Log {
                origin,
                rows,
                prev_seq,
                direct,
                _permit,
            } => {
                let moved = receive_log(node, &origin, &rows, direct, prev_seq)
                    .await
                    .map_err(|e| phased(e, Phase::Apply))?;
                if let Some(seq) = moved {
                    progressed.store(true, Ordering::Relaxed);
                    if origin == *remote {
                        node.track(remote, |s| s.applied = Some(seq));
                    }
                    ack_queue.push(origin, seq);
                }
            }
            InboundWork::SnapshotChunk {
                origin,
                next_cursor,
                tables,
                done,
                _permit,
            } => {
                if receive_snapshot_chunk(
                    node,
                    remote,
                    origin,
                    next_cursor,
                    tables,
                    done,
                    &control_replies,
                )
                .await
                .map_err(|e| phased(e, Phase::Apply))?
                {
                    progressed.store(true, Ordering::Relaxed);
                }
            }
            InboundWork::Harness {
                session,
                kind,
                id,
                text,
                wrapped,
                _permit,
            } => {
                let error = match session.parse::<SessionId>() {
                    Ok(session) => {
                        let m = agent::supervisor::HarnessDeliver {
                            session,
                            kind,
                            text,
                            wrapped,
                            wake: true,
                        };
                        receive_harness(node, remote, &id, m).await.err()
                    }
                    Err(_) => Some("malformed session id".to_owned()),
                };
                let _ = control_replies.send(Msg::HarnessAck { id, error });
            }
            InboundWork::HarnessAck { id, error } => match error {
                None => node
                    .store
                    .harness_delete(&id)
                    .await
                    .context(Phase::Harness)?,
                Some(e) => {
                    tracing::info!("sessions: harness {id} refused by {remote}: {e}");
                    node.store
                        .harness_refused(&id, &e)
                        .await
                        .context(Phase::Harness)?;
                }
            },
        }
    }
    flush_cursor(node.clone(), remote.clone(), peer_cursor).await?;
    Ok(())
}

/// 139 R2 D2/D3: send every `harness_outbox` row whose session `remote`
/// owns now (the owner is re-resolved per attempt), deliver here the rows
/// of sessions that came back, drop rows past the TTL with a local note.
/// Called after the `Hello` exchange, on every enqueue and every
/// [`HARNESS_RETRY`]. The ack deletes the row ([`Msg::HarnessAck`]).
async fn flush_harness(node: &Arc<Node>, remote: &PeerId, out: &mut Out) -> anyhow::Result<()> {
    let rows = node.store.harness_outbox().await?;
    if rows.is_empty() {
        return Ok(());
    }
    let now = chrono::Utc::now().timestamp_millis();
    let ttl = i64::try_from(node.harness_ttl.as_millis()).unwrap_or(i64::MAX);
    for row in rows {
        let session: SessionId = match row.session.parse() {
            Ok(s) => s,
            Err(_) => {
                node.store.harness_delete(&row.id).await?;
                continue;
            }
        };
        if now.saturating_sub(row.at) > ttl {
            tracing::warn!(%session, id = %row.id, attempts = row.attempts, "139: {} for a session owned elsewhere dropped after {:?}: {}", row.kind, node.harness_ttl, row.last_error.as_deref().unwrap_or("owner never reachable"));
            // ponytail: the owner's next message replaces the note (owner wins), as 68's orphan note.
            let _ = node
                .store
                .append_local_note(
                    session,
                    &format!(
                        "{} produced on {} was not forwarded to the session's owner within {} s and was dropped",
                        row.kind,
                        node.me.0,
                        node.harness_ttl.as_secs()
                    ),
                )
                .await;
            node.store.harness_delete(&row.id).await?;
            continue;
        }
        match node.store.owner(session).await? {
            Some((owner, _)) if owner == remote.0 => {
                node.store.harness_sent(&row.id).await?;
                out.send(Msg::Harness {
                    session: row.session,
                    kind: row.kind,
                    origin: PeerId(row.origin),
                    id: row.id,
                    text: row.text,
                    wrapped: row.wrapped,
                    scope: row.scope,
                    at: row.at,
                })
                .await?;
            }
            // The session came back here: the supervisor delivers it.
            Some((owner, _)) if owner.is_empty() || owner == node.me.0 => {
                if let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
                    && agents
                        .tell(agent::supervisor::HarnessDeliver {
                            session,
                            kind: row.kind,
                            text: row.text,
                            wrapped: row.wrapped,
                            wake: true,
                        })
                        .await
                        .is_ok()
                {
                    node.store.harness_delete(&row.id).await?;
                }
            }
            _ => {}
        }
    }
    node.store
        .harness_prune_seen(now.saturating_sub(ttl))
        .await?;
    Ok(())
}

/// 139 R2 D2: one received `Msg::Harness`. `Err` is the ack's `error`: the
/// sender keeps the row. A known session is handed to the supervisor as
/// [`agent::supervisor::HarnessDeliver`] once per `id` (`harness_seen`);
/// `inject` there forwards again if the session has moved on.
async fn receive_harness(
    node: &Arc<Node>,
    remote: &PeerId,
    id: &str,
    m: agent::supervisor::HarnessDeliver,
) -> Result<(), String> {
    let session = m.session;
    match node.store.session(session).await {
        Ok(Some(_)) => {}
        Ok(None) => return Err("unknown session".to_owned()),
        Err(e) => return Err(e.to_string()),
    }
    let now = chrono::Utc::now().timestamp_millis();
    if !node
        .store
        .harness_mark_seen(id, now)
        .await
        .map_err(|e| e.to_string())?
    {
        tracing::debug!(%session, id, "sessions: harness envelope seen before; acked again");
        return Ok(());
    }
    tracing::info!(%session, id, "sessions: {} from {remote} handed to the supervisor", m.kind);
    let handed = match ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) {
        Ok(Some(agents)) => agents.tell(m).await.map_err(|e| e.to_string()),
        _ => Err("no supervisor here".to_owned()),
    };
    if handed.is_err() {
        let _ = node.store.harness_unsee(id).await;
    }
    handed
}

/// What `remote` needs of `origin` after `after`: our log rows when it is
/// our own origin and the log reaches back, else a snapshot. Returns `Ok(false)`
/// when a snapshot was skipped due to active circuit-breaker backoff.
async fn catch_up(
    node: &Arc<Node>,
    remote: &PeerId,
    out: &mut Out,
    origin: &PeerId,
    after: Option<u64>,
) -> anyhow::Result<bool> {
    #[cfg(test)]
    if node.fail_ship.lock().contains(origin) {
        anyhow::bail!("test: shipping {origin} fails");
    }
    match after {
        Some(a) if *origin == node.me => {
            if !ship_log(node, remote, out, a).await? {
                return send_snapshot(node, remote, origin, out).await;
            }
            Ok(true)
        }
        // No cursor, or a relayed origin (we hold its rows, not its log).
        _ => send_snapshot(node, remote, origin, out).await,
    }
}

/// Our own rows after what `remote` holds; a snapshot if the log no longer
/// reaches back that far.
async fn ship_own(node: &Arc<Node>, remote: &PeerId, out: &mut Out) -> anyhow::Result<bool> {
    let after = node.holds(remote, &node.me);
    catch_up(node, remote, out, &node.me, Some(after)).await
}

/// Conservative upper bound on the encoded postcard length of one [`LogRow`].
fn row_wire_bound(row: &LogRow) -> usize {
    row.changeset
        .len()
        .saturating_add(row.session_id.len())
        .saturating_add(row.hlc.len())
        .saturating_add(ROW_WIRE_OVERHEAD)
}

/// Conservative upper bound on the outer `Msg::Log` framing bytes (tag +
/// variant + origin + Vec length varint).
fn log_frame_overhead(origin: &PeerId) -> usize {
    origin.0.len().saturating_add(32)
}

/// Stream a single [`LogRow`] as ordered [`Msg::LogChunk`] frames, each
/// strictly `<= FRAME_CAP - FRAME_PREFIX_LEN`, with a SHA-256 digest of the
/// complete `changeset` on the final chunk.
async fn send_row_chunked(
    node: &Arc<Node>,
    remote: &PeerId,
    out: &mut Out,
    origin: &PeerId,
    row: &LogRow,
    prev_seq: Option<u64>,
) -> anyhow::Result<()> {
    let total_len = row.changeset.len();
    let digest: [u8; 32] = Sha256::digest(&row.changeset).into();
    let mut offset = 0usize;
    loop {
        let first = offset == 0;
        let session_id = if first {
            row.session_id.clone()
        } else {
            String::new()
        };
        let hlc = if first {
            row.hlc.clone()
        } else {
            String::new()
        };
        let envelope_overhead = Msg::LogChunk {
            origin: origin.clone(),
            seq: row.seq,
            prev_seq: if first { prev_seq } else { None },
            session_id: session_id.clone(),
            epoch: row.epoch,
            hlc: hlc.clone(),
            offset: u64::try_from(offset)?,
            total_len: u64::try_from(total_len)?,
            sha256: Some(digest),
            bytes: Vec::new(),
        }
        .encode()?
        .len()
            + 16; // margin for the `bytes` Vec length varint + 4-byte frame prefix
        let max_chunk = FRAME_CAP
            .checked_sub(envelope_overhead)
            .filter(|&n| n > 0)
            .ok_or_else(|| anyhow::anyhow!("LogChunk header exceeds FRAME_CAP"))?;
        let end = (offset + max_chunk).min(total_len);
        let is_last = end == total_len;
        let msg = Msg::LogChunk {
            origin: origin.clone(),
            seq: row.seq,
            prev_seq: if first { prev_seq } else { None },
            session_id,
            epoch: row.epoch,
            hlc,
            offset: u64::try_from(offset)?,
            total_len: u64::try_from(total_len)?,
            sha256: is_last.then_some(digest),
            bytes: row.changeset[offset..end].to_vec(),
        };
        out.send(msg).await?;
        offset = end;
        if is_last {
            break;
        }
    }
    node.mark(remote, origin, row.seq);
    Ok(())
}

/// Forward one relayed row of `origin` to `remote`, chunking via
/// [`Msg::LogChunk`] when `remote` advertises [`CAP_ROW_CHUNKS`] and the row
/// would exceed [`FRAME_CAP`].
async fn send_relayed_row(
    node: &Arc<Node>,
    remote: &PeerId,
    out: &mut Out,
    origin: &PeerId,
    row: LogRow,
) -> anyhow::Result<()> {
    let cap_budget = FRAME_CAP - FRAME_PREFIX_LEN;
    if out.peer_supports_row_chunks()
        && log_frame_overhead(origin) + row_wire_bound(&row) > cap_budget
    {
        return send_row_chunked(node, remote, out, origin, &row, None).await;
    }
    let seq = row.seq;
    out.send(Msg::Log {
        origin: origin.clone(),
        rows: vec![row],
    })
    .await?;
    node.mark(remote, origin, seq);
    Ok(())
}

/// Send our log rows with `seq > after` in frame-sized batches, reading
/// the log a page at a time. `false` when the log does not reach back to
/// `after` (pruned past it, or neither row `after + 1` nor row `after` is
/// there) or a row is over [`ROW_MAX`]: the caller sends a snapshot
/// instead.
///
/// When both peers advertise [`CAP_ROW_CHUNKS`], every [`Msg::Log`] batch is
/// capped at [`FRAME_CAP`] and rows that exceed it (or follow a hole without
/// fitting alongside an anchor in [`FRAME_CAP`]) stream as ordered
/// [`Msg::LogChunk`] frames. Legacy peers without [`CAP_ROW_CHUNKS`] receive
/// the pre-existing `BATCH_BYTES` / `ROW_MAX` `Msg::Log` framing unchanged.
async fn ship_log(
    node: &Arc<Node>,
    remote: &PeerId,
    out: &mut Out,
    after: u64,
) -> anyhow::Result<bool> {
    if out.peer_supports_row_chunks() {
        return ship_log_capped(node, remote, out, after).await;
    }
    ship_log_legacy(node, remote, out, after).await
}

/// [`ship_log`] for peers advertising [`CAP_ROW_CHUNKS`]: guarantees every
/// wire frame stays `<= FRAME_CAP`.
async fn ship_log_capped(
    node: &Arc<Node>,
    remote: &PeerId,
    out: &mut Out,
    after: u64,
) -> anyhow::Result<bool> {
    let head = u64::try_from(node.store.log_head()).unwrap_or(0);
    let page = i64::try_from(BATCH_ROWS)?;
    let cap_budget = FRAME_CAP - FRAME_PREFIX_LEN;
    let header = log_frame_overhead(&node.me);
    let mut from = after;
    let mut batch: Vec<LogRow> = Vec::new();
    let mut batch_size = 0usize;
    let mut pending_prev: Option<u64> = None;
    loop {
        let rows = node.store.log_page(i64::try_from(from)?, page).await?;
        if from == after {
            match rows.first() {
                None => return Ok(head <= after),
                Some(r) if u64::try_from(r.seq).unwrap_or(0) == after + 1 => {}
                Some(first) => match anchor(node, after).await? {
                    Some(a) if a.changeset.len() + first.changeset.len() <= ROW_MAX => {
                        let first_bound = first
                            .changeset
                            .len()
                            .saturating_add(first.session_id.len())
                            .saturating_add(first.hlc.len())
                            .saturating_add(ROW_WIRE_OVERHEAD);
                        if header + row_wire_bound(&a) + first_bound <= cap_budget {
                            batch_size = row_wire_bound(&a);
                            batch.push(a);
                        } else {
                            pending_prev = Some(after);
                        }
                    }
                    _ => return Ok(false),
                },
            }
        }
        let full = rows.len() == BATCH_ROWS;
        for row in rows {
            let row = LogRow::from(row);
            let seq = row.seq;
            let len = row.changeset.len();
            if len > ROW_MAX {
                tracing::warn!(
                    "sessions: log row {seq} of session {} is {len} bytes, over one {MAX_FRAME}-byte frame: \
                     {remote} gets a snapshot of {} instead of the log after seq {after}",
                    row.session_id,
                    node.me
                );
                return Ok(false);
            }
            let rbound = row_wire_bound(&row);
            let hole_prev = pending_prev
                .take()
                .or_else(|| (seq > from + 1).then_some(from));
            if let Some(prev) = hole_prev {
                // Preserve the legacy fallback when an anchor + post-hole row
                // together exceed ROW_MAX.
                if let Some(last) = batch.last()
                    && last.changeset.len() + len > ROW_MAX
                {
                    send_batch(node, remote, out, std::mem::take(&mut batch)).await?;
                    return Ok(false);
                }
                if !batch.is_empty()
                    && batch.len() < BATCH_ROWS
                    && header + batch_size + rbound <= cap_budget
                {
                    batch_size += rbound;
                    batch.push(row);
                } else {
                    let anchor_row = batch.last().cloned();
                    if !batch.is_empty() {
                        send_batch(node, remote, out, std::mem::take(&mut batch)).await?;
                        batch_size = 0;
                    }
                    if let Some(a) = anchor_row
                        && header + row_wire_bound(&a) + rbound <= cap_budget
                    {
                        batch_size = row_wire_bound(&a) + rbound;
                        batch.push(a);
                        batch.push(row);
                    } else {
                        send_row_chunked(node, remote, out, &node.me, &row, Some(prev)).await?;
                    }
                }
            } else if header + rbound > cap_budget {
                if !batch.is_empty() {
                    send_batch(node, remote, out, std::mem::take(&mut batch)).await?;
                    batch_size = 0;
                }
                send_row_chunked(node, remote, out, &node.me, &row, None).await?;
            } else {
                if !batch.is_empty()
                    && (batch.len() >= BATCH_ROWS || header + batch_size + rbound > cap_budget)
                {
                    send_batch(node, remote, out, std::mem::take(&mut batch)).await?;
                    batch_size = 0;
                }
                batch_size += rbound;
                batch.push(row);
            }
            from = seq;
        }
        if !full {
            break;
        }
    }
    if !batch.is_empty() {
        send_batch(node, remote, out, batch).await?;
    }
    Ok(true)
}

/// Legacy [`ship_log`] path for peers without [`CAP_ROW_CHUNKS`] (2.43.0 and
/// earlier): unchanged `BATCH_BYTES` / `ROW_MAX` framing with `Msg::Log` only.
async fn ship_log_legacy(
    node: &Arc<Node>,
    remote: &PeerId,
    out: &mut Out,
    after: u64,
) -> anyhow::Result<bool> {
    let head = u64::try_from(node.store.log_head()).unwrap_or(0);
    let page = i64::try_from(BATCH_ROWS)?;
    let mut from = after;
    let mut batch: Vec<LogRow> = Vec::new();
    let mut size = 0;
    loop {
        let rows = node.store.log_page(i64::try_from(from)?, page).await?;
        if from == after {
            match rows.first() {
                None => return Ok(head <= after),
                Some(r) if u64::try_from(r.seq).unwrap_or(0) == after + 1 => {}
                // A hole right after `after`. Row `after` still in the log
                // (prune keeps the lowest cursor's row) means nothing past it
                // was pruned: the hole is a burned or orphaned seq. The frame
                // starts with row `after` as an anchor, which the peer drops
                // as a duplicate and then steps over the hole. An anchor that
                // cannot share a frame with the row after the hole would go
                // alone and leave the hole at a frame start: a snapshot instead.
                Some(first) => match anchor(node, after).await? {
                    Some(a) if a.changeset.len() + first.changeset.len() <= ROW_MAX => {
                        size = a.changeset.len();
                        batch.push(a);
                    }
                    _ => return Ok(false),
                },
            }
        }
        let full = rows.len() == BATCH_ROWS;
        for row in rows {
            let row = LogRow::from(row);
            let len = row.changeset.len();
            if len > ROW_MAX {
                tracing::warn!(
                    "sessions: log row {} of session {} is {len} bytes, over one {MAX_FRAME}-byte frame: \
                     {remote} gets a snapshot of {} instead of the log after seq {after}",
                    row.seq,
                    row.session_id,
                    node.me
                );
                return Ok(false);
            }
            let follows = batch.last().is_some_and(|l| l.seq + 1 == row.seq);
            let filled = batch.len() >= BATCH_ROWS || size + len > BATCH_BYTES;
            if !batch.is_empty() && ((follows && filled) || size + len > ROW_MAX) {
                // Forced to cut at a hole: the next frame starts with the
                // last row again as its anchor, when the two fit one frame.
                let again = batch
                    .last()
                    .filter(|l| !follows && l.changeset.len() + len <= ROW_MAX)
                    .cloned();
                send_batch(node, remote, out, std::mem::take(&mut batch)).await?;
                size = 0;
                if let Some(a) = again {
                    size = a.changeset.len();
                    batch.push(a);
                }
            }
            size += len;
            from = row.seq;
            batch.push(row);
        }
        if !full {
            break;
        }
    }
    if !batch.is_empty() {
        send_batch(node, remote, out, batch).await?;
    }
    Ok(true)
}

/// Row `seq` of our log, when it is still there (not pruned, not orphaned).
async fn anchor(node: &Arc<Node>, seq: u64) -> anyhow::Result<Option<LogRow>> {
    if seq == 0 {
        return Ok(None);
    }
    let rows = node.store.log_page(i64::try_from(seq - 1)?, 1).await?;
    Ok(rows
        .into_iter()
        .next()
        .map(LogRow::from)
        .filter(|r| r.seq == seq))
}

async fn send_batch(
    node: &Arc<Node>,
    remote: &PeerId,
    out: &mut Out,
    rows: Vec<LogRow>,
) -> anyhow::Result<()> {
    // Debug builds only: `THEUTH_DEBUG_SHIP_DELAY_SECS=N` holds each batch of
    // our rows N seconds before it goes, to reproduce a slow mesh (183 §5.6).
    #[cfg(debug_assertions)]
    if let Some(secs) = std::env::var("THEUTH_DEBUG_SHIP_DELAY_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        tokio::time::sleep(Duration::from_secs(secs)).await;
    }
    let last = rows.last().map_or(0, |r| r.seq);
    out.send(Msg::Log {
        origin: node.me.clone(),
        rows,
    })
    .await?;
    node.mark(remote, &node.me, last);
    Ok(())
}

/// Whether our own `session_log` still reaches back to `after` so `ship_log`
/// can incrementally replay everything committed after `after`.
async fn can_replay_from(node: &Arc<Node>, after: u64) -> anyhow::Result<bool> {
    let head = u64::try_from(node.store.log_head()).unwrap_or(0);
    if head <= after {
        return Ok(true);
    }
    let rows = node.store.log_page(i64::try_from(after)?, 1).await?;
    match rows.first() {
        None => Ok(false),
        Some(r) if u64::try_from(r.seq).unwrap_or(0) == after + 1 => Ok(true),
        Some(_) => Ok(anchor(node, after).await?.is_some()),
    }
}

/// Stream the snapshot of `origin` to `remote` using chunked resumable mode.
///
/// Peers whose `Hello` lacks [`CAP_CHUNKED_SNAPSHOT`] are explicitly refused
/// with at most one WARN per stream, `PeerSync::upgrade_required` set, and no
/// snapshot sent (the legacy single-transaction fallback was removed).
///
/// Returns `Ok(false)` when refused for missing capability, skipped due to
/// active circuit-breaker backoff, or when post-snapshot `ship_log` cannot
/// cover concurrent writes.
async fn send_snapshot(
    node: &Arc<Node>,
    remote: &PeerId,
    origin: &PeerId,
    out: &mut Out,
) -> anyhow::Result<bool> {
    if !out.peer_supports_chunked() {
        if !out.warned_no_chunked {
            out.warned_no_chunked = true;
            let msg = upgrade_required_text(remote);
            node.track(remote, |s| {
                if s.upgrade_required.is_none() {
                    s.upgrade_required = Some(msg.clone());
                }
            });
            #[cfg(test)]
            node.upgrade_required_warns.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(
                "sessions: refusing snapshot of {origin} to {remote}: \
                 peer lacks CAP_CHUNKED_SNAPSHOT; {msg}"
            );
        }
        return Ok(false);
    }
    send_snapshot_chunked(node, remote, origin, out).await
}

/// Chunked, resumable snapshot transfer: each chunk runs in its own short
/// `BEGIN DEFERRED` read transaction (well within `READ_TX_MAX_LIFETIME`),
/// closes the read transaction before sending, and waits for the peer's
/// durable [`Msg::SnapshotAck`] before advancing.
async fn send_snapshot_chunked(
    node: &Arc<Node>,
    remote: &PeerId,
    origin: &PeerId,
    out: &mut Out,
) -> anyhow::Result<bool> {
    if let Some(rem) = node.snapshot_backoff_remaining(remote, origin) {
        tracing::debug!(
            "sessions: skipping snapshot of {origin} to {remote}; circuit breaker active ({} s left)",
            rem.as_secs()
        );
        return Ok(false);
    }
    #[cfg(test)]
    node.snapshot_builds.fetch_add(1, Ordering::Relaxed);
    let expected_seq = if *origin == node.me {
        u64::try_from(node.store.log_head()).unwrap_or(0)
    } else {
        node.cursor(origin).await?.unwrap_or(0)
    };
    let mut attempt = SnapshotAttemptGuard::new(node, remote, origin, expected_seq);

    let mut limits = snapshot::ChunkLimits::default();
    if out.peer_supports_row_chunks() {
        limits.chunk_bytes = FRAME_CAP - SNAPSHOT_CHUNK_HEADROOM;
    }
    #[cfg(test)]
    {
        let v = node.snapshot_part_bytes.load(Ordering::Relaxed);
        if v > 0 {
            limits.chunk_bytes = v as usize;
        }
        let rows = node.snapshot_chunk_max_rows.load(Ordering::Relaxed);
        if rows > 0 {
            limits.chunk_max_rows = rows as usize;
        }
        if let Some(budget) = *node.snapshot_chunk_time_budget.lock() {
            limits.chunk_time_budget = budget;
        }
        if let Some(cap) = *node.snapshot_read_tx_max_lifetime.lock() {
            limits.max_read_tx = cap;
        }
        if let Some(delay) = *node.snapshot_per_row_delay.lock() {
            limits.per_row_delay = delay;
        }
    }

    // Resume from the peer's durable cursor only if THIS process issued its
    // `snapshot_id` for `(remote, origin)` (preventing cross-sender and
    // post-restart / post-VACUUM rowid mismatches) and its `start_seq` is
    // still replayable from our log (so no concurrent writes can be missed).
    let mut cursor = match node.peer_snapshot_resume(remote, origin) {
        Some(resumed) if usize::from(resumed.table_idx) <= agent::store::ATTACHED.len() => {
            if !node.is_issued_snapshot(remote, origin, resumed.snapshot_id) {
                tracing::info!(
                    "sessions: starting fresh chunked snapshot of {origin} to {remote}: \
                     resume snapshot_id {} was not issued by this process",
                    resumed.snapshot_id,
                );
                node.record_peer_snapshot_resume(remote, origin, None);
                None
            } else {
                let still_valid = if *origin == node.me {
                    can_replay_from(node, resumed.start_seq).await?
                } else {
                    node.cursor(origin)
                        .await?
                        .is_some_and(|c| c >= resumed.start_seq)
                };
                if still_valid {
                    tracing::info!(
                        "sessions: resuming chunked snapshot of {origin} to {remote} from \
                         table {} rowid {} (start_seq {})",
                        resumed.table_idx,
                        resumed.last_rowid,
                        resumed.start_seq,
                    );
                    #[cfg(test)]
                    node.snapshot_resumed_from.lock().push(resumed.clone());
                    Some(resumed)
                } else {
                    tracing::info!(
                        "sessions: starting fresh chunked snapshot of {origin} to {remote}: \
                         saved resume start_seq {} is no longer reachable in log",
                        resumed.start_seq,
                    );
                    node.record_peer_snapshot_resume(remote, origin, None);
                    None
                }
            }
        }
        _ => None,
    };

    let db_path = node.snapshot_db_path().await?;
    let own_origin = *origin == node.me;
    // Pin `session_log` pruning at `start_seq` before opening chunk 1's read
    // transaction so a concurrent prune cannot delete `S0` mid-copy or while a
    // resumed transfer is picking up after reconnect.
    if own_origin {
        let initial_pin = cursor.as_ref().map_or(expected_seq, |c| c.start_seq);
        node.pin_snapshot(remote, initial_pin);
    }

    // Carry cumulative progress across reconnects for the same `snapshot_id`;
    // on a fresh run, estimate total rows once outside any chunk read tx.
    let run_key = (remote.clone(), origin.clone());
    node.prune_snapshot_runs();
    let resumed_run = cursor.as_ref().and_then(|c| {
        node.snapshot_runs
            .lock()
            .get(&run_key)
            .filter(|r| r.snapshot_id == c.snapshot_id)
            .cloned()
    });
    let (
        mut total_chunks_acked,
        mut total_rows_sent,
        mut total_rows_acked,
        rows_total_est,
        run_started_at,
        run_started_rfc3339,
        initial_last_ack,
    ) = match resumed_run {
        Some(r) => (
            r.chunks_acked,
            r.rows_sent,
            r.rows_acked,
            r.rows_total_est,
            r.started_at,
            r.started_rfc3339,
            r.last_ack,
        ),
        None => {
            let est = snapshot::estimate_rows(&db_path, origin).await.ok();
            (0, 0, 0, est, Instant::now(), now_text(), None)
        }
    };
    let initial_rate = {
        let elapsed_s = run_started_at.elapsed().as_secs_f64();
        (total_rows_acked > 0 && elapsed_s > 0.0).then(|| (total_rows_acked as f64) / elapsed_s)
    };
    let mut progress_guard = SnapshotProgressGuard::start(
        node,
        remote,
        SnapshotProgress {
            state: SnapshotState::Running,
            chunks_acked: total_chunks_acked,
            rows_acked: total_rows_acked,
            rows_total_est,
            started: run_started_rfc3339.clone(),
            last_ack: initial_last_ack,
            rows_per_sec: initial_rate,
        },
    );

    let mut chunks_sent = 0u64;
    let mut chunks_acked_this_stream = 0u64;
    let mut chunks_since_log = 0u64;
    let mut last_progress_log = Instant::now();
    let mut total_left_out = 0u64;

    loop {
        // Tests: the per-row extraction delay is re-read per chunk, so a test
        // can push one mid-stream chunk past the read-tx lifetime cap.
        #[cfg(test)]
        if let Some(delay) = *node.snapshot_per_row_delay.lock() {
            limits.per_row_delay = delay;
        }
        let chunk = match snapshot::extract_chunk(
            &node.store,
            Some(&db_path),
            origin,
            cursor.clone(),
            limits,
        )
        .await
        {
            Ok(c) => c,
            Err(e) => {
                if own_origin && cursor.is_none() && chunks_sent == 0 {
                    node.clear_snapshot_pin(remote);
                }
                if e.downcast_ref::<snapshot::ReadTxExpired>().is_some() {
                    attempt.set_reason("read-tx lifetime cap exceeded");
                    return Err(Broken(e.to_string()).into());
                }
                attempt.set_reason("snapshot chunk build failed");
                return Err(e.context(format!("building chunked snapshot of {origin}")));
            }
        };
        let chunk_rows = chunk.rows;
        total_left_out += chunk.left_out;
        #[cfg(test)]
        let chunk_stat = ChunkStat {
            rows: usize::try_from(chunk.rows).unwrap_or(usize::MAX),
            bytes: chunk.bytes,
            elapsed: chunk.elapsed,
        };
        let next_cursor = chunk.next_cursor;
        let done = chunk.done;
        if cursor.is_none() && !done {
            node.record_issued_snapshot(remote, origin, next_cursor.snapshot_id);
        }
        if own_origin {
            node.pin_snapshot(remote, next_cursor.start_seq);
        }
        let msg = Msg::SnapshotChunk {
            origin: origin.clone(),
            next_cursor: next_cursor.clone(),
            tables: chunk.tables,
            done,
        };
        if let Err(e) = out.send(msg).await {
            if own_origin && cursor.is_none() && chunks_sent == 0 {
                node.clear_snapshot_pin(remote);
            }
            if e.downcast_ref::<Broken>().is_some() {
                attempt.set_reason("stream broken during chunked transfer");
            }
            return Err(e);
        }
        chunks_sent += 1;
        total_rows_sent += chunk_rows;
        #[cfg(test)]
        {
            node.snapshot_chunks_sent.fetch_add(1, Ordering::Relaxed);
            node.snapshot_chunk_stats.lock().push(chunk_stat);
            node.snapshot_sent_cursors
                .lock()
                .push((next_cursor.table_idx, next_cursor.last_rowid));
        }

        if let Err(e) = out.wait_snapshot_ack(origin, &next_cursor, done).await {
            if e.downcast_ref::<Broken>().is_some() {
                attempt.set_reason("stream broken waiting for chunk ack");
            }
            return Err(e);
        }
        chunks_acked_this_stream += 1;
        total_chunks_acked += 1;
        total_rows_acked += chunk_rows;
        chunks_since_log += 1;
        if own_origin {
            node.pin_snapshot(remote, next_cursor.start_seq);
        }
        if chunks_acked_this_stream == 1 {
            // Real durable progress confirmed: disarm failure backoff so any
            // later transient drop resumes immediately from the last acked chunk.
            attempt.disarm();
            node.clear_snapshot_backoff(remote, origin);
            if !done {
                node.retain_issued_snapshot(remote, origin, next_cursor.snapshot_id);
            }
        }

        let elapsed_s = run_started_at.elapsed().as_secs_f64();
        let rows_per_sec = (elapsed_s > 0.0).then(|| (total_rows_acked as f64) / elapsed_s);
        let last_ack = Some(now_text());
        if done {
            node.snapshot_runs.lock().remove(&run_key);
            progress_guard.finish();
        } else {
            node.snapshot_runs.lock().insert(
                run_key.clone(),
                SnapshotRun {
                    snapshot_id: next_cursor.snapshot_id,
                    chunks_acked: total_chunks_acked,
                    rows_sent: total_rows_sent,
                    rows_acked: total_rows_acked,
                    rows_total_est,
                    started_at: run_started_at,
                    started_rfc3339: run_started_rfc3339.clone(),
                    last_ack: last_ack.clone(),
                    last_progress: node.pin_now(),
                },
            );
        }
        node.track(remote, |s| {
            s.snapshot = Some(SnapshotProgress {
                state: if done {
                    SnapshotState::Done
                } else {
                    SnapshotState::Running
                },
                chunks_acked: total_chunks_acked,
                rows_acked: total_rows_acked,
                rows_total_est,
                started: run_started_rfc3339.clone(),
                last_ack,
                rows_per_sec,
            });
        });

        if !done
            && (chunks_since_log >= SNAPSHOT_PROGRESS_CHUNKS
                || last_progress_log.elapsed() >= SNAPSHOT_PROGRESS_INTERVAL)
        {
            chunks_since_log = 0;
            last_progress_log = Instant::now();
            let rate = rows_per_sec.unwrap_or(0.0);
            tracing::info!(
                "sessions: chunked snapshot of {origin} to {remote}: \
                 rows_sent={total_rows_sent} chunks_acked={total_chunks_acked} \
                 cursor=table:{}/rowid:{} elapsed={elapsed_s:.1}s rate={rate:.1} rows/s",
                next_cursor.table_idx,
                next_cursor.last_rowid,
            );
        }

        #[cfg(test)]
        if let Some(cb) = node.on_snapshot_chunk_ack.lock().clone() {
            cb(chunks_acked_this_stream, &next_cursor, done);
        }
        cursor = Some(next_cursor.clone());

        if done {
            node.clear_issued_snapshots(remote, origin);
            let seq = next_cursor.start_seq;
            node.mark(remote, origin, seq);
            let rate = rows_per_sec.unwrap_or(0.0);
            tracing::info!(
                "sessions: chunked snapshot of {origin} (to seq {seq}, {total_chunks_acked} chunks, \
                 {total_rows_acked} rows, elapsed={elapsed_s:.1}s, rate={rate:.1} rows/s) \
                 acknowledged by {remote}",
            );
            if total_left_out > 0 {
                node.report(
                    remote,
                    Phase::Snapshot,
                    &anyhow::anyhow!(
                        "{total_left_out} rows of {origin}, each over one frame, were left out of the snapshot",
                    ),
                    "the peer lacks them until they change",
                );
            }
            // Immediately replay log rows committed after `start_seq` (`S0`)
            // while the chunked snapshot was running so concurrent writes are
            // never lost, holding the prune pin until `ship_log` finishes.
            let head = u64::try_from(node.store.log_head()).unwrap_or(0);
            if own_origin {
                let replay_guard = ReplayPinGuard::start(node, remote);
                let shipped = if seq < head {
                    ship_log(node, remote, out, seq).await?
                } else {
                    true
                };
                replay_guard.finish();
                if !shipped {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
    }
}

/// Apply a batch of `origin`'s rows **in seq order**: a row right after our
/// cursor applies (and drains what waited behind it), a row at or below it
/// is a duplicate. On the `direct` stream (the origin's own rows) a frame
/// is consecutive rows of its log, so a seq missing between two rows of one
/// frame is a hole there (burned or orphaned) and is stepped over. Any other
/// row further ahead waits in the origin's reorder buffer — a relay beside
/// the direct link, or a reconnect overlap, may deliver ahead; a gap open
/// for [`GAP_WAIT`], or more than [`BATCH_ROWS`] rows waiting, ends the
/// stream (the `Hello` exchange re-sends from the cursor). A row that fails
/// to apply ends it too ([`Node::apply_failed`]). Returns the cursor when it
/// moved (what to ack).
async fn receive_log(
    node: &Arc<Node>,
    origin: &PeerId,
    rows: &[LogRow],
    direct: bool,
    prev_seq: Option<u64>,
) -> anyhow::Result<Option<u64>> {
    #[cfg(test)]
    {
        let delay = *node.apply_delay.lock();
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
    }
    let lock = node.origin_lock(origin);
    let _guard = lock.lock().await;
    let start = node.cursor(origin).await?.unwrap_or(0);
    let mut cursor = start;
    // Seq → the seq before it in this frame (direct stream only).
    let mut follows: HashMap<u64, u64> = if direct {
        rows.windows(2).map(|w| (w[1].seq, w[0].seq)).collect()
    } else {
        HashMap::new()
    };
    if direct && let (Some(prev), Some(first)) = (prev_seq, rows.first()) {
        follows.insert(first.seq, prev);
    }
    // Session → its `(owner, epoch)` before the first row applied to it.
    let mut touched: HashMap<SessionId, Option<(String, u32)>> = HashMap::new();
    let mut queue: VecDeque<LogRow> = rows.iter().cloned().collect();
    while let Some(row) = queue.pop_front() {
        if row.seq <= cursor {
            continue;
        }
        if row.seq > cursor + 1 && follows.get(&row.seq) != Some(&cursor) {
            let mut pending = node.pending.lock();
            let (since, map) = pending
                .entry(origin.clone())
                .or_insert_with(|| (Instant::now(), BTreeMap::new()));
            if since.elapsed() >= GAP_WAIT || map.len() >= BATCH_ROWS {
                let waiting = map.len();
                pending.remove(origin);
                return Err(anyhow::anyhow!(
                    "rows of {origin} after seq {cursor} missing ({waiting} rows waiting, row {} \
                     arrived); resyncing",
                    row.seq
                )
                .context(Phase::Gap));
            }
            map.insert(row.seq, row);
            continue;
        }
        let applied = async {
            let session: SessionId = row.session_id.parse()?;
            let before = match touched.get(&session) {
                Some(b) => b.clone(),
                None => node.store.owner(session).await?,
            };
            let applied = apply_log_row_offloaded(&node.store, origin, &row).await?;
            anyhow::Ok((session, before, applied))
        }
        .await;
        let (session, before, applied) = match applied {
            Ok(v) => v,
            Err(e) => {
                let next = node.apply_failed(origin, row.seq);
                return Err(e
                    .context(format!(
                        "row {} of session {} from {origin} ({} bytes) did not apply; {next}",
                        row.seq,
                        row.session_id,
                        row.changeset.len()
                    ))
                    .context(Phase::Apply));
            }
        };
        match applied {
            Applied::Applied => {
                touched.entry(session).or_insert(before);
                let _ = node.relay.send((origin.clone(), row.clone()));
            }
            Applied::StaleEpoch => {
                // Seen, not applied: the cursor still moves past it.
                node.store
                    .set_cursor(&origin.0, "", i64::try_from(row.seq)?)
                    .await?;
                if node
                    .stale_logged
                    .lock()
                    .insert((row.session_id.clone(), row.epoch))
                {
                    tracing::warn!(
                        "sessions: dropped stale rows of {} epoch {} from {origin} (fence is higher)",
                        row.session_id,
                        row.epoch
                    );
                }
            }
            Applied::Duplicate => {}
        }
        cursor = row.seq;
        if let Some(next) = node.take_pending(origin, cursor) {
            queue.push_front(next);
        }
    }
    for (session, before) in touched {
        let now = node.store.owner(session).await?;
        if now != before
            && let Some((owner, epoch)) = now
        {
            node.owner_changed(session, owner, epoch).await;
        }
        node.publish(AgentEvent::ContextChanged {
            session,
            revision: node
                .store
                .context_revision(session)
                .await
                .unwrap_or_default(),
            reason: "replicated".into(),
        })
        .await;
    }
    Ok((cursor > start).then_some(cursor))
}

/// Apply one [`Msg::SnapshotChunk`] atomically with its durable resume cursor,
/// then queue [`Msg::SnapshotAck`] for the writer.
#[allow(clippy::too_many_arguments)]
async fn receive_snapshot_chunk(
    node: &Arc<Node>,
    remote: &PeerId,
    origin: PeerId,
    next_cursor: SnapshotCursor,
    tables: Vec<(String, Vec<u8>)>,
    done: bool,
    replies: &mpsc::UnboundedSender<Msg>,
) -> anyhow::Result<bool> {
    if origin == node.me {
        return Ok(false);
    }
    let (applied_flag, sessions) = {
        let lock = node.origin_lock(&origin);
        let _guard = lock.lock().await;
        snapshot::apply_chunk_offloaded(&node.store, remote, &origin, &next_cursor, &tables, done)
            .await
            .map_err(|e| {
                e.context(format!(
                    "snapshot chunk of {origin} (table {} rowid {}, start_seq {}) from {remote} \
                     did not apply; the next stream resumes from the last acked chunk",
                    next_cursor.table_idx, next_cursor.last_rowid, next_cursor.start_seq
                ))
                .context(Phase::Apply)
            })?
    };
    if done {
        node.mark(remote, &origin, next_cursor.start_seq);
        if origin == *remote {
            node.track(remote, |s| {
                s.applied = Some(s.applied.unwrap_or(0).max(next_cursor.start_seq));
                s.peer_head = Some(s.peer_head.unwrap_or(0).max(next_cursor.start_seq));
            });
        }
        tracing::info!(
            "sessions: chunked snapshot of {origin} (to seq {}) applied from {remote}",
            next_cursor.start_seq
        );
    }
    let _ = replies.send(Msg::SnapshotAck {
        origin: origin.clone(),
        cursor: next_cursor,
        done,
    });
    for (id, owner, epoch, before) in sessions {
        if let Ok(session) = id.parse() {
            crate::owner::on_applied(&node.store, &origin, session, before, epoch).await;
            node.owner_changed(session, owner, epoch).await;
        }
    }
    Ok(applied_flag)
}

#[cfg(test)]
mod tests {
    //! Two (then three) stores in temp dirs over a `tokio::io::duplex`
    //! transport (the loopback of `replica/tests/sync_loopback.rs`).

    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;

    use agent::store::Store;
    use genai::chat::{ChatMessage, MessageContent};
    use parking_lot::Mutex;
    use replica::{ALPN_SESSIONS, ByteStream, PeerEvent, PeerId, Transport};
    use runtime::SessionId;
    use tokio::sync::{broadcast, mpsc};

    use crate::SessionsConfig;
    use crate::apply::{Applied, apply_log_row};
    use crate::ship::Shipper;
    use crate::sync::can_replay_from;
    use crate::types::LogRow;

    type Inbound = (PeerId, Box<dyn ByteStream>);

    #[derive(Default)]
    struct Switch {
        inboxes: Mutex<HashMap<PeerId, mpsc::UnboundedSender<Inbound>>>,
        links: Mutex<Vec<(PeerId, PeerId)>>,
    }

    impl Switch {
        fn linked(&self, a: &PeerId, b: &PeerId) -> bool {
            self.links
                .lock()
                .iter()
                .any(|(x, y)| (x == a && y == b) || (x == b && y == a))
        }
    }

    struct Loop {
        me: PeerId,
        switch: Arc<Switch>,
        inbox: tokio::sync::Mutex<mpsc::UnboundedReceiver<Inbound>>,
        events: broadcast::Sender<PeerEvent>,
    }

    #[async_trait::async_trait]
    impl Transport for Loop {
        fn peers(&self) -> Vec<PeerId> {
            let inboxes = self.switch.inboxes.lock();
            inboxes
                .keys()
                .filter(|p| **p != self.me && self.switch.linked(&self.me, p))
                .cloned()
                .collect()
        }

        async fn open(&self, peer: &PeerId, _alpn: &str) -> anyhow::Result<Box<dyn ByteStream>> {
            anyhow::ensure!(self.switch.linked(&self.me, peer), "{peer} is unreachable");
            let (mine, theirs) = tokio::io::duplex(1 << 20);
            let inboxes = self.switch.inboxes.lock();
            let to = inboxes
                .get(peer)
                .ok_or_else(|| anyhow::anyhow!("no such peer"))?;
            to.send((self.me.clone(), Box::new(theirs)))
                .map_err(|_| anyhow::anyhow!("peer gone"))?;
            Ok(Box::new(mine))
        }

        async fn accept(&self, _alpn: &str) -> anyhow::Result<Inbound> {
            self.inbox
                .lock()
                .await
                .recv()
                .await
                .ok_or_else(|| anyhow::anyhow!("switch closed"))
        }

        fn subscribe(&self) -> broadcast::Receiver<PeerEvent> {
            self.events.subscribe()
        }
    }

    struct Node {
        store: Store,
        shipper: Arc<Shipper>,
        transport: Arc<Loop>,
        _dir: tempfile::TempDir,
    }

    impl Node {
        fn me(&self) -> PeerId {
            self.transport.me.clone()
        }
    }

    /// A store opened as engine `name`, its shipper wired to a loopback
    /// transport the way `SessionSync::start_transport` wires the real one.
    async fn node(name: &str, switch: &Arc<Switch>) -> Node {
        node_in(
            name,
            tempfile::tempdir().unwrap(),
            switch,
            &SessionsConfig::default(),
        )
        .await
    }

    /// A node over an existing data dir (its `sessions.sqlite` may hold rows already).
    async fn node_in(
        name: &str,
        dir: tempfile::TempDir,
        switch: &Arc<Switch>,
        config: &SessionsConfig,
    ) -> Node {
        let me = PeerId(name.to_owned());
        let store = Store::open(&dir.path().join("sessions.sqlite"), Some(me.clone().into()))
            .await
            .unwrap();
        let shipper = Shipper::new(store.clone(), None, config);
        let (tx, rx) = mpsc::unbounded_channel();
        switch.inboxes.lock().insert(me.clone(), tx);
        let transport = Arc::new(Loop {
            me,
            switch: switch.clone(),
            inbox: tokio::sync::Mutex::new(rx),
            events: broadcast::channel(64).0,
        });
        let (accept, s) = (transport.clone(), shipper.clone());
        tokio::spawn(async move {
            while let Ok((peer, stream)) = accept.accept(ALPN_SESSIONS).await {
                let s = s.clone();
                tokio::spawn(async move {
                    if let Err(e) = s.serve(peer.clone(), stream).await {
                        eprintln!("stream from {peer} ended: {e:#}");
                    }
                });
            }
        });
        let (t, s) = (transport.clone(), shipper.clone());
        let mut events = t.subscribe();
        tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(PeerEvent::Connected(p)) => s.dial(t.clone(), p),
                    Ok(PeerEvent::Disconnected(p)) => s.hangup(&p),
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        Node {
            store,
            shipper,
            transport,
            _dir: dir,
        }
    }

    fn link(switch: &Switch, a: &Node, b: &Node, up: bool) {
        let (pa, pb) = (a.me(), b.me());
        let mut links = switch.links.lock();
        links.retain(|(x, y)| !((*x == pa && *y == pb) || (*x == pb && *y == pa)));
        if up {
            links.push((pa.clone(), pb.clone()));
        }
        drop(links);
        let ev = |p: PeerId| {
            if up {
                PeerEvent::Connected(p)
            } else {
                PeerEvent::Disconnected(p)
            }
        };
        let _ = a.transport.events.send(ev(pb));
        let _ = b.transport.events.send(ev(pa));
    }

    /// `(seq, role, text)` of every message row.
    async fn texts(store: &Store, id: SessionId) -> Vec<(i64, String, String)> {
        store
            .messages(id)
            .await
            .unwrap()
            .into_iter()
            .map(|(seq, m)| {
                (
                    seq,
                    format!("{:?}", m.role),
                    m.content.joined_texts().unwrap_or_default(),
                )
            })
            .collect()
    }

    /// `(id, owner, epoch, title)` of every session.
    async fn sessions(store: &Store) -> Vec<(String, String, u32, String)> {
        let mut v: Vec<_> = store
            .list_sessions()
            .await
            .unwrap()
            .into_iter()
            .map(|s| (s.id.to_string(), s.owner, s.epoch, s.title))
            .collect();
        v.sort();
        v
    }

    /// Poll `f` until it holds or 90 s pass (converges in about a second
    /// here; the margin is for a loaded CI box).
    async fn until<F: Future<Output = bool>>(what: &str, mut f: impl FnMut() -> F) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        while !f().await {
            assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn same_session(a: &Store, b: &Store, id: SessionId) -> bool {
        texts(a, id).await == texts(b, id).await && sessions(a).await == sessions(b).await
    }

    fn user(t: &str) -> ChatMessage {
        ChatMessage::user(t)
    }

    fn asst(t: &str) -> ChatMessage {
        ChatMessage::assistant(MessageContent::from_text(t))
    }

    #[tokio::test]
    async fn append_on_a_lands_on_b_with_the_same_content() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);

        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("hi")).await.unwrap();
        a.store.append(id, &asst("hello")).await.unwrap();
        until("B mirrors A", || same_session(&a.store, &b.store, id)).await;
        assert_eq!(texts(&b.store, id).await.len(), 2);
        let s = b.store.session(id).await.unwrap().unwrap();
        assert_eq!((s.owner.as_str(), s.epoch, s.here), ("A", 1, false));
        // B acked: A knows what B holds, and B's cursor for A is A's head.
        let head = a.store.log_seq();
        until("A records B's ack", || async {
            a.store
                .cursors()
                .await
                .unwrap()
                .iter()
                .any(|c| c.origin == "A" && c.peer == "B" && c.seq == head)
        })
        .await;
        assert!(
            b.store
                .cursors()
                .await
                .unwrap()
                .iter()
                .any(|c| c.origin == "A" && c.peer.is_empty() && c.seq == head)
        );
    }

    /// A store whose sessions predate 68 (owner backfilled at open, no log
    /// row ever written) still bootstraps a peer: its origin is offered at
    /// head 0, the snapshot is current to seq 0, and live rows follow.
    #[tokio::test]
    async fn a_store_with_sessions_but_no_log_bootstraps_a_peer() {
        let dir = tempfile::tempdir().unwrap();
        let id = SessionId::new();
        {
            let store = Store::open(
                &dir.path().join("sessions.sqlite"),
                Some(PeerId("A".into()).into()),
            )
            .await
            .unwrap();
            store
                .create_session(id, "m", None, None, None)
                .await
                .unwrap();
            store.append(id, &user("before 68")).await.unwrap();
            // What a pre-68 store looks like after migration: rows, no log.
            let mut tx = store.begin_apply().await.unwrap();
            sqlx::query("DELETE FROM session_log")
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            store.close().await;
        }
        let switch = Arc::new(Switch::default());
        let a = node_in("A", dir, &switch, &SessionsConfig::default()).await;
        assert_eq!(a.store.log_seq(), 0);
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);

        until("B bootstraps from A's empty-log snapshot", || {
            same_session(&a.store, &b.store, id)
        })
        .await;
        assert_eq!(texts(&b.store, id).await.len(), 1);
        assert!(
            b.store
                .cursors()
                .await
                .unwrap()
                .iter()
                .any(|c| c.origin == "A" && c.peer.is_empty() && c.seq == 0)
        );
        // Live rows follow from seq 1.
        a.store.append(id, &asst("after")).await.unwrap();
        until("live row after the snapshot", || {
            same_session(&a.store, &b.store, id)
        })
        .await;
        assert_eq!(texts(&b.store, id).await.len(), 2);
    }

    #[tokio::test]
    async fn cut_on_a_deletes_b_tail() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);

        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("one")).await.unwrap();
        a.store.append(id, &asst("1")).await.unwrap();
        let turn = a.store.append(id, &user("two")).await.unwrap();
        a.store.append(id, &asst("2")).await.unwrap();
        until("B has four rows", || async {
            texts(&b.store, id).await.len() == 4
        })
        .await;

        a.store.cut_to(id, turn).await.unwrap();
        a.store.commit_cut(id).await.unwrap();
        assert_eq!(texts(&a.store, id).await.len(), 2);
        until("B's tail is gone", || same_session(&a.store, &b.store, id)).await;
        assert_eq!(texts(&b.store, id).await.len(), 2);
    }

    #[tokio::test]
    async fn stale_epoch_rows_are_dropped() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("late")).await.unwrap();
        let rows: Vec<LogRow> = a
            .store
            .log_after(0)
            .await
            .unwrap()
            .into_iter()
            .map(Into::into)
            .collect();
        assert_eq!(rows.len(), 2);

        // B already saw epoch 2 of this session (a take elsewhere).
        assert!(b.store.set_fence(id, 2, "C").await.unwrap());
        for row in &rows {
            assert_eq!(
                apply_log_row(&b.store, &a.me(), row).await.unwrap(),
                Applied::StaleEpoch
            );
        }
        assert!(b.store.session(id).await.unwrap().is_none());
        // The same rows on a fence-free store apply, then repeat as duplicates.
        let c = node("C", &switch).await;
        for row in &rows {
            assert_eq!(
                apply_log_row(&c.store, &a.me(), row).await.unwrap(),
                Applied::Applied
            );
        }
        assert_eq!(
            apply_log_row(&c.store, &a.me(), &rows[1]).await.unwrap(),
            Applied::Duplicate
        );
        assert_eq!(texts(&c.store, id).await, texts(&a.store, id).await);
        // Applying set the fence from the session row.
        assert_eq!(c.store.fence(id).await.unwrap(), Some((1, "A".to_owned())));
    }

    #[tokio::test]
    async fn snapshot_bootstrap_equals_a_full_replay() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let c = node("C", &switch).await;
        link(&switch, &a, &c, true);

        // 1 000 messages over three sessions, replayed live to C.
        let ids: Vec<SessionId> = (0..3).map(|_| SessionId::new()).collect();
        for (i, id) in ids.iter().enumerate() {
            a.store
                .create_session(*id, "m", None, None, None)
                .await
                .unwrap();
            a.store
                .set_title(*id, &format!("session {i}"))
                .await
                .unwrap();
        }
        for n in 0..1000 {
            let id = ids[n % 3];
            let m = if n % 2 == 0 {
                user(&format!("u{n}"))
            } else {
                asst(&format!("a{n}"))
            };
            a.store.append(id, &m).await.unwrap();
        }
        until("C replayed everything", || async {
            for id in &ids {
                if texts(&a.store, *id).await != texts(&c.store, *id).await {
                    return false;
                }
            }
            sessions(&a.store).await == sessions(&c.store).await
        })
        .await;

        // Prune A's log (C acked it all): a newcomer can only be served a snapshot.
        until("C's ack reached A", || async {
            let head = a.store.log_seq();
            a.store
                .cursors()
                .await
                .unwrap()
                .iter()
                .any(|c| c.origin == "A" && c.peer == "C" && c.seq == head)
        })
        .await;
        crate::prune::tick(&a.store, &a.me(), 7).await.unwrap();
        assert!(a.store.log_after(0).await.unwrap().len() <= 1);

        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);
        until("B bootstrapped from a snapshot", || async {
            for id in &ids {
                if texts(&a.store, *id).await != texts(&b.store, *id).await {
                    return false;
                }
            }
            sessions(&a.store).await == sessions(&b.store).await
        })
        .await;
        assert_eq!(sessions(&b.store).await, sessions(&c.store).await);
        let head = a.store.log_seq();
        assert!(
            b.store
                .cursors()
                .await
                .unwrap()
                .iter()
                .any(|c| c.origin == "A" && c.peer.is_empty() && c.seq == head)
        );

        // Live rows keep flowing to the snapshot-bootstrapped peer.
        a.store
            .append(ids[0], &user("after snapshot"))
            .await
            .unwrap();
        until("B follows live", || {
            same_session(&a.store, &b.store, ids[0])
        })
        .await;
    }

    #[tokio::test]
    async fn prune_keeps_at_most_one_snapshot_of_history() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        for n in 0..50 {
            a.store.append(id, &user(&format!("{n}"))).await.unwrap();
        }
        let head = a.store.log_seq();
        assert_eq!(a.store.log_after(0).await.unwrap().len(), 51);

        // No known peer: everything but the head row goes (a peer bootstraps
        // from a snapshot); the head seeds `seq` at the next open.
        crate::prune::tick(&a.store, &a.me(), 7).await.unwrap();
        let left = a.store.log_after(0).await.unwrap();
        assert_eq!(left.iter().map(|r| r.seq).collect::<Vec<_>>(), vec![head]);
        assert_eq!(a.store.log_seq(), head);

        // A known peer behind the head: prune stops at its cursor.
        for n in 50..60 {
            a.store.append(id, &user(&format!("{n}"))).await.unwrap();
        }
        a.store.set_cursor("A", "B", head + 3).await.unwrap();
        crate::prune::tick(&a.store, &a.me(), 7).await.unwrap();
        let left: Vec<i64> = a
            .store
            .log_after(0)
            .await
            .unwrap()
            .iter()
            .map(|r| r.seq)
            .collect();
        // The row at the cursor stays (the anchor across a hole after it).
        assert_eq!(left, ((head + 3)..=(head + 10)).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn relays_a_to_c_through_b() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);

        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("hi")).await.unwrap();
        until("B mirrors A", || same_session(&a.store, &b.store, id)).await;

        // C only ever talks to B: bootstrap of A's rows comes from B's copy...
        let c = node("C", &switch).await;
        link(&switch, &b, &c, true);
        until("C bootstrapped via B", || {
            same_session(&a.store, &c.store, id)
        })
        .await;
        // ...and live rows are relayed.
        a.store.append(id, &asst("relayed")).await.unwrap();
        until("C follows A live via B", || {
            same_session(&a.store, &c.store, id)
        })
        .await;
        assert_eq!(texts(&c.store, id).await.len(), 2);
        let s = c.store.session(id).await.unwrap().unwrap();
        assert_eq!((s.owner.as_str(), s.here), ("A", false));
        assert!(!c.shipper.node().me.0.is_empty());
    }

    // ---- 139 R2: the harness outbox over the stream (no supervisor on either side) ----

    fn harness_row(session: SessionId, id: &str) -> agent::store::harness::HarnessRow {
        agent::store::harness::HarnessRow {
            id: id.into(),
            session: session.to_string(),
            kind: "job j1".into(),
            origin: "A".into(),
            text: "done".into(),
            wrapped: "<job_result id=\"j1\">done</job_result>".into(),
            scope: None,
            at: chrono::Utc::now().timestamp_millis(),
            attempts: 0,
            last_error: None,
        }
    }

    /// A session created on A, replicated to every node in `others`, then
    /// taken by each of `takers` in turn (epoch 2, 3, …) with every node
    /// seeing the final owner.
    async fn taken(a: &Node, others: &[&Node], takers: &[&Node]) -> SessionId {
        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        for o in others {
            until("replicated", || same_session(&a.store, &o.store, id)).await;
        }
        for (i, t) in takers.iter().enumerate() {
            let epoch = u32::try_from(i).unwrap() + 2;
            t.store.set_owner(id, &t.me().0, epoch).await.unwrap();
            t.store.set_fence(id, epoch, &t.me().0).await.unwrap();
            for o in others.iter().chain(std::iter::once(&a)) {
                until("owner row landed", || async {
                    o.store.owner(id).await.unwrap() == Some((t.me().0.clone(), epoch))
                })
                .await;
            }
        }
        id
    }

    async fn outbox(n: &Node) -> Vec<(String, i64, Option<String>)> {
        n.store
            .harness_outbox()
            .await
            .unwrap()
            .into_iter()
            .map(|r| (r.id, r.attempts, r.last_error))
            .collect()
    }

    #[tokio::test]
    async fn harness_outbox_row_waits_for_the_link_and_is_sent_on_connect() {
        let switch = Arc::new(Switch::default());
        let (a, b) = (node("A", &switch).await, node("B", &switch).await);
        link(&switch, &a, &b, true);
        let id = taken(&a, &[&b], &[&b]).await;
        link(&switch, &a, &b, false);
        tokio::time::sleep(Duration::from_millis(200)).await;

        a.store
            .harness_enqueue(&harness_row(id, "u1"))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            outbox(&a).await,
            vec![("u1".into(), 0, None)],
            "no link: nothing sent"
        );

        // The link returns: the row goes with the `Hello`; B has no supervisor
        // (a pairing run), so its ack refuses and A keeps the row with the reason.
        link(&switch, &a, &b, true);
        until("B answered", || async {
            outbox(&a).await == vec![("u1".into(), 1, Some("no supervisor here".into()))]
        })
        .await;
        assert!(
            b.store.harness_mark_seen("u1", 0).await.unwrap(),
            "a refused envelope is not remembered as seen"
        );
    }

    #[tokio::test]
    async fn harness_duplicate_id_is_acked_without_a_second_handoff() {
        let switch = Arc::new(Switch::default());
        let (a, b) = (node("A", &switch).await, node("B", &switch).await);
        link(&switch, &a, &b, true);
        let id = taken(&a, &[&b], &[&b]).await;
        // B handed this id to its supervisor before (a reconnect overlap resent it).
        assert!(b.store.harness_mark_seen("u2", 0).await.unwrap());
        a.store
            .harness_enqueue(&harness_row(id, "u2"))
            .await
            .unwrap();
        until("acked as seen: the row is gone", || async {
            outbox(&a).await.is_empty()
        })
        .await;
        assert!(
            !b.store.harness_mark_seen("u2", 0).await.unwrap(),
            "still seen, never unseen"
        );
    }

    #[tokio::test]
    async fn harness_row_follows_the_owner_when_the_session_moved_again() {
        let switch = Arc::new(Switch::default());
        let (a, b, c) = (
            node("A", &switch).await,
            node("B", &switch).await,
            node("C", &switch).await,
        );
        link(&switch, &a, &b, true);
        link(&switch, &a, &c, true);
        link(&switch, &b, &c, true);
        // B took it, then C did: the row's owner is re-resolved per attempt.
        let id = taken(&a, &[&b, &c], &[&b, &c]).await;
        link(&switch, &a, &c, false);
        link(&switch, &b, &c, false);
        tokio::time::sleep(Duration::from_millis(200)).await;

        a.store
            .harness_enqueue(&harness_row(id, "u3"))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            outbox(&a).await,
            vec![("u3".into(), 0, None)],
            "B is linked but is not the owner"
        );

        assert!(c.store.harness_mark_seen("u3", 0).await.unwrap());
        link(&switch, &a, &c, true);
        until("sent to C and acked", || async {
            outbox(&a).await.is_empty()
        })
        .await;
        assert!(
            b.store.harness_mark_seen("u3", 0).await.unwrap(),
            "B never saw it"
        );
    }

    #[tokio::test]
    async fn harness_rows_past_the_ttl_are_dropped_with_a_local_note() {
        let switch = Arc::new(Switch::default());
        let cfg = SessionsConfig {
            harness_outbox_ttl_secs: 0,
            ..SessionsConfig::default()
        };
        let a = node_in("A", tempfile::tempdir().unwrap(), &switch, &cfg).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);
        let id = taken(&a, &[&b], &[&b]).await;
        let before = texts(&a.store, id).await.len();
        let mut row = harness_row(id, "u4");
        row.at -= 1;
        a.store.harness_enqueue(&row).await.unwrap();
        until("dropped", || async { outbox(&a).await.is_empty() }).await;
        let t = texts(&a.store, id).await;
        assert_eq!(t.len(), before + 1);
        assert!(
            t.last()
                .unwrap()
                .2
                .contains("job j1 produced on A was not forwarded"),
            "{t:?}"
        );
        assert_eq!(
            texts(&b.store, id).await.len(),
            before,
            "the note is local to A"
        );
        assert!(
            b.store.harness_mark_seen("u4", 0).await.unwrap(),
            "never sent"
        );
    }

    // ---- 183 R1 (E-M3): mixed agent schemas ----

    /// A store opened as engine `A` with one session and two messages.
    async fn engine_a() -> (Store, tempfile::TempDir, SessionId) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            &dir.path().join("sessions.sqlite"),
            Some(PeerId("A".into()).into()),
        )
        .await
        .unwrap();
        let id = SessionId::new();
        store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        store.append(id, &user("hi")).await.unwrap();
        store.append(id, &asst("hello")).await.unwrap();
        (store, dir, id)
    }

    /// Connect a raw peer `Z` to a sync node over `store` and exchange
    /// `Hello`s: Z claims `schema` (`None` = a pre-183 peer) and holds
    /// `cursors`. Returns Z's end of the stream and A's `Hello` schema.
    async fn raw_peer(
        store: &Store,
        schema: Option<u32>,
        cursors: Vec<(PeerId, u64)>,
    ) -> (
        super::Stream,
        tokio::task::JoinHandle<anyhow::Result<()>>,
        Option<u32>,
    ) {
        let node = super::Node::new(store.clone(), None, Duration::from_secs(60));
        let (z, run, _, ours) = raw_on(node, schema, cursors).await;
        (z, run, ours)
    }

    /// [`raw_peer`] against an existing `node`; also returns the cursors of its `Hello`.
    async fn raw_on(
        node: Arc<super::Node>,
        schema: Option<u32>,
        cursors: Vec<(PeerId, u64)>,
    ) -> (
        super::Stream,
        tokio::task::JoinHandle<anyhow::Result<()>>,
        Vec<(PeerId, u64)>,
        Option<u32>,
    ) {
        raw_on_caps(node, schema, crate::types::CAP_CHUNKED_SNAPSHOT, cursors).await
    }

    async fn raw_on_caps(
        node: Arc<super::Node>,
        schema: Option<u32>,
        caps: u32,
        cursors: Vec<(PeerId, u64)>,
    ) -> (
        super::Stream,
        tokio::task::JoinHandle<anyhow::Result<()>>,
        Vec<(PeerId, u64)>,
        Option<u32>,
    ) {
        use futures::{SinkExt as _, StreamExt as _};
        let (mine, theirs) = tokio::io::duplex(1 << 20);
        let run = tokio::spawn(async move {
            super::run_stream(&node, PeerId("Z".into()), Box::new(mine)).await
        });
        let mut z = crate::events::framed(Box::new(theirs));
        let hello = crate::types::Msg::decode(&z.next().await.unwrap().unwrap()).unwrap();
        let crate::types::Msg::Hello {
            cursors: held,
            schema: ours,
            ..
        } = hello
        else {
            panic!("first frame is not a Hello: {hello:?}");
        };
        z.send(
            crate::types::Msg::Hello {
                cursors,
                schema,
                caps,
                snapshot_resumes: Vec::new(),
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();
        (z, run, held, ours)
    }

    /// Every frame Z receives until `quiet` passes with none.
    async fn drain(z: &mut super::Stream, quiet: Duration) -> Vec<crate::types::Msg> {
        use futures::StreamExt as _;
        let mut out = Vec::new();
        while let Ok(Some(frame)) = tokio::time::timeout(quiet, z.next()).await {
            out.push(crate::types::Msg::decode(&frame.unwrap()).unwrap());
        }
        out
    }

    /// A peer whose `Hello` has no schema (pre-183) or an older one is shipped
    /// nothing, neither the log tail nor a snapshot, at connect or live, and
    /// the cursor A keeps for it stays where its `Hello` put it. 63 is what
    /// 2.20.1 sends: its `messages` lacks 0065's `peer`, so applying our rows
    /// there would skip the table while its cursor advanced.
    #[tokio::test]
    async fn an_unknown_or_older_peer_is_held_without_moving_its_cursor() {
        let ours = agent::store::SESSIONS_WIRE_SCHEMA;
        for schema in [None, Some(63), Some(ours - 1)] {
            let (store, _dir, id) = engine_a().await;
            let a = PeerId("A".into());
            let (mut z, run, hello) = raw_peer(&store, schema, vec![(a, 1)]).await;
            assert_eq!(hello, Some(ours), "A announces its own schema");
            assert!(
                drain(&mut z, Duration::from_millis(400)).await.is_empty(),
                "{schema:?}: the tail 2.. is held"
            );
            store.append(id, &user("later")).await.unwrap();
            assert!(
                drain(&mut z, Duration::from_millis(400)).await.is_empty(),
                "{schema:?}: a live row is held too"
            );
            let cursor = store
                .cursors()
                .await
                .unwrap()
                .into_iter()
                .find(|c| c.origin == "A" && c.peer == "Z")
                .map(|c| c.seq);
            assert_eq!(cursor, Some(1), "{schema:?}: Z's cursor is not advanced");
            drop(z);
            let _ = run.await;
            store.close().await;
        }
    }

    /// After the held peer reconnects with the current schema (it upgraded),
    /// A ships from the cursor it held: every row after it arrives, once and
    /// in order, and live rows follow.
    #[tokio::test]
    async fn an_upgraded_peer_resumes_from_the_held_cursor() {
        let ours = agent::store::SESSIONS_WIRE_SCHEMA;
        let (store, _dir, id) = engine_a().await;
        let a = PeerId("A".into());
        let (mut z, run, _) = raw_peer(&store, None, vec![(a.clone(), 1)]).await;
        store.append(id, &asst("while held")).await.unwrap();
        assert!(drain(&mut z, Duration::from_millis(400)).await.is_empty());
        drop(z);
        let _ = run.await;

        // The upgraded Z: same cursors, now with a schema.
        let (mut z, _run, _) = raw_peer(&store, Some(ours), vec![(a, 1)]).await;
        let head = u64::try_from(store.log_seq()).unwrap();
        let mut seqs: Vec<u64> = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while seqs.last() != Some(&head) {
            assert!(tokio::time::Instant::now() < deadline, "got {seqs:?}");
            for m in drain(&mut z, Duration::from_millis(200)).await {
                match m {
                    crate::types::Msg::Log { rows, .. } => {
                        seqs.extend(rows.iter().map(|r| r.seq));
                    }
                    other => panic!("expected the log tail, got {other:?}"),
                }
            }
        }
        assert_eq!(seqs, (2..=head).collect::<Vec<_>>());
        store.append(id, &user("live")).await.unwrap();
        let live: Vec<u64> = drain(&mut z, Duration::from_millis(500))
            .await
            .into_iter()
            .flat_map(|m| match m {
                crate::types::Msg::Log { rows, .. } => {
                    rows.into_iter().map(|r| r.seq).collect::<Vec<_>>()
                }
                other => panic!("expected a log row, got {other:?}"),
            })
            .collect();
        assert_eq!(live.first(), Some(&(head + 1)), "{live:?}");
    }

    // ---- 2026-11 stall: catch-ups both ways, oversized rows, failures, status ----

    /// `n` bytes of text, distinct per `tag`.
    fn big(n: usize, tag: usize) -> String {
        format!("{tag}:{}", "x".repeat(n))
    }

    /// `session_cursors(origin, peer)`.
    async fn acked(store: &Store, origin: &str, peer: &str) -> Option<i64> {
        store
            .cursors()
            .await
            .unwrap()
            .into_iter()
            .find(|c| c.origin == origin && c.peer == peer)
            .map(|c| c.seq)
    }

    /// `n`'s sync-status entry for `peer` (empty when it has none).
    fn sync_of(n: &Node, peer: &str) -> crate::types::PeerSync {
        n.shipper
            .node()
            .sync_status(&[])
            .into_iter()
            .find(|s| s.peer == peer)
            .unwrap_or_default()
    }

    /// A held (older) peer upgrades while each side holds a backlog for the
    /// other larger than the transport's window (the duplex buffers 1 MiB):
    /// both catch-ups run at once and both arrive. While each side wrote its
    /// catch-up before reading anything, this wedged the stream forever
    /// without one error.
    #[tokio::test]
    async fn a_held_peer_that_upgrades_gets_the_backlog_while_shipping_its_own() {
        let ours = agent::store::SESSIONS_WIRE_SCHEMA;
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        b.shipper.node().set_schema(ours - 1);
        let (sa, sb) = (SessionId::new(), SessionId::new());
        a.store
            .create_session(sa, "m", None, None, None)
            .await
            .unwrap();
        b.store
            .create_session(sb, "m", None, None, None)
            .await
            .unwrap();
        b.store.append(sb, &user("from B")).await.unwrap();
        link(&switch, &a, &b, true);
        until("A applies B's rows while holding its own", || async {
            texts(&a.store, sb).await.len() == 1
        })
        .await;
        for n in 0..24 {
            a.store.append(sa, &user(&big(64 * 1024, n))).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            b.store.session(sa).await.unwrap().is_none(),
            "held: nothing of A's reached B"
        );
        assert!(sync_of(&a, "B").held && sync_of(&b, "A").held_by_peer);

        // B goes away, writes past the window itself, and returns upgraded.
        link(&switch, &a, &b, false);
        until("the stream is down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
        for n in 0..24 {
            b.store.append(sb, &asst(&big(64 * 1024, n))).await.unwrap();
        }
        b.shipper.node().set_schema(ours);
        link(&switch, &a, &b, true);
        until("both backlogs crossed", || async {
            texts(&a.store, sa).await == texts(&b.store, sa).await
                && texts(&a.store, sb).await == texts(&b.store, sb).await
                && sessions(&a.store).await == sessions(&b.store).await
        })
        .await;
        assert_eq!(texts(&b.store, sa).await.len(), 24);
        assert_eq!(texts(&a.store, sb).await.len(), 25);
        let (ha, hb) = (a.store.log_seq(), b.store.log_seq());
        until("each side's ack is back", || async {
            acked(&a.store, "A", "B").await == Some(ha)
                && acked(&b.store, "B", "A").await == Some(hb)
        })
        .await;
        assert!(!sync_of(&a, "B").held && !sync_of(&b, "A").held_by_peer);
    }

    /// A log row over one frame (a fork of a long session: one transaction,
    /// one changeset) never goes on the wire — the codec refused it and the
    /// stream failed at the same row on every redial. The peer gets a
    /// snapshot, every part under a frame, and both directions converge.
    #[tokio::test]
    async fn a_log_row_over_one_frame_goes_as_a_snapshot_and_both_ways_converge() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        for n in 0..3 {
            a.store.append(id, &user(&big(23 << 20, n))).await.unwrap();
        }
        let fork = a.store.fork(id, None, None).await.unwrap();
        let widest = a
            .store
            .log_after(0)
            .await
            .unwrap()
            .iter()
            .map(|r| r.changeset.len())
            .max()
            .unwrap();
        assert!(
            widest > super::ROW_MAX,
            "the fork is one row over a frame: {widest}"
        );
        let sb = SessionId::new();
        b.store
            .create_session(sb, "m", None, None, None)
            .await
            .unwrap();
        b.store.append(sb, &user("from B")).await.unwrap();

        link(&switch, &a, &b, true);
        let head = a.store.log_seq();
        until("B applied A to its head, A applied B", || async {
            acked(&b.store, "A", "").await == Some(head) && texts(&a.store, sb).await.len() == 1
        })
        .await;
        assert_eq!(texts(&a.store, fork).await, texts(&b.store, fork).await);
        assert_eq!(texts(&a.store, id).await, texts(&b.store, id).await);
        assert_eq!(texts(&b.store, fork).await.len(), 3);
        until("A has B's ack", || async {
            acked(&a.store, "A", "B").await == Some(head)
        })
        .await;
        // Live rows follow the snapshot, both ways.
        a.store.append(fork, &asst("after")).await.unwrap();
        b.store.append(sb, &asst("after")).await.unwrap();
        until("live both ways", || async {
            acked(&b.store, "A", "").await == Some(head + 1) && texts(&a.store, sb).await.len() == 2
        })
        .await;
    }

    /// Shipping one origin keeps failing (here on purpose): it is reported
    /// and retried, and the stream stays up — the other side's rows are
    /// still applied and acked. Once the failure clears, the rows go.
    #[tokio::test]
    async fn a_failing_origin_does_not_stop_the_other_way() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);
        let sa = SessionId::new();
        a.store
            .create_session(sa, "m", None, None, None)
            .await
            .unwrap();
        until("B mirrors A", || same_session(&a.store, &b.store, sa)).await;

        a.shipper.node().fail_ship.lock().insert(a.me());
        a.store.append(sa, &user("waits on A")).await.unwrap();
        let sb = SessionId::new();
        b.store
            .create_session(sb, "m", None, None, None)
            .await
            .unwrap();
        for n in 0..3 {
            b.store.append(sb, &user(&format!("b{n}"))).await.unwrap();
        }
        let hb = b.store.log_seq();
        until("A applies and acks B's rows", || async {
            texts(&a.store, sb).await.len() == 3 && acked(&b.store, "B", "A").await == Some(hb)
        })
        .await;
        assert!(texts(&b.store, sa).await.is_empty(), "A's row waits on A");
        let s = sync_of(&a, "B");
        assert!(s.up, "the stream stayed up: {s:?}");
        assert!(
            s.last_error
                .as_deref()
                .is_some_and(|e| e.starts_with("ship: ") && e.contains("test: shipping A fails")),
            "{s:?}"
        );

        a.shipper.node().fail_ship.lock().clear();
        a.store.append(sa, &asst("goes now")).await.unwrap();
        until("A's rows follow", || async {
            texts(&b.store, sa).await.len() == 2
        })
        .await;
    }

    /// A peer away so long that the sender pruned its log past the peer's
    /// cursor gets a snapshot; the backlogs of both sides converge.
    #[tokio::test]
    async fn a_peer_offline_past_the_pruned_log_gets_a_snapshot() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);
        let (sa, sb) = (SessionId::new(), SessionId::new());
        a.store
            .create_session(sa, "m", None, None, None)
            .await
            .unwrap();
        b.store
            .create_session(sb, "m", None, None, None)
            .await
            .unwrap();
        let both = || async {
            texts(&a.store, sa).await == texts(&b.store, sa).await
                && texts(&a.store, sb).await == texts(&b.store, sb).await
                && sessions(&a.store).await == sessions(&b.store).await
        };
        until("mirrored", both).await;
        let ha = a.store.log_seq();
        until("B acked A", || async {
            acked(&a.store, "A", "B").await == Some(ha)
        })
        .await;

        link(&switch, &a, &b, false);
        until("the stream is down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
        for n in 0..30 {
            a.store.append(sa, &user(&big(48 * 1024, n))).await.unwrap();
            b.store.append(sb, &asst(&big(48 * 1024, n))).await.unwrap();
        }
        // Days later: A's log no longer reaches back to B's cursor.
        a.store.prune_log_below(a.store.log_seq()).await.unwrap();
        assert!(
            a.store
                .log_after(0)
                .await
                .unwrap()
                .iter()
                .all(|r| r.seq > ha + 1)
        );
        link(&switch, &a, &b, true);
        until("both converge", both).await;
        assert_eq!(texts(&b.store, sa).await.len(), 30);
        let head = a.store.log_seq();
        until("B's cursor for A is A's head", || async {
            acked(&b.store, "A", "").await == Some(head)
        })
        .await;
    }

    /// The status surface (`sessions_sync`, `mesh_peers`): held either way,
    /// both log positions, and the rows behind each way.
    #[tokio::test]
    async fn the_sync_status_reports_lag_and_hold() {
        let ours = agent::store::SESSIONS_WIRE_SCHEMA;
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        b.shipper.node().set_schema(ours - 1);
        let (sa, sb) = (SessionId::new(), SessionId::new());
        a.store
            .create_session(sa, "m", None, None, None)
            .await
            .unwrap();
        for n in 0..3 {
            a.store.append(sa, &user(&format!("a{n}"))).await.unwrap();
        }
        b.store
            .create_session(sb, "m", None, None, None)
            .await
            .unwrap();
        b.store.append(sb, &user("b")).await.unwrap();
        let ha = u64::try_from(a.store.log_seq()).unwrap();
        let hb = u64::try_from(b.store.log_seq()).unwrap();
        assert_eq!(sync_of(&a, "B"), crate::types::PeerSync::default());

        link(&switch, &a, &b, true);
        until("A applied and acked B", || async {
            texts(&a.store, sb).await.len() == 1 && sync_of(&b, "A").acked == Some(hb)
        })
        .await;
        let s = sync_of(&a, "B");
        assert!(s.up && s.since.is_some() && s.last_hello.is_some(), "{s:?}");
        assert_eq!(
            (s.schema, s.held, s.held_by_peer),
            (Some(ours - 1), true, false)
        );
        assert_eq!((s.head, s.acked, s.behind_out), (ha, Some(0), Some(ha)));
        assert_eq!(
            (s.peer_head, s.applied, s.behind_in),
            (Some(hb), Some(hb), Some(0))
        );
        let s = sync_of(&b, "A");
        assert_eq!(
            (s.schema, s.held, s.held_by_peer),
            (Some(ours), false, true)
        );
        assert_eq!((s.head, s.acked, s.behind_out), (hb, Some(hb), Some(0)));
        assert_eq!(
            (s.peer_head, s.applied, s.behind_in),
            (Some(ha), None, Some(ha))
        );
        let line = b.shipper.node().peer_note("A").unwrap();
        assert!(
            line.starts_with("sessions=up since ")
                && line.contains(&format!(" in={ha} behind (applied ?/{ha})"))
                && line.contains("held_by_peer"),
            "{line}"
        );

        link(&switch, &a, &b, false);
        until("both see the stream down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
    }

    /// A row that keeps failing to apply: each failure ends the stream and
    /// the next one retries from the cursor; the third failure of the same
    /// seq asks for one snapshot (that `Hello` leaves the cursor out). When
    /// the snapshot fails too, none is asked again within `RESNAP_EVERY`:
    /// the streams go on retrying from the cursor (the dialer backs off).
    #[tokio::test]
    async fn a_row_that_keeps_failing_asks_for_one_snapshot_then_retries_from_the_cursor() {
        use futures::SinkExt as _;
        let ours = Some(agent::store::SESSIONS_WIRE_SCHEMA);
        let (store, _dir, _) = engine_a().await;
        store.set_cursor("Z", "", 5).await.unwrap();
        let node = super::Node::new(store.clone(), None, Duration::from_secs(60));
        let z = PeerId("Z".into());
        let bad_row = crate::types::Msg::Log {
            origin: z.clone(),
            rows: vec![LogRow {
                seq: 6,
                session_id: SessionId::new().to_string(),
                epoch: 1,
                changeset: vec![0xff; 32],
                hlc: String::new(),
            }],
        };
        let bad_snapshot = crate::types::Msg::SnapshotChunk {
            origin: z.clone(),
            next_cursor: crate::types::SnapshotCursor {
                snapshot_id: 1,
                start_seq: 9,
                sessions_max_rowid: 0,
                table_idx: 0,
                last_rowid: 0,
            },
            tables: vec![("not_replicated".into(), vec![1])],
            done: true,
        };
        let mut hellos = Vec::new();
        for _ in 0..9 {
            let (mut peer, run, held, _) = raw_on(node.clone(), ours, vec![]).await;
            let at = held.iter().find(|(o, _)| *o == z).map(|(_, s)| *s);
            hellos.push(at);
            // Asked for a snapshot, Z sends one that does not apply either.
            let frame = if at.is_none() {
                &bad_snapshot
            } else {
                &bad_row
            };
            peer.send(frame.encode().unwrap()).await.unwrap();
            let err = run.await.unwrap().unwrap_err();
            assert_eq!(
                err.downcast_ref::<super::Phase>(),
                Some(&super::Phase::Apply),
                "{err:#}"
            );
        }
        let c = Some(5);
        assert_eq!(hellos, [c, c, c, None, c, c, c, c, c]);
        assert!(
            node.sync_status(&[]).iter().any(|s| s.peer == "Z"
                && s.last_error.as_deref().is_some_and(
                    |e| e.starts_with("apply: row 6 ") && e.contains("retries from the cursor")
                )),
            "{:?}",
            node.sync_status(&[])
        );
    }

    /// A hole in the origin's own log (a seq an older build burned) is
    /// stepped over on the direct stream: every row after it applies at
    /// once — no rows parked behind it, no gap wait, no resync, no snapshot.
    #[tokio::test]
    async fn a_hole_in_the_origins_log_is_stepped_over_on_the_direct_stream() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);
        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        let first = a.store.log_head();
        until("B holds A's first row", || async {
            acked(&b.store, "A", "").await == Some(first)
        })
        .await;
        link(&switch, &a, &b, false);
        until("the stream is down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
        for n in 0..10 {
            a.store.append(id, &user(&format!("{n}"))).await.unwrap();
        }
        let head = a.store.log_head();
        // Seq head - 5 was never committed: it is not in A's log.
        let mut tx = a.store.begin_apply().await.unwrap();
        sqlx::query("DELETE FROM session_log WHERE seq = ?")
            .bind(head - 5)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        link(&switch, &a, &b, true);
        until("B applied A to its head", || async {
            acked(&b.store, "A", "").await == Some(head)
        })
        .await;
        assert_eq!(
            texts(&b.store, id).await.len(),
            9,
            "all but the hole's message"
        );
        let s = sync_of(&b, "A");
        assert!(s.last_error.is_none(), "no gap, no resync: {s:?}");
    }

    /// Rows of a relayed origin may wait behind a gap, but at most
    /// `BATCH_ROWS` of them: one more ends the stream as a gap resync and
    /// drops what waited (bounded memory).
    #[tokio::test]
    async fn rows_waiting_behind_a_relayed_gap_are_capped() {
        use futures::SinkExt as _;
        let (store, _dir, _) = engine_a().await;
        let node = super::Node::new(store.clone(), None, Duration::from_secs(60));
        let ours = Some(agent::store::SESSIONS_WIRE_SCHEMA);
        let (mut z, run, _, _) = raw_on(node.clone(), ours, vec![]).await;
        let row = |seq| LogRow {
            seq,
            session_id: SessionId::new().to_string(),
            epoch: 1,
            changeset: Vec::new(),
            hlc: String::new(),
        };
        // C's rows relayed by Z from seq 2 on: row 1 never comes.
        let rows: Vec<LogRow> = (2..=super::BATCH_ROWS as u64 + 2).map(row).collect();
        z.send(
            crate::types::Msg::Log {
                origin: PeerId("C".into()),
                rows,
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();
        let err = run.await.unwrap().unwrap_err();
        assert_eq!(
            err.downcast_ref::<super::Phase>(),
            Some(&super::Phase::Gap),
            "{err:#}"
        );
        assert!(node.pending.lock().is_empty());
    }

    /// A peer that stops reading (the 2026-11 wedge, seen from one side):
    /// the waiting send is reported with peer, phase, bytes and seconds
    /// while the stream is still up, instead of hanging in silence.
    #[tokio::test]
    async fn a_send_the_peer_does_not_take_is_reported_while_it_waits() {
        let (store, _dir, id) = engine_a().await;
        for n in 0..24 {
            store.append(id, &user(&big(64 * 1024, n))).await.unwrap();
        }
        let node = super::Node::new(store.clone(), None, Duration::from_secs(60));
        let ours = Some(agent::store::SESSIONS_WIRE_SCHEMA);
        // Z holds A through 1 and never reads: the 1.5 MB tail outgrows the 1 MiB duplex.
        let (_z, run, _, _) = raw_on(node.clone(), ours, vec![(PeerId("A".into()), 1)]).await;
        until("the stalled send is reported", || async {
            node.sync_status(&[]).iter().any(|s| {
                s.peer == "Z"
                    && s.up
                    && s.last_error.as_deref().is_some_and(|e| {
                        e.starts_with("ship: ") && e.contains("waiting for the peer to read")
                    })
            })
        })
        .await;
        assert!(
            !run.is_finished(),
            "the stream waits; it ends only after SEND_STALL"
        );
    }

    /// A write dropped after its commit took a seq but before COMMIT: the
    /// next write reuses that seq, so a snapshot built meanwhile must not
    /// claim it — a peer whose cursor passed it would drop the reused row as
    /// a duplicate, forever.
    #[tokio::test]
    async fn a_snapshot_does_not_claim_the_seq_of_a_cancelled_commit() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("one")).await.unwrap();
        let before = a.store.log_seq();
        let msg = user("cancelled");
        let mut write = Box::pin(a.store.append(id, &msg));
        // Poll until the commit took its seq, then drop it (before COMMIT).
        std::future::poll_fn(|cx| match write.as_mut().poll(cx) {
            std::task::Poll::Ready(r) => panic!("finished before it could be dropped: {r:?}"),
            std::task::Poll::Pending if a.store.log_seq() > before => std::task::Poll::Ready(()),
            std::task::Poll::Pending => std::task::Poll::Pending,
        })
        .await;
        drop(write);

        // B has no cursor for A: it bootstraps from a snapshot of A.
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);
        until("B bootstrapped from A", || async {
            texts(&b.store, id).await == texts(&a.store, id).await
        })
        .await;
        a.store.append(id, &asst("after")).await.unwrap();
        until("B has the row written after the cancelled one", || async {
            texts(&b.store, id).await == texts(&a.store, id).await
        })
        .await;
        assert_eq!(
            texts(&b.store, id).await.last().map(|t| t.2.clone()),
            Some("after".to_owned())
        );
    }

    /// A hole right after the peer's cursor: the frame starts with the row
    /// at the cursor as an anchor (a duplicate there), and the peer steps
    /// over the hole — log rows, not a full snapshot.
    #[tokio::test]
    async fn a_hole_right_after_the_cursor_ships_the_log_with_an_anchor() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);
        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("0")).await.unwrap();
        let cursor = a.store.log_head();
        until("B acked A", || async {
            acked(&a.store, "A", "B").await == Some(cursor)
        })
        .await;
        link(&switch, &a, &b, false);
        until("the stream is down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
        for n in 1..=5 {
            a.store.append(id, &user(&format!("{n}"))).await.unwrap();
        }
        let head = a.store.log_head();
        // Seq cursor + 1 was never committed; prune kept the cursor's row.
        crate::prune::tick(&a.store, &a.me(), 7).await.unwrap();
        let mut tx = a.store.begin_apply().await.unwrap();
        sqlx::query("DELETE FROM session_log WHERE seq = ?")
            .bind(cursor + 1)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            a.store.log_page(cursor - 1, 2).await.unwrap()[0].seq,
            cursor,
            "the anchor row is there"
        );

        link(&switch, &a, &b, true);
        until("B applied A to its head", || async {
            acked(&b.store, "A", "").await == Some(head)
        })
        .await;
        // A snapshot would have carried the hole's message too.
        assert_eq!(
            texts(&b.store, id).await.len(),
            5,
            "log rows, not a snapshot"
        );
        assert!(sync_of(&b, "A").last_error.is_none());
    }

    /// A snapshot request waits for a `Hello` that can answer it: a stream
    /// to a peer that never said it holds the origin leaves it pending; the
    /// next `Hello` to one whose last `Hello` listed the origin takes it.
    #[tokio::test]
    async fn a_snapshot_request_waits_for_a_peer_that_holds_the_origin() {
        let ours = Some(agent::store::SESSIONS_WIRE_SCHEMA);
        let (store, _dir, _) = engine_a().await;
        store.set_cursor("C", "", 4).await.unwrap();
        let node = super::Node::new(store.clone(), None, Duration::from_secs(60));
        let c = PeerId("C".into());
        node.resnap.lock().insert(c.clone());
        let c_at = |held: &[(PeerId, u64)]| held.iter().find(|(o, _)| *o == c).map(|(_, s)| *s);

        // Z has said nothing about C yet: the request stays pending.
        let (z, run, held, _) = raw_on(node.clone(), ours, vec![(c.clone(), 4)]).await;
        assert_eq!(c_at(&held), Some(4));
        assert!(node.resnap.lock().contains(&c));
        drop(z);
        let _ = run.await;
        // Z's last `Hello` listed C: this `Hello` asks it for C's snapshot.
        let (_z, _run, held, _) = raw_on(node.clone(), ours, vec![(c.clone(), 4)]).await;
        assert_eq!(c_at(&held), None);
        assert!(node.resnap.lock().is_empty());
    }

    /// An anchor that cannot share a frame with the row after the hole (the
    /// two over `ROW_MAX`) would leave the hole at a frame start, where the
    /// peer waits, resyncs and is sent the same frames again: a snapshot
    /// instead, and the peer converges.
    #[tokio::test]
    async fn an_anchor_too_big_to_share_a_frame_falls_back_to_a_snapshot() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);
        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user(&big(34 << 20, 0))).await.unwrap();
        let cursor = a.store.log_head();
        until("B acked A", || async {
            acked(&a.store, "A", "B").await == Some(cursor)
        })
        .await;
        link(&switch, &a, &b, false);
        until("the stream is down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
        a.store.append(id, &user("hole")).await.unwrap();
        a.store.append(id, &user(&big(34 << 20, 1))).await.unwrap();
        let head = a.store.log_head();
        let mut tx = a.store.begin_apply().await.unwrap();
        sqlx::query("DELETE FROM session_log WHERE seq = ?")
            .bind(cursor + 1)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        link(&switch, &a, &b, true);
        until("B applied A to its head", || async {
            acked(&b.store, "A", "").await == Some(head)
        })
        .await;
        // Only a snapshot carries the hole row's message.
        assert_eq!(texts(&b.store, id).await, texts(&a.store, id).await);
        assert_eq!(texts(&b.store, id).await.len(), 3);
    }

    // ---- 2026-12 snapshot death-spiral fixes: read-tx, chunked/resumable, circuit breaker ----

    /// Reproduces the lagging-cursor-below-pruned-min scenario with a snapshot
    /// larger than the old 4 MiB `PART_BYTES` while verifying concurrent async
    /// tasks on the same runtime are not starved during `sqlite3changeset_apply`.
    #[tokio::test]
    async fn cursor_below_pruned_min_catches_up_end_to_end_across_large_snapshot() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);

        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("initial")).await.unwrap();
        let initial_seq = a.store.log_head();
        until("B catches initial row", || async {
            acked(&b.store, "A", "").await == Some(initial_seq)
        })
        .await;

        // Disconnect B, write > 6 MiB on A (larger than old 4 MiB PART_BYTES
        // and spanning multiple 1 MiB streamed parts), and prune A's log past B's cursor.
        link(&switch, &a, &b, false);
        until("stream down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
        for n in 0..24 {
            a.store
                .append(id, &user(&big(256 * 1024, n)))
                .await
                .unwrap();
        }
        let head = a.store.log_head();
        a.store.prune_log_below(head).await.unwrap();
        let min_retained = a
            .store
            .log_after(0)
            .await
            .unwrap()
            .first()
            .map(|r| r.seq)
            .unwrap();
        assert!(
            min_retained > initial_seq + 1,
            "B's cursor {initial_seq} is strictly below pruned min {min_retained}"
        );

        // Run a concurrent heartbeat timer on the same tokio runtime to prove
        // snapshot apply (via `with_raw_blocking` + yield) does not starve the loop.
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_t = stop.clone();
        let ticks = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let ticks_t = ticks.clone();
        let heartbeat = tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_millis(10));
            while !stop_t.load(std::sync::atomic::Ordering::Relaxed) {
                iv.tick().await;
                ticks_t.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        });

        link(&switch, &a, &b, true);
        until(
            "B catches up past pruned log via streamed snapshot",
            || async { acked(&b.store, "A", "").await == Some(head) },
        )
        .await;
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        heartbeat.await.unwrap();

        assert!(
            ticks.load(std::sync::atomic::Ordering::Relaxed) > 0,
            "runtime stayed responsive during multi-MB snapshot apply"
        );
        assert_eq!(texts(&b.store, id).await, texts(&a.store, id).await);
        assert_eq!(texts(&b.store, id).await.len(), 25);
        until("A records B's updated ack", || async {
            acked(&a.store, "A", "B").await == Some(head)
        })
        .await;

        // Live rows continue flowing normally after snapshot catch-up.
        a.store
            .append(id, &asst("live after snapshot"))
            .await
            .unwrap();
        until("live row arrives on B", || async {
            acked(&b.store, "A", "").await == Some(head + 1)
        })
        .await;
        assert_eq!(texts(&b.store, id).await.len(), 26);
    }

    /// Public `apply_log_row` and `snapshot::apply_chunk` must never panic even
    /// when invoked from a `tokio::task::LocalSet` / `spawn_local` on a
    /// multi-threaded runtime (where `tokio::task::block_in_place` panics).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn apply_log_row_and_snapshot_do_not_panic_inside_local_set() {
        let dir = tempfile::tempdir().unwrap();
        let origin = PeerId("A".into());
        let store_a = Store::open(&dir.path().join("a.sqlite"), Some(origin.clone().into()))
            .await
            .unwrap();
        let store_b = Store::open(
            &dir.path().join("b.sqlite"),
            Some(PeerId("B".into()).into()),
        )
        .await
        .unwrap();
        let store_c = Store::open(
            &dir.path().join("c.sqlite"),
            Some(PeerId("C".into()).into()),
        )
        .await
        .unwrap();
        let id = SessionId::new();
        store_a
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        // > 32 KiB payload so `BLOCKING_SCAN_MIN` threshold is exceeded too.
        store_a.append(id, &user(&big(40 * 1024, 0))).await.unwrap();
        let rows: Vec<LogRow> = store_a
            .log_after(0)
            .await
            .unwrap()
            .into_iter()
            .map(Into::into)
            .collect();
        let mut chunks = Vec::new();
        let mut cur = None;
        loop {
            let ch = crate::snapshot::extract_chunk(
                &store_a,
                None,
                &origin,
                cur,
                crate::snapshot::ChunkLimits::default(),
            )
            .await
            .unwrap();
            let next = ch.next_cursor.clone();
            let done = ch.done;
            chunks.push(ch);
            if done {
                break;
            }
            cur = Some(next);
        }

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                tokio::task::spawn_local(async move {
                    for row in &rows {
                        assert_eq!(
                            apply_log_row(&store_b, &origin, row).await.unwrap(),
                            Applied::Applied
                        );
                    }
                    for ch in &chunks {
                        crate::snapshot::apply_chunk(
                            &store_c,
                            &origin,
                            &origin,
                            &ch.next_cursor,
                            &ch.tables,
                            ch.done,
                        )
                        .await
                        .unwrap();
                    }
                    assert_eq!(texts(&store_b, id).await.len(), 1);
                    assert_eq!(texts(&store_c, id).await.len(), 1);
                    store_b.close().await;
                    store_c.close().await;
                })
                .await
                .unwrap();
            })
            .await;
        store_a.close().await;
    }

    /// Repeated interrupted or unacked chunked snapshot attempts back off
    /// exponentially (doubling to cap), skip rebuilding during backoff windows,
    /// emit one WARN per backoff step (not per attempt), and reset when
    /// `Msg::SnapshotAck` or `Msg::Hello` confirms progress.
    #[tokio::test]
    async fn snapshot_circuit_breaker_backs_off_exponentially_warns_once_per_step_and_resets_on_ack_or_hello()
     {
        use futures::{SinkExt as _, StreamExt as _};

        let (store, _dir, id) = engine_a().await;
        for n in 0..20 {
            store.append(id, &user(&big(1024, n))).await.unwrap();
        }
        let head = u64::try_from(store.log_head()).unwrap();
        // Prune log so cursor 1 always falls back to a snapshot.
        store
            .prune_log_below(i64::try_from(head).unwrap())
            .await
            .unwrap();

        let node = super::Node::new(store.clone(), None, Duration::from_secs(60));
        node.set_snapshot_chunk_max_rows(4);
        node.set_snapshot_backoff(Duration::from_millis(80), Duration::from_millis(320));
        let ours = Some(agent::store::SESSIONS_WIRE_SCHEMA);
        let a = PeerId("A".into());

        // Helper: connect raw peer Z advertising CAP_CHUNKED_SNAPSHOT, read the
        // first SnapshotChunk, then drop WITHOUT sending SnapshotAck.
        let fail_once = || {
            let node = node.clone();
            let a = a.clone();
            async move {
                let (mine, theirs) = tokio::io::duplex(1 << 20);
                let run = tokio::spawn(async move {
                    super::run_stream_tracked(&node, PeerId("Z".into()), Box::new(mine)).await
                });
                let mut z = crate::events::framed(Box::new(theirs));
                let _hello = crate::types::Msg::decode(&z.next().await.unwrap().unwrap()).unwrap();
                z.send(
                    crate::types::Msg::Hello {
                        cursors: vec![(a, 1)],
                        schema: ours,
                        caps: crate::types::CAP_CHUNKED_SNAPSHOT,
                        snapshot_resumes: Vec::new(),
                    }
                    .encode()
                    .unwrap(),
                )
                .await
                .unwrap();
                let first = z.next().await.unwrap().unwrap();
                let msg = crate::types::Msg::decode(&first).unwrap();
                assert!(
                    matches!(msg, crate::types::Msg::SnapshotChunk { .. }),
                    "expected first SnapshotChunk, got {msg:?}"
                );
                // Close before acking chunk 1.
                drop(z);
                let (_r, progressed) = run.await.unwrap();
                assert!(
                    !progressed,
                    "interrupted snapshot with no SnapshotAck must not report progress"
                );
            }
        };

        // Failure 1 -> backoff 80ms, 1 WARN.
        fail_once().await;
        assert_eq!(
            node.snapshot_builds
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert_eq!(
            node.snapshot_warns
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert_eq!(
            node.sync_status(&[])
                .into_iter()
                .find(|s| s.peer == "Z")
                .and_then(|s| s.snapshot)
                .map(|p| p.state),
            Some(crate::types::SnapshotState::Failed),
            "interrupted snapshot must leave PeerSync.snapshot in failed state"
        );

        // Reconnect immediately during the 80ms backoff window: NO rebuild, NO extra WARN.
        let (mut z_skip, run_skip, _, _) = raw_on(node.clone(), ours, vec![(a.clone(), 1)]).await;
        assert!(
            drain(&mut z_skip, Duration::from_millis(30))
                .await
                .is_empty(),
            "snapshot must be skipped during backoff window"
        );
        drop(z_skip);
        let _ = run_skip.await;
        assert_eq!(
            node.snapshot_builds
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert_eq!(
            node.snapshot_warns
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );

        // Wait past 80ms -> Failure 2 -> backoff doubles to 160ms, 2nd WARN.
        tokio::time::sleep(Duration::from_millis(90)).await;
        fail_once().await;
        assert_eq!(
            node.snapshot_builds
                .load(std::sync::atomic::Ordering::Relaxed),
            2
        );
        assert_eq!(
            node.snapshot_warns
                .load(std::sync::atomic::Ordering::Relaxed),
            2
        );

        // Still backed off at 60ms (< 160ms): skipped, no extra WARN.
        tokio::time::sleep(Duration::from_millis(60)).await;
        let (mut z_skip2, run_skip2, _, _) = raw_on(node.clone(), ours, vec![(a.clone(), 1)]).await;
        assert!(
            drain(&mut z_skip2, Duration::from_millis(30))
                .await
                .is_empty()
        );
        drop(z_skip2);
        let _ = run_skip2.await;
        assert_eq!(
            node.snapshot_builds
                .load(std::sync::atomic::Ordering::Relaxed),
            2
        );
        assert_eq!(
            node.snapshot_warns
                .load(std::sync::atomic::Ordering::Relaxed),
            2
        );

        // Wait past 160ms -> Failure 3 -> backoff caps at 320ms, 3rd WARN.
        tokio::time::sleep(Duration::from_millis(120)).await;
        fail_once().await;
        assert_eq!(
            node.snapshot_builds
                .load(std::sync::atomic::Ordering::Relaxed),
            3
        );
        assert_eq!(
            node.snapshot_warns
                .load(std::sync::atomic::Ordering::Relaxed),
            3
        );

        // Wait past 320ms -> Failure 4 (still capped at 320ms): NO 4th WARN.
        tokio::time::sleep(Duration::from_millis(340)).await;
        fail_once().await;
        assert_eq!(
            node.snapshot_builds
                .load(std::sync::atomic::Ordering::Relaxed),
            4
        );
        assert_eq!(
            node.snapshot_warns
                .load(std::sync::atomic::Ordering::Relaxed),
            3,
            "capped backoff step must not emit duplicate WARNs"
        );

        // Wait past 320ms -> Peer acks chunk 1 with `Msg::SnapshotAck`:
        // breaker resets immediately & stream reports progress!
        tokio::time::sleep(Duration::from_millis(340)).await;
        let (mine, theirs) = tokio::io::duplex(1 << 20);
        let run_ok = tokio::spawn({
            let node = node.clone();
            async move { super::run_stream_tracked(&node, PeerId("Z".into()), Box::new(mine)).await }
        });
        let mut z_ok = crate::events::framed(Box::new(theirs));
        let _hello = crate::types::Msg::decode(&z_ok.next().await.unwrap().unwrap()).unwrap();
        z_ok.send(
            crate::types::Msg::Hello {
                cursors: vec![(a.clone(), 1)],
                schema: ours,
                caps: crate::types::CAP_CHUNKED_SNAPSHOT,
                snapshot_resumes: Vec::new(),
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();
        while let Some(Ok(frame)) = tokio::time::timeout(Duration::from_secs(5), z_ok.next())
            .await
            .unwrap()
        {
            if let crate::types::Msg::SnapshotChunk {
                origin,
                next_cursor,
                done,
                ..
            } = crate::types::Msg::decode(&frame).unwrap()
            {
                z_ok.send(
                    crate::types::Msg::SnapshotAck {
                        origin,
                        cursor: next_cursor,
                        done,
                    }
                    .encode()
                    .unwrap(),
                )
                .await
                .unwrap();
                if done {
                    break;
                }
            }
        }
        until("breaker reset on SnapshotAck", || async {
            node.snapshot_backoff
                .lock()
                .get(&(PeerId("Z".into()), a.clone()))
                .is_none()
        })
        .await;
        drop(z_ok);
        let (_r, progressed) = run_ok.await.unwrap();
        assert!(progressed, "SnapshotAck must mark stream as progressed");
        assert_eq!(
            node.snapshot_builds
                .load(std::sync::atomic::Ordering::Relaxed),
            5
        );

        // Next failure starts fresh at min (80ms) and logs a new WARN (step 1 again).
        fail_once().await;
        assert_eq!(
            node.snapshot_builds
                .load(std::sync::atomic::Ordering::Relaxed),
            6
        );
        assert_eq!(
            node.snapshot_warns
                .load(std::sync::atomic::Ordering::Relaxed),
            4
        );
        assert!(
            node.snapshot_backoff
                .lock()
                .get(&(PeerId("Z".into()), a.clone()))
                .is_some()
        );

        // A subsequent `Msg::Hello` with cursor >= `head` (e.g. caught up via
        // relay) also resets the circuit breaker.
        let (z_hello, run_hello, _, _) = raw_on(node.clone(), ours, vec![(a.clone(), head)]).await;
        until(
            "Hello with cursor >= target_seq must reset circuit breaker",
            || async {
                node.snapshot_backoff
                    .lock()
                    .get(&(PeerId("Z".into()), a.clone()))
                    .is_none()
            },
        )
        .await;
        drop(z_hello);
        let _ = run_hello.await;
        store.close().await;
    }

    /// 0095: `sessions.remote_parent_session` and `sessions.remote_parent_engine`
    /// replicate over the session log from B to A, while a local root arrives
    /// with both fields `None`.
    #[tokio::test]
    async fn remote_parent_replicates_to_peer() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);

        let remote_root = SessionId::new();
        b.store
            .create_session(remote_root, "m", None, None, None)
            .await
            .unwrap();
        b.store
            .set_remote_parent(remote_root, "parent-sid", Some("A"))
            .await
            .unwrap();

        let local_root = SessionId::new();
        b.store
            .create_session(local_root, "m", None, None, None)
            .await
            .unwrap();

        until("A receives B's remote_parent columns", || async {
            let Ok(Some(r)) = a.store.session(remote_root).await else {
                return false;
            };
            let Ok(Some(_)) = a.store.session(local_root).await else {
                return false;
            };
            r.remote_parent.as_deref() == Some("parent-sid")
                && r.remote_parent_engine.as_deref() == Some("A")
        })
        .await;

        let replicated = a.store.session(remote_root).await.unwrap().unwrap();
        assert_eq!(replicated.remote_parent.as_deref(), Some("parent-sid"));
        assert_eq!(replicated.remote_parent_engine.as_deref(), Some("A"));
        assert_eq!(replicated.owner, "B");
        assert!(!replicated.here);

        let replicated_local = a.store.session(local_root).await.unwrap().unwrap();
        assert_eq!(replicated_local.remote_parent, None);
        assert_eq!(replicated_local.remote_parent_engine, None);
    }

    /// Test 1: A pruned-log backlog whose total extraction time exceeds the
    /// read-transaction lifetime cap catches up across multiple short read-tx
    /// chunks with the cap lowered, converging with `acked == head`,
    /// `behind_out == 0`, zero errors, every row present, and every single
    /// chunk bounded by the configured row, byte, and soft-time limits.
    #[tokio::test]
    async fn chunked_catchup_converges_backlog_exceeding_read_tx_lifetime_cap() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);

        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("initial")).await.unwrap();
        let initial_seq = a.store.log_head();
        until("B catches initial row", || async {
            acked(&b.store, "A", "").await == Some(initial_seq)
        })
        .await;

        // Disconnect B, build a mixed backlog on A (large rows that hit the
        // byte limit and small rows that hit the soft-time / row limits), and
        // prune A's log past B's cursor so catch-up must take the snapshot
        // path (as on hub 333 -> P50).
        link(&switch, &a, &b, false);
        until("stream down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
        let large_body = "x".repeat(2_400);
        for n in 0..6 {
            a.store
                .append(id, &user(&format!("large-{n:02}-{large_body}")))
                .await
                .unwrap();
        }
        for n in 0..20 {
            a.store
                .append(id, &user(&format!("m{n:02}")))
                .await
                .unwrap();
        }
        let head = a.store.log_head();
        a.store.prune_log_below(head).await.unwrap();

        // Lower READ_TX_MAX_LIFETIME to 500 ms and add 25 ms per-row extraction
        // delay: 28 rows (1 session + 27 messages) * 25 ms = 700 ms > 500 ms
        // cap (so a single read tx exceeds the cap and fails), while chunked
        // catch-up bounds every chunk by row, byte, and soft-time limits.
        let max_read_tx = Duration::from_millis(500);
        let chunk_time_budget = Duration::from_millis(60);
        let chunk_max_rows = 10usize;
        let chunk_max_bytes = 4_096usize;
        let per_row_delay = Duration::from_millis(25);
        a.shipper
            .node()
            .set_snapshot_read_tx_max_lifetime(max_read_tx);
        a.shipper
            .node()
            .set_snapshot_chunk_time_budget(chunk_time_budget);
        a.shipper.node().set_snapshot_chunk_max_rows(chunk_max_rows);
        a.shipper.node().set_snapshot_part_bytes(chunk_max_bytes);
        a.shipper.node().set_snapshot_per_row_delay(per_row_delay);

        link(&switch, &a, &b, true);
        until("B catches up across multiple bounded chunks", || async {
            let st = sync_of(&a, "B");
            if let Some(err) = &st.last_error {
                panic!("catch-up failed with error: {err}");
            }
            acked(&b.store, "A", "").await == Some(head)
                && acked(&a.store, "A", "B").await == Some(head)
        })
        .await;

        let st = sync_of(&a, "B");
        assert_eq!(st.acked, Some(u64::try_from(head).unwrap()));
        assert_eq!(st.behind_out, Some(0));
        assert!(
            st.last_error.is_none(),
            "unexpected error: {:?}",
            st.last_error
        );
        let b_stats = a.shipper.node().snapshot_chunk_stats.lock().clone();
        assert!(
            b_stats.len() >= 4,
            "expected backlog to span multiple chunks, got {}",
            b_stats.len()
        );
        let max_b_elapsed = chunk_time_budget + per_row_delay + Duration::from_millis(80);
        for (idx, stat) in b_stats.iter().enumerate() {
            assert!(
                stat.rows <= chunk_max_rows,
                "B chunk {idx} extracted {} rows, exceeding row limit {chunk_max_rows}",
                stat.rows
            );
            assert!(
                stat.bytes <= chunk_max_bytes,
                "B chunk {idx} extracted {} bytes, exceeding byte limit {chunk_max_bytes}",
                stat.bytes
            );
            assert!(
                stat.elapsed <= max_b_elapsed,
                "B chunk {idx} took {:?}, exceeding soft-time limit {:?} (+ slack -> {:?})",
                stat.elapsed,
                chunk_time_budget,
                max_b_elapsed
            );
        }
        assert!(
            b_stats.iter().any(|s| s.rows > 0 && s.bytes > 0),
            "expected non-empty chunk stats for B"
        );
        assert_eq!(texts(&b.store, id).await, texts(&a.store, id).await);
        assert_eq!(texts(&b.store, id).await.len(), 27);

        // Second catch-up to a fresh peer C with zero artificial delay: the 20
        // small messages finish well inside the soft-time and byte limits, so
        // `chunk_max_rows` is independently binding on each small-message chunk.
        a.shipper.node().snapshot_chunk_stats.lock().clear();
        a.shipper.node().set_snapshot_per_row_delay(Duration::ZERO);
        let c = node("C", &switch).await;
        link(&switch, &a, &c, true);
        until(
            "C catches up across row- and byte-bounded chunks",
            || async {
                let st = sync_of(&a, "C");
                if let Some(err) = &st.last_error {
                    panic!("catch-up to C failed with error: {err}");
                }
                acked(&c.store, "A", "").await == Some(head)
                    && acked(&a.store, "A", "C").await == Some(head)
            },
        )
        .await;
        let c_stats = a.shipper.node().snapshot_chunk_stats.lock().clone();
        assert!(
            c_stats.len() >= 4,
            "expected C catch-up to span multiple chunks, got {}",
            c_stats.len()
        );
        let max_c_elapsed = chunk_time_budget + Duration::from_millis(80);
        for (idx, stat) in c_stats.iter().enumerate() {
            assert!(
                stat.rows <= chunk_max_rows,
                "C chunk {idx} extracted {} rows, exceeding row limit {chunk_max_rows}",
                stat.rows
            );
            assert!(
                stat.bytes <= chunk_max_bytes,
                "C chunk {idx} extracted {} bytes, exceeding byte limit {chunk_max_bytes}",
                stat.bytes
            );
            assert!(
                stat.elapsed <= max_c_elapsed,
                "C chunk {idx} took {:?}, exceeding soft-time limit {:?} (+ slack -> {:?})",
                stat.elapsed,
                chunk_time_budget,
                max_c_elapsed
            );
        }
        assert_eq!(texts(&c.store, id).await, texts(&a.store, id).await);
        assert_eq!(texts(&c.store, id).await.len(), 27);

        // Live streaming continues seamlessly after chunked catch-up.
        a.store
            .append(id, &asst("live-after-chunked"))
            .await
            .unwrap();
        let after = a.store.log_head();
        until("live row arrives after chunked catch-up", || async {
            acked(&b.store, "A", "").await == Some(after)
                && acked(&c.store, "A", "").await == Some(after)
        })
        .await;
        assert_eq!(texts(&b.store, id).await.len(), 28);
        assert_eq!(texts(&c.store, id).await.len(), 28);
    }

    /// Test 2: Breaking the stream mid-catch-up after `k` chunks are acked
    /// resumes from the last durably acked chunk cursor rather than restarting
    /// from zero.
    #[tokio::test]
    async fn chunked_catchup_resumes_from_last_acked_chunk_after_stream_break() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);

        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("seed")).await.unwrap();
        let seed_seq = a.store.log_head();
        until("B catches seed", || async {
            acked(&b.store, "A", "").await == Some(seed_seq)
        })
        .await;

        link(&switch, &a, &b, false);
        until("stream down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
        for n in 0..24 {
            a.store
                .append(id, &user(&format!("resume-msg-{n:02}")))
                .await
                .unwrap();
        }
        let head = a.store.log_head();
        a.store.prune_log_below(head).await.unwrap();

        // 25 messages with chunk_max_rows = 2 spans >= 13 chunks.
        a.shipper.node().set_snapshot_chunk_max_rows(2);
        a.shipper
            .node()
            .set_snapshot_per_row_delay(Duration::from_millis(20));

        let severed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let severed_cb = severed.clone();
        let switch_cb = switch.clone();
        let a_ev = a.transport.events.clone();
        let b_ev = b.transport.events.clone();
        let pa = a.me();
        let pb = b.me();
        *a.shipper.node().on_snapshot_chunk_ack.lock() =
            Some(Arc::new(move |acked_n, _cur, done| {
                if !done
                    && acked_n == 3
                    && !severed_cb.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    switch_cb
                        .links
                        .lock()
                        .retain(|(x, y)| !((*x == pa && *y == pb) || (*x == pb && *y == pa)));
                    let _ = a_ev.send(PeerEvent::Disconnected(pb.clone()));
                    let _ = b_ev.send(PeerEvent::Disconnected(pa.clone()));
                }
            }));

        link(&switch, &a, &b, true);
        until("stream severed after 3 acked chunks", || async {
            severed.load(std::sync::atomic::Ordering::SeqCst)
                && !sync_of(&a, "B").up
                && !sync_of(&b, "A").up
        })
        .await;

        // Clear the hook so the resumed attempt runs to completion.
        *a.shipper.node().on_snapshot_chunk_ack.lock() = None;

        // B must have a durable resume cursor persisted past table 0 / rowid 0
        // and must have already durably applied the rows from those first chunks.
        let saved = crate::snapshot::load_resumes(&b.store, None, Some(&a.me()))
            .await
            .unwrap();
        let (_, saved_cursor) = saved
            .iter()
            .find(|(o, _)| o.0 == "A")
            .expect("B must have durably persisted a resume cursor for A")
            .clone();
        assert!(
            saved_cursor.table_idx >= 1 && saved_cursor.last_rowid > 0,
            "expected resume cursor mid-messages table, got {saved_cursor:?}"
        );
        let applied_before_resume = texts(&b.store, id).await.len();
        assert!(
            applied_before_resume > 1 && applied_before_resume < 25,
            "expected B to have durably applied partial chunks before reconnect, got {applied_before_resume}"
        );
        assert_eq!(
            applied_before_resume,
            usize::try_from(saved_cursor.last_rowid).unwrap(),
            "B's applied message count before reconnect must match saved cursor rowid"
        );
        let chunks_before_resume = a
            .shipper
            .node()
            .snapshot_chunks_sent
            .load(std::sync::atomic::Ordering::Relaxed);
        assert!(chunks_before_resume >= 3);

        // Reconnect: A must resume from `saved_cursor` instead of restarting from zero.
        link(&switch, &a, &b, true);
        until("B converges after resuming mid-snapshot", || async {
            acked(&b.store, "A", "").await == Some(head)
                && acked(&a.store, "A", "B").await == Some(head)
        })
        .await;

        let resumed_cursors = a.shipper.node().snapshot_resumed_from.lock().clone();
        assert_eq!(
            resumed_cursors.first(),
            Some(&saved_cursor),
            "first resumed cursor must match B's last durably acked chunk"
        );
        let total_chunks = a
            .shipper
            .node()
            .snapshot_chunks_sent
            .load(std::sync::atomic::Ordering::Relaxed);
        let resumed_chunks = total_chunks - chunks_before_resume;
        // Total ~14 chunks for 1 session + 25 messages at 2 rows/chunk; resuming
        // after >= 3 acked chunks must send strictly fewer chunks than a full
        // from-zero snapshot (which would be >= 13 chunks).
        assert!(
            resumed_chunks < 13,
            "resumed transfer sent {resumed_chunks} chunks (before={chunks_before_resume}, total={total_chunks}); expected strict progress without restarting from zero"
        );
        assert!(
            crate::snapshot::load_resumes(&b.store, None, None)
                .await
                .unwrap()
                .is_empty(),
            "resume row must be cleared once chunked snapshot finishes"
        );
        assert_eq!(sync_of(&a, "B").behind_out, Some(0));
        assert_eq!(texts(&b.store, id).await, texts(&a.store, id).await);
        assert_eq!(texts(&b.store, id).await.len(), 25);
    }

    /// A chunk's read transaction that expires mid-stream (after some chunks
    /// were acked) breaks the stream with the read-tx reason, the snapshot
    /// shows `failed`, and the dialer's next stream resumes from B's last
    /// durably acked cursor and converges — promptly, not on the one-minute
    /// in-stream retry a non-`Broken` failure would wait for.
    #[tokio::test]
    async fn chunked_catchup_read_tx_expiry_mid_stream_resumes_and_converges() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);

        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("seed")).await.unwrap();
        let seed_seq = a.store.log_head();
        until("B catches seed", || async {
            acked(&b.store, "A", "").await == Some(seed_seq)
        })
        .await;

        link(&switch, &a, &b, false);
        until("stream down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
        for n in 0..24 {
            a.store
                .append(id, &user(&format!("expiry-msg-{n:02}")))
                .await
                .unwrap();
        }
        let head = a.store.log_head();
        a.store.prune_log_below(head).await.unwrap();

        // 25 messages at 2 rows per chunk: >= 13 chunks. After the 3rd ack the
        // per-row delay jumps past the 300 ms lifetime cap, so the 4th chunk's
        // read transaction expires on its first row.
        let cap = Duration::from_millis(300);
        let node_a = a.shipper.node().clone();
        node_a.set_snapshot_chunk_max_rows(2);
        node_a.set_snapshot_read_tx_max_lifetime(cap);
        node_a.set_snapshot_per_row_delay(Duration::from_millis(5));
        let tripped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let tripped_cb = tripped.clone();
        let weak = Arc::downgrade(&node_a);
        *node_a.on_snapshot_chunk_ack.lock() = Some(Arc::new(move |acked_n, _cur, done| {
            if !done
                && acked_n == 3
                && !tripped_cb.swap(true, std::sync::atomic::Ordering::SeqCst)
                && let Some(n) = weak.upgrade()
            {
                n.set_snapshot_per_row_delay(cap * 3);
            }
        }));

        link(&switch, &a, &b, true);
        until(
            "the 4th chunk's read tx expires and breaks the stream",
            || async {
                let st = sync_of(&a, "B");
                tripped.load(std::sync::atomic::Ordering::SeqCst)
                    && st
                        .last_error
                        .as_deref()
                        .is_some_and(|e| e.contains("read transaction exceeded lifetime cap"))
                    && st
                        .snapshot
                        .as_ref()
                        .is_some_and(|s| s.state == crate::types::SnapshotState::Failed)
            },
        )
        .await;
        let saved = crate::snapshot::load_resumes(&b.store, None, Some(&a.me()))
            .await
            .unwrap();
        let (_, saved_cursor) = saved
            .iter()
            .find(|(o, _)| o.0 == "A")
            .expect("B persisted a resume cursor for A before the expiry")
            .clone();
        assert!(
            saved_cursor.table_idx >= 1 && saved_cursor.last_rowid > 0,
            "resume cursor mid-messages: {saved_cursor:?}"
        );
        let chunks_before = node_a
            .snapshot_chunks_sent
            .load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            chunks_before >= 3,
            "{chunks_before} chunks before the expiry"
        );
        assert_eq!(
            node_a.snapshot_sent_cursors.lock().last().copied(),
            Some((saved_cursor.table_idx, saved_cursor.last_rowid)),
            "the expired chunk was never sent: B holds the last chunk A sent"
        );

        // The cause clears; the dialer's next stream picks up where B is.
        *node_a.on_snapshot_chunk_ack.lock() = None;
        node_a.set_snapshot_per_row_delay(Duration::ZERO);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !(acked(&b.store, "A", "").await == Some(head)
            && acked(&a.store, "A", "B").await == Some(head))
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "B did not converge within 20 s of the expiry: {:?}",
                sync_of(&a, "B")
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        assert_eq!(
            node_a.snapshot_resumed_from.lock().first(),
            Some(&saved_cursor),
            "the next stream resumes from B's last durably acked chunk"
        );
        let resumed_chunks = node_a
            .snapshot_chunks_sent
            .load(std::sync::atomic::Ordering::Relaxed)
            - chunks_before;
        assert!(
            resumed_chunks < 13,
            "resumed transfer sent {resumed_chunks} chunks; expected no restart from zero"
        );
        assert_eq!(
            sync_of(&a, "B").snapshot.map(|s| s.state),
            Some(crate::types::SnapshotState::Done)
        );
        assert_eq!(texts(&b.store, id).await, texts(&a.store, id).await);
        assert_eq!(texts(&b.store, id).await.len(), 25);
    }

    /// Test 3: Writes committed on the origin DURING a chunked catch-up (both
    /// appends to an existing session and a brand-new session created after
    /// table 0 finished) arrive cleanly via post-snapshot log replay from `S0`.
    #[tokio::test]
    async fn chunked_catchup_delivers_writes_made_on_origin_during_snapshot() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);

        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("seed")).await.unwrap();
        let seed_seq = a.store.log_head();
        until("B catches seed", || async {
            acked(&b.store, "A", "").await == Some(seed_seq)
        })
        .await;

        link(&switch, &a, &b, false);
        until("stream down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
        for n in 0..20 {
            a.store
                .append(id, &user(&format!("pre-{n:02}")))
                .await
                .unwrap();
        }
        let s0 = a.store.log_head();
        a.store.prune_log_below(s0).await.unwrap();

        a.shipper.node().set_snapshot_chunk_max_rows(2);
        a.shipper
            .node()
            .set_snapshot_per_row_delay(Duration::from_millis(25));

        let trigger = Arc::new(tokio::sync::Notify::new());
        let trigger_cb = trigger.clone();
        let done_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_seen_cb = done_seen.clone();
        let snapshot_start_seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let snapshot_start_seq_cb = snapshot_start_seq.clone();
        let triggered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *a.shipper.node().on_snapshot_chunk_ack.lock() =
            Some(Arc::new(move |acked_n, cur, done| {
                snapshot_start_seq_cb.store(cur.start_seq, std::sync::atomic::Ordering::SeqCst);
                if done {
                    done_seen_cb.store(true, std::sync::atomic::Ordering::SeqCst);
                } else if acked_n == 2 && !triggered.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    trigger_cb.notify_one();
                }
            }));

        let store_a = a.store.clone();
        let done_seen_writer = done_seen.clone();
        let new_sid = SessionId::new();
        let writer = tokio::spawn(async move {
            trigger.notified().await;
            let was_done_before_write = done_seen_writer.load(std::sync::atomic::Ordering::SeqCst);
            store_a
                .append(id, &user("during-existing-1"))
                .await
                .unwrap();
            store_a
                .append(id, &asst("during-existing-2"))
                .await
                .unwrap();
            store_a
                .create_session(new_sid, "m", None, None, None)
                .await
                .unwrap();
            store_a
                .append(new_sid, &user("during-new-session"))
                .await
                .unwrap();
            let final_head = store_a.log_head();
            (was_done_before_write, final_head)
        });

        link(&switch, &a, &b, true);
        let (was_done_before_write, final_head) = writer.await.unwrap();
        assert!(
            !was_done_before_write,
            "concurrent writes must execute while chunked snapshot is still in progress"
        );
        assert_eq!(
            snapshot_start_seq.load(std::sync::atomic::Ordering::SeqCst),
            u64::try_from(s0).unwrap()
        );
        assert!(final_head > s0);

        until("B converges including concurrent writes", || async {
            acked(&b.store, "A", "").await == Some(final_head)
                && acked(&a.store, "A", "B").await == Some(final_head)
        })
        .await;

        assert_eq!(sync_of(&a, "B").behind_out, Some(0));
        assert_eq!(texts(&b.store, id).await, texts(&a.store, id).await);
        assert_eq!(texts(&b.store, id).await.len(), 23);
        assert_eq!(
            texts(&b.store, new_sid).await,
            texts(&a.store, new_sid).await
        );
        assert_eq!(texts(&b.store, new_sid).await.len(), 1);
    }

    /// Minimal `tracing::Subscriber` that captures `(Level, message)` pairs for
    /// a single task tree via `WithSubscriber` without touching the process
    /// global default subscriber.
    #[derive(Clone, Default)]
    struct CaptureSubscriber {
        events: Arc<Mutex<Vec<(tracing::Level, String)>>>,
    }

    impl CaptureSubscriber {
        fn snapshot(&self) -> Vec<(tracing::Level, String)> {
            self.events.lock().clone()
        }
    }

    struct MsgVisitor(String);
    impl tracing::field::Visit for MsgVisitor {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.0 = format!("{value:?}");
            }
        }
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if field.name() == "message" {
                self.0 = value.to_owned();
            }
        }
    }

    impl tracing::Subscriber for CaptureSubscriber {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut v = MsgVisitor(String::new());
            event.record(&mut v);
            self.events.lock().push((*event.metadata().level(), v.0));
        }
        fn enter(&self, _span: &tracing::span::Id) {}
        fn exit(&self, _span: &tracing::span::Id) {}
    }

    /// Test (b): A peer whose `Hello` lacks `CAP_CHUNKED_SNAPSHOT` gets no
    /// snapshot, gets `PeerSync::upgrade_required` set, and gets exactly one
    /// WARN naming the peer and `CAP_CHUNKED_SNAPSHOT` (no spin); outbox
    /// replay still works when the peer's cursor is within the unpruned log.
    #[tokio::test]
    async fn peer_without_chunked_capability_is_refused_with_upgrade_required_and_single_warn() {
        use futures::{SinkExt as _, StreamExt as _};
        use tracing::instrument::WithSubscriber as _;

        let ours = Some(agent::store::SESSIONS_WIRE_SCHEMA);
        let a_id = PeerId("A".into());
        let remote = PeerId("fd619de8deadbeef".into());

        // Part 1: peer is behind the pruned log and lacks CAP_CHUNKED_SNAPSHOT.
        {
            let (store, _dir, id) = engine_a().await;
            for n in 0..8 {
                store
                    .append(id, &user(&format!("pruned-msg-{n}")))
                    .await
                    .unwrap();
            }
            let head = store.log_head();
            store.prune_log_below(head).await.unwrap();

            let node = super::Node::new(store.clone(), None, Duration::from_secs(60));
            let capture = CaptureSubscriber::default();

            let (mine, theirs) = tokio::io::duplex(1 << 20);
            let run = tokio::spawn(
                {
                    let node = node.clone();
                    let remote = remote.clone();
                    async move { super::run_stream(&node, remote, Box::new(mine)).await }
                }
                .with_subscriber(capture.clone()),
            );
            let mut peer = crate::events::framed(Box::new(theirs));
            let _hello = crate::types::Msg::decode(&peer.next().await.unwrap().unwrap()).unwrap();
            peer.send(
                crate::types::Msg::Hello {
                    cursors: vec![(a_id.clone(), 1)],
                    schema: ours,
                    caps: 0,
                    snapshot_resumes: Vec::new(),
                }
                .encode()
                .unwrap(),
            )
            .await
            .unwrap();

            // Wait for the initial catch-up refusal, then append & kick to prove no spin.
            until("upgrade_required is set on PeerSync", || async {
                node.sync_status(&[])
                    .into_iter()
                    .find(|s| s.peer == remote.0)
                    .and_then(|s| s.upgrade_required)
                    .is_some()
            })
            .await;
            store.append(id, &user("live-while-refused")).await.unwrap();
            node.kick();

            let received = drain(&mut peer, Duration::from_millis(300)).await;
            assert!(
                received.is_empty(),
                "peer without CAP_CHUNKED_SNAPSHOT must receive no snapshot frames, got {received:?}"
            );
            assert_eq!(
                node.snapshot_builds
                    .load(std::sync::atomic::Ordering::Relaxed),
                0,
                "must not start any snapshot build for non-cap peer"
            );
            assert_eq!(
                node.snapshot_chunks_sent
                    .load(std::sync::atomic::Ordering::Relaxed),
                0
            );
            assert_eq!(
                node.upgrade_required_warns
                    .load(std::sync::atomic::Ordering::Relaxed),
                1,
                "must emit exactly one refusal WARN per stream (no spin)"
            );

            let st = node
                .sync_status(&[])
                .into_iter()
                .find(|s| s.peer == remote.0)
                .expect("PeerSync entry present");
            assert_eq!(
                st.upgrade_required.as_deref(),
                Some(
                    "peer fd619de8 does not support chunked snapshots; upgrade it to v2.42.2 or later"
                )
            );
            assert!(
                st.line().contains(" upgrade-required"),
                "mesh_peers line must include upgrade-required: {}",
                st.line()
            );

            let warns: Vec<String> = capture
                .snapshot()
                .into_iter()
                .filter(|(lvl, msg)| {
                    *lvl == tracing::Level::WARN && msg.contains("CAP_CHUNKED_SNAPSHOT")
                })
                .map(|(_, msg)| msg)
                .collect();
            assert_eq!(
                warns.len(),
                1,
                "expected exactly one WARN naming CAP_CHUNKED_SNAPSHOT, got {warns:?}"
            );
            assert!(
                warns[0].contains(&remote.0) && warns[0].contains("CAP_CHUNKED_SNAPSHOT"),
                "WARN must name peer and missing capability: {}",
                warns[0]
            );

            drop(peer);
            let _ = run.await;
            store.close().await;
        }

        // Part 2: outbox replay still works for a peer without CAP_CHUNKED_SNAPSHOT
        // whose cursor is within the unpruned log.
        {
            let (store, _dir, id) = engine_a().await;
            store.append(id, &user("unpruned-msg")).await.unwrap();
            let head = u64::try_from(store.log_head()).unwrap();
            let node = super::Node::new(store.clone(), None, Duration::from_secs(60));
            let (mut z, run, _, _) = raw_on_caps(node.clone(), ours, 0, vec![(a_id, 1)]).await;
            let frames = drain(&mut z, Duration::from_millis(300)).await;
            let log_seqs: Vec<u64> = frames
                .iter()
                .flat_map(|m| match m {
                    crate::types::Msg::Log { rows, .. } => {
                        rows.iter().map(|r| r.seq).collect::<Vec<_>>()
                    }
                    other => panic!("expected only Msg::Log outbox replay, got {other:?}"),
                })
                .collect();
            assert_eq!(log_seqs.last().copied(), Some(head));
            assert_eq!(
                node.upgrade_required_warns
                    .load(std::sync::atomic::Ordering::Relaxed),
                0
            );
            let st = node
                .sync_status(&[])
                .into_iter()
                .find(|s| s.peer == "Z")
                .unwrap();
            assert!(st.upgrade_required.is_some());
            drop(z);
            let _ = run.await;
            store.close().await;
        }
    }

    /// Test (c): While a chunked snapshot runs, `PeerSync::snapshot` reports
    /// increasing `chunks_acked` and `rows_acked`, a populated `rows_total_est`,
    /// `PeerSync::line()` renders live progress, an INFO progress line is
    /// emitted every 25 chunks, and `state` ends as `Done`.
    #[tokio::test]
    async fn chunked_snapshot_updates_peer_sync_progress_and_ends_done() {
        use tracing::instrument::WithSubscriber as _;

        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let store_a = Store::open(
            &dir_a.path().join("sessions.sqlite"),
            Some(PeerId("A".into()).into()),
        )
        .await
        .unwrap();
        let store_b = Store::open(
            &dir_b.path().join("sessions.sqlite"),
            Some(PeerId("B".into()).into()),
        )
        .await
        .unwrap();

        let id = SessionId::new();
        store_a
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        for n in 0..60 {
            store_a
                .append(id, &user(&format!("progress-msg-{n:02}")))
                .await
                .unwrap();
        }
        let head = store_a.log_head();
        store_a.prune_log_below(head).await.unwrap();

        let node_a = super::Node::new(store_a.clone(), None, Duration::from_secs(60));
        let node_b = super::Node::new(store_b.clone(), None, Duration::from_secs(60));
        // 61 rows (1 session + 60 messages) at 2 rows/chunk -> ~31 chunks (> 25).
        node_a.set_snapshot_chunk_max_rows(2);

        let observed: Arc<Mutex<Vec<(crate::types::SnapshotProgress, String)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let observed_cb = observed.clone();
        let node_a_cb = node_a.clone();
        *node_a.on_snapshot_chunk_ack.lock() = Some(Arc::new(move |_n, _cur, _done| {
            let st = node_a_cb
                .sync_status(&[])
                .into_iter()
                .find(|s| s.peer == "B")
                .expect("PeerSync entry for B");
            if let Some(snap) = st.snapshot.clone() {
                observed_cb.lock().push((snap, st.line()));
            }
        }));

        let capture = CaptureSubscriber::default();
        let (mine, theirs) = tokio::io::duplex(1 << 20);
        let run_a = tokio::spawn(
            {
                let node_a = node_a.clone();
                async move { super::run_stream(&node_a, PeerId("B".into()), Box::new(mine)).await }
            }
            .with_subscriber(capture.clone()),
        );
        let run_b = tokio::spawn({
            let node_b = node_b.clone();
            async move { super::run_stream(&node_b, PeerId("A".into()), Box::new(theirs)).await }
        });

        until("B finishes chunked snapshot", || async {
            acked(&store_b, "A", "").await == Some(head)
                && acked(&store_a, "A", "B").await == Some(head)
                && node_a
                    .sync_status(&[])
                    .into_iter()
                    .find(|s| s.peer == "B")
                    .and_then(|s| s.snapshot)
                    .is_some_and(|p| p.state == crate::types::SnapshotState::Done)
        })
        .await;

        let samples = observed.lock().clone();
        assert!(
            samples.len() >= 26,
            "expected >= 26 chunk ack observations, got {}",
            samples.len()
        );
        // Verify running samples have monotonically increasing chunks_acked & rows_acked.
        let mut prev_chunks = 0u64;
        let mut prev_rows = 0u64;
        let mut saw_running_line = false;
        for (i, (snap, line)) in samples.iter().enumerate() {
            let is_last = i + 1 == samples.len();
            if is_last {
                assert_eq!(snap.state, crate::types::SnapshotState::Done);
                assert!(
                    !line.contains(" snapshot="),
                    "done line should not show running snapshot: {line}"
                );
            } else {
                assert_eq!(snap.state, crate::types::SnapshotState::Running);
                if line.contains(" snapshot=")
                    && line.contains(" rows (")
                    && line.contains(" chunks, ")
                {
                    saw_running_line = true;
                }
            }
            assert!(
                snap.chunks_acked > prev_chunks,
                "chunks_acked must strictly increase: {} -> {}",
                prev_chunks,
                snap.chunks_acked
            );
            assert!(
                snap.rows_acked >= prev_rows,
                "rows_acked must not decrease: {} -> {}",
                prev_rows,
                snap.rows_acked
            );
            assert_eq!(snap.rows_total_est, Some(61));
            assert!(snap.last_ack.is_some());
            assert!(snap.rows_per_sec.is_some());
            prev_chunks = snap.chunks_acked;
            prev_rows = snap.rows_acked;
        }
        assert!(
            saw_running_line,
            "PeerSync::line() must show running snapshot progress"
        );
        assert!(
            prev_rows == 61,
            "expected 61 total rows acked, got {prev_rows}"
        );

        // Final PeerSync snapshot stays visible as Done.
        let final_st = node_a
            .sync_status(&[])
            .into_iter()
            .find(|s| s.peer == "B")
            .unwrap();
        let final_snap = final_st
            .snapshot
            .as_ref()
            .expect("final snapshot stays for display");
        assert_eq!(final_snap.state, crate::types::SnapshotState::Done);
        assert_eq!(final_snap.chunks_acked, samples.len() as u64);
        assert_eq!(final_snap.rows_acked, 61);
        assert_eq!(final_snap.rows_total_est, Some(61));

        // Verify periodic INFO progress log fired at chunk 25.
        let progress_infos: Vec<String> = capture
            .snapshot()
            .into_iter()
            .filter(|(lvl, msg)| {
                *lvl == tracing::Level::INFO
                    && msg.contains("rows_sent=")
                    && msg.contains("chunks_acked=25")
            })
            .map(|(_, msg)| msg)
            .collect();
        assert_eq!(
            progress_infos.len(),
            1,
            "expected one periodic INFO progress line at chunk 25, got {progress_infos:?}"
        );
        let line = &progress_infos[0];
        assert!(
            line.contains("cursor=table:") && line.contains("elapsed=") && line.contains("rows/s"),
            "progress INFO line missing required fields: {line}"
        );

        run_a.abort();
        run_b.abort();
        assert_eq!(texts(&store_b, id).await.len(), 60);
        store_a.close().await;
        store_b.close().await;
    }

    /// Test (a): A 450,000-entry backlog converges through at least 3 forced
    /// stream aborts mid-copy, resuming from the last acked chunk each time
    /// without restarting from zero (every chunk cursor sent at most twice).
    #[tokio::test]
    async fn chunked_catchup_450k_backlog_converges_through_three_forced_aborts_without_restarting()
    {
        const BACKLOG_ROWS: i64 = 450_000;

        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);

        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("seed")).await.unwrap();
        let seed_seq = a.store.log_head();
        until("B catches seed", || async {
            acked(&b.store, "A", "").await == Some(seed_seq)
        })
        .await;

        link(&switch, &a, &b, false);
        until("stream down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;

        // Bulk-insert 450,000 message rows in a single SQLite transaction so
        // setup completes in < 1 s while exercising a genuine 450k-row snapshot.
        let body = serde_json::to_string(&user("x")).unwrap();
        {
            let mut tx = a.store.begin_apply().await.unwrap();
            sqlx::query(
                "WITH RECURSIVE cnt(x) AS ( \
                    SELECT 1 \
                    UNION ALL \
                    SELECT x + 1 FROM cnt WHERE x < ? \
                 ) \
                 INSERT INTO messages (session_id, seq, body) \
                 SELECT ?, x + 1, ? FROM cnt",
            )
            .bind(BACKLOG_ROWS)
            .bind(id.to_string())
            .bind(&body)
            .execute(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        // Append two logged rows and prune below head so `seed_seq + 1` is gone
        // (leaving a pruned-log gap that forces B onto the chunked snapshot path).
        a.store.append(id, &user("pruned-gap-450k")).await.unwrap();
        a.store.append(id, &asst("tail-450k")).await.unwrap();
        let head = a.store.log_head();
        a.store.prune_log_below(head).await.unwrap();

        let expected_msgs: i64 = {
            let mut tx = a.store.begin_apply().await.unwrap();
            sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE session_id = ?")
                .bind(id.to_string())
                .fetch_one(&mut *tx)
                .await
                .unwrap()
        };
        assert_eq!(expected_msgs, BACKLOG_ROWS + 3);

        // Scale chunk limits so 450k rows span ~19 chunks and finish well under 60 s.
        a.shipper.node().set_snapshot_chunk_max_rows(25_000);
        a.shipper.node().set_snapshot_part_bytes(8 * 1024 * 1024);

        // Force 3 aborts mid-copy: sever the link after 4 acked chunks on each
        // of the first 3 attempts, then let attempt 4 run to completion.
        let aborts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for abort_round in 1..=3usize {
            let severed = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let severed_cb = severed.clone();
            let aborts_cb = aborts.clone();
            let switch_cb = switch.clone();
            let a_ev = a.transport.events.clone();
            let b_ev = b.transport.events.clone();
            let pa = a.me();
            let pb = b.me();
            *a.shipper.node().on_snapshot_chunk_ack.lock() =
                Some(Arc::new(move |acked_this_stream, _cur, done| {
                    if !done
                        && acked_this_stream == 4
                        && !severed_cb.swap(true, std::sync::atomic::Ordering::SeqCst)
                    {
                        aborts_cb.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        switch_cb
                            .links
                            .lock()
                            .retain(|(x, y)| !((*x == pa && *y == pb) || (*x == pb && *y == pa)));
                        let _ = a_ev.send(PeerEvent::Disconnected(pb.clone()));
                        let _ = b_ev.send(PeerEvent::Disconnected(pa.clone()));
                    }
                }));

            link(&switch, &a, &b, true);
            until(
                &format!("stream severed on forced abort #{abort_round}"),
                || async {
                    severed.load(std::sync::atomic::Ordering::SeqCst)
                        && !sync_of(&a, "B").up
                        && !sync_of(&b, "A").up
                },
            )
            .await;
            *a.shipper.node().on_snapshot_chunk_ack.lock() = None;
        }
        assert_eq!(aborts.load(std::sync::atomic::Ordering::SeqCst), 3);

        // Final reconnect: resume and converge to head.
        link(&switch, &a, &b, true);
        until(
            "B converges on 450k backlog after 3 forced aborts",
            || async {
                acked(&b.store, "A", "").await == Some(head)
                    && acked(&a.store, "A", "B").await == Some(head)
            },
        )
        .await;

        let got_msgs: i64 = {
            let mut tx = b.store.begin_apply().await.unwrap();
            sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE session_id = ?")
                .bind(id.to_string())
                .fetch_one(&mut *tx)
                .await
                .unwrap()
        };
        assert_eq!(got_msgs, expected_msgs);
        // Bounds and sentinels, not only the count: the first row (`seed`),
        // and the two rows logged after the bulk insert, in order.
        async fn bounds(store: &Store, id: SessionId) -> (i64, i64, Vec<String>) {
            let mut tx = store.begin_apply().await.unwrap();
            let (lo, hi): (i64, i64) =
                sqlx::query_as("SELECT MIN(seq), MAX(seq) FROM messages WHERE session_id = ?")
                    .bind(id.to_string())
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
            let bodies: Vec<String> = sqlx::query_scalar(
                "SELECT body FROM messages WHERE session_id = ? AND seq IN (?, ?, ?) ORDER BY seq",
            )
            .bind(id.to_string())
            .bind(lo)
            .bind(hi - 1)
            .bind(hi)
            .fetch_all(&mut *tx)
            .await
            .unwrap();
            (lo, hi, bodies)
        }
        let (a_lo, a_hi, _) = bounds(&a.store, id).await;
        let (b_lo, b_hi, b_bodies) = bounds(&b.store, id).await;
        assert_eq!((b_lo, b_hi), (a_lo, a_hi), "B's MIN/MAX(seq) match A's");
        assert_eq!(b_bodies.len(), 3, "{b_bodies:?}");
        for (body, sentinel) in b_bodies
            .iter()
            .zip(["seed", "pruned-gap-450k", "tail-450k"])
        {
            assert!(body.contains(sentinel), "expected {sentinel:?} in {body}");
        }
        assert_eq!(sync_of(&a, "B").behind_out, Some(0));

        // Verify 3 resumes occurred and each strictly advanced without restarting from zero.
        let resumed = a.shipper.node().snapshot_resumed_from.lock().clone();
        assert_eq!(
            resumed.len(),
            3,
            "expected 3 resumes after 3 forced aborts, got {resumed:?}"
        );
        for w in resumed.windows(2) {
            assert_eq!(
                w[0].snapshot_id, w[1].snapshot_id,
                "same snapshot_id across resumes"
            );
            assert!(
                (w[1].table_idx, w[1].last_rowid) > (w[0].table_idx, w[0].last_rowid),
                "resume cursors must strictly advance: {:?} -> {:?}",
                w[0],
                w[1]
            );
        }

        // Assert every chunk cursor was re-sent at most once (total sends per cursor <= 2).
        let sent = a.shipper.node().snapshot_sent_cursors.lock().clone();
        let mut counts: HashMap<(u16, i64), usize> = HashMap::new();
        for cur in &sent {
            *counts.entry(*cur).or_insert(0) += 1;
        }
        for (cur, n) in &counts {
            assert!(
                *n <= 2,
                "chunk cursor {cur:?} was sent {n} times (re-sent > 1 time); possible restart from zero"
            );
        }
        assert!(
            crate::snapshot::load_resumes(&b.store, None, None)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// Fence-epoch invariant across chunk boundaries and reconnects: a session
    /// fenced on B at a higher epoch is excluded both in table 0 (`sessions`)
    /// and in resumed child-table chunks (`messages`) after a stream drop.
    #[tokio::test]
    async fn chunked_catchup_preserves_fence_epoch_across_reconnect() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;

        let s_fenced = SessionId::new();
        let s_ok = SessionId::new();
        a.store
            .create_session(s_fenced, "m", None, None, None)
            .await
            .unwrap();
        a.store
            .append(s_fenced, &user("stale-from-a"))
            .await
            .unwrap();
        a.store
            .create_session(s_ok, "m", None, None, None)
            .await
            .unwrap();
        for n in 0..6 {
            a.store
                .append(s_ok, &user(&format!("ok-from-a-{n}")))
                .await
                .unwrap();
        }
        let head = a.store.log_head();
        a.store.prune_log_below(head).await.unwrap();

        // B holds `s_fenced` at epoch 2 (owned by B) with its own message.
        // Hold B's outbound shipping so A deterministically sends its stale
        // epoch-1 copy of `s_fenced` in chunk 1 and its stale message after reconnect.
        b.shipper.node().fail_ship.lock().insert(PeerId("B".into()));
        b.store
            .create_session(s_fenced, "m", None, None, None)
            .await
            .unwrap();
        b.store.set_owner(s_fenced, "B", 2).await.unwrap();
        b.store.set_fence(s_fenced, 2, "B").await.unwrap();
        b.store
            .append(s_fenced, &user("authoritative-on-b"))
            .await
            .unwrap();

        // Force table 0 (`sessions`) to complete in chunk 1, then break the
        // stream right after chunk 1 is acked so table 1 (`messages`) arrives
        // on a brand-new stream after reconnect.
        a.shipper.node().set_snapshot_chunk_max_rows(2);
        a.shipper
            .node()
            .set_snapshot_per_row_delay(Duration::from_millis(20));
        let severed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let severed_cb = severed.clone();
        let switch_cb = switch.clone();
        let a_ev = a.transport.events.clone();
        let b_ev = b.transport.events.clone();
        let pa = a.me();
        let pb = b.me();
        *a.shipper.node().on_snapshot_chunk_ack.lock() =
            Some(Arc::new(move |acked_n, _cur, done| {
                if !done
                    && acked_n == 1
                    && !severed_cb.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    switch_cb
                        .links
                        .lock()
                        .retain(|(x, y)| !((*x == pa && *y == pb) || (*x == pb && *y == pa)));
                    let _ = a_ev.send(PeerEvent::Disconnected(pb.clone()));
                    let _ = b_ev.send(PeerEvent::Disconnected(pa.clone()));
                }
            }));

        link(&switch, &a, &b, true);
        until("stream severed after table 0 chunk", || async {
            severed.load(std::sync::atomic::Ordering::SeqCst)
                && !sync_of(&a, "B").up
                && !sync_of(&b, "A").up
        })
        .await;
        *a.shipper.node().on_snapshot_chunk_ack.lock() = None;

        link(&switch, &a, &b, true);
        until("B finishes resumed chunked snapshot", || async {
            acked(&b.store, "A", "").await == Some(head)
        })
        .await;

        // `s_ok` replicated completely; `s_fenced` kept B's epoch-2 owner and message.
        assert_eq!(texts(&b.store, s_ok).await, texts(&a.store, s_ok).await);
        assert_eq!(texts(&b.store, s_ok).await.len(), 6);
        let fenced_sess = b.store.session(s_fenced).await.unwrap().unwrap();
        assert_eq!((fenced_sess.owner.as_str(), fenced_sess.epoch), ("B", 2));
        let fenced_texts: Vec<String> = texts(&b.store, s_fenced)
            .await
            .into_iter()
            .map(|(_, _, t)| t)
            .collect();
        assert_eq!(fenced_texts, vec!["authoritative-on-b".to_owned()]);
    }

    /// Prune-pin test 1: writing past `max_log_rows` and running a prune tick
    /// mid-copy does not prune `S0` while a chunked catch-up is active; the
    /// catch-up converges (`behind_out == 0`, all rows equal) without
    /// restarting from zero.
    #[tokio::test]
    async fn chunked_catchup_pins_log_past_prune_cap_and_converges() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);
        // Wait for the initial Hello handshake to finish on empty stores before
        // writing `seed`; otherwise `seed` can commit before `Hello` reads
        // `held_here()`, causing `catch_up(after = None)` to bootstrap via an
        // extra snapshot during the seed phase.
        until("initial stream up", || async {
            sync_of(&a, "B").up && sync_of(&b, "A").up
        })
        .await;

        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("seed")).await.unwrap();
        let seed_seq = a.store.log_head();
        until("B catches seed", || async {
            acked(&b.store, "A", "").await == Some(seed_seq)
        })
        .await;

        link(&switch, &a, &b, false);
        until("stream down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
        for n in 0..24 {
            a.store
                .append(id, &user(&format!("pre-{n:02}")))
                .await
                .unwrap();
        }
        let s0 = a.store.log_head();
        a.store.prune_log_below(s0).await.unwrap();

        a.shipper.node().set_snapshot_chunk_max_rows(2);
        a.shipper
            .node()
            .set_snapshot_per_row_delay(Duration::from_millis(30));

        let trigger = Arc::new(tokio::sync::Notify::new());
        let trigger_cb = trigger.clone();
        let done_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_seen_cb = done_seen.clone();
        let triggered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *a.shipper.node().on_snapshot_chunk_ack.lock() =
            Some(Arc::new(move |acked_n, _cur, done| {
                if done {
                    done_seen_cb.store(true, std::sync::atomic::Ordering::SeqCst);
                } else if acked_n == 2 && !triggered.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    trigger_cb.notify_one();
                }
            }));

        let store_a = a.store.clone();
        let me_a = a.me();
        let node_a = a.shipper.node().clone();
        let done_seen_writer = done_seen.clone();
        let new_sid = SessionId::new();
        let writer = tokio::spawn(async move {
            trigger.notified().await;
            for n in 0..10 {
                store_a
                    .append(id, &user(&format!("during-{n:02}")))
                    .await
                    .unwrap();
            }
            store_a
                .create_session(new_sid, "m", None, None, None)
                .await
                .unwrap();
            store_a
                .append(new_sid, &asst("during-new-session"))
                .await
                .unwrap();
            let final_head = store_a.log_head();
            // More than `cap = 4` rows were written since `s0`; prune mid-copy.
            let pruned = crate::prune::tick_with_cap(&store_a, &me_a, 7, 4, Some(node_a.as_ref()))
                .await
                .unwrap();
            let was_done_after_prune = done_seen_writer.load(std::sync::atomic::Ordering::SeqCst);
            (was_done_after_prune, final_head, pruned)
        });

        let builds_before = a
            .shipper
            .node()
            .snapshot_builds
            .load(std::sync::atomic::Ordering::Relaxed);
        link(&switch, &a, &b, true);
        let (was_done_after_prune, final_head, _pruned) = writer.await.unwrap();
        assert!(
            !was_done_after_prune,
            "writes and prune tick must execute while chunked snapshot is still in progress"
        );
        assert!(final_head >= s0 + 12);

        // Once the final chunk is acked, nudge shipper on each poll: if `S0`
        // had been pruned, post-snapshot `ship_log(S0)` returns false and
        // `ship_now` triggers an immediate fresh snapshot restart instead of
        // waiting for `HARNESS_RETRY`.
        until("B converges including writes past prune cap", || async {
            if done_seen.load(std::sync::atomic::Ordering::SeqCst) {
                a.shipper.ship_now();
            }
            acked(&b.store, "A", "").await == Some(final_head)
                && acked(&a.store, "A", "B").await == Some(final_head)
        })
        .await;

        assert_eq!(
            a.shipper
                .node()
                .snapshot_builds
                .load(std::sync::atomic::Ordering::Relaxed)
                - builds_before,
            1,
            "chunked catch-up must converge without restarting from zero"
        );
        assert_eq!(sync_of(&a, "B").behind_out, Some(0));
        assert_eq!(texts(&b.store, id).await, texts(&a.store, id).await);
        assert_eq!(texts(&b.store, id).await.len(), 35);
        assert_eq!(
            texts(&b.store, new_sid).await,
            texts(&a.store, new_sid).await
        );
        assert_eq!(texts(&b.store, new_sid).await.len(), 1);
        assert_eq!(
            a.shipper.node().snapshot_pin(&b.me()),
            None,
            "snapshot pin must be cleared once chunked catch-up completes"
        );
    }

    /// Prune-pin test 2: breaking the stream mid-copy, writing past the prune
    /// cap, pruning, and reconnecting within the TTL still resumes from the
    /// acked cursor rather than restarting from zero.
    #[tokio::test]
    async fn chunked_catchup_resumes_after_stream_break_and_prune_within_ttl() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);

        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("seed")).await.unwrap();
        let seed_seq = a.store.log_head();
        until("B catches seed", || async {
            acked(&b.store, "A", "").await == Some(seed_seq)
        })
        .await;

        link(&switch, &a, &b, false);
        until("stream down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
        for n in 0..24 {
            a.store
                .append(id, &user(&format!("pre-{n:02}")))
                .await
                .unwrap();
        }
        let s0 = a.store.log_head();
        a.store.prune_log_below(s0).await.unwrap();

        a.shipper.node().set_snapshot_chunk_max_rows(2);
        a.shipper
            .node()
            .set_snapshot_per_row_delay(Duration::from_millis(20));

        let severed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let severed_cb = severed.clone();
        let switch_cb = switch.clone();
        let a_ev = a.transport.events.clone();
        let b_ev = b.transport.events.clone();
        let pa = a.me();
        let pb = b.me();
        *a.shipper.node().on_snapshot_chunk_ack.lock() =
            Some(Arc::new(move |acked_n, _cur, done| {
                if !done
                    && acked_n == 3
                    && !severed_cb.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    switch_cb
                        .links
                        .lock()
                        .retain(|(x, y)| !((*x == pa && *y == pb) || (*x == pb && *y == pa)));
                    let _ = a_ev.send(PeerEvent::Disconnected(pb.clone()));
                    let _ = b_ev.send(PeerEvent::Disconnected(pa.clone()));
                }
            }));

        link(&switch, &a, &b, true);
        until("stream severed after 3 acked chunks", || async {
            severed.load(std::sync::atomic::Ordering::SeqCst)
                && !sync_of(&a, "B").up
                && !sync_of(&b, "A").up
        })
        .await;
        *a.shipper.node().on_snapshot_chunk_ack.lock() = None;

        let saved = crate::snapshot::load_resumes(&b.store, None, Some(&a.me()))
            .await
            .unwrap();
        let (_, saved_cursor) = saved
            .iter()
            .find(|(o, _)| o.0 == "A")
            .expect("B must have durably persisted a resume cursor for A")
            .clone();
        assert_eq!(saved_cursor.start_seq, u64::try_from(s0).unwrap());
        assert!(
            saved_cursor.table_idx >= 1 && saved_cursor.last_rowid > 0,
            "expected resume cursor mid-messages table, got {saved_cursor:?}"
        );
        let applied_before_resume = texts(&b.store, id).await.len();
        assert!(
            applied_before_resume > 1 && applied_before_resume < 25,
            "expected B to have durably applied partial chunks before reconnect, got {applied_before_resume}"
        );
        assert_eq!(
            applied_before_resume,
            usize::try_from(saved_cursor.last_rowid).unwrap(),
            "B's applied message count before reconnect must match saved cursor rowid"
        );
        assert_eq!(
            a.shipper.node().snapshot_pin(&b.me()),
            Some(u64::try_from(s0).unwrap())
        );
        let chunks_before_resume = a
            .shipper
            .node()
            .snapshot_chunks_sent
            .load(std::sync::atomic::Ordering::Relaxed);

        // Write past the prune cap while disconnected, then prune within TTL.
        for n in 0..12 {
            a.store
                .append(id, &user(&format!("offline-{n:02}")))
                .await
                .unwrap();
        }
        let final_head = a.store.log_head();
        assert!(final_head >= s0 + 12);
        crate::prune::tick_with_cap(&a.store, &a.me(), 7, 4, Some(a.shipper.node().as_ref()))
            .await
            .unwrap();
        assert!(
            can_replay_from(a.shipper.node(), u64::try_from(s0).unwrap())
                .await
                .unwrap(),
            "pin must keep S0 replayable across prune within TTL"
        );

        // Reconnect within TTL: must resume from `saved_cursor`, not restart from zero.
        link(&switch, &a, &b, true);
        until("B converges after resuming across prune", || async {
            acked(&b.store, "A", "").await == Some(final_head)
                && acked(&a.store, "A", "B").await == Some(final_head)
        })
        .await;

        let resumed_cursors = a.shipper.node().snapshot_resumed_from.lock().clone();
        assert_eq!(
            resumed_cursors.first(),
            Some(&saved_cursor),
            "first resumed cursor must match B's last durably acked chunk"
        );
        let total_chunks = a
            .shipper
            .node()
            .snapshot_chunks_sent
            .load(std::sync::atomic::Ordering::Relaxed);
        let resumed_chunks = total_chunks - chunks_before_resume;
        // Total ~20 chunks for 1 session + 37 messages (25 pre-break + 12 written
        // while disconnected) at 2 rows/chunk; resuming after >= 3 acked chunks
        // must send strictly fewer chunks than a full from-zero snapshot (>= 19).
        assert!(
            resumed_chunks < 19,
            "resumed transfer sent {resumed_chunks} chunks (before={chunks_before_resume}, total={total_chunks}); expected strict progress without restarting from zero"
        );
        assert_eq!(sync_of(&a, "B").behind_out, Some(0));
        assert_eq!(texts(&b.store, id).await, texts(&a.store, id).await);
        assert_eq!(texts(&b.store, id).await.len(), 37);
        assert!(
            crate::snapshot::load_resumes(&b.store, None, None)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(a.shipper.node().snapshot_pin(&b.me()), None);
    }

    /// Prune-pin test 3: once the pin TTL elapses without progress, prune
    /// drops the expired pin and advances past `start_seq`.
    #[tokio::test]
    async fn expired_snapshot_pin_does_not_hold_back_prune() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);

        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("seed")).await.unwrap();
        let seed_seq = a.store.log_head();
        until("B catches seed", || async {
            acked(&b.store, "A", "").await == Some(seed_seq)
        })
        .await;

        link(&switch, &a, &b, false);
        until("stream down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
        for n in 0..24 {
            a.store
                .append(id, &user(&format!("pre-{n:02}")))
                .await
                .unwrap();
        }
        let s0 = a.store.log_head();
        a.store.prune_log_below(s0).await.unwrap();

        a.shipper.node().set_snapshot_chunk_max_rows(2);
        a.shipper
            .node()
            .set_snapshot_per_row_delay(Duration::from_millis(20));

        let severed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let severed_cb = severed.clone();
        let switch_cb = switch.clone();
        let a_ev = a.transport.events.clone();
        let b_ev = b.transport.events.clone();
        let pa = a.me();
        let pb = b.me();
        *a.shipper.node().on_snapshot_chunk_ack.lock() =
            Some(Arc::new(move |acked_n, _cur, done| {
                if !done
                    && acked_n == 3
                    && !severed_cb.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    switch_cb
                        .links
                        .lock()
                        .retain(|(x, y)| !((*x == pa && *y == pb) || (*x == pb && *y == pa)));
                    let _ = a_ev.send(PeerEvent::Disconnected(pb.clone()));
                    let _ = b_ev.send(PeerEvent::Disconnected(pa.clone()));
                }
            }));

        link(&switch, &a, &b, true);
        until("stream severed after 3 acked chunks", || async {
            severed.load(std::sync::atomic::Ordering::SeqCst)
                && !sync_of(&a, "B").up
                && !sync_of(&b, "A").up
        })
        .await;
        *a.shipper.node().on_snapshot_chunk_ack.lock() = None;

        assert_eq!(
            a.shipper.node().snapshot_pin(&b.me()),
            Some(u64::try_from(s0).unwrap())
        );

        for n in 0..12 {
            a.store
                .append(id, &user(&format!("after-drop-{n:02}")))
                .await
                .unwrap();
        }
        let final_head = a.store.log_head();

        // Before TTL elapses, the pin holds back pruning.
        let pruned_fresh =
            crate::prune::tick_with_cap(&a.store, &a.me(), 7, 4, Some(a.shipper.node().as_ref()))
                .await
                .unwrap();
        assert_eq!(pruned_fresh, 0);
        assert!(
            can_replay_from(a.shipper.node(), u64::try_from(s0).unwrap())
                .await
                .unwrap()
        );

        // Once TTL elapses without progress, prune expires the pin and drops rows past `s0`.
        a.shipper
            .node()
            .advance_snapshot_pin_clock(crate::prune::SNAPSHOT_PIN_TTL + Duration::from_secs(1));
        let pruned_expired =
            crate::prune::tick_with_cap(&a.store, &a.me(), 7, 4, Some(a.shipper.node().as_ref()))
                .await
                .unwrap();
        assert!(
            pruned_expired > 0,
            "expired pin must no longer hold back prune"
        );
        assert_eq!(a.shipper.node().snapshot_pin(&b.me()), None);
        assert!(
            !can_replay_from(a.shipper.node(), u64::try_from(s0).unwrap())
                .await
                .unwrap(),
            "S0 should be pruned after pin expiry"
        );
        let rows = a.store.log_page(0, 100).await.unwrap();
        assert!(
            rows.len() <= 5,
            "expected at most cap + 1 rows remaining, got {}",
            rows.len()
        );
        assert_eq!(rows.last().map(|r| r.seq), Some(final_head));
    }

    /// B1 end-to-end: R starts receiving A's chunked snapshot via relay H (whose
    /// local rowids for A's rows are shifted above A's own rowids), the stream
    /// breaks mid-snapshot, and R then connects directly to A. Neither side may
    /// resume at H's rowids against A's database; every row of A must arrive.
    #[tokio::test]
    async fn chunked_catchup_resume_from_relay_cursor_does_not_skip_origin_rows() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let h = node("H", &switch).await;
        let r = node("R", &switch).await;

        // Populate H with its own sessions/messages first so that when H later
        // replicates A's rows, A's rows live at strictly higher rowids in H's DB
        // than in A's own DB.
        for s_idx in 0..10 {
            let sid = SessionId::new();
            h.store
                .create_session(sid, "m", None, None, None)
                .await
                .unwrap();
            for m_idx in 0..5 {
                h.store
                    .append(sid, &user(&format!("h-{s_idx}-{m_idx}")))
                    .await
                    .unwrap();
            }
        }
        let h_head = h.store.log_head();

        // Sync H -> R first so H will only need to snapshot origin A later.
        link(&switch, &h, &r, true);
        until("R catches H's own sessions", || async {
            acked(&r.store, "H", "").await == Some(h_head)
                && acked(&h.store, "H", "R").await == Some(h_head)
        })
        .await;
        link(&switch, &h, &r, false);
        until("H-R stream down", || async {
            !sync_of(&h, "R").up && !sync_of(&r, "H").up
        })
        .await;

        // Create A's session (rowid 1 in A's sessions, rowids 1..=20 in A's messages).
        let sid_a = SessionId::new();
        a.store
            .create_session(sid_a, "m", None, None, None)
            .await
            .unwrap();
        for n in 0..20 {
            a.store
                .append(sid_a, &user(&format!("a-msg-{n:02}")))
                .await
                .unwrap();
        }
        let a_head = a.store.log_head();

        // Replicate A -> H so H holds A's rows at shifted rowids (messages rowids > 50).
        link(&switch, &a, &h, true);
        until("H replicates A", || async {
            acked(&h.store, "A", "").await == Some(a_head)
                && acked(&a.store, "A", "H").await == Some(a_head)
        })
        .await;
        link(&switch, &a, &h, false);
        until("A-H stream down", || async {
            !sync_of(&a, "H").up && !sync_of(&h, "A").up
        })
        .await;

        // H starts a chunked snapshot of origin A to R, and the link breaks after
        // 2 acked chunks (leaving R with a durable resume cursor from H whose
        // `last_rowid` is > 50, above every message rowid in A's own database).
        h.shipper.node().set_snapshot_chunk_max_rows(2);
        h.shipper
            .node()
            .set_snapshot_per_row_delay(Duration::from_millis(20));

        let severed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let severed_cb = severed.clone();
        let switch_cb = switch.clone();
        let h_ev = h.transport.events.clone();
        let r_ev = r.transport.events.clone();
        let ph = h.me();
        let pr = r.me();
        *h.shipper.node().on_snapshot_chunk_ack.lock() =
            Some(Arc::new(move |acked_n, _cur, done| {
                if !done
                    && acked_n == 2
                    && !severed_cb.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    switch_cb
                        .links
                        .lock()
                        .retain(|(x, y)| !((*x == ph && *y == pr) || (*x == pr && *y == ph)));
                    let _ = h_ev.send(PeerEvent::Disconnected(pr.clone()));
                    let _ = r_ev.send(PeerEvent::Disconnected(ph.clone()));
                }
            }));

        link(&switch, &h, &r, true);
        until("H-R stream severed mid-snapshot of A", || async {
            severed.load(std::sync::atomic::Ordering::SeqCst)
                && !sync_of(&h, "R").up
                && !sync_of(&r, "H").up
        })
        .await;
        *h.shipper.node().on_snapshot_chunk_ack.lock() = None;

        // Verify R recorded H's cursor with shifted rowids (> 50) for sender H,
        // and does not offer it to sender A.
        let resumes_for_h = crate::snapshot::load_resumes(&r.store, None, Some(&h.me()))
            .await
            .unwrap();
        let (_, saved_cursor) = resumes_for_h
            .iter()
            .find(|(o, _)| o.0 == "A")
            .expect("R must hold a durable resume cursor for A from sender H")
            .clone();
        assert!(
            saved_cursor.table_idx >= 1 && saved_cursor.last_rowid > 50,
            "expected H's cursor to carry H-shifted rowid > 50, got {saved_cursor:?}"
        );
        assert!(
            crate::snapshot::load_resumes(&r.store, None, Some(&a.me()))
                .await
                .unwrap()
                .is_empty(),
            "cursor recorded from relay H must not be offered to origin A"
        );
        let applied_from_h = texts(&r.store, sid_a).await.len();
        assert!(
            applied_from_h > 0 && applied_from_h < 20,
            "expected partial A rows from H before reconnect to A, got {applied_from_h}"
        );

        // Now connect R directly to origin A: A must start a fresh snapshot and
        // deliver every single row of A without skipping any.
        link(&switch, &a, &r, true);
        until("R receives all of A's rows directly from A", || async {
            acked(&r.store, "A", "").await == Some(a_head)
                && acked(&a.store, "A", "R").await == Some(a_head)
        })
        .await;

        assert!(
            a.shipper.node().snapshot_resumed_from.lock().is_empty(),
            "A must not resume from a relay cursor it did not issue"
        );
        assert_eq!(texts(&r.store, sid_a).await.len(), 20);
        assert_eq!(texts(&r.store, sid_a).await, texts(&a.store, sid_a).await);
        assert!(
            crate::snapshot::load_resumes(&r.store, None, None)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// B1 guard (b): a sender rejects any resume cursor whose `snapshot_id` it
    /// did not issue in this process (e.g. from another sender or from before a
    /// restart / VACUUM) and starts a fresh chunked snapshot from table 0.
    #[tokio::test]
    async fn chunked_catchup_unknown_snapshot_id_starts_fresh() {
        use futures::{SinkExt as _, StreamExt as _};

        let dir_a = tempfile::tempdir().unwrap();
        let dir_z = tempfile::tempdir().unwrap();
        let a_id = PeerId("A".into());
        let z_id = PeerId("Z".into());
        let store_a = Store::open(
            &dir_a.path().join("sessions.sqlite"),
            Some(a_id.clone().into()),
        )
        .await
        .unwrap();
        let store_z = Store::open(
            &dir_z.path().join("sessions.sqlite"),
            Some(z_id.clone().into()),
        )
        .await
        .unwrap();
        let node_a = super::Node::new(store_a.clone(), None, Duration::from_secs(60));
        node_a.set_snapshot_chunk_max_rows(4);

        let sid = SessionId::new();
        store_a
            .create_session(sid, "m", None, None, None)
            .await
            .unwrap();
        for n in 0..20 {
            store_a
                .append(sid, &user(&format!("fresh-msg-{n:02}")))
                .await
                .unwrap();
        }
        let head = store_a.log_head();
        store_a.prune_log_below(head).await.unwrap();

        let (mine, theirs) = tokio::io::duplex(1 << 20);
        let run = tokio::spawn({
            let node_a = node_a.clone();
            let z_id = z_id.clone();
            async move { super::run_stream(&node_a, z_id, Box::new(mine)).await }
        });
        let mut z = crate::events::framed(Box::new(theirs));
        let _hello = crate::types::Msg::decode(&z.next().await.unwrap().unwrap()).unwrap();

        // Offer a cursor with a valid `start_seq` (`head`, so `can_replay_from`
        // passes) and `last_rowid = 999` (past all of A's rows), but a
        // `snapshot_id` that A never issued.
        let forged_snapshot_id = 0xDEAD_BEEF_CAFE_0001u64;
        let forged_cursor = crate::types::SnapshotCursor {
            snapshot_id: forged_snapshot_id,
            start_seq: u64::try_from(head).unwrap(),
            sessions_max_rowid: 999,
            table_idx: 1,
            last_rowid: 999,
        };
        z.send(
            crate::types::Msg::Hello {
                cursors: Vec::new(),
                schema: Some(agent::store::SESSIONS_WIRE_SCHEMA),
                caps: crate::types::CAP_CHUNKED_SNAPSHOT,
                snapshot_resumes: vec![(a_id.clone(), forged_cursor)],
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();

        let mut chunks = 0u64;
        let mut saw_done = false;
        while let Some(Ok(frame)) = tokio::time::timeout(Duration::from_secs(10), z.next())
            .await
            .expect("timed out waiting for SnapshotChunk")
        {
            if let crate::types::Msg::SnapshotChunk {
                origin,
                next_cursor,
                tables,
                done,
            } = crate::types::Msg::decode(&frame).unwrap()
            {
                chunks += 1;
                assert_ne!(
                    next_cursor.snapshot_id, forged_snapshot_id,
                    "sender must mint a fresh snapshot_id instead of reusing an unknown one"
                );
                crate::snapshot::apply_chunk_offloaded(
                    &store_z,
                    &a_id,
                    &origin,
                    &next_cursor,
                    &tables,
                    done,
                )
                .await
                .unwrap();
                z.send(
                    crate::types::Msg::SnapshotAck {
                        origin,
                        cursor: next_cursor,
                        done,
                    }
                    .encode()
                    .unwrap(),
                )
                .await
                .unwrap();
                if done {
                    saw_done = true;
                    break;
                }
            }
        }
        drop(z);
        let _ = run.await;

        assert!(saw_done, "expected fresh chunked snapshot to complete");
        assert!(
            chunks >= 2,
            "expected multiple chunks for fresh snapshot, got {chunks}"
        );
        assert!(
            node_a.snapshot_resumed_from.lock().is_empty(),
            "sender must not resume from an unissued snapshot_id"
        );
        assert_eq!(texts(&store_z, sid).await.len(), 20);
        assert_eq!(texts(&store_z, sid).await, texts(&store_a, sid).await);
        store_a.close().await;
        store_z.close().await;
    }

    /// B1 guard (a): receiver's `Msg::Hello` offers a saved resume cursor only
    /// to the peer that sent it, and cleanly ignores/recreates a pre-upgrade
    /// `session_snapshot_resume` table lacking the `sender` column.
    #[tokio::test]
    async fn chunked_catchup_hello_offers_resume_cursor_only_to_original_sender() {
        use futures::StreamExt as _;

        let dir = tempfile::tempdir().unwrap();
        let r_id = PeerId("R".into());
        let h_id = PeerId("H".into());
        let a_id = PeerId("A".into());
        let store_r = Store::open(
            &dir.path().join("sessions.sqlite"),
            Some(r_id.clone().into()),
        )
        .await
        .unwrap();
        let node_r = super::Node::new(store_r.clone(), None, Duration::from_secs(60));

        // Simulate a pre-upgrade `session_snapshot_resume` table without `sender`:
        // `load_resumes` must not fail or leak unattributed cursors.
        {
            let mut tx = store_r.begin_apply().await.unwrap();
            sqlx::query(
                "CREATE TABLE session_snapshot_resume ( \
                    origin TEXT PRIMARY KEY, \
                    snapshot_id INTEGER NOT NULL, \
                    start_seq INTEGER NOT NULL, \
                    sessions_max_rowid INTEGER NOT NULL, \
                    table_idx INTEGER NOT NULL, \
                    last_rowid INTEGER NOT NULL, \
                    fenced_json TEXT NOT NULL DEFAULT '[]' \
                 )",
            )
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO session_snapshot_resume \
                 (origin, snapshot_id, start_seq, sessions_max_rowid, table_idx, last_rowid) \
                 VALUES ('A', 77, 10, 1, 1, 5)",
            )
            .execute(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        assert!(
            crate::snapshot::load_resumes(&store_r, None, Some(&a_id))
                .await
                .unwrap()
                .is_empty(),
            "legacy resume table without `sender` must yield no cursors"
        );

        // Apply a chunk from sender H for origin A: upgrades table and records sender = "H".
        let cursor = crate::types::SnapshotCursor {
            snapshot_id: 0x1234_5678_9ABC_DEF1,
            start_seq: 42,
            sessions_max_rowid: 11,
            table_idx: 1,
            last_rowid: 55,
        };
        let (applied, _) =
            crate::snapshot::apply_chunk_offloaded(&store_r, &h_id, &a_id, &cursor, &[], false)
                .await
                .unwrap();
        assert!(applied);

        // Hello sent by R to A must NOT include H's resume cursor.
        let hello_to = |peer: PeerId| {
            let node_r = node_r.clone();
            async move {
                let (mine, theirs) = tokio::io::duplex(1 << 20);
                let run =
                    tokio::spawn(
                        async move { super::run_stream(&node_r, peer, Box::new(mine)).await },
                    );
                let mut framed = crate::events::framed(Box::new(theirs));
                let frame = tokio::time::timeout(Duration::from_secs(5), framed.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                drop(framed);
                let _ = run.await;
                match crate::types::Msg::decode(&frame).unwrap() {
                    crate::types::Msg::Hello {
                        snapshot_resumes, ..
                    } => snapshot_resumes,
                    other => panic!("expected Hello, got {other:?}"),
                }
            }
        };

        assert!(
            hello_to(a_id.clone()).await.is_empty(),
            "Hello to A must not offer a resume cursor recorded from sender H"
        );
        assert_eq!(
            hello_to(h_id.clone()).await,
            vec![(a_id, cursor)],
            "Hello to H must offer the resume cursor recorded from sender H"
        );
        store_r.close().await;
    }

    /// N5: updating and deleting already-sent rows while a chunked snapshot is
    /// still in progress converge cleanly via post-snapshot log replay from `S0`.
    #[tokio::test]
    async fn chunked_catchup_delivers_update_and_delete_of_already_sent_rows_during_snapshot() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        link(&switch, &a, &b, true);

        let s_upd = SessionId::new();
        let s_del = SessionId::new();
        a.store
            .create_session(s_upd, "m", None, None, None)
            .await
            .unwrap();
        a.store.set_title(s_upd, "before-snapshot").await.unwrap();
        a.store.append(s_upd, &user("upd-seed")).await.unwrap();
        a.store
            .create_session(s_del, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(s_del, &user("del-seed")).await.unwrap();
        let seed_seq = a.store.log_head();
        until("B catches seed sessions", || async {
            acked(&b.store, "A", "").await == Some(seed_seq)
        })
        .await;

        link(&switch, &a, &b, false);
        until("stream down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;
        for n in 0..20 {
            a.store
                .append(s_upd, &user(&format!("upd-pre-{n:02}")))
                .await
                .unwrap();
        }
        a.store.append(s_del, &user("del-pre-00")).await.unwrap();
        let s0 = a.store.log_head();
        a.store.prune_log_below(s0).await.unwrap();

        // With `chunk_max_rows = 2`, chunk 1 ships both sessions (`s_upd` and
        // `s_del`) from table 0; chunk 2 ships the first 2 messages.
        a.shipper.node().set_snapshot_chunk_max_rows(2);
        a.shipper
            .node()
            .set_snapshot_per_row_delay(Duration::from_millis(25));

        let trigger = Arc::new(tokio::sync::Notify::new());
        let trigger_cb = trigger.clone();
        let done_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_seen_cb = done_seen.clone();
        let triggered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *a.shipper.node().on_snapshot_chunk_ack.lock() =
            Some(Arc::new(move |acked_n, _cur, done| {
                if done {
                    done_seen_cb.store(true, std::sync::atomic::Ordering::SeqCst);
                } else if acked_n == 2 && !triggered.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    trigger_cb.notify_one();
                }
            }));

        let store_a = a.store.clone();
        let done_seen_writer = done_seen.clone();
        let writer = tokio::spawn(async move {
            trigger.notified().await;
            let was_done_before_mutation =
                done_seen_writer.load(std::sync::atomic::Ordering::SeqCst);
            // Mutate rows that were already shipped in chunk 1: update `s_upd`
            // and delete `s_del` (along with its already-sent messages).
            store_a
                .set_title(s_upd, "updated-during-snapshot")
                .await
                .unwrap();
            store_a.delete_session(s_del).await.unwrap();
            let final_head = store_a.log_head();
            (was_done_before_mutation, final_head)
        });

        link(&switch, &a, &b, true);
        let (was_done_before_mutation, final_head) = writer.await.unwrap();
        assert!(
            !was_done_before_mutation,
            "update and delete must run while chunked snapshot is still in progress"
        );
        assert!(final_head > s0);

        until(
            "B converges after mid-snapshot update and delete",
            || async {
                acked(&b.store, "A", "").await == Some(final_head)
                    && acked(&a.store, "A", "B").await == Some(final_head)
            },
        )
        .await;

        assert_eq!(sync_of(&a, "B").behind_out, Some(0));
        assert_eq!(
            b.store.session(s_upd).await.unwrap().unwrap().title,
            "updated-during-snapshot"
        );
        assert!(
            b.store.session(s_del).await.unwrap().is_none(),
            "deleted session must be removed on B after replay"
        );
        assert!(texts(&b.store, s_del).await.is_empty());
        assert_eq!(texts(&b.store, s_upd).await, texts(&a.store, s_upd).await);
        assert_eq!(texts(&b.store, s_upd).await.len(), 21);
        assert_eq!(sessions(&b.store).await, sessions(&a.store).await);
    }

    /// N2: an intermediate `Msg::Ack` above `S0` while post-snapshot `ship_log`
    /// is still running advances the prune pin instead of dropping it early.
    #[tokio::test]
    async fn chunked_catchup_replay_ack_does_not_drop_pin_while_shipping_log() {
        let dir = tempfile::tempdir().unwrap();
        let me = PeerId("A".into());
        let remote = PeerId("B".into());
        let store = Store::open(&dir.path().join("sessions.sqlite"), Some(me.clone().into()))
            .await
            .unwrap();
        let node = super::Node::new(store.clone(), None, Duration::from_secs(60));

        node.pin_snapshot(&remote, 10);
        {
            let _guard = super::ReplayPinGuard::start(&node, &remote);
            node.record_confirmed_ack(&remote, &me, 15);
            assert_eq!(
                node.snapshot_pin(&remote),
                Some(15),
                "ack above S0 during ship_log must advance pin, not drop it"
            );
        }
        // After guard drops without `finish()`, `replaying` is cleared so a
        // subsequent ack above the pin drops it normally.
        assert_eq!(node.snapshot_pin(&remote), Some(15));
        node.record_confirmed_ack(&remote, &me, 16);
        assert_eq!(node.snapshot_pin(&remote), None);

        // `finish()` clears the pin immediately once `ship_log` completes.
        node.pin_snapshot(&remote, 20);
        let guard = super::ReplayPinGuard::start(&node, &remote);
        node.record_confirmed_ack(&remote, &me, 25);
        assert_eq!(node.snapshot_pin(&remote), Some(25));
        guard.finish();
        assert_eq!(node.snapshot_pin(&remote), None);
        store.close().await;
    }

    /// `Node::issued_snapshots` stays bounded to at most 2 most-recently-recorded
    /// ids per `(remote, origin)` pair: older ids are evicted and refused for
    /// resume, the newest id is still accepted for resume, and unrelated
    /// `(remote, origin)` pairs are unaffected.
    #[tokio::test]
    async fn issued_snapshots_bounded_per_remote_origin() {
        use futures::{SinkExt as _, StreamExt as _};

        let dir = tempfile::tempdir().unwrap();
        let a_id = PeerId("A".into());
        let z_id = PeerId("Z".into());
        let other_remote = PeerId("Y".into());
        let other_origin = PeerId("B".into());
        let store_a = Store::open(
            &dir.path().join("sessions.sqlite"),
            Some(a_id.clone().into()),
        )
        .await
        .unwrap();
        let node_a = super::Node::new(store_a.clone(), None, Duration::from_secs(60));
        node_a.set_snapshot_chunk_max_rows(2);

        let sid = SessionId::new();
        store_a
            .create_session(sid, "m", None, None, None)
            .await
            .unwrap();
        for n in 0..10 {
            store_a
                .append(sid, &user(&format!("bound-msg-{n:02}")))
                .await
                .unwrap();
        }
        let head = store_a.log_head();
        store_a.prune_log_below(head).await.unwrap();

        // Record ids for unrelated `(remote, origin)` pairs first.
        let other_remote_sid = 0xAAA1u64;
        let other_origin_sid = 0xBBB1u64;
        node_a.record_issued_snapshot(&other_remote, &a_id, other_remote_sid);
        node_a.record_issued_snapshot(&z_id, &other_origin, other_origin_sid);

        // Record 10 non-monotonic ids for `(Z, A)`: only the 2 most recently
        // recorded (`4445`, `1111`) may remain.
        let ids = [
            9001u64, 5003, 7777, 1001, 8889, 2005, 6543, 3007, 4445, 1111,
        ];
        for &id in &ids {
            node_a.record_issued_snapshot(&z_id, &a_id, id);
        }

        let remaining_len = node_a
            .issued_snapshots
            .lock()
            .get(&(z_id.clone(), a_id.clone()))
            .map_or(0, std::collections::VecDeque::len);
        assert!(
            remaining_len <= 2,
            "expected <= 2 issued snapshot ids for (Z, A), got {remaining_len}"
        );
        assert_eq!(remaining_len, 2);

        for &old_id in &ids[..8] {
            assert!(
                !node_a.is_issued_snapshot(&z_id, &a_id, old_id),
                "older id {old_id} should have been evicted"
            );
        }
        assert!(node_a.is_issued_snapshot(&z_id, &a_id, ids[8]));
        assert!(node_a.is_issued_snapshot(&z_id, &a_id, ids[9]));
        assert!(node_a.is_issued_snapshot(&other_remote, &a_id, other_remote_sid));
        assert!(node_a.is_issued_snapshot(&z_id, &other_origin, other_origin_sid));

        // Helper: connect as Z offering `offered_id`, read the first
        // `SnapshotChunk`'s `snapshot_id`, then drop the stream before acking.
        let probe_resume = |offered_id: u64| {
            let node_a = node_a.clone();
            let a_id = a_id.clone();
            let z_id = z_id.clone();
            async move {
                let (mine, theirs) = tokio::io::duplex(1 << 20);
                let run = tokio::spawn({
                    let node_a = node_a.clone();
                    let z_id = z_id.clone();
                    async move { super::run_stream(&node_a, z_id, Box::new(mine)).await }
                });
                let mut z = crate::events::framed(Box::new(theirs));
                let _hello = crate::types::Msg::decode(&z.next().await.unwrap().unwrap()).unwrap();
                let cursor = crate::types::SnapshotCursor {
                    snapshot_id: offered_id,
                    start_seq: u64::try_from(head).unwrap(),
                    sessions_max_rowid: 1,
                    table_idx: 1,
                    last_rowid: 2,
                };
                z.send(
                    crate::types::Msg::Hello {
                        cursors: Vec::new(),
                        schema: Some(agent::store::SESSIONS_WIRE_SCHEMA),
                        caps: crate::types::CAP_CHUNKED_SNAPSHOT,
                        snapshot_resumes: vec![(a_id, cursor)],
                    }
                    .encode()
                    .unwrap(),
                )
                .await
                .unwrap();
                let first_sid = loop {
                    let frame = tokio::time::timeout(Duration::from_secs(5), z.next())
                        .await
                        .expect("timed out waiting for SnapshotChunk")
                        .unwrap()
                        .unwrap();
                    if let crate::types::Msg::SnapshotChunk { next_cursor, .. } =
                        crate::types::Msg::decode(&frame).unwrap()
                    {
                        break next_cursor.snapshot_id;
                    }
                };
                drop(z);
                let _ = run.await;
                first_sid
            }
        };

        // An evicted old id (`ids[0]`) is refused for resume: sender mints a
        // fresh snapshot_id and drops the unacked stream without exceeding 2.
        let fresh_sid = probe_resume(ids[0]).await;
        assert_ne!(
            fresh_sid, ids[0],
            "evicted old snapshot_id must be refused for resume"
        );
        assert!(
            node_a.snapshot_resumed_from.lock().is_empty(),
            "sender must not resume from an evicted snapshot_id"
        );
        assert_eq!(
            node_a
                .issued_snapshots
                .lock()
                .get(&(z_id.clone(), a_id.clone()))
                .map_or(0, std::collections::VecDeque::len),
            2
        );

        // The newest originally recorded id (`ids[9]`) is still within the
        // newest 2 (`[ids[9], fresh_sid]`) and is accepted for resume.
        node_a.clear_snapshot_backoff(&z_id, &a_id);
        let resumed_sid = probe_resume(ids[9]).await;
        assert_eq!(
            resumed_sid, ids[9],
            "newest recorded snapshot_id must still be accepted for resume"
        );
        assert_eq!(
            node_a
                .snapshot_resumed_from
                .lock()
                .last()
                .map(|c| c.snapshot_id),
            Some(ids[9])
        );

        // Unrelated `(remote, origin)` pairs remain unaffected throughout.
        assert!(node_a.is_issued_snapshot(&other_remote, &a_id, other_remote_sid));
        assert!(node_a.is_issued_snapshot(&z_id, &other_origin, other_origin_sid));
        store_a.close().await;
    }

    // --- Large-frame chunking, stall-prevention & throughput tests -----------

    /// A `ByteStream` wrapper over a bounded `DuplexStream` that throttles
    /// read/write chunk sizes and bandwidth to emulate a slow/constrained link.
    struct ThrottledStream {
        inner: tokio::io::DuplexStream,
        max_chunk: usize,
        bytes_per_sec: usize,
        read_sleep: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
        write_sleep: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
    }

    impl ThrottledStream {
        fn pair(buf_size: usize, max_chunk: usize, bytes_per_sec: usize) -> (Self, Self) {
            let (a, b) = tokio::io::duplex(buf_size);
            (
                Self {
                    inner: a,
                    max_chunk,
                    bytes_per_sec,
                    read_sleep: None,
                    write_sleep: None,
                },
                Self {
                    inner: b,
                    max_chunk,
                    bytes_per_sec,
                    read_sleep: None,
                    write_sleep: None,
                },
            )
        }

        fn pace(&self, n: usize) -> Duration {
            if self.bytes_per_sec == 0 || n == 0 {
                return Duration::ZERO;
            }
            Duration::from_secs_f64((n as f64) / (self.bytes_per_sec as f64))
        }
    }

    impl tokio::io::AsyncRead for ThrottledStream {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            if let Some(sleep) = self.read_sleep.as_mut() {
                if sleep.as_mut().poll(cx).is_pending() {
                    return std::task::Poll::Pending;
                }
                self.read_sleep = None;
            }
            let cap = buf.remaining().min(self.max_chunk);
            let slice = buf.initialize_unfilled_to(cap);
            let mut sub = tokio::io::ReadBuf::new(slice);
            let res = std::pin::Pin::new(&mut self.inner).poll_read(cx, &mut sub);
            let got = sub.filled().len();
            buf.advance(got);
            if matches!(res, std::task::Poll::Ready(Ok(()))) && got > 0 {
                let delay = self.pace(got);
                if !delay.is_zero() {
                    self.read_sleep = Some(Box::pin(tokio::time::sleep(delay)));
                }
            }
            res
        }
    }

    impl tokio::io::AsyncWrite for ThrottledStream {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if let Some(sleep) = self.write_sleep.as_mut() {
                if sleep.as_mut().poll(cx).is_pending() {
                    return std::task::Poll::Pending;
                }
                self.write_sleep = None;
            }
            let n = buf.len().min(self.max_chunk);
            let res = std::pin::Pin::new(&mut self.inner).poll_write(cx, &buf[..n]);
            if let std::task::Poll::Ready(Ok(wrote)) = &res
                && *wrote > 0
            {
                let delay = self.pace(*wrote);
                if !delay.is_zero() {
                    self.write_sleep = Some(Box::pin(tokio::time::sleep(delay)));
                }
            }
            res
        }

        fn poll_flush(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.inner).poll_flush(cx)
        }

        fn poll_shutdown(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
        }
    }

    /// Loopback transport whose streams use [`ThrottledStream`] with explicit
    /// buffer size, per-poll chunk size, and bandwidth ceiling.
    struct LimitedLoop {
        me: PeerId,
        switch: Arc<Switch>,
        inbox: tokio::sync::Mutex<mpsc::UnboundedReceiver<Inbound>>,
        events: broadcast::Sender<PeerEvent>,
        buf_size: usize,
        max_chunk: usize,
        bytes_per_sec: usize,
    }

    #[async_trait::async_trait]
    impl Transport for LimitedLoop {
        fn peers(&self) -> Vec<PeerId> {
            let inboxes = self.switch.inboxes.lock();
            inboxes
                .keys()
                .filter(|p| **p != self.me && self.switch.linked(&self.me, p))
                .cloned()
                .collect()
        }

        async fn open(&self, peer: &PeerId, _alpn: &str) -> anyhow::Result<Box<dyn ByteStream>> {
            anyhow::ensure!(self.switch.linked(&self.me, peer), "{peer} is unreachable");
            let (mine, theirs) =
                ThrottledStream::pair(self.buf_size, self.max_chunk, self.bytes_per_sec);
            let inboxes = self.switch.inboxes.lock();
            let to = inboxes
                .get(peer)
                .ok_or_else(|| anyhow::anyhow!("no such peer"))?;
            to.send((self.me.clone(), Box::new(theirs)))
                .map_err(|_| anyhow::anyhow!("peer gone"))?;
            Ok(Box::new(mine))
        }

        async fn accept(&self, _alpn: &str) -> anyhow::Result<Inbound> {
            self.inbox
                .lock()
                .await
                .recv()
                .await
                .ok_or_else(|| anyhow::anyhow!("switch closed"))
        }

        fn subscribe(&self) -> broadcast::Receiver<PeerEvent> {
            self.events.subscribe()
        }
    }

    struct LimitedNode {
        store: Store,
        shipper: Arc<Shipper>,
        transport: Arc<LimitedLoop>,
        _dir: tempfile::TempDir,
    }

    impl LimitedNode {
        fn me(&self) -> PeerId {
            self.transport.me.clone()
        }
    }

    async fn limited_node(
        name: &str,
        switch: &Arc<Switch>,
        buf_size: usize,
        max_chunk: usize,
        bytes_per_sec: usize,
    ) -> LimitedNode {
        let dir = tempfile::tempdir().unwrap();
        let me = PeerId(name.to_owned());
        let store = Store::open(&dir.path().join("sessions.sqlite"), Some(me.clone().into()))
            .await
            .unwrap();
        let shipper = Shipper::new(store.clone(), None, &SessionsConfig::default());
        let (tx, rx) = mpsc::unbounded_channel();
        switch.inboxes.lock().insert(me.clone(), tx);
        let transport = Arc::new(LimitedLoop {
            me,
            switch: switch.clone(),
            inbox: tokio::sync::Mutex::new(rx),
            events: broadcast::channel(64).0,
            buf_size,
            max_chunk,
            bytes_per_sec,
        });
        let (accept, s) = (transport.clone(), shipper.clone());
        tokio::spawn(async move {
            while let Ok((peer, stream)) = accept.accept(ALPN_SESSIONS).await {
                let s = s.clone();
                tokio::spawn(async move {
                    if let Err(e) = s.serve(peer.clone(), stream).await {
                        eprintln!("limited stream from {peer} ended: {e:#}");
                    }
                });
            }
        });
        let (t, s) = (transport.clone(), shipper.clone());
        let mut events = t.subscribe();
        tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(PeerEvent::Connected(p)) => s.dial(t.clone(), p),
                    Ok(PeerEvent::Disconnected(p)) => s.hangup(&p),
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        LimitedNode {
            store,
            shipper,
            transport,
            _dir: dir,
        }
    }

    fn link_limited(switch: &Switch, a: &LimitedNode, b: &LimitedNode, up: bool) {
        let (pa, pb) = (a.me(), b.me());
        let mut links = switch.links.lock();
        links.retain(|(x, y)| !((*x == pa && *y == pb) || (*x == pb && *y == pa)));
        if up {
            links.push((pa.clone(), pb.clone()));
        }
        drop(links);
        let ev = |p: PeerId| {
            if up {
                PeerEvent::Connected(p)
            } else {
                PeerEvent::Disconnected(p)
            }
        };
        let _ = a.transport.events.send(ev(pb));
        let _ = b.transport.events.send(ev(pa));
    }

    /// Batches and single large rows sent to a peer advertising `CAP_ROW_CHUNKS`
    /// never produce a wire frame exceeding `FRAME_CAP`.
    #[tokio::test]
    async fn no_frame_exceeds_cap_with_capable_peer() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("seed")).await.unwrap();
        link(&switch, &a, &b, true);
        let seed_head = a.store.log_head();
        until("B catches seed", || async {
            acked(&b.store, "A", "").await == Some(seed_head)
        })
        .await;

        // Disconnect so catch-up exercises both multi-row batching and
        // single-row chunking in one pass.
        link(&switch, &a, &b, false);
        until("stream down", || async {
            !sync_of(&a, "B").up && !sync_of(&b, "A").up
        })
        .await;

        // ~3.2 MiB of small rows (would batch into one >3 MiB frame on base)
        // plus a 3.5 MiB single row (would ship as one 3.5 MiB frame on base).
        for n in 0..32 {
            a.store
                .append(id, &user(&big(100 * 1024, n)))
                .await
                .unwrap();
        }
        a.store
            .append(id, &user(&big(3_500 * 1024, 99)))
            .await
            .unwrap();
        let head = a.store.log_head();

        a.shipper.node().clear_frames_sent();
        link(&switch, &a, &b, true);
        until("B converges to A", || async {
            acked(&b.store, "A", "").await == Some(head)
                && same_session(&a.store, &b.store, id).await
        })
        .await;

        let frames = a.shipper.node().frames_sent();
        assert!(!frames.is_empty(), "expected outbound frames");
        let max_frame = frames.iter().map(|(_, len)| *len).max().unwrap_or(0);
        assert!(
            max_frame <= crate::types::FRAME_CAP,
            "outbound frame of {max_frame} bytes exceeded FRAME_CAP ({})",
            crate::types::FRAME_CAP
        );
        assert!(
            frames.iter().any(|(tag, _)| *tag == 1),
            "expected at least one Msg::Log (tag 1) frame, got {frames:?}"
        );
        assert!(
            frames.iter().any(|(tag, _)| *tag == 16),
            "expected at least one Msg::LogChunk (tag 16) frame, got {frames:?}"
        );
    }

    /// A single 12 MiB log row replicates byte-identically (SHA-256 verified)
    /// across chunked frames, with no frame exceeding `FRAME_CAP`.
    #[tokio::test]
    async fn row_over_10mb_replicates_intact() {
        use sha2::{Digest as _, Sha256};

        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("init")).await.unwrap();
        link(&switch, &a, &b, true);
        let init_head = a.store.log_head();
        until("B catches init", || async {
            acked(&b.store, "A", "").await == Some(init_head)
        })
        .await;

        let payload = big(12 << 20, 7);
        let expected_sha: [u8; 32] = Sha256::digest(payload.as_bytes()).into();
        a.shipper.node().clear_frames_sent();
        a.store.append(id, &user(&payload)).await.unwrap();
        let head = a.store.log_head();

        until("B receives 12 MiB row", || async {
            acked(&b.store, "A", "").await == Some(head)
        })
        .await;

        let b_msgs = texts(&b.store, id).await;
        assert_eq!(b_msgs.len(), 2);
        let actual_sha: [u8; 32] = Sha256::digest(b_msgs[1].2.as_bytes()).into();
        assert_eq!(
            actual_sha, expected_sha,
            "replicated 12 MiB row SHA-256 must match source byte-for-byte"
        );
        let frames = a.shipper.node().frames_sent();
        let chunk_count = frames.iter().filter(|(tag, _)| *tag == 16).count();
        assert!(
            chunk_count >= 12,
            "12 MiB row should stream in >= 12 LogChunk frames, got {chunk_count}"
        );
        let max_frame = frames.iter().map(|(_, len)| *len).max().unwrap_or(0);
        assert!(
            max_frame <= crate::types::FRAME_CAP,
            "outbound frame of {max_frame} bytes exceeded FRAME_CAP ({})",
            crate::types::FRAME_CAP
        );
    }

    /// A deliberately slow reader (tiny 16 KiB duplex buffer, throttled link,
    /// and slow SQLite apply) catches up across several multi-MB rows with
    /// zero stream breaks or reconnects.
    #[tokio::test]
    async fn slow_reader_catches_up_without_reconnect() {
        let switch = Arc::new(Switch::default());
        // 16 KiB transport buffer, 16 KiB max chunk, 8 MiB/s throttled link.
        let a = limited_node("A", &switch, 16 * 1024, 16 * 1024, 8 << 20).await;
        let b = limited_node("B", &switch, 16 * 1024, 16 * 1024, 8 << 20).await;

        // Tight 2 s stall timeout on sender (trips after ~3 s idle given 1 s
        // SEND_TICK), while receiver's apply takes 4 s per batch — guaranteed
        // to stall a synchronous read-then-apply loop, while a decoupled reader
        // keeps draining the link smoothly.
        a.shipper.node().set_send_stall(Duration::from_secs(2));
        b.shipper.node().set_send_stall(Duration::from_secs(2));

        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("seed")).await.unwrap();
        link_limited(&switch, &a, &b, true);
        let seed_head = a.store.log_head();
        until("B catches seed", || async {
            acked(&b.store, "A", "").await == Some(seed_head)
        })
        .await;
        assert_eq!(a.shipper.node().stream_starts(), 1);
        assert_eq!(b.shipper.node().stream_starts(), 1);

        // Engage slow apply on B AFTER the initial seed so we stay on the one stream.
        b.shipper
            .node()
            .set_apply_delay(Duration::from_millis(4_000));

        // Ship several multi-MB rows (3 × 2.5 MiB + small rows) on the live stream.
        for n in 0..3 {
            a.store
                .append(id, &user(&big(2_500 * 1024, n)))
                .await
                .unwrap();
            a.store
                .append(id, &asst(&format!("ack-{n}")))
                .await
                .unwrap();
        }
        let head = a.store.log_head();

        until("slow B catches up to A head", || async {
            acked(&b.store, "A", "").await == Some(head)
        })
        .await;
        until("A records B's final ack", || async {
            acked(&a.store, "A", "B").await == Some(head)
        })
        .await;

        assert_eq!(
            a.shipper.node().stream_starts(),
            1,
            "sender must catch up without stream breaks/reconnects; last_error={:?}",
            a.shipper
                .node()
                .sync_status(&[])
                .into_iter()
                .find(|s| s.peer == "B")
                .and_then(|s| s.last_error)
        );
        assert_eq!(
            b.shipper.node().stream_starts(),
            1,
            "receiver must stay on the original stream without reconnects"
        );
        assert!(same_session(&a.store, &b.store, id).await);
    }

    /// A legacy peer without `CAP_ROW_CHUNKS` (v2.43.0) still syncs both ways
    /// using unchanged `Msg::Log` frames and never receives `Msg::LogChunk`.
    #[tokio::test]
    async fn legacy_peer_without_cap_still_syncs() {
        let switch = Arc::new(Switch::default());
        let a = node("A", &switch).await;
        let b = node("B", &switch).await;
        // Simulate v2.43.0 on B: advertises CAP_CHUNKED_SNAPSHOT only.
        b.shipper
            .node()
            .set_caps(crate::types::CAP_CHUNKED_SNAPSHOT);

        let sa = SessionId::new();
        a.store
            .create_session(sa, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(sa, &user("seed-a")).await.unwrap();
        let sb = SessionId::new();
        b.store
            .create_session(sb, "m", None, None, None)
            .await
            .unwrap();
        b.store.append(sb, &user("seed-b")).await.unwrap();

        link(&switch, &a, &b, true);
        let seed_a = a.store.log_head();
        let seed_b = b.store.log_head();
        until("initial bidirectional sync", || async {
            acked(&b.store, "A", "").await == Some(seed_a)
                && acked(&a.store, "B", "").await == Some(seed_b)
        })
        .await;

        a.shipper.node().clear_frames_sent();
        // Write a 2.5 MiB row (> FRAME_CAP) on A and a normal row on B.
        a.store
            .append(sa, &user(&big(2_500 * 1024, 3)))
            .await
            .unwrap();
        b.store.append(sb, &asst("reply-b")).await.unwrap();
        let head_a = a.store.log_head();
        let head_b = b.store.log_head();

        until("legacy peer converges both ways", || async {
            acked(&b.store, "A", "").await == Some(head_a)
                && acked(&a.store, "B", "").await == Some(head_b)
        })
        .await;
        assert!(same_session(&a.store, &b.store, sa).await);
        assert!(same_session(&a.store, &b.store, sb).await);

        let frames = a.shipper.node().frames_sent();
        assert!(
            frames.iter().all(|(tag, _)| *tag != 16),
            "legacy peer without CAP_ROW_CHUNKS must never receive Msg::LogChunk, got {frames:?}"
        );
        assert!(
            frames
                .iter()
                .any(|(tag, len)| *tag == 1 && *len > crate::types::FRAME_CAP),
            "legacy peer should receive unchanged >FRAME_CAP Msg::Log frame, got {frames:?}"
        );
    }

    /// Reproduces the step-1 root cause: bidirectional large sends over a tiny
    /// buffer while one peer has slow SQLite applies must neither stall the
    /// transport nor deadlock outbound `Msg::Ack` replies.
    #[tokio::test]
    async fn bidirectional_large_send_with_slow_apply_does_not_stall_or_deadlock() {
        let switch = Arc::new(Switch::default());
        let a = limited_node("A", &switch, 16 * 1024, 16 * 1024, 16 << 20).await;
        let b = limited_node("B", &switch, 16 * 1024, 16 * 1024, 16 << 20).await;
        a.shipper.node().set_send_stall(Duration::from_secs(2));
        b.shipper.node().set_send_stall(Duration::from_secs(2));

        let sa = SessionId::new();
        a.store
            .create_session(sa, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(sa, &user("a0")).await.unwrap();
        let sb = SessionId::new();
        b.store
            .create_session(sb, "m", None, None, None)
            .await
            .unwrap();
        b.store.append(sb, &user("b0")).await.unwrap();

        link_limited(&switch, &a, &b, true);
        let init_a = a.store.log_head();
        let init_b = b.store.log_head();
        until("seed sync both ways", || async {
            acked(&b.store, "A", "").await == Some(init_a)
                && acked(&a.store, "B", "").await == Some(init_b)
        })
        .await;

        // Both sides incur slow apply (4 s > ~3 s effective send_stall) while
        // shipping multiple multi-MB rows simultaneously across a tiny 16 KiB
        // buffer (two 2.5 MiB rows each way exceed legacy BATCH_BYTES = 4 MiB).
        a.shipper
            .node()
            .set_apply_delay(Duration::from_millis(4_000));
        b.shipper
            .node()
            .set_apply_delay(Duration::from_millis(4_000));

        a.store
            .append(sa, &user(&big(2_500 * 1024, 10)))
            .await
            .unwrap();
        a.store
            .append(sa, &user(&big(2_500 * 1024, 11)))
            .await
            .unwrap();
        a.store.append(sa, &asst("a-tail")).await.unwrap();
        b.store
            .append(sb, &user(&big(2_500 * 1024, 20)))
            .await
            .unwrap();
        b.store
            .append(sb, &user(&big(2_500 * 1024, 21)))
            .await
            .unwrap();
        b.store.append(sb, &asst("b-tail")).await.unwrap();
        let head_a = a.store.log_head();
        let head_b = b.store.log_head();

        until("both sides converge without stall", || async {
            acked(&b.store, "A", "").await == Some(head_a)
                && acked(&a.store, "B", "").await == Some(head_b)
                && acked(&a.store, "A", "B").await == Some(head_a)
                && acked(&b.store, "B", "A").await == Some(head_b)
        })
        .await;

        assert_eq!(a.shipper.node().stream_starts(), 1);
        assert_eq!(b.shipper.node().stream_starts(), 1);
        assert!(same_session(&a.store, &b.store, sa).await);
        assert!(same_session(&a.store, &b.store, sb).await);
    }

    /// Corrupt `LogChunk` SHA-256 is rejected without applying, and partial
    /// reassembly state is dropped cleanly on stream break.
    #[tokio::test]
    async fn log_chunk_verifies_sha256_and_drops_partial_on_break() {
        use futures::SinkExt as _;

        let (store, _dir, _id) = engine_a().await;
        let a_head = u64::try_from(store.log_head()).unwrap_or(0);
        let node = super::Node::new(store.clone(), None, Duration::from_secs(60));
        let ours = Some(agent::store::SESSIONS_WIRE_SCHEMA);
        let peer_a = PeerId("A".into());
        let peer_z = PeerId("Z".into());

        // 1. Send a partial chunk (offset 0 of 100 bytes), then break stream.
        let (mut z, run, _, _) = raw_on_caps(
            node.clone(),
            ours,
            crate::types::CAP_CHUNKED_SNAPSHOT | crate::types::CAP_ROW_CHUNKS,
            vec![(peer_a.clone(), a_head), (peer_z.clone(), 1)],
        )
        .await;
        z.send(
            crate::types::Msg::LogChunk {
                origin: peer_z.clone(),
                seq: 1,
                prev_seq: None,
                session_id: SessionId::new().to_string(),
                epoch: 1,
                hlc: "1-0-Z".into(),
                offset: 0,
                total_len: 100,
                sha256: None,
                bytes: vec![0xaa; 50],
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();
        drop(z);
        assert!(run.await.unwrap().is_ok());

        // 2. Fresh stream: a final chunk with wrong sha256 fails with Phase::Receive.
        let (mut z, run, _, _) = raw_on_caps(
            node.clone(),
            ours,
            crate::types::CAP_CHUNKED_SNAPSHOT | crate::types::CAP_ROW_CHUNKS,
            vec![(peer_a, a_head), (peer_z.clone(), 1)],
        )
        .await;
        z.send(
            crate::types::Msg::LogChunk {
                origin: peer_z.clone(),
                seq: 1,
                prev_seq: None,
                session_id: SessionId::new().to_string(),
                epoch: 1,
                hlc: "1-0-Z".into(),
                offset: 0,
                total_len: 4,
                sha256: Some([0xff; 32]),
                bytes: vec![1, 2, 3, 4],
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();
        let err = run.await.unwrap().expect_err("bad sha256 must fail stream");
        assert_eq!(
            err.downcast_ref::<super::Phase>(),
            Some(&super::Phase::Receive)
        );
        assert!(format!("{err:#}").contains("sha256 mismatch"), "{err:#}");
    }

    /// In-process throughput measurement over a bandwidth/buffer-limited test
    /// transport for a small (64 KiB) and a large (10 MiB) row.
    #[tokio::test]
    async fn throughput_small_and_large_frames_over_limited_transport() {
        use sha2::{Digest as _, Sha256};

        let switch = Arc::new(Switch::default());
        // 64 KiB buffer, 16 KiB max chunk, 16 MiB/s transport cap.
        let a = limited_node("A", &switch, 64 * 1024, 16 * 1024, 16 << 20).await;
        let b = limited_node("B", &switch, 64 * 1024, 16 * 1024, 16 << 20).await;

        let id = SessionId::new();
        a.store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        a.store.append(id, &user("warm")).await.unwrap();
        link_limited(&switch, &a, &b, true);
        let warm = a.store.log_head();
        until("warm stream", || async {
            acked(&b.store, "A", "").await == Some(warm)
        })
        .await;

        // Small (64 KiB)
        let small = big(64 * 1024, 1);
        let t0 = std::time::Instant::now();
        a.store.append(id, &user(&small)).await.unwrap();
        let h1 = a.store.log_head();
        until("small synced", || async {
            acked(&b.store, "A", "").await == Some(h1)
        })
        .await;
        let small_elapsed = t0.elapsed();
        let small_mbps = (small.len() as f64 / (1024.0 * 1024.0)) / small_elapsed.as_secs_f64();

        // Large (10 MiB)
        let large = big(10 << 20, 2);
        let expected_sha: [u8; 32] = Sha256::digest(large.as_bytes()).into();
        let t1 = std::time::Instant::now();
        a.store.append(id, &user(&large)).await.unwrap();
        let h2 = a.store.log_head();
        until("large synced", || async {
            acked(&b.store, "A", "").await == Some(h2)
        })
        .await;
        let large_elapsed = t1.elapsed();
        let large_mbps = (large.len() as f64 / (1024.0 * 1024.0)) / large_elapsed.as_secs_f64();

        let b_msgs = texts(&b.store, id).await;
        let actual_sha: [u8; 32] = Sha256::digest(b_msgs[2].2.as_bytes()).into();
        assert_eq!(actual_sha, expected_sha);
        assert_eq!(a.shipper.node().stream_starts(), 1);
        assert_eq!(b.shipper.node().stream_starts(), 1);
        eprintln!(
            "THROUGHPUT (64 KiB buf, 16 MiB/s cap): small(64 KiB)={:.2} MiB/s ({:.1} ms), \
             large(10 MiB)={:.2} MiB/s ({:.1} ms), streams={}",
            small_mbps,
            small_elapsed.as_secs_f64() * 1000.0,
            large_mbps,
            large_elapsed.as_secs_f64() * 1000.0,
            a.shipper.node().stream_starts(),
        );
    }

    fn running_progress(rows: u64) -> crate::types::SnapshotProgress {
        crate::types::SnapshotProgress {
            state: crate::types::SnapshotState::Running,
            chunks_acked: 0,
            rows_acked: rows,
            rows_total_est: None,
            started: String::new(),
            last_ack: None,
            rows_per_sec: None,
        }
    }

    fn shown(node: &super::Node, remote: &PeerId) -> Option<crate::types::SnapshotProgress> {
        node.status
            .lock()
            .get(remote)
            .and_then(|t| t.sync.snapshot.clone())
    }

    /// rv-0e7e note 4: an older chunked-snapshot stream to the same remote
    /// ending (error or cancel) after a newer one started must not flip the
    /// newer stream's `running` to `failed`; its own unfinished end still does.
    #[tokio::test]
    async fn snapshot_progress_guard_only_fails_its_own_stream() {
        use crate::types::SnapshotState;
        let store = Store::open_memory().await.unwrap();
        let node = super::Node::new(store, None, Duration::from_secs(60));
        let remote = PeerId("b".into());
        let old = super::SnapshotProgressGuard::start(&node, &remote, running_progress(1));
        let new = super::SnapshotProgressGuard::start(&node, &remote, running_progress(2));
        drop(old);
        let snap = shown(&node, &remote).unwrap();
        assert_eq!(
            (snap.state, snap.rows_acked),
            (SnapshotState::Running, 2),
            "an older stream's drop must leave the newer stream running"
        );
        drop(new);
        assert_eq!(shown(&node, &remote).unwrap().state, SnapshotState::Failed);
        assert!(node.snapshot_display.lock().is_empty());
    }

    /// rv-0e7e note 4: `snapshot_runs` entries whose resume window
    /// ([`crate::prune::SNAPSHOT_PIN_TTL`]) passed are pruned.
    #[tokio::test]
    async fn stale_snapshot_runs_are_pruned() {
        let store = Store::open_memory().await.unwrap();
        let node = super::Node::new(store, None, Duration::from_secs(60));
        let run = |id: u64| super::SnapshotRun {
            snapshot_id: id,
            chunks_acked: 1,
            rows_sent: 1,
            rows_acked: 1,
            rows_total_est: None,
            started_at: std::time::Instant::now(),
            started_rfc3339: String::new(),
            last_ack: None,
            last_progress: node.pin_now(),
        };
        let stale = (PeerId("b".into()), PeerId("a".into()));
        node.snapshot_runs.lock().insert(stale.clone(), run(1));
        node.advance_snapshot_pin_clock(crate::prune::SNAPSHOT_PIN_TTL);
        let fresh = (PeerId("c".into()), PeerId("a".into()));
        node.snapshot_runs.lock().insert(fresh.clone(), run(2));
        node.prune_snapshot_runs();
        let runs = node.snapshot_runs.lock();
        assert!(!runs.contains_key(&stale), "idle past the TTL: pruned");
        assert!(runs.contains_key(&fresh));
    }

    /// rv-0e7e note 2: an inbound legacy `Msg::Snapshot` (single-frame, pre
    /// chunking) is refused: nothing applied, no cursor for its origin, and
    /// `upgrade_required` set on the sender's sync status; the stream stays up.
    #[tokio::test]
    async fn inbound_legacy_snapshot_is_refused() {
        use futures::SinkExt as _;
        let (store, _dir, _id) = engine_a().await;
        let node = super::Node::new(store.clone(), None, Duration::from_secs(60));
        let ours = Some(agent::store::SESSIONS_WIRE_SCHEMA);
        let (mut z, run, _, _) = raw_on(node.clone(), ours, Vec::new()).await;
        let before: i64 = {
            let mut tx = store.begin_apply().await.unwrap();
            sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
                .fetch_one(&mut *tx)
                .await
                .unwrap()
        };
        for _ in 0..2 {
            z.send(
                crate::types::Msg::Snapshot {
                    origin: PeerId("Z".into()),
                    current_to_seq: 7,
                    tables: vec![("sessions".into(), vec![1, 2, 3])],
                }
                .encode()
                .unwrap(),
            )
            .await
            .unwrap();
        }
        until("upgrade_required is set for Z", || async {
            node.sync_status(&[])
                .into_iter()
                .find(|s| s.peer == "Z")
                .and_then(|s| s.upgrade_required)
                .is_some()
        })
        .await;
        assert_eq!(acked(&store, "Z", "").await, None, "no cursor for Z");
        let after: i64 = {
            let mut tx = store.begin_apply().await.unwrap();
            sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
                .fetch_one(&mut *tx)
                .await
                .unwrap()
        };
        assert_eq!(after, before, "nothing applied");
        assert!(!run.is_finished(), "the stream stays up after a refusal");
        drop(z);
        let _ = run.await;
        store.close().await;
    }
}
