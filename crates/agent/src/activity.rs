//! Design doc 155 ACTIVITY (§3, §5): the per-child activity monitor and the
//! state words an orchestrator can wait on.
//!
//! [`ChildActivity`] lives in the `AcpChild` actor and is pure — every method
//! takes `now` — so the stall rules (D3) test with a fake clock. The actor
//! arms one timer at [`ChildActivity::deadline`] and reports a stall episode
//! to the supervisor as [`ChildStalled`]. [`peer_state_of`] folds what the
//! supervisor knows about a child into one [`PeerStateWord`]; [`Monitor`] is
//! the supervisor-side state (`Agents.activity`): open stall episodes and
//! registered `wait_peer`s (§5.2).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::communication::Generation;

/// Maximum `timeout_secs` accepted by `wait_peer` (1 hour); values above this
/// are clamped to 3600.
pub const WAIT_PEER_MAX_TIMEOUT_SECS: u64 = 3600;

/// Default `timeout_secs` for blocking `wait_peer` (`final` / `replied:<id>`),
/// matching `SubagentsConfig::default().max_runtime_secs`.
pub const WAIT_PEER_DEFAULT_TIMEOUT_SECS: u64 = 600;

/// `agent.activity` (155 §3.5): the D3 stall thresholds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActivityConfig {
    /// No `session/update` within this many seconds of a delivered prompt is
    /// `no_first_update`; `0` = never.
    pub first_update_secs: u64,
    /// No update for this many seconds mid-turn with no tool call in
    /// progress is `silent`; `0` = never.
    pub silent_secs: u64,
}

impl Default for ActivityConfig {
    fn default() -> Self {
        Self {
            first_update_secs: 60,
            silent_secs: 180,
        }
    }
}

/// Which D3 rule fired (155 §3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum StallPhase {
    /// Nothing came back within `first_update_secs` of the prompt.
    NoFirstUpdate,
    /// Mid-turn, no update for `silent_secs`, no tool call in progress.
    Silent,
}

impl StallPhase {
    /// The wire / attribute spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoFirstUpdate => "no_first_update",
            Self::Silent => "silent",
        }
    }
}

/// One `session/update` as the monitor sees it (155 §3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildUpdate<'a> {
    /// `agent_message_chunk`.
    Message,
    /// `agent_thought_chunk`.
    Thinking,
    /// `tool_call` with a non-terminal status; the title.
    ToolStarted(&'a str),
    /// `tool_call_update` with `completed` | `failed` (or a `tool_call` born terminal).
    ToolFinished,
    /// Plan, usage, mode, config, commands: bookkeeping that still counts as life.
    Other,
}

/// One wake (155 §4.1): the attributes of `<child_stalled>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stall {
    /// Which rule fired.
    pub phase: StallPhase,
    /// Seconds since delivery (`no_first_update`) or the last update (`silent`).
    pub quiet_secs: u64,
    /// What the child last did, a few words (tool title, `message`, `thinking`); empty when nothing yet.
    pub last: String,
}

/// The per-child monitor (155 §3). Pure: nothing here reads the clock.
#[derive(Debug)]
pub struct ChildActivity {
    cfg: ActivityConfig,
    delivered: Option<Instant>,
    first_update: Option<Instant>,
    last_update: Option<Instant>,
    tools_in_progress: u32,
    last: String,
    /// An open episode: the phase and when it fired.
    episode: Option<(StallPhase, Instant)>,
}

impl ChildActivity {
    /// A monitor with no turn.
    #[must_use]
    pub fn new(cfg: ActivityConfig) -> Self {
        Self {
            cfg,
            delivered: None,
            first_update: None,
            last_update: None,
            tools_in_progress: 0,
            last: String::new(),
            episode: None,
        }
    }

    /// The prompt was handed to the harness (`session/prompt` sent): the turn's
    /// clock starts; a previous episode ends.
    pub fn delivered(&mut self, now: Instant) {
        self.delivered = Some(now);
        self.episode = None;
    }

    /// A `session/update` of this session arrived.
    pub fn update(&mut self, now: Instant, what: ChildUpdate<'_>) {
        self.first_update.get_or_insert(now);
        self.last_update = Some(now);
        self.episode = None;
        match what {
            ChildUpdate::Message => self.last = "message".into(),
            ChildUpdate::Thinking => self.last = "thinking".into(),
            ChildUpdate::ToolStarted(title) => {
                self.tools_in_progress += 1;
                self.last = title.to_owned();
            }
            ChildUpdate::ToolFinished => {
                self.tools_in_progress = self.tools_in_progress.saturating_sub(1);
            }
            ChildUpdate::Other => {}
        }
    }

