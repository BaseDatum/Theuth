//! Shared Yjs (`yrs 0.28.2`) document sync engine over engine RPC (`doc_open`, `doc_subscribe`,
//! `doc_unsubscribe`, `doc_update`, `doc_awareness`, `doc_join`) plus offline update queue.
//!
//! Consumed by Notes (`crate::viewers::notes`, `crate::viewers::editor`), Boards
//! (`crate::viewers::board`), and Whiteboards (`crate::whiteboard`).
//!
//! Ports `crates/desktop/ui/src/lib/doc/provider.ts`, `lib/doc/queue.ts`, and awareness helpers
//! from `components/share/ParticipantStrip.tsx` / `components/editor/Editor.tsx`.
//!
//! Owned by lane `doc-sync`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod awareness;
pub mod provider;
pub mod queue;

use std::collections::BTreeMap;

use rune::Tx;

use crate::app::State;
use crate::rpc::RpcError;
use crate::wire;

pub use awareness::{AgentPresence, GuestUser, Participant, PeerPresence, RemoteAwareness};
pub use provider::{
    AuthoredEvent, DocChannel, DocConnectionState, DocOrigin, DocSnapshotMeta, DocStatus,
    SaveStatusKind,
};
pub use queue::PendingUpdate;

/// Root state for all live `yrs::Doc` channels keyed by `doc_id`.
#[derive(Default)]
pub struct DocSyncState {
    pub channels: BTreeMap<String, DocChannel>,
    /// Global monotonically increasing revision bumped on any `yrs::Doc` mutation for view memos.
    pub revision: u64,
    /// Per-channel runtime state (awareness engine, state-vector sync, debounce/retry timers).
    pub(crate) runtime: BTreeMap<String, provider::ChannelRuntime>,
    pub(crate) last_conn: Option<crate::rpc::ConnState>,
    pub(crate) last_rpc_gen: u64,
    pub(crate) next_seq: u64,
    pub(crate) flush_wake_armed_ms: Option<u64>,
    pub(crate) retry_wake_armed_ms: Option<u64>,
}

pub fn start(s: &mut State) {
    s.doc_sync.last_conn = Some(s.conn);
    s.doc_sync.last_rpc_gen = s.rpc.generation();
}

pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    provider::on_event(s, ev, tx);
}

pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    provider::poll(s, now, tx)
}

/// Ensure a document channel is open, hydrated (`doc_open`), and subscribed (`doc_subscribe`).
pub fn ensure_open(s: &mut State, doc_id: &str, tx: &mut Tx) {
    provider::ensure_open(s, doc_id, tx);
}

/// Ensure a document channel is open with an optional share-link [`GuestUser`] identity.
pub fn ensure_open_with_guest(
    s: &mut State,
    doc_id: &str,
    guest: Option<GuestUser>,
    tx: &mut Tx,
) {
    provider::ensure_open_with_guest(s, doc_id, guest, tx);
}

/// Decrement refcount or close a document channel and unsubscribe its RPC stream.
pub fn release(s: &mut State, doc_id: &str) {
    provider::release(s, doc_id);
}

/// Apply a local mutation to a document's `yrs::Doc`, encode the V1 diff as base64, enqueue it,
/// and flush via `doc_update`. Returns `true` if a non-empty update was emitted.
pub fn transact_local<F>(s: &mut State, doc_id: &str, origin: DocOrigin, f: F, tx: &mut Tx) -> bool
where
    F: FnOnce(&mut yrs::TransactionMut<'_>),
{
    provider::transact_local(s, doc_id, origin, f, tx)
}

/// Apply a pre-encoded local Yjs V1 update directly to an open channel, bump `revision`, enqueue
/// it, and schedule a debounced flush via `doc_update`.
pub fn apply_local_update(s: &mut State, doc_id: &str, update_bytes: Vec<u8>, tx: &mut Tx) -> bool {
    provider::apply_local_update(s, doc_id, update_bytes, tx)
}

/// Update local awareness fields and broadcast a `y-protocols` binary update via `doc_awareness`.
pub fn send_awareness(s: &mut State, doc_id: &str, payload: serde_json::Value) {
    provider::send_awareness(s, doc_id, payload);
}

/// Manually retry syncing a document (resets retry counter and starts a fresh `doc_open`).
pub fn retry(s: &mut State, doc_id: &str, tx: &mut Tx) {
    provider::retry(s, doc_id, tx);
}

/// Join a shared document via `methods::DocJoin` and open it with the server-assigned guest role.
pub fn join_doc(
    s: &mut State,
    doc_id: String,
    secret: String,
    name: Option<String>,
    on_done: impl FnOnce(&mut State, Result<wire::types::Joined, RpcError>, &mut Tx) + Send + 'static,
) {
    provider::join_doc(s, doc_id, secret, name, on_done);
}

/// Read-only access to the `yrs::Doc` of an open channel.
pub fn with_doc<R>(s: &State, doc_id: &str, f: impl FnOnce(&yrs::Doc) -> R) -> Option<R> {
    s.doc_sync.channels.get(doc_id).map(|ch| f(&ch.doc))
}

/// Read-only access to an open [`DocChannel`].
pub fn channel<'a>(s: &'a State, doc_id: &str) -> Option<&'a DocChannel> {
    s.doc_sync.channels.get(doc_id)
}

