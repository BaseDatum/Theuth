//! Pending approvals, approval groups, secret-read batches, asks, secrets/unlocks,
//! and browser element forms store + RPC resolvers.
//! Lane: `session-store`.
//! React source: `crates/desktop/ui/src/store/{approvals,approval-groups-core,approval-groups,secret-batch-core,secret-batch,element-forms}.ts`.

#![allow(dead_code, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{LazyLock, Mutex};

use rune::Tx;
use serde_json::{Value, json};

use crate::app::State;
use crate::session::describe::describe_tool;
use crate::session::{
    PendingApproval, PendingAsk, PendingElementForm, PendingSecret, SessionActivity,
};
use crate::wire::Event;
use crate::wire::methods::{
    AnswerAsk, AnswerElementForm, AnswerSecret, AnswerUnlock, DoubleEvaluateGroup,
    ElementFormsPending, ExplainApprovals, ResolveApproval, ResolveApprovalBatch,
    ResolveApprovalWithReason, SecretRequestsList,
};
use crate::wire::types::{
    Answer, ApprovalBatchDecision, ApprovalExplainState, ApprovalExplained,
    ApprovalGroupDescriptor, ApprovalOutlier, ApprovalRequested, AskRequested,
    DestinationView, ElementFormAnswer, ElementFormRequested, ExplainApprovalsRequest,
    ExplainRequestMode, Risk, SecretReadRef, SecretRequest, SecretRequestField,
    SecretsDestination, SecretsEvent, SessionSecretAllow, StreamControl, TasksDecision,
};

// ---------------------------------------------------------------------------
// Configuration defaults (mirroring `ToolsApprovalUxSettings` & `SecretUxSettings`)
// ---------------------------------------------------------------------------

pub const DEFAULT_MIN_GROUP_SIZE: usize = 3;
pub const DEFAULT_COLLAPSE_AFTER: usize = 5;
pub const DEFAULT_COLLECT_WINDOW_MS: u64 = 1_500;

/// Cached settings for approval grouping and secret batching.
#[derive(Clone, Debug)]
pub struct ApprovalUxConfig {
    pub group_similar: bool,
    pub min_group_size: usize,
    pub collapse_after: usize,
    pub collect_window_ms: u64,
    pub explain_flagged: bool,
    pub batch_secret_reads: bool,
    pub allow_session_remember: bool,
}

impl Default for ApprovalUxConfig {
    fn default() -> Self {
        Self {
            group_similar: true,
            min_group_size: DEFAULT_MIN_GROUP_SIZE,
            collapse_after: DEFAULT_COLLAPSE_AFTER,
            collect_window_ms: DEFAULT_COLLECT_WINDOW_MS,
            explain_flagged: true,
            batch_secret_reads: true,
            allow_session_remember: true,
        }
    }
}

/// Explanation state cached for a single approval or an approval group (`ApprovalExplained`).
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalExplanation {
    pub id: String,
    pub group_id: Option<String>,
    pub state: ApprovalExplainState,
    pub text: Option<String>,
    pub caution: Option<String>,
    pub on_allow: Option<String>,
    pub on_deny: Option<String>,
    pub source: Option<String>,
    pub error: Option<String>,
    pub outliers: Vec<ApprovalOutlier>,
}

/// An active approval group (`approval-groups-core.ts`).
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalGroup {
    pub id: String,
    pub root_session: String,
    pub tool: String,
    pub risk: String,
    pub member_ids: Vec<String>,
    pub created_ms: u64,
    pub collect_until_ms: u64,
    pub sealed: bool,
    /// Per-member override (`approval_id -> allow(true)/deny(false)`).
    pub overrides: BTreeMap<String, bool>,
    /// Outlier approval ids flagged by `ApprovalExplained`.
    pub flagged_ids: BTreeSet<String>,
    /// Whether `explain_approvals` has already been dispatched for this group.
    pub explained_requested: bool,
    /// Whether `double_evaluate_group` has been dispatched for this group.
    pub double_requested: bool,
}

/// A unique secret chip inside a `SecretBatch` (`secret-batch-core.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretChip {
    pub id: String,
    pub label: String,
    pub source: String,
    pub conn: Option<String>,
    pub call_count: usize,
    pub excluded: bool,
}

/// Computed per-call state inside a `SecretBatch` (`secret-batch-core.ts` `computeCallStates`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchCallState {
    pub approval_id: String,
    pub session_id: String,
    pub tool: String,
    pub summary: String,
    pub excluded_by_call: bool,
    pub excluded_by_secret: bool,
    pub effective_allow: bool,
}

/// An active batched secret-read approval (`secret-batch-core.ts`).
#[derive(Clone, Debug, PartialEq)]
pub struct SecretBatch {
    pub id: String,
    pub root_session: String,
    pub member_ids: Vec<String>,
    pub created_ms: u64,
    pub collect_until_ms: u64,
    pub sealed: bool,
    pub excluded_secrets: BTreeSet<String>,
    pub excluded_calls: BTreeSet<String>,
    pub remember_session: bool,
}

/// Extra metadata for `PendingSecret` cards (form fields, destination, unlock details).
#[derive(Clone, Debug, PartialEq)]
pub struct SecretCardMeta {
    pub id: String,
    pub title: Option<String>,
    pub fields: Vec<SecretRequestField>,
    pub current: Option<u32>,
    pub expires: Option<String>,
    pub destination: Option<DestinationView>,
    pub unlock_account: Option<String>,
    pub unlock_backend: Option<String>,
    pub unlock_conn: Option<String>,
}

/// Internal side-table for grouping, batching, explanations, and arrival timestamps.
#[derive(Default)]
struct ApprovalsAux {
    config: ApprovalUxConfig,
    /// Arrival Unix ms per approval id (stable ordering + collect windows).
    arrived_ms: BTreeMap<String, u64>,
    /// Original wire `SecretReadRef`s per approval id.
    secret_reads: BTreeMap<String, Vec<SecretReadRef>>,
    /// Root session per approval id.
    root_sessions: BTreeMap<String, String>,
    /// `human_only` flag per approval id.
    human_only: BTreeSet<String>,
    /// Active approval groups keyed by `group_id`.
    groups: BTreeMap<String, ApprovalGroup>,
    /// Monotonic sequence for minting `group:<root>:<tool>:<risk>:<seq>`.
    group_seq: u64,
    /// Active secret-read batches keyed by `batch_id`.
    batches: BTreeMap<String, SecretBatch>,
    /// Monotonic sequence for minting `batch:<root>:<seq>`.
    batch_seq: u64,
    /// Cached explanations keyed by approval id or group id.
    explanations: BTreeMap<String, ApprovalExplanation>,
    /// Rich metadata for `PendingSecret` entries.
    secret_meta: BTreeMap<String, SecretCardMeta>,
    /// Cached double predictions keyed by approval id or group id.
    double_predictions: BTreeMap<String, Value>,
}

