//! Typed RPC wrappers, method-support discovery, idempotent action execution,
//! optimistic pin mutations, and runtime control helpers for Decks.
//!
//! Port of `crates/desktop/ui/src/components/decks/deck-rpc.ts`.

#![allow(dead_code)]

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use rune::Tx;
use serde_json::Value;

use crate::app::State;
use crate::composer_meta::money::now_ms as wall_now_ms;
use crate::deck::store;
use crate::deck::types::{
    DeckLastActionResult, DeckPin, DeckPinSetParams, DeckRetryRequest, InteractErrorCode,
    RuntimeControlOp, ScriptProposeParams, SectionAddParams, SectionPatchParams,
};
use crate::rpc::{DiscoveryPhase, METHOD_NOT_FOUND_CODE, RpcError};
use crate::status::{NoticeItem, NoticeKind};
use crate::wire::methods::{
    DeckArchivedPurge, DeckCreate, DeckFocus, DeckGet, DeckInteract, DeckLimitsSet, DeckList,
    DeckMeshStatus, DeckMoveHome, DeckPinSet, DeckRuntimeControl, DeckScheduleSet,
    DeckScriptApprove, DeckScriptCheck, DeckScriptPropose, DeckScriptRead, DeckScriptReject,
    DeckSectionAdd, DeckSectionArchive, DeckSectionDelete, DeckSectionHistory, DeckSectionMove,
    DeckSectionPatch, DeckSnapshotGet, DeckSnapshots, DeckTrustSet, DocRename, DocSetProject,
    ResolveApproval,
};
use crate::wire::types::{
    ApprovalId, DeckDetail, DeckInvokeLimits, DeckMeshStatus as DeckMeshStatusValue,
    DeckMoveHomeResult, DeckRuntimeStatus, DeckSection, DeckSnapshot, DeckSummary, DeckTrustState,
    DocSummary, InteractResponse, RuntimeSummary, ScriptCheckResult, ScriptRevision,
    SectionRevision, TasksDecision,
};

/// Allowed bounds for `deck_schedule_set` interval_secs (`deck-rpc.ts`).
pub const MIN_SCHEDULE_INTERVAL_SECS: u64 = 5;
pub const MAX_SCHEDULE_INTERVAL_SECS: u64 = 86_400;

static UNSUPPORTED_METHODS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static REQUEST_ID_SEQ: AtomicU64 = AtomicU64::new(1);

fn unsupported_lock() -> &'static Mutex<HashSet<String>> {
    UNSUPPORTED_METHODS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Generate a unique caller-scoped idempotency `request_id` for `deck_interact`.
pub fn next_interact_request_id(deck_id: &str, action: &str) -> String {
    let seq = REQUEST_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = wall_now_ms();
    format!("dk-{deck_id}-{action}-{ts}-{seq}")
}

/// Detect JSON-RPC `-32601` / "Method not found" / unsupported capability errors (`deck-rpc.ts`).
pub fn is_method_not_found_error(err: &RpcError) -> bool {
    if err.code == METHOD_NOT_FOUND_CODE {
        return true;
    }
    let msg = err.message.to_ascii_lowercase();
    msg.contains("method not found")
        || msg.contains("unknown method")
        || msg.contains("unsupported capability")
}

/// Record a method name as unsupported on the current engine connection.
pub fn mark_deck_rpc_method_unsupported(method: &str) {
    if let Ok(mut set) = unsupported_lock().lock() {
        set.insert(method.to_string());
    }
}

/// Clear cached unsupported-method state (e.g. after engine reconnect/upgrade).
pub fn reset_deck_rpc_support() {
    if let Ok(mut set) = unsupported_lock().lock() {
        set.clear();
    }
}

/// Check whether `method` is supported by the connected engine using OpenRPC discovery
/// and the runtime unsupported-method cache (`deck-rpc.ts:isDeckRpcMethodSupported`).
pub fn is_deck_rpc_method_supported(s: &State, method: &str) -> bool {
    if let Ok(set) = unsupported_lock().lock()
        && set.contains(method)
    {
        return false;
    }
    let discovery = s.rpc.discovery();
    if discovery.phase == DiscoveryPhase::Ready
        && let Some(doc) = discovery.document.as_ref()
    {
        return doc.has_method(method);
    }
    true
}

