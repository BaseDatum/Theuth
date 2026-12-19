//! JSON-RPC 2.0 client over a blocking [`Transport`] (port of `rpc/client.ts` & `lib/rpc.ts`).
//!
//! Architecture:
//! - [`Rpc`] is a cheap `Clone + Default` handle stored on `crate::app::State`.
//! - One background thread owns the [`Transport`] (default: [`LocalTransport`], blocking
//!   `tungstenite` over `TcpStream` with short read timeouts so outbound writes and timers
//!   interleave cleanly) and delivers replies, state changes, and events to the UI thread
//!   through `rune::AppHandle<crate::app::State>` (`update` / `update_if`).
//! - [`BlockingRpc`] reuses the exact same transport and JSON-RPC framing synchronously
//!   without a Rune window (used by `crate::live_check`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rune::{AppHandle, Tx};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app::State;
use crate::rpc::capabilities::{is_query_supported, is_supported};
use crate::rpc::discovery::{
    Capabilities, Discovery, DiscoveryPhase, Requirements, disconnected, raw_result, ready,
    supports, supports_topic, validate_capabilities, validate_document, verify_hash,
};
use crate::rpc::discovery_cache::{discovery_cache_key, shared_discovery_cache};
use crate::rpc::topics::{read_legacy, read_topic, subscription_meta};
use crate::rpc::transport::{ConnState, DropReason, LocalTransport, RecvOutcome, Transport};
use crate::wire::Method;

/// Transport failure JSON-RPC error code (`client.ts` `TRANSPORT`).
pub const TRANSPORT_CODE: i64 = -32300;
/// Engine still starting the requested area (`client.ts` `STARTING`, 254 P2).
pub const STARTING_CODE: i64 = -32003;
/// Standard JSON-RPC Method Not Found error code.
pub const METHOD_NOT_FOUND_CODE: i64 = -32601;
/// Internal / decode error code.
pub const INTERNAL_CODE: i64 = -32603;

/// Reconnect backoff base (500 ms) and cap (10 s), matching `client.ts`.
pub const BACKOFF_BASE_MS: u64 = 500;
pub const BACKOFF_MAX_MS: u64 = 10_000;
/// `starting` (-32003) retry base (250 ms) and cap (2 s), matching `client.ts`.
pub const STARTING_BASE_MS: u64 = 250;
pub const STARTING_MAX_MS: u64 = 2_000;
/// Liveness probe timeout (5 s), matching `client.ts` `PROBE_MS`.
pub const PROBE_MS: u64 = 5_000;

/// Blocking socket read slice so outbound commands and timers interleave promptly.
const IO_POLL_SLICE: Duration = Duration::from_millis(15);
/// Maximum `SubOwner::MainFeed` events coalesced into a single UI `AppHandle::update` batch.
const EVENT_BATCH_MAX: usize = 64;
/// Maximum coalescing window before flushing a non-empty `SubOwner::MainFeed` event batch.
const EVENT_BATCH_WINDOW: Duration = Duration::from_millis(8);
const DEFAULT_CLIENT_TAG: &str = "rune";
const MAX_DIAGNOSTICS: u32 = 3;

/// Pending reconnect backoff state (`client.ts` `Retry`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Retry {
    /// Epoch ms when the pending redial fires (`None` when none is pending).
    pub at_ms: Option<u64>,
    /// Redials attempted since the last open connection.
    pub attempt: u32,
}

/// A JSON-RPC error object, or a transport failure (`code == -32300`).
#[derive(Clone, Debug)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            code,
            message: message.into(),
            data,
        }
    }

    pub fn transport(message: impl Into<String>) -> Self {
        Self::new(TRANSPORT_CODE, message, None)
    }

    pub fn unsupported(capability: &str) -> Self {
        Self::new(
            METHOD_NOT_FOUND_CODE,
            format!("This engine does not support {capability}"),
            None,
        )
    }

    pub fn decode(message: impl Into<String>) -> Self {
        Self::new(INTERNAL_CODE, message, None)
    }

    pub fn is_transport(&self) -> bool {
        self.code == TRANSPORT_CODE
    }

    pub fn is_starting(&self) -> bool {
        self.code == STARTING_CODE
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RPC error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for RpcError {}

pub fn is_transport_error(err: &RpcError) -> bool {
    err.code == TRANSPORT_CODE
}

pub fn is_starting(err: &RpcError) -> bool {
    err.code == STARTING_CODE
}

/// Delay before retrying a `starting` (-32003) reply: 250 ms doubling to 2 s.
pub fn starting_delay(attempt: u32) -> Duration {
    let shift = attempt.min(10);
    let ms = STARTING_BASE_MS
        .saturating_mul(1u64 << shift)
        .min(STARTING_MAX_MS);
    Duration::from_millis(ms)
}

/// Redial delay after `attempt` failed sockets in a row: 500 ms doubling to 10 s.
pub fn backoff(attempt: u32) -> Duration {
    let shift = attempt.min(10);
    let ms = BACKOFF_BASE_MS
        .saturating_mul(1u64 << shift)
        .min(BACKOFF_MAX_MS);
    Duration::from_millis(ms)
}

/// Subscription id returned by jsonrpsee (integer or string).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SubId {
    U64(u64),
    I64(i64),
    Str(String),
}

impl SubId {
    pub fn from_json(v: &Value) -> Option<Self> {
        if let Some(s) = v.as_str() {
            Some(Self::Str(s.to_owned()))
        } else if let Some(u) = v.as_u64() {
            Some(Self::U64(u))
        } else {
            v.as_i64().map(Self::I64)
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            SubId::U64(u) => Value::from(*u),
            SubId::I64(i) => Value::from(*i),
            SubId::Str(s) => Value::from(s.clone()),
        }
    }
}

impl fmt::Display for SubId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SubId::U64(u) => write!(f, "{u}"),
            SubId::I64(i) => write!(f, "{i}"),
            SubId::Str(s) => f.write_str(s),
        }
    }
}

/// Serialize a positional [`Method::Params`] tuple into a JSON array.
/// Unit `()` serializes to `null` in `serde_json`, which we normalize to `[]` for jsonrpsee.
pub fn encode_params<P: Serialize>(params: &P) -> Result<Value, RpcError> {
    let val = serde_json::to_value(params)
        .map_err(|e| RpcError::decode(format!("failed to serialize RPC params: {e}")))?;
    Ok(match val {
        Value::Null => Value::Array(Vec::new()),
        other => other,
    })
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

type UiApplyCb = Box<dyn FnOnce(&mut State, &mut Tx) + Send + 'static>;
type WorkerFinishCb = Box<dyn FnOnce(Result<Value, RpcError>) -> UiApplyCb + Send + 'static>;
type StreamItemCb = Arc<dyn Fn(&mut State, Value, &mut Tx) + Send + Sync + 'static>;

enum Cmd {
    Call {
        method: String,
        params: Value,
        finish: Option<WorkerFinishCb>,
    },
    DeliverLocal(UiApplyCb),
    FocusSession(Option<String>),
    SubscribeStream {
        handle_id: u64,
        method: String,
        params: Value,
        unsubscribe: String,
        on_item: StreamItemCb,
    },
    UnsubscribeStream {
        handle_id: u64,
    },
    RetryNow,
    Probe(DropReason),
    Foreground,
    UpdateLocalEndpoint {
        url: String,
        token: String,
    },
    Close,
}

#[derive(Clone, Debug)]
struct RpcSnapshot {
    conn: ConnState,
    discovery: Discovery,
    retry: Retry,
    generation: u64,
    last_rx_ms: Option<u64>,
}

impl Default for RpcSnapshot {
    fn default() -> Self {
        Self {
            conn: ConnState::Closed,
            discovery: disconnected(),
            retry: Retry::default(),
            generation: 0,
            last_rx_ms: None,
        }
    }
}

struct SenderState {
    tx: Option<Sender<Cmd>>,
    pre_start_queue: Vec<Cmd>,
    next_stream_handle: u64,
    closed: bool,
}

struct RpcInner {
    sender: Mutex<SenderState>,
    snapshot: Arc<RwLock<RpcSnapshot>>,
}

impl Drop for RpcInner {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.sender.lock()
            && let Some(tx) = guard.tx.take()
        {
            let _ = tx.send(Cmd::Close);
        }
    }
}