static APPROVALS_AUX: LazyLock<Mutex<ApprovalsAux>> =
    LazyLock::new(|| Mutex::new(ApprovalsAux::default()));

// ---------------------------------------------------------------------------
// Lifecycle hooks (frozen signatures)
// ---------------------------------------------------------------------------

/// Hydrate pending secret requests and element forms once after frame 1.
/// (Approvals and asks arrive via `StreamControl::PendingPrompts` on the event stream.)
/// Frozen seam signature.
pub fn start(s: &mut State) {
    // 1. Hydrate durable/replicated pending secret requests (`SecretRequestsList`).
    s.rpc.call::<SecretRequestsList>((), |s, res, _tx| {
        if let Ok(list) = res {
            let mut touched: BTreeSet<String> = BTreeSet::new();
            for req in list {
                if req.outcome.is_some() {
                    continue;
                }
                let sid = req.session.clone();
                insert_secret_request(s, req);
                if !sid.is_empty() {
                    touched.insert(sid);
                }
            }
            for sid in touched {
                rebuild_if_loaded(s, &sid);
            }
        }
    });

    // 2. Hydrate pending browser element forms (`ElementFormsPending`).
    s.rpc.call::<ElementFormsPending>((None,), |s, res, _tx| {
        if let Ok(forms) = res {
            let mut touched: BTreeSet<String> = BTreeSet::new();
            for req in forms {
                let sid = req.session.clone();
                insert_element_form(s, req);
                if !sid.is_empty() {
                    touched.insert(sid);
                }
            }
            for sid in touched {
                rebuild_if_loaded(s, &sid);
            }
        }
    });
}

/// Handle Approval / Ask / Secret / ElementForm / PendingPrompts / Double events.
/// Frozen seam signature.
pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    let _ = tx;
    let now_ms = crate::composer_meta::money::now_ms();

    match ev {
        Event::RpcStream(StreamControl::PendingPrompts(pp)) => {
            let mut touched: BTreeSet<String> = BTreeSet::new();
            for a in s.session.approvals.values() {
                touched.insert(a.session_id.clone());
            }
            for a in s.session.asks.values() {
                touched.insert(a.session_id.clone());
            }
            for sec in s.session.secrets.values() {
                if !sec.session_id.is_empty() {
                    touched.insert(sec.session_id.clone());
                }
            }

            s.session.approvals.clear();
            s.session.asks.clear();
            // Keep unlock cards that aren't reported via `PendingPrompts.secrets` only if not replaced;
            // `PendingPrompts` is authoritative for the engine's current pending prompts.
            s.session.secrets.clear();
            {
                let mut aux = APPROVALS_AUX.lock().unwrap();
                aux.arrived_ms.clear();
                aux.secret_reads.clear();
                aux.root_sessions.clear();
                aux.human_only.clear();
                aux.groups.clear();
                aux.batches.clear();
                aux.secret_meta.clear();
            }

            for req in &pp.approvals {
                touched.insert(req.session.clone());
                if let Some(root) = &req.root_session {
                    touched.insert(root.clone());
                }
                insert_approval(s, req.clone(), now_ms);
            }
            for req in &pp.asks {
                touched.insert(req.session.clone());
                insert_ask(s, req.clone());
            }
            for sec_ev in &pp.secrets {
                if let Some(sid) = apply_secret_event(s, sec_ev) {
                    touched.insert(sid);
                }
            }

            sync_groups_and_batches(s, now_ms);
            for sid in touched {
                sync_session_prompt_activity(s, &sid);
                rebuild_if_loaded(s, &sid);
            }
        }

        Event::ToolsApprovalRequested(req) => {
            let sid = req.session.clone();
            let root = req.root_session.clone();
            insert_approval(s, req.clone(), now_ms);
            sync_groups_and_batches(s, now_ms);
            sync_session_prompt_activity(s, &sid);
            rebuild_if_loaded(s, &sid);
            if let Some(r) = root {
                if r != sid {
                    rebuild_if_loaded(s, &r);
                }
            }
        }

        Event::ToolsApprovalResolved(res) => {
            let removed = s.session.approvals.remove(&res.id);
            let root = {
                let mut aux = APPROVALS_AUX.lock().unwrap();
                aux.arrived_ms.remove(&res.id);
                aux.secret_reads.remove(&res.id);
                aux.human_only.remove(&res.id);
                aux.explanations.remove(&res.id);
                aux.double_predictions.remove(&res.id);
                aux.root_sessions.remove(&res.id)
            };
            sync_groups_and_batches(s, now_ms);
            if let Some(prev) = removed {
                sync_session_prompt_activity(s, &prev.session_id);
                rebuild_if_loaded(s, &prev.session_id);
                if let Some(r) = root {
                    if r != prev.session_id {
                        rebuild_if_loaded(s, &r);
                    }
                }
            }
        }

        Event::ToolsApprovalExplained(exp) => {
            apply_approval_explained(s, exp);
        }

        Event::ToolsAskRequested(req) => {
            let sid = req.session.clone();
            insert_ask(s, req.clone());
            sync_session_prompt_activity(s, &sid);
            rebuild_if_loaded(s, &sid);
        }

        Event::ToolsAskResolved(res) => {
            if let Some(prev) = s.session.asks.remove(&res.id) {
                sync_session_prompt_activity(s, &prev.session_id);
                rebuild_if_loaded(s, &prev.session_id);
            }
        }

        Event::SecretsEvents(sec_ev) => {
            if let Some(sid) = apply_secret_event(s, sec_ev) {
                if sid.is_empty() {
                    // Global unlock card affects all currently loaded sessions.
                    let loaded_ids: Vec<String> = s.session.slices.keys().cloned().collect();
                    for id in loaded_ids {
                        rebuild_if_loaded(s, &id);
                    }
                } else {
                    rebuild_if_loaded(s, &sid);
                }
            }
        }

        Event::BrowserElementFormRequested(req) => {
            let sid = req.session.clone();
            let fid = req.id.clone();
            insert_element_form(s, req.clone());
            rebuild_if_loaded(s, &sid);
            if s.conn == crate::rpc::ConnState::Open {
                s.rpc.call::<crate::wire::methods::ElementFormShown>(
                    (fid, Some(sid)),
                    |_s, _res, _tx| {},
                );
            }
        }

        Event::BrowserElementFormResolved(res) => {
            if let Some(prev) = s.session.forms.remove(&res.id) {
                rebuild_if_loaded(s, &prev.session_id);
            }
        }

        Event::AgentEvents(crate::wire::types::AgentEvent::ToolCallFinished {
            session,
            call_id,
            output,
            ..
        }) => {
            let is_secret_show = s.session.slices.get(session).is_some_and(|sl| {
                sl.entries.iter().rev().any(|e| match &e.kind {
                    crate::session::EntryKind::Tool {
                        call_id: cid,
                        name,
                        ..
                    } => cid == call_id && name == "secret_show",
                    _ => false,
                })
            });
            if is_secret_show {
                if let Ok(val) = serde_json::from_str::<Value>(output) {
                    if let Some(cid) = val
                        .get("card_id")
                        .or_else(|| val.get("cardId"))
                        .or_else(|| val.get("id"))
                        .and_then(|v| v.as_str())
                    {
                        crate::session::secret_cards::prefetch_show_card(s, cid.to_owned());
                    }
                }
            }
        }

        Event::DoublePredicted(pred) => {
            if let Ok(val) = serde_json::to_value(pred) {
                let key = val
                    .get("group_id")
                    .or_else(|| val.get("approval_id"))
                    .or_else(|| val.get("id"))
                    .and_then(|v| v.as_str())
                    .map(str::to_owned);
                if let Some(k) = key {
                    let mut aux = APPROVALS_AUX.lock().unwrap();
                    aux.double_predictions.insert(k, val);
                }
            }
        }

        Event::DoubleAnswered(ans) => {
            if let Ok(val) = serde_json::to_value(ans) {
                if let Some(id) = val.get("approval_id").or_else(|| val.get("id")).and_then(|v| v.as_str()) {
                    let mut aux = APPROVALS_AUX.lock().unwrap();
                    aux.double_predictions.remove(id);
                }
            }
        }

        _ => {}
    }
}

