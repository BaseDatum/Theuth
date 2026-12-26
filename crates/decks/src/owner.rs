//! Single-owner Deck runtime supervisor & per-Deck actor loop.
//!
//! Invariants enforced here:
//! - Exactly one `DeckOwner` task owns at most one `DeckCheckout` per Deck.
//! - Stream steps (`on_step`/`collect`) and interactive actions (`on_action`) are serialized
//!   strictly at cooperative turn boundaries — Python never runs concurrently for a Deck.
//! - Read-only queries (`deck_get`, `deck_list`, `deck_subscribe`) read from `SharedDeckState::live_cache`
//!   without ever round-tripping through a potentially blocked `DeckOwner` (229 B4).
//! - `run_epoch` increments on start, stop, deletion, and revision upgrade so stale frames/events
//!   are fenced and late writes after deletion or revision upgrade are discarded (229 H2/H7).
//! - Each Deck runs in its own isolated work directory (`<data_dir>/deck-work/<deck_id>`) with
//!   seated `cwd`, `write_root`, and `SetApprovals(session, true)` pinned (229 H1).
//! - Concurrent tool approvals are queued per Deck and restore the exact pre-approval runtime state
//!   when cleared (229 M1).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use agent::repl::MontyPool;
use chrono::{DateTime, Utc};
use document::deck::{
    CreateDeck, DeckCall, DeckCallReply, DeckCreated, DeckDocError, DeckDocPin, DeckDocSnapshot,
    DeckMirrorSnapshot, DeckOp, DeckPinState, DeckScriptRef, DeckSection, ListPinnedDecks,
    ReadDeckMirror, SectionKind, SectionRevision,
};
use document::{DocId, DocKind, DocumentActor, DocumentChanged, ListDocs, Principal};
use kameo::actor::ActorRef;
use kameo::message::{Context, Message};
use parking_lot::{Mutex, RwLock};
use runtime::{Runtime, SessionId};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tools::{
    ApprovalId, ApprovalRequested, ApprovalResolved, CancelCalls, Decision, SetApprovals,
    ToolRegistry,
};

use crate::article_cache::ArticleCache;
use crate::binding::{compute_bind_report, extract_error_line, merge_section_payload};
use crate::frontpage::{
    FrontpageGetResult, FrontpageSearchQuery, FrontpageSearchResult, ResolvedItemBinding,
    find_item_by_url, get_frontpage, resolve_ref_for_article_read, search_frontpage,
};
use crate::hub::{DeckHub, MAX_LIVE_FRAME_BYTES, MAX_SNAPSHOT_BYTES};
use crate::mesh::{
    DeckMeshStatus, DeckMoveHomeResult, DeckSourceEvent, DeckSourceStatus, IngestSourceAck,
    IngestStatus, MAX_SOURCE_INGEST_PER_SEC, SourceEventKind, SourceHealthState,
    SourceTriggerAdapter, SourceTriggerSample, classify_trigger_evidence, extract_numeric_metrics,
    sanitize_and_validate_source_event, validate_engine_id,
};
use crate::model::{
    DeckChanged, DeckDetail, DeckInvokeLimits, DeckPin, DeckRuntimeEvent, DeckRuntimeStatus,
    DeckSnapshot, DeckSummary, DeckTrustState, DeclaredAction, InteractErrorCode, InteractResponse,
    LastErrorInfo, LiveFrame, MAX_INTERVAL_SECS, MAX_SCRIPT_CODE_BYTES, MetricSample,
    PendingApproval, RuntimeControlOp, RuntimeState, RuntimeSummary, RuntimeSummaryState,
    ScriptCheckResult, ScriptMode, ScriptRevision, ScriptStatus, TriggerSpec,
    canonical_json_string, clamp_interval_secs,
};
use crate::runtime::{
    DECK_POOL_MAX, DECK_TURN_CANCELLED, DeckCheckout, EmittedPayload, RunTrigger, TurnContext,
    TurnEffects, deck_tool_specs,
};
use crate::store::{
    DeckRecord, DeckStore, IdempotencyLookup, sha256_hex, validate_script_proposal,
};
use crate::triggers::{
    HostTriggerSpecAdapter, TriggerDecision, TriggerState, build_trigger_event, commit_fire_state,
    dispatch_trigger, evaluate_sample, mark_missing_metric, trigger_spec_sha256,
    verify_routines_exist,
};

/// Actor registry name for [`DeckSupervisor`].
pub const DECKS_ACTOR: &str = "decks";

/// Default timeout for an interactive action call if not specified by caller.
const DEFAULT_INTERACT_TIMEOUT_MS: u64 = 15_000;
const MAX_INTERACT_TIMEOUT_MS: u64 = 60_000;

/// Cached live runtime state served directly by `DeckSupervisor` without awaiting `DeckOwner` (229 B4).
#[derive(Clone, Debug)]
pub struct LiveDeckCache {
    pub status: DeckRuntimeStatus,
    pub last_snapshot: Option<DeckSnapshot>,
    pub live_frame: Option<LiveFrame>,
    pub next_run_at: Option<String>,
}

/// Shared state read by the approval/delete watcher, `DeckSupervisor`, and per-Deck owners.
#[derive(Clone)]
pub struct SharedDeckState {
    pub store: DeckStore,
    pub hub: Arc<DeckHub>,
    pub runtime: Runtime,
    pub document: ActorRef<DocumentActor>,
    pub registry: ActorRef<ToolRegistry>,
    /// This engine's authenticated mesh identity (defaults to `"local"` when mesh is absent).
    pub local_engine_id: Arc<RwLock<String>>,
    /// Optional per-Deck home reachability overrides (used in tests to simulate offline home).
    pub home_online_override: Arc<Mutex<HashMap<String, bool>>>,
    /// Per-source rolling 1-second ingest rate cap enforced on home.
    pub source_ingest_rate_cap: Arc<AtomicUsize>,
    /// Pluggable home trigger evaluator (`feat/decks-triggers` adapter seam).
    pub trigger_adapter: Arc<RwLock<Arc<dyn SourceTriggerAdapter>>>,
    /// Monotonic home frame/snapshot sequence allocator for source-ingested payloads.
    pub home_seq: Arc<Mutex<HashMap<String, Arc<AtomicU64>>>>,
    /// Queued pending approvals per Deck so concurrent `asyncio.gather` approvals never clobber (229 M1).
    pub pending_approvals: Arc<Mutex<HashMap<String, Vec<PendingApproval>>>>,
    /// Pre-approval runtime state recorded when entering `WaitingApproval` (229 M1).
    pub pre_approval_state: Arc<Mutex<HashMap<String, RuntimeState>>>,
    pub session_index: Arc<Mutex<HashMap<SessionId, String>>>,
    /// Lock-free (non-blocking) snapshot of live Deck state for `GetDeck`/`ListDecks`/`Subscribe` (229 B4).
    pub live_cache: Arc<Mutex<HashMap<String, LiveDeckCache>>>,
    /// Tombstone set preventing late SQLite/hub writes from an in-flight turn after Deck deletion (229 H2).
    pub deleted_decks: Arc<Mutex<HashSet<String>>>,
    /// Per-Deck cancellation tokens used to immediately abort active execution on trust revoke or delete.
    pub cancel_tokens: Arc<Mutex<HashMap<String, CancellationToken>>>,
    /// Decks currently executing a collection step (`on_step`/`collect`) so read-only config
    /// actions (`mutates_state == false`) can answer immediately without queuing behind a busy checkout.
    pub busy_steps: Arc<Mutex<HashSet<String>>>,
    /// Engine-local article cache at `<data_dir>/cache/articles.sqlite` (249 §9.7, D12).
    pub article_cache: Arc<RwLock<Option<ArticleCache>>>,
}

struct StepBusyGuard {
    busy: Arc<Mutex<HashSet<String>>>,
    deck_id: String,
}

impl Drop for StepBusyGuard {
    fn drop(&mut self) {
        self.busy.lock().remove(&self.deck_id);
    }
}

impl SharedDeckState {
    pub fn set_article_cache(&self, cache: ArticleCache) {
        *self.article_cache.write() = Some(cache);
    }

    pub fn article_cache(&self) -> Option<ArticleCache> {
        self.article_cache.read().clone()
    }
    pub fn local_engine_id(&self) -> String {
        self.local_engine_id.read().clone()
    }

    pub fn set_local_engine_id(&self, engine_id: String) {
        if let Ok(valid) = validate_engine_id(&engine_id) {
            *self.local_engine_id.write() = valid;
        }
    }

    pub fn set_trigger_adapter(&self, adapter: Arc<dyn SourceTriggerAdapter>) {
        *self.trigger_adapter.write() = adapter;
    }

    pub fn set_source_ingest_rate_cap(&self, cap: usize) {
        self.source_ingest_rate_cap
            .store(cap.max(1), Ordering::Relaxed);
    }

    pub fn set_home_online_override(&self, deck_id: &str, online: Option<bool>) {
        let mut map = self.home_online_override.lock();
        match online {
            Some(flag) => {
                map.insert(deck_id.to_owned(), flag);
            }
            None => {
                map.remove(deck_id);
            }
        }
    }

    pub fn register_session(&self, deck_id: &str, session_id: SessionId) {
        self.deleted_decks.lock().remove(deck_id);
        self.session_index
            .lock()
            .insert(session_id, deck_id.to_owned());
        tools::seat::set_deck_session(session_id, deck_id);
    }

    pub fn deck_for_session(&self, session_id: SessionId) -> Option<String> {
        self.session_index.lock().get(&session_id).cloned()
    }

    pub fn current_cancel_token(&self, deck_id: &str) -> CancellationToken {
        self.cancel_tokens
            .lock()
            .entry(deck_id.to_owned())
            .or_default()
            .clone()
    }

    /// Cancel any in-flight turn for `deck_id` without rotating yet (prevents queued commands
    /// ahead of `TrustRevoked` from executing before revocation completes).
    pub fn cancel_token(&self, deck_id: &str) {
        let mut map = self.cancel_tokens.lock();
        map.entry(deck_id.to_owned()).or_default().cancel();
    }

    /// Replace `deck_id`'s cancellation token with a fresh uncancelled token for future manual runs.
    pub fn rotate_cancel_token(&self, deck_id: &str) {
        let mut map = self.cancel_tokens.lock();
        if let Some(prev) = map.insert(deck_id.to_owned(), CancellationToken::new()) {
            prev.cancel();
        }
    }

    pub fn is_step_in_flight(&self, deck_id: &str) -> bool {
        self.busy_steps.lock().contains(deck_id)
    }

    fn enter_step_busy(&self, deck_id: &str) -> StepBusyGuard {
        self.busy_steps.lock().insert(deck_id.to_owned());
        StepBusyGuard {
            busy: self.busy_steps.clone(),
            deck_id: deck_id.to_owned(),
        }
    }

    pub fn mark_deleted(&self, deck_id: &str) {
        self.deleted_decks.lock().insert(deck_id.to_owned());
        self.busy_steps.lock().remove(deck_id);
        let sessions: Vec<SessionId> = self
            .session_index
            .lock()
            .iter()
            .filter_map(|(sid, did)| (did == deck_id).then_some(*sid))
            .collect();
        for sid in sessions {
            tools::seat::clear_deck_session(sid);
        }
        if let Some(tok) = self.cancel_tokens.lock().remove(deck_id) {
            tok.cancel();
        }
        if let Some(cache) = self.article_cache() {
            let did = deck_id.to_owned();
            tokio::spawn(async move {
                let _ = cache.delete_deck_bindings(&did).await;
            });
        }
        self.live_cache.lock().remove(deck_id);
        self.home_online_override.lock().remove(deck_id);
        self.home_seq.lock().remove(deck_id);
        self.pending_approvals.lock().remove(deck_id);
        self.pre_approval_state.lock().remove(deck_id);
    }

    /// Resolve (and initialize if unset) a Deck's authoritative persisted home engine.
    pub async fn resolve_deck_home(
        &self,
        deck_id: &str,
    ) -> Result<(DeckRecord, String, bool), String> {
        let mut rec = self
            .store
            .ensure_deck(deck_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let local = self.local_engine_id();
        let home = match rec.home_engine_id.clone() {
            Some(h) => h,
            None => {
                let from_doc = self
                    .document
                    .ask(document::hub::DocServer {
                        doc: DocId(deck_id.to_owned()),
                    })
                    .send()
                    .await
                    .ok()
                    .flatten()
                    .map(|eid| eid.0);
                let chosen = from_doc.unwrap_or_else(|| local.clone());
                rec = self
                    .store
                    .set_home_if_unset(deck_id, &chosen)
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                rec.home_engine_id.clone().unwrap_or(chosen)
            }
        };
        let is_home = home == local;
        Ok((rec, home, is_home))
    }

    pub async fn is_home_online(&self, deck_id: &str, home_engine_id: &str, is_home: bool) -> bool {
        if let Some(&forced) = self.home_online_override.lock().get(deck_id) {
            return forced;
        }
        if is_home {
            return true;
        }
        if let Some(connected) = mesh::connected_ids() {
            return connected.iter().any(|id| id == home_engine_id);
        }
        if let Ok(Some(mesh_actor)) = ActorRef::<mesh::Mesh>::lookup(mesh::MESH_ACTOR)
            && let Ok(status) = mesh_actor.ask(mesh::Peers).send().await
        {
            return status
                .peers
                .iter()
                .any(|p| p.id.0 == home_engine_id && p.reachable);
        }
        false
    }

    pub async fn build_mesh_status(&self, deck_id: &str) -> Result<DeckMeshStatus, String> {
        let (rec, home_engine_id, is_home) = self.resolve_deck_home(deck_id).await?;
        let local_engine_id = self.local_engine_id();
        let home_online = self.is_home_online(deck_id, &home_engine_id, is_home).await;
        let execution_paused_reason = if is_home {
            None
        } else if !home_online {
            Some("home_offline".to_owned())
        } else {
            Some("not_home_engine".to_owned())
        };
        let sources = self
            .store
            .list_source_statuses(deck_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        Ok(DeckMeshStatus {
            deck_id: deck_id.to_owned(),
            home_engine_id,
            local_engine_id,
            is_home,
            home_online,
            home_epoch: rec.home_epoch,
            execution_paused_reason,
            sources,
        })
    }

    pub fn update_cached_mesh(&self, deck_id: &str, mesh_status: DeckMeshStatus) {
        if let Some(entry) = self.live_cache.lock().get_mut(deck_id) {
            entry.status.mesh = Some(mesh_status);
        }
    }

    pub fn next_home_seq(&self, deck_id: &str, floor: u64) -> u64 {
        let counter = {
            let mut map = self.home_seq.lock();
            map.entry(deck_id.to_owned())
                .or_insert_with(|| Arc::new(AtomicU64::new(floor)))
                .clone()
        };
        let mut cur = counter.load(Ordering::Relaxed);
        loop {
            let next = cur.max(floor).saturating_add(1);
            match counter.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return next,
                Err(actual) => cur = actual,
            }
        }
    }

    pub fn is_deleted(&self, deck_id: &str) -> bool {
        self.deleted_decks.lock().contains(deck_id)
    }

    /// 233 §6.2: read a Deck's project label from `document::actor::ProjectOf`.
    pub async fn deck_project(&self, deck_id: &str) -> Option<String> {
        self.document
            .ask(document::actor::ProjectOf {
                doc: DocId(deck_id.to_owned()),
            })
            .send()
            .await
            .ok()
            .flatten()
    }

    /// 233 §6.2: refuse Deck writes / script runs when the Deck's project is archived.
    pub async fn check_deck_project_active(&self, deck_id: &str) -> Result<(), String> {
        let project = self.deck_project(deck_id).await;
        tools::project_gate::check_not_archived(project.as_deref())
    }

    pub fn head_pending_approval(&self, deck_id: &str) -> Option<PendingApproval> {
        self.pending_approvals
            .lock()
            .get(deck_id)
            .and_then(|q| q.first().cloned())
    }

    pub fn has_pending_approvals(&self, deck_id: &str) -> bool {
        self.pending_approvals
            .lock()
            .get(deck_id)
            .is_some_and(|q| !q.is_empty())
    }

    pub fn on_approval_requested(&self, ev: &ApprovalRequested) {
        let Some(deck_id) = self.deck_for_session(ev.session) else {
            return;
        };
        if self.is_deleted(&deck_id) {
            return;
        }
        let mut redacted_args = ev.args.clone();
        tools::secrets::redact_value(&mut redacted_args);
        let pending = PendingApproval {
            approval_id: ev.id,
            session_id: ev.session,
            tool: ev.tool.clone(),
            risk: ev.risk,
            args: redacted_args,
        };

        let head = {
            let mut map = self.pending_approvals.lock();
            let q = map.entry(deck_id.clone()).or_default();
            if !q.iter().any(|p| p.approval_id == pending.approval_id) {
                q.push(pending.clone());
            }
            q.first().cloned()
        };

        self.hub.broadcast(
            &deck_id,
            DeckRuntimeEvent::ApprovalPending {
                approval: pending.clone(),
            },
        );

        let updated_status = {
            let mut cache = self.live_cache.lock();
            if let Some(entry) = cache.get_mut(&deck_id) {
                if entry.status.state != RuntimeState::WaitingApproval {
                    self.pre_approval_state
                        .lock()
                        .entry(deck_id.clone())
                        .or_insert(entry.status.state);
                }
                entry.status.state = RuntimeState::WaitingApproval;
                entry.status.pending_approval = head;
                Some(entry.status.clone())
            } else {
                None
            }
        };
        if let Some(st) = updated_status {
            self.hub
                .broadcast(&deck_id, DeckRuntimeEvent::Status { status: st });
        }
    }

    pub fn on_approval_resolved(&self, ev: &ApprovalResolved) {
        let (deck_id, next_head) = {
            let mut map = self.pending_approvals.lock();
            let mut found = None;
            let mut next = None;
            for (k, q) in map.iter_mut() {
                if let Some(pos) = q.iter().position(|p| p.approval_id == ev.id) {
                    q.remove(pos);
                    found = Some(k.clone());
                    next = q.first().cloned();
                    break;
                }
            }
            if let Some(ref id) = found
                && next.is_none()
            {
                map.remove(id);
            }
            (found, next)
        };
        let Some(deck_id) = deck_id else {
            return;
        };
        if self.is_deleted(&deck_id) {
            return;
        }
        let approved = ev.decision == Decision::Allow && !ev.timed_out && !ev.dismissed;
        self.hub.broadcast(
            &deck_id,
            DeckRuntimeEvent::ApprovalCleared {
                approval_id: ev.id,
                approved,
            },
        );

        if let Some(ref next_pending) = next_head {
            self.hub.broadcast(
                &deck_id,
                DeckRuntimeEvent::ApprovalPending {
                    approval: next_pending.clone(),
                },
            );
        }

        let updated_status = {
            let mut cache = self.live_cache.lock();
            if let Some(entry) = cache.get_mut(&deck_id) {
                if let Some(next_pending) = next_head {
                    entry.status.state = RuntimeState::WaitingApproval;
                    entry.status.pending_approval = Some(next_pending);
                } else {
                    let restored = self.pre_approval_state.lock().remove(&deck_id);
                    entry.status.pending_approval = None;
                    if entry.status.state == RuntimeState::WaitingApproval {
                        entry.status.state = restored.unwrap_or(if entry.status.checkout_alive {
                            RuntimeState::Streaming
                        } else {
                            RuntimeState::Stopped
                        });
                    }
                }
                Some(entry.status.clone())
            } else {
                if next_head.is_none() {
                    self.pre_approval_state.lock().remove(&deck_id);
                }
                None
            }
        };
        if let Some(st) = updated_status {
            self.hub
                .broadcast(&deck_id, DeckRuntimeEvent::Status { status: st });
        }
    }
}

/// Error returned when a mutating `deck_interact` RPC call lacks a live human owner press.
pub(crate) const UNAUTHORIZED_INTERACT_ERR: &str =
    "unauthorized: human owner press required for mutating deck_interact";

/// Commands processed strictly sequentially by a single Deck's `DeckOwner` task.
enum OwnerCmd {
    Control {
        op: RuntimeControlOp,
        reply: oneshot::Sender<Result<DeckRuntimeStatus, String>>,
    },
    Interact {
        request_id: String,
        caller_id: String,
        action: String,
        args: Value,
        expected_rev: Option<u64>,
        allow_mutating: bool,
        reply: oneshot::Sender<Result<InteractResponse, String>>,
    },
    RevisionApproved {
        script: ScriptRevision,
        auto_start: bool,
    },
    ScheduleUpdated {
        interval_secs: Option<u64>,
        cron: Option<String>,
    },
    TrustChanged {
        trusted: bool,
    },
    TrustRevoked {
        reply: oneshot::Sender<()>,
    },
    Delete,
    Shutdown,
}

/// Structured outcome of checking whether a Deck document exists in `DocumentActor`.
///
/// Only [`Self::is_definitively_missing`] (`Deleted`, `NotFound`, `NotADeck`) authorizes
/// destructive teardown of engine-local Deck state. Hub-lease refusals (`Forbidden` / `NotHub`)
/// and transient actor/IPC/IO errors must never wipe SQLite rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DeckCheckError {
    /// Already tombstoned locally (`SharedDeckState::is_deleted`).
    Deleted,
    /// Document store definitively reported the Deck document does not exist.
    NotFound(String),
    /// Document store reported the document ID exists but is not a Deck.
    NotADeck(String),
    /// Hub lease not held or access refused (e.g. `DeckDocError::Forbidden("NotHub:...")`).
    Forbidden(String),
    /// Any transient actor, IPC, internal, or unexpected error.
    Transient(String),
}

impl DeckCheckError {
    pub(crate) fn is_definitively_missing(&self) -> bool {
        matches!(self, Self::Deleted | Self::NotFound(_) | Self::NotADeck(_))
    }
}

impl std::fmt::Display for DeckCheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Deleted => write!(f, "deck has been deleted"),
            Self::NotFound(m) => write!(f, "not found: {m}"),
            Self::NotADeck(m) => write!(f, "not a deck: {m}"),
            Self::Forbidden(m) => write!(f, "{m}"),
            Self::Transient(m) => write!(f, "{m}"),
        }
    }
}

pub(crate) fn classify_doc_send_err<M>(
    err: kameo::error::SendError<M, DeckDocError>,
) -> DeckCheckError {
    match err {
        kameo::error::SendError::HandlerError(DeckDocError::NotFound(m)) => {
            DeckCheckError::NotFound(m)
        }
        kameo::error::SendError::HandlerError(DeckDocError::NotADeck(m)) => {
            DeckCheckError::NotADeck(m)
        }
        kameo::error::SendError::HandlerError(DeckDocError::Forbidden(m)) => {
            DeckCheckError::Forbidden(m)
        }
        kameo::error::SendError::HandlerError(other) => {
            DeckCheckError::Transient(other.to_string())
        }
        other => DeckCheckError::Transient(format!("{other}")),
    }
}

enum RecoveryOutcome {
    CleanedUp,
    Deferred,
    Idle,
    Resumed,
}

/// Top-level Kameo actor supervising all Deck owners, document operations, scripts, and subscriptions.
pub struct DeckSupervisor {
    shared: SharedDeckState,
    pool: Option<Arc<MontyPool>>,
    owners: HashMap<String, mpsc::Sender<OwnerCmd>>,
    /// Decks deferred during boot recovery due to `NotHub`/transient errors; retried on hub lease
    /// settle or short backoff without wiping SQLite state.
    pending_recovery: HashSet<String>,
    recovery_retry_active: Arc<AtomicBool>,
}

impl kameo::Actor for DeckSupervisor {
    type Args = Self;
    type Error = anyhow::Error;

    async fn on_start(args: Self::Args, _actor_ref: ActorRef<Self>) -> Result<Self, Self::Error> {
        Ok(args)
    }

    async fn on_stop(
        &mut self,
        _actor_ref: kameo::actor::WeakActorRef<Self>,
        _reason: kameo::error::ActorStopReason,
    ) -> Result<(), Self::Error> {
        for (_, tx) in self.owners.drain() {
            let _ = tx.try_send(OwnerCmd::Shutdown);
        }
        Ok(())
    }
}