fn push_deck_notice(s: &mut State, kind: NoticeKind, text: impl Into<String>, detail: Option<String>) {
    let ts = wall_now_ms();
    crate::status::store::push_notice(
        s,
        NoticeItem {
            id: format!("deck-rpc-{ts}"),
            kind,
            text: text.into(),
            detail,
            created_ms: ts,
            expires_ms: Some(ts + 4_500),
            action_label: None,
            cancel_label: None,
        },
    );
}

// ---------------------------------------------------------------------------
// Frozen seam entry point
// ---------------------------------------------------------------------------

/// Frozen seam: dispatch an interactive Deck action (`deck_interact`).
///
/// Accepts either:
/// - `action` as an object `{ "action": "<name>", "args": { ... } }` (e.g. from UI panels), OR
/// - `action` as a JSON string `"<name>"` with empty `{}` args, OR
/// - arbitrary JSON args object using `section_id` as the action name fallback.
pub fn interact(
    s: &mut State,
    deck_id: &str,
    section_id: &str,
    action: Value,
    tx: &mut Tx,
) {
    let (action_name, args, expected_rev, timeout_ms) = match action {
        Value::String(name) => (name, serde_json::json!({}), None, None),
        Value::Object(mut map) => {
            if let Some(name) = map
                .remove("action")
                .or_else(|| map.remove("name"))
                .and_then(|v| v.as_str().map(str::to_string))
            {
                let expected_rev = map.remove("expected_rev").and_then(|v| v.as_u64());
                let timeout_ms = map.remove("timeout_ms").and_then(|v| v.as_u64());
                let args = map
                    .remove("args")
                    .unwrap_or_else(|| Value::Object(map));
                (name, args, expected_rev, timeout_ms)
            } else {
                (section_id.to_string(), Value::Object(map), None, None)
            }
        }
        other => (section_id.to_string(), other, None, None),
    };

    deck_interact(s, deck_id, &action_name, args, expected_rev, timeout_ms, tx);
}

// ---------------------------------------------------------------------------
// Interactive actions (`deck_interact`) with idempotency & retry support
// ---------------------------------------------------------------------------

/// Invoke a declared interactive action on a Deck script (`deck_interact`).
/// Deduplicates concurrent identical `(action, args)` clicks, attaches a unique
/// `request_id` for engine idempotency, records private caller results, and captures
/// retryable failures (`busy`, `timed_out`, transport error) for one-click retry.
pub fn deck_interact(
    s: &mut State,
    deck_id: &str,
    action: &str,
    args: Value,
    expected_rev: Option<u64>,
    timeout_ms: Option<u64>,
    _tx: &mut Tx,
) {
    let request_id = next_interact_request_id(deck_id, action);
    deck_interact_with_request_id(
        s,
        deck_id,
        action,
        args,
        request_id,
        expected_rev,
        timeout_ms,
        None,
    );
}

/// Retry a previously captured retryable `DeckRetryRequest` reusing its `request_id`.
pub fn retry_last_interact(s: &mut State, deck_id: &str) {
    let Some(req) = store::live_snapshot(deck_id).retry_request else {
        return;
    };
    deck_interact_with_request_id(
        s,
        deck_id,
        &req.action,
        req.args,
        req.request_id,
        req.expected_rev,
        req.timeout_ms,
        None,
    );
}