    /// The turn closed (`PromptDone`, cancel, harness closed): nothing to watch.
    pub fn turn_ended(&mut self, _now: Instant) {
        self.delivered = None;
        self.first_update = None;
        self.last_update = None;
        self.tools_in_progress = 0;
        self.episode = None;
    }

    /// The rule that can fire next: `(phase, since, deadline)`; the earliest
    /// when both apply. `None` with an open episode, a tool call in
    /// progress (for `silent`), or the rule off (§3.2).
    fn due(&self) -> Option<(StallPhase, Instant, Instant)> {
        if self.episode.is_some() {
            return None;
        }
        let first = match (
            self.delivered,
            self.first_update,
            self.cfg.first_update_secs,
        ) {
            (Some(d), None, secs) if secs > 0 => {
                Some((StallPhase::NoFirstUpdate, d, d + Duration::from_secs(secs)))
            }
            _ => None,
        };
        let silent = match (
            self.last_update,
            self.tools_in_progress,
            self.cfg.silent_secs,
        ) {
            (Some(l), 0, secs) if secs > 0 => {
                Some((StallPhase::Silent, l, l + Duration::from_secs(secs)))
            }
            _ => None,
        };
        match (first, silent) {
            (Some(a), Some(b)) => Some(if a.2 <= b.2 { a } else { b }),
            (a, b) => a.or(b),
        }
    }

    /// When the next stall check is due; `None` when nothing can fire (no
    /// turn, a tool call in progress, an episode already open, rule off).
    #[must_use]
    pub fn deadline(&self, _now: Instant) -> Option<Instant> {
        self.due().map(|(_, _, at)| at)
    }

    /// At or after the deadline: the wake to send, once per episode.
    pub fn fire(&mut self, now: Instant) -> Option<Stall> {
        let (phase, since, at) = self.due()?;
        if now < at {
            return None;
        }
        self.episode = Some((phase, now));
        Some(Stall {
            phase,
            quiet_secs: now.duration_since(since).as_secs(),
            last: self.last.clone(),
        })
    }

    /// Tool calls started and not yet finished.
    #[must_use]
    pub fn tools_in_progress(&self) -> u32 {
        self.tools_in_progress
    }

    /// What the child last did, a few words.
    #[must_use]
    pub fn last(&self) -> &str {
        &self.last
    }

    /// Whether a stall episode is open.
    #[must_use]
    pub fn stalled(&self) -> Option<StallPhase> {
        self.episode.map(|(p, _)| p)
    }
}

/// The 155 §5.1 words. `until` accepts the [`Self::waitable`] four; the
/// rest are what a wait ends with.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PeerStateWord {
    /// A turn is in flight and nothing below applies.
    Running,
    /// An unanswered permission / ask keyed to the child, or `RequiresAction`.
    Blocked,
    /// Turn ended, connection up: it can be prompted again.
    Idle,
    /// Idle, result delivered, nothing queued.
    Done,
    /// The activity monitor has an open episode (§3.2).
    Stalled,
    /// The pinned child is gone or replaced (terminal).
    NotRunning,
    /// The wait's deadline passed (terminal).
    Timeout,
}

impl PeerStateWord {
    /// The wire / attribute spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Blocked => "blocked",
            Self::Idle => "idle",
            Self::Done => "done",
            Self::Stalled => "stalled",
            Self::NotRunning => "not_running",
            Self::Timeout => "timeout",
        }
    }

    /// A word `wait_peer.until` may name.
    #[must_use]
    pub const fn waitable(self) -> bool {
        matches!(
            self,
            Self::Blocked | Self::Idle | Self::Done | Self::Stalled
        )
    }
}

/// Harness capability flags (mirrors `acp::Reports` on desktop).
#[cfg(not(target_os = "ios"))]
pub use acp::Reports;

/// Harness capability flags (iOS stand-in for `acp::Reports` — native sessions always report full lifecycle).
#[cfg(target_os = "ios")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reports {
    /// Harness surfaces permission requests.
    pub permission: bool,
    /// Harness signals turn completion.
    pub turn_end: bool,
    /// Harness supports session/load.
    pub session_load: bool,
}

