//! `Approval` actor, registered as [`crate::APPROVAL_ACTOR`]. Publishes
//! [`ApprovalRequested`] and waits for a [`Resolve`] from any UI.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use kameo::message::{Context, Message};
use kameo::reply::DelegatedReply;
use runtime::{Runtime, SessionId};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::Risk;
use crate::journal::{
    Answerer, Journal, QuestionKind, QuestionRow, QuestionState, WaitKind, WaitRow,
};

/// Correlates a request with its resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(transparent)]
pub struct ApprovalId(pub uuid::Uuid);

/// 210 §7.2: the approval row a gated call passed, visible to the tool body it admitted (a
/// share records it as `approved_by`). `surface` says who could answer: `owner` for a
/// human-only row (only the owner in person resolves it), `human` otherwise.
// TODO(210-M2): the surface that actually answered (desktop, web, tui, slack, …); `Resolve`
// does not carry it yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approved {
    /// The approval row.
    pub id: ApprovalId,
    /// `owner` or `human`.
    pub surface: &'static str,
}

/// 232 §9 / B8: identity of the approved tool call scoped alongside [`Approved`] so
/// internal RPC handlers (e.g. `set_session_environments`) can restrict tool-scope
/// authorization to the exact approved tool and arguments (e.g. `env_request` naming the
/// same environment and session) without modifying [`Approved`]'s fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedCall {
    /// Session the approved tool call ran in.
    pub session: SessionId,
    /// Tool name (e.g. `"env_request"`).
    pub tool: String,
    /// Raw arguments approved by the user.
    pub args: serde_json::Value,
}

tokio::task_local! {
    static APPROVED: Approved;
    static APPROVED_CALL: ApprovedCall;
}

/// Run `fut` under the approval it passed; `None` runs it bare. Task-locals do not cross
/// `spawn`: wrap the future you spawn.
pub async fn approved_scope<F: Future>(approved: Option<Approved>, fut: F) -> F::Output {
    match approved {
        Some(a) => APPROVED.scope(a, fut).await,
        None => fut.await,
    }
}

/// Run `fut` under both the [`Approved`] row and its [`ApprovedCall`] metadata.
pub async fn approved_call_scope<F: Future>(
    approved: Option<Approved>,
    call: Option<ApprovedCall>,
    fut: F,
) -> F::Output {
    match (approved, call) {
        (Some(a), Some(c)) => APPROVED.scope(a, APPROVED_CALL.scope(c, fut)).await,
        (Some(a), None) => APPROVED.scope(a, fut).await,
        (None, Some(c)) => APPROVED_CALL.scope(c, fut).await,
        (None, None) => fut.await,
    }
}

/// The approval the running tool call passed; `None` for an ungated call or outside a body.
#[must_use]
pub fn approved() -> Option<Approved> {
    APPROVED.try_with(Clone::clone).ok()
}

/// The approved tool call metadata for the running tool body, if any.
#[must_use]
pub fn approved_call() -> Option<ApprovedCall> {
    APPROVED_CALL.try_with(Clone::clone).ok()
}

/// Human answer. A `kameo::Reply` so [`crate::ExternalApproval`] can answer with it directly.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// Run it.
    Allow,
    /// Refuse; the model sees an error.
    Deny,
}

/// Event: a tool call is waiting on a human. Every UI subscribes.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct ApprovalRequested {
    /// Use in [`Resolve`].
    pub id: ApprovalId,
    /// Owning session.
    pub session: SessionId,
    /// Tool name.
    pub tool: String,
    /// Raw arguments; UIs format these per tool (shell: `command`).
    pub args: serde_json::Value,
    /// Risk class that triggered the ask.
    pub risk: Risk,
    /// 210 §7.2 (D10): only the owner, in person, may answer: every client renders an
    /// owner-only card ("only you can answer"), a chat channel accepts only the owner's
    /// click, and [`ResolveBy`] with any answerer but [`Answerer::Human`] is refused.
    #[serde(default)]
    pub human_only: bool,
    /// 219 §2.3: the tool is marked always ask: a human must answer, even with approvals
    /// off. [`ResolveBy`] with any answerer but [`Answerer::Human`] is refused and the double
    /// skips the card. Unlike `human_only`, any human surface may answer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub always_ask: bool,
    /// Why the call is always ask (set exactly when `always_ask` is): the marked entries that
    /// matched, or the mandatory gate. Cards name it so an always-ask prompt with approvals
    /// off is never unexplained (a `shell` reading a Bitwarden secret asks because of
    /// `secret:bw/<conn>:read`, not because `shell` is marked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub always_ask_why: Option<AlwaysAskWhy>,
    /// Secret references read by this call (metadata only; never carries values or lengths).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_reads: Vec<crate::secrets::SecretReadRef>,
    /// Root session of the session tree this call belongs to (for grouping main + subagent batches).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_session: Option<SessionId>,
    /// Absolute Unix ms deadline when this approval times out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub deadline_ms: Option<u64>,
    /// 251 §5: the chat-share guest whose turn raised this call ("asked while answering Ana").
    /// The card still goes to the owner only; the double never answers it ([`ResolveBy`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub requested_by: Option<ChatGuest>,
}

/// 251: a guest of a chat share — on the user rows they wrote (`messages.peer.guest`) and on
/// the approvals their turn raised ([`ApprovalRequested::requested_by`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ChatGuest {
    /// The chat share id.
    pub share: String,
    /// `g_` + 8 hex, random per join.
    pub guest: String,
    /// The display name the guest picked.
    pub name: String,
}

/// `ask` → `()` (251 §5): the chat-share guest whose turn runs in `session` now; `None` when it
/// ends. Approvals and `ask_user` questions the session raises meanwhile carry it
/// (`requested_by`) and answer only to a human.
#[derive(Clone, Debug)]
pub struct SetTurnGuest {
    /// The shared chat.
    pub session: SessionId,
    /// The guest; `None` clears.
    pub guest: Option<ChatGuest>,
}

/// `ask` → `()` (251 §5): `session` is a subagent a chat-share guest's turn spawned (or one
/// below it), for its whole life: its approvals and `ask_user` questions name the guest and
/// answer only to a human, as the turn's own do.
#[derive(Clone, Debug)]
pub struct SetSubagentGuest {
    /// The subagent.
    pub session: SessionId,
    /// The guest whose turn spawned it.
    pub guest: ChatGuest,
}

/// `ask` → `Option<ChatGuest>` (251 §5): the chat-share guest `session` acts for now — its
/// running guest turn's ([`SetTurnGuest`]) or, for a subagent a guest turn spawned, that
/// turn's guest ([`SetSubagentGuest`]).
#[derive(Clone, Copy, Debug)]
pub struct GuestOf(pub SessionId);

/// 251 §5: who a session acts for, as the approval and ask actors each keep it.
#[derive(Default)]
pub(crate) struct Guests {
    turn: HashMap<SessionId, ChatGuest>,
    subagent: HashMap<SessionId, ChatGuest>,
}

impl Guests {
    /// The guest `session` acts for: its guest turn's, else its spawning guest turn's.
    pub(crate) fn of(&self, session: SessionId) -> Option<&ChatGuest> {
        self.turn
            .get(&session)
            .or_else(|| self.subagent.get(&session))
    }

    pub(crate) fn set_turn(&mut self, m: SetTurnGuest) {
        match m.guest {
            Some(g) => self.turn.insert(m.session, g),
            None => self.turn.remove(&m.session),
        };
    }

    pub(crate) fn set_subagent(&mut self, m: SetSubagentGuest) {
        self.subagent.insert(m.session, m.guest);
    }
}