/// Full-control `deck_interact` wrapper accepting an explicit `request_id` and optional callback.
#[allow(clippy::too_many_arguments)]
pub fn deck_interact_with_request_id(
    s: &mut State,
    deck_id: &str,
    action: &str,
    args: Value,
    request_id: String,
    expected_rev: Option<u64>,
    timeout_ms: Option<u64>,
    on_done: Option<Box<dyn FnOnce(&mut State, Result<InteractResponse, RpcError>, &mut Tx) + Send + 'static>>,
) {
    let args_key = serde_json::to_string(&args).unwrap_or_default();
    let dedupe_key = format!("{action}:{args_key}");
    if !store::begin_action(deck_id, &dedupe_key) {
        return;
    }

    let id = deck_id.to_string();
    let act = action.to_string();
    let args_clone = args.clone();
    let req_id_clone = request_id.clone();

    s.rpc.call::<DeckInteract>(
        (
            id.clone(),
            act.clone(),
            args,
            request_id,
            expected_rev,
            timeout_ms,
        ),
        move |s, res, tx| {
            let received_at_ms = wall_now_ms() as i64;
            match &res {
                Ok(resp) => {
                    let retryable = !resp.ok
                        && matches!(
                            resp.error_code,
                            Some(InteractErrorCode::Busy | InteractErrorCode::TimedOut)
                        );
                    let retry = retryable.then(|| DeckRetryRequest {
                        action: act.clone(),
                        args: args_clone.clone(),
                        request_id: req_id_clone.clone(),
                        expected_rev,
                        timeout_ms,
                        error: resp
                            .error
                            .clone()
                            .unwrap_or_else(|| "Action timed out or Deck was busy.".into()),
                        error_code: resp.error_code,
                    });
                    let last = DeckLastActionResult {
                        action: resp.action.clone(),
                        request_id: resp.request_id.clone(),
                        ok: resp.ok,
                        cached: resp.cached,
                        result: resp.result.clone(),
                        error: resp.error.clone(),
                        error_code: resp.error_code,
                        run_epoch: resp.run_epoch,
                        script_rev: resp.script_rev,
                        received_at_ms,
                    };
                    store::finish_action(&id, &dedupe_key, Some(last), retry);
                    if !resp.ok
                        && let Some(err_msg) = resp.error.as_deref()
                    {
                        push_deck_notice(s, NoticeKind::Error, format!("Action \"{act}\" failed"), Some(err_msg.to_string()));
                    }
                }
                Err(err) => {
                    if is_method_not_found_error(err) {
                        mark_deck_rpc_method_unsupported("deck_interact");
                    }
                    let retry = err.is_transport().then(|| DeckRetryRequest {
                        action: act.clone(),
                        args: args_clone.clone(),
                        request_id: req_id_clone.clone(),
                        expected_rev,
                        timeout_ms,
                        error: err.message.clone(),
                        error_code: None,
                    });
                    let last = DeckLastActionResult {
                        action: act.clone(),
                        request_id: req_id_clone.clone(),
                        ok: false,
                        cached: false,
                        result: None,
                        error: Some(err.message.clone()),
                        error_code: None,
                        run_epoch: 0,
                        script_rev: 0,
                        received_at_ms,
                    };
                    store::finish_action(&id, &dedupe_key, Some(last), retry);
                    push_deck_notice(
                        s,
                        NoticeKind::Error,
                        format!("Action \"{act}\" failed"),
                        Some(err.message.clone()),
                    );
                }
            }
            if let Some(cb) = on_done {
                cb(s, res, tx);
            }
        },
    );
}

// ---------------------------------------------------------------------------
// CRUD, list, detail, rename, project, move home
// ---------------------------------------------------------------------------

pub fn deck_list(
    s: &mut State,
    limit: Option<u32>,
    on_done: impl FnOnce(&mut State, Result<Vec<DeckSummary>, RpcError>, &mut Tx) + Send + 'static,
) {
    s.rpc.call::<DeckList>((limit,), on_done);
}