impl DeckSupervisor {
    pub fn new(
        store: DeckStore,
        runtime: Runtime,
        document: ActorRef<DocumentActor>,
        registry: ActorRef<ToolRegistry>,
        pool: Option<Arc<MontyPool>>,
    ) -> (Self, SharedDeckState) {
        let default_adapter: Arc<dyn SourceTriggerAdapter> =
            Arc::new(HostTriggerSpecAdapter::new(store.clone(), document.clone()));
        let shared = SharedDeckState {
            store,
            hub: Arc::new(DeckHub::new()),
            runtime,
            document,
            registry,
            local_engine_id: Arc::new(RwLock::new("local".to_owned())),
            home_online_override: Arc::new(Mutex::new(HashMap::new())),
            source_ingest_rate_cap: Arc::new(AtomicUsize::new(MAX_SOURCE_INGEST_PER_SEC)),
            trigger_adapter: Arc::new(RwLock::new(default_adapter)),
            home_seq: Arc::new(Mutex::new(HashMap::new())),
            pending_approvals: Arc::new(Mutex::new(HashMap::new())),
            pre_approval_state: Arc::new(Mutex::new(HashMap::new())),
            session_index: Arc::new(Mutex::new(HashMap::new())),
            live_cache: Arc::new(Mutex::new(HashMap::new())),
            deleted_decks: Arc::new(Mutex::new(HashSet::new())),
            cancel_tokens: Arc::new(Mutex::new(HashMap::new())),
            busy_steps: Arc::new(Mutex::new(HashSet::new())),
            article_cache: Arc::new(RwLock::new(None)),
        };
        let sup = Self {
            shared: shared.clone(),
            pool,
            owners: HashMap::new(),
            pending_recovery: HashSet::new(),
            recovery_retry_active: Arc::new(AtomicBool::new(false)),
        };
        (sup, shared)
    }

    async fn resolve_pool(&mut self) -> Result<Arc<MontyPool>, String> {
        if let Some(p) = &self.pool {
            return Ok(p.clone());
        }
        let arc = agent::repl::open_default_pool(DECK_POOL_MAX)
            .await
            .ok_or_else(|| "failed to initialize Deck Monty pool".to_owned())?;
        self.pool = Some(arc.clone());
        Ok(arc)
    }

    /// Verify the Deck document exists in `DocumentActor` (hub-gated) while preserving structured errors.
    async fn verify_deck_exists_typed(
        &self,
        deck_id: &str,
    ) -> Result<DeckDocSnapshot, DeckCheckError> {
        if self.shared.is_deleted(deck_id) {
            return Err(DeckCheckError::Deleted);
        }
        self.read_doc_typed(deck_id, Principal::Helper).await
    }

    /// Verify the Deck document exists in `DocumentActor` before creating SQLite metadata or owners (229 H2).
    async fn verify_deck_exists(&self, deck_id: &str) -> Result<DeckDocSnapshot, String> {
        self.verify_deck_exists_typed(deck_id)
            .await
            .map_err(|e| match e {
                DeckCheckError::Deleted => format!("deck `{deck_id}` has been deleted"),
                other => other.to_string(),
            })
    }

    /// Enforce single authoritative home engine ownership (runtime execution is NOT CRDT-elected).
    async fn require_home(&self, deck_id: &str) -> Result<(DeckRecord, String), String> {
        self.verify_deck_exists(deck_id).await?;
        let (rec, home, is_home) = self.shared.resolve_deck_home(deck_id).await?;
        if !is_home {
            return Err(format!(
                "not_home: deck `{deck_id}` is homed on `{home}`, this engine is `{}` (execution is paused on non-home engines)",
                self.shared.local_engine_id()
            ));
        }
        Ok((rec, home))
    }

    /// Seat isolated per-Deck working dir, write root, and session approval policy (229 H1).
    /// Default reviewed Decks (and any non-home engine) pin `approvals=true`; trusted Decks on
    /// their authoritative home engine pin `approvals=false` (preserving non-bypassable
    /// `human_only`/`always_ask`/risk-cap/OS safeguards in `ToolRegistry`).
    async fn configure_deck_session(
        &self,
        deck_id: &str,
        session_id: SessionId,
    ) -> Result<PathBuf, String> {
        let work_dir = self
            .shared
            .store
            .deck_work_dir(deck_id)
            .map_err(|e| format!("{e:#}"))?;
        tools::seat::set_cwd(session_id, Some(work_dir.clone()));
        tools::seat::set_write_root(session_id, Some(work_dir.clone()));
        let is_home = self
            .shared
            .resolve_deck_home(deck_id)
            .await
            .map(|(_, _, h)| h)
            .unwrap_or(false);
        let trusted = is_home && self.shared.store.is_trusted(deck_id).await.unwrap_or(false);
        if let Ok(Some(meta)) = self.shared.store.get_deck(deck_id).await {
            let active = self
                .shared
                .store
                .get_active_script(deck_id)
                .await
                .ok()
                .flatten();
            let eff = meta.effective_limits(active.as_ref());
            tools::seat::set_deck_invoke_limits(session_id, eff);
        }
        let _ = self
            .shared
            .registry
            .ask(SetApprovals {
                session: Some(session_id),
                enabled: !trusted,
                clear: false,
            })
            .await;
        Ok(work_dir)
    }