/// Why a call is always ask (219 §2.2, 221 D10): it raises a card even with approvals off,
/// and only a human may answer it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AlwaysAskWhy {
    /// Always-ask entries (`tools.always_ask` or a chat's list) that name the tool, its MCP
    /// server (`mcp:<server>`), or an external secret connection the call reads or writes
    /// (`secret:<backend>/<conn>:<direction>`). Sorted. Removing them stops the prompt.
    Entries {
        /// The matching entries.
        entries: Vec<String>,
    },
    /// The call writes theuth's own `config.yaml` or `mcp/config.yaml` (219 §2.4). Mandatory.
    ConfigWrite,
    /// An MCP-admin tool while any always-ask entry applies, so re-registering a server cannot
    /// shed its marks (219 §2.4). Mandatory while entries exist.
    McpAdmin,
    /// The chat's stored always-ask list could not be read, so every `Mutating` or riskier
    /// call asks until it is (219 §3.2). Mandatory.
    Unreadable,
    /// One or more active session environments used by this call require human approval
    /// (232 §6, owner decision 2026-12-04).
    Environment {
        /// Name of the primary (strictest) active environment enforcing the policy (kept for wire
        /// compatibility).
        name: String,
        /// All active environments used by this call, in activation order.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        envs: Vec<String>,
    },
}

/// One line for a card or a chat-channel message: what makes the call always ask.
impl std::fmt::Display for AlwaysAskWhy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Entries { entries } => write!(f, "marked {}", entries.join(", ")),
            Self::ConfigWrite => f.write_str("writes theuth's own config"),
            Self::McpAdmin => f.write_str("changes MCP servers while always-ask entries exist"),
            Self::Unreadable => f.write_str("this chat's always-ask list could not be read"),
            Self::Environment { name, envs } => {
                if envs.len() > 1 {
                    write!(f, "environments {}", envs.join(", "))
                } else {
                    write!(f, "environment {name}")
                }
            }
        }
    }
}

impl ApprovalRequested {
    /// A chat channel's suffix on the tool line: empty, or ` · always ask (<why>)`.
    #[must_use]
    pub fn always_ask_note(&self) -> String {
        match (&self.always_ask_why, self.always_ask) {
            (Some(why), _) => format!(" · always ask ({why})"),
            (None, true) => " · always ask".to_owned(),
            (None, false) => String::new(),
        }
    }
}

impl wire::WireEvent for ApprovalRequested {
    const TOPIC: &'static str = "tools.approval-requested";
    const VERSION: u32 = 1;
    /// Reviewed metadata only: `secret_reads` holds canonical secret IDs/labels/source kinds,
    /// never values or lengths.
    const REVIEWED_PUBLIC: &'static [&'static str] = &["ApprovalRequested.secret_reads"];
}

/// Event: a request was answered (by a human or by timeout). UIs dismiss
/// their prompt on this.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct ApprovalResolved {
    /// The request.
    pub id: ApprovalId,
    /// Outcome.
    pub decision: Decision,
    /// True when nobody answered in time.
    pub timed_out: bool,
    /// 207: the user left the call to the agent (Attention dismiss): not run; `decision` is `deny`, `timed_out` false.
    #[serde(default)]
    pub dismissed: bool,
    /// Optional human-supplied reason (e.g. `"excluded by owner"` from batch approval).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl wire::WireEvent for ApprovalResolved {
    const TOPIC: &'static str = "tools.approval-resolved";
    const VERSION: u32 = 1;
}

/// Event (183 §4.5 / §12.2): approval prompts were switched on the engine that applies them —
/// for `session` (its pin set or cleared) or, with `None`, that engine's global
/// `tools.approvals`. `state` is that engine's reading after the change, exactly what
/// `get_approvals(session)` answers there, so a client writes it into its view instead of
/// keeping a copy of its own. A viewer of a session owned elsewhere gets it relayed from the
/// owner (the session's `Watch` stream), so every client of every engine shows the mode the
/// owner gates by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct ApprovalsChanged {
    /// The session whose pin changed; `None` for the engine's global switch.
    pub session: Option<SessionId>,
    /// The switches after the change, as `get_approvals(session)` reads them.
    pub state: crate::ApprovalsState,
}

impl wire::WireEvent for ApprovalsChanged {
    const TOPIC: &'static str = "tools.approvals-changed";
    const VERSION: u32 = 1;
    /// Reviewed: `pin` is the session's approval pin (`on`/`off`/inherit), not a PIN code.
    const REVIEWED_PUBLIC: &'static [&'static str] = &["ApprovalsChanged.state.pin"];

    /// Every subscription gets it: a pin on an ancestor (or the global switch) changes the
    /// effective value of sessions the event does not name.
    fn policy(json: &serde_json::Value) -> wire::EventPolicy {
        wire::EventPolicy {
            always_wanted: true,
            ..wire::EventPolicy::legacy_fields(json)
        }
    }
}

impl Message<ApprovalsChanged> for Approval {
    type Reply = ();

    /// The registry's notice of a switch (it holds no runtime): published on this engine's bus.
    async fn handle(&mut self, ev: ApprovalsChanged, _: &mut Context<Self, Self::Reply>) {
        self.rt.publish(ev).await;
    }
}

/// State of an approval (single or group) explanation (design doc 239).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalExplainState {
    /// Model call is in flight (UI shows shimmer).
    Explaining,
    /// Explanation succeeded (`text` is populated; `caution` / `outliers` optional).
    Ready,
    /// Skipped as obvious (no model call, no line).
    Obvious,
    /// Model call failed or timed out (`error` carries the short message; UI offers Retry).
    Failed,
    /// Approval was decided while explaining; in-flight call cancelled.
    Cancelled,
}

/// One outlier call picked out by a group explanation (design doc 239).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ApprovalOutlier {
    /// 0-based index into the requested `approval_ids` slice.
    pub index: u32,
    /// Exact approval id of the flagged call.
    pub approval_id: ApprovalId,
    /// One-sentence plain-language explanation of what this outlier does.
    pub text: String,
    /// Optional short caution prefix (e.g. "Public", "Production", "Deletes", "Outside this repo", "Network").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub caution: Option<String>,
}

/// Event: explanation update for a single approval or an approval group (design doc 239).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct ApprovalExplained {
    /// Single approval UUID (as string) OR group id (`group:<root>:<tool>:<risk>:<seq>`).
    pub id: String,
    /// Owning (or root) session for stream filtering and mesh relay.
    pub session: SessionId,
    /// Set when this event explains a group (`Some(group_id)`); `None` for a single approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub group_id: Option<String>,
    /// Lifecycle state (maps to mock states 1–6).
    pub state: ApprovalExplainState,
    /// One plain-language sentence (present when `state == Ready`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub text: Option<String>,
    /// Optional caution prefix (e.g. "Public", "Production", "Outside this repo", "Deletes", "Network").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub caution: Option<String>,
    /// Short error text when `state == Failed` (e.g. "model timed out").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub error: Option<String>,
    /// Source label shown muted on the card (e.g. "title model" or "title model · 1 call").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub source: Option<String>,
    /// Group explanations only: outlier calls that don't fit the group's pattern.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub outliers: Vec<ApprovalOutlier>,
    /// 248 §6.2: plain-language consequence if allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub on_allow: Option<String>,
    /// 248 §6.2: plain-language consequence if denied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub on_deny: Option<String>,
}

impl wire::WireEvent for ApprovalExplained {
    const TOPIC: &'static str = "tools.approval-explained";
    const VERSION: u32 = 1;
}

/// `ask` → `bool`: true if the id was pending and is now resolved. A human
/// answer; the double answers with [`ResolveBy`] (126 §4.3).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Resolve {
    /// The request.
    pub id: ApprovalId,
    /// The answer.
    pub decision: Decision,
}

/// [`Resolve`] with an optional reason (e.g. `"excluded by owner"` from batch resolution).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResolveWithReason {
    /// The request.
    pub id: ApprovalId,
    /// The answer.
    pub decision: Decision,
    /// Optional reason included in `ApprovalResolved` and denial error text.
    pub reason: Option<String>,
}

/// `ask` → `Option<bool>`: whether pending approval `0` is `human_only`; `None` if not pending.
#[derive(Clone, Copy, Debug)]
pub struct IsHumanOnly(pub ApprovalId);

/// [`Resolve`] naming who answers (126 §4.3): the double's L2/L3 answer
/// settles the row with `answered_by = double`; everything else is as for
/// a human `Resolve`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ResolveBy {
    /// The request.
    pub id: ApprovalId,
    /// The answer.
    pub decision: Decision,
    /// Who answers.
    pub by: Answerer,
}