/// What the supervisor knows about one child (155 §5.1 table).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerFacts {
    /// A live actor exists for the session.
    pub live: bool,
    /// The harness connection ended for good (`AcpChild.dead`).
    pub dead: bool,
    /// `Agents.running` has it (a turn in flight, continuation included).
    pub running: bool,
    /// An unanswered approval keyed to it.
    pub approval: bool,
    /// An unanswered `ask_user` of it.
    pub ask: bool,
    /// `observed.state == RequiresAction`.
    pub requires_action: bool,
    /// Seconds since its open stall episode began.
    pub stalled_secs: Option<u64>,
    /// No `waits(child_result)` row targets it.
    pub result_delivered: bool,
    /// The ledger shows admitted input for it.
    pub queued: bool,
    /// Its harness's capability entry (§8).
    pub reports: Reports,
}

/// The §5.1 fold: blocked > stalled > done > idle > running; `not_running`
/// is terminal and wins; without `reports.turn_end` idle/done stay running.
#[must_use]
pub fn peer_state_of(f: &PeerFacts) -> PeerStateWord {
    if !f.live || f.dead {
        return PeerStateWord::NotRunning;
    }
    if f.approval || f.ask || f.requires_action {
        return PeerStateWord::Blocked;
    }
    if f.stalled_secs.is_some() {
        return PeerStateWord::Stalled;
    }
    if f.running || !f.reports.turn_end {
        return PeerStateWord::Running;
    }
    if f.result_delivered && !f.queued {
        PeerStateWord::Done
    } else {
        PeerStateWord::Idle
    }
}

/// One registered `wait_peer` (155 §5.2); the `waits(peer_state)` row's
/// in-memory twin.
#[derive(Clone, Debug)]
pub struct PeerWait {
    /// Who waits.
    pub caller: SessionId,
    /// The registering call (the row key with `caller`).
    pub call_id: String,
    /// The pinned child.
    pub child: SessionId,
    /// The child's name at registration, for the wake.
    pub name: String,
    /// Words that settle it.
    pub until: Vec<PeerStateWord>,
    /// `timeout_secs` from registration, if any.
    pub deadline: Option<Instant>,
    /// When it was registered (re-arm keeps the original).
    pub since: Instant,
}

/// One blocking message condition for `wait_peer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PeerMessageCondition {
    /// The child's turn-final result delivered to the parent (`result:<turn>`).
    Final,
    /// A reply from `to` whose `reply_to` equals this message id.
    Replied(Uuid),
}

/// Parsed `wait_peer.until`: either existing non-blocking state watches, or
/// blocking message waits (`final` / `replied:<message id>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedWaitPeerUntil {
    /// Existing state-watch words (`blocked`, `idle`, `done`, `stalled`).
    States(Vec<PeerStateWord>),
    /// Blocking in-turn message waits (`final`, `replied:<message id>`).
    Messages(Vec<PeerMessageCondition>),
}

/// Parse `wait_peer.until` strings into either state watches or blocking
/// message conditions (mixing the two is refused clearly).
pub fn parse_wait_peer_until(until: &[String]) -> Result<ParsedWaitPeerUntil, String> {
    if until.is_empty() {
        return Err(
            "wait_peer: `until` must be a non-empty subset of blocked|idle|done|stalled, final, or replied:<message id>".into(),
        );
    }
    let mut states = Vec::new();
    let mut messages = Vec::new();
    for raw in until {
        match raw.as_str() {
            "blocked" => {
                if !states.contains(&PeerStateWord::Blocked) {
                    states.push(PeerStateWord::Blocked);
                }
            }
            "idle" => {
                if !states.contains(&PeerStateWord::Idle) {
                    states.push(PeerStateWord::Idle);
                }
            }
            "done" => {
                if !states.contains(&PeerStateWord::Done) {
                    states.push(PeerStateWord::Done);
                }
            }
            "stalled" => {
                if !states.contains(&PeerStateWord::Stalled) {
                    states.push(PeerStateWord::Stalled);
                }
            }
            "final" => {
                if !messages.contains(&PeerMessageCondition::Final) {
                    messages.push(PeerMessageCondition::Final);
                }
            }
            other => {
                if let Some(id_str) = other.strip_prefix("replied:") {
                    let id = Uuid::parse_str(id_str)
                        .map_err(|e| format!("wait_peer: invalid message id in `{other}`: {e}"))?;
                    let cond = PeerMessageCondition::Replied(id);
                    if !messages.contains(&cond) {
                        messages.push(cond);
                    }
                } else {
                    return Err(format!(
                        "wait_peer: unknown `until` value `{other}`; expected blocked|idle|done|stalled, final, or replied:<message id>"
                    ));
                }
            }
        }
    }
    if !states.is_empty() && !messages.is_empty() {
        return Err(
            "wait_peer: cannot mix blocking conditions (`final`, `replied:<id>`) with state watches (`blocked`, `idle`, `done`, `stalled`)".into(),
        );
    }
    if !messages.is_empty() {
        Ok(ParsedWaitPeerUntil::Messages(messages))
    } else {
        Ok(ParsedWaitPeerUntil::States(states))
    }
}

