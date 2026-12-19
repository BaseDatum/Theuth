//! Engine-backed `yrs::Doc` provider (`crates/desktop/ui/src/lib/doc/provider.ts`).
//!
//! Manages ref-counted per-document `yrs::Doc` channels over the engine RPC (`doc_open`,
//! `doc_subscribe`, `doc_unsubscribe`, `doc_update`, `doc_awareness`, `doc_join`), offline
//! update queuing with 40 ms coalescing debounce, 48 KiB batching, state-vector resend and
//! catch-all repair, exponential reconnect backoff, and `y-protocols` awareness.
//!
//! Owned by lane `doc-sync`.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rune::Tx;
use serde_json::Value;
use yrs::sync::Awareness;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{ReadTxn, StateVector, Transact, Update};

use crate::app::State;
use crate::bg::wake_keys;
use crate::doc_sync::awareness::{
    self, AgentPresence, DerivedAwareness, GuestUser, Participant, RemoteAwareness,
};
use crate::doc_sync::queue::{self, PendingUpdate};
use crate::rpc::{ConnState, DiscoveryPhase, METHOD_NOT_FOUND_CODE, Requirements, RpcError};
use crate::wire;

/// Maximum authored events retained per channel for UI reveal/attribution consumers.
const MAX_AUTHORED_LOG: usize = 64;

/// Transaction origin tags matching `provider.ts` and `whiteboard/canvas/model.ts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocOrigin {
    /// Local user edit (undoable in `yrs::UndoManager` / local stack).
    Owner,
    /// Local non-undoable metadata/layout edit.
    Local,
    /// Remote update received from engine (`doc_open` / `doc_subscribe`).
    Engine,
}