    async fn ensure_owner(&mut self, deck_id: &str) -> Result<mpsc::Sender<OwnerCmd>, String> {
        self.verify_deck_exists(deck_id).await?;
        if let Some(tx) = self.owners.get(deck_id)
            && !tx.is_closed()
        {
            return Ok(tx.clone());
        }
        let rec = self
            .shared
            .store
            .ensure_deck(deck_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        self.shared.register_session(deck_id, rec.session_id);
        let work_dir = self.configure_deck_session(deck_id, rec.session_id).await?;
        let pool = self.resolve_pool().await?;
        let (tx, rx) = mpsc::channel(64);
        let owner =
            DeckOwner::load(deck_id.to_owned(), rec, work_dir, self.shared.clone(), pool).await?;
        tokio::spawn(owner.run(rx));
        self.owners.insert(deck_id.to_owned(), tx.clone());
        Ok(tx)
    }

    /// Read live runtime status/snapshot/frame directly from `live_cache` or SQLite
    /// WITHOUT ever awaiting `DeckOwner` (prevents global supervisor deadlock during approvals, 229 B4).
    /// Caller must ensure `deck_id` exists in `DocumentActor` first!
    async fn get_runtime_snapshot(
        &mut self,
        deck_id: &str,
    ) -> Result<(DeckRuntimeStatus, Option<DeckSnapshot>, Option<LiveFrame>), String> {
        let mesh_status = self.shared.build_mesh_status(deck_id).await.ok();
        if let Some(cached) = self.shared.live_cache.lock().get_mut(deck_id) {
            if let Some(ref ms) = mesh_status {
                cached.status.mesh = Some(ms.clone());
            }
            let mut st = cached.status.clone();
            if let Some(pa) = self.shared.head_pending_approval(deck_id) {
                st.state = RuntimeState::WaitingApproval;
                st.pending_approval = Some(pa);
            }
            return Ok((st, cached.last_snapshot.clone(), cached.live_frame.clone()));
        }

        // Cold read from SQLite without spinning up a Monty pool if not yet running.
        let rec = self
            .shared
            .store
            .ensure_deck(deck_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        self.shared.register_session(deck_id, rec.session_id);
        let trusted = self.shared.store.is_trusted(deck_id).await.unwrap_or(false);
        let log = self
            .shared
            .store
            .get_run_log(deck_id)
            .await
            .unwrap_or_default();
        let snap = self
            .shared
            .store
            .get_last_snapshot(deck_id)
            .await
            .unwrap_or(None);
        let pending_approval = self.shared.head_pending_approval(deck_id);
        let status = DeckRuntimeStatus {
            deck_id: deck_id.to_owned(),
            session_id: rec.session_id,
            state: if pending_approval.is_some() {
                RuntimeState::WaitingApproval
            } else {
                RuntimeState::Stopped
            },
            run_epoch: rec.run_epoch,
            active_rev: rec.active_rev,
            pending_rev: rec.pending_rev,
            stale: log.stale,
            last_ok_snapshot_id: log.last_ok_snapshot_id,
            last_ok_at: log.last_ok_at,
            last_error: log.last_error,
            last_error_at: log.last_error_at,
            consecutive_failures: log.consecutive_failures,
            step_count: 0,
            checkout_alive: false,
            pending_approval,
            mesh: mesh_status,
            trusted,
        };
        Ok((status, snap, None))
    }

    async fn mirror_script_ref(&self, deck_id: &str) {
        let Ok(Some(rec)) = self.shared.store.get_deck(deck_id).await else {
            return;
        };
        let active = match rec.active_rev {
            Some(r) => self
                .shared
                .store
                .get_script_revision(deck_id, r)
                .await
                .ok()
                .flatten(),
            None => None,
        };
        let (eff_interval, eff_cron) = rec.effective_schedule(active.as_ref());
        let schedule = eff_cron.or_else(|| eff_interval.map(|secs| format!("every {secs}s")));
        let script_ref = DeckScriptRef {
            active_rev: rec.active_rev,
            pending_rev: rec.pending_rev,
            mode: active.as_ref().map(|s| s.mode.as_str().to_owned()),
            schedule,
            updated_at: Utc::now().timestamp_millis(),
        };
        let _ = self
            .shared
            .document
            .ask(DeckCall {
                doc: DocId(deck_id.to_owned()),
                by: Principal::Helper,
                op: DeckOp::UpdateScriptRef { script_ref },
            })
            .send()
            .await;
    }

    async fn read_doc_typed(
        &self,
        deck_id: &str,
        by: Principal,
    ) -> Result<DeckDocSnapshot, DeckCheckError> {
        let reply = self
            .shared
            .document
            .ask(DeckCall {
                doc: DocId(deck_id.to_owned()),
                by,
                op: DeckOp::Read,
            })
            .send()
            .await
            .map_err(classify_doc_send_err)?;
        match reply {
            DeckCallReply::Snapshot(s) => Ok(s),
            _ => Err(DeckCheckError::Transient(
                "unexpected reply from document actor".into(),
            )),
        }
    }

    async fn read_doc(&self, deck_id: &str, by: Principal) -> Result<DeckDocSnapshot, String> {
        self.read_doc_typed(deck_id, by)
            .await
            .map_err(|e| e.to_string())
    }

    /// Replica-safe Deck snapshot + `meta.pin` read preserving structured error classification.
    async fn read_doc_mirror_typed(
        &self,
        deck_id: &str,
    ) -> Result<DeckMirrorSnapshot, DeckCheckError> {
        if self.shared.is_deleted(deck_id) {
            return Err(DeckCheckError::Deleted);
        }
        self.shared
            .document
            .ask(ReadDeckMirror {
                doc: DocId(deck_id.to_owned()),
            })
            .send()
            .await
            .map_err(classify_doc_send_err)
    }

    /// Replica-safe Deck snapshot + `meta.pin` read that serves from any engine's replicated local
    /// store without tripping the hub/home write gate (`NotHub`).
    async fn read_doc_mirror(&self, deck_id: &str) -> Result<DeckMirrorSnapshot, String> {
        self.read_doc_mirror_typed(deck_id)
            .await
            .map_err(|e| e.to_string())
    }

    /// One-time idempotent migration of a pre-replication `deck_meta` pin into the Deck Y.Doc's
    /// replicated `meta.pin` map (`only_if_unset: true` guarantees an existing replicated pin or
    /// unpin tombstone is never overwritten).
    async fn migrate_legacy_pin(&self, deck_id: &str, legacy_pin: &DeckPin) {
        if let Err(e) = self
            .doc_op(
                deck_id,
                Principal::Helper,
                DeckOp::SetPin {
                    pin: Some(to_doc_pin(legacy_pin)),
                    only_if_unset: true,
                },
            )
            .await
        {
            tracing::debug!(
                deck = %deck_id,
                error = %e,
                "deck pin migration skipped (non-serving or unavailable)"
            );
        }
    }

    async fn deck_title(&self, deck_id: &str) -> String {
        self.read_doc(deck_id, Principal::Helper)
            .await
            .map(|d| d.title)
            .unwrap_or_default()
    }

    async fn publish_changed(&self, deck_id: &str, title: String, deleted: bool) {
        self.shared
            .runtime
            .publish(DeckChanged {
                deck_id: deck_id.to_owned(),
                title,
                updated_ms: Utc::now().timestamp_millis(),
                deleted,
            })
            .await;
    }

    async fn cleanup_deleted_deck(&mut self, deck_id: &str, title: String) {
        // 1. Mark tombstoned immediately so any in-flight turn in DeckOwner is fenced out.
        self.shared.mark_deleted(deck_id);

        // 2. Stop & reap the DeckOwner if active. Never silently drop Delete if the channel is full.
        if let Some(tx) = self.owners.remove(deck_id)
            && let Err(tokio::sync::mpsc::error::TrySendError::Full(cmd)) =
                tx.try_send(OwnerCmd::Delete)
        {
            tokio::spawn(async move {
                let _ = tx.send(cmd).await;
            });
        }

        // 3. Clean up SQLite rows, `.monty` dump, spill dir, seat, and isolated work dir.
        if let Ok(Some(session_id)) = self.shared.store.delete_deck_state(deck_id).await {
            self.shared.session_index.lock().remove(&session_id);
            tools::seat::forget(session_id);
            let _ = std::fs::remove_file(self.shared.store.monty_dump_path(session_id));
            let _ =
                std::fs::remove_dir_all(self.shared.store.spill_dir().join(session_id.to_string()));
        }
        if let Ok(work_dir) = self.shared.store.deck_work_dir_path(deck_id)
            && work_dir.exists()
        {
            let _ = std::fs::remove_dir_all(work_dir);
        }

        // 4. Close any remaining subscribers AFTER state teardown completes, then prune hub entry.
        self.shared.hub.broadcast(
            deck_id,
            DeckRuntimeEvent::Closed {
                reason: "deck_deleted".into(),
            },
        );
        self.shared.hub.remove_deck(deck_id);

        self.publish_changed(deck_id, title, true).await;
    }
}

// ---------------------------------------------------------------------------
// Per-Deck single runtime owner task
// ---------------------------------------------------------------------------

struct DeckOwner {
    deck_id: String,
    session_id: SessionId,
    work_dir: PathBuf,
    shared: SharedDeckState,
    pool: Arc<MontyPool>,
    checkout: Option<DeckCheckout>,
    active_script: Option<ScriptRevision>,
    pending_rev: Option<u64>,
    state: RuntimeState,
    trusted: bool,
    run_epoch: u64,
    seq: u64,
    step_count: u64,
    last_snapshot: Option<DeckSnapshot>,
    live_frame: Option<LiveFrame>,
    last_state: Value,
    stale: bool,
    last_ok_snapshot_id: Option<String>,
    last_ok_at: Option<String>,
    last_error: Option<String>,
    last_error_at: Option<String>,
    consecutive_failures: u32,
    schedule_override: bool,
    schedule_interval_secs: Option<u64>,
    schedule_cron: Option<String>,
    next_wake: Option<Instant>,
    next_run_at: Option<String>,
    /// Set when a declared action (e.g., fire-and-forget `write_now`) calls `deck_sleep(...)`
    /// to trigger an immediate background collection step (and its short continuations).
    pending_action_step: bool,
}

/// Streams non-durable `deck_emit` payloads immediately to `DeckHub` + `live_cache` mid-turn
/// (until the first durable emit in the turn, preserving strict `(run_epoch, seq)` ordering).
struct LiveEmitStreamer {
    shared: SharedDeckState,
    deck_id: String,
    script_rev: u64,
    run_epoch: u64,
    seq: u64,
    cancel: CancellationToken,
    merged_frame: Option<Value>,
    last_live_frame: Option<LiveFrame>,
    streamed_prefix_count: usize,
    saw_durable: bool,
}

impl LiveEmitStreamer {
    fn new(owner: &DeckOwner, script_rev: u64, run_epoch: u64, cancel: CancellationToken) -> Self {
        let base = match (&owner.live_frame, &owner.last_snapshot) {
            (Some(f), Some(s)) => {
                if (f.run_epoch, f.seq) >= (s.run_epoch, s.seq) {
                    Some(f.data.clone())
                } else {
                    Some(s.data.clone())
                }
            }
            (Some(f), None) => Some(f.data.clone()),
            (None, Some(s)) => Some(s.data.clone()),
            (None, None) => None,
        };
        Self {
            shared: owner.shared.clone(),
            deck_id: owner.deck_id.clone(),
            script_rev,
            run_epoch,
            seq: owner.seq,
            cancel,
            merged_frame: base,
            last_live_frame: None,
            streamed_prefix_count: 0,
            saw_durable: false,
        }
    }

    fn on_emit(&mut self, emit: &EmittedPayload) {
        if self.saw_durable {
            return;
        }
        if emit.durable {
            self.saw_durable = true;
            return;
        }
        self.streamed_prefix_count += 1;
        if self.cancel.is_cancelled() || self.shared.is_deleted(&self.deck_id) {
            return;
        }
        let frame_data = match emit.section.as_deref() {
            Some(sec_key) => {
                let merged =
                    merge_section_payload(self.merged_frame.as_ref(), sec_key, emit.data.clone());
                let encoded_len = serde_json::to_vec(&merged)
                    .map(|b| b.len())
                    .unwrap_or(usize::MAX);
                if encoded_len > MAX_LIVE_FRAME_BYTES {
                    tracing::warn!(
                        deck = %self.deck_id,
                        "merged mid-turn live frame ({encoded_len} bytes) exceeds limit ({MAX_LIVE_FRAME_BYTES} bytes); dropping"
                    );
                    return;
                }
                merged
            }
            None => emit.data.clone(),
        };
        self.merged_frame = Some(frame_data.clone());
        self.seq += 1;
        let frame = LiveFrame {
            deck_id: self.deck_id.clone(),
            script_rev: self.script_rev,
            run_epoch: self.run_epoch,
            seq: self.seq,
            data: frame_data,
            section: emit.section.clone(),
            emitted_at: Utc::now().to_rfc3339(),
        };
        self.last_live_frame = Some(frame.clone());
        if let Some(entry) = self.shared.live_cache.lock().get_mut(&self.deck_id) {
            entry.live_frame = Some(frame.clone());
        }
        if self.shared.hub.admit_emit(&self.deck_id) {
            self.shared
                .hub
                .broadcast(&self.deck_id, DeckRuntimeEvent::LiveFrame { frame });
        } else {
            tracing::debug!(deck = %self.deck_id, "deck mid-turn live frame broadcast rate-limited (state kept)");
        }
    }
}

impl DeckOwner {
    async fn load(
        deck_id: String,
        rec: DeckRecord,
        work_dir: PathBuf,
        shared: SharedDeckState,
        pool: Arc<MontyPool>,
    ) -> Result<Self, String> {
        let active_script = shared
            .store
            .get_active_script(&deck_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let last_snapshot = shared
            .store
            .get_last_snapshot(&deck_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let checkpoint = shared
            .store
            .get_checkpoint(&deck_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let log = shared
            .store
            .get_run_log(&deck_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let trusted = shared.store.is_trusted(&deck_id).await.unwrap_or(false);

        let owner = Self {
            deck_id,
            session_id: rec.session_id,
            work_dir,
            shared,
            pool,
            checkout: None,
            active_script,
            pending_rev: rec.pending_rev,
            state: RuntimeState::Stopped,
            trusted,
            run_epoch: rec.run_epoch,
            seq: last_snapshot.as_ref().map(|s| s.seq).unwrap_or(0),
            step_count: 0,
            last_snapshot,
            live_frame: None,
            last_state: checkpoint.map(|c| c.state).unwrap_or(Value::Null),
            stale: log.stale,
            last_ok_snapshot_id: log.last_ok_snapshot_id,
            last_ok_at: log.last_ok_at,
            last_error: log.last_error,
            last_error_at: log.last_error_at,
            consecutive_failures: log.consecutive_failures,
            schedule_override: rec.schedule_override,
            schedule_interval_secs: rec.schedule_interval_secs,
            schedule_cron: rec.schedule_cron,
            next_wake: None,
            next_run_at: None,
            pending_action_step: false,
        };
        owner.sync_live_cache();
        Ok(owner)
    }

    fn status(&self) -> DeckRuntimeStatus {
        let pending_approval = self.shared.head_pending_approval(&self.deck_id);
        let state = if pending_approval.is_some() {
            RuntimeState::WaitingApproval
        } else {
            self.state
        };
        let cached_mesh = self
            .shared
            .live_cache
            .lock()
            .get(&self.deck_id)
            .and_then(|c| c.status.mesh.clone());
        DeckRuntimeStatus {
            deck_id: self.deck_id.clone(),
            session_id: self.session_id,
            state,
            run_epoch: self.run_epoch,
            active_rev: self.active_script.as_ref().map(|s| s.rev),
            pending_rev: self.pending_rev,
            stale: self.stale,
            last_ok_snapshot_id: self.last_ok_snapshot_id.clone(),
            last_ok_at: self.last_ok_at.clone(),
            last_error: self.last_error.clone(),
            last_error_at: self.last_error_at.clone(),
            consecutive_failures: self.consecutive_failures,
            step_count: self.step_count,
            checkout_alive: self.checkout.as_ref().is_some_and(DeckCheckout::is_alive),
            pending_approval,
            mesh: cached_mesh,
            trusted: self.trusted,
        }
    }

    fn sync_live_cache(&self) {
        if self.shared.is_deleted(&self.deck_id) {
            return;
        }
        let status = self.status();
        self.shared.live_cache.lock().insert(
            self.deck_id.clone(),
            LiveDeckCache {
                status,
                last_snapshot: self.last_snapshot.clone(),
                live_frame: self.live_frame.clone(),
                next_run_at: self.next_run_at.clone(),
            },
        );
    }

    fn broadcast_status(&self) {
        if self.shared.is_deleted(&self.deck_id) {
            return;
        }
        let st = self.status();
        self.shared.live_cache.lock().insert(
            self.deck_id.clone(),
            LiveDeckCache {
                status: st.clone(),
                last_snapshot: self.last_snapshot.clone(),
                live_frame: self.live_frame.clone(),
                next_run_at: self.next_run_at.clone(),
            },
        );
        self.shared
            .hub
            .broadcast(&self.deck_id, DeckRuntimeEvent::Status { status: st });
    }

    /// Returns `true` when the Deck was deleted, `run_epoch` moved, or `script_rev` is no longer active (229 H2).
    async fn is_fenced(&mut self, turn_epoch: u64, script_rev: u64) -> bool {
        if self.shared.is_deleted(&self.deck_id) || self.run_epoch != turn_epoch {
            return true;
        }
        !self
            .shared
            .store
            .is_active_rev(&self.deck_id, script_rev)
            .await
            .unwrap_or(false)
    }

    fn turn_context(&self, trigger: RunTrigger) -> TurnContext {
        TurnContext {
            last_state: self.last_state.clone(),
            last_snapshot: self
                .last_snapshot
                .as_ref()
                .map(|s| s.data.clone())
                .unwrap_or(Value::Null),
            deck_id: Some(self.deck_id.clone()),
            store: Some(self.shared.store.clone()),
            dry_run: false,
            trigger,
        }
    }

    async fn run(mut self, mut rx: mpsc::Receiver<OwnerCmd>) {
        let mut deleted = false;
        let mut pause_watch = self.shared.runtime.pause_all_watch();
        let mut was_paused = pause_watch.borrow().paused;
        let mut held_tick_while_paused = false;
        loop {
            match self.next_wake {
                Some(deadline) => {
                    tokio::select! {
                        biased;
                        cmd = rx.recv() => {
                            let Some(cmd) = cmd else { break };
                            match self.handle_cmd(cmd).await {
                                CmdFlow::Continue => {}
                                CmdFlow::Stop => break,
                                CmdFlow::Deleted => { deleted = true; break; }
                            }
                        }
                        changed = pause_watch.changed() => {
                            if changed.is_err() { continue }
                            let now_paused = pause_watch.borrow_and_update().paused;
                            if !was_paused && now_paused {
                                self.shared.cancel_token(&self.deck_id);
                            } else if was_paused && !now_paused {
                                self.shared.rotate_cancel_token(&self.deck_id);
                                if held_tick_while_paused {
                                    held_tick_while_paused = false;
                                    self.handle_tick().await;
                                }
                            }
                            was_paused = now_paused;
                        }
                        _ = tokio::time::sleep_until(deadline) => {
                            self.clear_next_wake();
                            if self.shared.is_deleted(&self.deck_id) {
                                deleted = true;
                                break;
                            }
                            if self.shared.runtime.is_paused_all() {
                                held_tick_while_paused = true;
                            } else {
                                self.handle_tick().await;
                            }
                        }
                    }
                }
                None => {
                    tokio::select! {
                        biased;
                        cmd = rx.recv() => {
                            let Some(cmd) = cmd else { break };
                            match self.handle_cmd(cmd).await {
                                CmdFlow::Continue => {}
                                CmdFlow::Stop => break,
                                CmdFlow::Deleted => {
                                    deleted = true;
                                    break;
                                }
                            }
                        }
                        changed = pause_watch.changed() => {
                            if changed.is_err() { continue }
                            let now_paused = pause_watch.borrow_and_update().paused;
                            if !was_paused && now_paused {
                                self.shared.cancel_token(&self.deck_id);
                            } else if was_paused && !now_paused {
                                self.shared.rotate_cancel_token(&self.deck_id);
                                if held_tick_while_paused {
                                    held_tick_while_paused = false;
                                    self.handle_tick().await;
                                }
                            }
                            was_paused = now_paused;
                        }
                    }
                }
            }
        }
        if deleted || self.shared.is_deleted(&self.deck_id) {
            // Drop checkout without writing any checkpoint to SQLite or disk;
            // `DeckSupervisor::cleanup_deleted_deck` broadcasts `Closed { reason: "deck_deleted" }`
            // once SQLite, `.monty`, work_dir, and seat teardown completes.
            if let Some(checkout) = self.checkout.take() {
                drop(checkout);
            }
        } else {
            let _ = self.stop_checkout().await;
            self.shared.hub.broadcast(
                &self.deck_id,
                DeckRuntimeEvent::Closed {
                    reason: "deck_owner_stopped".into(),
                },
            );
        }
    }

    async fn handle_cmd(&mut self, cmd: OwnerCmd) -> CmdFlow {
        match cmd {
            OwnerCmd::Shutdown => {
                let _ = self.stop_checkout().await;
                return CmdFlow::Stop;
            }
            OwnerCmd::Delete => {
                self.pending_action_step = false;
                self.clear_next_wake();
                self.live_frame = None;
                self.run_epoch += 1;
                self.state = RuntimeState::Stopped;
                if let Some(checkout) = self.checkout.take() {
                    drop(checkout);
                }
                return CmdFlow::Deleted;
            }
            OwnerCmd::Control { op, reply } => {
                let res = if self.shared.is_deleted(&self.deck_id) {
                    Err(format!("deck `{}` has been deleted", self.deck_id))
                } else {
                    self.handle_control(op).await
                };
                let _ = reply.send(res);
            }
            OwnerCmd::Interact {
                request_id,
                caller_id,
                action,
                args,
                expected_rev,
                allow_mutating,
                reply,
            } => {
                if reply.is_closed() {
                    // Caller disconnected before execution began — do not replay mutation.
                    return CmdFlow::Continue;
                }
                let resp = self
                    .handle_interact(
                        request_id,
                        caller_id,
                        action,
                        args,
                        expected_rev,
                        allow_mutating,
                    )
                    .await;
                let _ = reply.send(resp);
            }
            OwnerCmd::RevisionApproved { script, auto_start } => {
                if !self.shared.is_deleted(&self.deck_id) {
                    self.handle_revision_approved(script, auto_start).await;
                }
            }
            OwnerCmd::ScheduleUpdated {
                interval_secs,
                cron,
            } => {
                if !self.shared.is_deleted(&self.deck_id) {
                    self.schedule_override = true;
                    self.schedule_interval_secs = interval_secs;
                    self.schedule_cron = cron;
                    if matches!(
                        self.state,
                        RuntimeState::Streaming | RuntimeState::ScheduledIdle
                    ) && let Some(script) = self.active_script.clone()
                    {
                        self.schedule_next_wake(&script, None);
                    }
                    self.broadcast_status();
                }
            }
            OwnerCmd::TrustChanged { trusted } => {
                if !self.shared.is_deleted(&self.deck_id) {
                    // Enabling trust must preserve current script activity (never auto-start a paused Deck).
                    self.trusted = trusted;
                    self.broadcast_status();
                }
            }
            OwnerCmd::TrustRevoked { reply } => {
                if !self.shared.is_deleted(&self.deck_id) {
                    self.handle_trust_revoked().await;
                }
                let _ = reply.send(());
            }
        }
        CmdFlow::Continue
    }

    async fn refresh_scripts_from_store(&mut self) -> Result<(), String> {
        if let Ok(Some(rec)) = self.shared.store.get_deck(&self.deck_id).await {
            self.pending_rev = rec.pending_rev;
            self.schedule_override = rec.schedule_override;
            self.schedule_interval_secs = rec.schedule_interval_secs;
            self.schedule_cron = rec.schedule_cron;
        }
        match self.shared.store.get_active_script(&self.deck_id).await {
            Ok(active) => {
                self.active_script = active;
                Ok(())
            }
            Err(e) => {
                self.active_script = None;
                Err(format!("{e:#}"))
            }
        }
    }

    fn clear_next_wake(&mut self) {
        self.next_wake = None;
        self.next_run_at = None;
    }

    fn set_next_wake_delta(&mut self, delta: Duration) {
        let clamped = delta.min(Duration::from_secs(MAX_INTERVAL_SECS));
        self.next_wake = Instant::now().checked_add(clamped);
        self.next_run_at = chrono::Duration::from_std(clamped)
            .ok()
            .map(|d| (Utc::now() + d).to_rfc3339());
    }

    async fn bump_epoch(&mut self) -> u64 {
        self.run_epoch = self.run_epoch.saturating_add(1);
        let _ = self
            .shared
            .store
            .set_run_epoch(&self.deck_id, self.run_epoch)
            .await;
        self.run_epoch
    }

    /// 229 B3 & H7: Approving a new revision stops any previous checkout, clears stale transient
    /// `live_frame`, and bumps `run_epoch` (even if paused/stopped).
    /// - In reviewed mode ("Approve only"), `auto_start == false` so the Deck stays `Stopped`
    ///   until explicit owner `Start`.
    /// - Under permanent Deck trust, `auto_start` mirrors the prior enabled schedule/stream state:
    ///   if previously streaming/scheduled, activates immediately; if paused/stopped, stays stopped.
    async fn handle_revision_approved(&mut self, script: ScriptRevision, auto_start: bool) {
        self.pending_action_step = false;
        self.clear_next_wake();
        self.active_script = Some(script);
        let _ = self.refresh_scripts_from_store().await;

        if self.checkout.is_some() {
            let _ = self.stop_checkout().await;
        }
        let _ = self
            .shared
            .store
            .reset_trigger_states_for_deck(&self.deck_id)
            .await;
        self.live_frame = None;
        self.bump_epoch().await;
        if auto_start {
            let _ = self.handle_control(RuntimeControlOp::Start).await;
        } else {
            self.state = RuntimeState::Stopped;
            self.broadcast_status();
        }
    }

    /// Immediately terminate active execution after owner trust revocation while keeping
    /// `last_snapshot` visible and intact.
    async fn handle_trust_revoked(&mut self) {
        self.trusted = false;
        self.pending_action_step = false;
        self.clear_next_wake();
        if let Some(checkout) = self.checkout.take() {
            drop(checkout);
        }
        self.live_frame = None;
        self.shared.pending_approvals.lock().remove(&self.deck_id);
        self.shared.pre_approval_state.lock().remove(&self.deck_id);
        self.bump_epoch().await;
        self.state = RuntimeState::Stopped;
        // Rotate to a fresh token now that all pre-revoke commands have been drained/aborted.
        self.shared.rotate_cancel_token(&self.deck_id);
        self.broadcast_status();
    }

    async fn handle_control(&mut self, op: RuntimeControlOp) -> Result<DeckRuntimeStatus, String> {
        if let Err(err) = self.refresh_scripts_from_store().await {
            self.record_failure(&err).await;
            self.state = RuntimeState::Error;
            self.broadcast_status();
            return Err(err);
        }
        match op {
            RuntimeControlOp::Start => {
                self.shared.check_deck_project_active(&self.deck_id).await?;
                let Some(script) = self.active_script.clone() else {
                    return Err(
                        "no approved script revision for this Deck (pending revisions require owner approval before starting)".into(),
                    );
                };
                if script.status != ScriptStatus::Approved {
                    return Err("script revision is not approved".into());
                }
                if self.state == RuntimeState::Paused
                    && self
                        .checkout
                        .as_ref()
                        .is_some_and(|c| c.is_alive() && c.script_rev() == script.rev)
                {
                    return self.resume_stream(&script).await;
                }
                if matches!(
                    self.state,
                    RuntimeState::Streaming | RuntimeState::ScheduledIdle
                ) && self.checkout.as_ref().is_some_and(|c| {
                    c.script_rev() == script.rev
                        && c.revision_sha256() == script.revision_sha256
                        && c.is_alive()
                }) {
                    return Ok(self.status());
                }

                let turn_epoch = self.bump_epoch().await;
                self.live_frame = None;
                self.state = RuntimeState::Starting;
                self.broadcast_status();

                if let Err(err) = self.ensure_checkout(&script, turn_epoch).await {
                    if err != DECK_TURN_CANCELLED && !self.is_fenced(turn_epoch, script.rev).await {
                        self.record_failure(&err).await;
                        self.state = RuntimeState::Error;
                        self.broadcast_status();
                    }
                    return Err(err);
                }
                if self.is_fenced(turn_epoch, script.rev).await {
                    return Err("script revision changed or Deck was deleted during start".into());
                }

                let (stream_en, sched_en) = match script.mode {
                    ScriptMode::Oneshot => (false, true),
                    ScriptMode::Streaming | ScriptMode::Hybrid => (
                        true,
                        script.interval_secs.is_some() || script.schedule_cron.is_some(),
                    ),
                };
                let _ = self
                    .shared
                    .store
                    .set_runtime_enabled(&self.deck_id, stream_en, sched_en)
                    .await;
                self.state = match script.mode {
                    ScriptMode::Oneshot => RuntimeState::ScheduledIdle,
                    ScriptMode::Streaming | ScriptMode::Hybrid => RuntimeState::Streaming,
                };
                // Execute first step right away so callers see fresh data immediately.
                self.clear_next_wake();
                let step_err = self
                    .execute_one_step(&script, turn_epoch, RunTrigger::Scheduled)
                    .await;
                if step_err.as_deref() == Some(DECK_TURN_CANCELLED) {
                    return Err(DECK_TURN_CANCELLED.into());
                }
                if !self.is_fenced(turn_epoch, script.rev).await
                    && matches!(
                        self.state,
                        RuntimeState::Streaming | RuntimeState::ScheduledIdle
                    )
                {
                    if step_err.is_some() {
                        self.schedule_backoff();
                    } else if self.next_wake.is_none() {
                        self.schedule_next_wake(&script, None);
                    }
                }
                self.broadcast_status();
                Ok(self.status())
            }
            RuntimeControlOp::Pause => {
                // Retain live checkout & Python globals; only pause periodic stepping.
                self.pending_action_step = false;
                self.clear_next_wake();
                let _ = self
                    .shared
                    .store
                    .set_runtime_enabled(&self.deck_id, false, false)
                    .await;
                if self.checkout.as_ref().is_some_and(DeckCheckout::is_alive) {
                    self.state = RuntimeState::Paused;
                } else {
                    self.state = RuntimeState::Stopped;
                }
                self.broadcast_status();
                Ok(self.status())
            }
            RuntimeControlOp::Resume => {
                self.shared.check_deck_project_active(&self.deck_id).await?;
                let Some(script) = self.active_script.clone() else {
                    return Err("no approved script revision to resume".into());
                };
                if script.status != ScriptStatus::Approved {
                    return Err("script revision is not approved".into());
                }
                self.resume_stream(&script).await
            }
            RuntimeControlOp::Stop => {
                self.pending_action_step = false;
                self.clear_next_wake();
                let _ = self
                    .shared
                    .store
                    .set_runtime_enabled(&self.deck_id, false, false)
                    .await;
                self.stop_checkout().await?;
                self.live_frame = None;
                self.bump_epoch().await;
                self.state = RuntimeState::Stopped;
                self.broadcast_status();
                Ok(self.status())
            }
            RuntimeControlOp::RunOnce => {
                self.shared.check_deck_project_active(&self.deck_id).await?;
                let Some(script) = self.active_script.clone() else {
                    return Err(
                        "no approved script revision for this Deck (pending revisions require owner approval)".into(),
                    );
                };
                if script.status != ScriptStatus::Approved {
                    return Err("script revision is not approved".into());
                }
                let was_stopped = matches!(self.state, RuntimeState::Stopped | RuntimeState::Error);
                if was_stopped {
                    self.bump_epoch().await;
                }
                let turn_epoch = self.run_epoch;
                if let Err(err) = self.ensure_checkout(&script, turn_epoch).await {
                    if err != DECK_TURN_CANCELLED && !self.is_fenced(turn_epoch, script.rev).await {
                        self.record_failure(&err).await;
                        self.broadcast_status();
                    }
                    return Err(err);
                }
                let step_err = self
                    .execute_one_step(&script, turn_epoch, RunTrigger::Manual)
                    .await;
                if step_err.as_deref() == Some(DECK_TURN_CANCELLED) {
                    return Err(DECK_TURN_CANCELLED.into());
                }
                if step_err.is_none() && self.state == RuntimeState::Error {
                    self.state = RuntimeState::Stopped;
                }
                if was_stopped && script.mode == ScriptMode::Oneshot {
                    let _ = self.stop_checkout().await;
                }
                self.broadcast_status();
                if let Some(err) = step_err {
                    return Err(err);
                }
                Ok(self.status())
            }
        }
    }

    async fn resume_stream(
        &mut self,
        script: &ScriptRevision,
    ) -> Result<DeckRuntimeStatus, String> {
        let (stream_en, sched_en) = match script.mode {
            ScriptMode::Oneshot => (false, true),
            ScriptMode::Streaming | ScriptMode::Hybrid => (
                true,
                script.interval_secs.is_some() || script.schedule_cron.is_some(),
            ),
        };
        let _ = self
            .shared
            .store
            .set_runtime_enabled(&self.deck_id, stream_en, sched_en)
            .await;
        if self.checkout.as_ref().is_none_or(|c| {
            !c.is_alive()
                || c.script_rev() != script.rev
                || c.revision_sha256() != script.revision_sha256
        }) {
            let turn_epoch = self.bump_epoch().await;
            if let Err(err) = self.ensure_checkout(script, turn_epoch).await {
                if err != DECK_TURN_CANCELLED && !self.is_fenced(turn_epoch, script.rev).await {
                    self.record_failure(&err).await;
                    self.state = RuntimeState::Error;
                    self.broadcast_status();
                }
                return Err(err);
            }
        }
        self.state = match script.mode {
            ScriptMode::Oneshot => RuntimeState::ScheduledIdle,
            ScriptMode::Streaming | ScriptMode::Hybrid => RuntimeState::Streaming,
        };
        // Wake immediately on next loop turn to advance the resumed checkout.
        self.set_next_wake_delta(Duration::ZERO);
        self.broadcast_status();
        Ok(self.status())
    }

    async fn handle_tick(&mut self) {
        let triggered_by_action = std::mem::take(&mut self.pending_action_step);
        let state_allows = matches!(
            self.state,
            RuntimeState::Streaming | RuntimeState::ScheduledIdle
        ) || (triggered_by_action && self.state != RuntimeState::Paused);
        if !state_allows {
            return;
        }
        if let Err(err) = self.refresh_scripts_from_store().await {
            self.record_failure(&err).await;
            self.state = RuntimeState::Error;
            self.broadcast_status();
            return;
        }
        let Some(script) = self.active_script.clone() else {
            self.state = RuntimeState::Stopped;
            self.broadcast_status();
            return;
        };
        if let Err(err) = self.shared.check_deck_project_active(&self.deck_id).await {
            tracing::info!(deck = %self.deck_id, reason = %err, "skipping scheduled deck tick: project archived");
            if matches!(
                self.state,
                RuntimeState::Streaming | RuntimeState::ScheduledIdle
            ) {
                self.schedule_next_wake(&script, None);
            }
            return;
        }
        let turn_epoch = self.run_epoch;
        if let Err(err) = self.ensure_checkout(&script, turn_epoch).await {
            if err != DECK_TURN_CANCELLED && !self.is_fenced(turn_epoch, script.rev).await {
                self.record_failure(&err).await;
                if matches!(
                    self.state,
                    RuntimeState::Streaming | RuntimeState::ScheduledIdle
                ) {
                    self.schedule_backoff();
                }
                self.broadcast_status();
            }
            return;
        }
        let trigger = if triggered_by_action {
            RunTrigger::Action
        } else {
            RunTrigger::Scheduled
        };
        let step_err = self.execute_one_step(&script, turn_epoch, trigger).await;
        if step_err.as_deref() == Some(DECK_TURN_CANCELLED)
            || self.is_fenced(turn_epoch, script.rev).await
        {
            return;
        }
        if matches!(
            self.state,
            RuntimeState::Streaming | RuntimeState::ScheduledIdle
        ) {
            if step_err.is_some() {
                self.schedule_backoff();
            } else if self.next_wake.is_none() {
                self.schedule_next_wake(&script, None);
            }
        }
        self.broadcast_status();
    }

    fn schedule_backoff(&mut self) {
        let shift = self.consecutive_failures.min(6);
        let secs = (1u64 << shift).clamp(2, 60);
        self.set_next_wake_delta(Duration::from_secs(secs));
    }

    fn effective_schedule(&self, script: &ScriptRevision) -> (Option<u64>, Option<String>) {
        if self.schedule_override {
            (self.schedule_interval_secs, self.schedule_cron.clone())
        } else {
            (script.interval_secs, script.schedule_cron.clone())
        }
    }

    fn schedule_next_wake(&mut self, script: &ScriptRevision, sleep_override: Option<f64>) {
        let (eff_interval, eff_cron) = self.effective_schedule(script);
        // Short cooperative continuation yields (`<= 5.0s`, e.g., multi-step streaming editions)
        // always run promptly even when the owner set a recurring cadence via `deck_schedule_set`;
        // once the multi-step sequence finishes (no `deck_sleep`), normal owner cadence resumes.
        if let Some(secs) = sleep_override
            && (!self.schedule_override || secs <= 5.0)
        {
            let clamped = secs.clamp(0.1, 3600.0);
            self.set_next_wake_delta(Duration::from_secs_f64(clamped));
            return;
        }
        if let Some(expr) = eff_cron.as_deref()
            && let Ok(cron) = croner::Cron::from_str(expr)
            && let Ok(next_dt) = cron.find_next_occurrence(&Utc::now(), false)
        {
            let delta = (next_dt - Utc::now())
                .to_std()
                .unwrap_or(Duration::from_secs(60))
                .clamp(
                    Duration::from_secs(1),
                    Duration::from_secs(MAX_INTERVAL_SECS),
                );
            self.set_next_wake_delta(delta);
            return;
        }
        if let Some(secs) = eff_interval {
            let interval = clamp_interval_secs(secs);
            self.set_next_wake_delta(Duration::from_secs(interval));
            return;
        }
        if let Some(secs) = sleep_override {
            let clamped = secs.clamp(0.1, 3600.0);
            self.set_next_wake_delta(Duration::from_secs_f64(clamped));
            return;
        }
        let raw_interval = match script.mode {
            ScriptMode::Streaming | ScriptMode::Hybrid => 3,
            ScriptMode::Oneshot => 60,
        };
        let interval = clamp_interval_secs(raw_interval);
        self.set_next_wake_delta(Duration::from_secs(interval));
    }

    async fn ensure_checkout(
        &mut self,
        script: &ScriptRevision,
        turn_epoch: u64,
    ) -> Result<(), String> {
        let cancel = self.shared.current_cancel_token(&self.deck_id);
        if cancel.is_cancelled() {
            return Err(DECK_TURN_CANCELLED.into());
        }
        let mut allow_warm_restore = true;
        let compatible = self.checkout.as_ref().is_some_and(|c| {
            c.is_alive()
                && c.script_rev() == script.rev
                && c.revision_sha256() == script.revision_sha256
        });
        if compatible {
            if let Some(c) = self.checkout.as_mut() {
                match c.maybe_refresh_or_rollover().await {
                    Ok(_) => return Ok(()),
                    Err(e) => {
                        tracing::warn!(
                            deck = %self.deck_id,
                            "rollover failed ({e}); clearing stale dump and cold-restarting"
                        );
                        self.checkout = None;
                        allow_warm_restore = false;
                        let _ = std::fs::remove_file(
                            self.shared.store.monty_dump_path(self.session_id),
                        );
                        let _ = self.shared.store.clear_monty_dump_meta(&self.deck_id).await;
                    }
                }
            }
        } else if self.checkout.is_some() {
            let _ = self.stop_checkout().await;
        }

        let cp = self
            .shared
            .store
            .get_checkpoint(&self.deck_id)
            .await
            .ok()
            .flatten();
        let turn_cx = self.turn_context(RunTrigger::Startup);
        let dump_path = self.shared.store.monty_dump_path(self.session_id);
        let mut streamer = LiveEmitStreamer::new(self, script.rev, turn_epoch, cancel.clone());
        let (checkout, _mode, effects) = DeckCheckout::open_or_restore(
            self.pool.clone(),
            self.shared.registry.clone(),
            self.session_id,
            &self.work_dir,
            &self.shared.store.spill_dir(),
            dump_path,
            script,
            cp.as_ref(),
            allow_warm_restore,
            &turn_cx,
            &cancel,
            &mut |p| streamer.on_emit(p),
        )
        .await?;

        if cancel.is_cancelled() {
            drop(checkout);
            return Err(DECK_TURN_CANCELLED.into());
        }
        if self.is_fenced(turn_epoch, script.rev).await {
            drop(checkout);
            return Err("deck deleted or revision superseded during startup".into());
        }

        self.seq = streamer.seq;
        if let Some(lf) = streamer.last_live_frame {
            self.live_frame = Some(lf);
        }
        let dump_sha = checkout.last_dump_sha256().map(str::to_owned);
        self.checkout = Some(checkout);
        let dump_meta = dump_sha
            .as_deref()
            .map(|sha| (script.rev, script.revision_sha256.as_str(), sha));
        let _ = self
            .shared
            .store
            .save_checkpoint(
                &self.deck_id,
                script.rev,
                &script.code_sha256,
                effects.checkpoint_state.as_ref(),
                dump_meta,
            )
            .await;
        self.apply_turn_effects(
            script,
            turn_epoch,
            effects,
            None,
            false,
            streamer.streamed_prefix_count,
        )
        .await;
        Ok(())
    }

    async fn stop_checkout(&mut self) -> Result<(), String> {
        let Some(checkout) = self.checkout.take() else {
            return Ok(());
        };
        let rev = checkout.script_rev();
        let code_sha = checkout.code_sha256().to_owned();
        let rev_sha = checkout.revision_sha256().to_owned();
        let dump_sha = checkout.stop_and_release().await.ok().flatten();
        if !self.shared.is_deleted(&self.deck_id)
            && self
                .shared
                .store
                .is_active_rev(&self.deck_id, rev)
                .await
                .unwrap_or(false)
            && let Some(ref dsha) = dump_sha
        {
            let _ = self
                .shared
                .store
                .save_checkpoint(
                    &self.deck_id,
                    rev,
                    &code_sha,
                    None,
                    Some((rev, &rev_sha, dsha)),
                )
                .await;
        }
        Ok(())
    }

    async fn execute_one_step(
        &mut self,
        script: &ScriptRevision,
        turn_epoch: u64,
        trigger: RunTrigger,
    ) -> Option<String> {
        let cancel = self.shared.current_cancel_token(&self.deck_id);
        if cancel.is_cancelled() {
            if let Some(checkout) = self.checkout.take() {
                drop(checkout);
            }
            return Some(DECK_TURN_CANCELLED.into());
        }
        let turn_cx = self.turn_context(trigger);
        if self.checkout.is_none() {
            let err = "no active checkout".to_owned();
            if !self.is_fenced(turn_epoch, script.rev).await {
                self.record_failure(&err).await;
            }
            return Some(err);
        }
        if self.shared.runtime.is_paused_all() {
            return Some(DECK_TURN_CANCELLED.to_owned());
        }
        let _busy_guard = self.shared.enter_step_busy(&self.deck_id);
        let mut streamer = LiveEmitStreamer::new(self, script.rev, turn_epoch, cancel.clone());
        let res = match self.checkout.as_mut() {
            Some(checkout) => {
                checkout
                    .run_step(&turn_cx, &cancel, &mut |p| streamer.on_emit(p))
                    .await
            }
            None => Err("no active checkout".into()),
        };
        drop(_busy_guard);
        if cancel.is_cancelled() {
            // Interrupted mid-turn (e.g., owner revoked trust): drop dirty checkout and avoid
            // marking last-good snapshot stale or committing late effects.
            if let Some(checkout) = self.checkout.take() {
                drop(checkout);
            }
            return Some(DECK_TURN_CANCELLED.into());
        }
        let dump_sha = self
            .checkout
            .as_ref()
            .and_then(|c| c.last_dump_sha256().map(str::to_owned));

        // 229 H2: verify Deck still exists, epoch unchanged, and script.rev is still active BEFORE committing.
        if self.is_fenced(turn_epoch, script.rev).await {
            tracing::info!(
                deck = %self.deck_id,
                rev = script.rev,
                turn_epoch,
                "discarding stale step output after revision upgrade or Deck deletion"
            );
            return None;
        }

        self.seq = streamer.seq;
        if let Some(lf) = streamer.last_live_frame {
            self.live_frame = Some(lf);
        }

        match res {
            Ok(outcome) => {
                self.step_count += 1;
                let had_durable_emit = outcome.effects.emits.iter().any(|e| e.durable);
                let sleep_override = outcome.effects.next_sleep_secs;
                let fallback_return = if !had_durable_emit && !outcome.return_value.is_null() {
                    Some(outcome.return_value)
                } else {
                    None
                };
                self.apply_turn_effects(
                    script,
                    turn_epoch,
                    outcome.effects,
                    fallback_return,
                    true,
                    streamer.streamed_prefix_count,
                )
                .await;
                if matches!(
                    self.state,
                    RuntimeState::Streaming | RuntimeState::ScheduledIdle
                ) {
                    self.schedule_next_wake(script, sleep_override);
                } else if trigger == RunTrigger::Action
                    && self.state != RuntimeState::Paused
                    && let Some(secs) = sleep_override
                    && secs <= 5.0
                {
                    // Continue multi-step action-triggered work (e.g., write_now on a stopped deck).
                    self.pending_action_step = true;
                    self.set_next_wake_delta(Duration::from_secs_f64(secs.clamp(0.1, 5.0)));
                }
                if let Some(ref dsha) = dump_sha {
                    let _ = self
                        .shared
                        .store
                        .save_checkpoint(
                            &self.deck_id,
                            script.rev,
                            &script.code_sha256,
                            None,
                            Some((script.rev, &script.revision_sha256, dsha)),
                        )
                        .await;
                }
                None
            }
            Err(err) => {
                self.record_failure(&err).await;
                self.reset_trigger_streaks_on_gap(script, turn_epoch).await;
                Some(err)
            }
        }
    }

    async fn apply_turn_effects(
        &mut self,
        script: &ScriptRevision,
        turn_epoch: u64,
        effects: TurnEffects,
        fallback_snapshot: Option<Value>,
        is_step_turn: bool,
        skip_emits_prefix: usize,
    ) {
        if self.is_fenced(turn_epoch, script.rev).await {
            return;
        }
        let dump_sha = self
            .checkout
            .as_ref()
            .and_then(|c| c.last_dump_sha256().map(str::to_owned));
        if let Some(state) = effects.checkpoint_state {
            self.last_state = state.clone();
            let dump_meta = dump_sha
                .as_deref()
                .map(|sha| (script.rev, script.revision_sha256.as_str(), sha));
            let _ = self
                .shared
                .store
                .save_checkpoint(
                    &self.deck_id,
                    script.rev,
                    &script.code_sha256,
                    Some(&state),
                    dump_meta,
                )
                .await;
        }
        for emit in effects.emits.into_iter().skip(skip_emits_prefix) {
            self.handle_emit(script, emit).await;
        }
        if let Some(data) = fallback_snapshot {
            let len = serde_json::to_vec(&data)
                .map(|b| b.len())
                .unwrap_or(usize::MAX);
            if len <= MAX_SNAPSHOT_BYTES {
                self.handle_emit(
                    script,
                    EmittedPayload {
                        data,
                        durable: true,
                        section: None,
                    },
                )
                .await;
            }
        }
        self.process_turn_triggers(script, turn_epoch, &effects.metrics, is_step_turn)
            .await;
        self.sync_live_cache();
    }

    async fn resolve_deck_title(&mut self) -> String {
        let by = Principal::Owner { device: None };
        match self
            .shared
            .document
            .ask(DeckCall {
                doc: DocId(self.deck_id.clone()),
                op: DeckOp::Read,
                by,
            })
            .send()
            .await
        {
            Ok(DeckCallReply::Snapshot(snap)) => snap.title,
            _ => self.deck_id.clone(),
        }
    }

    /// Break in-progress consecutive streaks when a step fails to run (treated as a sample gap).
    async fn reset_trigger_streaks_on_gap(&mut self, script: &ScriptRevision, turn_epoch: u64) {
        if script.triggers.is_empty() || self.is_fenced(turn_epoch, script.rev).await {
            return;
        }
        for spec in &script.triggers {
            if spec.source_id.is_some() {
                continue;
            }
            let spec_sha = trigger_spec_sha256(spec);
            let Ok(Some(mut state)) = self
                .shared
                .store
                .load_trigger_state(&self.deck_id, &spec.id)
                .await
            else {
                continue;
            };
            if mark_missing_metric(script.rev, &spec_sha, &mut state) {
                let _ = self.shared.store.save_trigger_state(&state).await;
            }
        }
    }

    /// Host-side evaluation and dispatch of `deck_metric(...)` samples strictly after epoch/rev fence.
    async fn process_turn_triggers(
        &mut self,
        script: &ScriptRevision,
        turn_epoch: u64,
        metrics: &[MetricSample],
        is_step_turn: bool,
    ) {
        if script.triggers.is_empty() || self.is_fenced(turn_epoch, script.rev).await {
            return;
        }

        let active_ids: Vec<String> = script.triggers.iter().map(|t| t.id.clone()).collect();
        let _ = self
            .shared
            .store
            .prune_obsolete_trigger_states(&self.deck_id, &active_ids)
            .await;

        let mut deck_title_cache: Option<String> = None;
        let mut reported_metrics: HashSet<&str> = HashSet::with_capacity(metrics.len());

        for sample in metrics {
            reported_metrics.insert(sample.name.as_str());
            for spec in &script.triggers {
                if spec.source_id.is_some() || spec.metric != sample.name {
                    continue;
                }
                if self.is_fenced(turn_epoch, script.rev).await {
                    return;
                }
                let spec_sha = trigger_spec_sha256(spec);
                let mut state = match self
                    .shared
                    .store
                    .load_trigger_state(&self.deck_id, &spec.id)
                    .await
                {
                    Ok(Some(st)) => st,
                    Ok(None) => {
                        TriggerState::fresh(&self.deck_id, &spec.id, script.rev, spec_sha.clone())
                    }
                    Err(e) => {
                        tracing::warn!(
                            deck = %self.deck_id,
                            trigger = %spec.id,
                            "load_trigger_state failed: {e:#}"
                        );
                        continue;
                    }
                };

                match evaluate_sample(spec, script.rev, &spec_sha, &mut state, sample) {
                    TriggerDecision::Hold | TriggerDecision::Cleared => {
                        if let Err(e) = self.shared.store.save_trigger_state(&state).await {
                            tracing::warn!(
                                deck = %self.deck_id,
                                trigger = %spec.id,
                                "save_trigger_state failed: {e:#}"
                            );
                        }
                    }
                    TriggerDecision::Fire(plan) => {
                        let reserved = match self
                            .shared
                            .store
                            .reserve_trigger_fire(
                                &plan.dedup_key,
                                &self.deck_id,
                                &spec.id,
                                script.rev,
                                &spec.routine,
                                plan.fired_at_ms,
                            )
                            .await
                        {
                            Ok(r) => r,
                            Err(e) => {
                                tracing::warn!(
                                    deck = %self.deck_id,
                                    trigger = %spec.id,
                                    "reserve_trigger_fire failed: {e:#}"
                                );
                                continue;
                            }
                        };

                        if !reserved {
                            // Already recorded (e.g. crash/restart replay): advance state without double-firing.
                            commit_fire_state(spec, &mut state, &plan);
                            let _ = self.shared.store.save_trigger_state(&state).await;
                            continue;
                        }

                        if self.is_fenced(turn_epoch, script.rev).await {
                            let _ = self
                                .shared
                                .store
                                .release_trigger_fire(&plan.dedup_key)
                                .await;
                            return;
                        }

                        let title = match &deck_title_cache {
                            Some(t) => t.clone(),
                            None => {
                                let t = self.resolve_deck_title().await;
                                deck_title_cache = Some(t.clone());
                                t
                            }
                        };
                        let event = build_trigger_event(
                            &self.deck_id,
                            &title,
                            script.rev,
                            spec,
                            sample,
                            &plan,
                        );
                        match dispatch_trigger(&spec.routine, event).await {
                            Ok(target) => {
                                let target_str = match target {
                                    schedule::TriggerTarget::Session(s) => format!("session:{s}"),
                                    schedule::TriggerTarget::Task(id) => format!("task:{id}"),
                                };
                                let _ = self
                                    .shared
                                    .store
                                    .finalize_trigger_fire(
                                        &plan.dedup_key,
                                        &self.deck_id,
                                        &target_str,
                                    )
                                    .await;
                                commit_fire_state(spec, &mut state, &plan);
                                let _ = self.shared.store.save_trigger_state(&state).await;
                                tracing::info!(
                                    deck = %self.deck_id,
                                    trigger = %spec.id,
                                    routine = %spec.routine,
                                    target = %target_str,
                                    "deck trigger fired routine"
                                );
                            }
                            Err(err) => {
                                tracing::warn!(
                                    deck = %self.deck_id,
                                    trigger = %spec.id,
                                    routine = %spec.routine,
                                    "deck trigger dispatch refused/failed: {err}"
                                );
                                let _ = self
                                    .shared
                                    .store
                                    .release_trigger_fire(&plan.dedup_key)
                                    .await;
                                let _ = self.shared.store.save_trigger_state(&state).await;
                            }
                        }
                    }
                }
            }
        }

        // On step/collection turns, any local trigger whose metric was omitted experiences a sample gap.
        if is_step_turn && !self.is_fenced(turn_epoch, script.rev).await {
            for spec in &script.triggers {
                if spec.source_id.is_some() || reported_metrics.contains(spec.metric.as_str()) {
                    continue;
                }
                let spec_sha = trigger_spec_sha256(spec);
                let Ok(Some(mut state)) = self
                    .shared
                    .store
                    .load_trigger_state(&self.deck_id, &spec.id)
                    .await
                else {
                    continue;
                };
                if mark_missing_metric(script.rev, &spec_sha, &mut state) {
                    let _ = self.shared.store.save_trigger_state(&state).await;
                }
            }
        }
    }

    async fn handle_emit(&mut self, script: &ScriptRevision, emit: EmittedPayload) {
        if self.shared.is_deleted(&self.deck_id) {
            return;
        }
        self.seq += 1;
        let now = Utc::now().to_rfc3339();
        if emit.durable {
            let merged_data = match emit.section.as_deref() {
                Some(sec_key) => {
                    let base = self.last_snapshot.as_ref().map(|s| &s.data);
                    let merged = merge_section_payload(base, sec_key, emit.data);
                    let encoded_len = serde_json::to_vec(&merged)
                        .map(|b| b.len())
                        .unwrap_or(usize::MAX);
                    if encoded_len > MAX_SNAPSHOT_BYTES {
                        let err = format!(
                            "merged durable snapshot ({encoded_len} bytes) exceeds limit ({MAX_SNAPSHOT_BYTES} bytes)"
                        );
                        tracing::warn!(deck = %self.deck_id, "{err}");
                        self.record_failure(&err).await;
                        self.broadcast_status();
                        return;
                    }
                    merged
                }
                None => emit.data,
            };
            let snap = DeckSnapshot {
                snapshot_id: format!("snap_{}", uuid::Uuid::now_v7().simple()),
                deck_id: self.deck_id.clone(),
                script_rev: script.rev,
                run_epoch: self.run_epoch,
                seq: self.seq,
                data: merged_data,
                section: emit.section,
                created_at: now.clone(),
            };
            if let Err(e) = self.shared.store.save_snapshot(&snap).await {
                let err = format!("save_snapshot failed: {e:#}");
                tracing::warn!(deck = %self.deck_id, "{err}");
                self.record_failure(&err).await;
                self.broadcast_status();
                return;
            }
            self.stale = false;
            self.consecutive_failures = 0;
            self.last_error = None;
            self.last_ok_snapshot_id = Some(snap.snapshot_id.clone());
            self.last_ok_at = Some(now);
            self.last_snapshot = Some(snap.clone());
            // A durable snapshot supersedes any older transient live_frame so
            // subsequent reads (`deck_get`, `deck_render`) never serve stale
            // mid-stream progress frames after publish completes.
            if self
                .live_frame
                .as_ref()
                .is_some_and(|f| (f.run_epoch, f.seq) < (snap.run_epoch, snap.seq))
            {
                self.live_frame = None;
            }
            self.sync_live_cache();
            self.shared
                .hub
                .broadcast(&self.deck_id, DeckRuntimeEvent::Snapshot { snapshot: snap });
        } else {
            let frame_data = match emit.section.as_deref() {
                Some(sec_key) => {
                    let base = match (&self.live_frame, &self.last_snapshot) {
                        (Some(f), Some(s)) => {
                            if (f.run_epoch, f.seq) >= (s.run_epoch, s.seq) {
                                Some(&f.data)
                            } else {
                                Some(&s.data)
                            }
                        }
                        (Some(f), None) => Some(&f.data),
                        (None, Some(s)) => Some(&s.data),
                        (None, None) => None,
                    };
                    let merged = merge_section_payload(base, sec_key, emit.data);
                    let encoded_len = serde_json::to_vec(&merged)
                        .map(|b| b.len())
                        .unwrap_or(usize::MAX);
                    if encoded_len > MAX_LIVE_FRAME_BYTES {
                        tracing::warn!(
                            deck = %self.deck_id,
                            "merged live frame ({encoded_len} bytes) exceeds limit ({MAX_LIVE_FRAME_BYTES} bytes); dropping"
                        );
                        return;
                    }
                    merged
                }
                None => emit.data,
            };
            let frame = LiveFrame {
                deck_id: self.deck_id.clone(),
                script_rev: script.rev,
                run_epoch: self.run_epoch,
                seq: self.seq,
                data: frame_data,
                section: emit.section,
                emitted_at: now,
            };
            self.live_frame = Some(frame.clone());
            self.sync_live_cache();
            if self.shared.hub.admit_emit(&self.deck_id) {
                self.shared
                    .hub
                    .broadcast(&self.deck_id, DeckRuntimeEvent::LiveFrame { frame });
            } else {
                tracing::debug!(deck = %self.deck_id, "deck live frame broadcast rate-limited (state kept)");
            }
        }
    }

    async fn record_failure(&mut self, error: &str) {
        if self.shared.is_deleted(&self.deck_id) {
            return;
        }
        let redacted = tools::secrets::redact(error).into_owned();
        if let Ok(log) = self
            .shared
            .store
            .record_failure(&self.deck_id, &redacted)
            .await
        {
            self.stale = log.stale;
            self.consecutive_failures = log.consecutive_failures;
            self.last_error = log.last_error;
            self.last_error_at = log.last_error_at;
        } else {
            self.stale = true;
            self.consecutive_failures += 1;
            self.last_error = Some(redacted);
            self.last_error_at = Some(Utc::now().to_rfc3339());
        }
        self.sync_live_cache();
    }

    async fn handle_interact(
        &mut self,
        request_id: String,
        caller_id: String,
        action: String,
        args: Value,
        expected_rev: Option<u64>,
        allow_mutating: bool,
    ) -> Result<InteractResponse, String> {
        let err_resp =
            |code: InteractErrorCode, msg: String, rev: u64, epoch: u64| InteractResponse {
                request_id: request_id.clone(),
                action: action.clone(),
                ok: false,
                result: None,
                error: Some(tools::secrets::redact(&msg).into_owned()),
                error_code: Some(code),
                private: true,
                cached: false,
                run_epoch: epoch,
                script_rev: rev,
            };

        if self.shared.is_deleted(&self.deck_id) {
            return Ok(err_resp(
                InteractErrorCode::ExecutionError,
                format!("deck `{}` has been deleted", self.deck_id),
                0,
                self.run_epoch,
            ));
        }

        if let Err(err) = self.shared.check_deck_project_active(&self.deck_id).await {
            return Ok(err_resp(
                InteractErrorCode::ExecutionError,
                err,
                0,
                self.run_epoch,
            ));
        }

        if let Err(err) = self.refresh_scripts_from_store().await {
            return Ok(err_resp(
                InteractErrorCode::ExecutionError,
                err,
                0,
                self.run_epoch,
            ));
        }

        // 1. Approved script required.
        let Some(script) = self.active_script.clone() else {
            return Ok(err_resp(
                InteractErrorCode::NoApprovedScript,
                "no approved script revision for this Deck".into(),
                0,
                self.run_epoch,
            ));
        };
        if script.status != ScriptStatus::Approved {
            return Ok(err_resp(
                InteractErrorCode::NoApprovedScript,
                "active script is not approved".into(),
                script.rev,
                self.run_epoch,
            ));
        }

        // 2. Revision fencing.
        if let Some(exp) = expected_rev
            && exp != script.rev
        {
            return Ok(err_resp(
                InteractErrorCode::RevisionMismatch,
                format!("expected script rev {exp}, active rev is {}", script.rev),
                script.rev,
                self.run_epoch,
            ));
        }

        // 3. Declared action lookup & mutating human-press gate (checked BEFORE idempotency replay).
        let Some(decl) = script.declared_actions.iter().find(|a| a.name == action) else {
            return Ok(err_resp(
                InteractErrorCode::UndeclaredAction,
                format!(
                    "action {action:?} is not declared by script rev {}",
                    script.rev
                ),
                script.rev,
                self.run_epoch,
            ));
        };
        if decl.mutates_state && !allow_mutating {
            return Err(UNAUTHORIZED_INTERACT_ERR.to_owned());
        }

        // 4. Caller-scoped idempotency lookup (229 B7): strictly keyed on
        // (deck_id, caller_id, request_id) and verified against (action, args_sha256, script.rev).
        let args_sha256 = sha256_hex(&canonical_json_string(&args));
        match self
            .shared
            .store
            .get_idempotent_action(
                &self.deck_id,
                &caller_id,
                &request_id,
                &action,
                &args_sha256,
                script.rev,
            )
            .await
        {
            Ok(IdempotencyLookup::Hit(cached)) => return Ok(cached),
            Ok(IdempotencyLookup::Conflict(msg)) => {
                return Ok(err_resp(
                    InteractErrorCode::Conflict,
                    msg,
                    script.rev,
                    self.run_epoch,
                ));
            }
            Ok(IdempotencyLookup::Miss) | Err(_) => {}
        }

        // 5. Approval pause check.
        if self.shared.has_pending_approvals(&self.deck_id) {
            return Ok(err_resp(
                InteractErrorCode::WaitingApproval,
                "Deck is waiting for a pending tool approval".into(),
                script.rev,
                self.run_epoch,
            ));
        }

        // 6. Paused guard if action opts out.
        if self.state == RuntimeState::Paused && !decl.allow_while_paused {
            return Ok(err_resp(
                InteractErrorCode::Paused,
                format!("action {action:?} cannot run while stream is paused"),
                script.rev,
                self.run_epoch,
            ));
        }

        // 7. JSON Schema validation of `args`.
        if let Err(reason) = validate_action_args(decl, &args) {
            return Ok(err_resp(
                InteractErrorCode::InvalidArgs,
                reason,
                script.rev,
                self.run_epoch,
            ));
        }

        // 8. Ensure checkout is open on the SAME Deck checkout (never a second concurrent checkout!).
        if self.run_epoch == 0 {
            self.bump_epoch().await;
        }
        let turn_epoch = self.run_epoch;
        if let Err(err) = self.ensure_checkout(&script, turn_epoch).await {
            return Ok(err_resp(
                InteractErrorCode::ExecutionError,
                err,
                script.rev,
                self.run_epoch,
            ));
        }

        // 9. Execute `on_action(action, args, ctx)` on the SAME checkout.
        let cancel = self.shared.current_cancel_token(&self.deck_id);
        if cancel.is_cancelled() {
            if let Some(checkout) = self.checkout.take() {
                drop(checkout);
            }
            return Ok(err_resp(
                InteractErrorCode::ExecutionError,
                DECK_TURN_CANCELLED.into(),
                script.rev,
                self.run_epoch,
            ));
        }
        let turn_cx = self.turn_context(RunTrigger::Action);
        let ctx_val = json!({
            "deck_id": self.deck_id,
            "request_id": request_id,
            "caller_id": caller_id,
            "script_rev": script.rev,
            "run_epoch": self.run_epoch,
            "state": self.state,
        });
        let mut streamer = LiveEmitStreamer::new(self, script.rev, turn_epoch, cancel.clone());
        let outcome = match self.checkout.as_mut() {
            Some(c) => {
                c.run_action(&action, &args, &ctx_val, &turn_cx, &cancel, &mut |p| {
                    streamer.on_emit(p);
                })
                .await
            }
            None => Err("checkout missing".into()),
        };

        if cancel.is_cancelled() {
            if let Some(checkout) = self.checkout.take() {
                drop(checkout);
            }
            return Ok(err_resp(
                InteractErrorCode::ExecutionError,
                DECK_TURN_CANCELLED.into(),
                script.rev,
                self.run_epoch,
            ));
        }

        // 10. Fence out late writes if Deck was deleted or script revision changed mid-action (229 H2).
        if self.is_fenced(turn_epoch, script.rev).await {
            return Ok(err_resp(
                InteractErrorCode::RevisionMismatch,
                "Deck was deleted or script revision changed while action was running".into(),
                script.rev,
                self.run_epoch,
            ));
        }

        self.seq = streamer.seq;
        if let Some(lf) = streamer.last_live_frame {
            self.live_frame = Some(lf);
        }

        let resp = match outcome {
            Ok(out) => {
                let action_sleep = out.effects.next_sleep_secs;
                // Only explicit `deck_emit(...)` calls inside Python broadcast to shared subscribers!
                // The return value is strictly private to this caller.
                self.apply_turn_effects(
                    &script,
                    turn_epoch,
                    out.effects,
                    None,
                    false,
                    streamer.streamed_prefix_count,
                )
                .await;
                if let Some(secs) = action_sleep
                    && self.state != RuntimeState::Paused
                {
                    // Fire-and-forget long action requested an immediate background collection step.
                    self.pending_action_step = true;
                    self.set_next_wake_delta(Duration::from_secs_f64(secs.clamp(0.1, 3600.0)));
                }
                if decl.mutates_state
                    && let Some(c) = self.checkout.as_mut()
                    && let Ok(dump_sha) = c.checkpoint_heap().await
                    && !self.is_fenced(turn_epoch, script.rev).await
                {
                    let _ = self
                        .shared
                        .store
                        .save_checkpoint(
                            &self.deck_id,
                            script.rev,
                            &script.code_sha256,
                            None,
                            Some((script.rev, &script.revision_sha256, &dump_sha)),
                        )
                        .await;
                }
                InteractResponse {
                    request_id: request_id.clone(),
                    action: action.clone(),
                    ok: true,
                    result: Some(out.return_value),
                    error: None,
                    error_code: None,
                    private: true,
                    cached: false,
                    run_epoch: self.run_epoch,
                    script_rev: script.rev,
                }
            }
            Err(err) => err_resp(
                InteractErrorCode::ExecutionError,
                err,
                script.rev,
                self.run_epoch,
            ),
        };

        let _ = self
            .shared
            .store
            .save_idempotent_action(&self.deck_id, &caller_id, &args_sha256, &resp)
            .await;
        self.broadcast_status();
        Ok(resp)
    }
}

enum CmdFlow {
    Continue,
    Stop,
    Deleted,
}

fn validate_action_args(decl: &DeclaredAction, args: &Value) -> Result<(), String> {
    let validator = jsonschema::validator_for(&decl.schema)
        .map_err(|e| format!("invalid action schema for {:?}: {e}", decl.name))?;
    if let Err(err) = validator.validate(args) {
        return Err(format!("invalid args for {:?}: {err}", decl.name));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Supervisor Actor Messages
// ---------------------------------------------------------------------------

fn to_doc_pin(pin: &DeckPin) -> DeckDocPin {
    DeckDocPin {
        icon: pin.icon.clone(),
        color: pin.color.clone(),
        label: pin.label.clone(),
        order: pin.order,
    }
}

fn from_doc_pin(pin: &DeckDocPin) -> DeckPin {
    DeckPin {
        icon: pin.icon.clone(),
        color: pin.color.clone(),
        label: pin.label.clone(),
        order: pin.order,
    }
}

#[derive(Clone, Debug)]
pub struct ListDecks {
    pub limit: Option<u32>,
}

impl Message<ListDecks> for DeckSupervisor {
    type Reply = Result<Vec<DeckSummary>, String>;

    async fn handle(&mut self, m: ListDecks, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let page_limit = m.limit.unwrap_or(100);

        let meta_by_id: HashMap<String, DeckRecord> = self
            .shared
            .store
            .list_decks()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.deck_id.clone(), r))
            .collect();

        // One-time idempotent migration for any legacy `deck_meta` pin whose Deck Y.Doc has not
        // yet recorded `meta.pin` (`DeckPinState::Unset`).
        let mut unmigrated_legacy_ids: HashSet<String> = HashSet::new();
        for rec in meta_by_id.values() {
            if let Some(ref legacy_pin) = rec.pin
                && !self.shared.is_deleted(&rec.deck_id)
                && let Ok(mirror) = self.read_doc_mirror(&rec.deck_id).await
                && matches!(mirror.pin_state, DeckPinState::Unset)
            {
                self.migrate_legacy_pin(&rec.deck_id, legacy_pin).await;
                if let Ok(after) = self.read_doc_mirror(&rec.deck_id).await
                    && matches!(after.pin_state, DeckPinState::Unset)
                {
                    unmigrated_legacy_ids.insert(rec.deck_id.clone());
                }
            }
        }

        let page_docs = self
            .shared
            .document
            .ask(ListDocs {
                kind: Some(DocKind::Deck),
                limit: Some(page_limit),
            })
            .send()
            .await
            .map_err(|e| format!("{e}"))?;

        // Always include every pinned deck regardless of `limit`: fetch pinned decks from the
        // replicated document store separately and union with the limited page without duplicates.
        let pinned_entries = self
            .shared
            .document
            .ask(ListPinnedDecks)
            .send()
            .await
            .map_err(|e| format!("{e}"))?;

        let mut seen: HashSet<String> =
            HashSet::with_capacity(page_docs.len() + pinned_entries.len());
        let mut docs = Vec::with_capacity(page_docs.len() + pinned_entries.len());
        for d in page_docs {
            if seen.insert(d.id.as_str().to_owned()) {
                docs.push(d);
            }
        }
        for entry in pinned_entries {
            if seen.insert(entry.summary.id.as_str().to_owned()) {
                docs.push(entry.summary);
            }
        }
        if !unmigrated_legacy_ids.is_empty()
            && unmigrated_legacy_ids.iter().any(|id| !seen.contains(id))
            && let Ok(all_docs) = self
                .shared
                .document
                .ask(ListDocs {
                    kind: Some(DocKind::Deck),
                    limit: Some(u32::MAX),
                })
                .send()
                .await
        {
            for d in all_docs {
                let id = d.id.as_str().to_owned();
                if unmigrated_legacy_ids.contains(&id) && seen.insert(id) {
                    docs.push(d);
                }
            }
        }

        let mut out = Vec::with_capacity(docs.len());
        for d in docs {
            let id = d.id.as_str().to_owned();
            if self.shared.is_deleted(&id) {
                continue;
            }
            let (status, _, _) = self.get_runtime_snapshot(&id).await?;
            let mirror = self.read_doc_mirror(&id).await.ok();
            let pin = match mirror.as_ref().map(|m| &m.pin_state) {
                Some(DeckPinState::Pinned(p)) => Some(from_doc_pin(p)),
                Some(DeckPinState::Unpinned) => None,
                Some(DeckPinState::Unset) | None => meta_by_id.get(&id).and_then(|r| r.pin.clone()),
            };
            if let Some(ref m_snap) = mirror
                && !matches!(m_snap.pin_state, DeckPinState::Unset)
                && meta_by_id.get(&id).and_then(|r| r.pin.as_ref()) != pin.as_ref()
            {
                let _ = self.shared.store.cache_pin(&id, pin.as_ref()).await;
            }
            let doc_snap = mirror.as_ref().map(|m| &m.doc);
            out.push(DeckSummary {
                id,
                title: d.title,
                description: doc_snap.map(|s| s.description.clone()).unwrap_or_default(),
                section_count: doc_snap.map(|s| s.sections.len()).unwrap_or(0),
                session_id: status.session_id,
                state: status.state,
                stale: status.stale,
                active_rev: status.active_rev,
                pending_rev: status.pending_rev,
                home_engine_id: status.mesh.as_ref().map(|m| m.home_engine_id.clone()),
                trusted: status.trusted,
                pin,
                project: d.project,
                updated_ms: d.updated_ms,
            });
        }
        Ok(out)
    }
}

#[derive(Clone, Debug)]
pub struct CreateDeckMsg {
    pub title: Option<String>,
    pub description: Option<String>,
    pub example: bool,
    pub template: Option<String>,
    pub project: Option<String>,
    pub by: Principal,
}

impl Message<CreateDeckMsg> for DeckSupervisor {
    type Reply = Result<DeckDetail, String>;

    async fn handle(
        &mut self,
        m: CreateDeckMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let project = match m.project.as_deref() {
            Some(raw) if raw.trim().is_empty() => None,
            Some(raw) => agent::project::normalize_project(Some(raw))?,
            None => None,
        };
        tools::project_gate::check_not_archived(project.as_deref())?;
        let template = m
            .template
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let detail = if let Some(tpl) = template {
            match tpl {
                crate::frontpage_template::FRONT_PAGE_TEMPLATE_ID => {
                    crate::frontpage_template::create_front_page_deck(
                        self,
                        m.title,
                        m.description,
                        m.by,
                    )
                    .await?
                }
                crate::network_template::NETWORK_TEMPLATE_ID => {
                    crate::network_template::create_network_deck(self, m.title, m.description, m.by)
                        .await?
                }
                "workspace-pulse" => {
                    crate::example::create_workspace_pulse_example(self, m.by).await?
                }
                other => return Err(format!("unknown deck template `{other}`")),
            }
        } else if m.example {
            crate::example::create_workspace_pulse_example(self, m.by).await?
        } else {
            let created: DeckCreated = self
                .shared
                .document
                .ask(CreateDeck {
                    title: m.title,
                    description: m.description,
                    by: m.by.clone(),
                })
                .send()
                .await
                .map_err(|e| format!("{e}"))?;
            let deck_id = created.doc.as_str().to_owned();
            let rec = self
                .shared
                .store
                .ensure_deck(&deck_id)
                .await
                .map_err(|e| format!("{e:#}"))?;
            let local = self.shared.local_engine_id();
            let _ = self.shared.store.set_home_if_unset(&deck_id, &local).await;
            self.shared.register_session(&deck_id, rec.session_id);
            self.publish_changed(&deck_id, created.title, false).await;
            self.build_detail(&deck_id, m.by).await?
        };
        if let Some(p) = project {
            self.shared
                .document
                .ask(document::actor::SetProject {
                    doc: DocId(detail.doc.doc_id.clone()),
                    project: Some(p),
                })
                .send()
                .await
                .map_err(|e| format!("{e}"))?;
        }
        Ok(detail)
    }
}

#[derive(Clone, Debug)]
pub struct GetDeck {
    pub deck_id: String,
    pub by: Principal,
}

impl Message<GetDeck> for DeckSupervisor {
    type Reply = Result<DeckDetail, String>;

    async fn handle(&mut self, m: GetDeck, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.build_detail(&m.deck_id, m.by).await
    }
}

impl DeckSupervisor {
    pub(crate) fn effective_frame<'a>(
        last_snapshot: Option<&'a DeckSnapshot>,
        live_frame: Option<&'a LiveFrame>,
    ) -> (Option<&'a Value>, Option<&'a str>) {
        match (live_frame, last_snapshot) {
            (Some(lf), Some(snap)) => {
                if (lf.run_epoch, lf.seq) >= (snap.run_epoch, snap.seq) {
                    (Some(&lf.data), Some(lf.emitted_at.as_str()))
                } else {
                    (Some(&snap.data), Some(snap.created_at.as_str()))
                }
            }
            (Some(lf), None) => (Some(&lf.data), Some(lf.emitted_at.as_str())),
            (None, Some(snap)) => (Some(&snap.data), Some(snap.created_at.as_str())),
            (None, None) => (None, None),
        }
    }

    pub(crate) fn build_runtime_summary(
        runtime: &DeckRuntimeStatus,
        rec: Option<&DeckRecord>,
        active_script: Option<&ScriptRevision>,
        pending_script: Option<&ScriptRevision>,
        next_run_at: Option<String>,
        last_frame_at: Option<String>,
    ) -> RuntimeSummary {
        let (interval_secs, cron) = match rec {
            Some(r) => r.effective_schedule(active_script),
            None => (
                active_script.and_then(|s| s.interval_secs),
                active_script.and_then(|s| s.schedule_cron.clone()),
            ),
        };
        let last_error = runtime.last_error.as_ref().map(|msg| LastErrorInfo {
            message: msg.clone(),
            at: runtime.last_error_at.clone().unwrap_or_default(),
            line: extract_error_line(msg),
        });
        let state = match runtime.state {
            RuntimeState::Streaming | RuntimeState::Starting | RuntimeState::ScheduledIdle => {
                RuntimeSummaryState::Live
            }
            RuntimeState::Paused | RuntimeState::WaitingApproval => RuntimeSummaryState::Paused,
            RuntimeState::Error => RuntimeSummaryState::Error,
            RuntimeState::Stopped => {
                if active_script.is_none() {
                    if pending_script.is_some() {
                        RuntimeSummaryState::PendingReview
                    } else {
                        RuntimeSummaryState::Idle
                    }
                } else if last_error.is_some() && runtime.consecutive_failures > 0 {
                    RuntimeSummaryState::Error
                } else {
                    RuntimeSummaryState::Stopped
                }
            }
        };
        RuntimeSummary {
            state,
            interval_secs,
            cron,
            next_run_at,
            last_frame_at,
            last_error,
        }
    }

    pub(crate) async fn build_detail(
        &mut self,
        deck_id: &str,
        by: Principal,
    ) -> Result<DeckDetail, String> {
        let mut doc = self.read_doc(deck_id, by).await?;
        let (mut runtime, last_snapshot, live_frame) = self.get_runtime_snapshot(deck_id).await?;
        let next_run_at = self
            .shared
            .live_cache
            .lock()
            .get(deck_id)
            .and_then(|c| c.next_run_at.clone());
        let rec = self.shared.store.get_deck(deck_id).await.ok().flatten();
        let active_script = self
            .shared
            .store
            .get_active_script(deck_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let pending_script = self
            .shared
            .store
            .get_pending_script(deck_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let trust = self
            .shared
            .store
            .get_trust(deck_id)
            .await
            .unwrap_or_default();
        let trust_audit = self
            .shared
            .store
            .list_trust_audit(deck_id, 50)
            .await
            .unwrap_or_default();
        runtime.trusted = trust.trusted;

        let (frame_val, last_frame_at_str) =
            Self::effective_frame(last_snapshot.as_ref(), live_frame.as_ref());
        let bind_report = compute_bind_report(&doc.sections, frame_val, last_frame_at_str);
        let runtime_summary = Self::build_runtime_summary(
            &runtime,
            rec.as_ref(),
            active_script.as_ref(),
            pending_script.as_ref(),
            next_run_at,
            last_frame_at_str.map(str::to_owned),
        );

        // Reconcile Yjs mirror `doc.script_ref` with authoritative SQLite state so callers never
        // observe stale active/pending revision metadata if a previous mirror write lagged or failed.
        let schedule = runtime_summary.cron.clone().or_else(|| {
            runtime_summary
                .interval_secs
                .map(|secs| format!("every {secs}s"))
        });
        doc.script_ref = DeckScriptRef {
            active_rev: active_script.as_ref().map(|s| s.rev),
            pending_rev: pending_script.as_ref().map(|s| s.rev),
            mode: active_script.as_ref().map(|s| s.mode.as_str().to_owned()),
            schedule,
            updated_at: doc.script_ref.updated_at,
        };
        Ok(DeckDetail {
            doc,
            runtime,
            runtime_summary,
            bind_report,
            active_script,
            pending_script,
            last_snapshot,
            live_frame,
            trust,
            trust_audit,
        })
    }

    pub(crate) fn shared(&self) -> &SharedDeckState {
        &self.shared
    }

    pub(crate) async fn doc_op(
        &self,
        deck_id: &str,
        by: Principal,
        op: DeckOp,
    ) -> Result<DeckCallReply, DeckDocError> {
        self.shared
            .document
            .ask(DeckCall {
                doc: DocId(deck_id.to_owned()),
                by,
                op,
            })
            .send()
            .await
            .map_err(|e| match e {
                kameo::error::SendError::HandlerError(doc_err) => doc_err,
                other => DeckDocError::Internal(format!("{other}")),
            })
    }
}

/// Tear down runtime & storage state when a `DocKind::Deck` document is deleted (229 H2).
#[derive(Clone, Debug)]
pub struct DeckDeletedMsg {
    pub deck_id: String,
    pub title: String,
}

impl Message<DeckDeletedMsg> for DeckSupervisor {
    type Reply = ();

    async fn handle(
        &mut self,
        m: DeckDeletedMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.cleanup_deleted_deck(&m.deck_id, m.title).await;
    }
}

/// Cold restart recovery (229 H3): repopulate `session_index` & seats for all live Decks,
/// clean up orphaned deleted Decks, and resume previously `stream_enabled`/`schedule_enabled` Decks
/// ONLY when this engine is the Deck's authoritative home engine.
#[derive(Clone, Debug)]
pub struct RecoverEnabledDecksMsg;

/// Re-run recovery only for decks previously deferred during boot due to `NotHub`/transient errors.
#[derive(Clone, Debug)]
pub struct RecoverPendingDecksMsg;

impl DeckSupervisor {
    async fn recover_one_deck(&mut self, rec: &DeckRecord, local_engine: &str) -> RecoveryOutcome {
        // Prefer the replica-safe local mirror (`ReadDeckMirror`) for boot existence checks so a
        // transient `NotHub` window at startup never misclassifies live Decks as deleted.
        let mirror = match self.read_doc_mirror_typed(&rec.deck_id).await {
            Ok(m) => m,
            Err(err) if err.is_definitively_missing() => {
                tracing::info!(
                    deck = %rec.deck_id,
                    reason = %err,
                    "skipping recovery of deleted Deck and cleaning up orphaned state"
                );
                self.cleanup_deleted_deck(&rec.deck_id, String::new()).await;
                self.pending_recovery.remove(&rec.deck_id);
                return RecoveryOutcome::CleanedUp;
            }
            Err(err) => {
                tracing::warn!(
                    deck = %rec.deck_id,
                    error = %err,
                    "deferring boot recovery for Deck after non-definitive lookup error; preserving state"
                );
                self.pending_recovery.insert(rec.deck_id.clone());
                return RecoveryOutcome::Deferred;
            }
        };

        // One-time idempotent migration of pre-replication `deck_meta` pins into the Deck
        // Y.Doc's replicated `meta.pin` map so pins replicate across mesh engines.
        if let Some(ref legacy_pin) = rec.pin
            && matches!(mirror.pin_state, DeckPinState::Unset)
        {
            self.migrate_legacy_pin(&rec.deck_id, legacy_pin).await;
        }
        // Index every live Deck session on boot so approval routing and Deck-session guards
        // work even before the first RPC or Start after restart.
        self.shared.register_session(&rec.deck_id, rec.session_id);
        if let Err(e) = self
            .configure_deck_session(&rec.deck_id, rec.session_id)
            .await
        {
            tracing::warn!(
                deck = %rec.deck_id,
                "failed to seat Deck session during boot recovery: {e}"
            );
        }

        if rec
            .home_engine_id
            .as_deref()
            .is_some_and(|home| home != local_engine)
        {
            tracing::info!(
                deck = %rec.deck_id,
                home = ?rec.home_engine_id,
                local = %local_engine,
                "skipping boot auto-resume on non-home engine"
            );
            self.pending_recovery.remove(&rec.deck_id);
            return RecoveryOutcome::Idle;
        }

        if !(rec.stream_enabled || rec.schedule_enabled) || rec.active_rev.is_none() {
            self.pending_recovery.remove(&rec.deck_id);
            return RecoveryOutcome::Idle;
        }
        if self
            .owners
            .get(&rec.deck_id)
            .is_some_and(|tx| !tx.is_closed())
        {
            self.pending_recovery.remove(&rec.deck_id);
            return RecoveryOutcome::Idle;
        }
        if let Err(err) = self.shared.check_deck_project_active(&rec.deck_id).await {
            tracing::info!(
                deck = %rec.deck_id,
                reason = %err,
                "skipping boot auto-resume for Deck in archived project"
            );
            self.pending_recovery.remove(&rec.deck_id);
            return RecoveryOutcome::Idle;
        }
        match self.shared.store.get_active_script(&rec.deck_id).await {
            Ok(Some(script)) if script.status == ScriptStatus::Approved => {}
            Ok(_) => {
                self.pending_recovery.remove(&rec.deck_id);
                return RecoveryOutcome::Idle;
            }
            Err(e) => {
                tracing::warn!(
                    deck = %rec.deck_id,
                    "refusing to auto-resume Deck with invalid script digest: {e:#}"
                );
                self.pending_recovery.remove(&rec.deck_id);
                return RecoveryOutcome::Idle;
            }
        }

        // Before resuming, confirm hub-gated access succeeds without ever deleting on NotHub/transient.
        if let Err(err) = self.verify_deck_exists_typed(&rec.deck_id).await {
            tracing::warn!(
                deck = %rec.deck_id,
                error = %err,
                "deferring boot auto-resume for Deck until document hub settles; preserving state"
            );
            self.pending_recovery.insert(rec.deck_id.clone());
            return RecoveryOutcome::Deferred;
        }

        match self.ensure_owner(&rec.deck_id).await {
            Ok(tx) => {
                let deck_id = rec.deck_id.clone();
                tokio::spawn(async move {
                    let (rtx, rrx) = oneshot::channel();
                    if tx
                        .send(OwnerCmd::Control {
                            op: RuntimeControlOp::Start,
                            reply: rtx,
                        })
                        .await
                        .is_ok()
                        && let Ok(Err(err)) = rrx.await
                    {
                        tracing::warn!(deck = %deck_id, "boot recovery start failed: {err}");
                    }
                });
                self.pending_recovery.remove(&rec.deck_id);
                RecoveryOutcome::Resumed
            }
            Err(e) => {
                tracing::warn!(
                    deck = %rec.deck_id,
                    "boot recovery owner spawn failed (deferring): {e}"
                );
                self.pending_recovery.insert(rec.deck_id.clone());
                RecoveryOutcome::Deferred
            }
        }
    }

    fn schedule_pending_recovery_retry(&self, me: ActorRef<Self>) {
        if self.pending_recovery.is_empty() {
            return;
        }
        if self
            .recovery_retry_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let active = self.recovery_retry_active.clone();
        let shutdown = self.shared.runtime.shutdown.clone();
        tokio::spawn(async move {
            struct ClearGuard(Arc<AtomicBool>);
            impl Drop for ClearGuard {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Release);
                }
            }
            let _guard = ClearGuard(active);
            const BACKOFF_MS: [u64; 5] = [250, 500, 1_000, 2_000, 4_000];
            for delay_ms in BACKOFF_MS {
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
                }
                match me.ask(RecoverPendingDecksMsg).send().await {
                    Ok((_, 0)) => return,
                    Ok(_) => continue,
                    Err(_) => return,
                }
            }
        });
    }
}

impl Message<RecoverEnabledDecksMsg> for DeckSupervisor {
    type Reply = Result<usize, String>;

    async fn handle(
        &mut self,
        _: RecoverEnabledDecksMsg,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let records = self
            .shared
            .store
            .list_decks()
            .await
            .map_err(|e| format!("{e:#}"))?;
        let local_engine = self.shared.local_engine_id();
        let mut resumed = 0usize;
        for rec in records {
            if matches!(
                self.recover_one_deck(&rec, &local_engine).await,
                RecoveryOutcome::Resumed
            ) {
                resumed += 1;
            }
        }
        if !self.pending_recovery.is_empty() {
            self.schedule_pending_recovery_retry(ctx.actor_ref().clone());
        }
        Ok(resumed)
    }
}

impl Message<RecoverPendingDecksMsg> for DeckSupervisor {
    type Reply = Result<(usize, usize), String>;

    async fn handle(
        &mut self,
        _: RecoverPendingDecksMsg,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if self.pending_recovery.is_empty() {
            return Ok((0, 0));
        }
        let pending_ids: Vec<String> = self.pending_recovery.iter().cloned().collect();
        let local_engine = self.shared.local_engine_id();
        let mut resumed = 0usize;
        for deck_id in pending_ids {
            match self.shared.store.get_deck(&deck_id).await {
                Ok(Some(rec)) => {
                    if matches!(
                        self.recover_one_deck(&rec, &local_engine).await,
                        RecoveryOutcome::Resumed
                    ) {
                        resumed += 1;
                    }
                }
                Ok(None) => {
                    self.pending_recovery.remove(&deck_id);
                }
                Err(e) => {
                    tracing::warn!(
                        deck = %deck_id,
                        "pending recovery store lookup failed: {e:#}"
                    );
                }
            }
        }
        let remaining = self.pending_recovery.len();
        if remaining > 0 {
            self.schedule_pending_recovery_retry(ctx.actor_ref().clone());
        }
        Ok((resumed, remaining))
    }
}

#[derive(Clone, Debug)]
pub struct SectionAddMsg {
    pub deck_id: String,
    pub kind: SectionKind,
    pub title: String,
    pub content: String,
    pub col_span: Option<u32>,
    pub height: Option<u32>,
    pub data_key: Option<String>,
    pub index: Option<usize>,
    pub by: Principal,
}

impl Message<SectionAddMsg> for DeckSupervisor {
    type Reply = Result<DeckSection, DeckDocError>;

    async fn handle(
        &mut self,
        m: SectionAddMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self
            .doc_op(
                &m.deck_id,
                m.by,
                DeckOp::SectionAdd {
                    kind: m.kind,
                    title: m.title,
                    content: m.content,
                    col_span: m.col_span,
                    height: m.height,
                    data_key: m.data_key,
                    index: m.index,
                },
            )
            .await?
        {
            DeckCallReply::Section(s) => {
                let title = self.deck_title(&m.deck_id).await;
                self.publish_changed(&m.deck_id, title, false).await;
                Ok(s)
            }
            _ => Err(DeckDocError::Internal("unexpected reply".into())),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SectionPatchMsg {
    pub deck_id: String,
    pub section_id: String,
    pub expected_rev: Option<u64>,
    pub title: Option<String>,
    pub content: Option<String>,
    pub col_span: Option<u32>,
    pub height: Option<Option<u32>>,
    pub data_key: Option<Option<String>>,
    pub summary: Option<String>,
    pub by: Principal,
}

impl Message<SectionPatchMsg> for DeckSupervisor {
    type Reply = Result<DeckSection, DeckDocError>;

    async fn handle(
        &mut self,
        m: SectionPatchMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self
            .doc_op(
                &m.deck_id,
                m.by,
                DeckOp::SectionPatch {
                    section_id: m.section_id,
                    expected_rev: m.expected_rev,
                    title: m.title,
                    content: m.content,
                    col_span: m.col_span,
                    height: m.height,
                    data_key: m.data_key,
                    summary: m.summary,
                },
            )
            .await?
        {
            DeckCallReply::Section(s) => {
                let title = self.deck_title(&m.deck_id).await;
                self.publish_changed(&m.deck_id, title, false).await;
                Ok(s)
            }
            _ => Err(DeckDocError::Internal("unexpected reply".into())),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SectionMoveMsg {
    pub deck_id: String,
    pub section_id: String,
    pub to_index: usize,
    pub by: Principal,
}

impl Message<SectionMoveMsg> for DeckSupervisor {
    type Reply = Result<Vec<String>, DeckDocError>;

    async fn handle(
        &mut self,
        m: SectionMoveMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self
            .doc_op(
                &m.deck_id,
                m.by,
                DeckOp::SectionMove {
                    section_id: m.section_id,
                    to_index: m.to_index,
                },
            )
            .await?
        {
            DeckCallReply::Order(o) => {
                let title = self.deck_title(&m.deck_id).await;
                self.publish_changed(&m.deck_id, title, false).await;
                Ok(o)
            }
            _ => Err(DeckDocError::Internal("unexpected reply".into())),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SectionArchiveMsg {
    pub deck_id: String,
    pub section_id: String,
    pub archived: bool,
    pub expected_rev: Option<u64>,
    pub by: Principal,
}

impl Message<SectionArchiveMsg> for DeckSupervisor {
    type Reply = Result<DeckSection, DeckDocError>;

    async fn handle(
        &mut self,
        m: SectionArchiveMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self
            .doc_op(
                &m.deck_id,
                m.by,
                DeckOp::SectionArchive {
                    section_id: m.section_id,
                    archived: m.archived,
                    expected_rev: m.expected_rev,
                },
            )
            .await?
        {
            DeckCallReply::Section(s) => {
                let title = self.deck_title(&m.deck_id).await;
                self.publish_changed(&m.deck_id, title, false).await;
                Ok(s)
            }
            _ => Err(DeckDocError::Internal("unexpected reply".into())),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SectionDeleteMsg {
    pub deck_id: String,
    pub section_id: String,
    pub by: Principal,
}

impl Message<SectionDeleteMsg> for DeckSupervisor {
    type Reply = Result<String, DeckDocError>;

    async fn handle(
        &mut self,
        m: SectionDeleteMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self
            .doc_op(
                &m.deck_id,
                m.by,
                DeckOp::SectionDelete {
                    section_id: m.section_id,
                },
            )
            .await?
        {
            DeckCallReply::Deleted(mut ids) => {
                let deleted = ids.pop().unwrap_or_default();
                let title = self.deck_title(&m.deck_id).await;
                self.publish_changed(&m.deck_id, title, false).await;
                Ok(deleted)
            }
            _ => Err(DeckDocError::Internal("unexpected reply".into())),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ArchivedPurgeMsg {
    pub deck_id: String,
    pub by: Principal,
}

impl Message<ArchivedPurgeMsg> for DeckSupervisor {
    type Reply = Result<Vec<String>, DeckDocError>;

    async fn handle(
        &mut self,
        m: ArchivedPurgeMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self.doc_op(&m.deck_id, m.by, DeckOp::ArchivedPurge).await? {
            DeckCallReply::Deleted(ids) => {
                if !ids.is_empty() {
                    let title = self.deck_title(&m.deck_id).await;
                    self.publish_changed(&m.deck_id, title, false).await;
                }
                Ok(ids)
            }
            _ => Err(DeckDocError::Internal("unexpected reply".into())),
        }
    }
}

/// Owner-only cadence update for an approved Deck script without requiring re-review.
#[derive(Clone, Debug)]
pub struct ScheduleSetMsg {
    pub deck_id: String,
    pub interval_secs: Option<u64>,
    pub cron: Option<String>,
}

impl Message<ScheduleSetMsg> for DeckSupervisor {
    type Reply = Result<RuntimeSummary, String>;

    async fn handle(
        &mut self,
        m: ScheduleSetMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let doc = self.verify_deck_exists(&m.deck_id).await?;
        self.shared.check_deck_project_active(&m.deck_id).await?;
        let _ = self.require_home(&m.deck_id).await?;
        let rec = self
            .shared
            .store
            .set_schedule(&m.deck_id, m.interval_secs, m.cron)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let active_script = self
            .shared
            .store
            .get_active_script(&m.deck_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let pending_script = self
            .shared
            .store
            .get_pending_script(&m.deck_id)
            .await
            .map_err(|e| format!("{e:#}"))?;

        if let Some(tx) = self.owners.get(&m.deck_id).cloned()
            && !tx.is_closed()
        {
            let cmd = OwnerCmd::ScheduleUpdated {
                interval_secs: rec.schedule_interval_secs,
                cron: rec.schedule_cron.clone(),
            };
            if let Err(mpsc::error::TrySendError::Full(cmd)) = tx.try_send(cmd) {
                tokio::spawn(async move {
                    let _ = tx.send(cmd).await;
                });
            }
        }
        self.mirror_script_ref(&m.deck_id).await;
        let (runtime, last_snapshot, live_frame) = self.get_runtime_snapshot(&m.deck_id).await?;
        let next_run_at = self
            .shared
            .live_cache
            .lock()
            .get(&m.deck_id)
            .and_then(|c| c.next_run_at.clone());
        let (_, last_frame_at) = Self::effective_frame(last_snapshot.as_ref(), live_frame.as_ref());
        let summary = Self::build_runtime_summary(
            &runtime,
            Some(&rec),
            active_script.as_ref(),
            pending_script.as_ref(),
            next_run_at,
            last_frame_at.map(str::to_owned),
        );
        self.publish_changed(&m.deck_id, doc.title, false).await;
        Ok(summary)
    }
}

/// Owner-only update of host-enforced daily `invoke` limits without re-review (249 §6.2).
#[derive(Clone, Debug)]
pub struct SetLimitsMsg {
    pub deck_id: String,
    pub invoke_usd_per_day: Option<f64>,
    pub invoke_calls_per_day: Option<u32>,
}

impl Message<SetLimitsMsg> for DeckSupervisor {
    type Reply = Result<DeckInvokeLimits, String>;

    async fn handle(&mut self, m: SetLimitsMsg, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let _ = self.verify_deck_exists(&m.deck_id).await?;
        self.shared.check_deck_project_active(&m.deck_id).await?;
        let _ = self.require_home(&m.deck_id).await?;
        let (rec, limits) = self
            .shared
            .store
            .set_limits(&m.deck_id, m.invoke_usd_per_day, m.invoke_calls_per_day)
            .await
            .map_err(|e| format!("{e:#}"))?;
        tools::seat::set_deck_invoke_limits(rec.session_id, limits);
        Ok(limits)
    }
}

impl DeckSupervisor {
    /// Collect `(readable_decks: deck_id -> title, all_known_deck_ids)` matching `deck_list` / `deck_read` visibility.
    async fn readable_deck_catalog(&self) -> (BTreeMap<String, String>, HashSet<String>) {
        let mut readable = BTreeMap::new();
        if let Ok(docs) = self
            .shared
            .document
            .ask(ListDocs {
                kind: Some(DocKind::Deck),
                limit: Some(500),
            })
            .send()
            .await
        {
            for d in docs {
                let id = d.id.0;
                if !self.shared.is_deleted(&id) {
                    readable.insert(id, d.title);
                }
            }
        }
        let mut all_known: HashSet<String> = readable.keys().cloned().collect();
        if let Ok(metas) = self.shared.store.list_decks().await {
            for r in metas {
                if !self.shared.is_deleted(&r.deck_id) {
                    all_known.insert(r.deck_id);
                }
            }
        }
        (readable, all_known)
    }
}

/// Read-only search across readable front-page decks (249 §9.6).
#[derive(Clone, Debug)]
pub struct FrontpageSearchMsg {
    pub query: FrontpageSearchQuery,
}

impl Message<FrontpageSearchMsg> for DeckSupervisor {
    type Reply = Result<FrontpageSearchResult, String>;

    async fn handle(
        &mut self,
        m: FrontpageSearchMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (readable, _) = self.readable_deck_catalog().await;
        let cache = self.shared.article_cache();
        search_frontpage(
            self.shared.store.pool(),
            cache.as_ref(),
            &readable,
            &m.query,
        )
        .await
        .map_err(|e| format!("{e:#}"))
    }
}

/// Read-only get of one front-page edition, story, or item (249 §9.6).
#[derive(Clone, Debug)]
pub struct FrontpageGetMsg {
    pub raw_ref: String,
}

impl Message<FrontpageGetMsg> for DeckSupervisor {
    type Reply = Result<FrontpageGetResult, String>;

    async fn handle(
        &mut self,
        m: FrontpageGetMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (readable, all_known) = self.readable_deck_catalog().await;
        let cache = self.shared.article_cache();
        get_frontpage(
            self.shared.store.pool(),
            cache.as_ref(),
            &readable,
            &all_known,
            &m.raw_ref,
        )
        .await
        .map_err(|e| format!("{e:#}"))
    }
}

/// Resolve a front-page story or item ref for `article_read(ref=...)`.
#[derive(Clone, Debug)]
pub struct ResolveArticleRefMsg {
    pub raw_ref: String,
}

impl Message<ResolveArticleRefMsg> for DeckSupervisor {
    type Reply =
        Result<Result<(Option<String>, Vec<ResolvedItemBinding>), (String, String)>, String>;

    async fn handle(
        &mut self,
        m: ResolveArticleRefMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (readable, all_known) = self.readable_deck_catalog().await;
        resolve_ref_for_article_read(self.shared.store.pool(), &readable, &all_known, &m.raw_ref)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

/// Resolve a URL to a known feed item binding (if any) for `article_read(url=...)`.
#[derive(Clone, Debug)]
pub struct ResolveArticleUrlMsg {
    pub url: String,
}

impl Message<ResolveArticleUrlMsg> for DeckSupervisor {
    type Reply = Option<ResolvedItemBinding>;

    async fn handle(
        &mut self,
        m: ResolveArticleUrlMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (readable, _) = self.readable_deck_catalog().await;
        find_item_by_url(self.shared.store.pool(), &readable, &m.url)
            .await
            .ok()
            .flatten()
    }
}

/// Owner-only sidebar pin update persisted in the replicated Deck Y.Doc (`meta.pin`) and mirrored
/// into the engine-local `deck_meta` cache.
#[derive(Clone, Debug)]
pub struct PinSetMsg {
    pub deck_id: String,
    pub pinned: bool,
    pub icon: Option<String>,
    pub color: Option<String>,
    pub label: Option<String>,
    pub order: Option<i64>,
}

impl Message<PinSetMsg> for DeckSupervisor {
    type Reply = Result<DeckSummary, String>;

    async fn handle(&mut self, m: PinSetMsg, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let doc = self.verify_deck_exists(&m.deck_id).await?;
        self.shared.check_deck_project_active(&m.deck_id).await?;

        let existing_pin = match self.read_doc_mirror(&m.deck_id).await {
            Ok(mirror) => match mirror.pin_state {
                DeckPinState::Pinned(p) => Some(from_doc_pin(&p)),
                DeckPinState::Unpinned => None,
                DeckPinState::Unset => self
                    .shared
                    .store
                    .get_deck(&m.deck_id)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|r| r.pin),
            },
            Err(_) => self
                .shared
                .store
                .get_deck(&m.deck_id)
                .await
                .ok()
                .flatten()
                .and_then(|r| r.pin),
        };

        let max_other_order = if m.pinned && m.order.is_none() && existing_pin.is_none() {
            let mut max_order: Option<i64> = None;
            if let Ok(pinned_entries) = self.shared.document.ask(ListPinnedDecks).send().await {
                for entry in pinned_entries {
                    if entry.summary.id.as_str() != m.deck_id {
                        max_order =
                            Some(max_order.map_or(entry.pin.order, |cur| cur.max(entry.pin.order)));
                    }
                }
            }
            if let Ok(records) = self.shared.store.list_decks().await {
                for rec in records {
                    if rec.deck_id != m.deck_id
                        && let Some(p) = rec.pin
                    {
                        max_order = Some(max_order.map_or(p.order, |cur| cur.max(p.order)));
                    }
                }
            }
            max_order
        } else {
            None
        };

        let next_pin = DeckStore::resolve_pin_update(
            existing_pin.as_ref(),
            max_other_order,
            m.pinned,
            m.icon,
            m.color,
            m.label,
            m.order,
        )
        .map_err(|e| format!("{e:#}"))?;

        self.doc_op(
            &m.deck_id,
            Principal::Owner { device: None },
            DeckOp::SetPin {
                pin: next_pin.as_ref().map(to_doc_pin),
                only_if_unset: false,
            },
        )
        .await
        .map_err(|e| e.to_string())?;

        let rec = self
            .shared
            .store
            .cache_pin(&m.deck_id, next_pin.as_ref())
            .await
            .map_err(|e| format!("{e:#}"))?;
        let (status, _, _) = self.get_runtime_snapshot(&m.deck_id).await?;
        let project = self.shared.deck_project(&m.deck_id).await;
        self.publish_changed(&m.deck_id, doc.title.clone(), false)
            .await;
        Ok(DeckSummary {
            id: m.deck_id,
            title: doc.title,
            description: doc.description,
            section_count: doc.sections.len(),
            session_id: status.session_id,
            state: status.state,
            stale: status.stale,
            trusted: status.trusted,
            active_rev: status.active_rev,
            pending_rev: status.pending_rev,
            home_engine_id: status.mesh.as_ref().map(|mesh| mesh.home_engine_id.clone()),
            pin: rec.pin,
            project,
            updated_ms: Utc::now().timestamp_millis(),
        })
    }
}

/// Ephemeral no-write dry-run check of candidate Deck script code:
/// identical Monty/ty type check + one collection step with real tools + bind report.
#[derive(Clone, Debug)]
pub struct ScriptCheckMsg {
    pub deck_id: String,
    pub code: String,
    pub by: Principal,
}

impl Message<ScriptCheckMsg> for DeckSupervisor {
    type Reply = kameo::reply::DelegatedReply<Result<ScriptCheckResult, String>>;

    async fn handle(
        &mut self,
        m: ScriptCheckMsg,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx_reply) = ctx.reply_sender();
        let Some(tx_reply) = tx_reply else {
            return reply;
        };
        if m.code.len() > MAX_SCRIPT_CODE_BYTES {
            tx_reply.send(Err(format!(
                "script code ({} bytes) exceeds cap ({MAX_SCRIPT_CODE_BYTES} bytes)",
                m.code.len()
            )));
            return reply;
        }
        let doc = match self.read_doc(&m.deck_id, m.by).await {
            Ok(d) => d,
            Err(e) => {
                tx_reply.send(Err(e));
                return reply;
            }
        };
        let rec = match self.shared.store.get_deck(&m.deck_id).await {
            Ok(Some(r)) => r,
            Ok(None) => match self.shared.store.ensure_deck(&m.deck_id).await {
                Ok(r) => r,
                Err(e) => {
                    tx_reply.send(Err(format!("{e:#}")));
                    return reply;
                }
            },
            Err(e) => {
                tx_reply.send(Err(format!("{e:#}")));
                return reply;
            }
        };
        self.shared.register_session(&m.deck_id, rec.session_id);
        let work_dir = match self.shared.store.deck_work_dir_path(&m.deck_id) {
            Ok(p) => p,
            Err(e) => {
                tx_reply.send(Err(format!("{e:#}")));
                return reply;
            }
        };
        let spill_root = self.shared.store.spill_dir();
        let last_state = self
            .shared
            .store
            .get_checkpoint(&m.deck_id)
            .await
            .ok()
            .flatten()
            .map(|c| c.state)
            .unwrap_or(Value::Null);
        let last_snapshot = self
            .shared
            .store
            .get_last_snapshot(&m.deck_id)
            .await
            .ok()
            .flatten()
            .map(|s| s.data)
            .unwrap_or(Value::Null);
        let turn_cx = TurnContext {
            last_state,
            last_snapshot,
            deck_id: Some(m.deck_id.clone()),
            store: Some(self.shared.store.clone()),
            dry_run: true,
            trigger: RunTrigger::DryRun,
        };
        let pool = match self.resolve_pool().await {
            Ok(p) => p,
            Err(e) => {
                tx_reply.send(Err(e));
                return reply;
            }
        };
        let registry = self.shared.registry.clone();
        let session_id = rec.session_id;
        let code = m.code;
        tokio::spawn(async move {
            let cancel = CancellationToken::new();
            let res = DeckCheckout::dry_run_check(
                pool,
                registry,
                session_id,
                &work_dir,
                &spill_root,
                &code,
                &turn_cx,
                &cancel,
            )
            .await
            .map(|out| {
                let checked_at = out.frame.as_ref().map(|_| Utc::now().to_rfc3339());
                let bind_report =
                    compute_bind_report(&doc.sections, out.frame.as_ref(), checked_at.as_deref());
                let ok = out.type_errors.is_empty() && out.exception.is_none();
                ScriptCheckResult {
                    ok,
                    type_errors: out.type_errors,
                    exception: out.exception,
                    frame: out.frame,
                    bind_report,
                }
            });
            tx_reply.send(res);
        });
        reply
    }
}

#[derive(Clone, Debug)]
pub struct SectionHistoryMsg {
    pub deck_id: String,
    pub section_id: String,
    pub by: Principal,
}

impl Message<SectionHistoryMsg> for DeckSupervisor {
    type Reply = Result<Vec<SectionRevision>, DeckDocError>;

    async fn handle(
        &mut self,
        m: SectionHistoryMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self
            .doc_op(
                &m.deck_id,
                m.by,
                DeckOp::SectionHistory {
                    section_id: m.section_id,
                },
            )
            .await?
        {
            DeckCallReply::History(h) => Ok(h),
            _ => Err(DeckDocError::Internal("unexpected reply".into())),
        }
    }
}

#[derive(Clone, Debug)]
pub struct FocusSectionMsg {
    pub deck_id: String,
    pub section_id: Option<String>,
    pub by: Principal,
}

impl Message<FocusSectionMsg> for DeckSupervisor {
    type Reply = Result<(), DeckDocError>;

    async fn handle(
        &mut self,
        m: FocusSectionMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.doc_op(
            &m.deck_id,
            m.by,
            DeckOp::Focus {
                section_id: m.section_id,
            },
        )
        .await?;
        let title = self.deck_title(&m.deck_id).await;
        self.publish_changed(&m.deck_id, title, false).await;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct ProposeScriptMsg {
    pub deck_id: String,
    pub code: String,
    pub declared_actions: Vec<DeclaredAction>,
    pub triggers: Vec<TriggerSpec>,
    pub mode: ScriptMode,
    pub interval_secs: Option<u64>,
    pub schedule_cron: Option<String>,
    pub proposed_by: String,
    pub change_summary: String,
}

impl DeckSupervisor {
    #[allow(clippy::too_many_arguments)]
    async fn propose_script_with_limits_inner(
        &mut self,
        deck_id: &str,
        code: String,
        declared_actions: Vec<DeclaredAction>,
        triggers: Vec<TriggerSpec>,
        limits: Option<DeckInvokeLimits>,
        mode: ScriptMode,
        interval_secs: Option<u64>,
        schedule_cron: Option<String>,
        proposed_by: String,
        change_summary: String,
    ) -> Result<ScriptRevision, String> {
        let doc = self.verify_deck_exists(deck_id).await?;
        self.shared.check_deck_project_active(deck_id).await?;
        validate_script_proposal(&code, &declared_actions, &triggers, &change_summary)
            .map_err(|e| format!("{e:#}"))?;
        if let Some(expr) = schedule_cron.as_deref() {
            croner::Cron::from_str(expr)
                .map_err(|e| format!("invalid cron expression {expr:?}: {e}"))?;
        }
        for a in &declared_actions {
            jsonschema::validator_for(&a.schema)
                .map_err(|e| format!("invalid JSON schema for action {:?}: {e}", a.name))?;
        }
        verify_routines_exist(&triggers).await?;
        let outcome = self
            .shared
            .store
            .propose_script_with_limits(
                deck_id,
                code,
                declared_actions,
                triggers,
                limits,
                mode,
                interval_secs,
                schedule_cron,
                proposed_by,
                change_summary,
            )
            .await
            .map_err(|e| format!("{e:#}"))?;
        let rev = outcome.revision;

        if outcome.auto_approved {
            let _ = self
                .shared
                .store
                .reset_trigger_states_for_deck(deck_id)
                .await;
            if let Some(entry) = self.shared.live_cache.lock().get_mut(deck_id) {
                entry.status.active_rev = Some(rev.rev);
                entry.status.pending_rev = None;
                entry.live_frame = None;
            }
            self.mirror_script_ref(deck_id).await;
            let is_home = self
                .shared
                .resolve_deck_home(deck_id)
                .await
                .map(|(_, _, h)| h)
                .unwrap_or(false);
            if outcome.should_activate && is_home {
                match self.ensure_owner(deck_id).await {
                    Ok(tx) => {
                        let cmd = OwnerCmd::RevisionApproved {
                            script: rev.clone(),
                            auto_start: true,
                        };
                        if let Err(mpsc::error::TrySendError::Full(cmd)) = tx.try_send(cmd) {
                            tokio::spawn(async move {
                                let _ = tx.send(cmd).await;
                            });
                        }
                    }
                    Err(e) => {
                        tracing::warn!(
                            deck = %deck_id,
                            "trusted auto-approved revision could not spawn owner: {e}"
                        );
                    }
                }
            } else if let Some(tx) = self.owners.get(deck_id).cloned()
                && !tx.is_closed()
            {
                let cmd = OwnerCmd::RevisionApproved {
                    script: rev.clone(),
                    auto_start: false,
                };
                if let Err(mpsc::error::TrySendError::Full(cmd)) = tx.try_send(cmd) {
                    tokio::spawn(async move {
                        let _ = tx.send(cmd).await;
                    });
                }
            } else if let Ok((st, _, _)) = self.get_runtime_snapshot(deck_id).await {
                self.shared
                    .hub
                    .broadcast(deck_id, DeckRuntimeEvent::Status { status: st });
            }
        } else {
            // Update live_cache pending_rev immediately without blocking on DeckOwner.
            if let Some(entry) = self.shared.live_cache.lock().get_mut(deck_id) {
                entry.status.pending_rev = Some(rev.rev);
            }
            self.mirror_script_ref(deck_id).await;
            if let Ok((st, _, _)) = self.get_runtime_snapshot(deck_id).await {
                self.shared
                    .hub
                    .broadcast(deck_id, DeckRuntimeEvent::Status { status: st });
            }
        }
        self.publish_changed(deck_id, doc.title, false).await;
        Ok(rev)
    }
}

impl Message<ProposeScriptMsg> for DeckSupervisor {
    type Reply = Result<ScriptRevision, String>;

    async fn handle(
        &mut self,
        m: ProposeScriptMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.propose_script_with_limits_inner(
            &m.deck_id,
            m.code,
            m.declared_actions,
            m.triggers,
            None,
            m.mode,
            m.interval_secs,
            m.schedule_cron,
            m.proposed_by,
            m.change_summary,
        )
        .await
    }
}

/// Re-propose a built-in template script (e.g. `"front-page"`) for an existing Deck,
/// restoring its script code, declared actions, mode, interval, and default daily invoke limits.
#[derive(Clone, Debug)]
pub struct ReapplyTemplateScriptMsg {
    pub deck_id: String,
    pub template: String,
    pub proposed_by: String,
}

impl Message<ReapplyTemplateScriptMsg> for DeckSupervisor {
    type Reply = Result<ScriptRevision, String>;

    async fn handle(
        &mut self,
        m: ReapplyTemplateScriptMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let doc = self.verify_deck_exists(&m.deck_id).await?;
        let template = m.template.trim();
        match template {
            crate::frontpage_template::FRONT_PAGE_TEMPLATE_ID => {
                let rec = self
                    .shared
                    .store
                    .ensure_deck(&m.deck_id)
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                let local = self.shared.local_engine_id();
                let _ = self
                    .shared
                    .store
                    .set_home_if_unset(&m.deck_id, &local)
                    .await;
                self.shared.register_session(&m.deck_id, rec.session_id);
                let title = if doc.title.trim().is_empty() {
                    "My front page".to_owned()
                } else {
                    doc.title
                };
                let code = crate::frontpage_template::front_page_script(&m.deck_id, &title);
                self.propose_script_with_limits_inner(
                    &m.deck_id,
                    code,
                    crate::frontpage_template::front_page_declared_actions(),
                    Vec::new(),
                    Some(crate::frontpage_template::front_page_default_limits()),
                    crate::frontpage_template::FRONT_PAGE_DEFAULT_MODE,
                    Some(crate::frontpage_template::FRONT_PAGE_DEFAULT_INTERVAL_SECS),
                    None,
                    m.proposed_by,
                    crate::frontpage_template::FRONT_PAGE_CHANGE_SUMMARY.into(),
                )
                .await
            }
            other => Err(format!("unsupported deck template `{other}`")),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ApproveScriptMsg {
    pub deck_id: String,
    pub rev: u64,
    pub expected_digest: String,
    pub approved_by: String,
}

impl Message<ApproveScriptMsg> for DeckSupervisor {
    type Reply = Result<ScriptRevision, String>;

    async fn handle(
        &mut self,
        m: ApproveScriptMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let doc = self.verify_deck_exists(&m.deck_id).await?;
        self.shared.check_deck_project_active(&m.deck_id).await?;
        // Re-validate trigger routine targets at approval time before mutating status.
        if let Some(candidate) = self
            .shared
            .store
            .get_script_revision(&m.deck_id, m.rev)
            .await
            .map_err(|e| format!("{e:#}"))?
            && !candidate.triggers.is_empty()
        {
            verify_routines_exist(&candidate.triggers).await?;
        }
        let script = self
            .shared
            .store
            .approve_script(&m.deck_id, m.rev, &m.expected_digest, &m.approved_by)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let _ = self
            .shared
            .store
            .reset_trigger_states_for_deck(&m.deck_id)
            .await;
        self.mirror_script_ref(&m.deck_id).await;

        // Update live_cache immediately and notify DeckOwner non-blockingly (FIFO channel, 229 B4).
        if let Some(entry) = self.shared.live_cache.lock().get_mut(&m.deck_id) {
            entry.status.active_rev = Some(script.rev);
            if entry.status.pending_rev == Some(script.rev) {
                entry.status.pending_rev = None;
            }
            entry.live_frame = None;
        }
        if let Some(tx) = self.owners.get(&m.deck_id).cloned()
            && !tx.is_closed()
        {
            let cmd = OwnerCmd::RevisionApproved {
                script: script.clone(),
                auto_start: false,
            };
            if let Err(mpsc::error::TrySendError::Full(cmd)) = tx.try_send(cmd) {
                tokio::spawn(async move {
                    let _ = tx.send(cmd).await;
                });
            }
        } else if let Ok((st, _, _)) = self.get_runtime_snapshot(&m.deck_id).await {
            self.shared
                .hub
                .broadcast(&m.deck_id, DeckRuntimeEvent::Status { status: st });
        }
        self.publish_changed(&m.deck_id, doc.title, false).await;
        Ok(script)
    }
}

/// Owner-only machine-local permanent trust toggle (`deck_trust_set` RPC).
/// Never exposed as an agent tool or CRDT operation.
#[derive(Clone, Debug)]
pub struct SetDeckTrustMsg {
    pub deck_id: String,
    pub trusted: bool,
    pub actor: String,
    pub reason: Option<String>,
}

impl Message<SetDeckTrustMsg> for DeckSupervisor {
    type Reply = Result<DeckTrustState, String>;

    async fn handle(
        &mut self,
        m: SetDeckTrustMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let doc = self.verify_deck_exists(&m.deck_id).await?;
        // Non-home viewers/engines cannot enable permanent trust on a Deck homed elsewhere.
        // Revoking any stale local grant remains permitted so a former home can always clear trust.
        if m.trusted {
            let _ = self.require_home(&m.deck_id).await?;
        }
        let rec = self
            .shared
            .store
            .ensure_deck(&m.deck_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        self.shared.register_session(&m.deck_id, rec.session_id);

        let trust = self
            .shared
            .store
            .set_trust(&m.deck_id, m.trusted, &m.actor, m.reason)
            .await
            .map_err(|e| format!("{e:#}"))?;

        // Apply ToolRegistry session approval policy immediately (`approvals=false` when trusted,
        // `approvals=true` when revoked). Non-bypassable `human_only`/`always_ask`/OS safeguards
        // remain enforced inside ToolRegistry regardless of this flag.
        let _ = self
            .configure_deck_session(&m.deck_id, rec.session_id)
            .await?;

        if trust.trusted {
            // Preserve current script activity (never silently start a paused or stopped Deck).
            if let Some(entry) = self.shared.live_cache.lock().get_mut(&m.deck_id) {
                entry.status.trusted = true;
            }
            if let Some(tx) = self.owners.get(&m.deck_id).cloned()
                && !tx.is_closed()
            {
                let cmd = OwnerCmd::TrustChanged { trusted: true };
                if let Err(mpsc::error::TrySendError::Full(cmd)) = tx.try_send(cmd) {
                    tokio::spawn(async move {
                        let _ = tx.send(cmd).await;
                    });
                }
            } else if let Ok((st, _, _)) = self.get_runtime_snapshot(&m.deck_id).await {
                self.shared
                    .hub
                    .broadcast(&m.deck_id, DeckRuntimeEvent::Status { status: st });
            }
        } else {
            // Revoke immediately cancels any in-flight tool calls and active Monty execution,
            // returns the Deck to Stopped/reviewed mode, and leaves `last_snapshot` visible.
            let _ = self
                .shared
                .registry
                .ask(CancelCalls {
                    session: rec.session_id,
                })
                .await;
            if let Ok(Some(approval)) = ActorRef::<tools::Approval>::lookup(tools::APPROVAL_ACTOR) {
                let _ = approval
                    .ask(tools::approval::ForgetSession(rec.session_id))
                    .await;
            }
            self.shared.cancel_token(&m.deck_id);
            self.shared.pending_approvals.lock().remove(&m.deck_id);
            self.shared.pre_approval_state.lock().remove(&m.deck_id);

            if let Some(tx) = self.owners.get(&m.deck_id).cloned()
                && !tx.is_closed()
            {
                let (rtx, rrx) = oneshot::channel();
                let revoked = tokio::time::timeout(Duration::from_secs(5), async {
                    if tx.send(OwnerCmd::TrustRevoked { reply: rtx }).await.is_ok() {
                        let _ = rrx.await;
                    }
                })
                .await;
                if revoked.is_err() {
                    tracing::warn!(
                        deck = %m.deck_id,
                        "timed out waiting for DeckOwner to acknowledge trust revocation"
                    );
                    self.shared.rotate_cancel_token(&m.deck_id);
                }
            } else {
                let next_epoch = rec.run_epoch.saturating_add(1);
                let _ = self
                    .shared
                    .store
                    .set_run_epoch(&m.deck_id, next_epoch)
                    .await;
                self.shared.rotate_cancel_token(&m.deck_id);
                if let Some(entry) = self.shared.live_cache.lock().get_mut(&m.deck_id) {
                    entry.status.trusted = false;
                    entry.status.state = RuntimeState::Stopped;
                    entry.status.checkout_alive = false;
                    entry.status.pending_approval = None;
                    entry.status.run_epoch = next_epoch;
                    entry.live_frame = None;
                }
                if let Ok((st, _, _)) = self.get_runtime_snapshot(&m.deck_id).await {
                    self.shared
                        .hub
                        .broadcast(&m.deck_id, DeckRuntimeEvent::Status { status: st });
                }
            }
        }

        self.publish_changed(&m.deck_id, doc.title, false).await;
        Ok(trust)
    }
}

#[derive(Clone, Debug)]
pub struct RejectScriptMsg {
    pub deck_id: String,
    pub rev: u64,
    pub reason: Option<String>,
}

impl Message<RejectScriptMsg> for DeckSupervisor {
    type Reply = Result<ScriptRevision, String>;

    async fn handle(
        &mut self,
        m: RejectScriptMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let doc = self.verify_deck_exists(&m.deck_id).await?;
        let script = self
            .shared
            .store
            .reject_script(&m.deck_id, m.rev, m.reason)
            .await
            .map_err(|e| format!("{e:#}"))?;
        if let Some(entry) = self.shared.live_cache.lock().get_mut(&m.deck_id)
            && entry.status.pending_rev == Some(m.rev)
        {
            entry.status.pending_rev = None;
        }
        self.mirror_script_ref(&m.deck_id).await;
        if let Ok((st, _, _)) = self.get_runtime_snapshot(&m.deck_id).await {
            self.shared
                .hub
                .broadcast(&m.deck_id, DeckRuntimeEvent::Status { status: st });
        }
        self.publish_changed(&m.deck_id, doc.title, false).await;
        Ok(script)
    }
}

#[derive(Clone, Debug)]
pub struct ReadScriptMsg {
    pub deck_id: String,
    pub rev: Option<u64>,
}

impl Message<ReadScriptMsg> for DeckSupervisor {
    type Reply = Result<Option<ScriptRevision>, String>;

    async fn handle(
        &mut self,
        m: ReadScriptMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.verify_deck_exists(&m.deck_id).await?;
        match m.rev {
            Some(r) => self
                .shared
                .store
                .get_script_revision(&m.deck_id, r)
                .await
                .map_err(|e| format!("{e:#}")),
            None => {
                if let Some(p) = self
                    .shared
                    .store
                    .get_pending_script(&m.deck_id)
                    .await
                    .map_err(|e| format!("{e:#}"))?
                {
                    return Ok(Some(p));
                }
                if let Some(a) = self
                    .shared
                    .store
                    .get_active_script(&m.deck_id)
                    .await
                    .map_err(|e| format!("{e:#}"))?
                {
                    return Ok(Some(a));
                }
                self.shared
                    .store
                    .get_latest_script(&m.deck_id)
                    .await
                    .map_err(|e| format!("{e:#}"))
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct RuntimeControlMsg {
    pub deck_id: String,
    pub op: RuntimeControlOp,
}

impl Message<RuntimeControlMsg> for DeckSupervisor {
    type Reply = kameo::reply::DelegatedReply<Result<DeckRuntimeStatus, String>>;

    async fn handle(
        &mut self,
        m: RuntimeControlMsg,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx_reply) = ctx.reply_sender();
        let Some(tx_reply) = tx_reply else {
            return reply;
        };
        if let Err(e) = self.require_home(&m.deck_id).await {
            tx_reply.send(Err(e));
            return reply;
        }
        let tx = match self.ensure_owner(&m.deck_id).await {
            Ok(tx) => tx,
            Err(e) => {
                tx_reply.send(Err(e));
                return reply;
            }
        };
        tokio::spawn(async move {
            let (rtx, rrx) = oneshot::channel();
            if tx
                .send(OwnerCmd::Control {
                    op: m.op,
                    reply: rtx,
                })
                .await
                .is_err()
            {
                tx_reply.send(Err("deck owner channel closed".to_owned()));
                return;
            }
            let out = rrx
                .await
                .map_err(|_| "deck owner dropped control reply".to_owned())
                .and_then(|r| r);
            tx_reply.send(out);
        });
        reply
    }
}

#[derive(Clone, Debug)]
pub struct InteractMsg {
    pub deck_id: String,
    pub request_id: String,
    pub caller_id: String,
    pub action: String,
    pub args: Value,
    pub expected_rev: Option<u64>,
    pub timeout_ms: Option<u64>,
    /// Whether mutating declared actions (`mutates_state: true`) are authorized for this caller.
    /// Live human-press RPC callers and the explicit `DeckInteractTool` agent path set `true`;
    /// non-human-press RPC callers (e.g. internal/forwarded) set `false` and may only invoke
    /// read-only declared actions.
    pub allow_mutating: bool,
}

impl Message<InteractMsg> for DeckSupervisor {
    type Reply = kameo::reply::DelegatedReply<Result<InteractResponse, String>>;

    async fn handle(
        &mut self,
        m: InteractMsg,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx_reply) = ctx.reply_sender();
        let Some(tx_reply) = tx_reply else {
            return reply;
        };
        let request_id = if m.request_id.trim().is_empty() {
            format!("req_{}", uuid::Uuid::now_v7().simple())
        } else {
            m.request_id
        };
        if let Err(e) = self.verify_deck_exists(&m.deck_id).await {
            tx_reply.send(Err(e));
            return reply;
        }
        match self.shared.resolve_deck_home(&m.deck_id).await {
            Ok((rec, home, false)) => {
                tx_reply.send(Ok(InteractResponse {
                    request_id,
                    action: m.action,
                    ok: false,
                    result: None,
                    error: Some(format!(
                        "not_home: deck `{}` is homed on `{home}`, this engine is `{}`",
                        m.deck_id,
                        self.shared.local_engine_id()
                    )),
                    error_code: Some(InteractErrorCode::NotHome),
                    private: true,
                    cached: false,
                    run_epoch: rec.run_epoch,
                    script_rev: rec.active_rev.unwrap_or(0),
                }));
                return reply;
            }
            Err(e) => {
                tx_reply.send(Err(e));
                return reply;
            }
            Ok((_, _, true)) => {}
        }
        if self.shared.has_pending_approvals(&m.deck_id) {
            let (run_epoch, script_rev) = self
                .shared
                .live_cache
                .lock()
                .get(&m.deck_id)
                .map(|c| (c.status.run_epoch, c.status.active_rev.unwrap_or(0)))
                .unwrap_or((0, 0));
            tx_reply.send(Ok(InteractResponse {
                request_id,
                action: m.action,
                ok: false,
                result: None,
                error: Some("Deck is waiting for a pending tool approval".into()),
                error_code: Some(InteractErrorCode::WaitingApproval),
                private: true,
                cached: false,
                run_epoch,
                script_rev,
            }));
            return reply;
        }
        let timeout = Duration::from_millis(
            m.timeout_ms
                .unwrap_or(DEFAULT_INTERACT_TIMEOUT_MS)
                .clamp(500, MAX_INTERACT_TIMEOUT_MS),
        );

        // Fast-path read-only actions (`mutates_state == false`, e.g., `export_config`) when the
        // Deck's primary checkout is currently busy executing a collection step so config queries
        // never queue behind long-running model/network work.
        if self.shared.is_step_in_flight(&m.deck_id)
            && let Ok(Some(script)) = self.shared.store.get_active_script(&m.deck_id).await
            && script.status == ScriptStatus::Approved
            && let Some(decl) = script.declared_actions.iter().find(|a| a.name == m.action)
            && !decl.mutates_state
        {
            if let Some(exp) = m.expected_rev
                && exp != script.rev
            {
                tx_reply.send(Ok(InteractResponse {
                    request_id,
                    action: m.action,
                    ok: false,
                    result: None,
                    error: Some(format!(
                        "expected script rev {exp}, active rev is {}",
                        script.rev
                    )),
                    error_code: Some(InteractErrorCode::RevisionMismatch),
                    private: true,
                    cached: false,
                    run_epoch: 0,
                    script_rev: script.rev,
                }));
                return reply;
            }
            if let Err(reason) = validate_action_args(decl, &m.args) {
                tx_reply.send(Ok(InteractResponse {
                    request_id,
                    action: m.action,
                    ok: false,
                    result: None,
                    error: Some(reason),
                    error_code: Some(InteractErrorCode::InvalidArgs),
                    private: true,
                    cached: false,
                    run_epoch: 0,
                    script_rev: script.rev,
                }));
                return reply;
            }
            let args_sha256 = sha256_hex(&canonical_json_string(&m.args));
            match self
                .shared
                .store
                .get_idempotent_action(
                    &m.deck_id,
                    &m.caller_id,
                    &request_id,
                    &m.action,
                    &args_sha256,
                    script.rev,
                )
                .await
            {
                Ok(IdempotencyLookup::Hit(cached)) => {
                    tx_reply.send(Ok(cached));
                    return reply;
                }
                Ok(IdempotencyLookup::Conflict(msg)) => {
                    tx_reply.send(Ok(InteractResponse {
                        request_id,
                        action: m.action,
                        ok: false,
                        result: None,
                        error: Some(msg),
                        error_code: Some(InteractErrorCode::Conflict),
                        private: true,
                        cached: false,
                        run_epoch: 0,
                        script_rev: script.rev,
                    }));
                    return reply;
                }
                Ok(IdempotencyLookup::Miss) | Err(_) => {}
            }
            let Ok(pool) = self.resolve_pool().await else {
                tx_reply.send(Err("failed to initialize Deck Monty pool".into()));
                return reply;
            };
            let Ok(Some(rec)) = self.shared.store.get_deck(&m.deck_id).await else {
                tx_reply.send(Err(format!("deck `{}` not found", m.deck_id)));
                return reply;
            };
            let work_dir = self
                .shared
                .store
                .deck_work_dir_path(&m.deck_id)
                .unwrap_or_default();
            let spill_root = self.shared.store.spill_dir();
            let last_state = self
                .shared
                .store
                .get_checkpoint(&m.deck_id)
                .await
                .ok()
                .flatten()
                .map(|c| c.state)
                .unwrap_or(Value::Null);
            let last_snapshot = self
                .shared
                .store
                .get_last_snapshot(&m.deck_id)
                .await
                .ok()
                .flatten()
                .map(|s| s.data)
                .unwrap_or(Value::Null);
            let turn_cx = TurnContext {
                last_state,
                last_snapshot,
                deck_id: Some(m.deck_id.clone()),
                store: Some(self.shared.store.clone()),
                dry_run: false,
                trigger: RunTrigger::Action,
            };
            let shared = self.shared.clone();
            let deck_id = m.deck_id.clone();
            let caller_id = m.caller_id.clone();
            let action = m.action.clone();
            let args = m.args.clone();
            let session_id = rec.session_id;
            let run_epoch = rec.run_epoch;
            let ctx_val = json!({
                "deck_id": deck_id,
                "request_id": request_id,
                "caller_id": caller_id,
                "script_rev": script.rev,
                "run_epoch": run_epoch,
                "state": RuntimeState::Streaming,
            });
            tokio::spawn(async move {
                let cancel = shared.current_cancel_token(&deck_id);
                let run_fut = DeckCheckout::run_readonly_action(
                    pool,
                    shared.registry.clone(),
                    session_id,
                    &work_dir,
                    &spill_root,
                    &script,
                    &action,
                    &args,
                    &ctx_val,
                    &turn_cx,
                    &cancel,
                );
                let resp = match tokio::time::timeout(timeout, run_fut).await {
                    Ok(Ok(out)) => InteractResponse {
                        request_id: request_id.clone(),
                        action: action.clone(),
                        ok: true,
                        result: Some(out.return_value),
                        error: None,
                        error_code: None,
                        private: true,
                        cached: false,
                        run_epoch,
                        script_rev: script.rev,
                    },
                    Ok(Err(err)) => InteractResponse {
                        request_id: request_id.clone(),
                        action: action.clone(),
                        ok: false,
                        result: None,
                        error: Some(tools::secrets::redact(&err).into_owned()),
                        error_code: Some(InteractErrorCode::ExecutionError),
                        private: true,
                        cached: false,
                        run_epoch,
                        script_rev: script.rev,
                    },
                    Err(_) => InteractResponse {
                        request_id: request_id.clone(),
                        action: action.clone(),
                        ok: false,
                        result: None,
                        error: Some(format!("action timed out after {} ms", timeout.as_millis())),
                        error_code: Some(InteractErrorCode::TimedOut),
                        private: true,
                        cached: false,
                        run_epoch,
                        script_rev: script.rev,
                    },
                };
                let _ = shared
                    .store
                    .save_idempotent_action(&deck_id, &caller_id, &args_sha256, &resp)
                    .await;
                tx_reply.send(Ok(resp));
            });
            return reply;
        }

        let tx = match self.ensure_owner(&m.deck_id).await {
            Ok(tx) => tx,
            Err(e) => {
                tx_reply.send(Err(e));
                return reply;
            }
        };
        let (rtx, rrx) = oneshot::channel();
        let cmd = OwnerCmd::Interact {
            request_id: request_id.clone(),
            caller_id: m.caller_id,
            action: m.action.clone(),
            args: m.args,
            expected_rev: m.expected_rev,
            allow_mutating: m.allow_mutating,
            reply: rtx,
        };
        if tx.try_send(cmd).is_err() {
            tx_reply.send(Ok(InteractResponse {
                request_id,
                action: m.action,
                ok: false,
                result: None,
                error: Some("Deck runtime is busy; retry shortly".into()),
                error_code: Some(InteractErrorCode::Busy),
                private: true,
                cached: false,
                run_epoch: 0,
                script_rev: 0,
            }));
            return reply;
        }
        let action = m.action;
        tokio::spawn(async move {
            let res = match tokio::time::timeout(timeout, rrx).await {
                Ok(Ok(resp)) => resp,
                Ok(Err(_)) => Err("deck owner dropped interact reply".into()),
                Err(_) => Ok(InteractResponse {
                    request_id,
                    action,
                    ok: false,
                    result: None,
                    error: Some(format!("action timed out after {} ms", timeout.as_millis())),
                    error_code: Some(InteractErrorCode::TimedOut),
                    private: true,
                    cached: false,
                    run_epoch: 0,
                    script_rev: 0,
                }),
            };
            tx_reply.send(res);
        });
        reply
    }
}

#[derive(Clone, Debug)]
pub struct ListSnapshotsMsg {
    pub deck_id: String,
    pub limit: Option<u32>,
}

impl Message<ListSnapshotsMsg> for DeckSupervisor {
    type Reply = Result<Vec<DeckSnapshot>, String>;

    async fn handle(
        &mut self,
        m: ListSnapshotsMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.verify_deck_exists(&m.deck_id).await?;
        self.shared
            .store
            .list_snapshots(&m.deck_id, m.limit.unwrap_or(20))
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

#[derive(Clone, Debug)]
pub struct GetSnapshotMsg {
    pub deck_id: String,
    pub snapshot_id: String,
}

impl Message<GetSnapshotMsg> for DeckSupervisor {
    type Reply = Result<Option<DeckSnapshot>, String>;

    async fn handle(
        &mut self,
        m: GetSnapshotMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.verify_deck_exists(&m.deck_id).await?;
        self.shared
            .store
            .get_snapshot(&m.deck_id, &m.snapshot_id)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

#[derive(Clone, Debug)]
pub struct SubscribeDeckMsg {
    pub deck_id: String,
}

impl Message<SubscribeDeckMsg> for DeckSupervisor {
    type Reply = Result<(Arc<DeckHub>, u64, mpsc::Receiver<DeckRuntimeEvent>), String>;

    async fn handle(
        &mut self,
        m: SubscribeDeckMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.verify_deck_exists(&m.deck_id).await?;
        let (status, last_snapshot, live_frame) = self.get_runtime_snapshot(&m.deck_id).await?;
        let sync = DeckRuntimeEvent::Sync {
            status,
            last_snapshot,
            live_frame,
        };
        let (sub_id, rx) = self.shared.hub.subscribe(&m.deck_id, sync);
        Ok((self.shared.hub.clone(), sub_id, rx))
    }
}

// ---------------------------------------------------------------------------
// Native Mesh Decks Supervisor Messages
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct GetLocalEngineIdMsg;

impl Message<GetLocalEngineIdMsg> for DeckSupervisor {
    type Reply = String;

    async fn handle(
        &mut self,
        _: GetLocalEngineIdMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.shared.local_engine_id()
    }
}

#[derive(Clone, Debug)]
pub struct SetLocalEngineIdMsg(pub String);

impl Message<SetLocalEngineIdMsg> for DeckSupervisor {
    type Reply = ();

    async fn handle(
        &mut self,
        m: SetLocalEngineIdMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.shared.set_local_engine_id(m.0);
    }
}

#[derive(Clone, Debug)]
pub struct GetMeshStatusMsg {
    pub deck_id: String,
}

impl Message<GetMeshStatusMsg> for DeckSupervisor {
    type Reply = Result<DeckMeshStatus, String>;

    async fn handle(
        &mut self,
        m: GetMeshStatusMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.verify_deck_exists(&m.deck_id).await?;
        let status = self.shared.build_mesh_status(&m.deck_id).await?;
        self.shared.update_cached_mesh(&m.deck_id, status.clone());
        Ok(status)
    }
}

#[derive(Clone, Debug)]
pub struct RegisterSourceMsg {
    pub deck_id: String,
    pub source_id: String,
    pub engine_id: String,
    pub label: Option<String>,
    pub heartbeat_secs: Option<u64>,
    pub stale_after_secs: Option<u64>,
    pub offline_after_secs: Option<u64>,
}

impl Message<RegisterSourceMsg> for DeckSupervisor {
    type Reply = Result<DeckSourceStatus, String>;

    async fn handle(
        &mut self,
        m: RegisterSourceMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (_, home_engine_id) = self.require_home(&m.deck_id).await?;
        let reg = self
            .shared
            .store
            .register_source(
                &m.deck_id,
                &m.source_id,
                &m.engine_id,
                m.label,
                m.heartbeat_secs,
                m.stale_after_secs,
                m.offline_after_secs,
            )
            .await
            .map_err(|e| format!("{e:#}"))?;
        let source_status = self
            .shared
            .store
            .get_source_status(&m.deck_id, &reg.source_id)
            .await
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| "registered source missing".to_owned())?;
        if let Ok(mesh_status) = self.shared.build_mesh_status(&m.deck_id).await {
            self.shared.update_cached_mesh(&m.deck_id, mesh_status);
        }
        self.shared.hub.broadcast(
            &m.deck_id,
            DeckRuntimeEvent::SourceStatus {
                deck_id: m.deck_id.clone(),
                home_engine_id,
                source: source_status.clone(),
            },
        );
        if let Ok((st, _, _)) = self.get_runtime_snapshot(&m.deck_id).await {
            self.shared
                .hub
                .broadcast(&m.deck_id, DeckRuntimeEvent::Status { status: st });
        }
        Ok(source_status)
    }
}

#[derive(Clone, Debug)]
pub struct UnregisterSourceMsg {
    pub deck_id: String,
    pub source_id: String,
}

impl Message<UnregisterSourceMsg> for DeckSupervisor {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: UnregisterSourceMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let _ = self.require_home(&m.deck_id).await?;
        self.shared
            .store
            .unregister_source(&m.deck_id, &m.source_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        if let Ok(mesh_status) = self.shared.build_mesh_status(&m.deck_id).await {
            self.shared.update_cached_mesh(&m.deck_id, mesh_status);
        }
        if let Ok((st, _, _)) = self.get_runtime_snapshot(&m.deck_id).await {
            self.shared
                .hub
                .broadcast(&m.deck_id, DeckRuntimeEvent::Status { status: st });
        }
        Ok(())
    }
}

/// Home ingest message for source node metric/frame/snapshot/heartbeat envelopes.
///
/// `authenticated_engine_id` MUST come from the authenticated transport peer (`Forwarded(PeerId)`
/// on `theuth/rpc/1`, or local engine ID for local owner connections) — never untrusted RPC args.
#[derive(Clone, Debug)]
pub struct IngestSourceEventMsg {
    pub authenticated_engine_id: String,
    pub event: DeckSourceEvent,
    /// Optional clock override for deterministic unit tests.
    pub received_at_override: Option<DateTime<Utc>>,
}

impl Message<IngestSourceEventMsg> for DeckSupervisor {
    type Reply = Result<IngestSourceAck, String>;

    async fn handle(
        &mut self,
        mut m: IngestSourceEventMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // 1. Validate & redact payload/section/metrics/caps before touching state.
        let (observed_at, _payload_bytes) = sanitize_and_validate_source_event(&mut m.event)?;
        let deck_id = m.event.deck_id.clone();
        let source_id = m.event.source_id.clone();

        // 2. Verify Deck exists and this engine is the authoritative home engine.
        self.verify_deck_exists(&deck_id).await?;
        let (rec, home_engine_id, is_home) = self.shared.resolve_deck_home(&deck_id).await?;
        if !is_home {
            return Err(format!(
                "not_home: deck `{deck_id}` is homed on `{home_engine_id}`, this engine is `{}` (non-home refuses source ingest)",
                self.shared.local_engine_id()
            ));
        }

        // 3. Verify source registration and bind strictly to authenticated engine/peer.
        let reg = self
            .shared
            .store
            .get_source(&deck_id, &source_id)
            .await
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| {
                format!("unauthorized_source: source `{source_id}` is not registered on deck `{deck_id}`")
            })?;
        if !reg.enabled {
            return Err(format!(
                "unauthorized_source: source `{source_id}` is disabled on deck `{deck_id}`"
            ));
        }
        if reg.engine_id != m.authenticated_engine_id {
            let err_msg = format!(
                "unauthorized_source: source `{source_id}` is bound to engine `{}`, caller authenticated as `{}`",
                reg.engine_id, m.authenticated_engine_id
            );
            let _ = self
                .shared
                .store
                .record_source_error(&deck_id, &source_id, &err_msg)
                .await;
            return Err(err_msg);
        }

        // 4. Persistent dedup fast-path: return exact prior receipt without duplicating frames/triggers.
        if let Some(prev) = self
            .shared
            .store
            .lookup_source_dedup(&deck_id, &source_id, m.event.source_epoch, m.event.seq)
            .await
            .map_err(|e| format!("{e:#}"))?
        {
            return Ok(prev);
        }

        // 5. Epoch fencing & older-sequence dedup fast-path.
        let (last_epoch, last_seq, cur_health, last_live_at) = self
            .shared
            .store
            .get_source_cursor_and_live_ts(&deck_id, &source_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        if m.event.source_epoch < last_epoch {
            let err = format!(
                "stale source_epoch {} < active epoch {last_epoch}",
                m.event.source_epoch
            );
            let _ = self
                .shared
                .store
                .record_source_error(&deck_id, &source_id, &err)
                .await;
            return Ok(IngestSourceAck {
                accepted: false,
                duplicate: false,
                status: IngestStatus::RejectedStaleEpoch,
                deck_id,
                source_id,
                source_epoch: m.event.source_epoch,
                seq: m.event.seq,
                home_engine_id,
                home_epoch: rec.home_epoch,
                source_health: cur_health,
                replay: m.event.replay,
                snapshot_id: None,
                frame_seq: None,
                trigger_dispatched: false,
                trigger_dedup_key: None,
                error: Some(err),
            });
        }
        if m.event.source_epoch == last_epoch && m.event.seq <= last_seq {
            return Ok(IngestSourceAck {
                accepted: true,
                duplicate: true,
                status: IngestStatus::Duplicate,
                deck_id,
                source_id,
                source_epoch: m.event.source_epoch,
                seq: m.event.seq,
                home_engine_id,
                home_epoch: rec.home_epoch,
                source_health: cur_health,
                replay: m.event.replay,
                snapshot_id: None,
                frame_seq: None,
                trigger_dispatched: false,
                trigger_dedup_key: None,
                error: None,
            });
        }

        // 6. Per-source ingest rate cap on home.
        let cap = self.shared.source_ingest_rate_cap.load(Ordering::Relaxed);
        if !self
            .shared
            .hub
            .admit_source_ingest(&deck_id, &source_id, cap)
        {
            return Ok(IngestSourceAck {
                accepted: false,
                duplicate: false,
                status: IngestStatus::RejectedRateLimited,
                deck_id,
                source_id,
                source_epoch: m.event.source_epoch,
                seq: m.event.seq,
                home_engine_id,
                home_epoch: rec.home_epoch,
                source_health: cur_health,
                replay: m.event.replay,
                snapshot_id: None,
                frame_seq: None,
                trigger_dispatched: false,
                trigger_dedup_key: None,
                error: Some(format!("source ingest rate limit exceeded ({cap}/s)")),
            });
        }

        let received_at = m.received_at_override.unwrap_or_else(Utc::now);
        let projected_health = if m.event.replay {
            SourceHealthState::Replaying
        } else {
            SourceHealthState::Live
        };

        // If this source was previously unhealthy (Stale/Offline/Replaying) or exceeded its
        // `stale_after_secs` liveness window since its last live event, break any pre-outage
        // in-progress sustained streak before evaluating this fresh live sample (so silence or
        // an offline gap can never bridge a sustained threshold window even if ingest races
        // ahead of the background liveness sweeper).
        if !m.event.replay {
            let exceeded_stale_gap = last_live_at.is_some_and(|ts| {
                received_at.signed_duration_since(ts).num_seconds()
                    >= reg.stale_after_secs.max(1) as i64
            });
            if !cur_health.is_healthy() || exceeded_stale_gap {
                let _ = self
                    .shared
                    .store
                    .clear_source_trigger_streaks(&deck_id, &source_id)
                    .await;
            }
        }

        // 7. Host-side sustained TriggerSpec evaluation via SourceTriggerAdapter.
        // Replay, heartbeat, unhealthy source, and non-home evidence MUST NEVER advance or fire
        // sustained thresholds.
        let metrics = m
            .event
            .metrics
            .clone()
            .unwrap_or_else(|| extract_numeric_metrics(&m.event.payload));
        let sample = SourceTriggerSample {
            deck_id: deck_id.clone(),
            source_id: source_id.clone(),
            source_epoch: m.event.source_epoch,
            seq: m.event.seq,
            observed_at,
            received_at,
            replay: m.event.replay,
            kind: m.event.kind,
            source_health: projected_health,
            payload: m.event.payload.clone(),
            metrics,
            metric_samples: m.event.metric_samples.clone().unwrap_or_default(),
        };
        let decision = classify_trigger_evidence(true, &sample);
        let adapter = self.shared.trigger_adapter.read().clone();
        let dispatch = adapter.on_source_sample(&sample, decision).await?;

        // 8. Only FRESH non-replay Frame/Snapshot payloads advance home's live frame / durable snapshot.
        let mut snapshot_id = None;
        let mut frame_seq = None;
        let mut broadcast_snapshot: Option<DeckSnapshot> = None;
        let mut broadcast_frame: Option<LiveFrame> = None;
        if !m.event.replay && m.event.kind != SourceEventKind::Heartbeat {
            let floor = self
                .shared
                .live_cache
                .lock()
                .get(&deck_id)
                .map(|c| {
                    let s1 = c.last_snapshot.as_ref().map(|s| s.seq).unwrap_or(0);
                    let s2 = c.live_frame.as_ref().map(|f| f.seq).unwrap_or(0);
                    s1.max(s2)
                })
                .unwrap_or(0);
            let seq = self.shared.next_home_seq(&deck_id, floor);
            let now_str = received_at.to_rfc3339();
            let enriched_data = json!({
                "source_id": source_id,
                "source_epoch": m.event.source_epoch,
                "source_seq": m.event.seq,
                "observed_at": m.event.observed_at,
                "data": m.event.payload,
            });
            match m.event.kind {
                SourceEventKind::Snapshot => {
                    let snap = DeckSnapshot {
                        snapshot_id: format!("snap_{}", uuid::Uuid::now_v7().simple()),
                        deck_id: deck_id.clone(),
                        script_rev: rec.active_rev.unwrap_or(0),
                        run_epoch: rec.run_epoch,
                        seq,
                        data: enriched_data,
                        section: m.event.section.clone(),
                        created_at: now_str,
                    };
                    self.shared
                        .store
                        .save_snapshot(&snap)
                        .await
                        .map_err(|e| format!("{e:#}"))?;
                    snapshot_id = Some(snap.snapshot_id.clone());
                    frame_seq = Some(seq);
                    broadcast_snapshot = Some(snap);
                }
                SourceEventKind::Frame => {
                    let frame = LiveFrame {
                        deck_id: deck_id.clone(),
                        script_rev: rec.active_rev.unwrap_or(0),
                        run_epoch: rec.run_epoch,
                        seq,
                        data: enriched_data,
                        section: m.event.section.clone(),
                        emitted_at: now_str,
                    };
                    frame_seq = Some(seq);
                    broadcast_frame = Some(frame);
                }
                SourceEventKind::Heartbeat => {}
            }
        }

        let ack = IngestSourceAck {
            accepted: true,
            duplicate: false,
            status: IngestStatus::Accepted,
            deck_id: deck_id.clone(),
            source_id: source_id.clone(),
            source_epoch: m.event.source_epoch,
            seq: m.event.seq,
            home_engine_id: home_engine_id.clone(),
            home_epoch: rec.home_epoch,
            source_health: projected_health,
            replay: m.event.replay,
            snapshot_id,
            frame_seq,
            trigger_dispatched: dispatch.is_some(),
            trigger_dedup_key: dispatch.map(|d| d.dedup_key),
            error: None,
        };

        // 9. Atomically commit source cursor, health, and persistent dedup receipt.
        let (committed_ack, source_status) = self
            .shared
            .store
            .commit_source_ingest(&m.event, observed_at, received_at, ack)
            .await
            .map_err(|e| format!("{e:#}"))?;

        // 10. Update live_cache and fan out bounded per-Deck events.
        if let Some(snap) = broadcast_snapshot {
            if let Some(entry) = self.shared.live_cache.lock().get_mut(&deck_id) {
                entry.last_snapshot = Some(snap.clone());
                entry.status.last_ok_snapshot_id = Some(snap.snapshot_id.clone());
                entry.status.last_ok_at = Some(snap.created_at.clone());
            }
            self.shared
                .hub
                .broadcast(&deck_id, DeckRuntimeEvent::Snapshot { snapshot: snap });
        }
        if let Some(frame) = broadcast_frame {
            if let Some(entry) = self.shared.live_cache.lock().get_mut(&deck_id) {
                entry.live_frame = Some(frame.clone());
            }
            self.shared
                .hub
                .broadcast(&deck_id, DeckRuntimeEvent::LiveFrame { frame });
        }

        if let Ok(mesh_status) = self.shared.build_mesh_status(&deck_id).await {
            self.shared.update_cached_mesh(&deck_id, mesh_status);
        }
        self.shared.hub.broadcast(
            &deck_id,
            DeckRuntimeEvent::SourceStatus {
                deck_id: deck_id.clone(),
                home_engine_id,
                source: source_status,
            },
        );
        if let Ok((st, _, _)) = self.get_runtime_snapshot(&deck_id).await {
            self.shared
                .hub
                .broadcast(&deck_id, DeckRuntimeEvent::Status { status: st });
        }

        Ok(committed_ack)
    }
}

#[derive(Clone, Debug)]
pub struct SweepSourceLivenessMsg {
    pub deck_id: Option<String>,
    pub now: Option<DateTime<Utc>>,
}

impl Message<SweepSourceLivenessMsg> for DeckSupervisor {
    type Reply = Result<Vec<DeckSourceStatus>, String>;

    async fn handle(
        &mut self,
        m: SweepSourceLivenessMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let now = m.now.unwrap_or_else(Utc::now);
        let changed = self
            .shared
            .store
            .sweep_source_liveness(m.deck_id.as_deref(), now)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let mut touched_decks = HashSet::new();
        for src in &changed {
            touched_decks.insert(src.deck_id.clone());
            let home_engine_id = self
                .shared
                .resolve_deck_home(&src.deck_id)
                .await
                .map(|(_, h, _)| h)
                .unwrap_or_else(|_| self.shared.local_engine_id());
            self.shared.hub.broadcast(
                &src.deck_id,
                DeckRuntimeEvent::SourceStatus {
                    deck_id: src.deck_id.clone(),
                    home_engine_id,
                    source: src.clone(),
                },
            );
        }
        for did in touched_decks {
            if let Ok((st, _, _)) = self.get_runtime_snapshot(&did).await {
                self.shared
                    .hub
                    .broadcast(&did, DeckRuntimeEvent::Status { status: st });
            }
        }
        Ok(changed)
    }
}

/// Explicit owner-initiated home transfer (NEVER auto-failover).
///
/// Requires explicit `confirm_cold_start = true` and `verify_local_mcp_and_approvals = true`.
#[derive(Clone, Debug)]
pub struct MoveHomeMsg {
    pub deck_id: String,
    pub target_engine_id: String,
    pub confirm_cold_start: bool,
    pub verify_local_mcp_and_approvals: bool,
}

impl Message<MoveHomeMsg> for DeckSupervisor {
    type Reply = Result<DeckMoveHomeResult, String>;

    async fn handle(&mut self, m: MoveHomeMsg, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let doc = self.verify_deck_exists(&m.deck_id).await?;
        let target = validate_engine_id(&m.target_engine_id)?;
        if !m.confirm_cold_start {
            return Err(
                "move_home requires confirm_cold_start=true (Deck home transfer never migrates live Python heaps; the new home cold-starts)".into(),
            );
        }
        if !m.verify_local_mcp_and_approvals {
            return Err(
                "move_home requires verify_local_mcp_and_approvals=true (local MCP tools and approval policy must be verified before taking home ownership)".into(),
            );
        }

        // Stop any running local owner so the old home never continues executing after transfer.
        if let Some(tx) = self.owners.remove(&m.deck_id) {
            let _ = tx.send(OwnerCmd::Shutdown).await;
        }
        self.shared.cancel_token(&m.deck_id);
        self.shared.rotate_cancel_token(&m.deck_id);

        let (prev_home_opt, updated_rec) = self
            .shared
            .store
            .move_deck_home(&m.deck_id, &target)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let previous_home_engine_id =
            prev_home_opt.unwrap_or_else(|| self.shared.local_engine_id());

        // Trust grants are strictly machine-local and never replicate or transfer on `deck_move_home`.
        // Whenever home ownership changes (or moves away from this engine), revoke any local grant
        // and cancel in-flight tool calls so neither old nor new home inherits autonomous trust.
        if (previous_home_engine_id != target || target != self.shared.local_engine_id())
            && self
                .shared
                .store
                .is_trusted(&m.deck_id)
                .await
                .unwrap_or(false)
        {
            let _ = self
                .shared
                .store
                .set_trust(
                    &m.deck_id,
                    false,
                    "system:move_home",
                    Some(format!("home moved to {target}")),
                )
                .await;
        }
        let _ = self
            .shared
            .registry
            .ask(CancelCalls {
                session: updated_rec.session_id,
            })
            .await;
        if let Ok(Some(approval)) = ActorRef::<tools::Approval>::lookup(tools::APPROVAL_ACTOR) {
            let _ = approval
                .ask(tools::approval::ForgetSession(updated_rec.session_id))
                .await;
        }

        // Remove any local `.monty` dump so cold start is guaranteed.
        let _ = std::fs::remove_file(self.shared.store.monty_dump_path(updated_rec.session_id));

        // Re-seat local Deck session with forced approvals and verify local MCP/tool registry.
        let _ = self
            .configure_deck_session(&m.deck_id, updated_rec.session_id)
            .await?;
        let verified_tool_count = deck_tool_specs(&self.shared.registry, updated_rec.session_id)
            .await
            .len();

        // Best-effort sync of the underlying `DocKind::Deck` document home lease when mesh homes are active.
        let _ = self
            .shared
            .document
            .ask(document::hub::MoveHome {
                doc: DocId(m.deck_id.clone()),
                to: mesh::EngineId(target.clone()),
                checks: false,
            })
            .send()
            .await;

        let mesh_status = self.shared.build_mesh_status(&m.deck_id).await.ok();
        let trusted_after = self
            .shared
            .store
            .is_trusted(&m.deck_id)
            .await
            .unwrap_or(false);
        if let Some(entry) = self.shared.live_cache.lock().get_mut(&m.deck_id) {
            entry.live_frame = None;
            entry.status.state = RuntimeState::Stopped;
            entry.status.checkout_alive = false;
            entry.status.run_epoch = updated_rec.run_epoch;
            entry.status.trusted = trusted_after;
            if let Some(ref ms) = mesh_status {
                entry.status.mesh = Some(ms.clone());
            }
        }
        if let Ok((st, _, _)) = self.get_runtime_snapshot(&m.deck_id).await {
            self.shared
                .hub
                .broadcast(&m.deck_id, DeckRuntimeEvent::Status { status: st });
        }
        self.publish_changed(&m.deck_id, doc.title, false).await;

        Ok(DeckMoveHomeResult {
            deck_id: m.deck_id,
            previous_home_engine_id,
            home_engine_id: target,
            home_epoch: updated_rec.home_epoch,
            run_epoch: updated_rec.run_epoch,
            cold_started: true,
            local_mcp_verified: true,
            verified_tool_count,
            requires_owner_start: true,
        })
    }
}

/// Bus subscriber forwarding `ApprovalRequested`, `ApprovalResolved`, and `DocumentChanged`
/// (Deck deletion) to [`SharedDeckState`] and [`DeckSupervisor`].
pub struct DeckApprovalWatcher {
    shared: SharedDeckState,
    supervisor: Option<ActorRef<DeckSupervisor>>,
}

impl DeckApprovalWatcher {
    pub fn new(shared: SharedDeckState) -> Self {
        Self {
            shared,
            supervisor: None,
        }
    }

    pub fn with_supervisor(shared: SharedDeckState, supervisor: ActorRef<DeckSupervisor>) -> Self {
        Self {
            shared,
            supervisor: Some(supervisor),
        }
    }
}

impl kameo::Actor for DeckApprovalWatcher {
    type Args = Self;
    type Error = anyhow::Error;

    async fn on_start(args: Self::Args, _actor_ref: ActorRef<Self>) -> Result<Self, Self::Error> {
        Ok(args)
    }
}

impl Message<ApprovalRequested> for DeckApprovalWatcher {
    type Reply = ();

    async fn handle(
        &mut self,
        ev: ApprovalRequested,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.shared.on_approval_requested(&ev);
    }
}

impl Message<ApprovalResolved> for DeckApprovalWatcher {
    type Reply = ();

    async fn handle(
        &mut self,
        ev: ApprovalResolved,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.shared.on_approval_resolved(&ev);
    }
}

impl Message<DocumentChanged> for DeckApprovalWatcher {
    type Reply = ();

    async fn handle(
        &mut self,
        ev: DocumentChanged,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if ev.kind == DocKind::Deck && ev.deleted {
            let deck_id = ev.doc.as_str().to_owned();
            // Immediately tombstone so any in-flight turn is fenced out even before supervisor runs.
            self.shared.mark_deleted(&deck_id);
            if let Some(ref sup) = self.supervisor {
                let _ = sup
                    .tell(DeckDeletedMsg {
                        deck_id,
                        title: ev.title,
                    })
                    .send()
                    .await;
            }
        }
    }
}

impl Message<::mesh::MeshEvent> for DeckApprovalWatcher {
    type Reply = ();

    async fn handle(
        &mut self,
        ev: ::mesh::MeshEvent,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if let ::mesh::MeshEvent::Lease(lease) = ev {
            let local = self.shared.local_engine_id();
            let is_hub = lease
                .holder
                .as_ref()
                .is_some_and(|holder| holder.0 == local);
            if is_hub && let Some(ref sup) = self.supervisor {
                let sup = sup.clone();
                let shutdown = self.shared.runtime.shutdown.clone();
                tokio::spawn(async move {
                    // Yield briefly so DocumentActor processes the same MeshEvent::Lease
                    // and runs sync_hub() before pending deck recovery runs.
                    tokio::select! {
                        _ = shutdown.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                    }
                    let _ = sup.ask(RecoverPendingDecksMsg).send().await;
                });
            }
        }
    }
}

/// Helper to surface the head pending approval ID cleanly in tests and diagnostics.
pub fn pending_approval_id(shared: &SharedDeckState, deck_id: &str) -> Option<ApprovalId> {
    shared.head_pending_approval(deck_id).map(|p| p.approval_id)
}
