//! `Agents` supervisor: registered as [`crate::AGENT_ACTOR`]; owns one
//! session actor per live session, the sqlite store, the communication
//! [`Policy`] and peer routing (design docs 01 §2.3, 50): child results,
//! peer messages and finished jobs (14 §3, via `Settle::FinishedWithResult`)
//! are injected as [`UserInput`] / `PeerInput` into the addressee. It is also
//! the single continuation authority (47 §4): every input is admitted here
//! before routing, every runner reports its busy state, tools settle admitted
//! work here, and [`DecideYield`] is answered from that state alone.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use genai::adapter::AdapterKind;
use genai::chat::{BinarySource, ChatMessage, ChatRole, ContentPart};
use genai::resolver::{AuthData, Endpoint, ServiceTargetResolver};
use genai::{Client, ModelIden, ServiceTarget};
use kameo::actor::{ActorRef, Spawn};
use kameo::error::SendError;
use kameo::message::{Context, Message};
use models::{Catalog, Resolved};
use runtime::{InputId, Runtime, SessionId, TurnId};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use tokio::task::AbortHandle;
use tokio_util::sync::CancellationToken;
use tools::{
    ActivitySink, Admission, Admit, ApprovalId, ApprovalRequested, ApprovalResolved,
    DefaultHiddenCategories, HiddenGroups, InstallCommunicationAccess, JOBS_ACTOR, JobEvent,
    JobExit, JobId,
    JobKind, Jobs, ListPrompts, ListTools, Notice, REGISTRY_ACTOR, RearmReminder, RegisterActivity,
    RegisterPrompt, RegisterTool, ReminderEvent, RestoreAlwaysAsk, RestoreApprovals, RestoreHidden,
    Risk, SetCap, SetParent, SetPromoteAfter, Settle, ToolRegistry,
};
use uuid::Uuid;

use crate::communication::{
    AnswerPeerRequest, ChannelOrigin, CommunicationChanged, CommunicationState,
    DISCOVER_DEFAULT_LIMIT, DISCOVER_MAX_LIMIT, Generation, GetCommunication, GetPeerMessage,
    ListPeerMessages, ListPeers, MeshRefusal, PEER_TEXT_MAX, PeerActivity, PeerAddress,
    PeerConsumed, PeerDeliver, PeerDeliverError, PeerDelivered, PeerEnvelope, PeerInfo,
    PeerIntakeFailed, PeerKind, PeerLiveState, PeerMessageChanged, PeerMessagePage,
    PeerMessageState, PeerOrigin, PeerPage, PeerReceipt, PeerRecord, PeerRelationship, PeerScope,
    PeerState, PeerTurnFinished, PeerUplink, Policy, PolicyError, SetCommunication, SetPeerScope,
    SharedPolicy, WAITS_PER_HARNESS, WAITS_PER_SESSION, mesh as peer_mesh, network,
};

use crate::CostService;
#[cfg(not(target_os = "ios"))]
use crate::acp_child::{AcpChild, CancelObserved};
use crate::context::{
    ContextBreakdown, ContextEntry, ContextHistory, ContextOwner, ContextPiece, ContextRemoval,
    ContextSnapshot, ContextTarget, save_blob,
};
use crate::continuation::{
    ActorStopped, DecideYield, InputConsumed, InputDropped, InputOrigin, InputTicket, Ledger,
    SessionUnknown, TurnEntered, TurnReturned, YieldDecision,
};
use crate::endless::{
    Attached, Endless, EndlessConfig, MemoryMode, SessionMemory, SetMode, UnitFilter, ViewLine,
};
use crate::lifecycle::{
    Authorize, Authorized, CleanupStatus, CloseResult, CreateSession, LeaveSession, PrivateOwner,
    PrivateRoot, PrivateTrees, ResumePrivate, SessionOpen,
};
use crate::log_index::{LogConfig, LogIndex, LogIndexStatus};
use crate::loop_::{
    AllowedPeerInput, AllowedUserInput, CancelPeerScope, CancelTurn, CatalogChanged, CompactNow,
    CompactionOverride, ContextBreakdownNow, ContextHistoryNow, ContextItemsNow, GetToolset,
    HarvestNow, IsRunning, PEER_INTAKE, PassiveNote, PeerInput, PromoteFence, QueuedInputs,
    QuietInput, RedoTurn, ReleaseHeld, RemoveContextNow, ResetRuntimeNow, RestartTurn, ResumedTurn, Session,
    SessionState, SetBudgetNow, SetCompactionOverride, SetMemoryNow, SetPendingEffort, SetTalking,
    SetTitlePin, SetToolsetOverride, SuppressPeerInputs, SwitchModel, TrimTurn, UndoTurn,
    UserInput, WithdrawInput, prompt_blocks, text_of, user_text_of,
};
use crate::peers::{
    DiscoverPeersTool, ListModelsTool, Nodes, PeerMessageTool, SendMessageTool, SpawnSubagentTool,
    StopSubagentTool, WaitPeerTool, node_lines,
};
use crate::private::Scratch;
use crate::skills::{self, AddSkillTool, LoadSkillTool, RemoveSkillTool};
#[cfg(not(target_os = "ios"))]
use crate::skills::{AddSkillRepoTool, RemoveSkillRepoTool, SyncSkillsTool};
use crate::store::communication::{AcceptExchange, CommError};
use crate::store::{self, Epoch, Store};
use crate::user::{MessageUserTool, USER_ACTOR, UserChannels};
use crate::{
    AGENT_ACTOR, AddProvider, AddSkill, AgentConfig, AgentEvent, AgentInfo, AgentState,
    AncestorInfo, Ancestors, AppendDeskLedger, ArchiveSession, BroadcastOutcome, BroadcastReceipt,
    BroadcastRequest, BroadcastRow, BroadcastTargets, Cancel, CancelLogin, CancelScope,
    CellPromote, Compact, CompactStyle, ContextItems, DeleteSession, DeliverNote, Delivery,
    DeskSession, EditTurn, EscalateModel, ForkSession, ForkStream, GetCompactStyle,
    GetDefaultEffort, GetDefaultModel, GetEscalateModel, GetMaxSalvages, GetMaxToolRounds,
    GetPeerChainLimit, GetStreamIdle, GetSubagentModel, GetSubagentTimeout, GetTitleModel,
    GetTodos, GetVisionModel, Harvest, HistoryEntry, ListAgents, ListLogins, ListModels,
    ListProviders, ListQueued, ListSessions, ListSkills, LoadSession, LoadSkill, Loaded, Login,
    LoginFinished, LoginInfo, Logout, MarkDesk, ModelInfo, NewRootSession, NewSession,
    OwnerBroadcast, OwnerCreateSession, OwnerSendInput, OwnerSteer, OwnerUseSkill, PinSession,
    PinTitle, ProviderInfo, QueueDiscardHeld, QueueReleaseHeld, QueuedInput, ReadSession, Redo,
    RefreshProviderModels, RefreshedModels, Regenerate, RemoveContext, RemoveProvider, RemoveSkill,
    RenameSession, ResetRuntime, ResolveModel, SearchRefresh, SearchSessionPage, SendInput,
    SessionActivity, SessionContextBreakdown, SessionModel, SessionRead, SessionSummary,
    SetCompactStyle, SetCompaction, SetDeskFallback, SetDeskModel, SetDeskSuggestions, SetEffort,
    SetEscalateModel, SetMaxSalvages, SetMaxToolRounds, SetModel, SetPeerChainLimit, SetStreamIdle,
    SetSubagentModel, SetSubagentTimeout, SetTalk, SetTitleModel, SetToolset, SetVisionModel,
    ShowPrompt, SideCall, SideCallable, SideReply, SkillBody, SkillMeta, Steer, TALK_COALESCE_MS,
    TALK_PARK_CAP_MS, TalkLive, TrimAssistant, Undo, UseSkill, UserRenameSession, Withdraw,
    cost::CallKind, effort_of,
};
#[cfg(not(target_os = "ios"))]
use crate::{
    AcpLogin, AddAcp, AddSkillRepo, AwsProfiles, ListAcp, ListAwsProfiles, ListRegistry, ModelRole,
    Polish, PolishReply, RemoveAcp, RemoveSkillRepo, Rewrite, SetAwsProfile, SyncSkills, polish,
};
use crate::{
    AdvisorConfig, DurableStore, GetPolishModel, SessionCostQuery, SessionKind, SetPolishModel,
    SpendReportQuery, SubagentsConfig, TeardownEnvSession, UnloadSession,
};
use crate::{
    DeleteLogIndex, EndlessConfigChanged, EndlessFold, EndlessPause, EndlessRecall, EndlessRetry,
    EndlessZoom, EpochsSettings, EpochsSettingsChanged, GetEndlessSettings, GetEpochsSettings,
    GetLogIndexStatus, GetLogSettings, GetMemoryDefaults, LogConfigChanged, MemoryDefaultConfig,
    MemoryDefaults, MemoryDefaultsChanged, RebuildLogIndex, RenderMemoryView, SessionMemoryQuery,
    SetAgentCompactorModel, SetEndlessSettings, SetEpochsSettings, SetLogSettings,
    SetMemoryDefaults, SetSessionAgentTail, SetSessionCompactorModel, SetSessionMemory,
    SetSessionTail, SetSessionViewBytes,
};
use crate::{GetFavoriteModels, SetModelFavorite};
use crate::{GetSubagentEffort, SetDeskEffort, SetSubagentEffort, ValidateEffort};
use crate::{ListProjectStyles, SetProjectStyle, SetSessionProject, project};
use crate::{
    LocalServer, ProbeLocalServers, ProviderModel, ProviderModels, SetModelLimits, SummaryTest,
    TestSummaryCall,
};
use crate::{SessionEffort, SetSessionCompactorEffort};
use crate::{attach, clock, frame, repl, search, spill};
use tools::{
    CloseTree, CloseTreeAll, OpenTree, ParticipantsReady, Retention, SessionResources, TreeOpened,
};

// 109: handler bodies in their own files so the waves do not collide.
#[cfg(not(target_os = "ios"))]
mod acp_resume; // 109 W4
mod activity; // 155 W1
pub(crate) mod advisor; // 125 W1
mod auto_archive;
pub mod child_waits; // 139 W3
mod drain;
pub mod pause; // 179
mod pause_all;
#[cfg(test)]
mod pause_all_tests;
mod resume;
pub mod transfer; // 139 W2
mod view; // 176 E1
pub(crate) use view::observed_state; // 208: the graph's node state
mod waits;
#[cfg(not(target_os = "ios"))]
pub use acp_resume::LastBootPass; // 146 D4
pub use drain::{
    Drain, DrainReport, IOS_BACKGROUND_REASON, OpenTurns, SuspendForBackground, ThawFromBackground,
    drain_engine, draining, suspend_engine, suspended, thaw_engine,
}; // 109 W5
pub use pause::{
    HeldDesks, PauseReport, PauseTree, ReleaseTree, ResumeReport, ResumeTree, TreeSuspended,
}; // 179
#[cfg(test)]
pub(crate) use resume::RunResumeScan;
pub use resume::{OpenTurn, ResumeTurn, TakeoverPending};
pub use transfer::{DrainSession, SessionDrainReport}; // 139 C
// 109 W3: what a resumed human-wait / peer-wait call asks the supervisor for.
pub(crate) use waits::{ResumeQuestion, ResumeWait, remaining};

/// The supervisor actor. Look up with `ActorRef::<Agents>::lookup(AGENT_ACTOR)`.
#[derive(kameo::Actor)]
pub struct Agents {
    pub(crate) rt: Runtime,
    cfg: Arc<AgentConfig>,
    /// `cfg.model` as last set by [`SetModel`]; new sessions start on it.
    default_model: String,
    /// `cfg.effort` as last set by [`SetEffort`]; new sessions start on it.
    default_effort: Option<String>,
    /// `cfg.favorite_models` as last set by [`SetModelFavorite`] (127 §1), in starring order.
    favorite_models: Vec<String>,
    /// Live default compaction style; cloned into each session so [`SetCompactStyle`] is in-process.
    compact_style: Arc<RwLock<CompactStyle>>,
    /// Live epochs compaction settings (`agent.compact_at` and `agent.compaction.*`);
    /// shared with every session so [`SetEpochsSettings`] applies in-process.
    epochs_settings: Arc<parking_lot::RwLock<EpochsSettings>>,
    /// Live title model (07 §15); `None` = each session's own model. Shared with every session.
    title_model: Arc<RwLock<Option<Resolved>>>,
    /// Live polish model (153 §9.2, `voice.polish_model`); `None` = the title model, then
    /// each session's own model. Shared with every session once A5 wires `ModelRole::Polish`.
    polish_model: Arc<RwLock<Option<Resolved>>>,
    /// Live `voice.polish_enabled` (153 §9, 204); `false` = `Polish` never calls a model.
    polish_enabled: bool,
    /// Live subagent default model (`agent.subagents.model`); `None` = `agent.model`.
    /// Children spawned without `model` use it; the system prompt names it. Shared with every session.
    subagent_model: Arc<RwLock<Option<Resolved>>>,
    /// 194 row 3: live subagent default effort (`agent.subagents.effort`); `None` =
    /// `agent.effort`. Children spawned without `effort` use it; the system prompt names
    /// it. Shared with every session.
    subagent_effort: Arc<RwLock<Option<String>>>,
    /// 148 E2: desk session → its agent's configured model ([`SetDeskModel`]);
    /// `None` = the agent has none. A native child of a desk starts on it
    /// before `subagent_model` and `default_model`.
    desk_models: HashMap<SessionId, Option<String>>,
    /// 194: desk session → its agent's configured effort ([`SetDeskModel`]); a native
    /// child of the desk spawned without `effort` starts on it before `subagent_effort`.
    desk_efforts: HashMap<SessionId, String>,
    /// Desk session → its agent's `suggestions` setting ([`SetDeskSuggestions`]).
    desk_suggestions: HashMap<SessionId, bool>,
    /// Desk session → its agent's usage-limit `fallback:` list ([`SetDeskFallback`]); a native
    /// child of the desk spawned without a `model` starts with the same list.
    desk_fallbacks: HashMap<SessionId, Vec<crate::FallbackModel>>,
    /// Live vision fallback model (52 §3.1); `None` = no fallback. Shared with
    /// every native session once the loop consults it; snapshot, never hold
    /// the lock across an await.
    pub(crate) vision_model: Arc<RwLock<Option<Resolved>>>,
    /// Live tier-2 model of the decision oracle (57 §0.9); `None` = the title
    /// model, then each session's own model. Shared with every session.
    escalate_model: Arc<RwLock<Option<Resolved>>>,
    /// Live approval explainer model (239, `agent.approval_model`); `None` = the
    /// title model, then each session's own model. Shared with every session.
    approval_model: Arc<RwLock<Option<Resolved>>>,
    /// Live `agent.knowledge_harvester_model`: the knowledge harvest's default when a
    /// session has no own pick; `None` = each session's own model. Shared with every session.
    knowledge_harvester_model: Arc<RwLock<Option<Resolved>>>,
    /// 194: the live helper efforts (`agent.title_effort`, `agent.vision_effort`,
    /// `agent.escalate_effort`, `agent.approval_effort`, `voice.polish_effort`,
    /// `agent.knowledge_harvester_effort`). Shared with every session.
    role_efforts: Arc<parking_lot::RwLock<crate::loop_::RoleEfforts>>,
    /// Why `agent.vision_model` from the config file was not selected at
    /// startup (invalid id or capability; 52 §3.1). The file is left as is
    /// and only the fallback is off; cleared by a successful [`SetVisionModel`].
    /// Retained here (logged at error level too) until the next wave's
    /// vision progress event carries it to the UI; no session exists at
    /// startup for `AgentEvent::Error`.
    pub vision_error: Option<String>,
    catalog: Arc<Catalog>,
    /// Python runtime workers; `None` when the `monty` binary was not found (design doc 08 §9).
    pool: Option<Arc<repl::MontyPool>>,
    /// `configured(genai_namespace)`: whether genai can authenticate it.
    configured: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    pub(crate) store: Store,
    /// 160: the in-memory cost cube over the durable store.
    costs: CostService,
    client: Client,
    auth: Auth,
    /// Provider sign-ins waiting on the browser, one per provider (a second [`Login`] or
    /// [`CancelLogin`] ends the first and closes its loopback listener).
    logins: oauth::Logins,
    /// Each signed-in Cursor account's (`cursor`, `cursor-<suffix>`) last live model
    /// listing: Cursor is not in models.dev, so Settings counts and lists these, and
    /// the picker falls back to them when a listing fails. Dropped on logout / removal.
    cursor_models: HashMap<String, Vec<cursor::Model>>,
    sessions: HashMap<SessionId, Live>,
    /// Terminals attached to each session (via `terminal_watch` or prior
    /// `[attached terminal …]` user markers), in attach order. Entries with
    /// `announced == false` are injected once into the session's next
    /// owner-authored user message unless that message already carries them.
    attached_terminals: HashMap<SessionId, Vec<TrackedTerminal>>,
    /// Sessions with a turn in flight (from `TurnStarted`/`TurnFinished`).
    running: HashSet<SessionId>,
    /// 238 D2: opening `messages.seq` of each session's active in-flight turn
    /// (from `TurnStarted.turn_seq`), cleared when the turn finishes or exits.
    running_turn_seq: HashMap<SessionId, i64>,
    /// 146: the boot pass's ACP respawn queue and counts, until settled.
    #[cfg(not(target_os = "ios"))]
    boot: Option<acp_resume::Boot>,
    /// 146 D4: the last `BootPass` published, for a late `LastBootPass` ask.
    #[cfg_attr(target_os = "ios", allow(dead_code))]
    last_boot: Option<crate::durability::BootPass>,
    /// 139 D16: sessions mid-release-drain → the drain's reason; `route`
    /// refuses their inputs (`transfer::draining_error`) until the demote
    /// lands or the hold expires (`transfer::ClearDraining`).
    pub(crate) draining_sessions: HashMap<SessionId, &'static str>,
    /// 139 §6.3 (D5): sessions a system takeover left `ResumePending` →
    /// the engine taken from; the user's `resume_turn` (boot-rule cause,
    /// no `suspended` row) resumes them as `Takeover{from}` and runs the
    /// §7 jobs / child-waits pass instead of reading as a `crash`.
    pending_takeovers: HashMap<SessionId, String>,
    /// 179: paused agents' desk trees, by desk → the inputs that arrived
    /// for any session of the tree meanwhile, in arrival order (`route`,
    /// `enqueue_peer`); replayed by `pause::ResumeTree`.
    paused: HashMap<SessionId, Vec<(SessionId, Held)>>,
    /// 179: desks whose pause is still draining → its drain deadline and the
    /// un-pauses that came meanwhile; answered once the drained actors are
    /// stopped, or `pause::UNPAUSE_GRACE` past the deadline.
    pausing: HashMap<SessionId, pause::Pausing>,
    /// 179: ACP children a pause stopped mid-turn whose `cancelled` end has
    /// not been seen yet (`pause::cut_by_pause`); cleared by the child's next
    /// turn start, or by the un-pause when nothing re-prompts it.
    acp_cut: HashSet<SessionId>,
    /// Last `pause_all` state applied on this supervisor (persisted via `rt.pause_all_gate()`).
    pause_all_applied: runtime::PauseAll,
    /// Owner chat messages recorded while `pause_all` is ON; resume starts one turn per session.
    pause_all_queued: HashMap<SessionId, Vec<pause_all::PauseAllOwnerInput>>,
    /// Automatic / peer inputs held while `pause_all` is ON; replayed (coalesced) on resume.
    pause_all_held: Vec<(SessionId, Held)>,
    /// Held automatic / peer wakes loaded from `<data_dir>/pause_all_held.json` across a paused restart.
    pause_all_held_persisted: Vec<pause_all::PersistedHeld>,
    /// Agent desk trees un-paused (`ResumeTree`) while global `pause_all` was ON; their
    /// suspended open turns resume once on global release (persisted to `pause_all_resume_trees.json`).
    pause_all_resume_trees: Vec<SessionId>,
    /// True when this engine booted while `pause_all` was ON, so resume must close
    /// skipped boot turns (native and ACP) without replaying them and deliver spared child results.
    pause_all_boot_pending: bool,
    /// Injectable clock for rate-limit waits and usage-limit parking.
    pub(crate) clock: Arc<dyn crate::clock::ParkClock>,
    /// Limits hub shared with native sessions (`LimitsHub::global()` in prod).
    pub(crate) limits: crate::limits::LimitsHub,
    /// Pending usage-limit auto-resume timers: `session -> (turn, resume_at, abort_handle)`.
    pub(crate) usage_parks:
        HashMap<SessionId, (TurnId, chrono::DateTime<chrono::Utc>, AbortHandle)>,
    /// Own actor ref (captured on first handler / boot) for scheduling boot-time timers.
    pub(crate) self_ref: Option<ActorRef<Self>>,
    /// Test-only hook: stop inside `deliver_pause_all_leftovers` before delivering any
    /// queued or held item to simulate a crash mid-release after the gate was saved unpaused.
    #[cfg(test)]
    pause_all_abort_before_deliver: bool,
    /// Test-only hook: stop inside `deliver_pause_all_queued` after delivering and persisting
    /// the first queued session to test mid-batch crash recovery.
    #[cfg(test)]
    pause_all_abort_after_first_queued: bool,
    /// The communication policy (50 §2.1, §8), shared read-only with the
    /// tool registry; every mutation and admission happens in this mailbox.
    pub(crate) communication: SharedPolicy,
    /// A2A request/subscription state (50 §6); handlers live in `communication::network`.
    pub(crate) network: network::NetworkState,
    /// Exact reply waiters (50 §5.3): awaited message id → its waiter.
    /// Bounded by [`WAITS_PER_SESSION`] / [`WAITS_PER_HARNESS`]; removed on
    /// reply, timeout, cancel, disable and deletion.
    waits: HashMap<Uuid, Wait>,
    /// Turns bound to an awaited request (50 §5.3): `(recipient, turn)` →
    /// the message id that turn consumed while its sender was waiting. The
    /// turn's final text answers exactly that request.
    bound: HashMap<(SessionId, TurnId), Uuid>,
    /// Final text per finished turn, from [`PeerTurnFinished`] (arrives
    /// before `TurnFinished`); `child_finished` takes it by turn.
    turn_text: HashMap<(SessionId, TurnId), String>,
    /// Child results already answered explicitly, by `(child, turn)` → the
    /// session that asked (50 §7 dedup): the parent's own answered request
    /// blocks a second injection of the same result; a sibling's does not.
    delivered: HashMap<(SessionId, TurnId), SessionId>,
    /// Exchange ids handed to a runner in this process and not yet settled:
    /// a retried `request_id` must not queue the same row twice.
    enqueued: HashSet<Uuid>,
    /// 183 §6.3: receipts whose network leg is in flight, with the retry waiters of the same
    /// `request_id` attached to it; they are answered with the leg's settled outcome.
    forwarding: HashMap<Uuid, Vec<kameo::reply::ReplySender<Result<Delivered, String>>>>,
    /// Child-work permits per orchestrator tree, keyed by the tree's root
    /// session (01 §2.6): created on demand, never shrunk. A session's own
    /// loop takes peer-opened turns and Python cells from its tree's
    /// `native` pool (50 §8).
    pools: HashMap<SessionId, TreePools>,
    /// Every running child turn: `started_at` always; permit + runtime timer
    /// only for the spawn turn started by [`SpawnChild`].
    child_turns: HashMap<SessionId, ChildTurn>,
    /// Children whose spawn turn waits for a pool permit (01 §2.6): the
    /// brief and every input that arrived for them meanwhile, in memory only.
    queued: HashMap<SessionId, QueuedSpawn>,
    /// Child results a parent's intake refused (R2.7), by parent: offered
    /// once more when that parent's next turn ends. In memory only.
    undelivered: HashMap<SessionId, Vec<Undelivered>>,
    /// Children whose current turn was cancelled by the runtime cap.
    timed_out: HashSet<SessionId>,
    /// Children whose active turn was stopped via `stop_subagent`: when their
    /// `TurnFinished` lands as `"cancelled"`, `hand_off` suppresses the
    /// redundant `<subagent_result>` wake to the parent.
    stopped_by_parent: HashSet<SessionId>,
    /// Quiet-children state per child session: `progress` opt-in (default
    /// `false`: quiet mode), suppressed interim turn-end digest, pending
    /// suppressed final, and last delivered text for byte-identical dedup
    /// within a task.
    child_delivery: HashMap<SessionId, ChildDelivery>,
    /// Idle backstop before flushing a suppressed child turn-end when no
    /// further turn runs (default: [`SUPPRESSED_IDLE_FLUSH_AFTER`]).
    suppressed_idle_flush_after: Duration,
    /// 178 F2: arms handed out so far ([`ChildTurn::arm`]).
    arms: u64,
    /// 178 W6: the last `AgentEvent::Error` of a child turn, for the
    /// `[child turn ended: error — …]` prefix of its result.
    child_errors: HashMap<(SessionId, TurnId), String>,
    /// Children spawned with a `tools` ceiling ([`SpawnChild::cap`]), for
    /// the board row; the registry enforces it ([`SetCap`]).
    pub(crate) caps: HashMap<SessionId, Risk>,
    /// The `model` a harness child's spawn asked for, its roster model until
    /// the harness reports `harness_model` (this process only, like `caps`).
    pub(crate) requested_models: HashMap<SessionId, String>,
    /// Roots a theuth on another engine opened over the node conn (67 §8):
    /// the parent's session id and engine id from `session/new` `_meta`.
    /// `parent` for such a root is that session, reached by [`PeerUplink`].
    remote_parent: HashMap<SessionId, RemoteParent>,
    /// Children spawned by a turn an A2A request scope owns (50 §6.3): the
    /// child's first turn and its result are that scope's work (the durable
    /// `child:<id>` row) until [`Self::child_finished`] hands it off. A
    /// cancelled scope stops the child and drops the result instead.
    owned_children: HashMap<SessionId, OwnedChild>,
    /// Last `TurnFinished` per session this process saw: `(stop_reason, when)`.
    last_stop: HashMap<SessionId, (String, DateTime<Utc>)>,
    /// Last input routed into each session by this process (62 §0.5); with
    /// `last_stop` and the turn start it makes `SessionActivity.last_active`.
    last_input: HashMap<SessionId, DateTime<Utc>>,
    /// Input ids routed by this process (idempotent retries): id -> (session, when).
    // ponytail: process-local, lost on restart; persist beside the row if retries must survive engine restarts.
    seen: HashMap<InputId, (SessionId, Instant)>,
    /// 145 §0.3: sessions with a live talk — its spoken window and what it parked.
    talk: HashMap<SessionId, Talk>,
    /// L1 (171 inv. 3): user-cell kernel jobs, fed by [`CellJobWatch`].
    cell_jobs: Arc<CellJobs>,
    /// Unanswered approvals per session: `(id, tool)` (design doc 19 §2.1).
    approvals: HashMap<SessionId, (ApprovalId, String, u64)>,
    /// Pending approval payloads cached for single & group explanations (design doc 239).
    pending_approval_reqs: HashMap<ApprovalId, ApprovalRequested>,
    /// Scrubbed last user message per session for approval explanation context (design doc 239).
    last_user_messages: HashMap<SessionId, String>,
    /// Cancellation tracker for in-flight approval explanations (design doc 239).
    explain_tracker: Arc<tokio::sync::Mutex<crate::approval_explain::ExplainTracker>>,
    /// 176 A1: ACP children this process parked idle → when; taken by the
    /// resume (`acp_session`) for its log line.
    parked: HashMap<SessionId, Instant>,
    /// 176 A1: ACP children with a park probe in flight → the inputs
    /// `route` / `enqueue_peer` held for them until [`ParkRound`].
    parking: HashMap<SessionId, Vec<Held>>,
    /// Session search index (design doc 26), rebuilt after the rows change.
    search: Arc<search::Cache>,
    /// Registered nodes (32 §6.5); shared with the `spawn_subagent` tool's description.
    nodes: Nodes,
    /// Activity ledger and continuation state (47 §4); every transition is
    /// applied synchronously inside a handler, which is the linearization point.
    /// Sessions whose row already had history when this process first
    /// touched them are registered `resumed`: a previous owner's jobs,
    /// readers and children cannot be proven stopped (47 §4.5), and nothing
    /// short of producer reconciliation (not built) could prove it, so they
    /// never continue automatically in this process. Ordinary work, results
    /// and the todo card are unaffected; new sessions use fresh accounting.
    pub(crate) ledger: Ledger,
    /// Open private root trees (51 §4), by root; kept through teardown so
    /// `PrivateTrees` and a late `Authorize` see `closing`.
    private: HashMap<SessionId, PrivateRoot>,
    /// Member of an open private tree → its root; removed at close.
    private_member: HashMap<SessionId, SessionId>,
    /// Every id ever closed privately in this process: `route`/`session` on
    /// one refuses instead of creating a durable row (51 §4.4).
    closing: HashSet<SessionId>,
    /// Lifecycle generation (51 §8.2): bumped per private open and close.
    generation: u64,
    /// The durable capability (data dir, generation 0) every non-private
    /// session runs under.
    durable_resources: Arc<SessionResources>,
    /// Owner-gone grace before a private root closes itself (51 §4.3).
    private_grace: Duration,
    /// The mesh transport peer messages to sessions owned elsewhere travel
    /// on (69 P); fetched from the replica actor on first need, injected by
    /// tests. `None` until the mesh is up: every such message then fails
    /// `OwnerUnreachable`.
    transport: Option<Arc<dyn replica::Transport>>,
    /// 183 §6.5: `(message id, chain)` of the forwarded message [`Self::peer_deliver`] is
    /// taking in, for `enqueue_peer`'s chain bound; set and cleared around that one intake.
    inbound_chain: Option<(Uuid, u32)>,
    /// Who a session speaks as when it is not theuth (70 DESK-PROTOCOL): the
    /// roster installs it with [`InstallIdentitySource`]. `None`: every
    /// session is theuth's.
    pub(crate) identity: Option<Arc<dyn IdentitySource>>,
    /// Engine-enforced per-agent limits gate installed by the roster plugin
    /// ([`InstallLimitGate`]). Shared with every live [`Session`] so model
    /// calls consult the live gate immediately after installation.
    pub(crate) limit_gate: Arc<parking_lot::RwLock<Option<Arc<dyn AgentLimitGate>>>>,
    /// 191 (D2): the flag the a2a plugin sets once the mesh latch and its first contact
    /// reconcile are done ([`crate::communication::network::CONTACTS_READY`]; a test's own).
    /// Read, never asked for: the agent never waits on the a2a actor.
    pub(crate) contacts_ready: Arc<std::sync::atomic::AtomicBool>,
    /// 125 §4.2: ids of advisor sessions seen by this process — never a
    /// peer, told nothing about peers, speaking as the advisor.
    pub(crate) advisors: HashSet<SessionId>,
    /// 125 §6.5: the live `advisor:` section (the remembered pick and the
    /// three tuning keys), rewritten by the pickers and the setters.
    pub(crate) advisor_cfg: AdvisorConfig,
    /// 137: the endless memory service (one per engine); every native
    /// session attaches to it and the loop, tools and RPC call through it.
    pub(crate) endless: Endless,
    /// 235: the derived local log index (`log.sqlite`), shared across native sessions.
    pub(crate) log_index: LogIndex,
    /// 155 §4.2 / §5.2: open stall episodes of ACP children and registered
    /// `wait_peer`s.
    pub(crate) activity: crate::activity::Monitor,
    /// Display-only activity tracker (`running` | `waiting` | `idle` and `waiting_on`).
    /// Never alters continuation, wake, or quiet-children delivery logic.
    display_activity: view::DisplayActivityTracker,
}

/// One pending `send_message{await_reply}` (50 §5.3).
struct Wait {
    /// The session blocked in the tool call.
    session: SessionId,
    /// Endpoint key of the only peer whose reply may resolve it.
    to: String,
    /// Resolves with the final receipt: `replied` with the text, or the
    /// terminal state that expired it (`communication_disabled`, cancel, …).
    tx: oneshot::Sender<PeerReceipt>,
    /// The route's generation at admission; a revoked one expires the wait.
    generation: Generation,
    /// 130 E2: ms since epoch the wait began (`SessionActivity.waiting_since_ms`).
    since_ms: u64,
}

/// A live session actor plus its peer identity.
struct Live {
    actor: LiveActor,
    /// `(parent, name)` for subagents and desk streams.
    parent: Option<(SessionId, String)>,
    /// 238 D9: session kind (cached so `child_finished` and `SpawnChild` can distinguish streams).
    kind: SessionKind,
    /// Native session live flag: `true` only while an in-flight turn was opened by a direct
    /// owner-typed UI message (`Turn::user_opened`). `None` for external ACP harnesses.
    direct_owner_turn: Option<Arc<std::sync::atomic::AtomicBool>>,
}

/// What runs a session's turns: theuth's own loop, or an external ACP harness
/// (design doc 06 §3.2). Both take [`UserInput`], [`CancelTurn`] and [`IsRunning`].
#[derive(Clone)]
pub(crate) enum LiveActor {
    Native(ActorRef<Session>),
    #[cfg(not(target_os = "ios"))]
    Acp(ActorRef<AcpChild>),
}

/// The refusal for every `Session`-only command on an ACP child.
const NOT_NATIVE: &str = "not available for an external harness";
/// 141 §5.4: the refusal for anything that would drive or message a
/// watch-only child (`Agents::session()` is the one choke point).
pub const OBSERVED: &str = "watch-only: the harness runs this subagent; open or message its parent";
/// 141 §5.4: the peer-address refusal (`send_message`, peer intake).
pub const OBSERVED_PEER: &str = "watch-only harness subagent — message its parent";

impl LiveActor {
    fn id(&self) -> kameo::actor::ActorId {
        match self {
            Self::Native(a) => a.id(),
            #[cfg(not(target_os = "ios"))]
            Self::Acp(a) => a.id(),
        }
    }

    fn is_alive(&self) -> bool {
        match self {
            Self::Native(a) => a.is_alive(),
            #[cfg(not(target_os = "ios"))]
            Self::Acp(a) => a.is_alive(),
        }
    }

    /// `Err` when the actor's mailbox is closed: the input was dropped, never queued.
    async fn tell_input(&self, input: UserInput, allow_paused: bool) -> anyhow::Result<()> {
        if allow_paused {
            let msg = AllowedUserInput(input);
            match self {
                Self::Native(a) => a.tell(msg).await.map_err(|e| anyhow::anyhow!("{e}")),
                #[cfg(not(target_os = "ios"))]
                Self::Acp(a) => a.tell(msg).await.map_err(|e| anyhow::anyhow!("{e}")),
            }
        } else {
            match self {
                Self::Native(a) => a.tell(input).await.map_err(|e| anyhow::anyhow!("{e}")),
                #[cfg(not(target_os = "ios"))]
                Self::Acp(a) => a.tell(input).await.map_err(|e| anyhow::anyhow!("{e}")),
            }
        }
    }

    async fn tell_cancel(&self, keep: Option<String>) {
        self.tell_cancel_with(keep, false, false).await;
    }

    async fn tell_cancel_drain(&self, keep: Option<String>) {
        self.tell_cancel_with(keep, true, false).await;
    }

    /// The user's Stop ([`Cancel`]): `hold_queue` keeps the queued inputs out of the drain.
    async fn tell_cancel_hold(&self, keep: Option<String>, hold_queue: bool) {
        self.tell_cancel_with(keep, false, hold_queue).await;
    }

    async fn tell_cancel_with(&self, keep: Option<String>, drain_queue: bool, hold_queue: bool) {
        let m = CancelTurn {
            keep,
            drain_queue,
            hold_queue,
        };
        match self {
            Self::Native(a) => {
                let _ = a.tell(m).await;
            }
            #[cfg(not(target_os = "ios"))]
            Self::Acp(a) => {
                let _ = a.tell(m).await;
            }
        }
    }

    /// 139 D19: cancel the turn, then stop once the cancel is processed —
    /// never `kill()`, which drops the queued cancel with the mailbox.
    async fn stop(&self) {
        match self {
            Self::Native(a) => transfer::stop_actor(a).await,
            #[cfg(not(target_os = "ios"))]
            Self::Acp(a) => transfer::stop_actor(a).await,
        }
    }

    async fn kill(&self) {
        match self {
            Self::Native(a) => a.kill(),
            #[cfg(not(target_os = "ios"))]
            Self::Acp(a) => a.kill(),
        }
    }

    async fn is_running(&self) -> bool {
        match self {
            Self::Native(a) => a.ask(IsRunning).await.unwrap_or(false),
            #[cfg(not(target_os = "ios"))]
            Self::Acp(a) => a.ask(IsRunning).await.unwrap_or(false),
        }
    }

    /// The open turn the actor relaunched through `Resume`, while it runs;
    /// `None` for an ordinary turn. An ACP child's prompts are never
    /// relaunched this way (146 D9: a respawn re-prompts).
    async fn resumed_turn(&self) -> Option<TurnId> {
        match self {
            Self::Native(a) => a.ask(ResumedTurn).await.unwrap_or_default(),
            #[cfg(not(target_os = "ios"))]
            Self::Acp(_) => None,
        }
    }

    /// The theuth loop behind this session; `Err` for an external harness.
    fn native(&self) -> Result<&ActorRef<Session>, String> {
        match self {
            Self::Native(a) => Ok(a),
            #[cfg(not(target_os = "ios"))]
            Self::Acp(_) => Err(NOT_NATIVE.into()),
        }
    }
}

/// One child turn in flight (design doc 19 §2.1).
struct ChildTurn {
    /// The pool permit the spawn turn holds; `None` for a follow-up turn
    /// (human steer, peer message) and for a human-promoted spawn turn.
    permit: Option<SpawnPermit>,
    /// `max_runtime_secs` timer (178 W1: every child turn has one); `None`
    /// only when no supervisor ref was at hand to arm it.
    timer: Option<AbortHandle>,
    /// 178 F2: which arm `timer` is; a [`ChildTimedOut`] of another is stale.
    arm: u64,
    /// When the turn started (the picker's elapsed column).
    started_at: DateTime<Utc>,
}

/// One orchestrator tree's two child-work pools (01 §2.6).
struct TreePools {
    /// `subagents.max_concurrent`: children this engine's loop executes,
    /// plus the tree's peer-opened bounded turns (50 §8).
    native: Arc<Semaphore>,
    /// `subagents.max_concurrent_external`: ACP harness and mesh-node children.
    external: Arc<Semaphore>,
}

impl TreePools {
    fn new(cfg: &SubagentsConfig) -> Self {
        Self {
            native: Arc::new(Semaphore::new(cfg.max_concurrent.max(1))),
            external: Arc::new(Semaphore::new(cfg.max_concurrent_external.max(1))),
        }
    }

    fn get(&self, pool: Pool) -> &Arc<Semaphore> {
        match pool {
            Pool::Native => &self.native,
            Pool::External => &self.external,
        }
    }
}

/// A spawn turn's permit: from `pool` of the tree rooted at `root`.
struct SpawnPermit {
    pool: Pool,
    root: SessionId,
    /// Held, never read: dropping it frees the slot.
    _permit: OwnedSemaphorePermit,
}

/// Which concurrency pool a child's spawn turn draws from (01 §2.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pool {
    /// Executed by this engine's loop.
    Native,
    /// Executed elsewhere: an ACP harness or a mesh node.
    External,
}

impl Pool {
    fn name(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::External => "external",
        }
    }
}

/// A spawned child whose first turn waits for a pool permit (01 §2.6).
struct QueuedSpawn {
    /// The waiting `acquire_owned`; aborted when the child is dropped or promoted.
    abort: AbortHandle,
    /// The brief's ticket, admitted by [`SpawnChild`].
    ticket: InputTicket,
    /// The brief.
    text: String,
    pool: Pool,
    /// The orchestrator tree whose pool it waits for.
    root: SessionId,
    since: Instant,
    /// Inputs addressed to the child while it waited, in arrival order;
    /// routed right after the brief so it is always the child's first input.
    held: Vec<Held>,
}

/// An input held for a queued child (01 §2.6), with its original flags.
enum Held {
    /// A [`Agents::route`] input (a harness result, an injected text).
    Routed {
        id: Option<InputId>,
        text: String,
        files: Vec<PathBuf>,
        channel: Option<ChannelOrigin>,
        ticket: InputTicket,
        scope: Option<Uuid>,
        defer: bool,
        origin: Option<crate::InputOrigin>,
    },
    /// A non-waking (`wake: false`) automatic input held during `pause_all`;
    /// replayed via [`Agents::quiet`] on resume so it stays quiet.
    Quiet {
        text: String,
        files: Vec<PathBuf>,
        from: String,
        raw_text: String,
    },
    /// A peer exchange admitted by [`Agents::enqueue_peer`].
    Peer(Box<PeerInput>),
}

/// 145 §0.3: a session's live talk and the harness inputs parked behind its
/// spoken window. One timer at a time: the coalesce window while `open`,
/// the cap while closed; `epoch` outdates a timer that fires after a release.
struct Talk {
    live: TalkLive,
    parked: Vec<ParkedInput>,
    timer: Option<AbortHandle>,
    epoch: u64,
    /// The supervisor, for the timer's [`ReleaseParked`].
    me: ActorRef<Agents>,
}

impl Talk {
    /// (Re)start the one timer: [`ReleaseParked`] for `session` after `delay` ms.
    fn arm(&mut self, session: SessionId, delay: u64) {
        self.disarm();
        let (me, epoch) = (self.me.clone(), self.epoch);
        self.timer = Some(
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                let _ = me.tell(ReleaseParked { session, epoch }).await;
            })
            .abort_handle(),
        );
    }

    fn disarm(&mut self) {
        if let Some(h) = self.timer.take() {
            h.abort();
        }
    }

    /// Take what was parked; a timer in flight is stale from here.
    fn take(&mut self) -> Vec<ParkedInput> {
        self.disarm();
        self.epoch += 1;
        std::mem::take(&mut self.parked)
    }
}

/// One admitted `Automatic` input waiting for the spoken window (145 §0.3).
struct ParkedInput {
    text: String,
    files: Vec<PathBuf>,
    ticket: InputTicket,
    scope: Option<Uuid>,
    origin: Option<crate::InputOrigin>,
}

/// `tell` from a [`Talk`] timer: route what `session` parked, unless a
/// release already happened (`epoch` moved on).
struct ReleaseParked {
    session: SessionId,
    epoch: u64,
}

/// Maximum byte length of the suppressed-interim digest appended to a child's
/// final report (UTF-8 safe, never slicing mid-char).
const INTERIM_DIGEST_MAX_BYTES: usize = 2048;

/// Idle backstop before flushing a suppressed child turn-end when no further
/// turn runs (10 minutes).
const SUPPRESSED_IDLE_FLUSH_AFTER: Duration = Duration::from_secs(10 * 60);

/// State of a child's most recent suppressed interim turn-end, held so that if
/// all pending work settles without another child turn (or the idle backstop
/// elapses while idle), the supervisor delivers it as the final once.
struct SuppressedCandidate {
    turn: TurnId,
    parent: SessionId,
    /// Capped, redacted text of the suppressed turn (also used for `last_delivered` dedup).
    text: String,
    /// When the turn was suppressed (monotonic clock).
    suppressed_at: tokio::time::Instant,
    /// One-shot backstop timer armed when the supervisor actor is registered.
    timer: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for SuppressedCandidate {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.abort();
        }
    }
}

/// Internal timer wakeup for [`SUPPRESSED_IDLE_FLUSH_AFTER`].
struct FlushSuppressedIdle;

/// Quiet-children delivery state per child session.
#[derive(Default)]
struct ChildDelivery {
    /// Opt-in from `spawn_subagent(progress: true)`: deliver every turn end.
    /// Default `false` enables quiet mode (suppress interim turn-ends while
    /// pending work remains).
    progress: bool,
    /// Number of interim turn-ends suppressed since the last delivery to the parent.
    suppressed_count: usize,
    /// Last up to 2 non-empty trimmed lines from suppressed interim turn-ends
    /// (redacted; bounded at render time by [`INTERIM_DIGEST_MAX_BYTES`]).
    suppressed_tail: Vec<String>,
    /// Most recent suppressed interim turn-end awaiting settle or idle backstop.
    pending_final: Option<SuppressedCandidate>,
    /// Exact last non-error text delivered to the parent (after prefix/cap/redaction,
    /// before any interim digest), for byte-identical deduplication within a task.
    last_delivered: Option<String>,
    /// Ticket ids of external / non-subtree inputs enqueued for this child whose
    /// consumption starts a new task (clearing prior suppressed state only once
    /// a real turn actually consumes the input, not on enqueue).
    new_task_tickets: HashSet<u64>,
}

/// UTF-8 safe byte-prefix truncation: never slices inside a multi-byte char.
fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

impl ChildDelivery {
    fn record_suppressed(&mut self, redacted_text: &str) {
        self.suppressed_count += 1;
        for line in redacted_text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let clipped = truncate_utf8(line, INTERIM_DIGEST_MAX_BYTES).to_owned();
            if self.suppressed_tail.len() == 2 {
                self.suppressed_tail.remove(0);
            }
            self.suppressed_tail.push(clipped);
        }
    }

    fn set_pending_final(&mut self, candidate: SuppressedCandidate) {
        self.pending_final = Some(candidate);
    }

    fn format_digest_header(&self) -> String {
        if self.suppressed_count == 0 {
            return String::new();
        }
        if self.suppressed_count == 1 {
            "(1 interim update suppressed)".to_owned()
        } else {
            format!("({} interim updates suppressed)", self.suppressed_count)
        }
    }

    fn format_digest(&self) -> String {
        let header = self.format_digest_header();
        if header.is_empty() || self.suppressed_tail.is_empty() {
            return header;
        }
        let full = format!("{header}\n{}", self.suppressed_tail.join("\n"));
        if full.len() <= INTERIM_DIGEST_MAX_BYTES {
            return full;
        }
        let ellipsis = "…";
        let cap = INTERIM_DIGEST_MAX_BYTES.saturating_sub(ellipsis.len());
        format!("{}{ellipsis}", truncate_utf8(&full, cap))
    }

    fn clear_suppressed(&mut self) {
        self.suppressed_count = 0;
        self.suppressed_tail.clear();
        self.pending_final = None;
    }

    /// On enqueue of external / non-subtree input, clear only `last_delivered`
    /// dedup and defer clearing `pending_final` + digest until the ticket is
    /// actually consumed into a real turn (`on_input_consumed`). If intake
    /// fails or the input is withdrawn/dropped before a turn starts, the
    /// suppressed final survives.
    fn reset_for_new_input(&mut self, ticket_id: u64) {
        self.last_delivered = None;
        self.new_task_tickets.insert(ticket_id);
    }

    fn clear_new_task_ticket(&mut self, ticket_id: u64) {
        self.new_task_tickets.remove(&ticket_id);
    }

    /// Clear prior task's suppressed state once a deferred external /
    /// non-subtree input is actually consumed into a turn.
    fn on_input_consumed(&mut self, ticket_id: u64) {
        if self.new_task_tickets.remove(&ticket_id) {
            self.clear_suppressed();
        }
    }

    /// Full reset on explicit stop or transcript rewind (`stop_child`,
    /// `Regenerate`, `EditTurn`). Preserves the spawn-time `progress` mode.
    fn reset_all(&mut self) {
        self.last_delivered = None;
        self.new_task_tickets.clear();
        self.clear_suppressed();
    }
}

/// A child's result its parent could not take yet (R2.7).
struct Undelivered {
    child: SessionId,
    turn: TurnId,
    /// Already capped, redacted, and carrying any interim digest, as `hand_off` prepared it.
    text: String,
    /// Pre-digest text for `last_delivered` dedup once the retry succeeds (`None` on error).
    raw_text: Option<String>,
    scope: Option<Uuid>,
}

/// The request scope a spawned child works for; `cancelled` once
/// [`Agents::cancel_peer_scope`] stopped it.
struct OwnedChild {
    scope: Uuid,
    cancelled: bool,
}

/// `ask` → `Result<(name, child, queued), String>`: create a child session and
/// start it on `task`. `queued` is the notice for the parent when every slot
/// of the child's pool is busy (01 §2.6): the brief runs when one frees, and
/// messages sent meanwhile are delivered after it. Returns before the child
/// runs; its result reaches the parent as a peer message from `session:<child>`
/// through the durable intake (50 §7), when the child→parent route is on.
#[derive(Clone, Debug)]
pub struct SpawnChild {
    /// Owning session.
    pub parent: SessionId,
    /// Requested peer name; generated when `None`, uniquified within the parent.
    pub name: Option<String>,
    /// First input of the child.
    pub task: String,
    /// External harness (`agents.yaml` key) or registered node (32 §6.5); `None` runs a theuth subagent (design doc 06 §3.2).
    pub agent: Option<String>,
    /// Working directory for an external harness's `session/new`; default: theuth's cwd.
    pub cwd: Option<PathBuf>,
    /// Child model (`provider/model`); default `agent.subagents.model`, then `agent.model`.
    pub model: Option<String>,
    /// Child reasoning effort; default `agent.subagents.effort`, then `agent.effort`.
    pub effort: Option<String>,
    /// Risk ceiling for the child and its descendants (12 §5); `None` = no
    /// cap. Installed on the registry with [`SetCap`] and shown on the board.
    pub cap: Option<Risk>,
    /// theuth skills (by name) materialised into an external harness's cwd
    /// on top of the `always` ones (design doc 75 §4); empty for the rest.
    pub skills: Vec<String>,
    /// 139 §7.4: the `spawn_subagent` call's id — the `waits(child_result)`
    /// row's key; empty when no tool call spawned it (tests, internal).
    pub call_id: String,
    /// Opt-in from `spawn_subagent(progress: true)`: deliver every child turn
    /// end to the parent instead of suppressing interim turns until the final
    /// result (default `false`: quiet mode).
    pub progress: bool,
}

/// `ask` → `Result<Delivered, String>`: route a peer message (50 §5.2). The
/// exchange is persisted (`accepted`) before the reply; `Err` is a refused
/// admission (unknown address, disabled route, over quota, oversized,
/// revoked admission, conflicting retry) and nothing was sent.
#[derive(Clone, Debug)]
pub struct Deliver {
    /// Authenticated sender (`ToolCx::session`).
    pub from: SessionId,
    /// `session:<uuid>`, `peer:<name>`, `parent` or a direct child's name.
    pub to: String,
    /// Body; redacted here, at most [`PEER_TEXT_MAX`] bytes after redaction.
    pub text: String,
    /// Register an exact waiter for the answer.
    pub await_reply: bool,
    /// The local message this one answers.
    pub reply_to: Option<Uuid>,
    /// Sender's idempotency key; the minted id when `None`.
    pub request_id: Option<String>,
    /// The generation token the tool call was admitted under, from
    /// `tools::communication::current()`; a cancelled one is refused (50 §8).
    pub admitted: CancellationToken,
}

/// Reply to [`Deliver`].
#[derive(Debug, kameo::Reply)]
pub struct Delivered {
    /// The durable receipt at acceptance.
    pub receipt: PeerReceipt,
    /// With `await_reply`: resolves once with the final receipt.
    pub reply: Option<oneshot::Receiver<PeerReceipt>>,
}

/// `tell`: the awaiting tool call timed out; drop the waiter (the accepted
/// message stands, a late reply is delivered as ordinary input).
#[derive(Clone, Copy, Debug)]
pub struct DropWait(pub Uuid);

/// `ask` → `Vec<Result<String, String>>`: resolve each address relative to
/// `from` (62 §0.8) to the canonical address a [`PeerReceipt`] carries
/// (`session:<uuid>` | `peer:<name>`), or the same refusal [`Deliver`] would
/// give. Nothing is sent; `send_message` resolves its whole fan-out first.
#[derive(Clone, Debug)]
pub struct Resolve {
    /// Authenticated sender (`ToolCx::session`).
    pub from: SessionId,
    /// Addresses as the model wrote them, in order.
    pub to: Vec<String>,
}

/// `ask` → `String`: the child's identity line only (design doc 07 §10 — the
/// roster and static guidance live in [`frame::baseline`]). Empty for a root session.
#[derive(Clone, Copy, Debug)]
pub struct PeerContext {
    /// Session.
    pub session: SessionId,
}

/// The identity block that leads a session's system prompt in theuth's place
/// (70 DESK-PROTOCOL): a roster agent's desk speaks as that agent, its work
/// sessions as "working for" it. `lineage` is the session first, then its
/// parent, grandparent, … to the root, so a child is placed without waiting
/// for any spawn event. `None`: the session is theuth's.
#[async_trait::async_trait]
pub trait IdentitySource: Send + Sync {
    /// The block for the session `lineage[0]`, or `None` when it is theuth's.
    async fn identity(&self, lineage: &[SessionId]) -> Option<String>;

    /// 183 §7.6, W-25: the exported agent `agent` (its bare roster name) as a contact's
    /// inbox runs it. `None`: no such agent (the inbox keeps theuth's persona).
    async fn inbox(&self, _agent: &str) -> Option<InboxPersona> {
        None
    }

    /// Whether person-typed turns in `agent`'s desk session may publish
    /// "What's next?" reply suggestions.
    fn desk_suggestions(&self, _agent: &str) -> bool {
        false
    }
}

/// 183 §7.6: what a contact's inbox takes from the exported agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InboxPersona {
    /// The identity block (persona and charter; never the desk's journal or manual).
    /// `None`: theuth's own persona.
    pub identity: Option<String>,
    /// The agent's configured model; `None` = the default.
    pub model: Option<String>,
    /// The agent file's `tools:` ceiling; the inbox runs under the stricter of it and
    /// the contact's cap.
    pub tools: Option<Risk>,
}

/// `ask` → `()`: install the [`IdentitySource`]; installing again replaces it.
pub struct InstallIdentitySource(pub Arc<dyn IdentitySource>);

impl Message<InstallIdentitySource> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: InstallIdentitySource, _: &mut Context<Self, Self::Reply>) {
        self.identity = Some(m.0);
        // 186 review 2: the roster joined: full inboxes take their agents' live ceilings.
        self.refresh_full_inboxes().await;
    }
}

/// Decision returned by the roster's per-agent limit gate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LimitDecision {
    /// Allowed to proceed.
    Allow,
    /// Refused with a clear error message.
    Refuse(String),
}

/// Summary of one live (unfinished) subagent child session, passed to [`AgentLimitGate::check_spawn`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveChildInfo {
    /// Child session id.
    pub session: SessionId,
    /// Direct parent session id.
    pub parent: SessionId,
    /// Child peer name when known.
    pub name: Option<String>,
    /// Ancestry `[child, parent, ..., root]` used to attribute the child to its roster agent.
    pub lineage: Vec<SessionId>,
}

/// Engine-enforced per-agent limits hook installed by the roster plugin via [`InstallLimitGate`].
#[async_trait::async_trait]
pub trait AgentLimitGate: Send + Sync {
    /// Check before `spawn_subagent` creates a child of `parent`.
    /// `lineage` is `[parent, grandparent, …, root]`.
    /// `live_children` lists all currently live (unfinished) non-stream subagent child sessions
    /// on this engine (each carrying its `parent` and `lineage`, so the gate can enforce both
    /// per-session and agent-wide live-children caps).
    async fn check_spawn(
        &self,
        parent: SessionId,
        lineage: &[SessionId],
        live_children: &[LiveChildInfo],
    ) -> LimitDecision;

    /// Record the newly allocated child session id after a spawn is allowed, for breach evidence.
    fn record_spawned_child(&self, _lineage: &[SessionId], _child: SessionId) {}

    /// Record the child's spawn brief for flag-only spawn-loop detection (never refuses or pauses).
    fn record_spawn_brief(&self, _parent: SessionId, _lineage: &[SessionId], _brief: &str) {}

    /// Record a completed turn's tool summary and final reply for flag-only pacer detection
    /// (never refuses, pauses, or stops).
    fn record_completed_turn(
        &self,
        _session: SessionId,
        _lineage: &[SessionId],
        _is_subagent: bool,
        _tools: &[crate::TurnToolCall],
        _reply: &str,
    ) {
    }

    /// Check before a turn issues a provider model call for `session` (`lineage[0] == session`).
    async fn check_model_call(&self, session: SessionId, lineage: &[SessionId]) -> LimitDecision;

    /// Record settled token usage for a completed model call in `session` (`lineage[0] == session`).
    fn record_model_usage(&self, _session: SessionId, _lineage: &[SessionId], _tokens: u64) {}

    /// Record one completed tool call in `session` (`lineage[0] == session`), with a deterministic
    /// hash of the tool's JSON arguments and whether the tool returned an error.
    fn record_tool_result(
        &self,
        _session: SessionId,
        _lineage: &[SessionId],
        _tool_name: &str,
        _args_hash: u64,
        _is_error: bool,
    ) {
    }
}

/// `ask` → `Vec<LiveChildInfo>`: all currently live (unfinished) non-stream subagent child sessions
/// on this engine (each tagged with its direct `parent` and ancestry `lineage`).
#[derive(Clone, Copy, Debug, Default)]
pub struct ListLiveChildren;

impl Message<ListLiveChildren> for Agents {
    type Reply = Vec<LiveChildInfo>;

    async fn handle(
        &mut self,
        _: ListLiveChildren,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.all_live_children_opt(None).await
    }
}

/// `ask` → `Vec<SessionId>`: `[session, parent, …, root]` from live sessions and the store.
#[derive(Clone, Copy, Debug)]
pub struct SessionLineage(pub SessionId);

impl Message<SessionLineage> for Agents {
    type Reply = Vec<SessionId>;

    async fn handle(
        &mut self,
        m: SessionLineage,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.lineage_of(m.0).await
    }
}

/// `ask` → `bool`: whether `session` currently has an in-flight native turn opened by a direct
/// owner-typed UI message (`Turn::user_opened`). Fails closed (`false`) when no turn is running,
/// the turn was opened by a wake/peer/schedule/channel/contact/harness input, or the session is
/// a subagent, stream, or external harness.
#[derive(Clone, Copy, Debug)]
pub struct IsDirectOwnerTurn(pub SessionId);

impl Message<IsDirectOwnerTurn> for Agents {
    type Reply = bool;

    async fn handle(
        &mut self,
        m: IsDirectOwnerTurn,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.sessions
            .get(&m.0)
            .and_then(|live| live.direct_owner_turn.as_ref())
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
    }
}

/// `ask` → `()`: install the [`AgentLimitGate`]; installing again replaces it.
pub struct InstallLimitGate(pub Arc<dyn AgentLimitGate>);

impl Message<InstallLimitGate> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: InstallLimitGate, _: &mut Context<Self, Self::Reply>) {
        *self.limit_gate.write() = Some(m.0);
    }
}

/// `ask` → `Option<String>`: the session's identity block ([`IdentitySource`]
/// over its lineage); `None` for a session of theuth's.
#[derive(Clone, Copy, Debug)]
pub struct Identity {
    /// Session.
    pub session: SessionId,
}

impl Message<Identity> for Agents {
    type Reply = Option<String>;

    async fn handle(&mut self, m: Identity, _: &mut Context<Self, Self::Reply>) -> Option<String> {
        self.identity_of(m.session).await
    }
}

impl Agents {
    /// 183 Z3-R3: `session`, or an ancestor, is a contact's inbox.
    pub(crate) fn under_inbox(&self, session: SessionId) -> bool {
        let mut cur = session;
        for _ in 0..64 {
            if self.network.is_inbox(cur) {
                return true;
            }
            match self.sessions.get(&cur).and_then(|l| l.parent.as_ref()) {
                Some((parent, _)) => cur = *parent,
                None => return false,
            }
        }
        false
    }

    /// [`IdentitySource::identity`] over `session`'s lineage; `None` without a
    /// source or for a session of theuth's. 125 §5.1: an advisor session
    /// speaks as the advisor, whatever the roster says.
    pub(crate) async fn identity_of(&self, session: SessionId) -> Option<String> {
        if self.advisors.contains(&session) {
            return Some(crate::advisor::identity::identity(
                &self.rt.data_dir,
                self.advisor_cfg.max_notes_per_update,
            ));
        }
        // 183 §7.6: a contact's inbox speaks as the exported agent — also after a restart,
        // before the contact writes again and before the roster's source joins (Z3-R3: the
        // persona of its last admission is kept with the inbox).
        if let Some(persona) = self.network.inbox_persona(session) {
            return persona.identity.clone();
        }
        if let Ok(Some(identity)) = self.store.a2a_inbox_identity(session).await {
            return identity;
        }
        let source = self.identity.as_ref()?;
        let lineage = self.lineage_of(session).await;
        source.identity(&lineage).await
    }

    /// `[session, parent, …, root]` from live actors, falling back to the store
    /// so post-restart sessions still resolve their full ancestry.
    pub(crate) async fn lineage_of(&self, session: SessionId) -> Vec<SessionId> {
        let mut lineage = vec![session];
        let mut cur = session;
        while let Some((parent, _)) = self.sessions.get(&cur).and_then(|l| l.parent.as_ref()) {
            if lineage.contains(parent) {
                break;
            }
            lineage.push(*parent);
            cur = *parent;
        }
        if let Ok(stored) = self.store_for(session).lineage(cur).await {
            for sid in stored.chain {
                if !lineage.contains(&sid) {
                    lineage.push(sid);
                }
            }
        }
        lineage
    }

    /// Whether `id` currently has live in-flight work on this engine: a live actor with
    /// a running turn, active child turn, queued spawn, pending approval, or active peer
    /// wait, or an ACP child whose boot respawn is pending or in flight.
    fn child_in_flight(&self, id: SessionId) -> bool {
        let live_actor = self.sessions.get(&id).is_some_and(|l| l.actor.is_alive());
        let active = live_actor
            && (self.running.contains(&id)
                || self.child_turns.contains_key(&id)
                || self.queued.contains_key(&id)
                || self.approvals.contains_key(&id)
                || self.waits.values().any(|w| w.session == id));
        #[cfg(not(target_os = "ios"))]
        let boot_respawn = self.boot.as_ref().is_some_and(|b| b.contains(id));
        #[cfg(target_os = "ios")]
        let boot_respawn = false;
        active || boot_respawn
    }

    /// All currently live (unfinished) non-stream subagent child sessions on this engine,
    /// each tagged with its direct `parent` and ancestry `lineage` so the limit gate can
    /// enforce both per-session (`max_live_children`) and agent-wide (`max_live_children_agent`) caps.
    pub(crate) async fn all_live_children(&self, parent_hint: SessionId) -> Vec<LiveChildInfo> {
        self.all_live_children_opt(Some(parent_hint)).await
    }

    async fn all_live_children_opt(&self, parent_hint: Option<SessionId>) -> Vec<LiveChildInfo> {
        let mut raw: Vec<(SessionId, SessionId, Option<String>)> = Vec::new();
        let mut seen: HashSet<SessionId> = HashSet::new();
        for (&id, l) in &self.sessions {
            let Some((p, ref name)) = l.parent else {
                continue;
            };
            if l.kind == SessionKind::Stream {
                continue;
            }
            if !l.actor.is_alive() {
                continue;
            }
            let unfinished = self.running.contains(&id)
                || self.child_turns.contains_key(&id)
                || self.queued.contains_key(&id)
                || self.approvals.contains_key(&id)
                || self.waits.values().any(|w| w.session == id);
            if unfinished && seen.insert(id) {
                raw.push((id, p, Some(name.clone())));
            }
        }
        // Check both the primary store and parent_hint's store (for private sessions),
        // counting a stored `child_result` wait only when its target is in flight on
        // this engine (ignoring stale rows left across restart or spared delivery).
        let primary = self.store.child_waits(crate::store::Scope::Here).await;
        let extra = match parent_hint {
            Some(hint) => {
                let hint_store = self.store_for(hint);
                if std::ptr::eq(&self.store, hint_store) {
                    None
                } else {
                    Some(hint_store.child_waits(crate::store::Scope::Here).await)
                }
            }
            None => None,
        };
        for waits in [primary].into_iter().chain(extra).flatten() {
            for w in waits {
                if let Ok(child) = w.target.parse::<SessionId>()
                    && !self
                        .sessions
                        .get(&child)
                        .is_some_and(|l| l.kind == SessionKind::Stream)
                    && self.child_in_flight(child)
                    && seen.insert(child)
                {
                    let name = self
                        .sessions
                        .get(&child)
                        .and_then(|l| l.parent.as_ref().map(|(_, n)| n.clone()));
                    raw.push((child, w.session, name));
                }
            }
        }
        let mut live: Vec<LiveChildInfo> = Vec::with_capacity(raw.len());
        for (session, parent, name) in raw {
            let mut lineage = self.lineage_of(parent).await;
            if !lineage.contains(&session) {
                lineage.insert(0, session);
            }
            live.push(LiveChildInfo {
                session,
                parent,
                name,
                lineage,
            });
        }
        live.sort_by_key(|a| a.session.0);
        live
    }
}

/// `ask` → `String`: `"Subagents: a (running), b (idle)"` or `""` — harness
/// truth for the compaction head (design doc 07 §8.4).
#[derive(Clone, Copy, Debug)]
pub struct Roster {
    /// Session whose children to list.
    pub session: SessionId,
}

/// `ask` → `()`. Registers (or replaces) a node the model may spawn on with
/// `spawn_subagent{agent: name}` (32 §6.5; the `RegisterUserSink` shape).
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Debug)]
pub struct RegisterNode {
    /// The name the model uses; one namespace with `agents.yaml`.
    pub name: String,
    /// The description shown after the name, e.g. `linux · theuth 0.4.1` or `macos · offline`.
    pub describe: String,
    /// Opens one connection per remote child.
    pub dialer: Arc<dyn acp::Dialer>,
}

/// `ask` → `()`. Forgets a node; a live child on it is unaffected.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Debug)]
pub struct UnregisterNode {
    /// The registered name.
    pub name: String,
}

/// `ask` → `Result<BroadcastReceipt, String>`: one human message to many
/// sessions with a per-row receipt (62 §0.1, §3.3). `Err` only for the
/// target cap; every per-session failure is a row.
#[derive(Clone, Debug)]
pub struct Broadcast(pub BroadcastRequest);

/// `ask` → `Vec<AgentInfo>`: every session with a live actor or a running
/// job, plus every root; `depth` from its own root, 0 for roots (62 §3.2).
/// A root reports `parent == id`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListActivity;

/// `ask` → `HashMap<SessionId, SessionActivity>`: the live facts of exactly
/// these sessions (62 §0.5), cold ones included. Internal: the tasks
/// sweep's liveness probe (WAKE-LIVE-CHILD D4).
#[derive(Clone, Debug)]
pub struct ActivityOf(pub Vec<SessionId>);

/// `tell` (internal): a queued child's permit was acquired; run its first
/// turn from the [`QueuedSpawn`] entry (gone = dropped meanwhile: the permit
/// is released untouched).
struct StartChildTurn {
    child: SessionId,
    permit: SpawnPermit,
}

/// `tell` (internal): a child turn hit `max_runtime_secs`; `.1` is the arm
/// ([`ChildTurn::arm`]) whose timer fired (178 F2).
struct ChildTimedOut(SessionId, u64);

const ADJECTIVES: [&str; 8] = [
    "quick", "calm", "bold", "keen", "brisk", "neat", "wise", "swift",
];
const NOUNS: [&str; 8] = [
    "otter", "heron", "fox", "lynx", "finch", "hare", "wren", "elk",
];

/// `Agents::session`'s `acp` argument: `(harness, cwd, cap, skills)` of a new
/// child on an external harness (06 §3.2, 75 §4).
type AcpSpawn = (String, Option<PathBuf>, Option<Risk>, Vec<String>);

/// Root metadata and initial environment inputs applied inside `acp_session` BEFORE
/// `inherit_approvals`, overlay materialization, and `AcpChild` spawn (joint review #4).
#[cfg(not(target_os = "ios"))]
struct AcpInitialRoot {
    project: Option<String>,
    notebook: Option<String>,
    mesh_id: Option<String>,
    system: bool,
    workspace: Option<String>,
    environments: Option<Vec<String>>,
}

impl Agents {
    /// Resolve a config/row id; on failure keep it raw and carry the message
    /// for the session's next round to surface.
    fn resolve_model(&self, id: &str) -> (Resolved, Option<String>) {
        match self.catalog.resolve(id, &*self.configured) {
            Ok(r) => (r, None),
            Err(e) => (
                Resolved {
                    id: id.to_owned(),
                    genai: id.to_owned(),
                    provider: None,
                    model: None,
                },
                Some(e),
            ),
        }
    }

    /// Live actor for `id`, resuming from the store (or creating the row) when
    /// needed. `acp` = `(harness, cwd, cap, skills)` runs a new child on an external
    /// harness (design doc 06 §3.2, 75 §4); a row whose `agent` column is set resumes on one.
    /// `pick` = `(model, effort)` chosen by the spawning parent for a new child
    /// (01 §2.4); `None` entries fall back to the subagent config.
    pub(crate) async fn session(
        &mut self,
        id: Option<SessionId>,
        parent: Option<(SessionId, &str)>,
        acp: Option<AcpSpawn>,
        pick: (Option<&str>, Option<&str>),
    ) -> anyhow::Result<(SessionId, LiveActor)> {
        let id = id.unwrap_or_default();
        if let Some(live) = self.sessions.get(&id).filter(|l| l.actor.is_alive()) {
            return Ok((id, live.actor.clone()));
        }
        // 51 §4.4: a closed private id is never recreated as a durable row.
        if self.closing.contains(&id) {
            anyhow::bail!("session closed");
        }
        // A private member, or a new child of one, lives in its root's tree.
        let private_root = self
            .private_member
            .get(&id)
            .or_else(|| parent.and_then(|p| self.private_member.get(&p.0)))
            .copied();
        let store = private_root
            .and_then(|r| self.private.get(&r))
            .map_or_else(|| self.store.clone(), |p| (*p.store).clone());
        let resources = private_root
            .and_then(|r| self.private.get(&r))
            .map_or_else(|| self.durable_resources.clone(), |p| p.resources.clone());
        let row = store.session(id).await?;
        // 125 §4.1/§4.2: the hidden advisor child is never a peer; the
        // advised session's loop hooks switch on when a link exists.
        let kind = row.as_ref().map(|r| r.kind).unwrap_or_default();
        // 141 §5.4: a watch-only child is the harness's; nothing here drives it.
        if kind == SessionKind::Observed || row.as_ref().is_some_and(|r| r.observed.is_some()) {
            anyhow::bail!("{OBSERVED}");
        }
        let advised = kind.is_conversational() && store.advisor_link(id).await?.is_some();
        if kind == SessionKind::Advisor {
            self.advisors.insert(id);
            self.communication.0.write().record_hidden(id);
        }
        let harness = acp
            .as_ref()
            .map(|a| a.0.clone())
            .or_else(|| row.as_ref().and_then(|r| r.agent.clone()));
        if let Some(_name) = harness {
            #[cfg(target_os = "ios")]
            anyhow::bail!("external ACP harnesses are not supported on iOS");
            #[cfg(not(target_os = "ios"))]
            {
                if private_root.is_some() {
                    anyhow::bail!("remote agents are unavailable in a private session");
                }
                let (cwd, cap, skills) = acp.map_or((None, None, Vec::new()), |a| (a.1, a.2, a.3));
                let actor = self
                    .acp_session(id, row, parent, _name, cwd, pick, cap, skills, None)
                    .await?;
                return Ok((id, actor));
            }
        }
        // 136 R-22: the cap set before a restart still meters the resumed turn.
        let budget = store.budget(id).await?;
        let desk = row.as_ref().and_then(|r| r.desk.clone());
        let stream_of = row.as_ref().and_then(|r| r.stream_of);
        let stream_label = if stream_of.is_some() {
            row.as_ref().and_then(|r| r.name.clone())
        } else if desk.is_some() {
            Some("s0".to_owned())
        } else {
            None
        };
        let mut inherited_fallback: Vec<crate::FallbackModel> = Vec::new();
        let (model, effort, state, parent, resumed) = match row {
            Some(row) => {
                let (epoch, head, history) = store.frame(id).await?;
                // A row with history belonged to an earlier process whose work
                // cannot be proven stopped (47 §4.5), see `Agents::ledger`.
                let resumed = epoch > 0 || !history.is_empty();
                let mut state = SessionState::resume(epoch, head, history);
                // 47 §5.2: the structured plan, not a parsed summary.
                let todos = store.todos(id).await?;
                state.todos = todos.items;
                state.todo_version = todos.version;
                // 109 §4.5: the persisted `last_stop` / `finished_at`, so a
                // cold session reports its real end after a restart.
                if let Ok(Some(stop)) = store.last_stop(id).await {
                    self.last_stop.entry(id).or_insert(stop);
                }
                (
                    self.resolve_model(&row.model),
                    row.effort,
                    state,
                    row.parent.zip(row.name),
                    resumed,
                )
            }
            None => {
                let sub_effort = self
                    .subagent_effort
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone();
                let preferred = self
                    .subagent_model
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                    .map(|r| r.id.clone());
                let desk_model = parent
                    .and_then(|(p, _)| self.desk_models.get(&p))
                    .and_then(|m| m.as_deref());
                let desk_effort = parent.and_then(|(p, _)| self.desk_efforts.get(&p));
                let (model, effort) = match parent {
                    // 148 E2: an explicit pick, then the desk agent's model
                    // when the parent is a desk, then the subagent default.
                    // 194: the effort follows the same chain.
                    Some(_) => (
                        pick.0
                            .or(desk_model)
                            .or(preferred.as_deref())
                            .unwrap_or(&self.default_model),
                        pick.1
                            .map(str::to_owned)
                            .or_else(|| desk_effort.cloned())
                            .or(sub_effort)
                            .or_else(|| self.default_effort.clone()),
                    ),
                    None => (
                        pick.0.unwrap_or(self.default_model.as_str()),
                        pick.1
                            .map(str::to_owned)
                            .or_else(|| self.default_effort.clone()),
                    ),
                };
                // 01a25c67: a native child of a desk that names no `model` runs on the
                // desk's model, so it carries the desk's usage-limit `fallback:` list.
                if pick.0.is_none()
                    && let Some((p, _)) = parent
                    && let Some(l) = self.desk_fallbacks.get(&p)
                {
                    inherited_fallback = l.clone();
                }
                let model = self.resolve_model(model);
                // 148 R1 F6: an inherited default effort (not a pick) that the
                // chosen model does not take would 400 the first call: drop it,
                // as `set_model` does for an in-session switch.
                let effort = effort.filter(|e| {
                    pick.1.is_some()
                        || model
                            .0
                            .model
                            .as_ref()
                            .is_none_or(|m| m.validate_effort(e).is_ok())
                });
                store
                    .create_session(
                        id,
                        &model.0.id,
                        parent.map(|p| p.0),
                        parent.map(|p| p.1),
                        None,
                    )
                    .await?;
                // `tool_registry`: under `cfg(test)` only this test's live registry, never a
                // dead one another test's runtime left registered (that failed every new root).
                if parent.is_none()
                    && desk.is_none()
                    && let Some(reg) = crate::communication::network::tool_registry()
                        .ok()
                        .flatten()
                {
                    let defaults = reg.ask(DefaultHiddenCategories).await?;
                    if !defaults.is_empty() {
                        store.set_session_hidden(id, &defaults).await?;
                        if private_root.is_some() {
                            // `inherit_approvals` reads the durable store; private roots
                            // persist to their private store, so seed the registry directly.
                            reg.ask(RestoreHidden {
                                session: id,
                                tools: defaults,
                            })
                            .await?;
                        }
                    }
                }
                if let Some(e) = &effort {
                    store.set_effort(id, Some(e)).await?;
                }
                (
                    model,
                    effort,
                    SessionState::resume(0, None, Vec::new()),
                    parent.map(|(p, n)| (p, n.to_string())),
                    false,
                )
            }
        };
        let depth = store.depth(id).await?;
        self.inherit_approvals(id, parent.as_ref().map(|p| p.0))
            .await;
        // A private tree is never mirrored into the peer topology (51 §4.2);
        // `mirror` reads the durable store, so for a member this is a no-op.
        self.mirror(id).await;
        // 50 §8: a peer-opened bounded turn draws from the recipient's own
        // orchestrator tree (01 §2.6) — resolved here for a new child and
        // for a session loaded lazily after a restart alike.
        let root = match &parent {
            Some((p, _)) => store.root_of(*p).await?,
            None => id,
        };
        let permits = self.tree_pools(root).native.clone();
        // 137: register with the endless service — the pump starts when
        // `sessions.memory` is `endless`; a private tree hands over its own
        // store. A native child of a parent running the endless frame gets
        // the R1-D1 note (its opener carries the view, `start_child_turn`).
        // 238: a desk stream shares its desk's exact system prompt (never CHILD_VIEW_NOTE).
        let parent_view = kind != SessionKind::Stream
            && parent
                .as_ref()
                .is_some_and(|(p, _)| self.endless.active(*p));
        let forked_log_frame = match stream_of {
            Some(desk_id) => match self.live(desk_id) {
                Some(LiveActor::Native(desk_actor)) => desk_actor
                    .ask(crate::loop_::LogMemoryNow)
                    .await
                    .ok()
                    .flatten()
                    .filter(|snap| snap.initialized)
                    .map(|snap| (snap.marker_count, snap.marker_blocks, snap.ledger)),
                _ => None,
            },
            None => None,
        };
        let (fallback_list, fallback_primary) = match self.desk_fallbacks.get(&id) {
            Some(l) => (self.resolve_fallback(id, l), Some(self.desk_primary(id))),
            None => (
                self.resolve_fallback(id, &inherited_fallback),
                Some(model.0.id.clone()),
            ),
        };
        let desk_suggestions = self.desk_suggestions.get(&id).copied().unwrap_or_else(|| {
            desk.as_deref()
                .zip(self.identity.as_ref())
                .is_some_and(|(agent, src)| src.desk_suggestions(agent))
        });
        let attached = Attached {
            model: model.0.clone(),
            effort: effort.as_deref().and_then(effort_of),
            agent: desk.unwrap_or_else(|| "theuth".to_owned()),
            store: private_root.map(|_| store.clone()),
        };
        if let Err(e) = self.endless.attach(id, attached).await {
            tracing::warn!(session = %id, "endless attach: {e:#}");
        }
        // 183 §7.6, Z3-R2: a contact's inbox is capped and default-deny before its actor
        // exists (after a restart, or a child result waking it), failing closed: limits not
        // installed, no actor.
        self.reinstall_contact_limits(id)
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        // Unbounded (R2.6): `route` awaits `tell_input` inside a supervisor
        // handler; a full bounded mailbox here would stall the engine.
        let mut session = Session::new(
            id,
            depth,
            model,
            effort.as_deref().and_then(effort_of),
            state,
            self.cfg.clone(),
            self.compact_style.clone(),
            self.title_model.clone(),
            self.vision_model.clone(),
            self.escalate_model.clone(),
            self.subagent_model.clone(),
            store,
            self.client.clone(),
            self.auth.clone(),
            self.rt.clone(),
            self.catalog.clone(),
            self.pool.clone(),
            permits,
            resources,
        )
        .with_kind(kind)
        .with_desk_suggestions(desk_suggestions)
        .with_fallback(fallback_list, fallback_primary)
        .with_stream(stream_of, stream_label)
        .with_advisor(advised)
        .with_budget(budget)
        .with_polish_model(self.polish_model.clone())
        .with_approval_model(self.approval_model.clone())
        .with_knowledge_harvester_model(self.knowledge_harvester_model.clone())
        .with_role_efforts(self.role_efforts.clone())
        .with_subagent_effort(self.subagent_effort.clone())
        .with_epochs_settings(self.epochs_settings.clone())
        .with_endless(self.endless.clone())
        .with_log(self.log_index.clone())
        .with_parent_view(parent_view)
        .with_limit_gate(self.limit_gate.clone())
        .with_clock(self.clock.clone())
        .with_limits(self.limits.clone());
        if let Some((marker_count, marker_blocks, ledger)) = forked_log_frame {
            session = session.with_forked_log_frame(marker_count, marker_blocks, ledger);
        }
        let direct_owner_turn = Some(session.direct_owner_turn_flag());
        let actor = Session::spawn_with_mailbox(session, runtime::subscriber_mailbox());
        let actor = LiveActor::Native(actor);
        self.ledger
            .register(id, parent.as_ref().map(|p| p.0), resumed);
        if let Some((p, ref n)) = parent {
            self.display_activity.record_parent(id, p, n.clone());
        }
        self.display_activity.clear_stopped(id);
        self.sessions.insert(
            id,
            Live {
                actor: actor.clone(),
                parent,
                kind,
                direct_owner_turn,
            },
        );
        // A new child of a private tree joins it: the registry learns the
        // superset so its resources and every owner's routing cover it.
        if let Some(root) = private_root
            && !self.private_member.contains_key(&id)
        {
            self.private_member.insert(id, root);
            if let Some(p) = self.private.get_mut(&root) {
                p.members.push(id);
            }
            self.open_tree(root).await;
        }
        Ok((id, actor))
    }

    /// Make `id`'s persisted lineage known to the policy (50 §2.1: ancestry
    /// checks use stored topology, so a lazily resumed or freshly created
    /// row never routes with a dangling link). Idempotent; a row that cannot
    /// be read stays unknown and every route for it fails closed.
    pub(crate) async fn mirror(&mut self, id: SessionId) {
        let root = self.communication.0.read().root_of(id);
        match root {
            Err(_) => {
                let lineage = self.store.lineage(id).await;
                self.apply_lineage(id, lineage);
            }
            Ok(root) => self.refresh_root(root).await,
        }
        self.sync_opt_out(id).await;
    }

    /// 183 §6.6: a known root owned by another engine changed its scope or alias there (a
    /// replicated row): the live policy follows, so a scope flipped on B reaches A's routes.
    /// A root of ours is the policy's own (`SetPeerScope` writes both); one whose row agrees
    /// is left alone.
    async fn refresh_root(&mut self, root: SessionId) {
        if self.remote_owner(root).await.is_none() {
            return;
        }
        let Ok(Some((scope, alias))) = self.store.root_scope(root).await else {
            return;
        };
        let changed = {
            let p = self.communication.0.read();
            match p.state(Some(root)) {
                Ok(s) if s.scope == scope && s.alias == alias => return,
                Ok(s) => s.scope != scope,
                Err(_) => return,
            }
        };
        let _ = self
            .revoking(|p| p.set_scope(root, scope, Some(alias.unwrap_or_default())))
            .await;
        if changed {
            self.expire_waits("scope changed", |w| !w.generation.live());
            // Boxed: the revoke path can reach `mirror` again (an intake spawning an actor).
            Box::pin(self.network_revoked(Some(root), "scope changed")).await;
        }
        self.communication_changed(Some(root)).await;
    }

    /// 183 R1 (S1): the row's agent-messaging opt-out (`sessions.communication
    /// = 0`) onto the live policy, both ways. The row is the truth after a
    /// restart or a move, and an opt-in written on another engine must not
    /// leave a stale opt-out here (A→B→A). The setter writes the row first.
    async fn sync_opt_out(&self, id: SessionId) {
        let Ok(Some((_, communication))) = self.store.session_settings(id).await else {
            return;
        };
        let out = communication == Some(false);
        let mut p = self.communication.0.write();
        if p.state(Some(id)).is_ok_and(|s| s.opted_out != out) {
            let _ = p.set_session(id, !out);
        }
    }

    /// [`Self::mirror`] given its lineage read, which 176 E1 may have done
    /// off the mailbox: a no-op when `id` became known meanwhile, and a root
    /// already known keeps its live scope (a `SetPeerScope` since the read
    /// is never undone).
    fn apply_lineage(&self, id: SessionId, lineage: anyhow::Result<store::communication::Lineage>) {
        let lineage = match lineage {
            Ok(l) => l,
            // No row: nothing to mirror; every route for `id` fails closed.
            Err(e) if e.downcast_ref::<CommError>() == Some(&CommError::NotFound) => return,
            Err(e) => {
                tracing::error!(session = %id, "lineage: {e:#}");
                return;
            }
        };
        let mut p = self.communication.0.write();
        if p.root_of(id).is_ok() {
            return;
        }
        let root = lineage.root();
        if p.root_of(root).is_err() {
            if let Err(e) = p.record_root(root, lineage.scope) {
                tracing::error!(session = %root, "record_root: {e}");
                return;
            }
            if lineage.alias.is_some() {
                let _ = p.set_scope(root, lineage.scope, lineage.alias.clone());
            }
        }
        // Root first, then each child of the one just recorded.
        for pair in lineage.chain.windows(2).rev() {
            if let Err(e) = p.record_child(pair[0], pair[1]) {
                tracing::error!(session = %pair[0], "record_child: {e}");
                return;
            }
        }
    }

    /// Spawn an [`AcpChild`] for `id` on harness `name` — an `agents.yaml`
    /// entry, else a registered node (32 §6.5) — a new row (model column = the
    /// harness name) or a resume of `row` with its stored ACP session id
    /// (design doc 06 §3.2, §3.6). For a node, `pick` (model, effort) and
    /// `cap` travel in `session/new` `_meta` with the parent's identity (67
    /// §8); a local harness picks its own. A new child on a local harness
    /// gets the `always` skills plus `skills` written into its cwd first
    /// (75 §4); the actor removes them when it stops.
    #[allow(clippy::too_many_arguments)]
    #[cfg(not(target_os = "ios"))]
    async fn acp_session(
        &mut self,
        id: SessionId,
        row: Option<SessionSummary>,
        parent: Option<(SessionId, &str)>,
        name: String,
        cwd: Option<PathBuf>,
        pick: (Option<&str>, Option<&str>),
        cap: Option<Risk>,
        skills: Vec<String>,
        initial_root: Option<AcpInitialRoot>,
    ) -> anyhow::Result<LiveActor> {
        let entries = acp::load(&self.rt.data_dir)?;
        let (harness, engine) = crate::peers::parse_agent(&name).map_err(anyhow::Error::msg)?;
        let node = self
            .nodes
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(engine)
            .map(|(_, d)| d.clone());
        let abs_data_dir = if self.rt.data_dir.is_absolute() {
            self.rt.data_dir.clone()
        } else {
            std::env::current_dir()
                .map(|d| d.join(&self.rt.data_dir))
                .unwrap_or_else(|_| self.rt.data_dir.clone())
        };
        let parent_env = row
            .as_ref()
            .and_then(|r| r.parent)
            .or_else(|| parent.map(|(p, _)| p))
            .map_or_else(String::new, |p| p.to_string());
        enum PendingTransport {
            Process(Box<acp::Entry>),
            Dial(Arc<dyn acp::Dialer>),
        }
        let (
            pending_transport,
            fallback_model,
            meta,
            model,
            effort,
            harness_skills,
            mcp,
            mcp_allow,
            steer,
            plugin_wire,
            remote_engine,
        ) = match (harness, entries.get(engine), node) {
            // A local harness: `model` and `effort` through its options
            // after `session/new` (67 §8, 75 §8).
            (None, Some(entry), _) => {
                let mut entry_cfg = entry.clone();
                let mut claude_plugin_dir = None;
                if entry_cfg.plugin_enabled() {
                    let plugin_root = crate::harness_plugins::plugin_root(&abs_data_dir);
                    let detected = acp::HarnessKind::detect(
                        Some(engine),
                        Some(&entry_cfg.command),
                        &entry_cfg.args,
                        None,
                    );
                    match detected {
                        Some(acp::HarnessKind::Claude) | None => {
                            match crate::harness_plugins::extract_plugin(
                                &abs_data_dir,
                                acp::HarnessKind::Claude.plugin_dir_name(),
                            ) {
                                Ok(dir) => claude_plugin_dir = Some(dir),
                                Err(e) => tracing::warn!(
                                    harness = %engine,
                                    "failed to extract claude-code plugin: {e}"
                                ),
                            }
                        }
                        Some(acp::HarnessKind::Codex) => {
                            if let Err(e) = crate::harness_plugins::extract_plugin(
                                &abs_data_dir,
                                acp::HarnessKind::Codex.plugin_dir_name(),
                            ) {
                                tracing::warn!(harness = %engine, "failed to extract codex plugin: {e}");
                            } else {
                                let existing =
                                    entry_cfg.env.get("CODEX_CONFIG").map(String::as_str);
                                match crate::harness_plugins::build_codex_config(
                                    &plugin_root,
                                    existing,
                                ) {
                                    Ok(json) => {
                                        entry_cfg.env.insert("CODEX_CONFIG".to_owned(), json);
                                    }
                                    Err(e) => tracing::warn!(
                                        harness = %engine,
                                        "failed to build CODEX_CONFIG: {e}"
                                    ),
                                }
                            }
                        }
                        Some(acp::HarnessKind::Omp) => {
                            match crate::harness_plugins::extract_plugin(
                                &abs_data_dir,
                                acp::HarnessKind::Omp.plugin_dir_name(),
                            ) {
                                Ok(dir) => crate::harness_plugins::append_omp_args(
                                    &mut entry_cfg.args,
                                    &dir.join("theuth.ts"),
                                ),
                                Err(e) => tracing::warn!(
                                    harness = %engine,
                                    "failed to extract omp plugin: {e}"
                                ),
                            }
                        }
                        Some(acp::HarnessKind::Antigravity) => {
                            if let Err(e) = crate::harness_plugins::extract_plugin(
                                &abs_data_dir,
                                acp::HarnessKind::Antigravity.plugin_dir_name(),
                            ) {
                                tracing::warn!(
                                    harness = %engine,
                                    "failed to extract antigravity plugin: {e}"
                                );
                            } else if let Some(home) = std::env::home_dir()
                                && let Err(e) = crate::harness_plugins::install_antigravity_plugin(
                                    &plugin_root,
                                    &home,
                                )
                            {
                                tracing::warn!(
                                    harness = %engine,
                                    "failed to install antigravity plugin: {e}"
                                );
                            }
                        }
                    }
                }
                let theuth_bin = std::env::current_exe()
                    .ok()
                    .map(|p| {
                        std::fs::canonicalize(&p)
                            .unwrap_or(p)
                            .to_string_lossy()
                            .into_owned()
                    })
                    .unwrap_or_default();
                entry_cfg
                    .env
                    .insert("THEUTH_SESSION_ID".to_owned(), id.to_string());
                entry_cfg.env.insert(
                    "THEUTH_DATA_DIR".to_owned(),
                    abs_data_dir.to_string_lossy().into_owned(),
                );
                entry_cfg.env.insert("THEUTH_BIN".to_owned(), theuth_bin);
                entry_cfg
                    .env
                    .insert("THEUTH_HARNESS".to_owned(), engine.to_owned());
                entry_cfg.env.insert("THEUTH_PARENT".to_owned(), parent_env);
                (
                    PendingTransport::Process(Box::new(entry_cfg)),
                    entry.model.clone(),
                    None,
                    pick.0.map(str::to_owned),
                    pick.1.map(str::to_owned),
                    Some((
                        entry.skills.unwrap_or(true),
                        entry
                            .skills_dir
                            .clone()
                            .unwrap_or_else(|| acp::DEFAULT_SKILLS_DIR.into()),
                    )),
                    entry.mcp_enabled(),
                    entry.mcp_allow.clone(),
                    entry.steer_for(Some(engine)),
                    Some((engine.to_owned(), claude_plugin_dir)),
                    None,
                )
            }
            // A node: native there, or its own `harness`; either way the
            // instructions ride in `session/new` `_meta`.
            (_, _, Some(dialer)) => {
                let (inherited_project, inherited_envs) = match parent {
                    Some((parent_id, _)) => {
                        let proj = self
                            .store
                            .session(parent_id)
                            .await
                            .ok()
                            .flatten()
                            .and_then(|r| r.project);
                        let envs =
                            self.store
                                .session_environments(parent_id)
                                .await
                                .map_err(|e| {
                                    anyhow::anyhow!(
                                        "load parent session {parent_id} environments: {e:#}"
                                    )
                                })?;
                        (proj, envs)
                    }
                    None => (None, Vec::new()),
                };
                let remote_engine = dialer.engine_id().map(str::to_owned);
                let meta = acp::SessionMeta {
                    model: pick.0.map(str::to_owned),
                    effort: pick.1.map(str::to_owned),
                    tools: cap,
                    parent: parent.map(|p| p.0.to_string()),
                    parent_engine: dialer.caller_id(),
                    harness: harness.map(str::to_owned),
                    project: inherited_project,
                    environments: inherited_envs,
                };
                (
                    PendingTransport::Dial(dialer),
                    // A node's native session reports no model select, and the child's `agent` and `model`
                    // columns hold the node's name: the spawn's own model is the one it runs, recorded as the
                    // `harness_model` unless the node reports one (a harness on it does).
                    pick.0.map(str::to_owned),
                    Some(meta),
                    None,
                    None,
                    None,
                    false,
                    Vec::new(),
                    acp::Steer::default(),
                    None,
                    remote_engine,
                )
            }
            _ => anyhow::bail!(
                "{}",
                crate::peers::unknown(engine, &entries, &node_lines(&self.nodes))
            ),
        };
        let cwd_path = cwd
            .clone()
            .or_else(|| {
                row.as_ref()
                    .and_then(|r| r.cwd.as_deref().map(PathBuf::from))
            })
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        // 75 §4: skills into the cwd before the row exists, so a bad cwd or
        // name is a clean spawn error. A resume (75 §10) writes the row's
        // stored names back — the stopped actor removed them; a directory
        // still there is left alone, and a name no longer in the index is
        // dropped with a warning and a note to the child, not a failure.
        let mut stored_names = Vec::new();
        let mut notes = Vec::new();
        let names: &[String] = match &row {
            Some(_) => {
                let index = crate::skills::index(&crate::skills::dir(&self.rt.data_dir));
                for name in self.store.acp_skills(id).await? {
                    if index.iter().any(|s| s.name == name) {
                        stored_names.push(name);
                    } else {
                        tracing::warn!(session = %id, skill = %name, "stored skill no longer exists, not materialised on resume");
                        notes.push(format!(
                            "skill {name} no longer exists and was not materialised"
                        ));
                    }
                }
                &stored_names
            }
            None => &skills,
        };
        let materialised = match (&row, harness_skills) {
            (_, Some((true, dir))) => crate::skills::materialise(
                &crate::skills::dir(&self.rt.data_dir),
                &cwd_path,
                &dir,
                names,
                &id.to_string(),
            )
            .map_err(anyhow::Error::msg)?,
            (None, Some((false, _))) if !skills.is_empty() => {
                anyhow::bail!("`{engine}` has `skills: false` in agents.yaml")
            }
            (None, None) if !skills.is_empty() => {
                anyhow::bail!("`skills` cannot be written into a node's cwd")
            }
            _ => Default::default(),
        };
        let mcp_servers = if mcp {
            vec![mcp_shim(&self.rt.data_dir, id, &mcp_allow)?]
        } else {
            Vec::new()
        };
        // An existing row belonged to an earlier process (see `Agents::ledger`).
        let resumed = row.is_some();
        let (parent, resume) = match row {
            Some(row) => {
                if row.remote_engine.is_none()
                    && let Some(eng) = remote_engine.as_deref()
                    && let Err(e) = self.store.set_remote_engine(id, eng).await
                {
                    tracing::warn!(session = %id, "set_remote_engine: {e:#}");
                }
                (row.parent.zip(row.name), self.store.acp_session(id).await?)
            }
            None => {
                self.store
                    .create_session(id, &name, parent.map(|p| p.0), parent.map(|p| p.1), None)
                    .await?;
                // 06 §8.4: the resolved cwd is stored, so a resume passes
                // the session's own directory (opencode 2 requires it).
                if let Err(e) = self
                    .store
                    .set_acp(id, &name, Some(&cwd_path), &skills)
                    .await
                {
                    let _ = self.store.delete_session(id).await;
                    return Err(e);
                }
                if let Some(eng) = remote_engine.as_deref()
                    && let Err(e) = self.store.set_remote_engine(id, eng).await
                {
                    let _ = self.store.delete_session(id).await;
                    return Err(e);
                }
                (parent.map(|(p, n)| (p, n.to_string())), None)
            }
        };
        // Apply root metadata + initial environments, restore overlay/guard, and build the wrapped
        // transport BEFORE spawning `AcpChild`; on any failure on a fresh session, tear down env
        // state and delete the DB row so nothing leaks unguarded (joint review #4).
        let setup_res: anyhow::Result<(acp::Transport, bool)> = async {
            if let Some(init) = initial_root {
                tools::seat::set_cwd(id, Some(cwd_path.clone()));
                if init.project.is_some() {
                    self.store.set_project(id, init.project.as_deref()).await?;
                    self.search.invalidate();
                }
                if let Some(nb) = init.notebook.as_deref().filter(|n| !n.is_empty()) {
                    self.store.set_notebook(id, Some(nb)).await?;
                }
                if let Some(mesh_id) = init.mesh_id.as_deref().filter(|s| !s.is_empty()) {
                    self.store.set_mesh_id(id, Some(mesh_id)).await?;
                }
                if init.system {
                    self.store.set_kind(id, SessionKind::System).await?;
                }
                let env_workspace = if init.system {
                    None
                } else {
                    crate::env_hooks::set_session_created_lens(id, init.workspace.clone());
                    init.workspace.as_deref()
                };
                resolve_and_persist_initial_session_environments(
                    &self.store,
                    &self.store,
                    id,
                    init.environments.as_deref(),
                    init.project.as_deref(),
                    env_workspace,
                )
                .await
                .map_err(anyhow::Error::msg)?;
            }
            self.inherit_approvals(id, parent.as_ref().map(|p| p.0))
                .await;
            // 193 B1: the child's tools (its MCP shim's `session_call_tool`) resolve relative paths
            // where the harness runs, keeping the parent's write_root. The registry's `SetParent` is
            // a `tell` and `inherit_approvals` may already have seated the child from its row (an
            // entry `seat::inherit` would not touch), so copy the write_root here, then the cwd.
            if let Some((p, _)) = &parent
                && tools::seat::seat_of(id).write_root.is_none()
            {
                tools::seat::set_write_root(id, tools::seat::seat_of(*p).write_root);
            }
            tools::seat::set_cwd(id, Some(cwd_path.clone()));
            self.mirror(id).await;
            // 232 §6–7 / R6 #3: refuse to spawn any ACP/external harness child if environment
            // restoration or guard setup paused the session (fail closed: never spawn unguarded).
            refuse_if_session_env_paused(id)?;
            // Apply session environment overlay (and SpawnWrap when guarded) after `inherit_approvals`
            // has materialized any inherited or initial environments.
            let mut disable_inner_sandbox = false;
            let transport = match pending_transport {
                PendingTransport::Dial(dialer) => acp::Transport::Dial(dialer),
                PendingTransport::Process(mut entry_cfg) => {
                    if let Some(ov) = tools::spawn_wrap::fetch_session_overlay(id).await? {
                        let overlay_env = tools::spawn_wrap::resolved_overlay_env(&ov);
                        for (k, v) in overlay_env {
                            entry_cfg.env.insert(k, v);
                        }
                        if ov.guarded {
                            let Some(wrap) = tools::spawn_wrap::spawn_wrap() else {
                                anyhow::bail!(
                                    "environment requires guard: sandboxed, but no guard runtime (SpawnWrap) is installed"
                                );
                            };
                            // 232 §8: disable inner harness sandboxes so theuth's outer OS guard is
                            // the single kernel boundary (avoids macOS nested Seatbelt exit 71).
                            // - Claude Code (`claude-agent-acp`): handled via `_meta.claudeCode.options`
                            //   (`settings: {"sandbox":{"enabled":false}}` + `sandbox: {"enabled":false}`)
                            //   inside `acp::Harness::connect_with_disable_inner_sandbox`.
                            // - Codex (`codex-acp`): handled via ACP mode `agent-full-access` inside
                            //   `connect_with_disable_inner_sandbox`; direct `codex` CLI gets `--sandbox`.
                            disable_inner_sandbox = true;
                            let kind = acp::HarnessKind::detect(
                                Some(engine),
                                Some(&entry_cfg.command),
                                &entry_cfg.args,
                                None,
                            );
                            if kind == Some(acp::HarnessKind::Codex) {
                                let is_codex_acp = entry_cfg.command.contains("codex-acp")
                                    || entry_cfg.args.iter().any(|a| a.contains("codex-acp"));
                                if !is_codex_acp
                                    && !entry_cfg
                                        .args
                                        .iter()
                                        .any(|a| a == "--sandbox" || a.contains("sandbox_mode"))
                                {
                                    entry_cfg.args.push("--sandbox".to_owned());
                                    entry_cfg.args.push("danger-full-access".to_owned());
                                }
                            }
                            let wrapped = wrap
                                .wrap_command(tools::spawn_wrap::SpawnSpec {
                                    session: id,
                                    program: PathBuf::from(&entry_cfg.command),
                                    args: entry_cfg.args.clone(),
                                    cwd: cwd_path.clone(),
                                    env: entry_cfg.env.clone(),
                                    is_pty: false,
                                    requested_envs: ov.env_names.clone(),
                                })
                                .await?;
                            entry_cfg.command = wrapped.program.to_string_lossy().into_owned();
                            entry_cfg.args = wrapped.args;
                            entry_cfg.env = wrapped.env;
                        }
                    }
                    acp::Transport::Process(entry_cfg.config())
                }
            };
            Ok((transport, disable_inner_sandbox))
        }
        .await;
        let (transport, disable_inner_sandbox) = match setup_res {
            Ok(v) => v,
            Err(e) => {
                if !resumed {
                    crate::env_hooks::notify_session_ended(id).await;
                    let _ = self.store.delete_session(id).await;
                }
                return Err(e);
            }
        };
        // 176 A2: a child parked idle is back. Like `relaunch_acp_child`,
        // a cancelled last turn is not to be picked up from the replay.
        if let Some(at) = self.parked.remove(&id) {
            tracing::info!(
                "acp: resumed parked child session={id} after={}s",
                at.elapsed().as_secs()
            );
            if self
                .last_stop
                .get(&id)
                .is_some_and(|(r, _)| r == "cancelled")
            {
                notes.push(crate::acp_child::CANCELLED_NOTE.to_owned());
            }
        }
        // Unbounded (R2.6): the supervisor `tell`s into this mailbox from
        // its own handlers and must never block on a chatty harness.
        let child = AcpChild::new(
            id,
            name,
            transport,
            cwd_path,
            resume,
            fallback_model,
            meta,
            model,
            effort,
            self.request_deadline(),
            self.store.clone(),
            self.rt.clone(),
            materialised,
            mcp_servers,
        )
        .with_activity(self.cfg.activity)
        .with_steer(steer)
        .with_clock(self.clock.clone())
        .with_disable_inner_sandbox(disable_inner_sandbox);
        let child = match plugin_wire {
            Some((key, claude_dir)) => child.with_plugin(key, claude_dir),
            None => child,
        };
        let actor = LiveActor::Acp(AcpChild::spawn_with_mailbox(
            child,
            runtime::subscriber_mailbox(),
        ));
        if let LiveActor::Acp(a) = &actor {
            for n in notes {
                let _ = a.tell(crate::acp_child::Note(n)).await;
            }
        }
        self.ledger
            .register(id, parent.as_ref().map(|p| p.0), resumed);
        if let Some((p, ref n)) = parent {
            self.display_activity.record_parent(id, p, n.clone());
        }
        self.display_activity.clear_stopped(id);
        self.sessions.insert(
            id,
            Live {
                actor: actor.clone(),
                parent,
                kind: SessionKind::Chat,
                direct_owner_turn: None,
            },
        );
        Ok(actor)
    }

    /// Subagents inherit the parent's approval switch, hidden tools and
    /// always-ask entries. 183 §4.5 (D4): the row's approvals pin, hidden
    /// tools, always-ask entries (219 §3.2) and agent-messaging opt-out are
    /// applied here, so a restart, resume or take keeps them before the first
    /// tool call.
    async fn inherit_approvals(&mut self, id: SessionId, parent: Option<SessionId>) {
        let reg = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR)
            .ok()
            .flatten();
        if let Some(parent) = parent
            && let Some(reg) = &reg
        {
            let _ = reg
                .tell(SetParent {
                    session: id,
                    parent,
                })
                .await;
        }
        let store = self.store_for(id).clone();
        let (pin, _) = match store.session_settings(id).await {
            Ok(Some(s)) => s,
            Ok(None) => return,
            Err(e) => {
                tracing::error!(session = %id, "session settings: {e:#}");
                return;
            }
        };
        // `None` too: a pin this registry held from before a move away is stale.
        if let Some(reg) = &reg {
            let _ = reg.ask(RestoreApprovals { session: id, pin }).await;
            // Empty too, for the same reason; a list that does not parse
            // leaves the registry as it is.
            match store.session_hidden(id).await {
                Ok(tools) => {
                    let _ = reg.ask(RestoreHidden { session: id, tools }).await;
                }
                Err(e) => tracing::error!(session = %id, "hidden tools: {e:#}"),
            }
            // 245: restore the session's frozen profile loadout (never re-resolving from disk).
            // Uses `store_for(id)` so private `:memory:` sessions also restore their loadout.
            // Corrupt `loadout_json` fails CLOSED to base floor + owner-visible session error,
            // never silently open to Everything.
            match store.session_loadout(id).await {
                Ok(loadout) => {
                    let _ = reg
                        .ask(tools::SetLoadout {
                            session: id,
                            loadout,
                        })
                        .await;
                }
                Err(e) => {
                    tracing::error!(
                        session = %id,
                        "session loadout corrupt, failing closed to base floor: {e:#}"
                    );
                    let closed = tools::SessionLoadout::fail_closed(
                        &[],
                        chrono::Utc::now().timestamp_millis(),
                    );
                    let _ = reg
                        .ask(tools::SetLoadout {
                            session: id,
                            loadout: Some(closed),
                        })
                        .await;
                    self.error(
                        id,
                        format!(
                            "session profile loadout is corrupt ({e:#}); failed closed to base tools only"
                        ),
                    )
                    .await;
                }
            }
            // 219 §3.2: as the hides, but a list that cannot be read fails
            // closed (`AlwaysAskUnreadable`), never silently open.
            self.restore_always_ask(reg, id).await;
            // An ancestor not spawned here yet (a subagent resumed before its
            // parent) has neither its entries nor its own parent link in the
            // registry: restore both from the stored chain so the child
            // inherits them from its first call. A spawned one did this itself.
            match store.ancestors(id).await {
                Ok(chain) => {
                    for (i, &a) in chain.iter().enumerate() {
                        if self.sessions.contains_key(&a) {
                            continue;
                        }
                        if let Some(&parent) = chain.get(i + 1) {
                            let _ = reg
                                .ask(tools::registry::LinkAncestor { session: a, parent })
                                .await;
                        }
                        self.restore_always_ask(reg, a).await;
                        match store.session_loadout(a).await {
                            Ok(Some(loadout)) => {
                                let _ = reg
                                    .ask(tools::SetLoadout {
                                        session: a,
                                        loadout: Some(loadout),
                                    })
                                    .await;
                            }
                            Ok(None) => {}
                            Err(e) => {
                                tracing::error!(
                                    session = %a,
                                    "ancestor session loadout corrupt, failing closed to base floor: {e:#}"
                                );
                                let closed = tools::SessionLoadout::fail_closed(
                                    &[],
                                    chrono::Utc::now().timestamp_millis(),
                                );
                                let _ = reg
                                    .ask(tools::SetLoadout {
                                        session: a,
                                        loadout: Some(closed),
                                    })
                                    .await;
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::error!(session = %id, "always-ask: parent chain unreadable, every mutating call asks: {e:#}");
                    let _ = reg
                        .ask(tools::registry::AlwaysAskUnreadable { session: id })
                        .await;
                }
            }
        }
        // 183 R1 (S1): the opt-out both ways, as every reader applies it.
        self.mirror(id).await;
        // 183 R2: a restart keeps a chat's chosen folder (tools and the
        // prompt's "Working directory"), as its create and a take seat it;
        // a seat set already (a schedule's `cwd:`, a worktree) wins.
        let session_row = self.store_for(id).session(id).await.ok().flatten();
        if tools::seat::seat_of(id).cwd.is_none()
            && let Some(cwd) = session_row
                .as_ref()
                .and_then(|r| r.cwd.as_ref())
                .map(PathBuf::from)
                .filter(|c| c.is_dir())
        {
            tools::seat::set_cwd(id, Some(cwd));
        }
        // Desk parallel streams (`kind == Stream` / `stream_of.is_some()`) are independent
        // agent sessions rather than subagents, so they keep their own `sessions.environments`
        // instead of being clamped to stream 0's mid-session toggles.
        let env_parent = if session_row
            .as_ref()
            .is_some_and(|r| r.kind == SessionKind::Stream || r.stream_of.is_some())
        {
            None
        } else {
            parent
        };
        // 232 §5 / §15 / §21.1: subagent environment inheritance and session overlay restore.
        self.restore_session_environments(id, env_parent, reg.as_ref())
            .await;
    }

    /// 232 §21.1 / §15 / B9: subagents inherit the parent session's active environment
    /// set and may only narrow it (never re-resolve or widen), then materialize any
    /// persisted active environments for `id` and refresh the sync policy/MCP caches.
    /// Fails CLOSED on any error by pausing `id` so tools are refused with a clear reason.
    async fn restore_session_environments(
        &self,
        id: SessionId,
        parent: Option<SessionId>,
        reg: Option<&ActorRef<ToolRegistry>>,
    ) {
        let overlay = tools::spawn_wrap::env_overlay();
        restore_session_environments_with(self.store_for(id), id, parent, reg, overlay.as_deref())
            .await;
    }

    /// 219 §3.2: load `id`'s stored always-ask entries into the registry. A
    /// row that cannot be read or parsed is logged at error level and marks
    /// the session (and its subagents) "every `Mutating`-or-above call asks"
    /// until a later restore reads it: unknown entries fail closed.
    async fn restore_always_ask(&self, reg: &ActorRef<ToolRegistry>, id: SessionId) {
        match self.store_for(id).session_always_ask(id).await {
            Ok(names) => {
                let _ = reg.ask(RestoreAlwaysAsk { session: id, names }).await;
            }
            Err(e) => {
                tracing::error!(session = %id, "always-ask tools unreadable, every mutating call asks: {e:#}");
                let _ = reg
                    .ask(tools::registry::AlwaysAskUnreadable { session: id })
                    .await;
            }
        }
    }

    /// Route `text` (plus image `files`) into `sid` (created when unknown);
    /// errors surface as `AgentEvent::Error` and as the `Err`. A rejected
    /// attachment drops the whole input (17 §3.1). The input's ticket is
    /// admitted here, before the actor `tell`, so a yield decision handled
    /// after this sees it (47 §4.3). `delivery` says how it lands on a busy
    /// session (62 §0.3). `channel` is the 172 origin of a channel's input.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn input(
        &mut self,
        sid: SessionId,
        id: Option<InputId>,
        text: String,
        files: Vec<PathBuf>,
        channel: Option<ChannelOrigin>,
        origin: InputOrigin,
        delivery: Delivery,
        input_origin: Option<crate::InputOrigin>,
    ) -> Result<(), String> {
        // 233 §6.2: refuse turn writes on a session whose (root) project is archived.
        self.check_session_project_active(sid).await?;
        // Master kill switch (`pause_all`): holds automation (board/desk wakes,
        // schedules, channels, Automatic wakes, non-owner External inputs), NOT
        // structured owner-origin inputs (`InputOrigin::Owner`). An owner-origin
        // input marks its session tree owner-driven so the owner can drive a new
        // or existing chat (including typing directly into a desk) while paused.
        let allow_paused = if self.rt.is_paused_all() {
            let defer = matches!(delivery, Delivery::NextTurn);
            if origin == InputOrigin::Owner {
                let tree_root = self
                    .rt
                    .pause_all_gate()
                    .owner_driven_tree(sid)
                    .unwrap_or(sid);
                self.rt.pause_all_gate().mark_owner_driven(sid, tree_root);
                true
            } else {
                let ticket = self.ledger.admit(sid, origin, id);
                self.hold_while_paused(
                    sid,
                    Held::Routed {
                        id,
                        text,
                        files,
                        channel,
                        ticket,
                        scope: None,
                        defer,
                        origin: input_origin,
                    },
                );
                return Ok(());
            }
        } else {
            false
        };
        // 179 D6: a person writing to a paused agent's session is told so
        // (no hold that a restart could lose, no silent wait).
        if matches!(origin, InputOrigin::Owner | InputOrigin::External)
            && let Some(root) = self.paused_root(sid).await
        {
            let agent = self.agent_of_desk(root).await;
            return Err(format!("{agent} is paused — un-pause it to send"));
        }
        let ticket = self.ledger.admit(sid, origin, id);
        let defer = matches!(delivery, Delivery::NextTurn);
        // 145 §0.3: a harness input for an idle talk session waits for the
        // spoken window; a human input takes what was parked along as steers.
        if origin == InputOrigin::Automatic && self.parks(sid) {
            self.park(sid, text, files, ticket, None, input_origin)
                .await;
            return Ok(());
        }
        // A human reaches a queued child (01 §2.6): its brief runs now,
        // permit-free, then this text, then whatever was held for it.
        let held = self.promote(sid).await;
        let r = self
            .route(
                sid,
                id,
                text,
                files,
                channel,
                ticket,
                None,
                defer,
                allow_paused,
                input_origin,
            )
            .await;
        if origin == InputOrigin::External
            && r.is_ok()
            && let Some(d) = self.child_delivery.get_mut(&sid)
        {
            d.reset_for_new_input(ticket.id);
        }
        self.replay(sid, held).await;
        if matches!(origin, InputOrigin::Owner | InputOrigin::External) {
            self.release_parked(sid).await;
        }
        r
    }

    /// [`Agents::input`] with a ticket admitted earlier (a queued child's first
    /// turn). `scope` is the A2A request scope the input belongs to (an owned
    /// child's assignment, the result of the task's own work); `None` is a
    /// private input (50 §6.3). `defer` holds a busy session's input until
    /// its turn ends (62 §0.3). A routing failure — a rejected attachment, no
    /// actor, or a `tell` into a closed mailbox — releases the ticket: no
    /// runner ever held it.
    #[allow(clippy::too_many_arguments)]
    async fn route(
        &mut self,
        sid: SessionId,
        id: Option<InputId>,
        text: String,
        files: Vec<PathBuf>,
        channel: Option<ChannelOrigin>,
        ticket: InputTicket,
        scope: Option<Uuid>,
        defer: bool,
        allow_paused: bool,
        origin: Option<crate::InputOrigin>,
    ) -> Result<(), String> {
        // The child's brief waits for a permit: nothing reaches its session
        // before the brief (01 §2.6); 176 A1: an ACP child mid park probe
        // may stop before reading it. Replayed by `replay`, flags intact.
        if let Some(held) = self
            .queued
            .get_mut(&sid)
            .map(|q| &mut q.held)
            .or_else(|| self.parking.get_mut(&sid))
        {
            held.push(Held::Routed {
                id,
                text,
                files,
                channel,
                ticket,
                scope,
                defer,
                origin,
            });
            return Ok(());
        }
        // Master kill switch (`pause_all`): never start a turn or prompt an ACP
        // harness while paused unless this is an owner-origin or in-tree input
        // for an owner-driven session; otherwise hold durably until resume.
        let allowed_while_paused = allow_paused && self.rt.is_owner_driven(sid);
        if self.rt.is_paused_all() && !allowed_while_paused {
            self.hold_while_paused(
                sid,
                Held::Routed {
                    id,
                    text,
                    files,
                    channel,
                    ticket,
                    scope,
                    defer,
                    origin,
                },
            );
            return Ok(());
        }
        // 179 D6: a paused agent's tree starts no turn; the input waits,
        // flags intact, for `ResumeTree` (the caller's receipt stands).
        if let Some(root) = self.paused_root(sid).await {
            self.hold(
                root,
                sid,
                Held::Routed {
                    id,
                    text,
                    files,
                    channel,
                    ticket,
                    scope,
                    defer,
                    origin,
                },
            );
            return Ok(());
        }
        // 139 D16: a session mid-release-drain takes nothing — the fence is
        // about to move. Refused before any row is written (no error row
        // in the transcript); the RPC layer maps the prefix to
        // `SESSION_DRAINING` (-32012).
        if let Some(reason) = self.draining_sessions.get(&sid).copied() {
            self.ledger.release(sid, ticket);
            self.network_input_dropped(ticket).await;
            self.recheck_suppressed_for(sid).await;
            return Err(transfer::draining_error(reason));
        }
        let routed = match check_files(&files).await {
            Ok(()) => self.session(Some(sid), None, None, (None, None)).await,
            Err(e) => Err(anyhow::anyhow!(e)),
        };
        let sent = match routed {
            Ok((_, actor)) => {
                // 146 D9: the harness owes work from this hand-off on
                // (journaled before the tell: a crash in between reads as
                // an owed prompt, which the respawn re-prompts).
                #[cfg(not(target_os = "ios"))]
                if let LiveActor::Acp(_) = &actor {
                    self.acp_journal_open(sid, "input", &text, None).await;
                }
                actor
                    .tell_input(
                        UserInput {
                            id,
                            text,
                            files,
                            channel,
                            ticket: Some(ticket),
                            scope,
                            defer,
                            origin,
                        },
                        allowed_while_paused,
                    )
                    .await
            }
            Err(e) => Err(e),
        };
        match sent {
            Ok(()) => {
                // Human and harness inputs alike (`inject` routes through here): 62 §0.5.
                self.last_input.insert(sid, Utc::now());
                Ok(())
            }
            Err(e) => {
                self.ledger.release(sid, ticket);
                self.network_input_dropped(ticket).await;
                self.recheck_suppressed_for(sid).await;
                tracing::error!(session = %sid, "session: {e:#}");
                let message = format!("{e:#}");
                self.error(sid, message.clone()).await;
                Err(message)
            }
        }
    }

    /// [`SendInput`] / [`Steer`] from a human: routed as a fresh external
    /// request (47 §4.5). A pending peer wait is never answered implicitly;
    /// the owner answers a request by id with [`AnswerPeerRequest`] (50 §5.3).
    /// 233 §6.2: refuse turn writes on a session whose (root) project is archived.
    async fn check_session_project_active(&self, session: SessionId) -> Result<(), String> {
        let store = self.store_for(session);
        let root = store.root_of(session).await.unwrap_or(session);
        let project = store
            .session(root)
            .await
            .ok()
            .flatten()
            .and_then(|s| s.project);
        tools::project_gate::check_not_archived(project.as_deref())
    }

    /// An `id` seen within [`SEEN_TTL`] is a retry: the remembered session is
    /// returned and nothing is routed. A routing failure is `Err` so the
    /// caller keeps the text.
    #[cfg_attr(not(test), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    async fn human_input(
        &mut self,
        session: Option<SessionId>,
        id: Option<InputId>,
        text: String,
        files: Vec<PathBuf>,
        channel: Option<ChannelOrigin>,
        delivery: Delivery,
        input_origin: Option<crate::InputOrigin>,
    ) -> Result<SessionId, String> {
        self.human_input_with_origin(
            session,
            id,
            text,
            files,
            channel,
            delivery,
            InputOrigin::External,
            input_origin,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn human_input_with_origin(
        &mut self,
        session: Option<SessionId>,
        id: Option<InputId>,
        text: String,
        files: Vec<PathBuf>,
        channel: Option<ChannelOrigin>,
        delivery: Delivery,
        origin: InputOrigin,
        input_origin: Option<crate::InputOrigin>,
    ) -> Result<SessionId, String> {
        let sid = session.unwrap_or_default();
        self.check_session_project_active(sid).await?;
        if let Some(id) = id {
            self.seen.retain(|_, (_, t)| t.elapsed() < SEEN_TTL);
            if let Some((sid, _)) = self.seen.get(&id) {
                return Ok(*sid);
            }
        }
        let is_owner_input = channel.is_none();
        let text = crate::attach::expand_media_feedback(&text).await;
        let (text, announced_terminals) = if is_owner_input {
            self.prepare_attached_terminals(sid, &text)
        } else {
            (text, Vec::new())
        };
        // A failure was published as `AgentEvent::Error` on `sid` already; it
        // is not remembered, so the retry routes.
        self.input(
            sid,
            id,
            text,
            files,
            channel,
            origin,
            delivery,
            input_origin,
        )
        .await?;
        if !announced_terminals.is_empty() {
            self.commit_announced_terminals(sid, &announced_terminals);
            // Unified terminals parity: ensure root uncapped sessions (including
            // external ACP harnesses, which do not run `loop_::take_input`)
            // subscribe to `<job_idle>`/`<job_result>` wake-ups for any
            // `[attached terminal …]` markers on owner-authored user inputs.
            if is_owner_input
                && self.sessions.get(&sid).is_none_or(|l| l.parent.is_none())
                && !self.remote_parent.contains_key(&sid)
                && !self.caps.contains_key(&sid)
                && let Ok(Some(jobs)) = ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR)
                && jobs.is_alive()
            {
                let ids = announced_terminals.clone();
                tokio::spawn(async move {
                    for id in ids {
                        if let Err(e) = jobs
                            .ask(tools::AttachWatcher {
                                id: id.clone(),
                                engine: None,
                                session: sid,
                                session_engine: None,
                                arm_idle: true,
                            })
                            .await
                        {
                            tracing::debug!(
                                session = %sid,
                                terminal = %id,
                                "supervisor attached terminal watcher registration skipped: {e}"
                            );
                        }
                    }
                });
            }
        }
        if let Some(id) = id {
            self.seen.insert(id, (sid, Instant::now()));
        }
        Ok(sid)
    }

    fn local_terminal_engine(&self) -> Option<String> {
        mesh::self_id().filter(|s| !s.is_empty()).or_else(|| {
            let eng = self.store.engine();
            (!eng.is_empty()).then(|| eng.to_owned())
        })
    }

    fn record_attached_terminal(
        &mut self,
        session: SessionId,
        terminal: crate::attach::AttachedTerminal,
    ) {
        if terminal.id.trim().is_empty() {
            return;
        }
        let local = self.local_terminal_engine();
        let (new_eng, new_shell) =
            crate::attach::canonical_terminal_key(&terminal.id, local.as_deref());
        let list = self.attached_terminals.entry(session).or_default();
        if let Some(existing) = list.iter_mut().find(|t| {
            crate::attach::canonical_terminal_key(&t.terminal.id, local.as_deref())
                == (new_eng, new_shell)
        }) {
            if existing.terminal.title.is_empty() && !terminal.title.is_empty() {
                existing.terminal.title = terminal.title;
            }
            if existing.terminal.node.is_none() && terminal.node.is_some() {
                existing.terminal.node = terminal.node;
            }
            return;
        }
        list.push(TrackedTerminal {
            terminal,
            announced: false,
        });
    }

    fn forget_attached_terminal(&mut self, id: &str) {
        if id.trim().is_empty() {
            return;
        }
        let local = self.local_terminal_engine();
        let (eng, shell) = crate::attach::canonical_terminal_key(id, local.as_deref());
        self.attached_terminals.retain(|_, list| {
            list.retain(|t| {
                crate::attach::canonical_terminal_key(&t.terminal.id, local.as_deref())
                    != (eng, shell)
            });
            !list.is_empty()
        });
    }

    fn prepare_attached_terminals(&self, session: SessionId, text: &str) -> (String, Vec<String>) {
        let local = self.local_terminal_engine();
        let pending: Vec<crate::attach::AttachedTerminal> = self
            .attached_terminals
            .get(&session)
            .map(|list| {
                list.iter()
                    .filter(|t| !t.announced)
                    .map(|t| t.terminal.clone())
                    .collect()
            })
            .unwrap_or_default();
        let injected = if pending.is_empty() {
            text.to_owned()
        } else {
            crate::attach::prepend_attached_terminals(text, &pending, local.as_deref())
        };
        let present = crate::attach::terminal_ids(&injected);
        (injected, present)
    }

    fn commit_announced_terminals(&mut self, session: SessionId, ids: &[String]) {
        let local = self.local_terminal_engine();
        let list = self.attached_terminals.entry(session).or_default();
        for id in ids {
            if id.trim().is_empty() {
                continue;
            }
            let (eng, shell) = crate::attach::canonical_terminal_key(id, local.as_deref());
            if let Some(existing) = list.iter_mut().find(|t| {
                crate::attach::canonical_terminal_key(&t.terminal.id, local.as_deref())
                    == (eng, shell)
            }) {
                existing.announced = true;
            } else {
                list.push(TrackedTerminal {
                    terminal: crate::attach::AttachedTerminal {
                        id: id.clone(),
                        title: String::new(),
                        node: None,
                    },
                    announced: true,
                });
            }
        }
    }

    /// A session-scoped failure outside any turn: recorded behind the last
    /// visible message (history replaces live rows on reload), then published.
    /// A closed private id has no row anywhere and gets none (51 §4.4).
    async fn error(&self, session: SessionId, message: String) {
        if !self.closing.contains(&session)
            && let Err(e) = self
                .store_for(session)
                .record_error(session, &message)
                .await
        {
            tracing::warn!(session = %session, "record_error: {e:#}");
        }
        self.rt
            .publish(AgentEvent::Error {
                session,
                turn: None,
                message,
            })
            .await;
    }

    /// The live (or resumed) actor for `session`, with the lookup error as the
    /// caller's `Err` string. `pub(crate)` for `notebook_context::WakeSession` (144 §4.3).
    pub(crate) async fn actor(&mut self, session: SessionId) -> Result<LiveActor, String> {
        self.session(Some(session), None, None, (None, None))
            .await
            .map(|(_, actor)| actor)
            .map_err(|e| format!("{e:#}"))
    }

    /// The live actor for `session`, if any; a session with no actor has nothing queued.
    fn live(&self, session: SessionId) -> Option<&LiveActor> {
        self.sessions
            .get(&session)
            .filter(|l| l.actor.is_alive())
            .map(|l| &l.actor)
    }

    /// Wall deadline of one peer-triggered request scope (50 §8).
    pub(crate) fn request_deadline(&self) -> Duration {
        Duration::from_secs(self.cfg.subagents.max_runtime_secs)
    }

    /// Known vault values become placeholders (50 §9) before any peer
    /// persistence, event or transport; unknown literals cannot be detected.
    pub(crate) fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        match self.auth.vault() {
            Some(v) => Cow::Owned(v.redact(text).into_owned()),
            None => Cow::Borrowed(text),
        }
    }

    /// Inject `text` (already wrapped) into `to` and announce it. Harness-made,
    /// so `Automatic`: it never opens a new reminder budget (47 §4.5). A result
    /// of work an exported task started carries that task's `scope`, and is
    /// the scope's work from admission (50 §6.3). 139 Revision 2: a session
    /// owned by another engine never gets an actor here on account of a
    /// harness message — the body is queued in the engine-local
    /// `harness_outbox` and the shipper sends it to the owner over
    /// `Msg::Harness` (re-resolving the owner at every attempt); the owner
    /// runs this same function ([`HarnessDeliver`]).
    async fn inject(
        &mut self,
        to: SessionId,
        from: &str,
        text: String,
        wrapped: String,
        scope: Option<Uuid>,
    ) {
        self.inject_as(to, from, text, wrapped, Vec::new(), scope, true)
            .await;
    }

    async fn inject_with_files(
        &mut self,
        to: SessionId,
        from: &str,
        text: String,
        wrapped: String,
        files: Vec<PathBuf>,
        scope: Option<Uuid>,
    ) {
        self.inject_as(to, from, text, wrapped, files, scope, true)
            .await;
    }

    /// [`Self::inject`] with 171 §9.3's wake rule: `wake: false` parks the result in the
    /// session actor until its next turn opens for any reason ([`QuietInput`]), holding no
    /// ledger ticket meanwhile; a session owned elsewhere gets the [`QUIET_KIND`] marker on
    /// its `harness_outbox` row so the owner parks it too. An ACP runner has no quiet
    /// input: the result wakes it as before.
    #[allow(clippy::too_many_arguments)]
    async fn inject_as(
        &mut self,
        to: SessionId,
        from: &str,
        text: String,
        mut wrapped: String,
        files: Vec<PathBuf>,
        scope: Option<Uuid>,
        wake: bool,
    ) {
        if let Some(owner) = self.remote_owner(to).await {
            let me = self.store.engine();
            // 184 §6.3: a cell result ran here whatever the session did.
            let note = if from.starts_with("cell ") {
                format!("(ran on {me})")
            } else {
                format!("(produced on {me} after the session moved to {owner})")
            };
            // Inside the closing tag, so the model and the UI read one element.
            let cut = wrapped.rfind("\n</").unwrap_or(wrapped.len());
            let wrapped = format!("{}\n{note}{}", &wrapped[..cut], &wrapped[cut..]);
            let row = store::harness::HarnessRow {
                id: Uuid::new_v4().to_string(),
                session: to.to_string(),
                kind: if wake {
                    from.to_owned()
                } else {
                    format!("{QUIET_KIND}{from}")
                },
                origin: me.to_owned(),
                text: format!("{text}\n{note}"),
                wrapped,
                scope: scope.map(|s| s.to_string()),
                at: chrono::Utc::now().timestamp_millis(),
                attempts: 0,
                last_error: None,
            };
            match self.store.harness_enqueue(&row).await {
                Ok(()) => {
                    tracing::info!(session = %to, %owner, id = %row.id, "139: {from}: queued for the owner")
                }
                Err(e) => {
                    tracing::warn!(session = %to, %owner, "139: {from}: not queued for the owner: {e:#}")
                }
            }
            return;
        }
        // Master kill switch (`pause_all`): hold automatic wake-ups outside an
        // owner-driven tree (and ALWAYS hold reminders and cross-tree notices).
        // Within an owner-driven tree, job/cell results and same-tree child
        // notices flow directly.
        let allow_paused = self.inject_allowed_while_paused(to, from);
        if self.rt.is_paused_all() && !allow_paused {
            if !wake && scope.is_none() {
                self.hold_while_paused(
                    to,
                    Held::Quiet {
                        text: wrapped,
                        files,
                        from: from.to_string(),
                        raw_text: text,
                    },
                );
                return;
            }
            let ticket = self.ledger.admit(to, InputOrigin::Automatic, None);
            if let Some(scope) = scope
                && !self.network_input_queued(scope, ticket).await
            {
                self.ledger.release(to, ticket);
                tracing::info!(session = %to, "{from}: result dropped, its request scope is closed");
                return;
            }
            self.hold_while_paused(
                to,
                Held::Routed {
                    id: None,
                    text: wrapped,
                    files,
                    channel: None,
                    ticket,
                    scope,
                    defer: false,
                    origin: Some(crate::InputOrigin::Harness),
                },
            );
            return;
        }
        if !wake && scope.is_none() {
            match self.quiet(to, wrapped).await {
                Ok(()) => {
                    self.rt
                        .publish(AgentEvent::MessageDelivered {
                            session: to,
                            from: from.to_string(),
                            text,
                            contact: false,
                        })
                        .await;
                    return;
                }
                Err(w) => wrapped = w,
            }
        }
        let ticket = self.ledger.admit(to, InputOrigin::Automatic, None);
        if let Some(scope) = scope
            && !self.network_input_queued(scope, ticket).await
        {
            // The task was cancelled or settled meanwhile: a late result of
            // its work starts no turn (50 §8). Nothing is owed for it.
            self.ledger.release(to, ticket);
            tracing::info!(session = %to, "{from}: result dropped, its request scope is closed");
            return;
        }
        // 145 §0.3: an idle talk session hears results when its window opens.
        if self.parks(to) {
            self.park(
                to,
                wrapped,
                files,
                ticket,
                scope,
                Some(crate::InputOrigin::Harness),
            )
            .await;
        } else {
            // A failure is already an `AgentEvent::Error` on `to`.
            let _ = self
                .route(
                    to,
                    None,
                    wrapped,
                    files,
                    None,
                    ticket,
                    scope,
                    false,
                    allow_paused,
                    Some(crate::InputOrigin::Harness),
                )
                .await;
        }
        self.rt
            .publish(AgentEvent::MessageDelivered {
                session: to,
                from: from.to_string(),
                text,
                contact: false,
            })
            .await;
    }

    /// Whether an `inject_as` wake into `to` from `from` may pass while `pause_all` is ON.
    /// Reminders are always held; session notices pass only within the same owner-driven tree;
    /// job/cell results pass only for an owner-driven session.
    fn inject_allowed_while_paused(&self, to: SessionId, from: &str) -> bool {
        if !self.rt.is_owner_driven(to) {
            return false;
        }
        if from.starts_with("reminder ") {
            return false;
        }
        if let Some(sender) = PeerAddress::local(from) {
            return self.rt.pause_all_gate().same_owner_driven_tree(sender, to);
        }
        from.starts_with("job ") || from.starts_with("cell ")
    }

    /// Hand `wrapped` to `sid`'s native session actor as a [`QuietInput`]; `Err` gives it
    /// back when no native actor can take it (a queued child, a draining session, a paused
    /// agent's tree — 179: `route` holds it —, an ACP runner, a closed mailbox) and the
    /// caller routes it as a waking input instead.
    async fn quiet(&mut self, sid: SessionId, wrapped: String) -> Result<(), String> {
        if self.queued.contains_key(&sid)
            || self.draining_sessions.contains_key(&sid)
            || self.paused_root(sid).await.is_some()
        {
            return Err(wrapped);
        }
        let Ok((_, LiveActor::Native(actor))) =
            self.session(Some(sid), None, None, (None, None)).await
        else {
            return Err(wrapped);
        };
        actor
            .tell(QuietInput(wrapped))
            .await
            .map_err(|e| e.msg().map_or_else(String::new, |QuietInput(w)| w))
    }

    /// 238 D4 / Round-3 fix A: deliver a passive sibling or stream-end note to `sid`.
    /// Uses `ask(PassiveNote)` so an idle target commits the row to `messages` before
    /// `DeliverNote` returns, while a running target queues it onto `shared.steer`
    /// without blocking on the active turn.
    async fn deliver_note(&mut self, sid: SessionId, text: String) -> Result<(), String> {
        if self.queued.contains_key(&sid)
            || self.draining_sessions.contains_key(&sid)
            || self.paused_root(sid).await.is_some()
        {
            return Err(text);
        }
        let Ok((_, LiveActor::Native(actor))) =
            self.session(Some(sid), None, None, (None, None)).await
        else {
            return Err(text);
        };
        actor
            .ask(PassiveNote(text))
            .await
            .map_err(|_| String::new())
    }

    /// 145 §0.3: an `Automatic` input for `sid` waits for the spoken window —
    /// a live talk and no running turn (the ledger's idle, the supervisor's
    /// view of the busy test `defer` uses). A session without a talk, or a
    /// busy one, routes as before.
    fn parks(&self, sid: SessionId) -> bool {
        self.talk.contains_key(&sid) && self.ledger.is_idle(sid)
    }

    /// Park an admitted input ([`Self::parks`] held). Open window: items
    /// landing within [`TALK_COALESCE_MS`] of the latest join one turn.
    /// Closed: parked until it opens, an `External` input, `live: None` or
    /// the [`TALK_PARK_CAP_MS`] cap, counted from the first item; each
    /// parked item publishes [`AgentEvent::InputsParked`].
    async fn park(
        &mut self,
        sid: SessionId,
        text: String,
        files: Vec<PathBuf>,
        ticket: InputTicket,
        scope: Option<Uuid>,
        origin: Option<crate::InputOrigin>,
    ) {
        let Some(t) = self.talk.get_mut(&sid) else {
            return;
        };
        t.parked.push(ParkedInput {
            text,
            files,
            ticket,
            scope,
            origin,
        });
        let count = u32::try_from(t.parked.len()).unwrap_or(u32::MAX);
        let open = t.live.open;
        if open {
            t.arm(sid, TALK_COALESCE_MS);
        } else if t.timer.is_none() {
            t.arm(sid, TALK_PARK_CAP_MS);
        }
        if !open {
            self.rt
                .publish(AgentEvent::InputsParked {
                    session: sid,
                    count,
                })
                .await;
        }
    }

    /// Route everything `sid` parked as one input per request scope (texts
    /// joined by a blank line, files concatenated), on the first item's
    /// ticket; the other tickets are released — their input rides the merged
    /// one. Disarms the timer. No-op without a talk or parked items.
    async fn release_parked(&mut self, sid: SessionId) {
        let Some(t) = self.talk.get_mut(&sid) else {
            return;
        };
        let parked = t.take();
        self.route_parked(sid, parked).await;
    }

    async fn route_parked(&mut self, sid: SessionId, parked: Vec<ParkedInput>) {
        // Scopes stay apart (50 §6.3), in first-appearance order.
        let mut groups: Vec<(Option<Uuid>, Vec<ParkedInput>)> = Vec::new();
        for p in parked {
            match groups.iter_mut().find(|(s, _)| *s == p.scope) {
                Some((_, g)) => g.push(p),
                None => groups.push((p.scope, vec![p])),
            }
        }
        for (scope, group) in groups {
            let mut items = group.into_iter();
            let Some(first) = items.next() else { continue };
            let (mut text, mut files) = (first.text, first.files);
            for p in items {
                text.push_str("\n\n");
                text.push_str(&p.text);
                files.extend(p.files);
                self.ledger.release(sid, p.ticket);
                self.network_input_dropped(p.ticket).await;
            }
            let owner_driven = self.rt.is_owner_driven(sid);
            if self.rt.is_paused_all() && !owner_driven {
                self.hold_while_paused(
                    sid,
                    Held::Routed {
                        id: None,
                        text,
                        files,
                        channel: None,
                        ticket: first.ticket,
                        scope,
                        defer: false,
                        origin: first.origin,
                    },
                );
                continue;
            }
            // A failure is already an `AgentEvent::Error` on `sid`.
            let _ = self
                .route(
                    sid,
                    None,
                    text,
                    files,
                    None,
                    first.ticket,
                    scope,
                    false,
                    owner_driven,
                    first.origin,
                )
                .await;
        }
    }

    /// Resolve `to` relative to `from` (50 §5.1): `session:<uuid>` must be a
    /// stored row (never created), `parent` and a direct child's name are
    /// conveniences, `peer:<name>` is a configured remote. Unknown and
    /// malformed are one answer, so a guessed UUID learns nothing.
    async fn resolve(&mut self, from: SessionId, to: &str) -> Result<Target, String> {
        // 200 (Contract): `peer:<contact>/session:<x>` with no UUID says so.
        let unknown = || {
            crate::communication::network::access::bad_session_id(to)
                .unwrap_or_else(|| format!("unknown peer `{to}`"))
        };
        match PeerAddress::parse(to).ok_or_else(unknown)? {
            PeerAddress::Remote(name) => Ok(Target::Remote(name)),
            PeerAddress::Session(id) => {
                match self.store.session(id).await.map_err(|e| e.to_string())? {
                    // 125 §4.2: the hidden advisor child is never a peer.
                    Some(row) if row.kind == SessionKind::Advisor => {
                        Err(format!("`{to}` is not a peer"))
                    }
                    // 141 §5.4: nor is a watch-only harness subagent.
                    Some(row) if row.kind == SessionKind::Observed || row.observed.is_some() => {
                        Err(format!("`{to}`: {OBSERVED_PEER}"))
                    }
                    Some(_) => {
                        self.mirror(id).await;
                        Ok(Target::Local(id))
                    }
                    None => Err(unknown()),
                }
            }
            PeerAddress::Relative(name)
                if name == "parent" && self.remote_parent.contains_key(&from) =>
            {
                Ok(Target::Uplink)
            }
            PeerAddress::Relative(name) if name == "parent" => {
                let parent = match self.sessions.get(&from).and_then(|l| l.parent.as_ref()) {
                    Some((p, _)) => Some(*p),
                    None => self
                        .store
                        .session(from)
                        .await
                        .map_err(|e| e.to_string())?
                        .and_then(|r| r.parent),
                };
                parent.map(Target::Local).ok_or_else(unknown)
            }
            PeerAddress::Relative(name) => {
                if let Some(child) = self
                    .store
                    .child_by_name(from, &name)
                    .await
                    .map_err(|e| e.to_string())?
                {
                    return Ok(Target::Local(child));
                }
                // 183 §6.6: else an owner-scope root by its alias (`ops@xeus`, a desk on
                // any engine of the mesh); the route still checks both scopes. Only a root
                // its `@engine` owner wrote counts: any member can mint an alias.
                let (_, suffix) = name.rsplit_once('@').ok_or_else(unknown)?;
                let (me, names) = peer_mesh::engine_names().await;
                let root = self
                    .store
                    .root_by_alias(&name)
                    .await
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .find(|(_, owner)| {
                        let here = owner.is_empty()
                            || mesh::self_id().is_some_and(|s| s == owner.as_str());
                        let owner_name = if here {
                            me.clone()
                        } else {
                            peer_mesh::engine_name(&names, owner)
                        };
                        suffix == owner || suffix == owner_name
                    })
                    .map(|(id, _)| id)
                    .ok_or_else(unknown)?;
                self.mirror(root).await;
                Ok(Target::Local(root))
            }
        }
    }

    /// [`Self::resolve`] per address, each to the canonical form
    /// (`session:<uuid>` | `peer:<name>`) or its refusal, in `to` order.
    async fn resolve_all(&mut self, from: SessionId, to: &[String]) -> Vec<Result<String, String>> {
        let mut out = Vec::with_capacity(to.len());
        for a in to {
            out.push(self.resolve(from, a).await.map(|t| match t {
                Target::Local(id) => format!("session:{id}"),
                Target::Remote(name) => format!("peer:{name}"),
                Target::Uplink => "parent".to_owned(),
            }));
        }
        out
    }

    /// A refused route as the sender reads it: its own disablement is named;
    /// another tree's existence, scope or opt-out is not disclosed (50 §2.3).
    fn route_error(&self, from: SessionId, to: SessionId, e: PolicyError) -> String {
        let same_tree = {
            let p = self.communication.0.read();
            p.root_of(from).ok() == p.root_of(to).ok()
        };
        match e {
            PolicyError::Disabled { session, .. } if session == from => {
                format!("send_message: {}: {e}", tools::communication::DISABLED)
            }
            PolicyError::Disabled { .. } if same_tree => {
                format!("send_message: {}: {e}", tools::communication::DISABLED)
            }
            PolicyError::SelfRoute(_) => "cannot message yourself".into(),
            PolicyError::NetworkDisabled => e.to_string(),
            _ => format!("unknown peer `session:{to}`"),
        }
    }

    /// Register an exact waiter for message `id` (50 §5.3), bounded per
    /// session and harness.
    pub(crate) fn wait(
        &mut self,
        session: SessionId,
        to: String,
        id: Uuid,
        generation: Generation,
    ) -> Result<oneshot::Receiver<PeerReceipt>, String> {
        if self.waits.len() >= WAITS_PER_HARNESS {
            return Err(format!("busy: {WAITS_PER_HARNESS} replies already awaited"));
        }
        if self.waits.values().filter(|w| w.session == session).count() >= WAITS_PER_SESSION {
            return Err(format!(
                "busy: this session already awaits {WAITS_PER_SESSION} replies"
            ));
        }
        let (tx, rx) = oneshot::channel();
        self.waits.insert(
            id,
            Wait {
                session,
                to,
                tx,
                generation,
                since_ms: Utc::now().timestamp_millis().max(0) as u64,
            },
        );
        Ok(rx)
    }

    /// [`Self::wait`] plus emitting [`AgentEvent::SessionActivityChanged`] on registration.
    async fn wait_and_emit(
        &mut self,
        session: SessionId,
        to: String,
        id: Uuid,
        generation: Generation,
    ) -> Result<oneshot::Receiver<PeerReceipt>, String> {
        let rx = self.wait(session, to, id, generation)?;
        self.emit_activity_changed(session).await;
        Ok(rx)
    }

    /// Hand the answer to the waiter of `original.id` (the awaited message,
    /// already `replied` in the store with the text). `false` when no live
    /// waiter exists: deliver the reply as ordinary input instead.
    pub(crate) fn settle_wait(&mut self, original: &PeerReceipt) -> bool {
        let Some(w) = self.waits.remove(&original.id) else {
            return false;
        };
        self.bound.retain(|_, id| *id != original.id);
        w.tx.send(original.clone()).is_ok()
    }

    /// [`Self::settle_wait`] plus emitting [`AgentEvent::SessionActivityChanged`] for the waiter.
    async fn settle_wait_and_emit(&mut self, original: &PeerReceipt) -> bool {
        let Some(w) = self.waits.remove(&original.id) else {
            return false;
        };
        let session = w.session;
        self.bound.retain(|_, id| *id != original.id);
        let ok = w.tx.send(original.clone()).is_ok();
        self.emit_activity_changed(session).await;
        ok
    }

    /// Expire every wait `pred` selects with a terminal receipt naming
    /// `reason` (never a fake reply or a normal timeout). Returns the sessions
    /// whose waits were expired so async callers can emit activity updates.
    fn expire_waits(&mut self, reason: &str, pred: impl Fn(&Wait) -> bool) -> Vec<SessionId> {
        let gone: Vec<Uuid> = self
            .waits
            .iter()
            .filter(|(_, w)| pred(w))
            .map(|(id, _)| *id)
            .collect();
        let mut sessions = Vec::with_capacity(gone.len());
        for id in gone {
            let w = self.waits.remove(&id).expect("just listed");
            sessions.push(w.session);
            self.bound.retain(|_, b| *b != id);
            let _ = w.tx.send(PeerReceipt {
                id,
                to: w.to,
                state: PeerMessageState::Failed,
                reply_to: None,
                reply: None,
                task_id: None,
                error: Some(reason.to_owned()),
                answered_by: None,
            });
        }
        sessions
    }

    /// Publish [`PeerMessageChanged`] to each local participant of `receipt`, with the exchange's ends and whether
    /// it is a child's final result (208 D6). The sender read runs in a spawned task, never on this actor (176);
    /// the changes of one exchange still publish in call order (each task waits for its predecessor's). A failed
    /// read publishes to the recipient with `from` empty: the event stays a refetch trigger, and the graph ignores
    /// an exchange without both ends rather than guessing one.
    pub(crate) async fn peer_changed(&self, receipt: &PeerReceipt) {
        type Chain = HashMap<Uuid, (u64, tokio::sync::oneshot::Receiver<()>)>;
        static ORDER: std::sync::LazyLock<parking_lot::Mutex<Chain>> =
            std::sync::LazyLock::new(Default::default);
        static TICKET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = receipt.id;
        let ticket = TICKET.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (done, rx) = tokio::sync::oneshot::channel();
        let prev = ORDER.lock().insert(id, (ticket, rx)).map(|(_, r)| r);
        let (store, rt, state, to) = (
            self.store.clone(),
            self.rt.clone(),
            receipt.state,
            receipt.to.clone(),
        );
        tokio::spawn(async move {
            if let Some(prev) = prev {
                // A dropped predecessor (panic) resolves too.
                let _ = prev.await;
            }
            let mut parties: Vec<SessionId> = PeerAddress::local(&to).into_iter().collect();
            let (mut from, mut result) = (String::new(), false);
            match store.exchange_sender(id).await {
                Ok(Some((sender, request_id))) => {
                    if let Some(s) = PeerAddress::local(&sender).filter(|s| !parties.contains(s)) {
                        parties.push(s);
                    }
                    result = request_id.starts_with("result:");
                    from = sender;
                }
                Ok(None) => {}
                Err(e) => tracing::error!(%id, "exchange_sender: {e:#}"),
            }
            for session in parties {
                rt.publish(PeerMessageChanged {
                    session,
                    id,
                    state,
                    from: from.clone(),
                    to: to.clone(),
                    result,
                })
                .await;
            }
            let _ = done.send(());
            let mut order = ORDER.lock();
            if order.get(&id).is_some_and(|(t, _)| *t == ticket) {
                order.remove(&id);
            }
        });
    }

    /// Publish the policy change for `session` (`None` = global).
    async fn communication_changed(&self, session: Option<SessionId>) {
        let revision = self.communication.0.read().revision();
        self.rt
            .publish(CommunicationChanged { session, revision })
            .await;
    }

    /// A policy mutation that cancels generations, run behind the intake
    /// barrier (50 §8): runners hold [`PEER_INTAKE`] read across
    /// `generation.live()` + `consume_exchange`, so no consumption that saw a
    /// live generation can commit after the tokens moved, and the registry
    /// refuses new admissions from the shared tokens at once. The caller
    /// then suppresses accepted input, drops queued runner inputs and
    /// expires waits before it replies.
    pub(crate) async fn revoking<R>(&self, f: impl FnOnce(&mut Policy) -> R) -> R {
        let _barrier = PEER_INTAKE.write().await;
        f(&mut self.communication.0.write())
    }

    /// 186 (D9): `session`'s peer-chain count, what a full contact message carries.
    pub(crate) fn chain_of(&self, session: SessionId) -> u32 {
        self.ledger.chain(session)
    }

    /// 186: `id` is handed to a runner now (`false`: already queued in this process).
    pub(crate) fn claim_enqueued(&mut self, id: Uuid) -> bool {
        self.enqueued.insert(id)
    }

    /// 186: the claim of [`Self::claim_enqueued`] failed before any runner took it.
    pub(crate) fn unclaim_enqueued(&mut self, id: Uuid) {
        self.enqueued.remove(&id);
    }

    /// 186 (D9): [`Self::enqueue_peer`] (unscoped) of a message from another engine that
    /// carries its sender's chain count, bounded as a mesh peer's (183 §6.5).
    pub(crate) async fn enqueue_peer_chained(
        &mut self,
        record: PeerRecord,
        generation: Generation,
        chain: u32,
    ) -> Result<(), String> {
        self.inbound_chain = Some((record.receipt.id, chain));
        let r = self.enqueue_peer(record, generation, false, false).await;
        self.inbound_chain = None;
        r
    }

    /// Schedule an accepted exchange into its local recipient (50 §7): the
    /// row exists and is `accepted`; the recipient must be a stored session
    /// (never created here), native when `isolated` (an A2A task scope needs
    /// native request ownership). The 47 ticket is admitted before the
    /// actor `ask`, which runs off this mailbox; a refused ask fails the
    /// exchange and releases the ticket through [`PeerIntakeFailed`].
    pub(crate) async fn enqueue_peer(
        &mut self,
        record: PeerRecord,
        generation: Generation,
        isolated: bool,
        reply_expected: bool,
    ) -> Result<(), String> {
        let to = PeerAddress::local(&record.receipt.to).ok_or("recipient is not local")?;
        if !generation.live() {
            return Err(format!(
                "{}: route revoked before intake",
                tools::communication::DISABLED
            ));
        }
        let row = self
            .store
            .session(to)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("unknown peer `session:{to}`"))?;
        if row.kind == SessionKind::Advisor {
            return Err(format!("`session:{to}` is not a peer"));
        }
        if row.kind == SessionKind::Observed || row.observed.is_some() {
            return Err(format!("`session:{to}`: {OBSERVED_PEER}"));
        }
        if isolated && row.agent.is_some() {
            return Err("an external harness cannot own an A2A task scope".into());
        }
        // The chain bound follows the initiating request across sessions
        // (50 §8): a local sender's chain is inherited; a sender on another
        // engine sends its count with the envelope (183 §6.5).
        let sender = PeerAddress::local(&record.from);
        let carried = self
            .inbound_chain
            .filter(|(id, _)| *id == record.receipt.id)
            .map_or(0, |(_, n)| n);
        let limit = self.peer_chain_limit();
        if self.ledger.chain_exhausted_for(sender, to, carried, limit) {
            return Err(crate::communication::chain_limit_error(limit));
        }
        // Master kill switch (`pause_all`): hold cross-tree / non-owner peer
        // exchanges without waking an actor; within-tree messages and child
        // results inside the SAME owner-driven tree flow directly.
        let in_owner_tree =
            sender.is_some_and(|from| self.rt.pause_all_gate().same_owner_driven_tree(from, to));
        if self.rt.is_paused_all() && !in_owner_tree {
            let scope = record.request_scope;
            let ticket = self.ledger.admit_chained(to, None, sender, carried);
            if let Some(scope) = scope
                && !self.network_input_queued(scope, ticket).await
            {
                self.ledger.release(to, ticket);
                return Err("canceled: the request scope is closed".into());
            }
            self.hold_while_paused(
                to,
                Held::Peer(Box::new(PeerInput {
                    record,
                    generation,
                    ticket,
                    request_scope: scope,
                    isolated,
                    reply_expected,
                })),
            );
            return Ok(());
        }
        // 179 D6: no actor for a paused agent's tree — the accepted exchange
        // waits for `ResumeTree`.
        let actor = match self.paused_root(to).await {
            Some(root) => Err(root),
            None => Ok(self.actor(to).await?),
        };
        let scope = record.request_scope;
        let ticket = self.ledger.admit_chained(to, None, sender, carried);
        if let Some(scope) = scope
            && !self.network_input_queued(scope, ticket).await
        {
            // The scope's work from admission until it enters a turn (50
            // §6.3); a cancelled scope takes no more input.
            self.ledger.release(to, ticket);
            return Err("canceled: the request scope is closed".into());
        }
        // Quiet children (B2): when a child accepts input it did not produce
        // itself (parent follow-up, peer message, owner answer — not a message
        // from itself or its own descendant subtree), reset dedup now and defer
        // clearing suppressed state until the ticket is actually consumed into
        // a real turn (so failed intake / withdrawn input cannot drop a
        // suppressed final).
        let from_own_subtree = sender.is_some_and(|s| self.is_in_subtree(to, s));
        if !from_own_subtree && let Some(d) = self.child_delivery.get_mut(&to) {
            d.reset_for_new_input(ticket.id);
        }
        let input = PeerInput {
            record,
            generation,
            ticket,
            request_scope: scope,
            isolated,
            reply_expected,
        };
        // The recipient's brief waits for a permit (01 §2.6): held, so the
        // brief stays its first input and no bounded turn races the permit.
        if let Some(q) = self.queued.get_mut(&to) {
            q.held.push(Held::Peer(Box::new(input)));
            return Ok(());
        }
        let actor = match actor {
            Ok(actor) => actor,
            Err(root) => {
                self.hold(root, to, Held::Peer(Box::new(input)));
                return Ok(());
            }
        };
        // 146 D9: the harness owes work from this hand-off on.
        #[cfg(not(target_os = "ios"))]
        if let LiveActor::Acp(_) = &actor {
            self.acp_journal_open(to, "peer", &input.record.text, Some(&input.record.from))
                .await;
        }
        // 176 A1: a child mid park probe may stop before reading it.
        if let Some(held) = self.parking.get_mut(&to) {
            held.push(Held::Peer(Box::new(input)));
            return Ok(());
        }
        self.offer_peer(actor, to, input, in_owner_tree);
        Ok(())
    }

    /// The `ask` half of [`Self::enqueue_peer`], off this mailbox; a refusal
    /// comes back as [`PeerIntakeFailed`].
    fn offer_peer(&self, actor: LiveActor, to: SessionId, input: PeerInput, allow_paused: bool) {
        let id = input.record.receipt.id;
        let ticket = input.ticket;
        let me = ActorRef::<Agents>::lookup(AGENT_ACTOR).ok().flatten();
        tokio::spawn(async move {
            let Err(reason) = actor.ask_peer(input, allow_paused).await else {
                return;
            };
            match me {
                Some(me) => {
                    let _ = me
                        .tell(PeerIntakeFailed {
                            session: to,
                            id,
                            ticket,
                            reason,
                        })
                        .await;
                }
                None => tracing::error!(session = %to, %id, "peer intake refused: {reason}"),
            }
        });
    }

    /// Cancel one request scope in `session` (50 §8): queued input of that
    /// scope never starts, its in-flight turn is signalled, and so is every
    /// child the scope spawned (50 §6.3) — a queued first turn never starts,
    /// a running one stops, and its result is dropped by
    /// [`Self::child_finished`] whenever it lands. The cancelled turns'
    /// exact waits expire (50 §5.3). Unrelated turns, children and waits
    /// are untouched. Task rows transition through the store by their
    /// owner, only once the owned work has stopped.
    pub(crate) async fn cancel_peer_scope(
        &mut self,
        session: SessionId,
        scope: Uuid,
    ) -> Result<(), String> {
        let owner = match self.live(session) {
            Some(LiveActor::Native(a)) => a
                .tell(CancelPeerScope { scope })
                .await
                .map_err(|e| e.to_string()),
            #[cfg(not(target_os = "ios"))]
            Some(LiveActor::Acp(_)) => Err(NOT_NATIVE.into()),
            None => Ok(()),
        };
        let children: Vec<SessionId> = self
            .owned_children
            .iter()
            .filter(|(_, o)| o.scope == scope && !o.cancelled)
            .map(|(id, _)| *id)
            .collect();
        for &child in &children {
            self.owned_children
                .get_mut(&child)
                .expect("listed")
                .cancelled = true;
            // Stop control (47 §4.3): candidates admitted before this are stale.
            self.ledger.bump(child);
            self.drop_queued(child).await;
            match self.live(child) {
                // Its first turn runs under the inherited scope: the same
                // exact signal, in flight or still queued.
                Some(LiveActor::Native(a)) => {
                    let _ = a.tell(CancelPeerScope { scope }).await;
                }
                #[cfg(not(target_os = "ios"))]
                Some(acp @ LiveActor::Acp(_)) => acp.tell_cancel(None).await,
                None => {}
            }
        }
        // Only the scope's own turn awaits under `session`; a private turn
        // running there now keeps its waits.
        let owner_scoped = self.network_turn_scope(session) == Some(scope);
        self.expire_waits("cancelled", |w| {
            (owner_scoped && w.session == session) || children.contains(&w.session)
        });
        owner
    }

    /// A queued child's first turn got its permit ([`StartChildTurn`]): the
    /// scope it runs under, if a request scope owns the child (its input is
    /// registered as that scope's work, 50 §6.3). `Err` when the scope was
    /// cancelled while it waited: the ticket is released, the `child:<id>`
    /// work settled, and nothing is routed.
    async fn claim_child_turn(
        &mut self,
        child: SessionId,
        ticket: InputTicket,
    ) -> Result<Option<Uuid>, ()> {
        let Some(&OwnedChild { scope, cancelled }) = self.owned_children.get(&child) else {
            return Ok(None);
        };
        if cancelled || !self.network_input_queued(scope, ticket).await {
            self.owned_children.remove(&child);
            self.ledger.release(child, ticket);
            self.network_settle_work(scope, &format!("child:{child}"))
                .await;
            self.recheck_suppressed_for(child).await;
            return Err(());
        }
        Ok(Some(scope))
    }

    /// Disable follow-through for `subtree` (`None` = everything) after the
    /// policy barrier moved (50 §2.2, §8): accepted-unconsumed input is
    /// suppressed durably, live runners drop their queued peer inputs,
    /// affected waits expire with `communication_disabled`, and the network
    /// module is told. Suppressed input never revives on re-enable.
    async fn revoke(&mut self, subtree: Option<SessionId>) {
        const REASON: &str = tools::communication::DISABLED;
        match self.store.suppress_exchanges(subtree, REASON).await {
            Ok(receipts) => {
                for r in &receipts {
                    self.peer_changed(r).await;
                }
            }
            Err(e) => tracing::error!("suppress_exchanges: {e:#}"),
        }
        // Live runners in the subtree (the ledger mirrors the same parent links).
        let affected: Vec<SessionId> = match subtree {
            None => self.sessions.keys().copied().collect(),
            Some(root) => self.ledger.subtree(root),
        };
        for s in affected {
            if let Some(LiveActor::Native(a)) = self.live(s) {
                let _ = a.tell(SuppressPeerInputs).await;
            }
        }
        let expired = self.expire_waits(REASON, |w| !w.generation.live());
        self.emit_activity_changed_many(expired).await;
        self.expire_blocking_waits(REASON, |w| !w.generation.live());
        self.network_revoked(subtree, REASON).await;
    }

    /// A child's turn ended: hand its result on through the same durable
    /// intake as any peer message (50 §7), then release the child. The turn
    /// bound to an awaited request answers exactly that request first, to
    /// whichever session asked (`reply:<turn>`, 50 §5.3); the parent gets
    /// the result as uncorrelated input from `session:<child>`
    /// (`result:<turn>`) unless it already took it as that reply. Both keys
    /// are durable dedup keys, so a repeated finish for the same turn never
    /// injects twice, across restarts too. Off routes deliver nothing while
    /// the transcript stays inspectable. The text is this turn's own final
    /// result ([`PeerTurnFinished`]); a missing one is an error, never
    /// another turn's text. A child a request scope owns (50 §6.3) hands
    /// its result off as that scope's input — or, once the scope was
    /// cancelled, records it `failed` and wakes nobody — and its `child:<id>`
    /// work settles only here, after the child left the ledger, so the task
    /// never completes or cancels while the child could still act. The
    /// child stays counted in the ledger until this ran
    /// (`Ledger::handed_off`), and the parent's ticket is admitted inside
    /// `enqueue_peer` before the child is released (47 §3.2).
    /// Whether `child` still has pending work that will wake it when a turn finishes:
    /// - ledger activity under `child`'s subtree (`child_pending_activity`):
    ///   live queued inputs (`pending`), busy descendants, or running non-PTY
    ///   operations owned by `child`'s subtree (pipe `shell()` jobs, commands,
    ///   tool invocations, pending `remind_me_in` reminders). Excludes long-lived
    ///   interactive PTY jobs (`Kind::Pty`), unknown sessions/ops, and ops with
    ///   unknown owners;
    /// - any descendant in `self.running` or any registered `wait_peer` wait held
    ///   by `child`'s subtree;
    /// - any persisted reminder row for `child`'s subtree.
    ///
    /// When `false`, the turn end is **final** (no pending work remains).
    async fn child_has_pending_work(&self, child: SessionId) -> bool {
        if self.ledger.child_pending_activity(child).is_some() {
            return true;
        }
        let subtree = self.ledger.subtree(child);
        if subtree.iter().any(|d| {
            (*d != child && self.running.contains(d))
                || self.activity.waits.keys().any(|(caller, _)| caller == d)
        }) {
            return true;
        }
        self.store_for(child)
            .reminders()
            .await
            .is_ok_and(|rows| rows.iter().any(|r| subtree.contains(&r.session)))
    }

    fn has_suppressed_candidates(&self) -> bool {
        self.child_delivery
            .values()
            .any(|d| d.pending_final.is_some())
    }

    /// Whether `candidate` is `root` or a descendant of `root`.
    fn is_in_subtree(&self, root: SessionId, candidate: SessionId) -> bool {
        if candidate == root {
            return true;
        }
        if self.ledger.subtree(root).contains(&candidate) {
            return true;
        }
        let mut cur = candidate;
        for _ in 0..64 {
            let Some((p, _)) = self.sessions.get(&cur).and_then(|l| l.parent.as_ref()) else {
                break;
            };
            if *p == root {
                return true;
            }
            cur = *p;
        }
        false
    }

    /// Collect `session` and every ancestor (bottom-up), consulting both the
    /// ledger and live session parent links so forgotten or not-yet-registered
    /// nodes still reach their ancestors.
    fn ancestor_chain(&self, mut cur: SessionId) -> Vec<SessionId> {
        let mut out = vec![cur];
        for _ in 0..64 {
            let next = self.ledger.parent_of(cur).or_else(|| {
                self.sessions
                    .get(&cur)
                    .and_then(|l| l.parent.as_ref().map(|(p, _)| *p))
            });
            let Some(p) = next else {
                break;
            };
            if out.contains(&p) {
                break;
            }
            out.push(p);
            cur = p;
        }
        out
    }

    /// Arm a one-shot timer for [`SUPPRESSED_IDLE_FLUSH_AFTER`] when the
    /// supervisor actor is registered; returns `None` in unit fixtures without
    /// a registered actor.
    fn arm_suppressed_flush_timer(
        &self,
        deadline: tokio::time::Instant,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let me = ActorRef::<Agents>::lookup(AGENT_ACTOR).ok().flatten()?;
        Some(tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            let _ = me.tell(FlushSuppressedIdle).await;
        }))
    }

    /// Deliver `child`'s recorded suppressed final-candidate (plus digest) once,
    /// consuming its open `child_result` wait and settling any A2A work.
    async fn deliver_suppressed_candidate(&mut self, child: SessionId) {
        let Some(entry) = self.child_delivery.get_mut(&child) else {
            return;
        };
        let Some(mut candidate) = entry.pending_final.take() else {
            return;
        };
        let digest = entry.format_digest();
        entry.clear_suppressed();

        let parent = candidate.parent;
        let turn = candidate.turn;
        let text = std::mem::take(&mut candidate.text);
        drop(candidate);

        child_waits::child_result_delivered(self, parent, child).await;
        self.mirror(child).await;

        let owned = self.owned_children.remove(&child);
        let scope = owned.as_ref().map(|o| o.scope);
        let cancelled = owned.as_ref().is_some_and(|o| o.cancelled);

        let is_dup = !cancelled
            && self
                .child_delivery
                .get(&child)
                .and_then(|d| d.last_delivered.as_deref())
                == Some(text.as_str());

        if !is_dup {
            let delivery_text = if digest.is_empty() {
                text.clone()
            } else if text.is_empty() {
                digest
            } else {
                format!("{text}\n\n{digest}")
            };
            match self
                .deliver_result(
                    child,
                    turn,
                    parent,
                    &delivery_text,
                    Some(text.as_str()),
                    scope,
                    cancelled,
                    false,
                    false,
                )
                .await
            {
                Ok(true) => {
                    self.child_delivery.entry(child).or_default().last_delivered = Some(text);
                }
                Ok(false) => {}
                Err(reason) => {
                    self.result_refused(
                        parent,
                        &reason,
                        true,
                        Undelivered {
                            child,
                            turn,
                            text: delivery_text,
                            raw_text: Some(text),
                            scope,
                        },
                    )
                    .await;
                }
            }
        } else {
            tracing::debug!(
                session = %child,
                %turn,
                %parent,
                "dropping duplicate suppressed child final text on settle"
            );
        }

        if let Some(o) = owned {
            self.network_settle_work(o.scope, &format!("child:{child}"))
                .await;
        }
        // 155 §5.3: `child_result` wait is now cleared -> `wait_peer(until=["done"])` can fire.
        self.check_peer_waits(child).await;
    }

    /// Re-check `candidates` (bottom-up): if a candidate is idle with a
    /// suppressed final-candidate and has no remaining pending work, deliver it.
    async fn recheck_suppressed_candidates(&mut self, candidates: &[SessionId]) {
        if !self.has_suppressed_candidates() {
            return;
        }
        for &child in candidates {
            if !self
                .child_delivery
                .get(&child)
                .is_some_and(|d| d.pending_final.is_some())
            {
                continue;
            }
            if !self.ledger.is_idle(child) || self.running.contains(&child) {
                continue;
            }
            if !self.child_has_pending_work(child).await {
                Box::pin(self.deliver_suppressed_candidate(child)).await;
            }
        }
    }

    /// Re-check `session` and all of its ancestors (bottom-up) after pending
    /// work in `session` settles.
    pub(super) async fn recheck_suppressed_for(&mut self, session: SessionId) {
        if !self.has_suppressed_candidates() {
            return;
        }
        let chain = self.ancestor_chain(session);
        self.recheck_suppressed_candidates(&chain).await;
    }

    /// Re-check strict ancestors of `session` (parent and above, bottom-up),
    /// used after `session`'s own turn finishes without redundantly re-checking
    /// `session` itself.
    async fn recheck_suppressed_strict_ancestors(&mut self, session: SessionId) {
        if !self.has_suppressed_candidates() {
            return;
        }
        let chain = self.ancestor_chain(session);
        if chain.len() > 1 {
            self.recheck_suppressed_candidates(&chain[1..]).await;
        }
    }

    /// Backstop: flush any idle child that has held a suppressed turn-end for
    /// at least `self.suppressed_idle_flush_after` with no turn running since
    /// and no queued input pending. Flushes leaves before ancestors so a
    /// grandchild waking its parent adds a pending ticket before the parent is
    /// evaluated on the same tick.
    async fn flush_suppressed_idle_at(&mut self, now: tokio::time::Instant) {
        let mut due: Vec<(usize, SessionId)> = self
            .child_delivery
            .iter()
            .filter_map(|(&child, d)| {
                let cand = d.pending_final.as_ref()?;
                let elapsed = now.saturating_duration_since(cand.suppressed_at);
                (elapsed >= self.suppressed_idle_flush_after
                    && self.ledger.is_idle(child)
                    && self.ledger.pending_count(child) == 0
                    && !self.running.contains(&child))
                .then(|| (self.ledger.subtree(child).len(), child))
            })
            .collect();
        due.sort_by_key(|(subtree_len, _)| *subtree_len);
        for (_, child) in due {
            if self.ledger.is_idle(child)
                && self.ledger.pending_count(child) == 0
                && !self.running.contains(&child)
            {
                self.deliver_suppressed_candidate(child).await;
            }
        }
    }

    /// Boot reconciliation for quiet children: an idle child whose suppressed
    /// interim turn-end was held only in memory before restart keeps an open
    /// `waits(child_result)` row on its parent. Once reminders, reaped jobs,
    /// native resumes, ACP respawns, and spared results have run, reconcile any
    /// remaining idle `child_result` wait whose child has `last_stop` set and
    /// no open turn, re-armed reminder, reaped job, active `wait_peer`, boot
    /// respawn, or remote pending descendant in its subtree by delivering its
    /// last final from the transcript once (keyed by `result:<last_finished_turn>`)
    /// and clearing the wait. When pending boot work remains, restore its
    /// `SuppressedCandidate` and idle backstop instead of silently skipping.
    async fn reconcile_suppressed_child_waits(
        &mut self,
        open: &[crate::store::durability::OpenTurnRow],
        reaped_sessions: &HashSet<SessionId>,
    ) {
        let waits = match self.store.child_waits(crate::store::Scope::Here).await {
            Ok(w) if !w.is_empty() => w,
            Ok(_) => return,
            Err(e) => {
                tracing::error!("quiet children boot reconcile: child_waits: {e:#}");
                return;
            }
        };
        let open_sessions: HashSet<SessionId> = open.iter().map(|(s, _, _)| *s).collect();
        let reminder_sessions: HashSet<SessionId> = self
            .store
            .reminders()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.session)
            .collect();
        let all_wait_targets: HashSet<SessionId> = self
            .store
            .child_waits(crate::store::Scope::All)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|w| w.target.parse::<SessionId>().ok())
            .collect();

        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for w in waits {
            let Ok(child) = w.target.parse::<SessionId>() else {
                continue;
            };
            if !seen.insert((w.session, child)) {
                continue;
            }
            let mut subtree = vec![child];
            let mut remote_descendants = Vec::new();
            if let Ok(desc) = self.store.descendants(child).await {
                for (_, s) in desc {
                    if !s.here {
                        remote_descendants.push(s.id);
                    }
                    subtree.push(s.id);
                }
            }
            entries.push((w.session, child, subtree, remote_descendants));
        }
        // Reconcile leaves before ancestors so a reconciled grandchild wakes
        // its parent before the parent is evaluated.
        entries.sort_by_key(|(_, _, subtree, _)| subtree.len());

        for (parent, child, subtree, remote_descendants) in entries {
            let Ok(Some(child_row)) = self.store.session(child).await else {
                continue;
            };
            if !child_row.here || child_row.kind == SessionKind::Stream {
                continue;
            }
            let Ok(Some((stop_reason, _))) = self.store.last_stop(child).await else {
                continue;
            };
            if self.paused_root(parent).await.is_some() || self.paused_root(child).await.is_some() {
                continue;
            }
            match self.store.session(parent).await {
                Ok(Some(p)) if !p.archived => {}
                Ok(_) => {
                    child_waits::child_result_delivered(self, parent, child).await;
                    continue;
                }
                Err(_) => continue,
            }

            let mut text = self.store.last_turn_text(child).await.unwrap_or_default();
            let is_error = matches!(stop_reason.as_str(), "error" | "cancelled" | "timed_out");
            if let Some(prefix) = failure_prefix(&stop_reason, None, &text) {
                text = format!("{prefix}\n{text}");
            }
            let text = spill::cap(
                parent,
                &child.to_string(),
                &text,
                self.cfg.max_tool_output_chars,
                &self.rt.data_dir.join("spill"),
            );
            let text = self.redact(&text).into_owned();
            let turn = self
                .store
                .last_finished_turn(child)
                .await
                .ok()
                .flatten()
                .unwrap_or_else(TurnId::new);

            let in_boot = |s: SessionId| {
                #[cfg(not(target_os = "ios"))]
                {
                    self.boot.as_ref().is_some_and(|b| b.contains(s))
                }
                #[cfg(target_os = "ios")]
                {
                    let _ = s;
                    false
                }
            };
            let has_pending = subtree.iter().any(|s| {
                open_sessions.contains(s)
                    || reminder_sessions.contains(s)
                    || reaped_sessions.contains(s)
                    || self.running.contains(s)
                    || self.activity.waits.keys().any(|(caller, _)| caller == s)
                    || in_boot(*s)
            }) || remote_descendants
                .iter()
                .any(|d| all_wait_targets.contains(d))
                || !self.ledger.is_idle(child)
                || self.ledger.child_pending_activity(child).is_some();
            if has_pending {
                // Pending boot work (persisted reminder, reaped job, open
                // descendant, active wait_peer) may later cancel or settle
                // without running another turn on `child`. Restore its
                // `SuppressedCandidate`, arm the idle backstop, and populate
                // ledger ancestry so `recheck_suppressed_for` can flush it.
                self.place(parent).await;
                for &s in &subtree {
                    self.place(s).await;
                }
                let now = tokio::time::Instant::now();
                let timer = self.arm_suppressed_flush_timer(now + self.suppressed_idle_flush_after);
                let entry = self.child_delivery.entry(child).or_default();
                if entry.pending_final.is_none() {
                    entry.record_suppressed(&text);
                }
                entry.set_pending_final(SuppressedCandidate {
                    turn,
                    parent,
                    text,
                    suppressed_at: now,
                    timer,
                });
                tracing::debug!(
                    session = %child,
                    %parent,
                    %turn,
                    "restored suppressed child candidate on boot (pending work remains)"
                );
                continue;
            }

            child_waits::child_result_delivered(self, parent, child).await;
            self.mirror(child).await;
            match self
                .deliver_result(
                    child,
                    turn,
                    parent,
                    &text,
                    (!is_error).then_some(text.as_str()),
                    None,
                    false,
                    false,
                    false,
                )
                .await
            {
                Ok(true) => {
                    if !is_error {
                        self.child_delivery.entry(child).or_default().last_delivered = Some(text);
                    }
                }
                Ok(false) => {}
                Err(reason) => {
                    self.result_refused(
                        parent,
                        &reason,
                        true,
                        Undelivered {
                            child,
                            turn,
                            text: text.clone(),
                            raw_text: (!is_error).then_some(text),
                            scope: None,
                        },
                    )
                    .await;
                }
            }
            self.check_peer_waits(child).await;
            tracing::info!(
                session = %child,
                %parent,
                %turn,
                "reconciled idle suppressed child result on boot"
            );
        }
    }

    async fn child_finished(&mut self, child: SessionId, turn: TurnId, stop_reason: &str) {
        // 06 §3.5 (2026-09-24): harness work after its prompt returned;
        // no result exists and nothing is owed to the parent. Keep any
        // `pending_final` from the preceding suppressed turn intact and
        // re-check `child` as well as its ancestors now that the continuation
        // turn has left the ledger.
        #[cfg(not(target_os = "ios"))]
        if stop_reason == crate::acp_child::HARNESS_CONTINUED {
            self.ledger.handed_off(child, turn);
            self.recheck_suppressed_for(child).await;
            return;
        }
        let owned = self.owned_children.remove(&child);
        // 238 D9: desk streams do not hand off a `<message from="session:…">`
        // to stream 0 on every turn; Roster owns sibling and stream-end notes.
        if self
            .sessions
            .get(&child)
            .is_some_and(|l| l.kind == SessionKind::Stream)
        {
            self.turn_text.remove(&(child, turn));
            self.ledger.handed_off(child, turn);
            self.recheck_suppressed_strict_ancestors(child).await;
            return;
        }
        let settled = match self.sessions.get(&child).and_then(|l| l.parent.clone()) {
            Some((parent, _)) => {
                self.hand_off(child, turn, parent, stop_reason, owned.as_ref())
                    .await
            }
            None => {
                self.turn_text.remove(&(child, turn));
                true
            }
        };
        self.ledger.handed_off(child, turn);
        if let Some(o) = owned {
            if settled {
                self.network_settle_work(o.scope, &format!("child:{child}"))
                    .await;
            } else {
                self.owned_children.insert(child, o);
            }
        }
        self.recheck_suppressed_strict_ancestors(child).await;
    }

    /// The delivery half of [`Self::child_finished`]. Returns `true` when the
    /// turn settled (delivered, answered, stopped, cancelled, errored, or
    /// deduplicated), and `false` when an interim turn-end was suppressed
    /// pending the child's final turn.
    async fn hand_off(
        &mut self,
        child: SessionId,
        turn: TurnId,
        parent: SessionId,
        stop_reason: &str,
        owned: Option<&OwnedChild>,
    ) -> bool {
        let request = self.bound.remove(&(child, turn));
        let answered = self.delivered.remove(&(child, turn));
        let timed_out = self.timed_out.remove(&child);
        let stopped_by_parent = self.stopped_by_parent.remove(&child);
        let error = self.child_errors.remove(&(child, turn));
        let text = self.turn_text.remove(&(child, turn));
        if stopped_by_parent && stop_reason == "cancelled" {
            self.fail_final_waits(
                parent,
                child,
                crate::activity::PeerStateWord::NotRunning,
                "child was stopped by parent",
            );
            child_waits::child_result_delivered(self, parent, child).await;
            if let Some(d) = self.child_delivery.get_mut(&child) {
                d.clear_suppressed();
            }
            return true;
        }
        let Some(mut text) = text else {
            child_waits::child_result_delivered(self, parent, child).await;
            let digest = self
                .child_delivery
                .get_mut(&child)
                .map(|d| {
                    let digest = d.format_digest();
                    d.clear_suppressed();
                    digest
                })
                .unwrap_or_default();
            tracing::error!(session = %child, %turn, "child turn finished without its PeerTurnFinished result");
            self.fail_final_waits(
                parent,
                child,
                crate::activity::PeerStateWord::Idle,
                "child turn finished without a final result",
            );
            let msg = if digest.is_empty() {
                format!(
                    "result of subagent session:{child} (turn {turn}) is missing; inspect its transcript"
                )
            } else {
                format!(
                    "result of subagent session:{child} (turn {turn}) is missing; inspect its transcript\n\n{digest}"
                )
            };
            self.error(parent, msg).await;
            return true;
        };
        let is_error = timed_out
            || error.is_some()
            || matches!(stop_reason, "error" | "cancelled" | "timed_out");
        let prefix = if timed_out {
            Some(format!(
                "[timed out after {}s, stop={}]",
                self.cfg.subagents.max_runtime_secs,
                attr(stop_reason)
            ))
        } else {
            failure_prefix(stop_reason, error.as_deref(), &text)
        };
        if let Some(prefix) = prefix {
            text = format!("{prefix}\n{text}");
        }
        // Bound like any tool result; the child's id is the spill file stem (36 §4.1).
        let text = spill::cap(
            parent,
            &child.to_string(),
            &text,
            self.cfg.max_tool_output_chars,
            &self.rt.data_dir.join("spill"),
        );
        let text = self.redact(&text).into_owned();
        // The exact reply goes to whoever is still waiting for it — the
        // parent, or a sibling that asked the child directly.
        let mut parent_answered = answered == Some(parent);
        if let Some(request) = request
            && let Some(requester) = self.answer_bound(child, turn, request, &text).await
        {
            parent_answered |= requester == parent;
        }
        let scope = owned.map(|o| o.scope);
        let cancelled = owned.is_some_and(|o| o.cancelled);

        // Quiet children: by default (`progress: false`), suppress interim
        // turn-ends while the child still has pending work; opt-in
        // `progress: true`, errors/stops, cancelled scopes, and already-answered
        // parent waits always proceed.
        let progress = self.child_delivery.get(&child).is_some_and(|d| d.progress);
        let has_pending_work = self.child_has_pending_work(child).await;
        if !progress && !is_error && !cancelled && !parent_answered && has_pending_work {
            let now = tokio::time::Instant::now();
            let timer = self.arm_suppressed_flush_timer(now + self.suppressed_idle_flush_after);
            let entry = self.child_delivery.entry(child).or_default();
            entry.record_suppressed(&text);
            entry.set_pending_final(SuppressedCandidate {
                turn,
                parent,
                text,
                suppressed_at: now,
                timer,
            });
            child_waits::ensure_suppressed_wait(self, parent, child).await;
            tracing::debug!(
                session = %child,
                %turn,
                %parent,
                "suppressing interim child turn-end (pending work remains)"
            );
            return false;
        }

        // 139 §7.4 (W3): the parent's `child_result` wait is consumed here.
        child_waits::child_result_delivered(self, parent, child).await;

        // Dedup: drop a final (non-error) text that is byte-identical to the
        // last text delivered to this parent from this child.
        let is_final = !has_pending_work;
        if is_final
            && !is_error
            && !cancelled
            && !parent_answered
            && self
                .child_delivery
                .get(&child)
                .and_then(|d| d.last_delivered.as_deref())
                == Some(text.as_str())
        {
            if let Some(d) = self.child_delivery.get_mut(&child) {
                d.clear_suppressed();
            }
            tracing::debug!(
                session = %child,
                %turn,
                %parent,
                "dropping duplicate child final text"
            );
            return true;
        }

        // On error after a suppressed turn (R3), carry the suppressed final's
        // full text rather than only the 2-line digest tail so earlier findings
        // are not lost.
        let suffix = self
            .child_delivery
            .get_mut(&child)
            .map(|d| {
                let prior = is_error
                    .then(|| {
                        d.pending_final
                            .take()
                            .map(|mut c| std::mem::take(&mut c.text))
                    })
                    .flatten()
                    .filter(|s| !s.is_empty());
                let suffix = match prior {
                    Some(full) => {
                        let header = d.format_digest_header();
                        if header.is_empty() {
                            full
                        } else {
                            format!("{header}\n{full}")
                        }
                    }
                    None => d.format_digest(),
                };
                d.clear_suppressed();
                suffix
            })
            .unwrap_or_default();
        let delivery_text = if suffix.is_empty() {
            text.clone()
        } else if text.is_empty() {
            suffix
        } else {
            format!("{text}\n\n{suffix}")
        };

        match self
            .deliver_result(
                child,
                turn,
                parent,
                &delivery_text,
                (!is_error).then_some(text.as_str()),
                scope,
                cancelled,
                parent_answered,
                false,
            )
            .await
        {
            Ok(delivered_to_parent) => {
                if delivered_to_parent && !is_error {
                    self.child_delivery.entry(child).or_default().last_delivered = Some(text);
                }
            }
            Err(reason) => {
                // R2.7: the parent hears about it, and the result is offered once
                // more when the parent's current turn ends (it may free the quota).
                self.result_refused(
                    parent,
                    &reason,
                    true,
                    Undelivered {
                        child,
                        turn,
                        text: delivery_text,
                        raw_text: (!is_error).then_some(text),
                        scope,
                    },
                )
                .await;
            }
        }
        true
    }

    /// Hand `text` — `child`'s result for `turn` — to `parent` through the
    /// durable intake (50 §7): one `result:<turn>` exchange (`:retry` on the
    /// second offer), consumed directly when the parent already took it as
    /// a reply, failed when the owning scope was cancelled. Returns `Ok(true)`
    /// when a delivery was enqueued/forwarded to `parent`, `Ok(false)` when
    /// communication is off, the parent is an archived parallel stream (parked),
    /// the row was a duplicate, or nothing was owed, and `Err(reason)` when the
    /// intake refused it (quota, chain, no runner).
    #[allow(clippy::too_many_arguments)]
    async fn deliver_result(
        &mut self,
        child: SessionId,
        turn: TurnId,
        parent: SessionId,
        text: &str,
        _raw_text: Option<&str>,
        scope: Option<Uuid>,
        cancelled: bool,
        parent_answered: bool,
        retry: bool,
    ) -> Result<bool, String> {
        let generation = self.communication.0.write().route(child, parent);
        let Ok(generation) = generation else {
            tracing::info!(session = %child, %parent, "child result not delivered: communication off");
            self.fail_final_waits(
                parent,
                child,
                crate::activity::PeerStateWord::Idle,
                "communication is off",
            );
            return Ok(false);
        };
        let (from_key, to_key) = (format!("session:{child}"), format!("session:{parent}"));
        let request_id = if retry {
            format!("result:{turn}:retry")
        } else {
            format!("result:{turn}")
        };
        // Closed/archived parallel stream: durably record the exchange row in
        // parked state (`parked = 1`) without enqueueing it, so it survives
        // restart without waking the archived stream and can be atomically
        // re-addressed and enqueued once by `ReparentChild` (to a resume
        // holder) or `DeliverParkedChildResult` (to the owner desk).
        if !cancelled
            && !parent_answered
            && self
                .store
                .session(parent)
                .await
                .ok()
                .flatten()
                .is_some_and(|r| r.kind == SessionKind::Stream && r.archived)
        {
            let (receipt, dedup) = self
                .store
                .park_exchange(&AcceptExchange {
                    sender: &from_key,
                    recipient: &to_key,
                    sender_session: Some(child),
                    recipient_session: Some(parent),
                    request_id: Some(&request_id),
                    reply_to: None,
                    request_scope: scope,
                    generation: generation.revision() as i64,
                    body: text,
                })
                .await
                .map_err(comm_err)?;
            tracing::info!(
                session = %child,
                %parent,
                %turn,
                id = %receipt.id,
                dedup,
                "child result durably parked for archived stream parent"
            );
            return Ok(false);
        }
        let receipt = self
            .store
            .accept_exchange(&AcceptExchange {
                sender: &from_key,
                recipient: &to_key,
                sender_session: Some(child),
                recipient_session: Some(parent),
                request_id: Some(&request_id),
                reply_to: None,
                request_scope: scope,
                generation: generation.revision() as i64,
                body: text,
            })
            .await
            .map_err(comm_err)?;
        if receipt.state != PeerMessageState::Accepted || !self.enqueued.insert(receipt.id) {
            // Durable dedup: this turn's result was already accounted for.
            return Ok(false);
        }
        self.peer_changed(&receipt).await;
        if cancelled {
            // The scope was cancelled while the child ran: its result is
            // recorded, never a continuation of the cancelled request.
            self.fail_final_waits(
                parent,
                child,
                crate::activity::PeerStateWord::NotRunning,
                "child turn was cancelled",
            );
            self.enqueued.remove(&receipt.id);
            match self.store.fail_exchange(receipt.id, "cancelled").await {
                Ok(r) => self.peer_changed(&r).await,
                Err(e) => tracing::error!(id = %receipt.id, "fail_exchange: {e:#}"),
            }
            return Ok(false);
        }
        if parent_answered {
            // The parent already holds this result as the reply to its own
            // request (50 §7): the durable record exists, consumed without a
            // second turn. Pass `take_ownership = false` so a concurrent
            // `wait_peer` that gets cancelled never flips this exchange back
            // to `accepted`.
            self.settle_final_waits(parent, child, receipt.id, text, false);
            let revision = generation.revision() as i64;
            if let Ok(Some(r)) = self
                .store
                .consume_exchange_direct(receipt.id, parent, revision)
                .await
            {
                self.peer_changed(&r).await;
            }
            self.enqueued.remove(&receipt.id);
            return Ok(false);
        }
        // A parent blocked in `wait_peer(child, until=["final"])` takes the
        // turn-final result directly, matching `send_message{await_reply}`:
        // mark the exchange `consumed` and skip `enqueue_peer` so no duplicate
        // `<message>` wakes the parent a second time.
        //
        // Crash window (after `consume_exchange_direct`, before `call_finished`):
        // the `tool_calls` row stays `started`; for a direct `wait_peer` call
        // (`WaitPeerTool::RISK == Risk::ReadOnly`), `Turn::resume_started`
        // replans and replays `wait_peer` at boot, where Step 2
        // (`latest_child_result(..., false)`) returns the `consumed` final once
        // the child is idle. For a Python-hosted `wait_peer` call,
        // `resume_python` marks the cell interrupted instead of replaying. If
        // the parent turn is superseded or the child starts a new turn first,
        // `deliver_spared_results` does not sweep `consumed` rows; the final
        // stays readable via `peer_message` or a later idle `wait_peer`.
        if self.settle_final_waits(parent, child, receipt.id, text, true) {
            let revision = generation.revision() as i64;
            if let Ok(Some(r)) = self
                .store
                .consume_exchange_direct(receipt.id, parent, revision)
                .await
            {
                self.peer_changed(&r).await;
            }
            self.enqueued.remove(&receipt.id);
            return Ok(false);
        }
        // 139 §8 "Children" (69 P): the parent moved to another engine — its
        // owner runs the intake. `enqueue_peer` would spawn a local actor for
        // a session this engine no longer owns, whose intake refuses the row.
        if let Some(owner) = self.remote_owner(parent).await {
            if self.rt.is_paused_all()
                && !self.rt.is_owner_driven(child)
                && !self.rt.is_owner_driven(parent)
            {
                self.enqueued.remove(&receipt.id);
                return Ok(false);
            }
            let m = Deliver {
                from: child,
                to: to_key,
                text: text.to_owned(),
                await_reply: false,
                reply_to: None,
                request_id: Some(request_id),
                admitted: CancellationToken::new(),
            };
            self.forward_peer(owner, parent, &m, text.to_owned(), receipt, generation)
                .await?;
            return Ok(true);
        }
        let record = match self.store.peer_record(parent, receipt.id).await {
            Ok(Some(record)) => record,
            Ok(None) => {
                tracing::error!(id = %receipt.id, "accepted child result has no record");
                return Ok(false);
            }
            Err(e) => {
                tracing::error!(id = %receipt.id, "peer_record: {e:#}");
                return Ok(false);
            }
        };
        if let Err(reason) = self.enqueue_peer(record, generation, false, false).await {
            self.enqueued.remove(&receipt.id);
            match self.store.fail_exchange(receipt.id, &reason).await {
                Ok(r) => self.peer_changed(&r).await,
                Err(e) => tracing::error!(id = %receipt.id, "fail_exchange: {e:#}"),
            }
            return Err(reason);
        }
        Ok(true)
    }

    /// A child's result the parent's intake refused (R2.7): an error on the
    /// parent naming the child and the reason; with `retry`, the result is
    /// kept for one more offer at the parent's next `TurnFinished`.
    async fn result_refused(
        &mut self,
        parent: SessionId,
        reason: &str,
        retry: bool,
        result: Undelivered,
    ) {
        let name = self
            .sessions
            .get(&result.child)
            .and_then(|l| l.parent.as_ref())
            .map_or_else(|| format!("session:{}", result.child), |(_, n)| n.clone());
        tracing::error!(session = %result.child, %parent, retry, "child result not delivered: {reason}");
        let again = if retry {
            "; offered once more when this turn ends"
        } else {
            ""
        };
        self.error(
            parent,
            format!(
                "result of {name} (session:{}) not delivered: {reason}; read it with session_read{again}",
                result.child
            ),
        )
        .await;
        if retry {
            self.undelivered.entry(parent).or_default().push(result);
        }
    }

    /// `AgentEvent::TurnFinished` for `session`: the child-turn bookkeeping,
    /// the hand-off of a child's result, and the one retry of results this
    /// session refused earlier (R2.7).
    async fn turn_finished(&mut self, session: SessionId, turn: TurnId, stop_reason: &str) {
        self.running.remove(&session);
        self.running_turn_seq.remove(&session);
        if let Some(timer) = self.child_turns.remove(&session).and_then(|ct| ct.timer) {
            timer.abort();
        }
        // 178 F1: an ACP prompt's run clock stops with it (a native turn
        // stops its own at the end of `drive`).
        #[cfg(not(target_os = "ios"))]
        if matches!(
            self.sessions.get(&session).map(|l| &l.actor),
            Some(LiveActor::Acp(_))
        ) {
            crate::durability::run_clock::stop_session(session);
        }
        self.last_stop
            .insert(session, (stop_reason.to_owned(), Utc::now()));
        self.search.invalidate();
        self.child_finished(session, turn, stop_reason).await;
        for u in self.undelivered.remove(&session).unwrap_or_default() {
            match self
                .deliver_result(
                    u.child,
                    u.turn,
                    session,
                    &u.text,
                    u.raw_text.as_deref(),
                    u.scope,
                    false,
                    false,
                    true,
                )
                .await
            {
                Ok(true) => {
                    if let Some(raw) = u.raw_text {
                        self.child_delivery
                            .entry(u.child)
                            .or_default()
                            .last_delivered = Some(raw);
                    }
                }
                Ok(false) => {}
                Err(reason) => {
                    self.result_refused(session, &reason, false, u).await;
                }
            }
        }
        self.idle_check(session).await;
        // 155 §5.3: idle/done (and running's end) are state-relevant.
        self.check_peer_waits(session).await;
        self.emit_activity_changed(session).await;
    }

    /// Answer the live waiter of `request` with `text` as `child`'s reply
    /// (`reply:<turn>`, 50 §5.3): the store verifies the reversed endpoints
    /// and marks the request `replied`; the waiter takes the receipt, or —
    /// when its tool call is already gone — the reply reaches the requester
    /// as ordinary input. `Some(requester)` when a reply was recorded;
    /// `None` with no live waiter or an off route (the result is then the
    /// parent's alone).
    async fn answer_bound(
        &mut self,
        child: SessionId,
        turn: TurnId,
        request: Uuid,
        text: &str,
    ) -> Option<SessionId> {
        let requester = self.waits.get(&request)?.session;
        let generation = match self.communication.0.write().route(child, requester) {
            Ok(g) => g,
            Err(e) => {
                tracing::info!(session = %child, %requester, "bound reply not delivered: {e}");
                return None;
            }
        };
        let (from_key, to_key) = (format!("session:{child}"), format!("session:{requester}"));
        let request_id = format!("reply:{turn}");
        let receipt = match self
            .store
            .accept_exchange(&AcceptExchange {
                sender: &from_key,
                recipient: &to_key,
                sender_session: Some(child),
                recipient_session: Some(requester),
                request_id: Some(&request_id),
                reply_to: Some(request),
                // Inherited from the request by the store (50 §6.3).
                request_scope: None,
                generation: generation.revision() as i64,
                body: text,
            })
            .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(session = %child, %request, "bound reply exchange: {}", comm_err(e));
                return None;
            }
        };
        if receipt.state != PeerMessageState::Accepted || !self.enqueued.insert(receipt.id) {
            return Some(requester);
        }
        self.peer_changed(&receipt).await;
        let original = match self.store.exchange_receipt(request).await {
            Ok(Some(r)) => r,
            _ => return Some(requester),
        };
        let revision = generation.revision() as i64;
        if self.settle_wait_and_emit(&original).await {
            // `send_message{await_reply}` already owns this bound reply; wake
            // any co-waiting `wait_peer(replied:<request>)` with
            // `take_ownership = false` so a cancel cannot flip it back.
            self.settle_reply_waits(requester, child, request, receipt.id, text, false);
            if let Ok(Some(r)) = self
                .store
                .consume_exchange_direct(receipt.id, requester, revision)
                .await
            {
                self.peer_changed(&r).await;
            }
            self.enqueued.remove(&receipt.id);
            self.peer_changed(&original).await;
            return Some(requester);
        }
        // If no `await_reply` waited (or it timed out), a live blocking
        // `wait_peer(replied:<request>)` claims the bound reply directly.
        if self.settle_reply_waits(requester, child, request, receipt.id, text, true) {
            if let Ok(Some(r)) = self
                .store
                .consume_exchange_direct(receipt.id, requester, revision)
                .await
            {
                self.peer_changed(&r).await;
            }
            self.enqueued.remove(&receipt.id);
            self.peer_changed(&original).await;
            return Some(requester);
        }
        // The awaiting call timed out under us: ordinary correlated input.
        match self.store.peer_record(requester, receipt.id).await {
            Ok(Some(record)) => {
                if let Err(reason) = self.enqueue_peer(record, generation, false, false).await {
                    self.enqueued.remove(&receipt.id);
                    match self.store.fail_exchange(receipt.id, &reason).await {
                        Ok(r) => self.peer_changed(&r).await,
                        Err(e) => tracing::error!(id = %receipt.id, "fail_exchange: {e:#}"),
                    }
                }
            }
            Ok(None) => tracing::error!(id = %receipt.id, "accepted reply has no record"),
            Err(e) => tracing::error!(id = %receipt.id, "peer_record: {e:#}"),
        }
        Some(requester)
    }
}

/// The theuth MCP shim for an ACP child's `session/new.mcpServers` (75 §9):
/// this binary as `--data-dir <dir> mcp --session <id>`, a stdio MCP server
/// proxying `load_skill` / `list_skills` / `send_message` and (193 §7) the
/// registry's `read_file` / `edit` / `move_text` / `copy_text` / `indent` /
/// `clip` to this engine.
#[cfg(not(target_os = "ios"))]
fn mcp_shim(
    data_dir: &Path,
    session: SessionId,
    mcp_allow: &[String],
) -> anyhow::Result<agent_client_protocol::v1::schema::McpServer> {
    use agent_client_protocol::v1::schema::{McpServer, McpServerStdio};
    let exe = std::env::current_exe()
        .map_err(|e| anyhow::anyhow!("cannot locate own executable: {e}"))?;
    let mut args = vec![
        "--data-dir".to_owned(),
        data_dir.to_string_lossy().into_owned(),
        "mcp".to_owned(),
        "--session".to_owned(),
        session.to_string(),
    ];
    for glob in mcp_allow {
        let glob = glob.trim();
        if !glob.is_empty() {
            args.push("--allow".to_owned());
            args.push(glob.to_owned());
        }
    }
    Ok(McpServer::Stdio(
        McpServerStdio::new("theuth", exe).args(args),
    ))
}

#[cfg(all(test, not(target_os = "ios")))]
#[test]
fn mcp_shim_only_passes_allow_flags_when_non_empty() {
    use agent_client_protocol::v1::schema::McpServer;
    let id = SessionId::new();
    let dir = Path::new("/tmp/theuth-test-data");

    let McpServer::Stdio(plain) = mcp_shim(dir, id, &[]).unwrap() else {
        panic!("expected stdio");
    };
    assert!(
        !plain.args.iter().any(|a| a == "--allow"),
        "{:?}",
        plain.args
    );

    let allow = vec![
        "knowledge_*".to_owned(),
        "  ".to_owned(),
        "task_*".to_owned(),
    ];
    let McpServer::Stdio(with_allow) = mcp_shim(dir, id, &allow).unwrap() else {
        panic!("expected stdio");
    };
    assert_eq!(
        &with_allow.args[with_allow.args.len() - 4..],
        &["--allow", "knowledge_*", "--allow", "task_*"]
    );
}

/// Where a peer address points after [`Agents::resolve`].
enum Target {
    Local(SessionId),
    Remote(String),
    /// `parent` of a root a remote theuth opened (67 §8): out over its conn.
    Uplink,
}

/// Who opened a root over the node conn (`_meta.theuth.parent*`, 67 §8).
#[derive(Clone, Debug)]
struct RemoteParent {
    /// The parent session id on the calling engine.
    session: String,
    /// The calling engine's id as this one knows it (its device id).
    engine: Option<String>,
}

impl LiveActor {
    /// Offer a peer exchange to the runner; `Err` is the runner's refusal.
    async fn ask_peer(&self, input: PeerInput, allow_paused: bool) -> Result<(), String> {
        if allow_paused {
            let msg = AllowedPeerInput(input);
            match self {
                Self::Native(a) => a.ask(msg).await,
                #[cfg(not(target_os = "ios"))]
                Self::Acp(a) => a.ask(msg).await,
            }
            .map_err(|e| match e {
                SendError::HandlerError(err) => err,
                other => format!("runner unavailable: {other}"),
            })
        } else {
            match self {
                Self::Native(a) => a.ask(input).await,
                #[cfg(not(target_os = "ios"))]
                Self::Acp(a) => a.ask(input).await,
            }
            .map_err(|e| match e {
                SendError::HandlerError(err) => err,
                other => format!("runner unavailable: {other}"),
            })
        }
    }
}

impl Message<AgentEvent> for Agents {
    type Reply = ();

    async fn handle(&mut self, ev: AgentEvent, ctx: &mut Context<Self, Self::Reply>) {
        self.costs.observe(&ev); // 160: ledger / root dimension may have moved
        // 179: the cancel a pause's stop lands on an ACP child is no turn end
        // (it has no suspension of its own): no journal close, no result for
        // the parent — the un-pause re-prompts the open journal turn.
        if let AgentEvent::TurnFinished {
            session,
            stop_reason,
            ..
        } = &ev
            && stop_reason == "cancelled"
            && self.cut_by_pause(*session).await
        {
            tracing::info!(%session, "179: turn cut by the pause; resumes on un-pause");
            self.running.remove(session);
            self.running_turn_seq.remove(session);
            self.emit_activity_changed(*session).await;
            return;
        }
        // The re-prompted child's start: any cancel of the stopped actor came
        // before it on the bus, so a later `cancelled` is a real turn end.
        if let AgentEvent::TurnStarted { session, .. } | AgentEvent::TurnResumed { session, .. } =
            &ev
        {
            self.acp_cut.remove(session);
        }
        #[cfg(not(target_os = "ios"))]
        {
            self.acp_journal_event(&ev).await; // 146 D9
            if self.boot.is_some() {
                self.boot_child_event(&ev).await; // 146 D2
            }
        }
        match ev {
            // 109 LIVE: a turn resumed after a restart (`Turn::resume`)
            // publishes `TurnResumed`, never `TurnStarted`; for liveness it is
            // the start of a turn all the same.
            AgentEvent::TurnStarted {
                session,
                text,
                turn_seq,
                ..
            } => {
                self.disarm_usage_park(session);
                let cleaned = crate::approval_explain::scrub_last_user_message(&text);
                if !cleaned.is_empty() {
                    self.last_user_messages.insert(session, cleaned);
                }
                self.running_turn_seq.insert(session, turn_seq);
                self.turn_began(session, None, ctx.actor_ref().clone())
                    .await;
            }
            AgentEvent::TurnResumed {
                session,
                turn,
                interrupted_at,
                ..
            } => {
                self.disarm_usage_park(session);
                self.turn_began(
                    session,
                    Some((turn, interrupted_at)),
                    ctx.actor_ref().clone(),
                )
                .await;
            }
            AgentEvent::TurnSuspended {
                session,
                turn,
                reason,
                resume_at,
            } => {
                self.self_ref = Some(ctx.actor_ref().clone());
                self.running.remove(&session);
                self.running_turn_seq.remove(&session);
                self.emit_activity_changed(session).await;
                if reason == crate::loop_::USAGE_LIMIT_REASON
                    && let Some(at) = resume_at
                {
                    let is_live_acp = {
                        #[cfg(not(target_os = "ios"))]
                        {
                            matches!(self.live(session), Some(LiveActor::Acp(_)))
                        }
                        #[cfg(target_os = "ios")]
                        {
                            false
                        }
                    };
                    if !is_live_acp {
                        self.schedule_usage_resume(session, turn, at, ctx.actor_ref().clone());
                    }
                }
            }
            AgentEvent::TurnFinished {
                session,
                turn,
                stop_reason,
                ..
            } => {
                self.disarm_usage_park(session);
                self.turn_finished(session, turn, &stop_reason).await;
            }
            // Nested `python` calls (08 as-built): the only durable trace of
            // an inner call, since none enters the model's messages. The
            // repl publishes with a bus `tell`, so this write never sits on
            // the interpreter's path. A closed private id has no row (51 §4.4).
            AgentEvent::ToolCallStarted {
                session,
                call_id,
                name,
                args,
                ..
            } if store::inner_call_id(&call_id).is_some() => {
                if !self.closing.contains(&session)
                    && let Err(e) = self
                        .store_for(session)
                        .inner_call_started(session, &call_id, &name, &args)
                        .await
                {
                    tracing::warn!(session = %session, "inner_call_started: {e:#}");
                }
            }
            AgentEvent::ToolCallFinished {
                session,
                call_id,
                output,
                is_error,
                files,
                ..
            } if store::inner_call_id(&call_id).is_some() => {
                if !self.closing.contains(&session)
                    && let Err(e) = self
                        .store_for(session)
                        .inner_call_finished(session, &call_id, &output, is_error, &files)
                        .await
                {
                    tracing::warn!(session = %session, "inner_call_finished: {e:#}");
                }
            }
            // 178 W6: what a failed child turn hands its parent says why.
            AgentEvent::Error {
                session,
                turn: Some(turn),
                message,
            } if self
                .sessions
                .get(&session)
                .is_some_and(|l| l.parent.is_some()) =>
            {
                self.child_errors.insert((session, turn), message);
            }
            AgentEvent::ObservedChildChanged {
                parent,
                child,
                name,
                observed,
                ..
            } => {
                self.display_activity
                    .observed_changed(parent, child, name, observed.state);
                self.emit_activity_changed(child).await;
            }
            // `SessionDeleted` is only ever published by `DeleteSession`,
            // which bumps before replying; `TitleChanged` also comes from the
            // loop's title generation.
            AgentEvent::TitleChanged { .. }
            | AgentEvent::Compacted { .. }
            | AgentEvent::ContextChanged { .. } => self.search.invalidate(),
            _ => {}
        }
    }
}

/// Internal trigger: run automatic single-approval explanation after reading settings
/// (and optional group-burst debounce when `explain_mode == Group`).
struct AutoExplainApproval {
    req: ApprovalRequested,
    settings: tools::ApprovalUxSettings,
    check_group_debounce: bool,
}

impl Agents {
    /// Resolve a native `Session` actor to run a title-model approval explanation on:
    /// try `session` → `root_session` → `"theuth"` desk session (matching `polish_target`),
    /// so approvals from ACP children or nil sessions still get explained (design doc 239 §2.2).
    async fn explain_target(
        &mut self,
        session: SessionId,
        root_session: Option<SessionId>,
    ) -> Result<ActorRef<Session>, String> {
        let mut candidates = Vec::with_capacity(3);
        let nil = SessionId(Uuid::nil());
        if session != nil {
            candidates.push(session);
        }
        if let Some(root) = root_session
            && root != nil
            && !candidates.contains(&root)
        {
            candidates.push(root);
        }
        if let Ok(Some(desk)) = self.store.desk_session("theuth").await
            && !candidates.contains(&desk)
        {
            candidates.push(desk);
        }
        for id in candidates {
            if let Some(live) = self.sessions.get(&id)
                && let Ok(actor) = live.actor.native()
            {
                return Ok(actor.clone());
            }
            if let Ok((_, live)) = self.session(Some(id), None, None, (None, None)).await
                && let Ok(actor) = live.native()
            {
                return Ok(actor.clone());
            }
        }
        Err("no session".to_owned())
    }

    async fn explain_context(
        &self,
        session: SessionId,
        root_session: Option<SessionId>,
    ) -> crate::approval_explain::ExplainContext {
        let row = self.store.session(session).await.ok().flatten();
        let cwd = tools::seat::cwd(session)
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| row.as_ref().and_then(|r| r.cwd.clone()));
        let session_title = row.map(|r| r.title).filter(|t| !t.is_empty());
        let last_user_message = self
            .last_user_messages
            .get(&session)
            .or_else(|| root_session.and_then(|r| self.last_user_messages.get(&r)))
            .cloned();
        crate::approval_explain::ExplainContext {
            cwd,
            session_title,
            last_user_message,
        }
    }

    async fn spawn_single_explain(
        &mut self,
        req: ApprovalRequested,
        settings: tools::ApprovalUxSettings,
        force: bool,
    ) {
        let rt = self.rt.clone();
        let tracker = self.explain_tracker.clone();
        let ctx = self.explain_context(req.session, req.root_session).await;
        // Skip resolving a model target if this call will be dropped as Off or Obvious.
        let needs_model = (force || settings.explain_mode != tools::ApprovalExplainMode::Off)
            && (force
                || !settings.skip_obvious
                || !tools::is_obvious_approval(&req.tool, &req.args, req.risk));
        let target = if needs_model {
            Some(self.explain_target(req.session, req.root_session).await)
        } else {
            None
        };
        tokio::spawn(async move {
            crate::approval_explain::execute_single_explain(
                req,
                ctx,
                settings,
                force,
                tracker,
                move |system, user, budget, max_tokens, cancel| async move {
                    let actor = match target {
                        Some(Ok(a)) => a,
                        Some(Err(e)) => return Err(e),
                        None => return Err("no session".to_owned()),
                    };
                    match actor
                        .ask(crate::approval_explain::ExplainSideCall {
                            system,
                            user,
                            budget,
                            max_tokens,
                            cancel,
                        })
                        .await
                    {
                        Ok(reply) => Ok(reply.text),
                        Err(e) => Err(e.to_string()),
                    }
                },
                move |ev| {
                    let rt = rt.clone();
                    async move {
                        rt.publish(ev).await;
                    }
                },
            )
            .await;
        });
    }
}

/// Approvals (design doc 19 §2.1): an unanswered request shows the session
/// as `AgentState::Approval`. Also triggers plain-language explanation (design doc 239 §A).
impl Message<ApprovalRequested> for Agents {
    type Reply = ();

    async fn handle(&mut self, ev: ApprovalRequested, ctx: &mut Context<Self, Self::Reply>) {
        let session = ev.session;
        self.approvals.insert(
            session,
            (
                ev.id,
                ev.tool.clone(),
                Utc::now().timestamp_millis().max(0) as u64,
            ),
        );
        self.pending_approval_reqs.insert(ev.id, ev.clone());
        self.network_approval(session, true).await;
        self.check_peer_waits(session).await; // 155 §5.3: `blocked`
        self.emit_activity_changed(session).await;

        // Read live approval_ux settings off the mailbox so ApprovalRequested never blocks.
        let me = ctx.actor_ref().clone();
        let rt = self.rt.clone();
        let tracker = self.explain_tracker.clone();
        tokio::spawn(async move {
            let settings = crate::approval_explain::current_settings().await;
            if settings.explain_mode == tools::ApprovalExplainMode::Off {
                return;
            }
            let groupable = crate::approval_explain::is_groupable_approval(&ev, &settings)
                && settings.explain_mode == tools::ApprovalExplainMode::Group;
            if groupable {
                if settings.skip_obvious && tools::is_obvious_approval(&ev.tool, &ev.args, ev.risk)
                {
                    let out_session = ev.root_session.unwrap_or(ev.session);
                    rt.publish(crate::approval_explain::single_event(
                        ev.id,
                        out_session,
                        tools::ApprovalExplainState::Obvious,
                        None,
                        None,
                        None,
                        None,
                    ))
                    .await;
                    return;
                }
                // Short debounce: if a burst of >= min_group_size calls of the same tool & risk
                // arrives, the UI requests one group explanation instead of N individual ones.
                let wait = Duration::from_millis(settings.collect_window_ms.min(250));
                if !wait.is_zero() {
                    tokio::time::sleep(wait).await;
                }
                if tracker.lock().await.is_resolved(ev.id) {
                    return;
                }
            }
            let _ = me
                .tell(AutoExplainApproval {
                    req: ev,
                    settings,
                    check_group_debounce: groupable,
                })
                .await;
        });
    }
}

impl Message<AutoExplainApproval> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: AutoExplainApproval, _: &mut Context<Self, Self::Reply>) {
        if !self.pending_approval_reqs.contains_key(&m.req.id) {
            return;
        }
        if m.check_group_debounce {
            let bucket_root = m.req.root_session.unwrap_or(m.req.session);
            let same_bucket = self
                .pending_approval_reqs
                .values()
                .filter(|r| {
                    r.root_session.unwrap_or(r.session) == bucket_root
                        && r.tool == m.req.tool
                        && r.risk == m.req.risk
                        && crate::approval_explain::is_groupable_approval(r, &m.settings)
                })
                .count();
            if same_bucket >= m.settings.min_group_size as usize {
                return;
            }
        }
        self.spawn_single_explain(m.req, m.settings, false).await;
    }
}

impl Message<ApprovalResolved> for Agents {
    type Reply = ();

    async fn handle(&mut self, ev: ApprovalResolved, _: &mut Context<Self, Self::Reply>) {
        let removed = self.pending_approval_reqs.remove(&ev.id);
        let was_inflight = self.explain_tracker.lock().await.on_resolved(ev.id);
        if was_inflight && let Some(req) = removed {
            let out_session = req.root_session.unwrap_or(req.session);
            self.rt
                .publish(crate::approval_explain::single_event(
                    ev.id,
                    out_session,
                    tools::ApprovalExplainState::Cancelled,
                    None,
                    None,
                    None,
                    None,
                ))
                .await;
        }
        let sessions: Vec<SessionId> = self
            .approvals
            .iter()
            .filter(|(_, (id, ..))| *id == ev.id)
            .map(|(s, _)| *s)
            .collect();
        self.approvals.retain(|_, (id, ..)| *id != ev.id);
        for s in sessions {
            self.network_approval(s, false).await;
            self.check_peer_waits(s).await; // 155 §5.3: `blocked` ended
            self.emit_activity_changed(s).await;
        }
    }
}

impl Message<crate::ExplainApprovals> for Agents {
    type Reply = bool;

    async fn handle(
        &mut self,
        m: crate::ExplainApprovals,
        _: &mut Context<Self, Self::Reply>,
    ) -> bool {
        let req = m.0;
        if req.approval_ids.is_empty() {
            return false;
        }
        // Populate any missing ids from the Approval actor (covers reconnects or races).
        if req
            .approval_ids
            .iter()
            .any(|id| !self.pending_approval_reqs.contains_key(id))
            && let Ok(Some(approval)) = ActorRef::<tools::Approval>::lookup(tools::APPROVAL_ACTOR)
            && let Ok(pending) = approval.ask(tools::PendingApprovals).await
        {
            for p in pending {
                self.pending_approval_reqs.entry(p.id).or_insert(p);
            }
        }
        let matched: Vec<ApprovalRequested> = req
            .approval_ids
            .iter()
            .filter_map(|id| self.pending_approval_reqs.get(id).cloned())
            .collect();
        if matched.is_empty() {
            return false;
        }

        let settings = crate::approval_explain::current_settings().await;
        if !req.force && settings.explain_mode == tools::ApprovalExplainMode::Off {
            return false;
        }

        match req.mode {
            crate::ExplainRequestMode::Each => {
                for item in matched {
                    self.spawn_single_explain(item, settings.clone(), req.force)
                        .await;
                }
                true
            }
            crate::ExplainRequestMode::Group => {
                let first = &matched[0];
                let group_id = req
                    .group_id
                    .unwrap_or_else(|| format!("group:{}:{}", first.session, first.id.0));
                let ctx = self
                    .explain_context(first.session, first.root_session)
                    .await;
                let target = self.explain_target(first.session, first.root_session).await;
                let rt = self.rt.clone();
                let tracker = self.explain_tracker.clone();
                let force = req.force;
                tokio::spawn(async move {
                    crate::approval_explain::execute_group_explain(
                        group_id,
                        matched,
                        ctx,
                        settings,
                        force,
                        tracker,
                        move |system, user, budget, max_tokens, cancel| async move {
                            let actor = target?;
                            match actor
                                .ask(crate::approval_explain::ExplainSideCall {
                                    system,
                                    user,
                                    budget,
                                    max_tokens,
                                    cancel,
                                })
                                .await
                            {
                                Ok(reply) => Ok(reply.text),
                                Err(e) => Err(e.to_string()),
                            }
                        },
                        move |ev| {
                            let rt = rt.clone();
                            async move {
                                rt.publish(ev).await;
                            }
                        },
                    )
                    .await;
                });
                true
            }
        }
    }
}

/// `tell` (internal): the tool registry acknowledged [`RegisterActivity`];
/// from here every invocation/job/command is admitted before it runs, so a
/// zero-entry ledger is evidence (47 §4.2 rule 7). Never certified before.
struct ActivityRegistered;

impl Message<ActivityRegistered> for Agents {
    type Reply = ();

    async fn handle(&mut self, _: ActivityRegistered, ctx: &mut Context<Self, Self::Reply>) {
        self.self_ref = Some(ctx.actor_ref().clone());
        self.ledger.certify();
        self.rearm_reminders_for(None).await;
        self.rebuild_peer_waits().await; // 155 §5.4
        // 146 D5: one `open_turns(Here)` for the whole pass.
        let open = self.open_here().await;
        // 179 D8: paused agents' trees were held at construction (from the
        // agent files), before the reminders above re-armed.
        // 109 §4.6 step 10, in this order: no `ResumeTurn` before the reaper.
        let (reaped, reaped_sessions) =
            crate::durability::jobs::reap_jobs_in_boot(&self.store, &open).await;
        if reaped != crate::durability::jobs::ReapReport::default() {
            tracing::info!("109: reaper: {reaped:?}");
        }
        self.rebuild_waits(&open).await;
        // 146 D9: one list, one pass — an ACP child's open turn (it owed a
        // prompt when the engine died) is the respawn's, a native one the
        // resume's.
        #[cfg(not(target_os = "ios"))]
        let (acp_open, native) = self.split_acp_turns(&open).await;
        #[cfg(target_os = "ios")]
        let (acp_open, native) = (Vec::new(), open.clone());
        let (_acp_open, native) = self.unpaused_turns(acp_open, native).await;
        if self.rt.is_paused_all() {
            let owner_native: Vec<_> = native
                .iter()
                .copied()
                .filter(|(session, _, _)| self.rt.is_owner_driven(*session))
                .collect();
            let owner_acp: Vec<_> = _acp_open
                .into_iter()
                .filter(|row| self.rt.is_owner_driven(row.1))
                .collect();
            tracing::info!(
                native_open = native.len(),
                owner_native = owner_native.len(),
                owner_acp = owner_acp.len(),
                "pause_all: engine booted paused; resuming persisted owner-driven open turns and deferring non-owner boot cleanup until resume"
            );
            if !owner_native.is_empty() {
                self.resume_scan(&owner_native).await;
            }
            #[cfg(not(target_os = "ios"))]
            if !owner_acp.is_empty() {
                let resuming = match self.cfg.durability.resume {
                    crate::durability::ResumeMode::Auto => owner_native.len() as u32,
                    _ => 0,
                };
                self.respawn_acp_children(resuming, owner_acp).await;
            }
            self.pause_all_boot_pending = true;
            self.mark_observed_lost().await;
            // Deliver spared child results belonging to persisted owner-driven trees only.
            self.deliver_spared_results(&open).await;
            return;
        }
        // Trees recorded in `pause_all_resume_trees` (un-paused while global pause_all was ON,
        // left over across a crash mid-release) are resumed once by `deliver_pause_all_leftovers`
        // below; exclude them from the normal boot `resume_scan`/`respawn_acp_children` pass so
        // an unpaused boot never resumes them a second time.
        let (_acp_open, native) = if self.pause_all_resume_trees.is_empty() {
            (_acp_open, native)
        } else {
            let mut keep_acp = Vec::with_capacity(_acp_open.len());
            for row in _acp_open {
                if !self.is_in_pause_all_resume_trees(row.1).await {
                    keep_acp.push(row);
                }
            }
            let mut keep_native = Vec::with_capacity(native.len());
            for row in native {
                if !self.is_in_pause_all_resume_trees(row.0).await {
                    keep_native.push(row);
                }
            }
            (keep_acp, keep_native)
        };
        self.resume_scan(&native).await;
        #[cfg(not(target_os = "ios"))]
        {
            let resuming = match self.cfg.durability.resume {
                crate::durability::ResumeMode::Auto => native.len() as u32,
                _ => 0,
            };
            self.respawn_acp_children(resuming, _acp_open).await; // 109 W4 §7.3, 146 D1–D4, D9
        }
        // 141 §7.8: watch-only children of a harness that did not come back.
        self.mark_observed_lost().await;
        // 109 §7.2: the spared child results, after the open turns are queued.
        self.deliver_spared_results(&open).await;
        // Deliver any leftover queued owner inputs / held wakes / deferred tree resumes persisted
        // before a crash mid-release (gate saved unpaused before delivery finished), then remove
        // the files.
        if !self.pause_all_queued.is_empty()
            || !self.pause_all_held_persisted.is_empty()
            || !self.pause_all_held.is_empty()
            || !self.pause_all_resume_trees.is_empty()
            || self.pause_all_leftover_files_exist()
        {
            self.deliver_pause_all_leftovers().await;
        }
        // Quiet children: reconcile idle children whose suppressed final was
        // lost across restart, leaving an open `child_result` wait.
        self.reconcile_suppressed_child_waits(&open, &reaped_sessions)
            .await;
    }
}

impl Agents {
    /// Restore stored reminders after a restart (14 as-built 2026-09-23) —
    /// every row when `session` is `None` — or arm one taken session's
    /// ([`RearmReminders`], 139 Revision 2): rows of sessions that no longer
    /// exist go; rows of sessions owned elsewhere stay unarmed, they fire on
    /// the owner (139 Q3); the rest are re-armed by the jobs actor, which
    /// fires overdue ones at once as `late`. A `tell`: the actor admits them
    /// off its mailbox by asking back into us.
    pub(crate) async fn rearm_reminders_for(&mut self, session: Option<SessionId>) {
        let rows = match self.store.reminders().await {
            Ok(rows) => rows,
            Err(e) => return tracing::error!("stored reminders unreadable: {e:#}"),
        };
        let rows: Vec<_> = rows
            .into_iter()
            .filter(|r| session.is_none_or(|s| s == r.session))
            .collect();
        if rows.is_empty() {
            return;
        }
        let Ok(Some(jobs)) = ActorRef::<Jobs>::lookup(JOBS_ACTOR) else {
            return tracing::error!("jobs actor not running: stored reminders not re-armed");
        };
        for r in rows {
            match self.store.session(r.session).await {
                Ok(Some(row)) if row.here => {}
                Ok(Some(_)) => continue,
                _ => {
                    let _ = self.store.delete_reminder(r.session, &r.id).await;
                    continue;
                }
            }
            // 179 D6: a paused agent's reminders wait for its un-pause
            // (`ResumeTree` re-arms them); the row stays.
            if self.paused_root(r.session).await.is_some() {
                continue;
            }
            self.display_activity.set_reminder(
                r.session,
                r.id.clone(),
                &r.message,
                r.fires_at,
            );
            let rearmed_session = r.session;
            let _ = jobs
                .tell(RearmReminder {
                    session: r.session,
                    id: r.id,
                    message: r.message,
                    set_at: r.set_at,
                    fires_at: r.fires_at,
                    seconds: r.seconds,
                })
                .await;
            self.emit_activity_changed(rearmed_session).await;
        }
    }
}

/// `tell` from `sessionsync::owner::Take::take` once `set_owner` landed:
/// the session's reminders now fire here (139 Revision 2 D4). The old
/// owner's timers go with its demote (`tools::CancelReminders`).
pub struct RearmReminders {
    /// The taken session.
    pub session: SessionId,
}

impl Message<RearmReminders> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: RearmReminders, _: &mut Context<Self, Self::Reply>) {
        self.rearm_reminders_for(Some(m.session)).await;
    }
}

/// `tell` from the shipper for a received `Msg::Harness` (139 Revision 2):
/// the body goes through `inject` like a local one — and on to the next
/// owner if the session moved again meanwhile. The sender's request scope
/// is its ledger's, not ours: delivered unscoped.
#[derive(Debug, serde::Deserialize)]
pub struct HarnessDeliver {
    /// The session.
    pub session: SessionId,
    /// The `from` label (`job j3`, `reminder r1`, `session:<child>`).
    pub kind: String,
    /// The bare body.
    pub text: String,
    /// The body as the model reads it.
    pub wrapped: String,
    /// 171 §9.3 (W-m): `false` = quiet — parked until the session's next turn opens
    /// for any reason, which it joins in arrival order; it never starts one itself.
    /// A running turn takes it at its next round either way.
    #[serde(default = "wake_default")]
    pub wake: bool,
}

fn wake_default() -> bool {
    true
}

/// 171 §9.3: the `kind` prefix that carries `wake: false` through `harness_outbox` and
/// `Msg::Harness` (139), whose rows and frames have no wake field.
pub const QUIET_KIND: &str = "quiet ";

impl Message<HarnessDeliver> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: HarnessDeliver, _: &mut Context<Self, Self::Reply>) {
        let (kind, wake) = match m.kind.strip_prefix(QUIET_KIND) {
            Some(kind) => (kind, false),
            None => (m.kind.as_str(), m.wake),
        };
        self.inject_as(m.session, kind, m.text, m.wrapped, Vec::new(), None, wake)
            .await;
    }
}

#[cfg(test)]
mod harness_deliver_tests {
    use super::HarnessDeliver;

    #[test]
    fn wake_defaults_to_true() {
        let m: HarnessDeliver = serde_json::from_str(
            r#"{"session":"00000000-0000-0000-0000-000000000000","kind":"job j3","text":"t","wrapped":"w"}"#,
        )
        .unwrap();
        assert!(m.wake);
    }
}

impl Agents {
    /// Collect `start` and its ancestors up the parent chain (capped at 64 hops).
    fn display_ancestor_chain(&self, start: SessionId) -> Vec<SessionId> {
        let mut chain = Vec::new();
        let mut seen = HashSet::new();
        let mut cur = start;
        for _ in 0..64 {
            if !seen.insert(cur) {
                break;
            }
            chain.push(cur);
            let next = self
                .sessions
                .get(&cur)
                .and_then(|l| l.parent.as_ref().map(|(p, _)| *p))
                .or_else(|| {
                    self.display_activity
                        .known_parents
                        .get(&cur)
                        .map(|(p, _)| *p)
                })
                .or_else(|| {
                    self.display_activity
                        .observed_active
                        .get(&cur)
                        .map(|(p, _, _)| *p)
                });
            match next {
                Some(p) => cur = p,
                None => break,
            }
        }
        chain
    }

    /// Recompute display activity (`running` | `waiting` | `idle` and `waiting_on`) for `start`
    /// and its ancestors, publishing [`AgentEvent::SessionActivityChanged`] for each session whose
    /// display state changed. Display-only: never modifies wake or quiet-children state.
    pub(crate) async fn emit_activity_changed(&mut self, start: SessionId) {
        self.emit_activity_changed_many([start]).await;
    }

    /// Batch form of [`Self::emit_activity_changed`] for multiple sessions (deduplicates ancestors).
    pub(crate) async fn emit_activity_changed_many(
        &mut self,
        starts: impl IntoIterator<Item = SessionId>,
    ) {
        let mut start_set: HashSet<SessionId> = HashSet::new();
        let mut ordered: Vec<SessionId> = Vec::new();
        let mut seen: HashSet<SessionId> = HashSet::new();
        for s in starts {
            start_set.insert(s);
            for id in self.display_ancestor_chain(s) {
                if seen.insert(id) {
                    ordered.push(id);
                }
            }
        }
        if ordered.is_empty() {
            return;
        }
        let empty_details = HashMap::new();
        let empty_rows = HashMap::new();
        let empty_names = HashMap::new();
        let mut computed = self.view().compute_display_activity(
            &ordered,
            &empty_details,
            &empty_rows,
            &empty_names,
        );
        for sid in ordered {
            let (activity, waiting_on) = computed
                .remove(&sid)
                .unwrap_or((crate::SessionActivityState::Idle, Vec::new()));
            let next = (activity, waiting_on);
            if let Some(prev) = self.display_activity.last_emitted.get(&sid)
                && *prev == next
            {
                continue;
            }
            let first_time = !self.display_activity.last_emitted.contains_key(&sid);
            self.display_activity
                .last_emitted
                .insert(sid, next.clone());
            // Avoid emitting idle->idle noise for an untouched ancestor on first observation.
            if first_time
                && !start_set.contains(&sid)
                && next.0 == crate::SessionActivityState::Idle
                && next.1.is_empty()
            {
                continue;
            }
            self.rt
                .publish(AgentEvent::SessionActivityChanged {
                    session: sid,
                    activity: next.0,
                    waiting_on: next.1,
                })
                .await;
        }
    }

    async fn handle_reminder_event(&mut self, m: ReminderEvent) {
        let cancelled_session = match &m {
            ReminderEvent::Cancelled { session, .. } => Some(*session),
            _ => None,
        };
        let display_session = match &m {
            ReminderEvent::Set {
                session,
                id,
                message,
                fires_at,
                ..
            } => {
                self.display_activity
                    .set_reminder(*session, id.clone(), message, *fires_at);
                Some(*session)
            }
            ReminderEvent::Cancelled { session, id } | ReminderEvent::Fired { session, id } => {
                self.display_activity.remove_reminder(*session, id);
                Some(*session)
            }
        };
        let r = match m {
            ReminderEvent::Set {
                session,
                id,
                message,
                set_at,
                fires_at,
                seconds,
            } => {
                self.store_for(session)
                    .insert_reminder(&store::ReminderRow {
                        id,
                        session,
                        message,
                        set_at,
                        fires_at,
                        seconds,
                    })
                    .await
            }
            ReminderEvent::Cancelled { session, id } => {
                self.store_for(session).delete_reminder(session, &id).await
            }
            // The fired row is already deleted with its `Settle::Reminder`.
            ReminderEvent::Fired { .. } => Ok(()),
        };
        if let Err(e) = r {
            tracing::warn!("reminder row not written: {e:#}");
        }
        if let Some(session) = cancelled_session {
            self.recheck_suppressed_for(session).await;
        }
        if let Some(session) = display_session {
            self.emit_activity_changed(session).await;
        }
    }
}

/// Store mirror of the jobs actor's reminder state (14 as-built): rows are
/// inserted when set and deleted when cancelled; a fired one is deleted by
/// its `Settle::Reminder`.
impl Message<ReminderEvent> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: ReminderEvent, _: &mut Context<Self, Self::Reply>) {
        self.handle_reminder_event(m).await;
    }
}

impl Agents {
    /// Make `session`'s ancestry known to the ledger from its stored row when
    /// no actor has registered it (an RPC job start on a session with no
    /// actor, work adopted at registration). The store never asks back into
    /// this actor. A row that cannot be read leaves the owner unresolved,
    /// which blocks every decision until the work settles: fail closed, not
    /// a wildcard by design.
    async fn place(&mut self, session: SessionId) {
        if self.ledger.knows(session) {
            return;
        }
        match self.store_for(session).session(session).await {
            Ok(Some(row)) => self.ledger.register(session, row.parent, true),
            // 171 HANDOFF-Z-1: an owner with no row (a note cell kernel's UUIDv5 session)
            // is its own root; left unresolved it would block every session's activity.
            Ok(None) => self.ledger.register(session, None, false),
            Err(e) => tracing::error!(session = %session, "activity owner lookup: {e:#}"),
        }
    }
}

/// Activity admission (47 §4.1): the entry is recorded, then the reply.
/// Awaits only the store for an owner no actor registered (never a tools
/// actor, so no deadlock with the registry's barrier).
impl Message<Admit> for Agents {
    type Reply = Admission;

    async fn handle(&mut self, Admit(op): Admit, _: &mut Context<Self, Self::Reply>) -> Admission {
        self.place(op.owner).await;
        self.ledger.admit_op(&op);
        // Bind the work to the owner's active request scope before it runs (50 §6.3).
        self.network_operation_admitted(&op).await;
        if self.display_activity.admit_op(&op) {
            self.emit_activity_changed(op.owner).await;
        }
        Admission::Admitted
    }
}

/// L1 (171 §12.1 inv. 3): the reserved `start` name prefix of a user-cell kernel job.
pub const CELL_JOB_PREFIX: &str = "cell:";

/// Per session, the job ids whose `JobEvent::Started` carried a [`CELL_JOB_PREFIX`] name:
/// user-cell kernels, whose end or silence is never model input (`<job_result>`,
/// `<job_idle>`) — the cells actor delivers `<cell_result>` instead.
#[derive(Default)]
pub(crate) struct CellJobs(parking_lot::Mutex<HashMap<SessionId, HashSet<JobId>>>);

impl CellJobs {
    /// Remember a cell job announced by `ev`.
    pub(crate) fn observe(&self, ev: &JobEvent) {
        if let JobEvent::Started {
            session,
            id,
            name: Some(name),
            ..
        } = ev
            && name.starts_with(CELL_JOB_PREFIX)
        {
            self.0
                .lock()
                .entry(*session)
                .or_default()
                .insert(id.clone());
        }
    }

    /// Whether `id` of `session` is a cell job (still running).
    fn is_cell(&self, session: SessionId, id: &JobId) -> bool {
        self.0
            .lock()
            .get(&session)
            .is_some_and(|ids| ids.contains(id))
    }

    /// [`Self::is_cell`] for a job that ended; forgets it.
    fn finished(&self, session: SessionId, id: &JobId) -> bool {
        let mut map = self.0.lock();
        let Some(ids) = map.get_mut(&session) else {
            return false;
        };
        let hit = ids.remove(id);
        if ids.is_empty() {
            map.remove(&session);
        }
        hit
    }
}

/// Edge-only job/PTY transition forwarded from [`CellJobWatch`] to [`Agents`], keeping the
/// supervisor off the high-frequency `JobEvent::Output`/`Screen` stream.
enum JobActivityEdge {
    Started {
        session: SessionId,
        id: String,
        label: String,
        on_pty: bool,
    },
    Finished {
        session: SessionId,
        id: String,
    },
}

impl Message<JobActivityEdge> for Agents {
    type Reply = ();

    async fn handle(&mut self, ev: JobActivityEdge, _: &mut Context<Self, Self::Reply>) {
        match ev {
            JobActivityEdge::Started {
                session,
                id,
                label,
                on_pty,
            } => {
                self.display_activity
                    .job_started(session, id, &label, on_pty);
                self.emit_activity_changed(session).await;
            }
            JobActivityEdge::Finished { session, id } => {
                self.display_activity.job_finished(session, &id);
                self.emit_activity_changed(session).await;
            }
        }
    }
}

impl Message<crate::SetSessionSchedules> for Agents {
    type Reply = ();

    async fn handle(
        &mut self,
        m: crate::SetSessionSchedules,
        _: &mut Context<Self, Self::Reply>,
    ) {
        self.display_activity.set_schedules(m.session, m.schedules);
        self.emit_activity_changed(m.session).await;
    }
}

/// The bus subscriber that feeds [`CellJobs`], so the supervisor itself stays off the
/// busy `JobEvent` stream (finished jobs reach it through `Settle`), while forwarding
/// low-frequency non-cell `Started`/`Finished` edges for display activity updates.
#[derive(kameo::Actor)]
struct CellJobWatch {
    cell_jobs: Arc<CellJobs>,
    agents: kameo::actor::WeakActorRef<Agents>,
}

impl Message<JobEvent> for CellJobWatch {
    type Reply = ();

    async fn handle(&mut self, ev: JobEvent, _: &mut Context<Self, Self::Reply>) {
        self.cell_jobs.observe(&ev);
        let edge = match &ev {
            JobEvent::Started {
                session,
                id,
                command,
                name,
                pty,
                ..
            } if !name.as_deref().is_some_and(|n| n.starts_with(CELL_JOB_PREFIX)) => {
                let label = name
                    .as_deref()
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or(command)
                    .to_owned();
                Some(JobActivityEdge::Started {
                    session: *session,
                    id: id.0.clone(),
                    label,
                    on_pty: *pty,
                })
            }
            JobEvent::Finished { session, id, .. } if !self.cell_jobs.is_cell(*session, id) => {
                Some(JobActivityEdge::Finished {
                    session: *session,
                    id: id.0.clone(),
                })
            }
            _ => None,
        };
        if let Some(edge) = edge
            && let Some(agents) = self.agents.upgrade()
        {
            let _ = agents.tell(edge).await;
        }
    }
}

impl Agents {
    /// Settlement (47 §4.1). A finished job's result (14 §3) becomes a
    /// `<job_result>` harness input here — the *only* model-delivery path; the
    /// public `JobEvent::Finished` stays for UIs. The owner's input ticket is
    /// admitted inside `inject` before the operation is retired, so execution
    /// turns into a pending delivery with no gap; an idle session starts a new
    /// turn, a running one queues it, and a session with no live actor is
    /// resumed by `route`. `Unknown` keeps the entry and surfaces the failure;
    /// only a later `Finished` for the same id (the owner reconciling) clears it.
    async fn settle(&mut self, m: Settle) {
        match m {
            Settle::Finished { op } => self.ledger.retire_op(op),
            Settle::FinishedWithResult { op, result } => {
                // L1 (171 inv. 3): a user-cell kernel ending is the cells actor's
                // `<cell_result>`, never a `<job_result>`.
                let cell = matches!(&result, JobEvent::Finished { session, id, .. }
                    if self.cell_jobs.finished(*session, id));
                if !cell
                    && let JobEvent::Finished {
                        session,
                        id,
                        command,
                        exit,
                        secs,
                        output,
                        inline: false,
                        kind,
                        files,
                        structured,
                        ..
                    } = result
                {
                    let combined = match structured {
                        Some(val) => {
                            let json = val.to_string();
                            if output.trim().is_empty() {
                                json
                            } else if output.contains(&json) {
                                output
                            } else {
                                format!("{output}\n{json}")
                            }
                        }
                        None => output,
                    };
                    // Same cap and dir as tool results in the loop (07 §6).
                    let text = spill::cap(
                        session,
                        &format!("job-{id}"),
                        &combined,
                        self.cfg.max_tool_output_chars,
                        &self.rt.data_dir.join("spill"),
                    );
                    let wrapped = job_result(
                        &id,
                        &command,
                        &exit,
                        secs,
                        &text,
                        kind,
                        chrono::Local::now(),
                    );
                    // A job an exported task's turn started reports to that
                    // task's scope, never to a private turn (50 §6.3).
                    let scope = self.network_operation_scope(op);
                    self.inject_with_files(
                        session,
                        &format!("job {id}"),
                        text,
                        wrapped,
                        files,
                        scope,
                    )
                    .await;
                }
                // An inline result was the `shell` tool's own reply (14 §3);
                // injecting it too would hand the model the same output twice.
                self.ledger.retire_op(op);
            }
            Settle::Reminder {
                op,
                id,
                message,
                set_at,
                seconds,
                late,
            } => {
                // The owner is the ledger's, as `notice`: a reminder for a
                // retired op (its session closed) is owed to nobody.
                if let Some(session) = self.ledger.op_owner(op) {
                    self.display_activity.remove_reminder(session, &id);
                    let wrapped = reminder(
                        &id,
                        seconds,
                        &tools::reminder::local_rfc3339(set_at),
                        late,
                        &message,
                        chrono::Local::now(),
                    );
                    let scope = self.network_operation_scope(op);
                    self.inject(session, &format!("reminder {id}"), message, wrapped, scope)
                        .await;
                    if let Err(e) = self.store_for(session).delete_reminder(session, &id).await {
                        tracing::warn!(session = %session, "reminder {id} row not deleted: {e:#}");
                    }
                } else {
                    tracing::info!(%op, "reminder {id} for a retired op dropped");
                }
                self.ledger.retire_op(op);
            }
            Settle::Unknown { op, owner, failure } => {
                tracing::warn!(%op, %owner, "activity outcome unknown: {failure}");
                self.place(owner).await;
                self.ledger.unknown_op(op, owner, failure.clone());
                self.error(owner, format!("background work outcome unknown: {failure}"))
                    .await;
            }
        }
    }
}

impl Agents {
    async fn handle_settle(&mut self, m: Settle) {
        let (op, owner, unknown) = match &m {
            Settle::Finished { op }
            | Settle::FinishedWithResult { op, .. }
            | Settle::Reminder { op, .. } => (*op, None, None),
            Settle::Unknown { op, owner, failure } => (*op, Some(*owner), Some(failure.clone())),
        };
        let owner = owner.or_else(|| self.ledger.op_owner(op));
        self.settle(m).await;
        self.network_operation_settled(op, unknown.as_deref()).await;
        let display_owner = self.display_activity.retire_op(op).or(owner);
        if let Some(s) = owner {
            self.idle_check(s).await;
            self.recheck_suppressed_for(s).await;
        }
        if let Some(s) = display_owner {
            self.emit_activity_changed(s).await;
        }
    }
}

impl Message<Settle> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: Settle, _: &mut Context<Self, Self::Reply>) {
        self.handle_settle(m).await;
    }
}

impl Message<FlushSuppressedIdle> for Agents {
    type Reply = ();

    async fn handle(&mut self, _: FlushSuppressedIdle, _: &mut Context<Self, Self::Reply>) {
        self.flush_suppressed_idle_at(tokio::time::Instant::now())
            .await;
    }
}

impl Agents {
    /// A quiet PTY job or watched terminal wakes its session (61 §1.8): the
    /// same wrap-cap-inject path as a result. Agent PTY jobs check that the
    /// owning `Operation` is still admitted; owner/watched terminal notices
    /// carry no blocking `Activity` operation guard and deliver directly to
    /// the attached session.
    async fn notice(&mut self, m: Notice) {
        match m {
            Notice::JobIdle {
                op,
                event:
                    JobEvent::Idle {
                        session,
                        id,
                        command,
                        name,
                        quiet_secs,
                        secs,
                        nudge,
                        user_typed_secs,
                        output,
                        why,
                    },
            } => {
                if self.ledger.op_owner(op).is_none() {
                    tracing::info!(%op, "idle notice for a settled job dropped");
                    return;
                }
                // L1 (171 inv. 3): a user-cell kernel waiting on its user is no `<job_idle>`.
                if name
                    .as_deref()
                    .is_some_and(|n| n.starts_with(CELL_JOB_PREFIX))
                    || self.cell_jobs.is_cell(session, &id)
                {
                    return;
                }
                let text = spill::cap(
                    session,
                    &format!("job-{id}-idle"),
                    &output,
                    self.cfg.max_tool_output_chars,
                    &self.rt.data_dir.join("spill"),
                );
                let wrapped = job_idle(
                    &id,
                    &command,
                    name.as_deref(),
                    quiet_secs,
                    secs,
                    nudge,
                    user_typed_secs,
                    &why,
                    &text,
                    chrono::Local::now(),
                );
                let scope = self.network_operation_scope(op);
                self.inject(session, &format!("job {id}"), text, wrapped, scope)
                    .await;
            }
            Notice::TerminalIdle {
                session,
                event:
                    JobEvent::Idle {
                        id,
                        command,
                        name,
                        quiet_secs,
                        secs,
                        nudge,
                        user_typed_secs,
                        output,
                        why,
                        ..
                    },
            } => {
                if self.closing.contains(&session)
                    || (!self.sessions.contains_key(&session)
                        && !matches!(self.store.session(session).await, Ok(Some(_))))
                {
                    tracing::info!(%session, %id, "terminal idle wake for unknown or deleted session dropped");
                    return;
                }
                if name
                    .as_deref()
                    .is_some_and(|n| n.starts_with(CELL_JOB_PREFIX))
                    || self.cell_jobs.is_cell(session, &id)
                {
                    return;
                }
                let output = tools::secrets::redact(&self.redact(&output)).into_owned();
                let command = tools::secrets::redact(&self.redact(&command)).into_owned();
                let name = name.map(|n| tools::secrets::redact(&self.redact(&n)).into_owned());
                let text = spill::cap(
                    session,
                    &format!("job-{id}-idle"),
                    &output,
                    self.cfg.max_tool_output_chars,
                    &self.rt.data_dir.join("spill"),
                );
                let wrapped = job_idle(
                    &id,
                    &command,
                    name.as_deref(),
                    quiet_secs,
                    secs,
                    nudge,
                    user_typed_secs,
                    &why,
                    &text,
                    chrono::Local::now(),
                );
                self.inject(session, &format!("job {id}"), text, wrapped, None)
                    .await;
            }
            Notice::TerminalResult {
                session,
                event:
                    JobEvent::Finished {
                        id,
                        command,
                        exit,
                        secs,
                        output,
                        inline: false,
                        kind,
                        ..
                    },
            } => {
                if self.closing.contains(&session)
                    || (!self.sessions.contains_key(&session)
                        && !matches!(self.store.session(session).await, Ok(Some(_))))
                {
                    tracing::info!(%session, %id, "terminal result wake for unknown or deleted session dropped");
                    return;
                }
                let output = tools::secrets::redact(&self.redact(&output)).into_owned();
                let command = tools::secrets::redact(&self.redact(&command)).into_owned();
                let text = spill::cap(
                    session,
                    &format!("job-{id}"),
                    &output,
                    self.cfg.max_tool_output_chars,
                    &self.rt.data_dir.join("spill"),
                );
                let wrapped = job_result(
                    &id,
                    &command,
                    &exit,
                    secs,
                    &text,
                    kind,
                    chrono::Local::now(),
                );
                self.inject(session, &format!("job {id}"), text, wrapped, None)
                    .await;
            }
            _ => {}
        }
    }
}

impl Message<Notice> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: Notice, _: &mut Context<Self, Self::Reply>) {
        self.notice(m).await;
    }
}

impl Agents {
    /// The network module settles exported tasks only from an idle session
    /// with no ledger activity, never from `TurnFinished` alone (50 §6.3).
    async fn idle_check(&mut self, session: SessionId) {
        if self.ledger.activity(session).is_none() {
            self.network_session_idle(session).await;
        }
    }
}

impl Message<TurnEntered> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: TurnEntered, _: &mut Context<Self, Self::Reply>) {
        // Do not clear `pending_final` here: ACP continuation turns
        // (`HARNESS_CONTINUED`) emit `TurnEntered(Some)` then return early
        // without delivering. While a turn is running `ledger.is_idle` is
        // false, so settle/backstop cannot fire; `pending_final` is cleared
        // only when a new-task input is consumed (`InputConsumed`) or when a
        // turn delivers/re-suppresses in `hand_off`.
        self.ledger.entered(m);
    }
}

impl Message<InputConsumed> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: InputConsumed, _: &mut Context<Self, Self::Reply>) {
        if let Some(d) = self.child_delivery.get_mut(&m.session) {
            d.on_input_consumed(m.id);
        }
        self.ledger.consumed(m);
        // A scope's input opened / joined this turn: the turn is the scope's (50 §6.3).
        self.network_input_consumed(&m).await;
    }
}

impl Message<InputDropped> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: InputDropped, _: &mut Context<Self, Self::Reply>) {
        if let Some(d) = self.child_delivery.get_mut(&m.session) {
            d.clear_new_task_ticket(m.ticket.id);
        }
        self.ledger.release(m.session, m.ticket);
        self.network_input_dropped(m.ticket).await;
        self.idle_check(m.session).await;
        self.recheck_suppressed_for(m.session).await;
    }
}

impl Message<TurnReturned> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: TurnReturned, _: &mut Context<Self, Self::Reply>) {
        let session = m.session;
        self.ledger.returned(m);
        self.idle_check(session).await;
        self.recheck_suppressed_for(session).await;
    }
}

impl Message<SessionUnknown> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: SessionUnknown, _: &mut Context<Self, Self::Reply>) {
        tracing::warn!(session = %m.session, "session activity unknown: {}", m.failure);
        let session = m.session;
        let message = format!(
            "work under this session cannot be proven stopped: {}",
            m.failure
        );
        self.ledger.session_unknown(m);
        self.error(session, message).await;
    }
}

/// The one decision (47 §4.3), entirely synchronous: supervisor-owned
/// evidence (approvals, peer waiters, event-projected running descendants)
/// plus the ledger, then the commit inside `Ledger::decide`. Never queries
/// an actor or the store.
impl Message<DecideYield> for Agents {
    type Reply = YieldDecision;

    async fn handle(
        &mut self,
        m: DecideYield,
        _: &mut Context<Self, Self::Reply>,
    ) -> YieldDecision {
        let blocked = self.ledger.subtree(m.session).into_iter().any(|d| {
            self.approvals.contains_key(&d)
                || self.waits.values().any(|w| w.session == d)
                || (d != m.session && self.running.contains(&d))
        });
        self.ledger.decide(&m, blocked)
    }
}

impl Message<GetTodos> for Agents {
    type Reply = Result<crate::todo::TodoSnapshot, String>;

    async fn handle(&mut self, m: GetTodos, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.store_for(m.session)
            .todos(m.session)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

/// The `<job_result>` wrapper (14 §1.2): `command` cut to 120 chars and
/// attribute-escaped; `exit` is the code, `timeout` or `killed`; `secs` the
/// job's wall time; `at` the local delivery clock (74 §4). PTY jobs
/// (22 §2.2) carry ` pty="true"` and `text` is the final screen. A promoted
/// tool call (145 §0.4) names `tool="…"` instead of `command=`.
pub(crate) fn job_result(
    id: &JobId,
    command: &str,
    exit: &JobExit,
    secs: u64,
    text: &str,
    kind: JobKind,
    now: chrono::DateTime<chrono::Local>,
) -> String {
    let cmd: String = command.chars().take(120).collect();
    let exit = match exit {
        JobExit::Exited(code) => code.to_string(),
        JobExit::Timeout => "timeout".into(),
        JobExit::Killed => "killed".into(),
        JobExit::Lost => "lost".into(),
    };
    let (what, pty) = match kind {
        JobKind::Shell => ("command", ""),
        JobKind::Pty => ("command", " pty=\"true\""),
        JobKind::Promoted => ("tool", ""),
    };
    format!(
        "<job_result id=\"{id}\" {what}=\"{}\" exit=\"{exit}\" secs=\"{secs}\"{pty} at=\"{}\">\n{text}\n</job_result>",
        attr(&cmd),
        clock::hhmm(now)
    )
}

/// The `<job_idle>` wrapper (61 §2.2): `command` cut and escaped as
/// [`job_result`]; `name` and `user_typed` only when present; `why` (155
/// §6.5) only when non-empty; `at` the local clock (74 §4); `text` is the
/// screen with its `cursor:` line.
#[allow(clippy::too_many_arguments)]
pub(crate) fn job_idle(
    id: &JobId,
    command: &str,
    name: Option<&str>,
    quiet: u64,
    secs: u64,
    nudge: u32,
    user_typed: Option<u64>,
    why: &str,
    text: &str,
    now: chrono::DateTime<chrono::Local>,
) -> String {
    let cmd: String = command.chars().take(120).collect();
    let name = name.map_or_else(String::new, |n| format!(" name=\"{}\"", attr(n)));
    let typed = user_typed.map_or_else(String::new, |t| format!(" user_typed=\"{t}\""));
    let why = if why.is_empty() {
        String::new()
    } else {
        format!(" why=\"{}\"", attr(why))
    };
    format!(
        "<job_idle id=\"{id}\" command=\"{}\"{name} quiet=\"{quiet}\" secs=\"{secs}\" nudge=\"{nudge}\"{why}{typed} at=\"{}\">\n{text}\n</job_idle>",
        attr(&cmd),
        clock::hhmm(now)
    )
}

/// The `<child_stalled>` wrapper (155 §4.1): the parent's wake for a child
/// whose activity monitor fired; `last` only when non-empty; `body` is the
/// one sentence of guidance.
pub(crate) fn child_stalled(
    name: &str,
    session: SessionId,
    phase: crate::activity::StallPhase,
    quiet_secs: u64,
    last: &str,
    body: &str,
    now: chrono::DateTime<chrono::Local>,
) -> String {
    let last = if last.is_empty() {
        String::new()
    } else {
        format!(" last=\"{}\"", attr(last))
    };
    format!(
        "<child_stalled child=\"{}\" session=\"{session}\" phase=\"{}\" quiet_secs=\"{quiet_secs}\"{last} at=\"{}\">\n{body}\n</child_stalled>",
        attr(name),
        phase.as_str(),
        clock::hhmm(now)
    )
}

/// The `<peer_state>` wrapper (155 §5.3): a `wait_peer` settled — the word
/// it reached (or `not_running` / `timeout`) and the one-line reason.
pub(crate) fn peer_state(
    name: &str,
    session: SessionId,
    state: crate::activity::PeerStateWord,
    since_secs: u64,
    body: &str,
    now: chrono::DateTime<chrono::Local>,
) -> String {
    format!(
        "<peer_state child=\"{}\" session=\"{session}\" state=\"{}\" since_secs=\"{since_secs}\" at=\"{}\">\n{body}\n</peer_state>",
        attr(name),
        state.as_str(),
        clock::hhmm(now)
    )
}

/// The `<reminder>` wrapper (14 as-built 2026-09-23): `after` is the
/// requested delay in seconds, `set_at` RFC 3339 local, `late` true when it
/// was re-armed past due after a restart, `at` the local clock when it fired
/// (74 §4); `text` is the model's message.
pub(crate) fn reminder(
    id: &str,
    after: u64,
    set_at: &str,
    late: bool,
    text: &str,
    now: chrono::DateTime<chrono::Local>,
) -> String {
    format!(
        "<reminder id=\"{}\" after=\"{after}\" set_at=\"{}\" late=\"{late}\" at=\"{}\">\n{text}\n</reminder>",
        attr(id),
        attr(set_at),
        clock::hhmm(now)
    )
}

/// XML attribute escape.
fn attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// 178 W6: the line that leads a child result whose turn did not end well —
/// an `error` (with the turn's last error, first line, ≤ 200 chars), a
/// `cancelled` (the runtime cap has its own prefix) or no reply at all.
/// `None` for an ordinary result.
fn failure_prefix(stop_reason: &str, error: Option<&str>, text: &str) -> Option<String> {
    match stop_reason {
        "error" => {
            let why: String = error
                .and_then(|e| e.lines().find(|l| !l.trim().is_empty()))
                .unwrap_or("unknown error")
                .trim()
                .chars()
                .take(200)
                .collect();
            Some(format!("[child turn ended: error — {why}]"))
        }
        "cancelled" => Some("[child turn cancelled]".into()),
        _ if text.trim().is_empty() => Some("[child turn ended with no reply]".into()),
        _ => None,
    }
}

impl Message<SendInput> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(&mut self, m: SendInput, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.human_input_with_origin(
            m.session,
            m.id,
            m.text,
            m.files,
            m.channel,
            m.delivery,
            InputOrigin::External,
            m.origin,
        )
        .await
    }
}

impl Message<OwnerSendInput> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(
        &mut self,
        OwnerSendInput(m): OwnerSendInput,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.human_input_with_origin(
            m.session,
            m.id,
            m.text,
            m.files,
            m.channel,
            m.delivery,
            InputOrigin::Owner,
            m.origin,
        )
        .await
    }
}

impl Message<crate::LateAnswer> for Agents {
    type Reply = Result<(), String>;

    /// 132 D6: the journal's `questions` row names the session and carries the
    /// `AskRequested` payload; the answers become one user message on that
    /// session, routed like a chat prompt. An unknown or payload-less row is a no-op.
    async fn handle(
        &mut self,
        m: crate::LateAnswer,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let row = self
            .store
            .question_get(&m.id.0.to_string())
            .await
            .map_err(|e| format!("store: {e:#}"))?;
        let Some(row) = row else { return Ok(()) };
        let Ok(asked) = serde_json::from_value::<tools::AskRequested>(row.payload) else {
            return Ok(());
        };
        let text = tools::late_answer_text(&asked.questions, &m.answers);
        if text.is_empty() {
            return Ok(());
        }
        self.human_input_with_origin(
            Some(row.session),
            None,
            text,
            Vec::new(),
            None,
            Delivery::default(),
            InputOrigin::Owner,
            Some(crate::InputOrigin::User),
        )
        .await
        .map(|_| ())
    }
}

impl Agents {
    async fn handle_use_skill(
        &mut self,
        m: UseSkill,
        origin: InputOrigin,
    ) -> Result<SessionId, String> {
        // Routed, never a waiter's answer: a skill body is not a reply. The
        // id makes the queue/inject lifecycle visible to UIs (they did not type it).
        // The user asked for it: a fresh request (47 §4.5).
        let sid = m.session.unwrap_or_default();
        self.check_session_project_active(sid).await?;
        let (args, announced_terminals) = self.prepare_attached_terminals(sid, &m.args);
        let text = skills::use_text(&self.skills_dir(), &m.names, &args)?;
        // A routing failure is an `AgentEvent::Error` on `sid`, as before.
        if self
            .input(
                sid,
                Some(InputId::new()),
                text,
                m.files,
                None,
                origin,
                Delivery::Steer,
                Some(crate::InputOrigin::User),
            )
            .await
            .is_ok()
            && !announced_terminals.is_empty()
        {
            self.commit_announced_terminals(sid, &announced_terminals);
        }
        Ok(sid)
    }
}

impl Message<UseSkill> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(&mut self, m: UseSkill, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.handle_use_skill(m, InputOrigin::External).await
    }
}

impl Message<OwnerUseSkill> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(
        &mut self,
        OwnerUseSkill(m): OwnerUseSkill,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.handle_use_skill(m, InputOrigin::Owner).await
    }
}

/// Record that `terminal` was attached to `session` (e.g. via `terminal_watch`)
/// so the session's next owner user message announces it if not already present.
pub struct RecordAttachedTerminal {
    /// Session watching the terminal.
    pub session: SessionId,
    /// Terminal metadata for `[attached terminal …]` formatting.
    pub terminal: crate::attach::AttachedTerminal,
}

/// Forget a closed terminal from every session's attached-terminal tracking.
pub struct ForgetAttachedTerminal {
    /// Terminal id (`<id>` or `<engine>:<id>`).
    pub id: String,
}

#[derive(Clone, Debug)]
struct TrackedTerminal {
    terminal: crate::attach::AttachedTerminal,
    announced: bool,
}

impl Message<RecordAttachedTerminal> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: RecordAttachedTerminal, _: &mut Context<Self, Self::Reply>) {
        self.record_attached_terminal(m.session, m.terminal);
    }
}

impl Message<ForgetAttachedTerminal> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: ForgetAttachedTerminal, _: &mut Context<Self, Self::Reply>) {
        self.forget_attached_terminal(&m.id);
    }
}

impl Message<Steer> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: Steer, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.human_input_with_origin(
            Some(m.session),
            Some(m.id),
            m.text,
            m.files,
            m.channel,
            m.delivery,
            InputOrigin::External,
            m.origin,
        )
        .await
        .map(|_| ())
    }
}

impl Message<OwnerSteer> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        OwnerSteer(m): OwnerSteer,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.human_input_with_origin(
            Some(m.session),
            Some(m.id),
            m.text,
            m.files,
            m.channel,
            m.delivery,
            InputOrigin::Owner,
            m.origin,
        )
        .await
        .map(|_| ())
    }
}

impl Message<Withdraw> for Agents {
    type Reply = Result<String, String>;

    async fn handle(&mut self, m: Withdraw, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.withdraw_input(m.session, m.id).await
    }
}

impl Agents {
    /// [`Withdraw`]: pull one queued (or held) input back out; its text.
    async fn withdraw_input(&mut self, session: SessionId, id: InputId) -> Result<String, String> {
        let Some(actor) = self.live(session) else {
            return Err("not queued".into());
        };
        // `SendError::HandlerError` displays as the inner `String`.
        let r = match actor {
            LiveActor::Native(a) => a.ask(WithdrawInput(id)).await.map_err(|e| e.to_string()),
            #[cfg(not(target_os = "ios"))]
            LiveActor::Acp(a) => a.ask(WithdrawInput(id)).await.map_err(|e| e.to_string()),
        };
        if r.is_ok() {
            // The queued input left the loop with its ticket: nothing is owed.
            let removed = self.ledger.withdrawn(session, id);
            if let Some(d) = self.child_delivery.get_mut(&session) {
                for ticket_id in removed {
                    d.clear_new_task_ticket(ticket_id);
                }
            }
            self.recheck_suppressed_for(session).await;
        }
        r
    }

    /// The ids of `session`'s held inputs ([`Cancel::hold_queue`]), in queue order.
    async fn held_ids(&self, session: SessionId) -> Vec<InputId> {
        let listed = match self.live(session) {
            Some(LiveActor::Native(a)) => a.ask(QueuedInputs).await.unwrap_or_default(),
            #[cfg(not(target_os = "ios"))]
            Some(LiveActor::Acp(a)) => a.ask(QueuedInputs).await.unwrap_or_default(),
            None => Vec::new(),
        };
        listed.into_iter().filter(|q| q.held).map(|q| q.id).collect()
    }
}

impl Message<QueueReleaseHeld> for Agents {
    type Reply = Vec<InputId>;

    async fn handle(
        &mut self,
        m: QueueReleaseHeld,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self.live(m.session) {
            Some(LiveActor::Native(a)) => {
                a.ask(ReleaseHeld { ids: m.ids }).await.unwrap_or_default()
            }
            #[cfg(not(target_os = "ios"))]
            Some(LiveActor::Acp(a)) => a.ask(ReleaseHeld { ids: m.ids }).await.unwrap_or_default(),
            None => Vec::new(),
        }
    }
}

impl Message<QueueDiscardHeld> for Agents {
    type Reply = Vec<InputId>;

    /// Drops the held inputs through [`Self::withdraw_input`], so each leaves exactly as a
    /// withdrawn one does (`InputWithdrawn`, ticket cleared); an id that is not held is never
    /// touched, so this cannot drop a queued input that would still run.
    async fn handle(
        &mut self,
        m: QueueDiscardHeld,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let held = self.held_ids(m.session).await;
        let mut dropped = Vec::new();
        for id in held {
            if m.ids.as_ref().is_some_and(|ids| !ids.contains(&id)) {
                continue;
            }
            if self.withdraw_input(m.session, id).await.is_ok() {
                dropped.push(id);
            }
        }
        dropped
    }
}

impl Message<SetTalk> for Agents {
    type Reply = ();

    /// 145 §0.3–0.4. `open: true` and `live: None` release what was parked;
    /// `open: false` with items held for coalescing re-arms the cap. The
    /// registry learns the session's promotion delay (`None` switches
    /// promotion off).
    async fn handle(&mut self, m: SetTalk, ctx: &mut Context<Self, Self::Reply>) {
        let sid = m.session;
        let after = match m.live {
            Some(live) => {
                let me = ctx.actor_ref().clone();
                let t = self.talk.entry(sid).or_insert_with(|| Talk {
                    live,
                    parked: Vec::new(),
                    timer: None,
                    epoch: 0,
                    me,
                });
                let was_open = t.live.open;
                t.live = live;
                if live.open {
                    self.release_parked(sid).await;
                } else if was_open && !t.parked.is_empty() {
                    t.arm(sid, TALK_PARK_CAP_MS);
                }
                live.promote_after_ms.map(Duration::from_millis)
            }
            None => {
                if let Some(mut t) = self.talk.remove(&sid) {
                    let parked = t.take();
                    self.route_parked(sid, parked).await;
                }
                None
            }
        };
        // No "What's next?" suggestions on spoken turns while the talk lasts.
        let talking = self.talk.contains_key(&sid);
        if let Some(Ok(native)) = self.live(sid).map(LiveActor::native) {
            let _ = native.tell(SetTalking(talking)).await;
        }
        if let Ok(Some(reg)) = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR) {
            let _ = reg
                .tell(SetPromoteAfter {
                    session: sid,
                    after,
                })
                .await;
        }
    }
}

impl Message<ReleaseParked> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: ReleaseParked, _: &mut Context<Self, Self::Reply>) {
        if self
            .talk
            .get(&m.session)
            .is_some_and(|t| t.epoch == m.epoch)
        {
            self.release_parked(m.session).await;
        }
    }
}

impl Message<ListQueued> for Agents {
    type Reply = Vec<QueuedInput>;

    async fn handle(&mut self, m: ListQueued, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let mut out = match self.live(m.session) {
            Some(LiveActor::Native(actor)) => actor.ask(QueuedInputs).await.unwrap_or_default(),
            #[cfg(not(target_os = "ios"))]
            Some(LiveActor::Acp(actor)) => actor.ask(QueuedInputs).await.unwrap_or_default(),
            None => Vec::new(),
        };
        out.extend(self.pause_all_queued_views(m.session));
        out
    }
}

impl Message<Undo> for Agents {
    type Reply = Result<String, String>;

    async fn handle(&mut self, m: Undo, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.search.invalidate();
        self.ledger.bump(m.session);
        self.actor(m.session)
            .await?
            .native()?
            .ask(UndoTurn)
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<Redo> for Agents {
    type Reply = Result<String, String>;

    async fn handle(&mut self, m: Redo, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.search.invalidate();
        self.ledger.bump(m.session);
        self.actor(m.session)
            .await?
            .native()?
            .ask(RedoTurn)
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<Regenerate> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: Regenerate, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if self.rt.is_paused_all() && !self.rt.is_owner_driven(m.session) {
            return Err(runtime::PAUSED_ERROR.into());
        }
        self.check_session_project_active(m.session).await?;
        self.search.invalidate();
        let actor = self.actor(m.session).await?.native()?.clone();
        // A rewind invalidates old candidates; the replayed opener is the
        // human's request again (fresh budget). The loop drops the ticket
        // with a refused restart, so release it on `Err`.
        self.ledger.bump(m.session);
        let ticket = self.ledger.admit(m.session, InputOrigin::External, None);
        let r = actor
            .ask(RestartTurn {
                turn: m.turn,
                input: None,
                ticket: Some(ticket),
            })
            .await
            .map_err(|e| e.to_string());
        if r.is_err() {
            self.ledger.release(m.session, ticket);
            self.recheck_suppressed_for(m.session).await;
        } else if let Some(d) = self.child_delivery.get_mut(&m.session) {
            d.reset_all();
        }
        r
    }
}

impl Message<EditTurn> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: EditTurn, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if self.rt.is_paused_all() && !self.rt.is_owner_driven(m.session) {
            return Err(runtime::PAUSED_ERROR.into());
        }
        self.check_session_project_active(m.session).await?;
        check_files(&m.files).await?;
        self.search.invalidate();
        let actor = self.actor(m.session).await?.native()?.clone();
        // As `Regenerate`: rewind, then the edited text is a fresh human request.
        self.ledger.bump(m.session);
        let ticket = self.ledger.admit(m.session, InputOrigin::External, None);
        let r = actor
            .ask(RestartTurn {
                turn: m.turn,
                input: Some((m.text, m.files)),
                ticket: Some(ticket),
            })
            .await
            .map_err(|e| e.to_string());
        if r.is_err() {
            self.ledger.release(m.session, ticket);
            self.recheck_suppressed_for(m.session).await;
        } else if let Some(d) = self.child_delivery.get_mut(&m.session) {
            d.reset_all();
        }
        r
    }
}

/// 220: off the mailbox — the session's side call takes up to its 20 s budget.
impl Message<CellPromote> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<crate::rpc_turns::CellPromotion, String>>;

    async fn handle(
        &mut self,
        m: CellPromote,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let actor = match self
            .actor(m.session)
            .await
            .and_then(|a| a.native().cloned())
        {
            Ok(actor) => actor,
            Err(e) => {
                tx.send(Err(e));
                return reply;
            }
        };
        tokio::spawn(async move {
            tx.send(
                actor
                    .ask(PromoteFence {
                        seq: Some(m.seq),
                        ordinal: m.fence,
                        body: Some(m.body),
                        auto: false,
                        digest: None,
                        reason: "user",
                    })
                    .await
                    .map_err(|e| e.to_string()),
            );
        });
        reply
    }
}

/// `tell` (220): a session rewrote a reply's fence as a cell in place — the RPC's or the
/// automatic nudge. A context edit like [`TrimAssistant`]: cached searches and admitted
/// candidates are stale.
pub(crate) struct CellPromoted {
    pub session: SessionId,
}

impl Message<CellPromoted> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: CellPromoted, _: &mut Context<Self, Self::Reply>) {
        self.search.invalidate();
        self.ledger.bump(m.session);
    }
}

impl Message<TrimAssistant> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: TrimAssistant,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.search.invalidate();
        // A context edit: candidates admitted against the full reply are stale.
        self.ledger.bump(m.session);
        self.actor(m.session)
            .await?
            .native()?
            .ask(TrimTurn {
                turn: m.turn,
                keep: m.keep,
            })
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<ForkSession> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(
        &mut self,
        m: ForkSession,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if let Some(&root) = self.private_member.get(&m.session) {
            return self.fork_private(root, m, ctx.actor_ref().clone()).await;
        }
        let row = self
            .store
            .session(m.session)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "no such session".to_string())?;
        if row.agent.is_some() {
            // The transcript is a translation; the harness owns the state (design doc 29 §3).
            return Err("cannot fork an external harness session".into());
        }
        let id = self
            .store
            .fork(m.session, m.through, m.reply)
            .await
            .map_err(|e| e.to_string())?;
        // 235: copy log-mode markers (within the cut) and previous_mode best-effort
        // so the fork renders the same marker view and `/log off` knows where to return.
        if row.memory == MemoryMode::Log {
            match self.store.last_message_seq(id).await {
                Ok(Some(max_seq)) => {
                    if let Err(e) = self.log_index.copy_for_fork(m.session, id, max_seq).await {
                        tracing::warn!(
                            src = %m.session,
                            fork = %id,
                            "log_index copy_for_fork: {e:#}"
                        );
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(
                        src = %m.session,
                        fork = %id,
                        "log_index fork last_message_seq: {e:#}"
                    );
                }
            }
        }
        // 233 §4.2 #12: if the copied root project is archived, clear it so the
        // fork is immediately usable instead of stranded under the archive guard.
        if let Ok(Some(forked)) = self.store.session(id).await
            && let Some(project) = forked.project.as_deref()
            && tools::project_gate::is_project_archived(project)
        {
            match self.store.set_project(id, None).await {
                Ok(_) => {
                    tracing::info!(
                        session = %id,
                        source = %m.session,
                        archived_project = %project,
                        "cleared archived project on forked session"
                    );
                }
                Err(e) => {
                    tracing::error!(session = %id, "clear archived project on fork: {e:#}");
                }
            }
        }
        // A fork is a new root (50 §2.1): the source root's scope, no alias,
        // opted out when the source is effectively off; nothing peer-related
        // is copied (exchanges, tasks, waits).
        self.mirror(m.session).await;
        let (scope, opted_out) = {
            let mut p = self.communication.0.write();
            match p.record_fork(m.session, id) {
                Ok(()) => (
                    p.root_of(id)
                        .ok()
                        .and_then(|r| p.state(Some(r)).ok())
                        .map(|s| s.scope),
                    p.state(Some(id)).is_ok_and(|s| s.opted_out),
                ),
                Err(e) => {
                    tracing::error!(session = %id, "record_fork: {e}");
                    (None, false)
                }
            }
        };
        // 183 R1 (S2): the fork's opt-out on its row, as the setter writes
        // it, so a restart (or the row sync in `mirror`) keeps it off.
        if opted_out && let Err(e) = self.store.set_session_communication(id, Some(false)).await {
            tracing::error!(session = %id, "set_session_communication: {e:#}");
        }
        if let Some(scope) = scope.filter(|s| *s != PeerScope::Isolated)
            && let Err(e) = self.store.set_root_scope(id, scope, None).await
        {
            tracing::error!(session = %id, "set_root_scope: {e:#}");
        }
        self.search.invalidate();
        Ok(id)
    }
}

impl Message<ForkStream> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(
        &mut self,
        m: ForkStream,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if self.private_member.contains_key(&m.desk) {
            return Err("cannot fork stream from private session".into());
        }
        let before_seq = self.running_turn_seq.get(&m.desk).copied();
        let (id, last_seq) = self
            .store
            .fork_stream_before(m.desk, &m.label, before_seq)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(max_seq) = last_seq
            && let Err(e) = self.log_index.copy_for_fork(m.desk, id, max_seq).await
        {
            tracing::warn!(
                desk = %m.desk,
                stream = %id,
                "fork_stream log_index copy_for_fork: {e:#}"
            );
        }
        // 238 D2/D6: register the stream as a communication child of `desk`
        // (NOT `record_fork`) so stream 0 and all streams share one communication
        // root and discover/message each other via `discover_peers` / `send_message`.
        self.mirror(m.desk).await;
        if let Err(e) = self.communication.0.write().record_child(id, m.desk) {
            tracing::error!(session = %id, desk = %m.desk, "fork_stream record_child: {e}");
        }
        self.search.invalidate();
        let model = match self.store.session(m.desk).await {
            Ok(Some(row)) => view::effective_model(&row, self.requested_models.get(&m.desk)),
            _ => String::new(),
        };
        self.rt
            .publish(AgentEvent::StreamForked {
                desk: m.desk,
                stream: id,
                label: m.label,
                fork_seq: last_seq,
                model,
            })
            .await;
        Ok(id)
    }
}

impl Message<DeliverNote> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: DeliverNote, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.deliver_note(m.session, m.text)
            .await
            .map_err(|_| "session unavailable for passive note".to_owned())
    }
}

impl Message<AppendDeskLedger> for Agents {
    type Reply = Result<String, String>;

    async fn handle(
        &mut self,
        m: AppendDeskLedger,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let gen_ = self
            .store
            .endless_generation(m.desk)
            .await
            .ok()
            .flatten()
            .map_or(1, |g| g.n);
        let entry = self
            .store
            .ledger_add(
                m.desk,
                m.section,
                &m.text,
                gen_,
                m.stream.as_deref(),
                m.closed,
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok(entry.id)
    }
}

impl Message<Cancel> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: Cancel, _: &mut Context<Self, Self::Reply>) {
        self.cancel(m).await;
    }
}

impl Agents {
    #[cfg(test)]
    pub(crate) fn auth_for_test(&self) -> &Auth {
        &self.auth
    }

    /// [`Cancel`].
    pub(crate) async fn cancel(&mut self, mut m: Cancel) {
        // `Tree`: every running descendant, not one level (design doc 19 §2.3).
        // `Root` (the default): the target alone; its children keep working and
        // their later `TurnFinished` reaches the parent as when it is idle (133 §2).
        let tree = match m.scope {
            CancelScope::Root => Vec::new(),
            CancelScope::Tree => self
                .store_for(m.session)
                .descendants(m.session)
                .await
                .unwrap_or_default(),
        };
        // 141 §7.7: a watch-only child has no actor; its stop goes to the
        // harness that runs it. The target itself is always forwarded (the
        // actor answers "cannot stop" when the harness offers no per-child
        // cancel); tree descendants only when the harness said it can.
        let mut observed: Vec<SessionSummary> = tree
            .iter()
            .filter(|(_, s)| s.observed.as_ref().is_some_and(|o| o.can_cancel))
            .map(|(_, s)| s.clone())
            .collect();
        if m.scope == CancelScope::Root
            && self.live(m.session).is_none()
            && let Ok(Some(row)) = self.store_for(m.session).session(m.session).await
            && row.observed.is_some()
        {
            observed.push(row);
        }
        let ids: Vec<SessionId> = std::iter::once(m.session)
            .chain(tree.into_iter().map(|(_, s)| s.id))
            .collect();
        for &id in &ids {
            // Stop control (47 §4.3): candidates admitted before this are stale.
            self.ledger.bump(id);
            // A queued spawn turn is this stop's work too (01 §2.6): it never starts.
            self.drop_queued(id).await;
            let had_usage_park = self.disarm_usage_park(id);
            if let Some(live) = self
                .sessions
                .get(&id)
                .filter(|_| id == m.session || self.running.contains(&id))
            {
                // 76 §7: only the target keeps its heard prefix; descendants drop theirs.
                let keep = if id == m.session { m.keep.take() } else { None };
                live.actor.tell_cancel_hold(keep, m.hold_queue).await;
            }
            // Kill switch / Stop wins over a parked usage-limit turn: close the open
            // parked turn in the journal so neither a timer nor a restart resumes it.
            if had_usage_park || !self.running.contains(&id) {
                self.cancel_parked_usage_turn(id).await;
            }
        }
        for row in observed {
            self.cancel_observed(row).await;
        }
        // The cancelled turns' awaiting tool calls are gone: their waits
        // expire explicitly (50 §5.3), never left for a late reply.
        let expired = self.expire_waits("cancelled", |w| ids.contains(&w.session));
        self.bound.retain(|(s, _), _| !ids.contains(s));
        self.emit_activity_changed_many(expired).await;
    }
}

/// `ask` → `Result<StopChildReceipt, String>`: stop one of `caller`'s direct
/// subagents (and its descendants / queued spawns), cancel in-flight turns,
/// drain queued follow-ups, optionally kill background jobs/PTYs and reminders,
/// and suppress the redundant `<subagent_result stop="cancelled">` echo.
#[derive(Clone, Debug)]
pub struct StopChild {
    /// Session invoking `stop_subagent`.
    pub caller: SessionId,
    /// Direct child name or canonical `session:<uuid>`.
    pub to: String,
    /// When `true`, immediately terminate local ACP harness subprocesses via
    /// `AcpChild::Shutdown` instead of waiting for the 5 s cancel grace (also
    /// shuts down an idle warm ACP harness).
    pub force: bool,
    /// When `true`, also kill background jobs/PTYs (`Jobs::KillSession`) and
    /// cancel pending reminders (`CancelReminders`) for every stopped session.
    pub kill_jobs: bool,
}

/// Outcome status of [`StopChild`] and [`OwnerStopSubagent`].
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum StopChildStatus {
    /// Active child (and any descendants) were cancelled or shut down.
    Stopped,
    /// Queued child spawn was dropped before starting.
    QueuedDropped,
    /// Child was already idle (no active turn or queued spawn).
    AlreadyIdle,
    /// Cancel was forwarded to a remote mesh node (asynchronous).
    StopRequestedRemote,
    /// Child is an observed (watch-only) session that cannot be cancelled.
    ObservedUnsupported,
}

/// Structured receipt returned by [`StopChild`], [`OwnerStopSubagent`], `stop_subagent`,
/// and `subagent_stop`.
#[derive(
    Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct StopChildReceipt {
    /// Canonical `session:<uuid>` of the targeted child.
    pub child: String,
    /// Child's name (if any).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Terminal or dispatch status.
    pub status: StopChildStatus,
    /// Whether `force` was requested.
    pub force: bool,
    /// Number of descendants (excluding the child itself) that were stopped or dropped.
    pub descendants_stopped: usize,
    /// Whether background jobs/PTYs and reminders were killed for the stopped subtree.
    pub jobs_killed: bool,
}

impl Message<StopChild> for Agents {
    type Reply = Result<StopChildReceipt, String>;

    async fn handle(
        &mut self,
        m: StopChild,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<StopChildReceipt, String> {
        self.stop_child(m).await
    }
}

/// `ask` → `Result<StopChildReceipt, String>`: owner-authorized stop of any
/// session (and its descendants / queued spawns) on this engine, backing the
/// owner-only `subagent_stop` RPC (e.g. from the subagent board).
#[derive(Clone, Debug)]
pub struct OwnerStopSubagent {
    /// Target session to stop (with its descendants).
    pub session: SessionId,
    /// Immediately terminate local ACP harness subprocesses when `true`.
    pub force: bool,
    /// Kill background shell jobs/PTYs and cancel pending reminders when `true`.
    pub kill_jobs: bool,
}

impl Message<OwnerStopSubagent> for Agents {
    type Reply = Result<StopChildReceipt, String>;

    async fn handle(
        &mut self,
        m: OwnerStopSubagent,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<StopChildReceipt, String> {
        self.owner_stop_subagent(m).await
    }
}

/// `ask` → `Result<bool, String>`: re-point `child`'s parent session to
/// `new_parent` (when a task checkout transfers from a fenced stream to a
/// resume session). When `old_parent` is `Some`, only reparents if `child`'s
/// current parent matches `old_parent`. Returns `true` if updated or already
/// pointed at `new_parent`, `false` if skipped.
#[derive(Clone, Copy, Debug)]
pub struct ReparentChild {
    /// Subagent session to reparent.
    pub child: SessionId,
    /// Optional guard: only reparent when current parent matches this session.
    pub old_parent: Option<SessionId>,
    /// New parent session that now holds the task checkout.
    pub new_parent: SessionId,
}

impl Message<ReparentChild> for Agents {
    type Reply = Result<bool, String>;

    async fn handle(
        &mut self,
        m: ReparentChild,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<bool, String> {
        if m.child == m.new_parent {
            return Err("cannot reparent a session to itself".into());
        }
        let store = self.store_for(m.child);
        let child_row = store
            .session(m.child)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("unknown child session:{}", m.child))?;
        let new_parent_row = store
            .session(m.new_parent)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("unknown new parent session:{}", m.new_parent))?;
        let current_parent = self
            .sessions
            .get(&m.child)
            .and_then(|l| l.parent.as_ref().map(|(p, _)| *p))
            .or(child_row.parent);
        if let Some(expected) = m.old_parent
            && current_parent != Some(expected)
        {
            return Ok(false);
        }
        if current_parent == Some(m.new_parent) {
            self.rt
                .pause_all_gate()
                .inherit_owner_driven(m.new_parent, m.child);
            if !(new_parent_row.kind == SessionKind::Stream && new_parent_row.archived) {
                self.deliver_parked_to(m.child, m.new_parent).await;
            }
            return Ok(true);
        }
        store
            .reparent_session(m.child, m.new_parent)
            .await
            .map_err(|e| e.to_string())?;
        self.rt
            .pause_all_gate()
            .inherit_owner_driven(m.new_parent, m.child);
        if let Some(live) = self.sessions.get_mut(&m.child) {
            let name = live
                .parent
                .as_ref()
                .map(|(_, n)| n.clone())
                .or_else(|| child_row.name.clone())
                .unwrap_or_default();
            live.parent = Some((m.new_parent, name));
        }
        self.mirror(m.new_parent).await;
        self.mirror(m.child).await;
        if let Err(e) = self
            .communication
            .0
            .write()
            .reparent_child(m.child, m.new_parent)
        {
            tracing::warn!(
                child = %m.child,
                new_parent = %m.new_parent,
                "communication reparent_child failed: {e}"
            );
        }
        if let Some(old) = current_parent {
            child_waits::child_result_delivered(self, old, m.child).await;
            let mut moved = Vec::new();
            if let Some(list) = self.undelivered.get_mut(&old) {
                let mut kept = Vec::new();
                for u in list.drain(..) {
                    if u.child == m.child {
                        moved.push(u);
                    } else {
                        kept.push(u);
                    }
                }
                if kept.is_empty() {
                    self.undelivered.remove(&old);
                } else {
                    *list = kept;
                }
            }
            for u in moved {
                match self
                    .deliver_result(
                        u.child,
                        u.turn,
                        m.new_parent,
                        &u.text,
                        u.raw_text.as_deref(),
                        u.scope,
                        false,
                        false,
                        true,
                    )
                    .await
                {
                    Ok(true) => {
                        if let Some(raw) = u.raw_text {
                            self.child_delivery
                                .entry(u.child)
                                .or_default()
                                .last_delivered = Some(raw);
                        }
                    }
                    Ok(false) => {}
                    Err(reason) => {
                        self.result_refused(m.new_parent, &reason, true, u).await;
                    }
                }
            }
        }
        if !(new_parent_row.kind == SessionKind::Stream && new_parent_row.archived) {
            self.deliver_parked_to(m.child, m.new_parent).await;
        }
        tracing::info!(
            child = %m.child,
            old_parent = ?current_parent,
            new_parent = %m.new_parent,
            "reparented continuing child to new checkout holder"
        );
        Ok(true)
    }
}

/// `tell` / `ask`: flush any durably parked child results for `child` to the
/// archived stream's owner desk (never reopening the archived stream), when
/// no task claims `child` or the claiming task left `Doing` without a new
/// checkout.
#[derive(Clone, Copy, Debug)]
pub struct DeliverParkedChildResult {
    /// Child session whose parked archived-stream results should be delivered.
    pub child: SessionId,
    /// Optional explicit owner desk session (e.g. from the tasks desk router).
    /// When `None`, resolved from the archived stream's `stream_of` (falling
    /// back to the agent's current live desk session if retired).
    pub owner_desk: Option<SessionId>,
}

impl Message<DeliverParkedChildResult> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: DeliverParkedChildResult, _: &mut Context<Self, Self::Reply>) {
        let store = self.store_for(m.child).clone();
        let parked = match store.parked_exchanges_for_child(m.child).await {
            Ok(rows) if !rows.is_empty() => rows,
            Ok(_) => return,
            Err(e) => {
                tracing::error!(child = %m.child, "parked_exchanges_for_child: {e:#}");
                return;
            }
        };
        let Some(parked_recipient) = PeerAddress::local(&parked[0].receipt.to) else {
            return;
        };
        let Some(target) = self
            .resolve_owner_desk(&store, parked_recipient, m.owner_desk)
            .await
        else {
            match store
                .fail_parked_exchanges(m.child, "archived stream has no active owner desk")
                .await
            {
                Ok(receipts) => {
                    for r in &receipts {
                        self.peer_changed(r).await;
                    }
                }
                Err(e) => tracing::error!(child = %m.child, "fail_parked_exchanges: {e:#}"),
            }
            tracing::warn!(
                child = %m.child,
                %parked_recipient,
                "parked child result failed: archived stream has no active owner desk"
            );
            return;
        };
        // If `child` is still parented to the archived stream, reparent it to
        // `target` (the owner desk) so policy routing succeeds even across a
        // rotated desk and later turns never re-park on the archived stream.
        if target != parked_recipient {
            let child_row = store.session(m.child).await.ok().flatten();
            let current_parent = self
                .sessions
                .get(&m.child)
                .and_then(|l| l.parent.as_ref().map(|(p, _)| *p))
                .or_else(|| child_row.as_ref().and_then(|r| r.parent));
            if current_parent == Some(parked_recipient) {
                if let Err(e) = store.reparent_session(m.child, target).await {
                    tracing::warn!(child = %m.child, %target, "reparent_session to owner desk failed: {e:#}");
                } else {
                    self.rt
                        .pause_all_gate()
                        .inherit_owner_driven(target, m.child);
                    if let Some(live) = self.sessions.get_mut(&m.child) {
                        let name = live
                            .parent
                            .as_ref()
                            .map(|(_, n)| n.clone())
                            .or_else(|| child_row.and_then(|r| r.name))
                            .unwrap_or_default();
                        live.parent = Some((target, name));
                    }
                    self.mirror(target).await;
                    self.mirror(m.child).await;
                    if let Err(e) = self.communication.0.write().reparent_child(m.child, target) {
                        tracing::warn!(
                            child = %m.child,
                            %target,
                            "communication reparent_child to owner desk failed: {e}"
                        );
                    }
                    child_waits::child_result_delivered(self, parked_recipient, m.child).await;
                }
            }
        }
        self.deliver_parked_to(m.child, target).await;
    }
}

impl Agents {
    /// Resolve the live target session for a parked child result whose original
    /// recipient was `parked_recipient` (typically an archived `SessionKind::Stream`).
    /// Never returns an archived stream: resolves the stream's owner desk via
    /// `hint`, `stream_of`, or the agent's current live desk session.
    async fn resolve_owner_desk(
        &self,
        store: &Store,
        parked_recipient: SessionId,
        hint: Option<SessionId>,
    ) -> Option<SessionId> {
        if let Some(d) = hint
            && store
                .session(d)
                .await
                .ok()
                .flatten()
                .is_some_and(|r| !r.archived && r.kind != SessionKind::Stream)
        {
            return Some(d);
        }
        let rec_row = store.session(parked_recipient).await.ok().flatten()?;
        if rec_row.kind == SessionKind::Stream && rec_row.archived {
            let desk_id = rec_row.stream_of.or(rec_row.parent)?;
            let desk_row = store.session(desk_id).await.ok().flatten()?;
            if !desk_row.archived {
                return Some(desk_id);
            }
            if let Some(agent_name) = desk_row.desk.as_deref()
                && let Some(live_id) = store.desk_session(agent_name).await.ok().flatten()
                && store
                    .session(live_id)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|r| !r.archived)
            {
                return Some(live_id);
            }
            return None;
        }
        (!rec_row.archived).then_some(parked_recipient)
    }

    /// Atomically claim every durably parked child result for `child`,
    /// re-address it to `target`, and enqueue it once into `target`.
    pub(super) async fn deliver_parked_to(&mut self, child: SessionId, target: SessionId) {
        let store = self.store_for(child).clone();
        match store.parked_exchanges_for_child(child).await {
            Ok(rows) if rows.is_empty() => return,
            Ok(_) => {}
            Err(e) => {
                tracing::error!(%child, %target, "parked_exchanges_for_child: {e:#}");
                return;
            }
        }
        // Master kill switch (`pause_all`): keep parked rows intact (`parked = 1`)
        // for non-owner-driven trees while paused and record `(child, target)` so
        // global resume delivers each parked result once (local or remote).
        if self.rt.is_paused_all()
            && !self.rt.is_owner_driven(child)
            && !self.rt.is_owner_driven(target)
        {
            self.hold_parked_while_paused(child, target);
            return;
        }
        self.mirror(target).await;
        self.mirror(child).await;
        let generation = match self.communication.0.write().route(child, target) {
            Ok(g) => g,
            Err(e) => {
                tracing::info!(%child, %target, "parked child result not delivered: {e}");
                return;
            }
        };
        let claimed = match store
            .claim_parked_exchanges(child, target, generation.revision() as i64)
            .await
        {
            Ok(rows) => rows,
            Err(e) => {
                tracing::error!(%child, %target, "claim_parked_exchanges: {e:#}");
                return;
            }
        };
        for record in claimed {
            let id = record.receipt.id;
            if !self.enqueued.insert(id) {
                continue;
            }
            self.peer_changed(&record.receipt).await;
            if let Some(owner) = self.remote_owner(target).await {
                let m = Deliver {
                    from: child,
                    to: record.receipt.to.clone(),
                    text: record.text.clone(),
                    await_reply: false,
                    reply_to: record.receipt.reply_to,
                    request_id: None,
                    admitted: CancellationToken::new(),
                };
                if let Err(e) = self
                    .forward_peer(
                        owner,
                        target,
                        &m,
                        record.text,
                        record.receipt,
                        generation.clone(),
                    )
                    .await
                {
                    tracing::warn!(%child, %target, "parked child result not forwarded: {e}");
                }
                continue;
            }
            if let Err(reason) = self
                .enqueue_peer(record, generation.clone(), false, false)
                .await
            {
                self.enqueued.remove(&id);
                match store.fail_exchange(id, &reason).await {
                    Ok(r) => self.peer_changed(&r).await,
                    Err(e) => tracing::error!(%id, "fail_exchange: {e:#}"),
                }
                self.error(
                    target,
                    format!("subagent result from session:{child} not delivered: {reason}"),
                )
                .await;
            }
        }
    }
}

impl Agents {
    /// Whether `root` has `PeerScope::Owner` (in memory or persisted in its store).
    async fn is_owner_root_scope(&self, root: SessionId) -> bool {
        if self
            .communication
            .0
            .read()
            .state(Some(root))
            .is_ok_and(|st| st.scope == PeerScope::Owner)
        {
            return true;
        }
        self.store_for(root)
            .root_scope(root)
            .await
            .ok()
            .flatten()
            .is_some_and(|(scope, _)| scope == PeerScope::Owner)
    }

    /// Whether `row` is an owner chat (`parent == None`, `desk == None`, `PeerScope::Owner`).
    async fn is_owner_chat(&self, row: &SessionSummary) -> bool {
        row.parent.is_none() && row.desk.is_none() && self.is_owner_root_scope(row.id).await
    }

    /// Resolve `to` for [`StopChild`]:
    /// - Every caller may stop its own direct children (existing rule).
    /// - The ROOT `theuth` desk (`parent == None`, `desk == Some("theuth")`) may stop any
    ///   descendant in its tree (by name or `session:<uuid>`) and out-of-tree durable subagents
    ///   on this engine by `session:<uuid>` (such as orphaned subagents whose parent stream or
    ///   root ended), but is refused for owner chats (`parent == None`, `desk == None`,
    ///   `PeerScope::Owner`) and other root desks (`parent == None`, `desk.is_some()`).
    /// - An owner chat (`parent == None`, `desk == None`, `PeerScope::Owner`) may stop any
    ///   descendant in its own tree (by name or `session:<uuid>`).
    /// - Every other caller (non-root desks such as `ops`, desk streams, subagents, non-owner
    ///   chats) keeps the direct-parent rule and gets the exact same error as before.
    async fn resolve_stop_target(
        &self,
        caller: SessionId,
        to: &str,
    ) -> Result<(SessionId, String), String> {
        if let Ok(direct) = self.resolve_child(caller, to).await {
            return Ok(direct);
        }
        let not_child = || format!("{to} is not one of your children");
        let store = self.store_for(caller);
        let caller_row = store.session(caller).await.ok().flatten();
        let is_root_theuth = caller_row
            .as_ref()
            .is_some_and(|r| r.parent.is_none() && r.desk.as_deref() == Some("theuth"));
        let is_owner_chat = match caller_row.as_ref() {
            Some(row) => self.is_owner_chat(row).await,
            None => false,
        };
        if !is_root_theuth && !is_owner_chat {
            return Err(not_child());
        }

        let descendants = store.descendants(caller).await.unwrap_or_default();
        if let Some(id) = to.strip_prefix("session:") {
            let target: SessionId = id.parse().map_err(|_| not_child())?;
            if target == caller {
                return Err(not_child());
            }
            if let Some((_, row)) = descendants.iter().find(|(_, r)| r.id == target) {
                return Ok((
                    target,
                    row.name.clone().unwrap_or_else(|| target.to_string()),
                ));
            }
            if is_root_theuth && let Some(row) = self.store.session(target).await.ok().flatten() {
                if self.is_owner_chat(&row).await {
                    return Err(format!(
                        "cannot stop {to}: root `theuth` desk may not stop an owner chat"
                    ));
                }
                if row.parent.is_none()
                    && let Some(desk) = row.desk.as_deref()
                {
                    return Err(format!(
                        "cannot stop {to}: root `theuth` desk may not stop another root desk (`{desk}`)"
                    ));
                }
                return Ok((target, row.name.unwrap_or_else(|| target.to_string())));
            }
            return Err(not_child());
        }

        let mut matches = descendants
            .iter()
            .filter(|(_, r)| r.name.as_deref() == Some(to));
        match (matches.next(), matches.next()) {
            (Some((_, row)), None) => Ok((row.id, to.to_owned())),
            (Some(_), Some(_)) => Err(format!(
                "multiple descendants are named `{to}`; pass canonical `session:<uuid>`"
            )),
            (None, _) => Err(not_child()),
        }
    }

    /// [`StopChild`].
    pub(crate) async fn stop_child(&mut self, m: StopChild) -> Result<StopChildReceipt, String> {
        let (child, _resolved_name) = self.resolve_stop_target(m.caller, &m.to).await?;
        let store_hint = if self.private_member.contains_key(&m.caller) {
            m.caller
        } else {
            child
        };
        self.stop_session_subtree(
            child,
            store_hint,
            Some(m.caller),
            m.force,
            m.kill_jobs,
            true,
        )
        .await
        .map_err(|_| format!("{} is not one of your children", m.to))
    }

    /// [`OwnerStopSubagent`]: owner-authorized stop of any session (and its descendants).
    pub(crate) async fn owner_stop_subagent(
        &mut self,
        m: OwnerStopSubagent,
    ) -> Result<StopChildReceipt, String> {
        self.stop_session_subtree(m.session, m.session, None, m.force, m.kill_jobs, true)
            .await
    }

    /// Core subtree stop shared by [`Self::stop_child`], [`Self::owner_stop_subagent`],
    /// and [`Self::reap_idle_children`].
    ///
    /// When `unload_idle` is `true`, targets in the subtree that are already idle (not
    /// running and not queued) are also unloaded from `self.sessions` after cleanup so
    /// stopped idle subagents leave the live subagent board. Active targets with
    /// `force == false` remain loaded so their cancelled `TurnFinished` lands cleanly.
    async fn stop_session_subtree(
        &mut self,
        child: SessionId,
        store_hint: SessionId,
        caller_for_quiet: Option<SessionId>,
        force: bool,
        kill_jobs: bool,
        unload_idle: bool,
    ) -> Result<StopChildReceipt, String> {
        let store = self.store_for(store_hint);
        let child_row = store
            .session(child)
            .await
            .ok()
            .flatten()
            .ok_or_else(|| format!("session:{child} not found"))?;
        let child_addr = format!("session:{child}");

        // Watch-only observed child whose harness does not support per-child cancel.
        if let Some(obs) = &child_row.observed
            && !obs.can_cancel
        {
            return Ok(StopChildReceipt {
                child: child_addr,
                name: child_row.name,
                status: StopChildStatus::ObservedUnsupported,
                force,
                descendants_stopped: 0,
                jobs_killed: false,
            });
        }

        let tree = store.descendants(child).await.unwrap_or_default();
        let observed_descendants: Vec<SessionSummary> = tree
            .iter()
            .filter(|(_, s)| s.observed.as_ref().is_some_and(|o| o.can_cancel))
            .map(|(_, s)| s.clone())
            .collect();
        let targets: Vec<SessionId> = std::iter::once(child)
            .chain(tree.into_iter().map(|(_, s)| s.id))
            .collect();

        let child_was_queued = self.queued.contains_key(&child);
        #[cfg(not(target_os = "ios"))]
        let child_is_remote_acp = match self.live(child) {
            Some(LiveActor::Acp(a)) => a.ask(crate::acp_child::IsRemote).await.unwrap_or(false),
            _ => false,
        };
        #[cfg(target_os = "ios")]
        let child_is_remote_acp = false;

        let mut quiet = targets.clone();
        if let Some(caller) = caller_for_quiet {
            quiet.push(caller);
        }

        let mut child_stopped = false;
        let mut descendants_stopped = 0usize;
        let mut idle_to_unload: Vec<SessionId> = Vec::new();

        for &id in &targets {
            self.ledger.bump(id);
            if self.queued.contains_key(&id) {
                self.drop_queued_quiet(id, &quiet).await;
                if id != child {
                    descendants_stopped += 1;
                }
                continue;
            }
            if let Some(actor) = self.live(id).cloned() {
                let active = self.running.contains(&id)
                    || self.child_turns.contains_key(&id)
                    || actor.is_running().await;

                #[cfg(not(target_os = "ios"))]
                let local_acp = match &actor {
                    LiveActor::Acp(a) => {
                        let remote = if id == child {
                            child_is_remote_acp
                        } else {
                            a.ask(crate::acp_child::IsRemote).await.unwrap_or(false)
                        };
                        (!remote).then_some(a.clone())
                    }
                    LiveActor::Native(_) => None,
                };

                #[cfg(not(target_os = "ios"))]
                if force && let Some(a) = local_acp {
                    if active {
                        self.stopped_by_parent.insert(id);
                    }
                    let _ = a.tell(crate::acp_child::ClearQueue).await;
                    let _ = a.tell(crate::acp_child::Shutdown).await;
                    if id == child {
                        child_stopped = true;
                    } else {
                        descendants_stopped += 1;
                    }
                    continue;
                }

                if active {
                    self.stopped_by_parent.insert(id);
                    if id == child {
                        child_stopped = true;
                    } else {
                        descendants_stopped += 1;
                    }
                } else if unload_idle {
                    idle_to_unload.push(id);
                }
                actor.tell_cancel_drain(None).await;
            }
        }

        if child_row.observed.as_ref().is_some_and(|o| o.can_cancel) && self.live(child).is_none() {
            self.cancel_observed(child_row.clone()).await;
            child_stopped = true;
        }
        for row in observed_descendants {
            self.cancel_observed(row).await;
            descendants_stopped += 1;
        }

        let target_addrs: Vec<String> = targets.iter().map(|id| format!("session:{id}")).collect();
        self.expire_waits("cancelled", |w| {
            targets.contains(&w.session) || target_addrs.iter().any(|a| a == &w.to)
        });
        self.bound.retain(|(s, _), _| !targets.contains(s));
        // Quiet children (N2): clear per-child delivery state (suppressed
        // count/tail, pending candidate, last_delivered) on stop while keeping
        // any spawn-time `progress: true` opt-in if the parent revives it later.
        for &id in &targets {
            if let Some(d) = self.child_delivery.get_mut(&id) {
                d.reset_all();
                if !d.progress {
                    self.child_delivery.remove(&id);
                }
            }
        }
        child_waits::child_gone(self, &targets, "was stopped", &quiet).await;
        self.clear_peer_waits_for(&targets).await;

        if kill_jobs
            && let Ok(Some(jobs)) = ActorRef::<tools::jobs::Jobs>::lookup(tools::jobs::JOBS_ACTOR)
        {
            for &id in &targets {
                if let Err(e) = jobs.ask(tools::jobs::KillSession { session: id }).await {
                    tracing::warn!(session = %id, "stop_subagent: KillSession: {e}");
                }
                let _ = jobs.tell(tools::CancelReminders { session: id }).await;
            }
        }

        for id in idle_to_unload {
            self.unload_session_only(id).await;
        }

        for &id in &targets {
            self.display_activity.mark_stopped(id, kill_jobs);
        }
        // Emit leaves-first so descendants and child report `idle` and propagate up to the parent.
        self.emit_activity_changed_many(targets.iter().rev().copied())
            .await;

        let status = if child_was_queued {
            StopChildStatus::QueuedDropped
        } else if child_is_remote_acp && child_stopped {
            StopChildStatus::StopRequestedRemote
        } else if child_stopped || descendants_stopped > 0 {
            StopChildStatus::Stopped
        } else {
            StopChildStatus::AlreadyIdle
        };

        Ok(StopChildReceipt {
            child: child_addr,
            name: child_row.name,
            status,
            force,
            descendants_stopped,
            jobs_killed: kill_jobs,
        })
    }

    /// Whether `id` is currently idle for reaping purposes:
    /// no running turn, no queued spawn, no pending tool operation, no pending approval,
    /// no live wait (`send_message` reply wait or `wait_peer`), and no active observed state.
    async fn is_session_idle_for_reap(&self, id: SessionId, row: Option<&SessionSummary>) -> bool {
        if self.running.contains(&id)
            || self.child_turns.contains_key(&id)
            || self.queued.contains_key(&id)
            || self.approvals.contains_key(&id)
            || !self.ledger.operations_of(id).is_empty()
            || self.waits.values().any(|w| w.session == id)
            || self.activity.waits.keys().any(|(caller, _)| *caller == id)
        {
            return false;
        }
        if let Some(obs) = row.and_then(|r| r.observed.as_ref())
            && matches!(
                obs.state,
                crate::ObservedState::Running | crate::ObservedState::RequiresAction
            )
        {
            return false;
        }
        if let Some(actor) = self.live(id).cloned()
            && actor.is_running().await
        {
            return false;
        }
        true
    }

    /// Reap every IDLE direct subagent child (and its descendants) of `parent` when `parent`
    /// ends (stopped/unloaded or archived/closed).
    ///
    /// A direct child is reaped iff it AND every descendant in its subtree satisfies
    /// [`Self::is_session_idle_for_reap`] (no running turn, no pending tool/approval, no live
    /// wait). Reaped subtrees are stopped the same way `stop_child` stops them (with
    /// `kill_jobs = true`) and unloaded from `self.sessions` so they leave the subagent board.
    ///
    /// **Busy-child policy**: a busy child (or a child with a busy descendant) is NOT reaped
    /// and is left alone (it is not auto-reaped when it next goes idle). This preserves
    /// continuing children of archived desk streams that park/reparent/flush results on
    /// completion; any lingering child can still be stopped later by the owner (`subagent_stop`)
    /// or the root `theuth` desk (`stop_subagent`).
    pub(crate) async fn reap_idle_children(&mut self, parent: SessionId) -> Vec<SessionId> {
        let store = self.store_for(parent).clone();
        let all_desc = store.descendants(parent).await.unwrap_or_default();
        let mut direct_children: Vec<(SessionId, Option<SessionSummary>)> = all_desc
            .iter()
            .filter(|(depth, row)| *depth == 1 && row.kind != SessionKind::Stream)
            .map(|(_, row)| (row.id, Some(row.clone())))
            .collect();
        let mut seen: HashSet<SessionId> = direct_children.iter().map(|(id, _)| *id).collect();
        for (&id, live) in &self.sessions {
            if live.kind != SessionKind::Stream
                && live.parent.as_ref().is_some_and(|(p, _)| *p == parent)
                && seen.insert(id)
            {
                let row = store.session(id).await.ok().flatten();
                direct_children.push((id, row));
            }
        }

        let jobs_alive = ActorRef::<tools::jobs::Jobs>::lookup(tools::jobs::JOBS_ACTOR)
            .ok()
            .flatten()
            .is_some();

        let mut reaped = Vec::new();
        for (child, child_row) in direct_children {
            let sub_rows = store.descendants(child).await.unwrap_or_default();
            let mut subtree: Vec<(SessionId, Option<SessionSummary>)> =
                Vec::with_capacity(1 + sub_rows.len());
            subtree.push((child, child_row));
            for (_, row) in sub_rows {
                subtree.push((row.id, Some(row)));
            }

            let has_reapable_state = jobs_alive
                || subtree.iter().any(|(id, row)| {
                    self.sessions.contains_key(id)
                        || self.queued.contains_key(id)
                        || self.waits.values().any(|w| w.session == *id)
                        || self.activity.waits.keys().any(|(c, _)| c == id)
                        || row
                            .as_ref()
                            .and_then(|r| r.observed.as_ref())
                            .is_some_and(|o| o.can_cancel)
                });
            if !has_reapable_state {
                continue;
            }

            let mut all_idle = true;
            for (id, row) in &subtree {
                if !self.is_session_idle_for_reap(*id, row.as_ref()).await {
                    all_idle = false;
                    break;
                }
            }
            if !all_idle {
                continue;
            }

            if self
                .stop_session_subtree(child, parent, Some(parent), false, true, true)
                .await
                .is_ok()
            {
                reaped.push(child);
            }
        }
        reaped
    }
}

impl Message<Compact> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<u32, String>>;

    async fn handle(&mut self, m: Compact, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        if self.rt.is_paused_all() && !self.rt.is_owner_driven(m.session) {
            tx.send(Err(runtime::PAUSED_ERROR.into()));
            return reply;
        }
        let actor = match self
            .actor(m.session)
            .await
            .and_then(|a| a.native().cloned())
        {
            Ok(actor) => actor,
            Err(e) => {
                tx.send(Err(e));
                return reply;
            }
        };
        // Manual compaction rewrites the context: old candidates are stale.
        // Its busy window is reported by the loop (`TurnEntered { turn: None }`).
        self.ledger.bump(m.session);
        // Off the mailbox: `compact_now` asks us for the `Roster`, so awaiting
        // here would deadlock. `SendError::HandlerError` displays as the inner `String`.
        tokio::spawn(async move {
            tx.send(
                actor
                    .ask(CompactNow {
                        style: m.style,
                        head: m.head,
                    })
                    .await
                    .map_err(|e| e.to_string()),
            );
        });
        reply
    }
}

impl Message<SetCompactStyle> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetCompactStyle,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        if m.style == CompactStyle::Clear {
            return Err("clear is `/clear`, not a compaction default".into());
        }
        *self
            .compact_style
            .write()
            .unwrap_or_else(|p| p.into_inner()) = m.style;
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) =
            runtime::write_config_value(&path, "agent", "compact_style", &m.style.to_string())
        {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(())
    }
}

impl Message<SetCompaction> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetCompaction,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.actor(m.session)
            .await?
            .native()?
            .tell(SetCompactionOverride(CompactionOverride {
                at_tokens: m.at_tokens,
                hint: m.hint,
                head: m.head,
            }))
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<crate::SetBudget> for Agents {
    type Reply = Result<(), String>;

    /// 136 §2.2: a session's money cap. `since` is stamped here (the cap is
    /// per night, R-1) and the cap is persisted on the session row so a
    /// durability-resumed turn is still metered (R-22).
    async fn handle(
        &mut self,
        m: crate::SetBudget,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        let budget = m.nanos.map(|nanos| crate::Budget {
            nanos,
            currency: m.currency,
            since: chrono::Utc::now().to_rfc3339(),
        });
        let actor = self.actor(m.session).await?.native()?.clone();
        self.store
            .set_budget(m.session, budget.as_ref())
            .await
            .map_err(|e| format!("{e:#}"))?;
        actor
            .tell(SetBudgetNow(budget))
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<crate::LedgerSince> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<crate::Ledger, String>>;

    /// 136 §2.2: the day ledger — the durable store's read-only aggregates
    /// (`Store::ledger_since`; private trees live in their own stores and
    /// are never in it) plus knowledge `Stats` for the ids the window's
    /// `<knowledge>` notes showed. Knowledge off → `hints` empty. The scan
    /// takes seconds on a large store, so it runs off the mailbox (R-21).
    async fn handle(
        &mut self,
        m: crate::LedgerSince,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let store = self.store.clone();
        let auth = self.auth.clone();
        tokio::spawn(async move {
            let redact = move |text: &str| -> String {
                auth.vault()
                    .as_deref()
                    .map_or_else(|| text.to_owned(), |v| v.redact(text).into_owned())
            };
            let (mut ledger, hinted) = match store.ledger_since(&m, &redact).await {
                Ok(r) => r,
                Err(e) => {
                    tx.send(Err(format!("ledger: {e:#}")));
                    return;
                }
            };
            if !hinted.is_empty()
                && let Ok(Some(k)) =
                    ActorRef::<knowledge::KnowledgeActor>::lookup(knowledge::KNOWLEDGE_ACTOR)
            {
                match k.ask(knowledge::Stats { ids: hinted }).await {
                    Ok(uses) => {
                        ledger.hints = uses
                            .into_iter()
                            .map(|u| crate::LedgerHintUse {
                                id: u.id,
                                shown: u.shown,
                                opened: u.opened,
                            })
                            .collect();
                    }
                    Err(e) => tracing::warn!("ledger: knowledge stats: {e}"),
                }
            }
            tx.send(Ok(ledger));
        });
        reply
    }
}

impl Message<ResetRuntime> for Agents {
    type Reply = Result<repl::ResetReport, String>;

    async fn handle(
        &mut self,
        m: ResetRuntime,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<repl::ResetReport, String> {
        self.actor(m.session)
            .await?
            .native()?
            .ask(ResetRuntimeNow)
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<SetToolset> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetToolset,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.actor(m.session)
            .await?
            .native()?
            .tell(SetToolsetOverride(m.toolset))
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<PinTitle> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: PinTitle,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.actor(m.session)
            .await?
            .native()?
            .tell(SetTitlePin(m.pinned))
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<GetCompactStyle> for Agents {
    type Reply = CompactStyle;

    async fn handle(
        &mut self,
        _: GetCompactStyle,
        _: &mut Context<Self, Self::Reply>,
    ) -> CompactStyle {
        *self.compact_style.read().unwrap_or_else(|p| p.into_inner())
    }
}

impl Message<SetSubagentTimeout> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetSubagentTimeout,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        Arc::make_mut(&mut self.cfg).subagents.max_runtime_secs = m.seconds;
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) = runtime::write_nested_config_value(
            &path,
            "agent",
            "subagents",
            "max_runtime_secs",
            &m.seconds.to_string(),
        ) {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(())
    }
}

impl Message<GetSubagentTimeout> for Agents {
    type Reply = u64;

    async fn handle(&mut self, _: GetSubagentTimeout, _: &mut Context<Self, Self::Reply>) -> u64 {
        self.cfg.subagents.max_runtime_secs
    }
}

impl Message<SetMaxToolRounds> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetMaxToolRounds,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        if m.rounds == 0 {
            return Err("max_tool_rounds must be at least 1".into());
        }
        Arc::make_mut(&mut self.cfg).max_tool_rounds = m.rounds;
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) =
            runtime::write_config_value(&path, "agent", "max_tool_rounds", &m.rounds.to_string())
        {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(())
    }
}

impl Message<GetMaxToolRounds> for Agents {
    type Reply = u32;

    async fn handle(&mut self, _: GetMaxToolRounds, _: &mut Context<Self, Self::Reply>) -> u32 {
        self.cfg.max_tool_rounds
    }
}

impl Message<SetStreamIdle> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetStreamIdle,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        if m.seconds == 0 {
            return Err("stream_idle_secs must be at least 1".into());
        }
        Arc::make_mut(&mut self.cfg).stream_idle_secs = m.seconds;
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) =
            runtime::write_config_value(&path, "agent", "stream_idle_secs", &m.seconds.to_string())
        {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(())
    }
}

impl Message<GetStreamIdle> for Agents {
    type Reply = u64;

    async fn handle(&mut self, _: GetStreamIdle, _: &mut Context<Self, Self::Reply>) -> u64 {
        self.cfg.stream_idle_secs
    }
}

impl Message<SetMaxSalvages> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetMaxSalvages,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        Arc::make_mut(&mut self.cfg).max_salvages = m.count;
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) =
            runtime::write_config_value(&path, "agent", "max_salvages", &m.count.to_string())
        {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(())
    }
}

impl Message<GetMaxSalvages> for Agents {
    type Reply = u32;

    async fn handle(&mut self, _: GetMaxSalvages, _: &mut Context<Self, Self::Reply>) -> u32 {
        self.cfg.max_salvages
    }
}

impl Agents {
    /// Live `agent.peer_chain_limit` (`0` = no limit; values `1..16` treated as 16 with a warn).
    pub(crate) fn peer_chain_limit(&self) -> u32 {
        crate::communication::effective_peer_chain_limit(self.cfg.peer_chain_limit)
    }

    /// Persist `agent.peer_chain_limit` (`0` = no limit; `1..16` rejected) and apply live.
    /// A failed config write is an error and changes nothing.
    pub(crate) fn set_peer_chain_limit(&mut self, limit: u32) -> Result<u32, String> {
        let limit = crate::communication::validate_peer_chain_limit(limit)?;
        let path = self.rt.data_dir.join("config.yaml");
        runtime::write_config_value(&path, "agent", "peer_chain_limit", &limit.to_string())
            .map_err(|e| format!("config.yaml: {e}"))?;
        Arc::make_mut(&mut self.cfg).peer_chain_limit = limit;
        Ok(limit)
    }
}

impl Message<SetPeerChainLimit> for Agents {
    type Reply = Result<u32, String>;

    async fn handle(
        &mut self,
        m: SetPeerChainLimit,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<u32, String> {
        self.set_peer_chain_limit(m.limit)
    }
}

impl Message<GetPeerChainLimit> for Agents {
    type Reply = u32;

    async fn handle(&mut self, _: GetPeerChainLimit, _: &mut Context<Self, Self::Reply>) -> u32 {
        self.peer_chain_limit()
    }
}

impl Message<crate::SetStatusEvery> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: crate::SetStatusEvery,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        Arc::make_mut(&mut self.cfg).status_every = m.count;
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) =
            runtime::write_config_value(&path, "agent", "status_every", &m.count.to_string())
        {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(())
    }
}

impl Message<crate::SetHintLimit> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: crate::SetHintLimit,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        Arc::make_mut(&mut self.cfg).knowledge.hint_limit = m.count;
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) = runtime::write_nested_config_value(
            &path,
            "agent",
            "knowledge",
            "hint_limit",
            &m.count.to_string(),
        ) {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(())
    }
}

impl Message<crate::SetLoopFlag> for Agents {
    type Reply = ();

    /// 212 §15: config.yaml is the caller's; sessions started from now on copy this.
    async fn handle(&mut self, m: crate::SetLoopFlag, _: &mut Context<Self, Self::Reply>) {
        let cfg = Arc::make_mut(&mut self.cfg);
        match m.flag {
            crate::LoopFlag::StatusTool => cfg.status_tool = m.on,
            crate::LoopFlag::AutoTitle => cfg.auto_title = m.on,
            crate::LoopFlag::Suggestions => cfg.suggestions = m.on,
            crate::LoopFlag::KnowledgePeek => cfg.knowledge_peek = m.on,
        }
    }
}

impl Message<SetTitleModel> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: SetTitleModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        let resolved = match &m.model {
            Some(id) => Some(self.catalog.resolve(id, &*self.configured)?),
            None => None,
        };
        let info = resolved.as_ref().map(ModelInfo::from);
        // 194: every write first (the model, then a dropped effort), then publish.
        let path = self.rt.data_dir.join("config.yaml");
        let value = info.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
        runtime::write_config_value(&path, "agent", "title_model", value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        let cleared = self.follow_role_model(resolved.as_ref(), TITLE_EFFORT)?;
        *self.title_model.write().unwrap_or_else(|p| p.into_inner()) = resolved;
        // 137F E1: the compactor chain's second link, live.
        self.endless
            .set_title_model(info.as_ref().map(|i| i.id.clone()));
        if cleared {
            self.clear_role_effort(TITLE_EFFORT);
        }
        Ok(info)
    }
}

impl Message<GetTitleModel> for Agents {
    type Reply = Option<ModelInfo>;

    async fn handle(
        &mut self,
        _: GetTitleModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<ModelInfo> {
        self.title_model
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(ModelInfo::from)
    }
}

/// 194: `agent.title_effort`'s config key and live slot.
const TITLE_EFFORT: RoleEffortKey = ("agent", "title_effort", |r| &mut r.title);
/// 194: `voice.polish_effort`.
const POLISH_EFFORT: RoleEffortKey = ("voice", "polish_effort", |r| &mut r.polish);
/// 194: `agent.vision_effort`.
const VISION_EFFORT: RoleEffortKey = ("agent", "vision_effort", |r| &mut r.vision);
/// 194: `agent.escalate_effort`.
const ESCALATE_EFFORT: RoleEffortKey = ("agent", "escalate_effort", |r| &mut r.escalate);
/// 239: `agent.approval_effort`.
const APPROVAL_EFFORT: RoleEffortKey = ("agent", "approval_effort", |r| &mut r.approval);
/// `agent.knowledge_harvester_effort`.
const KNOWLEDGE_HARVESTER_EFFORT: RoleEffortKey = ("agent", "knowledge_harvester_effort", |r| {
    &mut r.knowledge_harvester
});

/// A role effort's `(section, key)` in config.yaml and its field of the live slot.
type RoleEffortKey = (
    &'static str,
    &'static str,
    fn(&mut crate::loop_::RoleEfforts) -> &mut Option<String>,
);

/// The model in `slot`, cloned out (never held across a call).
fn resolved_effort_model(slot: &RwLock<Option<Resolved>>) -> Option<Resolved> {
    slot.read().unwrap_or_else(|p| p.into_inner()).clone()
}

impl Agents {
    /// 194 D4b/D4g: refuse an effort `model` (the setting's effective model)
    /// does not take — `validate_effort`'s message; with no catalog entry, an
    /// unknown word — then persist `key` and swap the live slot. A refusal or a
    /// failed write changes nothing. Replies the stored value.
    fn set_role_effort(
        &mut self,
        model: Option<Resolved>,
        (section, key, field): RoleEffortKey,
        effort: Option<String>,
    ) -> Result<Option<String>, String> {
        if let Some(e) = &effort {
            match model.and_then(|r| r.model) {
                Some(m) => m.validate_effort(e)?,
                None if effort_of(e).is_none() => return Err(format!("unknown effort {e}")),
                None => {}
            }
        }
        // Quoted so a bare budget (`"8000"`) stays a YAML string; `~` clears.
        let value = effort
            .as_ref()
            .map_or_else(|| "~".to_owned(), |e| format!("\"{e}\""));
        let path = self.rt.data_dir.join("config.yaml");
        runtime::write_config_value(&path, section, key, &value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        *field(&mut self.role_efforts.write()) = effort.clone();
        Ok(effort)
    }

    /// 194 D4c/D4d, before the role's model becomes `model`: `None` (its
    /// fallback row) clears the stored effort; a model that does not take it
    /// drops it. Persists `~` and replies whether the live slot must clear —
    /// the caller publishes that ([`Agents::clear_role_effort`]) with its
    /// model, once every write landed; a failed write changes nothing live.
    fn follow_role_model(
        &self,
        model: Option<&Resolved>,
        (section, key, field): RoleEffortKey,
    ) -> Result<bool, String> {
        let mut efforts = self.role_efforts.read().clone();
        let Some(e) = field(&mut efforts).take() else {
            return Ok(false);
        };
        let keeps = model.is_some_and(|r| {
            r.model
                .as_ref()
                .is_none_or(|m| m.validate_effort(&e).is_ok())
        });
        if keeps {
            return Ok(false);
        }
        let path = self.rt.data_dir.join("config.yaml");
        runtime::write_config_value(&path, section, key, "~")
            .map_err(|e| format!("config.yaml: {e}"))?;
        Ok(true)
    }

    /// Publish a role effort [`Agents::follow_role_model`] cleared.
    fn clear_role_effort(&self, (_, _, field): RoleEffortKey) {
        *field(&mut self.role_efforts.write()) = None;
    }

    /// The live value of one role effort.
    fn role_effort(&self, (_, _, field): RoleEffortKey) -> Option<String> {
        let mut efforts = self.role_efforts.read().clone();
        field(&mut efforts).take()
    }
}

impl Message<crate::SetTitleEffort> for Agents {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: crate::SetTitleEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<String>, String> {
        let model = resolved_effort_model(&self.title_model);
        self.set_role_effort(model, TITLE_EFFORT, m.effort)
    }
}

impl Message<crate::GetTitleEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: crate::GetTitleEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.role_effort(TITLE_EFFORT)
    }
}

impl Message<SetPolishModel> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: SetPolishModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        let resolved = match &m.model {
            Some(id) => Some(self.catalog.resolve(id, &*self.configured)?),
            None => None,
        };
        let info = resolved.as_ref().map(ModelInfo::from);
        // 194: every write first (the model, then a dropped effort), then publish.
        let path = self.rt.data_dir.join("config.yaml");
        let value = info.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
        runtime::write_config_value(&path, "voice", "polish_model", value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        let cleared = self.follow_role_model(resolved.as_ref(), POLISH_EFFORT)?;
        *self.polish_model.write().unwrap_or_else(|p| p.into_inner()) = resolved;
        if cleared {
            self.clear_role_effort(POLISH_EFFORT);
        }
        Ok(info)
    }
}

impl Message<GetPolishModel> for Agents {
    type Reply = Option<ModelInfo>;

    async fn handle(
        &mut self,
        _: GetPolishModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<ModelInfo> {
        self.polish_model
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(ModelInfo::from)
    }
}

impl Message<crate::SetPolishEnabled> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: crate::SetPolishEnabled,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        let path = self.rt.data_dir.join("config.yaml");
        let value = if m.enabled { "true" } else { "false" };
        runtime::write_config_value(&path, "voice", "polish_enabled", value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        self.polish_enabled = m.enabled;
        Ok(())
    }
}

impl Message<crate::GetPolishEnabled> for Agents {
    type Reply = bool;

    async fn handle(&mut self, _: crate::GetPolishEnabled, _: &mut Context<Self, bool>) -> bool {
        self.polish_enabled
    }
}

impl Message<crate::SetPolishEffort> for Agents {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: crate::SetPolishEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<String>, String> {
        // Its effective model: polish → title (the session's own when neither).
        let model = resolved_effort_model(&self.polish_model)
            .or_else(|| resolved_effort_model(&self.title_model));
        self.set_role_effort(model, POLISH_EFFORT, m.effort)
    }
}

impl Message<crate::GetPolishEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: crate::GetPolishEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.role_effort(POLISH_EFFORT)
    }
}

/// 153 §9: one `CallKind::Polish` side call on `ModelRole::Polish`, charged to
/// `session` (theuth's desk when `None`), run detached; the reply fails closed
/// to `refused` so the caller keeps the shaped text.
#[cfg(not(target_os = "ios"))]
impl Message<Polish> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<PolishReply, String>>;

    async fn handle(&mut self, m: Polish, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        // 204: the global switch is off → never a model call; the caller keeps its text.
        if !self.polish_enabled {
            if let Some(tx) = tx {
                tx.send(Ok(refused("polish off")));
            }
            return reply;
        }
        // §9.1: the agent reads raw text fine; never a model call.
        let target = if m.destination == voice::Destination::AgentPrompt {
            Err("agent prompt".to_owned())
        } else {
            self.polish_target(m.session).await
        };
        let cfg = self.voice_config();
        let system = polish::polish_system(&cfg, &m.destination);
        let user = polish::polish_user(&m.text, &m.destination);
        tokio::spawn(async move {
            let out = match target {
                Ok((session, actor)) => {
                    let call = SideCall {
                        session,
                        role: ModelRole::Polish,
                        system,
                        user,
                        budget: polish::POLISH_BUDGET,
                        kind: CallKind::Polish,
                    };
                    polish_call(actor, call, |t| polish::check_polish(&m.text, t)).await
                }
                Err(why) => refused(why),
            };
            if let Some(tx) = tx {
                tx.send(Ok(out));
            }
        });
        reply
    }
}

/// 153 §13.6: the spoken instruction is the user message, the selection goes
/// into the system prompt through `voice.rewrite_template`; charged to theuth's desk.
#[cfg(not(target_os = "ios"))]
impl Message<Rewrite> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<PolishReply, String>>;

    async fn handle(&mut self, m: Rewrite, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let target = self.polish_target(None).await;
        let cfg = self.voice_config();
        let system = polish::rewrite_system(&cfg, &m.selection, &m.app, m.thread.as_deref());
        tokio::spawn(async move {
            let out = match target {
                Ok((session, actor)) => {
                    let call = SideCall {
                        session,
                        role: ModelRole::Polish,
                        system,
                        user: m.instruction,
                        budget: polish::POLISH_BUDGET,
                        kind: CallKind::Polish,
                    };
                    polish_call(actor, call, |t| polish::check_rewrite(&m.selection, t)).await
                }
                Err(why) => refused(why),
            };
            if let Some(tx) = tx {
                tx.send(Ok(out));
            }
        });
        reply
    }
}

#[cfg(not(target_os = "ios"))]
impl Agents {
    /// The session a polish call is charged to and runs on: `session`, else
    /// theuth's desk (W-h), resumed from the store when idle. `Err` = why
    /// polish is refused (no desk, external harness, closed, …).
    async fn polish_target(
        &mut self,
        session: Option<SessionId>,
    ) -> Result<(SessionId, ActorRef<Session>), String> {
        let id = match session {
            Some(id) => id,
            None => self
                .store
                .desk_session("theuth")
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "no session".to_owned())?,
        };
        let (id, live) = self
            .session(Some(id), None, None, (None, None))
            .await
            .map_err(|e| e.to_string())?;
        let actor = live.native()?.clone();
        Ok((id, actor))
    }

    /// The live `voice.` section (polish profiles, rewrite template); defaults when unreadable.
    fn voice_config(&self) -> voice::VoiceConfig {
        self.rt
            .section::<voice::VoiceConfig>("voice")
            .unwrap_or_default()
    }
}

#[cfg(not(target_os = "ios"))]
fn refused(why: impl Into<String>) -> PolishReply {
    PolishReply {
        refused: Some(why.into()),
        ..PolishReply::default()
    }
}

/// Ask `actor` the call and shape the answer: `timed out` → `refused: timeout`
/// (§9.5), a provider error → `refused: <error>`, a reply that fails `check` →
/// `refused: <why>`; `ms` and `model` are set whenever the model answered.
#[cfg(not(target_os = "ios"))]
async fn polish_call(
    actor: ActorRef<Session>,
    call: SideCall,
    check: impl FnOnce(&str) -> Result<String, &'static str>,
) -> PolishReply {
    let out = match actor.ask(call).await {
        Ok(r) => r,
        Err(SendError::HandlerError(e)) if e == "timed out" => return refused("timeout"),
        Err(SendError::HandlerError(e)) => return refused(e),
        Err(e) => return refused(e.to_string()),
    };
    let ms = u32::try_from(out.latency.as_millis()).unwrap_or(u32::MAX);
    let model = Some(out.model);
    match check(&out.text) {
        Ok(text) => PolishReply {
            text: Some(text),
            model,
            ms,
            refused: None,
        },
        Err(why) => PolishReply {
            text: None,
            model,
            ms,
            refused: Some(why.to_owned()),
        },
    }
}

impl Agents {
    /// 57 §0.9: validate → write `config.yaml` → swap the live value, so a
    /// failed write leaves the selection as it was.
    fn set_escalate_model(&mut self, model: Option<&str>) -> Result<Option<ModelInfo>, String> {
        let resolved = match model {
            Some(id) => Some(escalate_candidate(&self.catalog, &*self.configured, id)?),
            None => None,
        };
        let info = resolved.as_ref().map(ModelInfo::from);
        let path = self.rt.data_dir.join("config.yaml");
        let value = info.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
        runtime::write_config_value(&path, "agent", "escalate_model", value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        let cleared = self.follow_role_model(resolved.as_ref(), ESCALATE_EFFORT)?;
        *self
            .escalate_model
            .write()
            .unwrap_or_else(|p| p.into_inner()) = resolved;
        if cleared {
            self.clear_role_effort(ESCALATE_EFFORT);
        }
        Ok(info)
    }

    /// The escalation slot and what it resolves to today (57 §0.9: unset →
    /// title model → each session's own model, which is `None` here).
    fn escalate_model(&self) -> EscalateModel {
        let slot = |s: &RwLock<Option<Resolved>>| {
            s.read()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
                .map(ModelInfo::from)
        };
        let model = slot(&self.escalate_model);
        let effective = model.clone().or_else(|| slot(&self.title_model));
        EscalateModel { model, effective }
    }
}

impl Message<SetEscalateModel> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: SetEscalateModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        self.set_escalate_model(m.model.as_deref())
    }
}

impl Message<GetEscalateModel> for Agents {
    type Reply = EscalateModel;

    async fn handle(
        &mut self,
        _: GetEscalateModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> EscalateModel {
        self.escalate_model()
    }
}

impl Message<crate::SetEscalateEffort> for Agents {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: crate::SetEscalateEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<String>, String> {
        // Its effective model: escalate → title (the session's own when neither).
        let model = resolved_effort_model(&self.escalate_model)
            .or_else(|| resolved_effort_model(&self.title_model));
        self.set_role_effort(model, ESCALATE_EFFORT, m.effort)
    }
}

impl Message<crate::GetEscalateEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: crate::GetEscalateEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.role_effort(ESCALATE_EFFORT)
    }
}

impl Agents {
    /// 239: validate → write `config.yaml` → swap the live approval explainer model,
    /// mirroring [`Agents::set_escalate_model`].
    fn set_approval_model(&mut self, model: Option<&str>) -> Result<Option<ModelInfo>, String> {
        let resolved = match model {
            Some(id) => Some(escalate_candidate(&self.catalog, &*self.configured, id)?),
            None => None,
        };
        let info = resolved.as_ref().map(ModelInfo::from);
        let path = self.rt.data_dir.join("config.yaml");
        let value = info.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
        runtime::write_config_value(&path, "agent", "approval_model", value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        let cleared = self.follow_role_model(resolved.as_ref(), APPROVAL_EFFORT)?;
        *self
            .approval_model
            .write()
            .unwrap_or_else(|p| p.into_inner()) = resolved;
        if cleared {
            self.clear_role_effort(APPROVAL_EFFORT);
        }
        Ok(info)
    }

    /// The approval explainer slot and what it resolves to today (239: unset →
    /// title model → each session's own model, which is `None` here).
    fn approval_model(&self) -> crate::ApprovalModel {
        let slot = |s: &RwLock<Option<Resolved>>| {
            s.read()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
                .map(ModelInfo::from)
        };
        let model = slot(&self.approval_model);
        let effective = model.clone().or_else(|| slot(&self.title_model));
        crate::ApprovalModel { model, effective }
    }
}

impl Message<crate::SetApprovalModel> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: crate::SetApprovalModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        self.set_approval_model(m.model.as_deref())
    }
}

impl Message<crate::GetApprovalModel> for Agents {
    type Reply = crate::ApprovalModel;

    async fn handle(
        &mut self,
        _: crate::GetApprovalModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> crate::ApprovalModel {
        self.approval_model()
    }
}

impl Message<crate::SetApprovalEffort> for Agents {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: crate::SetApprovalEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<String>, String> {
        // Its effective model: approval → title (the session's own when neither).
        let model = resolved_effort_model(&self.approval_model)
            .or_else(|| resolved_effort_model(&self.title_model));
        self.set_role_effort(model, APPROVAL_EFFORT, m.effort)
    }
}

impl Message<crate::GetApprovalEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: crate::GetApprovalEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.role_effort(APPROVAL_EFFORT)
    }
}

impl Message<crate::SetKnowledgeHarvesterModel> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: crate::SetKnowledgeHarvesterModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        let resolved = match &m.model {
            Some(id) => Some(self.catalog.resolve(id, &*self.configured)?),
            None => None,
        };
        let info = resolved.as_ref().map(ModelInfo::from);
        // 194: every write first (the model, then a dropped effort), then publish.
        let path = self.rt.data_dir.join("config.yaml");
        let value = info.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
        runtime::write_config_value(&path, "agent", "knowledge_harvester_model", value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        let cleared = self.follow_role_model(resolved.as_ref(), KNOWLEDGE_HARVESTER_EFFORT)?;
        *self
            .knowledge_harvester_model
            .write()
            .unwrap_or_else(|p| p.into_inner()) = resolved;
        if cleared {
            self.clear_role_effort(KNOWLEDGE_HARVESTER_EFFORT);
        }
        Ok(info)
    }
}

impl Message<crate::GetKnowledgeHarvesterModel> for Agents {
    type Reply = Option<ModelInfo>;

    async fn handle(
        &mut self,
        _: crate::GetKnowledgeHarvesterModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<ModelInfo> {
        self.knowledge_harvester_model
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(ModelInfo::from)
    }
}

impl Message<crate::SetKnowledgeHarvesterEffort> for Agents {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: crate::SetKnowledgeHarvesterEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<String>, String> {
        let model = resolved_effort_model(&self.knowledge_harvester_model);
        self.set_role_effort(model, KNOWLEDGE_HARVESTER_EFFORT, m.effort)
    }
}

impl Message<crate::GetKnowledgeHarvesterEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: crate::GetKnowledgeHarvesterEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.role_effort(KNOWLEDGE_HARVESTER_EFFORT)
    }
}

impl Agents {
    /// A session's own knowledge harvester, validated: the id resolves (stored
    /// as the catalog id) and takes the effort; no model = the default, no effort.
    fn validated_knowledge_harvester(
        &self,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<crate::SessionKnowledgeHarvester, String> {
        let trimmed = |s: Option<String>| s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let Some(id) = trimmed(model) else {
            return Ok(crate::SessionKnowledgeHarvester::default());
        };
        let resolved = self.catalog.resolve(&id, &*self.configured)?;
        let effort = trimmed(effort);
        if let Some(e) = &effort {
            match &resolved.model {
                Some(m) => m.validate_effort(e)?,
                None if effort_of(e).is_none() => return Err(format!("unknown effort {e}")),
                None => {}
            }
        }
        Ok(crate::SessionKnowledgeHarvester {
            model: Some(resolved.id),
            effort,
        })
    }
}

impl Message<crate::SetSessionKnowledgeHarvester> for Agents {
    type Reply = Result<crate::SessionKnowledgeHarvester, String>;

    async fn handle(
        &mut self,
        m: crate::SetSessionKnowledgeHarvester,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        let pick = self.validated_knowledge_harvester(m.model, m.effort)?;
        self.store_for(m.session)
            .set_session_knowledge_harvester(m.session, &pick)
            .await
            .map_err(|e| format!("{e:#}"))?;
        self.rt
            .publish(AgentEvent::KnowledgeHarvesterChanged {
                session: m.session,
                harvester: pick.clone(),
            })
            .await;
        Ok(pick)
    }
}

impl Message<crate::SessionKnowledgeHarvesterOf> for Agents {
    type Reply = Result<crate::SessionKnowledgeHarvester, String>;

    async fn handle(
        &mut self,
        m: crate::SessionKnowledgeHarvesterOf,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        self.store_for(m.session)
            .session_knowledge_harvester(m.session)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

/// 57 §2 `SideCall` from another plugin: forwarded to the session's actor,
/// which resolves the role and runs the call detached; the supervisor never
/// waits on the provider. An external (ACP) session has no model of ours.
impl Message<SideCall> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<SideReply, String>>;

    async fn handle(&mut self, m: SideCall, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let allowed_while_paused = self.rt.is_owner_driven(m.session)
            && crate::loop_::side_call_allowed_while_paused(m.kind);
        if self.rt.is_paused_all() && !allowed_while_paused {
            if let Some(tx) = tx {
                tx.send(Err(runtime::PAUSED_ERROR.to_owned()));
            }
            return reply;
        }
        let actor = self.side_target(m.session);
        tokio::spawn(async move {
            let out = match actor {
                Ok(a) => a.ask(m).await.map_err(|e| e.to_string()),
                Err(e) => Err(e),
            };
            if let Some(tx) = tx {
                tx.send(out);
            }
        });
        reply
    }
}

/// 245: one-shot `invoke` side call forwarded to the session's actor, which
/// bounds concurrency via its per-session semaphore and runs detached.
impl Message<crate::loop_::InvokeSideCall> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<SideReply, String>>;

    async fn handle(
        &mut self,
        m: crate::loop_::InvokeSideCall,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let allowed_while_paused = self.rt.is_owner_driven(m.session)
            && crate::loop_::side_call_allowed_while_paused(CallKind::Invoke);
        if self.rt.is_paused_all() && !allowed_while_paused {
            if let Some(tx) = tx {
                tx.send(Err(runtime::PAUSED_ERROR.to_owned()));
            }
            return reply;
        }
        let actor = self.side_target(m.session);
        tokio::spawn(async move {
            let out = match actor {
                Ok(a) => a.ask(m).await.map_err(|e| e.to_string()),
                Err(e) => Err(e),
            };
            if let Some(tx) = tx {
                tx.send(out);
            }
        });
        reply
    }
}

impl Agents {
    /// Resolve `id` through the catalog and refuse a provider without
    /// credentials — the check behind [`SetSubagentModel`] and [`ResolveModel`]
    /// (148 R4). An unknown id under a keyed provider passes through.
    fn resolve_keyed(&self, id: &str) -> Result<Resolved, String> {
        let r = self.catalog.resolve(id, &*self.configured)?;
        if let Some(p) = &r.provider
            && !(self.configured)(Catalog::adapter(p))
        {
            return Err(format!("provider `{p}` has no credentials"));
        }
        Ok(r)
    }
}

impl Message<ResolveModel> for Agents {
    type Reply = Result<ModelInfo, String>;

    async fn handle(
        &mut self,
        m: ResolveModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<ModelInfo, String> {
        self.resolve_keyed(&m.model).map(|r| ModelInfo::from(&r))
    }
}

impl Agents {
    /// 194 D4b: `effort` against the catalog entry `model` resolves to
    /// (`None`, or an unknown id: only that the word is an effort).
    fn check_effort(&self, model: Option<&str>, effort: &str) -> Result<(), String> {
        let known = model.and_then(|m| self.catalog.resolve(m, &*self.configured).ok());
        crate::endless::pump::check_effort(known.as_ref().and_then(|r| r.model.as_ref()), effort)
    }
}

/// 194 D4b: [`crate::lifecycle::model_meta`] — [`ResolveModel`] without the credentials check;
/// `None` without a catalog row (what `SetEffort` then accepts: any known word).
impl Message<crate::lifecycle::ModelMeta> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: crate::lifecycle::ModelMeta,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        let r = self.catalog.resolve(&m.model, &*self.configured)?;
        Ok(r.model.is_some().then(|| ModelInfo::from(&r)))
    }
}

impl Message<SideCallable> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: SideCallable, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if self.rt.is_paused_all() && !self.rt.is_owner_driven(m.session) {
            return Err(runtime::PAUSED_ERROR.to_owned());
        }
        self.side_target(m.session).map(drop)
    }
}

impl Agents {
    /// The native session actor a [`SideCall`] for `session` runs on, or the
    /// text it fails with (an ACP session has no model of ours).
    fn side_target(&self, session: SessionId) -> Result<ActorRef<Session>, String> {
        match self.sessions.get(&session).map(|l| &l.actor) {
            Some(LiveActor::Native(a)) => Ok(a.clone()),
            #[cfg(not(target_os = "ios"))]
            Some(LiveActor::Acp(_)) => Err("session runs on an external harness".to_owned()),
            None => Err(format!("no live session {session}")),
        }
    }
}

impl Message<SetSubagentModel> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: SetSubagentModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        let resolved = match &m.model {
            Some(id) => Some(self.resolve_keyed(id)?),
            None => None,
        };
        let info = resolved.as_ref().map(ModelInfo::from);
        // 194 D4c/d: "Same as new sessions" clears the subagent effort too; a
        // model that does not take it drops it. R1: first, so a failed write
        // changes nothing.
        if let Some(e) = self.subagent_effort()
            && info
                .as_ref()
                .is_none_or(|i| self.check_effort(Some(&i.id), &e).is_err())
        {
            self.store_subagent_effort(None)?;
        }
        *self
            .subagent_model
            .write()
            .unwrap_or_else(|p| p.into_inner()) = resolved;
        let path = self.rt.data_dir.join("config.yaml");
        let value = info.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
        if let Err(e) =
            runtime::write_nested_config_value(&path, "agent", "subagents", "model", value)
        {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(info)
    }
}

impl Message<SetSubagentEffort> for Agents {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: SetSubagentEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<String>, String> {
        // 194 D4b: checked against the effective subagent model.
        if let Some(e) = &m.effort {
            let model = self
                .subagent_model_id()
                .unwrap_or_else(|| self.default_model.clone());
            self.check_effort(Some(&model), e)?;
        }
        self.store_subagent_effort(m.effort.clone())?;
        Ok(m.effort)
    }
}

impl Message<GetSubagentEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: GetSubagentEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.subagent_effort()
    }
}

impl Message<ValidateEffort> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: ValidateEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.check_effort(m.model.as_deref(), &m.effort)
    }
}

impl Message<GetSubagentModel> for Agents {
    type Reply = Option<ModelInfo>;

    async fn handle(
        &mut self,
        _: GetSubagentModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<ModelInfo> {
        self.subagent_model
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(ModelInfo::from)
    }
}

impl Agents {
    /// The subagent default model's id for the system prompt, if set.
    fn subagent_model_id(&self) -> Option<String> {
        self.subagent_model
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|r| r.id.clone())
    }

    /// The live subagent default effort, if set.
    fn subagent_effort(&self) -> Option<String> {
        self.subagent_effort
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// 194 row 3: persist `agent.subagents.effort` (quoted so a bare budget stays a
    /// string; `~` clears), then swap the live value. R1: a failed write is the
    /// caller's `Err` and leaves the live value alone.
    fn store_subagent_effort(&self, effort: Option<String>) -> Result<(), String> {
        let value = effort
            .as_deref()
            .map_or_else(|| "~".to_owned(), |e| format!("\"{e}\""));
        let path = self.rt.data_dir.join("config.yaml");
        runtime::write_nested_config_value(&path, "agent", "subagents", "effort", &value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        *self
            .subagent_effort
            .write()
            .unwrap_or_else(|p| p.into_inner()) = effort;
        Ok(())
    }
}

impl Agents {
    /// [`SetVisionModel`] (52 §3.1): validate, persist, then swap — a rejected
    /// id or a failed config write leaves the live selection untouched.
    fn set_vision_model(&mut self, model: Option<&str>) -> Result<Option<ModelInfo>, String> {
        let resolved = match model {
            Some(id) => {
                let r = vision_candidate(&self.catalog, &*self.configured, id)?;
                let provider = r.provider.as_deref().unwrap_or_default();
                if !(self.configured)(Catalog::adapter(provider)) {
                    return Err(format!(
                        "provider `{provider}` is not configured; add a key, log in, or add a custom provider first"
                    ));
                }
                Some(r)
            }
            None => None,
        };
        let info = resolved.as_ref().map(ModelInfo::from);
        let path = self.rt.data_dir.join("config.yaml");
        let value = info.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
        runtime::write_config_value(&path, "agent", "vision_model", value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        let cleared = self.follow_role_model(resolved.as_ref(), VISION_EFFORT)?;
        *self.vision_model.write().unwrap_or_else(|p| p.into_inner()) = resolved;
        // read-file-images §3: a (re)chosen fallback gets a fresh chance everywhere.
        crate::vision::fallback_changed();
        self.vision_error = None;
        if cleared {
            self.clear_role_effort(VISION_EFFORT);
        }
        Ok(info)
    }
}

impl Message<SetVisionModel> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: SetVisionModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        self.set_vision_model(m.model.as_deref())
    }
}

impl Message<GetVisionModel> for Agents {
    type Reply = Option<ModelInfo>;

    async fn handle(
        &mut self,
        _: GetVisionModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<ModelInfo> {
        self.vision_model
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(ModelInfo::from)
    }
}

impl Message<crate::SetVisionEffort> for Agents {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: crate::SetVisionEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<String>, String> {
        let model = resolved_effort_model(&self.vision_model);
        self.set_role_effort(model, VISION_EFFORT, m.effort)
    }
}

impl Message<crate::GetVisionEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: crate::GetVisionEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.role_effort(VISION_EFFORT)
    }
}

impl Message<Harvest> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<knowledge::HarvestResult, String>>;

    async fn handle(&mut self, m: Harvest, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let actor = match self
            .actor(m.session)
            .await
            .and_then(|a| a.native().cloned())
        {
            Ok(actor) => actor,
            Err(e) => {
                tx.send(Err(e));
                return reply;
            }
        };
        // Off the mailbox for the same reason as `Compact`: the harvest is a
        // model call and may ask us back.
        tokio::spawn(async move {
            tx.send(actor.ask(HarvestNow).await.map_err(|e| e.to_string()));
        });
        reply
    }
}

/// 238 D9: a desk stream (`SessionKind::Stream`) shares its parent desk's
/// subagent depth budget (`depth.saturating_sub(1)`).
pub(crate) fn effective_depth(depth: u8, kind: SessionKind) -> u8 {
    if kind == SessionKind::Stream {
        depth.saturating_sub(1)
    } else {
        depth
    }
}

/// Whether a session at raw `depth` and `kind` may spawn subagents under
/// `agent.subagents.max_depth`.
pub(crate) fn can_spawn(depth: u8, kind: SessionKind, max_depth: u8) -> bool {
    effective_depth(depth, kind) < max_depth
}

/// `ask` → `Result<Option<u8>, String>`: `None` when `session` may spawn
/// subagents, or `Some(max_depth)` when it is at or above `agent.subagents.max_depth`.
pub(crate) struct SpawnLimit(pub SessionId);

impl Agents {
    /// Check whether `session` may spawn subagents under `agent.subagents.max_depth`
    /// (applying the 238 D9 stream exemption). Returns `(allowed, raw_depth, max_depth)`.
    pub(crate) async fn check_can_spawn(
        &self,
        session: SessionId,
    ) -> Result<(bool, u8, u8), String> {
        let depth = self
            .store_for(session)
            .depth(session)
            .await
            .map_err(|e| e.to_string())?;
        let kind = match self.sessions.get(&session).map(|l| l.kind) {
            Some(k) => k,
            None => self
                .store_for(session)
                .session(session)
                .await
                .ok()
                .flatten()
                .map(|r| r.kind)
                .unwrap_or_default(),
        };
        let max_depth = self.cfg.subagents.max_depth;
        Ok((can_spawn(depth, kind, max_depth), depth, max_depth))
    }
}

impl Message<SpawnLimit> for Agents {
    type Reply = Result<Option<u8>, String>;

    async fn handle(
        &mut self,
        SpawnLimit(session): SpawnLimit,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (allowed, _, max_depth) = self.check_can_spawn(session).await?;
        Ok((!allowed).then_some(max_depth))
    }
}

impl Message<SpawnChild> for Agents {
    type Reply = Result<(String, SessionId, Option<String>), String>;

    async fn handle(&mut self, m: SpawnChild, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        // 183 Z3-R4: a contact session spawns nothing, native or external, whatever its
        // allowlist says: a child is not a contact session itself (a turn's allowlist is the
        // turn's own session's), so it would carry the owner's tools back to the contact. The
        // supervisor's own record answers for inboxes (a registry that cannot answer does not
        // open the door); the registry for a contact turn in the spawner's session.
        let registry = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR).unwrap_or_default();
        let turn_contact = match &registry {
            Some(reg) => reg
                .ask(::tools::ContactScoped(m.parent))
                .await
                .unwrap_or(false),
            None => false,
        };
        if turn_contact || self.under_inbox(m.parent) {
            return Err("subagents are not available to a contact".into());
        }
        // 51 §4.1: nothing of a private tree leaves the process.
        if m.agent.is_some() && self.private_member.contains_key(&m.parent) {
            return Err("remote agents are unavailable in a private session".into());
        }
        let (allowed, depth, _) = self.check_can_spawn(m.parent).await?;
        if !allowed {
            return Err(format!("subagents are not available at depth {depth}"));
        }
        // 67 §8: `agent` is `[<harness>@]<engine>`; a mesh engine may be
        // named by its id prefix and is stored under its node name. A node
        // resolves `model` against its own catalog and enforces `tools`
        // itself; an external harness (here or on a node) takes `model` and
        // `effort` through its config options (75 §8: an effort it does not
        // list fails the spawn naming the list) and reads the ceiling only
        // as the first line of its brief.
        let m = SpawnChild {
            agent: m
                .agent
                .and_then(|a| crate::peers::canonical_agent(&self.nodes, &a)),
            ..m
        };
        let (harness, engine) = match m.agent.as_deref() {
            Some(a) => crate::peers::parse_agent(a)?,
            None => (None, ""),
        };
        let node = m.agent.is_some() && self.nodes.read().is_ok_and(|n| n.contains_key(engine));
        let external = harness.is_some() || (m.agent.is_some() && !node);
        // 183 Z3-R2 (M4): the spawner's ceiling right now — its own, an ancestor's — becomes a
        // native child's own cap (it never outlives it uncapped).
        let ceiling = match &registry {
            Some(reg) => reg
                .ask(::tools::EffectiveCap(m.parent))
                .await
                .ok()
                .flatten(),
            None => None,
        };
        let m = SpawnChild {
            cap: child_cap(m.cap, ceiling, external),
            ..m
        };
        if let Some(model) = &m.model
            && m.agent.is_none()
        {
            let r = self.catalog.resolve(model, &*self.configured)?;
            if let Some(p) = &r.provider
                && !(self.configured)(Catalog::adapter(p))
            {
                return Err(format!(
                    "provider `{p}` has no credentials; list_models shows what is available"
                ));
            }
        }
        // The harness's own value list is the truth for an external harness.
        if let Some(e) = &m.effort
            && !external
            && e != "default"
            && effort_of(e).is_none()
        {
            return Err(format!(
                "unknown effort `{e}`; use low|medium|high|off|default or a token budget"
            ));
        }
        // Per-agent limits: enforce max_live_children, max_live_children_agent, and max_spawns_per_hour before creating the child.
        let limit_gate = self.limit_gate.read().clone();
        let spawn_lineage = if let Some(gate) = &limit_gate {
            let lineage = self.lineage_of(m.parent).await;
            let live = self.all_live_children(m.parent).await;
            if let LimitDecision::Refuse(reason) = gate.check_spawn(m.parent, &lineage, &live).await
            {
                return Err(reason);
            }
            Some(lineage)
        } else {
            None
        };
        let id = SessionId::new();
        let base = m.name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| {
            let b = id.0.as_bytes();
            format!(
                "{}-{}",
                ADJECTIVES[b[14] as usize % ADJECTIVES.len()],
                NOUNS[b[15] as usize % NOUNS.len()]
            )
        });
        let mut name = base.clone();
        let mut n = 1;
        while self
            .store_for(m.parent)
            .child_by_name(m.parent, &name)
            .await
            .map_err(|e| e.to_string())?
            .is_some()
        {
            n += 1;
            name = format!("{base}-{n}");
        }
        let agent_name = m.agent.clone();
        self.session(
            Some(id),
            Some((m.parent, &name)),
            m.agent.map(|a| (a, m.cwd, m.cap, m.skills)),
            (m.model.as_deref(), m.effort.as_deref()),
        )
        .await
        .map_err(|e| format!("{e:#}"))?;
        // Round 5: spawned children (native and external ACP) inherit the parent's
        // owner-driven mark so the whole owner-driven subtree runs while paused.
        self.rt.pause_all_gate().inherit_owner_driven(m.parent, id);
        if let (Some(gate), Some(lineage)) = (&limit_gate, &spawn_lineage) {
            gate.record_spawned_child(lineage, id);
            gate.record_spawn_brief(m.parent, lineage, &m.task);
        }
        if agent_name.is_none() {
            let retention = if self.private_member.contains_key(&m.parent) {
                Retention::Private
            } else {
                Retention::Durable
            };
            let memory = self.resolve_subagent_memory(retention);
            self.apply_durable_memory(id, memory).await?;
        }
        if let (Some(_), Some(model)) = (&agent_name, &m.model) {
            self.requested_models.insert(id, model.clone());
        }
        if m.progress {
            self.child_delivery.entry(id).or_default().progress = true;
        }
        // 139 §7.4 (W3): the parent's `waits(child_result)` row.
        child_waits::child_spawned(self, m.parent, id, &m.call_id, agent_name.as_deref()).await;
        // Next to `inherit_approvals` in spirit: the ceiling is on the
        // registry before the child's first `ListTools`.
        if let Some(cap) = m.cap {
            self.install_cap(id, cap).await;
        }
        // 245 Ruling 6: subagent gets its parent's effective frozen loadout or narrower,
        // NEVER wider (intersect with parent's frozen loadout before child's first ListTools).
        {
            let now_ms = chrono::Utc::now().timestamp_millis();
            let parent_loadout = self.effective_loadout_of(m.parent).await;
            let child_req = tools::SessionLoadout::everything(now_ms);
            let effective = parent_loadout.intersect(&child_req, now_ms);
            if let Err(e) = self.store_for(id).save_session_loadout(id, &effective).await {
                tracing::warn!(child = %id, "save child loadout: {e:#}");
            }
            if let Some(reg) = &registry {
                let _ = reg
                    .ask(tools::SetLoadout {
                        session: id,
                        loadout: Some(effective),
                    })
                    .await;
            }
        }
        // The roster's model (and harness) at once, so the parent's row needs no reload.
        let model = match self.store_for(m.parent).session(id).await {
            Ok(Some(row)) => Some(view::effective_model(&row, self.requested_models.get(&id)))
                .filter(|m| !m.is_empty()),
            _ => None,
        };
        self.rt
            .publish(AgentEvent::SubagentSpawned {
                parent: m.parent,
                child: id,
                name: name.clone(),
                cap: m.cap,
                agent: agent_name.clone(),
                model,
            })
            .await;
        // Spawned by a turn an A2A request scope owns (50 §6.3): the child
        // is that scope's work — explicitly, from the spawning turn, never
        // from whatever task happens to be active in the parent — until
        // `child_finished` settles the `child:<id>` row.
        if let Some(scope) = self.network_turn_scope(m.parent) {
            self.network_bind_work(scope, &format!("child:{id}")).await;
            self.owned_children.insert(
                id,
                OwnedChild {
                    scope,
                    cancelled: false,
                },
            );
        }
        // The child's initial assignment is admitted now, before the permit
        // wait: a child queued behind the cap already counts (47 §3.2), and
        // it opens the child's own reminder budget (`External`).
        let ticket = self.ledger.admit(id, InputOrigin::External, None);
        // Not enforceable on an external harness: the ceiling is the first
        // line of its brief instead (67 §8).
        let text = match m.cap.filter(|_| external) {
            Some(cap) => format!("Limits: tools {cap}\n{}", m.task),
            None => m.task,
        };
        // 01 §2.6: the pool of the spawning tree — external for children
        // another harness or engine executes, native for ours.
        let pool = if external || node {
            Pool::External
        } else {
            Pool::Native
        };
        let root = self
            .store_for(m.parent)
            .root_of(m.parent)
            .await
            .unwrap_or(m.parent);
        let permits = self.tree_pools(root).get(pool).clone();
        let me = ctx.actor_ref().clone();
        if let Ok(permit) = permits.clone().try_acquire_owned() {
            let permit = SpawnPermit {
                pool,
                root,
                _permit: permit,
            };
            self.start_child_turn(id, Some(permit), text, ticket, Some(me))
                .await;
            return Ok((name, id, None));
        }
        // Every slot is busy: the brief waits, and the parent is told.
        let notice = self.queued_notice(pool, root, &permits);
        let abort = tokio::spawn(async move {
            let Ok(permit) = permits.acquire_owned().await else {
                return;
            };
            let _ = me
                .tell(StartChildTurn {
                    child: id,
                    permit: SpawnPermit {
                        pool,
                        root,
                        _permit: permit,
                    },
                })
                .await;
        })
        .abort_handle();
        self.queued.insert(
            id,
            QueuedSpawn {
                abort,
                ticket,
                text,
                pool,
                root,
                since: Instant::now(),
                held: Vec::new(),
            },
        );
        Ok((name, id, Some(notice)))
    }
}

impl Message<StartChildTurn> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: StartChildTurn, ctx: &mut Context<Self, Self::Reply>) {
        let child = m.child;
        // Dropped meanwhile (stopped, closed, deleted; its ticket and work
        // settled then): the permit goes back untouched.
        let Some(q) = self.queued.remove(&child) else {
            return;
        };
        let waited = q.since.elapsed().as_secs();
        if waited > 300 {
            tracing::warn!(child = %child, pool = q.pool.name(), root = %short_id(q.root), waited, "queued child started");
        } else {
            tracing::info!(child = %child, pool = q.pool.name(), root = %short_id(q.root), waited, "queued child started");
        }
        let me = ctx.actor_ref().clone();
        self.start_child_turn(child, Some(m.permit), q.text, q.ticket, Some(me))
            .await;
        self.replay(child, q.held).await;
    }
}

/// The first eight hex digits of a session id, as log lines name a tree.
fn short_id(id: SessionId) -> String {
    id.to_string()[..8].to_owned()
}

impl Agents {
    /// The two child-work pools of the tree rooted at `root` (01 §2.6),
    /// created at the configured sizes on first use.
    fn tree_pools(&mut self, root: SessionId) -> &TreePools {
        let cfg = &self.cfg.subagents;
        self.pools
            .entry(root)
            .or_insert_with(|| TreePools::new(cfg))
    }

    /// The `spawn_subagent` line telling the parent its child waits (01 §2.6).
    fn queued_notice(&self, pool: Pool, root: SessionId, permits: &Semaphore) -> String {
        let cap = match pool {
            Pool::Native => self.cfg.subagents.max_concurrent,
            Pool::External => self.cfg.subagents.max_concurrent_external,
        }
        .max(1);
        let held = cap.saturating_sub(permits.available_permits());
        let mut running: Vec<(DateTime<Utc>, &str)> = self
            .child_turns
            .iter()
            .filter(|(_, ct)| {
                ct.permit
                    .as_ref()
                    .is_some_and(|p| p.pool == pool && p.root == root)
            })
            .filter_map(|(id, ct)| {
                let (_, name) = self.sessions.get(id)?.parent.as_ref()?;
                Some((ct.started_at, name.as_str()))
            })
            .collect();
        running.sort();
        let running = running
            .iter()
            .take(5)
            .map(|(at, name)| format!("{name} since {}", at.format("%H:%M")))
            .collect::<Vec<_>>()
            .join(", ");
        let running = if running.is_empty() {
            String::new()
        } else {
            format!(" (running: {running})")
        };
        tracing::info!(
            pool = pool.name(),
            root = %short_id(root),
            held = %format!("{held}/{cap}"),
            "child queued"
        );
        format!(
            "Queued: all {cap} {} child slots of this orchestrator are busy{running}; it starts when one frees. Messages you send it are delivered after its brief.",
            pool.name()
        )
    }

    /// Route a child's brief as its first turn under `permit` (`None`: a
    /// human promoted it, 01 §2.6) and start the `max_runtime_secs` timer.
    /// A child closed meanwhile, or whose owning scope was cancelled
    /// ([`Self::claim_child_turn`]), gets nothing: its ticket is released.
    async fn start_child_turn(
        &mut self,
        child: SessionId,
        permit: Option<SpawnPermit>,
        text: String,
        ticket: InputTicket,
        me: Option<ActorRef<Agents>>,
    ) {
        if self.closing.contains(&child) {
            self.ledger.release(child, ticket);
            self.network_input_dropped(ticket).await;
            self.recheck_suppressed_for(child).await;
            return;
        }
        let Ok(scope) = self.claim_child_turn(child, ticket).await else {
            return;
        };
        // Master kill switch (`pause_all`): hold child briefs durably for non-owner
        // trees without sending OpenerContext, starting a turn, prompting ACP, or
        // arming the cap timer. Children spawned by an owner-driven tree inherit
        // `is_owner_driven(child)` and run normally.
        let owner_child = self.rt.is_owner_driven(child);
        if self.rt.is_paused_all() && !owner_child {
            self.hold_while_paused(
                child,
                Held::Routed {
                    id: None,
                    text,
                    files: Vec::new(),
                    channel: None,
                    ticket,
                    scope,
                    defer: false,
                    origin: Some(crate::InputOrigin::Harness),
                },
            );
            self.arm_child_turn(child, permit, chrono::Duration::zero(), None);
            return;
        }
        // 137 R1-D1: a native child of an endless parent opens with the
        // parent's view before its brief (its prompt says so, R1-D1 note).
        if let Some(Live {
            actor: LiveActor::Native(actor),
            parent: Some((parent, _)),
            ..
        }) = self.sessions.get(&child)
            && self.endless.active(*parent)
        {
            let (actor, parent) = (actor.clone(), *parent);
            let blocks = crate::endless_ext::render_snapshot(&self.endless, parent).await;
            if !blocks.is_empty() {
                let _ = actor
                    .tell(crate::loop_::OpenerContext(
                        blocks.into_iter().map(|b| b.text).collect(),
                    ))
                    .await;
            }
        }
        let _ = self
            .route(
                child,
                None,
                text,
                Vec::new(),
                None,
                ticket,
                scope,
                false,
                owner_child,
                Some(crate::InputOrigin::Harness),
            )
            .await;
        // 179: a brief a pause held starts no turn yet — the permit is kept,
        // the cap's timer is armed when the turn really starts (`turn_began`),
        // so the paused time never counts.
        let me = match self.paused_root(child).await {
            Some(_) => None,
            None => me.or_else(|| ActorRef::<Agents>::lookup(AGENT_ACTOR).ok().flatten()),
        };
        self.arm_child_turn(child, permit, chrono::Duration::zero(), me);
    }

    /// A turn of `session` began (`TurnStarted`) or was resumed after a
    /// restart (`TurnResumed`: `resumed` = its turn and `interrupted_at`).
    /// 178 W1: every child turn is capped — native and ACP, spawn, follow-up
    /// or resumed — with what is left of `max_runtime_secs` after the run
    /// time the journal shows before the restart (downtime never counts).
    async fn turn_began(
        &mut self,
        session: SessionId,
        resumed: Option<(TurnId, DateTime<Utc>)>,
        me: ActorRef<Agents>,
    ) {
        self.running.insert(session);
        self.display_activity.clear_stopped(session);
        let live = self.sessions.get(&session);
        let child = live.is_some_and(|l| l.parent.is_some());
        // 178 F1: an ACP prompt's run clock lives here (its journal turn is
        // the supervisor's); the drain reads it for the `suspended` row.
        #[cfg(not(target_os = "ios"))]
        let acp_ran = if matches!(live.map(|l| &l.actor), Some(LiveActor::Acp(_))) {
            self.acp_run_clock(session).await
        } else {
            0
        };
        #[cfg(target_os = "ios")]
        let acp_ran = 0;
        if child
            && self
                .child_turns
                .get(&session)
                .is_none_or(|ct| ct.timer.is_none())
        {
            let ran_ms = match resumed {
                Some((turn, at)) => self
                    .store_for(session)
                    .turn_run_ms(session, turn, Some(at))
                    .await
                    .unwrap_or_else(|e| {
                        tracing::warn!(session = %session, "178: child run time unknown: {e:#}");
                        0
                    }),
                None => acp_ran,
            };
            let ran = crate::durability::ran_delta(ran_ms);
            self.arm_child_turn(session, None, ran, Some(me));
        }
        // 155 §5.3: a turn starting ends `idle`/`done`.
        self.check_peer_waits(session).await;
        self.emit_activity_changed(session).await;
    }

    /// 178 F1: start the run clock of the ACP session's open journal turn
    /// (146 D9: one per prompt, kept open across a restart and respawned on)
    /// from the run time its journal holds; returns that run time (ms).
    #[cfg(not(target_os = "ios"))]
    async fn acp_run_clock(&self, session: SessionId) -> u64 {
        let store = self.store_for(session);
        let turn = match store.open_turn(session).await {
            Ok(Some((turn, _))) => turn,
            Ok(None) => return 0,
            Err(e) => {
                tracing::warn!(session = %session, "178: ACP open turn unknown: {e:#}");
                return 0;
            }
        };
        let ran = store
            .turn_run_ms(session, turn, None)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(session = %session, "178: ACP run time unknown: {e:#}");
                0
            });
        crate::durability::run_clock::start(session, turn, ran);
        ran
    }

    /// The one arming point of a child turn's `max_runtime_secs` timer
    /// (178 W1): a turn that already has a timer keeps it; otherwise the
    /// timer gets [`crate::durability::remaining_run`] after `ran`, and
    /// `started_at` is `now - ran` so status shows the turn's true age.
    fn arm_child_turn(
        &mut self,
        child: SessionId,
        permit: Option<SpawnPermit>,
        ran: chrono::Duration,
        me: Option<ActorRef<Agents>>,
    ) {
        let cap = Duration::from_secs(self.cfg.subagents.max_runtime_secs);
        let budget = crate::durability::remaining_run(cap, ran);
        self.arms += 1;
        let arm = self.arms;
        let ct = self.child_turns.entry(child).or_insert_with(|| ChildTurn {
            permit: None,
            timer: None,
            arm: 0,
            started_at: Utc::now().checked_sub_signed(ran).unwrap_or_else(Utc::now),
        });
        if permit.is_some() {
            ct.permit = permit;
        }
        if ct.timer.is_none() && me.is_some() {
            ct.arm = arm;
            // 179: an entry kept timer-less while a pause held the brief
            // counts from now, not from the spawn.
            ct.started_at = Utc::now().checked_sub_signed(ran).unwrap_or_else(Utc::now);
            ct.timer = me.map(|me| runtime_timer(child, arm, me, budget));
        }
        if !ran.is_zero() {
            tracing::info!(session = %child, ran_secs = ran.num_seconds(), budget_secs = budget.as_secs(), "178: resumed child turn capped with its remaining run time");
        }
    }
}

/// The `max_runtime_secs` timer of one child turn (arm `arm`):
/// [`ChildTimedOut`] after `after` unless aborted when the turn ends.
fn runtime_timer(child: SessionId, arm: u64, me: ActorRef<Agents>, after: Duration) -> AbortHandle {
    tokio::spawn(async move {
        tokio::time::sleep(after).await;
        let _ = me.tell(ChildTimedOut(child, arm)).await;
    })
    .abort_handle()
}

impl Agents {
    /// A human input reaches a queued child (01 §2.6): the permit wait is
    /// abandoned and the brief runs now, permit-free, as a human-opened
    /// turn. Returns the inputs held for the child, for [`Self::replay`]
    /// after the human's text.
    async fn promote(&mut self, child: SessionId) -> Vec<Held> {
        let Some(q) = self.queued.remove(&child) else {
            return Vec::new();
        };
        q.abort.abort();
        tracing::info!(child = %child, pool = q.pool.name(), root = %short_id(q.root), waited = q.since.elapsed().as_secs(), "queued child promoted by human input");
        self.start_child_turn(child, None, q.text, q.ticket, None)
            .await;
        q.held
    }

    /// Route the inputs held for a once-queued child, in arrival order and
    /// with their original flags, after its brief.
    async fn replay(&mut self, child: SessionId, held: Vec<Held>) {
        let owner_child = self.rt.is_owner_driven(child);
        for h in held {
            if self.rt.is_paused_all() && !owner_child {
                self.hold_while_paused(child, h);
                continue;
            }
            match h {
                Held::Routed {
                    id,
                    text,
                    files,
                    channel,
                    ticket,
                    scope,
                    defer,
                    origin,
                } => {
                    let _ = self
                        .route(
                            child,
                            id,
                            text,
                            files,
                            channel,
                            ticket,
                            scope,
                            defer,
                            owner_child,
                            origin,
                        )
                        .await;
                }
                Held::Quiet {
                    text,
                    files,
                    from,
                    raw_text,
                } => {
                    // 179 D6: if the recipient's tree is still individually paused after a global
                    // `pause_all` release, move the item into that agent's own hold.
                    if let Some(root) = self.paused_root(child).await {
                        self.hold(
                            root,
                            child,
                            Held::Quiet {
                                text,
                                files,
                                from,
                                raw_text,
                            },
                        );
                        continue;
                    }
                    match self.quiet(child, text).await {
                        Ok(()) => {
                            self.rt
                                .publish(AgentEvent::MessageDelivered {
                                    session: child,
                                    from,
                                    text: raw_text,
                                    contact: false,
                                })
                                .await;
                        }
                        Err(wrapped) => {
                            let ticket = self.ledger.admit(child, InputOrigin::Automatic, None);
                            let _ = self
                                .route(
                                    child,
                                    None,
                                    wrapped,
                                    files,
                                    None,
                                    ticket,
                                    None,
                                    false,
                                    owner_child,
                                    Some(crate::InputOrigin::Harness),
                                )
                                .await;
                            self.rt
                                .publish(AgentEvent::MessageDelivered {
                                    session: child,
                                    from,
                                    text: raw_text,
                                    contact: false,
                                })
                                .await;
                        }
                    }
                }
                Held::Peer(input) => {
                    // 179 D6: if the recipient's tree is still individually paused after a global
                    // `pause_all` release, move the peer exchange into that agent's own hold
                    // (same hold `enqueue_peer` would have used).
                    if let Some(root) = self.paused_root(child).await {
                        self.hold(root, child, Held::Peer(input));
                        continue;
                    }
                    let peer_allowed = owner_child
                        && PeerAddress::local(&input.record.from).is_some_and(|from| {
                            self.rt.pause_all_gate().same_owner_driven_tree(from, child)
                        });
                    if self.rt.is_paused_all() && !peer_allowed {
                        self.hold_while_paused(child, Held::Peer(input));
                        continue;
                    }
                    match self.actor(child).await {
                        Ok(actor) => self.offer_peer(actor, child, *input, peer_allowed),
                        Err(reason) => {
                            self.peer_intake_failed(PeerIntakeFailed {
                                session: child,
                                id: input.record.receipt.id,
                                ticket: input.ticket,
                                reason,
                            })
                            .await;
                        }
                    }
                }
            }
        }
    }

    /// A queued child is stopped, closed, deleted or archived — or its
    /// parent is — before its permit came (01 §2.6): the wait is aborted,
    /// the brief's ticket released, its owning scope's `child:<id>` work
    /// settled as [`Self::claim_child_turn`] does, and every held input
    /// dropped. The child hears why as an `AgentEvent::Error`.
    async fn drop_queued(&mut self, child: SessionId) {
        self.drop_queued_quiet(child, &[]).await;
    }

    async fn drop_queued_quiet(&mut self, child: SessionId, quiet: &[SessionId]) {
        let Some(q) = self.queued.remove(&child) else {
            return;
        };
        q.abort.abort();
        tracing::info!(child = %child, pool = q.pool.name(), root = %short_id(q.root), waited = q.since.elapsed().as_secs(), "queued child dropped");
        self.ledger.release(child, q.ticket);
        if let Some(OwnedChild { scope, .. }) = self.owned_children.remove(&child) {
            self.network_settle_work(scope, &format!("child:{child}"))
                .await;
        }
        const WHY: &str = "spawn cancelled before it started";
        // 178 W8: nothing will come from it — the parent's wait goes, said once.
        child_waits::child_gone(
            self,
            &[child],
            "was dropped: its spawn was cancelled before it started",
            quiet,
        )
        .await;
        for h in q.held {
            match h {
                Held::Routed { ticket, .. } => {
                    self.ledger.release(child, ticket);
                    self.network_input_dropped(ticket).await;
                }
                Held::Quiet { .. } => {}
                Held::Peer(input) => {
                    self.peer_intake_failed(PeerIntakeFailed {
                        session: child,
                        id: input.record.receipt.id,
                        ticket: input.ticket,
                        reason: WHY.into(),
                    })
                    .await;
                }
            }
        }
        self.error(child, WHY.into()).await;
        self.recheck_suppressed_for(child).await;
    }

    /// [`PeerIntakeFailed`]'s body: the runner (or the supervisor, for an
    /// input never offered) did not take the exchange.
    async fn peer_intake_failed(&mut self, m: PeerIntakeFailed) {
        tracing::info!(session = %m.session, id = %m.id, "peer intake failed: {}", m.reason);
        self.enqueued.remove(&m.id);
        if let Some(d) = self.child_delivery.get_mut(&m.session) {
            d.clear_new_task_ticket(m.ticket.id);
        }
        self.ledger.release(m.session, m.ticket);
        self.network_input_dropped(m.ticket).await;
        self.full_intake_failed(m.id, &m.reason).await;
        match self.store.exchange_receipt(m.id).await {
            Ok(Some(r)) if r.state == PeerMessageState::Accepted => {
                // The runner did not settle the row itself (closed mailbox, refusal).
                match self.store.fail_exchange(m.id, &m.reason).await {
                    Ok(r) => self.peer_changed(&r).await,
                    Err(e) => tracing::error!(id = %m.id, "fail_exchange: {e:#}"),
                }
            }
            Ok(Some(r)) => self.peer_changed(&r).await,
            Ok(None) => {}
            Err(e) => tracing::error!(id = %m.id, "exchange_receipt: {e:#}"),
        }
        self.idle_check(m.session).await;
        self.recheck_suppressed_for(m.session).await;
    }
}

impl Message<ChildTimedOut> for Agents {
    type Reply = ();

    /// 178 F2: only the timer of the child's current arm cancels it; a fire
    /// that lost the race with its turn's end (a stale arm) does nothing.
    async fn handle(
        &mut self,
        ChildTimedOut(child, arm): ChildTimedOut,
        _: &mut Context<Self, Self::Reply>,
    ) {
        if self
            .child_turns
            .get(&child)
            .is_some_and(|ct| ct.timer.is_some() && ct.arm == arm)
            && let Some(live) = self.sessions.get(&child)
        {
            self.timed_out.insert(child);
            self.ledger.bump(child);
            live.actor.tell_cancel(None).await;
        }
    }
}

/// 183 §11.4: a machine as a refusal names it — its mesh name, else a short id.
async fn engine_label(id: &str) -> String {
    peer_mesh::engine_name(&peer_mesh::engine_names().await.1, id)
}

/// A store refusal as the sender reads it; unknown and unauthorized are one answer.
fn comm_err(e: anyhow::Error) -> String {
    match e.downcast_ref::<CommError>() {
        Some(CommError::NotFound) => "unknown message".into(),
        Some(CommError::Conflict) => {
            "request_id already used for a different message; pick a new request_id".into()
        }
        Some(CommError::Terminal) => "that message is already settled".into(),
        Some(CommError::Busy) => "busy: the recipient's intake is full; retry later".into(),
        Some(CommError::TooLarge) => format!("message exceeds {PEER_TEXT_MAX} bytes"),
        Some(CommError::Revoked) => format!("{}: route revoked", tools::communication::DISABLED),
        Some(other) => other.to_string(),
        None => format!("{e:#}"),
    }
}

impl Agents {
    /// `send_message{to: "parent"}` from a root a remote theuth opened (67
    /// §8): out over the node conn its parent holds, as a [`PeerUplink`] the
    /// ACP relay carries. The exchange is recorded on the parent (its
    /// `Deliver` from the child's row); here only the sender's own switch is
    /// checked, and a reply cannot be awaited — the parent's answer arrives
    /// as an ordinary prompt.
    async fn uplink(&mut self, m: &Deliver, body: String) -> Result<Delivered, String> {
        self.communication
            .0
            .read()
            .enabled(m.from)
            .map_err(|e| format!("send_message: {}: {e}", tools::communication::DISABLED))?;
        if m.await_reply {
            return Err(
                "await_reply is not available for a remote parent; its answer arrives as a <message>"
                    .into(),
            );
        }
        let id = Uuid::now_v7();
        self.rt
            .publish(PeerUplink {
                session: m.from,
                id,
                reply_to: m.reply_to,
                text: body,
            })
            .await;
        Ok(Delivered {
            receipt: PeerReceipt {
                id,
                to: "parent".to_owned(),
                state: PeerMessageState::Accepted,
                reply_to: m.reply_to,
                reply: None,
                task_id: None,
                error: None,
                answered_by: None,
            },
            reply: None,
        })
    }
}

/// 183 §6.3: what [`Agents::deliver_step`] leaves to do: nothing, or the network leg to the
/// recipient's owner on another engine.
enum Step {
    Done(Delivered),
    Forward(Delivered, ForwardJob),
    /// A retry of a `request_id` whose network leg is still in flight.
    InFlight(Uuid),
}

/// The network leg of a forwarded peer message (69 P): one `peer_deliver` over
/// `theuth/rpc/1` and, on failure, the receipt's error text. Runs off the mailbox (183 §6.3).
struct ForwardJob {
    transport: Option<Arc<dyn replica::Transport>>,
    owner: String,
    to: SessionId,
    envelope: PeerEnvelope,
}

impl ForwardJob {
    /// `Err(receipt error)` when the owner's intake did not commit.
    async fn run(self) -> Result<(), String> {
        let outcome = match &self.transport {
            Some(t) => {
                let owner = replica::PeerId(self.owner.clone());
                peer_mesh::forward(t.as_ref(), &owner, self.to, &self.envelope)
                    .await
                    .map(drop)
            }
            None => Err(peer_mesh::Failure::Unreachable {
                owner: self.owner.clone(),
                why: "mesh not running".into(),
            }),
        };
        outcome.map_err(|f| {
            tracing::info!(session = %self.to, id = %self.envelope.id, "peer message not forwarded: {f:?}");
            f.receipt_error()
        })
    }
}

/// `tell` (internal, 183 §6.3): a [`ForwardJob`] came back to the mailbox; settle the receipt
/// and answer the [`Deliver`] that started it.
struct ForwardOutcome {
    delivered: Delivered,
    result: Result<(), String>,
    reply: Option<kameo::reply::ReplySender<Result<Delivered, String>>>,
}

impl Message<Deliver> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<Delivered, String>>;

    /// 183 §6.3 (the 176 E1 shape): resolve, policy, accept and the waiter in the mailbox;
    /// the network leg to another engine's owner off it, settled by [`ForwardOutcome`]. Two
    /// engines messaging each other at once no longer hold each other's mailbox for 30 s.
    async fn handle(&mut self, m: Deliver, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (delegated, reply) = ctx.reply_sender();
        match self.deliver_step(m, None).await {
            Ok(Step::Forward(delivered, job)) => {
                self.forwarding.insert(delivered.receipt.id, Vec::new());
                let me = ctx.actor_ref().clone();
                tokio::spawn(async move {
                    let result = job.run().await;
                    let _ = me
                        .tell(ForwardOutcome {
                            delivered,
                            result,
                            reply,
                        })
                        .await;
                });
            }
            Ok(Step::InFlight(id)) => {
                if let Some(r) = reply {
                    self.forwarding.entry(id).or_default().push(r);
                }
            }
            Ok(Step::Done(d)) => {
                if let Some(r) = reply {
                    r.send(Ok(d));
                }
            }
            Err(e) => {
                if let Some(r) = reply {
                    r.send(Err(e));
                }
            }
        }
        delegated
    }
}

impl Message<ForwardOutcome> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: ForwardOutcome, _: &mut Context<Self, Self::Reply>) {
        let waiters = self.forwarding.remove(&m.delivered.receipt.id);
        let d = self.forward_settled(m.delivered, m.result).await;
        for r in waiters.into_iter().flatten() {
            r.send(Ok(Delivered {
                receipt: d.receipt.clone(),
                reply: None,
            }));
        }
        if let Some(r) = m.reply {
            r.send(Ok(d));
        }
    }
}

impl Message<PeerDeliver> for Agents {
    type Reply = Result<PeerReceipt, PeerDeliverError>;

    async fn handle(&mut self, m: PeerDeliver, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.peer_deliver(m).await
    }
}

impl Agents {
    /// The owner's intake of a forwarded peer message (69 P): the ordinary
    /// [`Self::deliver`] path from the envelope's sender to `session`, under
    /// the envelope's id and this engine's policy. Refused when the row is
    /// not ours (the sender's replica was stale) — never a take.
    pub(crate) async fn peer_deliver(
        &mut self,
        m: PeerDeliver,
    ) -> Result<PeerReceipt, PeerDeliverError> {
        let row = self
            .store
            .session(m.session)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("unknown peer `session:{}`", m.session))?;
        if !row.here {
            return Err(
                format!("session:{} is owned by {}, not here", m.session, row.owner).into(),
            );
        }
        // 183 §6.5, §6.2, §11.4: a forwarded message must come from the engine that owns its
        // sender, from a machine this one has not switched off, past this engine's ceiling.
        if let Some(fwd) = m.forwarder.as_deref() {
            let owner = self
                .store
                .session(m.envelope.from)
                .await
                .map_err(|e| e.to_string())?
                .map(|r| r.owner);
            let refusal = if owner.as_deref() != Some(fwd) {
                Some(MeshRefusal::NotOwner {
                    engine: engine_label(fwd).await,
                    from: m.envelope.from,
                })
            } else if mesh::messaging_off(fwd) {
                let me = mesh::self_name();
                Some(MeshRefusal::Messaging {
                    from: engine_label(fwd).await,
                    to: me.clone(),
                    on: me,
                })
            } else if !self
                .communication
                .0
                .read()
                .state(None)
                .is_ok_and(|s| s.global)
            {
                Some(MeshRefusal::Off {
                    engine: mesh::self_name(),
                })
            } else {
                None
            };
            match refusal {
                Some(r @ MeshRefusal::NotOwner { .. }) => {
                    return Err(PeerDeliverError::NotOwner(r));
                }
                Some(r) => {
                    return Err(
                        format!("send_message: {}: {r}", tools::communication::DISABLED).into(),
                    );
                }
                None => {}
            }
        }
        // The sender is a replicated row: its lineage must be known to the
        // policy before `route` (as `resolve` does for the recipient).
        self.mirror(m.envelope.from).await;
        let PeerEnvelope {
            id,
            from,
            text,
            reply_to,
            request_id,
            chain,
        } = m.envelope;
        // 183 §6.5: `enqueue_peer` bounds the chain from the sender's count.
        self.inbound_chain = Some((id, chain));
        let d = self
            .deliver(
                Deliver {
                    from,
                    to: format!("session:{}", m.session),
                    text,
                    await_reply: false,
                    reply_to,
                    request_id,
                    admitted: CancellationToken::new(),
                },
                Some(id),
            )
            .await;
        self.inbound_chain = None;
        Ok(d?.receipt)
    }

    /// `(owner engine id)` when `session`'s replicated row is owned by
    /// another engine (69 P); `None` for ours, unowned or unknown — today's
    /// local path.
    pub(crate) async fn remote_owner(&self, session: SessionId) -> Option<String> {
        self.store
            .session(session)
            .await
            .ok()
            .flatten()
            .filter(|row| !row.here && !row.owner.is_empty())
            .map(|row| row.owner)
    }

    /// The mesh transport, fetched once from the replica actor (tests inject it).
    pub(crate) async fn transport(&mut self) -> Option<Arc<dyn replica::Transport>> {
        if self.transport.is_none() {
            self.transport = match replica::actor() {
                Some(r) => r.ask(replica::GetTransport).await.ok().flatten(),
                None => None,
            };
        }
        self.transport.clone()
    }

    /// Hand an accepted exchange to the owner of `to` (69 P): one
    /// `peer_deliver` over `theuth/rpc/1`. The receipt stays `accepted`
    /// when the owner's intake committed (a waiter is registered as for a
    /// local recipient); otherwise it is `failed` with [`peer_mesh::Failure`]'s
    /// text — the sender reads a normal receipt either way.
    /// ponytail: inline (in the mailbox) for the child-result paths; `send_message`'s own
    /// `Deliver` runs the leg off the mailbox (183 §6.3), and these could too given an actor ref.
    async fn forward_peer(
        &mut self,
        owner: String,
        to: SessionId,
        m: &Deliver,
        body: String,
        receipt: PeerReceipt,
        generation: Generation,
    ) -> Result<Delivered, String> {
        let (d, job) = self
            .forward_prepare(owner, to, m, body, receipt, generation)
            .await?;
        let result = job.run().await;
        Ok(self.forward_settled(d, result).await)
    }

    /// 183 §6.3, in the mailbox: the envelope (with the sender's chain, §6.5) and, when
    /// `await_reply`, the waiter registered before the network leg so a fast reply finds it.
    /// 183 §6.2: refused (the exchange `failed`) when this engine switched the owner's
    /// machine off.
    async fn forward_prepare(
        &mut self,
        owner: String,
        to: SessionId,
        m: &Deliver,
        body: String,
        receipt: PeerReceipt,
        generation: Generation,
    ) -> Result<(Delivered, ForwardJob), String> {
        // Nothing here will consume it.
        self.enqueued.remove(&receipt.id);
        let refused = if mesh::messaging_off(&owner) {
            let me = mesh::self_name();
            Some(format!(
                "denied: send_message: {}: {}",
                tools::communication::DISABLED,
                MeshRefusal::Messaging {
                    from: me.clone(),
                    to: engine_label(&owner).await,
                    on: me,
                }
            ))
        } else {
            None
        };
        let reply = match refused {
            Some(why) => Err(why),
            None => if m.await_reply {
                self.wait_and_emit(m.from, receipt.to.clone(), receipt.id, generation)
                    .await
                    .map(Some)
            } else {
                Ok(None)
            },
        };
        let reply = match reply {
            Ok(r) => r,
            Err(why) => {
                if let Ok(failed) = self.store.fail_exchange(receipt.id, &why).await {
                    self.peer_changed(&failed).await;
                }
                return Err(why);
            }
        };
        let envelope = PeerEnvelope {
            id: receipt.id,
            from: m.from,
            text: body,
            reply_to: m.reply_to,
            request_id: m.request_id.clone(),
            chain: self.ledger.chain(m.from),
        };
        let job = ForwardJob {
            transport: self.transport().await,
            owner,
            to,
            envelope,
        };
        Ok((Delivered { receipt, reply }, job))
    }

    /// 183 §6.3, back in the mailbox: a forward that did not commit fails the receipt and
    /// drops its waiter. One that timed out after the owner already answered keeps the reply.
    async fn forward_settled(&mut self, d: Delivered, result: Result<(), String>) -> Delivered {
        let id = d.receipt.id;
        match result {
            Ok(()) => d,
            Err(_) if d.reply.is_some() && !self.waits.contains_key(&id) => d,
            Err(error) => {
                if let Some(w) = self.waits.remove(&id) {
                    self.bound.retain(|_, b| *b != id);
                    self.emit_activity_changed(w.session).await;
                }
                let failed = self
                    .store
                    .fail_exchange(id, &error)
                    .await
                    .unwrap_or(d.receipt);
                self.peer_changed(&failed).await;
                Delivered {
                    receipt: failed,
                    reply: None,
                }
            }
        }
    }

    /// [`Deliver`]'s body, the forward leg included (tests, [`Self::peer_deliver`]).
    /// `id`: the message id when another engine minted it; minted by the store otherwise.
    pub(crate) async fn deliver(
        &mut self,
        m: Deliver,
        id: Option<Uuid>,
    ) -> Result<Delivered, String> {
        match self.deliver_step(m, id).await? {
            Step::Done(d) => Ok(d),
            Step::InFlight(id) => Ok(Delivered {
                receipt: self
                    .store
                    .exchange_receipt(id)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "unknown message".to_string())?,
                reply: None,
            }),
            Step::Forward(d, job) => {
                let result = job.run().await;
                Ok(self.forward_settled(d, result).await)
            }
        }
    }

    /// The refusal for `peer:<alias>` when a2a is off and `alias` is no contact: a
    /// local desk of that name is addressed `agent:<alias>` / `session:<id>`
    /// (the id when the desk's session is known), anything else is an unknown
    /// remote peer.
    async fn peer_prefix_hint(&self, alias: &str) -> String {
        let desk = self.store.desk_session(alias).await.ok().flatten();
        let Some(desk) = desk else {
            return format!(
                "peer:{alias}: unknown remote peer (a2a is also off; discover_peers() lists local sessions)"
            );
        };
        let live = self
            .store
            .session(desk)
            .await
            .ok()
            .flatten()
            .is_some_and(|r| !r.archived);
        let by_id = if live {
            format!(" or session:{desk}")
        } else {
            String::new()
        };
        format!("peer:{alias} is for external A2A peers; use agent:{alias}{by_id}")
    }

    /// [`Self::deliver`] up to the network leg, which it returns undone (183 §6.3).
    async fn deliver_step(&mut self, m: Deliver, id: Option<Uuid>) -> Result<Step, String> {
        let revoked = || {
            format!(
                "send_message: {}: {}",
                tools::communication::DISABLED,
                tools::communication::Disabled::Revoked
            )
        };
        if m.admitted.is_cancelled() {
            return Err(revoked());
        }
        let body = self.redact(&m.text).into_owned();
        if body.len() > PEER_TEXT_MAX {
            return Err(format!("message exceeds {PEER_TEXT_MAX} bytes"));
        }
        let to = match self.resolve(m.from, &m.to).await? {
            Target::Uplink => return self.uplink(&m, body).await.map(Step::Done),
            Target::Remote(alias) => {
                let contact = self.network.is_contact(&alias);
                let generation = match self.remote_generation(m.from, contact) {
                    Ok(g) => g,
                    // a2a off and not a contact: say what `peer:<x>` is not, before
                    // the bare "network communication is off" (gap 5b).
                    Err(PolicyError::NetworkDisabled) => {
                        return Err(self.peer_prefix_hint(&alias).await);
                    }
                    Err(e) => return Err(e.to_string()),
                };
                if m.admitted.is_cancelled() {
                    return Err(revoked());
                }
                let receipt = self
                    .network_send(
                        m.from,
                        &alias,
                        &body,
                        m.request_id.as_deref(),
                        m.reply_to,
                        m.await_reply,
                    )
                    .await?;
                let reply = match (m.await_reply, receipt.state) {
                    (true, PeerMessageState::Accepted) => Some(
                        self.wait_and_emit(m.from, receipt.to.clone(), receipt.id, generation)
                            .await?,
                    ),
                    _ => None,
                };
                return Ok(Step::Done(Delivered { receipt, reply }));
            }
            Target::Local(to) => to,
        };
        // The guard drops at the end of this statement; `route_error` reads.
        let routed = self.communication.0.write().route(m.from, to);
        let generation = routed.map_err(|e| self.route_error(m.from, to, e))?;
        // Admission after the route (50 §8 item 2): the tool's own token is
        // what an off→on between approval and dispatch cannot revive.
        if m.admitted.is_cancelled() {
            return Err(revoked());
        }
        if m.await_reply
            && (self.waits.len() >= WAITS_PER_HARNESS
                || self.waits.values().filter(|w| w.session == m.from).count() >= WAITS_PER_SESSION)
        {
            return Err("busy: too many replies awaited; let one resolve first".into());
        }
        // A reply inherits the request scope of what it answers (50 §6.3).
        let scope = match m.reply_to {
            Some(r) => {
                self.store
                    .peer_record(m.from, r)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "unknown message".to_string())?
                    .request_scope
            }
            None => None,
        };
        let (from_key, to_key) = (format!("session:{}", m.from), format!("session:{to}"));
        let accept = AcceptExchange {
            sender: &from_key,
            recipient: &to_key,
            sender_session: Some(m.from),
            recipient_session: Some(to),
            request_id: m.request_id.as_deref(),
            reply_to: m.reply_to,
            request_scope: scope,
            generation: generation.revision() as i64,
            body: &body,
        };
        let receipt = match id {
            Some(id) => self.store.accept_exchange_as(id, &accept).await,
            None => self.store.accept_exchange(&accept).await,
        }
        .map_err(comm_err)?;
        if self.forwarding.contains_key(&receipt.id) {
            return Ok(Step::InFlight(receipt.id));
        }
        if receipt.state != PeerMessageState::Accepted || !self.enqueued.insert(receipt.id) {
            // A retried request_id: the existing outcome, nothing sent again.
            return Ok(Step::Done(Delivered {
                receipt,
                reply: None,
            }));
        }
        self.peer_changed(&receipt).await;
        // An answer to a request its recipient awaits completes that tool
        // call (50 §5.3); the store verified the reversed endpoints.
        if let Some(request) = m.reply_to
            && self
                .waits
                .get(&request)
                .is_some_and(|w| w.session == to && w.to == from_key)
        {
            // A bound turn's explicit reply is the result of that request.
            if let Some(t) = self.ledger.turn_of(m.from)
                && self.bound.get(&(m.from, t)) == Some(&request)
            {
                self.delivered.insert((m.from, t), to);
            }
            let original = self
                .store
                .exchange_receipt(request)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "unknown message".to_string())?;
            if self.settle_wait_and_emit(&original).await {
                // `send_message{await_reply}` already consumed this reply; pass
                // `take_ownership = false` so a cancelled `wait_peer` cannot
                // flip it back to `accepted`.
                self.settle_reply_waits(to, m.from, request, receipt.id, &body, false);
                let settled = self
                    .store
                    .consume_exchange_direct(receipt.id, to, generation.revision() as i64)
                    .await
                    .map_err(comm_err)?
                    .unwrap_or_else(|| receipt.clone());
                self.enqueued.remove(&receipt.id);
                self.peer_changed(&settled).await;
                self.peer_changed(&original).await;
                let reply = if m.await_reply {
                    Some(
                        self.wait_and_emit(m.from, to_key, settled.id, generation)
                            .await?,
                    )
                } else {
                    None
                };
                return Ok(Step::Done(Delivered {
                    receipt: settled,
                    reply,
                }));
            }
        }
        // A caller blocked in `wait_peer(to, until=["replied:<request>"])`
        // takes the matching reply directly, matching `send_message{await_reply}`:
        // mark the reply exchange `consumed` and skip `enqueue_peer` so no
        // duplicate `<message>` wakes the caller a second time.
        //
        // Crash window (after `consume_exchange_direct`, before `call_finished`):
        // `Turn::resume_started` replays the `Risk::ReadOnly` `wait_peer` call
        // at boot, where Step 1 (`latest_reply_from`, `state IN ('accepted', 'consumed')`)
        // returns this reply immediately; if the turn is superseded instead, the
        // row remains readable via `peer_message` or a later `wait_peer`.
        if let Some(request) = m.reply_to
            && self.settle_reply_waits(to, m.from, request, receipt.id, &body, true)
        {
            if let Some(t) = self.ledger.turn_of(m.from)
                && self.bound.get(&(m.from, t)) == Some(&request)
            {
                self.delivered.insert((m.from, t), to);
            }
            let settled = self
                .store
                .consume_exchange_direct(receipt.id, to, generation.revision() as i64)
                .await
                .map_err(comm_err)?
                .unwrap_or_else(|| receipt.clone());
            self.enqueued.remove(&receipt.id);
            self.peer_changed(&settled).await;
            if let Ok(Some(original)) = self.store.exchange_receipt(request).await {
                self.peer_changed(&original).await;
            }
            let reply = if m.await_reply {
                Some(
                    self.wait_and_emit(m.from, to_key, settled.id, generation)
                        .await?,
                )
            } else {
                None
            };
            return Ok(Step::Done(Delivered {
                receipt: settled,
                reply,
            }));
        }
        // 69 P: the recipient lives on another engine — its owner runs the
        // intake; nothing here is woken.
        let is_child_to_parent = self
            .sessions
            .get(&m.from)
            .and_then(|l| l.parent.as_ref())
            .is_some_and(|(p, _)| *p == to);
        if let Some(owner) = self.remote_owner(to).await {
            let dedup_body = (is_child_to_parent && !m.await_reply).then(|| body.clone());
            let (d, job) = self
                .forward_prepare(owner, to, &m, body, receipt, generation)
                .await?;
            if let Some(dedup_body) = dedup_body {
                self.child_delivery
                    .entry(m.from)
                    .or_default()
                    .last_delivered = Some(dedup_body);
            }
            return Ok(Step::Forward(d, job));
        }
        let record = self
            .store
            .peer_record(to, receipt.id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "unknown message".to_string())?;
        if let Err(reason) = self
            .enqueue_peer(record, generation.clone(), false, m.await_reply)
            .await
        {
            self.enqueued.remove(&receipt.id);
            let failed = self
                .store
                .fail_exchange(receipt.id, &reason)
                .await
                .unwrap_or(receipt);
            self.peer_changed(&failed).await;
            return Err(reason);
        }
        if is_child_to_parent && !m.await_reply {
            self.child_delivery
                .entry(m.from)
                .or_default()
                .last_delivered = Some(body);
        }
        let reply = if m.await_reply {
            Some(
                self.wait_and_emit(m.from, to_key, receipt.id, generation)
                    .await?,
            )
        } else {
            None
        };
        Ok(Step::Done(Delivered { receipt, reply }))
    }
}

impl Message<DropWait> for Agents {
    type Reply = ();

    async fn handle(&mut self, DropWait(id): DropWait, _: &mut Context<Self, Self::Reply>) {
        if let Some(w) = self.waits.remove(&id) {
            self.bound.retain(|_, b| *b != id);
            self.emit_activity_changed(w.session).await;
        } else {
            self.bound.retain(|_, b| *b != id);
        }
    }
}

impl Message<Resolve> for Agents {
    type Reply = Vec<Result<String, String>>;

    async fn handle(&mut self, m: Resolve, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.resolve_all(m.from, &m.to).await
    }
}

impl Message<PeerConsumed> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: PeerConsumed, _: &mut Context<Self, Self::Reply>) {
        self.enqueued.remove(&m.id);
        // The turn that consumed an awaited request is bound to it (50 §5.3).
        if self
            .waits
            .get(&m.id)
            .is_some_and(|w| w.to == format!("session:{}", m.session))
        {
            self.bound.insert((m.session, m.turn), m.id);
        }
        // Live typed provenance (50 §10), from the durable record only.
        match self.store.peer_record(m.session, m.id).await {
            Ok(Some(r)) => {
                self.peer_changed(&r.receipt).await;
                self.rt
                    .publish(PeerDelivered {
                        session: m.session,
                        origin: r.origin(),
                        text: r.text,
                        seq: m.seq,
                        turn: m.turn,
                        files: r.files,
                    })
                    .await;
            }
            Ok(None) => {
                tracing::error!(session = %m.session, id = %m.id, "consumed exchange has no record")
            }
            Err(e) => tracing::error!(id = %m.id, "peer_record: {e:#}"),
        }
        // 186 (D4): a full contact's task completes on consumption.
        self.full_consumed(m.id).await;
    }
}

impl Message<PeerIntakeFailed> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: PeerIntakeFailed, _: &mut Context<Self, Self::Reply>) {
        self.peer_intake_failed(m).await;
    }
}

impl Message<PeerTurnFinished> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: PeerTurnFinished, _: &mut Context<Self, Self::Reply>) {
        // Arrives before `TurnFinished`: `child_finished` takes the text by turn.
        let is_subagent = match self.sessions.get(&m.session) {
            Some(l) => l.parent.is_some() && l.kind != SessionKind::Stream,
            None => self
                .store_for(m.session)
                .session(m.session)
                .await
                .ok()
                .flatten()
                .is_some_and(|r| r.parent.is_some() && r.kind != SessionKind::Stream),
        };
        if self
            .sessions
            .get(&m.session)
            .is_some_and(|l| l.parent.is_some())
        {
            self.turn_text.insert((m.session, m.turn), m.text.clone());
        }
        let completed = !matches!(
            m.stop_reason.as_str(),
            "cancelled" | "timed_out" | "interrupted" | "suspended"
        );
        let limit_gate = self.limit_gate.read().clone();
        if completed
            && is_subagent
            && let Some(gate) = limit_gate
        {
            let lineage = self.lineage_of(m.session).await;
            gate.record_completed_turn(m.session, &lineage, true, &m.tools, &m.text);
        }
        self.network_turn_finished(&m).await;
    }
}

impl Message<GetCommunication> for Agents {
    type Reply = Result<CommunicationState, String>;

    async fn handle(
        &mut self,
        m: GetCommunication,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if let Some(s) = m.session {
            self.mirror(s).await;
        }
        self.communication
            .0
            .read()
            .state(m.session)
            .map_err(|e| e.to_string())
    }
}

impl Message<mesh::MeshEvent> for Agents {
    type Reply = ();

    /// 183 §6.1: a peer connected or went (pairing and unpairing end in one), or the lease
    /// moved (the first event after the mesh starts): re-read the paired set.
    async fn handle(&mut self, ev: mesh::MeshEvent, _: &mut Context<Self, Self::Reply>) {
        match ev {
            mesh::MeshEvent::Peer(_) | mesh::MeshEvent::Lease(_) => {
                self.mesh_default(mesh::paired_count()).await;
            }
            mesh::MeshEvent::Changed { ref reason }
                if reason == "pause_all" || reason == "replica" =>
            {
                self.on_mesh_pause_all().await;
            }
            _ => {}
        }
    }
}

impl Agents {
    /// 183 §6.1 (D3, D6): with `agent.communication` absent (source `default` or `mesh`) the
    /// ceiling is on exactly while this engine has a paired machine (`paired`, `None` = no
    /// mesh yet) or, Z3-R2, a contact (a lone engine with contacts can message them). An
    /// explicit value (`config`, `env`, `command`) is never touched.
    pub(crate) async fn mesh_default(&mut self, paired: Option<usize>) {
        let paired = paired.or(self.network.last_paired());
        let Some(n) = paired else { return };
        self.network.set_last_paired(n);
        let Ok(s) = self.communication.0.read().state(None) else {
            return;
        };
        let contacts = self.network.contact_count();
        let on = n > 0 || contacts > 0;
        if !matches!(s.source.as_str(), "default" | "mesh") || s.global == on {
            return;
        }
        tracing::info!(
            "agent.communication unset: {} ({n} paired machine(s), {contacts} contact(s))",
            if on {
                "on in this mesh"
            } else {
                "off, no paired machine or contact"
            }
        );
        self.revoking(|p| p.set_global(on, if on { "mesh" } else { "default" }))
            .await;
        // As `SetCommunication`: settle what the invalidated generations carried.
        self.revoke(None).await;
        self.communication_changed(None).await;
    }
}

impl Message<SetCommunication> for Agents {
    type Reply = Result<CommunicationState, String>;

    async fn handle(
        &mut self,
        m: SetCommunication,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match m.session {
            None => {
                // Persist first (50 §8): a failed write keeps the old state.
                write_config_atomic(
                    &self.rt.data_dir.join("config.yaml"),
                    "agent",
                    "communication",
                    if m.enabled { "true" } else { "false" },
                )
                .map_err(|e| format!("config.yaml: {e}"))?;
                self.revoking(|p| p.set_global(m.enabled, "command")).await;
                // `set_global` invalidated every generation in both
                // directions: settle what those generations carried
                // (accepted input, waits, exported work) before replying.
                self.revoke(None).await;
            }
            Some(s) => {
                self.mirror(s).await;
                // 183 §4.5 (D4): durable first; the policy only has an opt-out,
                // so "on" is stored as NULL (inherit).
                self.store
                    .set_session_communication(s, (!m.enabled).then_some(false))
                    .await
                    .map_err(comm_err)?;
                self.revoking(|p| p.set_session(s, m.enabled))
                    .await
                    .map_err(|e| e.to_string())?;
                if !m.enabled {
                    self.revoke(Some(s)).await;
                }
            }
        }
        self.communication_changed(m.session).await;
        let state = self
            .communication
            .0
            .read()
            .state(m.session)
            .map_err(|e| e.to_string())?;
        Ok(state)
    }
}

impl Message<SetPeerScope> for Agents {
    type Reply = Result<CommunicationState, String>;

    async fn handle(&mut self, m: SetPeerScope, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.mirror(m.root).await;
        let (changed, alias) = {
            let p = self.communication.0.read();
            let s = p.state(Some(m.root)).map_err(|e| e.to_string())?;
            let alias = match &m.alias {
                None => s.alias,
                Some(a) => {
                    let a: String = a
                        .trim()
                        .chars()
                        .take(crate::communication::ALIAS_MAX)
                        .collect();
                    (!a.is_empty()).then_some(a)
                }
            };
            (s.scope != m.scope, alias)
        };
        // Durable first (the trusted record), then the live barrier.
        self.store
            .set_root_scope(m.root, m.scope, alias.as_deref())
            .await
            .map_err(comm_err)?;
        self.revoking(|p| p.set_scope(m.root, m.scope, Some(alias.unwrap_or_default())))
            .await
            .map_err(|e| e.to_string())?;
        if changed {
            // Cross-root routes admitted under the old scope are gone (50 §8).
            self.expire_waits("scope changed", |w| !w.generation.live());
            self.network_revoked(Some(m.root), "scope changed").await;
        }
        self.communication_changed(Some(m.root)).await;
        self.communication
            .0
            .read()
            .state(Some(m.root))
            .map_err(|e| e.to_string())
    }
}

// 183 P3: E — contacts list as `peer:` rows, their exports as tags (§7.7).
impl Message<ListPeers> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<PeerPage, String>>;

    /// 176 E1: the session list, lineages, mesh names and job counts are
    /// read off the mailbox ([`PeerRead`]); the policy walk comes back to it
    /// ([`PeersRead`]), where every policy mutation happens. 200 (D7): the
    /// full-access listings and the paging run off it again ([`PeerPlan::finish`]).
    async fn handle(&mut self, m: ListPeers, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (store, policy) = (self.store.clone(), self.communication.clone());
        let me = ctx.actor_ref().clone();
        ctx.spawn(async move {
            let read = PeerRead::fetch(&store, &policy, m.session).await?;
            let plan = me.ask(PeersRead { m, read }).await.map_err(|e| match e {
                SendError::HandlerError(e) => e,
                e => e.to_string(),
            })?;
            plan.finish().await
        })
    }
}

/// `ask` (internal, 176 E1): [`ListPeers`] once its [`PeerRead`] is in.
struct PeersRead {
    m: ListPeers,
    read: PeerRead,
}

impl Message<PeersRead> for Agents {
    type Reply = Result<PeerPlan, String>;

    async fn handle(
        &mut self,
        PeersRead { m, read }: PeersRead,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let rows = self.directory_from(m.session, read)?;
        // 183 F1: contacts' offers older than the TTL are refetched (the next listing shows
        // them); this one answers from what is cached.
        if self.network.offers_due() {
            self.rt
                .publish(crate::communication::network::ContactOffersStale)
                .await;
        }
        // 200 (Contract): the contacts whose cards grant us full access; none for an inbox
        // root (`directory_from` checked the session's own communication).
        let root = self
            .communication
            .0
            .read()
            .root_of(m.session)
            .map_err(|e| e.to_string())?;
        let granting = self.network.granting(root);
        Ok(PeerPlan { m, rows, granting })
    }
}

/// [`ListPeers`] after the policy walk: the directory rows and the contacts to list.
struct PeerPlan {
    m: ListPeers,
    rows: Vec<PeerInfo>,
    granting: Vec<(String, Arc<dyn crate::communication::network::PeerSender>)>,
}

/// 200: the `peer:<contact>` row's title while the contact gives us full access.
const FULL_TITLE: &str = "full access";

impl PeerPlan {
    /// The page: 200's walk when the query names one granting contact (or the cursor is
    /// `full:`), else the directory with each granting contact's preview (D8, Contract).
    async fn finish(self) -> Result<PeerPage, String> {
        use crate::communication::network::access;
        use crate::communication::{DirectoryKind, is_contact_row};
        let PeerPlan {
            m,
            mut rows,
            granting,
        } = self;
        let limit = m
            .limit
            .filter(|l| *l > 0)
            .unwrap_or(DISCOVER_DEFAULT_LIMIT)
            .min(DISCOVER_MAX_LIMIT);
        let query = m
            .query
            .as_deref()
            .map(|q| q.trim().to_lowercase())
            .filter(|q| !q.is_empty());
        let names: Vec<&str> = granting.iter().map(|(n, _)| n.as_str()).collect();
        let walks = matches!(m.kind, None | Some(DirectoryKind::Contact));
        let named = query
            .as_deref()
            .filter(|_| walks)
            .and_then(|q| access::names_contact(q, &names));
        let full_cursor = m
            .cursor
            .as_deref()
            .filter(|c| c.starts_with(access::CURSOR_PREFIX));
        // The walk: page 1 when the query names the contact, later pages by its cursor (the
        // query must still name that contact; an inbox has no granting contact to name).
        if full_cursor.is_some() || named.is_some() {
            let after = match full_cursor {
                Some(c) => Some(
                    access::parse_full_cursor(c)
                        .filter(|(c, _)| named.as_ref().is_some_and(|(n, _)| n == c))
                        .ok_or("unknown cursor")?
                        .1,
                ),
                None => None,
            };
            let (contact, rest) = named.ok_or("unknown cursor")?;
            let sender = &granting
                .iter()
                .find(|(n, _)| *n == contact)
                .ok_or("unknown cursor")?
                .1;
            let req = access::ListRequest {
                after,
                limit,
                query: rest.map(str::to_owned),
                kind: m.kind,
                active_only: m.active_only,
            };
            let (listing, refused) = match sender.list_sessions(req).await {
                Ok(l) => (l, None),
                Err(e) => (access::ContactListing::default(), Some(e)),
            };
            let mut peers = Vec::new();
            if after.is_none() {
                // Page 1's bounded prefix: the contact's row and its export rows.
                let head = format!("peer:{contact}");
                let prefix = format!("{head}/");
                peers.extend(rows.into_iter().filter(|p| {
                    is_contact_row(p) && (p.address == head || p.address.starts_with(&prefix))
                }));
                if let Some(p) = peers.iter_mut().find(|p| p.address == head) {
                    p.title = Some(full_title(refused.as_deref(), &listing.partial, None));
                }
            }
            peers.extend(
                listing
                    .rows
                    .iter()
                    .map(|r| access::session_row(&contact, r)),
            );
            return Ok(PeerPage {
                peers,
                cursor: listing.cursor.map(|c| access::full_cursor(&contact, c)),
                partial: partial_of(&contact, &listing),
            });
        }
        // Default: every granting contact's preview, all asked at once.
        let previews = match m.kind {
            None | Some(DirectoryKind::A2a | DirectoryKind::Contact) => {
                let req = access::ListRequest {
                    after: None,
                    limit: CONTACT_ROWS as u16,
                    query: query.clone(),
                    kind: m.kind,
                    active_only: m.active_only,
                };
                futures::future::join_all(granting.iter().map(|(n, s)| {
                    let req = req.clone();
                    async move { (n.clone(), s.list_sessions(req).await) }
                }))
                .await
            }
            Some(_) => Vec::new(),
        };
        let mut partial = Vec::new();
        let mut titles = HashMap::new();
        for (contact, answer) in previews {
            let (listing, refused) = match answer {
                Ok(l) => (l, None),
                Err(e) => (access::ContactListing::default(), Some(e)),
            };
            partial.extend(partial_of(&contact, &listing));
            // Under the contact's row and its export rows (`arrange` keeps that order).
            let head = format!("peer:{contact}");
            let prefix = format!("{head}/");
            let at = rows
                .iter()
                .rposition(|p| {
                    is_contact_row(p) && (p.address == head || p.address.starts_with(&prefix))
                })
                .map_or(rows.len(), |i| i + 1);
            rows.splice(
                at..at,
                listing
                    .rows
                    .iter()
                    .map(|r| access::session_row(&contact, r)),
            );
            titles.insert(contact, (refused, listing));
        }
        let hidden = arrange(
            &mut rows,
            m.active_only,
            m.kind == Some(DirectoryKind::Contact),
        );
        for p in rows.iter_mut().filter(|p| is_contact_row(p)) {
            if let Some((refused, listing)) = titles.get(&p.name) {
                let more = hidden.contains_key(&p.name) || listing.cursor.is_some();
                let walk = more.then_some(p.name.as_str());
                p.title = Some(full_title(refused.as_deref(), &listing.partial, walk));
            }
        }
        if let Some(k) = m.kind {
            rows.retain(|p| k.admits(p));
        }
        // A listed row was filtered by its member (`query` included).
        if let Some(q) = &query {
            rows.retain(|p| access::is_session_row(p) || peer_matches(p, q));
            rank_query_results(&mut rows, q);
        }
        // The cursor is the last address of the previous page (stable order).
        let start = match &m.cursor {
            Some(c) => rows
                .iter()
                .position(|p| p.address == *c)
                .map(|i| i + 1)
                .ok_or_else(|| "unknown cursor".to_string())?,
            None => 0,
        };
        let end = (start + usize::from(limit)).min(rows.len());
        let cursor = (end < rows.len()).then(|| rows[end - 1].address.clone());
        Ok(PeerPage {
            peers: rows.drain(start..end).collect(),
            cursor,
            partial,
        })
    }
}

/// Contract: a granting contact's `peer:<contact>` title: `full access`, with the walk's call
/// for `more` (the contact whose preview is not its whole list), then the machines that did
/// not answer. A refused listing says why (`… has not given you full access`).
fn full_title(refused: Option<&str>, partial: &[String], more: Option<&str>) -> String {
    if let Some(why) = refused {
        return why.to_owned();
    }
    let mut t = FULL_TITLE.to_owned();
    if let Some(contact) = more {
        t.push_str(&format!(
            " · more: discover_peers(kind=\"contact\", query=\"{contact}\")"
        ));
    }
    if !partial.is_empty() {
        t.push_str(&format!(" · did not answer: {}", partial.join(", ")));
    }
    t
}

/// `PeerPage.partial` of one contact's listing: `<contact>/<machine>`.
fn partial_of(
    contact: &str,
    listing: &crate::communication::network::access::ContactListing,
) -> Vec<String> {
    listing
        .partial
        .iter()
        .map(|m| format!("{contact}/{m}"))
        .collect()
}

/// `discover_peers(query)`: case-insensitive multi-term match. Split `q` on
/// whitespace; a row matches when EVERY term appears in at least one of title,
/// project, tags, name, address, or engine.
fn peer_matches(p: &PeerInfo, q: &str) -> bool {
    let terms: Vec<String> = q.split_whitespace().map(str::to_lowercase).collect();
    if terms.is_empty() {
        return true;
    }
    let title = p.title.as_deref().map(str::to_lowercase);
    let project = p.project.as_deref().map(str::to_lowercase);
    let name = p.name.to_lowercase();
    let address = p.address.to_lowercase();
    let engine = p.engine.as_deref().map(str::to_lowercase);
    let tags: Vec<String> = p.tags.iter().map(|t| t.to_lowercase()).collect();
    terms.iter().all(|term| {
        title.as_deref().is_some_and(|t| t.contains(term))
            || project.as_deref().is_some_and(|pr| pr.contains(term))
            || tags.iter().any(|t| t.contains(term))
            || name.contains(term)
            || address.contains(term)
            || engine.as_deref().is_some_and(|e| e.contains(term))
    })
}

/// Whether `p.title` contains every lowercase term in `terms`.
fn title_matches_all(p: &PeerInfo, terms: &[String]) -> bool {
    let Some(title) = p.title.as_deref() else {
        return false;
    };
    let lower = title.to_lowercase();
    terms.iter().all(|term| lower.contains(term))
}

/// Rank `discover_peers(query=...)` results: rows whose title contains every
/// query term first, then all other matches; preserve existing order within
/// each tier (working first, then most recently active). When both a root and
/// its descendants match, place the root before its descendants.
fn rank_query_results(rows: &mut Vec<PeerInfo>, q: &str) {
    let terms: Vec<String> = q.split_whitespace().map(str::to_lowercase).collect();
    if terms.is_empty() {
        return;
    }
    rows.sort_by_key(|p| !title_matches_all(p, &terms));
    for i in 0..rows.len() {
        let addr = rows[i].address.as_str();
        if let Some(first_child) = rows[..i]
            .iter()
            .position(|c| c.root.as_deref() == Some(addr) || c.parent.as_deref() == Some(addr))
        {
            let ancestor = rows.remove(i);
            rows.insert(first_child, ancestor);
        }
    }
}

/// [`Agents::directory_from`]'s I/O, read off the mailbox: the durable rows
/// in creation order, the lineage of `session` and of every row the policy
/// does not know yet, the mesh engine names and every row's job counts.
struct PeerRead {
    rows: Vec<SessionSummary>,
    lineages: Vec<(SessionId, anyhow::Result<store::communication::Lineage>)>,
    engines: (String, HashMap<String, String>),
    counts: HashMap<SessionId, (u16, u16)>,
    details: HashMap<SessionId, tools::SessionWaitingDetails>,
}

impl PeerRead {
    async fn fetch(
        store: &Store,
        policy: &SharedPolicy,
        session: SessionId,
    ) -> Result<Self, String> {
        let mut rows = store.list_sessions().await.map_err(|e| e.to_string())?;
        rows.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.0.cmp(&b.id.0)));
        let mut lineages = Vec::new();
        for id in std::iter::once(session).chain(rows.iter().map(|r| r.id)) {
            let known = policy.0.read().root_of(id).is_ok();
            if !known {
                lineages.push((id, store.lineage(id).await));
            }
        }
        let ids: Vec<SessionId> = rows.iter().map(|r| r.id).collect();
        let details = view::job_waiting_details(&ids).await;
        let counts = view::counts_from_details(&details);
        Ok(Self {
            engines: peer_mesh::engine_names().await,
            counts,
            details,
            rows,
            lineages,
        })
    }
}

impl Agents {
    /// [`PeerRead::fetch`] then [`Self::directory_from`] in one go.
    #[cfg(test)]
    async fn directory(&mut self, session: SessionId) -> Result<Vec<PeerInfo>, String> {
        let read = PeerRead::fetch(&self.store, &self.communication, session).await?;
        self.directory_from(session, read)
    }

    /// The full permitted directory for `session` (50 §5.1) in stable order:
    /// same-tree sessions (parent, children, siblings, ancestors,
    /// descendants), then other `owner` roots and their trees when this
    /// root is `owner`, then configured remotes. Each local candidate passes
    /// [`Policy::route`]; nothing dormant is woken and no network is probed.
    /// Every row is mirrored first, so `route` never fails on a dangling link.
    fn directory_from(
        &mut self,
        session: SessionId,
        read: PeerRead,
    ) -> Result<Vec<PeerInfo>, String> {
        let PeerRead {
            rows,
            lineages,
            engines,
            counts,
            details,
        } = read;
        for (id, lineage) in lineages {
            self.apply_lineage(id, lineage);
        }
        let root = {
            let p = self.communication.0.read();
            p.enabled(session).map_err(|e| e.to_string())?;
            p.root_of(session).map_err(|e| e.to_string())?
        };
        let me_parent = rows.iter().find(|r| r.id == session).and_then(|r| r.parent);
        // 69 P: engine display names, asked once; rows owned elsewhere are
        // `remote` (no activity here — their owner would know), ours carry
        // this engine's name for symmetry.
        let (me_name, names) = engines;
        // 183 §6.6: which owners are connected now, for `reachable` on remote rows.
        let connected = mesh::connected_ids().unwrap_or_default();
        // Rows keep their session id for the activity lookup, which runs once
        // the policy guard is released.
        let mut same = Vec::new();
        let mut other = Vec::new();
        {
            let mut p = self.communication.0.write();
            for r in &rows {
                if r.id == session || p.route(session, r.id).is_err() {
                    continue;
                }
                let Ok(their_root) = p.root_of(r.id) else {
                    continue;
                };
                let relationship = if their_root != root {
                    PeerRelationship::Root
                } else if Some(r.id) == me_parent {
                    PeerRelationship::Parent
                } else if r.parent == Some(session) {
                    PeerRelationship::Child
                } else if r.parent.is_some() && r.parent == me_parent {
                    PeerRelationship::Sibling
                } else if descends(&rows, r.id, session) {
                    PeerRelationship::Descendant
                } else if descends(&rows, session, r.id) {
                    PeerRelationship::Ancestor
                } else {
                    // Same tree, another branch: reachable like a descendant.
                    PeerRelationship::Descendant
                };
                let name = if their_root == root {
                    r.name
                        .clone()
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| short(r.id))
                } else if r.id == their_root {
                    p.state(Some(their_root))
                        .ok()
                        .and_then(|s| s.alias)
                        .unwrap_or_else(|| short(r.id))
                } else {
                    r.name
                        .clone()
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| short(r.id))
                };
                let kind = self.row_kind(r);
                let remote = !r.here && !r.owner.is_empty();
                let state = if remote {
                    PeerState::Remote
                } else {
                    self.row_state(r.id)
                };
                let title = (!r.title.trim().is_empty()).then(|| r.title.clone());
                let project = r.project.clone().filter(|s| !s.trim().is_empty());
                let parent = r.parent.map(|id| format!("session:{id}"));
                let row_root = (their_root != r.id).then(|| format!("session:{their_root}"));
                let info = PeerInfo {
                    address: format!("session:{}", r.id),
                    name,
                    kind,
                    relationship,
                    state,
                    // 141 D10: a watch-only child is listed, never messaged.
                    send: r.observed.is_none(),
                    // An external harness cannot call theuth peer tools (50
                    // §6.4); a node child can, back over its conn (67 §8).
                    reply: kind != PeerKind::Acp && r.observed.is_none(),
                    stream: false,
                    activity: None,
                    title,
                    tags: r.tags.clone(),
                    engine: Some(if remote {
                        peer_mesh::engine_name(&names, &r.owner)
                    } else {
                        me_name.clone()
                    }),
                    // 183 §6.6: whether the owner is connected now.
                    reachable: remote.then(|| connected.contains(&r.owner)),
                    project,
                    parent,
                    root: row_root,
                };
                if their_root == root {
                    same.push((r.id, info));
                } else {
                    other.push((r.id, info));
                }
            }
        }
        same.extend(other);
        // Remote rows have no activity here: their owner's engine would know.
        let mut activity = self.view().activity_of_rows_with_details(
            rows.iter().filter(|r| r.here || r.owner.is_empty()),
            &counts,
            &details,
        );
        let now = Instant::now();
        let mut out: Vec<PeerInfo> = same
            .into_iter()
            .map(|(id, mut info)| {
                if info.state != PeerState::Remote {
                    info.activity = activity
                        .remove(&id)
                        .map(|a| peer_activity(a, self.activity.stalled_secs(id, now)));
                }
                info
            })
            .collect();
        // 67 §8: the session on another engine that opened this root, first —
        // it is the only peer `parent` names here, and nothing else lists it.
        if let Some(p) = self.remote_parent.get(&session) {
            out.insert(0, remote_parent_row(p));
        }
        out.extend(self.network.remote_peers(root));
        Ok(out)
    }

    /// A row's backend as a directory shows it.
    fn row_kind(&self, r: &SessionSummary) -> PeerKind {
        match &r.agent {
            None => PeerKind::Native,
            // `"<node>"` is a theuth there and answers back over its
            // conn (67 §8); `"<harness>@<node>"` is that harness, which
            // has no peer tools, like a local one.
            Some(a)
                if crate::peers::parse_agent(a).is_ok_and(|(h, e)| {
                    h.is_none() && self.nodes.read().is_ok_and(|n| n.contains_key(e))
                }) =>
            {
                PeerKind::Node
            }
            Some(_) => PeerKind::Acp,
        }
    }

    /// The coarse liveness of a session this engine owns.
    fn row_state(&self, id: SessionId) -> PeerState {
        if self.approvals.contains_key(&id) || self.running.contains(&id) {
            PeerState::Running
        } else if self.waits.values().any(|w| w.session == id) {
            PeerState::Awaiting
        } else if self.live(id).is_some() {
            PeerState::Idle
        } else {
            PeerState::Stored
        }
    }

    /// 200 (D5, the live half) of `row`, a session this engine owns whose lineage is
    /// mirrored: `Policy::reachable_from_owner` and no contact's inbox on it or its root;
    /// `sendable` when ordinary unscoped peer intake takes it (not observed, its tree not
    /// paused). The row half is the caller's.
    pub(crate) fn full_access_live(
        &self,
        row: &SessionSummary,
    ) -> crate::communication::network::access::Eligibility {
        let (visible, root) = {
            let p = self.communication.0.read();
            let root = p.root_of(row.id).ok();
            (p.reachable_from_owner(row.id), root)
        };
        let inbox = |s: SessionId| self.network.contact_inbox(s);
        let visible = visible && !inbox(row.id) && root.is_some_and(|r| !inbox(r));
        let paused =
            self.paused.contains_key(&row.id) || root.is_some_and(|r| self.paused.contains_key(&r));
        let observed = row.kind == SessionKind::Observed || row.observed.is_some();
        crate::communication::network::access::Eligibility {
            visible,
            sendable: visible && !observed && !paused,
        }
    }
}

impl Message<crate::communication::network::access::FullAccessList> for Agents {
    type Reply = kameo::reply::DelegatedReply<
        Result<Vec<crate::communication::network::access::ListedSession>, String>,
    >;

    /// 200 (D7): the rows, their row half, owners, lineages and job counts are read off the
    /// mailbox; the live half and the activity come back to it ([`FullAccessRead`]).
    async fn handle(
        &mut self,
        m: crate::communication::network::access::FullAccessList,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (store, policy) = (self.store.clone(), self.communication.clone());
        let me = ctx.actor_ref().clone();
        ctx.spawn(async move {
            let read = FullAccessRead::fetch(&store, &policy).await?;
            me.ask(FullAccessListed { m, read })
                .await
                .map_err(|e| match e {
                    SendError::HandlerError(e) => e,
                    e => e.to_string(),
                })
        })
    }
}

/// 200 (D7): the I/O of one member listing, off the mailbox: this engine's own rows that
/// pass the row half, the lineages the policy lacks, their job counts.
struct FullAccessRead {
    rows: Vec<SessionSummary>,
    lineages: Vec<(SessionId, anyhow::Result<store::communication::Lineage>)>,
    counts: HashMap<SessionId, (u16, u16)>,
    details: HashMap<SessionId, tools::SessionWaitingDetails>,
}

impl FullAccessRead {
    async fn fetch(store: &Store, policy: &SharedPolicy) -> Result<Self, String> {
        use crate::communication::network::access::row_eligibility;
        use crate::store::contacts::Owner;
        let mut rows = Vec::new();
        for r in store.list_sessions().await.map_err(|e| e.to_string())? {
            if matches!(store.owner_strict(r.id).await, Ok(Owner::Here))
                && row_eligibility(store, r.id).await
            {
                rows.push(r);
            }
        }
        let mut lineages = Vec::new();
        for r in &rows {
            if policy.0.read().root_of(r.id).is_err() {
                lineages.push((r.id, store.lineage(r.id).await));
            }
        }
        let ids: Vec<SessionId> = rows.iter().map(|r| r.id).collect();
        let details = view::job_waiting_details(&ids).await;
        let counts = view::counts_from_details(&details);
        Ok(Self {
            counts,
            details,
            rows,
            lineages,
        })
    }
}

/// `ask` (internal): [`FullAccessList`] once its [`FullAccessRead`] is in.
struct FullAccessListed {
    m: crate::communication::network::access::FullAccessList,
    read: FullAccessRead,
}

impl Message<FullAccessListed> for Agents {
    type Reply = Result<Vec<crate::communication::network::access::ListedSession>, String>;

    async fn handle(
        &mut self,
        FullAccessListed { m, read }: FullAccessListed,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        use crate::communication::network::access::{self, ListedSession};
        let FullAccessRead {
            rows,
            lineages,
            counts,
            details,
        } = read;
        for (id, lineage) in lineages {
            self.apply_lineage(id, lineage);
        }
        let mut activity =
            self.view()
                .activity_of_rows_with_details(rows.iter(), &counts, &details);
        let now = Instant::now();
        let listed = rows
            .iter()
            .filter_map(|r| {
                let e = self.full_access_live(r);
                if !e.visible {
                    return None;
                }
                let kind = self.row_kind(r);
                Some(ListedSession {
                    session: r.id,
                    title: Some(r.title.clone()).filter(|t| !t.is_empty()),
                    kind,
                    state: self.row_state(r.id),
                    send: e.sendable,
                    reply: kind != PeerKind::Acp && r.observed.is_none(),
                    activity: activity
                        .remove(&r.id)
                        .map(|a| peer_activity(a, self.activity.stalled_secs(r.id, now))),
                })
            })
            .filter(|s| access::member_admits(&m.req, s, &m.machine))
            .collect();
        Ok(access::member_page(listed, m.req.after, m.req.limit))
    }
}

/// The `parent` row of a root a remote theuth opened (67 §8): addressed as
/// `parent`, answerable, never dormant or woken by listing.
fn remote_parent_row(p: &RemoteParent) -> PeerInfo {
    PeerInfo {
        address: "parent".to_owned(),
        name: match &p.engine {
            Some(e) => format!("parent (session {} on {e})", p.session),
            None => format!("parent (session {})", p.session),
        },
        kind: PeerKind::Parent,
        relationship: PeerRelationship::Parent,
        state: PeerState::Idle,
        send: true,
        reply: true,
        stream: false,
        activity: None,
        title: None,
        tags: Vec::new(),
        engine: p.engine.clone(),
        reachable: None,
        project: None,
        parent: None,
        root: None,
    }
}

/// [`SessionActivity`] as a directory row shows it (62 §3.4): liveness
/// detail without `Awaiting { from }` / `Approval { tool }` content. `Stored`
/// when no actor is loaded (except observed children whose harness reports
/// `Running`/`Approval`); `Offline` is never derived here (no node-down
/// notion reaches the supervisor).
fn peer_activity(a: SessionActivity, stalled_secs: Option<u64>) -> PeerActivity {
    let state = if !a.live && !matches!(a.state, AgentState::Running | AgentState::Approval { .. })
    {
        PeerLiveState::Stored
    } else {
        match a.state {
            AgentState::Idle => PeerLiveState::Idle,
            AgentState::Running => PeerLiveState::Running,
            AgentState::Awaiting { .. } => PeerLiveState::Awaiting,
            AgentState::Approval { .. } => PeerLiveState::Approval,
            AgentState::Error => PeerLiveState::Error,
            AgentState::Cancelled => PeerLiveState::Cancelled,
        }
    };
    PeerActivity {
        state,
        last_active: a.last_active,
        turn_secs: a
            .turn_started_at
            .map(|t| (Utc::now() - t).num_seconds().max(0) as u64),
        jobs: a.jobs,
        ptys: a.ptys,
        children: a.children,
        working_children: a.working_children,
        stalled_secs,
        activity: a.activity,
        waiting_on: a.waiting_on,
    }
}

/// 183 review 1: a contact's export rows listed by default; `kind: contact` lists them all.
const CONTACT_ROWS: usize = 8;

/// `discover_peers` order and `active_only` filter (62 §3.4). 183 F6 (review 1): first the
/// asking session's own tree (parent, children, siblings, ancestors, descendants), then
/// contacts with their export rows (at most [`CONTACT_ROWS`] each unless `all_contact_rows`;
/// the contact's row then says how to list the rest), then everything else (other roots,
/// stored sessions, remote agents); inside each, working rows first, then most recently
/// active, ties in [`Agents::directory`]'s order. `active_only` keeps contacts. Contact rows
/// keep their order (200: a contact's listed sessions stay under its row); answers each
/// contact's hidden row count.
fn arrange(
    rows: &mut Vec<PeerInfo>,
    active_only: bool,
    all_contact_rows: bool,
) -> HashMap<String, usize> {
    use crate::communication::is_contact_row;
    if active_only {
        rows.retain(|p| is_contact_row(p) || p.activity.as_ref().is_some_and(PeerActivity::active));
    }
    let group = |p: &PeerInfo| {
        if is_contact_row(p) {
            1
        } else if matches!(
            p.relationship,
            PeerRelationship::Parent
                | PeerRelationship::Child
                | PeerRelationship::Sibling
                | PeerRelationship::Ancestor
                | PeerRelationship::Descendant
        ) {
            0
        } else {
            2
        }
    };
    rows.sort_by_key(|p| {
        let a = p.activity.as_ref().filter(|_| !is_contact_row(p));
        (
            group(p),
            std::cmp::Reverse((
                a.is_some_and(PeerActivity::active),
                a.and_then(|a| a.last_active),
            )),
        )
    });
    let mut hidden: HashMap<String, usize> = HashMap::new();
    if all_contact_rows {
        return hidden;
    }
    let mut listed: HashMap<String, usize> = HashMap::new();
    rows.retain(|p| {
        let Some((contact, _)) = p.name.split_once('/').filter(|_| is_contact_row(p)) else {
            return true;
        };
        let n = listed.entry(contact.to_owned()).or_default();
        *n += 1;
        if *n <= CONTACT_ROWS {
            return true;
        }
        *hidden.entry(contact.to_owned()).or_default() += 1;
        false
    });
    for p in rows.iter_mut().filter(|p| is_contact_row(p)) {
        if let Some(n) = hidden.get(&p.name) {
            p.title = Some(format!(
                "+{n} more: discover_peers(kind=\"contact\", query=\"{}\")",
                p.name
            ));
        }
    }
    hidden
}

/// `s` is a strict descendant of `ancestor` among `rows`.
fn descends(rows: &[SessionSummary], mut s: SessionId, ancestor: SessionId) -> bool {
    for _ in 0..rows.len() {
        match rows.iter().find(|r| r.id == s).and_then(|r| r.parent) {
            Some(p) if p == ancestor => return true,
            Some(p) => s = p,
            None => return false,
        }
    }
    false
}

/// Short session id for a nameless peer row: the first 8 hex chars.
fn short(id: SessionId) -> String {
    id.to_string().chars().take(8).collect()
}

impl Message<GetPeerMessage> for Agents {
    type Reply = Result<PeerRecord, String>;

    async fn handle(
        &mut self,
        m: GetPeerMessage,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let mut r = self
            .store
            .peer_record(m.session, m.id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "unknown message".to_string())?;
        self.network.name_peers(&mut r);
        Ok(r)
    }
}

impl Agents {
    /// Live-waiter derived pending sets for `session` (50 §5.3):
    /// `(awaiting_answer, awaiting_reply)` = received requests whose sender
    /// is blocked on `session`, and `session`'s own sent requests it is
    /// blocked on. Never abandoned oneshots.
    fn pending_requests(&self, session: SessionId) -> (Vec<Uuid>, Vec<Uuid>) {
        let me = format!("session:{session}");
        let mut received = Vec::new();
        let mut sent = Vec::new();
        for (id, w) in &self.waits {
            if w.to == me {
                received.push(*id);
            }
            if w.session == session {
                sent.push(*id);
            }
        }
        (received, sent)
    }
}

impl Message<ListPeerMessages> for Agents {
    type Reply = Result<PeerMessagePage, String>;

    async fn handle(
        &mut self,
        m: ListPeerMessages,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let limit = m
            .limit
            .filter(|l| *l > 0)
            .unwrap_or(DISCOVER_DEFAULT_LIMIT)
            .min(DISCOVER_MAX_LIMIT);
        let after: Option<Uuid> = match &m.cursor {
            Some(c) => Some(c.parse().map_err(|_| "unknown cursor".to_string())?),
            None => None,
        };
        let (received, sent) = self.pending_requests(m.session);
        if m.pending_only {
            // Bounded by the wait caps: load each live request's own record.
            let mut messages = Vec::with_capacity(received.len() + sent.len());
            for id in received.iter().chain(&sent) {
                if let Some(r) = self
                    .store
                    .peer_record(m.session, *id)
                    .await
                    .map_err(|e| e.to_string())?
                {
                    messages.push(r);
                }
            }
            messages.sort_by_key(|m| std::cmp::Reverse(m.created_at));
            for r in &mut messages {
                self.network.name_peers(r);
            }
            return Ok(PeerMessagePage {
                awaiting_answer: received,
                awaiting_reply: sent,
                messages,
                cursor: None,
            });
        }
        let mut messages = self
            .store
            .peer_records(m.session, after, limit)
            .await
            .map_err(|e| e.to_string())?;
        for r in &mut messages {
            self.network.name_peers(r);
        }
        let cursor = (messages.len() == usize::from(limit))
            .then(|| messages.last().map(|r| r.receipt.id.to_string()))
            .flatten();
        let on_page = |set: &[Uuid]| -> Vec<Uuid> {
            messages
                .iter()
                .map(|r| r.receipt.id)
                .filter(|id| set.contains(id))
                .collect()
        };
        Ok(PeerMessagePage {
            awaiting_answer: on_page(&received),
            awaiting_reply: on_page(&sent),
            messages,
            cursor,
        })
    }
}

impl Message<AnswerPeerRequest> for Agents {
    type Reply = Result<PeerReceipt, String>;

    async fn handle(
        &mut self,
        m: AnswerPeerRequest,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // The durable record decides which side the human acts for.
        let request = self
            .store
            .peer_record(m.session, m.reply_to)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "no such pending request for this session".to_string())?;
        let me = format!("session:{}", m.session);
        if request.from == me {
            // The blocked sender's own request: resolve its wait as the owner,
            // no peer identity forged, the recipient's copy untouched.
            let awaiting_reply = self
                .waits
                .get(&m.reply_to)
                .is_some_and(|w| w.session == m.session)
                || self.activity.blocking_waits.values().any(|w| {
                    w.caller == m.session
                        && w.conditions
                            .contains(&crate::activity::PeerMessageCondition::Replied(m.reply_to))
                });
            if !awaiting_reply {
                return Err("this session is not awaiting a reply to that message".into());
            }
            let text = self.redact(&m.text).into_owned();
            if text.len() > PEER_TEXT_MAX {
                return Err(format!("answer exceeds {PEER_TEXT_MAX} bytes"));
            }
            let original = self
                .store
                .owner_answer(m.reply_to, m.session, &text)
                .await
                .map_err(comm_err)?;
            self.rt
                .publish(AgentEvent::MessageDelivered {
                    session: m.session,
                    from: "you".into(),
                    text,
                    contact: false,
                })
                .await;
            self.settle_wait_and_emit(&original).await;
            if let Some(target) = PeerAddress::local(&request.receipt.to)
                && let Some(reply_text) = original.reply.as_deref()
            {
                self.settle_reply_waits(
                    m.session,
                    target,
                    m.reply_to,
                    original.id,
                    reply_text,
                    false,
                );
            }
            self.peer_changed(&original).await;
            return Ok(original);
        }
        if request.receipt.to != me {
            return Err("no such pending request for this session".into());
        }
        let sender = PeerAddress::local(&request.from);
        let text = self.redact(&m.text).into_owned();
        if text.len() > PEER_TEXT_MAX {
            return Err(format!("answer exceeds {PEER_TEXT_MAX} bytes"));
        }
        let Some(sender) = sender else {
            // A remote requester (`peer:<binding>`): the answer travels on
            // its task channel, addressed by the binding's live alias.
            let binding: Uuid = request
                .from
                .strip_prefix("peer:")
                .and_then(|b| b.parse().ok())
                .ok_or_else(|| "unknown message".to_string())?;
            let alias = self
                .store
                .peer_binding_by_id(binding)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "the requesting peer's binding was revoked".to_string())?
                .alias;
            let receipt = self
                .network_send(m.session, &alias, &text, None, Some(m.reply_to), false)
                .await?;
            // Provenance: the human answered for this session.
            let _ = self.store.owner_answer(m.reply_to, m.session, &text).await;
            return Ok(receipt);
        };
        let routed = self.communication.0.write().route(m.session, sender);
        let generation = routed.map_err(|e| self.route_error(m.session, sender, e))?;
        let (from_key, to_key) = (format!("session:{}", m.session), request.from.clone());
        let reply = self
            .store
            .accept_exchange(&AcceptExchange {
                sender: &from_key,
                recipient: &to_key,
                sender_session: Some(m.session),
                recipient_session: Some(sender),
                request_id: None,
                reply_to: Some(m.reply_to),
                request_scope: request.request_scope,
                generation: generation.revision() as i64,
                body: &text,
            })
            .await
            .map_err(comm_err)?;
        // Provenance: the reply travels as `session:<recipient>`, its author is the human.
        let original = self
            .store
            .owner_answer(m.reply_to, m.session, &text)
            .await
            .map_err(comm_err)?;
        self.rt
            .publish(AgentEvent::MessageDelivered {
                session: m.session,
                from: "you".into(),
                text: text.clone(),
                contact: false,
            })
            .await;
        let wait_settled = self.settle_wait_and_emit(&original).await;
        let mut taken = wait_settled;
        if let Some(reply_text) = original.reply.as_deref() {
            taken |= self.settle_reply_waits(
                sender,
                m.session,
                m.reply_to,
                reply.id,
                reply_text,
                !wait_settled,
            );
        }
        if taken {
            let settled = self
                .store
                .consume_exchange_direct(reply.id, sender, generation.revision() as i64)
                .await
                .map_err(comm_err)?
                .unwrap_or(reply);
            self.peer_changed(&settled).await;
            self.peer_changed(&original).await;
            return Ok(settled);
        }
        // Nobody waits any more: the answer is delivered once as correlated input.
        self.peer_changed(&reply).await;
        let record = self
            .store
            .peer_record(sender, reply.id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "unknown message".to_string())?;
        self.enqueued.insert(reply.id);
        if let Err(reason) = self.enqueue_peer(record, generation, false, false).await {
            self.enqueued.remove(&reply.id);
            let failed = self
                .store
                .fail_exchange(reply.id, &reason)
                .await
                .unwrap_or(reply);
            self.peer_changed(&failed).await;
            return Err(reason);
        }
        Ok(reply)
    }
}

impl Message<NewRootSession> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(
        &mut self,
        m: NewRootSession,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let id = self.new_root(m.cwd.as_deref(), m.scope, None, None).await?;
        let memory = self.resolve_chat_memory(None, Retention::Durable);
        self.apply_durable_memory(id, memory).await?;
        Ok(id)
    }
}

impl Agents {
    /// Resolved per-kind context mode defaults (`agent.memory_default.*` over
    /// legacy `agent.endless.default_*`).
    fn memory_defaults(&self) -> MemoryDefaults {
        self.cfg.memory_default.resolve(&self.cfg.endless)
    }

    /// Degrade a default `Log` mode to `Epochs` for private sessions or when
    /// `agent.log.index` is off.
    fn degrade_default_memory(&self, mode: MemoryMode, retention: Retention) -> MemoryMode {
        if mode == MemoryMode::Log && (retention != Retention::Durable || !self.cfg.log.index) {
            MemoryMode::Epochs
        } else {
            mode
        }
    }

    /// Resolve a chat session's memory mode: an explicit pick stands (callers
    /// validate it against retention and index state); an absent pick uses
    /// `memory_defaults().chat` and degrades `Log` → `Epochs` for private
    /// sessions or when `agent.log.index` is off.
    fn resolve_chat_memory(
        &self,
        explicit: Option<MemoryMode>,
        retention: Retention,
    ) -> MemoryMode {
        match explicit {
            Some(mode) => mode,
            None => self.degrade_default_memory(self.memory_defaults().chat, retention),
        }
    }

    /// Resolve a native subagent's memory mode from `memory_defaults().subagent`
    /// (defaulting to `Epochs` when unset), degrading `Log` → `Epochs` for
    /// private sessions or when `agent.log.index` is off. Subagents never
    /// inherit their parent's mode.
    fn resolve_subagent_memory(&self, retention: Retention) -> MemoryMode {
        let mode = self
            .memory_defaults()
            .subagent
            .unwrap_or(MemoryMode::Epochs);
        self.degrade_default_memory(mode, retention)
    }

    /// Apply a non-epochs memory mode to a newly created durable session.
    async fn apply_durable_memory(&self, id: SessionId, memory: MemoryMode) -> Result<(), String> {
        if memory == MemoryMode::Endless {
            self.endless
                .set_mode(id, memory, 0, UnitFilter::All)
                .await
                .map_err(|e| format!("fractal context: {e:#}"))?;
            tracing::info!(session = %id, "endless: created in endless mode");
        } else if memory == MemoryMode::Log {
            self.store
                .set_session_memory(id, MemoryMode::Log)
                .await
                .map_err(|e| format!("log mode: {e:#}"))?;
            tracing::info!(session = %id, "log: created in log mode");
        }
        Ok(())
    }
    /// A durable root: created, `cwd` recorded, scope declared (50 §2.1).
    /// `model`/`effort` are the root's own (`CreateSessionOptions`); `None` = the default.
    pub(crate) async fn new_root(
        &mut self,
        cwd: Option<&Path>,
        scope: PeerScope,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<SessionId, String> {
        let (id, _) = self
            .session(None, None, None, (model, effort))
            .await
            .map_err(|e| format!("{e:#}"))?;
        if let Some(cwd) = cwd {
            self.store
                .set_cwd(id, cwd)
                .await
                .map_err(|e| format!("{e:#}"))?;
            // 183 §12.5: a chat started in a folder works there, as a take
            // seats it there (§5.5); a path missing here keeps the default.
            if cwd.is_dir() {
                tools::seat::set_cwd(id, Some(cwd.to_path_buf()));
            }
        }
        if scope != PeerScope::Isolated {
            self.store
                .set_root_scope(id, scope, None)
                .await
                .map_err(comm_err)?;
            self.communication
                .0
                .write()
                .set_scope(id, scope, None)
                .map_err(|e| e.to_string())?;
            self.communication_changed(Some(id)).await;
        }
        Ok(id)
    }

    /// The durable half of [`CreateSession`]: a root with its own model and
    /// effort, its project label, and — for a remote parent's `tools` (67 §8)
    /// — a ceiling installed exactly as [`SpawnChild`] installs a subagent's.
    /// This root tops its own chain, so `cap_for` is simply `cap` for it and
    /// its descendants.
    async fn create_durable(
        &mut self,
        cwd: Option<&Path>,
        project: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        cap: Option<Risk>,
        remote: Option<RemoteParent>,
    ) -> Result<SessionId, String> {
        let id = self.new_root(cwd, PeerScope::Owner, model, effort).await?;
        if project.is_some() {
            self.store
                .set_project(id, project)
                .await
                .map_err(|e| e.to_string())?;
            self.search.invalidate();
        }
        if let Some(cap) = cap {
            self.install_cap(id, cap).await;
        }
        if let Some(remote) = remote {
            self.store
                .set_remote_parent(id, &remote.session, remote.engine.as_deref())
                .await
                .map_err(|e| e.to_string())?;
            self.remote_parent.insert(id, remote);
        }
        Ok(id)
    }

    /// Remember `cap` for the board row and put it on the registry before the
    /// session's first `ListTools`; `cap_for` takes the minimum down the tree,
    /// so a capped session cannot spawn a looser one.
    pub(crate) async fn install_cap(&mut self, id: SessionId, cap: Risk) {
        self.caps.insert(id, cap);
        if let Ok(Some(reg)) = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR) {
            let _ = reg
                .tell(SetCap {
                    session: id,
                    cap: Some(cap),
                })
                .await;
        }
    }

    /// A title set by the harness (a contact's inbox, 183 §7.6) stands: the session's first
    /// turn does not seed one from its input, as after a rename.
    pub(crate) async fn mark_titled(&self, id: SessionId) {
        if let Some(Live {
            actor: LiveActor::Native(a),
            ..
        }) = self.sessions.get(&id)
        {
            let _ = a.tell(crate::loop_::Titled).await;
        }
    }
}

/// 183 Z3-R2 (M4): the cap a child spawned now gets as its own: for a native child the
/// stricter of what the spawner asked for and the spawner's ceiling at that moment (its own,
/// an ancestor's), so it never outlives it uncapped. An external harness keeps the cap it
/// was asked with (an owner desk's ceiling rides in its brief; a contact session spawns
/// nothing at all, Z3-R4).
fn child_cap(requested: Option<Risk>, ceiling: Option<Risk>, external: bool) -> Option<Risk> {
    if external {
        return requested;
    }
    match (requested, ceiling) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// [`runtime::write_config_value`] with an atomic replace: the edit lands
/// in a sibling temp file that is renamed over `path`, so a failed write
/// leaves the old file intact (50 §8).
fn write_config_atomic(path: &Path, section: &str, key: &str, value: &str) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("yaml.{}.tmp", std::process::id()));
    match std::fs::copy(path, &tmp) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if let Err(e) = runtime::write_config_value(&tmp, section, key, value) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, path)
}

impl Agents {
    /// Identity lines of a subagent (design doc 07 §10), or of a root a
    /// remote theuth opened (67 §8); `""` for any other root session.
    fn peer_context(&self, session: SessionId) -> String {
        // 125 §4.2: the advisor is told nothing about peers and has no `send_message`.
        if self.advisors.contains(&session) {
            return String::new();
        }
        if let Some(p) = self.remote_parent.get(&session) {
            let engine = p.engine.as_deref().unwrap_or("another engine");
            return format!(
                "## Peers\nYou were opened by session {} on engine {engine} (address it as `parent`; send_message to it, its messages reach you as <message> inputs).\nYour final message is delivered to it when your turn ends.",
                p.session
            );
        }
        // 238: a desk stream shares its desk's byte-identical system prompt (no subagent
        // `## Peers` block; stream identity and siblings arrive in the volatile input suffix).
        if self
            .sessions
            .get(&session)
            .is_some_and(|l| l.kind == SessionKind::Stream)
        {
            return String::new();
        }
        match self.sessions.get(&session).and_then(|l| l.parent.as_ref()) {
            Some((parent, name)) => format!(
                "## Peers\nYou are `{name}`, a subagent of session {parent} (address it as `parent`).\nYour final message is delivered to the parent when your turn ends."
            ),
            None => String::new(),
        }
    }

    fn skills_dir(&self) -> std::path::PathBuf {
        skills::dir(&self.rt.data_dir)
    }
}

impl Message<PeerContext> for Agents {
    type Reply = String;

    async fn handle(&mut self, m: PeerContext, _: &mut Context<Self, Self::Reply>) -> String {
        self.peer_context(m.session)
    }
}

impl Agents {
    /// 141 §7.7: stop watch-only `row` through the live harness actor that
    /// runs it — its parent, or the nearest ACP ancestor when nested. No
    /// live harness: nothing to tell; the row is already lost or terminal.
    async fn cancel_observed(&self, row: SessionSummary) {
        #[cfg(not(target_os = "ios"))]
        {
            let mut parent = row.parent;
            let mut hops = 0;
            while let Some(p) = parent
                && hops < 8
            {
                if let Some(LiveActor::Acp(a)) = self.live(p) {
                    let _ = a.tell(CancelObserved { child: row.id }).await;
                    return;
                }
                parent = self
                    .store_for(p)
                    .session(p)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|r| r.parent);
                hops += 1;
            }
        }
        tracing::info!(session = %row.id, "cancel: watch-only child has no live harness");
    }

    /// Engine start (141 §7.8, D11): non-terminal watch-only children whose
    /// harness is not live become `unknown` / "lost contact"; each is
    /// published so an open UI updates.
    async fn mark_observed_lost(&self) {
        #[cfg(not(target_os = "ios"))]
        let live: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(_, l)| matches!(l.actor, LiveActor::Acp(_)) && l.actor.is_alive())
            .map(|(id, _)| *id)
            .collect();
        #[cfg(target_os = "ios")]
        let live: Vec<SessionId> = Vec::new();
        let lost = match self.store.mark_observed_lost(&live).await {
            Ok(lost) => lost,
            Err(e) => {
                tracing::warn!("mark_observed_lost: {e:#}");
                return;
            }
        };
        for id in lost {
            let Ok(Some(row)) = self.store.session(id).await else {
                continue;
            };
            let (Some(parent), Some(observed)) = (row.parent, row.observed) else {
                continue;
            };
            self.rt
                .publish(AgentEvent::ObservedChildChanged {
                    parent,
                    child: id,
                    name: row.name.unwrap_or_default(),
                    model: row.harness_model,
                    observed,
                })
                .await;
        }
    }
}

impl Message<ListActivity> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<AgentInfo>>;

    /// 176 E1: the session list, job counts and last replies are read off
    /// the mailbox, over the state as of this handler.
    async fn handle(
        &mut self,
        _: ListActivity,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let view = self.view();
        ctx.spawn(async move { view.activity_rows().await })
    }
}

impl Message<ActivityOf> for Agents {
    type Reply = kameo::reply::DelegatedReply<HashMap<SessionId, SessionActivity>>;

    async fn handle(&mut self, m: ActivityOf, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let view = self.view();
        ctx.spawn(async move { view.activity_for(&m.0).await })
    }
}

/// A session doing work of its own (62 §0.2): state `Running | Awaiting |
/// Approval`, or owning a running job or PTY. The desktop's `active`.
fn broadcast_active(a: &SessionActivity) -> bool {
    a.jobs + a.ptys > 0
        || matches!(
            a.state,
            AgentState::Running | AgentState::Awaiting { .. } | AgentState::Approval { .. }
        )
}

/// What [`BroadcastTargets::Running`] selects out of `rows` (every session):
/// the roots that are [`broadcast_active`] themselves or have an active
/// descendant (child, grandchild, …), walked with
/// [`crate::auto_archive::root_of_each`]. Advisors don't count (125 §8.5).
/// Matches the desktop "Running roots" chip (`runningRoots` in broadcast.ts).
fn running_roots(
    rows: &[SessionSummary],
    activity: &HashMap<SessionId, SessionActivity>,
) -> HashSet<SessionId> {
    let members: Vec<SessionSummary> = rows
        .iter()
        .filter(|r| !matches!(r.kind, SessionKind::Advisor | SessionKind::System))
        .cloned()
        .collect();
    crate::auto_archive::root_of_each(&members)
        .into_iter()
        .filter(|(id, _)| activity.get(id).is_some_and(broadcast_active))
        .map(|(_, root)| root)
        .collect()
}

impl Agents {
    /// 62 §3.3 step 1: the rows `targets` names, in selector order, `before`
    /// filled, every resolved row `Skipped{"dry run"}` and an unknown id
    /// `Failed{"unknown session"}`. `Running`/`Roots` never name a child;
    /// `Running` names a root when it or any descendant subagent is active.
    async fn resolve_targets(&self, targets: &BroadcastTargets) -> Vec<BroadcastRow> {
        let view = self.view();
        let rows = view.all_rows().await;
        let ids: Vec<SessionId> = rows.iter().map(|r| r.id).collect();
        let mut activity = view.activity_of_rows(&rows, &view::job_counts(&ids).await);
        let by_id: HashMap<SessionId, &SessionSummary> = rows.iter().map(|r| (r.id, r)).collect();
        let row = |id: SessionId, before: SessionActivity| {
            let s = by_id[&id];
            BroadcastRow {
                session: id,
                title: s.title.clone(),
                parent: s.parent,
                before,
                outcome: BroadcastOutcome::Skipped {
                    reason: "dry run".into(),
                },
            }
        };
        match targets {
            BroadcastTargets::Roots => rows
                .iter()
                .filter(|r| r.parent.is_none())
                .filter_map(|r| {
                    let a = activity.remove(&r.id)?;
                    a.live.then(|| row(r.id, a))
                })
                .collect(),
            BroadcastTargets::Running => {
                let running = running_roots(&rows, &activity);
                rows.iter()
                    .filter(|r| running.contains(&r.id))
                    .filter_map(|r| Some(row(r.id, activity.remove(&r.id)?)))
                    .collect()
            }
            BroadcastTargets::Sessions { ids } => {
                let mut seen = HashSet::with_capacity(ids.len());
                ids.iter()
                    .filter(|id| seen.insert(**id))
                    .map(|&id| match activity.remove(&id) {
                        Some(a) => row(id, a),
                        None => BroadcastRow {
                            session: id,
                            title: String::new(),
                            parent: None,
                            before: SessionActivity::default(),
                            outcome: BroadcastOutcome::Failed {
                                error: "unknown session".into(),
                            },
                        },
                    })
                    .collect()
            }
        }
    }

    /// [`Broadcast`] (62 §3.3 steps 1–5). `Err` only for the target cap; every
    /// per-session outcome is a row, and a row's failure never stops the loop.
    #[cfg_attr(not(test), allow(dead_code))]
    async fn broadcast(&mut self, req: BroadcastRequest) -> Result<BroadcastReceipt, String> {
        self.broadcast_with_origin(req, InputOrigin::External).await
    }

    async fn broadcast_with_origin(
        &mut self,
        req: BroadcastRequest,
        origin: InputOrigin,
    ) -> Result<BroadcastReceipt, String> {
        let mut rows = self.resolve_targets(&req.targets).await;
        let max = self.cfg.broadcast.max_targets;
        let n = rows
            .iter()
            .filter(|r| !matches!(r.outcome, BroadcastOutcome::Failed { .. }))
            .count();
        if n > max {
            return Err(format!("too many targets ({n} > {max})"));
        }
        let id = Uuid::now_v7();
        let at = Utc::now();
        if req.dry_run {
            return Ok(BroadcastReceipt { id, at, rows });
        }
        // Skips are decided before the count in the marker line: `n` is what
        // is actually sent.
        let nodes = node_lines(&self.nodes);
        for r in &mut rows {
            if !matches!(r.outcome, BroadcastOutcome::Skipped { .. }) {
                continue;
            }
            let store_row = self
                .store_for(r.session)
                .session(r.session)
                .await
                .ok()
                .flatten();
            let reason = if store_row
                .as_ref()
                .and_then(|s| s.agent.as_deref())
                .is_some_and(|a| nodes.contains_key(a))
            {
                Some("remote node")
            } else if !r.before.live && r.parent.is_some() {
                Some("no actor and not a root")
            } else {
                None
            };
            if let Some(reason) = reason {
                r.outcome = BroadcastOutcome::Skipped {
                    reason: reason.into(),
                };
            } else {
                // Marks "send this one" for the loop below.
                r.outcome = BroadcastOutcome::Started;
            }
        }
        let n = rows
            .iter()
            .filter(|r| matches!(r.outcome, BroadcastOutcome::Started))
            .count();
        let short = &id.simple().to_string()[..4];
        let text = format!("[broadcast {short} · {n} sessions]\n{}", req.text);
        for r in &mut rows {
            if !matches!(r.outcome, BroadcastOutcome::Started) {
                continue;
            }
            let busy = self.running.contains(&r.session);
            let input_id = InputId::new();
            let sent = self
                .input(
                    r.session,
                    Some(input_id),
                    text.clone(),
                    req.files.clone(),
                    None,
                    origin,
                    req.delivery,
                    Some(crate::InputOrigin::User),
                )
                .await;
            r.outcome = match sent {
                Err(error) => BroadcastOutcome::Failed { error },
                Ok(()) if busy => BroadcastOutcome::Queued {
                    input_id,
                    delivery: req.delivery,
                },
                Ok(()) => BroadcastOutcome::Started,
            };
        }
        Ok(BroadcastReceipt { id, at, rows })
    }
}

impl Message<Broadcast> for Agents {
    type Reply = Result<BroadcastReceipt, String>;

    async fn handle(&mut self, m: Broadcast, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.broadcast_with_origin(m.0, InputOrigin::External).await
    }
}

impl Message<OwnerBroadcast> for Agents {
    type Reply = Result<BroadcastReceipt, String>;

    async fn handle(
        &mut self,
        OwnerBroadcast(req): OwnerBroadcast,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.broadcast_with_origin(req, InputOrigin::Owner).await
    }
}

/// First non-empty line of `text`, trimmed, cut to 80 chars with `…`.
fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    if line.chars().count() > 80 {
        let mut s: String = line.chars().take(79).collect();
        s.push('…');
        s
    } else {
        line.to_owned()
    }
}

impl Message<ListAgents> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<AgentInfo>>;

    /// 176 E1: read off the mailbox like [`ListActivity`].
    async fn handle(&mut self, m: ListAgents, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let view = self.view();
        ctx.spawn(async move { view.agents(m.session).await })
    }
}

impl Message<Roster> for Agents {
    type Reply = kameo::reply::DelegatedReply<String>;

    async fn handle(&mut self, m: Roster, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let view = self.view();
        ctx.spawn(async move {
            let agents = view.agents(m.session).await;
            if agents.is_empty() {
                return String::new();
            }
            let mut s = String::from("Subagents: ");
            for (i, a) in agents.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                s.push_str(&a.name);
                s.push_str(" (");
                s.push_str(a.state.word());
                s.push(')');
            }
            s
        })
    }
}

impl Message<ShowPrompt> for Agents {
    type Reply = String;

    async fn handle(&mut self, m: ShowPrompt, _: &mut Context<Self, Self::Reply>) -> String {
        let peers = m.session.map(|s| self.peer_context(s)).unwrap_or_default();
        let registry = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR)
            .ok()
            .flatten();
        // A live session's toolset override (06); a session without an actor has none.
        let toolset = match m.session.and_then(|s| self.live(s)?.native().ok()) {
            Some(a) => a.ask(GetToolset).await.unwrap_or_default(),
            None => None,
        };
        // Same audience rule as `Turn::rebase`: a subagent or a scheduler-opened root is unattended.
        let mut attended = true;
        if let Some(s) = m.session {
            let store = self.store_for(s);
            attended = store.depth(s).await.unwrap_or(0) == 0
                && !store.unattended(s).await.unwrap_or(false);
        }
        let prompt_state = crate::prompt_sections::load_state(&self.rt.data_dir);
        let mut blocks = String::new();
        if let Some(reg) = &registry
            && let Ok(mut b) = reg.ask(ListPrompts).await
        {
            let hidden_groups = reg
                .ask(HiddenGroups(m.session))
                .await
                .unwrap_or_default();
            crate::prompt_sections::apply_plugin_state(&mut b, &prompt_state);
            blocks = prompt_blocks(b, toolset.as_ref(), attended, &hidden_groups);
        }
        let subagent_model = self.subagent_model_id();
        let subagent_effort = self.subagent_effort();
        let identity = match m.session {
            Some(s) => self.identity_of(s).await,
            None => None,
        };
        // 125 §5.4: the paragraph shows while a link exists.
        let mut advised = false;
        if let Some(s) = m.session {
            advised = self
                .store_for(s)
                .advisor_link(s)
                .await
                .ok()
                .flatten()
                .is_some();
        }
        let loadout = match (m.session, &registry) {
            (Some(s), Some(reg)) => reg.ask(tools::GetLoadout(s)).await.ok().flatten(),
            _ => None,
        };
        let mut prompt = frame::baseline_dated_with_skills(
            &self.rt.data_dir,
            identity.as_deref(),
            &peers,
            &blocks,
            subagent_model.as_deref(),
            subagent_effort.as_deref(),
            attended,
            advised,
            // 125 R1.6: the root's `consult` paragraph while the cap allows the tool.
            advised && self.advisor_cfg.max_consults > 0,
            true,
            &std::env::current_dir().unwrap_or_default(),
            loadout.as_ref(),
        );
        let can_spawn = match m.session {
            Some(s) => self
                .check_can_spawn(s)
                .await
                .map(|(ok, _, _)| ok)
                .unwrap_or(true),
            None => true,
        };
        if self.pool.is_some()
            && toolset.as_ref().is_none_or(|t| t.runtime)
            && let Some(reg) = registry
            && let Ok(mut specs) = reg.ask(ListTools(m.session)).await
        {
            if !can_spawn {
                repl::filter_subagent_specs(&mut specs);
            }
            let runtime_header = if prompt_state.is_disabled("core.runtime") {
                Some("")
            } else {
                prompt_state
                    .overrides
                    .get("core.runtime")
                    .map(String::as_str)
            };
            let runtime_block =
                repl::prompt_block_with_header(&specs, self.cfg.runtime_only, runtime_header);
            if !runtime_block.is_empty() {
                prompt.push_str("\n\n");
                prompt.push_str(&runtime_block);
            }
        }
        if let Some(l) = &loadout {
            let menu = tools::on_request_menu(l);
            if !menu.is_empty() {
                prompt.push_str("\n\n");
                prompt.push_str(&menu);
            }
        }
        prompt
    }
}

impl Message<ListSkills> for Agents {
    type Reply = Vec<SkillMeta>;

    async fn handle(
        &mut self,
        _: ListSkills,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<SkillMeta> {
        skills::index(&self.skills_dir())
    }
}

impl Message<LoadSkill> for Agents {
    type Reply = Result<SkillBody, String>;

    async fn handle(
        &mut self,
        m: LoadSkill,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<SkillBody, String> {
        skills::load(&self.skills_dir(), &m.name)
    }
}

impl Message<AddSkill> for Agents {
    type Reply = Result<SkillMeta, String>;

    async fn handle(
        &mut self,
        m: AddSkill,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<SkillMeta, String> {
        skills::add(&self.skills_dir(), m)
    }
}

impl Message<RemoveSkill> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: RemoveSkill,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        skills::remove(&self.skills_dir(), &m.name)
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<AddSkillRepo> for Agents {
    type Reply = Result<Vec<SkillMeta>, String>;

    async fn handle(
        &mut self,
        m: AddSkillRepo,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Vec<SkillMeta>, String> {
        skills::add_repo(&self.skills_dir(), &m.url, m.name).await
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<RemoveSkillRepo> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: RemoveSkillRepo,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        skills::remove_repo(&self.skills_dir(), &m.name)
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<SyncSkills> for Agents {
    type Reply = Vec<tools::git::SyncResult>;

    async fn handle(
        &mut self,
        _: SyncSkills,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<tools::git::SyncResult> {
        tools::git::sync_all(&self.skills_dir()).await
    }
}

impl Message<DurableStore> for Agents {
    type Reply = Store;

    async fn handle(&mut self, _: DurableStore, _: &mut Context<Self, Self::Reply>) -> Store {
        self.store.clone()
    }
}

impl Message<crate::StoreFor> for Agents {
    type Reply = Store;

    async fn handle(&mut self, m: crate::StoreFor, _: &mut Context<Self, Self::Reply>) -> Store {
        self.store_for(m.0).clone()
    }
}

impl Message<UnloadSession> for Agents {
    type Reply = bool;

    async fn handle(&mut self, m: UnloadSession, _: &mut Context<Self, Self::Reply>) -> bool {
        self.unload_session(m.session).await
    }
}

impl Message<TeardownEnvSession> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: TeardownEnvSession, _: &mut Context<Self, Self::Reply>) {
        if let Some(jobs) = ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR)
            .ok()
            .flatten()
        {
            let _ = jobs.ask(tools::KillEnvJobs { session: m.session }).await;
        }
        if let Some(mcp) = ActorRef::<tools::Mcp>::lookup(tools::MCP_ACTOR)
            .ok()
            .flatten()
        {
            let _ = mcp
                .ask(tools::CloseSessionEnvMcp { session: m.session })
                .await;
        }
        #[cfg(not(target_os = "ios"))]
        if matches!(
            self.sessions.get(&m.session).map(|l| &l.actor),
            Some(LiveActor::Acp(_))
        ) {
            self.unload_session(m.session).await;
        }
    }
}

impl Message<ActorStopped> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: ActorStopped, _: &mut Context<Self, Self::Reply>) {
        // Only act if this exact stopped actor is still the live entry for
        // `m.session` — if `unload_session` / `session_drained` already removed
        // it (and released its ledger state) or a newer actor replaced it,
        // ignore. Keep the `self.sessions` entry so any in-flight `TurnFinished`
        // on the event bus can still resolve its parent link.
        let Some(parent) = self
            .sessions
            .get(&m.session)
            .filter(|l| l.actor.id() == m.actor_id)
            .map(|l| l.parent.as_ref().map(|(p, _)| *p))
        else {
            return;
        };
        self.release_stopped_actor_ledger(m.session, false).await;
        if self.ledger.is_idle(m.session) {
            self.running.remove(&m.session);
            self.running_turn_seq.remove(&m.session);
            if let Some(timer) = self.child_turns.remove(&m.session).and_then(|ct| ct.timer) {
                timer.abort();
            }
            self.recheck_suppressed_for(m.session).await;
            if let Some(p) = parent {
                self.recheck_suppressed_for(p).await;
            }
        }
    }
}

impl Agents {
    /// Release orphaned pending tickets (and stale busy state) for a stopped
    /// or unloaded actor before running [`Self::recheck_suppressed_for`].
    pub(super) async fn release_stopped_actor_ledger(
        &mut self,
        session: SessionId,
        clear_delivering: bool,
    ) {
        let orphaned = self.ledger.actor_stopped(session, clear_delivering);
        for ticket in orphaned {
            if let Some(d) = self.child_delivery.get_mut(&session) {
                d.clear_new_task_ticket(ticket.id);
            }
            self.network_input_dropped(ticket).await;
        }
    }

    /// Unload `session`'s own actor without reaping its children (used internally
    /// when [`Self::reap_idle_children`] or [`Self::stop_session_subtree`] tears down
    /// an idle subtree).
    pub(super) async fn unload_session_only(&mut self, session: SessionId) -> bool {
        self.drop_queued(session).await;
        let Some(live) = self.sessions.remove(&session) else {
            return false;
        };
        let parent = live.parent.as_ref().map(|(p, _)| *p);
        live.actor.stop().await;
        self.running.remove(&session);
        self.running_turn_seq.remove(&session);
        // 178 F5: its turn is gone with the actor; a kept entry would leave
        // the next turn (here or after a move back) without a timer.
        if let Some(timer) = self.child_turns.remove(&session).and_then(|ct| ct.timer) {
            timer.abort();
        }
        crate::durability::run_clock::stop_session(session);
        self.endless.detach(session);
        self.release_stopped_actor_ledger(session, true).await;
        self.recheck_suppressed_for(session).await;
        if let Some(p) = parent {
            self.recheck_suppressed_for(p).await;
        }
        true
    }

    /// As `DeleteSession` stops an actor (68 §4.2): cancel the turn, stop
    /// gracefully (139 D19: the cancel is processed, never dropped), forget
    /// the live entry; rows and peer state stay. Also reaps any idle children
    /// (and their idle descendants) while leaving busy children alone.
    pub(super) async fn unload_session(&mut self, session: SessionId) -> bool {
        let removed = self.unload_session_only(session).await;
        self.reap_idle_children(session).await;
        removed
    }
}

impl Message<ListSessions> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<SessionSummary>>;

    /// The durable session list with each row's live `running` flag; 176
    /// E1: read off the mailbox, `running` as of this handler.
    async fn handle(
        &mut self,
        _: ListSessions,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (store, running) = (self.store.clone(), self.running.clone());
        ctx.spawn(async move {
            let mut rows = store.list_sessions().await.unwrap_or_else(|e| {
                tracing::error!("list sessions: {e:#}");
                Vec::new()
            });
            for r in &mut rows {
                r.running = running.contains(&r.id);
            }
            let connected = mesh::connected_ids();
            if let Err(e) = store
                .mark_remote_running(&mut rows, connected.as_deref())
                .await
            {
                tracing::warn!("list sessions: remote running: {e:#}");
            }
            rows
        })
    }
}

impl Message<Ancestors> for Agents {
    type Reply = Vec<AncestorInfo>;

    async fn handle(
        &mut self,
        m: Ancestors,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<AncestorInfo> {
        let mut chain = Vec::new();
        let mut id = m.session;
        loop {
            let parent = self.sessions.get(&id).and_then(|l| l.parent.clone());
            chain.push(AncestorInfo {
                id,
                title: None,
                name: parent.as_ref().map(|(_, n)| n.clone()),
            });
            match parent {
                Some((p, _)) if chain.len() < 32 => id = p,
                _ => break,
            }
        }
        // Titles live in sqlite only; one read for the root, the conversation the user knows.
        if let Some(root) = chain.last_mut() {
            root.title = self
                .store_for(root.id)
                .session(root.id)
                .await
                .ok()
                .flatten()
                .map(|s| s.title)
                .filter(|t| !t.trim().is_empty());
        }
        chain
    }
}

impl Message<ReadSession> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<SessionRead, String>>;

    /// 176 E1: the transcript is read and rendered off the mailbox.
    async fn handle(
        &mut self,
        m: ReadSession,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // 51 §4.2 / 66 §9: a private tree's sessions are readable only from
        // inside that tree; everything durable is readable from anywhere.
        let target_root = self.private_member.get(&m.session);
        if target_root.is_some() && target_root != self.private_member.get(&m.caller) {
            return ctx.reply(Err(format!(
                "session {} is private to another tree",
                m.session
            )));
        }
        let store = self.store_for(m.session).clone();
        let retention = self.retention_of(m.session);
        ctx.spawn(async move { read_session(&store, m.session, retention).await })
    }
}

/// [`ReadSession`]'s reads once the caller may see `session`.
async fn read_session(
    store: &Store,
    session: SessionId,
    retention: Retention,
) -> Result<SessionRead, String> {
    let mut summary = store
        .session(session)
        .await
        .map_err(|e| format!("{e:#}"))?
        .ok_or_else(|| format!("session {session} not found"))?;
    // 125 §4.2: an advisor's transcript is readable by nobody else.
    if summary.kind == SessionKind::Advisor {
        return Err(format!("session {session} is not a peer"));
    }
    summary.retention = retention;
    let h = store
        .context_history(session)
        .await
        .map_err(|e| format!("{e:#}"))?;
    let advisories = store.advisories(session).await.unwrap_or_default();
    let moved = store.moved(session).await.unwrap_or_default();
    let mut out = render_with(&h.messages, &h.entries, &h.thinking, &advisories, &moved);
    // Peer provenance (50 §9), as `load_session` marks it.
    if let Ok(peers) = store.peer_origins(session).await {
        mark_peers(&mut out, &peers);
    }
    // 172: channel provenance, as `load_session` marks it.
    if let Ok(channels) = store.channels(session).await {
        mark_channels(&mut out, &channels);
    }
    let spaces = crate::space_tools::spaces_for_project(store, summary.project.as_deref()).await;
    Ok(SessionRead {
        summary,
        history: out.into_iter().map(|(_, e)| e).collect(),
        spaces,
    })
}

impl Message<LoadSession> for Agents {
    type Reply = kameo::reply::DelegatedReply<Loaded>;

    /// 176 E1: the store reads and the session actor's asks run off the
    /// mailbox; only the lineage mirror and the communication state come
    /// back to it ([`Mirrored`]).
    async fn handle(
        &mut self,
        m: LoadSession,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let session = m.session;
        let store = self.store_for(session).clone();
        let durable = self.store.clone();
        let live = self.live(session).cloned();
        let root = self.resources_for(session).root.clone();
        let retention = self.retention_of(session);
        let known = self.communication.0.read().root_of(session).is_ok();
        let endless = self.endless.clone();
        let me = ctx.actor_ref().clone();
        ctx.spawn(async move {
            let mut loaded = load_session(m, &store, &durable, live, &root, retention).await;
            // The store's estimate prices the epochs frame: the whole raw
            // history of an endless session that never compacted.
            if loaded.context_estimate.is_some()
                && let Some(view) = endless_view_tokens(&endless, session).await
            {
                loaded.context_estimate = Some(view);
            }
            let lineage = if known {
                None
            } else {
                Some(durable.lineage(session).await)
            };
            loaded.communication = me.ask(Mirrored { session, lineage }).await.ok().flatten();
            loaded
        })
    }
}

/// 137 §8.1 (D4): what an active endless session's next turn opens with
/// besides system prompt and tools — its view blocks, no head, no carried
/// rows — priced as [`crate::loop_`]'s `system_tokens` prices them (bytes/4).
/// `None` when the session is not active in endless mode or the render
/// fails: its turns then run the epochs frame, which the store prices.
async fn endless_view_tokens(endless: &Endless, session: SessionId) -> Option<u32> {
    if !endless.active(session) {
        return None;
    }
    let blocks = endless.render_snapshot(session).await.ok()?;
    let bytes: usize = blocks.iter().map(|b| b.text.len()).sum();
    Some(u32::try_from(bytes / 4).unwrap_or(u32::MAX))
}

/// `ask` (internal, 176 E1) → `Option<CommunicationState>`: apply a lineage
/// read off the mailbox (`None`: it was already known) and read `session`'s
/// switches, as [`Agents::mirror`] then `GetCommunication` would.
struct Mirrored {
    session: SessionId,
    lineage: Option<anyhow::Result<store::communication::Lineage>>,
}

impl Message<Mirrored> for Agents {
    type Reply = Option<CommunicationState>;

    async fn handle(&mut self, m: Mirrored, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if let Some(lineage) = m.lineage {
            self.apply_lineage(m.session, lineage);
        }
        self.communication.0.read().state(Some(m.session)).ok()
    }
}

/// [`LoadSession`]'s reads over the handler's snapshot; `communication` is
/// left `None` for the mailbox to fill.
async fn load_session(
    m: LoadSession,
    store: &Store,
    durable: &Store,
    live: Option<LiveActor>,
    root: &Path,
    retention: Retention,
) -> Loaded {
    // Raw rows and their context metadata in one consistent read (48 §5):
    // through the session actor when it is live (it owns admission and
    // fills editable/reason), from the store when no actor exists (idle
    // by construction) or the session runs on an external harness.
    let row = store.session(m.session).await.unwrap_or_else(|e| {
        tracing::error!(session = %m.session, "load session: {e:#}");
        None
    });
    let external = row.as_ref().is_some_and(|r| r.agent.is_some());
    let native = live.as_ref().and_then(|a| a.native().ok());
    // `Err(reason)` = the actor refused a settled read (busy); the store
    // still answers so the reply is honest but not installable.
    let (read, refused) = match native {
        Some(a) => match a
            .ask(ContextHistoryNow {
                settled_only: m.settled_only,
            })
            .await
        {
            Ok(h) => (Ok(h), None),
            Err(SendError::HandlerError(busy)) => {
                (store.context_history(m.session).await, Some(busy))
            }
            Err(e) => (Err(anyhow::anyhow!("{e}")), None),
        },
        None => (store.context_history(m.session).await, None),
    };
    let (running, resumed, queued) = match &live {
        Some(actor) => (
            actor.is_running().await,
            actor.resumed_turn().await,
            match actor {
                LiveActor::Native(a) => a.ask(QueuedInputs).await.unwrap_or_default(),
                #[cfg(not(target_os = "ios"))]
                LiveActor::Acp(a) => a.ask(QueuedInputs).await.unwrap_or_default(),
            },
        ),
        None => (false, None, Vec::new()),
    };
    // ponytail: every row is read and rendered per page; a seq-ranged
    // query is the upgrade if a measured session makes this slow.
    let (history, first_seq, more, skills, context) = match read {
        Ok(h) => {
            let ContextHistory {
                revision,
                messages,
                epochs,
                entries,
                thinking,
                heads,
                snapshot,
            } = h;
            // The frame is the latest epoch's tail (07 §8.4); its skills
            // are the badge (04 §2.4), read off the effective rows.
            let from = epochs.last().map_or(0, |e| e.tail_from);
            let at = messages.partition_point(|(seq, _)| *seq < from);
            let tail = &messages[at..];
            let removed = |seq: &i64| entries.get(seq).is_some_and(|e| e.removed);
            let skills = if tail.iter().any(|(seq, _)| removed(seq)) {
                let kept: Vec<_> = tail.iter().filter(|(s, _)| !removed(s)).cloned().collect();
                skills::in_frame(&kept)
            } else {
                skills::in_frame(tail)
            }
            .into_iter()
            .collect();
            // A boundary sits right after the last entry completed at or
            // before `at_seq`, i.e. before the first entry past it.
            let mut dividers = epochs.iter().peekable();
            let mut out = Vec::new();
            // 125 §5.4: Advisory rows render as typed cards (`role: "advisory"`).
            let advisories = store.advisories(m.session).await.unwrap_or_default();
            let moved = store.moved(m.session).await.unwrap_or_default();
            for (seq, entry) in render_with(&messages, &entries, &thinking, &advisories, &moved) {
                while let Some(e) = dividers.next_if(|e| e.at_seq < seq) {
                    out.push((e.at_seq, compacted(e, heads.get(&e.n).cloned())));
                }
                out.push((seq, entry));
            }
            out.extend(dividers.map(|e| (e.at_seq, compacted(e, heads.get(&e.n).cloned()))));
            // 172: the channel that delivered each user row (`messages.channel`).
            match store.channels(m.session).await {
                Ok(channels) => mark_channels(&mut out, &channels),
                Err(e) => tracing::error!(session = %m.session, "channels: {e:#}"),
            }
            // Durable failures sit behind their anchor's whole seq group
            // (tool siblings, a divider), so paging keeps them with it.
            match store.errors(m.session).await {
                Ok(errors) if !errors.is_empty() => {
                    out.extend(errors.into_iter().map(|(at, text)| {
                        (
                            at,
                            HistoryEntry::Error {
                                text,
                                context: None,
                            },
                        )
                    }));
                    // Unfinished calls trail the transcript, regardless of
                    // their older call seq (they have no completion seq).
                    out.sort_by_key(|(seq, entry)| {
                        (
                            matches!(entry, HistoryEntry::Tool { result: None, .. }),
                            *seq,
                        )
                    });
                }
                Ok(_) => {}
                Err(e) => tracing::error!(session = %m.session, "errors: {e:#}"),
            }
            // Typed provenance for replay (50 §9): this engine's consumption
            // records, else the replicated `messages.peer`, by history row.
            match store.peer_origins(m.session).await {
                Ok(peers) => mark_peers(&mut out, &peers),
                Err(e) => tracing::error!(session = %m.session, "peer_origins: {e:#}"),
            }
            let (mut history, first_seq, more) = page(out, m.before, m.limit);
            match store.inner_calls(m.session).await {
                Ok(mut inner) if !inner.is_empty() => {
                    attach_inner(&mut history, &mut inner, running);
                }
                Ok(_) => {}
                Err(e) => tracing::error!(session = %m.session, "inner_calls: {e:#}"),
            }
            // Previews land under the tree's root (51 §4.5): the data
            // dir for durable, the scratch dir for private.
            materialize(&mut history, &messages, &epochs, root);
            let (editable, reason, settled) = match (&refused, native.is_some(), external) {
                (Some(busy), _, _) => (false, Some(busy.clone()), false),
                (None, _, true) => (false, Some(NOT_NATIVE.to_owned()), !running),
                // The actor filled these from its own idle state.
                (None, true, false) => (snapshot.editable, snapshot.reason, snapshot.editable),
                // No actor: nothing runs; a removal resumes one.
                (None, false, false) => (true, None, true),
            };
            let context = (
                revision,
                editable,
                reason,
                (!external).then_some(snapshot.estimated_tokens),
                settled,
            );
            (history, first_seq, more, skills, context)
        }
        Err(e) => {
            tracing::error!(session = %m.session, "load session: {e:#}");
            let reason = Some(format!("load session: {e:#}"));
            (
                Vec::new(),
                None,
                false,
                Vec::new(),
                (String::new(), false, reason, None, false),
            )
        }
    };
    let undone = store.hidden_turns(m.session).await.unwrap_or_else(|e| {
        tracing::error!(session = %m.session, "hidden_turns: {e:#}");
        0
    });
    let mesh_id = row.as_ref().and_then(|r| r.mesh_id.clone());
    let (model, effort, agent, harness_model, context_size, name, parent, project, kind, observed) =
        row.map(|r| {
            (
                r.model,
                r.effort,
                r.agent,
                r.harness_model,
                r.context_size,
                r.name,
                r.parent,
                r.project,
                r.kind,
                r.observed,
            )
        })
        .unwrap_or_default();
    // 75 §3: the harness's manifest, only where a harness exists.
    let harness_commands = if external {
        store.harness_commands(m.session).await.unwrap_or_else(|e| {
            tracing::error!(session = %m.session, "harness_commands: {e:#}");
            Vec::new()
        })
    } else {
        Vec::new()
    };
    let (context_revision, context_editable, context_reason, context_estimate, settled) = context;
    // 47 §5.1: the committed plan, independent of paging and of a running
    // turn; a failed read is `None` (unavailable), never an empty plan.
    let todos = store
        .todos(m.session)
        .await
        .map_err(|e| tracing::error!(session = %m.session, "todos: {e:#}"))
        .ok();
    // 109 W5 §10.3: the open turn's state and its partial, after everything
    // stored. `resumed` tells a relaunched open turn from one that is
    // simply running (no banner for the latter).
    let (resume, partial) = Agents::resume_state(durable, m.session, running, resumed).await;
    let mut history = history;
    history.extend(partial);
    Loaded {
        history,
        running,
        model,
        effort,
        queued,
        undone,
        agent,
        harness_model,
        harness_commands,
        context_size,
        name,
        parent,
        skills,
        first_seq,
        more,
        context_revision,
        context_editable,
        context_reason,
        context_estimate,
        settled,
        todos,
        communication: None,
        project,
        mesh_id,
        retention,
        resume,
        kind,
        observed,
    }
}

/// [`LoadSession`] paging over seq-tagged entries: keep `seq < before`, then
/// the last `limit`, widened backwards so a group of entries sharing one seq
/// (tool siblings from one response row, a divider on its message) is never
/// split — `before = first_seq` would otherwise skip its remainder (48 §5).
/// Returns `(history, first_seq, more)`.
fn page(
    mut entries: Vec<(i64, HistoryEntry)>,
    before: Option<i64>,
    limit: Option<u32>,
) -> (Vec<HistoryEntry>, Option<i64>, bool) {
    if let Some(before) = before {
        // Calls still running come last with their call's seq (see `render`);
        // they belong to the live tail, never to an older page.
        entries.retain(|(seq, e)| {
            *seq < before && !matches!(e, HistoryEntry::Tool { result: None, .. })
        });
    }
    let keep = limit.map_or(entries.len(), |l| l as usize);
    let mut cut = entries.len().saturating_sub(keep);
    while 0 < cut && cut < entries.len() && entries[cut - 1].0 == entries[cut].0 {
        cut -= 1;
    }
    let more = cut > 0;
    entries.drain(..cut);
    let first_seq = entries.first().map(|(seq, _)| *seq);
    (
        entries.into_iter().map(|(_, e)| e).collect(),
        first_seq,
        more,
    )
}

/// Result of an inner call the cell never awaited, once the turn is over.
const NOT_RUN: &str = "ERROR: not run: the cell ended before this call was awaited";

/// Nested cards (08 as-built): right after each `python` card, its stored
/// inner calls in `n` order as `Tool` entries with ids `<parent>.<n>`. Runs
/// on the paged history, so `before`/`limit` count stored rows only and a
/// parent is never split from its children; rows whose parent is hidden,
/// stripped or on another page stay unattached. A call without a result is
/// `result: None` only while its cell is still running (a live card the
/// `ToolCallFinished` will complete); otherwise it is the [`NOT_RUN`] error.
fn attach_inner(
    history: &mut Vec<HistoryEntry>,
    inner: &mut HashMap<String, Vec<store::InnerCall>>,
    running: bool,
) {
    let mut i = 0;
    while i < history.len() {
        i += 1;
        let HistoryEntry::Tool {
            call_id,
            name,
            result,
            ..
        } = &history[i - 1]
        else {
            continue;
        };
        if name != repl::NAME {
            continue;
        }
        let Some(children) = inner.remove(call_id.as_str()) else {
            continue;
        };
        let live = running && result.is_none();
        let parent = call_id.clone();
        let n = children.len();
        history.splice(
            i..i,
            children.into_iter().map(|c| HistoryEntry::Tool {
                call_id: format!("{parent}.{}", c.n),
                name: c.name,
                args: c.args,
                result: c
                    .result
                    .or_else(|| (!live).then(|| (NOT_RUN.to_owned(), true))),
                files: c.files,
                context: None,
            }),
        );
        i += n;
    }
}

/// Preview files for the binary occurrences on one page (48 §3.3): stored
/// base64 bytes become `<data_dir>/attachments/<sha256[..16]>.<ext>` via
/// [`save_blob`] (idempotent), served by `get_attachment`. Lazy per page,
/// never a sweep; URL sources are not fetched and a part whose MIME has no
/// extension here stays path-less — the chip is still named and removable.
/// Coordinates in the metadata are untouched: they address the stored rows.
fn materialize(
    history: &mut [HistoryEntry],
    messages: &[(i64, ChatMessage)],
    epochs: &[Epoch],
    data_dir: &Path,
) {
    for entry in history {
        let Some(ctx) = entry.context_mut() else {
            continue;
        };
        for a in ctx.attachments.iter_mut().filter(|a| a.path.is_none()) {
            let Some(b) = binary_at(&a.target, messages, epochs) else {
                continue;
            };
            let BinarySource::Base64(b64) = &b.source else {
                continue;
            };
            let Some(ext) = ext_of(&b.content_type) else {
                continue;
            };
            let bytes = match base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD,
                b64.as_bytes(),
            ) {
                Ok(bytes) => bytes,
                Err(e) => {
                    tracing::warn!(name = %a.name, "attachment preview: bad base64: {e}");
                    continue;
                }
            };
            match save_blob(&bytes, ext, data_dir) {
                Ok(p) => a.path = Some(p),
                Err(e) => tracing::warn!(name = %a.name, "attachment preview: {e}"),
            }
        }
    }
}

/// The stored binary a [`ContextTarget::Binary`] addresses: original part
/// index, then the original `ToolResponse.images` index when `image` is set.
fn binary_at<'a>(
    target: &ContextTarget,
    messages: &'a [(i64, ChatMessage)],
    epochs: &'a [Epoch],
) -> Option<&'a genai::chat::Binary> {
    let ContextTarget::Binary { owner, part, image } = target else {
        return None;
    };
    let content = match owner {
        ContextOwner::Message { seq } => {
            let i = messages.binary_search_by_key(seq, |(s, _)| *s).ok()?;
            &messages[i].1.content
        }
        ContextOwner::Head { epoch } => &epochs.iter().find(|e| e.n == *epoch)?.head.content,
    };
    match (content.parts().get(*part as usize)?, image) {
        (ContentPart::Binary(b), None) => Some(b),
        (ContentPart::ToolResponse(r), Some(i)) => r.images.get(*i as usize),
        _ => None,
    }
}

/// File extension for a stored MIME we preview (17 §1, 20 §2.5); the same
/// set `put_attachment` accepts for images and documents.
fn ext_of(mime: &str) -> Option<&'static str> {
    Some(match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "application/pdf" => "pdf",
        _ => return None,
    })
}

impl Agents {
    /// The stored row for `session`; `Err("unknown session")` — nothing is
    /// created and no harness is launched (48 §0.7).
    async fn stored(&self, session: SessionId) -> Result<SessionSummary, String> {
        self.store_for(session)
            .session(session)
            .await
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| "unknown session".to_owned())
    }
}

impl Message<ContextItems> for Agents {
    type Reply = Result<ContextSnapshot, String>;

    async fn handle(&mut self, m: ContextItems, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let row = self.stored(m.session).await?;
        let live = self.live(m.session).and_then(|a| a.native().ok());
        match (row.agent.is_some(), live) {
            // The theuth loop owns admission: busy shows as `editable: false` with its reason.
            (false, Some(a)) => a.ask(ContextItemsNow).await.map_err(|e| e.to_string()),
            (external, None) | (external @ true, Some(_)) => {
                let mut s = self
                    .store_for(m.session)
                    .context_items(m.session)
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                // An external harness owns its real context (48 §0.7); a
                // native session with no actor is idle, and a removal resumes one.
                s.editable = !external;
                s.reason = external.then(|| NOT_NATIVE.to_owned());
                Ok(s)
            }
        }
    }
}

impl Message<SessionContextBreakdown> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<ContextBreakdown, String>>;

    /// 176 E1: the store reads and the session actor's ask run off the mailbox.
    async fn handle(
        &mut self,
        m: SessionContextBreakdown,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let store = self.store_for(m.session).clone();
        let live = self.live(m.session).and_then(|a| a.native().ok()).cloned();
        let endless = self.endless.clone();
        ctx.spawn(async move {
            store
                .session(m.session)
                .await
                .map_err(|e| format!("{e:#}"))?
                .ok_or_else(|| "unknown session".to_owned())?;
            if let Some(a) = live
                && let Ok(Some(b)) = a.ask(ContextBreakdownNow).await
            {
                return Ok(b);
            }
            // An active endless session's frame is its view (the live actor
            // answered above once an endless turn ran), counted with the
            // system share as the loop counts it.
            if let Some(view) = endless_view_tokens(&endless, m.session).await {
                return Ok(ContextBreakdown::build(
                    view,
                    None,
                    std::iter::empty::<&ChatMessage>(),
                    None,
                    None,
                ));
            }
            // Busy or not running: the stored frame, without the live turn's
            // system prompt, calibration and provider bill.
            let (_, head, tail) = store.frame(m.session).await.map_err(|e| format!("{e:#}"))?;
            Ok(ContextBreakdown::build(
                0,
                head.as_ref(),
                tail.iter().map(|(_, m)| m),
                None,
                None,
            ))
        })
    }
}

impl Message<SessionMemoryQuery> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<SessionMemory, String>>;

    /// 137 §11.2 / 235 §9: a store read for any session this engine knows —
    /// `mode: epochs` and an empty view when epochs; in log mode, renders
    /// persisted markers into `view` (`level > 0` for coarsened markers) and
    /// fills `generation` (= trims) and `tail_bytes` from the live session
    /// actor (or persisted state when idle/cold).
    async fn handle(
        &mut self,
        m: SessionMemoryQuery,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        if let Err(e) = self.stored(m.session).await {
            tx.send(Err(e));
            return reply;
        }
        let endless = self.endless.clone();
        let log_index = self.log_index.clone();
        let store = self.store_for(m.session).clone();
        let live = self.live(m.session).and_then(|a| a.native().ok()).cloned();
        tokio::spawn(async move {
            let res = async {
                let mut out = endless
                    .memory(m.session)
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                if out.mode == MemoryMode::Log {
                    let snap = match live {
                        Some(a) => a.ask(crate::loop_::LogMemoryNow).await.ok().flatten(),
                        None => None,
                    };
                    crate::loop_::populate_log_memory(
                        &mut out,
                        &log_index,
                        &store,
                        m.session,
                        snap.as_ref(),
                    )
                    .await;
                }
                Ok(out)
            }
            .await;
            tx.send(res);
        });
        reply
    }
}

impl Message<EndlessRetry> for Agents {
    type Reply = Result<SessionMemory, String>;

    /// 137F: any session this engine knows, like [`SessionMemoryQuery`].
    async fn handle(&mut self, m: EndlessRetry, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.stored(m.session).await?;
        self.endless
            .retry(m.session)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

impl Message<EndlessFold> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<SessionMemory, String>>;

    /// 137G: any session this engine knows, like [`EndlessRetry`]. 201 (P5):
    /// a chat on the endless frame takes a trim now through its actor
    /// ([`CompactNow`]: at once when idle, at the next turn boundary when a
    /// turn runs); a meeting-filtered tree keeps the 137G fold.
    async fn handle(
        &mut self,
        m: EndlessFold,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        if self.rt.is_paused_all() && !self.rt.is_owner_driven(m.session) {
            tx.send(Err(runtime::PAUSED_ERROR.into()));
            return reply;
        }
        if let Err(e) = self.stored(m.session).await {
            tx.send(Err(e));
            return reply;
        }
        let endless = self.endless.clone();
        if endless.active(m.session) && !endless.meeting(m.session) {
            let actor = match self
                .actor(m.session)
                .await
                .and_then(|a| a.native().cloned())
            {
                Ok(actor) => actor,
                Err(e) => {
                    tx.send(Err(e));
                    return reply;
                }
            };
            // Off the mailbox, as [`Compact`]: the actor may ask us back.
            tokio::spawn(async move {
                let r = match actor
                    .ask(CompactNow {
                        style: None,
                        head: None,
                    })
                    .await
                {
                    Ok(_) => endless
                        .memory(m.session)
                        .await
                        .map_err(|e| format!("{e:#}")),
                    Err(e) => Err(e.to_string()),
                };
                tx.send(r);
            });
            return reply;
        }
        tx.send(endless.fold(m.session).await.map_err(|e| format!("{e:#}")));
        reply
    }
}

impl Message<EndlessPause> for Agents {
    type Reply = Result<SessionMemory, String>;

    /// 137G: any session this engine knows, like [`EndlessRetry`].
    async fn handle(&mut self, m: EndlessPause, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.stored(m.session).await?;
        self.endless
            .pause(m.session, m.paused)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

impl Message<SetSessionCompactorModel> for Agents {
    type Reply = Result<SessionMemory, String>;

    /// 137G: any session this engine knows, like [`EndlessRetry`].
    async fn handle(
        &mut self,
        m: SetSessionCompactorModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        self.endless
            .set_model(m.session, m.model)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

impl Message<SetSessionCompactorEffort> for Agents {
    type Reply = Result<SessionMemory, String>;

    /// 194: any session this engine knows, like [`SetSessionCompactorModel`].
    async fn handle(
        &mut self,
        m: SetSessionCompactorEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        self.endless
            .set_effort(m.session, m.effort)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

impl Message<SetAgentCompactorModel> for Agents {
    type Reply = Result<SessionMemory, String>;

    /// 137G: the roster's desk default, like [`SetSessionCompactorModel`].
    async fn handle(
        &mut self,
        m: SetAgentCompactorModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        self.endless
            .set_agent_model(m.session, m.model, m.effort)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

impl Message<EndlessZoom> for Agents {
    type Reply = Result<Vec<ViewLine>, String>;

    async fn handle(&mut self, m: EndlessZoom, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.stored(m.session).await?;
        self.endless.zoom(m.session, m.id, m.n).await
    }
}

impl Message<EndlessRecall> for Agents {
    type Reply = Result<Vec<ViewLine>, String>;

    async fn handle(
        &mut self,
        m: EndlessRecall,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        self.endless
            .recall(m.session, m.query.trim(), m.limit.unwrap_or(8).max(1))
            .await
    }
}

impl Message<SetSessionMemory> for Agents {
    type Reply = kameo::reply::DelegatedReply<anyhow::Result<SetMode>>;

    /// 137 §8.6 / R1-D6: the switch runs on the session's actor as a
    /// mini-turn ([`SetMemoryNow`]) so `off` can install the view head the way
    /// a compaction does; the actor refuses with `busy` while a turn runs.
    async fn handle(
        &mut self,
        m: SetSessionMemory,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        if self.running.contains(&m.session) {
            tx.send(Err(anyhow::anyhow!("busy")));
            return reply;
        }
        // 235 B3: private `:memory:` stores never get an on-disk log index.
        if !m.restore_previous
            && m.mode == MemoryMode::Log
            && self.private_member.contains_key(&m.session)
        {
            tx.send(Err(anyhow::anyhow!(
                "log mode needs the on-disk index; private sessions cannot use it"
            )));
            return reply;
        }
        // 235 §8: log mode cannot be selected while `agent.log.index` is off.
        if !m.restore_previous && m.mode == MemoryMode::Log && !self.cfg.log.index {
            tx.send(Err(anyhow::anyhow!("log index is off")));
            return reply;
        }
        let actor = match self
            .actor(m.session)
            .await
            .and_then(|a| a.native().cloned())
        {
            Ok(actor) => actor,
            Err(e) => {
                tx.send(Err(anyhow::anyhow!(e)));
                return reply;
            }
        };
        // `off` rewrites the context (a new epoch): old candidates are stale.
        self.ledger.bump(m.session);
        tokio::spawn(async move {
            tx.send(
                actor
                    .ask(SetMemoryNow {
                        mode: m.mode,
                        filter: m.filter,
                        restore_previous: m.restore_previous,
                    })
                    .await
                    .map_err(|e| anyhow::anyhow!("{e}")),
            );
        });
        reply
    }
}

impl Message<RenderMemoryView> for Agents {
    type Reply = anyhow::Result<Vec<ViewLine>>;

    /// 137 R1-D6: the view folded to `bytes` for a meeting head, as lines
    /// (W1's `render_with_budget` directly); empty for a non-endless session.
    /// Any session this engine knows.
    async fn handle(
        &mut self,
        m: RenderMemoryView,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session)
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        crate::endless_ext::render_with_budget(&self.endless, m.session, m.bytes).await
    }
}

impl Message<SetSessionViewBytes> for Agents {
    type Reply = Result<SessionMemory, String>;

    /// 137 R1-D2b: idle or running — it only takes effect at the next turn boundary.
    async fn handle(
        &mut self,
        m: SetSessionViewBytes,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        crate::endless_ext::set_view_bytes(&self.endless, m.session, m.bytes).await
    }
}

impl Message<SetSessionAgentTail> for Agents {
    type Reply = ();

    /// 201 §4.2: the desk agent's tail keys, read at the session's next trim.
    async fn handle(
        &mut self,
        m: SetSessionAgentTail,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.endless.set_agent_tail(m.session, m.tail);
    }
}

impl Message<SetSessionTail> for Agents {
    type Reply = Result<SessionMemory, String>;

    /// 201 §4.2: idle or running — phase P2 reads it at the next trim.
    async fn handle(
        &mut self,
        m: SetSessionTail,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        crate::endless_ext::set_tail(&self.endless, m.session, m.tail).await
    }
}

impl Message<GetEndlessSettings> for Agents {
    type Reply = Result<EndlessConfig, String>;

    /// The live section (`Endless::config`); `Result` because a bare config struct is no kameo `Reply`.
    async fn handle(
        &mut self,
        _: GetEndlessSettings,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(self.endless.config())
    }
}

impl Message<SetEndlessSettings> for Agents {
    type Reply = Result<EndlessConfig, String>;

    /// 137 §11.3: the Settings → Memory writer. Ranges as §11.1 documents
    /// them; one `write_nested_config_value` per key (the writer is a scalar
    /// writer); the live config is replaced so new sessions, every pump,
    /// the roster and the meeting plugin see it.
    async fn handle(
        &mut self,
        m: SetEndlessSettings,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let mut c = m.config;
        // 201 §12.1: the new keys' ranges and the two high-above-low pairs.
        c.validate_201()?;
        if !(16_000..=256_000).contains(&c.view_bytes) {
            return Err(format!(
                "view_bytes {} out of range 16000..=256000",
                c.view_bytes
            ));
        }
        if !(0.0..=0.5).contains(&c.slack) {
            return Err(format!("slack {} out of range 0.0..=0.5", c.slack));
        }
        if !(128..=4_096).contains(&c.node_bytes) {
            return Err(format!(
                "node_bytes {} out of range 128..=4096",
                c.node_bytes
            ));
        }
        if c.jobs == 0 || c.tries == 0 {
            return Err("jobs and tries must be at least 1".into());
        }
        if let Some(id) = c.model.as_deref()
            && let Err(e) = self.catalog.resolve(id, &*self.configured)
        {
            return Err(format!("model: {e}"));
        }
        // 194 D4b–d: the effort follows `model` — cleared with it, dropped
        // when a changed model does not take it, refused otherwise.
        c.effort = c
            .effort
            .map(|e| e.trim().to_owned())
            .filter(|e| !e.is_empty());
        if c.model.is_none() {
            c.effort = None;
        } else if let Some(e) = c.effort.clone()
            && let Err(why) = self.check_effort(c.model.as_deref(), &e)
        {
            if c.model != self.endless.config().model {
                c.effort = None;
            } else {
                return Err(format!("effort: {why}"));
            }
        }
        let path = self.rt.data_dir.join("config.yaml");
        if !(16_000..=256_000).contains(&c.meeting_view_bytes) {
            return Err(format!(
                "meeting_view_bytes {} out of range 16000..=256000",
                c.meeting_view_bytes
            ));
        }
        // 137F E6/E8/E9.
        for (key, v, lo, hi) in [
            ("attempt_secs", c.attempt_secs, 10, 3_600),
            ("local_attempt_secs", c.local_attempt_secs, 30, 7_200),
            ("local_ctx_bytes", c.local_ctx_bytes, 4_000, 256_000),
            ("local_jobs", u32::from(c.local_jobs), 1, 16),
            // 137G G2/G3/G6.
            ("raw_bytes", c.raw_bytes, 4_000, 128_000),
            ("compactor_ctx_bytes", c.compactor_ctx_bytes, 8_000, 256_000),
            ("batch_units", u32::from(c.batch_units), 1, 64),
        ] {
            if !(lo..=hi).contains(&v) {
                return Err(format!("{key} {v} out of range {lo}..={hi}"));
            }
        }
        // 137G G11.
        if !(0.001..=10.0).contains(&c.max_usd_per_call) {
            return Err(format!(
                "max_usd_per_call {} out of range 0.001..=10",
                c.max_usd_per_call
            ));
        }
        if !(0.0..=1_000.0).contains(&c.max_usd_per_session_day) {
            return Err(format!(
                "max_usd_per_session_day {} out of range 0..=1000",
                c.max_usd_per_session_day
            ));
        }
        let keys: [(&str, String); 38] = [
            ("default_chat", c.default_chat.to_string()),
            ("default_desk", c.default_desk.to_string()),
            ("default_meeting", c.default_meeting.to_string()),
            ("view_bytes", c.view_bytes.to_string()),
            ("meeting_view_bytes", c.meeting_view_bytes.to_string()),
            ("backfill_max_units", c.backfill_max_units.to_string()),
            ("node_bytes", c.node_bytes.to_string()),
            ("slack", c.slack.to_string()),
            ("settle_secs", c.settle_secs.to_string()),
            ("jobs", c.jobs.to_string()),
            ("tries", c.tries.to_string()),
            ("retry_secs", c.retry_secs.to_string()),
            ("cap_chars", c.cap_chars.to_string()),
            ("attempt_secs", c.attempt_secs.to_string()),
            ("local_attempt_secs", c.local_attempt_secs.to_string()),
            ("local_ctx_bytes", c.local_ctx_bytes.to_string()),
            ("local_jobs", c.local_jobs.to_string()),
            ("raw_bytes", c.raw_bytes.to_string()),
            ("compactor_ctx_bytes", c.compactor_ctx_bytes.to_string()),
            ("batch_units", c.batch_units.to_string()),
            ("max_usd_per_call", c.max_usd_per_call.to_string()),
            (
                "max_usd_per_session_day",
                c.max_usd_per_session_day.to_string(),
            ),
            // 201 §12.1.
            ("tail_mode", c.tail_mode.as_str().to_owned()),
            ("tail_low_bytes", c.tail_low_bytes.to_string()),
            ("tail_high_bytes", c.tail_high_bytes.to_string()),
            ("tail_low_share", c.tail_low_share.to_string()),
            ("tail_high_share", c.tail_high_share.to_string()),
            ("cold_after_secs", c.cold_after_secs.to_string()),
            ("profile", c.profile.as_str().to_owned()),
            ("merge_at", c.merge_at.to_string()),
            ("ledger", c.ledger.to_string()),
            ("ledger_bytes", c.ledger_bytes.to_string()),
            ("ledger_suggestions", c.ledger_suggestions.to_string()),
            ("prefetch_bytes", c.prefetch_bytes.to_string()),
            ("age_by_use", c.age_by_use.to_string()),
            ("describe_images", c.describe_images.as_str().to_owned()),
            (
                "model",
                c.model.clone().unwrap_or_else(|| "null".to_owned()),
            ),
            // Quoted so a bare budget (`"8000"`) stays a YAML string.
            (
                "effort",
                c.effort
                    .as_ref()
                    .map_or_else(|| "null".to_owned(), |e| format!("\"{e}\"")),
            ),
        ];
        let prev = self.endless.config();
        for (key, value) in &keys {
            runtime::write_nested_config_value(&path, "agent", "endless", key, value)
                .map_err(|e| format!("config.yaml: {e}"))?;
        }
        // Mirror changed legacy booleans from older clients into `agent.memory_default.*`;
        // never clobber an unchanged `Log` default when saving unrelated endless settings.
        let mut defaults_changed = false;
        let mut new_md = self.cfg.memory_default;
        for (key, new_val, old_val, slot) in [
            ("chat", c.default_chat, prev.default_chat, &mut new_md.chat),
            ("desk", c.default_desk, prev.default_desk, &mut new_md.desk),
            (
                "meeting",
                c.default_meeting,
                prev.default_meeting,
                &mut new_md.meeting,
            ),
        ] {
            if new_val != old_val {
                let mode = if new_val {
                    MemoryMode::Endless
                } else {
                    MemoryMode::Epochs
                };
                runtime::write_nested_config_value(
                    &path,
                    "agent",
                    "memory_default",
                    key,
                    mode.as_str(),
                )
                .map_err(|e| format!("config.yaml: {e}"))?;
                *slot = Some(mode);
                defaults_changed = true;
            }
        }
        {
            let cfg = Arc::make_mut(&mut self.cfg);
            cfg.endless = c.clone();
            if defaults_changed {
                cfg.memory_default = new_md;
            }
        }
        // Live (closer): the service's shared config, then the roster and the
        // meeting plugin over the bus.
        self.endless.set_config(c.clone());
        self.rt.publish(EndlessConfigChanged(c.clone())).await;
        if defaults_changed {
            let resolved = self.memory_defaults();
            self.rt.publish(MemoryDefaultsChanged(resolved)).await;
        }
        tracing::info!(default_chat = c.default_chat, default_desk = c.default_desk, default_meeting = c.default_meeting, view_bytes = c.view_bytes, model = ?c.model, effort = ?c.effort, "endless settings written");
        Ok(c)
    }
}

impl Message<GetMemoryDefaults> for Agents {
    type Reply = Result<MemoryDefaults, String>;

    async fn handle(
        &mut self,
        _: GetMemoryDefaults,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(self.memory_defaults())
    }
}

impl Message<SetMemoryDefaults> for Agents {
    type Reply = Result<MemoryDefaults, String>;

    async fn handle(
        &mut self,
        m: SetMemoryDefaults,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let d = m.defaults;
        let path = self.rt.data_dir.join("config.yaml");
        for (key, mode) in [("chat", d.chat), ("desk", d.desk), ("meeting", d.meeting)] {
            runtime::write_nested_config_value(
                &path,
                "agent",
                "memory_default",
                key,
                mode.as_str(),
            )
            .map_err(|e| format!("config.yaml: {e}"))?;
        }
        if let Some(subagent) = d.subagent {
            runtime::write_nested_config_value(
                &path,
                "agent",
                "memory_default",
                "subagent",
                subagent.as_str(),
            )
            .map_err(|e| format!("config.yaml: {e}"))?;
        }
        // Mirror legacy booleans so older clients still read something sensible.
        let mut endless = self.endless.config();
        endless.default_chat = d.chat == MemoryMode::Endless;
        endless.default_desk = d.desk == MemoryMode::Endless;
        endless.default_meeting = d.meeting == MemoryMode::Endless;
        for (key, value) in [
            ("default_chat", endless.default_chat),
            ("default_desk", endless.default_desk),
            ("default_meeting", endless.default_meeting),
        ] {
            runtime::write_nested_config_value(&path, "agent", "endless", key, &value.to_string())
                .map_err(|e| format!("config.yaml: {e}"))?;
        }
        let next_subagent = d.subagent.or(self.cfg.memory_default.subagent);
        {
            let cfg = Arc::make_mut(&mut self.cfg);
            cfg.memory_default = MemoryDefaultConfig {
                chat: Some(d.chat),
                desk: Some(d.desk),
                meeting: Some(d.meeting),
                subagent: next_subagent,
            };
            cfg.endless = endless.clone();
        }
        let resolved = self.memory_defaults();
        self.endless.set_config(endless.clone());
        self.rt.publish(EndlessConfigChanged(endless)).await;
        self.rt.publish(MemoryDefaultsChanged(resolved)).await;
        tracing::info!(
            chat = %resolved.chat,
            desk = %resolved.desk,
            meeting = %resolved.meeting,
            subagent = ?resolved.subagent,
            "memory defaults written"
        );
        Ok(resolved)
    }
}

impl Message<GetEpochsSettings> for Agents {
    type Reply = Result<EpochsSettings, String>;

    async fn handle(
        &mut self,
        _: GetEpochsSettings,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(*self.epochs_settings.read())
    }
}

impl Message<SetEpochsSettings> for Agents {
    type Reply = Result<EpochsSettings, String>;

    async fn handle(
        &mut self,
        m: SetEpochsSettings,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let mut s = m.settings;
        s.validate()?;
        if s.compact_at == 0.0 {
            s.compact_at = 0.0;
        }
        let path = self.rt.data_dir.join("config.yaml");
        runtime::write_config_value(&path, "agent", "compact_at", &s.compact_at.to_string())
            .map_err(|e| format!("config.yaml: {e}"))?;
        for (key, val) in [
            ("tail_tokens", s.tail_tokens),
            ("image_tokens", s.image_tokens),
            ("target_tokens", s.target_tokens),
        ] {
            runtime::write_nested_config_value(&path, "agent", "compaction", key, &val.to_string())
                .map_err(|e| format!("config.yaml: {e}"))?;
        }
        {
            let cfg = Arc::make_mut(&mut self.cfg);
            cfg.compact_at = s.compact_at;
            cfg.compaction = s.compaction();
        }
        *self.epochs_settings.write() = s;
        self.rt.publish(EpochsSettingsChanged(s)).await;
        tracing::info!(
            compact_at = s.compact_at,
            tail_tokens = s.tail_tokens,
            image_tokens = s.image_tokens,
            target_tokens = s.target_tokens,
            "epochs settings written"
        );
        Ok(s)
    }
}

impl Message<GetLogSettings> for Agents {
    type Reply = Result<LogConfig, String>;

    /// 235 §8: the live `agent.log` section.
    async fn handle(
        &mut self,
        _: GetLogSettings,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(self.cfg.log.clone())
    }
}

impl Message<SetLogSettings> for Agents {
    type Reply = Result<LogConfig, String>;

    /// 235 §8: validate and persist every `agent.log.*` key to `config.yaml`
    /// and apply it live to [`LogIndex`].
    async fn handle(
        &mut self,
        m: SetLogSettings,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let c = m.config;
        c.validate()?;
        let path = self.rt.data_dir.join("config.yaml");
        let keys: [(&str, String); 10] = [
            ("index", c.index.to_string()),
            ("trigram", c.trigram.to_string()),
            ("index_cap_chars", c.index_cap_chars.to_string()),
            ("marker_turns", c.marker_turns.to_string()),
            ("marker_bytes", c.marker_bytes.to_string()),
            ("view_bytes", c.view_bytes.to_string()),
            ("prefetch_bytes", c.prefetch_bytes.to_string()),
            ("query_ms", c.query_ms.to_string()),
            ("query_rows", c.query_rows.to_string()),
            ("query_bytes", c.query_bytes.to_string()),
        ];
        for (key, value) in &keys {
            runtime::write_nested_config_value(&path, "agent", "log", key, value)
                .map_err(|e| format!("config.yaml: {e}"))?;
        }
        Arc::make_mut(&mut self.cfg).log = c.clone();
        self.log_index.set_config(c.clone());
        self.rt.publish(LogConfigChanged(c.clone())).await;
        tracing::info!(
            index = c.index,
            trigram = c.trigram,
            view_bytes = c.view_bytes,
            "log settings written"
        );
        Ok(c)
    }
}

impl Message<GetLogIndexStatus> for Agents {
    type Reply = Result<LogIndexStatus, String>;

    /// 235 §9: current state, progress, row/session counts, size and last optimize time.
    async fn handle(
        &mut self,
        _: GetLogIndexStatus,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(self.log_index.status())
    }
}

impl Message<RebuildLogIndex> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<LogIndexStatus, String>>;

    /// 235 §5.4 / §9: rebuild `log.sqlite` atomically without blocking the supervisor mailbox.
    async fn handle(
        &mut self,
        _: RebuildLogIndex,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let log = self.log_index.clone();
        tokio::spawn(async move {
            let res = match log.rebuild().await {
                Ok(()) => Ok(log.status()),
                Err(e) => Err(format!("{e:#}")),
            };
            tx.send(res);
        });
        reply
    }
}

impl Message<DeleteLogIndex> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<LogIndexStatus, String>>;

    /// 235 §5.5 / §9: delete `log.sqlite` without blocking the supervisor mailbox.
    async fn handle(
        &mut self,
        _: DeleteLogIndex,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let log = self.log_index.clone();
        tokio::spawn(async move {
            let res = match log.delete().await {
                Ok(()) => Ok(log.status()),
                Err(e) => Err(format!("{e:#}")),
            };
            tx.send(res);
        });
        reply
    }
}

impl Message<RemoveContext> for Agents {
    type Reply = Result<ContextRemoval, String>;

    async fn handle(
        &mut self,
        m: RemoveContext,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if self.stored(m.session).await?.agent.is_some() {
            return Err(NOT_NATIVE.into());
        }
        // A context edit changes what the model sees: candidates before it are stale.
        self.ledger.bump(m.session);
        // The row exists and is native, so this resumes (never creates) the loop actor.
        self.actor(m.session)
            .await?
            .native()?
            .ask(RemoveContextNow {
                expected_revision: m.expected_revision,
                targets: m.targets,
            })
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<RenameSession> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: RenameSession,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.rename(m.session, &m.title, false).await
    }
}

impl Message<UserRenameSession> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: UserRenameSession,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.rename(m.session, &m.title, true).await
    }
}

impl Agents {
    /// [`RenameSession`]; `by_user` (a human's rename, [`UserRenameSession`]) also marks
    /// the session `user_titled` (212 §11), stored and live.
    async fn rename(
        &mut self,
        session: SessionId,
        title: &str,
        by_user: bool,
    ) -> Result<(), String> {
        let title: String = title.trim().chars().take(200).collect();
        if title.is_empty() {
            return Err("empty title".into());
        }
        let store = self.store_for(session);
        store
            .set_title(session, &title)
            .await
            .map_err(|e| e.to_string())?;
        // 212 §11: the title model never overwrites a user's name, nor does `set_status`.
        if by_user {
            store
                .set_user_titled(session)
                .await
                .map_err(|e| e.to_string())?;
        }
        // A rename changes the title only; the event repeats the stored tags.
        let tags = store
            .session(session)
            .await
            .ok()
            .flatten()
            .map(|s| s.tags)
            .unwrap_or_default();
        // Before the reply: the caller's next search must not be served the
        // old title. The `TitleChanged` bump below arrives through the
        // mailbox after we have answered (and is still needed for titles the
        // loop generates); a second bump only costs a rebuild.
        self.search.invalidate();
        // A fresh session's first turn would otherwise overwrite this with the
        // input placeholder (`Session::start_turn`).
        if let Some(Live {
            actor: LiveActor::Native(a),
            ..
        }) = self.sessions.get(&session)
        {
            let _ = a.tell(crate::loop_::Titled).await;
            if by_user {
                let _ = a.tell(crate::loop_::UserTitled).await;
            }
        }
        self.rt
            .publish(AgentEvent::TitleChanged {
                session,
                title,
                tags,
            })
            .await;
        Ok(())
    }
}

impl Message<PinSession> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: PinSession,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.store_for(m.session)
            .set_pinned(m.session, m.pinned)
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<MarkDesk> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: MarkDesk,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        // 148 R1 F5: a put-away desk is no desk; its model entry goes with it.
        if m.agent.is_none() {
            self.desk_models.remove(&m.session);
            self.desk_efforts.remove(&m.session);
            self.desk_suggestions.remove(&m.session);
            self.desk_fallbacks.remove(&m.session);
        }
        if let Some(name) = &m.agent {
            #[derive(serde::Deserialize, Default)]
            struct Memory {
                #[serde(default)]
                isolated_memory: bool,
            }
            let isolated = if name == "theuth" {
                false
            } else {
                let text = std::fs::read_to_string(
                    self.rt.data_dir.join("agents").join(format!("{name}.md")),
                )
                .map_err(|e| format!("isolated memory unavailable here: {e}"))?;
                pause::front_matter::<Memory>(&text)?
                    .0
                    .unwrap_or_default()
                    .isolated_memory
            };
            self.store_for(m.session)
                .set_memory_identity(m.session, name, isolated)
                .await
                .map_err(|e| format!("{e:#}"))?;
        }
        self.store_for(m.session)
            .set_desk(m.session, m.agent.as_deref())
            .await
            .map_err(|e| e.to_string())?;
        // 238 fix 4: update the live session actor's stream label immediately so
        // stream 0 writes `"s0"` (not `None`) to `desk_ledger_items` before any restart.
        if let Some(LiveActor::Native(actor)) = self.live(m.session) {
            let label = m.agent.as_ref().map(|_| "s0".to_owned());
            let _ = actor.tell(crate::loop_::SetStreamLabel(label)).await;
        }
        Ok(())
    }
}

impl Message<SessionModel> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        m: SessionModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.store_for(m.0)
            .session(m.0)
            .await
            .ok()
            .flatten()
            .map(|row| row.model)
    }
}

impl Message<SessionEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        m: SessionEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.store_for(m.0)
            .session(m.0)
            .await
            .ok()
            .flatten()
            .and_then(|row| row.effort)
    }
}

impl Message<SetDeskModel> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: SetDeskModel, _: &mut Context<Self, Self::Reply>) {
        // 194: the desk's effective model decides whether it takes the effort.
        let model = m
            .model
            .clone()
            .unwrap_or_else(|| self.default_model.clone());
        self.desk_models.insert(m.session, m.model);
        if self.desk_fallbacks.contains_key(&m.session) {
            self.push_fallback(m.session).await;
        }
        let effort = self.desk_effort(m.session, &model, m.effort);
        let had = match &effort {
            Some(e) => self.desk_efforts.insert(m.session, e.clone()),
            None => self.desk_efforts.remove(&m.session),
        };
        // A desk whose agent never configured an effort keeps its own (`/effort`);
        // a cleared one goes back to the default for new sessions.
        if effort.is_none() && had.is_none() {
            return;
        }
        self.put_desk_effort(m.session, &model, effort).await;
    }
}

impl Message<SetDeskEffort> for Agents {
    type Reply = ();

    /// 194 R1: unlike [`SetDeskModel`], always puts the row on the setting.
    async fn handle(&mut self, m: SetDeskEffort, _: &mut Context<Self, Self::Reply>) {
        let model = m.model.unwrap_or_else(|| self.default_model.clone());
        let effort = self.desk_effort(m.session, &model, m.effort);
        self.put_desk_effort(m.session, &model, effort).await;
    }
}

impl Message<SetDeskFallback> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: SetDeskFallback, _: &mut Context<Self, Self::Reply>) {
        if m.fallback.is_empty() {
            self.desk_fallbacks.remove(&m.session);
        } else {
            self.desk_fallbacks.insert(m.session, m.fallback);
        }
        self.push_fallback(m.session).await;
    }
}

impl Agents {
    /// A desk's configured model id (the one its `fallback:` list is set against).
    fn desk_primary(&self, desk: SessionId) -> String {
        self.desk_models
            .get(&desk)
            .and_then(|m| m.clone())
            .unwrap_or_else(|| self.default_model.clone())
    }

    /// `list` resolved through the catalog for a native session's usage-limit
    /// fallback: an entry that names an external harness, or a model the catalog
    /// does not resolve or has no credentials for, is skipped (and logged).
    fn resolve_fallback(&self, session: SessionId, list: &[crate::FallbackModel]) -> Vec<Resolved> {
        let mut out = Vec::new();
        for f in list {
            if let Some(h) = &f.harness {
                tracing::debug!(%session, harness = %h, model = %f.model, "fallback entry names an external harness; a native session skips it");
                continue;
            }
            match self.resolve_keyed(&f.model) {
                Ok(r) => out.push(r),
                Err(e) => {
                    tracing::warn!(%session, model = %f.model, "fallback entry skipped: {e}");
                }
            }
        }
        out
    }

    /// Hand the live native session `id` its fallback list (resolved) and the
    /// model it was set against; a no-op for a session that is not live.
    async fn push_fallback(&self, id: SessionId) {
        let Some(LiveActor::Native(actor)) = self.live(id) else {
            return;
        };
        let list = self
            .desk_fallbacks
            .get(&id)
            .map(|l| self.resolve_fallback(id, l))
            .unwrap_or_default();
        let _ = actor
            .tell(crate::loop_::SetFallback {
                list,
                primary: Some(self.desk_primary(id)),
            })
            .await;
    }
}

impl Message<SetDeskSuggestions> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: SetDeskSuggestions, _: &mut Context<Self, Self::Reply>) {
        self.desk_suggestions.insert(m.session, m.enabled);
        if let Some(LiveActor::Native(actor)) = self.live(m.session) {
            let _ = actor
                .tell(crate::loop_::SetDeskSuggestions(m.enabled))
                .await;
        }
    }
}

impl Agents {
    /// 194: the agent's configured effort if the desk's effective `model` takes it
    /// (dropped with a warning otherwise).
    fn desk_effort(&self, id: SessionId, model: &str, effort: Option<String>) -> Option<String> {
        effort.filter(|e| {
            self.check_effort(Some(model), e)
                .map_err(|err| tracing::warn!(session = %id, "desk effort dropped: {err}"))
                .is_ok()
        })
    }

    /// 194: put the desk row on `effort`, `None` meaning the default for new sessions
    /// when `model` takes it — live through [`Self::apply_effort`] when its actor runs,
    /// else on the row its actor will load. No-op when it already is.
    async fn put_desk_effort(&self, id: SessionId, model: &str, effort: Option<String>) {
        let effort = effort.or_else(|| {
            self.default_effort
                .clone()
                .filter(|e| self.check_effort(Some(model), e).is_ok())
        });
        let Ok(Some(row)) = self.store_for(id).session(id).await else {
            return;
        };
        if row.effort == effort || row.agent.is_some() {
            return;
        }
        match self.live(id).and_then(|a| a.native().ok()).cloned() {
            Some(actor) => self.apply_effort(id, &actor, effort).await,
            None => {
                if let Err(e) = self.store_for(id).set_effort(id, effort.as_deref()).await {
                    tracing::warn!(session = %id, "desk effort: {e:#}");
                }
            }
        }
    }
}

impl Message<DeskSession> for Agents {
    type Reply = Option<SessionId>;

    async fn handle(
        &mut self,
        m: DeskSession,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<SessionId> {
        self.store.desk_session(&m.0).await.unwrap_or_else(|e| {
            tracing::error!(agent = %m.0, "desk session lookup: {e:#}");
            None
        })
    }
}

impl Message<ArchiveSession> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: ArchiveSession,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.archive_session(m.session, m.archived).await?;
        let project = self
            .store_for(m.session)
            .session(m.session)
            .await
            .ok()
            .flatten()
            .and_then(|row| row.project);
        self.rt
            .publish(AgentEvent::SessionMetadataChanged {
                session: m.session,
                project,
            })
            .await;
        Ok(())
    }
}

impl Agents {
    /// [`ArchiveSession`]'s body, shared with the auto-archive sweep.
    async fn archive_session(&mut self, session: SessionId, archived: bool) -> Result<(), String> {
        self.store_for(session)
            .set_archived(session, archived)
            .await
            .map_err(|e| e.to_string())?;
        // An archived child's queued spawn turn never starts (01 §2.6),
        // and any idle children of an ended/archived session are reaped.
        if archived {
            self.drop_queued(session).await;
            self.reap_idle_children(session).await;
        }
        // Session hits carry the flag (49 §7): the next search rebuilds.
        self.search.invalidate();
        Ok(())
    }
}

impl Message<DeleteSession> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: DeleteSession,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        // A private member never takes the durable path (51 §4.4): the
        // whole tree closes, running turns included.
        if let Some(&root) = self.private_member.get(&m.session) {
            self.close_private(root, ctx.actor_ref().clone()).await;
            return Ok(());
        }
        if self.closing.contains(&m.session) {
            return Err("session closed".into());
        }
        let tree = self
            .store
            .descendants(m.session)
            .await
            .map_err(|e| e.to_string())?;
        let ids: Vec<SessionId> = std::iter::once(m.session)
            .chain(tree.into_iter().map(|(_, s)| s.id))
            .collect();
        if ids.iter().any(|id| self.running.contains(id)) {
            return Err("a turn is running; stop it first".into());
        }
        // Peers first (50 §7): exports and routes revoked, waits resolved,
        // accepted intake suppressed; then the rows (which drop the
        // exchanges/tasks) and the actors.
        self.mirror(m.session).await;
        self.revoking(|p| p.forget(m.session)).await;
        self.revoke(Some(m.session)).await;
        self.expire_waits("session deleted", |w| {
            ids.contains(&w.session) || PeerAddress::local(&w.to).is_some_and(|t| ids.contains(&t))
        });
        self.expire_blocking_waits("session deleted", |w| {
            ids.contains(&w.caller) || ids.contains(&w.target)
        });
        self.activity
            .consumed_by_call
            .retain(|(caller, _), _| !ids.contains(caller));
        for id in &ids {
            crate::peers::clear_enclosing_calls_for_session(*id);
            crate::invoke::clear_records_for_session(*id);
        }
        // 178 W8: before the rows go — a parent outside the tree is told once.
        child_waits::child_gone(self, &ids, "was deleted", &ids).await;
        let suppressed_ancestors: Vec<SessionId> = if self.has_suppressed_candidates() {
            self.ancestor_chain(m.session)
                .into_iter()
                .filter(|s| !ids.contains(s))
                .collect()
        } else {
            Vec::new()
        };
        let deleted_parent = self
            .sessions
            .get(&m.session)
            .and_then(|l| l.parent.as_ref().map(|(p, _)| *p))
            .or_else(|| {
                self.display_activity
                    .known_parents
                    .get(&m.session)
                    .map(|(p, _)| *p)
            });
        for id in &ids {
            self.drop_queued(*id).await;
            self.ledger.forget(*id);
            self.display_activity.forget_session(*id);
            self.bound.retain(|(s, _), _| s != id);
            self.delivered.retain(|(s, _), _| s != id);
            self.turn_text.retain(|(s, _), _| s != id);
            self.child_errors.retain(|(s, _), _| s != id);
            self.owned_children.remove(id);
            self.caps.remove(id);
            self.requested_models.remove(id);
            self.child_delivery.remove(id);
            self.remote_parent.remove(id);
            self.desk_models.remove(id);
            self.desk_efforts.remove(id);
            self.desk_suggestions.remove(id);
            self.desk_fallbacks.remove(id);
            self.parked.remove(id);
            self.parking.remove(id);
            self.attached_terminals.remove(id);
            if let Some(live) = self.sessions.remove(id) {
                live.actor.kill().await;
            }
            self.endless.detach(*id);
            // R3-1: a durable session's zoom scratch (a private one's goes
            // with its tree's scratch root).
            crate::loop_::endless_tools::forget(&self.rt.data_dir.join("zoom"), *id);
            // 232 §17.4 L8: tear down session env dir, guard proxy, timers, and allow patterns.
            crate::env_hooks::notify_session_ended(*id).await;
        }
        if !suppressed_ancestors.is_empty() {
            self.recheck_suppressed_candidates(&suppressed_ancestors)
                .await;
        }
        if let Ok(Some(jobs)) = ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR)
            && jobs.is_alive()
        {
            let _ = jobs.tell(tools::DetachWatchers(ids.clone())).await;
        }
        self.communication_changed(Some(m.session)).await;
        let removed = self
            .store
            .delete_session(m.session)
            .await
            .map_err(|e| e.to_string())?;
        // Before the reply, as `RenameSession`: no search after a completed
        // delete may still list the rows.
        self.search.invalidate();
        for session in removed {
            self.rt
                .publish(AgentEvent::SessionDeleted { session })
                .await;
        }
        if let Some(parent) = deleted_parent
            && !ids.contains(&parent)
        {
            self.emit_activity_changed(parent).await;
        }
        Ok(())
    }
}

impl Message<SearchSessionPage> for Agents {
    type Reply =
        kameo::reply::DelegatedReply<Result<::search::SearchPage<search::SearchHit>, String>>;

    async fn handle(
        &mut self,
        m: SearchSessionPage,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        // Off the mailbox: a cold cache answers `indexing` and builds in its
        // own task; matching runs on a blocking thread.
        let (cache, store) = (self.search.clone(), self.store.clone());
        tokio::spawn(async move {
            tx.send(cache.page(&store, m.query, m.limit).await);
        });
        reply
    }
}

impl Message<SearchRefresh> for Agents {
    type Reply = ();

    async fn handle(&mut self, _: SearchRefresh, _: &mut Context<Self, Self::Reply>) {
        self.search.invalidate();
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<ListAwsProfiles> for Agents {
    type Reply = Result<AwsProfiles, String>;

    async fn handle(
        &mut self,
        _: ListAwsProfiles,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        AwsProfiles::load(self.auth.aws_profile()).await
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<SetAwsProfile> for Agents {
    type Reply = Result<AwsProfiles, String>;

    async fn handle(
        &mut self,
        m: SetAwsProfile,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let mut profiles = AwsProfiles::load(self.auth.aws_profile()).await?;
        profiles.select(m.profile)?;
        // JSON strings are YAML scalars too: profile names must never become config syntax.
        let value = serde_json::to_string(&profiles.selected).map_err(|e| e.to_string())?;
        runtime::write_config_value(
            &self.rt.data_dir.join("config.yaml"),
            "agent",
            "aws_profile",
            &value,
        )
        .map_err(|e| format!("config.yaml: {e}"))?;
        *self.auth.aws_profile.write() = profiles.selected.clone();
        Ok(profiles)
    }
}

impl Message<ListModels> for Agents {
    type Reply = Vec<ModelInfo>;

    async fn handle(
        &mut self,
        _: ListModels,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<ModelInfo> {
        let mut out: Vec<ModelInfo> = self
            .listed_providers()
            .into_iter()
            .flat_map(|p| {
                let local = self.provider_local(&p.id);
                p.models
                    .values()
                    .filter(|m| !go_free(&p.id, &m.id))
                    .map(move |m| ModelInfo {
                        local,
                        ..ModelInfo::new(&p.id, m)
                    })
            })
            .collect();
        // Cursor is not in models.dev: ask the backend what each account may use
        // (the `cursor` login, then its account instances); a failed listing keeps
        // the account's last one.
        let cursors: Vec<String> = std::iter::once("cursor".to_owned())
            .chain(self.auth.instances_of("cursor"))
            .filter(|n| self.auth.login(n))
            .collect();
        for name in cursors {
            if let Err(e) = self.list_cursor(&name).await {
                tracing::warn!("{e}");
            }
            out.extend(
                self.cursor_models
                    .get(&name)
                    .into_iter()
                    .flatten()
                    .map(|m| cursor_model_info(&self.catalog, m.clone(), &name)),
            );
        }
        out.sort_by(|a, b| (&a.provider, &a.id).cmp(&(&b.provider, &b.id)));
        out
    }
}

/// OpenCode Go's free-tier models (`*-free`) answer 403 to every client but
/// OpenCode itself, key or not: they are left out of the picker and the count.
fn go_free(provider: &str, id: &str) -> bool {
    provider == "opencode-go" && id.ends_with("-free")
}

/// The picker lists Gemini once: a custom provider on Google's Gemini API host
/// (now spoken natively, `backend::gateway_kind`) serves the built-in
/// `google/*` models, so the user's configured provider stays and the
/// built-in `google` block is hidden (still resolvable when typed) — unless
/// that provider is itself named `google` (then the block is its own).
fn google_shadowed(gateways: &HashMap<String, crate::providers::Gateway>) -> bool {
    !gateways.contains_key("google")
        && gateways
            .values()
            .any(|g| crate::backend::gemini_api_host(&g.base_url))
}

/// A Cursor listing row of account `provider` (`cursor` or a Cursor account
/// instance), its limits borrowed from the closest catalog
/// sibling. 194: only a family whose wire takes a `reasoning` parameter
/// (`cursor::takes_reasoning`) offers the sibling's efforts — the rest carry
/// their thinking in the id, so the picker shows no chips it cannot honour.
fn cursor_model_info(catalog: &Catalog, m: cursor::Model, provider: &str) -> ModelInfo {
    let near = cursor_sibling(catalog, &m.id);
    let id = format!("{provider}/{}", m.id);
    let tunable = near.filter(|_| cursor::takes_reasoning(&m.id));
    ModelInfo {
        context: near.map_or(0, |n| n.limit.context),
        reasoning: near.is_some_and(|n| n.reasoning),
        // Cursor's backend is text-only whatever the sibling says
        // (`backend::supports_images`).
        image: false,
        efforts: tunable.map(|n| n.efforts()).unwrap_or_default(),
        budget_min: tunable.and_then(|n| n.budget()).map(|b| b.0),
        budget_max: tunable.and_then(|n| n.budget()).and_then(|b| b.1),
        id,
        name: m.name,
        provider: provider.into(),
        local: false,
    }
}

/// The closest catalog sibling of Cursor model `id`, whose limits a Cursor row borrows.
fn cursor_sibling<'a>(catalog: &'a Catalog, id: &str) -> Option<&'a models::Model> {
    catalog.closest(&format!("cursor/{id}"))
}

/// A Cursor listing row of Settings' model list, its limits borrowed like
/// [`cursor_model_info`]'s.
fn cursor_provider_model(catalog: &Catalog, m: &cursor::Model) -> ProviderModel {
    match cursor_sibling(catalog, &m.id) {
        Some(near) => ProviderModel {
            id: m.id.clone(),
            name: m.name.clone(),
            ..provider_model(near, false, false)
        },
        None => ProviderModel {
            id: m.id.clone(),
            name: m.name.clone(),
            context: 0,
            output: 0,
            source: models::LimitSource::Unknown,
            assumed_context: None,
        },
    }
}

/// Keep `models` as Cursor account `name`'s last listing; the ids it added and
/// removed against the previous one, sorted.
fn keep_cursor_listing(
    cache: &mut HashMap<String, Vec<cursor::Model>>,
    name: &str,
    models: Vec<cursor::Model>,
) -> (Vec<String>, Vec<String>) {
    let ids = |ms: &[cursor::Model]| ms.iter().map(|m| m.id.clone()).collect::<BTreeSet<_>>();
    let after = ids(&models);
    let before = cache
        .insert(name.to_owned(), models)
        .map_or_else(BTreeSet::new, |b| ids(&b));
    (
        after.difference(&before).cloned().collect(),
        before.difference(&after).cloned().collect(),
    )
}

/// `tell` (internal): Cursor account `.0` signed in; list its models so Settings
/// counts them before the picker asks.
struct ListCursor(String);

impl Message<ListCursor> for Agents {
    type Reply = ();

    async fn handle(&mut self, ListCursor(name): ListCursor, _: &mut Context<Self, ()>) {
        if let Err(e) = self.list_cursor(&name).await {
            tracing::warn!("{e}");
        }
    }
}

impl Message<SetModel> for Agents {
    type Reply = Result<ModelInfo, String>;

    async fn handle(
        &mut self,
        m: SetModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<ModelInfo, String> {
        self.set_model(m).await
    }
}

impl Message<crate::GetInfoDefaults> for Agents {
    type Reply = Result<crate::InfoDefaults, String>;

    /// 176 E3: the fields the per-field `Get*` handlers answer, read alike.
    async fn handle(
        &mut self,
        _: crate::GetInfoDefaults,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(crate::InfoDefaults {
            default_model: self.default_model.clone(),
            default_effort: self.default_effort.clone(),
            favorite_models: self.favorite_models.clone(),
            compact_style: *self.compact_style.read().unwrap_or_else(|p| p.into_inner()),
            subagent_timeout_secs: self.cfg.subagents.max_runtime_secs,
            max_tool_rounds: self.cfg.max_tool_rounds,
            stream_idle_secs: self.cfg.stream_idle_secs,
            max_salvages: self.cfg.max_salvages,
            communication: self
                .communication
                .0
                .read()
                .state(None)
                .map_err(|e| e.to_string())?,
            advisor: self.advisor_cfg.defaults(),
            status_every: self.cfg.status_every,
            hint_limit: self.cfg.knowledge.hint_limit,
            auto_archive: self.cfg.auto_archive,
        })
    }
}

impl Message<GetDefaultModel> for Agents {
    type Reply = String;

    async fn handle(&mut self, _: GetDefaultModel, _: &mut Context<Self, Self::Reply>) -> String {
        self.default_model.clone()
    }
}

impl Message<GetFavoriteModels> for Agents {
    type Reply = Vec<String>;

    async fn handle(
        &mut self,
        _: GetFavoriteModels,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<String> {
        self.favorite_models.clone()
    }
}

impl Message<SetModelFavorite> for Agents {
    type Reply = Result<Vec<String>, String>;

    async fn handle(
        &mut self,
        m: SetModelFavorite,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Vec<String>, String> {
        self.set_model_favorite(m).await
    }
}

impl Agents {
    /// 127 §1: star or unstar `m.model` (resolved like [`Self::set_model`]);
    /// when the list changes it is written to `agent.favorite_models` as one
    /// flow-sequence line and announced as `FavoriteModelsChanged`.
    async fn set_model_favorite(&mut self, m: SetModelFavorite) -> Result<Vec<String>, String> {
        let id = self.catalog.resolve(&m.model, &*self.configured)?.id;
        let at = self.favorite_models.iter().position(|f| *f == id);
        match (at, m.favorite) {
            (None, true) => self.favorite_models.push(id),
            (Some(i), false) => {
                self.favorite_models.remove(i);
            }
            _ => return Ok(self.favorite_models.clone()),
        }
        self.store_favorites().await;
        Ok(self.favorite_models.clone())
    }

    /// Write `favorite_models` to `agent.favorite_models` as one flow-sequence line and announce
    /// it as `FavoriteModelsChanged` (a star here, or a mesh copy's replace).
    async fn store_favorites(&mut self) {
        // JSON array syntax is valid YAML and survives ids with `:` / `.`.
        let value = format!(
            "[{}]",
            self.favorite_models
                .iter()
                .map(|f| format!("\"{f}\""))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) = runtime::write_config_value(&path, "agent", "favorite_models", &value) {
            tracing::warn!("config.yaml: {e}");
        }
        self.rt
            .publish(AgentEvent::FavoriteModelsChanged {
                models: self.favorite_models.clone(),
            })
            .await;
    }
}

impl Agents {
    /// 148 R1: with a session, switch that session only — whatever `manual`
    /// says, the default for new sessions is untouched. With no session, a
    /// manual pick sets the default (`agent.model` in config.yaml, announced as
    /// `DefaultModelChanged`): the Settings path. A programmatic call with no
    /// session is a no-op beyond resolving the id.
    async fn set_model(&mut self, m: SetModel) -> Result<ModelInfo, String> {
        // A node's child runs a native session over there: the node owns the
        // switch, and its catalog, not this machine's, names the model.
        #[cfg(not(target_os = "ios"))]
        if let Some(id) = m.session
            && let Some(child) = self.node_child(id).await
        {
            return self.set_node_child_model(&child, &m.model).await;
        }
        let resolved = self.catalog.resolve(&m.model, &*self.configured)?;
        if let Some(id) = m.session {
            let Some(row) = self
                .store_for(id)
                .session(id)
                .await
                .map_err(|e| e.to_string())?
            else {
                return Err(format!("unknown session {id}"));
            };
            if row.agent.is_some() {
                return Err(NOT_NATIVE_OPTION.into());
            }
            let actor = self.actor(id).await?.native()?.clone();
            let _ = actor.tell(SwitchModel(resolved.clone(), m.manual)).await;
            // An effort the new model does not take would 400 its next call: drop it.
            let drop_effort = row.effort.as_ref().is_some_and(|e| {
                resolved
                    .model
                    .as_ref()
                    .is_some_and(|m| m.validate_effort(e).is_err())
            });
            // 137F E1 / R1-6: the compactor chain's last link, live — the final
            // model and effort at once (the drop below then changes nothing).
            let effort = if drop_effort {
                None
            } else {
                row.effort.as_deref().and_then(effort_of)
            };
            self.endless
                .set_session_model(id, Some(resolved.clone()), effort);
            if let Err(e) = self.store_for(id).set_model(id, &resolved.id).await {
                tracing::warn!(session = %id, "set_model: {e:#}");
            }
            self.rt
                .publish(AgentEvent::ModelChanged {
                    session: id,
                    model: resolved.id.clone(),
                })
                .await;
            if drop_effort {
                self.apply_effort(id, &actor, None).await;
            }
        }
        if m.session.is_none() && m.manual {
            self.default_model = resolved.id.clone();
            // ponytail: writes <data_dir>/config.yaml; a `--config <other>` file is not written back.
            let path = self.rt.data_dir.join("config.yaml");
            if let Err(e) = runtime::write_config_value(&path, "agent", "model", &resolved.id) {
                tracing::warn!("config.yaml: {e}");
            }
            self.rt
                .publish(AgentEvent::DefaultModelChanged {
                    model: resolved.id.clone(),
                })
                .await;
        }
        Ok(ModelInfo::from(&resolved))
    }
}

#[cfg(not(target_os = "ios"))]
impl Agents {
    /// The live ACP actor of `id` when it runs on a remote node (over a dial).
    async fn node_child(&self, id: SessionId) -> Option<ActorRef<AcpChild>> {
        match self.live(id) {
            Some(LiveActor::Acp(a)) if a.ask(crate::acp_child::IsRemote).await.unwrap_or(false) => {
                Some(a.clone())
            }
            _ => None,
        }
    }

    /// `set_model` on a node child: the node's own `model` select, through
    /// [`crate::acp_child::SetOption`] (a node refusing, or an older node with
    /// no such select, answers with its own text). The child records the model
    /// the node then reports (`harness_model`, `HarnessModelChanged`); queued
    /// behind a running turn it lands when that turn ends. The reply resolves
    /// the id in this catalog, else names it as the node did: a model only the
    /// node knows is a switch, not an error.
    async fn set_node_child_model(
        &self,
        child: &ActorRef<AcpChild>,
        model: &str,
    ) -> Result<ModelInfo, String> {
        let r = child
            .ask(crate::acp_child::SetOption {
                config_id: "model".into(),
                value: model.into(),
            })
            .await
            .map_err(|e| e.to_string())?;
        let now = r
            .options
            .iter()
            .find(|o| o.id == "model" || o.category.as_deref() == Some("model"))
            .filter(|_| !r.pending)
            .map_or_else(|| model.to_owned(), |o| o.current.clone());
        Ok(match self.catalog.resolve(&now, &*self.configured) {
            Ok(resolved) => ModelInfo::from(&resolved),
            Err(_) => {
                let (provider, name) = now.split_once('/').unwrap_or(("", &now));
                ModelInfo {
                    id: now.clone(),
                    name: name.to_owned(),
                    provider: provider.to_owned(),
                    context: 0,
                    reasoning: false,
                    image: false,
                    efforts: Vec::new(),
                    budget_min: None,
                    budget_max: None,
                    local: false,
                }
            }
        })
    }
}

impl Agents {
    /// Switch `id`'s effort from its next turn, persist it, and announce it.
    async fn apply_effort(&self, id: SessionId, actor: &ActorRef<Session>, effort: Option<String>) {
        let _ = actor
            .tell(SetPendingEffort(effort.as_deref().and_then(effort_of)))
            .await;
        self.endless
            .set_session_model(id, None, effort.as_deref().and_then(effort_of));
        if let Err(e) = self.store_for(id).set_effort(id, effort.as_deref()).await {
            tracing::warn!(session = %id, "set_effort: {e:#}");
        }
        self.rt
            .publish(AgentEvent::EffortChanged {
                session: id,
                effort,
            })
            .await;
    }
}

impl Message<SetEffort> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.set_effort(m).await
    }
}

impl Message<GetDefaultEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: GetDefaultEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.default_effort.clone()
    }
}

impl Agents {
    /// 148 R1: with a session, switch that session only — whatever `manual`
    /// says. With no session, a manual change sets the default
    /// (`agent.effort` in config.yaml, announced as `DefaultEffortChanged`):
    /// the Settings path. A programmatic change with no session is a no-op
    /// beyond validating the value.
    async fn set_effort(&mut self, m: SetEffort) -> Result<(), String> {
        let target = match m.session {
            Some(id) => {
                let row = self
                    .store_for(id)
                    .session(id)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("unknown session {id}"))?;
                if row.agent.is_some() {
                    return Err(NOT_NATIVE_OPTION.into());
                }
                row.model
            }
            None => self.default_model.clone(),
        };
        if let Some(e) = &m.effort {
            let known = self.catalog.resolve(&target, &*self.configured).ok();
            match known.and_then(|r| r.model) {
                Some(model) => model.validate_effort(e)?,
                None if effort_of(e).is_none() => return Err(format!("unknown effort {e}")),
                None => {}
            }
        }
        if let Some(id) = m.session {
            let actor = self.actor(id).await?.native()?.clone();
            self.apply_effort(id, &actor, m.effort.clone()).await;
        }
        if m.session.is_none() && m.manual {
            self.default_effort = m.effort.clone();
            // Quoted so a bare budget (`"8000"`) stays a YAML string; `~` clears.
            let value = m
                .effort
                .as_ref()
                .map_or_else(|| "~".to_owned(), |e| format!("\"{e}\""));
            let path = self.rt.data_dir.join("config.yaml");
            if let Err(e) = runtime::write_config_value(&path, "agent", "effort", &value) {
                tracing::warn!("config.yaml: {e}");
            }
            self.rt
                .publish(AgentEvent::DefaultEffortChanged { effort: m.effort })
                .await;
        }
        Ok(())
    }
}

/// `set_model` / `set_effort` on an ACP child (75 §8): the harness's own
/// option list, not the catalog, is what it can switch to.
const NOT_NATIVE_OPTION: &str =
    "an external harness picks from its own options; use harness_options / set_harness_option";

/// `ask` → `Result<(), String>`: ingest a lifecycle hook event from an
/// external ACP harness (`t hook`), recording activity for stall/nudge
/// detection and publishing [`AgentEvent::HarnessHook`].
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Debug)]
pub struct HarnessHook {
    /// Target ACP session.
    pub session: SessionId,
    /// Harness identifier (`claude` | `codex` | `omp` | `antigravity`).
    pub harness: String,
    /// Hook event name.
    pub event: String,
    /// Raw hook JSON payload from stdin.
    pub payload: serde_json::Value,
}

#[cfg(not(target_os = "ios"))]
impl Message<HarnessHook> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: HarnessHook, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let row = self.stored(m.session).await?;
        if row.agent.is_none() {
            return Err("not an external harness session".into());
        }
        let summary = crate::harness_plugins::summarize_hook_payload(&m.payload);
        if let Some(LiveActor::Acp(a)) = self.live(m.session) {
            a.ask(crate::acp_child::HookActivity {
                harness: m.harness,
                event: m.event,
                summary,
            })
            .await
            .map_err(|e| e.to_string())
        } else {
            self.rt
                .publish(AgentEvent::HarnessHook {
                    session: m.session,
                    harness: m.harness,
                    event: m.event,
                    summary,
                })
                .await;
            Ok(())
        }
    }
}

/// `ask` → `Result<Vec<acp::ConfigOption>, String>` (75 §8): the config
/// options of `session`'s external harness — live when the process is running,
/// else the last-known cached options overlaid with any recorded pending
/// choices (empty when never connected). `Err` when `session` is not an
/// external harness.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Copy, Debug)]
pub struct HarnessOptions {
    /// An ACP child.
    pub session: SessionId,
}

/// `ask` → `Result<acp::SetOptionResult, String>` (75 §8): set one config
/// option on `session`'s external harness — `config_id` is the option's id or
/// the alias `model` / `effort`, `value` one of its listed values. Mid-turn
/// the change is queued for the turn's end (`pending: true`). When the harness
/// is parked or not running, the choice is validated against the cached option
/// set, persisted for the next connect/relaunch, and applied before the next
/// prompt runs. A missing option or an unlisted value is refused with the list.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Debug)]
pub struct SetHarnessOption {
    /// An ACP child.
    pub session: SessionId,
    /// Option id or alias.
    pub config_id: String,
    /// One of `ConfigOption.options[].value`.
    pub value: String,
}

#[cfg(not(target_os = "ios"))]
impl Agents {
    /// Cached options for an external-harness session whose ACP actor is
    /// parked, cold (after restart), or otherwise not running (empty when
    /// never connected).
    async fn cached_harness_options(
        &self,
        session: SessionId,
    ) -> Result<Vec<acp::ConfigOption>, String> {
        let (mut options, pending) = self
            .store
            .harness_options_state(session)
            .await
            .map_err(|e| e.to_string())?;
        crate::acp_child::overlay_cached_options(&mut options, &pending);
        Ok(options)
    }

    /// Record an option change on a parked/stopped external-harness session;
    /// persisted in `harness_options` and applied on the next connect/relaunch
    /// before any prompt runs.
    async fn record_parked_harness_option(
        &self,
        session: SessionId,
        agent: &str,
        config_id: &str,
        value: &str,
    ) -> Result<acp::SetOptionResult, String> {
        let (mut options, mut pending) = self
            .store
            .harness_options_state(session)
            .await
            .map_err(|e| e.to_string())?;
        crate::acp_child::overlay_cached_options(&mut options, &pending);
        let recorded = crate::acp_child::record_cached_option(
            agent,
            &mut options,
            &mut pending,
            config_id,
            value,
        )?;
        self.store
            .save_harness_options_state(session, &options, &pending)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(model) = recorded.model {
            if let Err(e) = self.store.set_harness_model(session, &model).await {
                tracing::warn!(session = %session, "set_harness_model: {e:#}");
            } else {
                self.rt
                    .publish(AgentEvent::HarnessModelChanged { session, model })
                    .await;
            }
        }
        Ok(acp::SetOptionResult {
            options,
            pending: false,
        })
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<HarnessOptions> for Agents {
    type Reply = Result<Vec<acp::ConfigOption>, String>;

    async fn handle(
        &mut self,
        m: HarnessOptions,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let row = self.stored(m.session).await?;
        if row.agent.is_none() {
            return Err("not an external harness; use set_model / set_effort".into());
        }
        if let Some(LiveActor::Acp(a)) = self.live(m.session) {
            match a.ask(crate::acp_child::HarnessOptions).await {
                Ok(options) => return Ok(options),
                Err(SendError::HandlerError(e)) => return Err(e),
                Err(_) => {
                    // Actor stopped concurrently (e.g. parked mid-ask): fall back to cached options.
                }
            }
        }
        self.cached_harness_options(m.session).await
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<SetHarnessOption> for Agents {
    type Reply = Result<acp::SetOptionResult, String>;

    async fn handle(
        &mut self,
        m: SetHarnessOption,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let row = self.stored(m.session).await?;
        let Some(agent) = row.agent else {
            return Err("not an external harness; use set_model / set_effort".into());
        };
        if let Some(LiveActor::Acp(a)) = self.live(m.session) {
            match a
                .ask(crate::acp_child::SetOption {
                    config_id: m.config_id.clone(),
                    value: m.value.clone(),
                })
                .await
            {
                Ok(res) => return Ok(res),
                Err(SendError::HandlerError(e)) => return Err(e),
                Err(_) => {
                    // Actor stopped concurrently (e.g. parked mid-ask): record for next connect.
                }
            }
        }
        self.record_parked_harness_option(m.session, &agent, &m.config_id, &m.value)
            .await
    }
}

/// `ask` → `Result<ChildResumed, String>` (75 §10, 146 D8): put a stopped
/// ACP child back in its harness context — a new harness process opened with
/// `session/load` on the row's stored ACP session id, its skills written
/// back into the cwd — through the same [`Agents::relaunch_acp_child`] the
/// boot pass uses. A child that was mid-prompt when it died (its last row a
/// prompt / dangling `ToolCall`, `Store::midprompt`) gets the respawn prompt
/// and continues its work (`Prompted`); a cancelled or idle one is only
/// reconnected (`Idle`; the 75 §10 cancelled note when its last turn was
/// cancelled). A live actor for the session is stopped first (its process
/// group dies with the connection: the 06 §8.3 orphan), so the next
/// `send_message` goes to the new process. Refused for a native session, a
/// remote node's session (its ACP session belongs to another engine) and a
/// row without a stored harness session id. Explicit user intent: the
/// parent's state is not a gate here (unlike the boot pass).
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Copy, Debug)]
pub struct ResumeChild {
    /// An ACP child.
    pub session: SessionId,
}

/// What [`ResumeChild`] did (146 D8): the toast's two sentences.
#[cfg(not(target_os = "ios"))]
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ChildResumed {
    /// The harness is back and was prompted to continue its interrupted task.
    Prompted,
    /// The harness is back in its context; it was idle, nothing to continue.
    Idle,
}

#[cfg(not(target_os = "ios"))]
impl Message<ResumeChild> for Agents {
    type Reply = Result<ChildResumed, String>;

    async fn handle(&mut self, m: ResumeChild, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if self.rt.is_paused_all() && !self.rt.is_owner_driven(m.session) {
            return Err(runtime::PAUSED_ERROR.into());
        }
        let row = self.stored(m.session).await?;
        if row.observed.is_some() {
            return Err(OBSERVED.into());
        }
        let Some(agent) = row.agent.as_deref() else {
            return Err("not an external harness; only an ACP child can be resumed".into());
        };
        let (_, engine) = crate::peers::parse_agent(agent)?;
        if !acp::load(&self.rt.data_dir)
            .map_err(|e| e.to_string())?
            .contains_key(engine)
        {
            return Err(format!(
                "`{agent}` is not a local harness in agents.yaml; a node's session cannot be resumed here"
            ));
        }
        if self
            .store
            .acp_session(m.session)
            .await
            .map_err(|e| e.to_string())?
            .is_none()
        {
            return Err(format!(
                "{agent}: no harness session id stored; nothing to resume"
            ));
        }
        // The replayed turn ended `cancelled` — the last one this process
        // saw, or the one the shutdown below is about to cut — so the first
        // prompt tells the harness not to pick it up (75 §10).
        let mut cancelled = self
            .last_stop
            .get(&m.session)
            .is_some_and(|(r, _)| r == "cancelled");
        if let Some(Live {
            actor: LiveActor::Acp(a),
            ..
        }) = self.sessions.remove(&m.session)
            && a.is_alive()
        {
            cancelled |= a.ask(IsRunning).await.unwrap_or(false);
            let _ = a.tell(crate::acp_child::Shutdown).await;
            a.wait_for_shutdown().await;
        }
        // 146 D8: a child killed mid-prompt (an engine restart, a crashed
        // harness) continues its task; the button must not "do nothing".
        let midprompt = !cancelled
            && self
                .store
                .midprompt(m.session)
                .await
                .map_err(|e| e.to_string())?;
        let first = if cancelled {
            acp_resume::Continue::Cancelled
        } else if midprompt {
            acp_resume::Continue::Prompt
        } else {
            acp_resume::Continue::Idle
        };
        self.relaunch_acp_child(m.session, first).await?;
        tracing::info!(session = %m.session, ?first, "146: resume_child");
        Ok(if midprompt {
            ChildResumed::Prompted
        } else {
            ChildResumed::Idle
        })
    }
}

/// 176 A1: how often idle ACP children are looked for.
#[cfg(not(target_os = "ios"))]
const PARK_EVERY: Duration = Duration::from_secs(60);
/// 176 A1: longest one child's park probe may take; a busy child mailbox
/// is skipped this round rather than holding this one.
#[cfg(not(target_os = "ios"))]
const PARK_PROBE: Duration = Duration::from_secs(2);

/// `tell` (176 A1): park every external ACP child idle at least `.0` — its
/// harness process stopped, its row kept; the next input resumes it
/// through `session()` → `acp_session` (`session/load`), the path a
/// restart's lazy resume takes. The handler only snapshots; the Jobs ask
/// and the probes run on a task ([`park_round`]) that reports
/// [`ParkRound`]. Until then the candidates are in `Agents.parking`, where
/// `route` and `enqueue_peer` hold their inputs, so nothing is told into a
/// mailbox that is about to stop.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Copy, Debug)]
pub struct ParkIdle(pub Duration);

#[cfg(not(target_os = "ios"))]
impl Message<ParkIdle> for Agents {
    type Reply = ();

    async fn handle(&mut self, ParkIdle(after): ParkIdle, ctx: &mut Context<Self, ()>) {
        let children: Vec<(SessionId, ActorRef<AcpChild>, bool)> = self
            .sessions
            .iter()
            .filter_map(|(id, l)| match &l.actor {
                LiveActor::Acp(a) if a.is_alive() && !self.parking.contains_key(id) => {
                    let pending = self.running.contains(id)
                        || self.approvals.contains_key(id)
                        || self.waits.values().any(|w| w.session == *id)
                        || self.child_turns.contains_key(id)
                        || self.queued.contains_key(id);
                    Some((*id, a.clone(), pending))
                }
                _ => None,
            })
            .collect();
        if children.is_empty() {
            return;
        }
        for (id, ..) in &children {
            self.parking.insert(*id, Vec::new());
        }
        let me = ctx.actor_ref().clone();
        tokio::spawn(async move {
            let round = park_round(children, after).await;
            let _ = me.tell(ParkRound(round)).await;
        });
    }
}

/// 176 A1, off the mailbox: the Jobs counts, then every child probed at
/// once, each bounded by [`PARK_PROBE`]. `(session, actor, parked)` per
/// candidate; a Jobs actor that does not answer parks none this round.
#[cfg(not(target_os = "ios"))]
async fn park_round(
    children: Vec<(SessionId, ActorRef<AcpChild>, bool)>,
    after: Duration,
) -> Vec<(SessionId, kameo::actor::ActorId, bool)> {
    let ids: Vec<SessionId> = children.iter().map(|(id, ..)| *id).collect();
    // No Jobs actor, or a stopped one, runs no jobs (`activity_for` reads it
    // the same way).
    let counts = match ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR) {
        Ok(Some(jobs)) => {
            match tokio::time::timeout(PARK_PROBE, jobs.ask(tools::JobCounts(ids))).await {
                Ok(r) => Some(r.unwrap_or_default()),
                Err(_) => None,
            }
        }
        _ => Some(HashMap::new()),
    };
    futures::future::join_all(children.into_iter().map(|(id, actor, pending)| {
        let jobs = counts.as_ref().map(|c| {
            let (jobs, ptys) = c.get(&id).copied().unwrap_or_default();
            u32::from(jobs) + u32::from(ptys)
        });
        async move {
            let parked = match jobs {
                Some(jobs) => {
                    let probe = crate::acp_child::ParkIfIdle {
                        after,
                        pending,
                        jobs,
                        until: Instant::now() + PARK_PROBE,
                    };
                    matches!(
                        tokio::time::timeout(PARK_PROBE, actor.ask(probe)).await,
                        Ok(Ok(true))
                    )
                }
                None => false,
            };
            (id, actor.id(), parked)
        }
    }))
    .await
}

/// `tell` (internal, 176 A1): a park round's outcome. A parked child leaves
/// `sessions` (when the entry is still that actor) for `parked`; either way
/// the inputs held meanwhile are replayed — into the live child, or through
/// `session()` into its resume.
#[cfg(not(target_os = "ios"))]
struct ParkRound(Vec<(SessionId, kameo::actor::ActorId, bool)>);

#[cfg(not(target_os = "ios"))]
impl Message<ParkRound> for Agents {
    type Reply = ();

    async fn handle(&mut self, ParkRound(round): ParkRound, _: &mut Context<Self, ()>) {
        for (id, actor, parked) in round {
            // Gone from `parking`: the session was deleted meanwhile.
            let Some(held) = self.parking.remove(&id) else {
                continue;
            };
            let same = self
                .sessions
                .get(&id)
                .is_some_and(|l| matches!(&l.actor, LiveActor::Acp(a) if a.id() == actor));
            if parked && same {
                self.sessions.remove(&id);
                self.parked.insert(id, Instant::now());
            }
            self.replay(id, held).await;
        }
    }
}

impl Message<ListLogins> for Agents {
    type Reply = Vec<LoginInfo>;

    async fn handle(
        &mut self,
        _: ListLogins,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<LoginInfo> {
        oauth::PROVIDERS
            .iter()
            .flat_map(|p| std::iter::once(p.ns.to_string()).chain(self.auth.instances_of(&p.ns)))
            .map(|name| {
                let t = self.auth.oauth.load(&name);
                LoginInfo {
                    logged_in: t.is_some(),
                    expires_at: t.as_ref().map(|t| t.expires_at),
                    account: t.and_then(|t| t.account_id),
                    name,
                }
            })
            .collect()
    }
}

impl Message<Login> for Agents {
    type Reply = Result<String, String>;

    async fn handle(&mut self, m: Login, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let p = self.auth.login_provider(&m.provider)?;
        // Connect pressed again (the browser opened the wrong profile, say): the waiting
        // sign-in ends and its listener closes before the new one binds the same port.
        self.logins.cancel(&m.provider).await;
        let (url, finish) = self.auth.oauth.login(&p).await?;
        // The browser's session decides which account signs in: once a kind has
        // accounts, the default browser would finish at once with whichever is signed
        // in there, so the URL is only returned (to open in a private window).
        let kind = self
            .auth
            .instance(&m.provider)
            .map_or(m.provider.as_str(), |k| &k.ns);
        if self.auth.instances_of(kind).is_empty() {
            oauth::open_browser(&url);
        }
        let cursor = kind == "cursor";
        let me = ctx.actor_ref().clone();
        let rt = self.rt.clone();
        let provider = m.provider.clone();
        self.logins
            .spawn(m.provider, finish, move |done| async move {
                let error = done.err();
                match &error {
                    Some(e) => tracing::warn!("login {provider}: {e}"),
                    None => tracing::info!("login {provider}: ok"),
                }
                // Queued before the event, so a Settings refetch on it sees the count.
                if cursor && error.is_none() {
                    let _ = me.tell(ListCursor(provider.clone())).await;
                }
                rt.publish(LoginFinished { provider, error }).await;
            });
        Ok(url)
    }
}

impl Message<CancelLogin> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: CancelLogin, _: &mut Context<Self, Self::Reply>) {
        if self.logins.cancel(&m.provider).await {
            tracing::info!("login {}: cancelled", m.provider);
        }
    }
}

impl Message<Logout> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: Logout, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let p = self.auth.login_provider(&m.provider)?;
        self.auth.oauth.remove(&p.ns).await?;
        self.cursor_models.remove(&*p.ns);
        Ok(())
    }
}

/// genai's OpenRouter base URL, shown on its Connections row and listed by Refresh.
const OPENROUTER_ENDPOINT: &str = "https://openrouter.ai/api/v1/";
/// genai's Gemini API base URL (on [`crate::backend::GEMINI_API_HOST`]), shown
/// on the built-in `google` row and listed by Refresh.
const GOOGLE_ENDPOINT: &str = "https://generativelanguage.googleapis.com/v1beta/";
/// 85 §0.9: the built-in key providers, keyed by a secret rather than a
/// providers.yaml row, in Settings › Models › Providers order.
const BUILTIN_KEY_PROVIDERS: [&str; 4] = ["google", "opencode", "opencode-go", "openrouter"];

impl Agents {
    /// The catalog providers the picker lists: configured, not shadowed by a
    /// gateway on the Gemini API host (`google_shadowed`), and either bundled
    /// or a live custom provider — a `models.json` block left behind by a
    /// removed providers.yaml row (e.g. an old `gemini` gateway) is not listed.
    fn listed_providers(&self) -> Vec<&models::Provider> {
        // `configured` reads the gateways too: take what is needed and release the lock.
        let (hide_google, mut custom): (bool, HashSet<String>) = {
            let gateways = self.auth.gateways.read().unwrap_or_else(|e| e.into_inner());
            (
                google_shadowed(&gateways),
                gateways.keys().cloned().collect(),
            )
        };
        custom.extend(
            self.auth
                .instances
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .keys()
                .cloned(),
        );
        self.catalog
            .providers()
            .filter(|p| Catalog::is_bundled(&p.id) || custom.contains(&p.id))
            .filter(|p| (self.configured)(Catalog::adapter(&p.id)))
            .filter(|p| !(hide_google && p.id == "google"))
            .collect()
    }

    /// The login kind (`anthropic`, `openai`, `xai`, `cursor`) row `name` is, or is an
    /// account instance of; a hand-written providers.yaml row of a kind's name is custom.
    fn login_kind(&self, name: &str) -> Option<&'static oauth::Provider> {
        oauth::provider(name)
            .filter(|_| self.auth.gateway(name).is_none())
            .or_else(|| self.auth.instance(name))
    }

    /// The API key of login kind row `name`: the vault secret of its name, else (the
    /// kind itself) its adapter's env var.
    fn login_kind_key(&self, name: &str) -> Option<String> {
        self.auth.key(name).filter(|k| !k.is_empty()).or_else(|| {
            oauth::provider(name)?;
            AdapterKind::from_lower_str(name)?
                .default_key_env_name()
                .and_then(env_key)
        })
    }

    /// The Connections row of built-in or custom provider `name` (85 §0.9, 162 D6),
    /// a login kind, or an account instance; `None` for a name that is none of them.
    fn provider_info(&self, name: &str) -> Option<ProviderInfo> {
        // Cursor is not in models.dev: its count is the account's last live listing.
        let models = match self.cursor_models.get(name) {
            Some(listed) => listed.len() as u32,
            None => self
                .catalog
                .providers()
                .find(|p| p.id == name)
                .map_or(0, |p| {
                    p.models.keys().filter(|id| !go_free(name, id)).count() as u32
                }),
        };
        let login_kind = self.login_kind(name);
        let (base_url, builtin, configured, has_key, gw) = match name {
            "opencode" => {
                let k = self.auth.opencode_key().is_some();
                (crate::backend::ZEN_ENDPOINT.to_owned(), true, k, k, None)
            }
            "opencode-go" => {
                let k = self.auth.opencode_go_key().is_some();
                (crate::backend::GO_BASE.to_owned(), true, k, k, None)
            }
            "openrouter" => {
                let k = self.auth.openrouter_key().is_some();
                (OPENROUTER_ENDPOINT.to_owned(), true, k, k, None)
            }
            // A hand-written providers.yaml `google` row predates the built-in
            // row and keeps its own (custom) row.
            "google" if self.auth.gateway(name).is_none() => {
                let k = self.auth.google_key().is_some();
                (GOOGLE_ENDPOINT.to_owned(), true, k, k, None)
            }
            _ => match login_kind {
                Some(kind) => {
                    let (base_url, _) = crate::providers::account_endpoint(&kind.ns)?;
                    let k = self.login_kind_key(name).is_some();
                    let primary = oauth::provider(name).is_some();
                    (
                        base_url.to_owned(),
                        primary,
                        k || self.auth.login(name),
                        k,
                        None,
                    )
                }
                None => {
                    let g = self.auth.gateway(name)?;
                    (g.base_url.clone(), false, true, !g.key.is_empty(), Some(g))
                }
            },
        };
        Some(ProviderInfo {
            name: name.to_owned(),
            base_url,
            models,
            builtin,
            configured,
            // Go lists its models publicly, keyed or not; a login kind or account
            // refreshes (lists with its key, else resets to the bundled list) anyway.
            refreshable: configured || name == "opencode-go" || login_kind.is_some(),
            local: gw.as_ref().is_some_and(|g| g.local()),
            runtime: gw.and_then(|g| g.runtime),
            has_key,
            account_of: self.auth.instance(name).map(|k| k.ns.to_string()),
            supports_login: login_kind.is_some(),
        })
    }

    /// 177: `provider` is a local model server for the tag (a local gateway by
    /// the broad host rule, or a block the listing marked local).
    fn provider_local(&self, provider: &str) -> bool {
        self.auth.gateway(provider).is_some_and(|g| g.local()) || self.provider_on_host(provider)
    }

    /// 177 R2-5: `provider` runs on this machine (a preset or loopback
    /// gateway, or a block marked local) — its unknown windows are assumed.
    fn provider_on_host(&self, provider: &str) -> bool {
        self.auth
            .gateway(provider)
            .is_some_and(|g| g.on_this_machine())
            || self
                .catalog
                .providers()
                .any(|p| p.id == provider && p.local)
    }

    /// Swap in a reloaded catalog everywhere it is read.
    async fn reload_catalog(&mut self) {
        self.catalog = Arc::new(load_catalog(&self.rt.data_dir, &self.auth));
        self.costs.set_catalog(self.catalog.clone());
        self.endless.set_catalog(self.catalog.clone());
        // 177 E6: the role models (title, polish, subagent, vision, escalate)
        // take their new entries; running chats take theirs at their next call.
        for slot in [
            &self.title_model,
            &self.polish_model,
            &self.subagent_model,
            &self.vision_model,
            &self.escalate_model,
            &self.approval_model,
            &self.knowledge_harvester_model,
        ] {
            let mut slot = slot.write().unwrap_or_else(|e| e.into_inner());
            if let Some(r) = slot.as_mut()
                && let Some((_, m)) = self.catalog.get(&r.id)
            {
                r.model = Some(m.clone());
            }
        }
        for live in self.sessions.values() {
            if let Ok(a) = live.actor.native()
                && live.actor.is_alive()
            {
                let _ = a.tell(CatalogChanged(self.catalog.clone())).await;
            }
        }
    }

    /// 177 R2-7: the longest a provider's model listing may take (it runs on
    /// the Agents mailbox).
    const LISTING_TIMEOUT: Duration = Duration::from_secs(10);

    /// List gateway `name`'s models (`GET {base}models`, keyless when it has no
    /// key) with the context windows the server reports (177 E5), and merge
    /// them into `models.json` (162 D4).
    async fn list_gateway(
        &self,
        name: &str,
        g: &crate::providers::Gateway,
    ) -> Result<(Vec<String>, Vec<String>), String> {
        let auth = if g.key.is_empty() {
            AuthData::None
        } else {
            AuthData::Key(g.key.clone())
        };
        // R2-7: a black-holed host must not hold the Agents mailbox.
        let ids = tokio::time::timeout(
            Self::LISTING_TIMEOUT,
            self.client.all_model_names(
                AdapterKind::OpenAI,
                (Endpoint::from_owned(g.base_url.clone()), auth),
            ),
        )
        .await
        .map_err(|_| {
            format!(
                "listing {name}'s models: timed out after {}s",
                Self::LISTING_TIMEOUT.as_secs()
            )
        })?
        .map_err(|e| format!("listing {name}'s models: {e}"))?;
        let contexts = crate::local::server_contexts(&g.base_url, &g.key, g.local(), &ids).await;
        crate::providers::write_models(
            &self.rt.data_dir,
            name,
            &ids,
            crate::providers::Listing::Custom {
                local: g.on_this_machine(),
                contexts: &contexts,
            },
        )
    }

    /// 162 D3: ask `name`'s model-list endpoint again, merge the ids into
    /// `models.json` (D4), and reload the catalog and costs' price table. A login
    /// kind or account with an API key lists with it; without one (a subscription
    /// login) its listed extras are dropped back to the bundled list; a signed-in
    /// Cursor account lists live (`list_cursor`).
    async fn refresh_provider_models(&mut self, name: &str) -> Result<RefreshedModels, String> {
        if let Some(kind) = self.login_kind(name) {
            let key = self.login_kind_key(name);
            let (adapter, endpoint) = match (&*kind.ns, &key) {
                ("cursor", _) => {
                    let (added, removed) = if self.auth.login(name) {
                        self.list_cursor(name).await?
                    } else {
                        (vec![], vec![])
                    };
                    self.reload_catalog().await;
                    return self.refreshed(name, added, removed);
                }
                (_, None) => {
                    let mut reset = self.reset_provider_models(Some(name)).await?;
                    return reset.pop().ok_or_else(|| format!("no provider {name}"));
                }
                ("anthropic", Some(_)) => (AdapterKind::Anthropic, "https://api.anthropic.com/v1/"),
                ("xai", Some(_)) => (AdapterKind::Xai, "https://api.x.ai/v1/"),
                (_, Some(_)) => (AdapterKind::OpenAI, "https://api.openai.com/v1/"),
            };
            return self
                .list_builtin(name, adapter, endpoint.to_owned(), key)
                .await;
        }
        let (kind, endpoint, key) = match name {
            "opencode" => (
                AdapterKind::OpenAI,
                crate::backend::ZEN_ENDPOINT.to_owned(),
                self.auth.opencode_key(),
            ),
            // Go's listing is public; no key is sent.
            "opencode-go" => (
                AdapterKind::OpenAI,
                format!("{}v1/", crate::backend::GO_BASE),
                None,
            ),
            "openrouter" => (
                AdapterKind::OpenRouter,
                OPENROUTER_ENDPOINT.to_owned(),
                self.auth.openrouter_key(),
            ),
            // genai's Gemini listing already drops the `models/` prefix, so
            // the ids stay `google/<id>` like the bundled block's.
            "google" if self.auth.gateway(name).is_none() => (
                AdapterKind::Gemini,
                GOOGLE_ENDPOINT.to_owned(),
                self.auth.google_key(),
            ),
            _ => {
                let (added, removed) = match self.auth.gateway(name) {
                    Some(g) if g.key.is_empty() && !g.local() => {
                        return Err(format!("{name} has no key; set it first"));
                    }
                    Some(g) => self.list_gateway(name, &g).await?,
                    None if matches!(name, "ollama" | "omlx") => {
                        return Err(format!(
                            "{name} is built in; add it under Local servers to list its models"
                        ));
                    }
                    None if self.catalog.providers().any(|p| p.id == name)
                        || AdapterKind::from_lower_str(name).is_some() =>
                    {
                        return Err(format!("{name}'s models come from the built-in catalog"));
                    }
                    None => return Err(format!("no provider {name}")),
                };
                self.reload_catalog().await;
                return self.refreshed(name, added, removed);
            }
        };
        self.list_builtin(name, kind, endpoint, key).await
    }

    /// List built-in `name`'s models at `endpoint` with `key` (none: only Go, whose
    /// listing is public) and add the ids the catalog lacks (162 D4).
    async fn list_builtin(
        &mut self,
        name: &str,
        kind: AdapterKind,
        endpoint: String,
        key: Option<String>,
    ) -> Result<RefreshedModels, String> {
        let auth = match key.filter(|k| !k.is_empty()) {
            Some(k) => AuthData::Key(k),
            None if name == "opencode-go" => AuthData::None,
            None => return Err(format!("{name} has no key; set it first")),
        };
        let ids = tokio::time::timeout(
            Self::LISTING_TIMEOUT,
            self.client
                .all_model_names(kind, (Endpoint::from_owned(endpoint), auth)),
        )
        .await
        .map_err(|_| {
            format!(
                "listing {name}'s models: timed out after {}s",
                Self::LISTING_TIMEOUT.as_secs()
            )
        })?
        .map_err(|e| format!("listing {name}'s models: {e}"))?;
        let catalog = self.catalog.clone();
        let (added, removed) = crate::providers::write_models(
            &self.rt.data_dir,
            name,
            &ids,
            crate::providers::Listing::Builtin(&catalog),
        )?;
        self.reload_catalog().await;
        self.refreshed(name, added, removed)
    }

    /// The reply of a refresh or reset of `name`: its row now and the ids that changed.
    fn refreshed(
        &self,
        name: &str,
        added: Vec<String>,
        removed: Vec<String>,
    ) -> Result<RefreshedModels, String> {
        let provider = self
            .provider_info(name)
            .ok_or_else(|| format!("no provider {name}"))?;
        Ok(RefreshedModels {
            provider,
            added,
            removed,
        })
    }

    /// List Cursor account `name` (`cursor` or an instance of it) live and keep the
    /// listing as its last; the ids it added and removed.
    async fn list_cursor(&mut self, name: &str) -> Result<(Vec<String>, Vec<String>), String> {
        let p = self.auth.login_provider(name)?;
        let t = self.auth.oauth.access(&p).await?;
        let models = crate::backend::cursor_models(&t.access_token)
            .await
            .map_err(|e| format!("{name} models: {e}"))?;
        Ok(keep_cursor_listing(&mut self.cursor_models, name, models))
    }

    /// Drop the user `models.json` block of `name` — `None`: of every built-in and
    /// account row (a custom provider's list is its listing: name it to relist it) —
    /// and reload the catalog. One row per provider, with the ids that went or came.
    async fn reset_provider_models(
        &mut self,
        name: Option<&str>,
    ) -> Result<Vec<RefreshedModels>, String> {
        let names: Vec<String> = match name {
            Some(n) => {
                self.provider_info(n)
                    .ok_or_else(|| format!("no provider {n}"))?;
                vec![n.to_owned()]
            }
            None => self
                .list_providers()
                .into_iter()
                .filter(|p| p.builtin || p.account_of.is_some())
                .map(|p| p.name)
                .collect(),
        };
        let ids = |cat: &Catalog, n: &str| -> BTreeSet<String> {
            cat.providers()
                .find(|p| p.id == n)
                .map(|p| p.models.keys().cloned().collect())
                .unwrap_or_default()
        };
        let before: Vec<BTreeSet<String>> = names.iter().map(|n| ids(&self.catalog, n)).collect();
        for n in &names {
            crate::providers::remove_models(&self.rt.data_dir, n)?;
        }
        // A custom provider's models are only its listing: list it again.
        for n in &names {
            if let Some(g) = self.auth.gateway(n)
                && let Err(e) = self.list_gateway(n, &g).await
            {
                tracing::warn!(provider = %n, "{e}");
            }
        }
        self.reload_catalog().await;
        names
            .iter()
            .zip(before)
            .map(|(n, before)| {
                let after = ids(&self.catalog, n);
                let added = after.difference(&before).cloned().collect();
                let removed = before.difference(&after).cloned().collect();
                self.refreshed(n, added, removed)
            })
            .collect()
    }

    /// Settings › Models › Providers: the built-in key providers, then the login kinds
    /// each followed by its account instances, then the custom providers by name (a
    /// legacy `google` row stands in for the built-in).
    fn list_providers(&self) -> Vec<ProviderInfo> {
        let mut custom: Vec<String> = self
            .auth
            .gateways
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .filter(|n| !BUILTIN_KEY_PROVIDERS.contains(&n.as_str()))
            .cloned()
            .collect();
        custom.sort();
        let logins: Vec<String> = oauth::PROVIDERS
            .iter()
            .filter(|p| !custom.iter().any(|c| *c == p.ns))
            .flat_map(|p| std::iter::once(p.ns.to_string()).chain(self.auth.instances_of(&p.ns)))
            .collect();
        BUILTIN_KEY_PROVIDERS
            .map(str::to_owned)
            .into_iter()
            .chain(logins)
            .chain(custom)
            .filter_map(|name| self.provider_info(&name))
            .collect()
    }
}

impl Message<ListProviders> for Agents {
    type Reply = Vec<ProviderInfo>;

    async fn handle(
        &mut self,
        _: ListProviders,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<ProviderInfo> {
        self.list_providers()
    }
}

impl Message<crate::AddAccount> for Agents {
    type Reply = Result<ProviderInfo, String>;

    async fn handle(
        &mut self,
        m: crate::AddAccount,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<ProviderInfo, String> {
        let name = crate::providers::account_name(&m.kind, &m.suffix)?;
        let kind = oauth::provider(&m.kind).ok_or_else(|| format!("no login kind {}", m.kind))?;
        if self.auth.gateway(&name).is_some() || self.auth.instance(&name).is_some() {
            return Err(format!("a provider `{name}` already exists"));
        }
        let secrets = crate::providers::secrets_actor()?;
        crate::providers::save_account(
            &self.rt.data_dir,
            &secrets,
            &m.kind,
            &name,
            m.key.as_deref(),
        )
        .await?;
        self.auth
            .instances
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.clone(), kind);
        self.reload_catalog().await;
        self.provider_info(&name)
            .ok_or_else(|| format!("no provider {name}"))
    }
}

impl Message<crate::ResetProviderModels> for Agents {
    type Reply = Result<Vec<RefreshedModels>, String>;

    async fn handle(
        &mut self,
        m: crate::ResetProviderModels,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.reset_provider_models(m.name.as_deref()).await
    }
}

impl Message<crate::RefreshAllModels> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<RefreshedModels>>;

    /// One `RefreshProviderModels` per refreshable row from a task, so the mailbox
    /// serves other messages between listings (each bounded by `LISTING_TIMEOUT`).
    async fn handle(
        &mut self,
        _: crate::RefreshAllModels,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let me = ctx.actor_ref().clone();
        let names: Vec<String> = self
            .list_providers()
            .into_iter()
            .filter(|p| p.refreshable)
            .map(|p| p.name)
            .collect();
        tokio::spawn(async move {
            let mut out = Vec::with_capacity(names.len());
            for name in names {
                match me.ask(RefreshProviderModels { name: name.clone() }).await {
                    Ok(r) => out.push(r),
                    Err(e) => tracing::warn!(provider = %name, "refresh: {e}"),
                }
            }
            tx.send(out);
        });
        reply
    }
}

impl Agents {
    /// Make a saved custom provider live: into the gateway map (its key is read live from the
    /// vault, 162 D5), then list its models (162 D4: the same writer as Refresh). A failed listing
    /// keeps the existing list and comes back as its error. The caller reloads the catalog.
    async fn upsert_provider(
        &self,
        name: &str,
        g: &crate::providers::Gateway,
    ) -> Result<(), String> {
        self.auth
            .gateways
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_owned(), g.clone());
        self.list_gateway(name, g).await.map(drop)
    }
}

impl Message<AddProvider> for Agents {
    type Reply = Result<ProviderInfo, String>;

    async fn handle(
        &mut self,
        m: AddProvider,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<ProviderInfo, String> {
        let base_url = crate::providers::normalize_url(&m.base_url)?;
        let mut g = crate::providers::Gateway {
            base_url,
            key: m.key.as_deref().unwrap_or_default().trim().to_owned(),
            runtime: m.runtime,
            protocol: None,
        };
        crate::providers::validate_name(&m.name, g.local())?;
        if g.key.is_empty() && !g.local() {
            return Err("api key is empty".into());
        }
        let secrets = crate::providers::secrets_actor()?;
        g.protocol = crate::providers::save(
            &self.rt.data_dir,
            &secrets,
            &m.name,
            &g.base_url,
            &g.key,
            g.runtime,
        )
        .await?;
        if let Err(e) = self.upsert_provider(&m.name, &g).await {
            tracing::warn!(provider = %m.name, "{e}; keeping the existing list");
        }
        self.reload_catalog().await;
        self.provider_info(&m.name)
            .ok_or_else(|| format!("no provider {}", m.name))
    }
}

use crate::{
    ApplyProviders, ExportProviders, ExportedProviders, ProviderSyncResult, ProviderSyncStatus,
};

impl Message<ExportProviders> for Agents {
    type Reply = ExportedProviders;

    async fn handle(
        &mut self,
        m: ExportProviders,
        _: &mut Context<Self, Self::Reply>,
    ) -> ExportedProviders {
        let (mut rows, skipped) = crate::providers::export(&self.rt.data_dir, m.names.as_deref());
        if m.include_keys {
            for r in &mut rows {
                r.key = self.auth.key(&r.name).filter(|k| !k.is_empty());
                // An account's login travels with the keys: the target uses it as its own.
                if r.account_of.is_some() {
                    r.grant = self
                        .auth
                        .oauth
                        .load(&r.name)
                        .and_then(|t| serde_json::to_string(&t).ok());
                }
            }
        }
        let favorites = m.include_favorites.then(|| self.favorite_models.clone());
        ExportedProviders {
            rows,
            skipped,
            favorites,
        }
    }
}

impl Message<ApplyProviders> for Agents {
    type Reply = Vec<ProviderSyncResult>;

    /// The target of a mesh copy: each row is upserted on its own (one bad row fails only its
    /// line), the live ones list their models concurrently, then one catalog reload. Sent
    /// favorites replace this engine's (the same write as a star), as one more result line.
    async fn handle(
        &mut self,
        m: ApplyProviders,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<ProviderSyncResult> {
        let line = |name: &str, status, detail: Option<String>| ProviderSyncResult {
            name: name.to_owned(),
            status,
            detail,
        };
        let secrets = crate::providers::secrets_actor();
        let mut results = Vec::with_capacity(m.rows.len() + 1);
        let mut live = Vec::new();
        for row in &m.rows {
            let applied = match &secrets {
                Ok(a) => crate::providers::apply(&self.rt.data_dir, a, row).await,
                Err(e) => Err(e.clone()),
            };
            match applied {
                Err(e) => results.push(line(&row.name, ProviderSyncStatus::Error, Some(e))),
                Ok((replaced, _)) if row.account_of.is_some() => {
                    let status = if replaced {
                        ProviderSyncStatus::Updated
                    } else {
                        ProviderSyncStatus::Added
                    };
                    results.push(line(&row.name, status, self.apply_account(row).await));
                }
                Ok((replaced, mut g)) => {
                    let status = if replaced {
                        ProviderSyncStatus::Updated
                    } else {
                        ProviderSyncStatus::Added
                    };
                    g.key = crate::providers::sent_key(row)
                        .map(str::to_owned)
                        .or_else(|| self.auth.key(&row.name).filter(|k| !k.is_empty()))
                        .unwrap_or_default();
                    if g.key.is_empty() && !g.local() {
                        // As at start (`providers::load`): no key, not live; an old row goes.
                        self.auth
                            .gateways
                            .write()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&row.name);
                        let why = format!(
                            "saved, not active: this engine's vault has no `{}` key yet; copy again \
                             with API keys, or restart once the vault has it",
                            row.name
                        );
                        results.push(line(&row.name, status, Some(why)));
                    } else {
                        live.push((results.len(), row.name.as_str(), g));
                        results.push(line(&row.name, status, None));
                    }
                }
            }
        }
        let listed = futures::future::join_all(
            live.iter()
                .map(|(_, name, g)| self.upsert_provider(name, g)),
        )
        .await;
        for ((i, _, _), r) in live.iter().zip(listed) {
            if let Err(e) = r {
                results[*i].detail = Some(format!("saved; {e}"));
            }
        }
        if results
            .iter()
            .any(|r| r.status != ProviderSyncStatus::Error)
        {
            self.reload_catalog().await;
        }
        if let Some(favorites) = m.favorites {
            let (status, detail) = if favorites == self.favorite_models {
                let same = "already the same list".to_owned();
                (ProviderSyncStatus::Skipped, same)
            } else {
                self.favorite_models = favorites;
                self.store_favorites().await;
                (
                    ProviderSyncStatus::Updated,
                    format!("replaced with {} favorites", self.favorite_models.len()),
                )
            };
            results.push(line(crate::FAVORITES_LINE, status, Some(detail)));
        }
        results
    }
}

impl Message<RefreshProviderModels> for Agents {
    type Reply = Result<RefreshedModels, String>;

    async fn handle(
        &mut self,
        m: RefreshProviderModels,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<RefreshedModels, String> {
        self.refresh_provider_models(&m.name).await
    }
}

impl Message<RemoveProvider> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: RemoveProvider,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        let secrets = crate::providers::secrets_actor()?;
        crate::providers::remove(&self.rt.data_dir, &secrets, &m.name).await?;
        self.auth
            .gateways
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&m.name);
        let account = self
            .auth
            .instances
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&m.name);
        if account.is_some()
            && let Err(e) = self.auth.oauth.remove(&m.name).await
        {
            tracing::warn!(provider = %m.name, "removing its login: {e}");
        }
        self.cursor_models.remove(&m.name);
        self.reload_catalog().await;
        Ok(())
    }
}

impl Agents {
    /// A mesh-copied account row on this engine: live as an instance, its sent login
    /// stored as this engine's. `Some`: what it still needs, or why the login failed.
    async fn apply_account(&mut self, row: &crate::ProviderRow) -> Option<String> {
        let kind = oauth::provider(row.account_of.as_deref()?)?;
        self.auth
            .instances
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(row.name.clone(), kind);
        if let Some(grant) = row.grant.as_deref() {
            let stored = match serde_json::from_str::<oauth::Tokens>(grant) {
                Ok(t) => self.auth.oauth.save(&row.name, &t).await,
                Err(e) => Err(e.to_string()),
            };
            if let Err(e) = stored {
                return Some(format!("saved; its login was not: {e}"));
            }
        }
        let key = crate::providers::sent_key(row).is_some()
            || self.auth.key(&row.name).is_some_and(|k| !k.is_empty());
        (!key && !self.auth.login(&row.name)).then(|| {
            format!(
                "saved, not active: no `{}` key or login here yet; log in to it here, or \
                 copy again with API keys",
                row.name
            )
        })
    }
}

impl Message<ProbeLocalServers> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<LocalServer>>;

    async fn handle(
        &mut self,
        _: ProbeLocalServers,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let providers: Vec<(String, String)> = self
            .auth
            .gateways
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(n, g)| (n.clone(), g.base_url.clone()))
            .collect();
        tokio::spawn(async move {
            tx.send(crate::local::probe(&crate::local::probe_ports(), &providers).await);
        });
        reply
    }
}

impl Agents {
    /// 177: `provider`'s models with their stored limits — a custom provider's
    /// from the user `models.json` (what its listing and the user wrote), a
    /// catalog provider's from the catalog.
    fn provider_models(&self, provider: &str) -> Result<Vec<ProviderModel>, String> {
        // Cursor is not in models.dev: its rows are the account's last live listing.
        if let Some(listed) = self.cursor_models.get(provider) {
            return Ok(listed
                .iter()
                .map(|m| cursor_provider_model(&self.catalog, m))
                .collect());
        }
        let local = self.provider_on_host(provider);
        let custom = self.auth.gateway(provider).is_some();
        let models: Vec<models::Model> = if custom {
            crate::providers::read_models(&self.rt.data_dir)?
                .remove(provider)
                .map(|p| p.models.into_values().collect())
                .unwrap_or_default()
        } else {
            self.catalog
                .providers()
                .find(|p| p.id == provider)
                .ok_or_else(|| format!("no provider {provider}"))?
                .models
                .values()
                .cloned()
                .collect()
        };
        Ok(models
            .iter()
            .map(|m| provider_model(m, local, custom))
            .collect())
    }
}

/// 177: one [`ProviderModel`] row. A stored source wins; an entry without one
/// but with limits is a hand edit (custom) or the bundled catalog (`server`).
pub(crate) fn provider_model(m: &models::Model, local: bool, custom: bool) -> ProviderModel {
    let known = m.limit.context > 0 || m.limit.output > 0;
    let source = match m.limit.source {
        models::LimitSource::Unknown if known && custom => models::LimitSource::User,
        models::LimitSource::Unknown if known => models::LimitSource::Server,
        s => s,
    };
    ProviderModel {
        id: m.id.clone(),
        name: m.name.clone(),
        context: m.limit.context,
        output: m.limit.output,
        source,
        assumed_context: (local && m.limit.context == 0).then_some(crate::local::ASSUMED_CONTEXT),
    }
}

impl Message<ProviderModels> for Agents {
    type Reply = Result<Vec<ProviderModel>, String>;

    async fn handle(
        &mut self,
        m: ProviderModels,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.provider_models(&m.provider)
    }
}

impl Message<SetModelLimits> for Agents {
    type Reply = Result<ProviderModel, String>;

    async fn handle(
        &mut self,
        m: SetModelLimits,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let stored = crate::providers::set_limits(
            &self.rt.data_dir,
            &self.catalog,
            &m.provider,
            &m.model,
            m.context,
            m.output,
        )?;
        // E6: the same reload as Refresh (the endless compactors re-resolve).
        self.reload_catalog().await;
        Ok(provider_model(
            &stored,
            self.provider_on_host(&m.provider),
            self.auth.gateway(&m.provider).is_some(),
        ))
    }
}

impl Message<TestSummaryCall> for Agents {
    type Reply = kameo::reply::DelegatedReply<SummaryTest>;

    async fn handle(
        &mut self,
        m: TestSummaryCall,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let endless = self.endless.clone();
        tokio::spawn(async move {
            tx.send(endless.test_summary(&m.model).await);
        });
        reply
    }
}

impl Message<NewSession> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(&mut self, m: NewSession, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (id, _) = self
            .session(None, None, None, (None, None))
            .await
            .map_err(|e| format!("{e:#}"))?;
        if let Some(cwd) = &m.cwd {
            self.store
                .set_cwd(id, cwd)
                .await
                .map_err(|e| format!("{e:#}"))?;
        }
        if m.unattended {
            self.store
                .set_unattended(id)
                .await
                .map_err(|e| format!("{e:#}"))?;
        }
        Ok(id)
    }
}

/// One `/acp` row, unprobed.
#[cfg(not(target_os = "ios"))]
fn acp_info(name: String, e: &acp::Entry) -> acp::EntryInfo {
    acp::EntryInfo {
        name,
        command: e.command.clone(),
        args: e.args.clone(),
        description: e.description.clone(),
        status: None,
        reports: e.reports(),
        auth_methods: Vec::new(),
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<ListAcp> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<acp::EntryInfo>>;

    async fn handle(&mut self, m: ListAcp, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let data_dir = self.rt.data_dir.clone();
        // Probing spawns every harness (up to 10 s each): off the mailbox.
        tokio::spawn(async move {
            let entries = acp::load(&data_dir).unwrap_or_else(|e| {
                tracing::warn!("acp/agents.yaml: {e:#}");
                Default::default()
            });
            let migrations = acp::registry::suggest_migration(&entries);
            let migrations = &migrations;
            let logs = data_dir.join("logs");
            let logs = &logs;
            let probes = entries.iter().map(|(name, e)| async move {
                let mut info = acp_info(name.clone(), e);
                acp::registry::apply_migration_hint(&mut info, migrations);
                if m.probe {
                    let r = acp::probe(
                        acp::Transport::Process(e.config()),
                        logs.join(format!("acp-{name}.log")),
                    )
                    .await;
                    info.status = Some(r.status);
                    info.auth_methods = r.auth_methods;
                }
                info
            });
            tx.send(futures::future::join_all(probes).await);
        });
        reply
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<AddAcp> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<acp::EntryInfo, String>>;

    async fn handle(&mut self, m: AddAcp, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let data_dir = self.rt.data_dir.clone();
        // Network + download: off the mailbox.
        tokio::spawn(async move {
            let result = async {
                let entry = if m.id == "agy" {
                    acp::registry::install_agy_cli()
                        .map_err(|e| format!("install {}: {e:#}", m.id))?
                } else {
                    let agents = acp::registry::fetch(&data_dir)
                        .await
                        .map_err(|e| format!("registry: {e:#}"))?;
                    let agent = agents
                        .iter()
                        .find(|a| a.id == m.id)
                        .ok_or_else(|| format!("unknown registry id `{}`", m.id))?;
                    acp::registry::install(&data_dir, agent)
                        .await
                        .map_err(|e| format!("install {}: {e:#}", m.id))?
                };
                let mut entries = acp::load(&data_dir).map_err(|e| format!("{e:#}"))?;
                entries.insert(m.id.clone(), entry.clone());
                acp::save(&data_dir, &entries).map_err(|e| format!("{e:#}"))?;
                Ok(acp_info(m.id, &entry))
            }
            .await;
            tx.send(result);
        });
        reply
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<RemoveAcp> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: RemoveAcp, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let data_dir = &self.rt.data_dir;
        let mut entries = acp::load(data_dir).map_err(|e| format!("{e:#}"))?;
        if entries.remove(&m.name).is_none() {
            return Err(acp::unknown(&m.name, &entries));
        }
        acp::save(data_dir, &entries).map_err(|e| format!("{e:#}"))?;
        acp::registry::remove_bin(data_dir, &m.name).map_err(|e| format!("bin/{}: {e}", m.name))
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<AcpLogin> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<String, String>>;

    async fn handle(&mut self, m: AcpLogin, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let data_dir = self.rt.data_dir.clone();
        // Interactive browser sign-in can take minutes: off the mailbox.
        tokio::spawn(async move {
            let result = async {
                let entries = acp::load(&data_dir).map_err(|e| format!("{e:#}"))?;
                let entry = entries
                    .get(&m.name)
                    .ok_or_else(|| acp::unknown(&m.name, &entries))?;
                let stderr_log = data_dir.join("logs").join(format!("acp-{}.log", m.name));
                acp::login(
                    acp::Transport::Process(entry.config()),
                    stderr_log,
                    m.method.as_deref(),
                )
                .await
            }
            .await;
            tx.send(result);
        });
        reply
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<RegisterNode> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: RegisterNode, _: &mut Context<Self, Self::Reply>) {
        self.nodes
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(m.name, (m.describe, m.dialer));
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<UnregisterNode> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: UnregisterNode, _: &mut Context<Self, Self::Reply>) {
        self.nodes
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&m.name);
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<ListRegistry> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<Vec<acp::registry::RegistryAgent>, String>>;

    async fn handle(
        &mut self,
        _: ListRegistry,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let data_dir = self.rt.data_dir.clone();
        tokio::spawn(async move {
            tx.send(
                acp::registry::fetch(&data_dir)
                    .await
                    .map_err(|e| format!("registry: {e:#}")),
            );
        });
        reply
    }
}

impl ModelInfo {
    fn new(provider: &str, m: &models::Model) -> Self {
        let budget = m.budget();
        Self {
            id: format!("{provider}/{}", m.id),
            name: m.name.clone(),
            provider: provider.to_owned(),
            context: m.limit.context,
            reasoning: m.reasoning,
            // Effective input support (52 §3.2), the `backend::supports_images` rule.
            image: m.image && Catalog::adapter(provider) != "cursor",
            efforts: m.efforts(),
            budget_min: budget.map(|b| b.0),
            budget_max: budget.and_then(|b| b.1),
            local: crate::endless::compactor::local_name(provider),
        }
    }
}

impl From<&Resolved> for ModelInfo {
    fn from(r: &Resolved) -> Self {
        // `r.model` may be a name-matched neighbour: keep the id the user chose.
        let budget = r.model.as_ref().and_then(|m| m.budget());
        Self {
            id: r.id.clone(),
            name: r
                .model
                .as_ref()
                .map_or_else(|| r.id.clone(), |m| m.name.clone()),
            provider: r.provider.clone().unwrap_or_default(),
            context: r.model.as_ref().map_or(0, |m| m.limit.context),
            reasoning: r.model.as_ref().is_some_and(|m| m.reasoning),
            image: crate::backend::supports_images(r),
            efforts: r.model.as_ref().map(|m| m.efforts()).unwrap_or_default(),
            budget_min: budget.map(|b| b.0),
            budget_max: budget.and_then(|b| b.1),
            local: r
                .provider
                .as_deref()
                .is_some_and(crate::endless::compactor::local_name),
        }
    }
}

/// 172: put each user row's stored channel origin (`Store::channels`) on its
/// [`HistoryEntry::User`] entry.
pub(crate) fn mark_channels(
    out: &mut [(i64, HistoryEntry)],
    channels: &BTreeMap<i64, ChannelOrigin>,
) {
    for (seq, entry) in out {
        if let HistoryEntry::User { channel, .. } = entry
            && let Some(c) = channels.get(seq)
        {
            *channel = Some(c.clone());
        }
    }
}

/// 50 §9: put each user row's peer provenance (`Store::peer_origins`) on its
/// [`HistoryEntry::User`] entry.
fn mark_peers(out: &mut [(i64, HistoryEntry)], peers: &BTreeMap<i64, PeerOrigin>) {
    for (seq, entry) in out {
        if let HistoryEntry::User { peer, .. } = entry
            && let Some(o) = peers.get(seq)
        {
            *peer = Some(o.clone());
        }
    }
}

/// Collapse stored messages into UI entries tagged with the seq of the
/// message that completed them; a tool call and its response become one
/// `Tool` entry (tagged with the response's seq). Calls without a response
/// yet — the round running when the session was loaded — come last, in
/// call order, with `result: None`. `User`/`Assistant` entries carry the seq
/// of the turn opener they belong to (design doc 29 §4.3). `entries` is the
/// per-row context metadata (48 §3.3): a text entry gets its own row's, a
/// tool card its response row's, narrowed to that response's images; a
/// call still running has no stored response and so no target. `thinking`
/// is the per-row thinking time (91) the `Reasoning` entry carries.
/// `advisories` is the session's Advisory metadata (125 §5.4,
/// `Store::advisories`): such a user row becomes [`HistoryEntry::Advisory`]
/// and, like a vision note, never opens a turn.
pub(crate) fn render_with(
    messages: &[(i64, ChatMessage)],
    entries: &BTreeMap<i64, ContextEntry>,
    thinking: &BTreeMap<i64, u64>,
    advisories: &BTreeMap<i64, crate::Advisory>,
    moved: &BTreeMap<i64, crate::SessionMoved>,
) -> Vec<(i64, HistoryEntry)> {
    let mut out = Vec::new();
    // ponytail: linear scan; one round's calls, never more than a handful.
    // (call row seq, call part index, call)
    let mut pending: Vec<(i64, u32, &genai::chat::ToolCall)> = Vec::new();
    let mut current_turn: Option<i64> = None;
    // 52 §6: a typed vision note neither opens a turn nor hides the next
    // real user message's handle; the store decides from the metadata.
    let openers = store::turn_openers(messages, |s| {
        entries.get(&s).is_some_and(|e| e.vision.is_some())
            || advisories.contains_key(&s)
            || moved.contains_key(&s)
    });
    for (seq, m) in messages {
        let opens = openers.contains(seq);
        if opens {
            current_turn = Some(*seq);
        }
        let context = entries.get(seq);
        match m.role {
            ChatRole::User if advisories.contains_key(seq) => out.push((
                *seq,
                HistoryEntry::Advisory {
                    advisory: advisories[seq].clone(),
                    context: context.cloned(),
                },
            )),
            ChatRole::User if moved.contains_key(seq) => out.push((
                *seq,
                HistoryEntry::Moved {
                    moved: moved[seq].clone(),
                    context: context.cloned(),
                },
            )),
            ChatRole::User => out.push((
                *seq,
                HistoryEntry::User {
                    // 74 §3, §5: the stamp is the model's; the row's `at` is the human's clock.
                    // Inlined/pointer attachment parts render as `ContextAttachment` chips, not in the bubble.
                    text: clock::strip_owned(user_text_of(&m.content)),
                    turn: opens.then_some(*seq),
                    context: context.cloned(),
                    peer: None,
                    // 52 §6: the consultation card renders from the typed metadata.
                    vision: context.and_then(|c| c.vision.clone()),
                    // 172: set from `Store::channels` by `mark_channels`.
                    channel: None,
                },
            )),
            ChatRole::Assistant => {
                // 70 THINKING-TRACES: the thinking blocks precede the reply they led to.
                let reasoning = m.content.reasoning_contents().concat();
                if !reasoning.trim().is_empty() {
                    out.push((
                        *seq,
                        HistoryEntry::Reasoning {
                            text: reasoning,
                            turn: current_turn,
                            context: context.cloned(),
                            thinking_ms: thinking.get(seq).copied(),
                        },
                    ));
                }
                let text = text_of(&m.content);
                if !text.is_empty() {
                    out.push((
                        *seq,
                        HistoryEntry::Assistant {
                            text,
                            turn: current_turn,
                            // 197 §5.1: sources ride on the cards, fences here.
                            context: context.map(|c| ContextEntry {
                                sources: Vec::new(),
                                ..c.clone()
                            }),
                        },
                    ));
                }
                pending.extend(
                    m.content.iter().enumerate().filter_map(|(i, p)| {
                        Some((*seq, u32::try_from(i).ok()?, p.as_tool_call()?))
                    }),
                );
            }
            ChatRole::Tool => {
                let responses = m
                    .content
                    .iter()
                    .enumerate()
                    .filter_map(|(i, p)| p.as_tool_response().map(|r| (i, r)));
                for (part, r) in responses {
                    let call = pending
                        .iter()
                        .position(|(_, _, c)| c.call_id == r.call_id)
                        .map(|i| pending.remove(i));
                    let (name, args) = call.map_or(("?", &serde_json::Value::Null), |(_, _, c)| {
                        (c.fn_name.as_str(), &c.fn_arguments)
                    });
                    // 197 §5/§8: a `show`/`app`/`page_preview` card's source
                    // piece lives on its call row, which renders no entry of
                    // its own; the card carries it.
                    let sources: Vec<ContextPiece> = call
                        .and_then(|(s, at, _)| Some((entries.get(&s)?, at)))
                        .map(|(e, at)| {
                            e.sources
                                .iter()
                                .filter(|p| matches!(p.target, ContextTarget::Source { part, .. } if part == at))
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default();
                    // 23 §5: same `[image: …]` lines the live `ToolCallFinished` showed;
                    // a part named by full path is a file the tool produced.
                    let mut text = r.content.clone();
                    let mut files = Vec::new();
                    for b in &r.images {
                        text.push('\n');
                        crate::loop_::binary_tag(&mut text, b);
                        if let Some(p) =
                            b.name.as_deref().map(Path::new).filter(|p| p.is_absolute())
                        {
                            files.push(p.to_path_buf());
                        }
                    }
                    let is_error = text.starts_with("ERROR: ");
                    // Same row target for every sibling card; only this response's images.
                    let context = context.map(|c| ContextEntry {
                        attachments: c
                            .attachments
                            .iter()
                            .filter(|a| {
                                matches!(a.target, ContextTarget::Binary { part: p, .. } if p as usize == part)
                            })
                            .cloned()
                            .collect(),
                        sources,
                        ..c.clone()
                    });
                    out.push((
                        *seq,
                        HistoryEntry::Tool {
                            call_id: r.call_id.clone(),
                            name: name.to_string(),
                            args: args.clone(),
                            result: Some((text, is_error)),
                            files,
                            context,
                        },
                    ));
                }
            }
            ChatRole::System => {}
        }
    }
    out.extend(pending.into_iter().map(|(seq, _, c)| {
        (
            seq,
            HistoryEntry::Tool {
                call_id: c.call_id.clone(),
                name: c.fn_name.clone(),
                args: c.fn_arguments.clone(),
                result: None,
                files: Vec::new(),
                context: None,
            },
        )
    }));
    out
}

/// [`render_with`] without Advisory metadata (test fixtures).
#[cfg(test)]
pub(crate) fn render(
    messages: &[(i64, ChatMessage)],
    entries: &BTreeMap<i64, ContextEntry>,
    thinking: &BTreeMap<i64, u64>,
) -> Vec<(i64, HistoryEntry)> {
    render_with(
        messages,
        entries,
        thinking,
        &BTreeMap::new(),
        &BTreeMap::new(),
    )
}

/// The UI divider for one epoch: the head text without its
/// `<context_summary …>` wrapper (design doc 07 §8.4), carrying the head's
/// context membership (`ContextTarget::Head`, snap images as attachments).
fn compacted(e: &Epoch, context: Option<ContextEntry>) -> HistoryEntry {
    let text = text_of(&e.head.content);
    let style = crate::compact::style_of_head(&text);
    let summary = text
        .strip_prefix("<context_summary")
        .and_then(|s| s.split_once('>'))
        .and_then(|(_, s)| s.strip_suffix("</context_summary>"))
        .map_or(text.as_str(), str::trim)
        .to_owned();
    HistoryEntry::Compacted {
        epoch: e.n,
        summary,
        style,
        context,
    }
}

/// Key sources in precedence order (design doc 05 §2.2, 37 §0.7): the secrets
/// vault, then a `/login`, then the adapter's env var (left to genai).
#[derive(Clone)]
pub(crate) struct Auth {
    /// The vault (37 §3.7); `None` while sealed or when it failed to open —
    /// interior-mutable so a late unseal makes vault keys, OAuth grants and
    /// gateways live across every clone without a restart.
    vault: Arc<RwLock<Option<Arc<secrets::Vault>>>>,
    pub(crate) oauth: oauth::Store,
    /// Named OpenAI-compatible gateways; interior-mutable so `/provider add` is live.
    pub(crate) gateways: Arc<RwLock<HashMap<String, crate::providers::Gateway>>>,
    /// Account instances (`anthropic-work`) by name, with their login kind
    /// (`providers::accounts`); interior-mutable so `add_account` is live.
    pub(crate) instances: Arc<RwLock<HashMap<String, &'static oauth::Provider>>>,
    /// Shared by every inference client; never mutates the process's AWS environment.
    aws_profile: Arc<parking_lot::RwLock<Option<String>>>,
    /// `agent.openrouter` (85 §0.6), applied by the backend to OpenRouter requests.
    pub(crate) openrouter: Arc<crate::OpenRouterConfig>,
    /// Engine-wide master kill switch (`pause_all`) gate checked at the provider choke point.
    pub(crate) pause_all: Option<runtime::PauseAllGate>,
}

impl Auth {
    /// No vault, no logins, no gateways; `dir` holds the (empty) OAuth store.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn stub(dir: &Path) -> Self {
        Self {
            vault: Arc::new(RwLock::new(None)),
            oauth: oauth::Store::new(dir),
            gateways: Arc::new(RwLock::new(HashMap::new())),
            instances: Arc::default(),
            aws_profile: Arc::new(parking_lot::RwLock::new(None)),
            openrouter: Arc::default(),
            pause_all: None,
        }
    }

    /// Current open vault handle, if any.
    pub(crate) fn vault(&self) -> Option<Arc<secrets::Vault>> {
        self.vault.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Swap the vault handle (and OAuth grants) live across every clone of `Auth`.
    pub(crate) fn set_vault(&self, vault: Option<Arc<secrets::Vault>>) {
        *self.vault.write().unwrap_or_else(|e| e.into_inner()) = vault.clone();
        self.oauth
            .set_grants(vault.map(|v| v as Arc<dyn oauth::Grants>));
    }

    /// Attach a newly-unsealed vault: update `vault`, wire `oauth` grants and
    /// reload `gateways` from `providers.yaml` + vault keys.
    pub(crate) fn apply_vault(&self, data_dir: &Path, vault: Arc<secrets::Vault>) {
        let gateways = crate::providers::load(data_dir, Some(&vault));
        *self.gateways.write().unwrap_or_else(|e| e.into_inner()) = gateways;
        self.set_vault(Some(vault));
    }

    /// [`Auth::apply_vault`] plus migrating any legacy file-based OAuth grants
    /// into the vault.
    pub(crate) async fn apply_vault_and_migrate(
        &self,
        data_dir: &Path,
        vault: Arc<secrets::Vault>,
    ) {
        self.apply_vault(data_dir, vault);
        self.oauth.migrate_files().await;
    }

    fn aws_profile(&self) -> Option<String> {
        self.aws_profile.read().clone()
    }

    /// The current vault value for genai namespace `ns`, read live.
    pub(crate) fn key(&self, ns: &str) -> Option<String> {
        self.vault()?.get(ns, 0).map(|k| k.to_string())
    }

    /// 85 §0.1: the Zen key — vault `opencode`, else `OPENCODE_API_KEY`. Read by
    /// the backend's protocol target, never by genai's resolver.
    pub(crate) fn opencode_key(&self) -> Option<String> {
        self.key("opencode").or_else(|| env_key("OPENCODE_API_KEY"))
    }

    /// The OpenCode Go key — vault `opencode-go` (its Settings row), else the
    /// genai-namespace name `opencode_go` keys were stored under before, else
    /// `OPENCODE_GO_API_KEY`. Read by the backend's protocol target and limits.
    pub(crate) fn opencode_go_key(&self) -> Option<String> {
        self.key("opencode-go")
            .or_else(|| self.key("opencode_go"))
            .or_else(|| env_key("OPENCODE_GO_API_KEY"))
    }

    /// 85 §0.6: the OpenRouter key — vault `openrouter` (preferred) or genai's
    /// `open_router`, else `OPENROUTER_API_KEY` or `OPEN_ROUTER_API_KEY`.
    pub(crate) fn openrouter_key(&self) -> Option<String> {
        self.key("openrouter")
            .or_else(|| self.key("open_router"))
            .or_else(|| env_key("OPENROUTER_API_KEY"))
            .or_else(|| env_key("OPEN_ROUTER_API_KEY"))
    }

    /// The Gemini API key of the built-in `google` provider — vault `google`
    /// (its Settings row), else genai's `gemini` (stored before), else
    /// `GEMINI_API_KEY`, `GOOGLE_API_KEY` or `GOOGLE_GENERATIVE_AI_API_KEY`.
    pub(crate) fn google_key(&self) -> Option<String> {
        self.key("google")
            .or_else(|| self.key("gemini"))
            .or_else(|| env_key("GEMINI_API_KEY"))
            .or_else(|| env_key("GOOGLE_API_KEY"))
            .or_else(|| env_key("GOOGLE_GENERATIVE_AI_API_KEY"))
    }

    /// A login is in force for genai namespace `ns` (a login kind or an account
    /// instance's name): no key in the vault and tokens on disk.
    pub(crate) fn login(&self, ns: &str) -> bool {
        self.key(ns).is_none()
            && (oauth::provider(ns).is_some() || self.instance(ns).is_some())
            && self.oauth.load(ns).is_some()
    }

    /// The login kind of account instance `name` (`anthropic-work` → `oauth::ANTHROPIC`).
    pub(crate) fn instance(&self, name: &str) -> Option<&'static oauth::Provider> {
        self.instances.read().ok()?.get(name).copied()
    }

    /// Account instances of login kind `kind`, sorted.
    pub(crate) fn instances_of(&self, kind: &str) -> Vec<String> {
        let mut v: Vec<String> = self
            .instances
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, k)| k.ns == kind)
            .map(|(n, _)| n.clone())
            .collect();
        v.sort();
        v
    }

    /// A login of kind `kind` is in force for the kind itself or one of its account instances.
    pub(crate) fn any_login(&self, kind: &str) -> bool {
        self.login(kind) || self.instances_of(kind).iter().any(|n| self.login(n))
    }

    /// The login `name` names: a kind's own, or an account instance's (its grant `oauth/<name>`).
    pub(crate) fn login_provider(&self, name: &str) -> Result<oauth::Provider, String> {
        if let Some(p) = oauth::provider(name) {
            return Ok(p.clone());
        }
        if let Some(kind) = self.instance(name) {
            return Ok(oauth::instance(kind, name));
        }
        let all: Vec<&str> = oauth::PROVIDERS.iter().map(|p| &*p.ns).collect();
        Err(format!(
            "unknown provider `{name}`; providers: {} (or one of their accounts)",
            all.join(", ")
        ))
    }

    /// The custom provider (OpenAI-compatible gateway) for user-facing provider id `ns`.
    /// Its key is read from the vault on every call (162 D5); the copy taken at start
    /// or add is used only when the vault has none.
    pub(crate) fn gateway(&self, ns: &str) -> Option<crate::providers::Gateway> {
        let mut g = self.gateways.read().ok()?.get(ns).cloned()?;
        if let Some(key) = self.key(ns).filter(|k| !k.is_empty()) {
            g.key = key;
        }
        Some(g)
    }
}

/// A non-empty environment variable.
fn env_key(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// Internal `tell`: the secrets vault unsealed after boot; reload catalog & role models.
struct VaultUnsealed;

impl Message<VaultUnsealed> for Agents {
    type Reply = ();

    async fn handle(&mut self, _: VaultUnsealed, _: &mut Context<Self, ()>) {
        self.reload_catalog().await;
        self.backfill_role_models();
    }
}

/// Read `[voice]`'s polish model/effort/enabled settings identically on every platform.
fn voice_polish_config(rt: &Runtime) -> (Option<String>, Option<String>, bool) {
    #[cfg(not(target_os = "ios"))]
    {
        rt.section::<voice::VoiceConfig>("voice")
            .map_or((None, None, true), |v| {
                (v.polish_model, v.polish_effort, v.polish_enabled)
            })
    }
    #[cfg(target_os = "ios")]
    {
        fn default_true() -> bool {
            true
        }
        #[derive(serde::Deserialize)]
        struct VoicePolish {
            #[serde(default)]
            polish_model: Option<String>,
            #[serde(default)]
            polish_effort: Option<String>,
            #[serde(default = "default_true")]
            polish_enabled: bool,
        }
        rt.section::<VoicePolish>("voice")
            .map_or((None, None, true), |v| {
                (v.polish_model, v.polish_effort, v.polish_enabled)
            })
    }
}

/// Every configured role model resolved once against a catalog and auth predicate.
/// Shared by boot and late vault unseal so no role can drift between the two.
struct ResolvedRoleModels {
    title: Option<Resolved>,
    polish: Option<Resolved>,
    subagent: Option<Resolved>,
    vision: Option<Resolved>,
    vision_error: Option<String>,
    escalate: Option<Resolved>,
    approval: Option<Resolved>,
    knowledge_harvester: Option<Resolved>,
}

/// Resolve all configured role models using the exact boot rules.
fn resolve_role_models(
    catalog: &Catalog,
    configured: &dyn Fn(&str) -> bool,
    cfg: &AgentConfig,
    voice_polish_model: Option<&str>,
    log_failures: bool,
) -> ResolvedRoleModels {
    // Unresolvable → warn and fall back to the session model rather than fail every title.
    let title = cfg.title_model.as_deref().and_then(|id| {
        catalog
            .resolve(id, configured)
            .map_err(|e| {
                if log_failures {
                    tracing::warn!("agent.title_model: {e}");
                }
            })
            .ok()
    });
    // 153 §9.2: the polish slot lives under `voice.`, read the same way; unresolvable → warn, chain falls through.
    let polish = voice_polish_model.and_then(|id| {
        catalog
            .resolve(id, configured)
            .map_err(|e| {
                if log_failures {
                    tracing::warn!("voice.polish_model: {e}");
                }
            })
            .ok()
    });
    let subagent = cfg.subagents.model.as_deref().and_then(|id| {
        catalog
            .resolve(id, configured)
            .map_err(|e| {
                if log_failures {
                    tracing::warn!("agent.subagents.model: {e}");
                }
            })
            .ok()
    });
    // 52 §3.1: id/capability are validated like the setter does, but a valid
    // selection whose credentials went away stays selected and fails at use.
    // An invalid one disables only the fallback; the file is left alone and
    // the reason is kept for the API (`Agents::vision_error`).
    let (vision, vision_error) = match cfg.vision_model.as_deref() {
        None => (None, None),
        Some(id) => match vision_candidate(catalog, configured, id) {
            Ok(r) => (Some(r), None),
            Err(e) => {
                let e = format!("agent.vision_model: {e}; vision fallback is off");
                if log_failures {
                    tracing::error!("{e}");
                }
                (None, Some(e))
            }
        },
    };
    // 57 §0.9: same leniency as the title model it inherits from.
    let escalate = cfg.escalate_model.as_deref().and_then(|id| {
        escalate_candidate(catalog, configured, id)
            .map_err(|e| {
                if log_failures {
                    tracing::warn!("agent.escalate_model: {e}; tier 2 inherits the title model");
                }
            })
            .ok()
    });
    // 239: same leniency as escalate_model / title_model.
    let approval = cfg.approval_model.as_deref().and_then(|id| {
        escalate_candidate(catalog, configured, id)
            .map_err(|e| {
                if log_failures {
                    tracing::warn!(
                        "agent.approval_model: {e}; approval explainer inherits the title model"
                    );
                }
            })
            .ok()
    });
    // Same leniency as the title model: an unresolvable id harvests with the session's model.
    let knowledge_harvester = cfg.knowledge_harvester_model.as_deref().and_then(|id| {
        catalog
            .resolve(id, configured)
            .map_err(|e| {
                if log_failures {
                    tracing::warn!(
                        "agent.knowledge_harvester_model: {e}; harvests use the session's model"
                    );
                }
            })
            .ok()
    });
    ResolvedRoleModels {
        title,
        polish,
        subagent,
        vision,
        vision_error,
        escalate,
        approval,
        knowledge_harvester,
    }
}

/// Fill `slot` with `fresh` if currently `None`, or if it only fell through to a
/// bare pass-through (`provider: None, model: None`) for `configured_id` while
/// its provider was sealed and now resolves to a configured provider. Never
/// overwrites a role that already resolved. Returns `true` when `slot` changed.
fn backfill_role_slot(
    slot: &RwLock<Option<Resolved>>,
    configured_id: Option<&str>,
    fresh: Option<Resolved>,
) -> bool {
    let Some(fresh) = fresh else {
        return false;
    };
    let mut guard = slot.write().unwrap_or_else(|e| e.into_inner());
    let replace = match guard.as_ref() {
        None => true,
        Some(cur) => {
            cur.provider.is_none()
                && cur.model.is_none()
                && fresh.provider.is_some()
                && configured_id.is_some_and(|id| cur.id == id)
        }
    };
    if replace {
        *guard = Some(fresh);
        true
    } else {
        false
    }
}

impl Agents {
    /// Re-resolve every role model via [`resolve_role_models`] and backfill any
    /// slot that was `None` (or unresolved bare pass-through) while sealed.
    fn backfill_role_models(&mut self) {
        let (voice_polish_model, _, _) = voice_polish_config(&self.rt);
        let ResolvedRoleModels {
            title,
            polish,
            subagent,
            vision,
            vision_error: _,
            escalate,
            approval,
            knowledge_harvester,
        } = resolve_role_models(
            &self.catalog,
            &*self.configured,
            &self.cfg,
            voice_polish_model.as_deref(),
            false,
        );
        backfill_role_slot(&self.title_model, self.cfg.title_model.as_deref(), title);
        backfill_role_slot(&self.polish_model, voice_polish_model.as_deref(), polish);
        backfill_role_slot(
            &self.subagent_model,
            self.cfg.subagents.model.as_deref(),
            subagent,
        );
        if backfill_role_slot(&self.vision_model, self.cfg.vision_model.as_deref(), vision) {
            self.vision_error = None;
            crate::vision::fallback_changed();
        }
        backfill_role_slot(
            &self.escalate_model,
            self.cfg.escalate_model.as_deref(),
            escalate,
        );
        backfill_role_slot(
            &self.approval_model,
            self.cfg.approval_model.as_deref(),
            approval,
        );
        backfill_role_slot(
            &self.knowledge_harvester_model,
            self.cfg.knowledge_harvester_model.as_deref(),
            knowledge_harvester,
        );
    }
}

/// Park on `vault_rx` until the vault unseals (or `shutdown` fires), then swap
/// the vault, OAuth grants and gateways into `auth`, migrate any legacy file
/// grants, and tell `agents` to reload its catalog.
pub(crate) async fn watch_vault_unseal(
    mut vault_rx: tokio::sync::watch::Receiver<secrets::VaultState>,
    auth: Auth,
    data_dir: PathBuf,
    shutdown: tokio_util::sync::CancellationToken,
    agents: Option<ActorRef<Agents>>,
) {
    let vault = tokio::select! {
        () = shutdown.cancelled() => return,
        v = secrets::wait_unsealed(&mut vault_rx) => match v {
            Some(v) => v,
            None => return,
        },
    };
    auth.apply_vault_and_migrate(&data_dir, vault).await;
    if let Some(agents) = agents {
        let _ = agents.tell(VaultUnsealed).await;
    }
    tracing::info!("agent: vault unsealed; credentials loaded");
}

/// Rejects missing or non-regular files. There is no size cap: theuth keeps an
/// attachment as the user gave it, an image over a provider's limit is
/// downscaled when the request is built (`wire_images`), and audio or any
/// other file a provider refuses for its size comes back as the provider's
/// own error.
async fn check_files(files: &[PathBuf]) -> Result<(), String> {
    for f in files {
        let name = f.file_name().unwrap_or(f.as_os_str()).to_string_lossy();
        match tokio::fs::metadata(f).await {
            Ok(m) if m.is_file() => {}
            Ok(_) => return Err(format!("attachment {name}: not a regular file")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("attachment {name}: not found"));
            }
            Err(e) => return Err(format!("attachment {name}: {e}")),
        }
    }
    Ok(())
}

/// Common non-routing configuration for built-in and complete protocol targets.
fn client_builder() -> genai::ClientBuilder {
    Client::builder()
}

/// Complete provider targets need no resolvers. Reuse their connection pool and
/// return initialization errors rather than panicking on the request path.
pub(crate) fn protocol_client() -> Result<&'static Client, String> {
    static CLIENT: std::sync::LazyLock<Result<Client, String>> =
        std::sync::LazyLock::new(|| client_builder().build().map_err(|e| e.to_string()));
    CLIENT.as_ref().map_err(Clone::clone)
}

/// genai client whose keys come from the secrets vault (read per request, so
/// a new key is live), falling back to each adapter's env var. A login in
/// force (design doc 05 §2.3) rewrites the target instead: OpenAI → the
/// ChatGPT Codex backend; Anthropic → the same Messages API with the Claude
/// Code bearer and betas.
pub(crate) fn client(auth: Auth) -> anyhow::Result<Client> {
    let keys = auth.clone();
    Ok(client_builder()
        .with_auth_resolver_fn(move |m: ModelIden| {
            // SigV4's AuthData is a profile, not a vault key. Resolve it per request below.
            if m.adapter_kind == AdapterKind::BedrockSigv4 {
                return Ok(Some(AuthData::None));
            }
            // 85 §0.6: OpenRouter accepts the `openrouter` name and env too.
            if m.adapter_kind == AdapterKind::OpenRouter {
                return Ok(keys.openrouter_key().map(AuthData::Key));
            }
            // The `google` row's key, or the older `gemini` one.
            if m.adapter_kind == AdapterKind::Gemini {
                return Ok(keys.google_key().map(AuthData::Key));
            }
            // No vault key: `None` hands genai the adapter's own default
            // (its env var, or anonymous for local servers such as omlx and
            // ollama). Forcing `from_env` here made a keyless local model
            // fail before any request left the process.
            Ok(keys.key(m.adapter_kind.as_lower_str()).map(AuthData::Key))
        })
        // Login rewrites apply only to genai-resolved built-in ids.
        // Theuth-built protocol targets never pass through this resolver.
        .with_service_target_resolver(ServiceTargetResolver::from_resolver_async_fn(
            move |mut target: ServiceTarget| -> Pin<
                Box<dyn Future<Output = genai::resolver::Result<ServiceTarget>> + Send>,
            > {
                let auth = auth.clone();
                Box::pin(async move {
                    match target.model.adapter_kind {
                        AdapterKind::BedrockSigv4 => {
                            target.auth = match auth.aws_profile() {
                                Some(profile) => AuthData::Key(profile),
                                None => match auth.key("bedrock_api").or_else(|| {
                                    ["BEDROCK_API_KEY", "AWS_BEARER_TOKEN_BEDROCK"]
                                        .into_iter()
                                        .find_map(|name| {
                                            std::env::var(name).ok().filter(|v| !v.is_empty())
                                        })
                                }) {
                                    Some(key) => {
                                        target.model.adapter_kind = AdapterKind::BedrockApi;
                                        AuthData::Key(key)
                                    }
                                    None => AuthData::None,
                                },
                            };
                        }
                        AdapterKind::OpenAI | AdapterKind::OpenAIResp if auth.login("openai") => {
                            login_target(&mut target, "openai", &oauth::OPENAI, &auth).await?;
                        }
                        AdapterKind::Anthropic if auth.login("anthropic") => {
                            login_target(&mut target, "anthropic", &oauth::ANTHROPIC, &auth)
                                .await?;
                        }
                        AdapterKind::Xai if auth.login("xai") => {
                            login_target(&mut target, "xai", &oauth::XAI, &auth).await?;
                        }
                        _ => {}
                    }
                    Ok(target)
                })
            },
        ))
        .build()?)
}

/// Rewrite `target` to the kind's own login ([`crate::backend::oauth_target`]).
async fn login_target(
    target: &mut ServiceTarget,
    family: &str,
    p: &oauth::Provider,
    auth: &Auth,
) -> genai::resolver::Result<()> {
    let t = crate::backend::oauth_target(family, p, &auth.oauth)
        .await
        .map_err(genai::resolver::Error::Custom)?;
    target.model.adapter_kind = t.kind;
    target.endpoint = t.endpoint;
    target.auth = t.auth;
    Ok(())
}

/// The merged catalog with every local custom provider marked (177 E7:
/// assumed windows, no cloud siblings), and an alias block per account instance.
fn load_catalog(data_dir: &Path, auth: &Auth) -> Catalog {
    let gateways = auth.gateways.read().unwrap_or_else(|e| e.into_inner());
    let accounts: Vec<(String, String)> = auth
        .instances
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(n, k)| (n.clone(), k.ns.to_string()))
        .collect();
    Catalog::load_accounts(
        data_dir,
        &|p| gateways.get(p).is_some_and(|g| g.on_this_machine()),
        &accounts,
    )
}

/// The auth-resolver rule as a predicate over genai namespaces: a key in
/// the vault, a login on disk, the adapter's default env var set, or an
/// adapter needing no key (`ollama`). `cursor` is not a genai adapter: only
/// a login configures it. Bedrock has no key env, so SigV4 counts as
/// configured only when [`bedrock_configured`] finds credentials to use.
/// `opencode` (Zen), `opencode_go` (Go), `open_router` and `gemini` (`google`)
/// are keyed by name or env (85 §2).
pub(crate) fn configured(auth: Auth) -> Arc<dyn Fn(&str) -> bool + Send + Sync> {
    Arc::new(move |ns: &str| {
        match ns {
            "bedrock_sigv4" => return bedrock_configured(&auth),
            "opencode" => return auth.opencode_key().is_some(),
            "opencode_go" => return auth.opencode_go_key().is_some(),
            "open_router" => return auth.openrouter_key().is_some(),
            // A custom provider named `gemini` still counts below.
            "gemini" if auth.google_key().is_some() => return true,
            _ => {}
        }
        auth.key(ns).is_some()
            || auth.gateway(ns).is_some()
            || auth.login(ns)
            || AdapterKind::from_lower_str(ns).is_some_and(|k| {
                k.default_key_env_name()
                    .is_none_or(|env| std::env::var_os(env).is_some_and(|v| !v.is_empty()))
            })
    })
}

/// What the Bedrock resolver ([`start`]'s `auth_resolver_fn`) can actually use:
/// a bearer token (vault `bedrock_api`, `BEDROCK_API_KEY`, `AWS_BEARER_TOKEN_BEDROCK`),
/// the `/aws` profile, static or role credentials in the environment, or the
/// SDK's ambient profile present in its files. Never resolves credentials (02 §2.2).
// ponytail: IMDS/ECS metadata without env hints is not detected; add a cached async probe if EC2 users ask.
fn bedrock_configured(auth: &Auth) -> bool {
    let env = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    let ambient = {
        #[cfg(not(target_os = "ios"))]
        {
            crate::aws::ambient_profile_exists()
        }
        #[cfg(target_os = "ios")]
        {
            false
        }
    };
    auth.key("bedrock_api").is_some()
        || env("BEDROCK_API_KEY")
        || env("AWS_BEARER_TOKEN_BEDROCK")
        || auth.aws_profile().is_some()
        || (env("AWS_ACCESS_KEY_ID") && env("AWS_SECRET_ACCESS_KEY"))
        || env("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI")
        || env("AWS_CONTAINER_CREDENTIALS_FULL_URI")
        || env("AWS_WEB_IDENTITY_TOKEN_FILE")
        || ambient
}

/// The vision fallback's id/capability rule (52 §3.1), shared by
/// [`SetVisionModel`] and [`start`]: `id` must resolve (an ambiguous bare id
/// is the catalog's error) to an **exact** merged catalog entry — no fuzzy
/// sibling, no pass-through — that receives images through its backend
/// ([`crate::backend::supports_images`]: Cursor and text-only entries fail).
/// Whether the provider is configured is the setter's extra check: a saved
/// selection whose credentials disappeared stays selected and fails at use.
fn vision_candidate(
    catalog: &Catalog,
    configured: &dyn Fn(&str) -> bool,
    id: &str,
) -> Result<Resolved, String> {
    let resolved = catalog.resolve(id, configured)?;
    if catalog.get(&resolved.id).is_none() {
        return Err(format!(
            "`{id}` is not an exact catalog entry; a vision fallback must name one as `provider/model` (add it to models.json first)"
        ));
    }
    if !crate::backend::supports_images(&resolved) {
        return Err(format!("`{}` cannot receive images", resolved.id));
    }
    Ok(resolved)
}

/// 57 §0.9: the escalation model must be a catalog entry (text is enough —
/// it answers a rendered question); a unique bare id canonicalises, an unknown
/// or ambiguous one is refused so a typo never becomes a pass-through model.
fn escalate_candidate(
    catalog: &Catalog,
    configured: &dyn Fn(&str) -> bool,
    id: &str,
) -> Result<Resolved, String> {
    let resolved = catalog.resolve(id, configured)?;
    if catalog.get(&resolved.id).is_none() {
        return Err(format!(
            "`{id}` is not a catalog entry; name one as `provider/model` (or add it to models.json first)"
        ));
    }
    Ok(resolved)
}

/// The `agent:` section: absent = defaults; present but malformed (a
/// wrongly typed `vision_model`, say) is an error, not a silent reset of
/// every `agent.*` value to its default (52 §3.1).
fn agent_config(rt: &Runtime) -> anyhow::Result<AgentConfig> {
    if rt.config.contains("agent") {
        rt.section("agent")
            .map_err(|e| e.context("[agent] config section"))
    } else {
        Ok(AgentConfig::default())
    }
}

/// 136 §2.1: knowledge's "may this session consolidate" answerer, backed by
/// `sessions` ([`Store::may_consolidate`]).
struct StoreConsolidator(Store);

#[async_trait::async_trait]
impl knowledge::Consolidator for StoreConsolidator {
    async fn may_consolidate(&self, session: SessionId) -> bool {
        self.0.may_consolidate(session).await.unwrap_or(false)
    }
}

/// Open the store, spawn and register the supervisor.
pub async fn start(rt: &Runtime) -> anyhow::Result<()> {
    let mut cfg = agent_config(rt)?;
    // Design doc 30 §12: its own top-level section, carried on `cfg` so the loop sees it.
    if rt.config.contains("surface") {
        cfg.surface = rt.section("surface")?;
    }
    // 109 §10.1: its own top-level section, carried on `cfg` like `surface`.
    if rt.config.contains("durability") {
        cfg.durability = rt.section("durability")?;
    }
    // 125 §6.5: the top-level `advisor:` section (the `surface:` pattern).
    if rt.config.contains("advisor") {
        cfg.advisor = rt.section("advisor")?;
    }
    // 176 A1: the top-level `acp:` section (the `surface:` pattern).
    if rt.config.contains("acp") {
        cfg.acp = rt.section("acp")?;
    }
    // 212 §15: `knowledge.peek`, carried on `cfg` so each session snapshots it.
    cfg.knowledge_peek = rt
        .section::<knowledge::KnowledgeConfig>("knowledge")
        .map_or(true, |k| k.peek);
    let cfg = Arc::new(cfg);
    // 68 §2: `sessions.owner` is this engine's mesh id. The mesh plugin
    // starts after us, so read (or create) the identity file directly.
    let engine = match mesh::identity::Identity::load_or_create(&rt.data_dir.join(mesh::DIR)) {
        Ok(i) => Some(i.id()),
        Err(e) => {
            tracing::warn!("mesh identity unavailable; sessions stay owned by '': {e:#}");
            None
        }
    };
    let store = Store::open(&rt.data_dir.join("sessions.sqlite"), engine).await?;
    // 51 §6.4: calls a previous process left open can never settle.
    match store.unresolve_open_calls().await {
        Ok(n) if n > 0 => tracing::info!("accounting: {n} open call(s) marked unresolved"),
        Ok(_) => {}
        Err(e) => tracing::error!("accounting restart: {e:#}"),
    }
    // 68 decision 8: `projects`/`cost_owners` ride the record replica, which
    // starts after us.
    {
        let rt2 = rt.clone();
        let store = store.clone();
        tokio::spawn(async move {
            if rt2
                .lookup_when::<replica::Replica>(replica::REPLICA_ACTOR)
                .await
                .is_none()
            {
                return;
            }
            match store.replicate_records().await {
                Ok((n, handle)) => {
                    tracing::info!(
                        "accounting: projects/cost_owners replicated ({n} row(s) announced)"
                    );
                    crate::projects::watch(rt2.clone(), &handle);
                    crate::rpc_suffixes::watch(rt2, handle);
                }
                Err(e) => tracing::info!("accounting: replication unavailable ({e}); local only"),
            }
        });
    }
    // 136 §2.1: knowledge's consolidation gate — "is this session an unattended
    // root (the dreaming routine) or the owner's own root (no parent, no desk)?"
    // answered from `sessions`. Knowledge starts before us; wait for its actor.
    {
        let rt2 = rt.clone();
        let store = store.clone();
        tokio::spawn(async move {
            if let Some(k) = rt2
                .lookup_when::<knowledge::KnowledgeActor>(knowledge::KNOWLEDGE_ACTOR)
                .await
            {
                let _ = k
                    .ask(knowledge::RegisterConsolidator(Arc::new(
                        StoreConsolidator(store),
                    )))
                    .await;
            }
        });
    }
    // 51 §4.5: scratch dirs of dead processes, proven free by their lock.
    tokio::task::spawn_blocking(|| {
        let swept = crate::private::sweep_stale();
        if swept > 0 {
            tracing::info!("private: {swept} stale scratch dir(s) removed");
        }
    });
    // Plugins start in order and `secrets` precedes `agent`, so the seal gate
    // is installed by now (open or sealed) or the vault permanently failed.
    let mut vault_rx = secrets::watch_now().await;
    let (vault, waiting_unseal) = match vault_rx.borrow_and_update().clone() {
        secrets::VaultState::Unsealed(v) => (Some(v), false),
        secrets::VaultState::Sealed => {
            tracing::info!("agent: vault sealed; waiting for unseal");
            (None, true)
        }
        secrets::VaultState::Unavailable => {
            tracing::error!(
                "secrets vault unavailable; provider keys come from the environment and /login only"
            );
            (None, false)
        }
    };
    let gateways = crate::providers::load(&rt.data_dir, vault.as_deref());
    let auth = Auth {
        oauth: oauth::Store::new(&rt.data_dir)
            .with_grants(vault.clone().map(|v| v as Arc<dyn oauth::Grants>)),
        vault: Arc::new(RwLock::new(vault)),
        gateways: Arc::new(RwLock::new(gateways)),
        instances: Arc::new(RwLock::new(crate::providers::accounts(&rt.data_dir))),
        aws_profile: Arc::new(parking_lot::RwLock::new(cfg.aws_profile.clone())),
        openrouter: Arc::new(cfg.openrouter.clone()),
        pause_all: Some(rt.pause_all_gate()),
    };
    auth.oauth.migrate_files().await;
    {
        let instances = auth.instances.clone();
        let shutdown = rt.shutdown.clone();
        auth.oauth.spawn_refresher(
            move || {
                let mut list: Vec<oauth::Provider> = oauth::PROVIDERS.to_vec();
                let map = instances.read().unwrap_or_else(|e| e.into_inner());
                list.extend(map.iter().map(|(ns, kind)| oauth::instance(kind, ns)));
                list
            },
            async move { shutdown.cancelled().await },
        );
    }
    crate::limits::LimitsHub::global().start(rt, auth.clone()); // 160:LIM pollers
    crate::claude_code::start(&rt.data_dir, auth.clone(), rt.shutdown.clone());
    // A harness-wide ceiling on Python workers (08 §9), decoupled from the
    // per-tree child caps (01 §2.6); lazy, so idle trees cost nothing.
    // On iOS (or with `--features inproc-monty`), workers run on dedicated
    // 6 MiB OS threads inside this process (no `current_exe()` subprocess).
    #[cfg(any(target_os = "ios", feature = "inproc-monty"))]
    let pool = Some(repl::open_inproc_pool(if cfg!(target_os = "ios") {
        2
    } else {
        repl::REPL_POOL_MAX
    }));
    #[cfg(not(any(target_os = "ios", feature = "inproc-monty")))]
    let pool = match std::env::current_exe() {
        Ok(exe) => repl::open_pool(&exe, repl::REPL_POOL_MAX).await,
        Err(e) => {
            tracing::warn!("cannot locate own executable ({e}); python runtime disabled");
            None
        }
    };
    {
        let spill_dir = rt.data_dir.join("spill");
        tokio::task::spawn_blocking(move || {
            spill::sweep(&spill_dir, Duration::from_secs(7 * 24 * 3600));
        });
    }
    let catalog = Arc::new(load_catalog(&rt.data_dir, &auth));
    let configured = configured(auth.clone());
    let (voice_polish_model, voice_polish_effort, voice_polish_enabled) = voice_polish_config(rt);
    let ResolvedRoleModels {
        title: title_model,
        polish: polish_model,
        subagent: subagent_model,
        vision: vision_model,
        vision_error,
        escalate: escalate_model,
        approval: approval_model,
        knowledge_harvester: knowledge_harvester_model,
    } = resolve_role_models(
        &catalog,
        &*configured,
        &cfg,
        voice_polish_model.as_deref(),
        true,
    );
    // 194: the side-call roles' own efforts; one its model does not take is dropped at call time.
    let role_efforts = crate::loop_::RoleEfforts {
        title: cfg.title_effort.clone(),
        vision: cfg.vision_effort.clone(),
        escalate: cfg.escalate_effort.clone(),
        approval: cfg.approval_effort.clone(),
        polish: voice_polish_effort,
        knowledge_harvester: cfg.knowledge_harvester_effort.clone(),
    };
    let nodes = Nodes::default();
    // 50 §2.1: the switch and where it came from; every persisted root and
    // parent link root-first, so the registry's synchronous view never sees
    // a dangling ancestor; then restart accounting (§7: nothing re-runs).
    let source = if std::env::var_os("THEUTH_AGENT__COMMUNICATION").is_some() {
        "env"
    } else if rt.config.contains("agent.communication") {
        "config"
    } else {
        "default"
    };
    // 183 §6.1 (D3, D6): absent → on once this engine has a paired machine (source `mesh`),
    // re-evaluated on mesh events ([`Agents::mesh_default`]); an explicit value wins.
    let mut has_peers = None;
    let (enabled, source) = match cfg.communication {
        Some(on) => (on, source),
        None => {
            let paired = match mesh::paired_count() {
                Some(n) => n > 0,
                None => mesh::has_stored_peers(&rt.data_dir).await,
            };
            has_peers = Some(paired);
            (paired, if paired { "mesh" } else { source })
        }
    };
    let communication = SharedPolicy::new(Policy::new(enabled, source));
    load_topology(&store, &communication).await;
    // 179 D8: paused agents' trees are held from the start — before the
    // reminders re-arm and spared results go — and what was sent to them
    // stays `accepted` for the un-pause (the restart accounting spares it).
    let boot_paused = pause::boot_accounting_with_peers(&store, &rt.data_dir, has_peers).await;
    // 199: this engine's file service, after the restart accounting (its first pass fails
    // the files of the exchanges that failed there); it registers the offers the a2a file
    // route serves through.
    #[cfg(unix)]
    crate::communication::files::service::FileService::new(
        store.clone(),
        rt.data_dir.clone(),
        Some(rt.clone()),
        Arc::new(crate::communication::files::notices::FrontDoor),
    )
    .start(rt.shutdown.clone());
    // 125 §4.14: the Advisors actor loads every link before `resume_scan`
    // (which the activity registration triggers later).
    let advisor_store = store.clone();
    let redact_auth = auth.clone();
    let redact: Arc<dyn Fn(&str) -> String + Send + Sync> = Arc::new(move |text: &str| {
        redact_auth
            .vault()
            .as_deref()
            .map_or_else(|| text.to_owned(), |v| v.redact(text).into_owned())
    });
    // 139 D15 (§5.3): finished-turn journal retention runs where the rows
    // are owned — hourly, `Scope::Here`; the deletes replicate as log rows.
    // ponytail: no config key for the interval (sessionsync's orphan sweep shape).
    {
        let store = store.clone();
        let keep_days = cfg.durability.journal_keep_days;
        let shutdown = rt.shutdown.clone();
        tokio::spawn(async move {
            let mut wait = Duration::from_secs(45);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(wait) => {}
                }
                match store.journal_prune(store::Scope::Here, keep_days).await {
                    Ok(n) if n > 0 => {
                        tracing::info!(
                            "109: pruned {n} finished turn(s) older than {keep_days} days"
                        )
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!("109: journal prune: {e:#}"),
                }
                wait = Duration::from_secs(3600);
            }
        });
    }
    // Periodic SQLite WAL checkpoint, incremental vacuum, and PRAGMA optimize.
    {
        let store = store.clone();
        let shutdown = rt.shutdown.clone();
        tokio::spawn(async move {
            let mut wait = Duration::from_secs(120);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(wait) => {}
                }
                if let Err(e) = store.maintenance_tick().await {
                    tracing::warn!("store maintenance tick: {e:#}");
                }
                wait = Duration::from_secs(600);
            }
        });
    }
    let client = client(auth.clone())?;
    // 137G R1-1: the bytes/token the preflight learned before this restart.
    crate::tokens::init(&rt.data_dir);
    // 137: one endless service per engine; its pumps restart from the rows
    // once the actor is up (`resume_all` below).
    let endless = Endless::new(
        store.clone(),
        rt.clone(),
        client.clone(),
        auth.clone(),
        catalog.clone(),
        cfg.endless.clone(),
        // R1-D3: the compactor chain's middle link (`agent.endless.model` → title model → session).
        cfg.title_model.clone(),
    );
    // 235: derived local log index over durable `sessions.sqlite` (never private stores).
    // Always open one `LogIndex` at startup (even when `cfg.log.index` is false — it
    // stays `Off` without creating `log.sqlite`) and attach its single sink once so
    // live toggles via `SetLogSettings` never spawn a second writer or orphan the sink.
    let log_index = match LogIndex::open(
        rt.data_dir.join("log.sqlite"),
        rt.data_dir.join("sessions.sqlite"),
        cfg.log.clone(),
    )
    .await
    {
        Ok(idx) => {
            store.set_log_sink(idx.sink());
            idx
        }
        Err(e) => {
            tracing::error!("log index open failed; running disabled: {e:#}");
            LogIndex::disabled()
        }
    };
    // 160: the cost cube builds in the background; RPCs answer from memory
    // through `CostService::engine()`, never through this mailbox.
    let costs = CostService::new(
        store.clone(),
        catalog.clone(),
        platform::process::hostname().to_owned(),
    );
    {
        let rt2 = rt.clone();
        costs.spawn(rt.shutdown.clone(), move |ev| {
            let rt = rt2.clone();
            async move { rt.publish(ev).await }
        });
        costs.install();
    }
    let cell_jobs = Arc::new(CellJobs::default());
    #[cfg(not(target_os = "ios"))]
    let idle_stop = Duration::from_secs(cfg.acp.idle_stop_secs);
    let remote_parent: HashMap<SessionId, RemoteParent> = store
        .remote_parents()
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("load remote_parents: {e:#}");
            Vec::new()
        })
        .into_iter()
        .map(|(id, session, engine)| (id, RemoteParent { session, engine }))
        .collect();
    register_session_project_resolver(store.clone());
    let watcher_auth = auth.clone();
    let agents = Agents::spawn_with_mailbox(
        Agents {
            rt: rt.clone(),
            logins: oauth::Logins::default(),
            cursor_models: HashMap::new(),
            cfg: cfg.clone(),
            default_model: cfg.model.clone(),
            default_effort: cfg.effort.clone(),
            favorite_models: cfg.favorite_models.clone(),
            compact_style: Arc::new(RwLock::new(cfg.compact_style)),
            epochs_settings: Arc::new(parking_lot::RwLock::new(EpochsSettings::from_config(&cfg))),
            title_model: Arc::new(RwLock::new(title_model)),
            polish_model: Arc::new(RwLock::new(polish_model)),
            // 204: `voice.polish_enabled`, default on; unreadable section → on.
            polish_enabled: voice_polish_enabled,
            subagent_model: Arc::new(RwLock::new(subagent_model)),
            subagent_effort: Arc::new(RwLock::new(cfg.subagents.effort.clone())),
            desk_models: HashMap::new(),
            desk_efforts: HashMap::new(),
            desk_suggestions: HashMap::new(),
            desk_fallbacks: HashMap::new(),
            vision_model: Arc::new(RwLock::new(vision_model)),
            escalate_model: Arc::new(RwLock::new(escalate_model)),
            approval_model: Arc::new(RwLock::new(approval_model)),
            knowledge_harvester_model: Arc::new(RwLock::new(knowledge_harvester_model)),
            role_efforts: Arc::new(parking_lot::RwLock::new(role_efforts)),
            vision_error,
            catalog,
            pool,
            configured,
            store,
            costs,
            client,
            auth,
            endless: endless.clone(),
            log_index,
            sessions: HashMap::new(),
            attached_terminals: HashMap::new(),
            running: HashSet::new(),
            running_turn_seq: HashMap::new(),
            #[cfg(not(target_os = "ios"))]
            boot: None,
            last_boot: None,
            draining_sessions: HashMap::new(),
            pending_takeovers: HashMap::new(),
            paused: boot_paused
                .iter()
                .map(|(_, desk)| (*desk, Vec::new()))
                .collect(),
            pausing: HashMap::new(),
            acp_cut: HashSet::new(),
            pause_all_applied: rt.pause_all_state(),
            pause_all_queued: pause_all::load_queued(&rt.data_dir),
            pause_all_held: Vec::new(),
            pause_all_held_persisted: pause_all::load_held(&rt.data_dir),
            pause_all_resume_trees: pause_all::load_resume_trees(&rt.data_dir),
            pause_all_boot_pending: rt.is_paused_all(),
            clock: crate::clock::system_clock(),
            limits: crate::limits::LimitsHub::global().clone(),
            usage_parks: HashMap::new(),
            self_ref: None,
            #[cfg(test)]
            pause_all_abort_before_deliver: false,
            #[cfg(test)]
            pause_all_abort_after_first_queued: false,
            communication: communication.clone(),
            network: network::NetworkState::default(),
            waits: HashMap::new(),
            bound: HashMap::new(),
            turn_text: HashMap::new(),
            delivered: HashMap::new(),
            enqueued: HashSet::new(),
            forwarding: HashMap::new(),
            pools: HashMap::new(),
            child_turns: HashMap::new(),
            queued: HashMap::new(),
            undelivered: HashMap::new(),
            timed_out: HashSet::new(),
            stopped_by_parent: HashSet::new(),
            display_activity: view::DisplayActivityTracker::default(),
            child_delivery: HashMap::new(),
            suppressed_idle_flush_after: SUPPRESSED_IDLE_FLUSH_AFTER,
            arms: 0,
            child_errors: HashMap::new(),
            caps: HashMap::new(),
            requested_models: HashMap::new(),
            remote_parent,
            owned_children: HashMap::new(),
            last_stop: HashMap::new(),
            last_input: HashMap::new(),
            seen: HashMap::new(),
            talk: HashMap::new(),
            cell_jobs: cell_jobs.clone(),
            approvals: HashMap::new(),
            pending_approval_reqs: HashMap::new(),
            last_user_messages: HashMap::new(),
            explain_tracker: Arc::new(tokio::sync::Mutex::new(
                crate::approval_explain::ExplainTracker::default(),
            )),
            parked: HashMap::new(),
            parking: HashMap::new(),
            search: Arc::default(),
            nodes: nodes.clone(),
            ledger: Ledger::default(),
            private: HashMap::new(),
            private_member: HashMap::new(),
            closing: HashSet::new(),
            generation: 0,
            durable_resources: SessionResources::durable_arc(&rt.data_dir),
            private_grace: PRIVATE_GRACE,
            transport: None,
            inbound_chain: None,
            identity: None,
            limit_gate: Arc::default(),
            contacts_ready: crate::communication::network::CONTACTS_READY.clone(),
            advisors: HashSet::new(),
            advisor_cfg: cfg.advisor.clone(),
            activity: crate::activity::Monitor::default(),
        },
        runtime::subscriber_mailbox(),
    );
    agents.register(AGENT_ACTOR)?;
    if waiting_unseal {
        tokio::spawn(watch_vault_unseal(
            vault_rx,
            watcher_auth,
            rt.data_dir.clone(),
            rt.shutdown.clone(),
            Some(agents.clone()),
        ));
    }
    notice_authority(rt, &agents);
    // `agent.auto_archive`: inactive chats are archived, looked for shortly after
    // startup and then hourly; the switch is read per sweep, so Settings applies live.
    {
        let agents = agents.clone();
        let shutdown = rt.shutdown.clone();
        tokio::spawn(async move {
            let mut wait = auto_archive::FIRST_SWEEP;
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(wait) => {}
                }
                if agents.tell(crate::AutoArchiveSweep).await.is_err() {
                    return;
                }
                wait = auto_archive::SWEEP_EVERY;
            }
        });
    }
    // 176 A1: idle ACP children are parked, checked once a minute.
    #[cfg(not(target_os = "ios"))]
    if !idle_stop.is_zero() {
        let agents = agents.clone();
        let shutdown = rt.shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(PARK_EVERY) => {}
                }
                if agents.tell(ParkIdle(idle_stop)).await.is_err() {
                    return;
                }
            }
        });
    }
    // 137 §8.7: pumps for every endless session with unbuilt nodes — spawned
    // off the boot critical path so startup doesn't wait for session hydration.
    {
        let endless = endless.clone();
        let shutdown = rt.shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = shutdown.cancelled() => (),
                res = endless.resume_all() => match res {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(pumps = n, "endless: resumed"),
                    Err(e) => tracing::warn!("endless resume_all: {e:#}"),
                }
            }
        });
    }
    crate::advisor::Advisors::start_async(
        advisor_store,
        rt.clone(),
        cfg.advisor.clone(),
        cfg.compact_at,
        redact,
    )
    .await?;
    UserChannels::spawn(UserChannels::default()).register(USER_ACTOR)?;
    rt.subscribe::<Agents, AgentEvent>(&agents).await;
    // 183 §6.1: the absent-`agent.communication` default follows the paired set.
    rt.subscribe::<Agents, mesh::MeshEvent>(&agents).await;
    let watch = CellJobWatch::spawn_with_mailbox(
        CellJobWatch {
            cell_jobs,
            agents: agents.downgrade(),
        },
        runtime::subscriber_mailbox(),
    );
    rt.subscribe::<CellJobWatch, JobEvent>(&watch).await;
    // Finished jobs reach the model through `Settle::FinishedWithResult`
    // (47 §4.1), never a second time through the public `JobEvent`.
    rt.subscribe::<Agents, ApprovalRequested>(&agents).await;
    rt.subscribe::<Agents, ApprovalResolved>(&agents).await;
    // Reminder rows mirror the jobs actor (14 as-built): set → insert, cancel → delete.
    rt.subscribe::<Agents, ReminderEvent>(&agents).await;

    // First use of the registry (00 §4, 12 §2).
    let data_dir = rt.data_dir.clone();
    let rt = rt.clone();
    tokio::spawn(async move {
        let Some(reg) = rt.lookup_when::<ToolRegistry>(REGISTRY_ACTOR).await else {
            return;
        };
        // Availability source before any gated tool exists (50 §2.2): until
        // this lands the registry disables them fail-closed.
        if let Err(e) = reg
            .ask(InstallCommunicationAccess(Arc::new(communication)))
            .await
        {
            tracing::error!("communication access not installed; peer tools stay off: {e}");
        }
        // 47 §4.2 rule 7: coverage first. The registry's ack means every
        // invocation/job from here on is admitted through `Admit`, and any
        // already running was admitted before the reply (its barrier asks back
        // into `Agents`, which is why this runs off the mailbox). Only the
        // ack certifies; an unreachable registry leaves nudges off for good.
        match reg
            .ask(RegisterActivity(ActivitySink::new(agents.clone())))
            .await
        {
            Ok(()) => {
                // 109: journal seam — installed before anything can be resumed.
                let local_store_engine = if let Ok(store) = agents.ask(DurableStore).await {
                    let eng = store.engine().to_owned();
                    let store_arc = Arc::new(store.clone());
                    let _ = reg
                        .ask(tools::InstallJournal(Arc::new(
                            crate::durability::journal::StoreJournal(Arc::clone(&store_arc)),
                        )))
                        .await;
                    // 234: wire MeshTerminalFetcher (`ALPN_RPC`), register `terminal_read`,
                    // and start startup `Running -> Lost` recovery + periodic retention GC.
                    let fetcher = Arc::new(
                        crate::terminal_mesh::MeshTerminalFetcher::new(rt.data_dir.clone())
                            .with_lookup(store_arc),
                    );
                    crate::rpc_terminals::install_remote_fetcher(Arc::clone(&fetcher)
                        as Arc<dyn crate::rpc_terminals::TerminalRemoteFetcher>);
                    let term_backend = crate::rpc_terminals::backend_for(store);
                    let _ = reg
                        .ask(RegisterTool(Arc::new(
                            crate::terminal_read::TerminalReadTool::new(
                                rt.data_dir.clone(),
                                Arc::clone(&term_backend),
                                fetcher,
                            ),
                        )))
                        .await;
                    crate::rpc_terminals::start_gc_task(rt.clone(), term_backend);
                    Some(eng)
                } else {
                    None
                };
                if let Some(jobs) = rt.lookup_when::<tools::Jobs>(tools::JOBS_ACTOR).await
                    && let Err(e) = jobs
                        .ask(tools::InstallTerminalMesh(
                            crate::shells::AgentTerminalMesh::production(local_store_engine),
                        ))
                        .await
                {
                    tracing::warn!("terminal mesh bridge not installed: {e}");
                }
                let _ = agents.tell(ActivityRegistered).await;
            }
            // A handler `Err` (no `Jobs` actor / install failed: jobs not
            // covered) is lifted into `SendError::HandlerError`; with no
            // registry reply at all it is another `SendError`. Neither certifies.
            Err(e) => {
                tracing::error!("activity coverage incomplete; todo continuation stays off: {e}")
            }
        }
        let _ = reg
            .ask(RegisterPrompt {
                plugin: "agent",
                text: format!(
                    "This harness is `theuth`; its state is under {d}: config.yaml (every plugin's section: \
                     `agent.model` = default `provider/model`, `tools.policy`, `rpc`, `web`, `knowledge`, `surface`, `signal`, `secrets`), \
                     secrets.vault (encrypted; provider keys and every other secret — `secret_list()` shows the names, never values), \
                     prompt.md (standing instructions, read every call), \
                     skills/ (markdown skills; this index), knowledge/, sessions.sqlite, logs/theuth.log.<date>. \
                     Load the `harness` skill before editing any of them; it has the full layout and every key. \
                     config.yaml is read once at startup (mcp/, skills/, prompt.md and the vault are live); \
                     the user switches the running model with /model.",
                    d = data_dir.display()
                ),
            })
            .await;
        let _ = reg
            .ask(RegisterPrompt {
                plugin: "attachments",
                text: attach::PROMPT.to_owned(),
            })
            .await;
        if cfg.surface.enabled {
            let _ = reg
                .ask(RegisterPrompt {
                    plugin: "surface",
                    text: surface::prompt_block(),
                })
                .await;
        }
        let dir = skills::dir(&data_dir);
        // 67 §5.1: flat skill files replicate; `skills/<repo>/` clones sync by `sync_skills`.
        tokio::spawn(replica::files::mirror_at(
            data_dir.join("skills.sqlite"),
            dir.clone(),
            "skills",
            std::time::Duration::from_secs(120),
            None,
        ));
        let _ = reg
            .ask(RegisterTool(Arc::new(LoadSkillTool { dir: dir.clone() })))
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(AddSkillTool { dir: dir.clone() })))
            .await;
        #[cfg(not(target_os = "ios"))]
        {
            let _ = reg
                .ask(RegisterTool(Arc::new(AddSkillRepoTool {
                    dir: dir.clone(),
                })))
                .await;
            let _ = reg
                .ask(RegisterTool(Arc::new(RemoveSkillRepoTool {
                    dir: dir.clone(),
                })))
                .await;
            let _ = reg
                .ask(RegisterTool(Arc::new(SyncSkillsTool { dir: dir.clone() })))
                .await;
        }
        let _ = reg
            .ask(RegisterTool(Arc::new(RemoveSkillTool { dir })))
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(SpawnSubagentTool {
                data_dir,
                nodes,
            })))
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(SendMessageTool { cfg })))
            .await;
        let _ = reg.ask(RegisterTool(Arc::new(DiscoverPeersTool))).await;
        let _ = reg.ask(RegisterTool(Arc::new(PeerMessageTool))).await;
        // 155 §5.2: the state wait, beside the directory and the record.
        let _ = reg.ask(RegisterTool(Arc::new(WaitPeerTool))).await;
        // 245: one-shot schema-typed model call for Monty Python cells.
        let _ = reg
            .ask(RegisterTool(Arc::new(crate::invoke::InvokeTool::new())))
            .await;
        let _ = reg.ask(RegisterTool(Arc::new(StopSubagentTool))).await;
        let _ = reg.ask(RegisterTool(Arc::new(MessageUserTool))).await;
        let _ = reg.ask(RegisterTool(Arc::new(ListModelsTool))).await;
        let _ = reg
            .ask(RegisterTool(Arc::new(crate::session_read::SessionReadTool)))
            .await;
        let _ = reg
            .ask(RegisterPrompt {
                plugin: "spaces",
                text: crate::space_tools::PROMPT.to_owned(),
            })
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(crate::space_tools::SpaceListTool)))
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(crate::space_tools::SessionMoveTool)))
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(crate::shells::NodeShellTool)))
            .await;
        // 144 §13.2 (E2): ask across notebooks and the overviews.
        let _ = reg
            .ask(RegisterTool(Arc::new(crate::ask::NotebookAskTool)))
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(
                crate::overviews::NotebookOverviewRunTool,
            )))
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(
                crate::overviews::NotebookOverviewsTool,
            )))
            .await;
    });
    Ok(())
}

/// Mirror every persisted root (with its scope and alias) and parent link
/// into the policy, parents before children (50 §2.1). A link whose parent
/// row is missing is skipped and logged: that session routes nothing until
/// its topology is repaired.
async fn load_topology(store: &Store, communication: &SharedPolicy) {
    let (roots, rows) = match (store.roots().await, store.list_session_parents().await) {
        (Ok(r), Ok(s)) => (r, s),
        (Err(e), _) | (_, Err(e)) => {
            tracing::error!("communication topology not loaded; every route fails closed: {e:#}");
            return;
        }
    };
    // 125 §4.2: advisor children are hidden from routing; the policy learns
    // them as hidden so no route ever reaches one, and we exclude them from
    // parent mirroring.
    let hidden: HashSet<SessionId> = match store.advisor_links().await {
        Ok(links) => links.into_iter().map(|l| l.advisor).collect(),
        Err(e) => {
            tracing::warn!("advisor links not loaded: {e:#}");
            HashSet::new()
        }
    };
    let mut p = communication.0.write();
    for &id in &hidden {
        p.record_hidden(id);
    }
    for (id, scope, alias) in roots {
        if let Err(e) = p.record_root(id, scope) {
            tracing::error!(session = %id, "record_root: {e}");
        } else if alias.is_some() {
            let _ = p.set_scope(id, scope, alias);
        }
    }
    let mut pending: Vec<(SessionId, SessionId)> = rows
        .into_iter()
        .filter_map(|(id, parent)| (!hidden.contains(&id)).then_some((id, parent?)))
        .collect();
    // Parents first: repeat until a pass records nothing new.
    loop {
        let before = pending.len();
        pending.retain(|&(child, parent)| p.record_child(child, parent).is_err());
        if pending.is_empty() || pending.len() == before {
            break;
        }
    }
    for (child, parent) in pending {
        tracing::error!(session = %child, %parent, "parent link not mirrored: unknown or cyclic ancestry");
    }
}

impl Message<SetSessionProject> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetSessionProject,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        let project = project::normalize_project(m.project.as_deref())?;
        tools::project_gate::check_not_archived(project.as_deref())?;
        let root = self
            .store_for(m.session)
            .set_project(m.session, project.as_deref())
            .await
            .map_err(|e| e.to_string())?;
        // Committed above; the caller's next list must see it (RenameSession).
        self.search.invalidate();
        self.rt
            .publish(AgentEvent::SessionMetadataChanged {
                session: root,
                project,
            })
            .await;
        Ok(())
    }
}

impl Message<ListProjectStyles> for Agents {
    type Reply = Result<Vec<crate::ProjectStyle>, String>;

    async fn handle(
        &mut self,
        _: ListProjectStyles,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.store
            .list_project_styles()
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<SetProjectStyle> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetProjectStyle,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // Same label rule as `SetSessionProject`, so a style row always names
        // a label a session can carry. Styles live in the durable store only,
        // like the session list the sidebar groups (`ListSessions`).
        let name = project::normalize_project(Some(&m.name))?.unwrap_or_default();
        self.store
            .set_project_style(&name, m.icon.as_deref(), m.color.as_deref())
            .await
            .map_err(|e| e.to_string())
    }
}

/// How long a private root outlives its owner's connection before it closes
/// itself (51 §4.3): long enough for a reconnect + `resume_private`.
const PRIVATE_GRACE: Duration = Duration::from_secs(30);
/// Longest `Agents` waits for the owners' close acks before it gives up on
/// them; the registry already times out each participant at 30 s.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a routed input id stays a recognised retry (`Agents::seen`).
const SEEN_TTL: Duration = Duration::from_secs(600);

/// `tell` (internal): a private owner's connection has been gone for the
/// grace period; close the root if the same owner still holds it.
#[derive(Clone, Copy, Debug)]
struct PrivateExpired {
    root: SessionId,
    peer: u64,
    generation: u64,
}

/// `tell` (internal): the off-mailbox teardown of a private root finished.
#[derive(Clone, Debug)]
struct PrivateClosed {
    root: SessionId,
    ok: bool,
    detail: Option<String>,
}

/// Constant-time equality over the full length of both strings.
fn secret_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= usize::from(a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0));
    }
    diff == 0
}

impl Agents {
    /// The store `id`'s tree lives in: a private member's in-memory store,
    /// else the durable one (51 §4.5).
    pub(crate) fn store_for(&self, id: SessionId) -> &Store {
        self.private_member
            .get(&id)
            .and_then(|root| self.private.get(root))
            .map_or(&self.store, |p| &p.store)
    }

    /// The file capability `id`'s tree runs under.
    fn resources_for(&self, id: SessionId) -> Arc<SessionResources> {
        self.private_member
            .get(&id)
            .and_then(|root| self.private.get(root))
            .map_or_else(|| self.durable_resources.clone(), |p| p.resources.clone())
    }

    fn retention_of(&self, id: SessionId) -> Retention {
        if self.private_member.contains_key(&id) {
            Retention::Private
        } else {
            Retention::Durable
        }
    }

    /// The tool registry, which owns the lifecycle barrier (51 §8.2).
    /// `Ok(None)` only under `cfg(test)`, where no registry runs and the
    /// barrier itself is the tools crate's to test; in a binary a missing
    /// registry makes private mode unavailable.
    fn registry() -> Result<Option<ActorRef<ToolRegistry>>, String> {
        // A name can outlive its actor (another test's registry, or a crashed
        // one); a dead ref would fail every ask with "actor not running".
        match ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR) {
            Ok(Some(reg)) if reg.is_alive() => Ok(Some(reg)),
            _ if cfg!(test) => Ok(None),
            _ => Err("private mode unavailable: tool registry".into()),
        }
    }

    /// Tell the registry (and through it every owner) the current member
    /// set of a private tree; idempotent superset (51 §8.2).
    async fn open_tree(&self, root: SessionId) {
        let Some(p) = self.private.get(&root) else {
            return;
        };
        if let Ok(Some(reg)) = Self::registry() {
            let _ = reg
                .tell(OpenTree(TreeOpened {
                    root,
                    sessions: p.members.clone(),
                    resources: p.resources.clone(),
                }))
                .await;
        }
    }

    /// A fresh private tree around `store` (51 §4.1): scratch dir, next
    /// generation, owner record, registry announcement and the owner watcher.
    /// The root row must already exist in `store`.
    async fn open_private(
        &mut self,
        root: SessionId,
        store: Arc<Store>,
        owner: (String, u64, CancellationToken, String),
        me: ActorRef<Agents>,
    ) -> Result<(), String> {
        let (view, peer, peer_closed, secret) = owner;
        let scratch = Scratch::create().map_err(|e| format!("private scratch: {e}"))?;
        self.generation += 1;
        let generation = self.generation;
        let resources = Arc::new(SessionResources {
            root: scratch.root.clone(),
            retention: Retention::Private,
            generation,
        });
        self.private.insert(
            root,
            PrivateRoot {
                store,
                scratch: Some(scratch),
                owner: PrivateOwner {
                    view,
                    peer,
                    peer_closed,
                    generation,
                    secret,
                },
                resources,
                members: vec![root],
                cancel: CancellationToken::new(),
                closing: false,
            },
        );
        self.private_member.insert(root, root);
        self.open_tree(root).await;
        self.watch_owner(root, me);
        Ok(())
    }

    /// Watch the owner's connection: gone for [`Self::private_grace`] →
    /// [`PrivateExpired`]. The root's `cancel` token ends the watch (rebind,
    /// close), so a stale watcher never fires for a new owner.
    fn watch_owner(&self, root: SessionId, me: ActorRef<Agents>) {
        let Some(p) = self.private.get(&root) else {
            return;
        };
        let (peer, generation) = (p.owner.peer, p.owner.generation);
        let peer_closed = p.owner.peer_closed.clone();
        let watcher = p.cancel.clone();
        let grace = self.private_grace;
        tokio::spawn(async move {
            tokio::select! {
                _ = watcher.cancelled() => return,
                _ = peer_closed.cancelled() => {}
            }
            tokio::select! {
                _ = watcher.cancelled() => return,
                _ = tokio::time::sleep(grace) => {}
            }
            let _ = me
                .tell(PrivateExpired {
                    root,
                    peer,
                    generation,
                })
                .await;
        });
    }

    /// Fork a private member into a new private root for the same owner
    /// (51 §4.1): the copy is made inside the tree's in-memory store, which
    /// the new root then shares; the store closes with its last tree.
    async fn fork_private(
        &mut self,
        root: SessionId,
        m: ForkSession,
        me: ActorRef<Agents>,
    ) -> Result<SessionId, String> {
        let p = self.private.get(&root).ok_or("no such session")?;
        if p.closing {
            return Err("session closing".into());
        }
        let store = p.store.clone();
        let owner = (
            p.owner.view.clone(),
            p.owner.peer,
            p.owner.peer_closed.clone(),
            // Same holder, same lease: the owner already presents this secret.
            p.owner.secret.clone(),
        );
        let id = store
            .fork(m.session, m.through, m.reply)
            .await
            .map_err(|e| e.to_string())?;
        self.open_private(id, store, owner, me).await?;
        Ok(id)
    }

    /// Close a private tree (51 §4.4), linearised in this mailbox: every
    /// member is marked closed and stopped, the generation bumps and
    /// `SessionClosing` goes out; the owners' barrier, the store and the
    /// scratch dir are torn down off-mailbox, answered by [`PrivateClosed`].
    async fn close_private(&mut self, root: SessionId, me: ActorRef<Agents>) {
        let Some(p) = self.private.get_mut(&root) else {
            return;
        };
        if p.closing {
            return;
        }
        p.closing = true;
        p.cancel.cancel();
        self.generation += 1;
        let generation = self.generation;
        let members = p.members.clone();
        let store = p.store.clone();
        let scratch = p.scratch.take();
        let suppressed_ancestors: Vec<SessionId> = if self.has_suppressed_candidates() {
            self.ancestor_chain(root)
                .into_iter()
                .filter(|s| !members.contains(s))
                .collect()
        } else {
            Vec::new()
        };
        for &id in &members {
            self.closing.insert(id);
            self.private_member.remove(&id);
            // Stop control (47 §4.3), then forget: nothing of this tree continues.
            self.ledger.bump(id);
            self.drop_queued(id).await;
            self.ledger.forget(id);
            self.display_activity.forget_session(id);
            self.running.remove(&id);
            self.running_turn_seq.remove(&id);
            self.approvals.remove(&id);
            self.last_stop.remove(&id);
            self.last_input.remove(&id);
            self.owned_children.remove(&id);
            self.caps.remove(&id);
            self.requested_models.remove(&id);
            self.child_delivery.remove(&id);
            self.remote_parent.remove(&id);
            self.attached_terminals.remove(&id);
            self.bound.retain(|(s, _), _| *s != id);
            self.delivered.retain(|(s, _), _| *s != id);
            self.turn_text.retain(|(s, _), _| *s != id);
            if let Some(timer) = self.child_turns.remove(&id).and_then(|ct| ct.timer) {
                timer.abort();
            }
            if let Some(live) = self.sessions.remove(&id) {
                live.actor.tell_cancel(None).await;
                live.actor.kill().await;
            }
            self.endless.detach(id);
            crate::env_hooks::notify_session_ended(id).await;
        }
        if !suppressed_ancestors.is_empty() {
            self.recheck_suppressed_candidates(&suppressed_ancestors)
                .await;
        }
        self.expire_waits("session closed", |w| members.contains(&w.session));
        self.rt
            .publish(AgentEvent::SessionClosing {
                session: root,
                generation,
            })
            .await;
        let registry = Self::registry();
        tokio::spawn(async move {
            let (mut ok, mut detail) = (true, None);
            match registry {
                Ok(Some(reg)) => {
                    let cancel = CancellationToken::new();
                    let barrier = reg.ask(CloseTreeAll(CloseTree {
                        subtree: members.clone(),
                        generation,
                        cancel: cancel.clone(),
                    }));
                    match tokio::time::timeout(CLOSE_TIMEOUT, barrier).await {
                        Ok(Ok(acks)) => {
                            let failed: Vec<String> = acks
                                .iter()
                                .filter(|a| !a.ok)
                                .map(|a| match &a.detail {
                                    Some(d) => format!("{}: {d}", a.owner),
                                    None => a.owner.clone(),
                                })
                                .collect();
                            if !failed.is_empty() {
                                ok = false;
                                detail = Some(failed.join("; "));
                            }
                        }
                        Ok(Err(e)) => {
                            ok = false;
                            detail = Some(format!("close barrier: {e}"));
                        }
                        Err(_) => {
                            cancel.cancel();
                            ok = false;
                            detail = Some("close barrier: timeout".into());
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    ok = false;
                    detail = Some(e);
                }
            }
            // This tree's rows go even when a fork still shares the store;
            // the last tree out closes the pool.
            if let Err(e) = store.delete_session(root).await {
                tracing::warn!(session = %root, "private rows: {e:#}");
            }
            if let Ok(store) = Arc::try_unwrap(store) {
                store.close().await;
            }
            if let Some(scratch) = scratch
                && let Err(e) = scratch.remove()
            {
                ok = false;
                detail = Some(format!("scratch: {e}"));
            }
            let _ = me.tell(PrivateClosed { root, ok, detail }).await;
        });
    }
}

impl Message<OwnerCreateSession> for Agents {
    type Reply = Result<SessionOpen, String>;

    async fn handle(
        &mut self,
        OwnerCreateSession(m): OwnerCreateSession,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let is_owner_root = m.options.parent_session.is_none();
        let open = Message::<CreateSession>::handle(self, m, ctx).await?;
        if self.rt.is_paused_all() && is_owner_root {
            self.rt
                .pause_all_gate()
                .mark_owner_driven(open.session, open.session);
        }
        Ok(open)
    }
}

impl Message<CreateSession> for Agents {
    type Reply = Result<SessionOpen, String>;

    async fn handle(
        &mut self,
        m: CreateSession,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let mut project = project::normalize_project(m.options.project.as_deref())?;
        if project.is_none()
            && let Some(nb) = m.options.notebook.as_deref().filter(|n| !n.is_empty())
            && let Ok(out) = crate::notebooks::invoke(
                SessionId::new(),
                "notebook_get",
                serde_json::json!({ "id": nb }),
            )
            .await
            && let Some(p) = out
                .structured
                .as_ref()
                .and_then(|v| v["notebook"]["project"].as_str())
        {
            project = project::normalize_project(Some(p))?;
        }
        tools::project_gate::check_not_archived(project.as_deref())?;
        if let Some((model, effort)) = &m.options.advisor {
            if m.options.retention != Retention::Durable || m.options.harness.is_some() {
                return Err("an advisor needs a durable native chat".into());
            }
            let resolved = self.catalog.resolve(model, &*self.configured)?;
            if let (Some(model), Some(effort)) = (resolved.model, effort) {
                model.validate_effort(effort)?;
            }
        }
        // 67 §8: `agent: "<harness>@<engine>"` landed here — the root is a
        // child of our own `acp/agents.yaml` entry, `model` goes to it through
        // its model option (unresolved: it is the harness's id, not ours) and
        // the durable path below is not taken.
        if let Some(_harness) = &m.options.harness {
            #[cfg(target_os = "ios")]
            return Err("external harnesses are not supported on iOS".into());
            #[cfg(not(target_os = "ios"))]
            {
                let harness = _harness;
                if m.options.retention != Retention::Durable {
                    return Err("an external harness cannot open a private session".into());
                }
                if m.options.memory == Some(MemoryMode::Endless) {
                    return Err("endless memory is not supported for external harnesses".into());
                }
                if m.options.memory == Some(MemoryMode::Log) {
                    return Err("log memory is not supported for external harnesses".into());
                }
                // Ours only: a node's harness never chains on to another node.
                let entries = acp::load(&self.rt.data_dir).map_err(|e| format!("{e:#}"))?;
                if !entries.contains_key(harness) {
                    return Err(acp::unknown(harness, &entries));
                }
                let cwd = m.options.cwd.as_deref().map(PathBuf::from);
                let effort = m
                    .options
                    .effort
                    .as_deref()
                    .filter(|e| *e != "default" && !e.is_empty());
                let id = SessionId::new();
                self.acp_session(
                    id,
                    None,
                    None,
                    harness.clone(),
                    cwd,
                    (m.options.model.as_deref(), effort),
                    None,
                    m.options.skills.clone(),
                    Some(AcpInitialRoot {
                        project,
                        notebook: m.options.notebook.clone(),
                        mesh_id: m.options.mesh_id.clone(),
                        system: m.options.system,
                        workspace: m.options.workspace.clone(),
                        environments: m.options.environments.clone(),
                    }),
                )
                .await
                .map_err(|e| format!("{e:#}"))?;
                self.store
                    .set_root_scope(id, PeerScope::Owner, None)
                    .await
                    .map_err(comm_err)?;
                self.communication
                    .0
                    .write()
                    .set_scope(id, PeerScope::Owner, None)
                    .map_err(|e| e.to_string())?;
                self.communication_changed(Some(id)).await;
                return Ok(SessionOpen {
                    session: id,
                    root: id,
                    retention: Retention::Durable,
                    lease_secret: None,
                });
            }
        }
        // 245 Ruling 5: resolve and validate profile loadout BEFORE creating any session row.
        // Owner chats (non-system root sessions without a parent) ALWAYS resolve to Everything;
        // asking for a narrower profile set is refused with a clear error.
        let now_ms = chrono::Utc::now().timestamp_millis();
        let initial_subject = if m.options.parent_session.is_none() && !m.options.system {
            tools::SessionSubject::OwnerChat
        } else {
            tools::SessionSubject::Scoped
        };
        let mut initial_loadout = tools::profiles::resolve_for_subject(
            &self.rt.data_dir,
            initial_subject,
            m.options.profiles.as_deref(),
            &m.options.tools_extra,
            &m.options.never,
            now_ms,
        )?;
        if let Some(parent_str) = m.options.parent_session.as_deref()
            && let Ok(parent_id) = parent_str.parse::<SessionId>()
        {
            let parent_loadout = self.effective_loadout_of(parent_id).await;
            initial_loadout = parent_loadout.intersect(&initial_loadout, now_ms);
        }
        // Session-only model (`meetings/02-live.md` §0.2): resolved now so a typo
        // fails the create, not the first turn; the default and config.yaml stay.
        let model = match &m.options.model {
            Some(id) => Some(self.catalog.resolve(id, &*self.configured)?.id),
            None => None,
        };
        // Session-only effort, checked against that model like `SetEffort`.
        let effort = m.options.effort.as_deref().filter(|e| *e != "default");
        if let Some(e) = effort {
            let target = model.as_deref().unwrap_or(&self.default_model);
            let known = self.catalog.resolve(target, &*self.configured).ok();
            match known.and_then(|r| r.model) {
                Some(model) => model.validate_effort(e)?,
                None if effort_of(e).is_none() => return Err(format!("unknown effort {e}")),
                None => {}
            }
        }
        // 137 D1 / per-kind defaults: explicit pick, else `memory_default.chat`
        // (with private / index-off fallback to `Epochs`).
        let memory = self.resolve_chat_memory(m.options.memory, m.options.retention);
        if m.options.retention == Retention::Durable {
            if memory == MemoryMode::Log && !self.cfg.log.index {
                return Err("log index is off".into());
            }
            let id = self
                .create_durable(
                    m.options.cwd.as_deref().map(Path::new),
                    project.as_deref(),
                    model.as_deref(),
                    effort,
                    m.options.cap,
                    m.options
                        .parent_session
                        .clone()
                        .map(|session| RemoteParent {
                            session,
                            engine: m.options.parent_engine.clone(),
                        }),
                )
                .await?;
            // 144 §8: the notebook binding is root metadata like `project`.
            if let Some(nb) = m.options.notebook.as_deref().filter(|n| !n.is_empty()) {
                self.store
                    .set_notebook(id, Some(nb))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            if let Some(mesh_id) = m.options.mesh_id.as_deref().filter(|s| !s.is_empty()) {
                self.store
                    .set_mesh_id(id, Some(mesh_id))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            if m.options.system {
                self.store
                    .set_kind(id, SessionKind::System)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            // 232 §21.1 / §21.4 / B9 & 233 §7.2: record lens provenance (non-system only) and
            // resolve initial environments (explicit > project default ∪ workspace default >
            // machine; system sessions resolve by project only; fail closed on errors).
            let env_workspace = if m.options.system {
                None
            } else {
                crate::env_hooks::set_session_created_lens(id, m.options.workspace.clone());
                m.options.workspace.as_deref()
            };
            apply_initial_session_environments(
                &self.store,
                id,
                m.options.environments.as_deref(),
                project.as_deref(),
                env_workspace,
            )
            .await?;
            // The actor is attached by now: `set_mode` sets the column and
            // starts the (empty) tree, so the first turn is already endless.
            self.apply_durable_memory(id, memory).await?;
            // 245 Ruling 4: freeze and install the session's initial loadout once at start.
            self.install_frozen_loadout(id, initial_loadout).await;
            if let Some((model, effort)) = m.options.advisor {
                self.advisor_on(id, model, effort)
                    .await
                    .map_err(|e| format!("advisor: {e}"))?;
            }
            return Ok(SessionOpen {
                session: id,
                root: id,
                retention: Retention::Durable,
                lease_secret: None,
            });
        }
        // 235 B3: private `:memory:` stores never get an on-disk log index.
        if memory == MemoryMode::Log {
            return Err("log mode needs the on-disk index; private sessions cannot use it".into());
        }
        let view = m
            .options
            .view
            .filter(|v| !v.trim().is_empty())
            .ok_or("a private session needs a view")?;
        let (peer, peer_closed) = m.peer.ok_or("a private session needs an RPC peer")?;
        // 51 §8.2: every enabled owner must be able to clean up before any
        // private byte exists.
        if let Some(reg) = Self::registry()? {
            // A handler `Err` (missing owners) is lifted into `HandlerError`.
            match reg.ask(ParticipantsReady).await {
                Ok(()) => {}
                Err(SendError::HandlerError(missing)) => {
                    return Err(format!("private mode unavailable: {missing}"));
                }
                // Test-only race guard: `registry()` found ANOTHER test's live
                // registry (one global name per test binary) and it stopped
                // before this ask — the same "no registry" rule `registry()`
                // applies under cfg(test) when none is found.
                Err(_) if cfg!(test) => {}
                Err(e) => return Err(format!("private mode unavailable: {e}")),
            }
        }
        let store = Store::open_memory().await.map_err(|e| format!("{e:#}"))?;
        let root = SessionId::new();
        let model = model.unwrap_or_else(|| self.resolve_model(&self.default_model).0.id);
        store
            .create_session(root, &model, None, None, project.as_deref())
            .await
            .map_err(|e| e.to_string())?;
        if let Some(e) = &self.default_effort {
            store
                .set_effort(root, Some(e))
                .await
                .map_err(|e| e.to_string())?;
        }
        if let Some(cwd) = &m.options.cwd {
            store
                .set_cwd(root, Path::new(cwd))
                .await
                .map_err(|e| e.to_string())?;
        }
        if let Some(mesh_id) = m.options.mesh_id.as_deref().filter(|s| !s.is_empty()) {
            store
                .set_mesh_id(root, Some(mesh_id))
                .await
                .map_err(|e| e.to_string())?;
        }
        if m.options.system {
            store
                .set_kind(root, SessionKind::System)
                .await
                .map_err(|e| e.to_string())?;
        }
        // Before the actor attaches (below): it reads the mode, frozen loadout, and initial
        // environments from this private store (defaults resolve against the durable store, joint review #5).
        if memory == MemoryMode::Endless {
            store
                .set_session_memory(root, memory)
                .await
                .map_err(|e| e.to_string())?;
        }
        store
            .save_session_loadout(root, &initial_loadout)
            .await
            .map_err(|e| e.to_string())?;
        let env_workspace = if m.options.system {
            None
        } else {
            crate::env_hooks::set_session_created_lens(root, m.options.workspace.clone());
            m.options.workspace.as_deref()
        };
        if let Err(e) = resolve_and_persist_initial_session_environments(
            &self.store,
            &store,
            root,
            m.options.environments.as_deref(),
            project.as_deref(),
            env_workspace,
        )
        .await
        {
            crate::env_hooks::notify_session_ended(root).await;
            return Err(e);
        }
        let secret = PrivateOwner::mint_secret();
        if let Err(e) = self
            .open_private(
                root,
                Arc::new(store),
                (view, peer, peer_closed, secret.clone()),
                ctx.actor_ref().clone(),
            )
            .await
        {
            crate::env_hooks::notify_session_ended(root).await;
            return Err(e);
        }
        // The loop actor over the private store, so the first input never
        // races the tree's registration above (and `inherit_approvals` restores
        // the persisted environments from `self.store_for(root)`).
        if let Err(e) = self.session(Some(root), None, None, (None, None)).await {
            self.close_private(root, ctx.actor_ref().clone()).await;
            return Err(format!("{e:#}"));
        }
        Ok(SessionOpen {
            session: root,
            root,
            retention: Retention::Private,
            lease_secret: Some(secret),
        })
    }
}

impl Agents {
    /// Whether `id` is an owner chat (durable OR private root owner chat).
    /// Matches [`Message<crate::IsOwnerChat>`].
    async fn is_owner_chat_session(&self, id: SessionId) -> bool {
        if self.closing.contains(&id) || self.network.is_inbox(id) {
            return false;
        }
        if let Some(&root) = self.private_member.get(&id) {
            if root != id {
                return false;
            }
            let Some(p) = self.private.get(&root) else {
                return false;
            };
            if p.closing {
                return false;
            }
            return p.store.is_private_owner_chat(id).await.unwrap_or(false);
        }
        self.store.is_owner_chat(id).await.unwrap_or(false)
    }
}

impl Message<crate::IsOwnerChat> for Agents {
    type Reply = bool;

    async fn handle(
        &mut self,
        m: crate::IsOwnerChat,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.is_owner_chat_session(m.0).await
    }
}

/// 245: Install a frozen [`tools::SessionLoadout`] on `session`. When `only_if_absent` is true
/// and `session` already has a persisted frozen loadout, the existing frozen loadout is kept
/// unchanged (Ruling 4). When `session` has a parent, the loadout is intersected with the
/// parent's frozen loadout so a subagent never exceeds its parent (Ruling 6).
#[derive(Clone, Debug)]
pub struct InstallSessionLoadout {
    /// Target session.
    pub session: SessionId,
    /// Loadout to freeze on `session`.
    pub loadout: tools::SessionLoadout,
    /// Keep any already-persisted frozen loadout if true.
    pub only_if_absent: bool,
}

/// 245: Read `session`'s effective frozen loadout and logged on-request load events.
#[derive(Clone, Copy, Debug)]
pub struct GetSessionLoadout {
    /// Target session.
    pub session: SessionId,
}

/// 245: End `session` and start a fresh session with the requested profile list (Ruling 4).
/// Refused on root `theuth` desks and owner chats (Ruling 5).
#[derive(Clone, Debug)]
pub struct RestartWithProfiles {
    /// Current session to end.
    pub session: SessionId,
    /// Profile names to stack for the new session.
    pub profiles: Vec<String>,
    /// Optional extra groups/tools added on top of `profiles`.
    pub tools_extra: Vec<String>,
    /// Optional groups/tools unconditionally disabled.
    pub never: Vec<String>,
}

/// 245: Engine configuration snapshot used by `profiles_list` to assemble representative
/// requests and measure token counts.
#[derive(Clone, Debug, kameo::Reply)]
pub struct ProfileMeasureConfig {
    /// Default model id used for `tokens::estimate`.
    pub model: String,
    /// Whether `agent.runtime_only` is enabled.
    pub runtime_only: bool,
    /// Whether `agent.status_tool` is enabled.
    pub status_tool: bool,
    /// Whether a Python runtime pool is attached.
    pub has_pool: bool,
}

/// `ask` → [`ProfileMeasureConfig`].
#[derive(Clone, Copy, Debug)]
pub struct GetProfileMeasureConfig;

/// 245: Record a session-scoped error in the session's transcript (`errors` table /
/// `HistoryEntry::Error`) and publish [`AgentEvent::Error`] on the runtime bus so the
/// owner sees it in chat and Attention.
#[derive(Clone, Debug)]
pub struct RecordSessionError {
    /// Target session.
    pub session: SessionId,
    /// Human-readable error message.
    pub message: String,
}

impl Message<RecordSessionError> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: RecordSessionError, _: &mut Context<Self, Self::Reply>) {
        self.error(m.session, m.message).await;
    }
}

impl Agents {
    /// Effective frozen loadout of `session` (live registry first, else persisted SQLite,
    /// else `SessionLoadout::everything` when no row exists).
    ///
    /// A corrupt persisted `loadout_json` row fails CLOSED to [`tools::SessionLoadout::fail_closed`]
    /// (base floor) and records an owner-visible session error, never silently falling open to
    /// `Everything`.
    pub(crate) async fn effective_loadout_of(&self, session: SessionId) -> tools::SessionLoadout {
        if let Ok(Some(reg)) = Self::registry()
            && let Ok(Some(l)) = reg.ask(tools::GetLoadout(session)).await
        {
            return l;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        match self.store_for(session).session_loadout(session).await {
            Ok(Some(l)) => l,
            Ok(None) => tools::SessionLoadout::everything(now_ms),
            Err(e) => {
                tracing::error!(
                    %session,
                    "session loadout corrupt, failing closed to base floor: {e:#}"
                );
                let closed = tools::SessionLoadout::fail_closed(&[], now_ms);
                if let Ok(Some(reg)) = Self::registry() {
                    let _ = reg
                        .ask(tools::SetLoadout {
                            session,
                            loadout: Some(closed.clone()),
                        })
                        .await;
                }
                self.error(
                    session,
                    format!(
                        "session {session} profile loadout is corrupt ({e:#}); failed closed to base tools only"
                    ),
                )
                .await;
                closed
            }
        }
    }

    /// Persist `loadout` to SQLite and install it on `ToolRegistry` for `session`.
    pub(crate) async fn install_frozen_loadout(
        &self,
        session: SessionId,
        loadout: tools::SessionLoadout,
    ) {
        if let Err(e) = self
            .store_for(session)
            .save_session_loadout(session, &loadout)
            .await
        {
            tracing::warn!(%session, "save_session_loadout: {e:#}");
        }
        if let Ok(Some(reg)) = Self::registry() {
            let _ = reg
                .ask(tools::SetLoadout {
                    session,
                    loadout: Some(loadout),
                })
                .await;
        }
    }
}

impl Message<GetProfileMeasureConfig> for Agents {
    type Reply = ProfileMeasureConfig;

    async fn handle(
        &mut self,
        _: GetProfileMeasureConfig,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let model = self.resolve_model(&self.default_model).0.id;
        ProfileMeasureConfig {
            model,
            runtime_only: self.cfg.runtime_only,
            status_tool: self.cfg.status_tool,
            has_pool: self.pool.is_some(),
        }
    }
}

impl Message<InstallSessionLoadout> for Agents {
    type Reply = Result<tools::SessionLoadout, String>;

    async fn handle(
        &mut self,
        m: InstallSessionLoadout,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let store = self.store_for(m.session);
        let now_ms = chrono::Utc::now().timestamp_millis();
        if m.only_if_absent {
            match store.session_loadout(m.session).await {
                Ok(Some(existing)) => {
                    if let Ok(Some(reg)) = Self::registry() {
                        let _ = reg
                            .ask(tools::SetLoadout {
                                session: m.session,
                                loadout: Some(existing.clone()),
                            })
                            .await;
                    }
                    return Ok(existing);
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::error!(
                        session = %m.session,
                        "session loadout corrupt on only_if_absent install, failing closed to base floor: {e:#}"
                    );
                    let mut closed = tools::SessionLoadout::fail_closed(&[], now_ms);
                    closed
                        .never_tools
                        .extend(m.loadout.never_tools.iter().cloned());
                    closed
                        .never_groups
                        .extend(m.loadout.never_groups.iter().cloned());
                    closed.never_mcp.extend(m.loadout.never_mcp.iter().cloned());
                    closed.never_all_mcp |= m.loadout.never_all_mcp;
                    if let Ok(Some(reg)) = Self::registry() {
                        let _ = reg
                            .ask(tools::SetLoadout {
                                session: m.session,
                                loadout: Some(closed.clone()),
                            })
                            .await;
                    }
                    self.error(
                        m.session,
                        format!(
                            "session {} profile loadout is corrupt ({e:#}); failed closed to base tools only",
                            m.session
                        ),
                    )
                    .await;
                    return Ok(closed);
                }
            }
        }
        let effective = match store.session(m.session).await.ok().flatten() {
            Some(row) if row.parent.is_some() => {
                let parent_id = row.parent.unwrap();
                let parent_loadout = self.effective_loadout_of(parent_id).await;
                parent_loadout.intersect(&m.loadout, now_ms)
            }
            Some(row) => {
                let is_root_theuth = row.parent.is_none() && row.desk.as_deref() == Some("theuth");
                let is_owner_chat = self.is_owner_chat_session(m.session).await;
                if (is_root_theuth || is_owner_chat) && !m.loadout.is_everything {
                    return Err(if is_root_theuth {
                        "root theuth desk always resolves to Everything; narrower profiles are refused"
                            .into()
                    } else {
                        "owner chats always resolve to Everything; narrower profiles are refused"
                            .into()
                    });
                }
                m.loadout
            }
            None => m.loadout,
        };
        self.install_frozen_loadout(m.session, effective.clone())
            .await;
        Ok(effective)
    }
}

impl Message<GetSessionLoadout> for Agents {
    type Reply = Result<crate::profiles::SessionLoadoutInfo, String>;

    async fn handle(
        &mut self,
        m: GetSessionLoadout,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let store = self.store_for(m.session);
        if store
            .session(m.session)
            .await
            .map_err(|e| e.to_string())?
            .is_none()
        {
            return Err(format!("unknown session {}", m.session));
        }
        let loadout = self.effective_loadout_of(m.session).await;
        let events = store
            .session_loadout_events(m.session)
            .await
            .map_err(|e| e.to_string())?;
        Ok(crate::profiles::SessionLoadoutInfo {
            session: m.session,
            loadout,
            events,
        })
    }
}

impl Message<RestartWithProfiles> for Agents {
    type Reply = Result<crate::profiles::RestartWithProfilesResult, String>;

    async fn handle(
        &mut self,
        m: RestartWithProfiles,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let store = self.store_for(m.session);
        let row = store
            .session(m.session)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("unknown session {}", m.session))?;
        let now_ms = chrono::Utc::now().timestamp_millis();

        // 245 Ruling 5: root `theuth` desk and owner chats (durable or private) ALWAYS resolve to Everything.
        let is_root_theuth = row.parent.is_none() && row.desk.as_deref() == Some("theuth");
        let is_owner_chat = self.is_owner_chat_session(m.session).await;
        let subject = if is_root_theuth {
            tools::SessionSubject::RootTheuth
        } else if is_owner_chat {
            tools::SessionSubject::OwnerChat
        } else {
            tools::SessionSubject::Scoped
        };
        let mut resolved = tools::profiles::resolve_for_subject(
            &self.rt.data_dir,
            subject,
            Some(&m.profiles),
            &m.tools_extra,
            &m.never,
            now_ms,
        )?;
        // 245 Ruling 6: if restarting a subagent, intersect with parent's frozen loadout.
        if let Some(parent_id) = row.parent {
            let parent_loadout = self.effective_loadout_of(parent_id).await;
            resolved = parent_loadout.intersect(&resolved, now_ms);
        }

        // Capture the old session's security & runtime constraints BEFORE archiving it so
        // `RestartWithProfiles` never widens past the old session's cap, hides, always-ask,
        // approval pin, or active environments.
        let reg = Self::registry().ok().flatten();
        let effective_cap = match &reg {
            Some(r) => r.ask(tools::EffectiveCap(m.session)).await.ok().flatten(),
            None => None,
        };
        let old_approvals_pin = store
            .session_settings(m.session)
            .await
            .ok()
            .flatten()
            .and_then(|(pin, _)| pin);
        let old_hidden = store.session_hidden(m.session).await.unwrap_or_default();
        let old_always_ask = store.session_always_ask(m.session).await;
        let old_environments = store.session_environments(m.session).await;

        // End the current session cleanly (cancel active turn if any, then archive).
        self.cancel(Cancel {
            session: m.session,
            keep: None,
            scope: CancelScope::Root,
            reason: crate::CancelReason::default(),
            hold_queue: false,
        })
        .await;
        self.archive_session(m.session, true).await?;

        // Start a fresh durable session inheriting model, effort, cwd, project, desk/parent.
        let new_id = SessionId::new();
        let parent_spec = row
            .parent
            .map(|p| (p, row.name.as_deref().unwrap_or("restarted")));
        self.session(
            Some(new_id),
            parent_spec,
            None,
            (Some(row.model.as_str()), row.effort.as_deref()),
        )
        .await
        .map_err(|e| format!("{e:#}"))?;
        if let Some(cwd) = row.cwd.as_deref() {
            let _ = self.store.set_cwd(new_id, Path::new(cwd)).await;
        }
        if let Some(project) = row.project.as_deref() {
            let _ = self.store.set_project(new_id, Some(project)).await;
        }
        if let Some(desk) = row.desk.as_deref() {
            let _ = self.store.set_desk(new_id, Some(desk)).await;
        }
        // Carry over risk cap (`SetCap`), approvals pin, hidden_tools, always_ask, and
        // environments onto `new_id`.
        if old_approvals_pin.is_some()
            && let Err(e) = self
                .store
                .set_session_approvals(new_id, old_approvals_pin)
                .await
        {
            tracing::warn!(session = %new_id, "restart: copy approvals pin: {e:#}");
        }
        if let Some(r) = &reg {
            let _ = r
                .ask(RestoreApprovals {
                    session: new_id,
                    pin: old_approvals_pin,
                })
                .await;
        }
        if !old_hidden.is_empty()
            && let Err(e) = self.store.set_session_hidden(new_id, &old_hidden).await
        {
            tracing::warn!(session = %new_id, "restart: copy hidden_tools: {e:#}");
        }
        if let Some(r) = &reg {
            let _ = r
                .ask(RestoreHidden {
                    session: new_id,
                    tools: old_hidden,
                })
                .await;
        }
        match old_always_ask {
            Ok(names) => {
                if !names.is_empty()
                    && let Err(e) = self.store.set_session_always_ask(new_id, &names).await
                {
                    tracing::warn!(session = %new_id, "restart: copy always_ask: {e:#}");
                }
                if let Some(r) = &reg {
                    let _ = r
                        .ask(RestoreAlwaysAsk {
                            session: new_id,
                            names,
                        })
                        .await;
                }
            }
            Err(e) => {
                tracing::error!(
                    session = %new_id,
                    old = %m.session,
                    "restart: old always_ask unreadable, failing closed: {e:#}"
                );
                if let Some(r) = &reg {
                    let _ = r
                        .ask(tools::registry::AlwaysAskUnreadable { session: new_id })
                        .await;
                }
            }
        }
        match old_environments {
            Ok(envs) => {
                if !envs.is_empty()
                    && let Err(e) = self.store.set_session_environments(new_id, &envs).await
                {
                    tracing::warn!(session = %new_id, "restart: copy environments: {e:#}");
                }
                self.restore_session_environments(new_id, row.parent, reg.as_ref())
                    .await;
            }
            Err(e) => {
                tracing::error!(
                    session = %new_id,
                    old = %m.session,
                    "restart: old environments unreadable: {e:#}"
                );
                self.restore_session_environments(new_id, row.parent, reg.as_ref())
                    .await;
            }
        }
        if let Some(cap) = effective_cap
            && let Some(r) = &reg
        {
            let _ = r
                .ask(tools::SetCap {
                    session: new_id,
                    cap: Some(cap),
                })
                .await;
        }
        self.install_frozen_loadout(new_id, resolved.clone()).await;

        if let Some(desk) = row.desk.as_deref() {
            self.rt
                .publish(crate::DeskSessionRestarted {
                    desk: desk.to_owned(),
                    old_session: m.session,
                    new_session: new_id,
                })
                .await;
        }

        Ok(crate::profiles::RestartWithProfilesResult {
            old_session: m.session,
            new_session: new_id,
            loadout: resolved,
        })
    }
}

impl Message<Authorize> for Agents {
    type Reply = Result<Authorized, String>;

    async fn handle(&mut self, m: Authorize, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if let Some(&root) = self.private_member.get(&m.session) {
            let p = self.private.get(&root).ok_or("no such session")?;
            if p.closing {
                return Err("session closing".into());
            }
            if m.peer != Some(p.owner.peer) {
                return Err("unauthorized".into());
            }
            return Ok(Authorized {
                root,
                retention: Retention::Private,
                generation: p.resources.generation,
                resources: p.resources.clone(),
                owner_peer: Some(p.owner.peer),
            });
        }
        if self.closing.contains(&m.session) {
            return Err("session closed".into());
        }
        match self.store.lineage(m.session).await {
            Ok(l) => Ok(Authorized {
                root: l.root(),
                retention: Retention::Durable,
                generation: 0,
                resources: self.durable_resources.clone(),
                owner_peer: None,
            }),
            Err(e) if e.downcast_ref::<CommError>() == Some(&CommError::NotFound) => {
                Err("no such session".into())
            }
            Err(e) => Err(format!("{e:#}")),
        }
    }
}

impl Message<PrivateTrees> for Agents {
    type Reply = Vec<(SessionId, SessionId, u64)>;

    async fn handle(&mut self, _: PrivateTrees, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        // A closing tree stays listed until `PrivateClosed` published its
        // `SessionDeleted`s: a subscriber seeded now must still filter them.
        self.private
            .iter()
            .flat_map(|(root, p)| p.members.iter().map(move |m| (*m, *root, p.owner.peer)))
            .collect()
    }
}

impl Message<ResumePrivate> for Agents {
    type Reply = Result<SessionOpen, String>;

    async fn handle(
        &mut self,
        m: ResumePrivate,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let root = *self
            .private_member
            .get(&m.session)
            .ok_or("no such private session")?;
        let p = self
            .private
            .get_mut(&root)
            .ok_or("no such private session")?;
        if p.closing {
            return Err("session closing".into());
        }
        if p.owner.view != m.view || !secret_eq(&p.owner.secret, &m.lease_secret) {
            return Err("unauthorized".into());
        }
        // One step: new secret, new holder, old watcher gone, new watcher on.
        let secret = PrivateOwner::mint_secret();
        p.owner.secret = secret.clone();
        p.owner.peer = m.peer.0;
        p.owner.peer_closed = m.peer.1;
        p.cancel.cancel();
        p.cancel = CancellationToken::new();
        self.watch_owner(root, ctx.actor_ref().clone());
        Ok(SessionOpen {
            session: m.session,
            root,
            retention: Retention::Private,
            lease_secret: Some(secret),
        })
    }
}

impl Message<LeaveSession> for Agents {
    type Reply = Result<CloseResult, String>;

    async fn handle(
        &mut self,
        m: LeaveSession,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let Some(&root) = self.private_member.get(&m.session) else {
            return Err(if self.closing.contains(&m.session) {
                "session closed".into()
            } else {
                "not a private session".into()
            });
        };
        let p = self.private.get(&root).ok_or("session closed")?;
        if p.closing {
            return Err("session closing".into());
        }
        let holder = m.peer == p.owner.peer
            || m.lease_secret
                .as_deref()
                .is_some_and(|s| secret_eq(s, &p.owner.secret));
        if !holder {
            return Err("unauthorized".into());
        }
        self.close_private(root, ctx.actor_ref().clone()).await;
        Ok(CloseResult {
            revoked: true,
            cleanup: CleanupStatus::Pending,
        })
    }
}

impl Message<PrivateExpired> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: PrivateExpired, ctx: &mut Context<Self, Self::Reply>) {
        let still_held = self.private.get(&m.root).is_some_and(|p| {
            !p.closing && p.owner.peer == m.peer && p.owner.generation == m.generation
        });
        if still_held {
            tracing::info!(session = %m.root, "private owner gone; closing");
            self.close_private(m.root, ctx.actor_ref().clone()).await;
        }
    }
}

impl Message<PrivateClosed> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: PrivateClosed, _: &mut Context<Self, Self::Reply>) {
        let Some(p) = self.private.remove(&m.root) else {
            return;
        };
        if !m.ok {
            tracing::warn!(
                session = %m.root,
                "private cleanup incomplete: {}",
                m.detail.as_deref().unwrap_or("unknown")
            );
        }
        // Children first, then the root: the order `DeleteSession` uses.
        for session in p.members.into_iter().rev() {
            self.rt
                .publish(AgentEvent::SessionDeleted { session })
                .await;
        }
    }
}

impl Message<SessionCostQuery> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<Option<crate::cost::SessionCost>, String>>;

    /// 176 E1: read off the mailbox.
    async fn handle(
        &mut self,
        m: SessionCostQuery,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let store = self.store_for(m.0).clone();
        ctx.spawn(async move { store.session_cost(m.0).await.map_err(|e| format!("{e:#}")) })
    }
}

impl Message<SpendReportQuery> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<crate::cost::SpendReport, String>>;

    /// 176 E1: read off the mailbox.
    async fn handle(
        &mut self,
        m: SpendReportQuery,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // The durable store only: private trees (51 §4.5) never reach the HUD's ledger.
        // 160 H5: plus the cube's placed reported money.
        let (costs, now) = (
            self.costs.clone(),
            Utc::now().timestamp_millis().max(0) as u64,
        );
        ctx.spawn(async move {
            costs
                .spend_report(now, m.0)
                .await
                .map_err(|e| format!("{e:#}"))
        })
    }
}

#[cfg(test)]
impl Agents {
    /// The credential bundle sessions stream with (tests point a gateway at a fake provider).
    pub(crate) fn test_auth(&self) -> &Auth {
        &self.auth
    }

    /// Which providers count as keyed (194 R1: the advisor rig's default-model setter).
    pub(crate) fn set_test_keyed(
        &mut self,
        configured: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) {
        self.configured = Arc::new(configured);
    }
}

/// An `Agents` value (no actor, no tool registry) over `rt.data_dir`: the
/// store at `sessions.sqlite`, the catalog from `models.json`, one native and
/// one external child slot per tree. Session actors it spawns are real; with
/// no registry their turns end as `error` before any model is called. The
/// in-crate tests' rig, shared with other crates' tests under `test-support`.
#[cfg(any(test, feature = "test-support"))]
pub(crate) async fn bare_agents(rt: Runtime, engine: Option<&str>, communication: bool) -> Agents {
    let dir = rt.data_dir.clone();
    std::fs::create_dir_all(&dir).unwrap();
    // One native and one external child slot per tree: a second spawn queues.
    let mut cfg = AgentConfig::default();
    cfg.subagents.max_concurrent = 1;
    cfg.subagents.max_concurrent_external = 1;
    let cfg = Arc::new(cfg);
    let engine = engine.map(|e| mesh::EngineId(e.to_owned()));
    let store = Store::open(&dir.join("sessions.sqlite"), engine)
        .await
        .unwrap();
    let client = Client::new().unwrap();
    let mut auth = Auth::stub(&dir);
    auth.pause_all = Some(rt.pause_all_gate());
    let catalog = Arc::new(Catalog::load(&dir));
    let endless = Endless::new(
        store.clone(),
        rt.clone(),
        client.clone(),
        auth.clone(),
        catalog.clone(),
        cfg.endless.clone(),
        cfg.title_model.clone(),
    );
    // 179 D8 / 182 M2a, as `start` builds it: held from the agent files, and
    // desk trees with an open turn while the mesh has peers.
    let mut boot_paused = pause::paused_desks(&store, &dir).await;
    let sync = pause::sync_held(&store, &dir, &boot_paused).await;
    boot_paused.extend(sync);
    let remote_parent: HashMap<SessionId, RemoteParent> = store
        .remote_parents()
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("load remote_parents: {e:#}");
            Vec::new()
        })
        .into_iter()
        .map(|(id, session, engine)| (id, RemoteParent { session, engine }))
        .collect();
    let pause_all_applied = rt.pause_all_state();
    Agents {
        rt,
        logins: oauth::Logins::default(),
        cursor_models: HashMap::new(),
        default_model: cfg.model.clone(),
        default_effort: None,
        favorite_models: Vec::new(),
        epochs_settings: Arc::new(parking_lot::RwLock::new(EpochsSettings::from_config(&cfg))),
        cfg,
        compact_style: Arc::default(),
        title_model: Arc::default(),
        polish_model: Arc::default(),
        polish_enabled: true,
        subagent_model: Arc::default(),
        subagent_effort: Arc::default(),
        vision_model: Arc::default(),
        escalate_model: Arc::default(),
        approval_model: Arc::default(),
        knowledge_harvester_model: Arc::default(),
        role_efforts: Arc::default(),
        vision_error: None,
        catalog: catalog.clone(),
        pool: None,
        configured: Arc::new(|_: &str| false),
        costs: CostService::new(store.clone(), catalog.clone(), "test".to_owned()),
        store,
        client,
        auth,
        endless,
        log_index: LogIndex::disabled(),
        sessions: HashMap::new(),
        attached_terminals: HashMap::new(),
        desk_models: HashMap::new(),
        desk_efforts: HashMap::new(),
        desk_suggestions: HashMap::new(),
        desk_fallbacks: HashMap::new(),
        running: HashSet::new(),
        running_turn_seq: HashMap::new(),
        #[cfg(not(target_os = "ios"))]
        boot: None,
        last_boot: None,
        draining_sessions: HashMap::new(),
        pending_takeovers: HashMap::new(),
        paused: boot_paused
            .into_iter()
            .map(|(_, desk)| (desk, Vec::new()))
            .collect(),
        pausing: HashMap::new(),
        acp_cut: HashSet::new(),
        pause_all_boot_pending: pause_all_applied.paused,
        clock: crate::clock::system_clock(),
        limits: crate::limits::LimitsHub::global().clone(),
        usage_parks: HashMap::new(),
        self_ref: None,
        #[cfg(test)]
        pause_all_abort_before_deliver: false,
        #[cfg(test)]
        pause_all_abort_after_first_queued: false,
        pause_all_applied,
        pause_all_queued: pause_all::load_queued(&dir),
        pause_all_held: Vec::new(),
        pause_all_held_persisted: pause_all::load_held(&dir),
        pause_all_resume_trees: pause_all::load_resume_trees(&dir),
        communication: SharedPolicy::new(Policy::new(communication, "config")),
        network: network::NetworkState::default(),
        waits: HashMap::new(),
        bound: HashMap::new(),
        turn_text: HashMap::new(),
        delivered: HashMap::new(),
        enqueued: HashSet::new(),
        forwarding: HashMap::new(),
        pools: HashMap::new(),
        child_turns: HashMap::new(),
        queued: HashMap::new(),
        undelivered: HashMap::new(),
        timed_out: HashSet::new(),
        stopped_by_parent: HashSet::new(),
        display_activity: view::DisplayActivityTracker::default(),
        child_delivery: HashMap::new(),
        suppressed_idle_flush_after: SUPPRESSED_IDLE_FLUSH_AFTER,
        arms: 0,
        child_errors: HashMap::new(),
        caps: HashMap::new(),
        requested_models: HashMap::new(),
        remote_parent,
        owned_children: HashMap::new(),
        last_stop: HashMap::new(),
        last_input: HashMap::new(),
        seen: HashMap::new(),
        talk: HashMap::new(),
        cell_jobs: Arc::default(),
        approvals: HashMap::new(),
        pending_approval_reqs: HashMap::new(),
        last_user_messages: HashMap::new(),
        explain_tracker: Arc::new(tokio::sync::Mutex::new(
            crate::approval_explain::ExplainTracker::default(),
        )),
        parked: HashMap::new(),
        parking: HashMap::new(),
        search: Arc::default(),
        nodes: Nodes::default(),
        ledger: Ledger::default(),
        private: HashMap::new(),
        private_member: HashMap::new(),
        closing: HashSet::new(),
        generation: 0,
        durable_resources: SessionResources::durable_arc(&dir),
        // Short enough for a test to outwait it (`resume_rebinds_and_cancels_old_watcher`).
        private_grace: Duration::from_millis(200),
        transport: None,
        inbound_chain: None,
        identity: None,
        limit_gate: Arc::default(),
        // A test rig is past the latch unless it says otherwise (its own flag, never the
        // process-wide one).
        contacts_ready: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        advisors: HashSet::new(),
        advisor_cfg: AdvisorConfig::default(),
        activity: crate::activity::Monitor::default(),
    }
}

/// SEC-200-1: `rt`'s engine judges a contact's file notice at consumption through this
/// supervisor (`notices::consumption_live`); every spawn of an engine's [`Agents`] does this.
pub(crate) fn notice_authority(rt: &Runtime, agents: &ActorRef<Agents>) {
    crate::communication::files::notices::set_authority(
        rt,
        Arc::new(crate::communication::files::notices::Supervisor(
            agents.downgrade(),
        )),
    );
}

/// 233 §4.2: register the process-wide session-project resolver used by tools in crates
/// that do not depend on `agent` (`document`, etc.).
fn register_session_project_resolver(store: Store) {
    tools::project_gate::register_session_project_resolver(Arc::new(move |sid| {
        let store = store.clone();
        Box::pin(async move {
            let root = store.root_of(sid).await.unwrap_or(sid);
            store
                .session(root)
                .await
                .ok()
                .flatten()
                .and_then(|s| s.project)
        })
    }));
}

/// 148 R1 (`test-support`): [`bare_agents`] with `configured` deciding which
/// providers count as keyed, spawned and registered as [`AGENT_ACTOR`] so a
/// dependent crate's tests (the roster's desks) can talk to a live engine
/// that never calls a model. `Err` when an actor already holds the name.
#[cfg(feature = "test-support")]
pub async fn spawn_test_agents(
    rt: Runtime,
    configured: impl Fn(&str) -> bool + Send + Sync + 'static,
) -> Result<ActorRef<Agents>, String> {
    let mut a = bare_agents(rt.clone(), None, false).await;
    a.configured = Arc::new(configured);
    register_session_project_resolver(a.store.clone());
    let agents = Agents::spawn(a);
    notice_authority(&rt, &agents);
    agents.register(AGENT_ACTOR).map_err(|e| e.to_string())?;
    Ok(agents)
}

/// 183 (`test-support`): one engine's live [`Agents`] with agent communication on and no
/// keyed provider, spawned but not registered, so a test can run two engines in one process
/// (the a2a contact tests). 191: `ready` is that engine's own `contacts_ready` (its a2a
/// context holds the same one), never the process-wide flag another engine sets. 199:
/// `engine` is its store's engine id (`sessions.owner`, a file offer's holder), its iroh
/// endpoint as in a binary; `None` is `""`.
#[cfg(feature = "test-support")]
pub async fn spawn_engine_agents(
    rt: Runtime,
    ready: Arc<std::sync::atomic::AtomicBool>,
    engine: Option<&str>,
) -> ActorRef<Agents> {
    let mut a = bare_agents(rt.clone(), engine, true).await;
    a.configured = Arc::new(|_| false);
    a.contacts_ready = ready;
    let agents = Agents::spawn(a);
    notice_authority(&rt, &agents);
    agents
}

/// Fail closed before spawning any ACP/external harness child when environment restoration or
/// guard configuration failed and marked `id` paused (232 R6 #3).
fn refuse_if_session_env_paused(id: SessionId) -> anyhow::Result<()> {
    if let Some(reason) = tools::registry::session_env_paused(id) {
        anyhow::bail!(
            "refusing to spawn ACP child for session {id}: session environment is paused ({reason})"
        );
    }
    Ok(())
}

/// 232 §21.1 / §15 / B9: restore and materialize persisted environments for `id` (with
/// narrow-only subagent inheritance from `parent`), failing CLOSED by pausing `id` on any
/// read, persistence, runtime-availability, reconciliation, or overlay-materialization error.
async fn restore_session_environments_with(
    store: &Store,
    id: SessionId,
    parent: Option<SessionId>,
    reg: Option<&ActorRef<ToolRegistry>>,
    overlay: Option<&dyn tools::spawn_wrap::EnvOverlay>,
) {
    let pause = |reason: String| {
        tracing::error!(session = %id, "{reason}");
        tools::spawn_wrap::sync_overlay_cache(id, None);
        tools::registry::set_session_env_paused(id, Some(format!("session paused: {reason}")));
    };

    let mut active = match store.session_environments(id).await {
        Ok(v) => v,
        Err(e) => {
            pause(format!("failed to read session environments: {e:#}"));
            return;
        }
    };
    if let Some(parent_id) = parent {
        let parent_envs = match store.session_environments(parent_id).await {
            Ok(v) => v,
            Err(e) => {
                pause(format!(
                    "failed to read parent session {parent_id} environments: {e:#}"
                ));
                return;
            }
        };
        if !parent_envs.is_empty() {
            if active.is_empty() {
                // §21.1: inherit the parent session's active set by default; never drop guard.
                if let Err(e) = store.set_session_environments(id, &parent_envs).await {
                    pause(format!("failed to persist inherited environments: {e:#}"));
                    return;
                }
                active = parent_envs;
            } else {
                // §21.1: child may only narrow its parent's active environment set.
                let narrowed: Vec<String> = active
                    .iter()
                    .filter(|n| parent_envs.contains(n))
                    .cloned()
                    .collect();
                if narrowed.len() != active.len() {
                    tracing::warn!(
                        session = %id,
                        parent = %parent_id,
                        "clamping child environments to parent subset (narrow-only)"
                    );
                    let effective = if narrowed.is_empty() {
                        parent_envs
                    } else {
                        narrowed
                    };
                    if let Err(e) = store.set_session_environments(id, &effective).await {
                        pause(format!("failed to persist narrowed environments: {e:#}"));
                        return;
                    }
                    active = effective;
                }
            }
        }
    }
    if active.is_empty() {
        tools::spawn_wrap::sync_overlay_cache(id, None);
        return;
    }
    let Some(overlay) = overlay else {
        pause(format!(
            "environment runtime unavailable for active environments [{}]",
            active.join(", ")
        ));
        return;
    };
    if let Err(e) = overlay.session_changed(id, active.clone()).await {
        if let Some(existing) = tools::registry::session_env_paused(id)
            && existing.starts_with("environment ")
        {
            tracing::error!(session = %id, "{existing}");
            tools::spawn_wrap::sync_overlay_cache(id, None);
            return;
        }
        pause(format!(
            "failed to activate environments [{}]: {e:#}",
            active.join(", ")
        ));
        return;
    }
    match overlay.overlay(id).await {
        Ok(Some(ov)) => {
            tools::spawn_wrap::sync_overlay_cache(id, Some(&ov));
        }
        Ok(None) => {
            pause(format!(
                "environment overlay missing after activating [{}]",
                active.join(", ")
            ));
            return;
        }
        Err(e) => {
            pause(format!(
                "failed to fetch overlay for [{}]: {e:#}",
                active.join(", ")
            ));
            return;
        }
    }
    if let Some(reg) = reg {
        let _ = reg.tell(tools::BumpHiddenEpoch).await;
    }
}

/// 232 §21.1 / B9: resolve initial environments against `config_store` (durable projects /
/// workspaces) and persist them into `session_store` (durable or private in-memory store),
/// failing CLOSED (pausing the session and returning `Err`) on any resolve or persistence error.
async fn resolve_and_persist_initial_session_environments(
    config_store: &Store,
    session_store: &Store,
    id: SessionId,
    explicit: Option<&[String]>,
    project: Option<&str>,
    workspace: Option<&str>,
) -> Result<Vec<String>, String> {
    let (active, _available, skipped) =
        match crate::workspaces::resolve_environment_defaults_with_skipped(
            config_store,
            workspace,
            project,
            explicit,
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("resolve session environments: {e:#}");
                tools::registry::set_session_env_paused(id, Some(format!("session paused: {msg}")));
                return Err(msg);
            }
        };
    if !skipped.is_empty() {
        tracing::info!(
            session = %id,
            skipped = ?skipped,
            "initial session creation skipped default environment(s) not defined on this machine"
        );
    }
    if active.is_empty() {
        return Ok(Vec::new());
    }
    if let Err(e) = session_store.set_session_environments(id, &active).await {
        let msg = format!("persist session environments: {e:#}");
        tools::registry::set_session_env_paused(id, Some(format!("session paused: {msg}")));
        return Err(msg);
    }
    Ok(active)
}

/// 232 §21.1 / B9: resolve, persist, and activate initial environments for a newly created
/// session, failing CLOSED (pausing the session and returning `Err`) on any resolve
/// or persistence error.
async fn apply_initial_session_environments(
    store: &Store,
    id: SessionId,
    explicit: Option<&[String]>,
    project: Option<&str>,
    workspace: Option<&str>,
) -> Result<(), String> {
    let active = resolve_and_persist_initial_session_environments(
        store, store, id, explicit, project, workspace,
    )
    .await?;
    if active.is_empty() {
        return Ok(());
    }
    let reg = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR)
        .ok()
        .flatten();
    let overlay = tools::spawn_wrap::env_overlay();
    restore_session_environments_with(store, id, None, reg.as_ref(), overlay.as_deref()).await;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    include!("supervisor/tests_body.rs");
}