/// Resolve `timeout_secs` for a blocking `wait_peer` call: `Some(0)` is
/// refused, `None` defaults to [`WAIT_PEER_DEFAULT_TIMEOUT_SECS`] (600 s), and
/// values above [`WAIT_PEER_MAX_TIMEOUT_SECS`] (3600 s) are clamped to 3600 s.
pub fn resolve_blocking_timeout(timeout_secs: Option<u64>) -> Result<u64, String> {
    match timeout_secs {
        Some(0) => Err("wait_peer: `timeout_secs` must be at least 1".into()),
        Some(n) => Ok(n.min(WAIT_PEER_MAX_TIMEOUT_SECS)),
        None => Ok(WAIT_PEER_DEFAULT_TIMEOUT_SECS),
    }
}

/// Structured result of a blocking `wait_peer` (`final` or `replied:<id>`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PeerMessageWaitResult {
    /// The child's turn-final message arrived (or had already arrived).
    Final {
        /// The child session id.
        child: SessionId,
        /// The child's display name.
        name: String,
        /// The durable peer-exchange message id.
        id: Uuid,
        /// The final message body.
        text: String,
        /// `true` when the message had already arrived before `wait_peer` was called.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        already_arrived: bool,
        /// `true` when this `wait_peer` call directly transitioned the exchange
        /// from `accepted` to `consumed` (and is therefore permitted to release
        /// it back to `accepted` if the wait is cancelled or dropped before the
        /// model reads it). `false` for re-reads of already-consumed rows and
        /// exchanges consumed by `parent_answered` or spared results.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        consumed_by_this_call: bool,
        /// Effective timeout applied (after default/clamping).
        #[serde(default)]
        timeout_secs: u64,
        /// `true` when the requested `timeout_secs` exceeded 3600 s and was clamped.
        #[serde(default)]
        clamped: bool,
    },
    /// A reply from `to` matching `reply_to` arrived (or had already arrived).
    Replied {
        /// The replying peer session id.
        child: SessionId,
        /// The peer's display name.
        name: String,
        /// The reply exchange's message id (or the original id for an owner answer).
        id: Uuid,
        /// The original message id that was replied to.
        reply_to: Uuid,
        /// The reply body.
        text: String,
        /// `true` when the reply had already arrived before `wait_peer` was called.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        already_arrived: bool,
        /// `true` when this `wait_peer` call directly transitioned the reply
        /// exchange from `accepted` to `consumed` (and is therefore permitted
        /// to release it back to `accepted` on cancel/drop). `false` for
        /// re-reads of already-consumed rows, `await_reply`, and `owner_answer`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        consumed_by_this_call: bool,
        /// Effective timeout applied (after default/clamping).
        #[serde(default)]
        timeout_secs: u64,
        /// `true` when the requested `timeout_secs` exceeded 3600 s and was clamped.
        #[serde(default)]
        clamped: bool,
    },
    /// The child is already finished/idle with no matching message, or went away / was stopped.
    NotRunning {
        /// The target session id.
        child: SessionId,
        /// The target's display name.
        name: String,
        /// The child's current state word.
        child_state: PeerStateWord,
        /// Human-readable explanation.
        reason: String,
        /// Effective timeout applied (after default/clamping).
        #[serde(default)]
        timeout_secs: u64,
        /// `true` when the requested `timeout_secs` exceeded 3600 s and was clamped.
        #[serde(default)]
        clamped: bool,
    },
    /// The wait timed out before any matching message arrived.
    Timeout {
        /// The target session id.
        child: SessionId,
        /// The target's display name.
        name: String,
        /// Seconds waited before timing out.
        waited_secs: u64,
        /// Effective timeout applied (after default/clamping).
        timeout_secs: u64,
        /// `true` when the requested `timeout_secs` exceeded 3600 s and was clamped.
        #[serde(default)]
        clamped: bool,
        /// The child's state when the timeout elapsed.
        child_state: PeerStateWord,
    },
}

