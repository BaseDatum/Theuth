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
    JobExit, JobId, JobKind, Jobs, ListPrompts, ListTools, Notice, REGISTRY_ACTOR, RearmReminder,
    RegisterActivity, RegisterPrompt, RegisterTool, ReminderEvent, RestoreAlwaysAsk,
    RestoreApprovals, RestoreHidden, Risk, SetCap, SetParent, SetPromoteAfter, Settle,
    ToolRegistry,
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
    QuietInput, RedoTurn, ReleaseHeld, RemoveContextNow, ResetRuntimeNow, RestartTurn, ResumedTurn,
    Session, SessionState, SetBudgetNow, SetCompactionOverride, SetMemoryNow, SetPendingEffort,
    SetTalking, SetTitlePin, SetToolsetOverride, SuppressPeerInputs, SwitchModel, TrimTurn,
    UndoTurn, UserInput, WithdrawInput, prompt_blocks, text_of, user_text_of,
};
use crate::peers::{
    ArchiveFinishedSubagentsTool, DiscoverPeersTool, ListModelsTool, Nodes, PeerMessageTool,
    SendMessageTool, SpawnSubagentTool, StopSubagentTool, WaitPeerTool, node_lines,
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
    LoginInfo, Logout, MarkDesk, ModelInfo, NewRootSession, NewSession, OwnerBroadcast,
    OwnerCreateSession, OwnerSendInput, OwnerSteer, OwnerUseSkill, PinSession, PinTitle,
    ProviderInfo, QueueDiscardHeld, QueueReleaseHeld, QueuedInput, ReadSession, Redo,
    RefreshProviderModels, RefreshedModels, Regenerate, RemoveContext, RemoveProvider, RemoveSkill,
    RenameSession, ResetRuntime, ResolveModel, SearchRefresh, SearchSessionPage, SendInput,
    SessionActivity, SessionContextBreakdown, SessionContextView, SessionModel, SessionRead,
    SessionSummary, SetCompactStyle, SetCompaction, SetDeskFallback, SetDeskModel,
    SetDeskSuggestions, SetEffort, SetEscalateModel, SetMaxSalvages, SetMaxToolRounds, SetModel,
    SetPeerChainLimit, SetStreamIdle, SetSubagentModel, SetSubagentTimeout, SetTalk, SetTitleModel,
    SetToolset, SetVisionModel, ShowPrompt, SideCall, SideCallable, SideReply, SkillBody,
    SkillMeta, Steer, TALK_COALESCE_MS, TALK_PARK_CAP_MS, TalkLive, TrimAssistant, Undo, UseSkill,
    UserRenameSession, Withdraw, cost::CallKind, effort_of,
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
pub mod keep_warm;
mod waits;
pub use keep_warm::{KeepWarmSweep, RegisterTaskWakeProbe, TaskWakeProbe};
pub mod watchdog;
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
pub use transfer::{DrainSession, SessionDrainReport};
pub use watchdog::{WatchdogRecovered, WatchdogSweep}; // 139 C
// 109 W3: what a resumed human-wait / peer-wait call asks the supervisor for.
pub(crate) use waits::{ResumeQuestion, ResumeWait, remaining};
// Provider sign-ins run off the mailbox: a sign-in never waits behind slow work.
mod sign_in;
pub(crate) use sign_in::SignIns;
pub use sign_in::oauth_tile_wanted;

// Split by domain (pure move; each module holds its lines verbatim).
mod approvals;
mod children;
mod compact;
mod delivery;
mod desks;
mod jobs;
mod peers;
mod providers;
mod role_models;
mod roster;
mod sessions;
mod settings;
mod skill_ops;
mod startup;
mod streams;
mod turns;

// Every moved item stays reachable at `supervisor::<Name>` (glue only).
pub use children::*;
pub use delivery::*;
#[cfg(not(target_os = "ios"))]
pub(crate) use desks::*;
pub use jobs::*;
pub use peers::*;
pub use providers::*;
pub use role_models::{DeckInvokeSpend, QueryDeckInvokeSpend, local_day_bounds};
pub use roster::*;
pub use sessions::*;
pub use startup::*;
pub(crate) use turns::*;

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
    /// 238: desk parallel stream session → its owner desk session (`row.stream_of`).
    stream_owners: HashMap<SessionId, SessionId>,
    /// Shared live view of child-default inputs so `SpawnSubagentTool::spec_for_session`
    /// resolves the exact same defaults as `Agents::session` without actor round-trips.
    child_defaults: Arc<crate::peers::ChildDefaultsView>,
    /// Desk session → its agent's `suggestions` setting ([`SetDeskSuggestions`]).
    desk_suggestions: HashMap<SessionId, bool>,
    /// Desk session → its agent's usage-limit `fallback:` list ([`SetDeskFallback`]); a native
    /// child of the desk spawned without a `model` starts with the same list.
    desk_fallbacks: HashMap<SessionId, Vec<crate::FallbackModel>>,
    /// 01a25e20-27c3: per-session usage-limit fallback state for ACP desks and children
    /// (and cross-harness transitions): tracks the full `{harness?, model}` list, cursor,
    /// and whether a person explicitly picked the model.
    #[cfg(not(target_os = "ios"))]
    acp_fallbacks: HashMap<SessionId, AcpFallbackState>,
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
    /// Monotonic counter incremented on every `reload_catalog` (256).
    catalog_generation: u64,
    /// Shared single-flight coordinator for live `models.dev` refreshes and file watching (256).
    catalog_refresh: Arc<crate::catalog_refresh::CatalogRefreshCoordinator>,
    /// Test-only URL override for live `models.dev` fetches (`None` in production).
    catalog_url_override: Option<String>,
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
    /// Each signed-in ChatGPT account's (`openai`, `openai-<suffix>`) last live Codex
    /// `/backend-api/codex/models` listing. Dropped on logout / removal.
    codex_models: HashMap<String, Vec<crate::codex_models::CodexModel>>,
    /// Base URL for Codex `/models` discovery (`Some(CODEX_ENDPOINT)` in production;
    /// `None` in unit tests unless a test pins a mock server).
    codex_models_url: Option<String>,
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
    /// 238: session-level parallel stream registry (notice, sibling notes, auto-end)
    /// shared across log-mode chats and user-forked streams.
    pub(crate) streams: crate::streams::StreamRegistry,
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
    /// 01a25c7c-8688: optional `tasks` probe for pending wakes and live task blockers.
    pub(crate) task_wake_probe: Option<Arc<dyn TaskWakeProbe>>,
    /// 249 §8.2: per-deck `invoke` concurrency semaphores (keyed by Deck `SessionId`).
    pub(crate) deck_invoke_sems: HashMap<SessionId, Arc<tokio::sync::Semaphore>>,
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

    /// A boxed future, not an `async fn`: an `async fn` body (and everything it awaits) is compiled
    /// again in every crate that polls it; through this box other crates share one compiled copy.
    fn tell_cancel_with(
        &self,
        keep: Option<String>,
        drain_queue: bool,
        hold_queue: bool,
    ) -> futures::future::BoxFuture<'_, ()> {
        Box::pin(async move {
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
        })
    }

    /// 139 D19: cancel the turn, then stop once the cancel is processed —
    /// never `kill()`, which drops the queued cancel with the mailbox.
    async fn stop(&self) {
        match self {
            Self::Native(a) => {
                let _ = a.tell(crate::loop_::MarkStopping).await;
                transfer::stop_actor(a).await;
            }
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

/// `tell` (internal): the tool registry acknowledged [`RegisterActivity`];
/// from here every invocation/job/command is admitted before it runs, so a
/// zero-entry ledger is evidence (47 §4.2 rule 7). Never certified before.
struct ActivityRegistered;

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

/// XML attribute escape.
fn attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[derive(Clone, Debug)]
struct TrackedTerminal {
    terminal: crate::attach::AttachedTerminal,
    announced: bool,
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

#[cfg(not(target_os = "ios"))]
fn refused(why: impl Into<String>) -> PolishReply {
    PolishReply {
        refused: Some(why.into()),
        ..PolishReply::default()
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

/// The first eight hex digits of a session id, as log lines name a tree.
fn short_id(id: SessionId) -> String {
    id.to_string()[..8].to_owned()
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

/// 183 §6.3: what [`Agents::deliver_step`] leaves to do: nothing, or the network leg to the
/// recipient's owner on another engine.
enum Step {
    Done(Delivered),
    Forward(Delivered, ForwardJob),
    /// A retry of a `request_id` whose network leg is still in flight.
    InFlight(Uuid),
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

/// 200 (D7): the I/O of one member listing, off the mailbox: this engine's own rows that
/// pass the row half, the lineages the policy lacks, their job counts.
struct FullAccessRead {
    rows: Vec<SessionSummary>,
    lineages: Vec<(SessionId, anyhow::Result<store::communication::Lineage>)>,
    counts: HashMap<SessionId, (u16, u16)>,
    details: HashMap<SessionId, tools::SessionWaitingDetails>,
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

/// Short session id for a nameless peer row: the first 8 hex chars.
fn short(id: SessionId) -> String {
    id.to_string().chars().take(8).collect()
}

/// 183 Z3-R2 (M4): the cap a child spawned now gets as its own: the stricter of what the
/// spawner asked for and the spawner's ceiling at that moment (its own, an ancestor's), so it
/// never outlives it uncapped. The registry enforces it on a native child; an external harness
/// reads it as the first line of its brief. A subagent never gets a higher ceiling than its
/// parent unless an owner override allows it (`exceed`): then an explicit request stands.
/// `destructive` is no cap (`None`).
fn child_cap(requested: Option<Risk>, ceiling: Option<Risk>, exceed: bool) -> Option<Risk> {
    let cap = match (requested, ceiling) {
        (Some(a), _) if exceed => Some(a),
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    cap.filter(|c| *c != Risk::Destructive)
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
/// Result of a tool call whose `ChatRole::Tool` row was never persisted before
/// a later assistant message or turn close.
const ORPHANED_TOOL: &str =
    "ERROR: not run: the turn moved on before this tool result was recorded";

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
                mcp_app: None,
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

/// 176 A1: how often idle ACP children are looked for.
#[cfg(not(target_os = "ios"))]
const PARK_EVERY: Duration = Duration::from_secs(60);

/// `tell` (internal, 176 A1): a park round's outcome. A parked child leaves
/// `sessions` (when the entry is still that actor) for `parked`; either way
/// the inputs held meanwhile are replayed — into the live child, or through
/// `session()` into its resume.
#[cfg(not(target_os = "ios"))]
struct ParkRound(Vec<(SessionId, kameo::actor::ActorId, bool)>);

/// genai's Gemini API base URL (on [`crate::backend::GEMINI_API_HOST`]), shown
/// on the built-in `google` row and listed by Refresh.
const GOOGLE_ENDPOINT: &str = "https://generativelanguage.googleapis.com/v1beta/";

use crate::{
    ApplyProviders, ExportProviders, ExportedProviders, ProviderSyncResult, ProviderSyncStatus,
};

impl ModelInfo {
    pub(crate) fn new(provider: &str, m: &models::Model) -> Self {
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
        // Tests point a provider at a mock IdP on loopback; the real table is never touched.
        #[cfg(test)]
        if let Some(p) = crate::login_tile_tests::provider(name) {
            return Ok(p);
        }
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

include!("supervisor/core/mod.rs");
