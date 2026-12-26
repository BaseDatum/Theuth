//! JSON-RPC API and bounded per-Deck subscription for Decks (design doc 229).

#![allow(clippy::too_many_arguments)]

use std::sync::Arc;

use agent::rpc_forward as forward;
use document::Principal;
use document::deck::{DeckDocError, DeckSection, SectionKind, SectionRevision};
use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, SubscriptionResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::server::{PendingSubscriptionSink, SubscriptionMessage};
use jsonrpsee::types::ErrorObjectOwned;
use kameo::actor::ActorRef;
use rpc_core::{NOT_RUNNING, Server, UNAUTHORIZED, failed, lookup, owner};
use runtime::SessionId;
use serde_json::Value;

use crate::frontpage::{FrontpageGetResult, FrontpageSearchQuery, FrontpageSearchResult};
use crate::hub::DeckHub;
use crate::mesh::{
    DeckMeshStatus, DeckMoveHomeResult, DeckSourceEvent, DeckSourceStatus, IngestSourceAck,
};
use crate::model::{
    DeckDetail, DeckInvokeLimits, DeckRuntimeEvent, DeckRuntimeStatus, DeckSnapshot, DeckSummary,
    DeckTrustState, DeclaredAction, InteractResponse, RuntimeControlOp, RuntimeSummary,
    ScriptCheckResult, ScriptMode, ScriptRevision, TriggerSpec,
};
use crate::owner::{
    ApproveScriptMsg, ArchivedPurgeMsg, CreateDeckMsg, DECKS_ACTOR, DeckSupervisor,
    FocusSectionMsg, FrontpageGetMsg, FrontpageSearchMsg, GetDeck, GetLocalEngineIdMsg,
    GetMeshStatusMsg, GetSnapshotMsg, IngestSourceEventMsg, InteractMsg, ListDecks,
    ListSnapshotsMsg, MoveHomeMsg, PinSetMsg, ProposeScriptMsg, ReadScriptMsg,
    ReapplyTemplateScriptMsg, RegisterSourceMsg, RejectScriptMsg, RuntimeControlMsg,
    ScheduleSetMsg, ScriptCheckMsg, SectionAddMsg, SectionArchiveMsg, SectionDeleteMsg,
    SectionHistoryMsg, SectionMoveMsg, SectionPatchMsg, SetDeckTrustMsg, SetLimitsMsg,
    SubscribeDeckMsg, UNAUTHORIZED_INTERACT_ERR, UnregisterSourceMsg,
};
use crate::render::{DeckRenderAnswer, DeckRenderId};

fn decks_actor() -> RpcResult<ActorRef<DeckSupervisor>> {
    lookup::<DeckSupervisor>(DECKS_ACTOR).map_err(|e| match e.code() {
        NOT_RUNNING => ErrorObjectOwned::owned(NOT_RUNNING, "decks are disabled", None::<()>),
        _ => e,
    })
}

/// 229 B1: Owner-only RPC gate. Requires an authenticated owner peer (rejects missing peer,
/// share guest peers via `rpc_core::owner`, and closed peers).
pub(crate) fn owner_only(ext: &Extensions) -> RpcResult<(String, Principal)> {
    let p = owner(ext)?;
    if p.is_closed() {
        return Err(ErrorObjectOwned::owned(
            UNAUTHORIZED,
            "owner connection is closed",
            None::<()>,
        ));
    }
    let caller_id = format!("owner:{}", p.id());
    Ok((
        caller_id,
        Principal::Owner {
            device: Some(p.id()),
        },
    ))
}

/// 229 B1: Human-press gate (equivalent to `plugins::HumanPress`) for security-sensitive
/// Deck operations (`deck_script_approve`, `deck_script_reject`, `deck_runtime_control`,
/// mutating `deck_interact` actions, `deck_trust_set`, `deck_source_register`,
/// `deck_source_unregister`, and `deck_move_home`).
/// Rejects missing peer, share guests, engine-internal peers, closed peers, and `Forwarded` calls.
pub(crate) fn human_press(ext: &Extensions) -> RpcResult<(String, Principal)> {
    let p = owner(ext)?;
    if p.is_internal() || p.is_closed() || ext.get::<agent::rpc_forward::Forwarded>().is_some() {
        return Err(ErrorObjectOwned::owned(
            UNAUTHORIZED,
            "human owner press required: guest, internal, closed, or forwarded calls are forbidden",
            None::<()>,
        ));
    }
    let caller_id = format!("owner:{}", p.id());
    Ok((
        caller_id,
        Principal::Owner {
            device: Some(p.id()),
        },
    ))
}