impl PeerMessageWaitResult {
    /// The durable peer-exchange id directly consumed by THIS `wait_peer` call,
    /// if any (`Final` or `Replied` with `consumed_by_this_call == true`).
    /// Returns `None` for re-reads of already-consumed rows and exchanges
    /// consumed by other callers (`await_reply`, `parent_answered`,
    /// `owner_answer`, spared results) so cancel/drop never flips them back to
    /// `accepted`.
    #[must_use]
    pub const fn exchange_id(&self) -> Option<Uuid> {
        match self {
            Self::Final {
                id,
                consumed_by_this_call: true,
                ..
            }
            | Self::Replied {
                id,
                consumed_by_this_call: true,
                ..
            } => Some(*id),
            Self::Final { .. }
            | Self::Replied { .. }
            | Self::NotRunning { .. }
            | Self::Timeout { .. } => None,
        }
    }

    /// Stamp the effective `timeout_secs` and `clamped` flag onto any variant.
    #[must_use]
    pub fn with_timeout(mut self, timeout: u64, was_clamped: bool) -> Self {
        match &mut self {
            Self::Final {
                timeout_secs,
                clamped,
                ..
            }
            | Self::Replied {
                timeout_secs,
                clamped,
                ..
            }
            | Self::NotRunning {
                timeout_secs,
                clamped,
                ..
            }
            | Self::Timeout {
                timeout_secs,
                clamped,
                ..
            } => {
                *timeout_secs = timeout;
                *clamped = was_clamped;
            }
        }
        self
    }
}

/// One in-flight blocking `wait_peer` waiter stored on `Agents.activity`.
#[derive(Debug)]
pub struct PeerMessageWait {
    /// Unique key for cleanup on timeout or cancellation.
    pub id: Uuid,
    /// The waiting session.
    pub caller: SessionId,
    /// The enclosing tool call id (`python` cell call id when python-hosted,
    /// otherwise `wait_peer`'s own `call_id`).
    pub enclosing_call_id: String,
    /// The target child or peer session.
    pub target: SessionId,
    /// Display name of `target`.
    pub name: String,
    /// Conditions that satisfy this wait.
    pub conditions: Vec<PeerMessageCondition>,
    /// Route generation at registration (revoked if communication is disabled).
    pub generation: Generation,
    /// Oneshot that wakes the blocked `wait_peer` tool call.
    pub tx: oneshot::Sender<PeerMessageWaitResult>,
}

/// Supervisor-side state: `Agents.activity` (155 §4.2, §5.2).
#[derive(Debug, Default)]
pub struct Monitor {
    /// Open stall episodes by child: phase and when it began.
    pub stalls: HashMap<SessionId, (StallPhase, Instant)>,
    /// Registered waits by `(caller, child)`; one per pair.
    pub waits: HashMap<(SessionId, SessionId), PeerWait>,
    /// Live blocking `wait_peer` (`final` / `replied:<id>`) waiters by wait id.
    pub blocking_waits: HashMap<Uuid, PeerMessageWait>,
    /// Durable peer-exchange ids directly consumed (`consumed_by_this_call == true`)
    /// by blocking `wait_peer` calls, keyed by `(caller, enclosing_call_id)`.
    ///
    /// Each entry is a single release token: either an early cancel/drop
    /// (`ReleaseWaitedMessage`) or the enclosing tool call's terminal batch
    /// settlement (`SettleWaitedCall`) removes it, so at most one path can
    /// release or retire any given exchange.
    pub consumed_by_call: HashMap<(SessionId, String), Vec<Uuid>>,
}

impl Monitor {
    /// Seconds since `child`'s open stall episode began; `None` when it is
    /// not stalled (§5.5).
    #[must_use]
    pub fn stalled_secs(&self, child: SessionId, now: Instant) -> Option<u64> {
        self.stalls
            .get(&child)
            .map(|(_, since)| now.saturating_duration_since(*since).as_secs())
    }
}

