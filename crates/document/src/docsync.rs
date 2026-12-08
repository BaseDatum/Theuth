//! `theuth/docsync/1` ([`replica::ALPN_DOCSYNC`]): document persistence by Yjs state-vector sync.
//!
//! Instead of shipping whole `<id>.snapshot.yjs` files through the record-replica file mirror on
//! every edit burst, connected engines speak `theuth/docsync/1` directly:
//!
//! 1. **Connect & manifest** (lower peer id dials, as other mesh protocols do): both sides
//!    concurrently exchange a compact manifest of live documents (`DocId` → Yjs v1 `StateVector`
//!    and canonical `DeleteSet` hash). Once both manifests arrive, the peer is persisted as
//!    docsync-capable in `docsync_peers`.
//! 2. **Catch-up**: each side sends, for every document where the peer is behind,
//!    `encode_state_as_update_v1(&peer_sv)` (a diff), and for documents the peer lacks, the full
//!    Yjs state together with `meta.json` (so a fresh engine bootstraps through docsync alone).
//!    Frames are chunked so every wire frame stays `<= 4 MiB`.
//! 3. **Live**: when the actor snapshots a document (after `snapshot_quiet_ms`, size/count limit,
//!    or unload), it notifies docsync, which broadcasts the incremental update since each
//!    connected peer's last acknowledged state vector. Empty diffs are skipped so remote updates
//!    never echo back.
//! 4. **Mixed-version fallback**: `meta.json` keeps replicating through `doc_files`; `snapshot.yjs`
//!    stops being written to `documents/mirror/` only when every paired peer has completed a
//!    docsync handshake. Incoming mirror snapshots from older peers keep merging through the same
//!    factored [`DocumentActor::merge_foreign_yjs`] entry point.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use bytes::{Bytes, BytesMut};
use futures::stream::SplitSink;
use futures::{SinkExt as _, StreamExt as _};
use kameo::actor::ActorRef;
use kameo::message::{Context, Message};
use parking_lot::Mutex;
use replica::{ALPN_DOCSYNC, ByteStream, PeerEvent, PeerId, Transport};
use runtime::Runtime;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use tokio_util::sync::CancellationToken;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{ReadTxn, StateVector, Transact};

use crate::actor::DocumentActor;
use crate::meta::DocId;
use crate::store::{self, Applied, Store};

/// Largest wire frame accepted or sent on `theuth/docsync/1` (4 MiB).
pub const MAX_FRAME: usize = 4 * 1024 * 1024;
/// Maximum payload bytes per chunked frame (leaves headroom for tag, postcard, doc id, SV, meta).
pub const CHUNK_PAYLOAD_MAX: usize = 3 * 1024 * 1024;
/// Maximum reassembled payload size for a single chunked update (32 MiB).
const MAX_REASSEMBLED_BYTES: usize = 32 * 1024 * 1024;
/// Maximum concurrent in-flight chunked transfers on one stream.
const MAX_INFLIGHT_TRANSFERS: usize = 16;
/// Handshake (manifest exchange) timeout.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// Per-frame write timeout so a wedged peer cannot stall a writer forever.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// How often `serve` refreshes paired peers from `mesh::Mesh`.
const PEER_POLL: Duration = Duration::from_secs(30);

#[cfg(not(test))]
const BACKOFF_MIN: Duration = Duration::from_secs(1);
#[cfg(test)]
const BACKOFF_MIN: Duration = Duration::from_millis(50);

#[cfg(not(test))]
const BACKOFF_MAX: Duration = Duration::from_secs(60);
#[cfg(test)]
const BACKOFF_MAX: Duration = Duration::from_millis(500);

#[cfg(not(test))]
const MIN_HEALTHY_CONN: Duration = Duration::from_secs(10);
#[cfg(test)]
const MIN_HEALTHY_CONN: Duration = Duration::from_millis(500);

// ---------------------------------------------------------------------------------------------
// Wire protocol
// ---------------------------------------------------------------------------------------------

/// One document entry in a [`Msg::Manifest`] frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    /// Document id (`DocId` text).
    pub doc: String,
    /// Yjs v1 state vector (`StateVector::encode_v1()`).
    pub sv: Vec<u8>,
    /// Canonical delete-set hash (`0` when empty).
    pub ds_hash: u64,
}

/// Every message on a `theuth/docsync/1` stream. Framed as `LengthDelimitedCodec` (`<= 4 MiB`)
/// with 1 tag byte + postcard payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Msg {
    /// Tag 0: one chunk of the sender's manifest. `done == true` terminates the manifest.
    Manifest {
        /// Entries in this chunk.
        entries: Vec<ManifestEntry>,
        /// `true` on the final chunk of the manifest (even when `entries` is empty).
        done: bool,
    },
    /// Tag 1: a complete (single-frame) document update (diff or full state).
    Update {
        /// Document id.
        doc: String,
        /// Yjs v1 update bytes (diff against peer's SV, or full state when peer lacks the doc).
        update: Vec<u8>,
        /// Optional `meta.json` bytes (included when peer lacks the doc so fresh engines bootstrap).
        meta: Option<Vec<u8>>,
        /// Sender's current Yjs v1 state vector for `doc`.
        sv: Vec<u8>,
        /// Sender's current canonical delete-set hash for `doc`.
        ds_hash: u64,
    },
    /// Tag 2: one chunk of a large document update (split so every frame is `<= 4 MiB`).
    UpdateChunk {
        /// Document id.
        doc: String,
        /// Per-stream unique transfer id.
        transfer_id: u64,
        /// 0-based chunk index.
        seq: u32,
        /// Total chunk count (`>= 1`).
        total: u32,
        /// Slice of the Yjs v1 update bytes.
        data: Vec<u8>,
        /// Optional `meta.json` bytes (carried on `seq == 0` when peer lacks the doc).
        meta: Option<Vec<u8>>,
        /// Sender's current Yjs v1 state vector (carried on final chunk).
        sv: Vec<u8>,
        /// Sender's current canonical delete-set hash (carried on final chunk).
        ds_hash: u64,
    },
    /// Tag 3: receiver acknowledges applying (or already holding) `doc` at `(sv, ds_hash)`.
    Ack {
        /// Document id.
        doc: String,
        /// Receiver's post-apply Yjs v1 state vector.
        sv: Vec<u8>,
        /// Receiver's post-apply canonical delete-set hash.
        ds_hash: u64,
    },
}

impl Msg {
    /// Stable tag byte for each variant.
    pub fn tag(&self) -> u8 {
        match self {
            Self::Manifest { .. } => 0,
            Self::Update { .. } => 1,
            Self::UpdateChunk { .. } => 2,
            Self::Ack { .. } => 3,
        }
    }

    /// Encode as `tag || postcard(self)`.
    pub fn encode(&self) -> anyhow::Result<Bytes> {
        let body = postcard::to_allocvec(self)?;
        let mut out = BytesMut::with_capacity(1 + body.len());
        out.extend_from_slice(&[self.tag()]);
        out.extend_from_slice(&body);
        anyhow::ensure!(
            out.len() <= MAX_FRAME,
            "docsync frame {} bytes exceeds MAX_FRAME ({MAX_FRAME})",
            out.len()
        );
        Ok(out.freeze())
    }

    /// Decode `tag || postcard(self)` and verify the tag matches.
    pub fn decode(frame: &[u8]) -> anyhow::Result<Self> {
        let (&tag, body) = frame
            .split_first()
            .ok_or_else(|| anyhow::anyhow!("empty docsync frame"))?;
        let msg: Self = postcard::from_bytes(body)?;
        anyhow::ensure!(
            msg.tag() == tag,
            "docsync frame tag {tag} does not match variant {}",
            msg.tag()
        );
        Ok(msg)
    }
}

/// Length-delimited codec for `theuth/docsync/1` (frames `<= 4 MiB`).
pub fn framed(stream: Box<dyn ByteStream>) -> Framed<Box<dyn ByteStream>, LengthDelimitedCodec> {
    Framed::new(
        stream,
        LengthDelimitedCodec::builder()
            .max_frame_length(MAX_FRAME)
            .new_codec(),
    )
}

type WireSink = SplitSink<Framed<Box<dyn ByteStream>, LengthDelimitedCodec>, Bytes>;

// ---------------------------------------------------------------------------------------------
// Counters & Handle
// ---------------------------------------------------------------------------------------------

/// Per-process docsync traffic counters (used in diagnostics and tests).
#[derive(Debug, Default)]
pub struct DocSyncCounters {
    /// Total Yjs update payload bytes sent (`Update` + `UpdateChunk` payloads).
    pub update_bytes_sent: AtomicU64,
    /// Total Yjs update payload bytes received.
    pub update_bytes_recv: AtomicU64,
    /// Total document updates sent (a chunked transfer counts as 1 update).
    pub updates_sent: AtomicU64,
    /// Total document updates received.
    pub updates_recv: AtomicU64,
    /// Total completed handshakes.
    pub handshakes: AtomicU64,
    /// Closed-doc manifest lookups served from the `(sv_v1, ds_hash)` cache without Yjs decode.
    pub manifest_cache_hits: AtomicU64,
    /// Closed-doc manifest lookups that required loading and Yjs-decoding from disk.
    pub manifest_cache_misses: AtomicU64,
    /// Outbound document updates skipped because they exceeded `MAX_REASSEMBLED_BYTES`.
    pub oversized_skipped: AtomicU64,
}

#[derive(Clone, Debug)]
struct PeerDocState {
    sv: StateVector,
    ds_hash: u64,
}

struct PeerHandle {
    epoch: u64,
    live_tx: mpsc::UnboundedSender<DocId>,
    cancel: CancellationToken,
    /// `true` once the manifest handshake has completed.
    ready: bool,
}

#[cfg(test)]
struct ManifestGate {
    registered_tx: Option<tokio::sync::oneshot::Sender<()>>,
    proceed_rx: Option<tokio::sync::oneshot::Receiver<()>>,
}

struct Hub {
    actor: ActorRef<DocumentActor>,
    store: Store,
    counters: Arc<DocSyncCounters>,
    next_epoch: AtomicU64,
    peers: Mutex<HashMap<PeerId, PeerHandle>>,
    /// Docs already logged at WARN level for exceeding `MAX_REASSEMBLED_BYTES`.
    oversized_warned: Mutex<HashSet<DocId>>,
    #[cfg(test)]
    manifest_gate: Mutex<Option<ManifestGate>>,
}

impl Hub {
    fn register_peer(
        &self,
        peer: &PeerId,
        live_tx: mpsc::UnboundedSender<DocId>,
        cancel: CancellationToken,
    ) -> u64 {
        let epoch = self.next_epoch.fetch_add(1, Relaxed) + 1;
        let mut map = self.peers.lock();
        if let Some(prev) = map.insert(
            peer.clone(),
            PeerHandle {
                epoch,
                live_tx,
                cancel,
                ready: false,
            },
        ) {
            prev.cancel.cancel();
        }
        epoch
    }

    fn mark_peer_ready(&self, peer: &PeerId, epoch: u64) {
        let mut map = self.peers.lock();
        if let Some(p) = map.get_mut(peer)
            && p.epoch == epoch
        {
            p.ready = true;
        }
    }

    fn unregister_peer(&self, peer: &PeerId, epoch: u64) {
        let mut map = self.peers.lock();
        if map.get(peer).is_some_and(|p| p.epoch == epoch) {
            map.remove(peer);
        }
    }

    fn notify_updated(&self, doc: DocId) {
        let map = self.peers.lock();
        for p in map.values() {
            let _ = p.live_tx.send(doc.clone());
        }
    }

    fn notify_updated_except(&self, doc: DocId, skip: &PeerId) {
        let map = self.peers.lock();
        for (peer, p) in map.iter() {
            if peer != skip {
                let _ = p.live_tx.send(doc.clone());
            }
        }
    }

    fn connected_peers(&self) -> Vec<PeerId> {
        self.peers
            .lock()
            .iter()
            .filter(|(_, p)| p.ready)
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn warn_oversized_once(&self, peer: &PeerId, doc: &DocId, bytes: usize) {
        if self.oversized_warned.lock().insert(doc.clone()) {
            tracing::warn!(
                peer = %peer,
                doc = %doc,
                bytes,
                max = MAX_REASSEMBLED_BYTES,
                "docsync: skipping update exceeding MAX_REASSEMBLED_BYTES"
            );
        }
    }
}

/// Cloneable handle held by [`DocumentActor`] and returned by [`serve_on`].
#[derive(Clone)]
pub struct DocSyncHandle {
    hub: Arc<Hub>,
}

impl DocSyncHandle {
    /// Broadcast a document's new state to every connected docsync peer.
    pub fn notify_updated(&self, doc: DocId) {
        self.hub.notify_updated(doc);
    }