/// Seal matured collect windows for secret batches & approval groups, and expire timed-out prompts.
/// Returns `true` ONLY when visible state changed.
/// Frozen seam signature.
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let now_ms = crate::composer_meta::money::now_ms();
    let mut changed = false;
    let mut has_collecting = false;
    let mut touched_sessions: BTreeSet<String> = BTreeSet::new();
    let mut groups_to_explain: Vec<(String, Vec<String>)> = Vec::new();
    let mut groups_to_double: Vec<ApprovalGroupDescriptor> = Vec::new();

    {
        let mut aux = APPROVALS_AUX.lock().unwrap();

        // 1. Seal matured secret-read batches.
        for batch in aux.batches.values_mut() {
            if !batch.sealed && now_ms >= batch.collect_until_ms {
                batch.sealed = true;
                touched_sessions.insert(batch.root_session.clone());
                changed = true;
            } else if !batch.sealed {
                has_collecting = true;
            }
        }

        // 2. Seal matured approval groups & collect explain/double dispatches.
        let min_size = aux.config.min_group_size;
        for group in aux.groups.values_mut() {
            if !group.sealed && now_ms >= group.collect_until_ms {
                group.sealed = true;
                touched_sessions.insert(group.root_session.clone());
                changed = true;
            } else if !group.sealed {
                has_collecting = true;
            }
            if group.sealed && group.member_ids.len() >= min_size {
                if !group.explained_requested {
                    group.explained_requested = true;
                    groups_to_explain.push((group.id.clone(), group.member_ids.clone()));
                }
                if !group.double_requested {
                    group.double_requested = true;
                    if let Some(risk) = parse_risk(&group.risk) {
                        groups_to_double.push(ApprovalGroupDescriptor {
                            flagged_ids: if group.flagged_ids.is_empty() {
                                None
                            } else {
                                Some(group.flagged_ids.iter().cloned().collect())
                            },
                            group_id: group.id.clone(),
                            member_ids: group.member_ids.clone(),
                            risk,
                            session: group.root_session.clone(),
                            tool: group.tool.clone(),
                        });
                    }
                }
            }
        }
    }

    if changed {
        sync_groups_and_batches(s, now_ms);
        for sid in touched_sessions {
            rebuild_if_loaded(s, &sid);
        }
    }

    // Dispatch automatic group explanations & double evaluations out of lock.
    for (gid, ids) in groups_to_explain {
        request_explain_group(s, gid, ids, false);
    }
    for desc in groups_to_double {
        s.rpc.call::<DoubleEvaluateGroup>((desc,), |s, res, _tx| {
            if let Ok(Some(pred)) = res {
                if let Ok(val) = serde_json::to_value(&pred) {
                    if let Some(k) = val
                        .get("group_id")
                        .or_else(|| val.get("id"))
                        .and_then(|v| v.as_str())
                    {
                        let mut aux = APPROVALS_AUX.lock().unwrap();
                        aux.double_predictions.insert(k.to_owned(), val);
                    }
                }
            }
            let _ = s;
        });
    }

    // 1 s wake tick while any collecting countdown or active SecretShowCard is mounted.
    let active_show = crate::session::secret_cards::has_active_show_countdown(now_ms);
    if has_collecting || active_show {
        use std::sync::atomic::{AtomicU64, Ordering};
        static LAST_TICK_SEC: AtomicU64 = AtomicU64::new(0);
        let sec = now.floor() as u64;
        let prev = LAST_TICK_SEC.swap(sec, Ordering::Relaxed);
        if prev != sec {
            changed = true;
        }
        tx.wake_after_key(
            crate::bg::wake_keys::SESSION_APPROVALS,
            std::time::Duration::from_secs(1),
        );
    } else {
        tx.cancel_wake(crate::bg::wake_keys::SESSION_APPROVALS);
    }

    changed
}