/// `tell` from the child actor (155 §4.2): `Some` opens an episode and wakes
/// the parent; `None` ends it.
#[derive(Clone, Debug)]
pub struct ChildStalled {
    /// The child.
    pub child: SessionId,
    /// The wake, or the all-clear.
    pub stall: Option<Stall>,
}

/// `ask` → `Result<PeerWaitRegistered, String>` (155 §5.2): register a
/// `wait_peer`, or answer at once when the condition already holds.
#[derive(Clone, Debug)]
pub struct WaitPeer {
    /// The caller.
    pub session: SessionId,
    /// The caller's tool call (the `waits` row key).
    pub call_id: String,
    /// One of the caller's children: a name or `session:<uuid>`.
    pub to: String,
    /// Non-empty subset of the waitable words.
    pub until: Vec<PeerStateWord>,
    /// Optional deadline in seconds; `Some(0)` is refused.
    pub timeout_secs: Option<u64>,
}

/// What `wait_peer` returns at once (155 §5.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerWaitRegistered {
    /// The pinned child.
    pub child: SessionId,
    /// Its name.
    pub name: String,
    /// Its state now.
    pub state: PeerStateWord,
    /// `state ∈ until`: nothing registered, no wake follows.
    pub holds: bool,
    /// Seconds since `state` became true (0 when unknown).
    pub since_secs: u64,
    /// Effective timeout in seconds (`None` = no deadline).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// `true` when the requested `timeout_secs` exceeded 3600 s and was clamped.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clamped: bool,
}

/// `ask` → `Result<PeerMessageWaitOutcome, String>`: register a blocking
/// `wait_peer` (`final` / `replied:<id>`), or return immediately when a
/// matching message already arrived or the child is already finished/gone.
#[derive(Clone, Debug)]
pub struct WaitPeerMessage {
    /// The caller session.
    pub session: SessionId,
    /// The enclosing tool call id (`python` cell call id when python-hosted,
    /// otherwise `wait_peer`'s own `call_id`).
    pub enclosing_call_id: String,
    /// Target child name or `session:<uuid>` (or local peer address for `replied:<id>`).
    pub to: String,
    /// Non-empty list of blocking message conditions.
    pub conditions: Vec<PeerMessageCondition>,
}

/// Outcome of [`WaitPeerMessage`] from `Agents` (never blocks the supervisor actor).
#[derive(Debug)]
pub enum PeerMessageWaitOutcome {
    /// Already satisfied (or child already finished/gone); no waiter registered.
    Ready(PeerMessageWaitResult),
    /// Waiter registered; the tool awaits `rx` up to its timeout.
    Pending {
        /// Key for [`DropPeerMessageWait`] on timeout or cancellation.
        wait_id: Uuid,
        /// The resolved target session.
        child: SessionId,
        /// The target's display name.
        name: String,
        /// Oneshot resolved by `deliver_result` / `deliver_step` / lifecycle hooks.
        rx: oneshot::Receiver<PeerMessageWaitResult>,
    },
}

/// `tell`: remove a blocking `wait_peer` entry on timeout or cancellation.
#[derive(Clone, Copy, Debug)]
pub struct DropPeerMessageWait(pub Uuid);

/// `tell`: release an exchange that was directly marked `consumed` for a
/// blocking `wait_peer` when the wait was cancelled or dropped before the
/// model could read it, flipping it back to `accepted` and enqueueing normal
/// `<message>` intake for `caller`. Claimed exclusively from
/// `Agents.activity.consumed_by_call` so it cannot double-release with
/// [`SettleWaitedCall`].
#[derive(Clone, Debug)]
pub struct ReleaseWaitedMessage {
    /// The waiting session (the exchange's recipient).
    pub caller: SessionId,
    /// The enclosing tool call id under which the exchange was registered.
    pub enclosing_call_id: String,
    /// The durable peer-exchange id that was consumed directly.
    pub exchange_id: Uuid,
}