/// Resolve the authenticated source engine identity strictly from the transport layer:
/// - Paired mesh peer calls over `theuth/rpc/1` carry `agent::rpc_forward::Forwarded(PeerId)`,
///   authenticated by the peer's iroh Ed25519 identity.
/// - Local authenticated owner calls bind to this engine's own `local_engine_id`.
///
/// Source engine identity is NEVER trusted from untrusted JSON-RPC arguments.
pub(crate) async fn authenticated_source_engine(
    ext: &Extensions,
    actor: &ActorRef<DeckSupervisor>,
) -> RpcResult<String> {
    let _ = owner_only(ext)?;
    if let Some(agent::rpc_forward::Forwarded(peer)) = ext.get::<agent::rpc_forward::Forwarded>() {
        return Ok(peer.0.clone());
    }
    actor
        .ask(GetLocalEngineIdMsg)
        .send()
        .await
        .map_err(|e| failed(e.to_string()))
}

fn map_doc_err(e: DeckDocError) -> ErrorObjectOwned {
    match e {
        DeckDocError::Conflict(c) => ErrorObjectOwned::owned(
            -32010,
            format!(
                "section_conflict: section {} is at rev {} (expected {})",
                c.section_id, c.actual_rev, c.expected_rev
            ),
            Some(c),
        ),
        other => failed(other.to_string()),
    }
}

fn map_send_err<M>(e: kameo::error::SendError<M, String>) -> ErrorObjectOwned {
    match e {
        kameo::error::SendError::HandlerError(msg) => {
            if msg == UNAUTHORIZED_INTERACT_ERR || msg.starts_with("unauthorized:") {
                ErrorObjectOwned::owned(UNAUTHORIZED, msg, None::<()>)
            } else {
                failed(msg)
            }
        }
        other => failed(other.to_string()),
    }
}

fn map_ingest_send_err<M>(e: kameo::error::SendError<M, String>) -> ErrorObjectOwned {
    match e {
        kameo::error::SendError::HandlerError(msg) if msg.starts_with("unauthorized_source:") => {
            ErrorObjectOwned::owned(UNAUTHORIZED, msg, None::<()>)
        }
        kameo::error::SendError::HandlerError(msg) => failed(msg),
        other => failed(other.to_string()),
    }
}

fn map_doc_send_err<M>(e: kameo::error::SendError<M, DeckDocError>) -> ErrorObjectOwned {
    match e {
        kameo::error::SendError::HandlerError(doc_err) => map_doc_err(doc_err),
        other => failed(other.to_string()),
    }
}

pub(crate) fn resolve_data_key_patch(
    data_key: Option<String>,
    clear_data_key: Option<bool>,
) -> Result<Option<Option<String>>, String> {
    if clear_data_key == Some(true) {
        if data_key.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            return Err("cannot set data_key and clear_data_key=true simultaneously".into());
        }
        return Ok(Some(None));
    }
    Ok(data_key.map(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    }))
}

pub(crate) fn resolve_height_patch(
    height: Option<u32>,
    clear_height: Option<bool>,
) -> Result<Option<Option<u32>>, String> {
    if clear_height == Some(true) {
        if height.is_some() {
            return Err("cannot set height and clear_height=true simultaneously".into());
        }
        return Ok(Some(None));
    }
    Ok(height.map(Some))
}

struct UnsubGuard {
    hub: Arc<DeckHub>,
    deck_id: String,
    sub_id: u64,
}

impl Drop for UnsubGuard {
    fn drop(&mut self) {
        self.hub.unsubscribe(&self.deck_id, self.sub_id);
    }
}