// ---------------------------------------------------------------------------
// Internal ingestion helpers
// ---------------------------------------------------------------------------

fn risk_to_str(risk: Risk) -> &'static str {
    match risk {
        Risk::ReadOnly => "read_only",
        Risk::Mutating => "mutating",
        Risk::Destructive => "destructive",
    }
}

fn parse_risk(s: &str) -> Option<Risk> {
    match s {
        "read_only" => Some(Risk::ReadOnly),
        "mutating" => Some(Risk::Mutating),
        "destructive" => Some(Risk::Destructive),
        _ => None,
    }
}

fn insert_approval(s: &mut State, req: ApprovalRequested, now_ms: u64) {
    let summary = describe_tool(&req.tool, &req.args);
    let root = req
        .root_session
        .clone()
        .unwrap_or_else(|| req.session.clone());
    let detail = json!({
        "args": req.args,
        "root_session": root,
        "human_only": req.human_only,
        "always_ask": req.always_ask.unwrap_or(false),
        "always_ask_why": req.always_ask_why,
        "requested_by": req.requested_by,
        "secret_reads": req.secret_reads,
    });

    {
        let mut aux = APPROVALS_AUX.lock().unwrap();
        aux.arrived_ms.entry(req.id.clone()).or_insert(now_ms);
        aux.root_sessions.insert(req.id.clone(), root);
        if req.human_only {
            aux.human_only.insert(req.id.clone());
        } else {
            aux.human_only.remove(&req.id);
        }
        if let Some(reads) = req.secret_reads {
            if !reads.is_empty() {
                aux.secret_reads.insert(req.id.clone(), reads);
            } else {
                aux.secret_reads.remove(&req.id);
            }
        } else {
            aux.secret_reads.remove(&req.id);
        }
    }

    let pending = PendingApproval {
        id: req.id.clone(),
        session_id: req.session,
        call_id: None,
        tool: req.tool,
        summary,
        detail,
        risk: risk_to_str(req.risk).to_owned(),
        expires_ms: req.deadline_ms,
        group_id: None,
    };
    s.session.approvals.insert(req.id, pending);
}

fn insert_ask(s: &mut State, req: AskRequested) {
    let questions: Vec<Value> = req
        .questions
        .into_iter()
        .filter_map(|q| serde_json::to_value(q).ok())
        .collect();
    let draft_answers = s
        .session
        .asks
        .get(&req.id)
        .map(|existing| existing.draft_answers.clone())
        .unwrap_or_default();
    s.session.asks.insert(
        req.id.clone(),
        PendingAsk {
            id: req.id,
            session_id: req.session,
            call_id: None,
            questions,
            draft_answers,
        },
    );
}

fn insert_secret_request(s: &mut State, req: SecretRequest) {
    let first_name = req
        .fields
        .first()
        .map(|f| f.name.clone())
        .unwrap_or_else(|| req.id.clone());
    let reason = req
        .title
        .clone()
        .or_else(|| req.fields.first().and_then(|f| f.note.clone()))
        .or_else(|| req.fields.first().map(|f| f.label.clone()))
        .unwrap_or_default();

    let meta = SecretCardMeta {
        id: req.id.clone(),
        title: req.title,
        fields: req.fields,
        current: None,
        expires: req.expires,
        destination: req.destination,
        unlock_account: None,
        unlock_backend: None,
        unlock_conn: None,
    };
    {
        let mut aux = APPROVALS_AUX.lock().unwrap();
        aux.secret_meta.insert(req.id.clone(), meta);
    }

    s.session.secrets.insert(
        req.id.clone(),
        PendingSecret {
            id: req.id,
            session_id: req.session,
            call_id: None,
            name: first_name,
            reason,
            is_unlock: false,
            batch_id: None,
            expires_ms: None,
        },
    );
}

fn apply_secret_event(s: &mut State, ev: &SecretsEvent) -> Option<String> {
    match ev {
        SecretsEvent::SecretRequested {
            id,
            session,
            name,
            note,
            title,
            fields,
            current,
            destination,
            expires,
        } => {
            let reason = title
                .clone()
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| note.clone());
            let meta = SecretCardMeta {
                id: id.clone(),
                title: title.clone(),
                fields: fields.clone(),
                current: *current,
                expires: expires.clone(),
                destination: destination.clone(),
                unlock_account: None,
                unlock_backend: None,
                unlock_conn: None,
            };
            {
                let mut aux = APPROVALS_AUX.lock().unwrap();
                aux.secret_meta.insert(id.clone(), meta);
            }
            s.session.secrets.insert(
                id.clone(),
                PendingSecret {
                    id: id.clone(),
                    session_id: session.clone(),
                    call_id: None,
                    name: name.clone(),
                    reason,
                    is_unlock: false,
                    batch_id: None,
                    expires_ms: None,
                },
            );
            Some(session.clone())
        }
        SecretsEvent::SecretResolved { id, .. } => {
            let mut aux = APPROVALS_AUX.lock().unwrap();
            aux.secret_meta.remove(id);
            drop(aux);
            s.session.secrets.remove(id).map(|p| p.session_id)
        }
        SecretsEvent::ExternalUnlockRequested {
            id,
            account,
            backend,
            conn,
            reason,
        } => {
            let meta = SecretCardMeta {
                id: id.clone(),
                title: Some(format!("Unlock {backend}/{conn}")),
                fields: Vec::new(),
                current: None,
                expires: None,
                destination: None,
                unlock_account: Some(account.clone()),
                unlock_backend: Some(backend.clone()),
                unlock_conn: Some(conn.clone()),
            };
            {
                let mut aux = APPROVALS_AUX.lock().unwrap();
                aux.secret_meta.insert(id.clone(), meta);
            }
            s.session.secrets.insert(
                id.clone(),
                PendingSecret {
                    id: id.clone(),
                    session_id: String::new(),
                    call_id: None,
                    name: format!("{backend}/{conn}"),
                    reason: reason.clone(),
                    is_unlock: true,
                    batch_id: None,
                    expires_ms: None,
                },
            );
            Some(String::new())
        }
        SecretsEvent::ExternalUnlockResolved { id, .. } => {
            let mut aux = APPROVALS_AUX.lock().unwrap();
            aux.secret_meta.remove(id);
            drop(aux);
            s.session.secrets.remove(id).map(|p| p.session_id)
        }
        _ => None,
    }
}