/// Cheap `Clone` handle to the background JSON-RPC 2.0 WebSocket client (`CONTRACT.md`).
///
/// Construct via [`Rpc::default`] (for `State::default()` and headless scenes) and attach
/// to the running app inside `App::on_ready` with [`Rpc::start`], or construct and connect
/// directly with [`Rpc::connect`].
#[derive(Clone)]
pub struct Rpc {
    inner: Arc<RpcInner>,
}

impl Default for Rpc {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Rpc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let snap = self.snapshot_read();
        f.debug_struct("Rpc")
            .field("conn", &snap.conn)
            .field("generation", &snap.generation)
            .field("discovery_phase", &snap.discovery.phase)
            .finish()
    }
}

impl Rpc {
    /// Create an unstarted `Rpc` handle (no background thread or socket opened yet).
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RpcInner {
                sender: Mutex::new(SenderState {
                    tx: None,
                    pre_start_queue: Vec::new(),
                    next_stream_handle: 1,
                    closed: false,
                }),
                snapshot: Arc::new(RwLock::new(RpcSnapshot::default())),
            }),
        }
    }

    /// Create an `Rpc` handle and immediately start its loopback WebSocket worker thread
    /// targeting `~/.theuth/engine.json` + `~/.theuth/token` (`?client=rune`).
    pub fn connect(handle: AppHandle<State>) -> Self {
        let rpc = Self::new();
        rpc.start(handle);
        rpc
    }

    /// Start the background loopback worker thread for a `Default`-constructed [`Rpc`].
    /// Idempotent if already started. Any commands queued before `start` are drained into
    /// the worker immediately.
    ///
    /// Performs zero filesystem I/O on the calling thread: `LocalTransport::from_env` only stores
    /// configuration and runs `EngineLocation::discover` inside `Worker::run` on `theuth-rpc`.
    pub fn start(&self, handle: AppHandle<State>) {
        self.start_with_transport(
            handle,
            LocalTransport::from_env(Some(DEFAULT_CLIENT_TAG.to_owned())),
            Some(DEFAULT_CLIENT_TAG.to_owned()),
        );
    }

    /// Start the background worker thread with a custom [`Transport`] implementation
    /// (for tests, custom endpoints, or future mesh/relay transports).
    pub fn start_with_transport<T: Transport>(
        &self,
        handle: AppHandle<State>,
        transport: T,
        source: Option<String>,
    ) {
        let mut guard = match self.inner.sender.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.tx.is_some() || guard.closed {
            return;
        }
        let (tx, rx) = mpsc::channel::<Cmd>();
        for queued in guard.pre_start_queue.drain(..) {
            let _ = tx.send(queued);
        }
        guard.tx = Some(tx);
        drop(guard);

        let snapshot = self.inner.snapshot.clone();
        let _ = thread::Builder::new()
            .name("theuth-rpc".into())
            .spawn(move || {
                let mut worker = Worker::new(transport, handle, snapshot, source);
                worker.run(rx);
            });
    }

    /// Typed RPC call (`CONTRACT.md`).
    ///
    /// JSON deserialization (`serde_json::from_value::<M::Result>`) runs on the `theuth-rpc`
    /// worker thread; `done` executes on the Rune UI thread via `AppHandle::update`.
    pub fn call<M: Method>(
        &self,
        params: M::Params,
        done: impl FnOnce(&mut State, Result<M::Result, RpcError>, &mut Tx) + Send + 'static,
    )
    where
        M::Result: Send + 'static,
    {
        self.call_map::<M, M::Result>(params, std::convert::identity, done);
    }

    /// Typed RPC call whose `map` closure runs on the `theuth-rpc` worker thread immediately
    /// after deserializing `M::Result`, delivering the precomputed `R` to `done` on the UI thread.
    pub fn call_map<M, R>(
        &self,
        params: M::Params,
        map: impl FnOnce(M::Result) -> R + Send + 'static,
        done: impl FnOnce(&mut State, Result<R, RpcError>, &mut Tx) + Send + 'static,
    )
    where
        M: Method,
        R: Send + 'static,
    {
        let encoded = match encode_params(&params) {
            Ok(v) => v,
            Err(err) => {
                self.send_cmd(Cmd::DeliverLocal(Box::new(move |s, tx| {
                    done(s, Err(err), tx);
                })));
                return;
            }
        };
        let finish: WorkerFinishCb = Box::new(move |res| {
            let mapped = res.and_then(|val| {
                serde_json::from_value::<M::Result>(val)
                    .map_err(|e| {
                        RpcError::decode(format!("failed to decode {} result: {e}", M::NAME))
                    })
                    .map(map)
            });
            Box::new(move |s, tx| done(s, mapped, tx))
        });
        self.send_cmd(Cmd::Call {
            method: M::NAME.to_owned(),
            params: encoded,
            finish: Some(finish),
        });
    }

    /// Fire-and-forget typed RPC call (`CONTRACT.md`). Result is ignored, still routed by id.
    pub fn fire<M: Method>(&self, params: M::Params) {
        if let Ok(encoded) = encode_params(&params) {
            self.fire_raw(M::NAME, encoded);
        }
    }

    /// Focus a session for delta-class events (`TextDelta`, `ReasoningDelta`,
    /// `ToolCallProgress`, `VisionProgress`) and ensure event subscriptions are active.
    /// Re-sent automatically on every reconnect (`CONTRACT.md`).
    pub fn focus_session(&self, session: Option<String>) {
        self.send_cmd(Cmd::FocusSession(session));
    }

    /// Untyped RPC call escape hatch.
    pub fn call_raw(
        &self,
        method: impl Into<String>,
        params: Value,
        done: impl FnOnce(&mut State, Result<Value, RpcError>, &mut Tx) + Send + 'static,
    ) {
        let finish: WorkerFinishCb =
            Box::new(move |res| Box::new(move |s, tx| done(s, res, tx)));
        self.send_cmd(Cmd::Call {
            method: method.into(),
            params,
            finish: Some(finish),
        });
    }

    /// Untyped fire-and-forget RPC call.
    pub fn fire_raw(&self, method: impl Into<String>, params: Value) {
        self.send_cmd(Cmd::Call {
            method: method.into(),
            params,
            finish: None,
        });
    }

    /// Subscribe to a direct stream (`subscribe_pty`, `doc_subscribe`, etc.).
    /// Automatically re-issued on every reconnect until [`Self::unsubscribe_stream`] is called.
    pub fn subscribe_stream(
        &self,
        method: impl Into<String>,
        params: Value,
        unsubscribe: impl Into<String>,
        on_item: impl Fn(&mut State, Value, &mut Tx) + Send + Sync + 'static,
    ) -> u64 {
        let handle_id = {
            let mut guard = match self.inner.sender.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            let id = guard.next_stream_handle;
            guard.next_stream_handle += 1;
            id
        };
        self.send_cmd(Cmd::SubscribeStream {
            handle_id,
            method: method.into(),
            params,
            unsubscribe: unsubscribe.into(),
            on_item: Arc::new(on_item),
        });
        handle_id
    }

    /// Unsubscribe a previously registered direct stream.
    pub fn unsubscribe_stream(&self, handle_id: u64) {
        self.send_cmd(Cmd::UnsubscribeStream { handle_id });
    }

    /// Skip the pending reconnect backoff and dial immediately (`client.ts` `retryNow`).
    pub fn retry_now(&self) {
        self.send_cmd(Cmd::RetryNow);
    }

    /// Probe an open socket with `ping`; resets after [`PROBE_MS`] if no inbound frame arrives.
    pub fn probe(&self, why: DropReason) {
        self.send_cmd(Cmd::Probe(why));
    }

    /// Notify the client that the app returned to the foreground (`client.ts` `#foreground`).
    pub fn on_foreground(&self) {
        self.send_cmd(Cmd::Foreground);
    }

    /// Update the loopback endpoint URL/token live (`client.ts` `updateLocalEndpoint`).
    pub fn update_local_endpoint(&self, url: impl Into<String>, token: impl Into<String>) {
        self.send_cmd(Cmd::UpdateLocalEndpoint {
            url: url.into(),
            token: token.into(),
        });
    }

    /// Permanently close the client: no further reconnects, pending calls fail.
    pub fn close(&self) {
        let mut guard = match self.inner.sender.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.closed = true;
        guard.pre_start_queue.clear();
        if let Some(tx) = guard.tx.take() {
            let _ = tx.send(Cmd::Close);
        }
    }

    /// Snapshot of current connection state.
    pub fn conn_state(&self) -> ConnState {
        self.snapshot_read().conn
    }

    /// Snapshot of current OpenRPC discovery state.
    pub fn discovery(&self) -> Discovery {
        self.snapshot_read().discovery.clone()
    }

    /// Capability check against the current discovery state (`rpc/capabilities.tsx`).
    pub fn supports(&self, required: &Requirements<'_>) -> bool {
        let snap = self.snapshot_read();
        is_supported(&snap.discovery, required)
    }

    /// Query capability check (`rpc/capabilities.tsx` `useQuerySupport`).
    pub fn supports_query(&self, methods: &[&str]) -> bool {
        let snap = self.snapshot_read();
        is_query_supported(&snap.discovery, methods)
    }

    /// Snapshot of the current reconnect backoff deadline and attempt count.
    pub fn retry(&self) -> Retry {
        self.snapshot_read().retry
    }

    /// Monotonic connection generation counter.
    pub fn generation(&self) -> u64 {
        self.snapshot_read().generation
    }

    /// Epoch ms of the last inbound WebSocket frame (`None` before first frame).
    pub fn last_rx_ms(&self) -> Option<u64> {
        self.snapshot_read().last_rx_ms
    }

    fn snapshot_read(&self) -> std::sync::RwLockReadGuard<'_, RpcSnapshot> {
        match self.inner.snapshot.read() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn send_cmd(&self, cmd: Cmd) {
        let mut guard = match self.inner.sender.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.closed {
            return;
        }
        if let Some(tx) = &guard.tx {
            let _ = tx.send(cmd);
        } else {
            guard.pre_start_queue.push(cmd);
        }
    }
}

