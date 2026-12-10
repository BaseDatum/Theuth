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

// Split by domain (pure move; each module holds its lines verbatim).
mod turns;
mod sessions;
mod desks;
mod children;
mod delivery;
mod peers;
mod role_models;
mod providers;
mod compact;
mod approvals;
mod jobs;
mod skill_ops;
mod roster;
mod settings;
mod startup;

// Every moved item stays reachable at `supervisor::<Name>` (glue only).
pub(crate) use turns::*;
pub use sessions::*;
pub use children::*;
pub use delivery::*;
pub use peers::*;
pub use providers::*;
pub use jobs::*;
pub use roster::*;
pub use startup::*;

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

/// The refusal for every `Session`-only command on an ACP child.
const NOT_NATIVE: &str = "not available for an external harness";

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

/// `tell` (internal): the tool registry acknowledged [`RegisterActivity`];
/// from here every invocation/job/command is admitted before it runs, so a
/// zero-entry ledger is evidence (47 §4.2 rule 7). Never certified before.
struct ActivityRegistered;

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

fn wake_default() -> bool {
    true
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

/// The bus subscriber that feeds [`CellJobs`], so the supervisor itself stays off the
/// busy `JobEvent` stream (finished jobs reach it through `Settle`), while forwarding
/// low-frequency non-cell `Started`/`Finished` edges for display activity updates.
#[derive(kameo::Actor)]
struct CellJobWatch {
    cell_jobs: Arc<CellJobs>,
    agents: kameo::actor::WeakActorRef<Agents>,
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

impl Agents {
    /// The network module settles exported tasks only from an idle session
    /// with no ledger activity, never from `TurnFinished` alone (50 §6.3).
    async fn idle_check(&mut self, session: SessionId) {
        if self.ledger.activity(session).is_none() {
            self.network_session_idle(session).await;
        }
    }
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

#[derive(Clone, Debug)]
struct TrackedTerminal {
    terminal: crate::attach::AttachedTerminal,
    announced: bool,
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
/// 194: `agent.vision_effort`.
const VISION_EFFORT: RoleEffortKey = ("agent", "vision_effort", |r| &mut r.vision);
/// 194: `agent.escalate_effort`.
const ESCALATE_EFFORT: RoleEffortKey = ("agent", "escalate_effort", |r| &mut r.escalate);
/// 239: `agent.approval_effort`.
const APPROVAL_EFFORT: RoleEffortKey = ("agent", "approval_effort", |r| &mut r.approval);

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

impl Agents {
    /// 194 D4b: `effort` against the catalog entry `model` resolves to
    /// (`None`, or an unknown id: only that the word is an effort).
    fn check_effort(&self, model: Option<&str>, effort: &str) -> Result<(), String> {
        let known = model.and_then(|m| self.catalog.resolve(m, &*self.configured).ok());
        crate::endless::pump::check_effort(known.as_ref().and_then(|r| r.model.as_ref()), effort)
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

/// 238 D9: a desk stream (`SessionKind::Stream`) shares its parent desk's
/// subagent depth budget (`depth.saturating_sub(1)`).
pub(crate) fn effective_depth(depth: u8, kind: SessionKind) -> u8 {
    if kind == SessionKind::Stream {
        depth.saturating_sub(1)
    } else {
        depth
    }
}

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

/// 200 (D7): the I/O of one member listing, off the mailbox: this engine's own rows that
/// pass the row half, the lineages the policy lacks, their job counts.
struct FullAccessRead {
    rows: Vec<SessionSummary>,
    lineages: Vec<(SessionId, anyhow::Result<store::communication::Lineage>)>,
    counts: HashMap<SessionId, (u16, u16)>,
    details: HashMap<SessionId, tools::SessionWaitingDetails>,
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

/// 176 A1: how often idle ACP children are looked for.
#[cfg(not(target_os = "ios"))]
const PARK_EVERY: Duration = Duration::from_secs(60);

/// `tell` (internal, 176 A1): a park round's outcome. A parked child leaves
/// `sessions` (when the entry is still that actor) for `parked`; either way
/// the inputs held meanwhile are replayed — into the live child, or through
/// `session()` into its resume.
#[cfg(not(target_os = "ios"))]
struct ParkRound(Vec<(SessionId, kameo::actor::ActorId, bool)>);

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

use crate::{
    ApplyProviders, ExportProviders, ExportedProviders, ProviderSyncResult, ProviderSyncStatus,
};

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