impl DocOrigin {
    pub fn as_bytes(self) -> &'static [u8] {
        match self {
            Self::Owner => b"owner",
            Self::Local => b"local",
            Self::Engine => b"engine",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DocConnectionState {
    #[default]
    Idle,
    Opening,
    Synced,
    Reconnecting,
    Error(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SaveStatusKind {
    #[default]
    Idle,
    Saving,
    Saved,
    Offline(usize),
    Error(String),
}

#[derive(Clone, Debug, Default)]
pub struct DocSnapshotMeta {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub project: Option<String>,
    pub updated_ms: u64,
    pub created_ms: u64,
    pub author_names: BTreeMap<String, String>,
}

/// Live Yjs channel for one `doc_id`.
pub struct DocChannel {
    pub doc_id: String,
    pub doc: yrs::Doc,
    pub meta: Option<DocSnapshotMeta>,
    pub conn: DocConnectionState,
    pub save_status: SaveStatusKind,
    pub stream_handle: Option<u64>,
    pub pending: Vec<PendingUpdate>,
    pub in_flight: bool,
    pub awareness: RemoteAwareness,
    pub ref_count: usize,
    pub revision: u64,
    pub last_saved_ms: f64,
    pub retry_at_ms: Option<f64>,
}

impl DocChannel {
    pub fn new(doc_id: String) -> Self {
        Self {
            doc_id,
            doc: yrs::Doc::new(),
            meta: None,
            conn: DocConnectionState::Idle,
            save_status: SaveStatusKind::Idle,
            stream_handle: None,
            pending: Vec::new(),
            in_flight: false,
            awareness: RemoteAwareness::default(),
            ref_count: 1,
            revision: 0,
            last_saved_ms: 0.0,
            retry_at_ms: None,
        }
    }
}

/// High-level provider lifecycle matching `provider.ts` `DocStatus`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocStatus {
    Connecting { resync: bool },
    Live,
    Readonly,
    Offline { queued: usize },
    Closed { reason: String },
}

impl Default for DocStatus {
    fn default() -> Self {
        Self::Connecting { resync: false }
    }
}

/// One `DocEvent::Authored` notification recorded for UI attribution/reveal (`provider.ts` `Authored`).
#[derive(Clone, Debug, PartialEq)]
pub struct AuthoredEvent {
    pub blocks: Vec<String>,
    pub by: wire::types::Who,
    pub at_ms: f64,
}

/// Per-channel internal runtime state stored alongside `DocChannel` in `DocSyncState::runtime`
/// so the frozen `DocChannel` struct layout stays verbatim.
pub(crate) struct ChannelRuntime {
    pub awareness_engine: Awareness,
    pub pinned_guest: Option<GuestUser>,
    pub viewer: bool,
    pub read_only: bool,
    pub wire_meta: Option<wire::types::DocMeta>,
    pub server: Option<String>,
    pub dual: Option<String>,
    pub status: DocStatus,
    pub agent_presence: Option<AgentPresence>,
    pub participants: Vec<Participant>,
    pub peer_viewports: BTreeMap<String, [f64; 3]>,
    pub agent_edits: u64,
    pub authored_log: Vec<AuthoredEvent>,
    pub last_snapshot_label: Option<String>,
    pub sharing_version: u64,
    pub sync_seq: u64,
    pub syncing: bool,
    pub sync_generation: u64,
    pub server_sv: Option<StateVector>,
    pub catch_all_pending: bool,
    pub owed: bool,
    pub unconfirmed: Vec<PendingUpdate>,
    pub flush_due_ms: Option<f64>,
    pub retries: u32,
    pub save_error: Option<String>,
    pub terminally_closed: bool,
}

impl ChannelRuntime {
    pub fn new(doc: yrs::Doc, guest: Option<GuestUser>) -> Self {
        let viewer = guest
            .as_ref()
            .is_some_and(|g| g.role == wire::types::Role::Viewer);
        let mut awareness_engine = Awareness::new(doc);
        if let Some(ref g) = guest {
            awareness::init_guest_awareness(&mut awareness_engine, g);
        }
        Self {
            awareness_engine,
            pinned_guest: guest,
            viewer,
            read_only: viewer,
            wire_meta: None,
            server: None,
            dual: None,
            status: DocStatus::Connecting { resync: false },
            agent_presence: None,
            participants: Vec::new(),
            peer_viewports: BTreeMap::new(),
            agent_edits: 0,
            authored_log: Vec::new(),
            last_snapshot_label: None,
            sharing_version: 0,
            sync_seq: 0,
            syncing: false,
            sync_generation: 0,
            server_sv: None,
            catch_all_pending: false,
            owed: false,
            unconfirmed: Vec::new(),
            flush_due_ms: None,
            retries: 0,
            save_error: None,
            terminally_closed: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CapabilityState {
    Ready,
    Waiting,
    Unsupported,
}

#[inline]
pub(crate) fn wall_now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1_000.0)
        .unwrap_or(0.0)
}

pub(crate) fn doc_kind_str(kind: wire::types::DocKind) -> &'static str {
    match kind {
        wire::types::DocKind::Knowledge => "knowledge",
        wire::types::DocKind::Artifact => "artifact",
        wire::types::DocKind::MeetingNote => "meeting_note",
        wire::types::DocKind::Note => "note",
        wire::types::DocKind::AgentCharter => "agent_charter",
        wire::types::DocKind::TaskThread => "task_thread",
        wire::types::DocKind::Board => "board",
        wire::types::DocKind::Notebook => "notebook",
        wire::types::DocKind::Source => "source",
        wire::types::DocKind::Whiteboard => "whiteboard",
        wire::types::DocKind::Deck => "deck",
    }
}

fn snapshot_meta_from_wire(meta: &wire::types::DocMeta) -> DocSnapshotMeta {
    let mut author_names = BTreeMap::new();
    for member in &meta.members {
        author_names.insert(member.r#pub.clone(), member.name.clone());
    }
    DocSnapshotMeta {
        id: meta.id.clone(),
        title: meta.title.clone(),
        kind: doc_kind_str(meta.kind).to_owned(),
        project: None,
        updated_ms: meta.updated_ms.max(0) as u64,
        created_ms: meta.created_ms.max(0) as u64,
        author_names,
    }
}

fn capability_state(s: &State, viewer: bool) -> CapabilityState {
    let disc = s.rpc.discovery();
    let methods: &[&str] = if viewer {
        &[
            "doc_open",
            "doc_subscribe",
            "doc_unsubscribe",
            "doc_awareness",
        ]
    } else {
        &[
            "doc_open",
            "doc_subscribe",
            "doc_unsubscribe",
            "doc_awareness",
            "doc_update",
        ]
    };
    let req = Requirements {
        methods,
        ..Default::default()
    };
    let available = crate::rpc::supports(&disc, &req);
    if disc.phase == DiscoveryPhase::Ready && !available {
        return CapabilityState::Unsupported;
    }
    if s.conn == ConnState::Open
        && crate::rpc::ready(&disc)
        && (disc.phase == DiscoveryPhase::Legacy || available)
    {
        return CapabilityState::Ready;
    }
    // Even during `DiscoveryPhase::Discovering` while the socket is open, the RPC worker's
    // barrier holds calls until discovery resolves and fails unsupported ones with -32601.
    if s.conn == ConnState::Open && disc.phase == DiscoveryPhase::Discovering {
        return CapabilityState::Ready;
    }
    CapabilityState::Waiting
}

fn apply_derived_awareness(
    ch: &mut DocChannel,
    rt: &mut ChannelRuntime,
    derived: DerivedAwareness,
) {
    ch.awareness = derived.remote;
    rt.agent_presence = derived.agent;
    rt.participants = derived.participants;
    rt.peer_viewports = derived.peer_viewports;
}

fn refused_reason(err: &RpcError) -> Option<&'static str> {
    let check = |text: &str| -> Option<&'static str> {
        if text.contains("UpdateTooLarge") {
            Some("update too large (48 KiB); reload")
        } else if text.contains("DocTooLarge") {
            Some("document full (8 MiB); reload")
        } else {
            None
        }
    };
    if let Some(reason) = check(&err.message) {
        return Some(reason);
    }
    if let Some(data) = &err.data {
        let serialized = data.to_string();
        if let Some(reason) = check(&serialized) {
            return Some(reason);
        }
    }
    None
}

fn is_recoverable_close_reason(reason: &str) -> bool {
    matches!(reason, "slow" | "hub_moved" | "server_moved") || reason.starts_with("NotHub:")
}

/// Ensure a document channel is open, hydrated (`doc_open`), and subscribed (`doc_subscribe`).
/// Ref-counted: opening a document in multiple panes shares one `yrs::Doc` and subscription.
pub fn ensure_open(s: &mut State, doc_id: &str, tx: &mut Tx) {
    ensure_open_with_guest(s, doc_id, None, tx);
}

/// Ensure a document channel is open, optionally pinned to a share-link [`GuestUser`] identity
/// (`provider.ts` `new EngineProvider(..., guest)`).
pub fn ensure_open_with_guest(s: &mut State, doc_id: &str, guest: Option<GuestUser>, tx: &mut Tx) {
    if doc_id.is_empty() {
        return;
    }

    if s.doc_sync.channels.contains_key(doc_id) {
        let should_sync = {
            let ds = &mut s.doc_sync;
            let ch = ds.channels.get_mut(doc_id).expect("checked contains_key");
            ch.ref_count = ch.ref_count.saturating_add(1);
            let doc_clone = ch.doc.clone();
            let needs_open = matches!(ch.conn, DocConnectionState::Idle);
            let rt = ds
                .runtime
                .entry(doc_id.to_owned())
                .or_insert_with(|| ChannelRuntime::new(doc_clone, guest.clone()));
            if let Some(g) = guest {
                if rt.pinned_guest.is_none() {
                    rt.viewer = g.role == wire::types::Role::Viewer;
                    rt.read_only = rt.read_only || rt.viewer;
                    awareness::init_guest_awareness(&mut rt.awareness_engine, &g);
                    rt.pinned_guest = Some(g);
                    let derived =
                        awareness::derive_awareness(&rt.awareness_engine, doc_id, wall_now_ms());
                    apply_derived_awareness(ch, rt, derived);
                }
            }
            needs_open && !rt.terminally_closed
        };
        if should_sync {
            start_sync(s, doc_id, false, tx);
        }
        return;
    }

    let mut ch = DocChannel::new(doc_id.to_owned());
    ch.conn = DocConnectionState::Opening;
    let mut rt = ChannelRuntime::new(ch.doc.clone(), guest);
    if rt.pinned_guest.is_some() {
        let derived = awareness::derive_awareness(&rt.awareness_engine, doc_id, wall_now_ms());
        apply_derived_awareness(&mut ch, &mut rt, derived);
    }

    s.doc_sync.channels.insert(doc_id.to_owned(), ch);
    s.doc_sync.runtime.insert(doc_id.to_owned(), rt);

    start_sync(s, doc_id, false, tx);
}

/// Decrement `ref_count` and tear down the channel (broadcasting awareness departure and calling
/// `unsubscribe_stream`) only when the last subscriber releases it.
pub fn release(s: &mut State, doc_id: &str) {
    let should_remove = match s.doc_sync.channels.get_mut(doc_id) {
        Some(ch) if ch.ref_count > 1 => {
            ch.ref_count -= 1;
            false
        }
        Some(_) => true,
        None => return,
    };

    if !should_remove {
        return;
    }

    let Some(ch) = s.doc_sync.channels.remove(doc_id) else {
        return;
    };
    let rt = s.doc_sync.runtime.remove(doc_id);

    // Announce local awareness departure (`provider.ts` `destroy()` -> `removeAwarenessStates`).
    if let Some(mut rt) = rt {
        if matches!(rt.status, DocStatus::Live | DocStatus::Readonly)
            && s.conn == ConnState::Open
        {
            if let Some(b64) = awareness::clear_local_and_encode(&mut rt.awareness_engine) {
                s.rpc
                    .fire::<wire::methods::DocAwareness>((doc_id.to_owned(), b64));
            }
        }
    }

    if let Some(handle) = ch.stream_handle {
        s.rpc.unsubscribe_stream(handle);
    }
}

/// Apply a local mutation to a document's `yrs::Doc`, encode the V1 diff, bump `revision`,
/// enqueue it, and schedule the 40 ms coalesced flush via `WakeKey::DOC_SYNC_FLUSH`.
/// Returns `true` if a non-empty update was emitted.
pub fn transact_local<F>(
    s: &mut State,
    doc_id: &str,
    origin: DocOrigin,
    f: F,
    tx: &mut Tx,
) -> bool
where
    F: FnOnce(&mut yrs::TransactionMut<'_>),
{
    let update_bytes = {
        let Some(ch) = s.doc_sync.channels.get_mut(doc_id) else {
            return false;
        };
        let mut txn = ch.doc.transact_mut_with(origin.as_bytes());
        f(&mut txn);
        txn.encode_update_v1()
    };

    if queue::is_empty_v1_update(&update_bytes) {
        return false;
    }

    bump_revision(s, doc_id);

    if origin == DocOrigin::Engine {
        return true;
    }

    enqueue_local_update(s, doc_id, update_bytes, tx);
    true
}

/// Apply a pre-encoded local Yjs V1 update directly to the document, bump `revision`, enqueue
/// it, and schedule outbound flush. Never panics on malformed input.
pub fn apply_local_update(s: &mut State, doc_id: &str, update_bytes: Vec<u8>, tx: &mut Tx) -> bool {
    if queue::is_empty_v1_update(&update_bytes) {
        return false;
    }
    let parsed = match Update::decode_v1(&update_bytes) {
        Ok(u) => u,
        Err(err) => {
            eprintln!("[doc_sync] ignoring malformed local update for {doc_id}: {err}");
            return false;
        }
    };

    {
        let Some(ch) = s.doc_sync.channels.get_mut(doc_id) else {
            return false;
        };
        let mut txn = ch.doc.transact_mut_with(DocOrigin::Owner.as_bytes());
        if let Err(err) = txn.apply_update(parsed) {
            eprintln!("[doc_sync] failed to apply local update for {doc_id}: {err}");
            return false;
        }
    }

    bump_revision(s, doc_id);
    enqueue_local_update(s, doc_id, update_bytes, tx);
    true
}

/// Update local awareness state and broadcast the binary `y-protocols` update via
/// `methods::DocAwareness` when the channel is synced (`Live` or `Readonly`).
pub fn send_awareness(s: &mut State, doc_id: &str, payload: Value) {
    let now_ms = wall_now_ms();
    let encoded_to_send = {
        let ds = &mut s.doc_sync;
        let Some(ch) = ds.channels.get_mut(doc_id) else {
            return;
        };
        let doc_clone = ch.doc.clone();
        let rt = ds
            .runtime
            .entry(doc_id.to_owned())
            .or_insert_with(|| ChannelRuntime::new(doc_clone, None));
        let pinned = rt.pinned_guest.clone();
        let b64 = awareness::apply_local_payload(&mut rt.awareness_engine, pinned.as_ref(), payload);
        let derived = awareness::derive_awareness(&rt.awareness_engine, doc_id, now_ms);
        apply_derived_awareness(ch, rt, derived);
        if matches!(rt.status, DocStatus::Live | DocStatus::Readonly) {
            b64
        } else {
            None
        }
    };

    if s.conn == ConnState::Open {
        if let Some(b64) = encoded_to_send {
            s.rpc
                .fire::<wire::methods::DocAwareness>((doc_id.to_owned(), b64));
        }
    }
}

/// Manually retry syncing a document (clears non-terminal errors/backoff and starts a fresh sync).
pub fn retry(s: &mut State, doc_id: &str, tx: &mut Tx) {
    if let Some(rt) = s.doc_sync.runtime.get_mut(doc_id) {
        rt.retries = 0;
        rt.save_error = None;
        rt.terminally_closed = false;
    }
    if let Some(ch) = s.doc_sync.channels.get_mut(doc_id) {
        ch.retry_at_ms = None;
    }
    start_sync(s, doc_id, true, tx);
}

/// Join a shared document via `methods::DocJoin`, then open it with the server-assigned pinned
/// guest identity (`GuestUser`) and role (`Editor` or `Viewer`).
pub fn join_doc(
    s: &mut State,
    doc_id: String,
    secret: String,
    name: Option<String>,
    on_done: impl FnOnce(&mut State, Result<wire::types::Joined, RpcError>, &mut Tx) + Send + 'static,
) {
    let open_id = doc_id.clone();
    s.rpc.call::<wire::methods::DocJoin>(
        (doc_id, secret, name),
        move |s, res, tx| {
            if let Ok(ref joined) = res {
                let guest = GuestUser {
                    name: joined.name.clone(),
                    color: joined.color.clone(),
                    role: joined.role,
                };
                ensure_open_with_guest(s, &open_id, Some(guest), tx);
            }
            on_done(s, res, tx);
        },
    );
}

/// Handle global engine bus events (`Event::DocumentChanged`, `Event::DocumentSharing`,
/// `Event::RpcStream`).
pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    match ev {
        wire::Event::DocumentChanged(dc) => {
            let mut needs_wake_sync = false;
            let mut unsub_handle = None;
            {
                let ds = &mut s.doc_sync;
                if let Some(ch) = ds.channels.get_mut(&dc.doc) {
                    let doc_clone = ch.doc.clone();
                    let rt = ds
                        .runtime
                        .entry(dc.doc.clone())
                        .or_insert_with(|| ChannelRuntime::new(doc_clone, None));
                    if dc.deleted {
                        unsub_handle = ch.stream_handle.take();
                        ch.conn = DocConnectionState::Error("deleted".to_owned());
                        ch.save_status = SaveStatusKind::Error("deleted".to_owned());
                        ch.retry_at_ms = None;
                        ch.in_flight = false;
                        rt.status = DocStatus::Closed {
                            reason: "deleted".to_owned(),
                        };
                        rt.syncing = false;
                        rt.flush_due_ms = None;
                        rt.terminally_closed = true;
                        ch.revision = ch.revision.saturating_add(1);
                        ds.revision = ds.revision.saturating_add(1);
                        needs_wake_sync = true;
                    } else {
                        if let Some(meta) = ch.meta.as_mut() {
                            meta.title = dc.title.clone();
                            meta.updated_ms = dc.updated_ms.max(0) as u64;
                        }
                        if let Some(wm) = rt.wire_meta.as_mut() {
                            wm.title = dc.title.clone();
                            wm.updated_ms = dc.updated_ms;
                        }
                    }
                }
            }
            if let Some(handle) = unsub_handle {
                s.rpc.unsubscribe_stream(handle);
            }
            if needs_wake_sync {
                sync_wakes(s, tx);
            }
        }
        wire::Event::DocumentSharing(ev) => {
            if let Some(rt) = s.doc_sync.runtime.get_mut(&ev.doc) {
                rt.sharing_version = rt.sharing_version.saturating_add(1);
            }
        }
        wire::Event::RpcStream(wire::types::StreamControl::Lagged(_)) => {
            // Event bus lagged: resync any non-synced open channel if the socket is live.
            if s.conn == ConnState::Open {
                let to_resync: Vec<String> = s
                    .doc_sync
                    .channels
                    .iter()
                    .filter(|(id, ch)| {
                        ch.conn != DocConnectionState::Synced
                            && s.doc_sync
                                .runtime
                                .get(*id)
                                .is_none_or(|rt| !rt.syncing && !rt.terminally_closed)
                    })
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in to_resync {
                    start_sync(s, &id, true, tx);
                }
            }
        }
        _ => {}
    }
}

/// Drive connection-state transitions, debounced 40 ms flushes, and exponential reconnect retries.
///
/// Strictly arms `WakeKey::DOC_SYNC_FLUSH` only when a synced channel has pending debounced edits
/// and `WakeKey::DOC_SYNC_RETRY` only when a channel is `Reconnecting` with a retry deadline,
/// canceling each wake as soon as it becomes idle.
pub fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;

    let cur_conn = s.conn;
    let cur_gen = s.rpc.generation();
    let prev_conn = s.doc_sync.last_conn;
    let prev_gen = s.doc_sync.last_rpc_gen;
    s.doc_sync.last_conn = Some(cur_conn);
    s.doc_sync.last_rpc_gen = cur_gen;

    // 1. Socket disconnect: transition live/opening channels to offline/reconnecting and preserve queue.
    if prev_conn == Some(ConnState::Open) && cur_conn != ConnState::Open {
        for (doc_id, ch) in &mut s.doc_sync.channels {
            let rt = s
                .doc_sync
                .runtime
                .entry(doc_id.clone())
                .or_insert_with(|| ChannelRuntime::new(ch.doc.clone(), None));
            if rt.terminally_closed {
                continue;
            }
            rt.syncing = false;
            rt.flush_due_ms = None;
            ch.retry_at_ms = None;
            ch.in_flight = false;
            ch.conn = DocConnectionState::Reconnecting;
            ch.save_status = SaveStatusKind::Offline(ch.pending.len());
            rt.status = DocStatus::Offline {
                queued: ch.pending.len(),
            };
            changed = true;
        }
    }

    // 2. Socket connect / reconnect (or RPC generation bump): re-sync every open non-closed channel.
    let reconnected = cur_conn == ConnState::Open
        && (prev_conn != Some(ConnState::Open) || cur_gen != prev_gen);
    if reconnected {
        let open_ids: Vec<String> = s
            .doc_sync
            .channels
            .keys()
            .filter(|id| {
                s.doc_sync
                    .runtime
                    .get(*id)
                    .is_none_or(|rt| !rt.terminally_closed)
            })
            .cloned()
            .collect();
        for doc_id in open_ids {
            let is_resync = s
                .doc_sync
                .channels
                .get(&doc_id)
                .is_some_and(|ch| ch.meta.is_some() || !ch.pending.is_empty());
            start_sync(s, &doc_id, is_resync, tx);
            changed = true;
        }
    }

    // 3. Check if OpenRPC discovery resolved to unsupported for any still-opening channel.
    if cur_conn == ConnState::Open {
        let unsupported_ids: Vec<String> = s
            .doc_sync
            .channels
            .keys()
            .filter(|id| {
                let Some(rt) = s.doc_sync.runtime.get(*id) else {
                    return false;
                };
                !rt.terminally_closed
                    && capability_state(s, rt.viewer) == CapabilityState::Unsupported
            })
            .cloned()
            .collect();
        for doc_id in unsupported_ids {
            close_terminal(s, &doc_id, "Unavailable on this engine");
            changed = true;
        }
    }

    let now_ms = wall_now_ms();

    // 4. Fire due 40 ms debounced local flushes.
    if cur_conn == ConnState::Open {
        let due_flushes: Vec<String> = s
            .doc_sync
            .channels
            .iter()
            .filter_map(|(id, ch)| {
                let rt = s.doc_sync.runtime.get(id)?;
                if ch.conn == DocConnectionState::Synced
                    && !rt.syncing
                    && !rt.terminally_closed
                    && !rt.read_only
                    && !ch.in_flight
                    && !ch.pending.is_empty()
                    && rt.flush_due_ms.is_some_and(|due| now_ms >= due)
                {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();

        for doc_id in due_flushes {
            flush_live_queue(s, &doc_id, tx);
            changed = true;
        }
    }

    // 5. Fire due exponential backoff retries while the socket is open (`NotHub` warm-up / transient errors).
    if cur_conn == ConnState::Open {
        let due_retries: Vec<String> = s
            .doc_sync
            .channels
            .iter()
            .filter_map(|(id, ch)| {
                let rt = s.doc_sync.runtime.get(id)?;
                if ch.conn == DocConnectionState::Reconnecting
                    && !rt.syncing
                    && !rt.terminally_closed
                    && ch.retry_at_ms.is_some_and(|due| now_ms >= due)
                {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();

        for doc_id in due_retries {
            if let Some(ch) = s.doc_sync.channels.get_mut(&doc_id) {
                ch.retry_at_ms = None;
            }
            start_sync(s, &doc_id, true, tx);
            changed = true;
        }
    }

    sync_wakes(s, tx);
    changed
}

// ---------------------------------------------------------------------------
// Internal sync, flush, and stream-handling machinery
// ---------------------------------------------------------------------------

fn bump_revision(s: &mut State, doc_id: &str) {
    if let Some(ch) = s.doc_sync.channels.get_mut(doc_id) {
        ch.revision = ch.revision.saturating_add(1);
    }
    s.doc_sync.revision = s.doc_sync.revision.saturating_add(1);
    crate::viewers::editor::note_images::prefetch_doc_images(s, doc_id);
}

fn enqueue_local_update(s: &mut State, doc_id: &str, bytes: Vec<u8>, tx: &mut Tx) {
    let now_ms = wall_now_ms();
    let seq = s.doc_sync.next_seq;
    s.doc_sync.next_seq = s.doc_sync.next_seq.saturating_add(1);
    let socket_open = s.conn == ConnState::Open;

    {
        let ds = &mut s.doc_sync;
        let Some(ch) = ds.channels.get_mut(doc_id) else {
            return;
        };
        let doc_clone = ch.doc.clone();
        let rt = ds
            .runtime
            .entry(doc_id.to_owned())
            .or_insert_with(|| ChannelRuntime::new(doc_clone, None));

        // A viewer or read-only source document never sends `doc_update` (`provider.ts` line 480).
        if rt.read_only || rt.terminally_closed {
            return;
        }

        ch.pending.push(PendingUpdate {
            seq,
            bytes,
            queued_at_ms: now_ms,
        });

        if ch.conn == DocConnectionState::Synced && socket_open && !rt.syncing {
            // Coalesce burst typing / drag frames for 40 ms before sending via `doc_update`.
            rt.flush_due_ms = Some(now_ms + queue::FLUSH_DEBOUNCE_MS);
            ch.save_status = SaveStatusKind::Saving;
        } else if rt.syncing {
            // `drive_sync_flush` loops while `ch.pending` is non-empty and will ship this next.
            ch.save_status = SaveStatusKind::Saving;
        } else {
            ch.save_status = SaveStatusKind::Offline(ch.pending.len());
            rt.status = DocStatus::Offline {
                queued: ch.pending.len(),
            };
        }
    }

    sync_wakes(s, tx);
}

fn start_sync(s: &mut State, doc_id: &str, is_resync: bool, tx: &mut Tx) {
    let viewer = s
        .doc_sync
        .runtime
        .get(doc_id)
        .is_some_and(|rt| rt.viewer);

    match capability_state(s, viewer) {
        CapabilityState::Unsupported => {
            close_terminal(s, doc_id, "Unavailable on this engine");
            sync_wakes(s, tx);
            return;
        }
        CapabilityState::Waiting => {
            let ds = &mut s.doc_sync;
            if let Some(ch) = ds.channels.get_mut(doc_id) {
                let doc_clone = ch.doc.clone();
                let rt = ds
                    .runtime
                    .entry(doc_id.to_owned())
                    .or_insert_with(|| ChannelRuntime::new(doc_clone, None));
                if rt.terminally_closed {
                    return;
                }
                rt.syncing = false;
                rt.flush_due_ms = None;
                ch.retry_at_ms = None;
                if is_resync || ch.meta.is_some() || !ch.pending.is_empty() {
                    ch.conn = DocConnectionState::Reconnecting;
                    ch.save_status = SaveStatusKind::Offline(ch.pending.len());
                    rt.status = DocStatus::Offline {
                        queued: ch.pending.len(),
                    };
                } else {
                    ch.conn = DocConnectionState::Opening;
                    rt.status = DocStatus::Connecting { resync: false };
                }
            }
            sync_wakes(s, tx);
            return;
        }
        CapabilityState::Ready => {}
    }

    let generation = s.rpc.generation();
    let (sync_seq, needs_subscribe, sv_b64) = {
        let ds = &mut s.doc_sync;
        let Some(ch) = ds.channels.get_mut(doc_id) else {
            return;
        };
        let doc_clone = ch.doc.clone();
        let rt = ds
            .runtime
            .entry(doc_id.to_owned())
            .or_insert_with(|| ChannelRuntime::new(doc_clone, None));
        if rt.terminally_closed {
            return;
        }
        rt.sync_seq = rt.sync_seq.saturating_add(1);
        rt.syncing = true;
        rt.sync_generation = generation;
        rt.server_sv = None;
        rt.catch_all_pending = false;
        rt.flush_due_ms = None;
        ch.retry_at_ms = None;
        ch.conn = if is_resync {
            DocConnectionState::Reconnecting
        } else {
            DocConnectionState::Opening
        };
        rt.status = DocStatus::Connecting {
            resync: is_resync && !rt.viewer,
        };
        if !ch.pending.is_empty() {
            ch.save_status = SaveStatusKind::Saving;
        }

        let sv_bytes = {
            let txn = ch.doc.transact();
            txn.state_vector().encode_v1()
        };
        (
            rt.sync_seq,
            ch.stream_handle.is_none(),
            queue::encode_update_b64(&sv_bytes),
        )
    };

    // Subscribe BEFORE `doc_open` so no update accepted in between is missed (`provider.ts` line 456).
    if needs_subscribe {
        let stream_doc_id = doc_id.to_owned();
        let handle = s.rpc.subscribe_stream(
            "doc_subscribe",
            serde_json::json!([doc_id]),
            "doc_unsubscribe",
            move |s, val, tx| handle_stream_item(s, &stream_doc_id, val, tx),
        );
        if let Some(ch) = s.doc_sync.channels.get_mut(doc_id) {
            ch.stream_handle = Some(handle);
        } else {
            // Channel was released synchronously; clean up handle immediately.
            s.rpc.unsubscribe_stream(handle);
            return;
        }
    }

    let cb_doc_id = doc_id.to_owned();
    s.rpc.call::<wire::methods::DocOpen>(
        (doc_id.to_owned(), Some(sv_b64)),
        move |s, res, tx| {
            handle_doc_open_result(s, &cb_doc_id, generation, sync_seq, res, tx);
        },
    );

    sync_wakes(s, tx);
}

fn handle_doc_open_result(
    s: &mut State,
    doc_id: &str,
    generation: u64,
    sync_seq: u64,
    res: Result<wire::types::DocOpen, RpcError>,
    tx: &mut Tx,
) {
    // Discard stale reply if channel was released, superseded by a newer sync, or socket changed.
    let valid = s.doc_sync.channels.contains_key(doc_id)
        && s.rpc.generation() == generation
        && s.doc_sync
            .runtime
            .get(doc_id)
            .is_some_and(|rt| rt.sync_seq == sync_seq && !rt.terminally_closed);
    if !valid {
        return;
    }

    let opened = match res {
        Ok(o) => o,
        Err(err) => {
            if err.code == METHOD_NOT_FOUND_CODE {
                close_terminal(s, doc_id, "Unavailable on this engine");
                sync_wakes(s, tx);
                return;
            }
            handle_sync_failure(s, doc_id, &err.message, tx);
            return;
        }
    };

    // Decode & concatenate chunked base64 state outside the doc transaction; never panic.
    let mut combined_state = Vec::new();
    for chunk in &opened.state {
        match queue::decode_update_b64(chunk) {
            Ok(bytes) => combined_state.extend_from_slice(&bytes),
            Err(err) => {
                eprintln!("[doc_sync] corrupt base64 in doc_open state for {doc_id}: {err}");
                handle_sync_failure(s, doc_id, "corrupt document snapshot", tx);
                return;
            }
        }
    }

    let parsed_update = if combined_state.is_empty() {
        None
    } else {
        match Update::decode_v1(&combined_state) {
            Ok(u) => Some(u),
            Err(err) => {
                eprintln!("[doc_sync] truncated/invalid Yjs update in doc_open for {doc_id}: {err}");
                handle_sync_failure(s, doc_id, "invalid Yjs snapshot frame", tx);
                return;
            }
        }
    };

    // Decode optional server state vector (`184 §4.7`; `""` from pre-184 servers).
    let server_sv = if opened.sv.trim().is_empty() {
        None
    } else {
        match queue::decode_update_b64(&opened.sv)
            .and_then(|raw| StateVector::decode_v1(&raw).map_err(|e| format!("{e}")))
        {
            Ok(sv) => Some(sv),
            Err(err) => {
                eprintln!("[doc_sync] ignoring malformed doc_open sv for {doc_id}: {err}");
                None
            }
        }
    };

    let now_ms = wall_now_ms();
    let mut applied_state = false;
    let mut apply_failed = false;

    {
        let ds = &mut s.doc_sync;
        let Some(ch) = ds.channels.get_mut(doc_id) else {
            return;
        };
        let doc_clone = ch.doc.clone();
        let rt = ds
            .runtime
            .entry(doc_id.to_owned())
            .or_insert_with(|| ChannelRuntime::new(doc_clone, None));

        ch.meta = Some(snapshot_meta_from_wire(&opened.meta));
        rt.wire_meta = Some(opened.meta.clone());
        rt.server = opened.server.clone();
        rt.dual = opened.dual.clone();
        rt.read_only = rt.viewer || opened.meta.kind == wire::types::DocKind::Source;

        if let Some(update) = parsed_update {
            let mut txn = ch.doc.transact_mut_with(DocOrigin::Engine.as_bytes());
            if let Err(err) = txn.apply_update(update) {
                eprintln!("[doc_sync] failed to apply doc_open update for {doc_id}: {err}");
                apply_failed = true;
            } else {
                applied_state = true;
            }
        }

        if !apply_failed {
            if !opened.awareness.trim().is_empty() {
                match awareness::apply_remote_b64(
                    &mut rt.awareness_engine,
                    doc_id,
                    &opened.awareness,
                    now_ms,
                ) {
                    Ok(derived) => apply_derived_awareness(ch, rt, derived),
                    Err(err) => {
                        eprintln!(
                            "[doc_sync] ignoring malformed doc_open awareness for {doc_id}: {err}"
                        );
                    }
                }
            }

            // Recover acked-but-unconfirmed updates not covered by the server's state vector (`provider.ts` lines 481-491).
            rt.owed = rt.owed || !ch.pending.is_empty() || !rt.unconfirmed.is_empty();
            if let Some(ref sv) = server_sv {
                let mut lost = Vec::new();
                for p in rt.unconfirmed.drain(..) {
                    let already_queued = ch.pending.iter().any(|q| q.seq == p.seq);
                    if !already_queued && !queue::update_covered_by_sv(&p.bytes, sv) {
                        lost.push(p);
                    }
                }
                if !lost.is_empty() {
                    rt.owed = true;
                    let mut merged_queue = lost;
                    merged_queue.append(&mut ch.pending);
                    ch.pending = merged_queue;
                }
            }
            rt.server_sv = server_sv;
            rt.catch_all_pending = rt.server_sv.is_some() && !rt.read_only;
        }
    }

    if apply_failed {
        handle_sync_failure(s, doc_id, "failed to apply remote snapshot", tx);
        return;
    }

    if applied_state {
        bump_revision(s, doc_id);
    }

    drive_sync_flush(s, doc_id, generation, sync_seq, tx);
}

/// Asynchronous state machine implementing the sync-phase flush loop from `provider.ts`
/// (lines 495-538): drains `ch.pending` in 48 KiB batches, runs the catch-all state-vector
/// push once, re-checks `ch.pending` for edits typed during flight, and transitions to `Synced`.
fn drive_sync_flush(
    s: &mut State,
    doc_id: &str,
    generation: u64,
    sync_seq: u64,
    tx: &mut Tx,
) {
    enum Step {
        SendBatch {
            batch: Vec<PendingUpdate>,
            merged_b64: String,
        },
        SendCatchAll {
            rest_b64: String,
        },
        Finish {
            local_awareness_b64: Option<String>,
        },
        Abort,
    }

    let cur_gen = s.rpc.generation();
    let step = {
        let ds = &mut s.doc_sync;
        let Some(ch) = ds.channels.get_mut(doc_id) else {
            return;
        };
        let Some(rt) = ds.runtime.get_mut(doc_id) else {
            return;
        };
        if rt.sync_seq != sync_seq || rt.terminally_closed || cur_gen != generation {
            Step::Abort
        } else if !rt.read_only && !ch.pending.is_empty() {
            if let Some((batch, merged)) = queue::take_batch(&mut ch.pending, queue::MAX_UPDATE_B64)
            {
                ch.in_flight = true;
                ch.save_status = SaveStatusKind::Saving;
                rt.save_error = None;
                Step::SendBatch {
                    batch,
                    merged_b64: queue::encode_update_b64(&merged),
                }
            } else {
                Step::Abort
            }
        } else if rt.catch_all_pending {
            rt.catch_all_pending = false;
            let mut send_b64 = None;
            if let Some(ref sv) = rt.server_sv {
                let rest = {
                    let txn = ch.doc.transact();
                    txn.encode_state_as_update_v1(sv)
                };
                // Yjs includes the whole delete set in every update; push a struct-free remainder
                // only when something was owed, and skip if over the 48 KiB cap (`provider.ts` lines 516-521).
                let has_news = rest.len() > 2 && (rt.owed || queue::update_has_structs(&rest));
                if has_news && queue::encoded_b64_len(rest.len()) <= queue::MAX_UPDATE_B64 {
                    send_b64 = Some(queue::encode_update_b64(&rest));
                }
            }
            if let Some(rest_b64) = send_b64 {
                ch.in_flight = true;
                ch.save_status = SaveStatusKind::Saving;
                rt.save_error = None;
                Step::SendCatchAll { rest_b64 }
            } else {
                rt.owed = false;
                // Re-check queue in case nothing was sent; since pending was empty we finish.
                finish_sync_state(ch, rt)
            }
        } else {
            finish_sync_state(ch, rt)
        }
    };

    match step {
        Step::Abort => {}
        Step::SendBatch { batch, merged_b64 } => {
            let cb_doc_id = doc_id.to_owned();
            s.rpc.call::<wire::methods::DocUpdate>(
                (doc_id.to_owned(), merged_b64),
                move |s, res, tx| {
                    let still_current = s.doc_sync.channels.contains_key(&cb_doc_id)
                        && s.rpc.generation() == generation
                        && s.doc_sync
                            .runtime
                            .get(&cb_doc_id)
                            .is_some_and(|rt| rt.sync_seq == sync_seq && !rt.terminally_closed);

                    if !still_current {
                        // Preserve un-acked batch on disconnect/superseded sync so nothing is lost.
                        let closed = s
                            .doc_sync
                            .runtime
                            .get(&cb_doc_id)
                            .is_some_and(|rt| rt.terminally_closed);
                        if res.is_err() && !closed {
                            let now_ms = wall_now_ms();
                            let ds = &mut s.doc_sync;
                            if let Some(ch) = ds.channels.get_mut(&cb_doc_id) {
                                ch.in_flight = false;
                                let mut restored = batch;
                                restored.append(&mut ch.pending);
                                ch.pending = restored;
                                if ch.conn == DocConnectionState::Synced {
                                    if let Some(rt) = ds.runtime.get_mut(&cb_doc_id) {
                                        if !rt.syncing && rt.flush_due_ms.is_none() {
                                            rt.flush_due_ms = Some(now_ms);
                                        }
                                    }
                                }
                            }
                            sync_wakes(s, tx);
                        }
                        return;
                    }

                    match res {
                        Ok(()) => {
                            let now_ms = wall_now_ms();
                            if let (Some(ch), Some(rt)) = (
                                s.doc_sync.channels.get_mut(&cb_doc_id),
                                s.doc_sync.runtime.get_mut(&cb_doc_id),
                            ) {
                                ch.in_flight = false;
                                ch.last_saved_ms = now_ms;
                                rt.save_error = None;
                                if let Some(ref mut sv) = rt.server_sv {
                                    for p in &batch {
                                        queue::advance_sv_with_update(sv, &p.bytes);
                                    }
                                }
                                rt.unconfirmed.extend(batch);
                                let dropped = queue::trim_unconfirmed(
                                    &mut rt.unconfirmed,
                                    queue::MAX_UNCONFIRMED_BYTES,
                                );
                                if dropped > 0 {
                                    eprintln!(
                                        "[doc_sync] unconfirmed updates over 1 MiB; dropped {dropped} oldest for {cb_doc_id}"
                                    );
                                }
                            }
                            drive_sync_flush(s, &cb_doc_id, generation, sync_seq, tx);
                        }
                        Err(err) => {
                            if let Some(ch) = s.doc_sync.channels.get_mut(&cb_doc_id) {
                                ch.in_flight = false;
                            }
                            if let Some(reason) = refused_reason(&err) {
                                if let Some(ch) = s.doc_sync.channels.get_mut(&cb_doc_id) {
                                    ch.pending.clear();
                                }
                                close_terminal(s, &cb_doc_id, reason);
                                sync_wakes(s, tx);
                                return;
                            }
                            if err.code == METHOD_NOT_FOUND_CODE {
                                close_terminal(s, &cb_doc_id, "Unavailable on this engine");
                                sync_wakes(s, tx);
                                return;
                            }
                            if let Some(ch) = s.doc_sync.channels.get_mut(&cb_doc_id) {
                                let mut restored = batch;
                                restored.append(&mut ch.pending);
                                ch.pending = restored;
                            }
                            handle_sync_failure(s, &cb_doc_id, &err.message, tx);
                        }
                    }
                },
            );
        }
        Step::SendCatchAll { rest_b64 } => {
            let cb_doc_id = doc_id.to_owned();
            s.rpc.call::<wire::methods::DocUpdate>(
                (doc_id.to_owned(), rest_b64),
                move |s, res, tx| {
                    let still_current = s.doc_sync.channels.contains_key(&cb_doc_id)
                        && s.rpc.generation() == generation
                        && s.doc_sync
                            .runtime
                            .get(&cb_doc_id)
                            .is_some_and(|rt| rt.sync_seq == sync_seq && !rt.terminally_closed);
                    if !still_current {
                        return;
                    }

                    match res {
                        Ok(()) => {
                            let now_ms = wall_now_ms();
                            if let (Some(ch), Some(rt)) = (
                                s.doc_sync.channels.get_mut(&cb_doc_id),
                                s.doc_sync.runtime.get_mut(&cb_doc_id),
                            ) {
                                ch.in_flight = false;
                                ch.last_saved_ms = now_ms;
                                rt.save_error = None;
                                rt.owed = false;
                            }
                            // Loop back in case edits were typed during the catch-all push.
                            drive_sync_flush(s, &cb_doc_id, generation, sync_seq, tx);
                        }
                        Err(err) => {
                            if let Some(ch) = s.doc_sync.channels.get_mut(&cb_doc_id) {
                                ch.in_flight = false;
                            }
                            if let Some(reason) = refused_reason(&err) {
                                if let Some(ch) = s.doc_sync.channels.get_mut(&cb_doc_id) {
                                    ch.pending.clear();
                                }
                                close_terminal(s, &cb_doc_id, reason);
                                sync_wakes(s, tx);
                                return;
                            }
                            if err.code == METHOD_NOT_FOUND_CODE {
                                close_terminal(s, &cb_doc_id, "Unavailable on this engine");
                                sync_wakes(s, tx);
                                return;
                            }
                            handle_sync_failure(s, &cb_doc_id, &err.message, tx);
                        }
                    }
                },
            );
        }
        Step::Finish { local_awareness_b64 } => {
            if s.conn == ConnState::Open {
                if let Some(b64) = local_awareness_b64 {
                    s.rpc
                        .fire::<wire::methods::DocAwareness>((doc_id.to_owned(), b64));
                }
            }
            sync_wakes(s, tx);
        }
    }

    fn finish_sync_state(ch: &mut DocChannel, rt: &mut ChannelRuntime) -> Step {
        rt.syncing = false;
        rt.retries = 0;
        rt.save_error = None;
        rt.flush_due_ms = None;
        rt.server_sv = None;
        ch.retry_at_ms = None;
        ch.in_flight = false;
        ch.conn = DocConnectionState::Synced;
        rt.status = if rt.viewer {
            DocStatus::Readonly
        } else {
            DocStatus::Live
        };
        ch.save_status = if ch.last_saved_ms > 0.0 {
            SaveStatusKind::Saved
        } else {
            SaveStatusKind::Idle
        };
        let local_awareness_b64 = if rt.awareness_engine.local_state_raw().is_some() {
            awareness::encode_local_client_update(&rt.awareness_engine)
        } else {
            None
        };
        Step::Finish {
            local_awareness_b64,
        }
    }
}

fn flush_live_queue(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let generation = s.rpc.generation();
    let (batch, merged_b64) = {
        let ds = &mut s.doc_sync;
        let Some(ch) = ds.channels.get_mut(doc_id) else {
            return;
        };
        let Some(rt) = ds.runtime.get_mut(doc_id) else {
            return;
        };
        if ch.conn != DocConnectionState::Synced
            || rt.syncing
            || rt.terminally_closed
            || rt.read_only
            || ch.in_flight
            || ch.pending.is_empty()
        {
            rt.flush_due_ms = None;
            return;
        }
        rt.flush_due_ms = None;
        let Some((batch, merged)) = queue::take_batch(&mut ch.pending, queue::MAX_UPDATE_B64)
        else {
            return;
        };
        ch.in_flight = true;
        ch.save_status = SaveStatusKind::Saving;
        rt.save_error = None;
        (batch, queue::encode_update_b64(&merged))
    };

    let cb_doc_id = doc_id.to_owned();
    s.rpc.call::<wire::methods::DocUpdate>(
        (doc_id.to_owned(), merged_b64),
        move |s, res, tx| {
            if !s.doc_sync.channels.contains_key(&cb_doc_id) {
                return;
            }
            match res {
                Ok(()) => {
                    let now_ms = wall_now_ms();
                    let has_more = {
                        let ds = &mut s.doc_sync;
                        let Some(ch) = ds.channels.get_mut(&cb_doc_id) else {
                            return;
                        };
                        let doc_clone = ch.doc.clone();
                        let rt = ds
                            .runtime
                            .entry(cb_doc_id.clone())
                            .or_insert_with(|| ChannelRuntime::new(doc_clone, None));
                        ch.in_flight = false;
                        ch.last_saved_ms = now_ms;
                        rt.save_error = None;
                        rt.unconfirmed.extend(batch);
                        let dropped = queue::trim_unconfirmed(
                            &mut rt.unconfirmed,
                            queue::MAX_UNCONFIRMED_BYTES,
                        );
                        if dropped > 0 {
                            eprintln!(
                                "[doc_sync] unconfirmed updates over 1 MiB; dropped {dropped} oldest for {cb_doc_id}"
                            );
                        }
                        if ch.pending.is_empty() && ch.conn == DocConnectionState::Synced {
                            ch.save_status = SaveStatusKind::Saved;
                        }
                        !ch.pending.is_empty()
                            && ch.conn == DocConnectionState::Synced
                            && !rt.syncing
                            && !rt.terminally_closed
                    };
                    if has_more && s.conn == ConnState::Open {
                        flush_live_queue(s, &cb_doc_id, tx);
                    } else {
                        sync_wakes(s, tx);
                    }
                }
                Err(err) => {
                    if let Some(ch) = s.doc_sync.channels.get_mut(&cb_doc_id) {
                        ch.in_flight = false;
                    }
                    if let Some(reason) = refused_reason(&err) {
                        if let Some(ch) = s.doc_sync.channels.get_mut(&cb_doc_id) {
                            ch.pending.clear();
                        }
                        close_terminal(s, &cb_doc_id, reason);
                        sync_wakes(s, tx);
                        return;
                    }
                    if err.code == METHOD_NOT_FOUND_CODE {
                        close_terminal(s, &cb_doc_id, "Unavailable on this engine");
                        sync_wakes(s, tx);
                        return;
                    }
                    // Restore un-acked batch at the front of `pending` in FIFO order.
                    let now_ms = wall_now_ms();
                    let cur_gen = s.rpc.generation();
                    let closed = s
                        .doc_sync
                        .runtime
                        .get(&cb_doc_id)
                        .is_some_and(|rt| rt.terminally_closed);
                    if !closed {
                        let ds = &mut s.doc_sync;
                        if let Some(ch) = ds.channels.get_mut(&cb_doc_id) {
                            let mut restored = batch;
                            restored.append(&mut ch.pending);
                            ch.pending = restored;
                            if cur_gen != generation && ch.conn == DocConnectionState::Synced {
                                if let Some(rt) = ds.runtime.get_mut(&cb_doc_id) {
                                    if !rt.syncing && rt.flush_due_ms.is_none() {
                                        rt.flush_due_ms = Some(now_ms);
                                    }
                                }
                            }
                        }
                    }
                    // Only trigger retry if we're still on the same RPC generation (a new generation
                    // already started a fresh reconnect resync).
                    if cur_gen == generation {
                        handle_sync_failure(s, &cb_doc_id, &err.message, tx);
                    } else {
                        sync_wakes(s, tx);
                    }
                }
            }
        },
    );

    sync_wakes(s, tx);
}

fn handle_sync_failure(s: &mut State, doc_id: &str, err_msg: &str, tx: &mut Tx) {
    let socket_open = s.conn == ConnState::Open;
    let now_ms = wall_now_ms();
    {
        let ds = &mut s.doc_sync;
        let Some(ch) = ds.channels.get_mut(doc_id) else {
            return;
        };
        let doc_clone = ch.doc.clone();
        let rt = ds
            .runtime
            .entry(doc_id.to_owned())
            .or_insert_with(|| ChannelRuntime::new(doc_clone, None));
        if rt.terminally_closed {
            return;
        }
        rt.syncing = false;
        rt.flush_due_ms = None;
        ch.in_flight = false;
        if rt.save_error.is_none() {
            rt.save_error = Some(err_msg.to_owned());
        }
        ch.conn = DocConnectionState::Reconnecting;
        ch.save_status = if ch.pending.is_empty() {
            SaveStatusKind::Error(err_msg.to_owned())
        } else {
            SaveStatusKind::Offline(ch.pending.len())
        };
        rt.status = DocStatus::Offline {
            queued: ch.pending.len(),
        };
        eprintln!("[doc_sync] sync failed for {doc_id}: {err_msg}");

        // Z184-R2: if the socket stays open (e.g. `NotHub` while lease warms up), retry on
        // exponential backoff; if the socket is closed, wait for reconnect instead of spinning.
        if socket_open {
            rt.retries = rt.retries.saturating_add(1);
            let delay = queue::retry_delay_ms(doc_id, rt.retries);
            ch.retry_at_ms = Some(now_ms + delay);
        } else {
            ch.retry_at_ms = None;
        }
    }
    sync_wakes(s, tx);
}

fn close_terminal(s: &mut State, doc_id: &str, reason: &str) {
    let unsub_handle = {
        let ds = &mut s.doc_sync;
        let Some(ch) = ds.channels.get_mut(doc_id) else {
            return;
        };
        let doc_clone = ch.doc.clone();
        let rt = ds
            .runtime
            .entry(doc_id.to_owned())
            .or_insert_with(|| ChannelRuntime::new(doc_clone, None));
        let handle = ch.stream_handle.take();
        ch.conn = DocConnectionState::Error(reason.to_owned());
        ch.save_status = SaveStatusKind::Error(reason.to_owned());
        ch.retry_at_ms = None;
        ch.in_flight = false;
        rt.syncing = false;
        rt.flush_due_ms = None;
        rt.terminally_closed = true;
        rt.status = DocStatus::Closed {
            reason: reason.to_owned(),
        };
        handle
    };

    if let Some(handle) = unsub_handle {
        s.rpc.unsubscribe_stream(handle);
    }
}

fn handle_stream_item(s: &mut State, doc_id: &str, val: Value, tx: &mut Tx) {
    if !s.doc_sync.channels.contains_key(doc_id) {
        return;
    }

    let ev = match serde_json::from_value::<wire::types::DocEvent>(val) {
        Ok(ev) => ev,
        Err(err) => {
            eprintln!("[doc_sync] ignoring unparseable doc_subscribe item for {doc_id}: {err}");
            return;
        }
    };

    match ev {
        wire::types::DocEvent::Update { by: _, update } => {
            let decoded = queue::decode_update_b64(&update)
                .and_then(|raw| Update::decode_v1(&raw).map_err(|e| format!("{e}")));
            let parsed = match decoded {
                Ok(u) => u,
                Err(err) => {
                    eprintln!(
                        "[doc_sync] corrupt remote Update for {doc_id} ({err}); triggering resync"
                    );
                    start_sync(s, doc_id, true, tx);
                    return;
                }
            };

            let apply_err = {
                let Some(ch) = s.doc_sync.channels.get_mut(doc_id) else {
                    return;
                };
                let mut txn = ch.doc.transact_mut_with(DocOrigin::Engine.as_bytes());
                let res = txn.apply_update(parsed);
                drop(txn);
                if res.is_ok() {
                    if let Some(meta) = ch.meta.as_mut() {
                        meta.updated_ms = wall_now_ms().max(0.0) as u64;
                    }
                }
                res.err()
            };

            if let Some(err) = apply_err {
                eprintln!(
                    "[doc_sync] failed to apply remote Update for {doc_id} ({err}); triggering resync"
                );
                start_sync(s, doc_id, true, tx);
                return;
            }

            bump_revision(s, doc_id);
        }
        wire::types::DocEvent::Authored { blocks, by } => {
            let now_ms = wall_now_ms();
            {
                let ds = &mut s.doc_sync;
                let Some(ch) = ds.channels.get_mut(doc_id) else {
                    return;
                };
                let doc_clone = ch.doc.clone();
                let rt = ds
                    .runtime
                    .entry(doc_id.to_owned())
                    .or_insert_with(|| ChannelRuntime::new(doc_clone, None));
                if matches!(by, wire::types::Who::Agent { .. }) {
                    rt.agent_edits = rt.agent_edits.saturating_add(1);
                }
                rt.authored_log.push(AuthoredEvent {
                    blocks,
                    by,
                    at_ms: now_ms,
                });
                if rt.authored_log.len() > MAX_AUTHORED_LOG {
                    let excess = rt.authored_log.len() - MAX_AUTHORED_LOG;
                    rt.authored_log.drain(0..excess);
                }
            }
            bump_revision(s, doc_id);
        }
        wire::types::DocEvent::Awareness { state } => {
            let now_ms = wall_now_ms();
            let ds = &mut s.doc_sync;
            let Some(ch) = ds.channels.get_mut(doc_id) else {
                return;
            };
            let doc_clone = ch.doc.clone();
            let rt = ds
                .runtime
                .entry(doc_id.to_owned())
                .or_insert_with(|| ChannelRuntime::new(doc_clone, None));
            match awareness::apply_remote_b64(&mut rt.awareness_engine, doc_id, &state, now_ms) {
                Ok(derived) => apply_derived_awareness(ch, rt, derived),
                Err(err) => {
                    eprintln!("[doc_sync] ignoring malformed remote Awareness for {doc_id}: {err}");
                }
            }
        }
        wire::types::DocEvent::Meta { title } => {
            {
                let ds = &mut s.doc_sync;
                if let Some(ch) = ds.channels.get_mut(doc_id) {
                    if let Some(meta) = ch.meta.as_mut() {
                        meta.title = title.clone();
                    }
                }
                if let Some(rt) = ds.runtime.get_mut(doc_id) {
                    if let Some(wm) = rt.wire_meta.as_mut() {
                        wm.title = title;
                    }
                }
            }
            bump_revision(s, doc_id);
        }
        wire::types::DocEvent::Server { dual, server } => {
            if let Some(rt) = s.doc_sync.runtime.get_mut(doc_id) {
                rt.server = Some(server);
                rt.dual = dual;
            }
        }
        wire::types::DocEvent::Members { links, members } => {
            let ds = &mut s.doc_sync;
            if let Some(ch) = ds.channels.get_mut(doc_id) {
                if let Some(meta) = ch.meta.as_mut() {
                    meta.author_names.clear();
                    for member in &members {
                        meta.author_names
                            .insert(member.r#pub.clone(), member.name.clone());
                    }
                }
            }
            if let Some(rt) = ds.runtime.get_mut(doc_id) {
                if let Some(wm) = rt.wire_meta.as_mut() {
                    wm.links = links;
                    wm.members = members;
                }
                rt.sharing_version = rt.sharing_version.saturating_add(1);
            }
        }
        wire::types::DocEvent::Snapshot { label } => {
            if let Some(rt) = s.doc_sync.runtime.get_mut(doc_id) {
                rt.last_snapshot_label = Some(label);
            }
        }
        wire::types::DocEvent::Exported => {}
        wire::types::DocEvent::Closed { reason } => {
            // Release old subscription handle in the RPC worker so resync registers cleanly.
            let old_handle = s
                .doc_sync
                .channels
                .get_mut(doc_id)
                .and_then(|ch| ch.stream_handle.take());
            if let Some(handle) = old_handle {
                s.rpc.unsubscribe_stream(handle);
            }

            if is_recoverable_close_reason(&reason) {
                start_sync(s, doc_id, true, tx);
            } else {
                close_terminal(s, doc_id, &reason);
                sync_wakes(s, tx);
            }
        }
    }
}

/// Arm `DOC_SYNC_FLUSH` strictly when a synced channel has pending debounced edits and
/// `DOC_SYNC_RETRY` strictly when a `Reconnecting` channel has a retry deadline; cancel when idle.
fn sync_wakes(s: &mut State, tx: &mut Tx) {
    let now_ms = wall_now_ms();
    let socket_open = s.conn == ConnState::Open;

    let mut earliest_flush_ms: Option<f64> = None;
    let mut earliest_retry_ms: Option<f64> = None;

    if socket_open {
        for (doc_id, ch) in &s.doc_sync.channels {
            let Some(rt) = s.doc_sync.runtime.get(doc_id) else {
                continue;
            };
            if rt.terminally_closed {
                continue;
            }
            if ch.conn == DocConnectionState::Synced
                && !rt.syncing
                && !rt.read_only
                && !ch.in_flight
                && !ch.pending.is_empty()
            {
                if let Some(due) = rt.flush_due_ms {
                    earliest_flush_ms = Some(match earliest_flush_ms {
                        Some(cur) => cur.min(due),
                        None => due,
                    });
                }
            }
            if ch.conn == DocConnectionState::Reconnecting && !rt.syncing {
                if let Some(due) = ch.retry_at_ms {
                    earliest_retry_ms = Some(match earliest_retry_ms {
                        Some(cur) => cur.min(due),
                        None => due,
                    });
                }
            }
        }
    }

    match earliest_flush_ms {
        Some(target) => {
            let target_u64 = target.max(0.0).round() as u64;
            if s.doc_sync.flush_wake_armed_ms != Some(target_u64) {
                let wait_ms = (target - now_ms).max(1.0).ceil() as u64;
                tx.wake_after_key(wake_keys::DOC_SYNC_FLUSH, Duration::from_millis(wait_ms));
                s.doc_sync.flush_wake_armed_ms = Some(target_u64);
            }
        }
        None => {
            if s.doc_sync.flush_wake_armed_ms.take().is_some() {
                tx.cancel_wake(wake_keys::DOC_SYNC_FLUSH);
            }
        }
    }

    match earliest_retry_ms {
        Some(target) => {
            let target_u64 = target.max(0.0).round() as u64;
            if s.doc_sync.retry_wake_armed_ms != Some(target_u64) {
                let wait_ms = (target - now_ms).max(1.0).ceil() as u64;
                tx.wake_after_key(wake_keys::DOC_SYNC_RETRY, Duration::from_millis(wait_ms));
                s.doc_sync.retry_wake_armed_ms = Some(target_u64);
            }
        }
        None => {
            if s.doc_sync.retry_wake_armed_ms.take().is_some() {
                tx.cancel_wake(wake_keys::DOC_SYNC_RETRY);
            }
        }
    }
}