// ---------------------------------------------------------------------------
// Background worker state machine
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubOwner {
    MainFeed,
    Custom(u64),
}

enum PendingKind {
    User {
        params: Value,
        finish: Option<WorkerFinishCb>,
        starting_attempt: u32,
    },
    Capabilities,
    Discover {
        caps: Capabilities,
        cache_key: String,
    },
    Subscribe {
        owner: SubOwner,
    },
    InternalFire,
}

struct PendingReq {
    method: String,
    generation: u64,
    raw: bool,
    kind: PendingKind,
}

struct QueuedCall {
    method: String,
    params: Value,
    finish: Option<WorkerFinishCb>,
}

struct StartingRetry {
    due: Instant,
    generation: u64,
    attempt: u32,
    method: String,
    params: Value,
    finish: Option<WorkerFinishCb>,
}

struct TrackedSub {
    method: String,
    unsubscribe: String,
    notification: String,
    params: Value,
    sub_id: Option<SubId>,
    issued_generation: u64,
    on_item: Option<StreamItemCb>,
}

struct Worker<T: Transport> {
    transport: T,
    handle: AppHandle<State>,
    snapshot: Arc<RwLock<RpcSnapshot>>,
    source: Option<String>,
    conn_state: ConnState,
    closed: bool,
    ever_opened: bool,
    generation: u64,
    next_id: u64,
    pending: HashMap<u64, PendingReq>,
    barrier_queue: Vec<QueuedCall>,
    starting_retries: Vec<StartingRetry>,
    focused_session: Option<String>,
    main_feed: TrackedSub,
    custom_subs: HashMap<u64, TrackedSub>,
    by_sub_id: HashMap<SubId, SubOwner>,
    discovery: Discovery,
    attempt: u32,
    retry: Retry,
    reconnect_at: Option<Instant>,
    probe_state: Option<(Instant, Instant, DropReason)>,
    last_rx_instant: Option<Instant>,
    last_rx_ms: Option<u64>,
    drop_info: Option<(Instant, DropReason)>,
    resetting: Option<DropReason>,
    diagnostics: u32,
    event_batch: Vec<crate::wire::Event>,
    event_batch_since: Option<Instant>,
}

impl<T: Transport> Worker<T> {
    fn new(
        transport: T,
        handle: AppHandle<State>,
        snapshot: Arc<RwLock<RpcSnapshot>>,
        source: Option<String>,
    ) -> Self {
        let main_feed = TrackedSub {
            method: "subscribe_events".to_owned(),
            unsubscribe: "unsubscribe_events".to_owned(),
            notification: "subscribe_events".to_owned(),
            params: json!([null, null]),
            sub_id: None,
            issued_generation: 0,
            on_item: None,
        };
        Self {
            transport,
            handle,
            snapshot,
            source,
            conn_state: ConnState::Closed,
            closed: false,
            ever_opened: false,
            generation: 0,
            next_id: 1,
            pending: HashMap::new(),
            barrier_queue: Vec::new(),
            starting_retries: Vec::new(),
            focused_session: None,
            main_feed,
            custom_subs: HashMap::new(),
            by_sub_id: HashMap::new(),
            discovery: disconnected(),
            attempt: 0,
            retry: Retry::default(),
            reconnect_at: None,
            probe_state: None,
            last_rx_instant: None,
            last_rx_ms: None,
            drop_info: None,
            resetting: None,
            diagnostics: 0,
            event_batch: Vec::new(),
            event_batch_since: None,
        }
    }

    fn run(&mut self, rx: Receiver<Cmd>) {
        // Initial dial.
        self.dial();

        while !self.closed {
            // 1. Drain any pending UI commands before blocking on I/O.
            while let Ok(cmd) = rx.try_recv() {
                self.handle_cmd(cmd);
                if self.closed {
                    self.flush_event_batch();
                    return;
                }
            }

            // 2. Service timers (event batch window, probe timeout, starting retries, reconnect backoff).
            let now = Instant::now();
            self.tick_timers(now);
            if self.closed {
                self.flush_event_batch();
                return;
            }

            // 3. Drive I/O or sleep cleanly waiting for next command / timer.
            match self.conn_state {
                ConnState::Open => {
                    let slice = self.next_io_slice(now);
                    match self.transport.recv(slice) {
                        RecvOutcome::Text(text) => self.receive_frame(&text),
                        RecvOutcome::Timeout => self.flush_event_batch(),
                        RecvOutcome::Closed(why) => {
                            self.flush_event_batch();
                            self.on_transport_lost(why);
                        }
                    }
                }
                ConnState::Reconnecting | ConnState::Connecting => {
                    self.flush_event_batch();
                    let wait = self
                        .reconnect_at
                        .map(|at| at.saturating_duration_since(Instant::now()))
                        .unwrap_or(Duration::from_millis(50));
                    match rx.recv_timeout(wait) {
                        Ok(cmd) => self.handle_cmd(cmd),
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => {
                            self.shutdown();
                            return;
                        }
                    }
                }
                ConnState::Closed => {
                    self.flush_event_batch();
                    return;
                }
            }
        }
        self.flush_event_batch();
    }

    fn next_io_slice(&self, now: Instant) -> Duration {
        let mut slice = if self.event_batch.is_empty() {
            IO_POLL_SLICE
        } else {
            EVENT_BATCH_WINDOW
        };
        if let Some((_, deadline, _)) = &self.probe_state {
            slice = slice.min(deadline.saturating_duration_since(now));
        }
        for r in &self.starting_retries {
            slice = slice.min(r.due.saturating_duration_since(now));
        }
        slice.max(Duration::from_millis(1))
    }

    fn tick_timers(&mut self, now: Instant) {
        // Flush any buffered MainFeed events once the coalescing window elapses.
        if !self.event_batch.is_empty()
            && self
                .event_batch_since
                .is_some_and(|since| now.saturating_duration_since(since) >= EVENT_BATCH_WINDOW)
        {
            self.flush_event_batch();
        }

        // Probe timeout check.
        if let Some((started, deadline, ref why)) = self.probe_state
            && now >= deadline
        {
            let why = why.clone();
            self.probe_state = None;
            let heard_since = self.last_rx_instant.is_some_and(|rx| rx >= started);
            if !heard_since && self.conn_state == ConnState::Open {
                self.reset_socket(why);
            }
        }

        // Starting (-32003) retries on the same generation.
        if !self.starting_retries.is_empty() {
            let mut due_now = Vec::new();
            let mut i = 0;
            while i < self.starting_retries.len() {
                if self.starting_retries[i].due <= now {
                    due_now.push(self.starting_retries.swap_remove(i));
                } else {
                    i += 1;
                }
            }
            for item in due_now {
                if item.generation != self.generation || self.conn_state != ConnState::Open {
                    self.deliver_done(item.finish, Err(RpcError::transport("connection changed")));
                    continue;
                }
                self.send_user_request(item.method, item.params, item.finish, item.attempt);
            }
        }

        // Scheduled reconnect dial.
        if let Some(at) = self.reconnect_at
            && now >= at
        {
            self.reconnect_at = None;
            self.set_retry(None);
            if !self.closed {
                self.dial();
            }
        }
    }

