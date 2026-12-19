//! Shared Yjs (`yrs 0.28.2`) document sync engine over engine RPC (`doc_open`, `doc_subscribe`,
//! `doc_update`, `doc_awareness`) plus offline update queue.
//!
//! Consumed by Notes (`crate::viewers::notes`, `crate::viewers::editor`), Boards
//! (`crate::viewers::board`), and Whiteboards (`crate::whiteboard`).
//!
//! Ports `crates/desktop/ui/src/lib/doc/provider.ts` and `lib/doc/queue.ts`.
//!
//! Owned by lane `doc-sync`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod awareness;
pub mod provider;
pub mod queue;

use std::collections::BTreeMap;

use rune::Tx;

use crate::app::State;
use crate::wire;

pub use awareness::{PeerPresence, RemoteAwareness};
pub use provider::{DocChannel, DocConnectionState, DocOrigin, DocSnapshotMeta, SaveStatusKind};
pub use queue::PendingUpdate;

/// Root state for all live `yrs::Doc` channels keyed by `doc_id`.
#[derive(Default)]
pub struct DocSyncState {
    pub channels: BTreeMap<String, DocChannel>,
    /// Global monotonically increasing revision bumped on any `yrs::Doc` mutation for view memos.
    pub revision: u64,
}

pub fn start(_s: &mut State) {}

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

/// Read-only access to the `yrs::Doc` of an open channel.
pub fn with_doc<R>(s: &State, doc_id: &str, f: impl FnOnce(&yrs::Doc) -> R) -> Option<R> {
    s.doc_sync.channels.get(doc_id).map(|ch| f(&ch.doc))
}

/// Current save status indicator for a document (`"Saved"` / `"Saving…"` / `"Offline"` / error).
pub fn save_status(s: &State, doc_id: &str) -> SaveStatusKind {
    s.doc_sync
        .channels
        .get(doc_id)
        .map(|ch| ch.save_status.clone())
        .unwrap_or(SaveStatusKind::Idle)
}