/// `tell`: settle all blocking `wait_peer` exchanges registered under
/// `(caller, enclosing_call_id)` when the enclosing tool call (`python` when
/// python-hosted, else `wait_peer` itself) reaches its terminal batch record in
/// `Turn::finish_batch`.
///
/// When `keep` is `true`, the enclosing call's real terminal output was
/// persisted in session history, so registered exchanges are deregistered
/// without release. When `keep` is `false`, any still-live blocking waits for
/// `(caller, enclosing_call_id)` are expired and every registered exchange not
/// already released is released once back to `accepted` + `<message>` intake.
#[derive(Clone, Debug)]
pub struct SettleWaitedCall {
    /// The waiting session (the exchanges' recipient).
    pub caller: SessionId,
    /// The enclosing tool call id (`python` cell call id when python-hosted,
    /// otherwise `wait_peer`'s own `call_id`).
    pub enclosing_call_id: String,
    /// `true` when the enclosing call's real terminal output was stored in
    /// session history; `false` when it was cancelled, skipped, or failed to
    /// store.
    pub keep: bool,
}

/// `ask` → `PeerStateWord`: current state word of `child` (used on timeout).
#[derive(Clone, Copy, Debug)]
pub struct GetPeerWord(pub SessionId);

/// `ask` → `usize`: current number of live blocking `wait_peer` waiters (tests).
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub struct BlockingWaitCount;

/// `ask` → `usize`: current number of registered consumed exchanges for
/// `(caller, enclosing_call_id)` (tests).
#[cfg(test)]
#[derive(Clone, Debug)]
pub struct RegisteredConsumedCount {
    /// The caller session.
    pub caller: SessionId,
    /// The enclosing tool call id.
    pub enclosing_call_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: fn(u64) -> Duration = Duration::from_secs;

    fn monitor() -> (ChildActivity, Instant) {
        (
            ChildActivity::new(ActivityConfig::default()),
            Instant::now(),
        )
    }

    /// §3.2 `no_first_update`: the deadline is `delivered + 60 s`; 59 s is
    /// not a stall, 60 s is, with the seconds since delivery.
    #[test]
    fn no_first_update_fires_at_the_threshold() {
        let (mut a, t0) = monitor();
        assert_eq!(a.deadline(t0), None, "no turn, nothing due");
        a.delivered(t0);
        assert_eq!(a.deadline(t0), Some(t0 + S(60)));
        assert_eq!(a.fire(t0 + S(59)), None);
        let stall = a.fire(t0 + S(60)).expect("fires at 60 s");
        assert_eq!(stall.phase, StallPhase::NoFirstUpdate);
        assert_eq!(stall.quiet_secs, 60);
        assert_eq!(stall.last, "");
        assert_eq!(a.stalled(), Some(StallPhase::NoFirstUpdate));
        assert_eq!(a.deadline(t0 + S(60)), None, "episode open: nothing due");
    }

    /// §3.2 `silent`: 180 s after the last update, only with no tool call in
    /// progress; `ToolStarted` suspends the deadline, `ToolFinished` resumes
    /// it from the finish; `last` names the tool.
    #[test]
    fn silent_fires_only_without_a_tool_call_in_progress() {
        let (mut a, t0) = monitor();
        a.delivered(t0);
        a.update(t0 + S(5), ChildUpdate::Message);
        assert_eq!(a.deadline(t0), Some(t0 + S(185)));
        a.update(t0 + S(10), ChildUpdate::ToolStarted("shell: cargo check"));
        assert_eq!(a.tools_in_progress(), 1);
        assert_eq!(
            a.deadline(t0),
            None,
            "a tool call in progress is never a stall"
        );
        assert_eq!(a.fire(t0 + S(1000)), None);
        a.update(t0 + S(1000), ChildUpdate::ToolFinished);
        assert_eq!(a.tools_in_progress(), 0);
        assert_eq!(
            a.deadline(t0),
            Some(t0 + S(1180)),
            "resumes from the finish"
        );
        assert_eq!(a.fire(t0 + S(1179)), None);
        let stall = a.fire(t0 + S(1180)).expect("silent at 180 s");
        assert_eq!(stall.phase, StallPhase::Silent);
        assert_eq!(stall.quiet_secs, 180);
        assert_eq!(stall.last, "shell: cargo check");
    }

    /// §3.2: one `Some` per episode; the next update re-arms and the next
    /// episode fires again; the turn end clears everything.
    #[test]
    fn one_wake_per_episode_rearmed_by_update() {
        let (mut a, t0) = monitor();
        a.delivered(t0);
        assert!(a.fire(t0 + S(60)).is_some());
        assert_eq!(a.fire(t0 + S(120)), None, "same episode");
        a.update(t0 + S(130), ChildUpdate::Thinking);
        assert_eq!(a.stalled(), None);
        assert_eq!(a.deadline(t0), Some(t0 + S(310)));
        assert!(a.fire(t0 + S(310)).is_some(), "next episode");
        assert_eq!(a.fire(t0 + S(400)), None);
        a.turn_ended(t0 + S(400));
        assert_eq!(a.stalled(), None);
        assert_eq!(a.deadline(t0), None);
        assert_eq!(a.last(), "thinking", "what it did last survives the turn");
    }