    fn handle_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Call {
                method,
                params,
                finish,
            } => self.handle_user_call(method, params, finish),
            Cmd::DeliverLocal(f) => {
                self.flush_event_batch();
                self.handle.update(move |s, tx| f(s, tx));
            }
            Cmd::FocusSession(session) => self.handle_focus_session(session),
            Cmd::SubscribeStream {
                handle_id,
                method,
                params,
                unsubscribe,
                on_item,
            } => self.handle_subscribe_stream(handle_id, method, params, unsubscribe, on_item),
            Cmd::UnsubscribeStream { handle_id } => self.handle_unsubscribe_stream(handle_id),
            Cmd::RetryNow => {
                if !self.closed && self.reconnect_at.is_some() {
                    self.reconnect_at = None;
                    self.set_retry(None);
                    self.dial();
                }
            }
            Cmd::Probe(why) => self.start_probe(why),
            Cmd::Foreground => self.handle_foreground(),
            Cmd::UpdateLocalEndpoint { url, token } => {
                self.handle_update_local_endpoint(url, token);
            }
            Cmd::Close => self.shutdown(),
        }
    }

    fn dial(&mut self) {
        if self.closed {
            return;
        }
        self.set_conn_state(ConnState::Connecting);
        match self.transport.connect() {
            Ok(()) => self.on_transport_open(),
            Err(_) => {
                if !self.closed {
                    self.on_transport_lost(DropReason::on_close_unknown());
                }
            }
        }
    }

    fn on_transport_open(&mut self) {
        if self.closed {
            return;
        }
        let was_opened = self.ever_opened;
        self.ever_opened = true;
        self.reconnect_at = None;
        self.attempt = 0;
        self.set_retry(None);

        let generation = self.invalidate("connection changed", false, was_opened);
        let mut next_disc = self.discovery.clone();
        next_disc.phase = DiscoveryPhase::Discovering;
        next_disc.error = None;
        self.set_discovery(next_disc);
        self.set_conn_state(ConnState::Open);

        // Kick off OpenRPC discovery negotiation for this generation.
        self.send_raw_request(
            "rpc.capabilities".to_owned(),
            Value::Array(Vec::new()),
            false,
            PendingKind::Capabilities,
            generation,
        );
    }

    fn on_transport_lost(&mut self, why: DropReason) {
        if self.closed {
            return;
        }
        self.flush_event_batch();
        let was = self.conn_state;
        if self.drop_info.is_none() && (was == ConnState::Open || self.resetting.is_some()) {
            let reason = self.resetting.clone().unwrap_or(why);
            self.drop_info = Some((Instant::now(), reason));
        }
        self.invalidate("connection changed", false, true);
        self.set_conn_state(ConnState::Reconnecting);
        self.schedule_reconnect();
    }

    fn reset_socket(&mut self, why: DropReason) {
        self.resetting = Some(why.clone());
        self.transport.reset();
        self.on_transport_lost(why);
        self.resetting = None;
    }

    fn shutdown(&mut self) {
        if self.closed {
            return;
        }
        self.flush_event_batch();
        self.closed = true;
        self.reconnect_at = None;
        self.probe_state = None;
        self.set_retry(None);
        self.custom_subs.clear();
        self.by_sub_id.clear();
        self.transport.close();
        self.invalidate("closed", true, true);
        self.set_conn_state(ConnState::Closed);
    }

    fn schedule_reconnect(&mut self) {
        if self.closed || self.reconnect_at.is_some() {
            return;
        }
        let delay = backoff(self.attempt);
        self.attempt = self.attempt.saturating_add(1);
        let deadline = Instant::now() + delay;
        self.reconnect_at = Some(deadline);
        self.set_retry(Some(now_epoch_ms().saturating_add(delay.as_millis() as u64)));
    }

    fn invalidate(&mut self, why: &str, reset_discovery: bool, fail_barrier: bool) -> u64 {
        self.generation += 1;
        let generation = self.generation;

        // Fail every in-flight pending call immediately (client.ts: never leave hanging).
        let pending = std::mem::take(&mut self.pending);
        for (_, req) in pending {
            if let PendingKind::User { finish, .. } = req.kind {
                self.deliver_done(finish, Err(RpcError::transport(why)));
            }
        }
        let retries = std::mem::take(&mut self.starting_retries);
        for item in retries {
            self.deliver_done(item.finish, Err(RpcError::transport(why)));
        }
        // Fail barrier-queued calls except across the initial cold-launch Connecting -> Open
        // transition so startup calls queued in App::on_ready wait for discovery and run.
        if fail_barrier {
            let queued = std::mem::take(&mut self.barrier_queue);
            for item in queued {
                self.deliver_done(item.finish, Err(RpcError::transport(why)));
            }
        }

        self.by_sub_id.clear();
        self.main_feed.sub_id = None;
        self.main_feed.issued_generation = 0;
        for sub in self.custom_subs.values_mut() {
            sub.sub_id = None;
            sub.issued_generation = 0;
        }
        self.probe_state = None;
        self.diagnostics = 0;

        if reset_discovery {
            self.set_discovery(disconnected());
        } else {
            // Preserve last-known verified discovery document across transient reconnects.
            self.set_discovery(Discovery {
                phase: DiscoveryPhase::Connecting,
                capabilities: self.discovery.capabilities.clone(),
                document: self.discovery.document.clone(),
                unavailable: self.discovery.unavailable.clone(),
                error: None,
            });
        }
        generation
    }

    fn handle_user_call(
        &mut self,
        method: String,
        params: Value,
        finish: Option<WorkerFinishCb>,
    ) {
        if self.closed {
            self.deliver_done(finish, Err(RpcError::transport("closed")));
            return;
        }
        match self.conn_state {
            ConnState::Open => {
                if self.discovery.phase == DiscoveryPhase::Discovering
                    || self.discovery.phase == DiscoveryPhase::Connecting
                {
                    self.barrier_queue.push(QueuedCall {
                        method,
                        params,
                        finish,
                    });
                } else if self.discovery.phase == DiscoveryPhase::Failed {
                    let msg = self
                        .discovery
                        .error
                        .clone()
                        .unwrap_or_else(|| "Discovery failed".to_owned());
                    self.deliver_done(finish, Err(RpcError::transport(msg)));
                } else {
                    self.dispatch_ready_call(method, params, finish);
                }
            }
            // Queue cold-launch startup calls made in App::on_ready while initial dial completes.
            ConnState::Connecting if !self.ever_opened => {
                self.barrier_queue.push(QueuedCall {
                    method,
                    params,
                    finish,
                });
            }
            ConnState::Connecting | ConnState::Reconnecting | ConnState::Closed => {
                self.deliver_done(finish, Err(RpcError::transport("not connected")));
            }
        }
    }

    fn dispatch_ready_call(
        &mut self,
        method: String,
        params: Value,
        finish: Option<WorkerFinishCb>,
    ) {
        if self.discovery.phase == DiscoveryPhase::Ready {
            let methods = [method.as_str()];
            if !supports(
                &self.discovery,
                &Requirements {
                    methods: &methods,
                    ..Default::default()
                },
            ) {
                self.deliver_done(finish, Err(RpcError::unsupported(&method)));
                return;
            }
        }
        self.send_user_request(method, params, finish, 0);
    }

    fn send_user_request(
        &mut self,
        method: String,
        params: Value,
        finish: Option<WorkerFinishCb>,
        starting_attempt: u32,
    ) {
        let generation = self.generation;
        self.send_raw_request(
            method,
            params.clone(),
            false,
            PendingKind::User {
                params,
                finish,
                starting_attempt,
            },
            generation,
        );
    }

    fn send_raw_request(
        &mut self,
        method: String,
        params: Value,
        raw: bool,
        kind: PendingKind,
        generation: u64,
    ) {
        if self.conn_state != ConnState::Open || generation != self.generation {
            if let PendingKind::User { finish, .. } = kind {
                self.deliver_done(finish, Err(RpcError::transport("not connected")));
            }
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": &method,
            "params": params,
        })
        .to_string();

        self.pending.insert(
            id,
            PendingReq {
                method,
                generation,
                raw,
                kind,
            },
        );
        if let Err(e) = self.transport.send(&frame) {
            if let Some(req) = self.pending.remove(&id)
                && let PendingKind::User { finish, .. } = req.kind
            {
                self.deliver_done(finish, Err(RpcError::transport(e.to_string())));
            }
            self.on_transport_lost(DropReason::on_close_unknown());
        }
    }

    fn handle_focus_session(&mut self, session: Option<String>) {
        self.focused_session = session;
        if self.conn_state == ConnState::Open && ready(&self.discovery) {
            self.send_event_focus();
            self.issue_main_feed();
        }
    }

    fn send_event_focus(&mut self) {
        if self.conn_state != ConnState::Open || !ready(&self.discovery) {
            return;
        }
        let focus_methods = ["set_event_focus"];
        if self.discovery.phase != DiscoveryPhase::Legacy
            && !supports(
                &self.discovery,
                &Requirements {
                    methods: &focus_methods,
                    ..Default::default()
                },
            )
        {
            return;
        }
        let sessions: Vec<String> = self.focused_session.iter().cloned().collect();
        let generation = self.generation;
        self.send_raw_request(
            "set_event_focus".to_owned(),
            json!([sessions]),
            false,
            PendingKind::InternalFire,
            generation,
        );
    }

    fn issue_main_feed(&mut self) {
        if !ready(&self.discovery) || self.conn_state != ConnState::Open {
            return;
        }
        let generation = self.generation;
        if self.main_feed.issued_generation == generation {
            return;
        }
        let use_topics = self.discovery.phase == DiscoveryPhase::Ready
            && supports(
                &self.discovery,
                &Requirements {
                    methods: &["subscribe_topics"],
                    ..Default::default()
                },
            );
        let method = if use_topics {
            "subscribe_topics"
        } else {
            "subscribe_events"
        };
        let Some(meta) = subscription_meta(method) else {
            return;
        };
        if self.discovery.phase == DiscoveryPhase::Ready
            && !supports(
                &self.discovery,
                &Requirements {
                    methods: &[method],
                    ..Default::default()
                },
            )
        {
            return;
        }

        self.main_feed.method = meta.subscribe.to_owned();
        self.main_feed.unsubscribe = meta.unsubscribe.to_owned();
        self.main_feed.notification = meta.notification.to_owned();
        self.main_feed.issued_generation = generation;

        let params = if use_topics {
            json!([null, null, null])
        } else {
            json!([null, null])
        };
        self.send_raw_request(
            self.main_feed.method.clone(),
            params,
            false,
            PendingKind::Subscribe {
                owner: SubOwner::MainFeed,
            },
            generation,
        );
    }

    fn handle_subscribe_stream(
        &mut self,
        handle_id: u64,
        method: String,
        params: Value,
        unsubscribe: String,
        on_item: StreamItemCb,
    ) {
        let Some(meta) = subscription_meta(&method) else {
            return;
        };
        if meta.unsubscribe != unsubscribe {
            return;
        }
        let sub = TrackedSub {
            method: meta.subscribe.to_owned(),
            unsubscribe: meta.unsubscribe.to_owned(),
            notification: meta.notification.to_owned(),
            params,
            sub_id: None,
            issued_generation: 0,
            on_item: Some(on_item),
        };
        self.custom_subs.insert(handle_id, sub);
        if ready(&self.discovery) && self.conn_state == ConnState::Open {
            self.issue_custom_sub(handle_id);
        }
    }

    fn issue_custom_sub(&mut self, handle_id: u64) {
        let generation = self.generation;
        let (method, params) = match self.custom_subs.get_mut(&handle_id) {
            Some(sub) if sub.issued_generation != generation => {
                if self.discovery.phase == DiscoveryPhase::Ready
                    && !supports(
                        &self.discovery,
                        &Requirements {
                            methods: &[sub.method.as_str()],
                            ..Default::default()
                        },
                    )
                {
                    return;
                }
                sub.issued_generation = generation;
                (sub.method.clone(), sub.params.clone())
            }
            _ => return,
        };
        self.send_raw_request(
            method,
            params,
            false,
            PendingKind::Subscribe {
                owner: SubOwner::Custom(handle_id),
            },
            generation,
        );
    }

    fn handle_unsubscribe_stream(&mut self, handle_id: u64) {
        let Some(sub) = self.custom_subs.remove(&handle_id) else {
            return;
        };
        if let Some(sub_id) = sub.sub_id {
            self.by_sub_id.remove(&sub_id);
            if self.conn_state == ConnState::Open && sub.issued_generation == self.generation {
                let generation = self.generation;
                self.send_raw_request(
                    sub.unsubscribe,
                    Value::Array(vec![sub_id.to_json()]),
                    false,
                    PendingKind::InternalFire,
                    generation,
                );
            }
        }
    }

    fn start_probe(&mut self, why: DropReason) {
        if self.conn_state != ConnState::Open || self.probe_state.is_some() {
            return;
        }
        let started = Instant::now();
        let deadline = started + Duration::from_millis(PROBE_MS);
        self.probe_state = Some((started, deadline, why));
        let generation = self.generation;
        self.send_raw_request(
            "ping".to_owned(),
            Value::Array(Vec::new()),
            false,
            PendingKind::InternalFire,
            generation,
        );
    }

    fn handle_foreground(&mut self) {
        if self.closed {
            return;
        }
        if matches!(
            self.conn_state,
            ConnState::Reconnecting | ConnState::Connecting
        ) {
            self.reset_socket(DropReason::ForegroundReset);
            self.reconnect_at = None;
            self.attempt = 0;
            self.set_retry(None);
            self.dial();
        } else if !self.transport.loopback() {
            self.start_probe(DropReason::ProbeTimeout);
        }
    }

    fn handle_update_local_endpoint(&mut self, url: String, token: String) {
        if self.closed {
            return;
        }
        let changed = self.transport.set_endpoint(url, token);
        if matches!(
            self.conn_state,
            ConnState::Reconnecting | ConnState::Connecting
        ) || (changed && self.conn_state == ConnState::Open)
        {
            self.reset_socket(DropReason::ForegroundReset);
            self.reconnect_at = None;
            self.attempt = 0;
            self.set_retry(None);
            self.dial();
        } else if self.conn_state == ConnState::Open {
            self.start_probe(DropReason::ProbeTimeout);
        }
    }

    fn on_discovery_ready(&mut self, generation: u64, discovery: Discovery) {
        if generation != self.generation {
            return;
        }
        self.set_discovery(discovery);

        // 1. Re-send event focus FIRST so focus-gated deltas flow immediately.
        self.send_event_focus();
        // 2. Issue/re-issue main event subscription and custom streams.
        self.issue_main_feed();
        let custom_ids: Vec<u64> = self.custom_subs.keys().copied().collect();
        for id in custom_ids {
            self.issue_custom_sub(id);
        }
        // 3. Flush any calls queued behind the discovery barrier.
        let queued = std::mem::take(&mut self.barrier_queue);
        for item in queued {
            self.dispatch_ready_call(item.method, item.params, item.finish);
        }
        // 4. Report prior drop once via client_log.
        self.report_drop();
    }

    fn fail_discovery(&mut self, err: impl fmt::Display, capabilities: Option<Capabilities>) {
        let message = format!(
            "Discovery failed: {err}. Reconnect or update this app/engine."
        );
        self.set_discovery(Discovery {
            phase: DiscoveryPhase::Failed,
            capabilities,
            document: None,
            unavailable: self.discovery.unavailable.clone(),
            error: Some(message.clone()),
        });
        let queued = std::mem::take(&mut self.barrier_queue);
        for item in queued {
            self.deliver_done(item.finish, Err(RpcError::transport(message.clone())));
        }
    }

    fn report_drop(&mut self) {
        let Some((dropped_at, why)) = self.drop_info.take() else {
            return;
        };
        let Some(source) = self.source.clone() else {
            return;
        };
        let elapsed_ms = dropped_at.elapsed().as_millis();
        let msg = format!("reconnected after {elapsed_ms} ms: {why}");
        self.dispatch_ready_call("client_log".to_owned(), json!(["warn", source, msg]), None);
    }

    fn note_malformed(&mut self) {
        if self.diagnostics < MAX_DIAGNOSTICS {
            self.diagnostics += 1;
            eprintln!("[rpc] ignored malformed routing item");
        }
    }

    fn on_corrupt(&mut self) {
        self.note_malformed();
        if self.discovery.phase == DiscoveryPhase::Discovering {
            let generation = self.generation;
            self.fail_discovery("Malformed discovery framing", None);
            if generation == self.generation {
                let pending = std::mem::take(&mut self.pending);
                for (_, req) in pending {
                    if let PendingKind::User { finish, .. } = req.kind {
                        self.deliver_done(
                            finish,
                            Err(RpcError::transport("malformed discovery framing")),
                        );
                    }
                }
            }
        }
    }

    fn receive_frame(&mut self, text: &str) {
        let now_inst = Instant::now();
        let now_ms = now_epoch_ms();
        self.last_rx_instant = Some(now_inst);
        self.last_rx_ms = Some(now_ms);
        if let Ok(mut snap) = self.snapshot.write() {
            snap.last_rx_ms = Some(now_ms);
        }

        let Ok(mut frame) = serde_json::from_str::<Value>(text) else {
            self.on_corrupt();
            return;
        };
        let Some(obj) = frame.as_object_mut() else {
            self.on_corrupt();
            return;
        };
        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            self.on_corrupt();
            return;
        }

        // Notification?
        if obj.contains_key("method") {
            // Unsolicited server request (`id` present) is never a reply or notification.
            if obj.contains_key("id") {
                return;
            }
            let Some(method) = obj.get("method").and_then(Value::as_str) else {
                self.note_malformed();
                return;
            };
            let Some(params) = obj.get("params").and_then(Value::as_object) else {
                self.note_malformed();
                return;
            };
            let Some(sub_id) = params.get("subscription").and_then(SubId::from_json) else {
                self.note_malformed();
                return;
            };
            let Some(&owner) = self.by_sub_id.get(&sub_id) else {
                return;
            };
            let Some(result) = params.get("result") else {
                self.note_malformed();
                return;
            };

            match owner {
                SubOwner::MainFeed => {
                    if method != self.main_feed.notification {
                        return;
                    }
                    let mut malformed_hit = false;
                    let mut on_malformed = || {
                        malformed_hit = true;
                    };
                    let topic_event = if self.main_feed.method == "subscribe_topics" {
                        let known = self.discovery.document.as_deref().map(|d| d.topics());
                        read_topic(result, known, &mut on_malformed)
                    } else {
                        read_legacy(result, &mut on_malformed)
                    };
                    if malformed_hit {
                        self.note_malformed();
                    }
                    if let Some(ev) = topic_event {
                        let allowed = self.discovery.phase == DiscoveryPhase::Legacy
                            || supports_topic(&self.discovery, &ev.key);
                        if allowed
                            && let Ok(wire_ev) =
                                serde_json::from_value::<crate::wire::Event>(ev.event)
                        {
                            if self.event_batch.is_empty() {
                                self.event_batch_since = Some(now_inst);
                            }
                            self.event_batch.push(wire_ev);
                            let window_elapsed = self.event_batch_since.is_some_and(|since| {
                                now_inst.saturating_duration_since(since) >= EVENT_BATCH_WINDOW
                            });
                            if self.event_batch.len() >= EVENT_BATCH_MAX || window_elapsed {
                                self.flush_event_batch();
                            }
                        }
                    }
                }
                SubOwner::Custom(handle_id) => {
                    let cb = self
                        .custom_subs
                        .get(&handle_id)
                        .filter(|sub| sub.notification == method)
                        .and_then(|sub| sub.on_item.as_ref().map(Arc::clone));
                    if let Some(cb) = cb {
                        let item = result.clone();
                        self.flush_event_batch();
                        self.handle.update(move |s, tx| cb(s, item, tx));
                    }
                }
            }
            return;
        }

        // Response frame.
        let Some(id) = obj.get("id").and_then(Value::as_u64) else {
            return;
        };
        let Some(req) = self.pending.remove(&id) else {
            return;
        };

        let has_error = obj.get("error").is_some_and(|e| !e.is_null());
        let has_result = obj.contains_key("result");
        if has_error && has_result {
            self.finish_pending_err(req, RpcError::decode("Ambiguous JSON-RPC result/error"));
            return;
        }

        if has_error {
            let err_obj = obj.get("error").and_then(Value::as_object);
            let parsed_err = match err_obj {
                Some(e) => match (
                    e.get("code").and_then(Value::as_i64),
                    e.get("message").and_then(Value::as_str),
                ) {
                    (Some(code), Some(msg)) => {
                        RpcError::new(code, msg, e.get("data").cloned())
                    }
                    _ => RpcError::decode("Malformed JSON-RPC error"),
                },
                None => RpcError::decode("Malformed JSON-RPC error"),
            };

            // Track unadvertised -32601 methods as unavailable without poisoning advertised ones.
            if parsed_err.code == METHOD_NOT_FOUND_CODE
                && self.discovery.phase == DiscoveryPhase::Ready
                && self
                    .discovery
                    .document
                    .as_deref()
                    .is_some_and(|doc| !doc.has_method(&req.method))
            {
                let mut next = self.discovery.clone();
                next.unavailable.insert(req.method.clone());
                self.set_discovery(next);
            }

            self.finish_pending_err(req, parsed_err);
            return;
        }

        if !has_result {
            self.finish_pending_err(req, RpcError::decode("Missing JSON-RPC result"));
            return;
        }

        let result_val = obj.remove("result").unwrap_or(Value::Null);
        let raw_slice = if req.raw {
            match raw_result(text) {
                Ok(s) => Some(s),
                Err(e) => {
                    self.finish_pending_err(req, RpcError::decode(e));
                    return;
                }
            }
        } else {
            None
        };

        self.finish_pending_ok(req, result_val, raw_slice);
    }

    fn finish_pending_ok(
        &mut self,
        req: PendingReq,
        result: Value,
        raw_slice: Option<String>,
    ) {
        if req.generation != self.generation {
            if let PendingKind::User { finish, .. } = req.kind {
                self.deliver_done(finish, Err(RpcError::transport("connection changed")));
            }
            return;
        }

        match req.kind {
            PendingKind::User { finish, .. } => {
                self.deliver_done(finish, Ok(result));
            }
            PendingKind::InternalFire => {}
            PendingKind::Subscribe { owner } => {
                let Some(sub_id) = SubId::from_json(&result) else {
                    return;
                };
                match owner {
                    SubOwner::MainFeed => {
                        self.main_feed.sub_id = Some(sub_id.clone());
                        self.by_sub_id.insert(sub_id, SubOwner::MainFeed);
                    }
                    SubOwner::Custom(handle_id) => {
                        if let Some(sub) = self.custom_subs.get_mut(&handle_id) {
                            sub.sub_id = Some(sub_id.clone());
                            self.by_sub_id.insert(sub_id, SubOwner::Custom(handle_id));
                        } else {
                            // Unsubscribed while in flight: cancel on server.
                            let unsub = subscription_meta(&req.method)
                                .map(|m| m.unsubscribe.to_owned())
                                .unwrap_or_default();
                            if !unsub.is_empty() {
                                let generation = self.generation;
                                self.send_raw_request(
                                    unsub,
                                    Value::Array(vec![sub_id.to_json()]),
                                    false,
                                    PendingKind::InternalFire,
                                    generation,
                                );
                            }
                        }
                    }
                }
            }
            PendingKind::Capabilities => {
                self.handle_capabilities_reply(req.generation, result);
            }
            PendingKind::Discover { caps, cache_key } => {
                self.handle_discover_reply(req.generation, caps, cache_key, raw_slice);
            }
        }
    }

    fn finish_pending_err(&mut self, req: PendingReq, err: RpcError) {
        match req.kind {
            PendingKind::User {
                params,
                finish,
                starting_attempt,
            } => {
                // 254 P2: retry `starting` (-32003) on the same live generation.
                if err.is_starting()
                    && req.generation == self.generation
                    && self.conn_state == ConnState::Open
                {
                    let delay = starting_delay(starting_attempt);
                    self.starting_retries.push(StartingRetry {
                        due: Instant::now() + delay,
                        generation: req.generation,
                        attempt: starting_attempt.saturating_add(1),
                        method: req.method,
                        params,
                        finish,
                    });
                    return;
                }
                self.deliver_done(finish, Err(err));
            }
            PendingKind::Capabilities => {
                if req.generation != self.generation
                    || self.discovery.phase != DiscoveryPhase::Discovering
                {
                    return;
                }
                if err.code == METHOD_NOT_FOUND_CODE {
                    self.on_discovery_ready(
                        req.generation,
                        Discovery {
                            phase: DiscoveryPhase::Legacy,
                            capabilities: None,
                            document: None,
                            unavailable: HashSet::new(),
                            error: None,
                        },
                    );
                } else {
                    self.fail_discovery(err, None);
                }
            }
            PendingKind::Discover { caps, .. } => {
                if req.generation != self.generation
                    || self.discovery.phase != DiscoveryPhase::Discovering
                {
                    return;
                }
                self.fail_discovery(err, Some(caps));
            }
            PendingKind::Subscribe { .. } | PendingKind::InternalFire => {}
        }
    }

    fn handle_capabilities_reply(&mut self, generation: u64, value: Value) {
        if generation != self.generation || self.discovery.phase != DiscoveryPhase::Discovering {
            return;
        }
        let caps = match validate_capabilities(&value) {
            Ok(c) => c,
            Err(e) => {
                self.fail_discovery(e, None);
                return;
            }
        };
        if caps.protocol_version.major != 1 {
            self.fail_discovery(
                format!("Unsupported wire protocol {}", caps.protocol_version.major),
                Some(caps),
            );
            return;
        }

        let cache_key = discovery_cache_key(&caps);
        let cached = shared_discovery_cache()
            .lock()
            .ok()
            .and_then(|mut c| c.get(&cache_key));

        if let Some(doc) = cached {
            if let Err(e) = check_doc_matches_caps(&doc, &caps) {
                self.fail_discovery(e, Some(caps));
                return;
            }
            self.on_discovery_ready(
                generation,
                Discovery {
                    phase: DiscoveryPhase::Ready,
                    capabilities: Some(caps),
                    document: Some(doc),
                    unavailable: HashSet::new(),
                    error: None,
                },
            );
            return;
        }

        self.send_raw_request(
            "rpc.discover".to_owned(),
            Value::Array(Vec::new()),
            true,
            PendingKind::Discover { caps, cache_key },
            generation,
        );
    }

    fn handle_discover_reply(
        &mut self,
        generation: u64,
        caps: Capabilities,
        cache_key: String,
        raw_slice: Option<String>,
    ) {
        if generation != self.generation || self.discovery.phase != DiscoveryPhase::Discovering {
            return;
        }
        let Some(raw) = raw_slice else {
            self.fail_discovery("Missing raw discovery result", Some(caps));
            return;
        };
        if let Err(e) = verify_hash(&raw, &caps.schema_hash) {
            self.fail_discovery(e, Some(caps));
            return;
        }
        let parsed: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                self.fail_discovery(format!("Invalid discovery JSON: {e}"), Some(caps));
                return;
            }
        };
        let doc = match validate_document(parsed) {
            Ok(d) => d,
            Err(e) => {
                self.fail_discovery(e, Some(caps));
                return;
            }
        };
        if let Err(e) = check_doc_matches_caps(&doc, &caps) {
            self.fail_discovery(e, Some(caps));
            return;
        }
        if let Ok(mut cache) = shared_discovery_cache().lock() {
            cache.set(cache_key, doc.clone());
        }
        self.on_discovery_ready(
            generation,
            Discovery {
                phase: DiscoveryPhase::Ready,
                capabilities: Some(caps),
                document: Some(doc),
                unavailable: HashSet::new(),
                error: None,
            },
        );
    }

    fn flush_event_batch(&mut self) {
        if self.event_batch.is_empty() {
            self.event_batch_since = None;
            return;
        }
        let batch = std::mem::take(&mut self.event_batch);
        self.event_batch_since = None;
        self.handle.update_if(move |s, tx| {
            let is_open_session = |session: &str| {
                let in_main = if !s.panes.leaves.is_empty() {
                    s.panes.leaves.iter().any(|l| l == session)
                } else {
                    matches!(&s.route, crate::app::Route::Session(cur) if cur == session)
                };
                in_main
                    || s.panes.popouts.values().any(|p| {
                        matches!(p, crate::panes::PopoutTarget::Session(sid) if sid == session)
                    })
            };
            let all_bg_only = batch.iter().all(|ev| match ev {
                crate::wire::Event::AgentEvents(ae) => {
                    let sess = match ae {
                        crate::wire::types::AgentEvent::TurnStarted { session, .. }
                        | crate::wire::types::AgentEvent::TextDelta { session, .. }
                        | crate::wire::types::AgentEvent::ReasoningDelta { session, .. }
                        | crate::wire::types::AgentEvent::ReasoningDone { session, .. }
                        | crate::wire::types::AgentEvent::ToolCallPending { session, .. }
                        | crate::wire::types::AgentEvent::ToolCallStarted { session, .. }
                        | crate::wire::types::AgentEvent::ToolCallProgress { session, .. }
                        | crate::wire::types::AgentEvent::ToolCallFinished { session, .. }
                        | crate::wire::types::AgentEvent::TurnFinished { session, .. }
                        | crate::wire::types::AgentEvent::Error { session, .. }
                        | crate::wire::types::AgentEvent::InputQueued { session, .. }
                        | crate::wire::types::AgentEvent::InputInjected { session, .. }
                        | crate::wire::types::AgentEvent::InputWithdrawn { session, .. }
                        | crate::wire::types::AgentEvent::QueueHeld { session, .. }
                        | crate::wire::types::AgentEvent::QueueReleased { session, .. }
                        | crate::wire::types::AgentEvent::InputsParked { session, .. }
                        | crate::wire::types::AgentEvent::MessageDelivered { session, .. }
                        | crate::wire::types::AgentEvent::ModelChanged { session, .. }
                        | crate::wire::types::AgentEvent::HarnessModelChanged { session, .. }
                        | crate::wire::types::AgentEvent::HarnessCommandsChanged {
                            session, ..
                        }
                        | crate::wire::types::AgentEvent::HarnessHook { session, .. }
                        | crate::wire::types::AgentEvent::EffortChanged { session, .. }
                        | crate::wire::types::AgentEvent::Compacting { session, .. }
                        | crate::wire::types::AgentEvent::Compacted { session, .. }
                        | crate::wire::types::AgentEvent::Harvesting { session, .. }
                        | crate::wire::types::AgentEvent::Harvested { session, .. }
                        | crate::wire::types::AgentEvent::SkillsChanged { session, .. }
                        | crate::wire::types::AgentEvent::Suggestions { session, .. }
                        | crate::wire::types::AgentEvent::ContextChanged { session, .. }
                        | crate::wire::types::AgentEvent::TodoChanged { session, .. }
                        | crate::wire::types::AgentEvent::VisionProgress { session, .. }
                        | crate::wire::types::AgentEvent::StatusChanged { session, .. }
                        | crate::wire::types::AgentEvent::ModelUsageChanged { session, .. }
                        | crate::wire::types::AgentEvent::ContextUsed { session, .. } => {
                            Some(session.as_str())
                        }
                        _ => None,
                    };
                    sess.is_some_and(|sid| !is_open_session(sid))
                }
                _ => false,
            });
            let rows_v = s.sidebar.store.rows_version;
            let activities_v = s.sidebar.store.activities_version;
            let notice_id = s.status.current_notice.as_ref().map(|n| n.id.clone());
            let blip = s.status.events_blip_until_ms;
            let now_ms = crate::composer_meta::money::now_ms();
            let eff_before =
                crate::status::model::live_state(s.conn, s.status.last_rx_ms, now_ms);
            let attn_len = s.sidebar.store.attention.len();

            for ev in batch {
                crate::app::on_event(s, &ev, tx);
            }

            if !all_bg_only {
                true
            } else {
                let now_after = crate::composer_meta::money::now_ms();
                let eff_after =
                    crate::status::model::live_state(s.conn, s.status.last_rx_ms, now_after);
                let activity_visible =
                    s.sidebar.shell.open || s.sidebar.rail.open_popover.is_some();
                s.sidebar.store.rows_version != rows_v
                    || (activity_visible && s.sidebar.store.activities_version != activities_v)
                    || s.status.current_notice.as_ref().map(|n| n.id.as_str())
                        != notice_id.as_deref()
                    || s.status.events_blip_until_ms != blip
                    || eff_after != eff_before
                    || s.sidebar.store.attention.len() != attn_len
            }
        });
    }

    fn deliver_done(&mut self, finish: Option<WorkerFinishCb>, result: Result<Value, RpcError>) {
        if let Some(cb) = finish {
            self.flush_event_batch();
            let ui_apply = cb(result);
            self.handle.update(move |s, tx| ui_apply(s, tx));
        }
    }

    fn set_conn_state(&mut self, next: ConnState) {
        if self.conn_state == next {
            return;
        }
        self.flush_event_batch();
        self.conn_state = next;
        if let Ok(mut snap) = self.snapshot.write() {
            snap.conn = next;
            snap.generation = self.generation;
        }
        self.handle.update_if(move |s, _tx| {
            if s.conn == next {
                false
            } else {
                s.conn = next;
                true
            }
        });
    }

    fn set_discovery(&mut self, next: Discovery) {
        let phase_changed = self.discovery.phase != next.phase
            || self.discovery.document.is_some() != next.document.is_some()
            || self.discovery.error != next.error;
        self.discovery = next.clone();
        if let Ok(mut snap) = self.snapshot.write() {
            snap.discovery = next;
            snap.generation = self.generation;
        }
        if phase_changed {
            self.flush_event_batch();
            // Wake UI once so capability-gated elements re-evaluate `s.rpc.supports(...)`.
            self.handle.update(|_s, _tx| {});
        }
    }

    fn set_retry(&mut self, at_ms: Option<u64>) {
        let next = Retry {
            at_ms,
            attempt: self.attempt,
        };
        if self.retry == next {
            return;
        }
        self.retry = next;
        if let Ok(mut snap) = self.snapshot.write() {
            snap.retry = next;
        }
    }
}