    /// Traffic counters for this docsync instance.
    pub fn counters(&self) -> &Arc<DocSyncCounters> {
        &self.hub.counters
    }

    /// Peers that currently have an active post-handshake docsync stream.
    pub fn connected_peers(&self) -> Vec<PeerId> {
        self.hub.connected_peers()
    }

    /// Whether `peer` currently has an active post-handshake docsync stream.
    pub fn is_peer_connected(&self, peer: &PeerId) -> bool {
        self.hub.peers.lock().get(peer).is_some_and(|p| p.ready)
    }
}

// ---------------------------------------------------------------------------------------------
// Actor messages for docsync
// ---------------------------------------------------------------------------------------------

/// `tell`: attach the [`DocSyncHandle`] to [`DocumentActor`] so snapshots broadcast live.
pub struct SetDocSync(pub DocSyncHandle);

impl Message<SetDocSync> for DocumentActor {
    type Reply = ();

    async fn handle(&mut self, m: SetDocSync, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.docsync = Some(m.0);
    }
}

/// `ask` → `(sv_v1, ds_hash)` for every currently open document in RAM.
struct DocSyncOpenStates;

#[derive(kameo::Reply)]
struct OpenStatesReply(HashMap<DocId, (Vec<u8>, u64)>);

impl Message<DocSyncOpenStates> for DocumentActor {
    type Reply = OpenStatesReply;

    async fn handle(
        &mut self,
        _: DocSyncOpenStates,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        OpenStatesReply(
            self.open
                .iter()
                .map(|(id, o)| {
                    let (sv, ds_hash) = store::doc_state_summary(&o.doc);
                    (id.clone(), (sv.encode_v1(), ds_hash))
                })
                .collect(),
        )
    }
}

/// Encoded Yjs update ready to send to a peer.
#[derive(Clone, Debug)]
pub struct EncodedUpdate {
    /// Yjs v1 update bytes (diff against peer SV or full state).
    pub update: Vec<u8>,
    /// Optional serialized `meta.json` bytes for peer bootstrap.
    pub meta: Option<Vec<u8>>,
    /// Sender's current Yjs v1 state vector.
    pub sv: Vec<u8>,
    /// Sender's current canonical delete-set hash.
    pub ds_hash: u64,
}

/// Reply to [`DocSyncEncode`].
#[derive(kameo::Reply)]
pub enum DocSyncEncodeReply {
    /// Document is open in the actor; `None` means `needs_send == false` (skip).
    Open(Option<EncodedUpdate>),
    /// Document is not currently open in the actor; load and encode off-actor.
    Closed,
}

/// `ask` → encode a diff (or full state + optional `meta.json`) if `doc` is currently open.
pub struct DocSyncEncode {
    /// Document to encode.
    pub doc: DocId,
    /// Peer's last known Yjs v1 state vector, if any.
    pub peer_sv: Option<Vec<u8>>,
    /// Peer's last known canonical delete-set hash, if any.
    pub peer_ds_hash: Option<u64>,
    /// Whether to attach serialized `meta.json` for peer bootstrap.
    pub need_meta: bool,
}

impl Message<DocSyncEncode> for DocumentActor {
    type Reply = DocSyncEncodeReply;

    async fn handle(
        &mut self,
        m: DocSyncEncode,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let Some(o) = self.open.get(&m.doc) else {
            return DocSyncEncodeReply::Closed;
        };
        let (our_sv, our_ds_hash) = store::doc_state_summary(&o.doc);
        let peer_sv = m
            .peer_sv
            .as_deref()
            .and_then(|raw| StateVector::decode_v1(raw).ok());
        if let (Some(psv), Some(pds)) = (&peer_sv, m.peer_ds_hash)
            && !needs_send(&our_sv, our_ds_hash, psv, pds)
        {
            return DocSyncEncodeReply::Open(None);
        }
        let target_sv = peer_sv.unwrap_or_default();
        let update = o.doc.transact().encode_state_as_update_v1(&target_sv);
        let meta = if m.need_meta {
            serde_json::to_vec_pretty(&o.meta).ok()
        } else {
            None
        };
        DocSyncEncodeReply::Open(Some(EncodedUpdate {
            update,
            meta,
            sv: our_sv.encode_v1(),
            ds_hash: our_ds_hash,
        }))
    }
}

/// Reply to [`ApplyDocSync`].
#[derive(kameo::Reply)]
pub struct ApplyDocSyncReply {
    /// How the incoming update was applied to the local store/actor.
    pub applied: Applied,
    /// Post-merge `(sv_v1, ds_hash)` when the document exists locally.
    pub state: Option<(Vec<u8>, u64)>,
}

/// `ask` → merge an incoming docsync update through [`DocumentActor::merge_foreign_yjs`].
pub struct ApplyDocSync {
    /// Target document id.
    pub doc: DocId,
    /// Yjs v1 update bytes (diff or full state).
    pub update: Vec<u8>,
    /// Optional serialized `meta.json` bytes for peer bootstrap/merge.
    pub meta: Option<Vec<u8>>,
}

impl Message<ApplyDocSync> for DocumentActor {
    type Reply = Result<ApplyDocSyncReply, String>;