    /// §3.2: `first_update_secs = 0` disables that rule; `silent_secs = 0`
    /// disables the other.
    #[test]
    fn zero_disables_a_rule() {
        let t0 = Instant::now();
        let mut a = ChildActivity::new(ActivityConfig {
            first_update_secs: 0,
            silent_secs: 180,
        });
        a.delivered(t0);
        assert_eq!(a.deadline(t0), None);
        assert_eq!(a.fire(t0 + S(3600)), None);
        a.update(t0 + S(1), ChildUpdate::Message);
        assert_eq!(a.deadline(t0), Some(t0 + S(181)));
        let mut b = ChildActivity::new(ActivityConfig {
            first_update_secs: 60,
            silent_secs: 0,
        });
        b.delivered(t0);
        b.update(t0 + S(1), ChildUpdate::Message);
        assert_eq!(b.deadline(t0), None);
        assert_eq!(b.fire(t0 + S(3600)), None);
    }

    /// §3.1: a continuation turn has no `delivered`, so only `silent` applies.
    #[test]
    fn continuation_turn_only_fires_silent() {
        let (mut a, t0) = monitor();
        a.update(t0, ChildUpdate::Message);
        assert_eq!(a.deadline(t0), Some(t0 + S(180)));
        assert_eq!(a.fire(t0 + S(60)), None);
        let stall = a.fire(t0 + S(180)).expect("silent");
        assert_eq!(stall.phase, StallPhase::Silent);
        assert_eq!(stall.last, "message");
    }

    fn facts() -> PeerFacts {
        PeerFacts {
            live: true,
            dead: false,
            running: false,
            approval: false,
            ask: false,
            requires_action: false,
            stalled_secs: None,
            result_delivered: true,
            queued: false,
            reports: Reports {
                permission: true,
                turn_end: true,
                session_load: true,
            },
        }
    }

    /// §5.1 precedence: blocked > stalled > done > idle > running;
    /// `turn_end = false` turns idle/done into running; `dead` or `!live`
    /// is `not_running` over everything.
    #[test]
    fn peer_state_precedence() {
        use PeerStateWord::*;
        let f = facts();
        assert_eq!(peer_state_of(&f), Done);
        assert_eq!(
            peer_state_of(&PeerFacts {
                queued: true,
                ..f.clone()
            }),
            Idle
        );
        assert_eq!(
            peer_state_of(&PeerFacts {
                result_delivered: false,
                ..f.clone()
            }),
            Idle
        );
        assert_eq!(
            peer_state_of(&PeerFacts {
                running: true,
                ..f.clone()
            }),
            Running
        );
        let stalled = PeerFacts {
            stalled_secs: Some(184),
            running: true,
            ..f.clone()
        };
        assert_eq!(
            peer_state_of(&stalled),
            Stalled,
            "stalled beats running/done"
        );
        assert_eq!(
            peer_state_of(&PeerFacts {
                approval: true,
                ..stalled.clone()
            }),
            Blocked,
            "blocked beats stalled"
        );
        assert_eq!(
            peer_state_of(&PeerFacts {
                ask: true,
                ..f.clone()
            }),
            Blocked
        );
        assert_eq!(
            peer_state_of(&PeerFacts {
                requires_action: true,
                ..f.clone()
            }),
            Blocked
        );
        let no_turn_end = PeerFacts {
            reports: Reports::default(),
            ..f.clone()
        };
        assert_eq!(
            peer_state_of(&no_turn_end),
            Running,
            "no turn_end: never idle/done"
        );
        assert_eq!(
            peer_state_of(&PeerFacts {
                stalled_secs: Some(1),
                ..no_turn_end
            }),
            Stalled,
            "stalls are time facts (§3.6)"
        );
        assert_eq!(
            peer_state_of(&PeerFacts {
                dead: true,
                approval: true,
                ..f.clone()
            }),
            NotRunning
        );
        assert_eq!(peer_state_of(&PeerFacts { live: false, ..f }), NotRunning);
    }
}