fn check_doc_matches_caps(
    doc: &crate::rpc::discovery::DiscoveryDocument,
    caps: &Capabilities,
) -> Result<(), String> {
    if doc.x_theuth.protocol_version != caps.protocol_version {
        return Err("Capabilities/document protocol mismatch".into());
    }
    let declared = &doc.x_theuth.plugins;
    let advertised = &caps.plugins;
    if declared.len() != advertised.len()
        || declared
            .iter()
            .zip(advertised.iter())
            .any(|(d, a)| d != &a.name)
    {
        return Err("Capabilities/document plugin mismatch".into());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Synchronous blocking RPC client (for CLI `--live-check` without a window)
// ---------------------------------------------------------------------------

/// Synchronous blocking JSON-RPC 2.0 client over [`Transport`], sharing framing and
/// typed [`Method`] dispatch with [`Rpc`] without requiring a Rune `AppHandle`.
pub struct BlockingRpc<T: Transport = LocalTransport> {
    transport: T,
    next_id: u64,
    buffered_notifications: VecDeque<(String, SubId, Value)>,
}

impl BlockingRpc<LocalTransport> {
    /// Connect directly to the local theuth daemon using `~/.theuth/engine.json` + `~/.theuth/token`.
    pub fn connect_local(client_tag: Option<String>) -> Result<Self, RpcError> {
        let transport = LocalTransport::from_env(client_tag);
        Self::connect_with(transport)
    }
}

impl<T: Transport> BlockingRpc<T> {
    pub fn connect_with(mut transport: T) -> Result<Self, RpcError> {
        transport
            .connect()
            .map_err(|e| RpcError::transport(e.to_string()))?;
        Ok(Self {
            transport,
            next_id: 1,
            buffered_notifications: VecDeque::new(),
        })
    }

    /// Execute a typed JSON-RPC 2.0 method and wait for its reply (retrying `-32003` starting).
    pub fn call<M: Method>(&mut self, params: M::Params) -> Result<M::Result, RpcError> {
        let encoded = encode_params(&params)?;
        let val = self.call_raw(M::NAME, encoded, Duration::from_secs(30))?;
        serde_json::from_value::<M::Result>(val)
            .map_err(|e| RpcError::decode(format!("failed to decode {} result: {e}", M::NAME)))
    }

    /// Issue a typed subscription method (e.g. `SubscribeEvents`) and return its [`SubId`].
    pub fn subscribe<M: Method>(&mut self, params: M::Params) -> Result<SubId, RpcError> {
        let encoded = encode_params(&params)?;
        let val = self.call_raw(M::NAME, encoded, Duration::from_secs(30))?;
        SubId::from_json(&val).ok_or_else(|| {
            RpcError::decode(format!(
                "malformed subscription id from {}: {val}",
                M::NAME
            ))
        })
    }

    /// Send a raw JSON-RPC call and block until the matching response arrives (buffering any
    /// interleaved subscription notifications so none are lost).
    pub fn call_raw(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, RpcError> {
        let mut starting_attempt: u32 = 0;
        loop {
            let id = self.next_id;
            self.next_id += 1;
            let frame = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            })
            .to_string();
            self.transport
                .send(&frame)
                .map_err(|e| RpcError::transport(e.to_string()))?;

            let deadline = Instant::now() + timeout;
            match self.wait_reply(id, deadline) {
                Ok(v) => return Ok(v),
                Err(e) if e.is_starting() => {
                    let delay = starting_delay(starting_attempt);
                    starting_attempt = starting_attempt.saturating_add(1);
                    thread::sleep(delay);
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Receive the next subscription notification `(method, subscription_id, result)`,
    /// draining any notifications buffered during earlier calls first.
    pub fn next_notification(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<(String, SubId, Value)>, RpcError> {
        if let Some(item) = self.buffered_notifications.pop_front() {
            return Ok(Some(item));
        }
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let slice = deadline.saturating_duration_since(now).min(Duration::from_millis(100));
            match self.transport.recv(slice) {
                RecvOutcome::Text(text) => {
                    if let Some(notif) = parse_notification(&text) {
                        return Ok(Some(notif));
                    }
                }
                RecvOutcome::Timeout => continue,
                RecvOutcome::Closed(why) => {
                    return Err(RpcError::transport(format!("connection closed: {why}")));
                }
            }
        }
    }

    /// Close the underlying transport cleanly.
    pub fn close(&mut self) {
        self.transport.close();
    }

    fn wait_reply(&mut self, expected_id: u64, deadline: Instant) -> Result<Value, RpcError> {
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(RpcError::transport("request timed out"));
            }
            let slice = deadline.saturating_duration_since(now).min(Duration::from_millis(100));
            match self.transport.recv(slice) {
                RecvOutcome::Text(text) => {
                    let frame: Value = serde_json::from_str(&text)
                        .map_err(|e| RpcError::decode(format!("invalid json frame: {e}")))?;
                    let Some(obj) = frame.as_object() else {
                        continue;
                    };
                    if obj.contains_key("method") {
                        if let Some(notif) = parse_notification_value(obj) {
                            self.buffered_notifications.push_back(notif);
                        }
                        continue;
                    }
                    if obj.get("id").and_then(Value::as_u64) != Some(expected_id) {
                        continue;
                    }
                    if let Some(err) = obj.get("error").filter(|e| !e.is_null()) {
                        let code = err
                            .get("code")
                            .and_then(Value::as_i64)
                            .unwrap_or(INTERNAL_CODE);
                        let msg = err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("Malformed JSON-RPC error");
                        return Err(RpcError::new(code, msg, err.get("data").cloned()));
                    }
                    return Ok(obj.get("result").cloned().unwrap_or(Value::Null));
                }
                RecvOutcome::Timeout => continue,
                RecvOutcome::Closed(why) => {
                    return Err(RpcError::transport(format!("connection closed: {why}")));
                }
            }
        }
    }
}

fn parse_notification(text: &str) -> Option<(String, SubId, Value)> {
    let val: Value = serde_json::from_str(text).ok()?;
    parse_notification_value(val.as_object()?)
}

fn parse_notification_value(obj: &serde_json::Map<String, Value>) -> Option<(String, SubId, Value)> {
    if obj.contains_key("id") {
        return None;
    }
    let method = obj.get("method")?.as_str()?.to_owned();
    let params = obj.get("params")?.as_object()?;
    let sub_id = SubId::from_json(params.get("subscription")?)?;
    let result = params.get("result")?.clone();
    Some((method, sub_id, result))
}
