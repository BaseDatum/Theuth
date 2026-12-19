//! Engine-backed `yrs::Doc` provider (`crates/desktop/ui/src/lib/doc/provider.ts`).
//!
//! Owned by lane `doc-sync`.

use std::collections::BTreeMap;

use rune::Tx;

use crate::app::State;
use crate::doc_sync::awareness::RemoteAwareness;
use crate::doc_sync::queue::PendingUpdate;
use crate::wire;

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

pub fn ensure_open(_s: &mut State, _doc_id: &str, _tx: &mut Tx) {
    todo!("lane doc-sync: open doc_open + doc_subscribe stream and hydrate yrs::Doc")
}

pub fn release(_s: &mut State, _doc_id: &str) {
    todo!("lane doc-sync: decrement ref_count and unsubscribe_stream when 0")
}

pub fn transact_local<F>(
    _s: &mut State,
    _doc_id: &str,
    _origin: DocOrigin,
    _f: F,
    _tx: &mut Tx,
) -> bool
where
    F: FnOnce(&mut yrs::TransactionMut<'_>),
{
    todo!("lane doc-sync: apply yrs transaction, encode V1 diff to base64, enqueue + flush")
}

pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}

pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}