/// 207: `ask` → `bool` (true when it was pending): the user leaves this call to the agent — it is not run.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Dismiss {
    /// The request.
    pub id: ApprovalId,
}

/// Registry → approval: publish [`ApprovalRequested`] and wait for a
/// [`Resolve`] or the timeout. `ask` → [`ApprovalResolved`] (timeout = `Deny`).
#[derive(Clone, Debug)]
pub struct RequestApproval {
    /// Owning session.
    pub session: SessionId,
    /// Tool name.
    pub tool: String,
    /// Raw arguments.
    pub args: serde_json::Value,
    /// Risk class.
    pub risk: Risk,
    /// The gated tool call (109 §6.1: the `questions.tool_call_id`); `None`
    /// for an external approval that belongs to no call.
    pub call_id: Option<String>,
    /// 219 §2.3: the call is always ask, and why; the card carries `always_ask: true` and
    /// `always_ask_why`.
    pub always_ask: Option<AlwaysAskWhy>,
    /// Secret reads metadata for batch grouping and secret chips (never values/lengths).
    pub secret_reads: Vec<crate::secrets::SecretReadRef>,
    /// Root session of the session tree (for grouping main + subagent approvals).
    pub root_session: Option<SessionId>,
}

/// 210 §7.2: [`RequestApproval`] for a [`crate::Tool::HUMAN_ONLY`] tool. Same reply; the
/// card carries `human_only: true` and only a human [`Resolve`] / [`ResolveBy`] answers it.
/// The registry sends it for every human-only call; other senders keep [`RequestApproval`].
#[derive(Clone, Debug)]
pub struct RequestHumanOnly(pub RequestApproval);

/// 109 §6.2 (D-call): a stored `answered` row for a `planned` call the
/// engine died before starting. `tell` before the call replays; the next
/// [`RequestApproval`] for `(session, call_id)` resolves with `decision`
/// without asking again, except (219 §2.3) an always-ask request whose stored
/// answer did not come from [`Answerer::Human`]: that one raises its card.
#[derive(Clone, Debug)]
pub struct HonourAnswer {
    /// The asking session.
    pub session: SessionId,
    /// The call the answer was given for.
    pub call_id: String,
    /// The stored answer.
    pub decision: Decision,
    /// 207: the stored answer was a dismissal (`decision` is `Deny`): the
    /// replay resolves as dismissed.
    pub dismissed: bool,
    /// The row's `answered_by` (`None` on a row from before it was recorded).
    pub answered_by: Option<Answerer>,
}

/// Internal: drop a pending entry whose waiter gave up.
struct Expire(ApprovalId);

/// Internal: the asker of a pending entry went away (its `ask` future was dropped: an RPC
/// caller that timed out, a cancelled call). Nobody would act on an answer any more, so the
/// card is withdrawn instead of accepting an `Allow` that does nothing (210 E2E1 finding 7).
struct Gone(ApprovalId);

/// 207: what the parked call is told: a decision (with optional reason), or that the user left it
/// to the agent.
enum Verdict {
    Decided(Decision, Option<String>),
    Dismissed,
}

/// The asker's reply sender, shared by the waiter (which watches it close and answers on it)
/// and [`Approval::resolve`] (which refuses to record an answer nobody will act on). `None`
/// inside for a `tell` sender.
type Asker = Arc<parking_lot::Mutex<Option<kameo::reply::BoxReplySender>>>;

/// One unanswered request: the card, its journal row and the waiter.
struct Pending {
    requested: ApprovalRequested,
    row: QuestionRow,
    tx: oneshot::Sender<Verdict>,
    asker: Asker,
}

/// The approval actor.
#[derive(kameo::Actor)]
pub struct Approval {
    rt: Runtime,
    timeout: Duration,
    pending: HashMap<ApprovalId, Pending>,
    /// [`HonourAnswer`]s not yet consumed by their call's replay: the
    /// decision, whether it was a dismissal (207) and who gave it.
    honoured: HashMap<(SessionId, String), (Decision, bool, Option<Answerer>)>,
    /// 109 §6.1: the journal seam the `questions` rows go through.
    pub(crate) journal: Arc<dyn Journal>,
    /// 251 §5: who each session acts for ([`SetTurnGuest`], [`SetSubagentGuest`]).
    guests: Guests,
}

impl Approval {
    /// Build with the runtime (for publishing) and the human timeout.
    pub fn new(rt: Runtime, timeout: Duration) -> Self {
        Self {
            rt,
            timeout,
            pending: HashMap::new(),
            honoured: HashMap::new(),
            journal: Arc::new(crate::NoopJournal),
            guests: Guests::default(),
        }
    }

    /// Journal a pending row's end: the `questions` row leaves `pending`
    /// and the call's `waits(question)` row goes (§4.4). `answer` is the
    /// stored JSON (the bare `Decision`, or 207's `"dismissed"`); `by` names
    /// who answered (126 §4.3); `None` on a timeout.
    async fn settle(
        &self,
        mut row: QuestionRow,
        state: QuestionState,
        answer: Option<serde_json::Value>,
        by: Option<Answerer>,
    ) {
        row.state = state;
        row.answered_at = Some(Utc::now());
        row.answer = answer;
        row.answered_by = by;
        if let Some(call) = &row.tool_call_id {
            self.journal.wait(None, row.session, call).await;
        }
        self.journal.question(row).await;
    }

    /// Deliver `decision` (and optional `reason`) to the parked call and settle the row; `false`
    /// when `id` was not pending.
    async fn resolve(
        &mut self,
        id: ApprovalId,
        decision: Decision,
        by: Answerer,
        reason: Option<String>,
    ) -> bool {
        let Some(p) = self.pending.remove(&id) else {
            return false;
        };
        // The asker went away before its waiter noticed (210 FIX4 #15): nobody would act on
        // this answer, so the card is withdrawn as for [`Gone`] instead of recording it.
        if p.asker.lock().as_ref().is_some_and(|t| t.is_closed()) {
            let _ = p.tx.send(Verdict::Dismissed);
            if p.row.tool_call_id.is_none() {
                self.settle(p.row, QuestionState::TimedOut, None, None)
                    .await;
            }
            return false;
        }
        let delivered = p.tx.send(Verdict::Decided(decision, reason)).is_ok();
        self.settle(
            p.row,
            QuestionState::Answered,
            Some(serde_json::json!(decision)),
            Some(by),
        )
        .await;
        delivered
    }
}

impl Message<crate::InstallJournal> for Approval {
    type Reply = ();

    async fn handle(&mut self, m: crate::InstallJournal, _: &mut Context<Self, Self::Reply>) {
        self.journal = m.0;
    }
}

impl Message<HonourAnswer> for Approval {
    type Reply = ();

    async fn handle(&mut self, m: HonourAnswer, _: &mut Context<Self, Self::Reply>) {
        self.honoured.insert(
            (m.session, m.call_id),
            (m.decision, m.dismissed, m.answered_by),
        );
    }
}