/// Decks RPC methods owned by the `decks` plugin.
#[rpc_core_macros::rpc_descriptors(owner = "decks", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait DecksApi {
    /// List collaborative Decks with runtime health and revision summary.
    #[method(name = "deck_list", with_extensions)]
    async fn deck_list(&self, limit: Option<u32>) -> RpcResult<Vec<DeckSummary>>;

    /// Create a new collaborative Deck (or a built-in template such as `"front-page"` or `"network"`, or Workspace Pulse when `example` is true).
    #[method(name = "deck_create", with_extensions)]
    async fn deck_create(
        &self,
        title: Option<String>,
        description: Option<String>,
        example: Option<bool>,
        project: Option<String>,
        template: Option<String>,
    ) -> RpcResult<DeckDetail>;

    /// Load a Deck's collaborative sections, runtime status, active/pending script revisions, and latest snapshot/frame.
    #[method(name = "deck_get", with_extensions)]
    async fn deck_get(&self, deck_id: String) -> RpcResult<DeckDetail>;

    /// Add a new stable-ID section (`json_render`, `note`, `html`, or `openui` [64 KiB cap]) to a Deck.
    #[method(name = "deck_section_add", with_extensions)]
    #[allow(clippy::too_many_arguments)]
    async fn deck_section_add(
        &self,
        deck_id: String,
        kind: SectionKind,
        title: String,
        content: String,
        col_span: Option<u32>,
        data_key: Option<String>,
        index: Option<usize>,
        height: Option<u32>,
    ) -> RpcResult<DeckSection>;

    /// Patch one section in-place with optional optimistic CAS (`expected_rev`).
    /// Leave `data_key` omitted/`null` (with `clear_data_key` omitted/`false`) to keep unchanged;
    /// pass `clear_data_key: true` (or `data_key: ""`) to clear `data_key`, or a non-empty string to set it.
    /// Pass `height` (`80..=2000` px) to set height cap, or `clear_height: true` to clear it.
    #[method(name = "deck_section_patch", with_extensions)]
    #[allow(clippy::too_many_arguments)]
    async fn deck_section_patch(
        &self,
        deck_id: String,
        section_id: String,
        expected_rev: Option<u64>,
        title: Option<String>,
        content: Option<String>,
        col_span: Option<u32>,
        data_key: Option<String>,
        summary: Option<String>,
        clear_data_key: Option<bool>,
        height: Option<u32>,
        clear_height: Option<bool>,
    ) -> RpcResult<DeckSection>;

    /// Move a section to a new display index using fractional rank ordering.
    #[method(name = "deck_section_move", with_extensions)]
    async fn deck_section_move(
        &self,
        deck_id: String,
        section_id: String,
        to_index: usize,
    ) -> RpcResult<Vec<String>>;

    /// Archive or unarchive a section (preserving revision history).
    #[method(name = "deck_section_archive", with_extensions)]
    async fn deck_section_archive(
        &self,
        deck_id: String,
        section_id: String,
        archived: bool,
        expected_rev: Option<u64>,
    ) -> RpcResult<DeckSection>;

    /// Permanently delete an already-archived section (refuses active sections).
    #[method(name = "deck_section_delete", with_extensions)]
    async fn deck_section_delete(&self, deck_id: String, section_id: String) -> RpcResult<String>;

    /// Permanently delete all archived sections in a Deck.
    #[method(name = "deck_archived_purge", with_extensions)]
    async fn deck_archived_purge(&self, deck_id: String) -> RpcResult<Vec<String>>;

    /// Read per-section revision history and attribution.
    #[method(name = "deck_section_history", with_extensions)]
    async fn deck_section_history(
        &self,
        deck_id: String,
        section_id: String,
    ) -> RpcResult<Vec<SectionRevision>>;

    /// Set or clear collaborative focus presence on a Deck section.
    #[method(name = "deck_focus", with_extensions)]
    async fn deck_focus(&self, deck_id: String, section_id: Option<String>) -> RpcResult<()>;

    /// Propose a new Monty script revision (enters `pending_review` by default, or auto-approves
    /// and logs an audit entry when this Deck holds a machine-local owner trust grant).
    #[method(name = "deck_script_propose", with_extensions)]
    #[allow(clippy::too_many_arguments)]
    async fn deck_script_propose(
        &self,
        deck_id: String,
        code: String,
        declared_actions: Vec<DeclaredAction>,
        mode: ScriptMode,
        interval_secs: Option<u64>,
        schedule_cron: Option<String>,
        change_summary: Option<String>,
        triggers: Option<Vec<TriggerSpec>>,
    ) -> RpcResult<ScriptRevision>;

    /// Re-propose a built-in template script (e.g. `"front-page"`) for an existing Deck,
    /// preserving its sections while restoring the template's declared actions, mode, interval,
    /// and default daily invoke limits.
    #[method(name = "deck_script_reapply_template", with_extensions)]
    async fn deck_script_reapply_template(
        &self,
        deck_id: String,
        template: Option<String>,
    ) -> RpcResult<ScriptRevision>;

    /// Owner approval gate: approve a `pending_review` script revision matching `expected_digest`
    /// (`revision_sha256`). Does NOT auto-enable recurring schedule/stream; explicit owner Start does.
    #[method(name = "deck_script_approve", with_extensions)]
    async fn deck_script_approve(
        &self,
        deck_id: String,
        rev: u64,
        expected_digest: String,
    ) -> RpcResult<ScriptRevision>;

    /// Reject a `pending_review` script revision (human owner press only).
    #[method(name = "deck_script_reject", with_extensions)]
    async fn deck_script_reject(
        &self,
        deck_id: String,
        rev: u64,
        reason: Option<String>,
    ) -> RpcResult<ScriptRevision>;

    /// Read a Deck's script revision (specific `rev`, or pending/active/latest if omitted).
    #[method(name = "deck_script_read", with_extensions)]
    async fn deck_script_read(
        &self,
        deck_id: String,
        rev: Option<u64>,
    ) -> RpcResult<Option<ScriptRevision>>;

    /// Dry-run check candidate Monty script code: runs identical type check + one collection step
    /// with stubbed model calls (no billed invoke calls), writes nothing, and returns `{ok, type_errors, exception, frame, bind_report}`.
    #[method(name = "deck_script_check", with_extensions)]
    async fn deck_script_check(
        &self,
        deck_id: String,
        code: String,
    ) -> RpcResult<ScriptCheckResult>;

    /// Control a Deck's single runtime owner (`start`, `pause`, `resume`, `stop`, `run_once`).
    #[method(name = "deck_runtime_control", with_extensions)]
    async fn deck_runtime_control(
        &self,
        deck_id: String,
        op: RuntimeControlOp,
    ) -> RpcResult<DeckRuntimeStatus>;

    /// Owner-only cadence update for an approved Deck script without re-review
    /// (`interval_secs` bounded to 5s..=24h; optional 5-field `cron`).
    #[method(name = "deck_schedule_set", with_extensions)]
    async fn deck_schedule_set(
        &self,
        deck_id: String,
        interval_secs: Option<u64>,
        cron: Option<String>,
    ) -> RpcResult<RuntimeSummary>;

    /// Owner-only update of host-enforced daily `invoke` spend limits without re-review (249 §6.2).
    #[method(name = "deck_limits_set", with_extensions)]
    async fn deck_limits_set(
        &self,
        deck_id: String,
        invoke_usd_per_day: Option<f64>,
        invoke_calls_per_day: Option<u32>,
    ) -> RpcResult<DeckInvokeLimits>;

    /// Search across readable front-page decks (editions, stories, items; 249 §9.6).
    #[method(name = "frontpage.search", with_extensions)]
    async fn frontpage_search(
        &self,
        query: Option<String>,
        deck: Option<String>,
        kind: Option<String>,
        feed: Option<String>,
        since: Option<String>,
        until: Option<String>,
        cited: Option<bool>,
        limit: Option<usize>,
    ) -> RpcResult<FrontpageSearchResult>;

    /// Resolve one front-page edition, story, or item by link, attachment id, or bare id (249 §9.5, §9.6).
    #[method(name = "frontpage.get", with_extensions)]
    async fn frontpage_get(&self, ref_link: String) -> RpcResult<FrontpageGetResult>;

    /// Owner-only sidebar pin update: pin or unpin a Deck in the left sidebar with an optional
    /// Lucide icon key, accent colour, label override, and sort order.
    #[method(name = "deck_pin_set", with_extensions)]
    async fn deck_pin_set(
        &self,
        deck_id: String,
        pinned: bool,
        icon: Option<String>,
        color: Option<String>,
        label: Option<String>,
        order: Option<i64>,
    ) -> RpcResult<DeckSummary>;

    /// Enable or revoke permanent machine-local autonomous execution trust for a Deck
    /// (strictly human owner press only; never replicates or transfers across mesh homes).
    #[method(name = "deck_trust_set", with_extensions)]
    async fn deck_trust_set(
        &self,
        deck_id: String,
        trusted: bool,
        reason: Option<String>,
    ) -> RpcResult<DeckTrustState>;

    /// Invoke a declared interactive action on the Deck's live Monty checkout (returns private result to caller).
    /// Mutating declared actions (`mutates_state: true`) require a live human owner press on the RPC path.
    #[method(name = "deck_interact", with_extensions)]
    async fn deck_interact(
        &self,
        deck_id: String,
        action: String,
        args: Value,
        request_id: String,
        expected_rev: Option<u64>,
        timeout_ms: Option<u64>,
    ) -> RpcResult<InteractResponse>;

    /// List recent durable snapshots persisted for a Deck.
    #[method(name = "deck_snapshots", with_extensions)]
    async fn deck_snapshots(
        &self,
        deck_id: String,
        limit: Option<u32>,
    ) -> RpcResult<Vec<DeckSnapshot>>;

    /// Fetch one pinned durable snapshot by ID (used by whiteboard cards with a pinned snapshot).
    #[method(name = "deck_snapshot_get", with_extensions)]
    async fn deck_snapshot_get(
        &self,
        deck_id: String,
        snapshot_id: String,
    ) -> RpcResult<Option<DeckSnapshot>>;

    /// Read a Deck's authoritative home engine and registered mesh sources' live/stale/offline/replay state.
    #[method(name = "deck_mesh_status", with_extensions)]
    async fn deck_mesh_status(&self, deck_id: String) -> RpcResult<DeckMeshStatus>;

    /// Register or update a Deck source binding a typed `source_id` to an authenticated mesh `engine_id` (home engine, human press only).
    #[method(name = "deck_source_register", with_extensions)]
    async fn deck_source_register(
        &self,
        deck_id: String,
        source_id: String,
        engine_id: String,
        label: Option<String>,
        heartbeat_secs: Option<u64>,
        stale_after_secs: Option<u64>,
        offline_after_secs: Option<u64>,
    ) -> RpcResult<DeckSourceStatus>;

    /// Unregister a Deck source and clear its home dedup/runtime state (home engine, human press only).
    #[method(name = "deck_source_unregister", with_extensions)]
    async fn deck_source_unregister(&self, deck_id: String, source_id: String) -> RpcResult<()>;

    /// Home ingest endpoint for redacted source node envelopes.
    /// Source identity is bound strictly to the authenticated transport peer (`Forwarded(PeerId)` or local engine).
    /// Provides persistent deduplicated dispatch (NOT distributed exactly-once execution).
    #[method(name = "deck_source_ingest", with_extensions)]
    async fn deck_source_ingest(&self, event: DeckSourceEvent) -> RpcResult<IngestSourceAck>;

    /// Explicitly move a Deck's authoritative home engine (no automatic failover).
    /// Requires `confirm_cold_start = true` and `verify_local_mcp_and_approvals = true`.
    #[method(name = "deck_move_home", with_extensions)]
    async fn deck_move_home(
        &self,
        deck_id: String,
        target_engine_id: String,
        confirm_cold_start: bool,
        verify_local_mcp_and_approvals: bool,
    ) -> RpcResult<DeckMoveHomeResult>;

    /// A client's answer to a `DeckRenderRequested` event (`Started` extends the deadline; the
    /// first `Done` or `Failed` resolves it). Returns `true` if the request was still pending.
    /// With `session` (from the request), an answer for another engine's request is forwarded to
    /// that session's owner.
    #[method(name = "answer_deck_render", with_extensions)]
    async fn answer_deck_render(
        &self,
        id: DeckRenderId,
        answer: DeckRenderAnswer,
        session: Option<SessionId>,
    ) -> RpcResult<bool>;

    /// Subscribe to bounded, coalesced per-Deck runtime events (sync, live frames, durable snapshots, status, source status, approvals).
    #[subscription(
        name = "deck_subscribe",
        unsubscribe = "deck_unsubscribe",
        item = DeckRuntimeEvent,
        with_extensions
    )]
    async fn deck_subscribe(&self, deck_id: String) -> SubscriptionResult;
}