    async fn handle(&mut self, m: ApplyDocSync, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (applied, state) = self
            .merge_foreign_yjs(&m.doc, &m.update, m.meta.as_deref(), false)
            .await?;
        let state = state.map(|(sv, ds)| (sv.encode_v1(), ds));
        Ok(ApplyDocSyncReply { applied, state })
    }
}

// ---------------------------------------------------------------------------------------------
// State-vector comparison & encoding helpers
// ---------------------------------------------------------------------------------------------

/// Whether our `(our_sv, our_ds_hash)` holds state that `(peer_sv, peer_ds_hash)` may lack.
pub(crate) fn needs_send(
    our_sv: &StateVector,
    our_ds_hash: u64,
    peer_sv: &StateVector,
    peer_ds_hash: u64,
) -> bool {
    let sv_ahead = our_sv
        .iter()
        .any(|(client, &clock)| clock > peer_sv.get(client));
    sv_ahead || (our_ds_hash != peer_ds_hash && our_ds_hash != 0)
}

/// Build the full local manifest (live, non-deleted documents: open docs from RAM, closed docs
/// served from the store's on-disk-identity cache or loaded off-actor in `spawn_blocking`).
async fn build_manifest(
    actor: &ActorRef<DocumentActor>,
    store: &Store,
    counters: &DocSyncCounters,
) -> anyhow::Result<Vec<ManifestEntry>> {
    let OpenStatesReply(open_states) = actor
        .ask(DocSyncOpenStates)
        .await
        .map_err(|e| anyhow::anyhow!("docsync open states: {e}"))?;
    let deleted = store.deleted_ids().await?;
    let store_clone = store.clone();
    let (entries, dirty, hits, misses) = tokio::task::spawn_blocking(move || {
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        let mut dirty = Vec::new();
        let mut hits = 0u64;
        let mut misses = 0u64;
        for (id, (sv, ds_hash)) in &open_states {
            if deleted.contains(id) {
                continue;
            }
            seen.insert(id.clone());
            entries.push(ManifestEntry {
                doc: id.0.clone(),
                sv: sv.clone(),
                ds_hash: *ds_hash,
            });
        }
        for id in store_clone.live_disk_ids() {
            if deleted.contains(&id) || seen.contains(&id) {
                continue;
            }
            let identity = store_clone.disk_identity(&id);
            if let Some((sv, ds_hash)) = store_clone.manifest_cache_get(&id, identity) {
                hits += 1;
                entries.push(ManifestEntry {
                    doc: id.0,
                    sv,
                    ds_hash,
                });
                continue;
            }
            match store_clone.load(&id) {
                Ok(loaded) => {
                    misses += 1;
                    let (sv, ds_hash) = store::doc_state_summary(&loaded.doc);
                    let sv_bytes = sv.encode_v1();
                    // Re-check identity after load so a concurrent write never poisons the cache.
                    if store_clone.disk_identity(&id) == identity {
                        let cached = store::CachedDocState {
                            identity,
                            sv: sv_bytes.clone(),
                            ds_hash,
                        };
                        store_clone.manifest_cache_put_mem(&id, cached.clone());
                        dirty.push((id.clone(), cached));
                    }
                    entries.push(ManifestEntry {
                        doc: id.0,
                        sv: sv_bytes,
                        ds_hash,
                    });
                }
                Err(e) => {
                    tracing::warn!(doc = %id, error = %e, "docsync: skipping unreadable doc in manifest");
                }
            }
        }
        (entries, dirty, hits, misses)
    })
    .await
    .context("docsync manifest task panicked")?;
    counters.manifest_cache_hits.fetch_add(hits, Relaxed);
    counters.manifest_cache_misses.fetch_add(misses, Relaxed);
    if !dirty.is_empty()
        && let Err(e) = store.manifest_cache_persist(&dirty).await
    {
        tracing::warn!(error = %e, "docsync: failed to persist manifest cache");
    }
    Ok(entries)
}

/// Encode a diff (or full state + `meta.json` when `need_meta`) for `doc`, reading from RAM if
/// open in the actor or loading from disk off-actor if closed.
async fn encode_doc_update(
    actor: &ActorRef<DocumentActor>,
    store: &Store,
    doc: &DocId,
    peer_state: Option<&PeerDocState>,
) -> anyhow::Result<Option<EncodedUpdate>> {
    let (peer_sv_bytes, peer_ds_hash, need_meta) = match peer_state {
        Some(ps) => (Some(ps.sv.encode_v1()), Some(ps.ds_hash), false),
        None => (None, None, true),
    };
    match actor
        .ask(DocSyncEncode {
            doc: doc.clone(),
            peer_sv: peer_sv_bytes.clone(),
            peer_ds_hash,
            need_meta,
        })
        .await
        .map_err(|e| anyhow::anyhow!("docsync encode: {e}"))?
    {
        DocSyncEncodeReply::Open(opt) => Ok(opt),
        DocSyncEncodeReply::Closed => {
            if store.is_deleted(doc).await? {
                return Ok(None);
            }
            let store_clone = store.clone();
            let doc_clone = doc.clone();
            let peer_sv = peer_state.map(|ps| ps.sv.clone());
            tokio::task::spawn_blocking(move || -> anyhow::Result<Option<EncodedUpdate>> {
                let meta = if need_meta {
                    match store_clone.read_meta_raw(&doc_clone)? {
                        Some(m) => Some(m),
                        None => return Ok(None),
                    }
                } else {
                    None
                };
                let loaded = match store_clone.load(&doc_clone) {
                    Ok(l) => l,
                    Err(_) => return Ok(None),
                };
                let (our_sv, our_ds_hash) = store::doc_state_summary(&loaded.doc);
                if let (Some(psv), Some(pds)) = (&peer_sv, peer_ds_hash)
                    && !needs_send(&our_sv, our_ds_hash, psv, pds)
                {
                    return Ok(None);
                }
                let target_sv = peer_sv.unwrap_or_default();
                let update = loaded.doc.transact().encode_state_as_update_v1(&target_sv);
                Ok(Some(EncodedUpdate {
                    update,
                    meta,
                    sv: our_sv.encode_v1(),
                    ds_hash: our_ds_hash,
                }))
            })
            .await
            .context("docsync closed encode task panicked")?
        }
    }
}

/// Split `entries` into `Msg::Manifest` frames, each strictly `<= MAX_FRAME`.
pub(crate) fn chunk_manifest(entries: Vec<ManifestEntry>) -> Vec<Msg> {
    if entries.is_empty() {
        return vec![Msg::Manifest {
            entries: Vec::new(),
            done: true,
        }];
    }
    let mut frames = Vec::new();
    let mut batch = Vec::new();
    let mut approx_bytes = 0usize;
    for entry in entries {
        let entry_bytes = entry.doc.len() + entry.sv.len() + 32;
        if !batch.is_empty() && approx_bytes + entry_bytes > CHUNK_PAYLOAD_MAX {
            frames.push(Msg::Manifest {
                entries: std::mem::take(&mut batch),
                done: false,
            });
            approx_bytes = 0;
        }
        approx_bytes += entry_bytes;
        batch.push(entry);
    }
    frames.push(Msg::Manifest {
        entries: batch,
        done: true,
    });
    frames
}

/// Build wire frame(s) for one document update, automatically chunking if the encoded frame
/// exceeds `CHUNK_PAYLOAD_MAX` (or `MAX_FRAME`).
pub(crate) fn build_update_frames(
    doc: &str,
    update: Vec<u8>,
    meta: Option<Vec<u8>>,
    sv: Vec<u8>,
    ds_hash: u64,
    next_transfer_id: &mut u64,
) -> anyhow::Result<Vec<Bytes>> {
    anyhow::ensure!(
        update.len() <= MAX_REASSEMBLED_BYTES,
        "docsync update {} bytes exceeds MAX_REASSEMBLED_BYTES ({MAX_REASSEMBLED_BYTES})",
        update.len()
    );
    let meta_len = meta.as_ref().map_or(0, Vec::len);
    if update.len() + meta_len + sv.len() + doc.len() + 64 <= CHUNK_PAYLOAD_MAX {
        let msg = Msg::Update {
            doc: doc.to_owned(),
            update,
            meta,
            sv,
            ds_hash,
        };
        if let Ok(encoded) = msg.encode() {
            return Ok(vec![encoded]);
        }
        // Unreachable under normal overhead; fall through to chunking if encoding still exceeded.
        let Msg::Update {
            doc,
            update,
            meta,
            sv,
            ds_hash,
        } = msg
        else {
            unreachable!()
        };
        return chunk_update_frames(&doc, &update, meta, &sv, ds_hash, next_transfer_id);
    }
    chunk_update_frames(doc, &update, meta, &sv, ds_hash, next_transfer_id)
}

fn chunk_update_frames(
    doc: &str,
    update: &[u8],
    mut meta: Option<Vec<u8>>,
    sv: &[u8],
    ds_hash: u64,
    next_transfer_id: &mut u64,
) -> anyhow::Result<Vec<Bytes>> {
    *next_transfer_id = next_transfer_id.wrapping_add(1);
    let transfer_id = *next_transfer_id;
    let slice_max = CHUNK_PAYLOAD_MAX.min(MAX_FRAME - 512 * 1024);
    let slices: Vec<&[u8]> = if update.is_empty() {
        vec![&[]]
    } else {
        update.chunks(slice_max).collect()
    };
    let total = u32::try_from(slices.len()).context("too many chunks")?;
    let mut frames = Vec::with_capacity(slices.len());
    for (idx, chunk) in slices.into_iter().enumerate() {
        let seq = idx as u32;
        let is_last = seq + 1 == total;
        let msg = Msg::UpdateChunk {
            doc: doc.to_owned(),
            transfer_id,
            seq,
            total,
            data: chunk.to_vec(),
            meta: if seq == 0 { meta.take() } else { None },
            sv: if is_last { sv.to_vec() } else { Vec::new() },
            ds_hash: if is_last { ds_hash } else { 0 },
        };
        frames.push(msg.encode()?);
    }
    Ok(frames)
}

async fn write_frame(sink: &mut WireSink, frame: Bytes) -> anyhow::Result<()> {
    tokio::time::timeout(WRITE_TIMEOUT, sink.send(frame))
        .await
        .context("docsync write timed out")?
        .context("docsync write failed")
}

/// Send one encoded document update, or warn once and skip it if it exceeds
/// `MAX_REASSEMBLED_BYTES` so the receiver never tears down the stream in a reconnect loop.
async fn send_encoded_update(
    hub: &Hub,
    peer: &PeerId,
    doc_id: &DocId,
    enc: EncodedUpdate,
    sink: &mut WireSink,
    transfer_id: &mut u64,
) -> anyhow::Result<bool> {
    if enc.update.len() > MAX_REASSEMBLED_BYTES {
        hub.warn_oversized_once(peer, doc_id, enc.update.len());
        hub.counters.oversized_skipped.fetch_add(1, Relaxed);
        return Ok(false);
    }
    let payload_len = enc.update.len() as u64;
    let frames = build_update_frames(
        doc_id.as_str(),
        enc.update,
        enc.meta,
        enc.sv,
        enc.ds_hash,
        transfer_id,
    )?;
    for f in frames {
        write_frame(sink, f).await?;
    }
    hub.counters
        .update_bytes_sent
        .fetch_add(payload_len, Relaxed);
    hub.counters.updates_sent.fetch_add(1, Relaxed);
    Ok(true)
}

// ---------------------------------------------------------------------------------------------
// Stream lifecycle: handshake + concurrent reader & writer
// ---------------------------------------------------------------------------------------------

struct PeerGuard {
    hub: Arc<Hub>,
    peer: PeerId,
    epoch: u64,
}

impl Drop for PeerGuard {
    fn drop(&mut self) {
        self.hub.unregister_peer(&self.peer, self.epoch);
    }
}

struct PartialTransfer {
    doc: String,
    expected_seq: u32,
    total: u32,
    buf: Vec<u8>,
    meta: Option<Vec<u8>>,
}

async fn run_stream(
    hub: Arc<Hub>,
    peer: PeerId,
    stream: Box<dyn ByteStream>,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    let (mut sink, mut source) = framed(stream).split();

    // Subscribe to live notifications BEFORE building the manifest so any document created or
    // snapshotted while building the manifest or handshaking is queued in `live_rx` rather than
    // silently missed.
    let stream_cancel = shutdown.child_token();
    let (live_tx, mut live_rx) = mpsc::unbounded_channel::<DocId>();
    let epoch = hub.register_peer(&peer, live_tx, stream_cancel.clone());
    let _guard = PeerGuard {
        hub: hub.clone(),
        peer: peer.clone(),
        epoch,
    };

    #[cfg(test)]
    {
        let gate = hub.manifest_gate.lock().take();
        if let Some(mut gate) = gate {
            if let Some(tx) = gate.registered_tx.take() {
                let _ = tx.send(());
            }
            if let Some(rx) = gate.proceed_rx.take() {
                let _ = rx.await;
            }
        }
    }

    // Step 1: build our manifest and exchange manifests concurrently so neither side wedges on a
    // full transport window.
    let local_manifest = build_manifest(&hub.actor, &hub.store, &hub.counters).await?;
    let local_by_id: Vec<(DocId, StateVector, u64)> = local_manifest
        .iter()
        .filter_map(|e| {
            let id = DocId::parse(&e.doc)?;
            let sv = StateVector::decode_v1(&e.sv).ok()?;
            Some((id, sv, e.ds_hash))
        })
        .collect();
    let manifest_frames: Vec<Bytes> = chunk_manifest(local_manifest)
        .into_iter()
        .map(|m| m.encode())
        .collect::<anyhow::Result<Vec<_>>>()?;

    let send_manifest = async {
        for frame in manifest_frames {
            write_frame(&mut sink, frame).await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    let recv_manifest = async {
        let mut peer_map: HashMap<DocId, PeerDocState> = HashMap::new();
        loop {
            let raw = source
                .next()
                .await
                .ok_or_else(|| anyhow::anyhow!("peer closed during manifest exchange"))?
                .context("manifest read error")?;
            match Msg::decode(&raw)? {
                Msg::Manifest { entries, done } => {
                    for e in entries {
                        let Some(id) = DocId::parse(&e.doc) else {
                            continue;
                        };
                        let Ok(sv) = StateVector::decode_v1(&e.sv) else {
                            continue;
                        };
                        peer_map.insert(
                            id,
                            PeerDocState {
                                sv,
                                ds_hash: e.ds_hash,
                            },
                        );
                    }
                    if done {
                        return Ok::<HashMap<DocId, PeerDocState>, anyhow::Error>(peer_map);
                    }
                }
                other => {
                    anyhow::bail!(
                        "unexpected frame during manifest handshake: tag {}",
                        other.tag()
                    );
                }
            }
        }
    };

    let peer_manifest = tokio::select! {
        _ = stream_cancel.cancelled() => return Ok(()),
        res = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
            let (send_res, recv_res) = tokio::join!(send_manifest, recv_manifest);
            send_res?;
            recv_res
        }) => res.context("docsync handshake timed out")??,
    };

    // Handshake complete: persist that `peer` proves docsync support and mark the stream ready.
    hub.mark_peer_ready(&peer, epoch);
    if let Err(e) = hub.store.mark_peer_docsync(&peer.0).await {
        tracing::warn!(peer = %peer, error = %e, "docsync: failed to persist peer capability");
    }
    hub.counters.handshakes.fetch_add(1, Relaxed);
    tracing::info!(
        peer = %peer,
        local_docs = local_by_id.len(),
        peer_docs = peer_manifest.len(),
        "docsync: handshake complete"
    );

    let peer_acked: Arc<Mutex<HashMap<DocId, PeerDocState>>> = Arc::new(Mutex::new(peer_manifest));
    let (ack_tx, mut ack_rx) = mpsc::unbounded_channel::<Msg>();

    // Determine initial catch-up set from manifest comparison.
    let catchup_docs: Vec<DocId> = {
        let acked = peer_acked.lock();
        local_by_id
            .into_iter()
            .filter_map(|(id, our_sv, our_ds)| match acked.get(&id) {
                None => Some(id),
                Some(ps) if needs_send(&our_sv, our_ds, &ps.sv, ps.ds_hash) => Some(id),
                Some(_) => None,
            })
            .collect()
    };

    // Step 2: run writer (catch-up → live + ACKs) and reader (incoming updates + ACKs) side by side.
    let writer_hub = hub.clone();
    let writer_acked = peer_acked.clone();
    let writer_cancel = stream_cancel.clone();
    let writer_peer = peer.clone();
    let writer = async move {
        let mut transfer_id = 0u64;
        // Track the post-send state of each doc shipped during catch-up so the post-catchup
        // drain of `live_rx` skips notifications already covered while still shipping any edit
        // that landed after catch-up encoded that doc.
        let mut catchup_sent: HashMap<DocId, PeerDocState> = HashMap::new();
        // Catch-up pass (interleaving ACKs promptly so neither side stalls).
        for doc_id in catchup_docs {
            while let Ok(ack) = ack_rx.try_recv() {
                write_frame(&mut sink, ack.encode()?).await?;
            }
            if writer_cancel.is_cancelled() {
                return Ok::<(), anyhow::Error>(());
            }
            let ps = writer_acked.lock().get(&doc_id).cloned();
            if let Some(enc) =
                encode_doc_update(&writer_hub.actor, &writer_hub.store, &doc_id, ps.as_ref())
                    .await?
            {
                let sent_sv = StateVector::decode_v1(&enc.sv).ok();
                let sent_ds = enc.ds_hash;
                if send_encoded_update(
                    &writer_hub,
                    &writer_peer,
                    &doc_id,
                    enc,
                    &mut sink,
                    &mut transfer_id,
                )
                .await?
                    && let Some(sv) = sent_sv
                {
                    let mut effective = ps.unwrap_or_else(|| PeerDocState {
                        sv: StateVector::default(),
                        ds_hash: 0,
                    });
                    effective.sv.merge(sv);
                    effective.ds_hash = sent_ds;
                    catchup_sent.insert(doc_id, effective);
                }
            }
        }

        // Drain notifications queued during manifest/handshake/catch-up, deduping against what
        // catch-up already sent.
        let mut queued = Vec::new();
        let mut seen = HashSet::new();
        while let Ok(next) = live_rx.try_recv() {
            if seen.insert(next.clone()) {
                queued.push(next);
            }
        }
        for id in queued {
            while let Ok(ack) = ack_rx.try_recv() {
                write_frame(&mut sink, ack.encode()?).await?;
            }
            if writer_cancel.is_cancelled() {
                return Ok::<(), anyhow::Error>(());
            }
            let acked_ps = writer_acked.lock().get(&id).cloned();
            let effective_ps = match (acked_ps, catchup_sent.get(&id)) {
                (Some(mut acked), Some(sent)) => {
                    if needs_send(&sent.sv, sent.ds_hash, &acked.sv, acked.ds_hash) {
                        acked.sv.merge(sent.sv.clone());
                        acked.ds_hash = sent.ds_hash;
                    }
                    Some(acked)
                }
                (None, Some(sent)) => Some(sent.clone()),
                (acked, None) => acked,
            };
            match encode_doc_update(
                &writer_hub.actor,
                &writer_hub.store,
                &id,
                effective_ps.as_ref(),
            )
            .await
            {
                Ok(Some(enc)) => {
                    let _ = send_encoded_update(
                        &writer_hub,
                        &writer_peer,
                        &id,
                        enc,
                        &mut sink,
                        &mut transfer_id,
                    )
                    .await?;
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(
                        peer = %writer_peer,
                        doc = %id,
                        error = %e,
                        "docsync: failed to encode queued post-handshake update"
                    );
                }
            }
        }

        // Live loop.
        loop {
            tokio::select! {
                biased;
                _ = writer_cancel.cancelled() => return Ok(()),
                ack = ack_rx.recv() => {
                    let Some(ack) = ack else { return Ok(()) };
                    write_frame(&mut sink, ack.encode()?).await?;
                }
                doc_id = live_rx.recv() => {
                    let Some(first) = doc_id else { return Ok(()) };
                    // Coalesce any duplicate notifications already queued.
                    let mut batch = Vec::new();
                    let mut seen = HashSet::new();
                    seen.insert(first.clone());
                    batch.push(first);
                    while let Ok(next) = live_rx.try_recv() {
                        if seen.insert(next.clone()) {
                            batch.push(next);
                        }
                    }
                    for id in batch {
                        while let Ok(ack) = ack_rx.try_recv() {
                            write_frame(&mut sink, ack.encode()?).await?;
                        }
                        let ps = writer_acked.lock().get(&id).cloned();
                        match encode_doc_update(
                            &writer_hub.actor,
                            &writer_hub.store,
                            &id,
                            ps.as_ref(),
                        )
                        .await
                        {
                            Ok(Some(enc)) => {
                                let _ = send_encoded_update(
                                    &writer_hub,
                                    &writer_peer,
                                    &id,
                                    enc,
                                    &mut sink,
                                    &mut transfer_id,
                                )
                                .await?;
                            }
                            Ok(None) => {}
                            Err(e) => {
                                tracing::warn!(
                                    peer = %writer_peer,
                                    doc = %id,
                                    error = %e,
                                    "docsync: failed to encode live update"
                                );
                            }
                        }
                    }
                }
            }
        }
    };

    let reader_hub = hub.clone();
    let reader_acked = peer_acked.clone();
    let reader_cancel = stream_cancel.clone();
    let reader_peer = peer.clone();
    let reader = async move {
        let mut inflight: HashMap<u64, PartialTransfer> = HashMap::new();
        loop {
            let next_frame = tokio::select! {
                _ = reader_cancel.cancelled() => return Ok::<(), anyhow::Error>(()),
                f = source.next() => f,
            };
            let Some(frame) = next_frame else {
                return Ok(());
            };
            let raw = frame.context("docsync read error")?;
            match Msg::decode(&raw)? {
                Msg::Update {
                    doc,
                    update,
                    meta,
                    sv,
                    ds_hash,
                } => {
                    apply_received(
                        &reader_hub,
                        &reader_peer,
                        &reader_acked,
                        &ack_tx,
                        doc,
                        update,
                        meta,
                        sv,
                        ds_hash,
                    )
                    .await;
                }
                Msg::UpdateChunk {
                    doc,
                    transfer_id,
                    seq,
                    total,
                    data,
                    meta,
                    sv,
                    ds_hash,
                } => {
                    if total == 0 || seq >= total {
                        anyhow::bail!("invalid chunk header seq={seq} total={total}");
                    }
                    if seq == 0 {
                        if inflight.len() >= MAX_INFLIGHT_TRANSFERS {
                            anyhow::bail!("too many concurrent chunked transfers");
                        }
                        if data.len() > MAX_REASSEMBLED_BYTES {
                            anyhow::bail!("chunked update exceeds maximum size");
                        }
                        if total == 1 {
                            apply_received(
                                &reader_hub,
                                &reader_peer,
                                &reader_acked,
                                &ack_tx,
                                doc,
                                data,
                                meta,
                                sv,
                                ds_hash,
                            )
                            .await;
                        } else {
                            inflight.insert(
                                transfer_id,
                                PartialTransfer {
                                    doc,
                                    expected_seq: 1,
                                    total,
                                    buf: data,
                                    meta,
                                },
                            );
                        }
                    } else {
                        let Some(part) = inflight.get_mut(&transfer_id) else {
                            anyhow::bail!("unknown chunk transfer_id={transfer_id}");
                        };
                        if part.expected_seq != seq || part.total != total || part.doc != doc {
                            anyhow::bail!(
                                "out-of-order chunk seq={seq} expected={}",
                                part.expected_seq
                            );
                        }
                        if part.buf.len().saturating_add(data.len()) > MAX_REASSEMBLED_BYTES {
                            anyhow::bail!("reassembled update exceeds maximum size");
                        }
                        part.buf.extend_from_slice(&data);
                        part.expected_seq += 1;
                        if part.expected_seq == part.total {
                            let done = inflight.remove(&transfer_id).unwrap();
                            apply_received(
                                &reader_hub,
                                &reader_peer,
                                &reader_acked,
                                &ack_tx,
                                done.doc,
                                done.buf,
                                done.meta,
                                sv,
                                ds_hash,
                            )
                            .await;
                        }
                    }
                }
                Msg::Ack { doc, sv, ds_hash } => {
                    if let (Some(id), Ok(acked_sv)) =
                        (DocId::parse(&doc), StateVector::decode_v1(&sv))
                    {
                        reader_acked.lock().insert(
                            id,
                            PeerDocState {
                                sv: acked_sv,
                                ds_hash,
                            },
                        );
                    }
                }
                Msg::Manifest { .. } => {
                    tracing::debug!(peer = %reader_peer, "docsync: unexpected Manifest after handshake");
                }
            }
        }
    };

    tokio::pin!(writer);
    tokio::pin!(reader);
    let res = tokio::select! {
        r = &mut writer => {
            stream_cancel.cancel();
            let _ = reader.await;
            r
        }
        r = &mut reader => {
            stream_cancel.cancel();
            let _ = writer.await;
            r
        }
    };
    res
}

#[allow(clippy::too_many_arguments)]
async fn apply_received(
    hub: &Arc<Hub>,
    peer: &PeerId,
    peer_acked: &Arc<Mutex<HashMap<DocId, PeerDocState>>>,
    ack_tx: &mpsc::UnboundedSender<Msg>,
    doc: String,
    update: Vec<u8>,
    meta: Option<Vec<u8>>,
    sender_sv_raw: Vec<u8>,
    sender_ds_hash: u64,
) {
    let Some(doc_id) = DocId::parse(&doc) else {
        tracing::warn!(peer = %peer, doc = %doc, "docsync: invalid doc id");
        return;
    };
    hub.counters
        .update_bytes_recv
        .fetch_add(update.len() as u64, Relaxed);
    hub.counters.updates_recv.fetch_add(1, Relaxed);
    let sender_sv = StateVector::decode_v1(&sender_sv_raw).ok();

    match hub
        .actor
        .ask(ApplyDocSync {
            doc: doc_id.clone(),
            update,
            meta,
        })
        .await
    {
        Ok(reply) => {
            if let Some(sv) = sender_sv {
                let mut map = peer_acked.lock();
                let entry = map.entry(doc_id.clone()).or_insert_with(|| PeerDocState {
                    sv: StateVector::default(),
                    ds_hash: 0,
                });
                entry.sv.merge(sv);
                entry.ds_hash = sender_ds_hash;
            }
            if let Some((post_sv, post_ds)) = reply.state {
                let _ = ack_tx.send(Msg::Ack {
                    doc,
                    sv: post_sv,
                    ds_hash: post_ds,
                });
            }
            if matches!(reply.applied, Applied::Created(_) | Applied::Merged(_)) {
                // Relay to any OTHER connected docsync peers (never back to `peer`).
                hub.notify_updated_except(doc_id, peer);
            }
        }
        Err(e) => {
            tracing::warn!(peer = %peer, doc = %doc_id, error = %e, "docsync: apply failed");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Entry points: serve (plugin) & serve_on (transport + self_id)
// ---------------------------------------------------------------------------------------------

fn jittered(base: Duration) -> Duration {
    let ms = base.as_millis() as i64;
    let permille = (uuid::Uuid::new_v4().as_u128() % 401) as i64 - 200; // -20%..=+20%
    Duration::from_millis((ms + ms * permille / 1000).max(1) as u64)
}

/// Whether an error from `Transport::open(..., ALPN_DOCSYNC)` indicates the remote peer refused
/// the ALPN (rather than a transient disconnect, timeout, or network partition).
fn is_alpn_refused(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    contains_tls_alpn_alert(&msg)
        || msg.contains("0x178")
        || msg.contains("no_application_protocol")
        || msg.contains("no application protocol")
        || msg.contains("noapplicationprotocol")
        || msg.contains("peer doesn't support any known protocol")
        || msg.contains("unsupported alpn")
        || msg.contains("does not support")
}

fn contains_tls_alpn_alert(msg: &str) -> bool {
    let mut rest = msg;
    while let Some(idx) = rest.find("error 120") {
        let after = &rest[idx + "error 120".len()..];
        if !after.starts_with(|c: char| c.is_ascii_digit()) {
            return true;
        }
        rest = after;
    }
    false
}

async fn dial_peer_loop(
    hub: Arc<Hub>,
    transport: Arc<dyn Transport>,
    peer: PeerId,
    shutdown: CancellationToken,
) {
    let mut backoff = BACKOFF_MIN;
    loop {
        if shutdown.is_cancelled() {
            return;
        }
        if !transport.peers().contains(&peer) {
            return;
        }
        let started = Instant::now();
        match transport.open(&peer, ALPN_DOCSYNC).await {
            Ok(stream) => {
                if let Err(e) =
                    run_stream(hub.clone(), peer.clone(), stream, shutdown.clone()).await
                {
                    tracing::debug!(peer = %peer, error = %e, "docsync: outbound stream ended");
                }
                if started.elapsed() >= MIN_HEALTHY_CONN {
                    backoff = BACKOFF_MIN;
                }
            }
            Err(e) => {
                if is_alpn_refused(&e) && transport.peers().contains(&peer) {
                    if hub.store.is_peer_docsync(&peer.0) {
                        tracing::warn!(
                            peer = %peer,
                            error = %e,
                            "docsync: peer refused ALPN while connected; dropping from docsync_peers"
                        );
                        if let Err(err) = hub.store.unmark_peer_docsync(&peer.0).await {
                            tracing::warn!(
                                peer = %peer,
                                error = %err,
                                "docsync: failed to drop downgraded peer from docsync_peers"
                            );
                        }
                    }
                } else {
                    tracing::debug!(peer = %peer, error = %e, "docsync: open failed (peer may not support docsync yet)");
                }
            }
        }
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(jittered(backoff)) => {}
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

/// Start `theuth/docsync/1` on an explicit `(self_id, transport, actor, store, shutdown)`.
///
/// Lower id dials; higher id accepts. Returns a [`DocSyncHandle`] (also attached to `actor`).
pub fn serve_on(
    self_id: PeerId,
    transport: Arc<dyn Transport>,
    actor: ActorRef<DocumentActor>,
    store: Store,
    shutdown: CancellationToken,
) -> DocSyncHandle {
    let hub = Arc::new(Hub {
        actor: actor.clone(),
        store,
        counters: Arc::new(DocSyncCounters::default()),
        next_epoch: AtomicU64::new(0),
        peers: Mutex::new(HashMap::new()),
        oversized_warned: Mutex::new(HashSet::new()),
        #[cfg(test)]
        manifest_gate: Mutex::new(None),
    });
    let handle = DocSyncHandle { hub: hub.clone() };

    // Attach to actor so snapshots trigger live broadcasts.
    let attach_handle = handle.clone();
    let attach_actor = actor.clone();
    tokio::spawn(async move {
        let _ = attach_actor.tell(SetDocSync(attach_handle)).await;
    });

    // Accept loop (inbound `theuth/docsync/1` streams).
    let acc_hub = hub.clone();
    let acc_transport = transport.clone();
    let acc_shutdown = shutdown.clone();
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = acc_shutdown.cancelled() => break,
                r = acc_transport.accept(ALPN_DOCSYNC) => r,
            };
            match accepted {
                Ok((peer, stream)) => {
                    let h = acc_hub.clone();
                    let sd = acc_shutdown.clone();
                    tokio::spawn(async move {
                        if let Err(e) = run_stream(h, peer.clone(), stream, sd).await {
                            tracing::debug!(peer = %peer, error = %e, "docsync: inbound stream ended");
                        }
                    });
                }
                Err(e) => {
                    tracing::debug!(error = %e, "docsync: accept ended");
                    tokio::select! {
                        _ = acc_shutdown.cancelled() => break,
                        _ = tokio::time::sleep(BACKOFF_MIN) => {}
                    }
                }
            }
        }
    });

    // Dialer supervisor: lower id dials every connected peer; stops on disconnect.
    let dial_hub = hub;
    let dial_transport = transport;
    let dial_shutdown = shutdown;
    tokio::spawn(async move {
        let mut events = dial_transport.subscribe();
        let mut dialers: HashMap<PeerId, tokio::task::JoinHandle<()>> = HashMap::new();
        let ensure = |dialers: &mut HashMap<PeerId, tokio::task::JoinHandle<()>>, peer: PeerId| {
            // Lower id dials; higher id waits to accept.
            if self_id >= peer {
                return;
            }
            if dialers.get(&peer).is_some_and(|h| !h.is_finished()) {
                return;
            }
            let (h, t, sd) = (
                dial_hub.clone(),
                dial_transport.clone(),
                dial_shutdown.clone(),
            );
            let p = peer.clone();
            dialers.insert(
                peer,
                tokio::spawn(async move { dial_peer_loop(h, t, p, sd).await }),
            );
        };
        for p in dial_transport.peers() {
            ensure(&mut dialers, p);
        }
        loop {
            let ev = tokio::select! {
                _ = dial_shutdown.cancelled() => break,
                ev = events.recv() => ev,
            };
            match ev {
                Ok(PeerEvent::Connected(p)) => ensure(&mut dialers, p),
                Ok(PeerEvent::Disconnected(p)) => {
                    if let Some(h) = dialers.remove(&p) {
                        h.abort();
                    }
                    if let Some(active) = dial_hub.peers.lock().remove(&p) {
                        active.cancel.cancel();
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    for p in dial_transport.peers() {
                        ensure(&mut dialers, p);
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
        for (_, h) in dialers {
            h.abort();
        }
    });

    handle
}

/// Plugin entry point: wait for the mesh transport and self engine id, keep `store`'s paired-peer
/// set up to date for mirror-snapshot fallback, and run [`serve_on`].
pub async fn serve(rt: Runtime, actor: ActorRef<DocumentActor>, store: Store) {
    let Some(t) = replica::transport(&rt).await else {
        return;
    };
    let Some(mesh) = rt.lookup_when::<mesh::Mesh>(mesh::MESH_ACTOR).await else {
        return;
    };
    let st = loop {
        if let Ok(st) = mesh.ask(mesh::Status).await {
            break st;
        }
        tokio::select! {
            _ = rt.shutdown.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    };
    store.set_paired_peers(st.peers.iter().map(|p| p.id.0.clone()));

    // Keep paired-peer list refreshed on peer events and periodically so newly paired old peers
    // immediately re-enable `snapshot.yjs` mirror fallback.
    let refresh_store = store.clone();
    let refresh_mesh = mesh.clone();
    let refresh_shutdown = rt.shutdown.clone();
    let mut peer_events = t.subscribe();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(PEER_POLL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            tokio::select! {
                _ = refresh_shutdown.cancelled() => break,
                _ = tick.tick() => {}
                ev = peer_events.recv() => {
                    if matches!(ev, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                        break;
                    }
                }
            }
            if let Ok(st) = refresh_mesh.ask(mesh::Status).await {
                refresh_store.set_paired_peers(st.peers.iter().map(|p| p.id.0.clone()));
            }
        }
    });

    let _handle = serve_on(PeerId(st.self_id.0), t, actor, store, rt.shutdown.clone());
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::{ApplyUpdate, OpenDoc, Subscribe, Tick};
    use crate::meta::{AgentStyle, Binding, DocEvent, DocMeta, Principal};
    use crate::mirror::{self, MirrorFile};
    use base64::Engine as _;
    use kameo::actor::Spawn as _;
    use tokio::sync::broadcast;
    use yrs::{Doc, GetString, Text};

    type Inbound = (PeerId, Box<dyn ByteStream>);

    /// In-process mesh transport supporting multiple peers, optional per-peer ALPN refusal
    /// (simulating an older peer without `theuth/docsync/1`), and link partitions.
    #[derive(Default)]
    struct Switch {
        inboxes: Mutex<HashMap<PeerId, mpsc::UnboundedSender<Inbound>>>,
        /// Peers that refuse `ALPN_DOCSYNC` (old engine).
        no_docsync: Mutex<HashSet<PeerId>>,
        /// Cut links (either peer in a pair cut off).
        cut: Mutex<HashSet<(PeerId, PeerId)>>,
    }

    struct LoopTransport {
        me: PeerId,
        switch: Arc<Switch>,
        inbox: tokio::sync::Mutex<mpsc::UnboundedReceiver<Inbound>>,
        events: broadcast::Sender<PeerEvent>,
    }

    impl LoopTransport {
        fn new(name: &str, switch: &Arc<Switch>) -> Arc<Self> {
            let me = PeerId(name.to_owned());
            let (tx, rx) = mpsc::unbounded_channel();
            switch.inboxes.lock().insert(me.clone(), tx);
            Arc::new(Self {
                me,
                switch: switch.clone(),
                inbox: tokio::sync::Mutex::new(rx),
                events: broadcast::channel(64).0,
            })
        }

        fn is_cut(&self, peer: &PeerId) -> bool {
            let cut = self.switch.cut.lock();
            cut.contains(&(self.me.clone(), peer.clone()))
                || cut.contains(&(peer.clone(), self.me.clone()))
        }
    }

    #[async_trait::async_trait]
    impl Transport for LoopTransport {
        fn peers(&self) -> Vec<PeerId> {
            self.switch
                .inboxes
                .lock()
                .keys()
                .filter(|p| **p != self.me && !self.is_cut(p))
                .cloned()
                .collect()
        }

        async fn open(&self, peer: &PeerId, alpn: &str) -> anyhow::Result<Box<dyn ByteStream>> {
            anyhow::ensure!(alpn == ALPN_DOCSYNC, "unexpected alpn {alpn}");
            anyhow::ensure!(!self.is_cut(peer), "partitioned");
            anyhow::ensure!(
                !self.switch.no_docsync.lock().contains(peer),
                "peer does not support {alpn}"
            );
            let (mine, theirs) = tokio::io::duplex(1 << 20);
            let to = self
                .switch
                .inboxes
                .lock()
                .get(peer)
                .cloned()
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
                .ok_or_else(|| anyhow::anyhow!("closed"))
        }

        fn subscribe(&self) -> broadcast::Receiver<PeerEvent> {
            self.events.subscribe()
        }
    }

    fn set_partition(switch: &Switch, a: &LoopTransport, b: &LoopTransport, parted: bool) {
        {
            let mut cut = switch.cut.lock();
            if parted {
                cut.insert((a.me.clone(), b.me.clone()));
            } else {
                cut.remove(&(a.me.clone(), b.me.clone()));
                cut.remove(&(b.me.clone(), a.me.clone()));
            }
        }
        let ev = |p: &PeerId| {
            if parted {
                PeerEvent::Disconnected(p.clone())
            } else {
                PeerEvent::Connected(p.clone())
            }
        };
        let _ = a.events.send(ev(&b.me));
        let _ = b.events.send(ev(&a.me));
    }

    struct TestNode {
        id: PeerId,
        store: Store,
        actor: ActorRef<DocumentActor>,
        transport: Arc<LoopTransport>,
        shutdown: CancellationToken,
        _dir: tempfile::TempDir,
    }

    async fn test_node(name: &str, switch: &Arc<Switch>, quiet_ms: u64) -> TestNode {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let (tx, _rx) = mpsc::unbounded_channel();
        let helper = crate::helper::Helper::new(tx, rt.shutdown.clone());
        let cfg = crate::DocumentsConfig {
            snapshot_quiet_ms: quiet_ms,
            ..Default::default()
        };
        let actor = DocumentActor::spawn_with_mailbox(
            DocumentActor::new(store.clone(), helper, cfg, rt.clone()),
            runtime::subscriber_mailbox(),
        );
        let transport = LoopTransport::new(name, switch);
        TestNode {
            id: PeerId(name.to_owned()),
            store,
            actor,
            transport,
            shutdown: rt.shutdown.clone(),
            _dir: dir,
        }
    }

    fn test_meta(binding: Binding, title: &str) -> DocMeta {
        let id = DocId::for_binding(&binding);
        DocMeta {
            derived: binding.derived(&id),
            id,
            kind: binding.kind(),
            title: title.into(),
            binding,
            fragment: crate::FRAGMENT.into(),
            members: vec![],
            links: vec![],
            agent: AgentStyle::default(),
            last_export: None,
            authors: Default::default(),
            created_ms: 1,
            updated_ms: 1,
            home: None,
            home_ms: 0,
            serve_epoch: 0,
            served_by: None,
            revoked: Default::default(),
        }
    }

    fn make_text_update(client_id: u64, base: Option<&Doc>, text: &str) -> Vec<u8> {
        let scratch = Doc::with_client_id(client_id);
        if let Some(b) = base {
            let state = b
                .transact()
                .encode_state_as_update_v1(&StateVector::default());
            scratch
                .transact_mut()
                .apply_update(yrs::Update::decode_v1(&state).unwrap())
                .unwrap();
        }
        let sv = scratch.transact().state_vector();
        let t = scratch.get_or_insert_text("t");
        {
            let mut txn = scratch.transact_mut();
            let len = t.len(&txn);
            t.insert(&mut txn, len, text);
        }
        scratch.transact().encode_state_as_update_v1(&sv)
    }

    fn doc_text(store: &Store, id: &DocId) -> String {
        let loaded = store.load(id).unwrap();
        loaded
            .doc
            .get_or_insert_text("t")
            .get_string(&loaded.doc.transact())
    }

    async fn wait_until(what: &str, mut cond: impl AsyncFnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !cond().await {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for: {what}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// 1. Two engines editing one document concurrently converge to the union (both offline
    ///    partition reconnect AND live editing while connected), and open subscribers receive
    ///    the merged update.
    #[tokio::test]
    async fn concurrent_edits_converge_to_union() {
        let switch = Arc::new(Switch::default());
        let a = test_node("eng-a", &switch, 20).await;
        let b = test_node("eng-b", &switch, 20).await;

        // Partition first so both engines edit the same document independently.
        set_partition(&switch, &a.transport, &b.transport, true);

        let m = test_meta(Binding::Knowledge("facts/shared".into()), "Shared");
        a.store.create(&m).await.unwrap();
        b.store.create(&m).await.unwrap();

        // Seed common base on both, then divergent edits while partitioned.
        let base_doc = Doc::with_client_id(1);
        let u0 = make_text_update(1, None, "base:");
        base_doc
            .transact_mut()
            .apply_update(yrs::Update::decode_v1(&u0).unwrap())
            .unwrap();
        let ua = make_text_update(10, Some(&base_doc), "from-A ");
        let ub = make_text_update(20, Some(&base_doc), "from-B ");

        let b64 = |v: &[u8]| base64::engine::general_purpose::STANDARD.encode(v);
        for (node, extra) in [(&a, &ua), (&b, &ub)] {
            node.actor
                .ask(OpenDoc {
                    doc: m.id.clone(),
                    sv: None,
                    by: Principal::Owner { device: None },
                })
                .await
                .unwrap();
            node.actor
                .ask(ApplyUpdate {
                    doc: m.id.clone(),
                    update: b64(&u0),
                    by: Principal::Owner { device: None },
                })
                .await
                .unwrap();
            node.actor
                .ask(ApplyUpdate {
                    doc: m.id.clone(),
                    update: b64(extra),
                    by: Principal::Owner { device: None },
                })
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(30)).await;
            node.actor.ask(Tick).await.unwrap();
        }

        // Subscribe on B to verify live fan-out on open doc merge.
        let mut sub_b = b
            .actor
            .ask(Subscribe {
                doc: m.id.clone(),
                by: Principal::Owner { device: None },
            })
            .await
            .unwrap();

        let ha = serve_on(
            a.id.clone(),
            a.transport.clone(),
            a.actor.clone(),
            a.store.clone(),
            a.shutdown.clone(),
        );
        let hb = serve_on(
            b.id.clone(),
            b.transport.clone(),
            b.actor.clone(),
            b.store.clone(),
            b.shutdown.clone(),
        );

        // Heal partition -> lower id ("eng-a") dials "eng-b", manifests exchange, diffs merge.
        set_partition(&switch, &a.transport, &b.transport, false);

        wait_until("both engines complete handshake", || async {
            ha.counters().handshakes.load(Relaxed) >= 1
                && hb.counters().handshakes.load(Relaxed) >= 1
        })
        .await;

        // Trigger snapshot ticks so open docs flush to disk for verification.
        wait_until("both engines converge to union", || async {
            let _ = a.actor.ask(Tick).await;
            let _ = b.actor.ask(Tick).await;
            let ta = doc_text(&a.store, &m.id);
            let tb = doc_text(&b.store, &m.id);
            ta == tb && ta.contains("base:") && ta.contains("from-A ") && ta.contains("from-B ")
        })
        .await;

        // Subscriber on B received at least one `DocEvent::Update`.
        let got_update = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(ev) = sub_b.recv().await {
                if matches!(ev, DocEvent::Update { .. }) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        assert!(got_update, "open subscriber must receive docsync fan-out");

        // Now perform a live edit on A while connected -> reaches B automatically via snapshot Tick.
        let cur_a = a.store.load(&m.id).unwrap().doc;
        let u_live = make_text_update(10, Some(&cur_a), "live-A");
        a.actor
            .ask(ApplyUpdate {
                doc: m.id.clone(),
                update: b64(&u_live),
                by: Principal::Owner { device: None },
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        a.actor.ask(Tick).await.unwrap();

        wait_until("live edit reaches B", || async {
            let _ = b.actor.ask(Tick).await;
            doc_text(&b.store, &m.id).contains("live-A")
        })
        .await;

        // Verify no echo loop: give both sides ticks and ensure updates_sent stabilizes.
        tokio::time::sleep(Duration::from_millis(60)).await;
        a.actor.ask(Tick).await.unwrap();
        b.actor.ask(Tick).await.unwrap();
        let sent_a = ha.counters().updates_sent.load(Relaxed);
        let sent_b = hb.counters().updates_sent.load(Relaxed);
        tokio::time::sleep(Duration::from_millis(60)).await;
        a.actor.ask(Tick).await.unwrap();
        b.actor.ask(Tick).await.unwrap();
        assert_eq!(
            ha.counters().updates_sent.load(Relaxed),
            sent_a,
            "no echo on A"
        );
        assert_eq!(
            hb.counters().updates_sent.load(Relaxed),
            sent_b,
            "no echo on B"
        );

        a.shutdown.cancel();
        b.shutdown.cancel();
    }

    /// 2. A 500 KB document with a 10-byte edit ships an incremental diff under 10 KB (verified
    ///    via the docsync wire counter).
    #[tokio::test]
    async fn half_megabyte_doc_ten_byte_edit_ships_tiny_diff() {
        let switch = Arc::new(Switch::default());
        let a = test_node("eng-a", &switch, 20).await;
        let b = test_node("eng-b", &switch, 20).await;

        let m = test_meta(Binding::Knowledge("facts/big".into()), "BigDoc");
        a.store.create(&m).await.unwrap();

        // Populate ~500 KB of content on A directly via snapshot (client ApplyUpdate caps single
        // frames at 48 KiB), then open A for live editing.
        let big_payload = "x".repeat(500 * 1024);
        let big_doc = Doc::with_client_id(100);
        let u_big = make_text_update(100, None, &big_payload);
        assert!(u_big.len() >= 500 * 1024, "initial doc >= 500 KB");
        big_doc
            .transact_mut()
            .apply_update(yrs::Update::decode_v1(&u_big).unwrap())
            .unwrap();
        a.store.snapshot(&m.id, &big_doc, None).unwrap();
        let b64 = |v: &[u8]| base64::engine::general_purpose::STANDARD.encode(v);

        a.actor
            .ask(OpenDoc {
                doc: m.id.clone(),
                sv: None,
                by: Principal::Owner { device: None },
            })
            .await
            .unwrap();

        let ha = serve_on(
            a.id.clone(),
            a.transport.clone(),
            a.actor.clone(),
            a.store.clone(),
            a.shutdown.clone(),
        );
        let _hb = serve_on(
            b.id.clone(),
            b.transport.clone(),
            b.actor.clone(),
            b.store.clone(),
            b.shutdown.clone(),
        );

        // Wait for initial full-state sync to B and ACK back to A.
        wait_until("B receives initial 500 KB doc", || async {
            b.store
                .load(&m.id)
                .is_ok_and(|l| l.doc.get_or_insert_text("t").len(&l.doc.transact()) == 500 * 1024)
        })
        .await;
        // Let B's Ack reach A before measuring the incremental edit.
        tokio::time::sleep(Duration::from_millis(80)).await;

        let bytes_before = ha.counters().update_bytes_sent.load(Relaxed);
        assert!(
            bytes_before >= 500 * 1024,
            "initial sync should ship ~500 KB, sent {bytes_before}"
        );

        // Make a 10-byte edit on A.
        let cur_a = a.store.load(&m.id).unwrap().doc;
        let u_small = make_text_update(100, Some(&cur_a), "0123456789");
        a.actor
            .ask(ApplyUpdate {
                doc: m.id.clone(),
                update: b64(&u_small),
                by: Principal::Owner { device: None },
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        a.actor.ask(Tick).await.unwrap();

        wait_until("B receives 10-byte edit", || async {
            b.store.load(&m.id).is_ok_and(|l| {
                let t = l.doc.get_or_insert_text("t");
                let txn = l.doc.transact();
                t.len(&txn) == 500 * 1024 + 10
            })
        })
        .await;
        tokio::time::sleep(Duration::from_millis(50)).await;

        let bytes_after = ha.counters().update_bytes_sent.load(Relaxed);
        let delta = bytes_after - bytes_before;
        assert!(delta > 0, "incremental diff should be non-zero");
        assert!(
            delta < 10 * 1024,
            "10-byte edit on 500 KB doc must ship < 10 KB, shipped {delta} bytes"
        );

        a.shutdown.cancel();
        b.shutdown.cancel();
    }

    /// 3. Mixed-version fallback: while any paired peer has not proven docsync support,
    ///    `snapshot.yjs` is still written to `documents/mirror/` and merges on the old peer.
    ///    Once every paired peer completes a docsync handshake (persisted across restart),
    ///    `snapshot.yjs` stops being written to the mirror while `meta.json` still mirrors.
    #[tokio::test]
    async fn peer_without_docsync_receives_mirror_snapshots_until_upgraded() {
        let switch = Arc::new(Switch::default());
        let a = test_node("eng-a", &switch, 20).await;
        let old = test_node("eng-old", &switch, 20).await;

        // `eng-old` refuses `theuth/docsync/1`.
        switch.no_docsync.lock().insert(old.id.clone());
        a.store.set_paired_peers([old.id.0.clone()]);

        let _ha = serve_on(
            a.id.clone(),
            a.transport.clone(),
            a.actor.clone(),
            a.store.clone(),
            a.shutdown.clone(),
        );

        // Give dialer a moment to try and fail against `eng-old`.
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(
            a.store.mirror_snapshots_enabled(),
            "old peer without docsync keeps mirror snapshots enabled"
        );
        assert!(!a.store.is_peer_docsync(&old.id.0));

        // Create and snapshot a document on A -> both meta.json and snapshot.yjs land in mirror/.
        let m = test_meta(Binding::Knowledge("facts/legacy".into()), "Legacy");
        a.store.create(&m).await.unwrap();
        let doc = Doc::with_client_id(7);
        let u1 = make_text_update(7, None, "hello-legacy");
        doc.transact_mut()
            .apply_update(yrs::Update::decode_v1(&u1).unwrap())
            .unwrap();
        a.store.snapshot(&m.id, &doc, None).unwrap();

        let meta_name = mirror::file_name(&m.id, MirrorFile::Meta);
        let snap_name = mirror::file_name(&m.id, MirrorFile::Snapshot);
        assert!(a.store.mirror_dir().join(&meta_name).is_file());
        assert!(
            a.store.mirror_dir().join(&snap_name).is_file(),
            "snapshot.yjs must be written to mirror while old peer lacks docsync"
        );

        // Simulate `doc_files` projecting those mirror files onto `eng-old`: old peer merges fine.
        std::fs::copy(
            a.store.mirror_dir().join(&meta_name),
            old.store.mirror_dir().join(&meta_name),
        )
        .unwrap();
        std::fs::copy(
            a.store.mirror_dir().join(&snap_name),
            old.store.mirror_dir().join(&snap_name),
        )
        .unwrap();
        old.store
            .mirror_apply(&old.store.mirror_dir().join(&meta_name))
            .await
            .unwrap();
        assert_eq!(doc_text(&old.store, &m.id), "hello-legacy");

        // Now `eng-old` upgrades and starts serving `theuth/docsync/1`.
        switch.no_docsync.lock().remove(&old.id);
        let _hold = serve_on(
            old.id.clone(),
            old.transport.clone(),
            old.actor.clone(),
            old.store.clone(),
            old.shutdown.clone(),
        );
        // Nudge dialer via reconnect event.
        let _ = a
            .transport
            .events
            .send(PeerEvent::Connected(old.id.clone()));

        wait_until("A proves old peer now supports docsync", || async {
            a.store.is_peer_docsync(&old.id.0)
        })
        .await;
        assert!(
            !a.store.mirror_snapshots_enabled(),
            "once every paired peer proves docsync, mirror snapshot writes stop"
        );

        // Remove the old mirror snapshot file, take a new snapshot on A -> snapshot.yjs is NOT
        // rewritten to mirror/, while meta.json IS still written!
        std::fs::remove_file(a.store.mirror_dir().join(&snap_name)).unwrap();
        let u2 = make_text_update(7, Some(&doc), " after-upgrade");
        doc.transact_mut()
            .apply_update(yrs::Update::decode_v1(&u2).unwrap())
            .unwrap();
        a.store.snapshot(&m.id, &doc, None).unwrap();
        assert!(
            !a.store.mirror_dir().join(&snap_name).is_file(),
            "snapshot.yjs must NOT be written to mirror once all paired peers support docsync"
        );
        assert!(
            a.store.mirror_dir().join(&meta_name).is_file(),
            "meta.json keeps mirroring"
        );

        // Capability persists across Store reopen!
        let reopened = Store::open(a._dir.path()).await.unwrap();
        assert!(reopened.is_peer_docsync(&old.id.0));
        reopened.set_paired_peers([old.id.0.clone()]);
        assert!(!reopened.mirror_snapshots_enabled());

        // Pairing a brand-new unproven peer immediately re-enables mirror snapshots.
        reopened.set_paired_peers([old.id.0.clone(), "eng-unproven".to_owned()]);
        assert!(reopened.mirror_snapshots_enabled());

        a.shutdown.cancel();
        old.shutdown.cancel();
    }

    /// 4. A fresh engine with no docs bootstraps completely through docsync alone (content,
    ///    metadata, and `docs` index list/lookup — without `replica` or `doc_files` mirror).
    #[tokio::test]
    async fn fresh_engine_bootstraps_through_docsync_alone() {
        let switch = Arc::new(Switch::default());
        let a = test_node("eng-a", &switch, 20).await;
        let fresh = test_node("eng-b", &switch, 20).await;

        let m1 = test_meta(Binding::Knowledge("facts/one".into()), "Doc One");
        let m2 = test_meta(Binding::Note, "Empty Note");
        a.store.create(&m1).await.unwrap();
        a.store.create(&m2).await.unwrap();

        let d1 = Doc::with_client_id(1);
        let u1 = make_text_update(1, None, "bootstrapped content");
        d1.transact_mut()
            .apply_update(yrs::Update::decode_v1(&u1).unwrap())
            .unwrap();
        a.store.snapshot(&m1.id, &d1, None).unwrap();

        assert!(fresh.store.list(None, 50).await.unwrap().is_empty());

        let _ha = serve_on(
            a.id.clone(),
            a.transport.clone(),
            a.actor.clone(),
            a.store.clone(),
            a.shutdown.clone(),
        );
        let _hb = serve_on(
            fresh.id.clone(),
            fresh.transport.clone(),
            fresh.actor.clone(),
            fresh.store.clone(),
            fresh.shutdown.clone(),
        );

        wait_until("fresh engine bootstraps both docs", || async {
            fresh.store.read_meta(&m1.id).is_ok() && fresh.store.read_meta(&m2.id).is_ok()
        })
        .await;

        assert_eq!(doc_text(&fresh.store, &m1.id), "bootstrapped content");
        assert_eq!(fresh.store.read_meta(&m2.id).unwrap().title, "Empty Note");
        assert_eq!(
            fresh.store.lookup(&m1.binding).await.unwrap(),
            Some(m1.id.clone())
        );
        assert_eq!(fresh.store.list(None, 50).await.unwrap().len(), 2);

        a.shutdown.cancel();
        fresh.shutdown.cancel();
    }

    /// 5. Chunked transfers (> 4 MiB payload) split into <= 4 MiB frames and reassemble cleanly.
    #[tokio::test]
    async fn large_update_chunks_stay_within_four_mib_and_sync() {
        let switch = Arc::new(Switch::default());
        let a = test_node("eng-a", &switch, 20).await;
        let b = test_node("eng-b", &switch, 20).await;

        let m = test_meta(Binding::Knowledge("facts/huge".into()), "Huge");
        a.store.create(&m).await.unwrap();

        // ~4.5 MiB update exceeds MAX_FRAME (4 MiB) -> forces Msg::UpdateChunk.
        let huge = "z".repeat(4 * 1024 * 1024 + 512 * 1024);
        let d = Doc::with_client_id(9);
        let u = make_text_update(9, None, &huge);
        assert!(u.len() > MAX_FRAME);
        d.transact_mut()
            .apply_update(yrs::Update::decode_v1(&u).unwrap())
            .unwrap();
        a.store.snapshot(&m.id, &d, None).unwrap();

        // Verify frame builder enforces <= MAX_FRAME on every frame.
        let mut tid = 0;
        let frames = build_update_frames(
            m.id.as_str(),
            u.clone(),
            a.store.read_meta_raw(&m.id).unwrap(),
            d.transact().state_vector().encode_v1(),
            0,
            &mut tid,
        )
        .unwrap();
        assert!(frames.len() >= 2, "must split into multiple chunks");
        for f in &frames {
            assert!(f.len() <= MAX_FRAME, "chunk {} exceeds MAX_FRAME", f.len());
        }

        let _ha = serve_on(
            a.id.clone(),
            a.transport.clone(),
            a.actor.clone(),
            a.store.clone(),
            a.shutdown.clone(),
        );
        let _hb = serve_on(
            b.id.clone(),
            b.transport.clone(),
            b.actor.clone(),
            b.store.clone(),
            b.shutdown.clone(),
        );

        wait_until("B receives chunked >4 MiB doc", || async {
            b.store.load(&m.id).is_ok_and(|l| {
                l.doc.get_or_insert_text("t").len(&l.doc.transact()) == huge.len() as u32
            })
        })
        .await;

        a.shutdown.cancel();
        b.shutdown.cancel();
    }

    /// 6. Delete-only edits (where Yjs StateVector does not advance, only DeleteSet changes)
    ///    replicate via ds_hash comparison and do not echo.
    #[tokio::test]
    async fn delete_only_edit_replicates_without_echo() {
        let switch = Arc::new(Switch::default());
        let a = test_node("eng-a", &switch, 20).await;
        let b = test_node("eng-b", &switch, 20).await;

        let m = test_meta(Binding::Knowledge("facts/del".into()), "Del");
        a.store.create(&m).await.unwrap();
        let d = Doc::with_client_id(5);
        let u1 = make_text_update(5, None, "hello world");
        d.transact_mut()
            .apply_update(yrs::Update::decode_v1(&u1).unwrap())
            .unwrap();
        a.store.snapshot(&m.id, &d, None).unwrap();

        let ha = serve_on(
            a.id.clone(),
            a.transport.clone(),
            a.actor.clone(),
            a.store.clone(),
            a.shutdown.clone(),
        );
        let _hb = serve_on(
            b.id.clone(),
            b.transport.clone(),
            b.actor.clone(),
            b.store.clone(),
            b.shutdown.clone(),
        );

        wait_until("B receives initial text", || async {
            b.store.load(&m.id).is_ok() && doc_text(&b.store, &m.id) == "hello world"
        })
        .await;
        tokio::time::sleep(Duration::from_millis(60)).await;

        // Open on A and apply a delete-only edit (" world" deleted; SV unchanged!).
        a.actor
            .ask(OpenDoc {
                doc: m.id.clone(),
                sv: None,
                by: Principal::Owner { device: None },
            })
            .await
            .unwrap();
        let del_update = {
            let t = d.get_or_insert_text("t");
            let mut txn = d.transact_mut();
            t.remove_range(&mut txn, 5, 6);
            txn.encode_update_v1()
        };
        let b64 = base64::engine::general_purpose::STANDARD.encode(&del_update);
        a.actor
            .ask(ApplyUpdate {
                doc: m.id.clone(),
                update: b64,
                by: Principal::Owner { device: None },
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        a.actor.ask(Tick).await.unwrap();

        wait_until("B applies delete-only edit", || async {
            doc_text(&b.store, &m.id) == "hello"
        })
        .await;

        let sent = ha.counters().updates_sent.load(Relaxed);
        tokio::time::sleep(Duration::from_millis(60)).await;
        a.actor.ask(Tick).await.unwrap();
        assert_eq!(
            ha.counters().updates_sent.load(Relaxed),
            sent,
            "no echo after delete"
        );

        a.shutdown.cancel();
        b.shutdown.cancel();
    }

    /// 7. A document soft-deleted locally is not resurrected when a stale peer reconnects with it.
    #[tokio::test]
    async fn deleted_document_is_not_resurrected_by_stale_peer() {
        let switch = Arc::new(Switch::default());
        let a = test_node("eng-a", &switch, 20).await;
        let b = test_node("eng-b", &switch, 20).await;

        set_partition(&switch, &a.transport, &b.transport, true);

        let m = test_meta(Binding::Knowledge("facts/doomed".into()), "Doomed");
        a.store.create(&m).await.unwrap();
        b.store.create(&m).await.unwrap();

        let d = Doc::with_client_id(3);
        let u = make_text_update(3, None, "stale content");
        d.transact_mut()
            .apply_update(yrs::Update::decode_v1(&u).unwrap())
            .unwrap();
        b.store.snapshot(&m.id, &d, None).unwrap();

        // A deletes the document before reconnecting.
        a.store.delete(&m.id).await.unwrap();
        assert!(a.store.is_deleted(&m.id).await.unwrap());

        let ha = serve_on(
            a.id.clone(),
            a.transport.clone(),
            a.actor.clone(),
            a.store.clone(),
            a.shutdown.clone(),
        );
        let hb = serve_on(
            b.id.clone(),
            b.transport.clone(),
            b.actor.clone(),
            b.store.clone(),
            b.shutdown.clone(),
        );

        set_partition(&switch, &a.transport, &b.transport, false);

        wait_until("handshake completes and B ships stale update", || async {
            ha.counters().handshakes.load(Relaxed) >= 1
                && hb.counters().updates_sent.load(Relaxed) >= 1
                && ha.counters().updates_recv.load(Relaxed) >= 1
        })
        .await;
        tokio::time::sleep(Duration::from_millis(60)).await;

        assert!(
            a.store.read_meta(&m.id).is_err(),
            "deleted document must not be resurrected by stale peer"
        );

        a.shutdown.cancel();
        b.shutdown.cancel();
    }

    /// 8. Registering the peer before `build_manifest` captures both edits made between subscribe
    ///    and manifest (deduped against catch-up) and docs created/snapshotted after
    ///    `build_manifest` while the manifest handshake is still in flight.
    #[tokio::test]
    async fn edits_between_subscribe_and_handshake_are_delivered_and_deduped() {
        let switch = Arc::new(Switch::default());
        let a = test_node("eng-a", &switch, 20).await;
        let peer_b = PeerId("eng-b".into());

        let (reg_tx, reg_rx) = tokio::sync::oneshot::channel();
        let (go_tx, go_rx) = tokio::sync::oneshot::channel();
        let hub_a = Arc::new(Hub {
            actor: a.actor.clone(),
            store: a.store.clone(),
            counters: Arc::new(DocSyncCounters::default()),
            next_epoch: AtomicU64::new(0),
            peers: Mutex::new(HashMap::new()),
            oversized_warned: Mutex::new(HashSet::new()),
            manifest_gate: Mutex::new(Some(ManifestGate {
                registered_tx: Some(reg_tx),
                proceed_rx: Some(go_rx),
            })),
        });
        let handle_a = DocSyncHandle { hub: hub_a.clone() };
        a.actor.ask(SetDocSync(handle_a.clone())).await.unwrap();

        let b64 = |v: &[u8]| base64::engine::general_purpose::STANDARD.encode(v);

        // Seed `doc_between` before the stream starts.
        let m_between = test_meta(Binding::Knowledge("facts/between".into()), "Between");
        a.store.create(&m_between).await.unwrap();
        a.actor
            .ask(OpenDoc {
                doc: m_between.id.clone(),
                sv: None,
                by: Principal::Owner { device: None },
            })
            .await
            .unwrap();
        let u0 = make_text_update(1, None, "init");
        a.actor
            .ask(ApplyUpdate {
                doc: m_between.id.clone(),
                update: b64(&u0),
                by: Principal::Owner { device: None },
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        a.actor.ask(Tick).await.unwrap();

        let (stream_a, stream_b) = tokio::io::duplex(1 << 20);
        let stream_task = tokio::spawn(run_stream(
            hub_a.clone(),
            peer_b.clone(),
            Box::new(stream_a),
            a.shutdown.clone(),
        ));

        // Wait until A has subscribed on Hub, right before `build_manifest`.
        reg_rx.await.unwrap();
        assert!(
            !handle_a.is_peer_connected(&peer_b),
            "peer must not report ready before handshake completes"
        );

        // Window 1: edit & snapshot `doc_between` between subscribe and `build_manifest`.
        let cur = a.store.load(&m_between.id).unwrap().doc;
        let u1 = make_text_update(1, Some(&cur), " between");
        a.actor
            .ask(ApplyUpdate {
                doc: m_between.id.clone(),
                update: b64(&u1),
                by: Principal::Owner { device: None },
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        a.actor.ask(Tick).await.unwrap();

        // Let A proceed into `build_manifest` and send its manifest.
        go_tx.send(()).unwrap();

        let (mut b_sink, mut b_source) = framed(Box::new(stream_b)).split();
        let mut a_manifest_ids = HashSet::new();
        loop {
            let raw = b_source.next().await.unwrap().unwrap();
            match Msg::decode(&raw).unwrap() {
                Msg::Manifest { entries, done } => {
                    for e in entries {
                        a_manifest_ids.insert(e.doc);
                    }
                    if done {
                        break;
                    }
                }
                other => panic!("expected Manifest, got tag {}", other.tag()),
            }
        }
        assert!(a_manifest_ids.contains(m_between.id.as_str()));

        // Window 2: A's `build_manifest` is DONE, handshake is still waiting for B's manifest.
        // Create and snapshot `doc_during` now -> NOT in A's manifest, ONLY in `live_rx`.
        let m_during = test_meta(Binding::Knowledge("facts/during".into()), "During");
        a.store.create(&m_during).await.unwrap();
        a.actor
            .ask(OpenDoc {
                doc: m_during.id.clone(),
                sv: None,
                by: Principal::Owner { device: None },
            })
            .await
            .unwrap();
        let u_during = make_text_update(2, None, "during-handshake");
        a.actor
            .ask(ApplyUpdate {
                doc: m_during.id.clone(),
                update: b64(&u_during),
                by: Principal::Owner { device: None },
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        a.actor.ask(Tick).await.unwrap();
        assert!(!a_manifest_ids.contains(m_during.id.as_str()));

        // Complete handshake by sending B's empty manifest.
        let empty_manifest = Msg::Manifest {
            entries: Vec::new(),
            done: true,
        }
        .encode()
        .unwrap();
        b_sink.send(empty_manifest).await.unwrap();

        // Receive all updates shipped by A (without sending ACKs, to verify `catchup_sent` dedupe).
        let mut received: HashMap<String, Vec<Vec<u8>>> = HashMap::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while received.len() < 2 {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let raw = tokio::time::timeout(remaining, b_source.next())
                .await
                .expect("timed out waiting for both updates")
                .unwrap()
                .unwrap();
            match Msg::decode(&raw).unwrap() {
                Msg::Update { doc, update, .. } => {
                    received.entry(doc).or_default().push(update);
                }
                other => panic!("unexpected frame tag {}", other.tag()),
            }
        }
        // Confirm no duplicate frame follows for `doc_between`.
        let extra = tokio::time::timeout(Duration::from_millis(100), b_source.next()).await;
        assert!(
            extra.is_err(),
            "expected no duplicate update after catch-up dedupe"
        );

        assert_eq!(
            received.get(m_between.id.as_str()).map(Vec::len),
            Some(1),
            "doc_between must be shipped exactly once (deduped against catch-up)"
        );
        assert_eq!(
            received.get(m_during.id.as_str()).map(Vec::len),
            Some(1),
            "doc_during created after build_manifest must be delivered via live_rx drain"
        );

        let decode_text = |bytes: &[u8]| {
            let d = Doc::new();
            d.transact_mut()
                .apply_update(yrs::Update::decode_v1(bytes).unwrap())
                .unwrap();
            d.get_or_insert_text("t").get_string(&d.transact())
        };
        assert_eq!(
            decode_text(&received[m_between.id.as_str()][0]),
            "init between"
        );
        assert_eq!(
            decode_text(&received[m_during.id.as_str()][0]),
            "during-handshake"
        );
        assert!(handle_a.is_peer_connected(&peer_b));

        a.shutdown.cancel();
        let _ = stream_task.await;
    }

    /// 9. Closed-doc manifest summaries `(sv_v1, ds_hash)` are cached by on-disk file identity
    ///    (in memory and persisted in SQLite) so reconnects and restarts decode only changed docs.
    #[tokio::test]
    async fn manifest_cache_avoids_redecoding_unchanged_closed_docs() {
        let switch = Arc::new(Switch::default());
        let a = test_node("eng-a", &switch, 20).await;

        let mut docs = Vec::new();
        for i in 0..4u64 {
            let m = test_meta(
                Binding::Knowledge(format!("facts/cached-{i}")),
                &format!("Cached {i}"),
            );
            a.store.create(&m).await.unwrap();
            let d = Doc::with_client_id(i + 1);
            let u = make_text_update(i + 1, None, &format!("body-{i}"));
            d.transact_mut()
                .apply_update(yrs::Update::decode_v1(&u).unwrap())
                .unwrap();
            a.store.snapshot(&m.id, &d, None).unwrap();
            docs.push((m.id, d));
        }

        // First manifest: all 4 closed docs are cache misses (decoded from disk).
        let c1 = DocSyncCounters::default();
        let m1 = build_manifest(&a.actor, &a.store, &c1).await.unwrap();
        assert_eq!(m1.len(), 4);
        assert_eq!(c1.manifest_cache_misses.load(Relaxed), 4);
        assert_eq!(c1.manifest_cache_hits.load(Relaxed), 0);

        // Second manifest without changes: all 4 served from cache without disk decode.
        let c2 = DocSyncCounters::default();
        let m2 = build_manifest(&a.actor, &a.store, &c2).await.unwrap();
        assert_eq!(c2.manifest_cache_misses.load(Relaxed), 0);
        assert_eq!(c2.manifest_cache_hits.load(Relaxed), 4);
        let to_map = |v: Vec<ManifestEntry>| -> HashMap<String, (Vec<u8>, u64)> {
            v.into_iter().map(|e| (e.doc, (e.sv, e.ds_hash))).collect()
        };
        let map1 = to_map(m1);
        assert_eq!(to_map(m2), map1);

        // Mutate doc 0 via `snapshot` and doc 1 via `append` -> only those 2 miss and update.
        let u_snap = make_text_update(1, Some(&docs[0].1), " updated-snap");
        docs[0]
            .1
            .transact_mut()
            .apply_update(yrs::Update::decode_v1(&u_snap).unwrap())
            .unwrap();
        a.store.snapshot(&docs[0].0, &docs[0].1, None).unwrap();

        let u_log = make_text_update(2, Some(&docs[1].1), " updated-log");
        a.store
            .append(&docs[1].0, &Principal::Owner { device: None }, &u_log)
            .unwrap();

        let c3 = DocSyncCounters::default();
        let m3 = build_manifest(&a.actor, &a.store, &c3).await.unwrap();
        assert_eq!(c3.manifest_cache_misses.load(Relaxed), 2);
        assert_eq!(c3.manifest_cache_hits.load(Relaxed), 2);
        let map3 = to_map(m3);
        assert_ne!(map3[docs[0].0.as_str()], map1[docs[0].0.as_str()]);
        assert_ne!(map3[docs[1].0.as_str()], map1[docs[1].0.as_str()]);
        assert_eq!(map3[docs[2].0.as_str()], map1[docs[2].0.as_str()]);
        assert_eq!(map3[docs[3].0.as_str()], map1[docs[3].0.as_str()]);

        // Reopen Store (simulating process restart): SQLite cache avoids decoding all 4 docs.
        let reopened = Store::open(a._dir.path()).await.unwrap();
        let c4 = DocSyncCounters::default();
        let m4 = build_manifest(&a.actor, &reopened, &c4).await.unwrap();
        assert_eq!(c4.manifest_cache_misses.load(Relaxed), 0);
        assert_eq!(c4.manifest_cache_hits.load(Relaxed), 4);
        assert_eq!(to_map(m4), map3);

        a.shutdown.cancel();
    }

    /// 10. Flipping `mirror_snapshots_enabled()` from `false` to `true` (via pairing a new
    ///     unproven peer OR dropping a downgraded peer that refuses `ALPN_DOCSYNC` while
    ///     connected) backfills existing live documents into `documents/mirror/`.
    #[tokio::test]
    async fn mirror_backfill_on_unproven_peer_and_alpn_downgrade() {
        assert!(is_alpn_refused(&anyhow::anyhow!(
            "the cryptographic handshake failed: error 120: peer doesn't support any known protocol"
        )));
        assert!(is_alpn_refused(&anyhow::anyhow!("unsupported ALPN")));
        assert!(!is_alpn_refused(&anyhow::anyhow!("dial timed out")));
        assert!(!is_alpn_refused(&anyhow::anyhow!("error 1200: unrelated")));

        let switch = Arc::new(Switch::default());
        let a = test_node("eng-a", &switch, 20).await;
        let b = test_node("eng-b", &switch, 20).await;

        a.store.set_paired_peers([b.id.0.clone()]);
        let _ha = serve_on(
            a.id.clone(),
            a.transport.clone(),
            a.actor.clone(),
            a.store.clone(),
            a.shutdown.clone(),
        );
        let _hb = serve_on(
            b.id.clone(),
            b.transport.clone(),
            b.actor.clone(),
            b.store.clone(),
            b.shutdown.clone(),
        );

        wait_until("A proves B supports docsync", || async {
            a.store.is_peer_docsync(&b.id.0)
        })
        .await;
        assert!(!a.store.mirror_snapshots_enabled());

        // Create & snapshot doc 1 while mirror snapshots are disabled -> no mirror snapshot.yjs.
        let m1 = test_meta(Binding::Knowledge("facts/backfill-1".into()), "Backfill 1");
        a.store.create(&m1).await.unwrap();
        let d1 = Doc::with_client_id(11);
        let u1 = make_text_update(11, None, "created-while-docsync-only");
        d1.transact_mut()
            .apply_update(yrs::Update::decode_v1(&u1).unwrap())
            .unwrap();
        a.store.snapshot(&m1.id, &d1, None).unwrap();

        let snap1 = mirror::file_name(&m1.id, MirrorFile::Snapshot);
        assert!(
            !a.store.mirror_dir().join(&snap1).is_file(),
            "snapshot.yjs must not be mirrored while all paired peers support docsync"
        );

        // Pair a pre-docsync peer -> `mirror_snapshots_enabled()` flips false->true -> backfill!
        a.store
            .set_paired_peers([b.id.0.clone(), "eng-legacy".to_owned()]);
        assert!(a.store.mirror_snapshots_enabled());
        wait_until("doc 1 snapshot backfilled into mirror/", || async {
            a.store.mirror_dir().join(&snap1).is_file()
        })
        .await;

        // Remove the legacy peer -> mirror snapshots turn off again.
        a.store.set_paired_peers([b.id.0.clone()]);
        assert!(!a.store.mirror_snapshots_enabled());

        // Create & snapshot doc 2 while mirror snapshots are disabled.
        let m2 = test_meta(Binding::Knowledge("facts/backfill-2".into()), "Backfill 2");
        a.store.create(&m2).await.unwrap();
        let d2 = Doc::with_client_id(12);
        let u2 = make_text_update(12, None, "before-downgrade");
        d2.transact_mut()
            .apply_update(yrs::Update::decode_v1(&u2).unwrap())
            .unwrap();
        a.store.snapshot(&m2.id, &d2, None).unwrap();
        let snap2 = mirror::file_name(&m2.id, MirrorFile::Snapshot);
        assert!(!a.store.mirror_dir().join(&snap2).is_file());

        // Simulate B downgrading to a pre-docsync build while still connected on the mesh:
        // B starts refusing ALPN_DOCSYNC and closes its docsync stream so A's dialer re-dials.
        switch.no_docsync.lock().insert(b.id.clone());
        b.shutdown.cancel();

        wait_until(
            "A drops downgraded B from docsync_peers and backfills doc 2",
            || async {
                !a.store.is_peer_docsync(&b.id.0)
                    && a.store.mirror_snapshots_enabled()
                    && a.store.mirror_dir().join(&snap2).is_file()
            },
        )
        .await;

        // Downgrade persists across Store reopen.
        let reopened = Store::open(a._dir.path()).await.unwrap();
        assert!(!reopened.is_peer_docsync(&b.id.0));

        a.shutdown.cancel();
    }

    /// 11. An outbound document update exceeding `MAX_REASSEMBLED_BYTES` is skipped on the sender
    ///     (logging WARN once) instead of being sent and causing the receiver to bail in an
    ///     infinite reconnect loop; other documents continue syncing on the same stream.
    #[tokio::test]
    async fn oversized_update_is_skipped_without_poisoning_stream() {
        let mut tid = 0;
        assert!(
            build_update_frames(
                "doc-too-big",
                vec![0u8; MAX_REASSEMBLED_BYTES + 1],
                None,
                Vec::new(),
                0,
                &mut tid,
            )
            .is_err(),
            "build_update_frames must reject payloads above MAX_REASSEMBLED_BYTES"
        );

        let switch = Arc::new(Switch::default());
        let a = test_node("eng-a", &switch, 20).await;
        let b = test_node("eng-b", &switch, 20).await;

        // One oversized document (> 32 MiB) and one normal document on A.
        let m_big = test_meta(Binding::Knowledge("facts/oversized".into()), "Oversized");
        let m_ok = test_meta(Binding::Knowledge("facts/ok".into()), "Ok");
        a.store.create(&m_big).await.unwrap();
        a.store.create(&m_ok).await.unwrap();

        let big_payload = "a".repeat(MAX_REASSEMBLED_BYTES + 64 * 1024);
        let d_big = Doc::with_client_id(50);
        let u_big = make_text_update(50, None, &big_payload);
        assert!(u_big.len() > MAX_REASSEMBLED_BYTES);
        d_big
            .transact_mut()
            .apply_update(yrs::Update::decode_v1(&u_big).unwrap())
            .unwrap();
        a.store.snapshot(&m_big.id, &d_big, None).unwrap();

        let d_ok = Doc::with_client_id(51);
        let u_ok = make_text_update(51, None, "healthy-doc");
        d_ok.transact_mut()
            .apply_update(yrs::Update::decode_v1(&u_ok).unwrap())
            .unwrap();
        a.store.snapshot(&m_ok.id, &d_ok, None).unwrap();

        let ha = serve_on(
            a.id.clone(),
            a.transport.clone(),
            a.actor.clone(),
            a.store.clone(),
            a.shutdown.clone(),
        );
        let hb = serve_on(
            b.id.clone(),
            b.transport.clone(),
            b.actor.clone(),
            b.store.clone(),
            b.shutdown.clone(),
        );

        // Normal doc must sync and the oversized doc must be skipped without tearing down the stream.
        wait_until("normal doc syncs and oversized doc is skipped", || async {
            b.store.read_meta(&m_ok.id).is_ok()
                && doc_text(&b.store, &m_ok.id) == "healthy-doc"
                && ha.counters().oversized_skipped.load(Relaxed) >= 1
        })
        .await;

        // Trigger a second live notification on the oversized doc to verify warn-once + still healthy.
        ha.notify_updated(m_big.id.clone());
        wait_until("second oversized skip recorded", || async {
            ha.counters().oversized_skipped.load(Relaxed) >= 2
        })
        .await;

        assert!(
            b.store.read_meta(&m_big.id).is_err(),
            "oversized doc must not be delivered"
        );
        assert_eq!(
            ha.counters().handshakes.load(Relaxed),
            1,
            "stream must not reconnect-loop on oversized doc"
        );
        assert_eq!(hb.counters().handshakes.load(Relaxed), 1);
        assert!(ha.is_peer_connected(&b.id));

        // Verify the same stream still carries subsequent live edits cleanly.
        a.actor
            .ask(OpenDoc {
                doc: m_ok.id.clone(),
                sv: None,
                by: Principal::Owner { device: None },
            })
            .await
            .unwrap();
        let u_ok2 = make_text_update(51, Some(&d_ok), " +live");
        let b64 = base64::engine::general_purpose::STANDARD.encode(&u_ok2);
        a.actor
            .ask(ApplyUpdate {
                doc: m_ok.id.clone(),
                update: b64,
                by: Principal::Owner { device: None },
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        a.actor.ask(Tick).await.unwrap();

        wait_until("subsequent live edit arrives on same stream", || async {
            let _ = b.actor.ask(Tick).await;
            doc_text(&b.store, &m_ok.id) == "healthy-doc +live"
        })
        .await;
        assert_eq!(ha.counters().handshakes.load(Relaxed), 1);

        a.shutdown.cancel();
        b.shutdown.cancel();
    }
}