fn insert_element_form(s: &mut State, req: ElementFormRequested) {
    let schema = json!({
        "call_id": req.call_id,
        "url": req.url,
        "origin": req.origin,
        "action_origin": req.action_origin,
        "source": req.source,
        "width": req.width,
        "height": req.height,
        "html": req.html,
        "fields": req.fields,
    });
    let values = s
        .session
        .forms
        .get(&req.id)
        .map(|existing| existing.values.clone())
        .unwrap_or_default();
    s.session.forms.insert(
        req.id.clone(),
        PendingElementForm {
            id: req.id,
            session_id: req.session,
            title: req.title,
            schema,
            values,
        },
    );
}

fn apply_approval_explained(s: &mut State, exp: &ApprovalExplained) {
    let record = ApprovalExplanation {
        id: exp.id.clone(),
        group_id: exp.group_id.clone(),
        state: exp.state,
        text: exp.text.clone(),
        caution: exp.caution.clone(),
        on_allow: exp.on_allow.clone(),
        on_deny: exp.on_deny.clone(),
        source: exp.source.clone(),
        error: exp.error.clone(),
        outliers: exp.outliers.clone().unwrap_or_default(),
    };
    {
        let mut aux = APPROVALS_AUX.lock().unwrap();
        aux.explanations.insert(exp.id.clone(), record.clone());
        if let Some(gid) = &exp.group_id {
            aux.explanations.insert(gid.clone(), record.clone());
            if let Some(group) = aux.groups.get_mut(gid) {
                group.flagged_ids.clear();
                for o in &record.outliers {
                    group.flagged_ids.insert(o.approval_id.clone());
                }
            }
        }
    }
    // Also mirror single-approval explanation into `detail["explanation"]` for easy card rendering.
    if let Some(a) = s.session.approvals.get_mut(&exp.id) {
        if let Some(obj) = a.detail.as_object_mut() {
            obj.insert(
                "explanation".to_owned(),
                json!({
                    "state": exp.state,
                    "text": exp.text,
                    "caution": exp.caution,
                    "on_allow": exp.on_allow,
                    "on_deny": exp.on_deny,
                    "source": exp.source,
                    "error": exp.error,
                }),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Approval grouping (`approval-groups-core.ts`) & Secret batching (`secret-batch-core.ts`)
// ---------------------------------------------------------------------------

/// Reconcile active secret-read batches and approval groups with current `s.session.approvals`.
pub fn sync_groups_and_batches(s: &mut State, now_ms: u64) {
    let mut aux = APPROVALS_AUX.lock().unwrap();
    let cfg = aux.config.clone();

    // Ordered list of pending approval ids by arrival timestamp then id.
    let mut ordered_ids: Vec<String> = s.session.approvals.keys().cloned().collect();
    ordered_ids.sort_by(|a, b| {
        let ta = aux.arrived_ms.get(a).copied().unwrap_or(0);
        let tb = aux.arrived_ms.get(b).copied().unwrap_or(0);
        ta.cmp(&tb).then_with(|| a.cmp(b))
    });

    let live_set: BTreeSet<&str> = s.session.approvals.keys().map(|k| k.as_str()).collect();

    // --- Part 1: Secret-read approval batches (`secret-batch-core.ts`) ---
    // Remove resolved members from existing batches and prune empty batches.
    for batch in aux.batches.values_mut() {
        batch.member_ids.retain(|id| live_set.contains(id.as_str()));
        batch.excluded_calls.retain(|id| live_set.contains(id.as_str()));
    }
    aux.batches.retain(|_, b| !b.member_ids.is_empty());

    let mut in_batch_approval: BTreeMap<String, String> = BTreeMap::new();
    for b in aux.batches.values() {
        for mid in &b.member_ids {
            in_batch_approval.insert(mid.clone(), b.id.clone());
        }
    }

    if cfg.batch_secret_reads {
        for id in &ordered_ids {
            let has_secrets = aux
                .secret_reads
                .get(id)
                .is_some_and(|reads| !reads.is_empty());
            if !has_secrets {
                continue;
            }
            if in_batch_approval.contains_key(id) {
                continue;
            }
            let root = aux
                .root_sessions
                .get(id)
                .cloned()
                .unwrap_or_else(|| s.session.approvals[id].session_id.clone());

            // Join an unsealed batch for the same root if one exists.
            let open_bid = aux
                .batches
                .values()
                .find(|b| b.root_session == root && !b.sealed)
                .map(|b| b.id.clone());

            if let Some(bid) = open_bid {
                if let Some(batch) = aux.batches.get_mut(&bid) {
                    batch.member_ids.push(id.clone());
                    in_batch_approval.insert(id.clone(), bid);
                }
            } else {
                aux.batch_seq += 1;
                let bid = format!("batch:{root}:{}", aux.batch_seq);
                let created = aux.arrived_ms.get(id).copied().unwrap_or(now_ms);
                let batch = SecretBatch {
                    id: bid.clone(),
                    root_session: root,
                    member_ids: vec![id.clone()],
                    created_ms: created,
                    collect_until_ms: created.saturating_add(cfg.collect_window_ms),
                    sealed: cfg.collect_window_ms == 0,
                    excluded_secrets: BTreeSet::new(),
                    excluded_calls: BTreeSet::new(),
                    remember_session: false,
                };
                aux.batches.insert(bid.clone(), batch);
                in_batch_approval.insert(id.clone(), bid);
            }
        }
    }

    // Only batches with >= 2 members render as `Row::Batch`; single-member batches render as normal cards.
    let active_batch_for: BTreeMap<String, String> = aux
        .batches
        .values()
        .filter(|b| b.member_ids.len() >= 2)
        .flat_map(|b| b.member_ids.iter().map(move |mid| (mid.clone(), b.id.clone())))
        .collect();

    // --- Part 2: Approval groups (`approval-groups-core.ts`) ---
    for group in aux.groups.values_mut() {
        group.member_ids.retain(|id| {
            live_set.contains(id.as_str()) && !active_batch_for.contains_key(id)
        });
        group.overrides.retain(|id, _| live_set.contains(id.as_str()));
        group.flagged_ids.retain(|id| live_set.contains(id.as_str()));
    }
    aux.groups.retain(|_, g| !g.member_ids.is_empty());

    let mut in_group: BTreeMap<String, String> = BTreeMap::new();
    for g in aux.groups.values() {
        for mid in &g.member_ids {
            in_group.insert(mid.clone(), g.id.clone());
        }
    }

    if cfg.group_similar {
        for id in &ordered_ids {
            if active_batch_for.contains_key(id) || in_group.contains_key(id) {
                continue;
            }
            if aux.human_only.contains(id) {
                continue;
            }
            let Some(app) = s.session.approvals.get(id) else {
                continue;
            };
            // Destructive approvals are NEVER grouped (`approval-groups-core.ts`).
            if app.risk == "destructive" {
                continue;
            }
            // Secret-read approvals belong to secret batches, never tool groups.
            if aux.secret_reads.get(id).is_some_and(|r| !r.is_empty()) {
                continue;
            }
            let root = aux
                .root_sessions
                .get(id)
                .cloned()
                .unwrap_or_else(|| app.session_id.clone());

            // Find an existing group with the same `(root, tool, risk)`.
            let target_gid = aux
                .groups
                .values()
                .find(|g| {
                    g.root_session == root
                        && g.tool == app.tool
                        && g.risk == app.risk
                        && (!g.sealed || g.member_ids.len() >= cfg.min_group_size)
                })
                .map(|g| g.id.clone());

            if let Some(gid) = target_gid {
                if let Some(group) = aux.groups.get_mut(&gid) {
                    group.member_ids.push(id.clone());
                    in_group.insert(id.clone(), gid);
                }
            } else {
                aux.group_seq += 1;
                let gid = format!("group:{root}:{}:{}:{}", app.tool, app.risk, aux.group_seq);
                let created = aux.arrived_ms.get(id).copied().unwrap_or(now_ms);
                let group = ApprovalGroup {
                    id: gid.clone(),
                    root_session: root,
                    tool: app.tool.clone(),
                    risk: app.risk.clone(),
                    member_ids: vec![id.clone()],
                    created_ms: created,
                    collect_until_ms: created.saturating_add(cfg.collect_window_ms),
                    sealed: cfg.collect_window_ms == 0,
                    overrides: BTreeMap::new(),
                    flagged_ids: BTreeSet::new(),
                    explained_requested: false,
                    double_requested: false,
                };
                aux.groups.insert(gid.clone(), group);
                in_group.insert(id.clone(), gid);
            }
        }
    }

    // Only groups with >= min_group_size members render as `Row::Group`.
    let active_group_for: BTreeMap<String, String> = aux
        .groups
        .values()
        .filter(|g| g.member_ids.len() >= cfg.min_group_size)
        .flat_map(|g| g.member_ids.iter().map(move |mid| (mid.clone(), g.id.clone())))
        .collect();

    // Sync `group_id` and `detail["batch_id"]` back onto `s.session.approvals`.
    for (id, app) in &mut s.session.approvals {
        app.group_id = active_group_for.get(id).cloned();
        if let Some(obj) = app.detail.as_object_mut() {
            if let Some(bid) = active_batch_for.get(id) {
                obj.insert("batch_id".to_owned(), Value::String(bid.clone()));
            } else {
                obj.remove("batch_id");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Public getters & pure helpers for `session-approvals` cards
// ---------------------------------------------------------------------------

pub fn get_approval_group(group_id: &str) -> Option<ApprovalGroup> {
    APPROVALS_AUX.lock().unwrap().groups.get(group_id).cloned()
}

pub fn get_secret_batch(batch_id: &str) -> Option<SecretBatch> {
    APPROVALS_AUX.lock().unwrap().batches.get(batch_id).cloned()
}

pub fn get_explanation(id_or_group: &str) -> Option<ApprovalExplanation> {
    APPROVALS_AUX
        .lock()
        .unwrap()
        .explanations
        .get(id_or_group)
        .cloned()
}

pub fn get_secret_meta(id: &str) -> Option<SecretCardMeta> {
    APPROVALS_AUX.lock().unwrap().secret_meta.get(id).cloned()
}

pub fn get_double_prediction(id_or_group: &str) -> Option<Value> {
    APPROVALS_AUX
        .lock()
        .unwrap()
        .double_predictions
        .get(id_or_group)
        .cloned()
}

pub fn collapse_after() -> usize {
    APPROVALS_AUX.lock().unwrap().config.collapse_after
}

pub fn set_ux_config(cfg: ApprovalUxConfig) {
    APPROVALS_AUX.lock().unwrap().config = cfg;
}

/// Toggle per-item override inside an `ApprovalGroup`.
pub fn set_group_override(group_id: &str, approval_id: &str, allow: Option<bool>) {
    let mut aux = APPROVALS_AUX.lock().unwrap();
    if let Some(group) = aux.groups.get_mut(group_id) {
        match allow {
            Some(v) => {
                group.overrides.insert(approval_id.to_owned(), v);
            }
            None => {
                group.overrides.remove(approval_id);
            }
        }
    }
}

/// Seal a secret batch immediately (e.g. when the user interacts with it).
pub fn seal_secret_batch(s: &mut State, batch_id: &str) {
    let root = {
        let mut aux = APPROVALS_AUX.lock().unwrap();
        if let Some(batch) = aux.batches.get_mut(batch_id) {
            batch.sealed = true;
            Some(batch.root_session.clone())
        } else {
            None
        }
    };
    if let Some(r) = root {
        rebuild_if_loaded(s, &r);
    }
}

pub fn toggle_batch_excluded_secret(batch_id: &str, secret_id: &str) {
    let mut aux = APPROVALS_AUX.lock().unwrap();
    if let Some(batch) = aux.batches.get_mut(batch_id) {
        if !batch.excluded_secrets.remove(secret_id) {
            batch.excluded_secrets.insert(secret_id.to_owned());
        }
    }
}

pub fn toggle_batch_excluded_call(batch_id: &str, approval_id: &str) {
    let mut aux = APPROVALS_AUX.lock().unwrap();
    if let Some(batch) = aux.batches.get_mut(batch_id) {
        if !batch.excluded_calls.remove(approval_id) {
            batch.excluded_calls.insert(approval_id.to_owned());
        }
    }
}

pub fn set_batch_remember_session(batch_id: &str, remember: bool) {
    let mut aux = APPROVALS_AUX.lock().unwrap();
    if let Some(batch) = aux.batches.get_mut(batch_id) {
        batch.remember_session = remember;
    }
}

/// Extract a grouping pattern label for an approval call (`approval-groups-core.ts` `callPattern`).
pub fn call_pattern(tool: &str, args: &Value) -> String {
    let obj = args.as_object();
    match tool {
        "shell" | "run_command" => {
            if let Some(cmd) = obj.and_then(|m| m.get("command")).and_then(|v| v.as_str()) {
                let first = cmd.split_whitespace().next().unwrap_or("shell");
                return first.to_owned();
            }
        }
        "read_file" | "write_file" | "edit_file" | "edit" | "delete_file" => {
            if let Some(p) = obj
                .and_then(|m| m.get("path").or_else(|| m.get("file_path")))
                .and_then(|v| v.as_str())
            {
                if let Some((dir, _)) = p.rsplit_once('/') {
                    if !dir.is_empty() {
                        return format!("{dir}/*");
                    }
                }
            }
        }
        "http_request" | "fetch_url" | "read_url" | "scrape_url" => {
            if let Some(u) = obj.and_then(|m| m.get("url")).and_then(|v| v.as_str()) {
                if let Some(after_scheme) = u.split("://").nth(1) {
                    if let Some(host) = after_scheme.split('/').next() {
                        return host.to_owned();
                    }
                }
            }
        }
        _ => {}
    }
    tool.to_owned()
}

/// Count calls per pattern in an `ApprovalGroup` (`approval-groups-core.ts` `patternCounts`).
pub fn pattern_counts(s: &State, group: &ApprovalGroup) -> Vec<(String, usize)> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for id in &group.member_ids {
        if let Some(app) = s.session.approvals.get(id) {
            let args = app.detail.get("args").unwrap_or(&Value::Null);
            let pat = call_pattern(&app.tool, args);
            *counts.entry(pat).or_insert(0) += 1;
        }
    }
    let mut out: Vec<(String, usize)> = counts.into_iter().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Build `ResolveApprovalBatch` decisions for an `ApprovalGroup` (`approval-groups-core.ts` `buildGroupDecisions`).
pub fn build_group_decisions(
    group: &ApprovalGroup,
    bulk_allow: bool,
    reason: Option<&str>,
) -> Vec<ApprovalBatchDecision> {
    group
        .member_ids
        .iter()
        .map(|id| {
            let allow = group.overrides.get(id).copied().unwrap_or(bulk_allow);
            ApprovalBatchDecision {
                id: id.clone(),
                decision: if allow {
                    TasksDecision::Allow
                } else {
                    TasksDecision::Deny
                },
                reason: if !allow {
                    reason.map(str::to_owned).or_else(|| {
                        if bulk_allow {
                            Some("excluded by owner".to_owned())
                        } else {
                            None
                        }
                    })
                } else {
                    None
                },
            }
        })
        .collect()
}

/// Compute deduplicated secret chips for a `SecretBatch` (`secret-batch-core.ts` `computeChips`).
pub fn compute_chips(batch: &SecretBatch) -> Vec<SecretChip> {
    let aux = APPROVALS_AUX.lock().unwrap();
    let mut by_id: BTreeMap<String, SecretChip> = BTreeMap::new();

    for mid in &batch.member_ids {
        let Some(reads) = aux.secret_reads.get(mid) else {
            continue;
        };
        let mut seen_in_call: BTreeSet<&str> = BTreeSet::new();
        for r in reads {
            if !seen_in_call.insert(r.id.as_str()) {
                continue;
            }
            let entry = by_id.entry(r.id.clone()).or_insert_with(|| SecretChip {
                id: r.id.clone(),
                label: r.label.clone(),
                source: format!("{:?}", r.source).to_lowercase(),
                conn: r.conn.clone(),
                call_count: 0,
                excluded: batch.excluded_secrets.contains(&r.id),
            });
            entry.call_count += 1;
        }
    }
    by_id.into_values().collect()
}

/// Compute effective allow/exclude state for every call in a `SecretBatch` (`secret-batch-core.ts` `computeCallStates`).
pub fn compute_call_states(s: &State, batch: &SecretBatch) -> Vec<BatchCallState> {
    let aux = APPROVALS_AUX.lock().unwrap();
    let mut out = Vec::with_capacity(batch.member_ids.len());
    for mid in &batch.member_ids {
        let Some(app) = s.session.approvals.get(mid) else {
            continue;
        };
        let excluded_by_call = batch.excluded_calls.contains(mid);
        let excluded_by_secret = aux
            .secret_reads
            .get(mid)
            .is_some_and(|reads| reads.iter().any(|r| batch.excluded_secrets.contains(&r.id)));
        out.push(BatchCallState {
            approval_id: mid.clone(),
            session_id: app.session_id.clone(),
            tool: app.tool.clone(),
            summary: app.summary.clone(),
            excluded_by_call,
            excluded_by_secret,
            effective_allow: !excluded_by_call && !excluded_by_secret,
        });
    }
    out
}

/// Build `ResolveApprovalBatch` params `(decisions, session_allow)` for a `SecretBatch`
/// (`secret-batch-core.ts` `buildBatchDecisions`).
pub fn build_batch_decisions(
    s: &State,
    batch: &SecretBatch,
    allow_selected: bool,
) -> (Vec<ApprovalBatchDecision>, Option<SessionSecretAllow>) {
    let states = compute_call_states(s, batch);
    let decisions: Vec<ApprovalBatchDecision> = states
        .iter()
        .map(|cs| {
            let allow = allow_selected && cs.effective_allow;
            ApprovalBatchDecision {
                id: cs.approval_id.clone(),
                decision: if allow {
                    TasksDecision::Allow
                } else {
                    TasksDecision::Deny
                },
                reason: if !allow && allow_selected {
                    Some("excluded by owner".to_owned())
                } else {
                    None
                },
            }
        })
        .collect();

    let session_allow = if allow_selected && batch.remember_session {
        let chips = compute_chips(batch);
        let secret_ids: Vec<String> = chips
            .into_iter()
            .filter(|c| !c.excluded)
            .map(|c| c.id)
            .collect();
        if secret_ids.is_empty() {
            None
        } else {
            Some(SessionSecretAllow {
                root_session: batch.root_session.clone(),
                secret_ids,
            })
        }
    } else {
        None
    };

    (decisions, session_allow)
}

// ---------------------------------------------------------------------------
// RPC Resolvers (for `session-approvals` card action handlers)
// ---------------------------------------------------------------------------

/// Resolve a single approval (`ResolveApproval` RPC).
pub fn resolve_approval(s: &mut State, id: String, allow: bool) {
    let decision = if allow {
        TasksDecision::Allow
    } else {
        TasksDecision::Deny
    };
    s.rpc
        .call::<ResolveApproval>((id, decision), |_s, _res, _tx| {});
}

/// Resolve a single approval with an optional human reason (`ResolveApprovalWithReason` RPC).
pub fn resolve_approval_with_reason(
    s: &mut State,
    id: String,
    allow: bool,
    reason: Option<String>,
) {
    let decision = if allow {
        TasksDecision::Allow
    } else {
        TasksDecision::Deny
    };
    s.rpc.call::<ResolveApprovalWithReason>(
        (id, decision, reason),
        |_s, _res, _tx| {},
    );
}

/// Resolve a batch of approvals (`ResolveApprovalBatch` RPC).
pub fn resolve_approval_batch(
    s: &mut State,
    decisions: Vec<ApprovalBatchDecision>,
    session_allow: Option<SessionSecretAllow>,
) {
    s.rpc.call::<ResolveApprovalBatch>(
        (decisions, session_allow),
        |_s, _res, _tx| {},
    );
}

/// Resolve an entire `ApprovalGroup` in one `ResolveApprovalBatch` RPC.
pub fn resolve_group(s: &mut State, group_id: &str, bulk_allow: bool, reason: Option<&str>) {
    let Some(group) = get_approval_group(group_id) else {
        return;
    };
    let decisions = build_group_decisions(&group, bulk_allow, reason);
    resolve_approval_batch(s, decisions, None);
}

/// Resolve an entire `SecretBatch` in one `ResolveApprovalBatch` RPC.
pub fn resolve_secret_batch(s: &mut State, batch_id: &str, allow_selected: bool) {
    let Some(batch) = get_secret_batch(batch_id) else {
        return;
    };
    let (decisions, session_allow) = build_batch_decisions(s, &batch, allow_selected);
    resolve_approval_batch(s, decisions, session_allow);
}

/// Request an explanation for a group or single approval (`ExplainApprovals` RPC).
pub fn request_explain_group(
    s: &mut State,
    group_id: String,
    approval_ids: Vec<String>,
    force: bool,
) {
    let req = ExplainApprovalsRequest {
        approval_ids,
        force: Some(force),
        group_id: Some(group_id),
        mode: Some(ExplainRequestMode::Group),
    };
    s.rpc.call::<ExplainApprovals>((req,), |_s, _res, _tx| {});
}

pub fn request_explain_single(s: &mut State, approval_id: String, force: bool) {
    let req = ExplainApprovalsRequest {
        approval_ids: vec![approval_id],
        force: Some(force),
        group_id: None,
        mode: Some(ExplainRequestMode::Each),
    };
    s.rpc.call::<ExplainApprovals>((req,), |_s, _res, _tx| {});
}

/// Answer a pending `ask_user` prompt (`AnswerAsk` RPC). Pass `None` to dismiss.
pub fn answer_ask(s: &mut State, id: String, answers: Option<Vec<Answer>>) {
    s.rpc.call::<AnswerAsk>((id, answers), |_s, _res, _tx| {});
}

/// Answer a pending browser element form (`AnswerElementForm` RPC).
pub fn answer_element_form(
    s: &mut State,
    id: String,
    answer: ElementFormAnswer,
    session_id: Option<String>,
) {
    s.rpc.call::<AnswerElementForm>(
        (id, answer, session_id),
        |_s, _res, _tx| {},
    );
}

/// Answer a pending secret request (`AnswerSecret` RPC).
pub fn answer_secret(
    s: &mut State,
    id: String,
    value: Option<String>,
    fields: Option<BTreeMap<String, String>>,
    expires_secs: Option<u64>,
    destination: Option<SecretsDestination>,
) {
    s.rpc.call::<AnswerSecret>(
        (id, value, fields, expires_secs, destination),
        |_s, _res, _tx| {},
    );
}

/// Answer a pending external vault unlock prompt (`AnswerUnlock` RPC).
pub fn answer_unlock(s: &mut State, id: String, password: Option<String>) {
    s.rpc
        .call::<AnswerUnlock>((id, password), |_s, _res, _tx| {});
}

// ---------------------------------------------------------------------------
// Helpers to keep `SessionSlice` activity & rows in sync
// ---------------------------------------------------------------------------

fn sync_session_prompt_activity(s: &mut State, session_id: &str) {
    let has_approval = s
        .session
        .approvals
        .values()
        .any(|a| a.session_id == session_id);
    let has_ask = s.session.asks.values().any(|a| a.session_id == session_id);

    if let Some(slice) = s.session.slices.get_mut(session_id) {
        if has_approval {
            slice.activity = SessionActivity::WaitingApproval;
        } else if has_ask {
            slice.activity = SessionActivity::WaitingAsk;
        } else if matches!(
            slice.activity,
            SessionActivity::WaitingApproval | SessionActivity::WaitingAsk
        ) {
            slice.activity = if slice.running {
                SessionActivity::Thinking
            } else {
                SessionActivity::Idle
            };
        }
    }
}

fn rebuild_if_loaded(s: &mut State, session_id: &str) {
    if s.session.slices.contains_key(session_id) {
        crate::session::store::rebuild_rows(s, session_id, false);
    }
}