#[async_trait]
impl DecksApiServer for Server {
    async fn deck_list(&self, ext: &Extensions, limit: Option<u32>) -> RpcResult<Vec<DeckSummary>> {
        let _ = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(ListDecks { limit })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_create(
        &self,
        ext: &Extensions,
        title: Option<String>,
        description: Option<String>,
        example: Option<bool>,
        project: Option<String>,
        template: Option<String>,
    ) -> RpcResult<DeckDetail> {
        let (_, by) = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(CreateDeckMsg {
                title,
                description,
                example: example.unwrap_or(false),
                template,
                project,
                by,
            })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_get(&self, ext: &Extensions, deck_id: String) -> RpcResult<DeckDetail> {
        let (_, by) = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(GetDeck { deck_id, by })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_section_add(
        &self,
        ext: &Extensions,
        deck_id: String,
        kind: SectionKind,
        title: String,
        content: String,
        col_span: Option<u32>,
        data_key: Option<String>,
        index: Option<usize>,
        height: Option<u32>,
    ) -> RpcResult<DeckSection> {
        let (_, by) = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(SectionAddMsg {
                deck_id,
                kind,
                title,
                content,
                col_span,
                height,
                data_key,
                index,
                by,
            })
            .send()
            .await
            .map_err(map_doc_send_err)
    }

    async fn deck_section_patch(
        &self,
        ext: &Extensions,
        deck_id: String,
        section_id: String,
        expected_rev: Option<u64>,
        title: Option<String>,
        content: Option<String>,
        col_span: Option<u32>,
        data_key: Option<String>,
        summary: Option<String>,
        clear_data_key: Option<bool>,
        height: Option<u32>,
        clear_height: Option<bool>,
    ) -> RpcResult<DeckSection> {
        let (_, by) = owner_only(ext)?;
        let resolved_data_key = resolve_data_key_patch(data_key, clear_data_key).map_err(failed)?;
        let resolved_height = resolve_height_patch(height, clear_height).map_err(failed)?;
        let actor = decks_actor()?;
        actor
            .ask(SectionPatchMsg {
                deck_id,
                section_id,
                expected_rev,
                title,
                content,
                col_span,
                height: resolved_height,
                data_key: resolved_data_key,
                summary,
                by,
            })
            .send()
            .await
            .map_err(map_doc_send_err)
    }

    async fn deck_section_move(
        &self,
        ext: &Extensions,
        deck_id: String,
        section_id: String,
        to_index: usize,
    ) -> RpcResult<Vec<String>> {
        let (_, by) = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(SectionMoveMsg {
                deck_id,
                section_id,
                to_index,
                by,
            })
            .send()
            .await
            .map_err(map_doc_send_err)
    }

    async fn deck_section_archive(
        &self,
        ext: &Extensions,
        deck_id: String,
        section_id: String,
        archived: bool,
        expected_rev: Option<u64>,
    ) -> RpcResult<DeckSection> {
        let (_, by) = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(SectionArchiveMsg {
                deck_id,
                section_id,
                archived,
                expected_rev,
                by,
            })
            .send()
            .await
            .map_err(map_doc_send_err)
    }

    async fn deck_section_delete(
        &self,
        ext: &Extensions,
        deck_id: String,
        section_id: String,
    ) -> RpcResult<String> {
        let (_, by) = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(SectionDeleteMsg {
                deck_id,
                section_id,
                by,
            })
            .send()
            .await
            .map_err(map_doc_send_err)
    }

    async fn deck_archived_purge(
        &self,
        ext: &Extensions,
        deck_id: String,
    ) -> RpcResult<Vec<String>> {
        let (_, by) = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(ArchivedPurgeMsg { deck_id, by })
            .send()
            .await
            .map_err(map_doc_send_err)
    }

    async fn deck_section_history(
        &self,
        ext: &Extensions,
        deck_id: String,
        section_id: String,
    ) -> RpcResult<Vec<SectionRevision>> {
        let (_, by) = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(SectionHistoryMsg {
                deck_id,
                section_id,
                by,
            })
            .send()
            .await
            .map_err(map_doc_send_err)
    }

    async fn deck_focus(
        &self,
        ext: &Extensions,
        deck_id: String,
        section_id: Option<String>,
    ) -> RpcResult<()> {
        let (_, by) = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(FocusSectionMsg {
                deck_id,
                section_id,
                by,
            })
            .send()
            .await
            .map_err(map_doc_send_err)
    }

    async fn deck_script_propose(
        &self,
        ext: &Extensions,
        deck_id: String,
        code: String,
        declared_actions: Vec<DeclaredAction>,
        mode: ScriptMode,
        interval_secs: Option<u64>,
        schedule_cron: Option<String>,
        change_summary: Option<String>,
        triggers: Option<Vec<TriggerSpec>>,
    ) -> RpcResult<ScriptRevision> {
        let (caller_id, _) = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(ProposeScriptMsg {
                deck_id,
                code,
                declared_actions,
                triggers: triggers.unwrap_or_default(),
                mode,
                interval_secs,
                schedule_cron,
                proposed_by: caller_id,
                change_summary: change_summary.unwrap_or_else(|| "proposed script revision".into()),
            })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_script_reapply_template(
        &self,
        ext: &Extensions,
        deck_id: String,
        template: Option<String>,
    ) -> RpcResult<ScriptRevision> {
        let (caller_id, _) = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(ReapplyTemplateScriptMsg {
                deck_id,
                template: template.unwrap_or_else(|| {
                    crate::frontpage_template::FRONT_PAGE_TEMPLATE_ID.to_owned()
                }),
                proposed_by: caller_id,
            })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_script_approve(
        &self,
        ext: &Extensions,
        deck_id: String,
        rev: u64,
        expected_digest: String,
    ) -> RpcResult<ScriptRevision> {
        let (caller_id, _) = human_press(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(ApproveScriptMsg {
                deck_id,
                rev,
                expected_digest,
                approved_by: caller_id,
            })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_script_reject(
        &self,
        ext: &Extensions,
        deck_id: String,
        rev: u64,
        reason: Option<String>,
    ) -> RpcResult<ScriptRevision> {
        let _ = human_press(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(RejectScriptMsg {
                deck_id,
                rev,
                reason,
            })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_script_read(
        &self,
        ext: &Extensions,
        deck_id: String,
        rev: Option<u64>,
    ) -> RpcResult<Option<ScriptRevision>> {
        let _ = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(ReadScriptMsg { deck_id, rev })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_script_check(
        &self,
        ext: &Extensions,
        deck_id: String,
        code: String,
    ) -> RpcResult<ScriptCheckResult> {
        let (_, by) = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(ScriptCheckMsg { deck_id, code, by })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_runtime_control(
        &self,
        ext: &Extensions,
        deck_id: String,
        op: RuntimeControlOp,
    ) -> RpcResult<DeckRuntimeStatus> {
        let _ = human_press(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(RuntimeControlMsg { deck_id, op })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_schedule_set(
        &self,
        ext: &Extensions,
        deck_id: String,
        interval_secs: Option<u64>,
        cron: Option<String>,
    ) -> RpcResult<RuntimeSummary> {
        let _ = human_press(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(ScheduleSetMsg {
                deck_id,
                interval_secs,
                cron,
            })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_limits_set(
        &self,
        ext: &Extensions,
        deck_id: String,
        invoke_usd_per_day: Option<f64>,
        invoke_calls_per_day: Option<u32>,
    ) -> RpcResult<DeckInvokeLimits> {
        let _ = human_press(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(SetLimitsMsg {
                deck_id,
                invoke_usd_per_day,
                invoke_calls_per_day,
            })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn frontpage_search(
        &self,
        ext: &Extensions,
        query: Option<String>,
        deck: Option<String>,
        kind: Option<String>,
        feed: Option<String>,
        since: Option<String>,
        until: Option<String>,
        cited: Option<bool>,
        limit: Option<usize>,
    ) -> RpcResult<FrontpageSearchResult> {
        let _ = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(FrontpageSearchMsg {
                query: FrontpageSearchQuery {
                    query,
                    deck,
                    kind,
                    feed,
                    since,
                    until,
                    cited,
                    limit,
                },
            })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn frontpage_get(
        &self,
        ext: &Extensions,
        ref_link: String,
    ) -> RpcResult<FrontpageGetResult> {
        let _ = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(FrontpageGetMsg { raw_ref: ref_link })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_pin_set(
        &self,
        ext: &Extensions,
        deck_id: String,
        pinned: bool,
        icon: Option<String>,
        color: Option<String>,
        label: Option<String>,
        order: Option<i64>,
    ) -> RpcResult<DeckSummary> {
        let _ = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(PinSetMsg {
                deck_id,
                pinned,
                icon,
                color,
                label,
                order,
            })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_trust_set(
        &self,
        ext: &Extensions,
        deck_id: String,
        trusted: bool,
        reason: Option<String>,
    ) -> RpcResult<DeckTrustState> {
        let (caller_id, _) = human_press(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(SetDeckTrustMsg {
                deck_id,
                trusted,
                actor: caller_id,
                reason,
            })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_interact(
        &self,
        ext: &Extensions,
        deck_id: String,
        action: String,
        args: Value,
        request_id: String,
        expected_rev: Option<u64>,
        timeout_ms: Option<u64>,
    ) -> RpcResult<InteractResponse> {
        let (caller_id, _) = owner_only(ext)?;
        let allow_mutating = human_press(ext).is_ok();
        let actor = decks_actor()?;
        actor
            .ask(InteractMsg {
                deck_id,
                request_id,
                caller_id,
                action,
                args,
                expected_rev,
                timeout_ms,
                allow_mutating,
            })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_snapshots(
        &self,
        ext: &Extensions,
        deck_id: String,
        limit: Option<u32>,
    ) -> RpcResult<Vec<DeckSnapshot>> {
        let _ = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(ListSnapshotsMsg { deck_id, limit })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_snapshot_get(
        &self,
        ext: &Extensions,
        deck_id: String,
        snapshot_id: String,
    ) -> RpcResult<Option<DeckSnapshot>> {
        let _ = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(GetSnapshotMsg {
                deck_id,
                snapshot_id,
            })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_mesh_status(
        &self,
        ext: &Extensions,
        deck_id: String,
    ) -> RpcResult<DeckMeshStatus> {
        let _ = owner_only(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(GetMeshStatusMsg { deck_id })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_source_register(
        &self,
        ext: &Extensions,
        deck_id: String,
        source_id: String,
        engine_id: String,
        label: Option<String>,
        heartbeat_secs: Option<u64>,
        stale_after_secs: Option<u64>,
        offline_after_secs: Option<u64>,
    ) -> RpcResult<DeckSourceStatus> {
        let _ = human_press(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(RegisterSourceMsg {
                deck_id,
                source_id,
                engine_id,
                label,
                heartbeat_secs,
                stale_after_secs,
                offline_after_secs,
            })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_source_unregister(
        &self,
        ext: &Extensions,
        deck_id: String,
        source_id: String,
    ) -> RpcResult<()> {
        let _ = human_press(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(UnregisterSourceMsg { deck_id, source_id })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn deck_source_ingest(
        &self,
        ext: &Extensions,
        event: DeckSourceEvent,
    ) -> RpcResult<IngestSourceAck> {
        let actor = decks_actor()?;
        let authenticated_engine_id = authenticated_source_engine(ext, &actor).await?;
        actor
            .ask(IngestSourceEventMsg {
                authenticated_engine_id,
                event,
                received_at_override: None,
            })
            .send()
            .await
            .map_err(map_ingest_send_err)
    }

    async fn deck_move_home(
        &self,
        ext: &Extensions,
        deck_id: String,
        target_engine_id: String,
        confirm_cold_start: bool,
        verify_local_mcp_and_approvals: bool,
    ) -> RpcResult<DeckMoveHomeResult> {
        let _ = human_press(ext)?;
        let actor = decks_actor()?;
        actor
            .ask(MoveHomeMsg {
                deck_id,
                target_engine_id,
                confirm_cold_start,
                verify_local_mcp_and_approvals,
            })
            .send()
            .await
            .map_err(map_send_err)
    }

    async fn answer_deck_render(
        &self,
        ext: &Extensions,
        id: DeckRenderId,
        answer: DeckRenderAnswer,
        session: Option<SessionId>,
    ) -> RpcResult<bool> {
        let _ = owner_only(ext)?;
        if !crate::render::pending_here(id)
            && let Some(session) = session
            && let Some(r) = forward::route(
                ext,
                session,
                "answer_deck_render",
                (id, &answer, Some(session)),
            )
            .await?
        {
            return Ok(r);
        }
        Ok(crate::render::answer(id, answer))
    }

    async fn deck_subscribe(
        &self,
        pending: PendingSubscriptionSink,
        ext: &Extensions,
        deck_id: String,
    ) -> SubscriptionResult {
        // Authorize & subscribe BEFORE accept so unauthorized callers are rejected cleanly
        // and initial Sync + subsequent updates cannot race.
        let sub = async {
            let _ = owner_only(ext)?;
            let actor = decks_actor()?;
            actor
                .ask(SubscribeDeckMsg {
                    deck_id: deck_id.clone(),
                })
                .send()
                .await
                .map_err(map_send_err)
        };
        let (hub, sub_id, mut rx) = match sub.await {
            Ok(v) => v,
            Err(e) => {
                pending.reject(e).await;
                return Ok(());
            }
        };
        let guard = UnsubGuard {
            hub,
            deck_id,
            sub_id,
        };
        let sink = pending.accept().await?;
        tokio::spawn(async move {
            let _guard = guard;
            loop {
                let ev = tokio::select! {
                    _ = sink.closed() => return,
                    ev = rx.recv() => match ev { Some(ev) => ev, None => return },
                };
                let Ok(raw) = serde_json::value::to_raw_value(&ev) else {
                    continue;
                };
                let closed = matches!(ev, DeckRuntimeEvent::Closed { .. });
                if sink.send(SubscriptionMessage::from(raw)).await.is_err() || closed {
                    return;
                }
            }
        });
        Ok(())
    }
}

/// Assemble the `decks` plugin RPC module.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(DecksApiServer::into_rpc(server), rpc_descriptors())
        .expect("decks RPC descriptors")
}