impl Approval {
    /// [`RequestApproval`] and [`RequestHumanOnly`]: publish the card and park the waiter.
    async fn request(
        &mut self,
        m: RequestApproval,
        human_only: bool,
        ctx: &mut Context<Self, DelegatedReply<ApprovalResolved>>,
    ) -> DelegatedReply<ApprovalResolved> {
        let (reply, tx) = ctx.reply_sender();
        let id = ApprovalId(uuid::Uuid::now_v7());
        // 219 §2.3: the stored answer of a call that is always ask or reads secrets counts only
        // if a human gave it; otherwise it is dropped and the card is raised. 251 §5: so does
        // the stored answer of a call a chat-share guest's turn raised.
        let guest_turn = self.guests.of(m.session).is_some();
        if let Some((decision, dismissed, _)) = m
            .call_id
            .as_ref()
            .and_then(|c| self.honoured.remove(&(m.session, c.clone())))
            .filter(|(_, _, by)| {
                (m.always_ask.is_none() && m.secret_reads.is_empty() && !guest_turn)
                    || *by == Some(Answerer::Human)
            })
        {
            // 109 §6.2: the user already answered this call; no second card.
            if let Some(tx) = tx {
                tx.send(ApprovalResolved {
                    id,
                    decision,
                    timed_out: false,
                    dismissed,
                    reason: None,
                });
            }
            return reply;
        }
        let (dtx, drx) = oneshot::channel();
        let asked_at = Utc::now();
        let deadline = asked_at + self.timeout;
        let deadline_ms = u64::try_from(deadline.timestamp_millis()).ok();
        let requested = ApprovalRequested {
            id,
            session: m.session,
            tool: m.tool,
            args: m.args,
            risk: m.risk,
            human_only,
            always_ask: m.always_ask.is_some(),
            always_ask_why: m.always_ask,
            secret_reads: m.secret_reads,
            root_session: m.root_session,
            deadline_ms,
            requested_by: self.guests.of(m.session).cloned(),
        };
        let row = QuestionRow {
            id: id.0.to_string(),
            session: m.session,
            tool_call_id: m.call_id,
            kind: QuestionKind::Approval,
            payload: serde_json::json!(requested),
            state: QuestionState::Pending,
            asked_at,
            deadline,
            answered_at: None,
            answer: None,
            answered_by: None,
        };
        self.journal.question(row.clone()).await;
        if let Some(call) = &row.tool_call_id {
            self.journal
                .wait(
                    Some(WaitRow {
                        session: m.session,
                        tool_call_id: call.clone(),
                        kind: WaitKind::Question,
                        target: row.id.clone(),
                        deadline: Some(deadline),
                        payload: serde_json::json!({}),
                    }),
                    m.session,
                    call,
                )
                .await;
        }
        // The raw sender, so the waiter can watch for its asker going away.
        let asker: Asker = Arc::new(parking_lot::Mutex::new(
            tx.map(kameo::reply::ReplySender::boxed),
        ));
        self.pending.insert(
            id,
            Pending {
                requested: requested.clone(),
                row,
                tx: dtx,
                asker: asker.clone(),
            },
        );
        let rt = self.rt.clone();
        let timeout = self.timeout;
        let me = ctx.actor_ref().clone();
        tokio::spawn(async move {
            rt.publish(requested).await;
            let asker_gone = std::future::poll_fn(|cx| match asker.lock().as_mut() {
                Some(tx) => tx.poll_closed(cx),
                None => std::task::Poll::Pending,
            });
            let (decision, timed_out, dismissed, reason) = tokio::select! {
                r = tokio::time::timeout(timeout, drx) => match r {
                    Ok(Ok(Verdict::Decided(d, reason))) => (d, false, false, reason),
                    // 207: left to the agent: not run.
                    Ok(Ok(Verdict::Dismissed)) => (Decision::Deny, false, true, None),
                    // Sender dropped: actor died; treat as deny.
                    Ok(Err(_)) => (Decision::Deny, false, false, None),
                    Err(_) => {
                        let _ = me.ask(Expire(id)).await;
                        (Decision::Deny, true, false, None)
                    }
                },
                // Withdrawn: `dismissed` (not run, nobody to tell), so every surface drops it.
                () = asker_gone => {
                    let _ = me.ask(Gone(id)).await;
                    (Decision::Deny, false, true, None)
                }
            };
            let resolved = ApprovalResolved {
                id,
                decision,
                timed_out,
                dismissed,
                reason,
            };
            rt.publish(resolved.clone()).await;
            if let Some(tx) = asker.lock().take() {
                let _ = tx.send(Ok(Box::new(resolved) as kameo::message::BoxReply));
            }
        });
        reply
    }
}

impl Message<RequestApproval> for Approval {
    type Reply = DelegatedReply<ApprovalResolved>;

    async fn handle(
        &mut self,
        m: RequestApproval,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.request(m, false, ctx).await
    }
}

impl Message<RequestHumanOnly> for Approval {
    type Reply = DelegatedReply<ApprovalResolved>;

    async fn handle(
        &mut self,
        m: RequestHumanOnly,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.request(m.0, true, ctx).await
    }
}

impl Message<Resolve> for Approval {
    type Reply = bool;

    /// Every caller of `Resolve` is recorded as [`Answerer::Human`], including the RPC
    /// `resolve_approval` (`crates/tasks/src/rpc_hub.rs`). 210 §7.2 residual, stated plainly:
    /// the RPC token is the file `<data_dir>/token`, so an agent whose shell runs unapproved
    /// can read it and resolve its own human-only row (`osascript` from such a shell is the
    /// same residual). The guarantee holds while shell commands are approved or sandboxed;
    /// Settings warns when sharing is on and approvals are off.
    /// TODO(210-M4): presence-bound resolution (P2): a signature by an owner device key
    /// unlocked by Touch ID or a console prompt.
    async fn handle(&mut self, m: Resolve, _: &mut Context<Self, Self::Reply>) -> bool {
        self.resolve(m.id, m.decision, Answerer::Human, None).await
    }
}

impl Message<ResolveWithReason> for Approval {
    type Reply = bool;

    async fn handle(&mut self, m: ResolveWithReason, _: &mut Context<Self, Self::Reply>) -> bool {
        self.resolve(m.id, m.decision, Answerer::Human, m.reason)
            .await
    }
}

impl Message<IsHumanOnly> for Approval {
    type Reply = Option<bool>;

    async fn handle(&mut self, m: IsHumanOnly, _: &mut Context<Self, Self::Reply>) -> Option<bool> {
        self.pending.get(&m.0).map(|p| p.requested.human_only)
    }
}

impl Message<ResolveBy> for Approval {
    type Reply = bool;

    /// 210 §7.2: a human-only row answers only to [`Answerer::Human`]; any other answerer
    /// (the double) is refused with `false` and the row stays pending for the owner. 219
    /// §2.3: so does an always-ask row (any human may answer it). Secret-read approvals also
    /// require a human answer, and so (251 §5) does a row a chat-share guest's turn raised.
    async fn handle(&mut self, m: ResolveBy, _: &mut Context<Self, Self::Reply>) -> bool {
        if m.by != Answerer::Human
            && self.pending.get(&m.id).is_some_and(|p| {
                p.requested.human_only
                    || p.requested.always_ask
                    || !p.requested.secret_reads.is_empty()
                    || p.requested.requested_by.is_some()
            })
        {
            tracing::warn!(id = ?m.id, by = ?m.by, "refused: a human-only, always-ask, secret-read or guest-turn approval answers only to a human");
            return false;
        }
        self.resolve(m.id, m.decision, m.by, None).await
    }
}

impl Message<SetTurnGuest> for Approval {
    type Reply = ();

    async fn handle(&mut self, m: SetTurnGuest, _: &mut Context<Self, Self::Reply>) {
        self.guests.set_turn(m);
    }
}

impl Message<SetSubagentGuest> for Approval {
    type Reply = ();

    async fn handle(&mut self, m: SetSubagentGuest, _: &mut Context<Self, Self::Reply>) {
        self.guests.set_subagent(m);
    }
}

impl Message<GuestOf> for Approval {
    type Reply = Option<ChatGuest>;