/// Current save status indicator for a document (`"Saved"` / `"Saving…"` / `"Offline"` / error).
pub fn save_status(s: &State, doc_id: &str) -> SaveStatusKind {
    s.doc_sync
        .channels
        .get(doc_id)
        .map(|ch| ch.save_status.clone())
        .unwrap_or(SaveStatusKind::Idle)
}

/// High-level provider lifecycle status matching `provider.ts` `DocStatus`.
pub fn doc_status(s: &State, doc_id: &str) -> Option<DocStatus> {
    s.doc_sync.runtime.get(doc_id).map(|rt| rt.status.clone())
}

/// Current agent presence editing this document, if any (`provider.ts` `agentPresence()`).
pub fn agent_presence(s: &State, doc_id: &str) -> Option<AgentPresence> {
    s.doc_sync
        .runtime
        .get(doc_id)
        .and_then(|rt| rt.agent_presence.clone())
}

/// Count of agent edits announced via `DocEvent::Authored` since this channel opened.
pub fn agent_edits(s: &State, doc_id: &str) -> u64 {
    s.doc_sync
        .runtime
        .get(doc_id)
        .map(|rt| rt.agent_edits)
        .unwrap_or(0)
}

/// Human awareness participants sorted local-first (`ParticipantStrip.tsx` `participants()`).
pub fn participants(s: &State, doc_id: &str) -> Vec<Participant> {
    s.doc_sync
        .runtime
        .get(doc_id)
        .map(|rt| rt.participants.clone())
        .unwrap_or_default()
}

/// Recent `DocEvent::Authored` events for UI reveal and hover attribution.
pub fn authored_events<'a>(s: &'a State, doc_id: &str) -> &'a [AuthoredEvent] {
    s.doc_sync
        .runtime
        .get(doc_id)
        .map(|rt| rt.authored_log.as_slice())
        .unwrap_or(&[])
}

/// Current `(server, dual)` serving engine ids (`184 §10.3, §4.4`).
pub fn server_info(s: &State, doc_id: &str) -> (Option<String>, Option<String>) {
    s.doc_sync
        .runtime
        .get(doc_id)
        .map(|rt| (rt.server.clone(), rt.dual.clone()))
        .unwrap_or((None, None))
}

/// Remote peer viewport `[x, y, zoom]` for whiteboard collaboration, if announced.
pub fn peer_viewport(s: &State, doc_id: &str, client_id: &str) -> Option<[f64; 3]> {
    s.doc_sync
        .runtime
        .get(doc_id)
        .and_then(|rt| rt.peer_viewports.get(client_id).copied())
}

/// Full wire `DocMeta` received from the most recent `doc_open` / `DocEvent::Members` / `Meta`.
pub fn wire_meta<'a>(s: &'a State, doc_id: &str) -> Option<&'a wire::types::DocMeta> {
    s.doc_sync
        .runtime
        .get(doc_id)
        .and_then(|rt| rt.wire_meta.as_ref())
}

/// Whether this channel is read-only (`Role::Viewer` or `DocKind::Source`).
pub fn is_read_only(s: &State, doc_id: &str) -> bool {
    s.doc_sync
        .runtime
        .get(doc_id)
        .is_some_and(|rt| rt.read_only)
}

/// Monotonic counter incremented on `DocEvent::Members` and `Event::DocumentSharing`.
pub fn sharing_version(s: &State, doc_id: &str) -> u64 {
    s.doc_sync
        .runtime
        .get(doc_id)
        .map(|rt| rt.sharing_version)
        .unwrap_or(0)
}