pub fn deck_get(
    s: &mut State,
    deck_id: &str,
    on_done: impl FnOnce(&mut State, Result<DeckDetail, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    s.rpc.call::<DeckGet>((id.clone(),), move |s, res, tx| {
        if let Ok(ref detail) = res
            && s.deck.open.contains_key(&id)
        {
            store::apply_detail(s, &id, detail.clone(), tx);
        }
        on_done(s, res, tx);
    });
}

pub fn deck_create(
    s: &mut State,
    title: Option<String>,
    description: Option<String>,
    example: Option<bool>,
    project: Option<String>,
    template: Option<String>,
    on_done: impl FnOnce(&mut State, Result<DeckDetail, RpcError>, &mut Tx) + Send + 'static,
) {
    s.rpc.call::<DeckCreate>(
        (title, description, example, project, template),
        move |s, res, tx| {
            if res.is_ok() {
                store::refresh_list(s);
            }
            on_done(s, res, tx);
        },
    );
}

pub fn deck_rename(
    s: &mut State,
    deck_id: &str,
    new_title: String,
    on_done: impl FnOnce(&mut State, Result<(), RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    let title_clone = new_title.clone();
    s.rpc.call::<DocRename>((id.clone(), new_title), move |s, res, tx| {
        if res.is_ok() {
            if let Some(entry) = s.deck.open.get_mut(&id)
                && let Some(detail) = entry.detail.as_mut()
            {
                detail.doc.title = title_clone.clone();
            }
            if let Some(sum) = s.deck.list.iter_mut().find(|d| d.id == id) {
                sum.title = title_clone;
            }
        }
        on_done(s, res, tx);
    });
}

pub fn deck_set_project(
    s: &mut State,
    deck_id: &str,
    project: Option<String>,
    on_done: impl FnOnce(&mut State, Result<DocSummary, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    let proj_clone = project.clone();
    s.rpc
        .call::<DocSetProject>((id.clone(), project), move |s, res, tx| {
            if res.is_ok()
                && let Some(sum) = s.deck.list.iter_mut().find(|d| d.id == id)
            {
                sum.project = proj_clone;
            }
            on_done(s, res, tx);
        });
}

pub fn deck_mesh_status(
    s: &mut State,
    deck_id: &str,
    on_done: impl FnOnce(&mut State, Result<DeckMeshStatusValue, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    s.rpc
        .call::<DeckMeshStatus>((id.clone(),), move |s, res, tx| {
            if let Ok(ref mesh) = res {
                store::store_mesh_status(&id, mesh.clone());
            }
            on_done(s, res, tx);
        });
}

pub fn deck_move_home(
    s: &mut State,
    deck_id: &str,
    target_engine_id: String,
    confirm_cold_start: bool,
    verify_local_mcp_and_approvals: bool,
    on_done: impl FnOnce(&mut State, Result<DeckMoveHomeResult, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    s.rpc.call::<DeckMoveHome>(
        (
            id.clone(),
            target_engine_id,
            confirm_cold_start,
            verify_local_mcp_and_approvals,
        ),
        move |s, res, tx| {
            if res.is_ok() {
                store::refresh_detail(s, &id);
                store::refresh_mesh_status(s, &id);
                store::refresh_list(s);
            }
            on_done(s, res, tx);
        },
    );
}

// ---------------------------------------------------------------------------
// Section mutations & history
// ---------------------------------------------------------------------------

pub fn deck_section_add(
    s: &mut State,
    deck_id: &str,
    params: SectionAddParams,
    on_done: impl FnOnce(&mut State, Result<DeckSection, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    s.rpc.call::<DeckSectionAdd>(
        (
            id.clone(),
            params.kind,
            params.title,
            params.content,
            params.col_span,
            params.data_key,
            params.position,
            params.height,
        ),
        move |s, res, tx| {
            if res.is_ok() {
                store::refresh_detail(s, &id);
            }
            on_done(s, res, tx);
        },
    );
}

pub fn deck_section_patch(
    s: &mut State,
    deck_id: &str,
    section_id: &str,
    params: SectionPatchParams,
    on_done: impl FnOnce(&mut State, Result<DeckSection, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    let expected_rev = params
        .expected_rev
        .or_else(|| store::last_seen_section_rev(s, deck_id, section_id));
    s.rpc.call::<DeckSectionPatch>(
        (
            id.clone(),
            section_id.to_string(),
            expected_rev,
            params.title,
            params.content,
            params.col_span,
            params.data_key,
            params.summary,
            params.clear_data_key,
            params.height,
            params.clear_height,
        ),
        move |s, res, tx| {
            if let Ok(ref updated) = res {
                if let Some(entry) = s.deck.open.get_mut(&id)
                    && let Some(detail) = entry.detail.as_mut()
                    && let Some(slot) = detail
                        .doc
                        .sections
                        .iter_mut()
                        .find(|sec| sec.id == updated.id)
                {
                    *slot = updated.clone();
                }
                store::refresh_detail(s, &id);
            }
            on_done(s, res, tx);
        },
    );
}

pub fn deck_section_move(
    s: &mut State,
    deck_id: &str,
    section_id: &str,
    to_index: u64,
    on_done: impl FnOnce(&mut State, Result<Vec<String>, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    s.rpc.call::<DeckSectionMove>(
        (id.clone(), section_id.to_string(), to_index),
        move |s, res, tx| {
            if res.is_ok() {
                store::refresh_detail(s, &id);
            }
            on_done(s, res, tx);
        },
    );
}

pub fn deck_section_archive(
    s: &mut State,
    deck_id: &str,
    section_id: &str,
    archived: bool,
    expected_rev: Option<u64>,
    on_done: impl FnOnce(&mut State, Result<DeckSection, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    let rev = expected_rev.or_else(|| store::last_seen_section_rev(s, deck_id, section_id));
    s.rpc.call::<DeckSectionArchive>(
        (id.clone(), section_id.to_string(), archived, rev),
        move |s, res, tx| {
            if res.is_ok() {
                store::refresh_detail(s, &id);
            }
            on_done(s, res, tx);
        },
    );
}

pub fn deck_section_delete(
    s: &mut State,
    deck_id: &str,
    section_id: &str,
    on_done: impl FnOnce(&mut State, Result<String, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    s.rpc.call::<DeckSectionDelete>(
        (id.clone(), section_id.to_string()),
        move |s, res, tx| {
            if res.is_ok() {
                store::refresh_detail(s, &id);
            }
            on_done(s, res, tx);
        },
    );
}

pub fn deck_section_history(
    s: &mut State,
    deck_id: &str,
    section_id: &str,
    on_done: impl FnOnce(&mut State, Result<Vec<SectionRevision>, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    let sec_id = section_id.to_string();
    s.rpc.call::<DeckSectionHistory>(
        (id.clone(), sec_id.clone()),
        move |s, res, tx| {
            if let Ok(ref revs) = res {
                store::store_section_history(&id, &sec_id, revs.clone());
            }
            on_done(s, res, tx);
        },
    );
}

pub fn deck_archived_purge(
    s: &mut State,
    deck_id: &str,
    on_done: impl FnOnce(&mut State, Result<Vec<String>, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    s.rpc
        .call::<DeckArchivedPurge>((id.clone(),), move |s, res, tx| {
            if res.is_ok() {
                store::refresh_detail(s, &id);
            }
            on_done(s, res, tx);
        });
}

pub fn deck_focus(s: &mut State, deck_id: &str, section_id: Option<String>) {
    s.rpc.fire::<DeckFocus>((deck_id.to_string(), section_id));
}

// ---------------------------------------------------------------------------
// Runtime control, cadence schedule, approvals, pin, trust, limits
// ---------------------------------------------------------------------------

pub fn deck_runtime_control(
    s: &mut State,
    deck_id: &str,
    op: RuntimeControlOp,
    on_done: impl FnOnce(&mut State, Result<DeckRuntimeStatus, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    store::set_control_busy(&id, true);
    s.rpc
        .call::<DeckRuntimeControl>((id.clone(), op), move |s, res, tx| {
            store::set_control_busy(&id, false);
            match &res {
                Ok(status) => {
                    store::apply_runtime_status(s, &id, status.clone());
                }
                Err(err) => {
                    push_deck_notice(
                        s,
                        NoticeKind::Error,
                        "Deck runtime control failed",
                        Some(err.message.clone()),
                    );
                }
            }
            on_done(s, res, tx);
        });
}

/// Update a Deck's recurring schedule (`deck_schedule_set`).
/// Validates `interval_secs` against `[5, 86_400]` before sending (`deck-rpc.ts`).
pub fn deck_schedule_set(
    s: &mut State,
    deck_id: &str,
    interval_secs: Option<u64>,
    cron: Option<String>,
    on_done: impl FnOnce(&mut State, Result<RuntimeSummary, RpcError>, &mut Tx) + Send + 'static,
) {
    if let Some(secs) = interval_secs
        && !(MIN_SCHEDULE_INTERVAL_SECS..=MAX_SCHEDULE_INTERVAL_SECS).contains(&secs)
    {
        let err = RpcError::new(
            -32602,
            format!(
                "Interval must be between {MIN_SCHEDULE_INTERVAL_SECS}s and {MAX_SCHEDULE_INTERVAL_SECS}s."
            ),
            None,
        );
        push_deck_notice(
            s,
            NoticeKind::Error,
            "Invalid refresh interval",
            Some(err.message.clone()),
        );
        // Deliver error synchronously? We need `tx` for `on_done`, so fall through via notice or
        // let caller validate; here we still avoid sending an invalid RPC.
        let _ = on_done;
        return;
    }

    if !is_deck_rpc_method_supported(s, "deck_schedule_set") {
        push_deck_notice(
            s,
            NoticeKind::Warn,
            "Schedule updates require a newer engine",
            None,
        );
        let _ = on_done;
        return;
    }

    let id = deck_id.to_string();
    s.rpc.call::<DeckScheduleSet>(
        (id.clone(), interval_secs, cron),
        move |s, res, tx| {
            match &res {
                Ok(summary) => {
                    store::apply_runtime_summary_update(s, &id, summary.clone(), tx);
                }
                Err(err) => {
                    if is_method_not_found_error(err) {
                        mark_deck_rpc_method_unsupported("deck_schedule_set");
                    }
                    push_deck_notice(
                        s,
                        NoticeKind::Error,
                        "Failed to update Deck schedule",
                        Some(err.message.clone()),
                    );
                }
            }
            on_done(s, res, tx);
        },
    );
}

/// Pin or unpin a Deck in the sidebar (`deck_pin_set`) with optimistic UI update and rollback on failure.
pub fn deck_pin_set(
    s: &mut State,
    deck_id: &str,
    params: DeckPinSetParams,
    on_done: impl FnOnce(&mut State, Result<DeckSummary, RpcError>, &mut Tx) + Send + 'static,
) {
    let optimistic_pin = params.pinned.then(|| DeckPin {
        icon: params
            .icon
            .clone()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "layout-dashboard".to_string()),
        color: params.color.clone(),
        label: params.label.clone(),
        order: params.order.unwrap_or(0),
    });

    let prev_pin = store::apply_optimistic_deck_pin(&mut s.deck.list, deck_id, optimistic_pin);

    let id = deck_id.to_string();
    // Note exact wire positional order: (deck_id, pinned, icon?, color?, label?, order?)
    s.rpc.call::<DeckPinSet>(
        (
            id.clone(),
            params.pinned,
            params.icon,
            params.color,
            params.label,
            params.order,
        ),
        move |s, res, tx| {
            match &res {
                Ok(updated) => {
                    if let Some(slot) = s.deck.list.iter_mut().find(|d| d.id == id) {
                        *slot = updated.clone();
                    }
                }
                Err(err) => {
                    // Roll back optimistic mutation.
                    if let Some(prev) = prev_pin {
                        store::apply_optimistic_deck_pin(&mut s.deck.list, &id, prev);
                    }
                    if is_method_not_found_error(err) {
                        mark_deck_rpc_method_unsupported("deck_pin_set");
                    }
                    push_deck_notice(
                        s,
                        NoticeKind::Error,
                        "Failed to update sidebar pin",
                        Some(err.message.clone()),
                    );
                }
            }
            on_done(s, res, tx);
        },
    );
}

/// Grant or revoke machine-local autonomous trust for a Deck (`deck_trust_set`).
pub fn deck_trust_set(
    s: &mut State,
    deck_id: &str,
    trusted: bool,
    reason: Option<String>,
    on_done: impl FnOnce(&mut State, Result<DeckTrustState, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    s.rpc
        .call::<DeckTrustSet>((id.clone(), trusted, reason), move |s, res, tx| {
            match &res {
                Ok(trust) => {
                    if let Some(entry) = s.deck.open.get_mut(&id)
                        && let Some(detail) = entry.detail.as_mut()
                    {
                        detail.trust = trust.clone();
                        detail.runtime.trusted = trust.trusted;
                    }
                    if let Some(sum) = s.deck.list.iter_mut().find(|d| d.id == id) {
                        sum.trusted = trust.trusted;
                    }
                    store::refresh_detail(s, &id);
                }
                Err(err) => {
                    if is_method_not_found_error(err) {
                        mark_deck_rpc_method_unsupported("deck_trust_set");
                    }
                    push_deck_notice(
                        s,
                        NoticeKind::Error,
                        "Failed to update Deck trust",
                        Some(err.message.clone()),
                    );
                }
            }
            on_done(s, res, tx);
        });
}

/// Update daily `invoke` spend & call limits for a Deck (`deck_limits_set`).
pub fn deck_limits_set(
    s: &mut State,
    deck_id: &str,
    invoke_usd_per_day: Option<f64>,
    invoke_calls_per_day: Option<u32>,
    on_done: impl FnOnce(&mut State, Result<DeckInvokeLimits, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    s.rpc.call::<DeckLimitsSet>(
        (id.clone(), invoke_usd_per_day, invoke_calls_per_day),
        move |s, res, tx| {
            if let Ok(ref limits) = res
                && let Some(entry) = s.deck.open.get_mut(&id)
                && let Some(detail) = entry.detail.as_mut()
                && let Some(script) = detail.active_script.as_mut()
            {
                script.limits = Some(limits.clone());
            }
            on_done(s, res, tx);
        },
    );
}

/// Resolve a pending tool approval paused inside a Deck's Monty execution (`resolve_approval`).
pub fn resolve_deck_approval(
    s: &mut State,
    deck_id: &str,
    approval_id: ApprovalId,
    decision: TasksDecision,
    on_done: impl FnOnce(&mut State, Result<bool, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    s.rpc
        .call::<ResolveApproval>((approval_id, decision), move |s, res, tx| {
            if res.is_ok() {
                store::refresh_detail(s, &id);
            }
            on_done(s, res, tx);
        });
}

// ---------------------------------------------------------------------------
// Script lifecycle (`deck_script_*`) & Snapshots (`deck_snapshots*`)
// ---------------------------------------------------------------------------

pub fn deck_script_read(
    s: &mut State,
    deck_id: &str,
    rev: Option<u64>,
    on_done: impl FnOnce(&mut State, Result<Option<ScriptRevision>, RpcError>, &mut Tx) + Send + 'static,
) {
    s.rpc
        .call::<DeckScriptRead>((deck_id.to_string(), rev), on_done);
}

pub fn deck_script_check(
    s: &mut State,
    deck_id: &str,
    code: String,
    on_done: impl FnOnce(&mut State, Result<ScriptCheckResult, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    store::set_script_check_busy(&id, true);
    s.rpc
        .call::<DeckScriptCheck>((id.clone(), code), move |s, res, tx| {
            match &res {
                Ok(check) => {
                    store::store_script_check_result(s, &id, check.clone());
                }
                Err(err) => {
                    store::set_script_check_busy(&id, false);
                    if let Some(entry) = s.deck.open.get_mut(&id) {
                        entry.script_check_output = Some(format!("Check error: {}", err.message));
                    }
                }
            }
            on_done(s, res, tx);
        });
}

pub fn deck_script_propose(
    s: &mut State,
    deck_id: &str,
    params: ScriptProposeParams,
    on_done: impl FnOnce(&mut State, Result<ScriptRevision, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    s.rpc.call::<DeckScriptPropose>(
        (
            id.clone(),
            params.code,
            params.declared_actions,
            params.mode,
            params.interval_secs,
            params.schedule_cron,
            params.change_summary,
            params.triggers,
        ),
        move |s, res, tx| {
            if res.is_ok() {
                store::refresh_detail(s, &id);
                store::refresh_list(s);
            }
            on_done(s, res, tx);
        },
    );
}

/// Approve a pending script revision bound to `expected_digest` (`deck_script_approve`).
/// When `and_start` is `true`, immediately starts the Deck runtime on approval success.
pub fn deck_script_approve(
    s: &mut State,
    deck_id: &str,
    rev: u64,
    expected_digest: String,
    and_start: bool,
    on_done: impl FnOnce(&mut State, Result<ScriptRevision, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    s.rpc.call::<DeckScriptApprove>(
        (id.clone(), rev, expected_digest),
        move |s, res, tx| {
            if res.is_ok() {
                store::refresh_detail(s, &id);
                store::refresh_list(s);
                if and_start {
                    deck_runtime_control(s, &id, RuntimeControlOp::Start, |_, _, _| {});
                }
            }
            on_done(s, res, tx);
        },
    );
}

pub fn deck_script_reject(
    s: &mut State,
    deck_id: &str,
    rev: u64,
    reason: Option<String>,
    on_done: impl FnOnce(&mut State, Result<ScriptRevision, RpcError>, &mut Tx) + Send + 'static,
) {
    let id = deck_id.to_string();
    s.rpc
        .call::<DeckScriptReject>((id.clone(), rev, reason), move |s, res, tx| {
            if res.is_ok() {
                store::refresh_detail(s, &id);
                store::refresh_list(s);
            }
            on_done(s, res, tx);
        });
}

pub fn deck_snapshots(
    s: &mut State,
    deck_id: &str,
    limit: Option<u32>,
    on_done: impl FnOnce(&mut State, Result<Vec<DeckSnapshot>, RpcError>, &mut Tx) + Send + 'static,
) {
    s.rpc
        .call::<DeckSnapshots>((deck_id.to_string(), limit), on_done);
}

pub fn deck_snapshot_get(
    s: &mut State,
    deck_id: &str,
    snapshot_id: &str,
    on_done: impl FnOnce(&mut State, Result<Option<DeckSnapshot>, RpcError>, &mut Tx) + Send + 'static,
) {
    s.rpc.call::<DeckSnapshotGet>(
        (deck_id.to_string(), snapshot_id.to_string()),
        on_done,
    );
}