    async fn handle(
        &mut self,
        m: GuestOf,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<ChatGuest> {
        self.guests.of(m.0).cloned()
    }
}

/// An actor's answer error, or `None` when the actor is no longer running (it raises no card
/// then, as when none is registered).
fn running_err<M, E: std::fmt::Display>(
    e: kameo::error::SendError<M, E>,
    what: &str,
) -> Option<String> {
    match e {
        kameo::error::SendError::ActorNotRunning(_) => None,
        e => Some(format!("{what}: {e}")),
    }
}

/// [`SetTurnGuest`] on the registered approval and ask actors; `Ok` for one that does not run
/// (no card can be raised there).
pub async fn set_turn_guest(session: SessionId, guest: Option<ChatGuest>) -> Result<(), String> {
    let m = SetTurnGuest { session, guest };
    if let Ok(Some(approval)) = kameo::actor::ActorRef::<Approval>::lookup(crate::APPROVAL_ACTOR)
        && let Err(e) = approval.ask(m.clone()).await
        && let Some(e) = running_err(e, "turn guest")
    {
        return Err(e);
    }
    if let Ok(Some(ask)) = kameo::actor::ActorRef::<crate::AskUser>::lookup(crate::ASK_ACTOR)
        && let Err(e) = ask.ask(m).await
        && let Some(e) = running_err(e, "turn guest")
    {
        return Err(e);
    }
    Ok(())
}

/// [`SetSubagentGuest`] on the registered approval and ask actors; `Ok` for one that does not
/// run.
pub async fn set_subagent_guest(session: SessionId, guest: ChatGuest) -> Result<(), String> {
    let m = SetSubagentGuest { session, guest };
    if let Ok(Some(approval)) = kameo::actor::ActorRef::<Approval>::lookup(crate::APPROVAL_ACTOR)
        && let Err(e) = approval.ask(m.clone()).await
        && let Some(e) = running_err(e, "subagent guest")
    {
        return Err(e);
    }
    if let Ok(Some(ask)) = kameo::actor::ActorRef::<crate::AskUser>::lookup(crate::ASK_ACTOR)
        && let Err(e) = ask.ask(m).await
        && let Some(e) = running_err(e, "subagent guest")
    {
        return Err(e);
    }
    Ok(())
}

/// [`GuestOf`] on the registered approval actor. `Err` when it cannot answer (a caller that
/// gates on it fails closed); `Ok(None)` when none runs.
pub async fn guest_of(session: SessionId) -> Result<Option<ChatGuest>, String> {
    let Ok(Some(approval)) = kameo::actor::ActorRef::<Approval>::lookup(crate::APPROVAL_ACTOR)
    else {
        return Ok(None);
    };
    match approval.ask(GuestOf(session)).await {
        Ok(g) => Ok(g),
        Err(e) => running_err(e, "guest of").map_or(Ok(None), Err),
    }
}

impl Message<Dismiss> for Approval {
    type Reply = bool;

    /// 207: the parked call is not run; the row settles `answered` with
    /// `"dismissed"` by the human.
    async fn handle(&mut self, m: Dismiss, _: &mut Context<Self, Self::Reply>) -> bool {
        self.dismiss(m.id).await
    }
}

impl Approval {
    async fn dismiss(&mut self, id: ApprovalId) -> bool {
        let Some(p) = self.pending.remove(&id) else {
            return false;
        };
        let delivered = p.tx.send(Verdict::Dismissed).is_ok();
        self.settle(
            p.row,
            QuestionState::Answered,
            Some(serde_json::json!("dismissed")),
            Some(Answerer::Human),
        )
        .await;
        delivered
    }
}

/// `ask` → how many pending cards for `tool` were dismissed (210 §7.4: Stop all and the
/// switch turned off withdraw every pending `share_publish` card, so a late `Allow` cannot
/// publish after them). Each settles as a [`Dismiss`] would.
#[derive(Clone, Debug)]
pub struct DismissTool(pub String);

impl Message<DismissTool> for Approval {
    type Reply = usize;

    async fn handle(&mut self, m: DismissTool, _: &mut Context<Self, Self::Reply>) -> usize {
        let ids: Vec<ApprovalId> = self
            .pending
            .iter()
            .filter(|(_, p)| p.requested.tool == m.0)
            .map(|(id, _)| *id)
            .collect();
        let mut n = 0;
        for id in ids {
            n += usize::from(self.dismiss(id).await);
        }
        n
    }
}

/// [`DismissTool`] on the registered approval actor; `0` when none runs.
pub async fn dismiss_tool(tool: &str) -> usize {
    let Ok(Some(approval)) = kameo::actor::ActorRef::<Approval>::lookup(crate::APPROVAL_ACTOR)
    else {
        return 0;
    };
    approval
        .ask(DismissTool(tool.to_owned()))
        .await
        .unwrap_or(0)
}

impl Message<Expire> for Approval {
    type Reply = ();

    async fn handle(&mut self, m: Expire, _: &mut Context<Self, Self::Reply>) {
        if let Some(p) = self.pending.remove(&m.0) {
            self.settle(p.row, QuestionState::TimedOut, None, None)
                .await;
        }
    }
}

impl Message<Gone> for Approval {
    type Reply = ();

    /// The row leaves `pending`: an RPC row (no call) is settled `timed_out` with no answer;
    /// a tool call's row is left to the call's own journal (a resume re-asks it, 109 §6.2), as
    /// for [`ForgetSession`].
    async fn handle(&mut self, m: Gone, _: &mut Context<Self, Self::Reply>) {
        if let Some(p) = self.pending.remove(&m.0)
            && p.row.tool_call_id.is_none()
        {
            self.settle(p.row, QuestionState::TimedOut, None, None)
                .await;
        }
    }
}

/// 183 R1 (H1): `ask` — `session` left this engine (released to a taker),
/// so its approvals stop waiting here: the waiter sees its sender dropped
/// and publishes `ApprovalResolved` (deny, not timed out), which clears the
/// card on every client. The `questions` row is left `pending`, untouched:
/// the taker's resume re-asks the call. Shared with the ask actor.
#[derive(Clone, Copy, Debug)]
pub struct ForgetSession(pub SessionId);

impl Message<ForgetSession> for Approval {
    type Reply = ();

    async fn handle(&mut self, m: ForgetSession, _: &mut Context<Self, Self::Reply>) {
        self.pending.retain(|_, p| p.requested.session != m.0);
    }
}

/// `ask` → the still-pending approvals, for the `subscribe_events` snapshot a
/// client gets on (re)subscribe (31 §7.3).
pub struct PendingApprovals;

impl Message<PendingApprovals> for Approval {
    type Reply = Vec<ApprovalRequested>;

    async fn handle(
        &mut self,
        _: PendingApprovals,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.pending.values().map(|p| p.requested.clone()).collect()
    }
}

/// `ask` → whether any human-only approval is pending (210 §7.2): while it is, computer-use,
/// script and acting browser tools refuse to drive theuth's own windows and web origins.
pub struct PendingHumanOnly;

impl Message<PendingHumanOnly> for Approval {
    type Reply = bool;

