//! [`AcpChild`]: one external harness — a process from `agents.yaml` or a
//! dialled node (32 §6.5) — bound to one theuth session (design doc 06 §3.2–§3.5,
//! §8.7). It answers the same [`UserInput`], [`CancelTurn`] and [`IsRunning`]
//! messages as a native `Session`, so the supervisor, roster, approvals and
//! `<subagent_result>` delivery are unchanged; every `session/update` becomes
//! an [`AgentEvent`] on the theuth session id (§3.3), every
//! `session/request_permission` goes through the registry's one approval gate
//! (§3.4, §8.8). Turn claims, input consumption and returns go to the
//! supervisor's continuation ledger (47 §4.3); the harness's plan is the
//! session's persistent todo snapshot (47 §5.3).

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use acp::{Connect, Harness, Permission, Transport, Update};
use agent_client_protocol::v1::schema::{
    AvailableCommand, AvailableCommandInput, PermissionOptionKind, Plan, PlanEntryStatus,
    RequestPermissionOutcome, SelectedPermissionOutcome, SessionUpdate, ToolCallStatus,
    Usage as AcpUsage, UsageUpdate,
};
use genai::chat::{ChatMessage, MessageContent, ToolCall, ToolResponse};
use kameo::Actor;
use kameo::actor::{ActorRef, WeakActorRef};
use kameo::error::ActorStopReason;
use kameo::message::{Context, Message};
use runtime::{InputId, Runtime, SessionId, TurnId};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio_util::sync::CancellationToken;
use tools::{Decision, ExternalApproval, ExternalVerdict, REGISTRY_ACTOR, ToolRegistry};
use uuid::Uuid;

use crate::activity::{ActivityConfig, ChildActivity, ChildStalled, ChildUpdate};
use crate::communication::{PeerConsumed, PeerTurnFinished};
use crate::continuation::{
    self, ActorStopped, InputConsumed, InputDropped, InputTicket, SessionUnknown, TurnEntered,
    TurnReturned,
};
use crate::cost::{MeterUpdate, Money, TokenTotals};
use crate::durability::handoff;
use crate::loop_::{
    AllowedPeerInput, AllowedUserInput, CancelPeerScope, CancelTurn, DISPLAY_OUTPUT_CHARS,
    IsRunning, PEER_INTAKE, PeerInput, PeerMeta, QueuedInputs, ReleaseHeld, SuppressPeerInputs,
    UserInput, WithdrawInput, peer_wrapper, refuse_peer,
};
use crate::store::Store;
use crate::store::communication::CommError;
use crate::supervisor::Deliver;
use crate::todo::{Status, Todo, TodoSource};
use crate::{AGENT_ACTOR, AgentEvent, Agents, HarnessCommand, QueuedInput, Usage, attach};

mod idle;
mod observed;
pub use observed::CancelObserved;
use observed::Observed;

/// Grace after `session/cancel` before the process is killed (06 §3.5).
const CANCEL_GRACE: Duration = Duration::from_secs(5);
/// Longest a harness may take to connect — `initialize` + `session/new` or
/// `session/load` — before the child errors (R2.1); a hung `omp acp` must not
/// hold its permit forever.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(120);
/// Longest a busy-refused prompt keeps retrying (R2.5), whatever the request
/// deadline: after this the busy refusal is the turn's error.
const BUSY_RETRY: Duration = Duration::from_secs(600);
/// Stored result of a tool call the harness never reported finished (06 §3.6).
const NOT_FINISHED: &str =
    "ERROR: not finished: the turn ended before the harness reported this call";
/// Backoff between `session/prompt` attempts a busy harness refused (06 §3.5,
/// 2026-09-24): the last step repeats until the request deadline.
const RETRY: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(30),
];
/// A continuation turn (harness work after its prompt returned, 06 §3.5)
/// closes once no `session/update` arrived for this long.
pub(crate) const CONTINUATION_QUIET: Duration = Duration::from_secs(120);
/// `TurnFinished.stop_reason` of a continuation turn: the supervisor hands
/// nothing to the parent for it.
pub const HARNESS_CONTINUED: &str = "harness_continued";
/// `TurnStarted.text` of a continuation turn: a harness wrapper, so no UI
/// renders it as a user message.
const CONTINUED_NOTE: &str = "<runtime>harness still working after its turn ended</runtime>";
/// 06 §8.6: the `<runtime>` note ahead of the message(s) a steer delivers.
const STEER_NOTE: &str = "your previous turn was interrupted to deliver the message(s) below; handle them, then resume the work you were doing";
/// 06 §8.6: the `<runtime>` note of a nudge after a message drew no activity.
const NUDGE_NOTE: &str = "you have a new message above; continue";

/// The actor. Spawn with `AcpChild::spawn(AcpChild::new(..))`; the process
/// starts in `on_start` and dies with the actor.
pub struct AcpChild {
    id: SessionId,
    /// `agents.yaml` key or node name; shown as the turn's model.
    name: String,
    store: Store,
    rt: Runtime,
    /// How to start the process; taken by `on_start`.
    connect: Option<Connect>,
    /// Disable the external harness's inner sandbox under theuth's outer OS guard (232 §8).
    disable_inner_sandbox: bool,
    /// `Some` once `initialize` + `session/new|load` succeeded.
    harness: Option<Harness>,
    /// Why the connection failed; the next input is failed with it.
    dead: Option<String>,
    /// A dialled node rather than a child process (32 §6.5): losing the
    /// connection does not prove the remote stopped (47 §4.2 rule 6).
    remote: bool,
    /// A prompt was ever sent over this connection: on a remote, work that
    /// may outlive the prompt and this connection, so a disconnect is an
    /// unknown outcome even when idle. A never-prompted remote is clean.
    worked: bool,
    /// Inputs waiting for the connection or for the prompt in flight.
    queue: VecDeque<Queued>,
    /// Inputs a `hold_queue` Stop took out of `queue` ([`CancelTurn::hold_queue`]): no `next`,
    /// steer or `take_steers` sees them until [`ReleaseHeld`]; withdraw drops them. In memory
    /// only, like `queue`; a dead connection fails them with it ([`Self::drain`]).
    held: VecDeque<Queued>,
    /// The `session/prompt` in flight, or a continuation turn (06 §3.5).
    turn: Option<Turn>,
    /// `Agents::request_deadline`: how long a busy-refused prompt keeps retrying,
    /// capped by `busy` ([`BUSY_RETRY`]).
    deadline: Duration,
    /// [`RETRY`], [`CONTINUATION_QUIET`], [`BUSY_RETRY`], [`CONNECT_TIMEOUT`]
    /// and [`CANCEL_GRACE`]; tests shorten them.
    retry: [Duration; 4],
    quiet: Duration,
    busy: Duration,
    connect_timeout: Duration,
    grace: Duration,
    /// Cancelled when the harness connection ends: permission asks outside a
    /// live turn wait on this, not on a turn.
    alive: CancellationToken,
    /// The row's title was checked/set.
    titled: bool,
    /// An unusable `usage_update.cost` was already logged (once per connection).
    meter_warned: bool,
    /// `agents.yaml` `model:`, or a node child's spawn `model` — shown when the harness reports no model (06 §8.2).
    fallback_model: Option<String>,
    /// The model last persisted and published for this session (06 §8.2):
    /// the harness's `configOptions` model select, else [`Self::fallback_model`].
    harness_model: Option<String>,
    /// The manifest last persisted and published (75 §3).
    harness_commands: Vec<HarnessCommand>,
    /// Last `usage_update.used` (75 §5): a session fact, arriving with or
    /// without a turn open; `TurnFinished.context`.
    context: u32,
    /// Last `usage_update.size` persisted and published; `None` until reported.
    context_size: Option<u32>,
    /// The last turn opened: what a turnless `ContextUsed` is attributed to.
    last_turn: Option<TurnId>,
    /// Skills written into the cwd for this child (75 §4); removed with the
    /// connection, whatever stopped it.
    skills: Option<crate::skills::Materialised>,
    /// `(key, value)` option changes asked for mid-turn (75 §8): sent at
    /// `PromptDone`, before the next queued input's prompt.
    pending_options: Vec<(String, String)>,
    /// Runtime notes for the harness, each sent as `<runtime>…</runtime>`
    /// ahead of the first prompt's text and never persisted (75 §10, §4).
    notes: Vec<String>,
    /// A pending [`Respawn`] (its token budget), acted on at `Connected`.
    respawn: Option<usize>,
    /// Watch-only children the harness runs inside itself (141 §7.2).
    observed: Observed,
    /// Where omp keeps its transcripts (`<home>/.omp/agent/sessions`, 141
    /// §6.4 feed 2): the engine's home; tests point it at a scratch dir.
    omp_home: std::path::PathBuf,
    /// 155 §3: the stall monitor, fed by `prompt`, the update arm and `finish`.
    activity: ChildActivity,
    /// 155 §3.3: the one armed `StallCheck` timer.
    stall: Option<AbortHandle>,
    /// 176 A1: the last ACP traffic in either direction (connect, an
    /// update, a turn's end, an option change) — the idle clock.
    quiet_since: Instant,
    /// 06 §8.6: the entry's steering keys.
    steer: acp::Steer,
    /// 06 §8.6: the armed batching window of the next interrupt.
    steer_timer: Option<AbortHandle>,
    /// `session/prompt`s sent on this connection; [`Turn::prompt`] names
    /// the one whose response ends the turn.
    prompts: u64,
    /// Change B (`pause_all`): watcher armed when `next`/`prompt`/`reprompt`
    /// holds inputs back while paused; tells `DrainPaused` on resume.
    pause_all_waiter: Option<AbortHandle>,
    /// Injectable clock for usage-limit parking so tests advance time without sleeping.
    clock: Arc<dyn crate::clock::ParkClock>,
    /// Handle to the owning supervisor actor for usage-limit model fallback
    /// (01a25e20-27c3); avoids depending on global `AGENT_ACTOR` registration in tests.
    supervisor: Option<ActorRef<Agents>>,
    /// Engine-wide limits hub (`LimitsHub::global()` in prod; injectable in tests).
    limits: crate::limits::LimitsHub,
    /// Active registration guard while this local child runs `agy acp`.
    agy_guard: Option<crate::limits::AgySessionGuard>,
    /// Silent ACP `/usage` probe in flight when `available_commands_update`
    /// advertised `"usage"` on a live local `agy` child.
    agy_usage_probe: Option<AgyUsageProbe>,
}

/// In-flight silent `/usage` command sent over a live `agy` ACP session that
/// explicitly advertised `"usage"` in `available_commands_update`.
struct AgyUsageProbe {
    prompt_id: u64,
    text: String,
}

/// Why theuth itself cancelled the prompt in flight (06 §8.6): not a stop —
/// the response re-prompts the same turn under [`Self::note`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Interrupt {
    /// Peer message(s) are queued behind the turn.
    Steer,
    /// The prompt carrying a message drew no activity.
    Nudge,
}

impl Interrupt {
    fn note(self) -> &'static str {
        match self {
            Self::Steer => STEER_NOTE,
            Self::Nudge => NUDGE_NOTE,
        }
    }
}

/// One input waiting its turn: the caller's [`InputId`], the supervisor's
/// admission ticket (47 §4.3; consumed when the turn persists the text), the
/// text and, for a peer exchange, its durable identity (50 §7).
struct Queued {
    id: Option<InputId>,
    ticket: Option<InputTicket>,
    text: String,
    /// Attached files (`UserInput::files`); empty for peer/synthetic inputs.
    files: Vec<PathBuf>,
    /// Owning A2A request scope, if any (50 §6.3).
    scope: Option<Uuid>,
    peer: Option<PeerMeta>,
    /// 172: the channel that delivered the input (`UserInput::channel`).
    channel: Option<crate::ChannelOrigin>,
    /// `true`: hold until the running turn ends (do not interrupt mid-turn).
    defer: bool,
    /// `true` for internal synthetic inputs (respawn briefs) that never steer.
    synthetic: bool,
    /// When this actor accepted the input: the busy-retry deadline counts from here.
    admitted: Instant,
    /// Round 5 (`pause_all`): structured authorization from the supervisor that
    /// this input is owner-origin or within an owner-driven tree.
    allow_paused: bool,
}

impl Queued {
    /// Whether this queued input may interrupt an active turn of scope `scope`
    /// under `SteerMode::Interrupt` (non-deferred user input or peer message).
    fn can_steer(&self, scope: Option<Uuid>) -> bool {
        !self.defer && !self.synthetic && self.scope == scope
    }
}

/// Per-turn state the translation accumulates into (06 §3.3). Text and tool
/// calls are queued on `messages` as ordinary chat messages in arrival order
/// (06 §3.6); the actor persists the queue before publishing the events.
pub(crate) struct Turn {
    /// theuth session.
    session: SessionId,
    /// theuth turn.
    id: TurnId,
    /// Accumulated `agent_message_chunk` text: the turn's result for the parent.
    text: String,
    /// Byte length of `text` already queued as assistant messages.
    flushed: usize,
    /// Translated but not yet persisted messages, in order.
    messages: Vec<ChatMessage>,
    /// Calls started and not yet finished, in start order.
    open: Vec<String>,
    /// Latest content snapshot; a terminal status may arrive without its earlier Diff blocks.
    tool_content: HashMap<String, Vec<agent_client_protocol::v1::schema::ToolCallContent>>,
    /// The last queued message is a tool response: the turn must still close
    /// with an assistant row so the next user message opens a turn.
    tool_last: bool,
    /// Last `tool_call_update` output: what the parent gets when the harness
    /// ends the turn without text (opencode after a rejected permission).
    last_tool: Option<String>,
    /// `PromptResponse.usage` of this turn's prompt (75 §7), mapped by
    /// [`tokens_of`]; `None` when the harness sent none or the turn never
    /// prompted (continuation, error).
    tokens: Option<TokenTotals>,
    /// Cancelled with the turn: pending permission asks answer `cancelled`.
    cancel: CancellationToken,
    /// Kill timer armed by [`CancelTurn`].
    kill: Option<AbortHandle>,
    /// Owning A2A request scope of the input that opened the turn (50 §6.3):
    /// the turn is that task's work and reports as such.
    scope: Option<Uuid>,
    /// The prompt text, attached files, and admission time, for a busy retry;
    /// `None` for a continuation turn.
    input: Option<(String, Vec<PathBuf>, Instant)>,
    /// Busy refusals so far; indexes the retry schedule.
    retries: usize,
    /// The pending busy retry.
    retry: Option<AbortHandle>,
    /// Pending timer for a turn parked on a provider usage limit (`resume_at`).
    usage_park: Option<AbortHandle>,
    /// Parsed reset instant while this turn is parked on a provider usage limit.
    parked_until: Option<chrono::DateTime<chrono::Utc>>,
    /// Usage-limit parks this turn has taken (the first park and every re-park
    /// after a resume). A new turn starts at 0, so a turn that succeeds resets it.
    usage_parks: u32,
    /// Opened by harness updates after its prompt returned (06 §3.5): no
    /// parent hand-off, closed by [`CONTINUATION_QUIET`], the next prompt or
    /// the harness closing.
    continuation: bool,
    /// The quiet timer of a continuation turn.
    quiet: Option<AbortHandle>,
    /// 91: when the first `agent_thought_chunk` of the current thinking
    /// arrived; taken by the first message chunk or new tool call after it.
    thinking: Option<Instant>,
    /// Id of the `session/prompt` whose response ends this turn; an older
    /// prompt's response (superseded by a queue-mode nudge, 06 §8.6) does not.
    prompt: u64,
    /// Id of this turn's first `session/prompt`; 0 before it (and for a
    /// continuation turn).
    first: u64,
    /// 06 §8.6: theuth sent `session/cancel` for its own reason.
    interrupt: Option<Interrupt>,
    /// 06 §8.6: the no-activity watch after a prompt that carries a message.
    watch: Option<AbortHandle>,
    /// Nudges sent since the harness last streamed.
    nudges: u32,
}

impl Turn {
    pub(crate) fn new(session: SessionId, id: TurnId, scope: Option<Uuid>) -> Self {
        Self {
            session,
            id,
            text: String::new(),
            flushed: 0,
            messages: Vec::new(),
            open: Vec::new(),
            tool_content: HashMap::new(),
            tool_last: false,
            last_tool: None,
            tokens: None,
            cancel: CancellationToken::new(),
            kill: None,
            scope,
            input: None,
            retries: 0,
            retry: None,
            usage_park: None,
            parked_until: None,
            usage_parks: 0,
            thinking: None,
            continuation: false,
            quiet: None,
            prompt: 0,
            first: 0,
            interrupt: None,
            watch: None,
            nudges: 0,
        }
    }

    /// Abort every timer armed on this turn.
    fn disarm(&mut self) {
        for t in [
            self.kill.take(),
            self.retry.take(),
            self.usage_park.take(),
            self.quiet.take(),
            self.watch.take(),
        ]
        .into_iter()
        .flatten()
        {
            t.abort();
        }
    }

    fn assistant(&mut self, text: &str) {
        self.messages
            .push(ChatMessage::assistant(MessageContent::from_text(text)));
        self.tool_last = false;
    }

    /// Queue the text since the last flush as one assistant message.
    fn flush_text(&mut self) {
        if self.flushed < self.text.len() {
            let tail = self.text[self.flushed..].to_owned();
            if !tail.trim().is_empty() {
                self.assistant(&tail);
            }
            self.flushed = self.text.len();
        }
    }

    /// A call started: the text before it keeps its place, then the call.
    fn call_started(&mut self, call_id: &str, name: &str, args: serde_json::Value) {
        self.flush_text();
        self.messages.push(ChatMessage::from(vec![ToolCall {
            call_id: call_id.to_owned(),
            fn_name: name.to_owned(),
            fn_arguments: args,
            thought_signatures: None,
        }]));
        self.tool_last = false;
        self.open.push(call_id.to_owned());
    }

    /// An open call finished: its response, capped like the live output and
    /// `ERROR: `-prefixed on failure so `history()` marks it. A finish for a
    /// call never started (or already finished) is not stored: it would be a
    /// dangling card.
    fn call_finished(&mut self, call_id: &str, output: &str, is_error: bool) {
        let Some(i) = self.open.iter().position(|c| c == call_id) else {
            return;
        };
        self.open.remove(i);
        let text = if is_error && !output.starts_with("ERROR: ") {
            format!("ERROR: {output}")
        } else {
            output.to_owned()
        };
        self.messages.push(ChatMessage::from(vec![ToolResponse::new(
            call_id,
            crate::diff_output::display(&text, DISPLAY_OUTPUT_CHARS),
        )]));
        self.tool_last = true;
    }

    /// The turn's result for the parent: its text, else `error`, else the
    /// last tool result, else `"(no text)"`.
    fn result(&self, error: Option<String>) -> String {
        if !self.text.is_empty() {
            return self.text.clone();
        }
        error
            .or_else(|| {
                self.last_tool.as_ref().map(|t| {
                    format!(
                        "[no reply; last tool result]\n{}",
                        crate::diff_output::strip(t)
                    )
                })
            })
            .unwrap_or_else(|| "(no text)".into())
    }

    /// End of turn: every open call is answered [`NOT_FINISHED`] (pair
    /// invariant), the trailing text is flushed (or `result` stored when no
    /// text arrived at all), and the turn ends on an assistant row.
    fn close(&mut self, result: &str) {
        while let Some(id) = self.open.first().cloned() {
            self.call_finished(&id, NOT_FINISHED, true);
        }
        if self.text.is_empty() {
            self.assistant(result);
        } else {
            self.flush_text();
        }
        if self.tool_last {
            self.assistant("");
        }
    }

    /// 06 §8.6: the turn goes on past an interrupt. Open calls are answered
    /// [`NOT_FINISHED`], the text so far is flushed and the segment ends on
    /// an assistant row, so the rows of the message delivered next follow a
    /// closed segment; unlike [`Self::close`] nothing stands in for text
    /// that never came.
    fn cut(&mut self) {
        while let Some(id) = self.open.first().cloned() {
            self.call_finished(&id, NOT_FINISHED, true);
        }
        self.flush_text();
        if self.tool_last {
            self.assistant("");
        }
    }

    /// Add one prompt response's usage (a turn re-prompted after an
    /// interrupt sums its prompts).
    fn add_tokens(&mut self, usage: Option<&AcpUsage>) {
        let Some(n) = usage.map(tokens_of) else {
            return;
        };
        match &mut self.tokens {
            Some(t) => {
                t.input += n.input;
                t.output += n.output;
                t.cache_read += n.cache_read;
                t.cache_write += n.cache_write;
            }
            None => self.tokens = Some(n),
        }
    }
}

/// `tell` (internal): `Harness::connect` returned.
struct Connected(Result<Harness, String>);

/// `tell` (internal): `session/prompt` number `id` returned with its stop
/// reason and the response's token usage, or failed.
struct PromptDone {
    id: u64,
    r: Result<(String, Option<AcpUsage>), String>,
}

/// `tell` (internal): the cancel grace for turn `.0` elapsed.
struct KillTimer(TurnId);

/// Re-prompt sent to an ACP child once its usage-limit reset instant passes.
pub(crate) const USAGE_LIMIT_CONTINUE: &str = "continue where you left off";

/// `tell` (internal): the busy backoff for turn `.0` elapsed; prompt again.
struct Retry(TurnId);

/// `tell` (internal): usage-limit reset instant for turn `.0` passed; re-prompt.
struct UsageLimitResume(TurnId);

/// Parameters bundled for [`AcpChild::handoff_fallback_switch`].
struct FallbackSwitchHandoff {
    turn_id: TurnId,
    target: crate::supervisor::AcpSwitchTarget,
    from_label: String,
    to_label: String,
    step: usize,
    total: usize,
    reason: crate::loop_::FallbackReason,
    error: String,
    from_update_text: bool,
}

/// Reply delivered back to [`AcpChild`] after asking [`Agents`] for the next
/// fallback entry (01a25e20-27c3).
struct UsageLimitFallbackDecision {
    turn: TurnId,
    reason: crate::loop_::FallbackReason,
    error: String,
    from_update_text: bool,
    decision: crate::supervisor::AcpFallbackDecision,
}

/// Most re-parks a turn takes on a persisting usage limit, after its first
/// park; the next one fails the turn with a usage-limit error.
const MAX_USAGE_REPARKS: u32 = 5;

/// What [`AcpChild::park_usage_limit`] did.
enum Park {
    /// The turn is parked until the (bounded) reset.
    Parked,
    /// Parking is not allowed (kill switch, cancelled or continuation turn).
    Declined,
    /// The re-park cap is spent: fail the turn with this error.
    Exhausted(String),
}

/// `tell` (internal): continuation turn `.0` saw no update for [`CONTINUATION_QUIET`].
struct Quiet(TurnId);

/// `tell` (internal, 155 §3.3): the stall deadline passed — `activity.fire`.
struct StallCheck;

/// `tell` (internal, 06 §8.6): the batching window armed while turn `.0`
/// was open elapsed; interrupt it for the queued peer message(s).
struct SteerNow(TurnId);

/// `tell` (internal, 06 §8.6): turn `.0`'s message prompt drew no activity
/// within `nudge_after`.
struct NudgeCheck(TurnId);

/// `ask` → `Result<acp::SetOptionResult, String>` (75 §8): set the harness's
/// config option `config_id` (an id, or the alias `model` / `effort`) to
/// `value`. Idle → sent now; a turn in flight → queued and sent at its end
/// (`pending: true`). A missing option or an unlisted value is refused with
/// the list; nothing is applied silently.
#[derive(Clone, Debug)]
pub struct SetOption {
    /// Option id or alias.
    pub config_id: String,
    /// One of the option's `options[].value`.
    pub value: String,
}

/// `ask` → `Vec<acp::ConfigOption>`: the harness's config options as they stand.
#[derive(Clone, Copy, Debug, Default)]
pub struct HarnessOptions;

/// `ask` → `()`: record a lifecycle hook event from the running harness process
/// as activity (heartbeat for design 155 stall detection and 06 §8.6 nudge watch)
/// and publish [`AgentEvent::HarnessHook`].
#[derive(Clone, Debug)]
pub struct HookActivity {
    /// Harness identifier (`claude` | `codex` | `omp` | `antigravity`).
    pub harness: String,
    /// Hook event name (`SessionStart`, `PreToolUse`, `PostToolUse`, `Stop`, …).
    pub event: String,
    /// Concise summary extracted from the hook payload.
    pub summary: String,
}

/// `tell` (75 §10): end the connection — killing a local harness process,
/// whether idle or still working on its own after a cancel (06 §8.3) — finish
/// an open turn `cancelled`, fail queued inputs and stop the actor. The
/// supervisor then respawns from the row with `session/load`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Shutdown;

/// `ask` → `bool`: whether this ACP child runs on a remote mesh node rather
/// than as a local subprocess.
#[derive(Clone, Copy, Debug, Default)]
pub struct IsRemote;

/// `tell`: discard every queued follow-up input without opening synthetic
/// error turns (used before [`Shutdown`] by `stop_subagent`).
#[derive(Clone, Copy, Debug, Default)]
pub struct ClearQueue;

/// `tell`: a runtime note for the harness — sent inside the first
/// `session/prompt` after it, before the user's text. Used after a resume
/// (75 §10): [`CANCELLED_NOTE`] when the replayed turn ended `cancelled`, and
/// one per stored skill that no longer exists (75 §4).
#[derive(Clone, Debug)]
pub struct Note(pub String);

/// `ask` → `bool` (176 A1): stop the harness and this actor when the child
/// is idle (`idle::parkable`) for at least `after`. A probe handled after
/// `until` does nothing, so an ask the supervisor gave up on never stops a
/// child it still counts live. `true` = parked (the actor is stopping).
#[derive(Clone, Copy, Debug)]
pub struct ParkIfIdle {
    /// The idle threshold (`acp.idle_stop_secs`).
    pub after: Duration,
    /// Supervisor side: a turn, approval, ask, peer wait or queued spawn.
    pub pending: bool,
    /// Supervisor side: the session's running jobs and PTYs.
    pub jobs: u32,
    /// The asker's deadline.
    pub until: Instant,
}

/// The [`Note`] after a resume of a cancelled turn: `session/load` replays
/// the unfinished work and the harness would otherwise pick it up.
pub const CANCELLED_NOTE: &str = "your previous turn was cancelled by the user before it finished; do not continue it — answer only the message below";

/// `tell` (109 §7.3): this actor is the boot respawn of a child whose
/// parent's open turn waits on its result. Once connected, the child is
/// prompted with a first input the supervisor never typed: the short
/// [`handoff::restored_note`] when `session/load` restored the harness
/// context, else the delta handoff ([`handoff::compose_handoff`]) under
/// `.0` tokens. Its turn ends through the ordinary path, so the parent's
/// wait is answered exactly as a live child's result would be — as an
/// error result when the harness cannot even be connected.
#[derive(Clone, Copy, Debug)]
pub struct Respawn(pub usize);

/// Persisted user text of a respawn whose harness never connected (109
/// §7.3): the error result the parent gets needs a turn to ride on.
const RESPAWN_FAILED_INPUT: &str = "<runtime>respawn after a theuth restart</runtime>";

/// A `session/set_config_option` round trip is bounded so a hung harness
/// cannot hold the actor's mailbox.
// ponytail: the option request is awaited on the mailbox (one short round
// trip on an idle harness); move to a delegated reply if a harness is seen
// stalling it.
const OPTION_TIMEOUT: Duration = Duration::from_secs(10);

impl AcpChild {
    /// Bind session `id` to harness `name` reached over `transport`, prompting
    /// in `cwd`; `resume` is the stored ACP session id to `session/load`;
    /// `fallback_model` is the entry's `model:` label, or a node child's spawn `model` (06 §8.2); `meta` is
    /// what a remote theuth reads from `session/new` `_meta` and `model` /
    /// `effort` the picks a local harness switches to through its options
    /// (67 §8, 75 §8); `mcp_servers` goes into `session/new.mcpServers`
    /// (75 §9); `deadline` is how long a prompt the harness refuses as busy
    /// is retried.
    #[allow(clippy::too_many_arguments)] // one call site (the supervisor); a builder would only rename the fields
    pub fn new(
        id: SessionId,
        name: String,
        transport: Transport,
        cwd: PathBuf,
        resume: Option<String>,
        fallback_model: Option<String>,
        meta: Option<acp::SessionMeta>,
        model: Option<String>,
        effort: Option<String>,
        deadline: Duration,
        store: Store,
        rt: Runtime,
        skills: crate::skills::Materialised,
        mcp_servers: Vec<agent_client_protocol::v1::schema::McpServer>,
    ) -> Self {
        let remote = matches!(transport, Transport::Dial(_));
        let connect = Connect {
            transport,
            cwd,
            resume,
            stderr_log: rt.data_dir.join("logs").join(format!("acp-{name}.log")),
            meta,
            model,
            effort,
            mcp_servers,
            harness_key: None,
            claude_plugin_dir: None,
        };
        Self {
            id,
            name,
            store,
            rt,
            connect: Some(connect),
            disable_inner_sandbox: false,
            harness: None,
            dead: None,
            remote,
            worked: false,
            queue: VecDeque::new(),
            held: VecDeque::new(),
            turn: None,
            deadline,
            retry: RETRY,
            quiet: CONTINUATION_QUIET,
            busy: BUSY_RETRY,
            connect_timeout: CONNECT_TIMEOUT,
            grace: CANCEL_GRACE,
            alive: CancellationToken::new(),
            titled: false,
            meter_warned: false,
            fallback_model,
            harness_model: None,
            harness_commands: Vec::new(),
            context: 0,
            context_size: None,
            last_turn: None,
            skills: Some(skills),
            pending_options: Vec::new(),
            notes: Vec::new(),
            respawn: None,
            observed: Observed::default(),
            omp_home: std::env::home_dir().unwrap_or_default(),
            activity: ChildActivity::new(ActivityConfig::default()),
            stall: None,
            quiet_since: Instant::now(),
            steer: acp::Steer::default(),
            steer_timer: None,
            prompts: 0,
            pause_all_waiter: None,
            clock: crate::clock::system_clock(),
            supervisor: None,
            limits: crate::limits::LimitsHub::global().clone(),
            agy_guard: None,
            agy_usage_probe: None,
        }
    }

    /// Inject the limits hub fed by `agy` ACP `/usage` observations (defaults to `LimitsHub::global()`).
    #[must_use]
    pub fn with_limits(mut self, limits: crate::limits::LimitsHub) -> Self {
        self.limits = limits;
        self
    }

    /// Inject the clock used for usage-limit parking timers.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn crate::clock::ParkClock>) -> Self {
        self.clock = clock;
        self
    }

    /// Attach the owning supervisor actor for usage-limit model fallback (01a25e20-27c3).
    #[must_use]
    pub fn with_supervisor(mut self, supervisor: Option<ActorRef<Agents>>) -> Self {
        self.supervisor = supervisor;
        self
    }

    /// 155 §3.5: the `agent.activity` thresholds for this child's monitor.
    #[must_use]
    pub fn with_activity(mut self, cfg: ActivityConfig) -> Self {
        self.activity = ChildActivity::new(cfg);
        self
    }

    /// 06 §8.6: the entry's steering keys.
    #[must_use]
    pub fn with_steer(mut self, steer: acp::Steer) -> Self {
        self.steer = steer;
        self
    }

    /// Pass the `agents.yaml` key and extracted Claude plugin directory (when
    /// `plugin` is enabled) down to [`acp::Connect`].
    #[must_use]
    pub fn with_plugin(mut self, harness_key: String, claude_plugin_dir: Option<PathBuf>) -> Self {
        if let Some(c) = &mut self.connect {
            c.harness_key = Some(harness_key);
            c.claude_plugin_dir = claude_plugin_dir;
        }
        self
    }

    /// 232 §8: disable the external harness's inner sandbox (Claude Code settings JSON,
    /// Codex full-access mode) when running inside theuth's outer OS guard.
    #[must_use]
    pub fn with_disable_inner_sandbox(mut self, disable: bool) -> Self {
        self.disable_inner_sandbox = disable;
        self
    }

    /// 155 §3.3: (re)arm the one `StallCheck` timer at `activity.deadline`,
    /// or disarm it when nothing can fire.
    fn arm_stall(&mut self, me: &ActorRef<Self>) {
        if let Some(h) = self.stall.take() {
            h.abort();
        }
        let now = Instant::now();
        if let Some(at) = self.activity.deadline(now) {
            self.stall = Some(Self::timer(
                me,
                at.saturating_duration_since(now),
                StallCheck,
            ));
        }
    }

    /// 155 §3.1: feed one `session/update` to the monitor; a tool call born
    /// terminal starts and finishes in one step. The all-clear goes to the
    /// supervisor when this update ends an open episode (§3.3).
    async fn observe_update(&mut self, update: &SessionUpdate) {
        let was_stalled = self.activity.stalled().is_some();
        let now = Instant::now();
        match update {
            SessionUpdate::AgentMessageChunk(_) => self.activity.update(now, ChildUpdate::Message),
            SessionUpdate::AgentThoughtChunk(_) => self.activity.update(now, ChildUpdate::Thinking),
            SessionUpdate::ToolCall(tc) => {
                self.activity
                    .update(now, ChildUpdate::ToolStarted(&tc.title));
                if finished(tc.status).is_some() {
                    self.activity.update(now, ChildUpdate::ToolFinished);
                }
            }
            SessionUpdate::ToolCallUpdate(u) if u.fields.status.and_then(finished).is_some() => {
                self.activity.update(now, ChildUpdate::ToolFinished);
            }
            _ => self.activity.update(now, ChildUpdate::Other),
        }
        if was_stalled {
            self.stall_cleared().await;
        }
    }

    /// 155 §3.1: the turn closed; the monitor and its timer rest, and an
    /// open episode is cleared at the supervisor.
    async fn observe_turn_end(&mut self) {
        let was_stalled = self.activity.stalled().is_some();
        self.activity.turn_ended(Instant::now());
        if let Some(h) = self.stall.take() {
            h.abort();
        }
        if was_stalled {
            self.stall_cleared().await;
        }
    }

    /// 155 §4.2: `ChildStalled { stall: None }` — the supervisor drops the episode.
    async fn stall_cleared(&self) {
        continuation::notify(ChildStalled {
            child: self.id,
            stall: None,
        })
        .await;
    }

    async fn publish(&self, ev: AgentEvent) {
        self.rt.publish(ev).await;
    }

    /// 06 §8.2: `model` is what the harness runs on now. Persist and publish
    /// it once per distinct value; a failed write advertises nothing.
    async fn set_harness_model(&mut self, model: String) {
        if self.harness_model.as_deref() == Some(model.as_str()) {
            return;
        }
        if let Err(e) = self.store.set_harness_model(self.id, &model).await {
            tracing::warn!(session = %self.id, "set_harness_model: {e:#}");
            return;
        }
        self.publish(AgentEvent::HarnessModelChanged {
            session: self.id,
            model: model.clone(),
        })
        .await;
        self.harness_model = Some(model);
    }

    /// 75 §3: the harness's `available_commands_update`, the whole manifest
    /// each time. Persist and publish once per distinct value (omp re-sends
    /// on every metadata change, opencode once per prompt).
    async fn set_harness_commands(&mut self, commands: Vec<AvailableCommand>) {
        let commands: Vec<HarnessCommand> = commands
            .into_iter()
            .map(|c| HarnessCommand {
                name: c.name,
                description: c.description,
                hint: c.input.map(|i| match i {
                    AvailableCommandInput::Unstructured(u) => u.hint,
                    _ => String::new(),
                }),
            })
            .collect();
        if self.harness_commands == commands {
            return;
        }
        if let Err(e) = self.store.set_harness_commands(self.id, &commands).await {
            tracing::warn!(session = %self.id, "set_harness_commands: {e:#}");
            return;
        }
        self.publish(AgentEvent::HarnessCommandsChanged {
            session: self.id,
            commands: commands.clone(),
        })
        .await;
        self.harness_commands = commands;
    }

    /// 75 §5: one `usage_update` — session facts, so handled with or without
    /// a turn open (opencode's may land after the prompt response). `size`
    /// is persisted once per distinct value; the gauge event is attributed
    /// to the open turn or the last one; `cost` goes to the ledger (51 §6.3).
    async fn usage(&mut self, u: UsageUpdate) {
        self.context = u32::try_from(u.used).unwrap_or(u32::MAX);
        let size = u32::try_from(u.size).ok().filter(|s| *s > 0);
        if size.is_some() && size != self.context_size {
            match self
                .store
                .set_context_size(self.id, size.unwrap_or(0))
                .await
            {
                Ok(()) => self.context_size = size,
                Err(e) => tracing::warn!(session = %self.id, "set_context_size: {e:#}"),
            }
        }
        if let Some(turn) = self.turn.as_ref().map(|t| t.id).or(self.last_turn) {
            self.publish(AgentEvent::ContextUsed {
                session: self.id,
                turn,
                context: self.context,
                size: self.context_size,
            })
            .await;
        }
        if let Some(c) = u.cost {
            self.meter(c.amount, &c.currency).await;
        }
    }

    /// Persist the harness's last-known `configOptions` so `harness_options`
    /// and `set_harness_option` work while this child is parked or cold.
    async fn persist_cached_options(&self, options: &[acp::ConfigOption]) {
        if let Err(e) = self.store.set_harness_options(self.id, options).await {
            tracing::warn!(session = %self.id, "set_harness_options: {e:#}");
        }
    }

    /// Cached option list overlaid with any persisted or in-memory pending
    /// changes (empty when never connected).
    async fn cached_options_view(&self) -> Result<Vec<acp::ConfigOption>, String> {
        let (mut options, mut pending) = self
            .store
            .harness_options_state(self.id)
            .await
            .map_err(|e| e.to_string())?;
        for (k, v) in &self.pending_options {
            upsert_pending_option(&mut pending, k.clone(), v.clone());
        }
        overlay_cached_options(&mut options, &pending);
        Ok(options)
    }

    /// Record an option change while the harness connection is not up yet
    /// (connecting or stopped); persisted in `harness_options` and applied on
    /// `Connected` before any queued prompt runs.
    async fn record_offline_option(
        &mut self,
        config_id: &str,
        value: &str,
    ) -> Result<acp::SetOptionResult, String> {
        let (mut options, mut pending) = self
            .store
            .harness_options_state(self.id)
            .await
            .map_err(|e| e.to_string())?;
        for (k, v) in &self.pending_options {
            upsert_pending_option(&mut pending, k.clone(), v.clone());
        }
        overlay_cached_options(&mut options, &pending);
        let recorded =
            record_cached_option(&self.name, &mut options, &mut pending, config_id, value)?;
        self.store
            .save_harness_options_state(self.id, &options, &pending)
            .await
            .map_err(|e| e.to_string())?;
        upsert_pending_option(
            &mut self.pending_options,
            recorded.config_id,
            recorded.value,
        );
        if let Some(model) = recorded.model {
            self.set_harness_model(model).await;
        }
        Ok(acp::SetOptionResult {
            options,
            pending: false,
        })
    }

    /// Merge persisted pending options (recorded while parked) ahead of any
    /// options queued in memory while connecting.
    async fn merge_persisted_pending_options(&mut self) -> bool {
        let persisted = match self.store.harness_options_state(self.id).await {
            Ok((_, p)) => p,
            Err(e) => {
                tracing::warn!(session = %self.id, "harness_options_state: {e:#}");
                Vec::new()
            }
        };
        let had_persisted = !persisted.is_empty();
        if had_persisted {
            let mut merged = persisted;
            for (k, v) in std::mem::take(&mut self.pending_options) {
                upsert_pending_option(&mut merged, k, v);
            }
            self.pending_options = merged;
        }
        had_persisted
    }

    /// 75 §8: one `set_config_option` on the live harness, with its model
    /// select re-read into [`Self::set_harness_model`]. `Err` is prefixed
    /// with the harness name, as the user and the model see it.
    async fn apply_option(
        &mut self,
        key: &str,
        value: &str,
    ) -> Result<Vec<acp::ConfigOption>, String> {
        let h = self
            .harness
            .clone()
            .ok_or_else(|| format!("{}: harness process not running", self.name))?;
        let options = tokio::time::timeout(OPTION_TIMEOUT, h.set_config_option(key, value))
            .await
            .map_err(|_| "set_config_option timed out".to_owned())
            .and_then(|r| r)
            .map_err(|e| format!("{}: {e}", self.name))?;
        self.persist_cached_options(&options).await;
        if let Some(model) = h.model() {
            self.set_harness_model(model).await;
        }
        Ok(options)
    }

    /// Send every option change queued during the turn (75 §8), in order; a
    /// failure is published as this session's error, not swallowed.
    async fn apply_pending_options(&mut self) {
        for (key, value) in std::mem::take(&mut self.pending_options) {
            if let Err(message) = self.apply_option(&key, &value).await {
                self.publish(AgentEvent::Error {
                    session: self.id,
                    turn: None,
                    message,
                })
                .await;
            }
        }
    }

    /// Apply pending options on connect/relaunch (model options first so
    /// model-dependent options like effort see the new model), then clear the
    /// persisted pending list.
    async fn apply_connect_pending_options(&mut self) {
        let had_persisted = self.merge_persisted_pending_options().await;
        if self.pending_options.is_empty() {
            return;
        }
        let live_opts = self
            .harness
            .as_ref()
            .map(Harness::options)
            .unwrap_or_default();
        let mut model_first = Vec::new();
        let mut rest = Vec::new();
        for (key, value) in std::mem::take(&mut self.pending_options) {
            let is_model = key == "model"
                || find_cached_option_idx(&live_opts, &key)
                    .ok()
                    .is_some_and(|i| is_model_option(&live_opts[i], &key));
            if is_model {
                model_first.push((key, value));
            } else {
                rest.push((key, value));
            }
        }
        for (key, value) in model_first.into_iter().chain(rest) {
            if let Err(message) = self.apply_option(&key, &value).await {
                self.publish(AgentEvent::Error {
                    session: self.id,
                    turn: None,
                    message,
                })
                .await;
            }
        }
        if had_persisted && let Err(e) = self.store.set_harness_pending_options(self.id, &[]).await
        {
            tracing::warn!(session = %self.id, "clear harness pending options: {e:#}");
        }
    }

    /// 67 §8: the remote child's `send_message{to: "parent"}` arrives as a
    /// `_theuth/peer_message` notification; it enters the parent through the
    /// ordinary peer route ([`Deliver`] from this session to `parent`), so the
    /// communication switch, redaction, the size bound and reply matching
    /// apply exactly as for a local child. The child's own id is the
    /// idempotency key: a re-sent notification is not delivered twice. A
    /// message for a session other than ours on this conn is dropped.
    fn uplink(&self, m: acp::PeerMessage) {
        if self.harness.as_ref().map(Harness::session_id) != Some(m.session_id.as_str()) {
            tracing::warn!(session = %self.id, "peer_message for another session dropped");
            return;
        }
        let Ok(Some(agents)) = ActorRef::<Agents>::lookup(AGENT_ACTOR) else {
            return;
        };
        let session = self.id;
        tokio::spawn(async move {
            let r = agents
                .ask(Deliver {
                    from: session,
                    to: "parent".to_owned(),
                    text: m.text,
                    await_reply: false,
                    reply_to: m.reply_to,
                    request_id: Some(format!("uplink:{}", m.id)),
                    admitted: CancellationToken::new(),
                })
                .await;
            if let Err(e) = r {
                tracing::info!(session = %session, "peer_message not delivered: {e}");
            }
        });
    }

    /// 51 §6.3: one `usage_update.cost` observation → the ledger. An
    /// unusable amount/currency is logged once, without its content.
    async fn meter(&mut self, amount: f64, currency: &str) {
        let Some(h) = &self.harness else { return };
        match meter_update(&self.name, h.session_id(), amount, currency, !h.resumed()) {
            Ok(update) => self.apply_meter(update).await,
            Err(why) => {
                if !self.meter_warned {
                    self.meter_warned = true;
                    tracing::warn!(session = %self.id, "usage_update.cost ignored: {why}");
                }
            }
        }
    }

    /// Persist `update` on this session's owner and publish every bumped revision.
    async fn apply_meter(&self, update: MeterUpdate) {
        match self.store.apply_meter(self.id, update).await {
            Ok(bumped) => {
                for (session, revision) in bumped {
                    self.publish(AgentEvent::ModelUsageChanged { session, revision })
                        .await;
                }
            }
            Err(e) => tracing::warn!(session = %self.id, "apply_meter: {e:#}"),
        }
    }

    /// First prompt of a fresh row names the session, like a native first
    /// turn: its first line after any attachment markers (66 §8).
    async fn title(&mut self, text: &str) {
        if self.titled {
            return;
        }
        self.titled = true;
        if let Ok(Some(row)) = self.store.session(self.id).await
            && row.title.is_empty()
            && let Some(line) = attach::first_line(text)
        {
            let title = attach::seed_title(&line);
            match self.store.set_title(self.id, &title).await {
                Ok(()) => {
                    self.publish(AgentEvent::TitleChanged {
                        session: self.id,
                        title,
                        tags: Vec::new(),
                    })
                    .await;
                }
                Err(e) => tracing::warn!(session = %self.id, "set_title: {e:#}"),
            }
        }
    }

    /// Persist `q` as the turn's user message and acknowledge its ticket
    /// (47 §4.3): a plain append, or for a peer exchange the durable
    /// consumption of 50 §7 — generation rechecked, row linked once, refused
    /// exchanges suppressed/failed and their tickets released through
    /// [`crate::communication::PeerIntakeFailed`]. `Ok(seq)`; `Err(Some(why))` when the store
    /// refused a write; `Err(None)` when a peer exchange was refused (already
    /// reported; nothing to run).
    async fn persist_input(&self, q: &Queued, turn: TurnId) -> Result<i64, Option<String>> {
        let msg = if q.files.is_empty() {
            if q.text.trim().is_empty() {
                ChatMessage::user(crate::frame::EMPTY_PLACEHOLDER)
            } else {
                ChatMessage::user(&q.text)
            }
        } else {
            let mut parts = Vec::with_capacity(q.files.len() + 1);
            // Keep part 0 as the user-text slot even when blank so file
            // attachments always sit at part >= 1 (`user_text_of`, `context.rs`,
            // and `vision.rs` recognize text attachments only at `part > 0`).
            // The wire sanitizer drops blank text parts before sending.
            parts.push(genai::chat::ContentPart::Text(q.text.clone()));
            for f in &q.files {
                parts.push(match crate::loop_::attachment_part(f).await {
                    Ok(p) => p,
                    Err(e) => genai::chat::ContentPart::Text(format!(
                        "[file {} unreadable: {e}]",
                        f.display()
                    )),
                });
            }
            ChatMessage::user(MessageContent::from_parts(parts))
        };
        let Some(p) = &q.peer else {
            let seq = self
                .store
                .append_user(self.id, &msg, q.channel.as_ref())
                .await
                .map_err(|e| Some(format!("{e:#}")))?;
            if let Some(t) = q.ticket {
                continuation::notify(InputConsumed {
                    session: self.id,
                    id: t.id,
                    turn,
                })
                .await;
            }
            return Ok(seq);
        };
        // 50 §8 barrier: live check and store transaction as one admission.
        let _admitted = PEER_INTAKE.read().await;
        if !p.generation.live() {
            refuse_peer(
                &self.store,
                self.id,
                p.id,
                q.ticket,
                "communication_disabled",
                true,
            )
            .await;
            return Err(None);
        }
        let generation = i64::try_from(p.generation.revision()).unwrap_or(i64::MAX);
        match self
            .store
            .consume_exchange(p.id, self.id, generation, msg)
            .await
        {
            Ok(Some((seq, _))) => {
                if let Some(t) = q.ticket {
                    continuation::notify(InputConsumed {
                        session: self.id,
                        id: t.id,
                        turn,
                    })
                    .await;
                }
                continuation::notify(PeerConsumed {
                    session: self.id,
                    id: p.id,
                    turn,
                    seq,
                })
                .await;
                Ok(seq)
            }
            Ok(None) => {
                refuse_peer(
                    &self.store,
                    self.id,
                    p.id,
                    q.ticket,
                    "already settled",
                    false,
                )
                .await;
                Err(None)
            }
            Err(e) if matches!(e.downcast_ref::<CommError>(), Some(CommError::Revoked)) => {
                refuse_peer(
                    &self.store,
                    self.id,
                    p.id,
                    q.ticket,
                    "communication_disabled",
                    true,
                )
                .await;
                Err(None)
            }
            Err(e) => {
                let why = format!("{e:#}");
                if let Err(e) = self.store.fail_exchange(p.id, &why).await {
                    tracing::debug!(session = %self.id, id = %p.id, "fail_exchange: {e:#}");
                }
                refuse_peer(&self.store, self.id, p.id, q.ticket, &why, false).await;
                Err(None)
            }
        }
    }

    /// Claim the turn with the supervisor, persist `text` as the user message
    /// and acknowledge its ticket as consumed, then publish `TurnStarted`; the
    /// row exists when it is delivered (design doc 29 §4.2, 47 §4.3).
    /// `Err` when the row could not be written: the turn is already open and
    /// finished as an error, and the ticket stays pending — failed
    /// persistence never certifies a delivered input. A refused peer exchange
    /// (50 §7) opens no turn at all: its ticket is already released.
    async fn open(&mut self, q: &Queued) -> Result<TurnId, ()> {
        let turn = TurnId::new();
        // The durable link precedes the claim so a refusal costs no turn.
        let persisted = match self.persist_input(q, turn).await {
            Ok(seq) => Ok(seq),
            Err(None) => return Err(()),
            Err(Some(why)) => Err(why),
        };
        continuation::notify(TurnEntered {
            session: self.id,
            turn: Some(turn),
        })
        .await;
        if let Some(id) = q.id {
            self.publish(AgentEvent::InputInjected {
                session: self.id,
                id,
                turn,
            })
            .await;
        }
        self.title(&q.text).await;
        self.publish(AgentEvent::TurnStarted {
            session: self.id,
            turn,
            text: q.text.clone(),
            model: self.name.clone(),
            turn_seq: *persisted.as_ref().unwrap_or(&0),
            channel: q.channel.clone(),
        })
        .await;
        let mut t = Turn::new(self.id, turn, q.scope);
        t.input = Some((q.text.clone(), q.files.clone(), q.admitted));
        self.turn = Some(t);
        match persisted {
            Ok(_) => Ok(turn),
            Err(e) => {
                tracing::error!(session = %self.id, "append: {e}");
                self.finish("error", Some(format!("persist input: {e}")))
                    .await;
                Err(())
            }
        }
    }

    /// Change B (`pause_all` safety net): whether a queued item must stay held
    /// while `pause_all` is ON. Only an owner-driven session with an authorized
    /// owner-origin or in-tree item passes.
    fn paused_for_item(&self, allow_paused: bool) -> bool {
        self.rt.is_paused_all() && !(self.rt.is_owner_driven(self.id) && allow_paused)
    }

    /// Change B (`pause_all` safety net): whether sending/reprompting a prompt
    /// on this ACP child must be held while `pause_all` is ON.
    fn paused_for_turn(&self) -> bool {
        self.rt.is_paused_all() && !self.rt.is_owner_driven(self.id)
    }

    /// Arm a single watcher on `rt.pause_all_gate()` so held items drain once
    /// `pause_all` turns OFF.
    fn arm_pause_all_waiter(&mut self, me: &ActorRef<Self>) {
        if self.pause_all_waiter.is_some() {
            return;
        }
        let mut rx = self.rt.pause_all_gate().subscribe();
        let me = me.downgrade();
        let handle = tokio::spawn(async move {
            loop {
                if !rx.borrow().paused {
                    break;
                }
                if rx.changed().await.is_err() {
                    return;
                }
            }
            if let Some(me) = me.upgrade() {
                let _ = me.tell(DrainPaused).await;
            }
        })
        .abort_handle();
        self.pause_all_waiter = Some(handle);
    }

    /// Send one `session/prompt`; its result arrives as [`PromptDone`]. Pending
    /// [`Note`]s go ahead of the text on the wire only — the persisted user
    /// message is the text alone — and stay with the turn for a busy retry.
    /// A peer message is watched for activity (06 §8.6).
    async fn start(&mut self, q: Queued, me: &ActorRef<Self>) {
        if self.harness.is_none() {
            return;
        }
        if self.paused_for_item(q.allow_paused) {
            self.queue.push_front(q);
            self.arm_pause_all_waiter(me);
            return;
        }
        if self.open(&q).await.is_err() {
            return;
        }
        let peer = q.peer.is_some();
        let files = q.files;
        let text = self.noted(q.text);
        if let Some(t) = &mut self.turn {
            t.input = Some((text.clone(), files.clone(), q.admitted));
        }
        self.prompt(&text, &files, me).await;
        if peer {
            self.arm_watch(me);
        }
    }

    /// `text` behind the pending [`Note`]s, each as a `<runtime>` line.
    fn noted(&mut self, text: String) -> String {
        let mut out: String = self
            .notes
            .drain(..)
            .map(|n| format!("<runtime>{n}</runtime>\n"))
            .collect();
        out.push_str(&text);
        out
    }

    /// Send `text` (and any attached `files`) as `session/prompt`; its result
    /// arrives as [`PromptDone`] under the id the open turn now waits for.
    async fn prompt(&mut self, text: &str, files: &[PathBuf], me: &ActorRef<Self>) {
        // Change B (`pause_all` safety net): never send `session/prompt` while
        // paused unless this child belongs to an owner-driven tree.
        if self.paused_for_turn() {
            self.arm_pause_all_waiter(me);
            return;
        }
        let Some(harness) = self.harness.clone() else {
            return;
        };
        let fut = if files.is_empty() {
            harness.prompt(crate::diff_output::strip(text).into_owned())
        } else {
            let blocks = build_prompt_blocks(
                text.to_owned(),
                files.to_vec(),
                harness.prompt_capabilities().clone(),
            )
            .await;
            harness.prompt_blocks(blocks)
        };
        self.prompts += 1;
        let id = self.prompts;
        if let Some(t) = &mut self.turn {
            t.prompt = id;
            if t.first == 0 {
                t.first = id;
            }
        }
        self.worked = true;
        // 155 §3.1: delivered = the `session/prompt` call (busy retries included).
        self.activity.delivered(Instant::now());
        self.arm_stall(me);
        let me = me.clone();
        tokio::spawn(async move {
            let _ = me.tell(PromptDone { id, r: fut.await }).await;
        });
    }

    /// `session/cancel` for the prompt in flight (06 §3.5): the turn's
    /// pending permission asks answer `cancelled`, then the prompt resolves.
    /// The user's Stop ([`CancelTurn`]) and theuth's own interrupts (06
    /// §8.6) both send it here. `Err` = the connection is gone.
    fn cancel_prompt(&self) -> Result<(), String> {
        let Some(h) = &self.harness else {
            return Ok(());
        };
        if let Some(t) = &self.turn {
            t.cancel.cancel();
        }
        h.cancel()
    }

    /// Whether any queued input may interrupt the active turn (a non-deferred
    /// user input or a peer message of matching scope; any non-deferred input
    /// for a continuation turn).
    fn has_steerable(&self) -> bool {
        let Some(t) = &self.turn else { return false };
        if t.continuation {
            self.queue.iter().any(|q| !q.defer && !q.synthetic)
        } else {
            self.queue.iter().any(|q| q.can_steer(t.scope))
        }
    }

    /// 06 §8.6: a steerable user or peer message waits behind the open turn.
    /// Arm the batching window of an interrupt once; messages arriving inside
    /// it join it. In [`acp::SteerMode::Queue`], logs that the steer is queued
    /// until turn end instead of arming an interrupt.
    fn arm_steer(&mut self, me: &ActorRef<Self>) {
        if self.steer.mode == acp::SteerMode::Queue {
            if self.turn.is_some() && self.has_steerable() {
                tracing::info!(
                    session = %self.id,
                    harness = %self.name,
                    mode = "queue",
                    "steer: queued until turn end"
                );
            }
            return;
        }
        if self.steer_timer.is_some() || self.harness.is_none() || !self.has_steerable() {
            return;
        }
        let Some(t) = &self.turn else { return };
        self.steer_timer = Some(Self::timer(me, self.steer.window, SteerNow(t.id)));
    }

    /// 06 §8.6: (re)arm the open turn's no-activity watch.
    fn arm_watch(&mut self, me: &ActorRef<Self>) {
        let Some(after) = self.steer.nudge_after else {
            return;
        };
        let Some(t) = &mut self.turn else { return };
        if let Some(w) = t.watch.take() {
            w.abort();
        }
        t.watch = Some(Self::timer(me, after, NudgeCheck(t.id)));
    }

    /// 06 §8.6: persist the queued steerable inputs (peer messages and
    /// non-deferred user inputs) that may share turn `turn` (request scope
    /// `scope`) as its input, leaving deferred or other-scope inputs queued.
    /// Emits `InputInjected` for each user input with an [`InputId`]. A
    /// message the store could not write goes back to the front for a turn of
    /// its own, which fails it visibly; a refused exchange is already reported.
    async fn take_steers(
        &mut self,
        turn: TurnId,
        scope: Option<Uuid>,
    ) -> (Vec<String>, Vec<PathBuf>) {
        let mut taken = Vec::new();
        let mut keep = VecDeque::with_capacity(self.queue.len());
        while let Some(q) = self.queue.pop_front() {
            if q.can_steer(scope) {
                taken.push(q);
            } else {
                keep.push_back(q);
            }
        }
        self.queue = keep;
        let mut texts = Vec::new();
        let mut files = Vec::new();
        let mut iter = taken.into_iter();
        while let Some(q) = iter.next() {
            match self.persist_input(&q, turn).await {
                Ok(_) => {
                    if let Some(id) = q.id {
                        self.publish(AgentEvent::InputInjected {
                            session: self.id,
                            id,
                            turn,
                        })
                        .await;
                    }
                    texts.push(q.text);
                    files.extend(q.files);
                }
                Err(None) => {}
                Err(Some(why)) => {
                    tracing::error!(session = %self.id, "append: {why}");
                    // Preserve order of `q` and any remaining unpersisted items at the front.
                    let mut remaining = VecDeque::new();
                    remaining.push_back(q);
                    remaining.extend(iter);
                    while let Some(r) = remaining.pop_back() {
                        self.queue.push_front(r);
                    }
                    break;
                }
            }
        }
        (texts, files)
    }

    /// 06 §8.6: the open turn goes on after theuth's own interrupt `why`.
    /// The segment so far is closed and persisted, the queued steerable
    /// messages become the turn's input, and one `session/prompt` carries
    /// them under the interrupt's note — behind the turn's own input when
    /// the harness never accepted it (a busy refusal was being waited
    /// out). No `TurnFinished`: the parent, ledger and board see one turn.
    async fn reprompt(&mut self, why: Interrupt, me: &ActorRef<Self>) {
        // Change B (`pause_all` safety net): do not dequeue steers or reprompt
        // while paused unless this child belongs to an owner-driven tree.
        if self.paused_for_turn() {
            self.arm_pause_all_waiter(me);
            return;
        }
        let Some(turn) = &mut self.turn else { return };
        turn.cut();
        let (id, scope) = (turn.id, turn.scope);
        let refused = match turn.retry.take() {
            Some(r) => {
                r.abort();
                turn.input.as_ref().map(|(t, f, _)| (t.clone(), f.clone()))
            }
            None => None,
        };
        let messages = std::mem::take(&mut turn.messages);
        self.persist_all(messages).await;
        let mut parts = Vec::new();
        let mut files = Vec::new();
        if let Some((t, f)) = refused {
            parts.push(t);
            files.extend(f);
        }
        let (steered_texts, steered_files) = self.take_steers(id, scope).await;
        parts.extend(steered_texts);
        files.extend(steered_files);
        let text = self.noted(format!(
            "<runtime>{}</runtime>\n{}",
            why.note(),
            parts.join("\n\n")
        ));
        let Some(turn) = &mut self.turn else { return };
        turn.interrupt = None;
        // The cancelled prompt's token answered its asks; the new prompt's
        // asks and busy retries need a live one.
        turn.cancel = CancellationToken::new();
        turn.input = Some((text.clone(), files.clone(), Instant::now()));
        turn.retries = 0;
        self.prompt(&text, &files, me).await;
        self.arm_watch(me);
    }

    /// 06 §8.6: the harness's own work (a continuation turn) was cancelled
    /// for queued steerable message(s): one new turn, opened by the first and
    /// joined by the rest, prompted under [`STEER_NOTE`].
    async fn start_steer(&mut self, me: &ActorRef<Self>) {
        if self.paused_for_turn() {
            self.arm_pause_all_waiter(me);
            return;
        }
        if self.turn.is_some() {
            return self.next(me).await;
        }
        let Some(pos) = self.queue.iter().position(|q| !q.defer && !q.synthetic) else {
            return self.next(me).await;
        };
        let Some(q) = self.queue.remove(pos) else {
            return;
        };
        let Ok(id) = self.open(&q).await else {
            return self.next(me).await;
        };
        let mut texts = vec![q.text];
        let mut files = q.files;
        let (more_texts, more_files) = self.take_steers(id, q.scope).await;
        texts.extend(more_texts);
        files.extend(more_files);
        let text = self.noted(format!(
            "<runtime>{STEER_NOTE}</runtime>\n{}",
            texts.join("\n\n")
        ));
        if let Some(t) = &mut self.turn {
            t.input = Some((text.clone(), files.clone(), Instant::now()));
        }
        self.prompt(&text, &files, me).await;
        self.arm_watch(me);
    }

    /// `me.tell(msg)` after `after`; the handle to abort it.
    fn timer<M: Send + 'static>(me: &ActorRef<Self>, after: Duration, msg: M) -> AbortHandle
    where
        Self: Message<M, Reply = ()>,
    {
        let me = me.clone();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let _ = me.tell(msg).await;
        })
        .abort_handle()
    }

    /// 06 §3.5 (2026-09-24): the harness refused the prompt as busy. Keep the
    /// turn open and prompt again after the next [`RETRY`] step, unless the
    /// retry window — the request deadline, at most [`BUSY_RETRY`] (R2.5) —
    /// has passed since the input was admitted: then the refusal is the
    /// turn's error. `false` when the turn was not retried.
    async fn retry_busy(&mut self, error: &str, me: &ActorRef<Self>) -> bool {
        let window = self.deadline.min(self.busy);
        let Some(turn) = &mut self.turn else {
            return false;
        };
        let Some((_, _, admitted)) = &turn.input else {
            return false;
        };
        if turn.cancel.is_cancelled() || admitted.elapsed() >= window {
            return false;
        }
        let after = self.retry[turn.retries.min(self.retry.len() - 1)];
        turn.retries += 1;
        turn.retry = Some(Self::timer(me, after, Retry(turn.id)));
        let (id, secs) = (turn.id, after.as_secs());
        tracing::info!(session = %self.id, "harness busy, retrying in {secs}s: {error}");
        self.publish(AgentEvent::Error {
            session: self.id,
            turn: Some(id),
            message: format!(
                "{}: harness is still busy with its previous task; retrying in {secs}s",
                self.name
            ),
        })
        .await;
        true
    }

    /// 01a25e20-27c3: before parking on a usage limit or failing on a server
    /// error, ask the owning supervisor whether this ACP session has a next
    /// fallback entry to advance to. Runs the ask off-mailbox so `Agents` and
    /// `AcpChild` never deadlock; returns `true` when the async lookup has been
    /// dispatched.
    fn try_fallback(
        &self,
        error: String,
        reason: crate::loop_::FallbackReason,
        from_update_text: bool,
        me: &ActorRef<Self>,
    ) -> bool {
        if self.rt.is_paused_all() {
            return false;
        }
        let Some(turn) = &self.turn else {
            return false;
        };
        if turn.cancel.is_cancelled() || turn.continuation {
            return false;
        }
        let Some(agents) = self
            .supervisor
            .clone()
            .or_else(|| ActorRef::<Agents>::lookup(AGENT_ACTOR).ok().flatten())
        else {
            return false;
        };
        let session = self.id;
        let turn_id = turn.id;
        let current_harness = self.name.clone();
        let current_model = self
            .harness_model
            .clone()
            .or_else(|| self.fallback_model.clone());
        let me_clone = me.clone();
        tokio::spawn(async move {
            let decision = agents
                .ask(crate::supervisor::AcpFallbackRequest {
                    session,
                    current_harness,
                    current_model,
                })
                .await
                .unwrap_or(crate::supervisor::AcpFallbackDecision::Park);
            let _ = me_clone
                .tell(UsageLimitFallbackDecision {
                    turn: turn_id,
                    reason,
                    error,
                    from_update_text,
                    decision,
                })
                .await;
        });
        true
    }

    /// Hand off an active turn to [`Agents`] to restart this session on a
    /// different harness or a native model (01a25e20-27c3) without emitting a
    /// premature `TurnFinished`.
    async fn handoff_fallback_switch(
        &mut self,
        handoff: FallbackSwitchHandoff,
        ctx: &mut Context<Self, ()>,
    ) {
        let Some(mut turn) = self.turn.take() else {
            return;
        };
        if handoff.from_update_text
            && turn.flushed < turn.text.len()
            && usage_limit_from_update_text(&turn.text[turn.flushed..]).is_some()
        {
            turn.text.truncate(turn.flushed);
        }
        if let Some(h) = turn.watch.take() {
            h.abort();
        }
        if let Some(h) = turn.retry.take() {
            h.abort();
        }
        if let Some(h) = turn.usage_park.take() {
            h.abort();
        }
        if let Some(h) = self.stall.take() {
            h.abort();
        }
        if let Some(h) = self.steer_timer.take() {
            h.abort();
        }
        if !turn.messages.is_empty() {
            self.persist_all(std::mem::take(&mut turn.messages)).await;
        }
        let original_input = turn.input.as_ref().map(|(t, _, _)| t.clone());
        let queued_texts: Vec<String> = self
            .queue
            .drain(..)
            .filter(|q| !q.synthetic)
            .map(|q| q.text)
            .collect();
        self.close_harness();
        let old_actor_id = ctx.actor_ref().id();
        let session = self.id;
        if let Some(agents) = self
            .supervisor
            .clone()
            .or_else(|| ActorRef::<Agents>::lookup(AGENT_ACTOR).ok().flatten())
        {
            tokio::spawn(async move {
                let _ = agents
                    .tell(crate::supervisor::CompleteAcpFallbackSwitch {
                        session,
                        old_actor_id,
                        turn: handoff.turn_id,
                        target: handoff.target,
                        from_label: handoff.from_label,
                        to_label: handoff.to_label,
                        step: handoff.step,
                        total: handoff.total,
                        reason: handoff.reason,
                        error: handoff.error,
                        original_input,
                        queued_texts,
                    })
                    .await;
            });
        }
        ctx.stop();
    }

    /// Park the current turn on a provider usage limit until the parsed reset
    /// instant, persist a durable `suspended{usage_limit, resume_at}` journal
    /// step, publish `TurnSuspended{reason: "usage_limit", resume_at}`, and arm
    /// a clock-driven timer to re-prompt [`USAGE_LIMIT_CONTINUE`] after reset.
    /// Returns `false` if the kill switch (`pause_all`), cancel, or turn state
    /// forbids parking.
    ///
    /// The reset is bounded ([`crate::loop_::bounded_usage_limit_reset_ms`]) and
    /// at most [`MAX_USAGE_REPARKS`] re-parks follow the first park; the next
    /// returns [`Park::Exhausted`] with the error that fails the turn.
    async fn park_usage_limit(&mut self, error: &str, me: &ActorRef<Self>) -> Park {
        if self.rt.is_paused_all() {
            return Park::Declined;
        }
        let now_ms = self.clock.now_ms();
        let parsed = crate::compact::parse_reset_ms(error, now_ms);
        if let Some(turn) = &self.turn
            && !turn.cancel.is_cancelled()
            && !turn.continuation
            && turn.usage_parks > MAX_USAGE_REPARKS
        {
            let reset = match parsed {
                Some(ms) => chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
                    i64::try_from(ms).unwrap_or(i64::MAX),
                )
                .map_or_else(String::new, |t| format!(" (reset at {})", t.to_rfc3339())),
                None => String::new(),
            };
            tracing::warn!(
                session = %self.id,
                harness = %self.name,
                parks = turn.usage_parks,
                "acp usage limit persists after {MAX_USAGE_REPARKS} re-parks; failing the turn"
            );
            return Park::Exhausted(format!(
                "usage limit still reached after {MAX_USAGE_REPARKS} re-parks{reset}: {error}"
            ));
        }
        let reset_ms = crate::loop_::bounded_usage_limit_reset_ms(parsed, now_ms, self.id);
        let resume_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
            i64::try_from(reset_ms).unwrap_or(i64::MAX),
        )
        .unwrap_or_else(|| self.clock.now_utc());
        let tid = {
            let Some(turn) = &mut self.turn else {
                return Park::Declined;
            };
            if turn.cancel.is_cancelled() || turn.continuation {
                return Park::Declined;
            }
            turn.usage_parks += 1;
            if let Some(h) = turn.usage_park.take() {
                h.abort();
            }
            if let Some(h) = turn.watch.take() {
                h.abort();
            }
            if let Some(h) = turn.retry.take() {
                h.abort();
            }
            let tid = turn.id;
            let me_clone = me.clone();
            let clock = self.clock.clone();
            let handle = tokio::spawn(async move {
                clock.sleep_until(reset_ms).await;
                let _ = me_clone.tell(UsageLimitResume(tid)).await;
            })
            .abort_handle();
            turn.usage_park = Some(handle);
            turn.parked_until = Some(resume_at);
            tid
        };
        if let Some(h) = self.stall.take() {
            h.abort();
        }
        let payload = serde_json::json!({
            "reason": crate::loop_::USAGE_LIMIT_REASON,
            "resume_at": resume_at.to_rfc3339(),
            "error": error,
        });
        if let Err(e) = self
            .store
            .step(
                self.id,
                tid,
                crate::durability::StepKind::Suspended,
                None,
                &payload,
            )
            .await
        {
            tracing::warn!(
                session = %self.id,
                turn = %tid,
                "acp usage_limit suspended step: {e:#}"
            );
        }
        tracing::info!(
            session = %self.id,
            harness = %self.name,
            %resume_at,
            "acp usage limit reached; parking turn until reset: {error}"
        );
        self.publish(AgentEvent::TurnSuspended {
            session: self.id,
            turn: tid,
            reason: crate::loop_::USAGE_LIMIT_REASON.to_owned(),
            resume_at: Some(resume_at),
        })
        .await;
        Park::Parked
    }

    /// `update` is harness work worth a continuation turn (06 §3.5): a tool
    /// call or text, not usage/plan/mode bookkeeping.
    fn continues(update: &SessionUpdate) -> bool {
        matches!(
            update,
            SessionUpdate::ToolCall(_)
                | SessionUpdate::ToolCallUpdate(_)
                | SessionUpdate::AgentMessageChunk(_)
                | SessionUpdate::AgentThoughtChunk(_)
        )
    }

    /// Open a continuation turn (06 §3.5, 2026-09-24): the harness kept
    /// working after its prompt returned. Claimed like any turn so the
    /// ledger and board show the child busy; its `TurnStarted` text is a
    /// harness wrapper no UI echoes; it never reports to the parent.
    async fn continue_turn(&mut self) {
        let turn = TurnId::new();
        continuation::notify(TurnEntered {
            session: self.id,
            turn: Some(turn),
        })
        .await;
        self.publish(AgentEvent::TurnStarted {
            session: self.id,
            turn,
            text: CONTINUED_NOTE.into(),
            model: self.name.clone(),
            turn_seq: 0,
            channel: None,
        })
        .await;
        let mut t = Turn::new(self.id, turn, None);
        t.continuation = true;
        self.turn = Some(t);
    }

    /// Close an open continuation turn: the next prompt takes over.
    async fn end_continuation(&mut self) {
        if self.turn.as_ref().is_some_and(|t| t.continuation) {
            self.finish(HARNESS_CONTINUED, None).await;
        }
    }

    /// Persist `messages` in order in a single write transaction (06 §3.6).
    async fn persist_all(&self, messages: Vec<ChatMessage>) {
        if messages.is_empty() {
            return;
        }
        if let Err(e) = self.store.append_messages_batch(self.id, &messages).await {
            tracing::error!(session = %self.id, "append_messages_batch: {e:#}");
        }
    }

    /// Close the turn in flight: answer its unfinished tool calls, persist
    /// the trailing assistant text (or `error`, the last tool result, or
    /// `"(no text)"` when none arrived), publish `Error` when given, report
    /// the turn's full text by turn ([`PeerTurnFinished`], 50 §6.3), then
    /// `TurnFinished`, then hand the state back to the supervisor
    /// ([`TurnReturned`]; it keeps this child counted until the parent holds
    /// the result). A continuation turn (06 §3.5) persists and closes the
    /// same way but always stops as [`HARNESS_CONTINUED`] and reports no
    /// result: nothing reaches the parent.
    async fn finish(&mut self, stop_reason: &str, error: Option<String>) {
        self.quiet_since = Instant::now();
        let Some(mut turn) = self.turn.take() else {
            return;
        };
        turn.cancel.cancel();
        turn.disarm();
        if let Some(s) = self.steer_timer.take() {
            s.abort();
        }
        self.observe_turn_end().await;
        if let Some(e) = &error {
            self.publish(AgentEvent::Error {
                session: self.id,
                turn: Some(turn.id),
                message: e.clone(),
            })
            .await;
        }
        let stop_reason = if turn.continuation {
            HARNESS_CONTINUED
        } else {
            stop_reason
        };
        let text = if turn.continuation {
            String::new()
        } else {
            turn.result(error)
        };
        turn.close(&text);
        let turn_tools: Vec<crate::TurnToolCall> = turn
            .messages
            .iter()
            .flat_map(|m| m.content.tool_calls())
            .map(|c| crate::TurnToolCall {
                name: c.fn_name.clone(),
                code: None,
                inner_calls: Vec::new(),
            })
            .collect();
        self.persist_all(std::mem::take(&mut turn.messages)).await;
        if !turn.continuation {
            continuation::notify(PeerTurnFinished {
                session: self.id,
                turn: turn.id,
                scope: turn.scope,
                text,
                stop_reason: stop_reason.to_owned(),
                tools: turn_tools,
            })
            .await;
        }
        // 75 §7 / 06 §8.4: the prompt response's tokens go on the ledger
        // under the harness model of this turn, flagged a lower bound when
        // the harness reports its last request only (opencode 1.x), then
        // out with `TurnFinished`. No usage → no row (nothing to correct
        // later, nothing to sum).
        let lower_bound = self
            .harness
            .as_ref()
            .is_some_and(Harness::usage_is_lower_bound);
        let usage = match &turn.tokens {
            Some(t) => {
                match self
                    .store
                    .record_remote_turn(
                        self.id,
                        turn.id,
                        &self.name,
                        self.harness_model.as_deref(),
                        t,
                        lower_bound,
                    )
                    .await
                {
                    Ok(bumped) => {
                        for (session, revision) in bumped {
                            self.publish(AgentEvent::ModelUsageChanged { session, revision })
                                .await;
                        }
                    }
                    Err(e) => tracing::warn!(session = %self.id, "record_remote_turn: {e:#}"),
                }
                Usage {
                    prompt: u32::try_from(t.input).unwrap_or(u32::MAX),
                    completion: u32::try_from(t.output).unwrap_or(u32::MAX),
                    cached: u32::try_from(t.cache_read).unwrap_or(u32::MAX),
                }
            }
            None => Usage::default(),
        };
        self.publish(AgentEvent::TurnFinished {
            session: self.id,
            turn: turn.id,
            stop_reason: stop_reason.to_owned(),
            usage,
            context: self.context,
        })
        .await;
        self.last_turn = Some(turn.id);
        continuation::notify(TurnReturned {
            session: self.id,
            turn: Some(turn.id),
        })
        .await;
    }

    /// Remove every queued peer input matching `pick` and release it (50 §8):
    /// its ticket through [`crate::communication::PeerIntakeFailed`], its row suppressed only when
    /// `suppress`.
    async fn drop_queued(&mut self, pick: impl Fn(&Queued) -> bool, reason: &str, suppress: bool) {
        let mut i = 0;
        while i < self.queue.len() {
            if pick(&self.queue[i]) {
                let q = self.queue.remove(i).expect("index checked");
                match (q.peer, q.ticket) {
                    (Some(p), _) => {
                        refuse_peer(&self.store, self.id, p.id, q.ticket, reason, suppress).await;
                    }
                    (None, Some(ticket)) => {
                        continuation::notify(InputDropped {
                            session: self.id,
                            ticket,
                        })
                        .await;
                    }
                    (None, None) => {}
                }
            } else {
                i += 1;
            }
        }
    }

    /// A `hold_queue` Stop ([`CancelTurn::hold_queue`]): move every queued input that has an id
    /// (the ones a client lists and can withdraw) into `held`, order kept, so the drain after
    /// the cancelled turn skips them. Peer and synthetic inputs have no id and drain as ever.
    async fn hold_queued(&mut self) {
        let (take, keep): (VecDeque<Queued>, VecDeque<Queued>) = std::mem::take(&mut self.queue)
            .into_iter()
            .partition(|q| q.id.is_some() && !q.synthetic);
        self.queue = keep;
        let ids: Vec<InputId> = take.iter().filter_map(|q| q.id).collect();
        self.held.extend(take);
        if !ids.is_empty() {
            self.publish(AgentEvent::QueueHeld {
                session: self.id,
                ids,
            })
            .await;
        }
    }

    /// A turn that never reached the harness (06 §8.7): the error is the
    /// assistant message, so `<subagent_result stop="error">` names the cause.
    async fn fail(&mut self, q: Queued, why: &str) {
        if self.open(&q).await.is_ok() {
            self.finish("error", Some(why.to_owned())).await;
        }
    }

    /// Fail every queued input with `why`: each was admitted by the
    /// supervisor and answered, so its ticket is consumed and its parent gets
    /// an error result instead of a silently vanished message.
    async fn drain(&mut self, why: &str) {
        while let Some(q) = self.queue.pop_front().or_else(|| self.held.pop_front()) {
            self.fail(q, why).await;
        }
    }

    /// True when this local `agy` child advertised a `/usage` slash command in
    /// `available_commands_update`.
    fn has_agy_acp_usage_command(&self) -> bool {
        self.agy_guard.is_some()
            && self
                .harness_commands
                .iter()
                .any(|c| c.name.eq_ignore_ascii_case("usage"))
    }

    /// Parse any tab-separated `agy` quota rows from `text` and record them on
    /// [`Self::limits`] under `"agy acp"`. Returns `true` when valid quota rows
    /// were observed.
    fn observe_agy_quota_text(&self, text: &str) -> bool {
        if self.agy_guard.is_none() {
            return false;
        }
        let Some(mut data) = crate::limits::agy::parse_usage_output(text) else {
            return false;
        };
        if data.plan.is_none() {
            data.plan = self
                .harness
                .as_ref()
                .and_then(|h| h.antigravity_tier().map(str::to_owned));
        }
        self.limits
            .observe_agy(data, "agy acp", self.clock.now_ms());
        true
    }

    /// When this live local `agy` child explicitly advertised `/usage` in
    /// `available_commands_update`, is idle, and the cache is due, send a
    /// silent `/usage` command over the existing ACP session (no model call,
    /// no transcript persistence).
    fn maybe_probe_agy_usage(&mut self, me: &ActorRef<Self>) {
        if !self.has_agy_acp_usage_command()
            || self.turn.is_some()
            || !self.queue.is_empty()
            || self.agy_usage_probe.is_some()
            || self.paused_for_turn()
        {
            return;
        }
        if !self.limits.agy_needs_refresh(self.clock.now_ms()) {
            return;
        }
        let Some(harness) = self.harness.clone() else {
            return;
        };
        self.prompts += 1;
        let id = self.prompts;
        self.agy_usage_probe = Some(AgyUsageProbe {
            prompt_id: id,
            text: String::new(),
        });
        let me = me.clone();
        tokio::spawn(async move {
            let r = match tokio::time::timeout(
                crate::limits::agy::CLI_TIMEOUT,
                harness.prompt("/usage".to_owned()),
            )
            .await
            {
                Ok(res) => res,
                Err(_) => Err("acp /usage timed out".into()),
            };
            let _ = me.tell(PromptDone { id, r }).await;
        });
    }

    /// Start the next queued input, if idle — after any option change queued
    /// during the turn just ended (75 §8), so it precedes the prompt on the wire.
    async fn next(&mut self, me: &ActorRef<Self>) {
        if self.turn.is_none() && self.agy_usage_probe.is_none() && self.harness.is_some() {
            // Change B (`pause_all` safety net): while paused, do not dequeue
            // or send `session/prompt` unless this child is owner-driven and the
            // front item is authorized.
            if let Some(front) = self.queue.front()
                && self.paused_for_item(front.allow_paused)
            {
                self.arm_pause_all_waiter(me);
                return;
            }
            self.apply_pending_options().await;
            if let Some(q) = self.queue.pop_front() {
                self.start(q, me).await;
            }
        }
    }

    /// An input theuth itself puts to the harness (109 §7.3): no caller id,
    /// no admission ticket, no peer exchange; persisted and reported like
    /// any other.
    fn synthetic(text: &str, allow_paused: bool) -> Queued {
        Queued {
            id: None,
            ticket: None,
            text: text.to_owned(),
            files: Vec::new(),
            scope: None,
            peer: None,
            channel: None,
            defer: false,
            synthetic: true,
            admitted: Instant::now(),
            allow_paused,
        }
    }

    /// 109 §7.3, the `resumed()` branch: the respawned child's first input
    /// goes to the front of the queue — the restored note when
    /// `session/load` brought the harness context back, else the delta
    /// handoff under `tokens`. The two `git` reads in it run here, on the
    /// mailbox, 5 s capped each (boot only).
    async fn queue_respawn(&mut self, tokens: usize, allow_paused: bool) {
        let restored = self.harness.as_ref().is_some_and(Harness::resumed);
        let text = if restored {
            handoff::restored_note(&self.store, self.id, chrono::Utc::now()).await
        } else {
            handoff::compose_handoff(&self.store, self.id, tokens).await
        };
        tracing::info!(session = %self.id, restored, "109: ACP child respawned; prompting");
        self.queue.push_front(Self::synthetic(&text, allow_paused));
    }

    /// The connection is gone. A child process that exited is known
    /// stopped: end the turn in flight as an error, fail the queue, stop. A
    /// dialled remote is not, once it was ever prompted (work it started can
    /// outlive the prompt and this connection): that work is recorded
    /// unknown first ([`Self::lose`], 47 §4.2 rule 6). The next
    /// `send_message` respawns the child from the store row either way (06 §3.2).
    async fn closed(&mut self, why: String, ctx: &mut Context<Self, ()>) {
        tracing::warn!(session = %self.id, harness = %self.name, in_turn = self.turn.is_some(), "harness closed: {why}");
        self.close_harness();
        if self.remote && self.worked {
            self.lose(why, ctx).await;
            return;
        }
        self.finish("error", Some(why.clone())).await;
        self.drain(&why).await;
        ctx.stop();
    }

    /// End the connection (kills a child process), release every permission
    /// ask waiting outside a live turn and take the materialised skills
    /// back out of the cwd (75 §4).
    fn close_harness(&mut self) {
        self.agy_guard = None;
        self.agy_usage_probe = None;
        if let Some(h) = self.harness.take() {
            h.close();
        }
        self.alive.cancel();
        if let Some(m) = self.skills.take() {
            m.remove();
        }
    }

    /// Record the remote's unverifiable work as unknown under this session,
    /// then end the turn in flight (if any) with `why`, fail the queue and
    /// stop.
    async fn lose(&mut self, why: String, ctx: &mut Context<Self, ()>) {
        let why = self.unknown(why).await;
        self.finish("error", Some(why.clone())).await;
        self.drain(&why).await;
        ctx.stop();
    }

    /// Put `why` on the supervisor's ledger as this session's unknown outcome
    /// (47 §4.2 rule 6); the reason the turn is then ended with.
    /// [`SessionUnknown`] and [`TurnReturned`] share the supervisor's mailbox,
    /// so the blocker exists before the return can be read as a clean
    /// handback; the supervisor publishes the visible error.
    async fn unknown(&self, why: String) -> String {
        let why = format!("{why}; remote harness not confirmed stopped");
        continuation::notify(SessionUnknown {
            session: self.id,
            failure: format!("{}: {why}", self.name),
        })
        .await;
        why
    }

    /// 47 §5.3: the harness's plan is this session's canonical todo list.
    /// Persist at the current history boundary, publish after commit; a
    /// failed write advertises nothing.
    async fn plan(&self, plan: &Plan) {
        let items = plan_items(plan);
        match self
            .store
            .save_todos(self.id, TodoSource::Acp, &items)
            .await
        {
            Ok(snapshot) => {
                self.publish(AgentEvent::TodoChanged {
                    session: self.id,
                    snapshot,
                })
                .await;
            }
            Err(e) => tracing::error!(session = %self.id, "save_todos: {e:#}"),
        }
    }

    /// Route a `session/request_permission` through the registry's gate
    /// (06 §3.4) off the mailbox. An ask of the prompt in flight is answered
    /// `cancelled` with that turn (the spec's MUST on `session/cancel`); one
    /// arriving with no turn, during a continuation turn, or after the turn
    /// was already cancelled (2026-09-24: omp keeps working past its cancel)
    /// is still asked, and released only when the harness closes.
    fn permission(&self, p: Permission) {
        let cancel = match &self.turn {
            Some(t) if !t.continuation && !t.cancel.is_cancelled() => t.cancel.clone(),
            _ => self.alive.clone(),
        };
        self.ask_permission(p, self.id, cancel, None);
    }

    /// The gate round trip for `p`, keyed to `session` (this row, or a
    /// watch-only child's, 141 §7.2 item 4), answered `cancelled` when
    /// `cancel` fires first; `answered` is told once the harness has its
    /// outcome (the child leaves `requires_action`).
    fn ask_permission(
        &self,
        p: Permission,
        session: SessionId,
        cancel: CancellationToken,
        answered: Option<(ActorRef<Self>, String)>,
    ) {
        let kind = p.tool_call.fields.kind.unwrap_or_default();
        let ask = ExternalApproval {
            session,
            tool: p
                .tool_call
                .fields
                .title
                .clone()
                .unwrap_or_else(|| "tool".into()),
            args: with_kind(p.tool_call.fields.raw_input.clone(), kind),
            risk: acp::risk(kind),
        };
        tokio::spawn(async move {
            let decide = async {
                let reg = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR)
                    .ok()
                    .flatten()?;
                reg.ask(ask).await.ok()
            };
            let decision = tokio::select! {
                () = cancel.cancelled() => None,
                d = decide => Some(d.unwrap_or(ExternalVerdict::plain(Decision::Deny))),
            };
            let o = outcome(&p.options, decision);
            p.respond(o);
            if let Some((me, ext)) = answered {
                let _ = me.tell(observed::PermissionAnswered(ext)).await;
            }
        });
    }
}

/// A `session/prompt` error that means "the harness is still working on
/// its previous prompt" (06 §3.5, 2026-09-24). The transport renders the
/// JSON-RPC error as `message: data`, so omp's `{"reason":"session_busy"}`
/// is in the text; `already processing` in the message is the
/// case-insensitive fallback for other harnesses.
pub(crate) fn is_busy(error: &str) -> bool {
    let e = error.to_ascii_lowercase();
    e.contains("busy") || e.contains("already processing")
}

/// Detect a provider usage-limit 429 delivered via `session/update`
/// (`AgentMessageChunk`) rather than a JSON-RPC `session/prompt` error.
///
/// Verified against `omp` 19.3.0: `omp` translates `assistantMessageEvent.type === "error"`
/// (and `agent_end` with `stopReason === "error"`) into `session/update`
/// `agent_message_chunk` text and then resolves `session/prompt` with
/// `Ok({ stopReason: "end_turn" })`. To avoid false positives on normal
/// assistant prose discussing 429 errors, only standalone short error-shaped
/// blocks whose lines match a provider error signature qualify.
pub(crate) fn usage_limit_from_update_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 800 {
        return None;
    }
    let lines: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() || lines.len() > 6 {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let looks_like_error = lower.starts_with("429")
        || lower.starts_with("error:")
        || lower.starts_with("api error")
        || lower.starts_with("provider error")
        || lower.starts_with("opencode ")
        || lower.starts_with("claude ai usage limit")
        || lower.starts_with("you've hit your")
        || lower.starts_with("you\u{2019}ve hit your")
        || lower.starts_with("weekly usage limit")
        || lower.starts_with("usage limit")
        || lower.starts_with("rate limit")
        || lower.starts_with("quota exceeded")
        || lower.contains("gousagelimiterror")
        || lower.contains("subscription_sharing_usage_limit_exceeded");
    if looks_like_error && crate::compact::classify(trimmed) == crate::compact::Failure::UsageLimit
    {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

/// `raw_input ∪ {"kind": kind}` (06 §3.3); a non-object input is kept under `input`.
fn with_kind(
    raw: Option<serde_json::Value>,
    kind: agent_client_protocol::v1::schema::ToolKind,
) -> serde_json::Value {
    let kind = serde_json::to_value(kind).unwrap_or_default();
    let mut m = match raw {
        Some(serde_json::Value::Object(m)) => m,
        None => serde_json::Map::new(),
        Some(v) => serde_json::Map::from_iter([("input".to_owned(), v)]),
    };
    m.insert("kind".into(), kind);
    serde_json::Value::Object(m)
}

/// What the harness's `_meta` carries on a permission answer the user left to
/// the agent (207 E1). ACP has no outcome for "not run, not refused": the
/// answer is still the harness's reject option, and `_meta` is the only place
/// a harness that looks for it can tell the difference.
pub(crate) const LEFT_TO_AGENT: &str =
    "not run: the user left this to you, choose another way or continue without it";

/// The option for `verdict` (06 §3.4): `allow_once` else `allow_always`;
/// `reject_once` else `reject_always`; none offered / no verdict → `cancelled`.
/// A dismissal (207: left to the agent, never a refusal) is not `cancelled`
/// — by the spec that is the answer to a cancelled prompt turn — but the
/// reject option with [`LEFT_TO_AGENT`] under `_meta.theuth`.
fn outcome(
    options: &[agent_client_protocol::v1::schema::PermissionOption],
    verdict: Option<ExternalVerdict>,
) -> RequestPermissionOutcome {
    let Some(verdict) = verdict else {
        return RequestPermissionOutcome::Cancelled;
    };
    let kinds: [PermissionOptionKind; 2] = match verdict.decision {
        Decision::Allow => [
            PermissionOptionKind::AllowOnce,
            PermissionOptionKind::AllowAlways,
        ],
        Decision::Deny => [
            PermissionOptionKind::RejectOnce,
            PermissionOptionKind::RejectAlways,
        ],
    };
    let meta = verdict.dismissed.then(|| {
        serde_json::Map::from_iter([(
            "theuth".to_owned(),
            serde_json::json!({ "left_to_agent": true, "text": LEFT_TO_AGENT }),
        )])
    });
    kinds
        .iter()
        .find_map(|k| options.iter().find(|o| o.kind == *k))
        .map_or(RequestPermissionOutcome::Cancelled, |o| {
            RequestPermissionOutcome::Selected(
                SelectedPermissionOutcome::new(o.option_id.clone()).meta(meta),
            )
        })
}

/// 51 §6.3: the harness `name`'s cumulative `amount` on external session
/// `external` as a ledger update; `new_session` when this wrapper created that
/// session (baseline known zero). `Err` is content-free.
pub(crate) fn meter_update(
    name: &str,
    external: &str,
    amount: f64,
    currency: &str,
    new_session: bool,
) -> Result<MeterUpdate, String> {
    Ok(MeterUpdate {
        origin: name.to_owned(),
        external_session: external.to_owned(),
        cumulative: Money::from_f64(amount, currency)?,
        confirmed_new_session: new_session,
        report_id: None,
    })
}

/// 75 §7: `PromptResponse.usage` as ledger tokens, in `model_calls` /
/// [`Usage`] terms: `input` = fresh + cache read + cache write (ACP's
/// `inputTokens` is the uncached remainder — omp 18.3.1 live: `input 4,
/// cachedRead 12833, cachedWrite 172, total 13013`; genai's `prompt_tokens`
/// includes the cache), `output` = `outputTokens + thoughtTokens`, the cache
/// split kept. Otherwise raw as the harness sent it: omp and opencode ≥ 2 the
/// turn's sum over its steps, opencode 1.x its last request only (06 §8.4).
pub(crate) fn tokens_of(u: &AcpUsage) -> TokenTotals {
    let cache_read = u.cached_read_tokens.unwrap_or(0);
    let cache_write = u.cached_write_tokens.unwrap_or(0);
    TokenTotals {
        input: u
            .input_tokens
            .saturating_add(cache_read)
            .saturating_add(cache_write),
        output: u
            .output_tokens
            .saturating_add(u.thought_tokens.unwrap_or(0)),
        cache_read,
        cache_write,
        unknown_calls: 0,
    }
}

/// 06 §3.3: one `session/update` → the [`AgentEvent`]s to publish, with the
/// text and context window accumulating on `turn` and the messages to
/// persist queued on it (06 §3.6).
pub(crate) fn translate(update: SessionUpdate, turn: &mut Turn) -> Vec<AgentEvent> {
    let (session, id) = (turn.session, turn.id);
    // 91: the first message chunk or new tool call after thought chunks ends
    // the thinking; `ReasoningDone` goes ahead of that update's own event.
    // A tool update reports on a call whose announcement already ended any
    // prior thinking. Updates are harness activity, often from a background
    // call, not the model moving on.
    let done = match &update {
        SessionUpdate::AgentThoughtChunk(_) => {
            turn.thinking.get_or_insert_with(Instant::now);
            None
        }
        SessionUpdate::AgentMessageChunk(_) | SessionUpdate::ToolCall(_) => {
            turn.thinking.take().map(|start| AgentEvent::ReasoningDone {
                session,
                turn: id,
                ms: start.elapsed().as_millis() as u64,
            })
        }
        _ => None,
    };
    let mut out = match update {
        SessionUpdate::AgentMessageChunk(c) => {
            let text = acp::render::content_block_text(&c.content);
            turn.text.push_str(&text);
            vec![AgentEvent::TextDelta {
                session,
                turn: id,
                text: Arc::from(text),
            }]
        }
        SessionUpdate::AgentThoughtChunk(c) => vec![AgentEvent::ReasoningDelta {
            session,
            turn: id,
            text: Arc::from(acp::render::content_block_text(&c.content)),
        }],
        SessionUpdate::ToolCall(tc) => {
            let call_id = tc.tool_call_id.0.to_string();
            if !tc.content.is_empty() {
                turn.tool_content.insert(call_id.clone(), tc.content);
            }
            let args = with_kind(tc.raw_input, tc.kind);
            turn.call_started(&call_id, &tc.title, args.clone());
            let mut out = vec![AgentEvent::ToolCallStarted {
                session,
                turn: id,
                call_id: call_id.clone(),
                name: tc.title,
                args,
            }];
            // Some harnesses report a finished call in one message.
            if let Some(is_error) = finished(tc.status) {
                let content = turn.tool_content.remove(&call_id).unwrap_or_default();
                let output = output(&content, tc.raw_output.as_ref());
                turn.last_tool = Some(output.clone());
                turn.call_finished(&call_id, &output, is_error);
                out.push(AgentEvent::ToolCallFinished {
                    session,
                    turn: id,
                    call_id,
                    output,
                    is_error,
                    files: Vec::new(),
                    mcp_app: None,
                });
            }
            out
        }
        SessionUpdate::ToolCallUpdate(u) => {
            let call_id = u.tool_call_id.0.to_string();
            if let Some(content) = u.fields.content {
                turn.tool_content.insert(call_id.clone(), content);
            }
            match u.fields.status.and_then(finished) {
                Some(is_error) => {
                    let content = turn.tool_content.remove(&call_id).unwrap_or_default();
                    let output = output(&content, u.fields.raw_output.as_ref());
                    turn.last_tool = Some(output.clone());
                    turn.call_finished(&call_id, &output, is_error);
                    vec![AgentEvent::ToolCallFinished {
                        session,
                        turn: id,
                        call_id,
                        output,
                        is_error,
                        files: Vec::new(),
                        mcp_app: None,
                    }]
                }
                // Pending / in-progress: retain content until the status-only finish.
                None => Vec::new(),
            }
        }
        // Plans are canonical state, not transcript text: `AcpChild::plan`.
        SessionUpdate::Plan(_) => Vec::new(),
        // usage_update: session facts, handled in the mailbox (75 §5).
        // user_message_chunk (load replay, 06 §8.11), commands, modes, config, info.
        _ => Vec::new(),
    };
    if let Some(done) = done {
        out.insert(0, done);
    }
    out
}

/// 47 §5.3: an ACP plan as theuth todo items, upstream order and content kept.
/// Pending/in-progress/completed map directly; a status this build does not
/// know is shown as pending rather than claimed done.
fn plan_items(plan: &Plan) -> Vec<Todo> {
    plan.entries
        .iter()
        .map(|e| Todo {
            text: e.content.clone(),
            status: match e.status {
                PlanEntryStatus::InProgress => Status::InProgress,
                PlanEntryStatus::Completed => Status::Done,
                _ => Status::Pending,
            },
            reason: None,
        })
        .collect()
}

/// `Some(is_error)` for a terminal status.
fn finished(status: ToolCallStatus) -> Option<bool> {
    match status {
        ToolCallStatus::Completed => Some(false),
        ToolCallStatus::Failed => Some(true),
        _ => None,
    }
}

/// Render content as before, marking ACP diffs as unified patches rather than flattening their type.
fn output(
    content: &[agent_client_protocol::v1::schema::ToolCallContent],
    raw: Option<&serde_json::Value>,
) -> String {
    use agent_client_protocol::v1::schema::ToolCallContent;
    let mut text = String::new();
    for block in content {
        let rendered = match block {
            ToolCallContent::Diff(d) => {
                let path = d.path.to_string_lossy();
                let patch = similar::TextDiff::from_lines(
                    d.old_text.as_deref().unwrap_or_default(),
                    &d.new_text,
                )
                .unified_diff()
                .context_radius(3)
                .header(
                    if d.old_text.is_some() {
                        &path
                    } else {
                        "/dev/null"
                    },
                    &path,
                )
                .to_string();
                let patch = if patch.is_empty() {
                    format!("--- {path}\n+++ {path}\n")
                } else {
                    patch
                };
                format!(
                    "{path}{}{patch}{}",
                    crate::diff_output::ACP_START,
                    crate::diff_output::ACP_END
                )
            }
            _ => acp::render_content(std::slice::from_ref(block)),
        };
        if !text.is_empty() && !rendered.starts_with('\n') {
            text.push('\n');
        }
        text.push_str(&rendered);
    }
    if text.is_empty() {
        text = match raw {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(v) => serde_json::to_string_pretty(v).unwrap_or_default(),
            None => String::new(),
        };
    }
    crate::diff_output::native(&text, raw).into_owned()
}

impl Actor for AcpChild {
    type Args = Self;
    type Error = Infallible;

    async fn on_start(mut child: Self, me: ActorRef<Self>) -> Result<Self, Infallible> {
        if let Some(c) = child.connect.take() {
            let (tx, mut rx) = mpsc::unbounded_channel::<Update>();
            let pump = me.clone();
            tokio::spawn(async move {
                while let Some(u) = rx.recv().await {
                    if pump.tell(u).await.is_err() {
                        break;
                    }
                }
            });
            let connect_timeout = child.connect_timeout;
            let disable_inner_sandbox = child.disable_inner_sandbox;
            tokio::spawn(async move {
                // R2.1: a harness that never answers `initialize` /
                // `session/new` errors out like any failed connect, which
                // drains the queue and frees the child's permit.
                let r = match tokio::time::timeout(
                    connect_timeout,
                    Harness::connect_with_disable_inner_sandbox(c, tx, disable_inner_sandbox),
                )
                .await
                {
                    Ok(r) => r,
                    Err(_) => Err(format!(
                        "harness did not connect within {}s",
                        connect_timeout.as_secs()
                    )),
                };
                let _ = me.tell(Connected(r)).await;
            });
        }
        Ok(child)
    }

    async fn on_stop(
        &mut self,
        actor_ref: WeakActorRef<Self>,
        _: ActorStopReason,
    ) -> Result<(), Infallible> {
        self.close_harness();
        if let Some(h) = self.stall.take() {
            h.abort();
        }
        if let Some(h) = self.pause_all_waiter.take() {
            h.abort();
        }
        // 141 D11: the harness that ran the watch-only children is gone.
        self.observed_lost().await;
        continuation::notify(ActorStopped {
            session: self.id,
            actor_id: actor_ref.id(),
        })
        .await;
        Ok(())
    }
}

impl Message<Connected> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, Connected(r): Connected, ctx: &mut Context<Self, Self::Reply>) {
        self.quiet_since = Instant::now();
        match r {
            Ok(h) => {
                // A stored id that was not restored means the harness starts
                // without its context; the parent learns it from the UI/transcript.
                if !h.resumed()
                    && let Ok(Some(prev)) = self.store.acp_session(self.id).await
                    && prev != h.session_id()
                {
                    let message = format!(
                        "{}: previous harness session not restored; starting fresh",
                        self.name
                    );
                    tracing::warn!(session = %self.id, harness = %self.name, "acp: {message}");
                    if let Err(e) = self.store.record_error(self.id, &message).await {
                        tracing::warn!(session = %self.id, "record_error: {e:#}");
                    }
                    self.publish(AgentEvent::Error {
                        session: self.id,
                        turn: None,
                        message,
                    })
                    .await;
                }
                if let Err(e) = self.store.set_acp_session(self.id, h.session_id()).await {
                    tracing::warn!(session = %self.id, "set_acp_session: {e:#}");
                }
                // 51 §6.3: a session this wrapper created has a known-zero
                // baseline; persist that before any prompt so the first
                // cumulative total is attributed in full. Nothing has been
                // observed yet, so the row's currency is a placeholder:
                // `apply_meter` rewrites it in place from the first report
                // when that comes in another currency (75 §6).
                if !h.resumed()
                    && let Ok(zero) = meter_update(&self.name, h.session_id(), 0.0, "USD", true)
                {
                    self.apply_meter(zero).await;
                }
                self.harness = Some(h);
                if !self.remote
                    && let Some(h) = &self.harness
                    && h.antigravity_variant() == Some(acp::antigravity::Variant::Cli)
                {
                    if let Some(tier) = h.antigravity_tier() {
                        self.limits.set_agy_plan(tier);
                    }
                    self.agy_guard = Some(self.limits.register_agy_session());
                    self.limits.kick(Some("agy"));
                }
                // Apply any option choices recorded while parked or connecting
                // BEFORE publishing the active model or starting the next prompt.
                self.apply_connect_pending_options().await;
                // 06 §8.2: cache the post-connect option list and publish the
                // model select of the session response, else the entry's `model:`.
                if let Some(h) = &self.harness {
                    let options = h.options();
                    let model = h.model().or_else(|| self.fallback_model.clone());
                    self.persist_cached_options(&options).await;
                    if let Some(model) = model {
                        self.set_harness_model(model).await;
                    }
                }
                // 141 §7.2 item 5: the stored watch-only children, the omp feeds.
                let me = ctx.actor_ref().clone();
                self.observed_seed(&me).await;
                if let Some(tokens) = self.respawn.take() {
                    let allow_paused = self.rt.is_owner_driven(self.id);
                    self.queue_respawn(tokens, allow_paused).await;
                }
                let me = ctx.actor_ref().clone();
                self.next(&me).await;
            }
            Err(e) => {
                // 109 §7.3: a boot respawn that cannot connect still answers
                // the waiting parent — with the connect error as its result.
                if self.respawn.take().is_some() {
                    let allow_paused = self.rt.is_owner_driven(self.id);
                    self.queue
                        .push_front(Self::synthetic(RESPAWN_FAILED_INPUT, allow_paused));
                }
                if self.queue.is_empty() {
                    if let Err(err) = self.store.record_error(self.id, &e).await {
                        tracing::warn!(session = %self.id, "record_error: {err:#}");
                    }
                    self.publish(AgentEvent::Error {
                        session: self.id,
                        turn: None,
                        message: e.clone(),
                    })
                    .await;
                    self.dead = Some(e);
                } else {
                    self.drain(&e).await;
                    ctx.stop();
                }
            }
        }
    }
}

/// Internal `tell` fired when `pause_all` flips OFF so any inputs held by
/// `AcpChild` drain in exact arrival order.
struct DrainPaused;

impl Message<DrainPaused> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, _: DrainPaused, ctx: &mut Context<Self, Self::Reply>) {
        self.pause_all_waiter = None;
        let me = ctx.actor_ref().clone();
        self.next(&me).await;
    }
}

impl AcpChild {
    async fn handle_user_input(
        &mut self,
        UserInput {
            id,
            text,
            files,
            channel,
            defer,
            ticket,
            scope,
            origin: _,
        }: UserInput,
        allow_paused: bool,
        ctx: &mut Context<Self, ()>,
    ) {
        let q = Queued {
            id,
            ticket,
            text,
            files,
            scope,
            peer: None,
            channel,
            defer,
            synthetic: false,
            admitted: Instant::now(),
            allow_paused,
        };
        if let Some(why) = self.dead.clone() {
            self.fail(q, &why).await;
            ctx.stop();
            return;
        }
        let me = ctx.actor_ref().clone();
        let paused_hold = self.paused_for_item(q.allow_paused);
        let can_steer = !paused_hold && !q.defer && self.steer.mode == acp::SteerMode::Interrupt;
        if !paused_hold && !can_steer {
            self.end_continuation().await;
        }
        if self.harness.is_none()
            || self.turn.is_some()
            || self.agy_usage_probe.is_some()
            || paused_hold
        {
            // Only inputs waiting behind an active turn, a pause hold, or an
            // already-queued input are queued steers (`InputQueued`). The first
            // input on a freshly connecting idle harness (`self.harness.is_none()`
            // with no turn or prior queued item) is the opening turn's own input,
            // matching native `Session::handle_user_input` and post-connect turns:
            // emitting `InputQueued` for it produces a spurious queued chip while
            // connecting and causes clients that already rendered the optimistic
            // bubble (`markSent`) to append a second user bubble on `InputInjected`.
            let queued_behind = self.turn.is_some() || paused_hold || !self.queue.is_empty();
            if queued_behind && let Some(id) = q.id {
                self.publish(AgentEvent::InputQueued {
                    session: self.id,
                    id,
                    text: q.text.clone(),
                    defer: q.defer,
                    channel: q.channel.clone(),
                })
                .await;
            }
            self.queue.push_back(q);
            if paused_hold {
                self.arm_pause_all_waiter(&me);
            } else if can_steer {
                self.arm_steer(&me);
            }
            return;
        }
        self.start(q, &me).await;
    }
}

impl Message<UserInput> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, u: UserInput, ctx: &mut Context<Self, Self::Reply>) {
        self.handle_user_input(u, false, ctx).await;
    }
}

impl Message<AllowedUserInput> for AcpChild {
    type Reply = ();

    async fn handle(
        &mut self,
        AllowedUserInput(u): AllowedUserInput,
        ctx: &mut Context<Self, Self::Reply>,
    ) {
        self.handle_user_input(u, true, ctx).await;
    }
}

impl Message<WithdrawInput> for AcpChild {
    type Reply = Result<String, String>;

    async fn handle(
        &mut self,
        WithdrawInput(id): WithdrawInput,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<String, String> {
        // A held input is withdrawn like any queued one (`DiscardHeld` is built on this).
        let q = if let Some(at) = self.queue.iter().position(|q| q.id == Some(id)) {
            self.queue.remove(at).expect("index checked")
        } else if let Some(at) = self.held.iter().position(|q| q.id == Some(id)) {
            self.held.remove(at).expect("index checked")
        } else {
            return Err("not queued".into());
        };
        if !self.has_steerable() {
            if let Some(h) = self.steer_timer.take() {
                h.abort();
            }
            if let Some(t) = &mut self.turn
                && t.interrupt == Some(Interrupt::Steer)
            {
                t.interrupt = None;
            }
        }
        self.publish(AgentEvent::InputWithdrawn {
            session: self.id,
            id,
        })
        .await;
        Ok(q.text)
    }
}

impl Message<QueuedInputs> for AcpChild {
    type Reply = Vec<QueuedInput>;

    async fn handle(&mut self, _: QueuedInputs, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        // Held ones first: they are older than anything in `queue`.
        let held = self.held.iter().map(|q| (q, true));
        let queued = self.queue.iter().map(|q| (q, false));
        held.chain(queued)
            .filter_map(|(q, held)| {
                Some(QueuedInput {
                    id: q.id?,
                    text: q.text.clone(),
                    channel: q.channel.clone(),
                    files: q.files.clone(),
                    held,
                })
            })
            .collect()
    }
}

impl Message<ReleaseHeld> for AcpChild {
    type Reply = Vec<InputId>;

    async fn handle(
        &mut self,
        ReleaseHeld { ids: want }: ReleaseHeld,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if self.held.is_empty() {
            return Vec::new();
        }
        // `want` picks which held inputs go; both halves keep the held order.
        let (released, kept): (VecDeque<_>, VecDeque<_>) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(|q| match (&want, q.id) {
                (None, _) => true,
                (Some(w), Some(id)) => w.contains(&id),
                (Some(_), None) => false,
            });
        self.held = kept;
        if released.is_empty() {
            return Vec::new();
        }
        let ids: Vec<InputId> = released.iter().filter_map(|q| q.id).collect();
        // Older than anything queued since: back to the front, in their own order.
        for q in released.into_iter().rev() {
            self.queue.push_front(q);
        }
        self.publish(AgentEvent::QueueReleased {
            session: self.id,
            ids: ids.clone(),
        })
        .await;
        let me = ctx.actor_ref().clone();
        if self.turn.is_some() {
            self.arm_steer(&me);
        } else {
            self.next(&me).await;
        }
        ids
    }
}

/// 50 §6.4: an ACP child receives enabled peer messages like any session
/// and consumes them durably. One that arrives while a turn is open
/// interrupts it after the batching window (06 §8.6, `steer: interrupt`)
/// or waits for the turn to end (`steer: queue`). It is not
/// an exportable A2A backend — native request ownership and cancellation
/// cannot be imposed on an opaque harness loop — so a task input
/// (`isolated`) is refused at the ask and never accepted into its queue; the
/// supervisor fails the exchange visibly. An external harness has no reverse
/// peer tools; a remote theuth child answers through [`Self::uplink`] (67 §8).
impl AcpChild {
    async fn handle_peer_input(
        &mut self,
        m: PeerInput,
        allow_paused: bool,
        ctx: &mut Context<Self, Result<(), String>>,
    ) -> Result<(), String> {
        if m.record.session != self.id {
            return Err(format!(
                "exchange {} is addressed to {}, not this session",
                m.record.receipt.id, m.record.session
            ));
        }
        if m.isolated {
            return Err("ACP child is not an exportable A2A backend (50 §6.3)".into());
        }
        let q = Queued {
            id: None,
            ticket: Some(m.ticket),
            text: peer_wrapper(&m.record, m.reply_expected, chrono::Local::now()),
            files: Vec::new(),
            scope: m.request_scope,
            peer: Some(PeerMeta {
                id: m.record.receipt.id,
                generation: m.generation,
                isolated: false,
                contact: None,
            }),
            channel: None,
            defer: false,
            synthetic: false,
            admitted: Instant::now(),
            allow_paused,
        };
        if let Some(why) = self.dead.clone() {
            self.fail(q, &why).await;
            ctx.stop();
            return Ok(());
        }
        let me = ctx.actor_ref().clone();
        let paused_hold = self.paused_for_item(q.allow_paused);
        // 06 §8.6: an open continuation turn is the harness's own work; an
        // interrupt cancels it after the window instead of prompting into it.
        if !paused_hold && self.steer.mode == acp::SteerMode::Queue {
            self.end_continuation().await;
        }
        if self.harness.is_none()
            || self.turn.is_some()
            || self.agy_usage_probe.is_some()
            || paused_hold
        {
            self.queue.push_back(q);
            if paused_hold {
                self.arm_pause_all_waiter(&me);
            } else {
                self.arm_steer(&me);
            }
            return Ok(());
        }
        self.start(q, &me).await;
        Ok(())
    }
}

impl Message<PeerInput> for AcpChild {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: PeerInput, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.handle_peer_input(m, false, ctx).await
    }
}

impl Message<AllowedPeerInput> for AcpChild {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        AllowedPeerInput(m): AllowedPeerInput,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.handle_peer_input(m, true, ctx).await
    }
}

impl Message<CancelPeerScope> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, m: CancelPeerScope, _: &mut Context<Self, Self::Reply>) {
        // No task ever opens an ACP turn (isolated input is refused), so only
        // queued inputs of that scope can exist.
        self.drop_queued(|q| q.scope == Some(m.scope), "canceled", false)
            .await;
    }
}

impl Message<SuppressPeerInputs> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, _: SuppressPeerInputs, _: &mut Context<Self, Self::Reply>) {
        self.drop_queued(|q| q.peer.is_some(), "communication_disabled", true)
            .await;
    }
}

impl Message<Update> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, u: Update, ctx: &mut Context<Self, Self::Reply>) {
        self.quiet_since = Instant::now();
        let me = ctx.actor_ref().clone();
        match u {
            // 141 §7.2 item 1: a subagent announce from any source upserts the
            // watch-only row; idempotent, so `session/load` replay passes too.
            Update::Subagent(a) => self.observed_upsert(a, &me).await,
            // 141 §6.1: inter-session messages render as directed lines in
            // the transcript of the session they were sent to.
            Update::Session {
                session,
                update:
                    update @ (SessionUpdate::SessionMessage(_) | SessionUpdate::SessionMessageChunk(_)),
            } => self.observed_directed(&session, update).await,
            // 141 §7.2 item 2: a `session/update` for another session is a
            // watch-only child's traffic. The parent's replay gate applies:
            // before the first prompt on this connection it is `session/load`
            // replay and is dropped (06 §8.11).
            Update::Session { session, update }
                if self
                    .harness
                    .as_ref()
                    .is_some_and(|h| h.session_id() != session) =>
            {
                if self.worked {
                    self.observed_traffic(&session, update, &me).await;
                }
            }
            Update::Session {
                update: SessionUpdate::Plan(p),
                ..
            } => self.plan(&p).await,
            // 06 §8.2: a mid-session switch (`/switch` in omp); an update
            // without a model select keeps the last known value.
            Update::Session {
                update: SessionUpdate::ConfigOptionUpdate(u),
                ..
            } => {
                let options: Vec<acp::ConfigOption> = u
                    .config_options
                    .iter()
                    .map(acp::ConfigOption::from)
                    .collect();
                self.persist_cached_options(&options).await;
                if let Some(model) = acp::current_model(&u.config_options) {
                    self.set_harness_model(model).await;
                }
            }
            // 75 §3/§5: session-level facts that arrive with no turn open
            // (omp sends the manifest 50 ms after `session/new`; opencode's
            // usage may follow the prompt response). Handled before the turn
            // check; 06 §8.11's replay rule gets these two exceptions.
            Update::Session {
                update: SessionUpdate::AvailableCommandsUpdate(u),
                ..
            } => {
                self.set_harness_commands(u.available_commands).await;
                self.maybe_probe_agy_usage(&me);
            }
            Update::Session {
                update: SessionUpdate::UsageUpdate(u),
                ..
            } => self.usage(u).await,
            // 06 §8.4: opencode ≥ 2 marks a provider retry or a compaction
            // in `session_info_update._meta`; no event slot shows these yet.
            Update::Session {
                update: SessionUpdate::SessionInfoUpdate(u),
                ..
            } => {
                if let Some(meta) = &u.meta
                    && meta.keys().any(|k| k.starts_with("opencode/"))
                {
                    tracing::debug!(session = %self.id, "session_info_update meta: {}", serde_json::Value::Object(meta.clone()));
                }
            }
            Update::Session { update, .. } => {
                // Silent `/usage` probe in flight on a live `agy` child: collect
                // only its text chunks without opening a turn or persisting anything.
                if self.turn.is_none()
                    && let Some(probe) = &mut self.agy_usage_probe
                {
                    if let SessionUpdate::AgentMessageChunk(chunk) = update {
                        probe
                            .text
                            .push_str(&acp::content_block_text(&chunk.content));
                    }
                    return;
                }
                // 141 §7.2 item 3: omp task rows ride the parent's tool frames;
                // announce them, then let the frame reach the parent's card.
                self.observed_task_frame(&update, &me).await;
                // 06 §3.5 (2026-09-24): work after the prompt returned opens
                // a continuation turn. Before any prompt on this connection
                // the updates are `session/load` replay and stay dropped (§8 rule 11).
                if self.turn.is_none() {
                    if !(self.worked && self.harness.is_some() && Self::continues(&update)) {
                        return;
                    }
                    self.continue_turn().await;
                }
                // 155 §3.1: every update of our session feeds the monitor.
                self.observe_update(&update).await;
                let Some(turn) = &mut self.turn else { return };
                // 06 §8.6: streaming (what the board shows as thinking or
                // working) after a message prompt — the harness took it.
                if turn.interrupt.is_none() && Self::continues(&update) {
                    turn.nudges = 0;
                    if let Some(w) = turn.watch.take() {
                        w.abort();
                    }
                }
                // A new tool call or thinking after a usage-limit resume is
                // progress: the limit lifted, so a later limit is a fresh one,
                // not a re-park of a persisting one. Message text does not
                // count: omp delivers the 429 itself as a message chunk.
                if turn.usage_parks > 0
                    && turn.parked_until.is_none()
                    && matches!(
                        update,
                        SessionUpdate::ToolCall(_) | SessionUpdate::AgentThoughtChunk(_)
                    )
                {
                    turn.usage_parks = 0;
                }
                if turn.continuation {
                    if let Some(q) = turn.quiet.take() {
                        q.abort();
                    }
                    turn.quiet = Some(Self::timer(&me, self.quiet, Quiet(turn.id)));
                }
                let events = translate(update, turn);
                // Rows exist before the events that show them (29 §4.2).
                let messages = std::mem::take(&mut turn.messages);
                self.persist_all(messages).await;
                for ev in events {
                    self.publish(ev).await;
                }
                self.arm_stall(&me);
            }
            // 141 §7.2 item 4: a child's ask is keyed to the child row.
            Update::Permission(p) => {
                if let Some(p) = self.observed_permission(p, &me).await {
                    self.permission(p);
                }
            }
            Update::Peer(m) => self.uplink(m),
            Update::Closed(why) => self.closed(why, ctx).await,
        }
    }
}

impl Message<PromptDone> for AcpChild {
    type Reply = ();

    async fn handle(
        &mut self,
        PromptDone { id, r }: PromptDone,
        ctx: &mut Context<Self, Self::Reply>,
    ) {
        let me = ctx.actor_ref().clone();
        if self
            .agy_usage_probe
            .as_ref()
            .is_some_and(|p| p.prompt_id == id)
        {
            if let Some(probe) = self.agy_usage_probe.take()
                && r.is_ok()
            {
                let _ = self.observe_agy_quota_text(&probe.text);
            }
            self.next(&me).await;
            return;
        }
        // 06 §8.6: a prompt a queue-mode nudge superseded, or one of an
        // earlier turn: its usage counts for this turn when it was this
        // turn's; only the newest prompt's response ends the turn.
        if let Some(t) = &mut self.turn
            && t.prompt != id
        {
            if let Ok((_, usage)) = &r
                && t.first != 0
                && id >= t.first
            {
                t.add_tokens(usage.as_ref());
            }
            return;
        }
        match r {
            Ok((stop, usage)) => {
                if let Some(t) = &mut self.turn {
                    t.add_tokens(usage.as_ref());
                    // 06 §8.6: theuth's own cancel answered — the same turn
                    // goes on with the message(s); nothing reaches the parent.
                    if let Some(why) = t.interrupt {
                        self.reprompt(why, &me).await;
                        return;
                    }
                }
                // omp surfaces provider errors (including 429 usage limits) via
                // `session/update` (`AgentMessageChunk`) and resolves `session/prompt`
                // with `Ok({ stopReason: "end_turn" })`.
                if stop != "cancelled"
                    && let Some(trailing) =
                        self.turn.as_ref().map(|t| t.text[t.flushed..].to_owned())
                    && let Some(err_text) = usage_limit_from_update_text(&trailing)
                {
                    if self.try_fallback(
                        err_text.clone(),
                        crate::loop_::FallbackReason::UsageLimit,
                        true,
                        &me,
                    ) {
                        return;
                    }
                    match self.park_usage_limit(&err_text, &me).await {
                        Park::Parked => return,
                        Park::Exhausted(why) => {
                            self.finish("error", Some(why)).await;
                            self.next(&me).await;
                            return;
                        }
                        Park::Declined => {}
                    }
                }
                let turn_text = if self.agy_guard.is_some() {
                    self.turn.as_ref().map(|t| t.text.clone())
                } else {
                    None
                };
                self.finish(&stop, None).await;
                if self.agy_guard.is_some() {
                    let observed = turn_text
                        .as_deref()
                        .is_some_and(|t| self.observe_agy_quota_text(t));
                    if !observed {
                        if self.has_agy_acp_usage_command() {
                            self.maybe_probe_agy_usage(&me);
                        } else {
                            self.limits.kick(Some("agy"));
                        }
                    }
                }
            }
            Err(e) => {
                // 06 §8.6: a harness that answers our own cancel with an
                // error instead of `cancelled` still gets the message; a
                // dead transport fails the re-prompt and ends the turn then.
                if let Some(why) = self.turn.as_ref().and_then(|t| t.interrupt) {
                    tracing::info!(session = %self.id, harness = %self.name, "interrupted prompt failed, re-prompting: {e}");
                    self.reprompt(why, &me).await;
                    return;
                }
                if is_busy(&e) && self.retry_busy(&e, &me).await {
                    return;
                }
                if crate::compact::classify(&e) == crate::compact::Failure::UsageLimit {
                    if self.try_fallback(
                        e.clone(),
                        crate::loop_::FallbackReason::UsageLimit,
                        false,
                        &me,
                    ) {
                        return;
                    }
                    match self.park_usage_limit(&e, &me).await {
                        Park::Parked => return,
                        Park::Exhausted(why) => {
                            self.finish("error", Some(why)).await;
                            self.next(&me).await;
                            return;
                        }
                        Park::Declined => {}
                    }
                } else if !self.remote
                    && crate::compact::is_server_error(&e)
                    && self.try_fallback(
                        e.clone(),
                        crate::loop_::FallbackReason::ServerError,
                        false,
                        &me,
                    )
                {
                    return;
                }
                // A remote prompt that failed is an unknown outcome (the
                // transport may be gone with work still running): the blocker
                // goes on the ledger before this turn returns. The connection
                // itself is kept; a real disconnect follows as `Closed`.
                let why = if self.remote {
                    self.unknown(e).await
                } else {
                    e
                };
                self.finish("error", Some(why)).await;
            }
        }
        self.next(&me).await;
    }
}

impl Message<CancelTurn> for AcpChild {
    type Reply = ();

    // `keep` (76 §7) is ignored: the harness owns the stream and its history;
    // theuth cannot persist a prefix into a transcript it does not write.
    async fn handle(&mut self, m: CancelTurn, ctx: &mut Context<Self, Self::Reply>) {
        tracing::info!(
            session = %self.id,
            inflight = self.turn.is_some(),
            drain_queue = m.drain_queue,
            hold_queue = m.hold_queue,
            "cancel turn"
        );
        if m.drain_queue {
            self.drop_queued(|_| true, "stopped by parent", true).await;
        } else if m.hold_queue && self.turn.is_some() {
            self.hold_queued().await;
        }
        if self.harness.is_none() {
            return;
        }
        let Some(turn) = &mut self.turn else { return };
        if turn.kill.is_some() {
            return;
        }
        // The user's Stop wins over theuth's own interrupt (06 §8.6): the
        // response now finishes the turn `cancelled`, the queue drains after.
        turn.interrupt = None;
        if let Some(w) = turn.watch.take() {
            w.abort();
        }
        if let Some(s) = self.steer_timer.take() {
            s.abort();
        }
        // Waiting out a busy refusal or usage-limit park: nothing of ours is in
        // flight to cancel, and the harness's own work is not this turn's to kill.
        if turn.retry.is_some() || turn.usage_park.is_some() {
            self.finish("cancelled", None).await;
            let me = ctx.actor_ref().clone();
            self.next(&me).await;
            return;
        }
        if let Err(e) = self.cancel_prompt() {
            self.closed(e, ctx).await;
            return;
        }
        let me = ctx.actor_ref().clone();
        if let Some(turn) = &mut self.turn {
            turn.kill = Some(Self::timer(&me, self.grace, KillTimer(turn.id)));
        }
    }
}

impl Message<IsRemote> for AcpChild {
    type Reply = bool;

    async fn handle(&mut self, _: IsRemote, _: &mut Context<Self, Self::Reply>) -> bool {
        self.remote
    }
}

impl Message<ClearQueue> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, _: ClearQueue, _: &mut Context<Self, Self::Reply>) {
        self.drop_queued(|_| true, "stopped by parent", true).await;
    }
}

impl Message<KillTimer> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, KillTimer(id): KillTimer, ctx: &mut Context<Self, Self::Reply>) {
        if !self.turn.as_ref().is_some_and(|t| t.id == id) {
            return;
        }
        self.close_harness();
        // Closing our end kills a child process; a remote may still be working.
        if self.remote {
            self.lose("cancel not acknowledged within grace".into(), ctx)
                .await;
            return;
        }
        self.finish("cancelled", None).await;
        // As `closed()`: the inputs queued behind the killed turn get their
        // error result and release their tickets (R2.2), not a silent drop.
        self.drain("cancelled").await;
        ctx.stop();
    }
}

impl Message<Shutdown> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, _: Shutdown, ctx: &mut Context<Self, Self::Reply>) {
        self.close_harness();
        self.finish("cancelled", None).await;
        self.drain("harness replaced by resume_child").await;
        ctx.stop();
    }
}

impl Message<Note> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, Note(n): Note, _: &mut Context<Self, Self::Reply>) {
        self.notes.push(n);
    }
}

impl Message<ParkIfIdle> for AcpChild {
    type Reply = bool;

    async fn handle(&mut self, m: ParkIfIdle, ctx: &mut Context<Self, Self::Reply>) -> bool {
        let quiet = self.quiet_since.elapsed();
        let facts = idle::IdleFacts {
            process: !self.remote,
            connected: self.harness.is_some(),
            busy: self.turn.is_some()
                || self.agy_usage_probe.is_some()
                || !self.queue.is_empty()
                || self.respawn.is_some()
                || !self.pending_options.is_empty(),
            pending: m.pending,
            jobs: m.jobs,
            observed: self.observed.any_running(),
            quiet,
        };
        if Instant::now() > m.until || !idle::parkable(&facts, m.after) {
            return false;
        }
        tracing::info!(
            "acp: parked idle child session={} harness={} idle={}s",
            self.id,
            self.name,
            quiet.as_secs()
        );
        // `close` ends the connection: stdin closes, the SDK gives the
        // process group its grace, then SIGKILLs it (bridges included).
        self.close_harness();
        ctx.stop();
        true
    }
}

/// 109 §7.3: remembered until the connection is up; acted on at once when
/// it already is (or already failed).
impl Message<Respawn> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, Respawn(tokens): Respawn, ctx: &mut Context<Self, Self::Reply>) {
        let allow_paused = self.rt.is_owner_driven(self.id);
        if let Some(why) = self.dead.clone() {
            self.fail(Self::synthetic(RESPAWN_FAILED_INPUT, allow_paused), &why)
                .await;
            ctx.stop();
            return;
        }
        if self.harness.is_none() {
            self.respawn = Some(tokens);
            return;
        }
        self.queue_respawn(tokens, allow_paused).await;
        let me = ctx.actor_ref().clone();
        self.next(&me).await;
    }
}

impl Message<Retry> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, Retry(id): Retry, ctx: &mut Context<Self, Self::Reply>) {
        let Some(turn) = &mut self.turn else { return };
        if turn.id != id {
            return;
        }
        turn.retry = None;
        let Some((text, files, _)) = turn.input.clone() else {
            return;
        };
        let me = ctx.actor_ref().clone();
        self.prompt(&text, &files, &me).await;
    }
}

impl Message<UsageLimitFallbackDecision> for AcpChild {
    type Reply = ();

    async fn handle(
        &mut self,
        m: UsageLimitFallbackDecision,
        ctx: &mut Context<Self, Self::Reply>,
    ) {
        let me = ctx.actor_ref().clone();
        if self
            .turn
            .as_ref()
            .is_none_or(|t| t.id != m.turn || t.cancel.is_cancelled() || t.continuation)
        {
            return;
        }
        match m.decision {
            crate::supervisor::AcpFallbackDecision::Park => match m.reason {
                crate::loop_::FallbackReason::UsageLimit => {
                    match self.park_usage_limit(&m.error, &me).await {
                        Park::Parked => {}
                        Park::Exhausted(why) => {
                            self.finish("error", Some(why)).await;
                            self.next(&me).await;
                        }
                        Park::Declined => {
                            if m.from_update_text {
                                self.finish("end_turn", None).await;
                            } else {
                                let why = if self.remote {
                                    self.unknown(m.error).await
                                } else {
                                    m.error
                                };
                                self.finish("error", Some(why)).await;
                            }
                            self.next(&me).await;
                        }
                    }
                }
                crate::loop_::FallbackReason::ServerError => {
                    let why = if self.remote {
                        self.unknown(m.error).await
                    } else {
                        m.error
                    };
                    self.finish("error", Some(why)).await;
                    self.next(&me).await;
                }
            },
            crate::supervisor::AcpFallbackDecision::SameHarness {
                model,
                from_label,
                to_label,
                step,
                total,
            } => {
                if m.from_update_text
                    && let Some(turn) = &mut self.turn
                    && turn.flushed < turn.text.len()
                    && usage_limit_from_update_text(&turn.text[turn.flushed..]).is_some()
                {
                    turn.text.truncate(turn.flushed);
                }
                match self.apply_option("model", &model).await {
                    Ok(_) => {
                        let why = m.reason.label();
                        tracing::info!(
                            session = %self.id,
                            from = %from_label,
                            to = %to_label,
                            step,
                            of = total,
                            "model fallback: {why} on {from_label}; continuing on {to_label}: {}",
                            m.error
                        );
                        let notice = format!(
                            "model fallback: {from_label} hit a {why}; continuing on {to_label} (fallback {step} of {total})"
                        );
                        if let Err(e) = self.store.record_error(self.id, &notice).await {
                            tracing::warn!(session = %self.id, "model fallback: record_error: {e:#}");
                        }
                        self.publish(AgentEvent::ModelChanged {
                            session: self.id,
                            model: to_label,
                        })
                        .await;
                        self.publish(AgentEvent::Error {
                            session: self.id,
                            turn: Some(m.turn),
                            message: notice,
                        })
                        .await;
                        let (prompt_text, prompt_files) = match &self.turn {
                            Some(t)
                                if t.messages.is_empty()
                                    && t.text.is_empty()
                                    && let Some((text, files, _)) = &t.input =>
                            {
                                (text.clone(), files.clone())
                            }
                            _ => (USAGE_LIMIT_CONTINUE.to_owned(), Vec::new()),
                        };
                        self.prompt(&prompt_text, &prompt_files, &me).await;
                        self.arm_watch(&me);
                    }
                    Err(e) => {
                        tracing::warn!(
                            session = %self.id,
                            harness = %self.name,
                            model = %model,
                            "model fallback: live set_config_option failed ({e}); restarting harness"
                        );
                        let target = crate::supervisor::AcpSwitchTarget::Acp {
                            harness: self.name.clone(),
                            model,
                        };
                        self.handoff_fallback_switch(
                            FallbackSwitchHandoff {
                                turn_id: m.turn,
                                target,
                                from_label,
                                to_label,
                                step,
                                total,
                                reason: m.reason,
                                error: m.error,
                                from_update_text: m.from_update_text,
                            },
                            ctx,
                        )
                        .await;
                    }
                }
            }
            crate::supervisor::AcpFallbackDecision::Switch {
                target,
                from_label,
                to_label,
                step,
                total,
            } => {
                self.handoff_fallback_switch(
                    FallbackSwitchHandoff {
                        turn_id: m.turn,
                        target,
                        from_label,
                        to_label,
                        step,
                        total,
                        reason: m.reason,
                        error: m.error,
                        from_update_text: m.from_update_text,
                    },
                    ctx,
                )
                .await;
            }
        }
    }
}

impl Message<UsageLimitResume> for AcpChild {
    type Reply = ();

    async fn handle(
        &mut self,
        UsageLimitResume(id): UsageLimitResume,
        ctx: &mut Context<Self, Self::Reply>,
    ) {
        let me = ctx.actor_ref().clone();
        // Kill switch wins: a paused-all engine never resumes a parked ACP turn.
        if self.rt.is_paused_all() {
            if self.turn.as_ref().is_some_and(|t| t.id == id) {
                self.finish("cancelled", None).await;
            }
            return;
        }
        let (interrupted_at, rearm_ms) = {
            let Some(turn) = &mut self.turn else { return };
            if turn.id != id || turn.cancel.is_cancelled() {
                return;
            }
            turn.usage_park = None;
            let Some(resume_at) = turn.parked_until else {
                return;
            };
            let target_ms = u64::try_from(resume_at.timestamp_millis()).unwrap_or(0);
            if self.clock.now_ms() < target_ms {
                (resume_at, Some(target_ms))
            } else {
                turn.parked_until = None;
                // Trim standalone error text emitted before parking (omp path) so the
                // resumed reply does not carry stale 429 text as its prefix.
                if turn.flushed < turn.text.len()
                    && usage_limit_from_update_text(&turn.text[turn.flushed..]).is_some()
                {
                    turn.text.truncate(turn.flushed);
                }
                (resume_at, None)
            }
        };
        if let Some(target_ms) = rearm_ms {
            let me_clone = me.clone();
            let clock = self.clock.clone();
            if let Some(turn) = &mut self.turn {
                turn.usage_park = Some(
                    tokio::spawn(async move {
                        clock.sleep_until(target_ms).await;
                        let _ = me_clone.tell(UsageLimitResume(id)).await;
                    })
                    .abort_handle(),
                );
            }
            return;
        }
        self.publish(AgentEvent::TurnResumed {
            session: self.id,
            turn: id,
            kind: crate::durability::ResumeKind::Suspended,
            interrupted_at,
            resumed_at: self.clock.now_utc(),
            partial_dropped: false,
            cause: crate::durability::ResumeCause::UsageLimit,
            from: None,
        })
        .await;
        self.prompt(USAGE_LIMIT_CONTINUE, &[], &me).await;
        self.arm_watch(&me);
    }
}

impl Message<Quiet> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, Quiet(id): Quiet, ctx: &mut Context<Self, Self::Reply>) {
        if self
            .turn
            .as_ref()
            .is_some_and(|t| t.id == id && t.continuation)
        {
            self.finish(HARNESS_CONTINUED, None).await;
            let me = ctx.actor_ref().clone();
            self.next(&me).await;
        }
    }
}

/// 06 §8.6: the batching window elapsed. The turn it was armed for is
/// interrupted for the peer message(s) at the front of the queue, through
/// the Stop path's own `session/cancel` ([`AcpChild::cancel_prompt`]): the
/// prompt in flight is cancelled and its response re-prompts the same turn
/// ([`AcpChild::reprompt`]); a busy-refused prompt is re-sent at once with
/// them; a continuation turn (the harness's own work) is cancelled and
/// closed, and a new turn carries them. A turn already being cancelled, or
/// a queue headed by a non-peer input, is left alone: the queue drains when
/// the turn ends, as before.
impl Message<SteerNow> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, SteerNow(id): SteerNow, ctx: &mut Context<Self, Self::Reply>) {
        self.steer_timer = None;
        let me = ctx.actor_ref().clone();
        let Some(turn) = &self.turn else { return };
        if turn.id != id {
            // A later turn took over: it gets its own window.
            self.arm_steer(&me);
            return;
        }
        if turn.interrupt.is_some() || turn.kill.is_some() || turn.cancel.is_cancelled() {
            return;
        }
        let (continuation, waiting) = (turn.continuation, turn.retry.is_some());
        if !self.has_steerable() {
            return;
        }
        let has_steerable_files = self
            .queue
            .iter()
            .any(|q| q.can_steer(turn.scope) && !q.files.is_empty());
        if self.steer.mode == acp::SteerMode::Native
            && !continuation
            && !waiting
            && !has_steerable_files
            && let Some(harness) = self.harness.clone()
            && harness.native_steer().is_some()
        {
            let (tid, scope) = (turn.id, turn.scope);
            let (parts, files) = self.take_steers(tid, scope).await;
            if parts.is_empty() && files.is_empty() {
                return;
            }
            let text = self.noted(parts.join("\n\n"));
            let stripped = crate::diff_output::strip(&text).into_owned();
            if let Some(delivery) = harness.steer(stripped) {
                tracing::info!(
                    session = %self.id,
                    harness = %self.name,
                    mode = "native",
                    "steer: delivering mid-turn via native steering"
                );
                match delivery {
                    acp::SteerDelivery::Extension(fut) => match fut.await {
                        Ok(acp::SteerOutcome::Injected | acp::SteerOutcome::StartedNewTurn) => {
                            self.activity.delivered(Instant::now());
                        }
                        other => {
                            tracing::warn!(session = %self.id, harness = %self.name, ?other, "native steer did not inject; sending session/prompt");
                            self.prompt(&text, &files, &me).await;
                        }
                    },
                    acp::SteerDelivery::ConcurrentPrompt(fut) => {
                        self.prompts += 1;
                        let pid = self.prompts;
                        if let Some(t) = &mut self.turn {
                            t.prompt = pid;
                            t.input = Some((text, files, Instant::now()));
                        }
                        self.activity.delivered(Instant::now());
                        self.arm_stall(&me);
                        let me_done = me.clone();
                        tokio::spawn(async move {
                            let _ = me_done
                                .tell(PromptDone {
                                    id: pid,
                                    r: fut.await,
                                })
                                .await;
                        });
                    }
                }
                self.arm_watch(&me);
                return;
            }
        }
        tracing::info!(
            session = %self.id,
            harness = %self.name,
            mode = "interrupt",
            continuation,
            waiting,
            "steer: interrupting the turn for a queued input"
        );
        if let Err(e) = self.cancel_prompt() {
            self.closed(e, ctx).await;
            return;
        }
        if continuation {
            self.end_continuation().await;
            self.start_steer(&me).await;
        } else if waiting {
            self.reprompt(Interrupt::Steer, &me).await;
        } else {
            if let Some(t) = &mut self.turn {
                t.interrupt = Some(Interrupt::Steer);
            }
            // A harness that never answers the cancel is nudged too.
            self.arm_watch(&me);
        }
    }
}

/// 06 §8.6: a prompt that carries a message drew no streaming within
/// `nudge_after`. Up to `max_nudges` times: a busy-refused prompt is sent
/// again at once (after `session/cancel` of the harness's own work); a
/// prompt in flight is cancelled and the same turn re-prompted with
/// [`NUDGE_NOTE`] — under `steer: queue`, a second prompt with the note
/// supersedes it instead; a cancel not yet answered is sent again. After
/// the cap one `Error` says so and nothing more is sent.
impl Message<NudgeCheck> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, NudgeCheck(id): NudgeCheck, ctx: &mut Context<Self, Self::Reply>) {
        let me = ctx.actor_ref().clone();
        let interrupt = self.steer.mode != acp::SteerMode::Queue
            && !(self.steer.mode == acp::SteerMode::Native
                && self
                    .harness
                    .as_ref()
                    .is_some_and(|h| h.native_steer().is_some()));
        let Some(turn) = &mut self.turn else { return };
        if turn.id != id || turn.watch.take().is_none() {
            return;
        }
        if turn.nudges >= self.steer.max_nudges {
            let secs = self.steer.nudge_after.map_or(0, |d| d.as_secs());
            let message = format!(
                "{}: no activity within {secs}s of a delivered message ({} nudge(s) sent); not nudging again",
                self.name, turn.nudges
            );
            tracing::warn!(session = %self.id, "{message}");
            self.publish(AgentEvent::Error {
                session: self.id,
                turn: Some(id),
                message,
            })
            .await;
            return;
        }
        turn.nudges += 1;
        tracing::info!(session = %self.id, harness = %self.name, nudge = turn.nudges, "no activity after a message; nudging");
        let sent = if let Some(r) = turn.retry.take() {
            r.abort();
            let saved = turn.input.as_ref().map(|(t, f, _)| (t.clone(), f.clone()));
            // Only the harness's own work is cancelled: the turn's token
            // stays live for the busy retries of the re-sent prompt.
            let cancelled = match (&self.harness, interrupt) {
                (Some(h), true) => h.cancel(),
                _ => Ok(()),
            };
            if cancelled.is_ok()
                && let Some((text, files)) = saved
            {
                self.prompt(&text, &files, &me).await;
            }
            cancelled
        } else if turn.interrupt.is_some() {
            self.cancel_prompt()
        } else if interrupt {
            turn.interrupt = Some(Interrupt::Nudge);
            self.cancel_prompt()
        } else {
            let text = format!("<runtime>{NUDGE_NOTE}</runtime>");
            turn.input = Some((text.clone(), Vec::new(), Instant::now()));
            self.prompt(&text, &[], &me).await;
            Ok(())
        };
        if let Err(e) = sent {
            self.closed(e, ctx).await;
            return;
        }
        self.arm_watch(&me);
    }
}

/// 155 §3.3: the stall deadline passed. `fire` opens the episode once and
/// the parent is woken through the supervisor; otherwise the timer is
/// re-armed at whatever `deadline` now says.
impl Message<StallCheck> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, _: StallCheck, ctx: &mut Context<Self, Self::Reply>) {
        if let Some(stall) = self.activity.fire(Instant::now()) {
            tracing::info!(session = %self.id, harness = %self.name, phase = stall.phase.as_str(), quiet_secs = stall.quiet_secs, "child stalled");
            continuation::notify(ChildStalled {
                child: self.id,
                stall: Some(stall),
            })
            .await;
        }
        let me = ctx.actor_ref().clone();
        self.arm_stall(&me);
    }
}

/// A prompt in flight (or waiting out a busy refusal), a continuation turn,
/// or an input waiting for the connection/prompt: the row is busy either way
/// (the ledger, not this projection, is authority).
impl Message<IsRunning> for AcpChild {
    type Reply = bool;

    async fn handle(&mut self, _: IsRunning, _: &mut Context<Self, Self::Reply>) -> bool {
        self.turn.is_some() || !self.queue.is_empty()
    }
}

impl Message<HookActivity> for AcpChild {
    type Reply = ();

    async fn handle(&mut self, m: HookActivity, ctx: &mut Context<Self, Self::Reply>) {
        let now = Instant::now();
        let was_stalled = self.activity.stalled().is_some();
        self.activity.update(now, ChildUpdate::Other);
        self.quiet_since = now;
        if was_stalled {
            self.stall_cleared().await;
        }
        if let Some(turn) = &mut self.turn
            && turn.interrupt.is_none()
        {
            turn.nudges = 0;
            if let Some(w) = turn.watch.take() {
                w.abort();
            }
        }
        let me = ctx.actor_ref().clone();
        self.arm_stall(&me);
        self.publish(AgentEvent::HarnessHook {
            session: self.id,
            harness: m.harness,
            event: m.event,
            summary: m.summary,
        })
        .await;
    }
}

impl Message<HarnessOptions> for AcpChild {
    type Reply = Result<Vec<acp::ConfigOption>, String>;

    async fn handle(
        &mut self,
        _: HarnessOptions,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if let Some(h) = &self.harness {
            return Ok(h.options());
        }
        self.cached_options_view().await
    }
}

/// 75 §8: idle → set now; a turn in flight (prompt or continuation) → queue
/// it for the turn's end and say so. The queued change is validated
/// against the option list now, so a refusal is immediate either way. When the
/// harness connection is not up yet (connecting / stopped), record the choice
/// against the cached option set for application on `Connected`.
impl Message<SetOption> for AcpChild {
    type Reply = Result<acp::SetOptionResult, String>;

    async fn handle(&mut self, m: SetOption, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let Some(h) = &self.harness else {
            return self.record_offline_option(&m.config_id, &m.value).await;
        };
        if self.turn.is_some() {
            let options = h.options();
            h.check_option(&m.config_id, &m.value)
                .map_err(|e| format!("{}: {e}", self.name))?;
            self.pending_options.push((m.config_id, m.value));
            return Ok(acp::SetOptionResult {
                options,
                pending: true,
            });
        }
        let options = self.apply_option(&m.config_id, &m.value).await?;
        self.quiet_since = Instant::now();
        Ok(acp::SetOptionResult {
            options,
            pending: false,
        })
    }
}

/// Outcome of recording a `set_harness_option` against cached options while
/// the harness process is not running.
pub(crate) struct RecordedOption {
    /// Resolved option id (`opt.id` when cached options exist, else `config_id`).
    pub config_id: String,
    /// Resolved value (`matched` when validated against cached options, else `value`).
    pub value: String,
    /// `Some(value)` when this option targets the harness's model select.
    pub model: Option<String>,
}

/// Upsert `(key, value)` into a pending option list, keeping the latest value
/// for `key` while preserving the position of earlier keys.
pub(crate) fn upsert_pending_option(
    pending: &mut Vec<(String, String)>,
    key: String,
    value: String,
) {
    if let Some((_, existing)) = pending.iter_mut().find(|(k, _)| *k == key) {
        *existing = value;
    } else {
        pending.push((key, value));
    }
}

fn is_model_option(opt: &acp::ConfigOption, key: &str) -> bool {
    opt.category.as_deref() == Some("model")
        || key == "model"
        || opt.id.to_ascii_lowercase().contains("model")
}

/// Mirror `acp::harness::find_option` on cached wire-view [`acp::ConfigOption`]s.
fn find_cached_option_idx(options: &[acp::ConfigOption], key: &str) -> Result<usize, String> {
    let by_id = options.iter().position(|o| o.id == key);
    let (label, found) = match key {
        "model" => (
            "model",
            by_id.or_else(|| {
                options
                    .iter()
                    .position(|o| o.category.as_deref() == Some("model"))
                    .or_else(|| {
                        options.iter().position(|o| {
                            o.id.to_ascii_lowercase().contains("model")
                                || o.name.to_ascii_lowercase().contains("model")
                        })
                    })
            }),
        ),
        "effort" | "thought_level" | "thinking" => (
            "effort",
            by_id.or_else(|| {
                options
                    .iter()
                    .position(|o| o.category.as_deref() == Some("thought_level"))
            }),
        ),
        _ => (key, by_id),
    };
    found.ok_or_else(|| {
        let ids: Vec<&str> = options.iter().map(|o| o.id.as_str()).collect();
        format!(
            "this harness offers no {label} option (has: {})",
            ids.join(", ")
        )
    })
}

/// Overlay pending `(config_id, value)` choices onto a cached option list so
/// each option's `current` reflects the latest recorded choice.
pub(crate) fn overlay_cached_options(
    options: &mut [acp::ConfigOption],
    pending: &[(String, String)],
) {
    for (key, value) in pending {
        if let Ok(idx) = find_cached_option_idx(options, key) {
            options[idx].current = value.clone();
        }
    }
}

/// Validate and record `(config_id, value)` against cached options (updating
/// `options` and `pending` in place). When `options` is empty (the session has
/// never connected yet or advertised no options), records `(config_id, value)`
/// as pending so it is applied on the next connect.
pub(crate) fn record_cached_option(
    harness_name: &str,
    options: &mut [acp::ConfigOption],
    pending: &mut Vec<(String, String)>,
    config_id: &str,
    value: &str,
) -> Result<RecordedOption, String> {
    if options.is_empty() {
        upsert_pending_option(pending, config_id.to_owned(), value.to_owned());
        return Ok(RecordedOption {
            config_id: config_id.to_owned(),
            value: value.to_owned(),
            model: (config_id == "model").then(|| value.to_owned()),
        });
    }
    let idx =
        find_cached_option_idx(options, config_id).map_err(|e| format!("{harness_name}: {e}"))?;
    let opt = &mut options[idx];
    let offered: Vec<&str> = opt.options.iter().map(|v| v.value.as_str()).collect();
    let is_model = is_model_option(opt, config_id);
    let matched = if !offered.is_empty() {
        let found = if is_model {
            acp::harness::match_model_option(value, &offered).or_else(|| {
                let is_antigravity = acp::HarnessKind::detect(Some(harness_name), None, &[], None)
                    == Some(acp::HarnessKind::Antigravity);
                if is_antigravity {
                    let norm = acp::antigravity::normalize_model_id(value);
                    (norm != value)
                        .then(|| acp::harness::match_model_option(norm, &offered))
                        .flatten()
                } else {
                    None
                }
            })
        } else {
            offered.iter().copied().find(|&v| v == value)
        };
        found
            .ok_or_else(|| {
                format!(
                    "{harness_name}: unknown value `{value}` for {} (has: {})",
                    opt.id,
                    offered.join(", ")
                )
            })?
            .to_owned()
    } else {
        value.to_owned()
    };
    opt.current = matched.clone();
    let resolved_id = opt.id.clone();
    upsert_pending_option(pending, resolved_id.clone(), matched.clone());
    Ok(RecordedOption {
        config_id: resolved_id,
        value: matched.clone(),
        model: is_model.then_some(matched),
    })
}

/// Build ACP `ContentBlock`s for `(text, files)` according to the harness's
/// `promptCapabilities`:
/// - Supported raster images (`tools::images::sniff`): `ContentBlock::Image`
///   when `caps.image` is true, else appended as a fallback text note.
/// - Other regular files: when `caps.embedded_context` is true, UTF-8 text
///   files up to `tools::fs::MAX_BYTES` become embedded `ContentBlock::Resource`
///   blocks and larger/binary files become `ContentBlock::ResourceLink` blocks;
///   when `caps.embedded_context` is false, appended as a fallback text note.
/// - Missing or unreadable files fall back to the text note listing the paths.
async fn build_prompt_blocks(
    text: String,
    files: Vec<PathBuf>,
    caps: agent_client_protocol::v1::schema::PromptCapabilities,
) -> Vec<agent_client_protocol::v1::schema::ContentBlock> {
    use agent_client_protocol::v1::schema::{
        ContentBlock, EmbeddedResource, EmbeddedResourceResource, ImageContent, ResourceLink,
        TextResourceContents,
    };
    use base64::Engine as _;

    let mut stripped = crate::diff_output::strip(&text).into_owned();
    if files.is_empty() {
        return vec![ContentBlock::from(stripped)];
    }

    let (attachments, fallback) = tokio::task::spawn_blocking(move || {
        let mut attachments: Vec<ContentBlock> = Vec::new();
        let mut fallback: Vec<PathBuf> = Vec::new();
        for path in files {
            let Ok(meta) = std::fs::metadata(&path) else {
                fallback.push(path);
                continue;
            };
            if !meta.is_file() {
                fallback.push(path);
                continue;
            }
            let Ok(mut f) = std::fs::File::open(&path) else {
                fallback.push(path);
                continue;
            };
            let mut header = [0u8; 512];
            let n = std::io::Read::read(&mut f, &mut header).unwrap_or(0);
            let header = &header[..n];
            let uri = format!("file://{}", path.display());

            if tools::images::sniff(header).is_some() {
                if caps.image
                    && let Ok(Some((bytes, mime))) = tools::images::for_provider(&path)
                {
                    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                    attachments.push(ContentBlock::Image(ImageContent::new(data, mime).uri(uri)));
                } else {
                    fallback.push(path);
                }
                continue;
            }

            if !caps.embedded_context {
                fallback.push(path);
                continue;
            }

            let mime = mime_guess::from_path(&path)
                .first_or_octet_stream()
                .essence_str()
                .to_owned();
            if meta.len() <= tools::fs::MAX_BYTES as u64
                && let Ok(bytes) = std::fs::read(&path)
                && !bytes.contains(&0)
                && let Ok(body) = String::from_utf8(bytes)
            {
                let res = TextResourceContents::new(body, uri).mime_type(mime);
                attachments.push(ContentBlock::Resource(EmbeddedResource::new(
                    EmbeddedResourceResource::TextResourceContents(res),
                )));
            } else {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                let mut link = ResourceLink::new(name, uri).mime_type(mime);
                if let Ok(sz) = i64::try_from(meta.len()) {
                    link = link.size(sz);
                }
                attachments.push(ContentBlock::ResourceLink(link));
            }
        }
        (attachments, fallback)
    })
    .await
    .unwrap_or_else(|_| (Vec::new(), Vec::new()));

    if !fallback.is_empty() {
        let list = fallback
            .iter()
            .map(|p| format!("- {}", p.display()))
            .collect::<Vec<_>>()
            .join("\n");
        if !stripped.is_empty() {
            stripped.push_str("\n\n");
        }
        stripped.push_str("Attached files:\n");
        stripped.push_str(&list);
    }
    let mut blocks = Vec::with_capacity(attachments.len() + 1);
    blocks.push(ContentBlock::from(stripped));
    blocks.extend(attachments);
    blocks
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn diff_carrier_acp_parent_fallback_keeps_original_receipt() {
        let mut turn = turn();
        turn.last_tool = Some(crate::diff_output::carried("receipt"));
        assert_eq!(turn.result(None), "[no reply; last tool result]\nreceipt");
        assert!(
            turn.last_tool
                .as_ref()
                .unwrap()
                .contains("<theuth-diff-result>")
        );
    }

    #[tokio::test]
    async fn diff_carrier_acp_peer_prompt_does_not_send_ui_metadata() {
        let mut rig = Rig::new(Duration::from_secs(3600)).await;
        rig.input(&crate::diff_output::carried("peer receipt"))
            .await;
        let (id, text) = rig.fake.prompt().await;
        assert_eq!(text, "peer receipt");
        rig.fake.end_turn(&id);
        rig.until_finished().await;
    }

    use agent_client_protocol::v1::schema::{
        ContentBlock, ContentChunk, Cost, PlanEntry, PlanEntryPriority, ToolCall, ToolCallContent,
        ToolCallUpdate, ToolCallUpdateFields, ToolKind, UsageUpdate,
    };
    use genai::chat::ChatRole;
    use serde_json::json;

    use super::*;
    use crate::HistoryEntry;

    fn turn() -> Turn {
        Turn::new(SessionId::new(), TurnId::new(), None)
    }

    #[tokio::test]
    async fn acp_diff_carrier_survives_partial_updates_and_history() {
        use agent_client_protocol::v1::schema::Diff;
        let mut t = turn();
        let before = format!("{}old\nlast", "context\n".repeat(500));
        let after = format!("{}new\nlast\n", "context\n".repeat(500));
        let block = ToolCallContent::Diff(Diff::new("src/a.rs", after).old_text(before));
        translate(
            SessionUpdate::ToolCall(
                ToolCall::new("edit", "Update source")
                    .kind(ToolKind::Edit)
                    .content(vec![block]),
            ),
            &mut t,
        );
        let events = translate(
            update(
                "edit",
                ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
            ),
            &mut t,
        );
        let [AgentEvent::ToolCallFinished { output, .. }] = &events[..] else {
            panic!("{events:?}")
        };
        assert!(output.contains(crate::diff_output::ACP_START));
        assert!(output.contains("--- src/a.rs\n+++ src/a.rs\n@@"));
        assert!(output.contains("-old\n"));
        assert!(output.contains("+new\n"));
        assert!(output.contains("\\ No newline at end of file"));
        let carrier = output.clone();
        let (_, history) = stored(&mut t).await;
        assert!(history.iter().any(|row| matches!(row, HistoryEntry::Tool { result: Some((text, false)), .. } if text == &carrier)));

        // Multiple files and a large block sent before the terminal update must survive completion.
        let mut t = turn();
        translate(
            SessionUpdate::ToolCall(ToolCall::new("edit", "Patch")),
            &mut t,
        );
        let large = (0..500).map(|n| format!("line {n}\n")).collect::<String>();
        translate(
            update(
                "edit",
                ToolCallUpdateFields::new().content(vec![
                    ToolCallContent::from("Updated two files"),
                    ToolCallContent::Diff(Diff::new("new.txt", large)),
                    ToolCallContent::Diff(Diff::new("other.txt", "new\n").old_text("old\n")),
                ]),
            ),
            &mut t,
        );
        let events = translate(
            update(
                "edit",
                ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
            ),
            &mut t,
        );
        let [AgentEvent::ToolCallFinished { output, .. }] = &events[..] else {
            panic!("{events:?}")
        };
        assert!(output.starts_with("Updated two files"));
        assert!(output.contains("+++ new.txt"));
        assert!(output.contains("+line 499"));
        assert!(output.contains("+++ other.txt"));
        let (_, history) = stored(&mut t).await;
        assert!(history.iter().any(|row| matches!(row, HistoryEntry::Tool { result: Some((text, false)), .. } if text.contains("+line 499") && text.contains("+++ other.txt"))));
    }

    #[test]
    fn message_chunks_accumulate_text() {
        let mut t = turn();
        let ev = translate(
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("Hel"))),
            &mut t,
        );
        assert!(
            matches!(&ev[..], [AgentEvent::TextDelta { text, turn, .. }] if &**text == "Hel" && *turn == t.id)
        );
        translate(
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("lo"))),
            &mut t,
        );
        assert_eq!(t.text, "Hello");
        let ev = translate(
            SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::from("hmm"))),
            &mut t,
        );
        assert!(matches!(&ev[..], [AgentEvent::ReasoningDelta { text, .. }] if &**text == "hmm"));
        assert_eq!(t.text, "Hello", "thoughts are not assistant text");
        // 91: the next message chunk ends the thinking, `ReasoningDone` first; once.
        let ev = translate(
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("!"))),
            &mut t,
        );
        assert!(
            matches!(
                &ev[..],
                [AgentEvent::ReasoningDone { .. }, AgentEvent::TextDelta { text, .. }] if &**text == "!"
            ),
            "{ev:?}"
        );
        let ev = translate(
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("?"))),
            &mut t,
        );
        assert!(matches!(&ev[..], [AgentEvent::TextDelta { .. }]), "{ev:?}");
    }

    #[test]
    fn thought_chunks_survive_tool_call_updates() {
        let mut t = turn();
        translate(SessionUpdate::ToolCall(ToolCall::new("c1", "task")), &mut t);
        for (text, fields) in [
            (
                "a",
                ToolCallUpdateFields::new()
                    .status(ToolCallStatus::InProgress)
                    .content(vec![ToolCallContent::from("progress")]),
            ),
            ("b", ToolCallUpdateFields::new()),
            (
                "c",
                ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
            ),
        ] {
            let ev = translate(
                SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::from(text))),
                &mut t,
            );
            assert!(
                matches!(&ev[..], [AgentEvent::ReasoningDelta { text: delta, .. }] if &**delta == text)
            );
            let ev = translate(update("c1", fields), &mut t);
            if text == "c" {
                assert!(
                    matches!(&ev[..], [AgentEvent::ToolCallFinished { call_id, .. }] if call_id == "c1"),
                    "{ev:?}"
                );
                assert!(
                    t.open.is_empty(),
                    "the terminal update still finishes the call"
                );
            } else {
                assert!(ev.is_empty(), "{ev:?}");
            }
        }
        let ev = translate(
            SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::from("d"))),
            &mut t,
        );
        assert!(matches!(&ev[..], [AgentEvent::ReasoningDelta { text, .. }] if &**text == "d"));
        let ev = translate(chunk("x"), &mut t);
        assert!(
            matches!(&ev[..], [AgentEvent::ReasoningDone { .. }, AgentEvent::TextDelta { text, .. }] if &**text == "x"),
            "{ev:?}"
        );
        let ev = translate(chunk("y"), &mut t);
        assert!(matches!(&ev[..], [AgentEvent::TextDelta { .. }]), "{ev:?}");

        translate(
            SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::from("next"))),
            &mut t,
        );
        let ev = translate(SessionUpdate::ToolCall(ToolCall::new("c2", "read")), &mut t);
        assert!(
            matches!(
                &ev[..],
                [
                    AgentEvent::ReasoningDone { .. },
                    AgentEvent::ToolCallStarted { .. }
                ]
            ),
            "{ev:?}"
        );
    }

    #[test]
    fn tool_call_carries_kind_and_finishes_on_terminal_status() {
        let mut t = turn();
        let tc = ToolCall::new("c1", "Read foo.rs")
            .kind(ToolKind::Read)
            .raw_input(json!({"path": "foo.rs"}));
        let ev = translate(SessionUpdate::ToolCall(tc), &mut t);
        assert_eq!(ev.len(), 1);
        let AgentEvent::ToolCallStarted {
            call_id,
            name,
            args,
            ..
        } = &ev[0]
        else {
            panic!("{ev:?}");
        };
        assert_eq!(call_id, "c1");
        assert_eq!(name, "Read foo.rs");
        assert_eq!(*args, json!({"path": "foo.rs", "kind": "read"}));

        // In progress: nothing.
        let ev = translate(
            SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                "c1",
                ToolCallUpdateFields::new().status(ToolCallStatus::InProgress),
            )),
            &mut t,
        );
        assert!(ev.is_empty());

        let ev = translate(
            SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                "c1",
                ToolCallUpdateFields::new()
                    .status(ToolCallStatus::Completed)
                    .content(vec![ToolCallContent::from("fn main() {}")]),
            )),
            &mut t,
        );
        let [
            AgentEvent::ToolCallFinished {
                call_id,
                output,
                is_error,
                ..
            },
        ] = &ev[..]
        else {
            panic!("{ev:?}");
        };
        assert_eq!(
            (call_id.as_str(), output.as_str(), *is_error),
            ("c1", "fn main() {}", false)
        );

        let ev = translate(
            SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                "c2",
                ToolCallUpdateFields::new()
                    .status(ToolCallStatus::Failed)
                    .raw_output(json!("boom")),
            )),
            &mut t,
        );
        let [
            AgentEvent::ToolCallFinished {
                output, is_error, ..
            },
        ] = &ev[..]
        else {
            panic!("{ev:?}");
        };
        assert_eq!((output.as_str(), *is_error), ("boom", true));

        // A call reported already completed yields both events.
        let tc = ToolCall::new("c3", "ls").status(ToolCallStatus::Completed);
        let ev = translate(SessionUpdate::ToolCall(tc), &mut t);
        assert!(matches!(
            &ev[..],
            [
                AgentEvent::ToolCallStarted { .. },
                AgentEvent::ToolCallFinished {
                    is_error: false,
                    ..
                }
            ]
        ));
    }

    /// Persist `t`'s queued messages after a user row; the rows and their
    /// `history()` rendering.
    async fn stored(t: &mut Turn) -> (Vec<(i64, ChatMessage)>, Vec<HistoryEntry>) {
        let store = Store::open_memory().await.unwrap();
        let id = SessionId::new();
        store
            .create_session(id, "omp", None, None, None)
            .await
            .unwrap();
        store.append(id, &ChatMessage::user("go")).await.unwrap();
        for m in std::mem::take(&mut t.messages) {
            store.append(id, &m).await.unwrap();
        }
        let rows = store.messages(id).await.unwrap();
        let history = crate::supervisor::render(&rows, &Default::default(), &Default::default())
            .into_iter()
            .map(|(_, e)| e)
            .collect();
        (rows, history)
    }

    fn chunk(text: &str) -> SessionUpdate {
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(text)))
    }

    fn update(id: &'static str, fields: ToolCallUpdateFields) -> SessionUpdate {
        SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(id, fields))
    }

    /// 06 §3.6: text and tool calls are stored as ordinary chat messages in
    /// arrival order — text before a call flushed first, the call as an
    /// assistant `tool_use`, its result as a tool row — so `history()` pairs
    /// every card in place, and the parent still gets the whole text.
    #[tokio::test]
    async fn tool_calls_persist_in_order_with_text() {
        let mut t = turn();
        translate(chunk("A"), &mut t);
        let x = ToolCall::new("x", "Read foo.rs")
            .kind(ToolKind::Read)
            .raw_input(json!({"path": "foo.rs"}))
            .status(ToolCallStatus::InProgress);
        translate(SessionUpdate::ToolCall(x), &mut t);
        translate(
            update(
                "x",
                ToolCallUpdateFields::new().status(ToolCallStatus::InProgress),
            ),
            &mut t,
        );
        translate(
            update(
                "x",
                ToolCallUpdateFields::new()
                    .status(ToolCallStatus::Completed)
                    .content(vec![ToolCallContent::from("fn main() {}")]),
            ),
            &mut t,
        );
        translate(chunk("B"), &mut t);
        let y = ToolCall::new("y", "ls")
            .status(ToolCallStatus::Failed)
            .raw_output(json!("boom"));
        translate(SessionUpdate::ToolCall(y), &mut t);
        // A finish for a call never started is not a dangling card.
        translate(
            update(
                "ghost",
                ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
            ),
            &mut t,
        );
        // A repeated finish is not a second row.
        translate(
            update(
                "x",
                ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
            ),
            &mut t,
        );
        let result = t.result(None);
        assert_eq!(result, "AB", "the parent gets the whole text");
        t.close(&result);

        let (rows, history) = stored(&mut t).await;
        let shape: Vec<(ChatRole, String, Vec<&str>, Vec<&str>)> = rows
            .iter()
            .map(|(_, m)| {
                (
                    m.role.clone(),
                    crate::loop_::text_of(&m.content),
                    m.content
                        .tool_calls()
                        .iter()
                        .map(|c| c.call_id.as_str())
                        .collect(),
                    m.content
                        .tool_responses()
                        .iter()
                        .map(|r| r.call_id.as_str())
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            [
                (ChatRole::User, "go".into(), vec![], vec![]),
                (ChatRole::Assistant, "A".into(), vec![], vec![]),
                (ChatRole::Assistant, String::new(), vec!["x"], vec![]),
                (ChatRole::Tool, "fn main() {}".into(), vec![], vec!["x"]),
                (ChatRole::Assistant, "B".into(), vec![], vec![]),
                (ChatRole::Assistant, String::new(), vec!["y"], vec![]),
                (ChatRole::Tool, "ERROR: boom".into(), vec![], vec!["y"]),
                // Closer: the turn ends on an assistant row (invisible in history).
                (ChatRole::Assistant, String::new(), vec![], vec![]),
            ]
        );
        let call = rows[2].1.content.tool_calls()[0];
        assert_eq!(call.fn_name, "Read foo.rs");
        assert_eq!(call.fn_arguments, json!({"path": "foo.rs", "kind": "read"}));

        // (role, text or tool name, result text, is_error); "-" = no result.
        let flat: Vec<(&str, &str, &str, bool)> = history
            .iter()
            .map(|e| match e {
                HistoryEntry::User { text, .. } => ("user", text.as_str(), "-", false),
                HistoryEntry::Assistant { text, .. } => ("assistant", text.as_str(), "-", false),
                HistoryEntry::Tool {
                    name,
                    result: Some((out, is_error)),
                    ..
                } => ("tool", name.as_str(), out.as_str(), *is_error),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            flat,
            [
                ("user", "go", "-", false),
                ("assistant", "A", "-", false),
                ("tool", "Read foo.rs", "fn main() {}", false),
                ("assistant", "B", "-", false),
                ("tool", "ls", "ERROR: boom", true),
            ]
        );
    }

    /// A call the harness never finished is closed at the end of the turn
    /// with an `ERROR: not finished` result, so the card reloads with an
    /// error instead of staying pending; the stored output is capped.
    #[tokio::test]
    async fn unfinished_call_is_closed_with_an_error_at_turn_end() {
        let mut t = turn();
        translate(chunk("working"), &mut t);
        translate(SessionUpdate::ToolCall(ToolCall::new("x", "shell")), &mut t);
        let long = "z".repeat(DISPLAY_OUTPUT_CHARS + 50);
        translate(
            SessionUpdate::ToolCall(
                ToolCall::new("big", "cat")
                    .status(ToolCallStatus::Completed)
                    .raw_output(json!(long)),
            ),
            &mut t,
        );
        let result = t.result(None);
        assert_eq!(result, "working");
        t.close(&result);
        let (rows, history) = stored(&mut t).await;
        assert_eq!(rows.len(), 7, "{rows:?}");
        assert!(t.open.is_empty());

        let cards: Vec<(&str, &str, bool)> = history
            .iter()
            .filter_map(|e| match e {
                HistoryEntry::Tool {
                    name,
                    result: Some((out, is_error)),
                    ..
                } => Some((name.as_str(), out.as_str(), *is_error)),
                HistoryEntry::Tool { result: None, .. } => panic!("pending card: {e:?}"),
                _ => None,
            })
            .collect();
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].0, "cat");
        assert!(
            cards[0].1.contains("…[truncated 50 chars]"),
            "{}",
            cards[0].1
        );
        assert!(!cards[0].2);
        assert_eq!(cards[1], ("shell", NOT_FINISHED, true));

        // No text at all: the fallback is the assistant row, once.
        let mut t = turn();
        translate(
            SessionUpdate::ToolCall(
                ToolCall::new("x", "shell")
                    .status(ToolCallStatus::Completed)
                    .raw_output(json!("out")),
            ),
            &mut t,
        );
        let result = t.result(None);
        assert_eq!(result, "[no reply; last tool result]\nout");
        t.close(&result);
        let (rows, _) = stored(&mut t).await;
        assert_eq!(rows.len(), 4);
        assert_eq!(crate::loop_::text_of(&rows[3].1.content), result);
        assert_eq!(rows[3].1.role, ChatRole::Assistant);
    }

    #[test]
    fn plan_is_structured_state_not_transcript_text() {
        let mut t = turn();
        let plan = Plan::new(vec![
            PlanEntry::new("read", PlanEntryPriority::High, PlanEntryStatus::Completed),
            PlanEntry::new(
                "edit",
                PlanEntryPriority::Medium,
                PlanEntryStatus::InProgress,
            ),
            PlanEntry::new("test", PlanEntryPriority::Low, PlanEntryStatus::Pending),
        ]);
        let items = plan_items(&plan);
        assert_eq!(
            items
                .iter()
                .map(|i| (i.text.as_str(), i.status, i.reason.as_deref()))
                .collect::<Vec<_>>(),
            [
                ("read", Status::Done, None),
                ("edit", Status::InProgress, None),
                ("test", Status::Pending, None),
            ],
            "upstream order and status, nothing renamed or reordered"
        );
        // ACP owns its plan: no theuth cap, no duplicate transcript rendering.
        let long = Plan::new(
            (0..40)
                .map(|i| {
                    PlanEntry::new(
                        format!("step {i}"),
                        PlanEntryPriority::Medium,
                        PlanEntryStatus::Pending,
                    )
                })
                .collect(),
        );
        assert_eq!(plan_items(&long).len(), 40);
        assert!(translate(SessionUpdate::Plan(plan), &mut t).is_empty());
        assert!(t.text.is_empty());
    }

    /// 51 §6.3: the wrapper's own new session has a known-zero baseline
    /// (persisted at `Connected` as a zero total), so replayed and rising
    /// cumulative totals attribute exactly the high water once, under the
    /// inclusive remote scope. An unusable cost never reaches the ledger.
    #[tokio::test]
    async fn cumulative_meter_attributes_high_water_once() {
        let store = Store::open_memory().await.unwrap();
        let child = SessionId::new();
        store.ensure_owner(child, None).await.unwrap();

        assert!(meter_update("omp", "ext", 0.2, "usd", true).is_err());
        assert!(meter_update("omp", "ext", f64::NAN, "USD", true).is_err());

        let zero = meter_update("omp", "ext", 0.0, "USD", true).unwrap();
        assert!(!store.apply_meter(child, zero).await.unwrap().is_empty());
        for amount in [0.20, 0.20, 0.35] {
            let u = meter_update("omp", "ext", amount, "USD", true).unwrap();
            store.apply_meter(child, u).await.unwrap();
        }
        let cost = store.session_cost(child).await.unwrap().unwrap();
        assert_eq!(
            cost.direct.returned,
            vec![Money::from_f64(0.35, "USD").unwrap()]
        );
        assert_eq!(cost.scope, crate::cost::CostScope::OpaqueRemoteInclusive);
        assert_eq!(cost.remote_meter_gaps, 0);
    }

    /// 47 §5.3: the harness owns its plan. The stored snapshot carries the
    /// `acp` source and upstream statuses verbatim; a re-sent plan that
    /// reopens a completed step is stored as sent (no native sticky-done
    /// rule), an unchanged plan keeps its version, and an empty plan is an
    /// authoritative empty list, not a missing one.
    #[tokio::test]
    async fn stored_acp_plan_keeps_source_status_and_reopens() {
        let scratch = crate::test_dir("acp-plan");
        let dir = scratch.path().to_path_buf();
        let store = Store::open(&dir.join("sessions.sqlite"), None)
            .await
            .unwrap();
        let id = SessionId::new();
        store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        let entry = |c: &str, s| PlanEntry::new(c, PlanEntryPriority::Medium, s);

        let plan = Plan::new(vec![
            entry("read", PlanEntryStatus::Completed),
            entry("edit", PlanEntryStatus::InProgress),
        ]);
        let snap = store
            .save_todos(id, TodoSource::Acp, &plan_items(&plan))
            .await
            .unwrap();
        assert_eq!((snap.version, snap.source), (1, TodoSource::Acp));
        assert_eq!(
            snap.items.iter().map(|i| i.status).collect::<Vec<_>>(),
            [Status::Done, Status::InProgress]
        );
        assert_eq!(store.todos(id).await.unwrap(), snap);

        let same = store
            .save_todos(id, TodoSource::Acp, &plan_items(&plan))
            .await
            .unwrap();
        assert_eq!(same.version, 1, "unchanged plan is not a new version");

        let reopened = Plan::new(vec![
            entry("read", PlanEntryStatus::InProgress),
            entry("edit", PlanEntryStatus::Pending),
        ]);
        let snap = store
            .save_todos(id, TodoSource::Acp, &plan_items(&reopened))
            .await
            .unwrap();
        assert_eq!(snap.version, 2);
        assert_eq!(
            snap.items.iter().map(|i| i.status).collect::<Vec<_>>(),
            [Status::InProgress, Status::Pending],
            "upstream reopened a done step; stored as sent"
        );

        let snap = store.save_todos(id, TodoSource::Acp, &[]).await.unwrap();
        assert_eq!((snap.version, snap.source), (3, TodoSource::Acp));
        assert!(snap.items.is_empty());
        assert_eq!(store.todos(id).await.unwrap(), snap);
    }

    #[test]
    fn permission_outcome_prefers_once_and_cancels_without_decision() {
        use agent_client_protocol::v1::schema::PermissionOption;
        let opts = vec![
            PermissionOption::new("always", "Always", PermissionOptionKind::AllowAlways),
            PermissionOption::new("once", "Once", PermissionOptionKind::AllowOnce),
            PermissionOption::new("no", "No", PermissionOptionKind::RejectOnce),
        ];
        let id = |o: RequestPermissionOutcome| match o {
            RequestPermissionOutcome::Selected(s) => Some(s.option_id.0.to_string()),
            _ => None,
        };
        let allow = Some(ExternalVerdict::plain(Decision::Allow));
        let deny = Some(ExternalVerdict::plain(Decision::Deny));
        assert_eq!(id(outcome(&opts, allow)).as_deref(), Some("once"));
        assert_eq!(id(outcome(&opts, deny)).as_deref(), Some("no"));
        assert_eq!(id(outcome(&opts, None)), None);
        assert_eq!(id(outcome(&opts[..1], allow)).as_deref(), Some("always"));
        assert_eq!(id(outcome(&opts[..1], deny)), None);
    }

    /// 207 E1: a permission ask the user left to the agent is answered with
    /// the reject option (never `cancelled`, which ends the harness's turn),
    /// marked under `_meta.theuth` as left to the agent; a plain deny carries
    /// no `_meta`.
    #[test]
    fn dismissed_permission_is_reject_once_marked_left_to_agent() {
        use agent_client_protocol::v1::schema::PermissionOption;
        let opts = vec![
            PermissionOption::new("never", "Never", PermissionOptionKind::RejectAlways),
            PermissionOption::new("no", "No", PermissionOptionKind::RejectOnce),
            PermissionOption::new("once", "Once", PermissionOptionKind::AllowOnce),
        ];
        let left = ExternalVerdict {
            decision: Decision::Deny,
            dismissed: true,
        };
        let RequestPermissionOutcome::Selected(s) = outcome(&opts, Some(left)) else {
            panic!("a dismissal must select an option, not cancel the turn");
        };
        assert_eq!(s.option_id.0.as_ref(), "no");
        let meta = s.meta.expect("left-to-agent meta");
        assert_eq!(meta["theuth"]["left_to_agent"], true);
        assert_eq!(meta["theuth"]["text"], LEFT_TO_AGENT);
        let RequestPermissionOutcome::Selected(d) =
            outcome(&opts, Some(ExternalVerdict::plain(Decision::Deny)))
        else {
            panic!("deny selects reject");
        };
        assert_eq!((d.option_id.0.as_ref(), d.meta), ("no", None));
    }

    /// omp's exact refusal (message plus the `data` the transport appends,
    /// pretty-printed) is busy; so is a bare "already processing"; a
    /// transport failure or an unrelated error is not.
    #[test]
    fn busy_errors_are_recognised() {
        assert!(is_busy(OMP_BUSY));
        assert!(is_busy("Agent Is Already Processing"));
        assert!(is_busy("-32000: {\"reason\": \"session_busy\"}"));
        assert!(!is_busy("process exited: signal 9"));
        assert!(!is_busy("Internal error: prompt too long"));
    }

    /// The text `Harness::prompt` yields for omp's `session_busy` refusal.
    const OMP_BUSY: &str = "Agent is already processing. Use steer() or followUp() to queue messages, or wait for completion.: {\n  \"reason\": \"session_busy\",\n  \"hint\": \"steer|followUp|wait\"\n}";

    // ---- actor tests against an in-process fake harness ---------------

    use agent_client_protocol::schema::ProtocolVersion;
    use agent_client_protocol::v1::schema::{
        InitializeResponse, LoadSessionResponse, NewSessionResponse, PermissionOption,
        PromptResponse, RequestPermissionRequest, SessionConfigOption, SessionNotification,
        SetSessionConfigOptionResponse, StopReason,
    };
    use kameo::actor::Spawn;
    use parking_lot::Mutex;
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
    use tools::ApprovalRequested;

    /// The agent side of a [`LineDuplex`]: the test reads what the client
    /// sent (parsed) and writes raw JSON-RPC lines back.
    pub(crate) struct Fake {
        from_client: UnboundedReceiver<serde_json::Value>,
        to_client: UnboundedSender<String>,
    }

    /// Hands its one duplex to the first `dial`.
    pub(crate) struct FakeDialer(
        Mutex<
            Option<(
                UnboundedSender<serde_json::Value>,
                UnboundedReceiver<String>,
            )>,
        >,
    );

    impl std::fmt::Debug for FakeDialer {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("FakeDialer")
        }
    }

    #[async_trait::async_trait]
    impl acp::Dialer for FakeDialer {
        async fn dial(&self) -> Result<acp::LineDuplex, String> {
            let (tx, rx) = self.0.lock().take().ok_or("dialled twice")?;
            let outgoing = futures::sink::unfold(tx, |tx, line: String| async move {
                let v: serde_json::Value = serde_json::from_str(&line).expect("client sent JSON");
                let _ = tx.send(v);
                Ok::<_, std::io::Error>(tx)
            });
            let incoming = futures::stream::unfold(rx, |mut rx| async move {
                rx.recv().await.map(|s| (Ok(s), rx))
            });
            Ok(acp::LineDuplex {
                outgoing: Box::pin(outgoing),
                incoming: Box::pin(incoming),
            })
        }
    }

    impl Fake {
        pub(crate) fn new() -> (Self, Arc<FakeDialer>) {
            let (ctx, crx) = unbounded_channel();
            let (atx, arx) = unbounded_channel();
            (
                Self {
                    from_client: crx,
                    to_client: atx,
                },
                Arc::new(FakeDialer(Mutex::new(Some((ctx, arx))))),
            )
        }

        pub(crate) fn send(&self, v: serde_json::Value) {
            self.to_client.send(v.to_string()).unwrap();
        }

        /// The client's next message, within 10 s (virtual under a paused clock).
        pub(crate) async fn next(&mut self) -> serde_json::Value {
            tokio::time::timeout(Duration::from_secs(10), self.from_client.recv())
                .await
                .expect("client message")
                .expect("client connected")
        }

        pub(crate) fn respond(&self, id: &serde_json::Value, result: impl serde::Serialize) {
            self.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
        }

        /// `initialize` → `session/new` as omp answers them, announcing
        /// `options`; `agent` is the `agentInfo` to claim (06 §8.4). Checks
        /// the client capabilities theuth must and must not advertise.
        pub(crate) async fn handshake(
            &mut self,
            options: Vec<SessionConfigOption>,
            agent: Option<agent_client_protocol::v1::schema::Implementation>,
        ) {
            self.handshake_with_caps(
                options,
                agent,
                agent_client_protocol::v1::schema::PromptCapabilities::default(),
            )
            .await;
        }

        pub(crate) async fn handshake_with_caps(
            &mut self,
            options: Vec<SessionConfigOption>,
            agent: Option<agent_client_protocol::v1::schema::Implementation>,
            prompt_caps: agent_client_protocol::v1::schema::PromptCapabilities,
        ) {
            let m = self.next().await;
            assert_eq!(m["method"], "initialize", "{m}");
            let caps = &m["params"]["clientCapabilities"];
            assert_eq!(caps["_meta"]["opencode/child-session-updates"], true, "{m}");
            assert!(
                caps.get("elicitation")
                    .is_none_or(serde_json::Value::is_null),
                "{m}"
            );
            let mut init = InitializeResponse::new(ProtocolVersion::V1);
            init.agent_info = agent;
            init.agent_capabilities.prompt_capabilities = prompt_caps;
            self.respond(&m["id"], init);
            let m = self.next().await;
            assert_eq!(m["method"], "session/new", "{m}");
            let mut r =
                NewSessionResponse::new(agent_client_protocol::v1::schema::SessionId::new("s1"));
            r.config_options = Some(options);
            self.respond(&m["id"], r);
        }

        /// The next `session/set_config_option`: `(id, configId, value)`.
        pub(crate) async fn set_option(&mut self) -> (serde_json::Value, String, String) {
            let m = self.next().await;
            assert_eq!(m["method"], "session/set_config_option", "{m}");
            let p = &m["params"];
            (
                m["id"].clone(),
                p["configId"].as_str().unwrap().to_owned(),
                p["value"].as_str().unwrap().to_owned(),
            )
        }

        /// The next `session/prompt`: `(id, text)`.
        pub(crate) async fn prompt(&mut self) -> (serde_json::Value, String) {
            let (id, blocks) = self.prompt_blocks().await;
            let text = blocks[0]["text"].as_str().unwrap().to_owned();
            (id, text)
        }

        /// The next `session/prompt`: `(id, prompt content blocks)`.
        pub(crate) async fn prompt_blocks(
            &mut self,
        ) -> (serde_json::Value, Vec<serde_json::Value>) {
            let m = self.next().await;
            assert_eq!(m["method"], "session/prompt", "{m}");
            let blocks = m["params"]["prompt"].as_array().unwrap().clone();
            (m["id"].clone(), blocks)
        }

        /// omp 18.2.9's refusal of a prompt while its loop runs.
        fn busy(&self, id: &serde_json::Value) {
            self.send(json!({"jsonrpc": "2.0", "id": id, "error": {
                "code": -32000,
                "message": "Agent is already processing. Use steer() or followUp() to queue messages, or wait for completion.",
                "data": {"reason": "session_busy", "hint": "steer|followUp|wait"},
            }}));
        }

        pub(crate) fn end_turn(&self, id: &serde_json::Value) {
            self.respond(id, PromptResponse::new(StopReason::EndTurn));
        }

        fn update(&self, u: SessionUpdate) {
            self.send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": SessionNotification::new(agent_client_protocol::v1::schema::SessionId::new("s1"), u),
            }));
        }

        fn permission(&self, id: &str, tool_call: ToolCallUpdate, options: Vec<PermissionOption>) {
            self.send(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/request_permission",
                "params": RequestPermissionRequest::new(agent_client_protocol::v1::schema::SessionId::new("s1"), tool_call, options),
            }));
        }
    }

    /// Every `AgentEvent` / `ApprovalRequested` published on the runtime, in order.
    #[derive(kameo::Actor)]
    struct Sink {
        events: UnboundedSender<AgentEvent>,
        approvals: UnboundedSender<ApprovalRequested>,
    }

    impl Message<AgentEvent> for Sink {
        type Reply = ();
        async fn handle(&mut self, e: AgentEvent, _: &mut Context<Self, ()>) {
            let _ = self.events.send(e);
        }
    }

    impl Message<ApprovalRequested> for Sink {
        type Reply = ();
        async fn handle(&mut self, e: ApprovalRequested, _: &mut Context<Self, ()>) {
            let _ = self.approvals.send(e);
        }
    }

    const FAST_RETRY: [Duration; 4] = [
        Duration::from_millis(50),
        Duration::from_millis(100),
        Duration::from_millis(200),
        Duration::from_millis(300),
    ];
    const FAST_QUIET: Duration = Duration::from_millis(300);

    pub(crate) use crate::TestDir;

    /// One spawned `AcpChild` on a fresh runtime and store, connected to a
    /// [`Fake`] whose handshake is done.
    struct Rig {
        actor: ActorRef<AcpChild>,
        fake: Fake,
        store: Store,
        session: SessionId,
        rt: Runtime,
        events: UnboundedReceiver<AgentEvent>,
        approvals: UnboundedReceiver<ApprovalRequested>,
        /// The runtime's data dir; deleted with the rig.
        _dir: TestDir,
    }

    impl Rig {
        async fn new(deadline: Duration) -> Self {
            Self::with_options(deadline, Vec::new()).await
        }

        /// A rig whose `session/new` announces `options` (75 §8).
        async fn with_options(deadline: Duration, options: Vec<SessionConfigOption>) -> Self {
            Self::with_agent(deadline, options, None).await
        }

        /// A rig whose harness claims `agent` in `initialize.agentInfo` (06 §8.4).
        async fn with_agent(
            deadline: Duration,
            options: Vec<SessionConfigOption>,
            agent: Option<agent_client_protocol::v1::schema::Implementation>,
        ) -> Self {
            Self::build(deadline, options, agent, |_| {}, true).await
        }

        /// A rig with `tune` applied to the child before it spawns (R2
        /// knobs); `handshake: false` leaves the harness silent.
        async fn tuned(
            deadline: Duration,
            tune: impl FnOnce(&mut AcpChild),
            handshake: bool,
        ) -> Self {
            Self::build(deadline, Vec::new(), None, tune, handshake).await
        }

        async fn build(
            deadline: Duration,
            options: Vec<SessionConfigOption>,
            agent: Option<agent_client_protocol::v1::schema::Implementation>,
            tune: impl FnOnce(&mut AcpChild),
            handshake: bool,
        ) -> Self {
            let scratch = crate::test_dir("acp-rig");
            let dir = scratch.path().to_path_buf();
            let rt = Runtime::new(figment::Figment::new(), dir.clone());
            let (etx, events) = unbounded_channel();
            let (atx, approvals) = unbounded_channel();
            let sink = Sink::spawn_with_mailbox(
                Sink {
                    events: etx,
                    approvals: atx,
                },
                runtime::subscriber_mailbox(),
            );
            rt.subscribe::<Sink, AgentEvent>(&sink).await;
            rt.subscribe::<Sink, ApprovalRequested>(&sink).await;
            let store = Store::open_memory().await.unwrap();
            let session = SessionId::new();
            store
                .create_session(session, "omp", None, None, None)
                .await
                .unwrap();
            let (mut fake, dialer) = Fake::new();
            let mut child = AcpChild::new(
                session,
                "omp".into(),
                Transport::Dial(dialer),
                dir,
                None,
                None,
                None,
                None,
                None,
                deadline,
                store.clone(),
                rt.clone(),
                Default::default(),
                Vec::new(),
            );
            // The fake stands in for a child process, not a dialled node.
            child.remote = false;
            // Real time, scaled: 5/10/20/30 s → 50/100/200/300 ms, 120 s → 300 ms.
            child.retry = FAST_RETRY;
            child.quiet = FAST_QUIET;
            tune(&mut child);
            let actor = AcpChild::spawn(child);
            if handshake {
                fake.handshake(options, agent).await;
            }
            Self {
                actor,
                fake,
                store,
                session,
                rt,
                events,
                approvals,
                _dir: scratch,
            }
        }

        async fn input(&self, text: &str) {
            self.actor
                .tell(UserInput {
                    channel: None,
                    id: None,
                    text: text.into(),
                    files: Vec::new(),
                    ticket: None,
                    scope: None,
                    defer: false,
                    origin: None,
                })
                .await
                .unwrap();
        }

        /// The next `HarnessModelChanged` (the connect-time one proves the
        /// actor holds its harness); other events on the way are dropped.
        async fn model_changed(&mut self) -> String {
            loop {
                let e = tokio::time::timeout(Duration::from_secs(10), self.events.recv())
                    .await
                    .expect("an event")
                    .expect("bus alive");
                if let AgentEvent::HarnessModelChanged { model, .. } = e {
                    return model;
                }
            }
        }

        /// Events up to and including the next `TurnFinished`.
        async fn until_finished(&mut self) -> Vec<AgentEvent> {
            let mut out = Vec::new();
            loop {
                let e = tokio::time::timeout(Duration::from_secs(600), self.events.recv())
                    .await
                    .expect("an event")
                    .expect("bus alive");
                let done = matches!(e, AgentEvent::TurnFinished { .. });
                out.push(e);
                if done {
                    return out;
                }
            }
        }

        /// `(role, text)` of every stored row.
        async fn rows(&self) -> Vec<(ChatRole, String)> {
            self.store
                .messages(self.session)
                .await
                .unwrap()
                .into_iter()
                .map(|(_, m)| (m.role, crate::loop_::text_of(&m.content)))
                .collect()
        }
    }

    fn stop_reasons(events: &[AgentEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::TurnFinished { stop_reason, .. } => Some(stop_reason.as_str()),
                _ => None,
            })
            .collect()
    }

    fn errors(events: &[AgentEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Error { message, .. } => Some(message.as_str()),
                _ => None,
            })
            .collect()
    }

    /// 75 §10: a child idle after a cancelled turn — the harness may still be
    /// working (06 §8.3) — is stopped by [`Shutdown`], which closes its
    /// connection; a second actor for the same row opens the stored ACP
    /// session with `session/load` and the next prompt goes to the new
    /// process, without a "starting fresh" note.
    #[tokio::test]
    async fn shutdown_then_resume_loads_stored_session() {
        let mut rig = Rig::new(Duration::from_secs(60)).await;
        rig.input("task").await;
        let (id, _) = rig.fake.prompt().await;
        rig.actor
            .tell(CancelTurn {
                keep: None,
                drain_queue: false,
                hold_queue: false,
            })
            .await
            .unwrap();
        let m = rig.fake.next().await;
        assert_eq!(m["method"], "session/cancel", "{m}");
        rig.fake
            .respond(&id, PromptResponse::new(StopReason::Cancelled));
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["cancelled"], "{events:?}");
        assert_eq!(
            rig.store.acp_session(rig.session).await.unwrap().as_deref(),
            Some("s1")
        );
        assert!(rig.actor.is_alive(), "idle after cancel, process kept");

        rig.actor.tell(Shutdown).await.unwrap();
        rig.actor.wait_for_shutdown().await;
        assert!(
            tokio::time::timeout(Duration::from_secs(10), rig.fake.from_client.recv())
                .await
                .expect("connection closes")
                .is_none(),
            "the old harness connection is gone"
        );

        let (mut fake, dialer) = Fake::new();
        let mut child = AcpChild::new(
            rig.session,
            "omp".into(),
            Transport::Dial(dialer),
            rig.rt.data_dir.clone(),
            Some("s1".into()),
            None,
            None,
            None,
            None,
            Duration::from_secs(60),
            rig.store.clone(),
            rig.rt.clone(),
            Default::default(),
            Vec::new(),
        );
        child.remote = false;
        let actor = AcpChild::spawn(child);
        // What the supervisor tells a resumed child whose turn was cancelled.
        actor.tell(Note(CANCELLED_NOTE.to_owned())).await.unwrap();
        let m = fake.next().await;
        assert_eq!(m["method"], "initialize", "{m}");
        let mut init = InitializeResponse::new(ProtocolVersion::V1);
        init.agent_capabilities.load_session = true;
        fake.respond(&m["id"], init);
        let m = fake.next().await;
        assert_eq!(m["method"], "session/load", "{m}");
        assert_eq!(m["params"]["sessionId"], "s1", "{m}");
        fake.respond(&m["id"], LoadSessionResponse::new());

        actor
            .tell(UserInput {
                channel: None,
                id: None,
                text: "again".into(),
                files: Vec::new(),
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();
        let (id, text) = fake.prompt().await;
        assert_eq!(
            text,
            format!("<runtime>{CANCELLED_NOTE}</runtime>\nagain"),
            "the note precedes the next prompt on the wire"
        );
        fake.end_turn(&id);
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["end_turn"], "{events:?}");
        assert!(
            errors(&events).is_empty(),
            "no 'starting fresh' note: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::TurnStarted { text, .. } if text == "again")),
            "the persisted turn text is the input alone: {events:?}"
        );
        // The note is spent: the following prompt is bare.
        actor
            .tell(UserInput {
                channel: None,
                id: None,
                text: "more".into(),
                files: Vec::new(),
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();
        let (id, text) = fake.prompt().await;
        assert_eq!(text, "more");
        fake.end_turn(&id);
        assert_eq!(stop_reasons(&rig.until_finished().await), ["end_turn"]);
    }

    /// 109 §7.3: a second actor for `session` on `rig`'s store and runtime,
    /// told [`Respawn`] before its handshake (the boot trigger's order).
    async fn respawned(
        rig: &Rig,
        session: SessionId,
        resume: Option<&str>,
        transport: Transport,
    ) -> ActorRef<AcpChild> {
        let mut child = AcpChild::new(
            session,
            "omp".into(),
            transport,
            rig.rt.data_dir.clone(),
            resume.map(str::to_owned),
            None,
            None,
            None,
            None,
            Duration::from_secs(60),
            rig.store.clone(),
            rig.rt.clone(),
            Default::default(),
            Vec::new(),
        );
        child.remote = false;
        let actor = AcpChild::spawn(child);
        actor.tell(Respawn(4000)).await.unwrap();
        actor
    }

    /// `initialize` advertising `loadSession`, then the `session/load` request.
    async fn load_request(fake: &mut Fake) -> serde_json::Value {
        let m = fake.next().await;
        assert_eq!(m["method"], "initialize", "{m}");
        let mut init = InitializeResponse::new(ProtocolVersion::V1);
        init.agent_capabilities.load_session = true;
        fake.respond(&m["id"], init);
        let m = fake.next().await;
        assert_eq!(m["method"], "session/load", "{m}");
        assert_eq!(m["params"]["sessionId"], "s1", "{m}");
        m
    }

    fn turn_texts(events: &[AgentEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::TurnStarted { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// 109 §7.3, `acp_session` present × load ok: the respawned child's
    /// first prompt is the restored note — no delta, no "starting fresh"
    /// error — persisted as the turn's user text, and its result closes
    /// the turn through the ordinary path.
    #[tokio::test]
    async fn respawn_after_successful_load_prompts_restored_note() {
        let mut rig = Rig::new(Duration::from_secs(60)).await;
        rig.actor.tell(Shutdown).await.unwrap();
        rig.actor.wait_for_shutdown().await;
        let (mut fake, dialer) = Fake::new();
        let actor = respawned(&rig, rig.session, Some("s1"), Transport::Dial(dialer)).await;
        let m = load_request(&mut fake).await;
        fake.respond(&m["id"], LoadSessionResponse::new());
        let (id, text) = fake.prompt().await;
        assert!(text.starts_with("<resume_handoff>\n"), "{text}");
        assert!(text.contains("has been restored"), "{text}");
        assert!(!text.contains("could not be restored"), "{text}");
        assert!(!text.contains("session_read"), "no delta: {text}");
        fake.update(chunk("done"));
        fake.end_turn(&id);
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["end_turn"], "{events:?}");
        assert!(errors(&events).is_empty(), "{events:?}");
        assert_eq!(turn_texts(&events), [text.as_str()], "{events:?}");
        let rows = rig.rows().await;
        assert_eq!(
            rows,
            [
                (ChatRole::User, text.clone()),
                (ChatRole::Assistant, "done".into())
            ]
        );
        assert!(actor.is_alive(), "idle after its turn, like any child");
    }

    /// 109 §7.3, `acp_session` present × load fails: the harness falls back
    /// to `session/new`, the existing "not restored" error is published, and
    /// the first prompt is the delta handoff — the child's last report, the
    /// `session_read` pointer, no git sections (the cwd is no repo).
    #[tokio::test]
    async fn respawn_after_failed_load_prompts_delta_handoff() {
        let mut rig = Rig::new(Duration::from_secs(60)).await;
        rig.input("task").await;
        let (id, _) = rig.fake.prompt().await;
        rig.fake.update(chunk("Edited foo.rs so far"));
        rig.fake.end_turn(&id);
        assert_eq!(stop_reasons(&rig.until_finished().await), ["end_turn"]);
        rig.actor.tell(Shutdown).await.unwrap();
        rig.actor.wait_for_shutdown().await;

        let (mut fake, dialer) = Fake::new();
        let actor = respawned(&rig, rig.session, Some("s1"), Transport::Dial(dialer)).await;
        let m = load_request(&mut fake).await;
        fake.send(json!({"jsonrpc": "2.0", "id": m["id"], "error": {
            "code": -32603, "message": "session not found",
        }}));
        let m = fake.next().await;
        assert_eq!(m["method"], "session/new", "falls back: {m}");
        fake.respond(
            &m["id"],
            NewSessionResponse::new(agent_client_protocol::v1::schema::SessionId::new("s2")),
        );
        let (id, text) = fake.prompt().await;
        assert!(text.starts_with("<resume_handoff>\n"), "{text}");
        assert!(text.contains("could not be restored"), "{text}");
        assert!(text.contains("Keep the uncommitted diff"), "{text}");
        assert!(
            text.contains("What you had reported last: \"Edited foo.rs so far\""),
            "{text}"
        );
        assert!(
            text.contains(&format!("session_read(\"{}\")", rig.session)),
            "{text}"
        );
        assert!(!text.contains("Uncommitted work"), "no repo in cwd: {text}");
        assert!(text.len() <= 16_000, "{}", text.len());
        fake.end_turn(&id);
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["end_turn"], "{events:?}");
        assert_eq!(
            errors(&events),
            ["omp: previous harness session not restored; starting fresh"],
            "{events:?}"
        );
        assert_eq!(turn_texts(&events), [text.as_str()], "{events:?}");
        assert_eq!(
            rig.store.acp_session(rig.session).await.unwrap().as_deref(),
            Some("s2")
        );
        assert!(actor.is_alive());
    }

    /// 109 §7.3, `acp_session` absent: nothing to load, so the fresh child
    /// gets the handoff without any "not restored" error.
    #[tokio::test]
    async fn respawn_without_stored_session_prompts_delta_handoff() {
        let mut rig = Rig::new(Duration::from_secs(60)).await;
        let session = SessionId::new();
        rig.store
            .create_session(session, "omp", None, None, None)
            .await
            .unwrap();
        let (mut fake, dialer) = Fake::new();
        let actor = respawned(&rig, session, None, Transport::Dial(dialer)).await;
        fake.handshake(Vec::new(), None).await;
        let (id, text) = fake.prompt().await;
        assert!(text.contains("could not be restored"), "{text}");
        assert!(
            !text.contains("What you had reported"),
            "no transcript: {text}"
        );
        fake.end_turn(&id);
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["end_turn"], "{events:?}");
        assert!(errors(&events).is_empty(), "{events:?}");
        assert!(actor.is_alive());
    }

    #[derive(Debug)]
    struct Refuse;

    #[async_trait::async_trait]
    impl acp::Dialer for Refuse {
        async fn dial(&self) -> Result<acp::LineDuplex, String> {
            Err("harness binary missing".to_owned())
        }
    }

    /// 109 §7.3: a respawn whose harness cannot be connected still runs one
    /// turn — the connect error as its result — so the parent's wait is
    /// answered instead of hanging; the actor then stops.
    #[tokio::test]
    async fn respawn_connect_failure_is_the_turns_error() {
        let mut rig = Rig::new(Duration::from_secs(60)).await;
        rig.actor.tell(Shutdown).await.unwrap();
        rig.actor.wait_for_shutdown().await;
        let actor = respawned(
            &rig,
            rig.session,
            Some("s1"),
            Transport::Dial(Arc::new(Refuse)),
        )
        .await;
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["error"], "{events:?}");
        assert_eq!(turn_texts(&events), [RESPAWN_FAILED_INPUT], "{events:?}");
        assert!(
            errors(&events)
                .iter()
                .any(|e| e.contains("harness binary missing")),
            "{events:?}"
        );
        actor.wait_for_shutdown().await;
        let rows = rig.rows().await;
        assert_eq!(rows[0], (ChatRole::User, RESPAWN_FAILED_INPUT.into()));
        assert!(
            rows[1].1.contains("harness binary missing"),
            "the error is the assistant row: {rows:?}"
        );
    }

    /// 06 §8.3: a `session_busy` refusal keeps the turn open — no
    /// `TurnFinished`, a visible retry note, the session still running —
    /// and the same text is prompted again after the first backoff step;
    /// the accepted attempt runs a normal turn.
    #[tokio::test]
    async fn busy_prompt_is_retried_until_accepted() {
        let mut rig = Rig::new(Duration::from_secs(3600)).await;
        rig.input("go").await;
        let (id, text) = rig.fake.prompt().await;
        assert_eq!(text, "go");
        let refused_at = Instant::now();
        rig.fake.busy(&id);

        let (id, text) = rig.fake.prompt().await;
        assert_eq!(text, "go", "the same input is prompted again");
        assert!(refused_at.elapsed() >= FAST_RETRY[0]);
        assert!(
            rig.actor.ask(IsRunning).await.unwrap(),
            "busy while waiting"
        );
        rig.fake.update(chunk("ok"));
        rig.fake.end_turn(&id);

        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["end_turn"], "{events:?}");
        let notes = errors(&events);
        assert_eq!(notes.len(), 1, "{events:?}");
        assert!(
            notes[0].contains("still busy") && notes[0].contains("retrying in"),
            "{}",
            notes[0]
        );
        let started = events
            .iter()
            .filter(|e| matches!(e, AgentEvent::TurnStarted { .. }))
            .count();
        assert_eq!(started, 1, "one turn, not one per attempt");
        assert_eq!(
            rig.rows().await,
            [
                (ChatRole::User, "go".into()),
                (ChatRole::Assistant, "ok".into())
            ]
        );
    }

    /// 06 §8.3: attempts at 0, 5, 15, 35 and 65 s (scaled ×0.01 here); the
    /// refusal at 65 s is past a 40 s deadline and becomes the turn's
    /// error, verbatim.
    #[tokio::test]
    async fn busy_retries_stop_at_the_deadline() {
        let mut rig = Rig::new(Duration::from_millis(500)).await;
        let t0 = Instant::now();
        rig.input("go").await;
        let mut at = Vec::new();
        let mut events = Vec::new();
        loop {
            tokio::select! {
                m = rig.fake.next() => {
                    assert_eq!(m["method"], "session/prompt", "{m}");
                    at.push(t0.elapsed());
                    rig.fake.busy(&m["id"]);
                }
                e = rig.events.recv() => {
                    let e = e.unwrap();
                    let done = matches!(e, AgentEvent::TurnFinished { .. });
                    events.push(e);
                    if done {
                        break;
                    }
                }
            }
        }
        assert_eq!(at.len(), 5, "{at:?}");
        assert!(
            at[3] < Duration::from_millis(500) && at[4] >= Duration::from_millis(500),
            "{at:?}"
        );
        assert_eq!(stop_reasons(&events), ["error"], "{events:?}");
        let notes = errors(&events);
        assert_eq!(
            notes.len(),
            5,
            "four retry notes, then the error: {notes:?}"
        );
        assert_eq!(notes[4], OMP_BUSY);
        let rows = rig.rows().await;
        assert_eq!(rows[0], (ChatRole::User, "go".into()));
        assert_eq!(rows[1], (ChatRole::Assistant, OMP_BUSY.into()));
    }

    /// R2.1: a harness that never answers `initialize` is a failed connect
    /// after `connect_timeout`: the queued input ends as an `error` turn
    /// naming the timeout and the actor stops.
    #[tokio::test]
    async fn silent_harness_times_out_on_connect() {
        let mut rig = Rig::tuned(
            Duration::from_secs(60),
            |c| c.connect_timeout = Duration::from_millis(300),
            false,
        )
        .await;
        rig.input("go").await;
        // `initialize` arrives and is never answered.
        let m = rig.fake.next().await;
        assert_eq!(m["method"], "initialize", "{m}");
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["error"], "{events:?}");
        assert!(
            errors(&events)
                .iter()
                .any(|e| e.contains("did not connect within 0s")),
            "{events:?}"
        );
        rig.actor.wait_for_shutdown().await;
    }

    /// 06 §8.3: updates after the prompt returned open a continuation turn
    /// on a fresh turn id, its cards and text are persisted like a prompted
    /// turn's, the session counts as running, and it closes after the quiet
    /// period as `harness_continued`.
    #[tokio::test]
    async fn updates_after_the_turn_open_a_continuation_turn() {
        let mut rig = Rig::new(Duration::from_secs(3600)).await;
        rig.input("go").await;
        let (id, _) = rig.fake.prompt().await;
        rig.fake.update(chunk("done"));
        rig.fake.end_turn(&id);
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["end_turn"]);
        let AgentEvent::TurnFinished { turn: first, .. } = events.last().unwrap() else {
            unreachable!()
        };
        assert!(!rig.actor.ask(IsRunning).await.unwrap());

        // omp keeps working: a tool call, its result, some text.
        rig.fake.update(SessionUpdate::ToolCall(
            ToolCall::new("c1", "git commit")
                .kind(ToolKind::Execute)
                .status(ToolCallStatus::InProgress),
        ));
        rig.fake.update(update(
            "c1",
            ToolCallUpdateFields::new()
                .status(ToolCallStatus::Completed)
                .content(vec![ToolCallContent::from("[main abc] fix")]),
        ));
        rig.fake.update(chunk("committed"));
        let quiet_from = Instant::now();
        let events = rig.until_finished().await;
        assert!(
            quiet_from.elapsed() >= FAST_QUIET,
            "closed only after the quiet period"
        );
        let kinds: Vec<String> = events
            .iter()
            .map(|e| match e {
                AgentEvent::TurnStarted { turn, text, .. } => {
                    assert_ne!(turn, first, "a fresh turn id");
                    assert_eq!(text, CONTINUED_NOTE);
                    "started".into()
                }
                AgentEvent::ToolCallStarted { call_id, name, .. } => {
                    format!("call {call_id} {name}")
                }
                AgentEvent::ToolCallFinished {
                    call_id, output, ..
                } => format!("done {call_id} {output}"),
                AgentEvent::TextDelta { text, .. } => format!("text {text}"),
                AgentEvent::TurnFinished {
                    turn, stop_reason, ..
                } => {
                    assert_ne!(turn, first);
                    format!("finished {stop_reason}")
                }
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "started",
                "call c1 git commit",
                "done c1 [main abc] fix",
                "text committed",
                "finished harness_continued",
            ]
        );
        assert!(!rig.actor.ask(IsRunning).await.unwrap());

        let rows = rig.store.messages(rig.session).await.unwrap();
        let history: Vec<(String, String)> =
            crate::supervisor::render(&rows, &Default::default(), &Default::default())
                .into_iter()
                .map(|(_, e)| match e {
                    HistoryEntry::User { text, .. } => ("user".into(), text),
                    HistoryEntry::Assistant { text, .. } => ("assistant".into(), text),
                    HistoryEntry::Tool {
                        name,
                        result: Some((out, false)),
                        ..
                    } => (name, out),
                    other => panic!("{other:?}"),
                })
                .collect();
        assert_eq!(
            history,
            [
                ("user".into(), "go".into()),
                ("assistant".into(), "done".into()),
                ("git commit".into(), "[main abc] fix".into()),
                ("assistant".into(), "committed".into()),
            ],
            "load_session keeps the continuation's card and text"
        );
    }

    /// 75 §3/§5: the manifest and usage arrive with no turn open and are
    /// applied — persisted, then published once per distinct value — instead
    /// of dropped as replay. `size` rides on `ContextUsed` and the row; a
    /// turnless update after a turn is attributed to that turn.
    #[tokio::test]
    async fn manifest_and_usage_apply_without_a_turn() {
        use agent_client_protocol::v1::schema::{
            AvailableCommand, AvailableCommandInput, AvailableCommandsUpdate,
            UnstructuredCommandInput,
        };
        let mut rig = Rig::new(Duration::from_secs(3600)).await;
        let manifest = || {
            SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(vec![
                AvailableCommand::new("skill:ponytail", "Lazy senior developer"),
                AvailableCommand::new("/ponytail", "Set the level").input(
                    AvailableCommandInput::Unstructured(UnstructuredCommandInput::new("lite|full")),
                ),
            ]))
        };
        rig.fake.update(manifest());
        rig.fake.update(manifest());
        rig.fake
            .update(SessionUpdate::UsageUpdate(UsageUpdate::new(1_000, 200_000)));
        // The three ride the transport; the prompt is a direct tell. Wait for
        // the size to land so the updates are provably turnless.
        let landed = async {
            loop {
                let row = rig.store.session(rig.session).await.unwrap().unwrap();
                if row.context_size == Some(200_000) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), landed)
            .await
            .expect("usage persisted");
        rig.input("go").await;
        let (id, _) = rig.fake.prompt().await;
        rig.fake.update(SessionUpdate::UsageUpdate(
            UsageUpdate::new(5_000, 200_000).cost(Cost::new(0.25, "USD")),
        ));
        rig.fake.end_turn(&id);
        let events = rig.until_finished().await;

        let manifests: Vec<&Vec<HarnessCommand>> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::HarnessCommandsChanged { commands, .. } => Some(commands),
                _ => None,
            })
            .collect();
        assert_eq!(manifests.len(), 1, "published once for two identical sends");
        assert_eq!(
            manifests[0]
                .iter()
                .map(|c| (c.name.as_str(), c.hint.as_deref()))
                .collect::<Vec<_>>(),
            [("skill:ponytail", None), ("/ponytail", Some("lite|full"))]
        );
        assert_eq!(
            rig.store.harness_commands(rig.session).await.unwrap(),
            *manifests[0]
        );
        let used: Vec<(u32, Option<u32>)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ContextUsed { context, size, .. } => Some((*context, *size)),
                _ => None,
            })
            .collect();
        // The pre-turn update had no turn to publish on; the in-turn one did.
        assert_eq!(used, [(5_000, Some(200_000))]);
        let AgentEvent::TurnFinished { turn, context, .. } = events.last().unwrap() else {
            unreachable!()
        };
        assert_eq!(*context, 5_000);
        let row = rig.store.session(rig.session).await.unwrap().unwrap();
        assert_eq!(row.context_size, Some(200_000));
        let cost = rig.store.session_cost(rig.session).await.unwrap().unwrap();
        assert_eq!(
            cost.direct.returned,
            vec![Money::from_f64(0.25, "USD").unwrap()]
        );

        // omp's `agent_end` usage can land after the prompt response: no
        // turn open, still applied, attributed to the turn just closed.
        rig.fake
            .update(SessionUpdate::UsageUpdate(UsageUpdate::new(6_000, 200_000)));
        let e = tokio::time::timeout(Duration::from_secs(10), rig.events.recv())
            .await
            .unwrap()
            .unwrap();
        match e {
            AgentEvent::ContextUsed {
                turn: t,
                context,
                size,
                ..
            } => assert_eq!((t, context, size), (*turn, 6_000, Some(200_000))),
            other => panic!("{other:?}"),
        }
        assert!(
            !rig.actor.ask(IsRunning).await.unwrap(),
            "no continuation turn"
        );
    }

    /// 75 §7: a `session/prompt` response with `usage` lands as this turn's
    /// `TurnFinished.usage` and as one `remote_turns` row under the harness
    /// model (cache split kept); a response without `usage` writes no row
    /// and reports zero usage.
    #[tokio::test]
    async fn prompt_response_usage_is_the_turn_usage_and_a_ledger_row() {
        let mut rig = Rig::new(Duration::from_secs(3600)).await;
        // The harness announces its model; the row carries it.
        rig.fake.update(
            serde_json::from_value(json!({
                "sessionUpdate": "config_option_update",
                "configOptions": [{"id": "model", "name": "Model", "category": "model", "type": "select",
                    "currentValue": "a/one", "options": [{"value": "a/one", "name": "One"}]}],
            }))
            .unwrap(),
        );
        loop {
            let e = tokio::time::timeout(Duration::from_secs(10), rig.events.recv())
                .await
                .expect("model announced")
                .unwrap();
            if matches!(e, AgentEvent::HarnessModelChanged { .. }) {
                break;
            }
        }
        rig.input("go").await;
        let (id, _) = rig.fake.prompt().await;
        rig.fake.respond(
            &id,
            PromptResponse::new(StopReason::EndTurn).usage(
                AcpUsage::new(1500, 1200, 300)
                    .thought_tokens(50)
                    .cached_read_tokens(1000)
                    .cached_write_tokens(100),
            ),
        );
        let events = rig.until_finished().await;
        let AgentEvent::TurnFinished { usage, .. } = events.last().unwrap() else {
            unreachable!()
        };
        assert_eq!(
            (usage.prompt, usage.completion, usage.cached),
            (2300, 350, 1000),
            "input + cache → prompt, output + thought → completion, cachedRead → cached"
        );
        let cost = rig.store.session_cost(rig.session).await.unwrap().unwrap();
        assert_eq!(
            cost.remote_tokens
                .iter()
                .map(|r| (r.harness.as_str(), r.model.as_deref(), r.turns))
                .collect::<Vec<_>>(),
            [("omp", Some("a/one"), 1)]
        );
        assert_eq!(
            cost.direct.tokens,
            TokenTotals {
                input: 2300,
                output: 350,
                cache_read: 1000,
                cache_write: 100,
                unknown_calls: 0
            }
        );

        // No usage on the wire: zero usage, no row.
        rig.input("again").await;
        let (id, _) = rig.fake.prompt().await;
        rig.fake.end_turn(&id);
        let events = rig.until_finished().await;
        let AgentEvent::TurnFinished { usage, .. } = events.last().unwrap() else {
            unreachable!()
        };
        assert_eq!((usage.prompt, usage.completion, usage.cached), (0, 0, 0));
        let cost = rig.store.session_cost(rig.session).await.unwrap().unwrap();
        assert_eq!(cost.remote_tokens[0].turns, 1);
    }

    /// 06 §8.4: the recorded 2.0.22 and 1.18.30 `PromptResponse.usage`
    /// land as the turn's tokens either way; only the 1.x row is flagged a
    /// lower bound (its figure is the last request's), decided from
    /// `initialize.agentInfo`. No `usage_update` at all leaves the context
    /// gauge at zero with no size and the ledger row intact.
    #[tokio::test]
    async fn opencode_usage_is_flagged_lower_bound_by_version() {
        use agent_client_protocol::v1::schema::Implementation;
        let fixture = |version: &str| -> PromptResponse {
            let path = format!(
                "{}/../acp/fixtures/opencode-{version}/prompt.result.json",
                env!("CARGO_MANIFEST_DIR")
            );
            serde_json::from_str(&std::fs::read_to_string(&path).expect(&path)).unwrap()
        };
        for (version, lower, expect) in [
            ("2.0.22", false, (22273, 527, 18839)),
            ("1.18.30", true, (38635, 44, 38501)),
        ] {
            let mut rig = Rig::with_agent(
                Duration::from_secs(3600),
                Vec::new(),
                Some(Implementation::new("OpenCode", version)),
            )
            .await;
            rig.input("go").await;
            let (id, _) = rig.fake.prompt().await;
            rig.fake.respond(&id, fixture(version));
            let events = rig.until_finished().await;
            let AgentEvent::TurnFinished { usage, context, .. } = events.last().unwrap() else {
                unreachable!()
            };
            assert_eq!(
                (usage.prompt, usage.completion, usage.cached),
                expect,
                "{version}"
            );
            assert_eq!(*context, 0, "{version}: no usage_update");
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, AgentEvent::ContextUsed { .. }))
            );
            let cost = rig.store.session_cost(rig.session).await.unwrap().unwrap();
            let r = &cost.remote_tokens[0];
            assert_eq!((r.turns, r.lower_bound), (1, lower), "{version}");
            assert_eq!(r.tokens.input, u64::from(expect.0));
            let row = rig.store.session(rig.session).await.unwrap().unwrap();
            assert_eq!(row.context_size, None, "{version}");
        }
    }

    /// 06 §8.4: a sub-agent's call forwarded by opencode 2 keeps its
    /// `<child>:<id>` id through the card events and the stored rows, and
    /// pairs with its result like any other call.
    #[tokio::test]
    async fn child_session_call_ids_with_a_colon_persist_and_pair() {
        let mut t = turn();
        let id = "ses_f00417af0ffewZH4KxaHpEZ653:toolu_0179KkBvErCkm8J5u2hVjtLG";
        let ev = translate(
            SessionUpdate::ToolCall(
                ToolCall::new(id, "Create hello.txt file: write").kind(ToolKind::Edit),
            ),
            &mut t,
        );
        assert!(matches!(&ev[..], [AgentEvent::ToolCallStarted { call_id, .. }] if call_id == id));
        let ev = translate(
            update(
                id,
                ToolCallUpdateFields::new()
                    .status(ToolCallStatus::Completed)
                    .content(vec![ToolCallContent::from("Wrote hello.txt")]),
            ),
            &mut t,
        );
        assert!(
            matches!(&ev[..], [AgentEvent::ToolCallFinished { call_id, output, .. }] if call_id == id && output == "Wrote hello.txt")
        );
        assert!(t.open.is_empty(), "the colon id matched its start");
        let (rows, history) = stored(&mut t).await;
        assert_eq!(rows[1].1.content.tool_calls()[0].call_id, id);
        assert_eq!(rows[2].1.content.tool_responses()[0].call_id, id);
        assert!(matches!(
            &history[1],
            HistoryEntry::Tool { call_id, result: Some((out, false)), .. }
                if call_id == id && out == "Wrote hello.txt"
        ));
    }

    /// 06 §8.3: a `session/request_permission` with no turn open is asked
    /// through the approval actor (destructive → ask) and the human's
    /// answer reaches the harness as `allow_once`, not `cancelled`.
    #[test]
    fn permission_with_no_turn_reaches_approval() {
        crate::with_test_registry(permission_scenario());
    }

    async fn permission_scenario() {
        let mut rig = Rig::new(Duration::from_secs(3600)).await;
        tools::registry::start(&rig.rt).await.unwrap();
        rig.input("go").await;
        let (id, _) = rig.fake.prompt().await;
        rig.fake.end_turn(&id);
        assert_eq!(stop_reasons(&rig.until_finished().await), ["end_turn"]);

        rig.fake.permission(
            "p1",
            ToolCallUpdate::new(
                "c9",
                ToolCallUpdateFields::new()
                    .title("rm -rf build")
                    .kind(ToolKind::Delete)
                    .raw_input(json!({"command": "rm -rf build"})),
            ),
            vec![
                PermissionOption::new("y", "Allow", PermissionOptionKind::AllowOnce),
                PermissionOption::new("n", "Reject", PermissionOptionKind::RejectOnce),
            ],
        );
        let asked = tokio::time::timeout(Duration::from_secs(10), rig.approvals.recv())
            .await
            .expect("approval asked")
            .unwrap();
        assert_eq!(asked.session, rig.session);
        assert_eq!(asked.tool, "rm -rf build");
        assert_eq!(asked.risk, tools::Risk::Destructive);
        assert_eq!(
            asked.args,
            json!({"command": "rm -rf build", "kind": "delete"})
        );
        let approval = ActorRef::<tools::Approval>::lookup(tools::APPROVAL_ACTOR)
            .unwrap()
            .unwrap();
        assert!(
            approval
                .ask(tools::Resolve {
                    id: asked.id,
                    decision: Decision::Allow,
                })
                .await
                .unwrap()
        );
        let reply = rig.fake.next().await;
        assert_eq!(reply["id"], "p1", "{reply}");
        assert_eq!(reply["result"]["outcome"]["outcome"], "selected", "{reply}");
        assert_eq!(reply["result"]["outcome"]["optionId"], "y", "{reply}");
    }

    /// omp 18.3.1's `configOptions`: mode, model, thinking (75 §8).
    pub(crate) fn omp_options(model: &str) -> Vec<SessionConfigOption> {
        serde_json::from_value(json!([
            {"id":"mode","name":"Mode","category":"mode","type":"select","currentValue":"default",
             "options":[{"value":"default","name":"Default"}]},
            {"id":"model","name":"Model","category":"model","type":"select","currentValue":model,
             "options":[{"value":"anthropic/claude-opus-4-8","name":"Claude Opus 4.8"},
                        {"value":"openai/gpt-5.4","name":"GPT-5.4"}]},
            {"id":"thinking","name":"Thinking","category":"thought_level","type":"select","currentValue":"medium",
             "options":[{"value":"off","name":"Off"},{"value":"medium","name":"Medium"},{"value":"xhigh","name":"Extra high"}]}
        ]))
        .unwrap()
    }

    fn current(options: &[acp::ConfigOption], id: &str) -> String {
        options.iter().find(|o| o.id == id).unwrap().current.clone()
    }

    /// kameo lifts a `Result` reply's `Err` into `SendError::HandlerError`; back to the plain result.
    fn reply<T, M>(r: Result<T, kameo::error::SendError<M, String>>) -> Result<T, String> {
        match r {
            Ok(t) => Ok(t),
            Err(kameo::error::SendError::HandlerError(e)) => Err(e),
            Err(e) => panic!("{e}"),
        }
    }

    /// 75 §8, idle: `SetOption{model}` goes straight to the harness, the
    /// response's list is what the caller gets, and the model select feeds
    /// `harness_model` (row + `HarnessModelChanged`). Then `effort` reaches
    /// omp's `thinking` option by category alias, and a harness refusal
    /// comes back with the option's values appended.
    #[tokio::test]
    async fn set_option_when_idle_applies_and_updates_the_harness_model() {
        let mut rig = Rig::with_options(
            Duration::from_secs(3600),
            omp_options("anthropic/claude-opus-4-8"),
        )
        .await;
        // Connect published the initial model.
        assert_eq!(rig.model_changed().await, "anthropic/claude-opus-4-8");
        let session = rig.session;
        let Rig {
            actor, fake, store, ..
        } = &mut rig;
        let ask = actor.ask(SetOption {
            config_id: "model".into(),
            value: "openai/gpt-5.4".into(),
        });
        let (r, ()) = tokio::join!(ask, async {
            let (id, config_id, value) = fake.set_option().await;
            assert_eq!(
                (config_id.as_str(), value.as_str()),
                ("model", "openai/gpt-5.4")
            );
            fake.respond(
                &id,
                SetSessionConfigOptionResponse::new(omp_options("openai/gpt-5.4")),
            );
        });
        let r = reply(r).unwrap();
        assert!(!r.pending);
        assert_eq!(current(&r.options, "model"), "openai/gpt-5.4");
        assert_eq!(
            store
                .session(session)
                .await
                .unwrap()
                .unwrap()
                .harness_model
                .as_deref(),
            Some("openai/gpt-5.4")
        );
        assert_eq!(rig.model_changed().await, "openai/gpt-5.4");
        assert_eq!(
            current(
                &reply(rig.actor.ask(HarnessOptions).await).unwrap(),
                "model"
            ),
            "openai/gpt-5.4"
        );

        // `effort` → the `thought_level` option, whatever the harness calls it.
        let Rig { actor, fake, .. } = &mut rig;
        let ask = actor.ask(SetOption {
            config_id: "effort".into(),
            value: "xhigh".into(),
        });
        let (r, ()) = tokio::join!(ask, async {
            let (id, config_id, value) = fake.set_option().await;
            assert_eq!((config_id.as_str(), value.as_str()), ("thinking", "xhigh"));
            fake.send(json!({"jsonrpc": "2.0", "id": id, "error": {
                "code": -32602, "message": "Unknown ACP thinking level"}}));
        });
        let e = reply(r).unwrap_err();
        assert!(
            e.starts_with("omp: Unknown ACP thinking level")
                && e.ends_with("(has: off, medium, xhigh)"),
            "{e}"
        );
    }

    /// 75 §8 "refuse, never ignore": no `thought_level` option → the error
    /// names what the harness has; a value the option does not list → its
    /// values. Neither reaches the wire.
    #[tokio::test]
    async fn set_option_refuses_a_missing_option_or_an_unlisted_value_with_the_list() {
        let opencode: Vec<SessionConfigOption> = serde_json::from_value(json!([
            {"id":"model","name":"Model","category":"model","type":"select","currentValue":"opencode/big-pickle",
             "options":[{"value":"opencode/big-pickle","name":"Big Pickle"}]},
            {"id":"mode","name":"Session Mode","category":"mode","type":"select","currentValue":"build",
             "options":[{"value":"build","name":"Build"}]}
        ]))
        .unwrap();
        let mut rig = Rig::with_options(Duration::from_secs(3600), opencode).await;
        assert_eq!(rig.model_changed().await, "opencode/big-pickle");
        let e = reply(
            rig.actor
                .ask(SetOption {
                    config_id: "effort".into(),
                    value: "high".into(),
                })
                .await,
        )
        .unwrap_err();
        assert_eq!(
            e,
            "omp: this harness offers no effort option (has: model, mode)"
        );
        let e = reply(
            rig.actor
                .ask(SetOption {
                    config_id: "model".into(),
                    value: "nope/none".into(),
                })
                .await,
        )
        .unwrap_err();
        assert_eq!(
            e,
            "omp: unknown value `nope/none` for model (has: opencode/big-pickle)"
        );
        assert!(
            rig.fake.from_client.try_recv().is_err(),
            "nothing was sent to the harness"
        );
    }

    /// 75 §8 "Mid-turn": a change asked during a prompt is queued
    /// (`pending: true`, nothing on the wire), then sent when the prompt
    /// returns — before the next queued input's `session/prompt` — and the
    /// new model lands as `HarnessModelChanged` right after that turn's finish.
    #[tokio::test]
    async fn set_option_mid_turn_is_queued_and_applied_at_prompt_done() {
        let mut rig = Rig::with_options(
            Duration::from_secs(3600),
            omp_options("anthropic/claude-opus-4-8"),
        )
        .await;
        rig.input("go").await;
        rig.input("again").await;
        let (prompt_id, _) = rig.fake.prompt().await;
        let r = reply(
            rig.actor
                .ask(SetOption {
                    config_id: "model".into(),
                    value: "openai/gpt-5.4".into(),
                })
                .await,
        )
        .unwrap();
        assert!(r.pending);
        assert_eq!(
            current(&r.options, "model"),
            "anthropic/claude-opus-4-8",
            "not yet applied"
        );
        assert!(rig.fake.from_client.try_recv().is_err(), "queued, not sent");
        // An unlisted value is refused at once even mid-turn.
        assert!(
            reply(
                rig.actor
                    .ask(SetOption {
                        config_id: "model".into(),
                        value: "nope".into(),
                    })
                    .await
            )
            .is_err()
        );

        rig.fake.end_turn(&prompt_id);
        let (id, config_id, value) = rig.fake.set_option().await;
        assert_eq!(
            (config_id.as_str(), value.as_str()),
            ("model", "openai/gpt-5.4")
        );
        rig.fake.respond(
            &id,
            SetSessionConfigOptionResponse::new(omp_options("openai/gpt-5.4")),
        );
        let (_, text) = rig.fake.prompt().await;
        assert_eq!(text, "again", "the queued input follows the option change");
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["end_turn"]);
        // The model change precedes the next turn's start.
        loop {
            match rig.events.recv().await.unwrap() {
                AgentEvent::HarnessModelChanged { model, .. } => {
                    assert_eq!(model, "openai/gpt-5.4");
                    break;
                }
                AgentEvent::TurnStarted { .. } => panic!("turn started before the model change"),
                _ => {}
            }
        }
    }

    /// Before the harness connection is up (`self.harness.is_none()`),
    /// `HarnessOptions` returns an empty list (never `"harness process not
    /// running"`), `SetOption` records the pick, and on `Connected` the
    /// recorded model is applied via `session/set_config_option` BEFORE the
    /// first queued prompt.
    #[tokio::test]
    async fn offline_options_before_connect_apply_before_first_prompt() {
        let mut rig = Rig::tuned(Duration::from_secs(3600), |_| {}, false).await;
        let opts = reply(rig.actor.ask(HarnessOptions).await)
            .expect("HarnessOptions before connect must not error");
        assert!(opts.is_empty(), "{opts:?}");

        let res = reply(
            rig.actor
                .ask(SetOption {
                    config_id: "model".into(),
                    value: "openai/gpt-5.4".into(),
                })
                .await,
        )
        .expect("SetOption before connect must succeed");
        assert!(!res.pending);

        rig.input("go").await;
        rig.fake
            .handshake(omp_options("anthropic/claude-opus-4-8"), None)
            .await;

        let (id, config_id, value) = rig.fake.set_option().await;
        assert_eq!(
            (config_id.as_str(), value.as_str()),
            ("model", "openai/gpt-5.4")
        );
        rig.fake.respond(
            &id,
            SetSessionConfigOptionResponse::new(omp_options("openai/gpt-5.4")),
        );

        let (prompt_id, text) = rig.fake.prompt().await;
        assert_eq!(text, "go");
        rig.fake.end_turn(&prompt_id);
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["end_turn"]);
        assert_eq!(
            current(
                &reply(rig.actor.ask(HarnessOptions).await).unwrap(),
                "model"
            ),
            "openai/gpt-5.4"
        );
    }

    /// R2.2: a cancel the harness never acknowledges hits the kill timer:
    /// the open turn ends `cancelled` and the input queued behind it gets
    /// its error result too (its ticket is not dropped), then the actor stops.
    #[tokio::test]
    async fn kill_timer_drains_the_queue() {
        let mut rig = Rig::tuned(
            Duration::from_secs(60),
            |c| c.grace = Duration::from_millis(200),
            true,
        )
        .await;
        rig.input("first").await;
        rig.input("second").await;
        let (_, text) = rig.fake.prompt().await;
        assert_eq!(text, "first");
        rig.actor
            .tell(CancelTurn {
                keep: None,
                drain_queue: false,
                hold_queue: false,
            })
            .await
            .unwrap();
        let m = rig.fake.next().await;
        assert_eq!(m["method"], "session/cancel", "{m}");
        // No PromptResponse ever comes.
        let first = rig.until_finished().await;
        assert_eq!(stop_reasons(&first), ["cancelled"], "{first:?}");
        let second = rig.until_finished().await;
        assert_eq!(stop_reasons(&second), ["error"], "{second:?}");
        assert!(errors(&second).contains(&"cancelled"), "{second:?}");
        rig.actor.wait_for_shutdown().await;
        let rows = rig.rows().await;
        assert!(
            rows.iter()
                .any(|(r, t)| *r == ChatRole::User && t == "second"),
            "the queued input is in the transcript with its result: {rows:?}"
        );
    }

    /// R2.5: the busy-retry window is capped by `BUSY_RETRY` even under a
    /// long request deadline — after it the busy refusal is the turn's error.
    #[tokio::test]
    async fn busy_retries_stop_at_the_busy_cap_before_the_deadline() {
        let mut rig = Rig::tuned(
            Duration::from_secs(3600),
            |c| c.busy = Duration::from_millis(400),
            true,
        )
        .await;
        let t0 = Instant::now();
        rig.input("go").await;
        let mut prompts = 0;
        let events = loop {
            tokio::select! {
                m = rig.fake.next() => {
                    assert_eq!(m["method"], "session/prompt", "{m}");
                    prompts += 1;
                    rig.fake.busy(&m["id"]);
                }
                e = rig.events.recv() => {
                    if matches!(e.as_ref().unwrap(), AgentEvent::TurnFinished { .. }) {
                        break e.unwrap();
                    }
                }
            }
        };
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "failed at the cap, not the 3600 s deadline"
        );
        assert!(
            (4..=6).contains(&prompts),
            "{prompts} prompts in a 400 ms window"
        );
        assert!(
            matches!(events, AgentEvent::TurnFinished { stop_reason, .. } if stop_reason == "error")
        );
        let rows = rig.rows().await;
        assert_eq!(
            rows[1],
            (ChatRole::Assistant, OMP_BUSY.into()),
            "the original busy error"
        );
    }

    // ---- 141: watch-only children ------------------------------------

    use crate::{ObservedSource, ObservedState, SessionKind};
    use acp::{ChildAnnounce, ChildSource, ChildState, CostRule};

    impl Rig {
        /// A prompt answered `end_turn`: the connection has `worked`, so
        /// child traffic is no longer `session/load` replay.
        async fn warm(&mut self) {
            self.input("go").await;
            let (id, _) = self.fake.prompt().await;
            self.fake.end_turn(&id);
            assert_eq!(stop_reasons(&self.until_finished().await), ["end_turn"]);
        }

        /// Events up to and including the first one `pick` accepts.
        async fn until(&mut self, pick: impl Fn(&AgentEvent) -> bool) -> Vec<AgentEvent> {
            let mut out = Vec::new();
            loop {
                let e = tokio::time::timeout(Duration::from_secs(10), self.events.recv())
                    .await
                    .expect("an event")
                    .expect("bus alive");
                let done = pick(&e);
                out.push(e);
                if done {
                    return out;
                }
            }
        }

        /// The watch-only row `external` under this session.
        async fn observed(&self, source: ObservedSource, external: &str) -> crate::SessionSummary {
            let id = self
                .store
                .observed_child(self.session, source, external)
                .await
                .unwrap()
                .expect("observed row");
            self.store.session(id).await.unwrap().unwrap()
        }
    }

    fn announce(source: ChildSource, child: &str, state: ChildState) -> ChildAnnounce {
        let mut a = ChildAnnounce::new(source, child);
        a.state = Some(state);
        a
    }

    fn changed(e: &AgentEvent) -> Option<(SessionId, &str, ObservedState)> {
        match e {
            AgentEvent::ObservedChildChanged {
                child,
                name,
                observed,
                ..
            } => Some((*child, name.as_str(), observed.state)),
            _ => None,
        }
    }

    /// 141 §6.1/§7.2 (RFD): an announce creates one `observed` row under the
    /// ACP child — no `agent`, title from the announce, `can_cancel` — and
    /// publishes `ObservedChildChanged` then `TurnStarted` on the child;
    /// child-addressed traffic becomes the child's transcript; `idle` with
    /// usage closes the turn (`TurnFinished` carrying the tokens, a ledger
    /// row under the child, display-only usage in `detail`); a repeat
    /// announce updates the same row; `CancelObserved` is `session/cancel`
    /// on the child's id.
    #[tokio::test]
    async fn rfd_child_is_announced_watched_and_cancelled_on_its_own_id() {
        let mut rig = Rig::new(Duration::from_secs(3600)).await;
        rig.warm().await;
        let mut a = announce(ChildSource::Rfd, "sess_child_1", ChildState::Running);
        a.title = Some("Reader".into());
        a.description = Some("read a.txt".into());
        a.can_cancel = Some(true);
        rig.actor.tell(Update::Subagent(a)).await.unwrap();
        let events = rig
            .until(|e| matches!(e, AgentEvent::TurnStarted { .. }))
            .await;
        let [first, AgentEvent::TurnStarted { session: child, .. }] = &events[..] else {
            panic!("{events:?}");
        };
        let (id, name, state) = changed(first).expect("ObservedChildChanged first");
        assert_eq!(
            (id, name, state),
            (*child, "Reader", ObservedState::Running)
        );
        let AgentEvent::ObservedChildChanged {
            parent, observed, ..
        } = first
        else {
            unreachable!()
        };
        assert_eq!(*parent, rig.session);
        assert_eq!(observed.source, ObservedSource::Rfd);
        assert_eq!(observed.external, "sess_child_1");
        assert!(observed.can_cancel);
        assert_eq!(observed.cost_rule, CostRule::DisplayOnly);
        assert_eq!(observed.description.as_deref(), Some("read a.txt"));
        let row = rig.observed(ObservedSource::Rfd, "sess_child_1").await;
        assert_eq!(row.id, *child);
        assert_eq!(row.kind, SessionKind::Observed);
        assert_eq!(row.agent, None);
        assert_eq!(row.parent, Some(rig.session));
        assert_eq!(row.name.as_deref(), Some("Reader"));

        // Child traffic lands on the child, not the parent.
        rig.actor
            .tell(Update::Session {
                session: "sess_child_1".into(),
                update: chunk("alpha"),
            })
            .await
            .unwrap();
        let events = rig
            .until(|e| matches!(e, AgentEvent::TextDelta { .. }))
            .await;
        assert!(
            matches!(&events[..], [AgentEvent::TextDelta { session, text, .. }] if session == child && &**text == "alpha"),
            "{events:?}"
        );

        // idle{stopReason, usage}: the turn closes with the tokens.
        let usage: AcpUsage = serde_json::from_value(json!({
            "inputTokens": 100, "outputTokens": 20, "totalTokens": 120, "cachedReadTokens": 30
        }))
        .unwrap();
        let a = announce(
            ChildSource::Rfd,
            "sess_child_1",
            ChildState::Idle {
                stop_reason: Some("end_turn".into()),
                usage: Some(usage),
            },
        );
        rig.actor.tell(Update::Subagent(a)).await.unwrap();
        let events = rig
            .until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
            .await;
        assert_eq!(
            changed(&events[0]).map(|(_, _, s)| s),
            Some(ObservedState::Idle)
        );
        let AgentEvent::TurnFinished {
            session,
            stop_reason,
            usage,
            ..
        } = events.last().unwrap()
        else {
            unreachable!()
        };
        assert_eq!((session, stop_reason.as_str()), (child, "end_turn"));
        assert_eq!(
            (usage.prompt, usage.completion, usage.cached),
            (130, 20, 30)
        );
        let row = rig.observed(ObservedSource::Rfd, "sess_child_1").await;
        let o = row.observed.unwrap();
        assert_eq!(o.state, ObservedState::Idle);
        assert_eq!(o.stop.as_deref(), Some("end_turn"));
        assert_eq!(o.detail["usage"]["inputTokens"], 100);
        let rows: Vec<(ChatRole, String)> = rig
            .store
            .messages(*child)
            .await
            .unwrap()
            .into_iter()
            .map(|(_, m)| (m.role, crate::loop_::text_of(&m.content)))
            .collect();
        assert_eq!(rows[0], (ChatRole::Assistant, "alpha".into()), "{rows:?}");
        let cost = rig.store.session_cost(*child).await.unwrap().unwrap();
        assert_eq!(
            cost.remote_tokens[0].turns, 1,
            "display-only tokens, under the child"
        );
        assert!(cost.direct.returned.is_empty(), "no money for display_only");
        assert_eq!(
            rig.store
                .observed_children(rig.session)
                .await
                .unwrap()
                .len(),
            1,
            "the second announce updated, not duplicated"
        );

        // §7.7: the harness said it can cancel this child.
        rig.actor
            .tell(CancelObserved { child: *child })
            .await
            .unwrap();
        let m = rig.fake.next().await;
        assert_eq!(m["method"], "session/cancel", "{m}");
        assert_eq!(m["params"]["sessionId"], "sess_child_1", "{m}");
    }

    /// 141 §6.2 (opencode 2.x): `created` → pending (no turn), `running` →
    /// running + `TurnStarted`; the child's `tool_call` keeps its
    /// `<child>:<id>` id on the child's events and rows; the child's
    /// `agent_message_chunk` is assistant text on the child (not a thought on
    /// the parent); `completed` closes the turn `end_turn`; `failed` carries
    /// its error as `stop`; cost is `unreported`.
    #[tokio::test]
    async fn opencode_child_updates_become_the_childs_transcript() {
        let mut rig = Rig::new(Duration::from_secs(3600)).await;
        rig.warm().await;
        let ext = "ses_ee4d9a752ffe2XT5Oz2Fldml2j";
        let mut a = announce(ChildSource::OpencodeExt, ext, ChildState::Pending);
        a.title = Some("Read a.txt first line".into());
        rig.actor.tell(Update::Subagent(a)).await.unwrap();
        let events = rig.until(|e| changed(e).is_some()).await;
        let (child, _, state) = changed(&events[0]).unwrap();
        assert_eq!(state, ObservedState::Pending);
        rig.actor
            .tell(Update::Subagent(announce(
                ChildSource::OpencodeExt,
                ext,
                ChildState::Running,
            )))
            .await
            .unwrap();
        let events = rig
            .until(|e| matches!(e, AgentEvent::TurnStarted { .. }))
            .await;
        assert_eq!(
            changed(&events[0]).map(|(_, _, s)| s),
            Some(ObservedState::Running),
            "{events:?}"
        );
        assert_eq!(events.len(), 2, "no turn while pending: {events:?}");

        let call = format!("{ext}:toolu_014DGrCCVSsRX5h8vujs7SZh");
        rig.actor
            .tell(Update::Session {
                session: ext.into(),
                update: SessionUpdate::ToolCall(
                    ToolCall::new(call.clone(), "Read a.txt first line: read").kind(ToolKind::Read),
                ),
            })
            .await
            .unwrap();
        let events = rig
            .until(|e| matches!(e, AgentEvent::ToolCallStarted { .. }))
            .await;
        assert!(
            matches!(&events[..], [AgentEvent::ToolCallStarted { session, call_id, .. }] if *session == child && *call_id == call),
            "{events:?}"
        );
        rig.actor
            .tell(Update::Session {
                session: ext.into(),
                update: update(
                    "ses_ee4d9a752ffe2XT5Oz2Fldml2j:toolu_014DGrCCVSsRX5h8vujs7SZh",
                    ToolCallUpdateFields::new()
                        .status(ToolCallStatus::Completed)
                        .content(vec![ToolCallContent::from("alpha line one")]),
                ),
            })
            .await
            .unwrap();
        rig.actor
            .tell(Update::Session {
                session: ext.into(),
                update: chunk("alpha line one"),
            })
            .await
            .unwrap();
        let events = rig
            .until(|e| matches!(e, AgentEvent::TextDelta { .. }))
            .await;
        assert!(
            matches!(events.last(), Some(AgentEvent::TextDelta { session, .. }) if *session == child),
            "assistant text on the child: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::ReasoningDelta { .. })),
            "never rewritten to a thought"
        );
        rig.actor
            .tell(Update::Subagent(announce(
                ChildSource::OpencodeExt,
                ext,
                ChildState::Completed,
            )))
            .await
            .unwrap();
        let events = rig
            .until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
            .await;
        assert_eq!(
            changed(&events[0]).map(|(_, _, s)| s),
            Some(ObservedState::Completed)
        );
        assert!(
            matches!(events.last(), Some(AgentEvent::TurnFinished { session, stop_reason, .. }) if *session == child && stop_reason == "end_turn")
        );
        let rows = rig.store.messages(child).await.unwrap();
        assert_eq!(rows[0].1.content.tool_calls()[0].call_id, call);
        assert_eq!(rows[1].1.content.tool_responses()[0].call_id, call);
        assert_eq!(crate::loop_::text_of(&rows[2].1.content), "alpha line one");
        let o = rig
            .observed(ObservedSource::OpencodeExt, ext)
            .await
            .observed
            .unwrap();
        assert_eq!(
            (o.state, o.cost_rule),
            (ObservedState::Completed, CostRule::Unreported)
        );

        // A second child fails with an error: the text is its stop.
        let mut b = announce(
            ChildSource::OpencodeExt,
            "ses_other",
            ChildState::Failed {
                error: Some("tool exploded".into()),
            },
        );
        b.title = Some("B".into());
        rig.actor.tell(Update::Subagent(b)).await.unwrap();
        let events = rig.until(|e| changed(e).is_some()).await;
        let AgentEvent::ObservedChildChanged { observed, .. } = events.last().unwrap() else {
            unreachable!()
        };
        assert_eq!(observed.state, ObservedState::Failed);
        assert_eq!(observed.stop.as_deref(), Some("tool exploded"));
        assert_eq!(
            rig.store
                .observed_children(rig.session)
                .await
                .unwrap()
                .len(),
            2
        );
    }

    /// 141 §6.2/§7.7 (Q5): a `request_permission` on the root whose
    /// `toolCallId` is `<child>:<id>` is asked on the child row; the child
    /// shows `requires_action` until the human answers, then `running` again.
    #[test]
    fn child_permission_is_asked_on_the_child_and_flips_requires_action() {
        crate::with_test_registry(child_permission_scenario());
    }

    async fn child_permission_scenario() {
        let mut rig = Rig::new(Duration::from_secs(3600)).await;
        tools::registry::start(&rig.rt).await.unwrap();
        rig.warm().await;
        let ext = "ses_child";
        rig.actor
            .tell(Update::Subagent(announce(
                ChildSource::OpencodeExt,
                ext,
                ChildState::Running,
            )))
            .await
            .unwrap();
        let events = rig
            .until(|e| matches!(e, AgentEvent::TurnStarted { .. }))
            .await;
        let (child, ..) = changed(&events[0]).unwrap();
        rig.fake.permission(
            "p1",
            ToolCallUpdate::new(
                format!("{ext}:toolu_1"),
                ToolCallUpdateFields::new()
                    .title("rm -rf build")
                    .kind(ToolKind::Delete),
            ),
            vec![
                PermissionOption::new("y", "Allow", PermissionOptionKind::AllowOnce),
                PermissionOption::new("n", "Reject", PermissionOptionKind::RejectOnce),
            ],
        );
        let asked = tokio::time::timeout(Duration::from_secs(10), rig.approvals.recv())
            .await
            .expect("approval asked")
            .unwrap();
        assert_eq!(asked.session, child, "keyed to the child row");
        let events = rig.until(|e| changed(e).is_some()).await;
        assert_eq!(
            changed(events.last().unwrap()).map(|(_, _, s)| s),
            Some(ObservedState::RequiresAction)
        );
        let approval = ActorRef::<tools::Approval>::lookup(tools::APPROVAL_ACTOR)
            .unwrap()
            .unwrap();
        assert!(
            approval
                .ask(tools::Resolve {
                    id: asked.id,
                    decision: Decision::Allow,
                })
                .await
                .unwrap()
        );
        let reply = rig.fake.next().await;
        assert_eq!(reply["id"], "p1", "{reply}");
        assert_eq!(reply["result"]["outcome"]["optionId"], "y", "{reply}");
        let events = rig.until(|e| changed(e).is_some()).await;
        assert_eq!(
            changed(events.last().unwrap()).map(|(_, _, s)| s),
            Some(ObservedState::Running),
            "back to running once answered"
        );
        // A child that cannot be cancelled says so instead of pretending.
        rig.actor.tell(CancelObserved { child }).await.unwrap();
        let events = rig.until(|e| matches!(e, AgentEvent::Error { .. })).await;
        let AgentEvent::Error {
            session, message, ..
        } = events.last().unwrap()
        else {
            unreachable!()
        };
        assert_eq!(*session, child);
        assert!(
            message.starts_with("omp: cannot stop this subagent; stop "),
            "{message}"
        );
    }

    /// 141 §6.3 (opencode 1.x, real frames via `task_v1::announce`): the
    /// recorded `task.{tool_call, in_progress, completed}` frames sent through
    /// the `Fake` on a harness that claims `OpenCode 1.18.30` → one
    /// `opencode_task` child `pending → running → completed`, the provisional
    /// `task:<toolCallId>` row re-keyed to the real session id by the
    /// completed frame (one row, `acp_session` rewritten), the child's model
    /// recorded, the parent's own tool card kept. A 2.x harness ignores them.
    #[tokio::test]
    async fn opencode_task_frames_announce_and_rekey_one_child() {
        use agent_client_protocol::v1::schema::Implementation;
        let frame = |name: &str| -> serde_json::Value {
            let path = format!(
                "{}/../acp/fixtures/opencode-1.18.30/task.{name}.json",
                env!("CARGO_MANIFEST_DIR")
            );
            let mut v: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).expect(&path)).unwrap();
            v["params"]["sessionId"] = json!("s1");
            v
        };
        let mut rig = Rig::with_agent(
            Duration::from_secs(3600),
            Vec::new(),
            Some(Implementation::new("OpenCode", "1.18.30")),
        )
        .await;
        rig.input("read a.txt").await;
        let (id, _) = rig.fake.prompt().await;
        rig.fake.send(frame("tool_call"));
        let events = rig.until(|e| changed(e).is_some()).await;
        let (child, _, state) = changed(events.last().unwrap()).unwrap();
        assert_eq!(state, ObservedState::Pending);
        rig.fake.send(frame("tool_call_update.in_progress"));
        let events = rig
            .until(|e| matches!(e, AgentEvent::TurnStarted { session, .. } if *session == child))
            .await;
        assert!(
            events.iter().any(
                |e| matches!(changed(e), Some((c, "Read first line of a.txt", ObservedState::Running)) if c == child)
            ),
            "{events:?}"
        );
        rig.fake.send(frame("tool_call_update.completed"));
        let events = rig
            .until(|e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == child))
            .await;
        assert!(
            events.iter().any(
                |e| matches!(changed(e), Some((c, _, ObservedState::Completed)) if c == child)
            ),
            "{events:?}"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::HarnessModelChanged { session, model } if *session == child && model == "opencode/big-pickle")),
            "{events:?}"
        );
        // 141 R1 T4 (§6.3): the `<task_result>` text is the child's one
        // assistant message — shown live and persisted, so the view is not
        // empty for a harness that streams nothing.
        assert!(
            events.iter().any(
                |e| matches!(e, AgentEvent::TextDelta { session, text, .. } if *session == child && &**text == "alpha line one")
            ),
            "{events:?}"
        );
        let child_rows: Vec<(ChatRole, String)> = rig
            .store
            .messages(child)
            .await
            .unwrap()
            .into_iter()
            .map(|(_, m)| (m.role, crate::loop_::text_of(&m.content)))
            .collect();
        assert_eq!(
            child_rows,
            [(ChatRole::Assistant, "alpha line one".to_owned())],
            "one assistant row, nothing empty"
        );
        rig.fake.end_turn(&id);
        rig.until_finished().await;
        let kids = rig.store.observed_children(rig.session).await.unwrap();
        assert_eq!(kids.len(), 1, "{kids:?}");
        let (row, meta) = &kids[0];
        assert_eq!(row.id, child);
        assert_eq!(meta.source, ObservedSource::OpencodeTask);
        assert_eq!(meta.external, "ses_ee4d89f0cffe7zXAvHsSIT0UsD");
        assert_eq!(
            meta.tool_call.as_deref(),
            Some("call_a062fdd9472f454ea6e45c9b")
        );
        assert_eq!(meta.detail["agent"], "explore");
        assert_eq!(row.harness_model.as_deref(), Some("opencode/big-pickle"));
        assert_eq!(meta.cost_rule, CostRule::Unreported);
        assert!(
            rig.store
                .messages(rig.session)
                .await
                .unwrap()
                .iter()
                .any(|(_, m)| m
                    .content
                    .tool_responses()
                    .iter()
                    .any(|r| r.call_id == "call_a062fdd9472f454ea6e45c9b")),
            "parent keeps its tool card"
        );

        // opencode 2.x: the same frames are only the parent's tool card.
        let mut rig = Rig::with_agent(
            Duration::from_secs(3600),
            Vec::new(),
            Some(Implementation::new("OpenCode", "2.0.22")),
        )
        .await;
        rig.input("go").await;
        let (id, _) = rig.fake.prompt().await;
        rig.fake.send(frame("tool_call_update.completed"));
        rig.fake.end_turn(&id);
        let events = rig.until_finished().await;
        assert!(!events.iter().any(|e| changed(e).is_some()), "{events:?}");
    }

    /// 141 §6.4/§7.6 (omp, rows fed as announces until W5's adapter lands):
    /// background rows are `counted` — their cumulative `cost` is a
    /// high-water meter under the child with the `observed` scope, rolling
    /// up beside the parent's own `usage_update` into the subtree total
    /// (0.13948325 + 0.12128025 + 0.12170525 = 0.38246875, F23); a nested
    /// `a.b` row sits under `a`; detail-only updates are coalesced to one
    /// `ObservedChildChanged` per 250 ms.
    #[tokio::test]
    async fn omp_rows_count_their_cost_once_and_nest() {
        let mut rig = Rig::new(Duration::from_secs(3600)).await;
        rig.warm().await;
        let omp = |id: &str, state: ChildState, cost: f64, tokens: u64| {
            let mut a = announce(ChildSource::OmpTask, id, state);
            a.title = Some(id.to_owned());
            a.parent = id.rsplit_once('.').map(|(p, _)| p.to_owned());
            a.tool_call = Some("toolu_013x6rgBK7MEUsQq79DoL4YK".into());
            a.cost_rule = Some(CostRule::Counted);
            a.model = Some("anthropic/claude-fable-5-1:high".into());
            a.detail = json!({"cost": cost, "tokens": tokens, "agent": "scout"})
                .as_object()
                .cloned()
                .unwrap();
            a
        };
        rig.actor
            .tell(Update::Subagent(omp(
                "ReadA",
                ChildState::Running,
                0.1149025,
                8962,
            )))
            .await
            .unwrap();
        let events = rig
            .until(|e| matches!(e, AgentEvent::TurnStarted { .. }))
            .await;
        let (read_a, ..) = changed(&events[0]).unwrap();
        // Two more snapshots within the throttle: detail only.
        rig.actor
            .tell(Update::Subagent(omp(
                "ReadA",
                ChildState::Running,
                0.118,
                9000,
            )))
            .await
            .unwrap();
        rig.actor
            .tell(Update::Subagent(omp(
                "ReadA",
                ChildState::Running,
                0.119,
                9050,
            )))
            .await
            .unwrap();
        rig.actor
            .tell(Update::Subagent(omp(
                "ReadB",
                ChildState::Running,
                0.12170525,
                9100,
            )))
            .await
            .unwrap();
        rig.actor
            .tell(Update::Subagent(omp(
                "ReadA.sub",
                ChildState::Running,
                0.0,
                0,
            )))
            .await
            .unwrap();
        let events = rig
            .until(|e| matches!(changed(e), Some((_, "ReadA.sub", _))))
            .await;
        let coalesced = events
            .iter()
            .filter(|e| matches!(changed(e), Some((_, "ReadA", _))))
            .count();
        // 0 normally; 1 if the box stalled ≥ 250 ms between two tells.
        assert!(
            coalesced <= 1,
            "detail-only snapshots wait for the throttle: {events:?}"
        );
        let (sub, ..) = changed(events.last().unwrap()).unwrap();
        assert_eq!(
            rig.store.session(sub).await.unwrap().unwrap().parent,
            Some(read_a),
            "a.b nests under a"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        let events = rig
            .until(|e| matches!(changed(e), Some((_, "ReadA", _))))
            .await;
        let AgentEvent::ObservedChildChanged { observed, .. } = events.last().unwrap() else {
            unreachable!()
        };
        assert_eq!(observed.detail["tokens"], 9050, "the latest snapshot, once");

        rig.actor
            .tell(Update::Subagent(omp(
                "ReadA",
                ChildState::Completed,
                0.12128025,
                9118,
            )))
            .await
            .unwrap();
        rig.actor
            .tell(Update::Subagent(omp(
                "ReadB",
                ChildState::Completed,
                0.12170525,
                9118,
            )))
            .await
            .unwrap();
        rig.actor
            .tell(Update::Subagent(omp(
                "ReadA.sub",
                ChildState::Completed,
                0.0,
                0,
            )))
            .await
            .unwrap();
        // The parent's own usage excludes the background children (F23).
        rig.actor
            .tell(Update::Session {
                session: "s1".into(),
                update: SessionUpdate::UsageUpdate(
                    UsageUpdate::new(14445, 1_000_000).cost(Cost::new(0.13948325, "USD")),
                ),
            })
            .await
            .unwrap();
        let mut finished = 0;
        while finished < 3 {
            let events = rig
                .until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
                .await;
            finished += 1;
            assert!(
                events
                    .iter()
                    .all(|e| !matches!(e, AgentEvent::Error { .. })),
                "{events:?}"
            );
        }
        // The parent's own meter lands after its `ContextUsed`.
        rig.until(|e| matches!(e, AgentEvent::ContextUsed { .. }))
            .await;
        let parent = rig.session;
        rig.until(
            |e| matches!(e, AgentEvent::ModelUsageChanged { session, .. } if *session == parent),
        )
        .await;
        let cost = rig.store.session_cost(rig.session).await.unwrap().unwrap();
        let usd = |m: &[Money]| m.iter().find(|m| m.currency == "USD").map(|m| m.nanos);
        assert_eq!(usd(&cost.direct.returned), Some(139_483_250));
        assert_eq!(usd(&cost.total.returned), Some(382_468_750), "{cost:?}");
        for c in &cost.children {
            assert_eq!(c.scope, crate::cost::CostScope::Observed, "{c:?}");
        }
        let a = rig.store.session_cost(read_a).await.unwrap().unwrap();
        assert_eq!(
            usd(&a.direct.returned),
            Some(121_280_250),
            "high water once"
        );
        assert_eq!(a.scope, crate::cost::CostScope::Observed);
        let o = rig
            .observed(ObservedSource::OmpTask, "ReadA")
            .await
            .observed
            .unwrap();
        assert_eq!(
            o.tool_call.as_deref(),
            Some("toolu_013x6rgBK7MEUsQq79DoL4YK")
        );
        assert_eq!(o.detail["agent"], "scout");
    }

    /// 141 D11: when the harness connection ends, every non-terminal
    /// watch-only child is marked `unknown` / "lost contact" and its turn
    /// closes `unknown`; a finished child keeps its state.
    #[tokio::test]
    async fn children_lose_contact_when_the_harness_stops() {
        let mut rig = Rig::new(Duration::from_secs(3600)).await;
        rig.warm().await;
        rig.actor
            .tell(Update::Subagent(announce(
                ChildSource::Rfd,
                "live",
                ChildState::Running,
            )))
            .await
            .unwrap();
        rig.actor
            .tell(Update::Subagent(announce(
                ChildSource::OpencodeExt,
                "done",
                ChildState::Completed,
            )))
            .await
            .unwrap();
        rig.until(|e| matches!(changed(e), Some((_, "done", _))))
            .await;
        rig.actor.tell(Shutdown).await.unwrap();
        rig.actor.wait_for_shutdown().await;
        let events = rig
            .until(|e| matches!(e, AgentEvent::TurnFinished { stop_reason, .. } if stop_reason == "unknown"))
            .await;
        assert!(
            events
                .iter()
                .any(|e| matches!(changed(e), Some((_, "live", ObservedState::Unknown)))),
            "{events:?}"
        );
        let live = rig
            .observed(ObservedSource::Rfd, "live")
            .await
            .observed
            .unwrap();
        assert_eq!(live.state, ObservedState::Unknown);
        assert_eq!(live.stop.as_deref(), Some("lost contact"));
        let done = rig
            .observed(ObservedSource::OpencodeExt, "done")
            .await
            .observed
            .unwrap();
        assert_eq!(
            done.state,
            ObservedState::Completed,
            "terminal rows keep their state"
        );
    }

    /// 141 §4.5 test 3: a `session/update` with a `sessionUpdate` this SDK
    /// does not know is dropped by the transport; the connection survives
    /// and the next `end_turn` still finishes the turn (R2A §3.2).
    #[tokio::test]
    async fn unknown_session_update_kinds_are_tolerated() {
        let mut rig = Rig::new(Duration::from_secs(3600)).await;
        rig.input("go").await;
        let (id, _) = rig.fake.prompt().await;
        rig.fake.send(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": "s1", "update": {"sessionUpdate": "totally_unknown", "foo": 1}},
        }));
        rig.fake.update(chunk("still here"));
        rig.fake.end_turn(&id);
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["end_turn"], "{events:?}");
        assert!(
            events.iter().any(
                |e| matches!(e, AgentEvent::TextDelta { text, .. } if &**text == "still here")
            ),
            "{events:?}"
        );
    }

    fn frame(name: &str) -> serde_json::Value {
        let path = format!(
            "{}/../acp/fixtures/omp-18.3.1/task.{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect(&path)).unwrap();
        v["params"]["sessionId"] = json!("s1");
        v
    }

    #[tokio::test]
    async fn omp_task_frames_preserve_one_thinking_block() {
        use agent_client_protocol::v1::schema::Implementation;

        let mut rig = Rig::with_agent(
            Duration::from_secs(3600),
            Vec::new(),
            Some(Implementation::new("oh-my-pi", "18.3.1")),
        )
        .await;
        rig.input("spawn readers").await;
        let (id, _) = rig.fake.prompt().await;
        rig.fake.send(frame("tool_call"));
        rig.fake
            .update(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
                ContentBlock::from("a"),
            )));
        rig.fake.send(frame("mid"));
        rig.fake
            .update(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
                ContentBlock::from("b"),
            )));
        rig.fake.send(frame("final"));
        rig.fake.send(frame("completed_stale"));
        rig.fake
            .update(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
                ContentBlock::from("c"),
            )));
        rig.fake.update(chunk("x"));
        rig.fake.end_turn(&id);
        let parent = rig.session;
        let events = rig
            .until(|e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == parent))
            .await;
        let thinking: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ReasoningDelta { session, text, .. } if *session == parent => {
                    Some(("thought", &**text))
                }
                AgentEvent::ReasoningDone { session, .. } if *session == parent => {
                    Some(("done", ""))
                }
                AgentEvent::TextDelta { session, text, .. } if *session == parent => {
                    Some(("text", &**text))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            thinking,
            [
                ("thought", "a"),
                ("thought", "b"),
                ("thought", "c"),
                ("done", ""),
                ("text", "x")
            ],
            "{events:?}"
        );
    }

    /// 141 §13.2 (omp, real frames via W5's `progress_rows`): the recorded
    /// `task.{completed_stale, mid, final}` frames sent through the `Fake`
    /// on a harness that claims `oh-my-pi` → two `omp_task` children
    /// `pending → running → completed`, model from `resolvedModel`, the
    /// spawn call as `tool_call`, `counted` costs 0.12128025 / 0.12170525
    /// under the children beside the parent's own tool card; a harness that
    /// is not omp ignores the rows.
    #[tokio::test]
    async fn omp_task_frames_announce_two_children_through_progress_rows() {
        use agent_client_protocol::v1::schema::Implementation;
        let mut rig = Rig::with_agent(
            Duration::from_secs(3600),
            Vec::new(),
            Some(Implementation::new("oh-my-pi", "18.3.1")),
        )
        .await;
        rig.input("spawn readers").await;
        let (id, _) = rig.fake.prompt().await;
        rig.fake.send(frame("tool_call"));
        rig.fake.send(frame("completed_stale"));
        let events = rig
            .until(|e| matches!(changed(e), Some((_, "ReadB", _))))
            .await;
        let (read_a, _, a_state) = events
            .iter()
            .find_map(|e| changed(e).filter(|(_, n, _)| *n == "ReadA"))
            .unwrap();
        assert_eq!(
            a_state,
            ObservedState::Pending,
            "stale rows are pending, not completed"
        );
        assert!(
            !events.iter().any(
                |e| matches!(e, AgentEvent::TurnStarted { session, .. } if *session == read_a)
            ),
            "no child turn while pending: {events:?}"
        );
        rig.fake.send(frame("mid"));
        let parent = rig.session;
        let events = rig
            .until(|e| matches!(e, AgentEvent::TurnStarted { session, .. } if *session != read_a && *session != parent))
            .await;
        assert!(
            events.iter().any(
                |e| matches!(changed(e), Some((c, "ReadA", ObservedState::Running)) if c == read_a)
            ),
            "{events:?}"
        );
        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::HarnessModelChanged { session, model } if *session == read_a && model == "anthropic/claude-fable-5-1:high")),
            "{events:?}"
        );
        // 141 R1 T3 / F18: omp re-sends the spawn acknowledgement's stale
        // `pending` rows after the live ones moved on — no regression, no
        // closed-and-reopened child turn.
        rig.fake.send(frame("completed_stale"));
        rig.fake.send(frame("final"));
        rig.fake.end_turn(&id);
        let mut finished = Vec::new();
        let mut all = Vec::new();
        while finished.len() < 3 {
            let events = rig
                .until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
                .await;
            let AgentEvent::TurnFinished { session, .. } = events.last().unwrap() else {
                unreachable!()
            };
            finished.push(*session);
            all.extend(events);
        }
        assert!(
            finished.contains(&rig.session) && finished.contains(&read_a),
            "{finished:?}"
        );
        assert!(
            !all.iter()
                .any(|e| matches!(changed(e), Some((_, _, ObservedState::Pending)))),
            "a stale snapshot never moves a row back to pending: {all:?}"
        );
        assert_eq!(
            all.iter()
                .filter(
                    |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == read_a)
                )
                .count(),
            1,
            "one child turn: {all:?}"
        );
        let child_rows: Vec<(ChatRole, String)> = rig
            .store
            .messages(read_a)
            .await
            .unwrap()
            .into_iter()
            .map(|(_, m)| (m.role, crate::loop_::text_of(&m.content)))
            .collect();
        assert!(
            !child_rows
                .iter()
                .any(|(r, t)| *r == ChatRole::Assistant && t.is_empty()),
            "no empty assistant rows on the child: {child_rows:?}"
        );
        let kids = rig.store.observed_children(rig.session).await.unwrap();
        assert_eq!(kids.len(), 2, "{kids:?}");
        for (row, meta) in &kids {
            assert_eq!(meta.source, ObservedSource::OmpTask);
            assert_eq!(meta.state, ObservedState::Completed);
            assert_eq!(meta.cost_rule, CostRule::Counted);
            assert_eq!(
                meta.tool_call.as_deref(),
                Some("toolu_013x6rgBK7MEUsQq79DoL4YK")
            );
            assert_eq!(meta.detail["agent"], "scout");
            assert_eq!(
                row.harness_model.as_deref(),
                Some("anthropic/claude-fable-5-1:high")
            );
        }
        let cost = rig.store.session_cost(rig.session).await.unwrap().unwrap();
        let mut child_usd: Vec<u64> = cost
            .children
            .iter()
            .map(|c| {
                assert_eq!(c.scope, crate::cost::CostScope::Observed, "{c:?}");
                c.total
                    .returned
                    .iter()
                    .find(|m| m.currency == "USD")
                    .map_or(0, |m| m.nanos)
            })
            .collect();
        child_usd.sort_unstable();
        assert_eq!(child_usd, [121_280_250, 121_705_250]);
        // The parent's own transcript still has the spawn call's card.
        let rows = rig.rows().await;
        assert!(
            rig.store
                .messages(rig.session)
                .await
                .unwrap()
                .iter()
                .any(|(_, m)| m
                    .content
                    .tool_responses()
                    .iter()
                    .any(|r| r.call_id == "toolu_013x6rgBK7MEUsQq79DoL4YK")),
            "{rows:?}"
        );

        // Not omp: the same frame is only the parent's tool card.
        let mut rig = Rig::with_agent(
            Duration::from_secs(3600),
            Vec::new(),
            Some(Implementation::new("OpenCode", "2.0.22")),
        )
        .await;
        rig.input("go").await;
        let (id, _) = rig.fake.prompt().await;
        rig.fake.send(frame("final"));
        rig.fake.end_turn(&id);
        let events = rig.until_finished().await;
        assert!(!events.iter().any(|e| changed(e).is_some()), "{events:?}");
        assert!(
            rig.store
                .observed_children(rig.session)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// 141 §4.5 test 2 (D1 regression): the recorded opencode 2.0.22
    /// `child_update` frame, sent verbatim through the live `Fake`, becomes
    /// an `ObservedChildChanged{source: opencode_ext}` for its
    /// `childSessionId` and a `ToolCallStarted` on the child row with the
    /// `<child>:<toolu>` id (W1's `child_update` adapter in
    /// `crates/acp/src/harness/opencode.rs`).
    #[tokio::test]
    async fn raw_child_update_frame_reaches_the_observed_child() {
        let path = format!(
            "{}/../acp/fixtures/opencode-2.0.22/child_update.tool_call.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let frame: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect(&path)).unwrap();
        let ext = frame["params"]["childSessionId"]
            .as_str()
            .unwrap()
            .to_owned();
        let call = frame["params"]["update"]["toolCallId"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut rig = Rig::new(Duration::from_secs(3600)).await;
        rig.warm().await;
        rig.fake.send(frame);
        let events = rig
            .until(|e| matches!(e, AgentEvent::ToolCallStarted { .. }))
            .await;
        let (child, _, _) = changed(&events[0]).expect("announce first");
        let AgentEvent::ObservedChildChanged { observed, .. } = &events[0] else {
            unreachable!()
        };
        assert_eq!(observed.source, ObservedSource::OpencodeExt);
        assert_eq!(observed.external, ext);
        assert!(
            matches!(events.last(), Some(AgentEvent::ToolCallStarted { session, call_id, .. }) if *session == child && *call_id == call),
            "{events:?}"
        );
    }

    /// A throwaway omp home for the `Fake`'s session `s1` (141 §6.4 feed 2
    /// layout): `(home, artifacts dir)`; the parent transcript is empty.
    fn omp_home() -> (TestDir, std::path::PathBuf) {
        let home = crate::test_dir("acp-omp");
        let cwd = home.path().join(".omp/agent/sessions/--tmp-x--");
        let art = cwd.join("2026-10-08T16-00-00-000Z_s1");
        std::fs::create_dir_all(&art).unwrap();
        std::fs::write(cwd.join("2026-10-08T16-00-00-000Z_s1.jsonl"), "").unwrap();
        (home, art)
    }

    fn omp_fixture_lines(name: &str) -> Vec<String> {
        let path = format!(
            "{}/../acp/fixtures/omp-18.3.1/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::read_to_string(&path)
            .expect(&path)
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The child's `counted` USD meter in nanos (0 when none).
    async fn usd_of(rig: &Rig, child: SessionId) -> u64 {
        rig.store.session_cost(child).await.unwrap().map_or(0, |c| {
            c.total
                .returned
                .iter()
                .find(|m| m.currency == "USD")
                .map_or(0, |m| m.nanos)
        })
    }

    async fn child_rows(rig: &Rig, child: SessionId) -> Vec<(ChatRole, String, Vec<String>)> {
        rig.store
            .messages(child)
            .await
            .unwrap()
            .into_iter()
            .map(|(_, m)| {
                (
                    m.role,
                    crate::loop_::text_of(&m.content),
                    m.content
                        .tool_calls()
                        .iter()
                        .map(|c| c.fn_name.clone())
                        .collect(),
                )
            })
            .collect()
    }

    /// 141 R1 T1 + T2 (the common omp case: background spawn, the parent
    /// answers first, feed 1 falls silent): the child's transcript comes from
    /// the tail — its `read` call, its per-turn `usage.cost.total` as the
    /// `counted` meter — and when omp completes it (sidecar first, the yield
    /// entries a moment later) the tail still drains to EOF: the yield call
    /// and result land, the cursor reaches the end, the meter is the full
    /// 0.12128025 USD.
    #[tokio::test]
    async fn omp_tail_drains_after_completion_and_meters_counted_cost() {
        use agent_client_protocol::v1::schema::Implementation;
        let (home, art) = omp_home();
        let frame = |name: &str| -> serde_json::Value {
            let path = format!(
                "{}/../acp/fixtures/omp-18.3.1/task.{name}.json",
                env!("CARGO_MANIFEST_DIR")
            );
            let mut v: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).expect(&path)).unwrap();
            v["params"]["sessionId"] = json!("s1");
            v
        };
        let h = home.path().to_path_buf();
        let mut rig = Rig::build(
            Duration::from_secs(3600),
            Vec::new(),
            Some(Implementation::new("oh-my-pi", "18.3.1")),
            move |c| c.omp_home = h,
            true,
        )
        .await;
        rig.input("spawn readers, do not wait").await;
        let (id, _) = rig.fake.prompt().await;
        rig.fake.send(frame("completed_stale"));
        rig.fake.end_turn(&id);
        let events = rig
            .until(|e| matches!(changed(e), Some((_, "ReadB", _))))
            .await;
        let (read_a, ..) = events
            .iter()
            .find_map(|e| changed(e).filter(|(_, n, _)| *n == "ReadA"))
            .unwrap();
        assert_eq!(usd_of(&rig, read_a).await, 0);

        // The transcript through the `read` result; nothing more on the wire.
        let lines = omp_fixture_lines("ReadA.jsonl");
        let path = art.join("ReadA.jsonl");
        std::fs::write(&path, format!("{}\n", lines[..9].join("\n"))).unwrap();
        let events = rig
            .until(
                |e| matches!(e, AgentEvent::ToolCallFinished { session, .. } if *session == read_a),
            )
            .await;
        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::ToolCallStarted { session, name, .. } if *session == read_a && name == "read")),
            "{events:?}"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(changed(e), Some((c, _, ObservedState::Running)) if c == read_a)),
            "{events:?}"
        );
        assert_eq!(
            usd_of(&rig, read_a).await,
            114_902_500,
            "the first turn's cost.total"
        );

        // 141 R3 T10: feed 1 is silent, so the tail's counts fill the detail.
        let o = rig
            .observed(ObservedSource::OmpTask, "ReadA")
            .await
            .observed
            .unwrap();
        assert_eq!(o.detail["toolCount"], 1, "{:?}", o.detail);
        assert_eq!(o.detail["tokens"], 4 + 77 + 8881, "{:?}", o.detail);
        assert_eq!(o.detail["contextTokens"], 8962, "{:?}", o.detail);

        // omp finishes the job: the yield call lands, then the sidecar (the
        // terminal transition), and only then the yield's result — 141 R3 T7:
        // the late result still finishes the stored call.
        std::fs::write(&path, format!("{}\n", lines[..11].join("\n"))).unwrap();
        rig.until(|e| matches!(e, AgentEvent::ToolCallStarted { session, call_id, .. } if *session == read_a && call_id == "toolu_01CcxeBFS3rftpne67JPvF8V"))
            .await;
        std::fs::write(art.join("ReadA.md"), "alpha line one\n").unwrap();
        rig.until(|e| matches!(changed(e), Some((c, _, ObservedState::Completed)) if c == read_a))
            .await;
        std::fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
        let events = rig
            .until(|e| matches!(e, AgentEvent::ToolCallFinished { session, call_id, .. } if *session == read_a && call_id == "toolu_01CcxeBFS3rftpne67JPvF8V"))
            .await;
        assert!(
            !events.iter().any(|e| matches!(changed(e), Some((c, _, s)) if c == read_a && s != ObservedState::Completed)),
            "completed stays completed: {events:?}"
        );
        assert_eq!(
            rig.store.observed_cursor(read_a).await.unwrap(),
            Some(std::fs::metadata(&path).unwrap().len()),
            "the tail reached EOF after completion"
        );
        assert_eq!(
            usd_of(&rig, read_a).await,
            121_280_250,
            "both turns' cost.total, high-water"
        );
        let rows = child_rows(&rig, read_a).await;
        assert!(
            rows.iter().any(|(_, _, calls)| calls == &["yield"]),
            "{rows:?}"
        );
        assert!(
            !rows
                .iter()
                .any(|(r, t, calls)| *r == ChatRole::Assistant && t.is_empty() && calls.is_empty()),
            "no empty assistant rows: {rows:?}"
        );
        let yield_result: Vec<String> = rig
            .store
            .messages(read_a)
            .await
            .unwrap()
            .iter()
            .flat_map(|(_, m)| m.content.tool_responses())
            .filter(|r| r.call_id == "toolu_01CcxeBFS3rftpne67JPvF8V")
            .map(|r| r.content.clone())
            .collect();
        assert_eq!(
            yield_result,
            ["Result submitted."],
            "the late result replaced the placeholder"
        );
        let o = rig
            .observed(ObservedSource::OmpTask, "ReadA")
            .await
            .observed
            .unwrap();
        assert_eq!(o.detail["toolCount"], 2, "{:?}", o.detail);
    }

    /// 141 R1 T5: the engine restarts while an omp child is mid-tool; omp
    /// died with the old engine, aborted the job (`toolResult "Command
    /// aborted"`, assistant `stopReason: aborted`) and left a zero-byte
    /// `.md`. The resumed harness actor first marks the stored row `unknown`
    /// (lost contact), then the tail settles it `cancelled` — never
    /// `completed`.
    #[tokio::test]
    async fn aborted_omp_child_is_cancelled_not_completed_after_a_restart() {
        use agent_client_protocol::v1::schema::Implementation;
        let (home, art) = omp_home();
        let h = home.path().to_path_buf();
        let mut rig = Rig::build(
            Duration::from_secs(3600),
            Vec::new(),
            Some(Implementation::new("oh-my-pi", "18.3.1")),
            move |c| c.omp_home = h,
            true,
        )
        .await;
        rig.warm().await;
        // A row the previous engine life wrote: running when it died.
        let mut up =
            crate::store::ObservedUpsert::new(rig.session, ObservedSource::OmpTask, "SlowA");
        up.name = Some("SlowA");
        up.state = Some(ObservedState::Running);
        let (slow_a, _) = rig.store.upsert_observed(up).await.unwrap();
        // …and the transcript it had tailed so far: the `bash` call, stored
        // without its result (141 R3 T7 case B); the cursor sits after the
        // `tool_execution_start` entry.
        rig.store
            .append(
                slow_a,
                &ChatMessage::from(vec![genai::chat::ToolCall {
                    call_id: "toolu_01TywjeFAqDnYMUonKBZbjxT".into(),
                    fn_name: "bash".into(),
                    fn_arguments: json!({"command": "sleep 50"}),
                    thought_signatures: None,
                }]),
            )
            .await
            .unwrap();
        let lines = omp_fixture_lines("SlowA.aborted.jsonl");
        std::fs::write(art.join("SlowA.jsonl"), format!("{}\n", lines.join("\n"))).unwrap();
        let tailed: u64 = lines[..5].iter().map(|l| l.len() as u64 + 1).sum();
        rig.store.set_observed_cursor(slow_a, tailed).await.unwrap();
        std::fs::write(art.join("SlowA.md"), "").unwrap();
        rig.actor.tell(Shutdown).await.unwrap();
        rig.actor.wait_for_shutdown().await;

        // Boot resumes the harness: a new actor on the same row.
        let (mut fake, dialer) = Fake::new();
        let mut child = AcpChild::new(
            rig.session,
            "omp".into(),
            Transport::Dial(dialer),
            rig.rt.data_dir.clone(),
            None,
            None,
            None,
            None,
            None,
            Duration::from_secs(60),
            rig.store.clone(),
            rig.rt.clone(),
            Default::default(),
            Vec::new(),
        );
        child.remote = false;
        child.omp_home = home.path().to_path_buf();
        let actor = AcpChild::spawn(child);
        fake.handshake(Vec::new(), Some(Implementation::new("oh-my-pi", "18.3.1")))
            .await;
        let events = rig
            .until(|e| matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. } if *session == slow_a && stop_reason == "cancelled"))
            .await;
        let states: Vec<ObservedState> = events
            .iter()
            .filter_map(|e| changed(e).filter(|(c, ..)| *c == slow_a).map(|(_, _, s)| s))
            .collect();
        assert_eq!(states.first(), Some(&ObservedState::Unknown), "{states:?}");
        assert_eq!(states.last(), Some(&ObservedState::Cancelled), "{states:?}");
        assert!(!states.contains(&ObservedState::Completed), "{states:?}");
        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::ToolCallFinished { session, output, is_error: true, .. } if *session == slow_a && output.contains("Command aborted"))),
            "{events:?}"
        );
        let row = rig.observed(ObservedSource::OmpTask, "SlowA").await;
        let o = row.observed.unwrap();
        assert_eq!(o.state, ObservedState::Cancelled);
        assert_eq!(o.stop.as_deref(), Some("aborted"));
        // 141 R3 T7: the drained `Command aborted` finished the stored call.
        let results: Vec<String> = rig
            .store
            .messages(slow_a)
            .await
            .unwrap()
            .iter()
            .flat_map(|(_, m)| m.content.tool_responses())
            .filter(|r| r.call_id == "toolu_01TywjeFAqDnYMUonKBZbjxT")
            .map(|r| r.content.clone())
            .collect();
        assert_eq!(results, ["ERROR: Command aborted"]);
        assert_eq!(
            rig.store.observed_cursor(slow_a).await.unwrap(),
            Some(std::fs::metadata(art.join("SlowA.jsonl")).unwrap().len())
        );
        actor.tell(Shutdown).await.unwrap();
    }

    /// 141 R4 (T2 follow-through): the tail's per-child cost sum lives in
    /// memory. A resumed engine re-attaches at the stored cursor; were the
    /// sum to restart at 0, a post-restart turn would report less than the
    /// stored high-water (under-count, `lower_total` coverage) until the
    /// partial sum caught up. The sum is rebuilt from the transcript before
    /// the cursor, so the meter reads a + b + c — no lower, no higher.
    #[tokio::test]
    async fn omp_tail_cost_survives_an_engine_restart() {
        use agent_client_protocol::v1::schema::Implementation;
        let (home, art) = omp_home();
        let h = home.path().to_path_buf();
        let mut rig = Rig::build(
            Duration::from_secs(3600),
            Vec::new(),
            Some(Implementation::new("oh-my-pi", "18.3.1")),
            move |c| c.omp_home = h,
            true,
        )
        .await;
        // Life 1: feed 1 announces ReadA (`counted`); the tail meters both
        // turns of the fixture (a = 0.1149025, b = 0.00637775).
        rig.input("spawn readers, do not wait").await;
        let (id, _) = rig.fake.prompt().await;
        let path = format!(
            "{}/../acp/fixtures/omp-18.3.1/task.completed_stale.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut frame: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect(&path)).unwrap();
        frame["params"]["sessionId"] = json!("s1");
        rig.fake.send(frame);
        rig.fake.end_turn(&id);
        let events = rig
            .until(|e| matches!(changed(e), Some((_, "ReadB", _))))
            .await;
        let (read_a, ..) = events
            .iter()
            .find_map(|e| changed(e).filter(|(_, n, _)| *n == "ReadA"))
            .unwrap();
        let lines = omp_fixture_lines("ReadA.jsonl");
        let jsonl = art.join("ReadA.jsonl");
        std::fs::write(&jsonl, format!("{}\n", lines.join("\n"))).unwrap();
        rig.until(|e| matches!(e, AgentEvent::ToolCallFinished { session, call_id, .. } if *session == read_a && call_id == "toolu_01CcxeBFS3rftpne67JPvF8V"))
            .await;
        assert_eq!(usd_of(&rig, read_a).await, 121_280_250, "a + b");
        let eof = std::fs::metadata(&jsonl).unwrap().len();
        assert_eq!(rig.store.observed_cursor(read_a).await.unwrap(), Some(eof));
        rig.actor.tell(Shutdown).await.unwrap();
        rig.actor.wait_for_shutdown().await;

        // Life 2: a new actor on the same row re-attaches at the stored cursor.
        let (mut fake, dialer) = Fake::new();
        let mut child = AcpChild::new(
            rig.session,
            "omp".into(),
            Transport::Dial(dialer),
            rig.rt.data_dir.clone(),
            None,
            None,
            None,
            None,
            None,
            Duration::from_secs(60),
            rig.store.clone(),
            rig.rt.clone(),
            Default::default(),
            Vec::new(),
        );
        child.remote = false;
        child.omp_home = home.path().to_path_buf();
        let actor = AcpChild::spawn(child);
        fake.handshake(Vec::new(), Some(Implementation::new("oh-my-pi", "18.3.1")))
            .await;
        rig.until(|e| matches!(changed(e), Some((c, _, ObservedState::Unknown)) if c == read_a))
            .await;
        // Turn c (0.01 USD) lands after the restart.
        let c = json!({"type": "message", "id": "c0ffee01", "parentId": "8c94f215", "timestamp": "2026-10-08T10:54:00.000Z", "message": {
            "role": "assistant", "content": [{"type": "text", "text": "alpha line one"}], "api": "anthropic-messages",
            "provider": "anthropic", "model": "claude-fable-5-1", "stopReason": "stop",
            "usage": {"input": 3, "output": 7, "cacheRead": 9000, "cacheWrite": 0, "totalTokens": 9010,
                      "cost": {"input": 0.0, "output": 0.0, "cacheRead": 0.0, "cacheWrite": 0.0, "total": 0.01}}}});
        let mut all = lines.clone();
        all.push(c.to_string());
        std::fs::write(&jsonl, format!("{}\n", all.join("\n"))).unwrap();
        rig.until(|e| matches!(e, AgentEvent::TextDelta { session, text, .. } if *session == read_a && &**text == "alpha line one"))
            .await;
        assert_eq!(
            usd_of(&rig, read_a).await,
            131_280_250,
            "a + b + c: nothing lost to the restart, nothing counted twice"
        );
        assert_eq!(
            rig.store.observed_cursor(read_a).await.unwrap(),
            Some(std::fs::metadata(&jsonl).unwrap().len())
        );
        actor.tell(Shutdown).await.unwrap();
    }

    // ---- 06 §8.6: steer on message, nudge --------------------------------

    use crate::communication::{PeerScope, Policy};
    use crate::store::communication::AcceptExchange;

    fn steering(window_ms: u64, nudge_ms: Option<u64>, max_nudges: u32) -> acp::Steer {
        acp::Steer {
            mode: acp::SteerMode::Interrupt,
            window: Duration::from_millis(window_ms),
            nudge_after: nudge_ms.map(Duration::from_millis),
            max_nudges,
        }
    }

    async fn steered(steer: acp::Steer) -> Rig {
        Rig::tuned(Duration::from_secs(3600), move |c| c.steer = steer, true).await
    }

    impl Rig {
        /// A peer message accepted in the store and offered to the child
        /// as the supervisor offers it (50 §7).
        async fn peer(&self, body: &str) {
            let mut policy = Policy::new(true, "test");
            policy.record_root(self.session, PeerScope::Owner).unwrap();
            let generation = policy.generation(self.session).unwrap();
            let recipient = format!("session:{}", self.session);
            let receipt = self
                .store
                .accept_exchange(&AcceptExchange {
                    sender: "session:parent",
                    recipient: &recipient,
                    sender_session: None,
                    recipient_session: Some(self.session),
                    request_id: None,
                    reply_to: None,
                    request_scope: None,
                    generation: i64::try_from(generation.revision()).unwrap(),
                    body,
                })
                .await
                .unwrap();
            let record = self
                .store
                .peer_record(self.session, receipt.id)
                .await
                .unwrap()
                .unwrap();
            self.actor
                .ask(PeerInput {
                    record,
                    generation,
                    ticket: InputTicket { id: 0, epoch: 0 },
                    request_scope: None,
                    isolated: false,
                    reply_expected: false,
                })
                .await
                .unwrap();
        }

        /// The client sends nothing for `d`.
        async fn silent(&mut self, d: Duration) {
            if let Ok(Some(m)) = tokio::time::timeout(d, self.fake.from_client.recv()).await {
                panic!("unexpected client message: {m}");
            }
        }

        /// The next client message is `session/cancel` on the child's own session.
        async fn cancelled(&mut self) {
            let m = self.fake.next().await;
            assert_eq!(m["method"], "session/cancel", "{m}");
            assert_eq!(m["params"]["sessionId"], "s1", "{m}");
        }
    }

    fn started(events: &[AgentEvent]) -> usize {
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::TurnStarted { .. }))
            .count()
    }

    /// 06 §8.6: a peer message for a child mid-turn goes in through the Stop
    /// path's `session/cancel` after the window; the cancelled response
    /// re-prompts the same turn with the message under the steer note. The
    /// interrupted turn reports nothing: one `TurnStarted`, one
    /// `TurnFinished` (`end_turn`, never `cancelled`), no error, the session
    /// running throughout; the partial output stays ahead of the message row.
    #[tokio::test]
    async fn peer_message_mid_turn_cancels_and_reprompts_the_same_turn() {
        let mut rig = steered(steering(50, None, 1)).await;
        rig.input("build it").await;
        let (first, _) = rig.fake.prompt().await;
        rig.fake.update(chunk("waiting for the lock"));
        let mut events = rig
            .until(|e| matches!(e, AgentEvent::TextDelta { .. }))
            .await;
        rig.peer("lock is free, go").await;
        rig.cancelled().await;
        rig.fake
            .respond(&first, PromptResponse::new(StopReason::Cancelled));
        let (second, text) = rig.fake.prompt().await;
        assert!(
            text.starts_with(&format!("<runtime>{STEER_NOTE}</runtime>\n")),
            "{text}"
        );
        assert!(text.contains("lock is free, go"), "{text}");
        assert!(rig.actor.ask(IsRunning).await.unwrap(), "the turn is open");
        rig.fake.update(chunk("built"));
        rig.fake.end_turn(&second);
        events.extend(rig.until_finished().await);
        assert_eq!(stop_reasons(&events), ["end_turn"], "{events:?}");
        assert!(errors(&events).is_empty(), "{events:?}");
        assert_eq!(started(&events), 1, "{events:?}");
        assert!(!rig.actor.ask(IsRunning).await.unwrap());
        let rows = rig.rows().await;
        assert_eq!(rows.len(), 4, "{rows:?}");
        assert_eq!(rows[0], (ChatRole::User, "build it".into()));
        assert_eq!(
            rows[1],
            (ChatRole::Assistant, "waiting for the lock".into())
        );
        assert_eq!(rows[2].0, ChatRole::User);
        assert!(rows[2].1.contains("lock is free, go"), "{rows:?}");
        assert_eq!(rows[3], (ChatRole::Assistant, "built".into()));
    }

    /// 06 §8.6: two messages inside the window are one interrupt — one
    /// `session/cancel`, one prompt carrying both in order, then nothing.
    #[tokio::test]
    async fn messages_inside_the_window_share_one_interrupt() {
        let mut rig = steered(steering(300, None, 1)).await;
        rig.input("build it").await;
        let (first, _) = rig.fake.prompt().await;
        rig.peer("first note").await;
        rig.peer("second note").await;
        rig.cancelled().await;
        rig.fake
            .respond(&first, PromptResponse::new(StopReason::Cancelled));
        let (second, text) = rig.fake.prompt().await;
        let (a, b) = (
            text.find("first note").expect("first"),
            text.find("second note").expect("second"),
        );
        assert!(a < b, "{text}");
        rig.fake.end_turn(&second);
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["end_turn"], "{events:?}");
        rig.silent(Duration::from_millis(500)).await;
        let users = rig
            .rows()
            .await
            .into_iter()
            .filter(|(r, _)| *r == ChatRole::User)
            .count();
        assert_eq!(users, 3, "the opener and both messages");
    }

    /// 06 §8.6: `steer: queue` keeps the pre-steer behaviour — nothing is
    /// sent while the turn runs; the message is the next prompt, plain.
    #[tokio::test]
    async fn queue_mode_keeps_the_message_until_the_turn_ends() {
        let mut rig = steered(acp::Steer {
            mode: acp::SteerMode::Queue,
            ..steering(50, None, 1)
        })
        .await;
        rig.input("build it").await;
        let (first, _) = rig.fake.prompt().await;
        rig.peer("later").await;
        rig.silent(Duration::from_millis(300)).await;
        rig.fake.end_turn(&first);
        assert_eq!(stop_reasons(&rig.until_finished().await), ["end_turn"]);
        let (_, text) = rig.fake.prompt().await;
        assert!(
            text.contains("later") && !text.contains(STEER_NOTE),
            "{text}"
        );
    }

    /// Every steer path logs its resolved mode: in `SteerMode::Queue` (such as
    /// Antigravity `agy` by default), arriving mid-turn peer input logs
    /// `"steer: queued until turn end"` with `mode = "queue"` rather than
    /// returning silently.
    #[tokio::test]
    async fn queue_mode_logs_steer_queued_until_turn_end() {
        use std::fmt::Write as _;
        use std::sync::{Mutex, OnceLock};
        use tracing::field::{Field, Visit};
        use tracing::span::{Attributes, Id, Record};
        use tracing::{Event, Metadata, Subscriber};

        #[derive(Default)]
        struct FieldFmt(String);
        impl Visit for FieldFmt {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                let _ = write!(self.0, "{}={value:?} ", field.name());
            }
            fn record_str(&mut self, field: &Field, value: &str) {
                let _ = write!(self.0, "{}={value} ", field.name());
            }
        }

        struct GlobalCapture;
        static CAPTURED: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
        impl Subscriber for GlobalCapture {
            fn enabled(&self, _: &Metadata<'_>) -> bool {
                true
            }
            fn max_level_hint(&self) -> Option<tracing::metadata::LevelFilter> {
                Some(tracing::metadata::LevelFilter::INFO)
            }
            fn new_span(&self, _: &Attributes<'_>) -> Id {
                Id::from_u64(1)
            }
            fn record(&self, _: &Id, _: &Record<'_>) {}
            fn record_follows_from(&self, _: &Id, _: &Id) {}
            fn event(&self, event: &Event<'_>) {
                if let Some(buf) = CAPTURED.get() {
                    let mut fmt = FieldFmt::default();
                    event.record(&mut fmt);
                    buf.lock().unwrap().push(fmt.0);
                }
            }
            fn enter(&self, _: &Id) {}
            fn exit(&self, _: &Id) {}
        }

        let buf = CAPTURED.get_or_init(|| Mutex::new(Vec::new()));
        let _ = tracing::subscriber::set_global_default(GlobalCapture);
        tracing::callsite::rebuild_interest_cache();

        let entry: acp::Entry = serde_yaml::from_str(
            "command: /opt/homebrew/bin/agy
args: [acp]
description: Antigravity CLI 1.5.20
reports:
  permission: true
  turn_end: true
  session_load: true
",
        )
        .unwrap();
        let steer = entry.steer_for(Some("agy"));
        assert_eq!(steer.mode, acp::SteerMode::Queue);

        let mut rig = Rig::tuned(
            Duration::from_secs(3600),
            move |c| {
                c.name = "agy".into();
                c.steer = steer;
            },
            true,
        )
        .await;
        rig.input("build it").await;
        let (first, _) = rig.fake.prompt().await;
        rig.peer("check in").await;

        let sid = format!("session={}", rig.session);
        let captured = buf.lock().unwrap().clone();
        assert!(
            captured.iter().any(|line| line.contains(&sid)
                && line.contains("harness=agy")
                && line.contains("mode=queue")
                && line.contains("steer: queued until turn end")),
            "expected queue-mode steer log line for {sid}, got: {captured:#?}"
        );

        rig.fake.end_turn(&first);
        assert_eq!(stop_reasons(&rig.until_finished().await), ["end_turn"]);
        let (_, text) = rig.fake.prompt().await;
        assert!(text.contains("check in"), "{text}");
    }

    /// 06 §8.6: a steer prompt that draws no streaming within
    /// `nudge_after` is nudged once — `session/cancel`, then the same turn
    /// re-prompted with the nudge note — and after the cap one `Error`
    /// says so and nothing more is sent; the turn still ends normally.
    #[tokio::test]
    async fn silent_harness_gets_one_nudge_then_an_error() {
        let mut rig = steered(steering(50, Some(300), 1)).await;
        rig.input("build it").await;
        let (first, _) = rig.fake.prompt().await;
        rig.peer("ping").await;
        rig.cancelled().await;
        rig.fake
            .respond(&first, PromptResponse::new(StopReason::Cancelled));
        let (second, _) = rig.fake.prompt().await;
        let silent_from = Instant::now();
        rig.cancelled().await;
        assert!(silent_from.elapsed() >= Duration::from_millis(300));
        rig.fake
            .respond(&second, PromptResponse::new(StopReason::Cancelled));
        let (third, text) = rig.fake.prompt().await;
        assert_eq!(text.trim_end(), format!("<runtime>{NUDGE_NOTE}</runtime>"));
        let events = rig.until(|e| matches!(e, AgentEvent::Error { .. })).await;
        let notes = errors(&events);
        assert!(notes[0].contains("not nudging again"), "{notes:?}");
        assert!(stop_reasons(&events).is_empty(), "{events:?}");
        rig.silent(Duration::from_millis(800)).await;
        rig.fake.end_turn(&third);
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["end_turn"], "{events:?}");
        assert!(errors(&events).is_empty(), "one error only: {events:?}");
    }

    /// 06 §8.6 + §8.3: a harness still unwinding the cancel refuses the
    /// steer prompt as busy; the busy retry sends the same text again and
    /// the turn runs on.
    #[tokio::test]
    async fn busy_refusal_after_the_steer_cancel_is_retried() {
        let mut rig = steered(steering(50, None, 1)).await;
        rig.input("build it").await;
        let (first, _) = rig.fake.prompt().await;
        rig.peer("go on").await;
        rig.cancelled().await;
        rig.fake
            .respond(&first, PromptResponse::new(StopReason::Cancelled));
        let (second, text) = rig.fake.prompt().await;
        rig.fake.busy(&second);
        let (third, again) = rig.fake.prompt().await;
        assert_eq!(again, text, "the steer prompt is retried as it was");
        rig.fake.update(chunk("on it"));
        rig.fake.end_turn(&third);
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["end_turn"], "{events:?}");
        let notes = errors(&events);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("still busy"), "{notes:?}");
    }

    /// 06 §8.6: a message while the harness works on its own (a
    /// continuation turn) cancels that work, closes the continuation
    /// (`harness_continued`, nothing to the parent) and opens a turn for
    /// the message under the steer note.
    #[tokio::test]
    async fn peer_message_during_a_continuation_cancels_and_opens_a_turn() {
        let mut rig = steered(steering(50, None, 1)).await;
        rig.warm().await;
        rig.fake.update(chunk("still at it"));
        rig.until(|e| matches!(e, AgentEvent::TextDelta { .. }))
            .await;
        rig.peer("new info").await;
        rig.cancelled().await;
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), [HARNESS_CONTINUED], "{events:?}");
        let (id, text) = rig.fake.prompt().await;
        assert!(
            text.starts_with(&format!("<runtime>{STEER_NOTE}</runtime>\n"))
                && text.contains("new info"),
            "{text}"
        );
        rig.fake.end_turn(&id);
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["end_turn"], "{events:?}");
        assert_eq!(started(&events), 1, "{events:?}");
    }

    /// 06 §8.6, 141 §5.4: a watch-only child takes no messages (the
    /// supervisor refuses them), so a steer is always the ACP child's own:
    /// `session/cancel` on its session id, and a running child the harness
    /// announced as cancellable (`cancel_session`, the child's Stop) is
    /// left to work.
    #[tokio::test]
    async fn steer_cancels_the_harness_session_not_its_watched_children() {
        let mut rig = steered(steering(50, None, 1)).await;
        rig.warm().await;
        let mut a = announce(ChildSource::Rfd, "sess_child_1", ChildState::Running);
        a.can_cancel = Some(true);
        rig.actor.tell(Update::Subagent(a)).await.unwrap();
        rig.until(|e| matches!(e, AgentEvent::TurnStarted { .. }))
            .await;
        rig.input("work").await;
        let (first, _) = rig.fake.prompt().await;
        rig.peer("msg").await;
        rig.cancelled().await;
        rig.fake
            .respond(&first, PromptResponse::new(StopReason::Cancelled));
        let (second, text) = rig.fake.prompt().await;
        assert!(text.contains("msg"), "{text}");
        rig.fake.end_turn(&second);
        rig.silent(Duration::from_millis(300)).await;
        let row = rig.observed(ObservedSource::Rfd, "sess_child_1").await;
        assert_eq!(row.observed.unwrap().state, ObservedState::Running);
    }

    #[tokio::test]
    async fn hook_activity_disarms_nudge_watch_and_publishes_harness_hook() {
        // Short 200 ms nudge watch: without activity, a peer message triggers a nudge cancel.
        let mut rig = steered(steering(50, Some(200), 1)).await;
        rig.warm().await;
        rig.peer("ping").await;
        let (first, _) = rig.fake.prompt().await;
        // Hook heartbeat arrives before 200 ms -> disarms nudge watch & publishes HarnessHook.
        rig.actor
            .ask(HookActivity {
                harness: "claude".into(),
                event: "PreToolUse".into(),
                summary: "tool=Bash".into(),
            })
            .await
            .unwrap();
        let ev = rig
            .until(|e| matches!(e, AgentEvent::HarnessHook { .. }))
            .await;
        match ev.last().unwrap() {
            AgentEvent::HarnessHook {
                session,
                harness,
                event,
                summary,
            } => {
                assert_eq!(*session, rig.session);
                assert_eq!(harness, "claude");
                assert_eq!(event, "PreToolUse");
                assert_eq!(summary, "tool=Bash");
            }
            other => panic!("expected HarnessHook, got {other:?}"),
        }
        // Wait past the 200 ms nudge window: no cancel/nudge should arrive.
        rig.silent(Duration::from_millis(350)).await;
        rig.fake.end_turn(&first);
        rig.until_finished().await;
    }

    fn tiny_png() -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut enc = png::Encoder::new(&mut bytes, 2, 2);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[255, 0, 0].repeat(4)).unwrap();
        drop(w);
        bytes
    }

    /// Lane P3b: `UserInput.files` are encoded as ACP `image` / `resource` /
    /// `resource_link` blocks according to `promptCapabilities`, falling back
    /// to a text note listing paths when unsupported, and persisted in the store.
    #[tokio::test]
    async fn acp_user_input_files_send_image_resource_link_and_fallback() {
        let files_dir = crate::test_dir("acp-files");
        let img = files_dir.path().join("pic.png");
        let txt = files_dir.path().join("note.txt");
        let bin = files_dir.path().join("blob.bin");
        std::fs::write(&img, tiny_png()).unwrap();
        std::fs::write(&txt, "hello attached text").unwrap();
        std::fs::write(&bin, b"\x00\x01\x02binary").unwrap();

        // Case A: image + embedded_context supported.
        let mut rig = Rig::tuned(Duration::from_secs(60), |_| {}, false).await;
        let caps = agent_client_protocol::v1::schema::PromptCapabilities::new()
            .image(true)
            .embedded_context(true);
        rig.fake.handshake_with_caps(Vec::new(), None, caps).await;
        rig.actor
            .tell(UserInput {
                channel: None,
                id: Some(InputId::new()),
                text: "check these".into(),
                files: vec![img.clone(), txt.clone(), bin.clone()],
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();
        let (id, blocks) = rig.fake.prompt_blocks().await;
        assert_eq!(blocks.len(), 4, "{blocks:?}");
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[0]["text"], "check these");
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["mimeType"], "image/png");
        assert!(!blocks[1]["data"].as_str().unwrap_or_default().is_empty());
        assert_eq!(blocks[2]["type"], "resource");
        assert_eq!(blocks[2]["resource"]["text"], "hello attached text");
        assert_eq!(blocks[3]["type"], "resource_link");
        assert_eq!(blocks[3]["name"], "blob.bin");
        rig.fake.end_turn(&id);
        rig.until_finished().await;

        let stored = rig.store.messages(rig.session).await.unwrap();
        assert!(!stored.is_empty(), "user message persisted");
        assert_eq!(stored[0].1.role, genai::chat::ChatRole::User);
        let has_binary = stored[0]
            .1
            .content
            .parts()
            .iter()
            .any(|p| matches!(p, genai::chat::ContentPart::Binary(_)));
        assert!(
            has_binary,
            "image persisted as binary part: {:?}",
            stored[0]
        );

        // Case B: neither image nor embedded_context supported -> text fallback.
        let mut rig2 = Rig::new(Duration::from_secs(60)).await;
        rig2.actor
            .tell(UserInput {
                channel: None,
                id: Some(InputId::new()),
                text: "fallback check".into(),
                files: vec![img.clone(), txt.clone()],
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();
        let (id2, blocks2) = rig2.fake.prompt_blocks().await;
        assert_eq!(blocks2.len(), 1, "{blocks2:?}");
        let body = blocks2[0]["text"].as_str().unwrap();
        assert!(body.contains("fallback check"), "{body}");
        assert!(body.contains("Attached files:"), "{body}");
        assert!(body.contains(&img.display().to_string()), "{body}");
        assert!(body.contains(&txt.display().to_string()), "{body}");
        rig2.fake.end_turn(&id2);
        rig2.until_finished().await;
    }

    /// Lane P3b: mid-turn `UserInput` respects steer mode (`Interrupt` cancels
    /// & reprompts the same turn; `defer: true` and `SteerMode::Queue` wait for
    /// the next turn) and emits `InputQueued` / `InputInjected`.
    #[tokio::test]
    async fn acp_user_input_steer_interrupt_defer_and_queue_modes() {
        let files_dir = crate::test_dir("acp-steer-files");
        let txt = files_dir.path().join("extra.txt");
        std::fs::write(&txt, "steer file body").unwrap();

        // 1) Interrupt mode, defer=false -> cancels active turn, reprompts same turn with file.
        let mut rig = Rig::tuned(
            Duration::from_secs(3600),
            |c| c.steer = steering(40, None, 1),
            false,
        )
        .await;
        rig.fake
            .handshake_with_caps(
                Vec::new(),
                None,
                agent_client_protocol::v1::schema::PromptCapabilities::new().embedded_context(true),
            )
            .await;
        rig.input("first").await;
        let (p1, _) = rig.fake.prompt().await;
        let start_evs = rig
            .until(|e| matches!(e, AgentEvent::TurnStarted { .. }))
            .await;
        let turn1 = start_evs
            .iter()
            .find_map(|e| match e {
                AgentEvent::TurnStarted { turn, .. } => Some(*turn),
                _ => None,
            })
            .unwrap();

        let steer_id = InputId::new();
        rig.actor
            .tell(UserInput {
                channel: None,
                id: Some(steer_id),
                text: "change course".into(),
                files: vec![txt.clone()],
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();
        let q_evs = rig
            .until(|e| matches!(e, AgentEvent::InputQueued { id, .. } if *id == steer_id))
            .await;
        assert!(q_evs.iter().any(|e| matches!(
            e,
            AgentEvent::InputQueued { id, defer: false, .. } if *id == steer_id
        )));

        rig.cancelled().await;
        rig.fake
            .respond(&p1, PromptResponse::new(StopReason::Cancelled));
        let (p2, blocks2) = rig.fake.prompt_blocks().await;
        let text2 = blocks2[0]["text"].as_str().unwrap();
        assert!(text2.contains(STEER_NOTE), "{text2}");
        assert!(text2.contains("change course"), "{text2}");
        assert!(
            blocks2
                .iter()
                .any(|b| b["type"] == "resource" && b["resource"]["text"] == "steer file body"),
            "attached file survived steer reprompt: {blocks2:?}"
        );
        rig.fake.end_turn(&p2);
        let done_evs = rig.until_finished().await;
        assert!(
            done_evs.iter().any(|e| matches!(
                e,
                AgentEvent::InputInjected { id, turn, .. } if *id == steer_id && *turn == turn1
            )),
            "InputInjected emitted on same turn: {done_evs:?}"
        );
        assert_eq!(started(&done_evs), 0, "no extra TurnStarted: {done_evs:?}");
        assert_eq!(stop_reasons(&done_evs), ["end_turn"], "{done_evs:?}");

        // 2) Interrupt mode, defer=true -> does NOT cancel active turn; opens next turn.
        rig.input("second").await;
        let (p3, _) = rig.fake.prompt().await;
        let defer_id = InputId::new();
        rig.actor
            .tell(UserInput {
                channel: None,
                id: Some(defer_id),
                text: "afterwards".into(),
                files: Vec::new(),
                ticket: None,
                scope: None,
                defer: true,
                origin: None,
            })
            .await
            .unwrap();
        let dq_evs = rig
            .until(|e| matches!(e, AgentEvent::InputQueued { id, .. } if *id == defer_id))
            .await;
        assert!(dq_evs.iter().any(|e| matches!(
            e,
            AgentEvent::InputQueued { id, defer: true, .. } if *id == defer_id
        )));
        rig.silent(Duration::from_millis(120)).await;
        rig.fake.end_turn(&p3);
        rig.until_finished().await;
        let (p4, text4) = rig.fake.prompt().await;
        assert_eq!(text4, "afterwards");
        rig.fake.end_turn(&p4);
        let evs4 = rig.until_finished().await;
        assert!(
            evs4.iter().any(|e| matches!(
                e,
                AgentEvent::InputInjected { id, .. } if *id == defer_id
            )),
            "{evs4:?}"
        );

        // 3) Queue mode, defer=false -> does NOT cancel active turn; opens next turn.
        let mut qrig = steered(acp::Steer {
            mode: acp::SteerMode::Queue,
            ..steering(40, None, 1)
        })
        .await;
        qrig.input("q-first").await;
        let (qp1, _) = qrig.fake.prompt().await;
        let q_id = InputId::new();
        qrig.actor
            .tell(UserInput {
                channel: None,
                id: Some(q_id),
                text: "q-next".into(),
                files: Vec::new(),
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();
        qrig.until(|e| matches!(e, AgentEvent::InputQueued { id, .. } if *id == q_id))
            .await;
        qrig.silent(Duration::from_millis(120)).await;
        qrig.fake.end_turn(&qp1);
        qrig.until_finished().await;
        let (qp2, qtext2) = qrig.fake.prompt().await;
        assert_eq!(qtext2, "q-next");
        qrig.fake.end_turn(&qp2);
        let qevs2 = qrig.until_finished().await;
        assert!(
            qevs2.iter().any(|e| matches!(
                e,
                AgentEvent::InputInjected { id, .. } if *id == q_id
            )),
            "{qevs2:?}"
        );
    }

    /// Lane P3b: `QueuedInputs` and `WithdrawInput` inspect and withdraw items
    /// from the ACP child queue, emitting `InputWithdrawn` and disarming any
    /// pending steer timer when no steerable input remains.
    #[tokio::test]
    async fn acp_withdraw_and_list_queued_over_child_queue() {
        let mut rig = steered(steering(150, None, 1)).await;
        rig.input("busy").await;
        let (p1, _) = rig.fake.prompt().await;

        let id1 = InputId::new();
        let id2 = InputId::new();
        let f1 = PathBuf::from("/tmp/sample-acp-withdraw.txt");
        rig.actor
            .tell(UserInput {
                channel: None,
                id: Some(id1),
                text: "first queued".into(),
                files: vec![f1.clone()],
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();
        rig.actor
            .tell(UserInput {
                channel: None,
                id: Some(id2),
                text: "second queued".into(),
                files: Vec::new(),
                ticket: None,
                scope: None,
                defer: true,
                origin: None,
            })
            .await
            .unwrap();

        let listed = rig.actor.ask(QueuedInputs).await.unwrap();
        assert_eq!(listed.len(), 2, "{listed:?}");
        assert_eq!(listed[0].id, id1);
        assert_eq!(listed[0].text, "first queued");
        assert_eq!(listed[0].files, vec![f1]);
        assert_eq!(listed[1].id, id2);
        assert_eq!(listed[1].text, "second queued");

        let removed = rig.actor.ask(WithdrawInput(id1)).await.unwrap();
        assert_eq!(removed, "first queued");
        rig.until(|e| matches!(e, AgentEvent::InputWithdrawn { id, .. } if *id == id1))
            .await;

        // Withdrawing the only steerable item disarmed the steer timer: no cancel fires.
        rig.silent(Duration::from_millis(250)).await;

        let again = rig.actor.ask(WithdrawInput(id1)).await;
        assert!(again.is_err(), "second withdraw must fail");

        let listed = rig.actor.ask(QueuedInputs).await.unwrap();
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0].id, id2);

        rig.fake.end_turn(&p1);
        rig.until_finished().await;
        let (p2, text2) = rig.fake.prompt().await;
        assert_eq!(text2, "second queued");
        rig.fake.end_turn(&p2);
        rig.until_finished().await;
    }

    /// `hold_queue` on an ACP child (same opt-in as the native loop): a Stop with it keeps the
    /// identified queued inputs out of the drain after the cancelled turn — no prompt goes out,
    /// they list `held` — and `ReleaseHeld` puts them back through `next`, in order. Withdraw
    /// (and so `QueueDiscardHeld`) finds a held input too.
    #[tokio::test]
    async fn acp_hold_queue_stop_holds_then_release_runs_in_order() {
        let mut rig = Rig::tuned(Duration::from_secs(60), |_| {}, true).await;
        rig.input("first").await;
        let (p1, text) = rig.fake.prompt().await;
        assert_eq!(text, "first");
        let ids = [InputId::new(), InputId::new()];
        for (id, text) in ids.iter().zip(["held A", "held B"]) {
            rig.actor
                .tell(UserInput {
                    channel: None,
                    id: Some(*id),
                    text: text.into(),
                    files: Vec::new(),
                    ticket: None,
                    scope: None,
                    defer: false,
                    origin: None,
                })
                .await
                .unwrap();
        }
        rig.actor
            .tell(CancelTurn {
                keep: None,
                drain_queue: false,
                hold_queue: true,
            })
            .await
            .unwrap();
        let m = rig.fake.next().await;
        assert_eq!(m["method"], "session/cancel", "{m}");
        rig.fake
            .respond(&p1, PromptResponse::new(StopReason::Cancelled));
        let events = rig.until_finished().await;
        assert_eq!(stop_reasons(&events), ["cancelled"], "{events:?}");
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::QueueHeld { ids: held, .. } if *held == ids
            )),
            "{events:?}"
        );
        // Nothing is prompted after the Stop, and both list as held.
        rig.silent(Duration::from_millis(250)).await;
        let listed = rig.actor.ask(QueuedInputs).await.unwrap();
        assert_eq!(
            listed.iter().map(|q| (q.id, q.held)).collect::<Vec<_>>(),
            [(ids[0], true), (ids[1], true)],
            "{listed:?}"
        );

        // Withdrawing one held input works like any queued one.
        assert_eq!(
            rig.actor.ask(WithdrawInput(ids[1])).await.unwrap(),
            "held B"
        );
        let listed = rig.actor.ask(QueuedInputs).await.unwrap();
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert!(listed[0].held && listed[0].id == ids[0]);

        // Release: the remaining one runs through the normal drain.
        assert_eq!(
            rig.actor.ask(ReleaseHeld::default()).await.unwrap(),
            [ids[0]]
        );
        let (p2, text2) = rig.fake.prompt().await;
        assert_eq!(text2, "held A");
        rig.fake.end_turn(&p2);
        let events = rig.until_finished().await;
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::InputInjected { id, .. } if *id == ids[0]
            )),
            "{events:?}"
        );
        assert!(rig.actor.ask(QueuedInputs).await.unwrap().is_empty());
    }

    /// `ReleaseHeld { ids: Some(..) }` on an ACP child: only those go, in held order; the
    /// rest stay held and the event carries only the released ids.
    #[tokio::test]
    async fn acp_release_subset_runs_only_those_in_held_order() {
        let mut rig = Rig::tuned(Duration::from_secs(60), |_| {}, true).await;
        rig.input("first").await;
        let (p1, _) = rig.fake.prompt().await;
        let ids = [InputId::new(), InputId::new(), InputId::new()];
        for (id, text) in ids.iter().zip(["held A", "held B", "held C"]) {
            rig.actor
                .tell(UserInput {
                    channel: None,
                    id: Some(*id),
                    text: text.into(),
                    files: Vec::new(),
                    ticket: None,
                    scope: None,
                    defer: false,
                    origin: None,
                })
                .await
                .unwrap();
        }
        rig.actor
            .tell(CancelTurn {
                keep: None,
                drain_queue: false,
                hold_queue: true,
            })
            .await
            .unwrap();
        let m = rig.fake.next().await;
        assert_eq!(m["method"], "session/cancel", "{m}");
        rig.fake
            .respond(&p1, PromptResponse::new(StopReason::Cancelled));
        rig.until_finished().await;
        rig.silent(Duration::from_millis(250)).await;

        let released = rig
            .actor
            .ask(ReleaseHeld {
                ids: Some(vec![ids[2], ids[0], InputId::new()]),
            })
            .await
            .unwrap();
        assert_eq!(
            released,
            [ids[0], ids[2]],
            "held order, not the order given"
        );
        // An ACP child prompts one input per turn: A first, then C; B is never prompted.
        let (p2, text2) = rig.fake.prompt().await;
        assert_eq!(text2, "held A", "A before C");
        rig.fake.end_turn(&p2);
        let mut events = rig.until_finished().await;
        let (p3, text3) = rig.fake.prompt().await;
        assert_eq!(text3, "held C");
        rig.fake.end_turn(&p3);
        events.extend(rig.until_finished().await);
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::QueueReleased { ids: got, .. } if *got == [ids[0], ids[2]]
            )),
            "{events:?}"
        );
        let listed = rig.actor.ask(QueuedInputs).await.unwrap();
        assert_eq!(
            listed.iter().map(|q| (q.id, q.held)).collect::<Vec<_>>(),
            [(ids[1], true)],
            "{listed:?}"
        );
    }

    /// Regression: on a freshly created root ACP session (e.g. `agy`, `claude-acp`,
    /// `codex`, `omp`, `opencode`), the first `send_input` arrives with a client
    /// `InputId` while `Harness::connect` is still in flight (`self.harness.is_none()`).
    /// It must NOT publish a spurious `InputQueued` (which caused UIs that already
    /// inserted an optimistic `markSent` bubble to render a second bubble on
    /// `InputInjected`), and a `user_message_chunk` echo from the ACP harness must
    /// never record a second user row.
    #[tokio::test]
    async fn acp_first_message_while_connecting_records_once_and_does_not_emit_input_queued() {
        let mut rig = Rig::tuned(Duration::from_secs(3600), |_| {}, false).await;

        let first_id = InputId::new();
        rig.actor
            .tell(UserInput {
                channel: None,
                id: Some(first_id),
                text: "hello first turn".into(),
                files: Vec::new(),
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();

        // A second input arriving while still connecting IS queued behind the first.
        let queued_second_id = InputId::new();
        rig.actor
            .tell(UserInput {
                channel: None,
                id: Some(queued_second_id),
                text: "still connecting second".into(),
                files: Vec::new(),
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();

        // Complete initialize + session/new as an Antigravity ACP server.
        rig.fake
            .handshake(
                Vec::new(),
                Some(agent_client_protocol::v1::schema::Implementation::new(
                    "Antigravity ACP Server",
                    "1.5.20",
                )),
            )
            .await;

        let (p1, text1) = rig.fake.prompt().await;
        assert_eq!(text1, "hello first turn");
        // Echo the user message back as `user_message_chunk` (allowed by ACP),
        // then stream the assistant reply and finish.
        rig.fake
            .update(SessionUpdate::UserMessageChunk(ContentChunk::new(
                ContentBlock::from("hello first turn"),
            )));
        rig.fake.update(chunk("OK"));
        rig.fake.end_turn(&p1);
        let evs1 = rig.until_finished().await;

        assert!(
            !evs1
                .iter()
                .any(|e| matches!(e, AgentEvent::InputQueued { id, .. } if *id == first_id)),
            "opening input while connecting must not emit InputQueued: {evs1:?}"
        );
        assert!(
            evs1.iter().any(
                |e| matches!(e, AgentEvent::InputQueued { id, .. } if *id == queued_second_id)
            ),
            "second input behind a pending opening input must still emit InputQueued: {evs1:?}"
        );
        assert_eq!(
            started(&evs1),
            1,
            "exactly one TurnStarted for turn 1: {evs1:?}"
        );

        // Drain the second turn that was queued behind turn 1.
        let (p2, text2) = rig.fake.prompt().await;
        assert_eq!(text2, "still connecting second");
        rig.fake
            .update(SessionUpdate::UserMessageChunk(ContentChunk::new(
                ContentBlock::from("still connecting second"),
            )));
        rig.fake.update(chunk("second OK"));
        rig.fake.end_turn(&p2);
        let evs2 = rig.until_finished().await;
        assert_eq!(
            started(&evs2),
            1,
            "exactly one TurnStarted for turn 2: {evs2:?}"
        );

        // Stored transcript must have exactly one user row per turn.
        let rows: Vec<(ChatRole, String)> = rig
            .store
            .messages(rig.session)
            .await
            .unwrap()
            .into_iter()
            .map(|(_, m)| (m.role, m.content.joined_texts().unwrap_or_default()))
            .collect();
        assert_eq!(
            rows,
            vec![
                (ChatRole::User, "hello first turn".into()),
                (ChatRole::Assistant, "OK".into()),
                (ChatRole::User, "still connecting second".into()),
                (ChatRole::Assistant, "second OK".into()),
            ]
        );
    }

    /// Usage-limit 429 prompt error on an ACP child parks until the parsed reset
    /// (`resets in 3h 12m`), exposes `TurnSuspended{reason: "usage_limit", resume_at}`,
    /// does not re-prompt early, and re-prompts `"continue where you left off"` once
    /// the mocked clock passes the reset.
    #[tokio::test]
    async fn acp_usage_limit_prompt_error_parks_and_reprompts_after_reset() {
        let t0 = 1_800_000_000_000u64;
        let reset_ms = (3 * 3600 + 12 * 60) * 1000;
        let expected_resume = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
            i64::try_from(t0 + reset_ms).unwrap(),
        )
        .unwrap();
        let clock = crate::clock::MockParkClock::new(t0);
        let clock_for_child = clock.clone();
        let mut rig = Rig::tuned(
            Duration::from_secs(30),
            move |c| {
                c.clock = clock_for_child;
            },
            true,
        )
        .await;

        rig.actor
            .tell(UserInput {
                channel: None,
                id: None,
                text: "do the task".into(),
                files: Vec::new(),
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();
        let (p1, text1) = rig.fake.prompt().await;
        assert_eq!(text1, "do the task");

        // Fail prompt with the observed OpenCode Go usage-limit 429 text.
        rig.fake.send(json!({
            "jsonrpc": "2.0",
            "id": p1,
            "error": {
                "code": -32000,
                "message": "429 OpenCode Go usage limit reached (5-hour, resets in 3h 12m)",
            }
        }));

        // Wait for TurnSuspended{usage_limit, resume_at}.
        let suspended = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match rig.events.recv().await {
                    Some(AgentEvent::TurnSuspended {
                        reason, resume_at, ..
                    }) => return (reason, resume_at),
                    Some(AgentEvent::TurnFinished { stop_reason, .. }) => {
                        panic!("turn must park instead of finishing early: {stop_reason}");
                    }
                    Some(_) => {}
                    None => panic!("event bus closed"),
                }
            }
        })
        .await
        .expect("TurnSuspended published");
        assert_eq!(suspended.0, crate::loop_::USAGE_LIMIT_REASON);
        assert_eq!(suspended.1, Some(expected_resume));

        // Advance 3h 11m: must NOT re-prompt before reset.
        clock.advance(Duration::from_secs(3 * 3600 + 11 * 60));
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(
            rig.fake.from_client.try_recv().is_err(),
            "must not re-prompt before parsed reset"
        );

        // Advance final 1m to 3h 12m: must emit TurnResumed and re-prompt "continue where you left off".
        clock.advance(Duration::from_secs(60));
        let (p2, text2) = rig.fake.prompt().await;
        assert_eq!(text2, USAGE_LIMIT_CONTINUE);
        rig.fake.update(chunk("resumed and finished"));
        rig.fake.end_turn(&p2);
        let evs = rig.until_finished().await;
        assert!(
            evs.iter().any(|e| matches!(
                e,
                AgentEvent::TurnResumed {
                    cause: crate::durability::ResumeCause::UsageLimit,
                    ..
                }
            )),
            "expected TurnResumed{{UsageLimit}}: {evs:?}"
        );
        assert!(
            evs.iter()
                .any(|e| matches!(e, AgentEvent::TurnFinished { stop_reason, .. } if stop_reason == "end_turn")),
            "expected clean TurnFinished: {evs:?}"
        );
    }

    /// omp surfaces assistant errors (including usage-limit 429s) via `session/update`
    /// (`AgentMessageChunk`) and resolves `session/prompt` with `Ok(end_turn)`.
    /// Verify `AcpChild` classifies that path too, parks until reset, and re-prompts.
    #[tokio::test]
    async fn acp_usage_limit_omp_session_update_parks_and_reprompts_after_reset() {
        let t0 = 1_800_000_000_000u64;
        let reset_ms = (3 * 3600 + 12 * 60) * 1000;
        let expected_resume = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
            i64::try_from(t0 + reset_ms).unwrap(),
        )
        .unwrap();
        let clock = crate::clock::MockParkClock::new(t0);
        let clock_for_child = clock.clone();
        let mut rig = Rig::tuned(
            Duration::from_secs(30),
            move |c| {
                c.clock = clock_for_child;
            },
            true,
        )
        .await;

        rig.actor
            .tell(UserInput {
                channel: None,
                id: None,
                text: "run omp task".into(),
                files: Vec::new(),
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();
        let (p1, _) = rig.fake.prompt().await;

        // Exact omp 19.3.0 wire behavior: error delivered via AgentMessageChunk, prompt resolves end_turn.
        rig.fake.update(chunk(
            "429 OpenCode Go usage limit reached (5-hour, resets in 3h 12m)... (type=GoUsageLimitError)",
        ));
        rig.fake.end_turn(&p1);

        let suspended = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match rig.events.recv().await {
                    Some(AgentEvent::TurnSuspended {
                        reason, resume_at, ..
                    }) => return (reason, resume_at),
                    Some(AgentEvent::TurnFinished { stop_reason, .. }) => {
                        panic!(
                            "omp update usage-limit must park instead of finishing: {stop_reason}"
                        );
                    }
                    Some(_) => {}
                    None => panic!("event bus closed"),
                }
            }
        })
        .await
        .expect("TurnSuspended published");
        assert_eq!(suspended.0, crate::loop_::USAGE_LIMIT_REASON);
        assert_eq!(suspended.1, Some(expected_resume));

        clock.advance(Duration::from_secs(3 * 3600 + 11 * 60));
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(
            rig.fake.from_client.try_recv().is_err(),
            "must not re-prompt before parsed reset"
        );

        clock.advance(Duration::from_secs(60));
        let (p2, text2) = rig.fake.prompt().await;
        assert_eq!(text2, USAGE_LIMIT_CONTINUE);
        rig.fake.update(chunk("completed after reset"));
        rig.fake.end_turn(&p2);
        let evs = rig.until_finished().await;
        assert!(
            evs.iter()
                .any(|e| matches!(e, AgentEvent::TurnFinished { stop_reason, .. } if stop_reason == "end_turn")),
            "{evs:?}"
        );
    }

    /// Kill switch (`pause_all` or `CancelTurn`) during an ACP usage-limit park
    /// prevents re-prompting even after the mocked clock passes the reset.
    #[tokio::test]
    async fn acp_usage_limit_kill_switch_prevents_reprompt() {
        let t0 = 1_800_000_000_000u64;
        let clock = crate::clock::MockParkClock::new(t0);
        let clock_for_child = clock.clone();
        let mut rig = Rig::tuned(
            Duration::from_secs(30),
            move |c| {
                c.clock = clock_for_child;
            },
            true,
        )
        .await;

        rig.actor
            .tell(UserInput {
                channel: None,
                id: None,
                text: "work".into(),
                files: Vec::new(),
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();
        let (p1, _) = rig.fake.prompt().await;
        rig.fake.send(json!({
            "jsonrpc": "2.0",
            "id": p1,
            "error": {
                "code": -32000,
                "message": "429 OpenCode Go usage limit reached (5-hour, resets in 3h 12m)",
            }
        }));
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if matches!(
                    rig.events.recv().await,
                    Some(AgentEvent::TurnSuspended { .. })
                ) {
                    break;
                }
            }
        })
        .await
        .expect("TurnSuspended");

        // Engage pause_all kill switch before reset.
        rig.rt
            .pause_all_gate()
            .set(runtime::PauseAll {
                paused: true,
                set_by: None,
                since_ms: None,
            })
            .unwrap();
        clock.advance(Duration::from_secs(4 * 3600));
        let evs = tokio::time::timeout(Duration::from_secs(5), rig.until_finished())
            .await
            .expect("kill switch must finish the parked ACP turn as cancelled");
        assert!(
            evs.iter().any(|e| matches!(
                e,
                AgentEvent::TurnFinished { stop_reason, .. } if stop_reason == "cancelled"
            )),
            "kill switch must cancel parked ACP turn: {evs:?}"
        );
        assert!(
            rig.fake.from_client.try_recv().is_err(),
            "must never re-prompt after kill switch"
        );
    }

    fn user_input(text: &str) -> UserInput {
        UserInput {
            channel: None,
            id: None,
            text: text.into(),
            files: Vec::new(),
            ticket: None,
            scope: None,
            defer: false,
            origin: None,
        }
    }

    /// Fail prompt `id` with a usage-limit 429 naming `resets in {reset}`.
    fn usage_limit_error(rig: &Rig, id: &serde_json::Value, reset: &str) {
        rig.fake.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32000,
                "message": format!("429 OpenCode Go usage limit reached (weekly, resets in {reset})"),
            }
        }));
    }

    /// The next `TurnSuspended.resume_at`; panics if the turn finishes instead.
    async fn next_resume_at(rig: &mut Rig) -> chrono::DateTime<chrono::Utc> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match rig.events.recv().await {
                    Some(AgentEvent::TurnSuspended { resume_at, .. }) => {
                        return resume_at.expect("usage_limit carries resume_at");
                    }
                    Some(AgentEvent::TurnFinished { stop_reason, .. }) => {
                        panic!("turn must park, not finish: {stop_reason}");
                    }
                    Some(_) => {}
                    None => panic!("event bus closed"),
                }
            }
        })
        .await
        .expect("TurnSuspended published")
    }

    async fn rig_at(t0: u64) -> (Rig, Arc<crate::clock::MockParkClock>) {
        let clock = crate::clock::MockParkClock::new(t0);
        let clock_for_child = clock.clone();
        let rig = Rig::tuned(
            Duration::from_secs(30),
            move |c| {
                c.clock = clock_for_child;
            },
            true,
        )
        .await;
        (rig, clock)
    }

    /// 01a25be2 (b): a reset 30 days out is a mis-parse, not a wait: the park
    /// is clamped to `CLAMPED_USAGE_LIMIT_PARK_MS`, never beyond 8 days.
    #[tokio::test]
    async fn acp_usage_limit_reset_30_days_out_parks_at_most_8_days() {
        let t0 = 1_800_000_000_000u64;
        let (mut rig, _clock) = rig_at(t0).await;
        rig.actor.tell(user_input("work")).await.unwrap();
        let (p1, _) = rig.fake.prompt().await;
        usage_limit_error(&rig, &p1, "30 days");
        let resume_at = next_resume_at(&mut rig).await;
        let parked_ms = u64::try_from(resume_at.timestamp_millis()).unwrap() - t0;
        assert!(
            parked_ms <= crate::loop_::MAX_USAGE_LIMIT_PARK_MS,
            "a 30-day reset must park at most 8 days, parked {parked_ms} ms"
        );
        assert_eq!(parked_ms, crate::loop_::CLAMPED_USAGE_LIMIT_PARK_MS);
    }

    /// 01a25be2 (b): a real weekly reset (79 h) is honoured in full.
    #[tokio::test]
    async fn acp_usage_limit_reset_79_hours_parks_79_hours() {
        let t0 = 1_800_000_000_000u64;
        let (mut rig, clock) = rig_at(t0).await;
        rig.actor.tell(user_input("work")).await.unwrap();
        let (p1, _) = rig.fake.prompt().await;
        usage_limit_error(&rig, &p1, "79h");
        let resume_at = next_resume_at(&mut rig).await;
        assert_eq!(
            u64::try_from(resume_at.timestamp_millis()).unwrap() - t0,
            79 * 3_600_000,
            "a 79 h reset parks for 79 h"
        );
        clock.advance(Duration::from_secs(79 * 3600));
        let (_, text) = rig.fake.prompt().await;
        assert_eq!(text, USAGE_LIMIT_CONTINUE);
    }

    /// 01a25be2 (e): the first park plus `MAX_USAGE_REPARKS` re-parks resume;
    /// the next usage-limit error fails the turn with a usage-limit error that
    /// names the reset, instead of parking forever.
    #[tokio::test]
    async fn acp_usage_limit_sixth_consecutive_repark_fails_the_turn() {
        let t0 = 1_800_000_000_000u64;
        let (mut rig, clock) = rig_at(t0).await;
        rig.actor.tell(user_input("work")).await.unwrap();
        let (mut p, _) = rig.fake.prompt().await;
        for n in 0..=MAX_USAGE_REPARKS {
            usage_limit_error(&rig, &p, "3h");
            next_resume_at(&mut rig).await;
            clock.advance(Duration::from_secs(3 * 3600));
            let (next, text) = rig.fake.prompt().await;
            assert_eq!(text, USAGE_LIMIT_CONTINUE, "re-prompt after park {n}");
            p = next;
        }
        usage_limit_error(&rig, &p, "3h");
        let evs = tokio::time::timeout(Duration::from_secs(5), rig.until_finished())
            .await
            .expect("the 6th re-park must fail the turn, not park");
        assert!(
            !evs.iter()
                .any(|e| matches!(e, AgentEvent::TurnSuspended { .. })),
            "no 7th park: {evs:?}"
        );
        assert_eq!(stop_reasons(&evs), ["error"], "{evs:?}");
        assert!(
            evs.iter().any(|e| matches!(
                e,
                AgentEvent::Error { message, .. }
                    if message.contains("usage limit") && message.contains("reset at")
            )),
            "usage-limit error naming the reset: {evs:?}"
        );
    }

    /// A turn that makes progress (a new tool call) after each resume is not
    /// stuck on a persisting limit: progress resets the re-park count, so more
    /// than `MAX_USAGE_REPARKS` re-parks with progress between them still park.
    #[tokio::test]
    async fn acp_usage_limit_progress_between_parks_resets_the_repark_cap() {
        let t0 = 1_800_000_000_000u64;
        let (mut rig, clock) = rig_at(t0).await;
        rig.actor.tell(user_input("work")).await.unwrap();
        let (mut p, _) = rig.fake.prompt().await;
        for n in 0..=MAX_USAGE_REPARKS + 1 {
            usage_limit_error(&rig, &p, "3h");
            next_resume_at(&mut rig).await;
            clock.advance(Duration::from_secs(3 * 3600));
            let (next, text) = rig.fake.prompt().await;
            assert_eq!(text, USAGE_LIMIT_CONTINUE, "re-prompt after park {n}");
            rig.fake.update(SessionUpdate::ToolCall(ToolCall::new(
                format!("c{n}"),
                "read",
            )));
            p = next;
        }
        usage_limit_error(&rig, &p, "3h");
        next_resume_at(&mut rig).await;
    }

    /// 01a25be2: the user's Stop during a park ends it at once as `cancelled`
    /// (the `usage_park` early exit in `CancelTurn`); the timer never re-prompts.
    #[tokio::test]
    async fn acp_usage_limit_stop_during_park_ends_the_park() {
        let t0 = 1_800_000_000_000u64;
        let (mut rig, clock) = rig_at(t0).await;
        rig.actor.tell(user_input("work")).await.unwrap();
        let (p1, _) = rig.fake.prompt().await;
        usage_limit_error(&rig, &p1, "3h 12m");
        next_resume_at(&mut rig).await;
        rig.actor
            .tell(CancelTurn {
                keep: None,
                drain_queue: false,
                hold_queue: false,
            })
            .await
            .unwrap();
        let evs = tokio::time::timeout(Duration::from_secs(5), rig.until_finished())
            .await
            .expect("Stop must end a parked ACP turn without waiting out the kill grace");
        assert_eq!(stop_reasons(&evs), ["cancelled"], "{evs:?}");
        clock.advance(Duration::from_secs(4 * 3600));
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(
            rig.fake.from_client.try_recv().is_err(),
            "a stopped park must never re-prompt"
        );
    }

    #[tokio::test]
    async fn agy_acp_reuses_live_session_for_usage_only_when_advertised() {
        use agent_client_protocol::v1::schema::{
            AvailableCommand, AvailableCommandsUpdate, Implementation,
        };

        // Case 1: `agy acp` advertises `usage` -> probes `/usage` silently over ACP
        // and populates `LimitsHub` without persisting any turn or messages.
        let hub = crate::limits::LimitsHub::default();
        let hub_clone = hub.clone();
        let mut rig = Rig::tuned(
            Duration::from_secs(60),
            move |c| {
                c.remote = false;
                c.limits = hub_clone;
            },
            false,
        )
        .await;
        // Handshake as Antigravity ACP Server 1.5.20 with tier metadata.
        let m = rig.fake.next().await;
        assert_eq!(m["method"], "initialize");
        let mut init = InitializeResponse::new(ProtocolVersion::V1);
        init.agent_info = Some(Implementation::new("Antigravity ACP Server", "1.5.20"));
        rig.fake.respond(&m["id"], init);
        let m = rig.fake.next().await;
        assert_eq!(m["method"], "session/new");
        let mut r =
            NewSessionResponse::new(agent_client_protocol::v1::schema::SessionId::new("s1"));
        r.meta = Some(
            serde_json::from_value(json!({
                "antigravity": { "tier": { "name": "Google AI Ultra", "id": "g1-ultra-tier" } }
            }))
            .unwrap(),
        );
        rig.fake.respond(&m["id"], r);

        // Advertise `/usage` in `available_commands_update`.
        rig.fake.update(SessionUpdate::AvailableCommandsUpdate(
            AvailableCommandsUpdate::new(vec![AvailableCommand::new(
                "usage",
                "Show context and quota usage",
            )]),
        ));

        let (id, text) = tokio::time::timeout(Duration::from_secs(5), rig.fake.prompt())
            .await
            .expect("expected silent ACP /usage prompt");
        assert_eq!(text, "/usage");
        rig.fake.update(chunk(
            "Gemini Models\tWeekly Limit Remaining\t77%\t2026-12-21T10:34:23Z\n\
             Gemini Models\tFive Hour Limit Remaining\t94%\t2026-12-16T14:36:13Z\n\
             Claude and GPT models\tWeekly Limit Remaining\t100%\t1970-01-01T00:00:00Z\n\
             Claude and GPT models\tFive Hour Limit Remaining\t100%\t1970-01-01T00:00:00Z\n",
        ));
        rig.fake.end_turn(&id);

        // Wait until `LimitsHub` receives the observation.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let snap = hub.snapshot();
            if let Some(row) = snap.providers.iter().find(|p| p.id == "agy:cli") {
                assert_eq!(row.source, "agy acp");
                assert_eq!(row.plan.as_deref(), Some("Google AI Ultra"));
                assert_eq!(row.windows.len(), 4);
                assert!((row.windows[0].used_fraction - 0.23).abs() < 1e-9);
                assert_eq!(row.windows[2].resets_at_ms, None);
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "agy:cli not populated"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(
            rig.rows().await.is_empty(),
            "silent ACP /usage probe must not pollute the chat transcript"
        );

        // Case 2: `agy acp` does NOT advertise `usage` -> must never send `/usage`.
        let hub2 = crate::limits::LimitsHub::default();
        let hub2_clone = hub2.clone();
        let mut rig2 = Rig::tuned(
            Duration::from_secs(60),
            move |c| {
                c.remote = false;
                c.limits = hub2_clone;
            },
            false,
        )
        .await;
        rig2.fake
            .handshake(
                vec![],
                Some(Implementation::new("Antigravity ACP Server", "1.5.20")),
            )
            .await;
        rig2.fake.update(SessionUpdate::AvailableCommandsUpdate(
            AvailableCommandsUpdate::new(vec![AvailableCommand::new(
                "compact",
                "Compact conversation",
            )]),
        ));
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            rig2.fake.from_client.try_recv().is_err(),
            "must NOT send session/prompt(/usage) when usage is not advertised"
        );
    }
}