    async fn handle(&mut self, _: PendingHumanOnly, _: &mut Context<Self, Self::Reply>) -> bool {
        self.pending.values().any(|p| p.requested.human_only)
    }
}

/// [`PendingHumanOnly`] on the registered approval actor; `false` when none runs. One local
/// mailbox round trip: cheap enough for every acting computer/browser call.
pub async fn pending_human_only() -> bool {
    let Ok(Some(approval)) = kameo::actor::ActorRef::<Approval>::lookup(crate::APPROVAL_ACTOR)
    else {
        return false;
    };
    approval.ask(PendingHumanOnly).await.unwrap_or(false)
}

/// 210 §7.2: raise a human-only row outside the tool registry (an RPC that acts for the owner:
/// share publish, switch-on, edge change, terms) on `approval`, wait for the answer, and return
/// the row as [`Approved`] on `Allow`. A deny, a dismissal or a timeout is an error.
pub async fn ask_human_only_on(
    approval: &kameo::actor::ActorRef<Approval>,
    req: RequestApproval,
) -> anyhow::Result<Approved> {
    let tool = req.tool.clone();
    let r = approval
        .ask(RequestHumanOnly(req))
        .await
        .map_err(|e| anyhow::anyhow!("{tool}: the approval could not be asked: {e}"))?;
    match (r.decision, r.timed_out, r.dismissed) {
        (Decision::Allow, _, _) => Ok(Approved {
            id: r.id,
            surface: "owner",
        }),
        (_, true, _) => anyhow::bail!("{tool}: nobody answered the approval in time"),
        (_, _, true) => anyhow::bail!("{tool}: the approval was dismissed"),
        _ => anyhow::bail!("{tool}: the owner denied it"),
    }
}

/// [`ask_human_only_on`] on the registered approval actor; an error when none runs.
pub async fn ask_human_only(req: RequestApproval) -> anyhow::Result<Approved> {
    let Ok(Some(approval)) = kameo::actor::ActorRef::<Approval>::lookup(crate::APPROVAL_ACTOR)
    else {
        anyhow::bail!("{}: no approval service is running", req.tool);
    };
    ask_human_only_on(&approval, req).await
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use futures::future::BoxFuture;
    use kameo::actor::Spawn;

    use super::*;
    use crate::jobs::lock;

    /// A journal that keeps every row it was handed (109 W3 tests).
    #[derive(Default)]
    pub(crate) struct RecJournal {
        pub(crate) questions: Mutex<Vec<QuestionRow>>,
        /// `(call_id, Some(row))` on put, `(call_id, None)` on clear.
        pub(crate) waits: Mutex<Vec<(String, Option<WaitRow>)>>,
    }

    impl RecJournal {
        pub(crate) fn questions(&self) -> Vec<QuestionRow> {
            lock(&self.questions).clone()
        }

        pub(crate) fn waits(&self) -> Vec<(String, Option<WaitRow>)> {
            lock(&self.waits).clone()
        }
    }

    impl Journal for RecJournal {
        fn call_started(&self, _: SessionId, _: &str) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn call_finished(&self, _: SessionId, _: &str, _: &crate::ToolOutput) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn question(&self, q: QuestionRow) -> BoxFuture<'_, ()> {
            lock(&self.questions).push(q);
            Box::pin(async {})
        }
        fn wait(&self, w: Option<WaitRow>, _: SessionId, call_id: &str) -> BoxFuture<'_, ()> {
            lock(&self.waits).push((call_id.to_owned(), w));
            Box::pin(async {})
        }
        fn job(&self, _: crate::JobRow) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn pty_screen(&self, _: crate::PtyScreenRow) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
    }

    /// Bus subscriber counting the cards it sees.
    #[derive(kameo::Actor)]
    pub(crate) struct Seen(pub(crate) Arc<Mutex<Vec<ApprovalId>>>);

    impl Message<ApprovalRequested> for Seen {
        type Reply = ();
        async fn handle(&mut self, m: ApprovalRequested, _: &mut Context<Self, ()>) {
            lock(&self.0).push(m.id);
        }
    }

    async fn actor(
        timeout: Duration,
    ) -> (Runtime, kameo::actor::ActorRef<Approval>, Arc<RecJournal>) {
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        let journal = Arc::new(RecJournal::default());
        let actor = Approval::spawn(Approval::new(rt.clone(), timeout));
        actor
            .ask(crate::InstallJournal(journal.clone()))
            .await
            .unwrap();
        (rt, actor, journal)
    }

    fn request(session: SessionId, call_id: Option<&str>) -> RequestApproval {
        RequestApproval {
            session,
            tool: "shell".into(),
            args: serde_json::json!({ "command": "rm x" }),
            risk: Risk::Destructive,
            call_id: call_id.map(Into::into),
            always_ask: None,
            secret_reads: Vec::new(),
            root_session: None,
        }
    }

    /// 183 R1 (H1): a released session's approval stops waiting on the old
    /// owner — no longer pending (a reload's snapshot drops it), its card is
    /// resolved for the clients, and its row stays `pending` for the taker.
    #[tokio::test]
    async fn forget_session_drops_the_card_and_keeps_the_row_pending() {
        let (_rt, actor, journal) = actor(Duration::from_secs(30)).await;
        let (session, other) = (SessionId::new(), SessionId::new());
        for s in [session, other] {
            let a = actor.clone();
            tokio::spawn(async move { a.ask(request(s, Some("c1"))).await });
        }
        while actor.ask(PendingApprovals).await.unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        actor.ask(ForgetSession(session)).await.unwrap();
        let left = actor.ask(PendingApprovals).await.unwrap();
        assert_eq!(left.iter().map(|r| r.session).collect::<Vec<_>>(), [other]);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            journal
                .questions()
                .iter()
                .all(|r| r.state == QuestionState::Pending),
            "no row is settled by the forget"
        );
    }

    /// §6.1: a raised approval is a `pending` row with the card as payload and
    /// a `waits(question)` row for its call; the answer makes it `answered`
    /// with the decision and clears the wait.
    #[tokio::test]
    async fn question_row_pending_then_answered() {
        let (_rt, actor, journal) = actor(Duration::from_secs(5)).await;
        let session = SessionId::new();
        let pending = tokio::spawn({
            let actor = actor.clone();
            async move { actor.ask(request(session, Some("c1"))).await.unwrap() }
        });
        let id = loop {
            if let Some(r) = actor.ask(PendingApprovals).await.unwrap().first() {
                break r.id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        let rows = journal.questions();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.id, id.0.to_string());
        assert_eq!(
            (row.kind, row.state),
            (QuestionKind::Approval, QuestionState::Pending)
        );
        assert_eq!(row.tool_call_id.as_deref(), Some("c1"));
        assert_eq!(row.payload["tool"], "shell");
        assert_eq!(row.deadline - row.asked_at, chrono::Duration::seconds(5));
        let waits = journal.waits();
        assert_eq!(waits.len(), 1);
        let w = waits[0].1.as_ref().unwrap();
        assert_eq!(
            (w.kind, w.target.as_str()),
            (WaitKind::Question, row.id.as_str())
        );

        assert!(
            actor
                .ask(Resolve {
                    id,
                    decision: Decision::Allow
                })
                .await
                .unwrap()
        );
        let resolved = pending.await.unwrap();
        assert_eq!(
            (resolved.decision, resolved.timed_out),
            (Decision::Allow, false)
        );
        let rows = journal.questions();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].state, QuestionState::Answered);
        assert_eq!(rows[1].answer, Some(serde_json::json!("allow")));
        assert!(rows[1].answered_at.is_some());
        assert_eq!(rows[1].answered_by, Some(Answerer::Human));
        assert_eq!(
            journal
                .waits()
                .last()
                .map(|(c, w)| (c.as_str(), w.is_none())),
            Some(("c1", true))
        );
        // §6.3: an answer for an id no longer pending is refused.
        assert!(
            !actor
                .ask(Resolve {
                    id,
                    decision: Decision::Deny
                })
                .await
                .unwrap()
        );
    }

    /// 126 §4.3: the double's answer settles the row with `answered_by =
    /// double`; the `answer` JSON keeps the bare `Decision` shape.
    #[tokio::test]
    async fn resolve_by_double_names_the_answerer() {
        let (_rt, actor, journal) = actor(Duration::from_secs(5)).await;
        let session = SessionId::new();
        let pending = tokio::spawn({
            let actor = actor.clone();
            async move { actor.ask(request(session, Some("c1"))).await.unwrap() }
        });
        let id = loop {
            if let Some(r) = actor.ask(PendingApprovals).await.unwrap().first() {
                break r.id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert!(
            actor
                .ask(ResolveBy {
                    id,
                    decision: Decision::Allow,
                    by: Answerer::Double,
                })
                .await
                .unwrap()
        );
        let resolved = pending.await.unwrap();
        assert_eq!(
            (resolved.decision, resolved.timed_out),
            (Decision::Allow, false)
        );
        let rows = journal.questions();
        assert_eq!(rows[1].state, QuestionState::Answered);
        assert_eq!(rows[1].answer, Some(serde_json::json!("allow")));
        assert_eq!(rows[1].answered_by, Some(Answerer::Double));
    }

    /// 251 §5: a guest turn's card carries `requested_by`, the double cannot answer it, the
    /// owner can; once the turn ends the session's cards no longer name the guest.
    #[tokio::test]
    async fn guest_turn_card_names_the_guest_and_refuses_the_double() {
        let (_rt, actor, _journal) = actor(Duration::from_secs(5)).await;
        let session = SessionId::new();
        let ana = ChatGuest {
            share: "s1".into(),
            guest: "g_0a1b2c3d".into(),
            name: "Ana".into(),
        };
        actor
            .ask(SetTurnGuest {
                session,
                guest: Some(ana.clone()),
            })
            .await
            .unwrap();
        let pending = tokio::spawn({
            let actor = actor.clone();
            async move { actor.ask(request(session, Some("c1"))).await.unwrap() }
        });
        let card = loop {
            if let Some(r) = actor.ask(PendingApprovals).await.unwrap().first() {
                break r.clone();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(card.requested_by, Some(ana));
        assert!(
            !actor
                .ask(ResolveBy {
                    id: card.id,
                    decision: Decision::Allow,
                    by: Answerer::Double,
                })
                .await
                .unwrap(),
            "the double never answers a guest turn's card"
        );
        assert!(
            actor
                .ask(ResolveBy {
                    id: card.id,
                    decision: Decision::Deny,
                    by: Answerer::Human,
                })
                .await
                .unwrap()
        );
        assert_eq!(pending.await.unwrap().decision, Decision::Deny);
        actor
            .ask(SetTurnGuest {
                session,
                guest: None,
            })
            .await
            .unwrap();
        let pending = tokio::spawn({
            let actor = actor.clone();
            async move { actor.ask(request(session, Some("c2"))).await.unwrap() }
        });
        let card = loop {
            if let Some(r) = actor.ask(PendingApprovals).await.unwrap().first() {
                break r.clone();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(card.requested_by, None, "an owner turn's card names nobody");
        assert!(
            actor
                .ask(ResolveBy {
                    id: card.id,
                    decision: Decision::Allow,
                    by: Answerer::Double,
                })
                .await
                .unwrap()
        );
        pending.await.unwrap();
    }

    /// §6.3: nobody answers → `Deny`, `timed_out`, and the row is `timed_out`.
    #[tokio::test]
    async fn deadline_elapsed_is_timeout() {
        let (_rt, actor, journal) = actor(Duration::from_millis(20)).await;
        let r = actor
            .ask(request(SessionId::new(), Some("c1")))
            .await
            .unwrap();
        assert_eq!((r.decision, r.timed_out), (Decision::Deny, true));
        let rows = journal.questions();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].state, QuestionState::TimedOut);
        assert!(rows[1].answer.is_none());
        assert!(rows[1].answered_by.is_none());
        assert!(actor.ask(PendingApprovals).await.unwrap().is_empty());
    }

    /// §6.2 (D-call): a stored answer for the call is honoured — no card is
    /// published, no row is written, the decision comes back at once; it is
    /// consumed by that one replay, and another call still asks.
    #[tokio::test]
    async fn answered_row_honoured_on_replay() {
        let (rt, actor, journal) = actor(Duration::from_millis(50)).await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sub = Seen::spawn(Seen(seen.clone()));
        rt.subscribe::<Seen, ApprovalRequested>(&sub).await;
        let session = SessionId::new();
        actor
            .tell(HonourAnswer {
                session,
                call_id: "c1".into(),
                decision: Decision::Deny,
                dismissed: false,
                answered_by: Some(Answerer::Human),
            })
            .await
            .unwrap();
        let r = actor.ask(request(session, Some("c1"))).await.unwrap();
        assert_eq!(
            (r.decision, r.timed_out, r.dismissed),
            (Decision::Deny, false, false)
        );
        assert!(journal.questions().is_empty(), "no second question");
        // Consumed: the same call asks again normally (and times out here).
        let r = actor.ask(request(session, Some("c1"))).await.unwrap();
        assert!(r.timed_out);
        assert_eq!(lock(&seen).len(), 1, "one card for the real ask");
        assert_eq!(journal.questions().len(), 2);
    }

    /// 219 §2.3: a call that is always ask now replays a stored answer only when a human gave
    /// it; the double's (or an unattributed) answer is dropped and the card is raised.
    #[tokio::test]
    async fn always_ask_replays_only_a_humans_answer() {
        let (_rt, actor, journal) = actor(Duration::from_millis(20)).await;
        let session = SessionId::new();
        let always = |call: &str| RequestApproval {
            always_ask: Some(AlwaysAskWhy::Entries {
                entries: vec!["shell".into()],
            }),
            ..request(session, Some(call))
        };
        for (call, by) in [("c1", Some(Answerer::Double)), ("c2", None)] {
            actor
                .tell(HonourAnswer {
                    session,
                    call_id: call.into(),
                    decision: Decision::Allow,
                    dismissed: false,
                    answered_by: by,
                })
                .await
                .unwrap();
            let r = actor.ask(always(call)).await.unwrap();
            assert_eq!((r.decision, r.timed_out), (Decision::Deny, true), "{by:?}");
        }
        assert_eq!(journal.questions().len(), 4, "a card for each");
        actor
            .tell(HonourAnswer {
                session,
                call_id: "c3".into(),
                decision: Decision::Allow,
                dismissed: false,
                answered_by: Some(Answerer::Human),
            })
            .await
            .unwrap();
        let r = actor.ask(always("c3")).await.unwrap();
        assert_eq!((r.decision, r.timed_out), (Decision::Allow, false));
        assert_eq!(
            journal.questions().len(),
            4,
            "no card for the human's answer"
        );
    }

    /// Bus subscriber keeping every resolution it sees.
    #[derive(kameo::Actor)]
    struct SeenResolved(Arc<Mutex<Vec<ApprovalResolved>>>);

    impl Message<ApprovalResolved> for SeenResolved {
        type Reply = ();
        async fn handle(&mut self, m: ApprovalResolved, _: &mut Context<Self, ()>) {
            lock(&self.0).push(m);
        }
    }

    /// 207: `Dismiss` leaves a pending call to the agent: the waiter and the
    /// bus see a dismissed deny (not a timeout), the row is `answered` with
    /// `"dismissed"` by the human, and a second `Dismiss` (or an unknown id)
    /// is refused.
    #[tokio::test]
    async fn dismiss_leaves_the_call_to_the_agent() {
        let (rt, actor, journal) = actor(Duration::from_secs(5)).await;
        let published = Arc::new(Mutex::new(Vec::new()));
        let sub = SeenResolved::spawn(SeenResolved(published.clone()));
        rt.subscribe::<SeenResolved, ApprovalResolved>(&sub).await;
        let session = SessionId::new();
        let pending = tokio::spawn({
            let actor = actor.clone();
            async move { actor.ask(request(session, Some("c1"))).await.unwrap() }
        });
        let id = loop {
            if let Some(r) = actor.ask(PendingApprovals).await.unwrap().first() {
                break r.id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert!(actor.ask(Dismiss { id }).await.unwrap());
        let r = pending.await.unwrap();
        assert_eq!(
            (r.id, r.decision, r.timed_out, r.dismissed),
            (id, Decision::Deny, false, true)
        );
        let event = loop {
            if let Some(e) = lock(&published).first().cloned() {
                break e;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(
            (event.id, event.decision, event.timed_out, event.dismissed),
            (id, Decision::Deny, false, true)
        );
        let rows = journal.questions();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].state, QuestionState::Answered);
        assert_eq!(rows[1].answer, Some(serde_json::json!("dismissed")));
        assert_eq!(rows[1].answered_by, Some(Answerer::Human));
        assert!(actor.ask(PendingApprovals).await.unwrap().is_empty());
        assert!(!actor.ask(Dismiss { id }).await.unwrap(), "already gone");
        assert!(
            !actor
                .ask(Dismiss {
                    id: ApprovalId(uuid::Uuid::now_v7())
                })
                .await
                .unwrap(),
            "unknown id"
        );
    }

    /// 207: a stored dismissal replays as dismissed — no card, no row.
    #[tokio::test]
    async fn dismissed_answer_honoured_on_replay() {
        let (_rt, actor, journal) = actor(Duration::from_millis(50)).await;
        let session = SessionId::new();
        actor
            .tell(HonourAnswer {
                session,
                call_id: "c1".into(),
                decision: Decision::Deny,
                dismissed: true,
                answered_by: Some(Answerer::Human),
            })
            .await
            .unwrap();
        let r = actor.ask(request(session, Some("c1"))).await.unwrap();
        assert_eq!(
            (r.decision, r.timed_out, r.dismissed),
            (Decision::Deny, false, true)
        );
        assert!(journal.questions().is_empty(), "no second question");
    }

    /// 210 §7.2 (B1): an RPC-raised human-only row is a `human_only` card; the double cannot
    /// answer it, the owner's `Allow` yields the row as `Approved {surface: owner}`, a deny is an
    /// error.
    #[tokio::test]
    async fn ask_human_only_waits_for_the_owner() {
        let (_rt, actor, _journal) = actor(Duration::from_secs(5)).await;
        for decision in [Decision::Allow, Decision::Deny] {
            let asked = tokio::spawn({
                let actor = actor.clone();
                async move { ask_human_only_on(&actor, request(SessionId::new(), None)).await }
            });
            let row = loop {
                if let Some(r) = actor.ask(PendingApprovals).await.unwrap().first().cloned() {
                    break r;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            };
            assert!(row.human_only);
            assert!(
                !actor
                    .ask(ResolveBy {
                        id: row.id,
                        decision: Decision::Allow,
                        by: Answerer::Double,
                    })
                    .await
                    .unwrap()
            );
            assert!(
                actor
                    .ask(Resolve {
                        id: row.id,
                        decision
                    })
                    .await
                    .unwrap()
            );
            let r = asked.await.unwrap();
            match decision {
                Decision::Allow => assert_eq!(
                    r.unwrap(),
                    Approved {
                        id: row.id,
                        surface: "owner"
                    }
                ),
                Decision::Deny => assert!(r.unwrap_err().to_string().contains("denied")),
            }
        }
    }

    /// 210 E2E1 finding 7: when the RPC caller of a human-only row gives up (its future is
    /// dropped), the card is withdrawn: a dismissed resolution reaches every surface, nothing
    /// stays pending, a late `Allow` is refused, and the RPC row leaves `pending`.
    #[tokio::test]
    async fn abandoned_ask_withdraws_the_card() {
        let (rt, actor, journal) = actor(Duration::from_secs(30)).await;
        let published = Arc::new(Mutex::new(Vec::new()));
        let sub = SeenResolved::spawn(SeenResolved(published.clone()));
        rt.subscribe::<SeenResolved, ApprovalResolved>(&sub).await;
        let asked = tokio::spawn({
            let actor = actor.clone();
            async move { ask_human_only_on(&actor, request(SessionId::new(), None)).await }
        });
        let id = loop {
            if let Some(r) = actor.ask(PendingApprovals).await.unwrap().first() {
                break r.id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        asked.abort();
        let event = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(e) = lock(&published).first().cloned() {
                    break e;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the card is withdrawn well before the 30 s timeout");
        assert_eq!(
            (event.id, event.decision, event.timed_out, event.dismissed),
            (id, Decision::Deny, false, true)
        );
        assert!(actor.ask(PendingApprovals).await.unwrap().is_empty());
        assert!(!actor.ask(PendingHumanOnly).await.unwrap());
        assert!(
            !actor
                .ask(Resolve {
                    id,
                    decision: Decision::Allow
                })
                .await
                .unwrap(),
            "a late Allow does nothing and says so"
        );
        let rows = journal.questions();
        assert_eq!(rows.last().map(|r| r.state), Some(QuestionState::TimedOut));
    }

    fn req(tool: &str) -> RequestApproval {
        RequestApproval {
            tool: tool.into(),
            ..request(SessionId::new(), None)
        }
    }

    async fn first_pending(actor: &kameo::actor::ActorRef<Approval>) -> ApprovalId {
        loop {
            if let Some(r) = actor.ask(PendingApprovals).await.unwrap().first() {
                break r.id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// 210 FIX4 #15: an `Allow` that reaches the actor after the asker went away but before the
    /// waiter noticed is not recorded as an answer: `Resolve` says `false`, nothing is left
    /// pending and the RPC row settles without an answer.
    #[tokio::test]
    async fn resolve_after_the_asker_left_is_a_withdrawal() {
        let (_rt, actor, journal) = actor(Duration::from_secs(30)).await;
        let asked = tokio::spawn({
            let actor = actor.clone();
            async move { ask_human_only_on(&actor, req("share_publish")).await }
        });
        let id = first_pending(&actor).await;
        asked.abort();
        let _ = asked.await;
        let r = actor
            .ask(Resolve {
                id,
                decision: Decision::Allow,
            })
            .await
            .unwrap();
        assert!(!r, "an answer nobody acts on is refused");
        assert!(actor.ask(PendingApprovals).await.unwrap().is_empty());
        tokio::time::sleep(Duration::from_millis(20)).await;
        let rows = journal.questions();
        assert!(
            rows.iter().all(|r| r.answer.is_none()),
            "no Allow recorded: {rows:?}"
        );
        assert_eq!(rows.last().map(|r| r.state), Some(QuestionState::TimedOut));
    }

    /// 210 FIX4 #6: `DismissTool` withdraws every pending card of that tool and only those;
    /// the asker gets the dismissal as an error.
    #[tokio::test]
    async fn dismiss_tool_withdraws_only_that_tools_cards() {
        let (_rt, actor, _journal) = actor(Duration::from_secs(30)).await;
        let publish = tokio::spawn({
            let actor = actor.clone();
            async move { ask_human_only_on(&actor, req("share_publish")).await }
        });
        first_pending(&actor).await;
        let other = tokio::spawn({
            let actor = actor.clone();
            async move { ask_human_only_on(&actor, req("share_terms_accept")).await }
        });
        while actor.ask(PendingApprovals).await.unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            actor
                .ask(DismissTool("share_publish".into()))
                .await
                .unwrap(),
            1
        );
        let e = publish.await.unwrap().unwrap_err();
        assert!(e.to_string().contains("dismissed"), "{e}");
        let left = actor.ask(PendingApprovals).await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].tool, "share_terms_accept");
        other.abort();
    }

    #[tokio::test]
    async fn honoured_non_human_answer_is_not_replayed_for_secret_reads() {
        let (_rt, actor, _journal) = actor(Duration::from_secs(30)).await;
        let session = SessionId::new();
        let make_secret_req = move |call_id: &str| RequestApproval {
            session,
            tool: "secret_show".into(),
            args: serde_json::json!({"ref": "db.pass"}),
            risk: Risk::Mutating,
            call_id: Some(call_id.into()),
            always_ask: None,
            secret_reads: vec![crate::secrets::SecretReadRef {
                id: "vault:db.pass".into(),
                label: "db.pass".into(),
                source: crate::secrets::SecretSourceKind::Vault,
                conn: None,
            }],
            root_session: Some(session),
        };

        // Non-human (Double) honoured answer MUST NOT short-circuit a secret-read approval.
        actor
            .ask(HonourAnswer {
                session,
                call_id: "c-double".into(),
                decision: Decision::Allow,
                dismissed: false,
                answered_by: Some(Answerer::Double),
            })
            .await
            .unwrap();
        let parked = tokio::spawn({
            let actor = actor.clone();
            async move { actor.ask(make_secret_req("c-double")).await.unwrap() }
        });
        let id = first_pending(&actor).await;
        assert!(
            actor
                .ask(Resolve {
                    id,
                    decision: Decision::Deny,
                })
                .await
                .unwrap()
        );
        assert_eq!(parked.await.unwrap().decision, Decision::Deny);

        // Human honoured answer IS replayed without raising a card.
        actor
            .ask(HonourAnswer {
                session,
                call_id: "c-human".into(),
                decision: Decision::Allow,
                dismissed: false,
                answered_by: Some(Answerer::Human),
            })
            .await
            .unwrap();
        let replayed = actor.ask(make_secret_req("c-human")).await.unwrap();
        assert_eq!(replayed.decision, Decision::Allow);
        assert!(actor.ask(PendingApprovals).await.unwrap().is_empty());
    }

    #[test]
    fn approval_explained_wire_tag_and_round_trip() {
        let aid = ApprovalId(uuid::Uuid::new_v4());
        let session = SessionId::new();
        let ev = ApprovalExplained {
            id: "group:root:shell:mutating:1".into(),
            session,
            group_id: Some("group:root:shell:mutating:1".into()),
            state: ApprovalExplainState::Ready,
            text: Some("Runs cargo test across crates.".into()),
            caution: None,
            error: None,
            source: Some("title model · 1 call".into()),
            outliers: vec![ApprovalOutlier {
                index: 2,
                approval_id: aid,
                text: "Removes target directory.".into(),
                caution: Some("Deletes".into()),
            }],
            on_allow: Some("Rebuilds workspace cleanly.".into()),
            on_deny: Some("Build fixer stops and reports.".into()),
        };
        let json = serde_json::to_value(&ev).unwrap();
        assert_eq!(json["type"], "ApprovalExplained");
        assert_eq!(json["state"], "ready");
        assert_eq!(json["outliers"][0]["index"], 2);
        assert_eq!(json["outliers"][0]["caution"], "Deletes");
        assert!(json.get("caution").is_none());
        assert!(json.get("error").is_none());
        let back: ApprovalExplained = serde_json::from_value(json).unwrap();
        assert_eq!(back, ev);
    }
}
