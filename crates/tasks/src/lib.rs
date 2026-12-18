//! Tasks plugin (design doc 67 §7): the task record, its states, wakes with
//! coalescing and no-progress back-off, checkout and disposition, the
//! field-level event log. Schedules that name an agent create tasks through
//! [`schedule::TaskCreator`] (67 §7.4); wakes reach an agent's desk through a
//! [`DeskRouter`] the roster registers.
//!
//! Public surface consumed by other plugins:
//! - commands on the [`TASKS_ACTOR`] actor ([`Tasks`]): [`ListTasks`],
//!   [`GetTask`], [`TaskBlocks`], [`CreateTask`], [`UpdateTask`], [`MoveTask`], [`CommentTask`],
//!   [`TaskEvents`], [`CheckoutTask`], [`PlaceTask`], [`Escalate`],
//!   [`AwaitDecision`], [`AnswerDecision`], [`LeaveDecision`], [`Mention`], [`MarkAnswered`],
//!   [`GetPacket`], [`ListPackets`], [`EffectiveReviewer`], [`ReviewPacket`],
//!   [`NoteDisposition`], [`EpisodeClosing`], [`FinishWake`], [`ReleaseClaims`],
//!   [`WriteBudgetOf`], [`MoveHome`], [`HomesOffline`], [`EnginesWith`], [`RegisterDeskRouter`]
//! - trait [`DeskRouter`] (the roster implements it)
//!
//! The rules live in [`ledger`]; this file is the actor around them.

/// Hub RPC methods and typed clients.
pub mod rpc_hub;

/// Assemble this plugin's RPC methods.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::merge_described([
        rpc_hub::rpc_module(server.clone()),
        graph::rpc::rpc_module(server),
    ])
    .expect("tasks RPC composition")
}

pub mod activity;
pub mod config;
pub mod cost;
pub mod escalate;
pub mod graph;
pub mod items;
pub mod keys;
pub mod ledger;
pub mod packet;
pub mod place;
pub mod project_tools;
pub mod rank;
pub mod rpc_support;
pub mod store;
pub mod thread;
pub mod tools;
pub mod types;

use std::collections::HashSet;
use std::convert::Infallible;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;

use kameo::actor::{Actor, ActorRef, Spawn, WeakActorRef};
use kameo::error::{ActorStopReason, PanicError};
use kameo::message::{Context, Message};
use kameo::reply::DelegatedReply;
use runtime::Runtime;
use serde::{Deserialize, Serialize};

pub use config::{GraphsConfig, TasksConfig};
pub use graph::rpc::GraphsApiClient;
pub use graph::{
    ApproveGraph, DiscardGraph, DraftGraph, GRAPHS_ACTOR, GetGraph, GraphChanged, GraphDetail,
    GraphDiscardResult, GraphDraftResult, GraphStatus, GraphSummary, GraphVersionMeta, Graphs,
    ListGraphs, ResolveGraphForFiling, ResolvePinnedGraph, ResolvedGraph,
};
pub use types::{
    ACCENTS, Checkout, CrossItemEdge, Disposition, DoneBecause, Item, ItemChangeKind, ItemChanged,
    ItemCounts, ItemCreate, ItemDep, ItemEvent, ItemFilter, ItemId, ItemPatch, ItemStatus,
    ItemWaiting, Owner, Priority, ResolvedKey, StageTree, StageVerdict, StaleDoingTask, Task,
    TaskChangeKind, TaskChanged, TaskCost, TaskCostFlag, TaskCreate, TaskEvent, TaskFilter, TaskId,
    TaskPatch, TaskState, UserDecision, Wake, WakeComment, WakeReason, parse_accent,
};

/// Registry name of the [`Tasks`] actor.
pub const TASKS_ACTOR: &str = "tasks";

/// Sqlite file under `data_dir` (67 §7).
pub const DB: &str = "tasks.sqlite";

/// Wake dispatch cadence (67 §7.3; a hub duty, 67 §4.4).
pub const DISPATCH_EVERY: Duration = Duration::from_secs(5);
/// Orphan sweep cadence (67 §7.5).
pub const SWEEP_EVERY: Duration = Duration::from_secs(30);

/// 207: blocker prefix of a decision the user left to the agent: `left:decision:<id>`.
pub const LEFT_PREFIX: &str = "left:";
/// 207: what a live `escalate` returns when the user leaves its decision (`decision: <this>`).
pub const LEFT_ANSWER: &str = "left to you — the user chose not to decide. Pick the option you would recommend, record it with task_note, and continue.";

/// How a wake reaches an agent: the roster owns desks, the tasks plugin owns
/// wakes, so the roster registers one of these with [`RegisterDeskRouter`].
/// The defaulted directory methods let tests and minimal hosts omit roster
/// state; caller resolution fails closed (unknown sessions never default to
/// `"user"`).
#[async_trait::async_trait]
pub trait DeskRouter: Send + Sync {
    /// The desk session of `agent` (name without `agent:`), if it has one open.
    fn desk_for(&self, agent: &str) -> Option<String>;
    /// Whether `session` is the root `theuth` desk itself (not a subagent, forked stream,
    /// or another agent's desk). Defaults to matching `desk_for("theuth")`.
    fn is_root_theuth_desk(&self, session: &str) -> bool {
        self.desk_for("theuth").as_deref() == Some(session)
    }
    /// Deliver `wake` (with its task, when it names one) to `agent`'s desk as
    /// one input; opens the desk when needed. The desk reads the thread
    /// (`task.thread`) for what is new.
    async fn deliver(&self, agent: &str, wake: &Wake, task: Option<&Task>) -> anyhow::Result<()>;
    /// `agent`'s `reports_to` as an agent name; `None` = the user (67 §11).
    fn manager_of(&self, agent: &str) -> Option<String> {
        let _ = agent;
        None
    }
    /// The agent whose desk, stream, or work session `session` is; `None` when
    /// `session` is not a roster agent session (does NOT imply `"user"`).
    fn agent_for(&self, session: &str) -> Option<String> {
        let _ = session;
        None
    }
    /// Positive check for whether `session` is an owner's own interactive root
    /// chat. `Some(true)` = owner chat (`"user"`), `Some(false)` = definitely
    /// not an owner chat, `None` = defer to the live `agent::Agents` actor
    /// (`agent::IsOwnerChat`), which fails closed (`false`) if unavailable.
    async fn is_owner_chat(&self, session: &str) -> Option<bool> {
        let _ = session;
        None
    }
    /// Explicit schedule identity for a schedule-run session without `agent:`.
    /// `Some(name)` resolves as `schedule:<name>`; `None` defers to the live
    /// `schedule::Schedule` actor (`schedule::ScheduleFor`).
    async fn schedule_for(&self, session: &str) -> Option<String> {
        let _ = session;
        None
    }
    /// Explicit Deck identity for a Deck script runtime session.
    /// `Some(deck_id)` resolves as `deck:<deck_id>`; `None` defers to the
    /// process-wide Deck session registry (`tools::seat::deck_for_session`).
    async fn deck_for(&self, session: &str) -> Option<String> {
        let _ = session;
        None
    }
    /// Every agent name, for explicit `@name` mentions in comments (67 §7.3; only `@name` wakes an agent).
    fn agents(&self) -> Vec<String> {
        Vec::new()
    }
    /// `agent`'s `tools` ceiling from its file (`read_only` | `mutating` |
    /// `destructive`); `None` when unknown. Placement (67 §8): a `read_only`
    /// agent's tasks run on the native harness, which enforces it.
    fn tools_of(&self, agent: &str) -> Option<String> {
        let _ = agent;
        None
    }
    /// 243 D6: graph roles declared by `agent` (`roles:` in `agents/<name>.md`,
    /// or `roster.theuth.roles` for `theuth`); empty when unknown or none.
    fn roles_of(&self, agent: &str) -> Vec<String> {
        let _ = agent;
        Vec::new()
    }
    /// The engine `agent`'s work must run on (79 §4.9, its `runs_in`):
    /// `Ok(None)` = unpinned; `Ok(Some(pin))` = place there or nowhere;
    /// `Err(blocker)` = pinned but the engine cannot take work now — the
    /// task is set `blocked` on `blocker` (`sandbox:<name>`) and the roster
    /// clears it when the sandbox is ready.
    async fn pin_of(&self, agent: &str) -> Result<Option<place::Pin>, String> {
        let _ = agent;
        Ok(None)
    }
    /// 179 D3: `agent`'s file says `paused: true`. Its wakes are raised but
    /// never claimed or attempted while it is (no back-off accrues), the
    /// sweep leaves its checkouts alone, and a routine's fire is skipped.
    fn is_paused(&self, agent: &str) -> bool {
        let _ = agent;
        false
    }
    /// 182 D8: the engines (mesh ids) whose roster has `agent`, from the
    /// replicated per-engine agent list; empty when unknown.
    async fn engines_with(&self, agent: &str) -> Vec<String> {
        let _ = agent;
        Vec::new()
    }
    /// 182 S1: this engine's roster has `agent` (theuth is everywhere):
    /// `Some(false)` — no file for it here, a wake for it is not delivered
    /// here; `None` — its file here is momentarily invalid (an edit in flight).
    fn has_agent(&self, agent: &str) -> Option<bool> {
        let _ = agent;
        Some(true)
    }
    /// 238 S7/S8: maximum concurrent streams for `agent` (`>= 1`).
    /// Returns `1` unless the agent's desk runs in `log` memory mode and `streams > 1`.
    fn streams_cap(&self, agent: &str) -> usize {
        let _ = agent;
        1
    }
    /// 238: canonical desk session id for `session` (`Some(desk_id)` for a desk stream,
    /// `None` otherwise). Used to attribute cross-task `write_budget` to the desk.
    fn desk_of_session(&self, session: &str) -> Option<String> {
        let _ = session;
        None
    }
    /// 238: deliver `wake` and return the concrete session id that accepted it (e.g. a newly
    /// forked stream id or the checked-out task's holder), or `None` to keep `desk_for(agent)`.
    async fn deliver_routed(
        &self,
        agent: &str,
        wake: &Wake,
        task: Option<&Task>,
    ) -> anyhow::Result<Option<String>> {
        self.deliver(agent, wake, task).await.map(|()| None)
    }
    /// Deliver `wake` with any new comments carried by a `comment` wake.
    async fn deliver_with_comments(
        &self,
        agent: &str,
        wake: &Wake,
        task: Option<&Task>,
        comments: &[WakeComment],
    ) -> anyhow::Result<Option<String>> {
        let _ = comments;
        self.deliver_routed(agent, wake, task).await
    }
}

/// `ask` → `()`: the roster hands over its router once it is up. Replaces any earlier one.
pub struct RegisterDeskRouter(pub Arc<dyn DeskRouter>);

/// `tell` / `ask` → `()`: attach or replace the per-task cost rollup provider.
pub struct RegisterCostProvider(pub Arc<dyn cost::CostProvider>);

/// `ask` → `Result<Vec<Task>, String>`: tasks matching `filter`, by project then oldest first.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ListTasks(pub TaskFilter);

/// `ask` → `Result<Task, String>` with `blocks` filled. `Err("no such task")`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetTask(pub TaskId);

/// `ask` → `Result<Item, String>`: create an item (or return/auto-create Upkeep if named `"Upkeep"`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateItem {
    /// Item input.
    pub input: ItemCreate,
    /// `agent:<name>` | `user` | `system`.
    pub actor: String,
}

/// `ask` → `Result<Item, String>`: update editable fields of an item (computed status is never set by hand).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpdateItem {
    /// Which item.
    pub id: ItemId,
    /// Fields to change.
    pub patch: ItemPatch,
    /// `agent:<name>` | `user` | `system`.
    pub actor: String,
}

/// `ask` → `Result<Item, String>`: one hydrated item with ordered tasks, counts, `waiting_on_you`,
/// `cross_item_edges`, and item-level `events`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetItem(pub ItemId);

/// `ask` → `Result<Vec<Item>, String>`: hydrated items matching `filter`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ListItems(pub ItemFilter);

/// `ask` → `Result<std::collections::BTreeMap<String, ResolvedKey>, String>`: batch-resolve
/// human-readable task/item keys (used for UI linkification). Unknown keys are omitted.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ResolveKeys(pub Vec<String>);

/// `tell` / `ask` → `Result<(), String>`: mirror a project's edited key into `tasks.sqlite`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncProjectKey {
    /// Project name.
    pub project: String,
    /// Validated short key (`[A-Z][A-Z0-9]{0,5}`).
    pub key: String,
}

/// `ask` → `Result<Option<String>, String>`: read a task's thread markdown,
/// optionally limiting to entries at or after `since_ms`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadTaskThread {
    /// Which task.
    pub id: TaskId,
    /// Optional lower bound (ms since epoch, inclusive).
    pub since_ms: Option<u64>,
}

/// `ask` → `Result<Vec<ledger::Waiting>, String>`: 132 D5 — decisions and
/// reviews addressed to the user on tasks in the actor's reporting line
/// (every task for the user), oldest first.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WaitingOnUser(pub String);

/// `ask` → `Result<Vec<TaskId>, String>`: tasks whose `blockers` name this one.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskBlocks(pub TaskId);

/// `ask` → `Result<Vec<Task>, String>`: tasks whose `parent` is this one, oldest first.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskChildren(pub TaskId);

/// `ask` → `Result<Task, String>`: create, log, wake the owner (`assigned`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateTask {
    /// The input.
    pub input: TaskCreate,
    /// `agent:<name>` | `user` | `system`: who is creating.
    pub created_by: String,
    /// Session doing it, for the event log and the cross-task write cap.
    pub session: Option<String>,
}

/// `ask` → `Result<Task, String>`: apply `patch`, guard transitions, log, wake
/// whoever the change concerns. `Err("no such task" | "conflict: …" |
/// "done needs a reviewer…" | "tasks.cross_task_write_cap: …" (a hired agent's
/// session past its cap outside its reporting line, 99) | "superseded: …" |
/// "blockers would form a cycle: …")`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpdateTask {
    /// Which.
    pub id: TaskId,
    /// What.
    pub patch: TaskPatch,
    /// `agent:<name>` | `user` | `system`.
    pub actor: String,
    /// Session doing it.
    pub session: Option<String>,
}

/// `ask` → `Result<Task, String>`: `task_move` — a state change on the caller's
/// intent, guarded like [`UpdateTask`]: the user may move a task to any other
/// state (reopening a done or cancelled one included); an agent follows the
/// transition table (backlog ↔ todo, → cancelled, review → done | todo …) and
/// `Err` names its allowed targets. `note` is appended to the thread as a comment.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MoveTask {
    /// Which.
    pub id: TaskId,
    /// Where to.
    pub state: TaskState,
    /// Why, for the thread.
    pub note: Option<String>,
    /// The verdict a move to `done` records (70 DESK-PROTOCOL); `None` from an agent is refused.
    #[serde(default)]
    pub done_because: Option<DoneBecause>,
    /// 132 D3: with `done` on a review that offered next moves, the index of the pick.
    #[serde(default)]
    pub next: Option<u32>,
    /// `agent:<name>` | `user` | `system`.
    pub actor: String,
    /// Session doing it.
    pub session: Option<String>,
}

/// `ask` → `Result<Task, String>`: `task_reassign` (70 DESK-PROTOCOL 1) — the
/// owner hands the task to `to` with a reason; the thread says
/// `reassigned to <to>: <why>` and `to` is woken `reassigned`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReassignTask {
    /// Which.
    pub id: TaskId,
    /// New owner.
    pub to: Owner,
    /// The fit: why `to` is the one.
    pub why: String,
    /// `agent:<name>` | `user` | `system`.
    pub actor: String,
    /// Session doing it.
    pub session: Option<String>,
}

/// `ask` → `Result<(), String>`: append to the thread; a comment wakes the
/// owner (`comment`), a progress note wakes nobody and refreshes the checkout.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommentTask {
    /// Which.
    pub id: TaskId,
    /// Markdown.
    pub text: String,
    /// `true` = progress note (67 §7.5).
    pub progress: bool,
    /// `agent:<name>` | `user` | `system`.
    pub actor: String,
    /// Session doing it.
    pub session: Option<String>,
}

/// `ask` → `Result<Option<WriteBudget>, String>`: where a caller stands
/// against the cross-task write cap (99 D6); `None` = uncapped (the user,
/// `system` or theuth's desk).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WriteBudgetOf {
    /// The caller's actor text (as from `CallerOf`).
    pub actor: String,
    /// The calling session.
    pub session: String,
}

/// A capped session's standing against the cross-task write cap (99 D6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteBudget {
    /// Distinct tasks outside the agent's line written to within the window.
    pub used: u32,
    /// `tasks.cross_task_write_cap`.
    pub cap: u32,
    /// `tasks.cross_task_write_window_secs`; `0` = the session's lifetime.
    pub window_secs: u64,
}

/// `ask` → `Result<Vec<TaskEvent>, String>`: the field-level log, oldest first.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskEvents(pub TaskId);

/// `ask` → `Result<ledger::TaskListPage, String>`: visibility-filtered `task_list` query.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueryTaskList {
    /// Query filters and limit.
    pub query: ledger::TaskListQuery,
    /// Calling actor (`user`, `agent:<name>`, `system`).
    pub actor: String,
}

/// `ask` → `Result<ledger::TaskEventsPage, String>`: visibility-filtered `task_events` query.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueryTaskEvents {
    /// Query scope, filters and limit.
    pub query: ledger::TaskEventsQuery,
    /// Calling actor (`user`, `agent:<name>`, `system`).
    pub actor: String,
}

/// `ask` → `Result<Task, String>`: `task_checkout` (67 §7.2, §7.5).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckoutTask {
    /// Which.
    pub id: TaskId,
    /// The work session taking it.
    pub session: String,
    /// `agent:<name>` | `user`.
    pub actor: String,
}

/// `ask` → `Result<Task, String>`: `task_place` — record `where`/`harness` and the reason (67 §8).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlaceTask {
    /// Which.
    pub id: TaskId,
    /// Engine.
    pub where_: Option<String>,
    /// Harness.
    pub harness: Option<String>,
    /// One line, into the thread.
    pub reason: String,
    /// Who.
    pub actor: String,
    /// Session.
    pub session: Option<String>,
}

/// `ask` → `Result<String, String>`: `escalate` (67 §11); the `decision:<id>` blocker.
/// With a `summary` and a `board` (both required when the manager is the user,
/// 101 D1/R1) the request is stored as a `decision:<id>` packet.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Escalate {
    /// Which.
    pub task: TaskId,
    /// The question.
    pub question: String,
    /// Markdown: what the decision is about (101 §3).
    pub summary: Option<String>,
    /// The decision mini-board's document id (101 R1).
    pub board: Option<String>,
    /// Options.
    pub options: Vec<packet::PacketOption>,
    /// Index into `options`.
    pub recommended: Option<u32>,
    /// Where to look.
    pub pointers: Vec<packet::Pointer>,
    /// Forwarding (103 F1/F2): the manager's view.
    pub recommendation: Option<packet::Recommendation>,
    /// A bundle (103 F3).
    pub items: Vec<packet::Item>,
    /// The cost of a wrong answer (132 D2); required when the user decides.
    pub if_wrong: Option<String>,
    /// 248 §6.2: consequence of picking the affirmative / first option.
    #[serde(default)]
    pub if_yes: Option<String>,
    /// 248 §6.2: consequence of declining / picking the alternative.
    #[serde(default)]
    pub if_no: Option<String>,
    /// Who.
    pub actor: String,
    /// Session.
    pub session: Option<String>,
}

/// `ask` → `Result<Option<Packet>, String>`: one packet by key (`decision:<id>` | `review:<task>`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetPacket(pub String);

/// `ask` → `Result<Vec<Packet>, String>`: every packet of these tasks, newest first.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ListPackets(pub Vec<TaskId>);

/// `ask` → `Result<Owner, String>`: who would review `id` if it went to review
/// now — `reviewer` when given, else the task's, else the owner's manager
/// (101 D1: the tools refuse a hand-over to the user without a packet).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EffectiveReviewer {
    /// Which.
    pub id: TaskId,
    /// The reviewer the call names, if any.
    pub reviewer: Option<Owner>,
}

/// `ask` → `Result<Packet, String>`: store (replace) the `review:<task>` packet
/// and write the `**review requested**` thread block (101 D3).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewPacket {
    /// Which.
    pub id: TaskId,
    /// Markdown.
    pub summary: String,
    /// The review mini-board's document id (101 R1).
    pub board: Option<String>,
    /// Where to look.
    pub pointers: Vec<packet::Pointer>,
    /// Claimed status against `done_when`.
    pub checks: Vec<packet::Check>,
    /// 132 D3: the next moves after approval (≤ 4); `recommended` indexes them.
    #[serde(default)]
    pub options: Vec<packet::PacketOption>,
    /// Index into `options`.
    #[serde(default)]
    pub recommended: Option<u32>,
    /// The cost of a wrong call (132 D2), optional on a review.
    #[serde(default)]
    pub if_wrong: Option<String>,
    /// Who.
    pub actor: String,
}

/// `ask` → `Result<(), String>`: 101 R2 — `board` exists, is a board document
/// and carries the skeleton of `kind` ([`packet::check_board`]); the tools run
/// it for the user audience before any write.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckBoard {
    /// Decision or review skeleton.
    pub kind: packet::PacketKind,
    /// The board document id.
    pub board: String,
}

/// `ask` → `Result<(), String>`: a chat message into the task's thread
/// (67 §4.6) — a comment by `actor` and a `mention` wake for the owner.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Mention {
    /// Which.
    pub id: TaskId,
    /// The message.
    pub text: String,
    /// Who (`user` for a chat).
    pub actor: String,
    /// Session, when one.
    pub session: Option<String>,
}

/// `ask` → `Result<bool, String>`: mark chat message `(sender, timestamp)`
/// answered (67 §4.7); `true` when this engine was first.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarkAnswered {
    /// Channel-side sender key.
    pub sender: String,
    /// Channel-side message timestamp.
    pub timestamp: u64,
}

/// `ask` → `Result<(), String>`: `decide` (67 §11) — answer the
/// `decision:<id>` some task is blocked on; the owner is re-woken.
/// `Err("no task is blocked on …")`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AnswerDecision {
    /// `decision:<id>`.
    pub decision: String,
    /// The answer.
    pub answer: String,
    /// Who.
    pub actor: String,
    /// Session.
    pub session: Option<String>,
}

/// 207: `ask` → `Result<LeftDecision, String>`: the user leaves `decision` to its task's owner. Never wakes anyone.
/// `Err("no task is blocked on …")` when no task carries the blocker.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LeaveDecision {
    /// `decision:<id>`.
    pub decision: String,
    /// Who (`rpc_core::Client::actor`).
    pub actor: String,
}

/// 207: whether an `escalate` was still waiting live for the answer.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, kameo::Reply)]
pub struct LeftDecision {
    /// An `escalate` was waiting live and now returns [`LEFT_ANSWER`].
    pub live: bool,
}

/// `ask` → `Option<String>`: the answer to `decision` within `wait`, else
/// `None` (the task stays parked; the answer re-wakes the owner).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AwaitDecision {
    /// `decision:<id>`.
    pub decision: String,
    /// Live wait.
    pub wait: Duration,
}

/// `ask` → `Result<(), String>`: a disposition that changes no field
/// (`continuing:<by>`, `delegated:<child>`), recorded for [`EpisodeClosing`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NoteDisposition {
    /// Which.
    pub id: TaskId,
    /// `continuing:<by>` | `delegated:<child>`.
    pub text: String,
    /// Who.
    pub actor: String,
    /// Session.
    pub session: Option<String>,
}

/// `ask` → `Result<Vec<TaskId>, String>`: the roster is about to close
/// `agent`'s desk `session` (67 §7.3 last rule): its claimed wakes are
/// released for the next episode; every `doing` task checked out by it or
/// its children with no `continuing` disposition is `blocked: no
/// continuation` and the manager is woken. Replies with the tasks it blocked.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EpisodeClosing {
    /// Agent name.
    pub agent: String,
    /// Desk session id.
    pub session: String,
}

/// `ask` → `Result<Wake, String>`: raise an engine-generated wake (for example
/// `WakeReason::Anomaly` on a manager's desk) and trigger an immediate dispatch pass.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RaiseWake {
    /// Bare agent name to wake.
    pub agent: String,
    /// Optional task the wake refers to (`None` for team-health anomaly wakes).
    pub task: Option<TaskId>,
    /// Wake reason.
    pub reason: WakeReason,
    /// Optional explicit coalescing key; defaults to [`Wake::key_of`].
    pub key: Option<String>,
    /// Optional body payload carried on the wake.
    pub body: Option<String>,
    /// Optional timestamp override (ms since epoch); defaults to current wall clock.
    pub now_ms: Option<u64>,
}

/// `ask` → `Result<Vec<Wake>, String>`: all currently queued/claimed wakes, oldest first.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct ListWakes;

/// `ask` → `Result<std::collections::HashMap<String, Vec<StaleDoingTask>>, String>`:
/// `doing` tasks owned by an agent whose last progress note or event is at least
/// `stale_ms` old at `now_ms`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct StaleDoing {
    /// Reference time (ms since epoch).
    pub now_ms: u64,
    /// Staleness threshold (ms).
    pub stale_ms: u64,
}

/// `tell`: the desk turn that took this wake is over — the roster judged it
/// handled, or blocked the task (STALE-WAKE-DESKS). The row is deleted
/// whether or not the agent wrote the task.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FinishWake(pub Wake);

/// `tell`: a desk (re)opened on this session (STALE-WAKE-DESKS: desks are
/// reused across restarts); wakes still claimed by it belong to a turn that
/// no longer runs and are released for dispatch.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseClaims(pub String);

/// 238: `tell`: a parallel stream session closed (or was found orphaned on boot);
/// release its claimed wakes and fence any `Doing` task checkout it still holds
/// unless its last disposition names a live `continuing:session:<X>` child.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseStream(pub String);

/// Like [`ReleaseStream`], with the caller's precomputed set of currently live
/// session ids (so `Roster` checks `Agents` off the `Tasks` mailbox).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseStreamLive {
    /// Closed stream session id.
    pub session: String,
    /// Currently live session ids that should keep a `continuing:session:<id>` checkout unfenced.
    pub live_sessions: HashSet<String>,
}

/// `tell`: a subagent session named in `continuing:session:<child>` finished
/// with a final report; wake the task's owner desk for that task.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContinuingChildFinished {
    /// Child session id.
    pub child: String,
    /// Optional short summary of the final report for the task thread.
    pub summary: Option<String>,
}

/// `tell`: a subagent session named in `continuing:session:<child>` ended
/// without a final report, died, or was deleted; run the deferred fence and
/// queue a `Resume` wake.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContinuingChildFailed {
    /// Child session id.
    pub child: String,
    /// Optional reason detail for the thread note.
    pub reason: Option<String>,
}

/// `tell`: a backstop reminder fired on `session`; run the deferred fence and
/// queue a `Resume` wake for any `Doing` task whose `continuing:` disposition
/// names `reminder:<reminder_id>`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContinuingReminderFired {
    /// Session that owned the reminder.
    pub session: String,
    /// Reminder id (e.g. `r3`).
    pub reminder_id: String,
}

/// `tell` (179 D3): `agent` was un-paused — its wakes' back-off is cleared
/// and a dispatch pass runs now.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Unpaused(pub String);

/// `ask` → `u32` (179 D9): `agent`'s unclaimed wakes — `N wakes held`
/// while it is paused.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeldWakes(pub String);

/// 238 D11: `ask` → `bool`: whether any unclaimed wake exists for a task
/// currently checked out by `session`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HasHeldWakes {
    /// Bare agent name.
    pub agent: String,
    /// Checkout session id.
    pub session: String,
}

/// `ask` → `Option<Wake>` (179 D2): the wake this desk session holds
/// claimed — the one its suspended turn serves.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClaimedWake(pub String);

/// `ask` → `bool` (179 D5): the router says `agent` is paused.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IsPaused(pub String);

/// `ask` → `bool`: the router says `agent` exists (true when no router is registered yet).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HasAgent(pub String);

/// `ask` → `Vec<String>` (XTICK): the router's [`DeskRouter::engines_with`];
/// empty before the roster registered it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnginesWith(pub String);

/// `tell`: the desk turn that took this wake did not yield (a cancel, a
/// timeout, a provider error — WAKE-LIVE-CHILD D2): the claim is released so
/// the wake is delivered again, not before `min_backoff_ms`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseWake {
    /// The wake, as delivered.
    pub wake: Wake,
    /// Floor on the re-delivery back-off (ms).
    pub min_backoff_ms: u64,
    /// Why the turn did not yield (e.g. `"turn error"`, `"turn timed_out"`, `"turn cancelled"`).
    #[serde(default)]
    pub reason: Option<String>,
}

/// `tell`: a desk's turn parked on a provider usage limit; hold wakes for
/// `agent` until `resume_at_ms` so the desk isn't re-woken into the same limit.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HoldDeskUntil {
    /// Agent name.
    pub agent: String,
    /// Unix milliseconds when the parked turn will resume.
    pub resume_at_ms: u64,
}

/// `tell`: a desk's parked turn resumed or ended; lift any usage-limit wake hold.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClearDeskHold(pub String);

/// `ask` → `Result<Task, String>`: the 67 §7.3 rule on one task (70
/// DESK-PROTOCOL: a desk turn nudged once and still not moving it) —
/// `blocked: no continuation`, `why` in the thread, the agent's manager woken.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NoContinuation {
    /// Which.
    pub id: TaskId,
    /// Whose desk failed to move it.
    pub agent: String,
    /// The thread line.
    pub why: String,
}

/// Like [`NoContinuation`], carrying the caller's precomputed set of currently
/// live session ids (so `Roster` checks `Agents` off the `Tasks` mailbox).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NoContinuationLive {
    /// Which.
    pub id: TaskId,
    /// Whose desk failed to move it.
    pub agent: String,
    /// The thread line.
    pub why: String,
    /// Currently live session ids that keep a `continuing:session:<id>` row from blocking.
    pub live_sessions: HashSet<String>,
}

/// `ask` → `Result<Task, String>`: 182 D10 `task_move_home` — the task lives
/// on engine `to` (a mesh id) from now on ([`ledger::Ledger::move_home`]).
/// The RPC checks first (`check_only`), then moves a live checkout session
/// (181 `session_move`), then moves the task (`session_moved`: that session
/// continues the checkout there — 182 S4).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MoveHome {
    /// The task.
    pub id: TaskId,
    /// Target engine id.
    pub to: String,
    /// `user` | `agent:<name>`.
    pub actor: String,
    /// The calling session (an agent's: the cross-task write cap).
    #[serde(default)]
    pub session: Option<String>,
    /// Only check the move would be accepted; change nothing.
    #[serde(default)]
    pub check_only: bool,
    /// The checkout's session was moved to `to` first: it keeps the checkout.
    #[serde(default)]
    pub session_moved: bool,
}

/// `ask` → `Result<Vec<HomeOffline>, String>`: 182 D9 — paired engines
/// unreachable for `tasks.home_offline_ask_secs` with tasks waiting on them.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct HomesOffline;

/// 182 D9: one offline engine and the tasks that wait for it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HomeOffline {
    /// Engine id.
    pub engine: String,
    /// Its display name.
    pub name: String,
    /// ms since epoch: first seen unreachable by this engine.
    pub since_ms: u64,
    /// Agent-owned tasks homed there in todo / doing, or blocked with a wake pending.
    pub tasks: Vec<Task>,
}

/// `ask` → `Result<MovedHome, String>`: 182 D9 "Move them to <this
/// engine>" — every task waiting on engine `from` moves to `to`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MoveWaiting {
    /// The offline home (engine id).
    pub from: String,
    /// Target engine id.
    pub to: String,
    /// `user` | `agent:<name>`.
    pub actor: String,
}

/// 182 D9: what [`MoveWaiting`] did.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MovedHome {
    /// The tasks moved.
    pub moved: Vec<TaskId>,
    /// `<title>: <why>` for each one that could not move (its agent is not there).
    pub refused: Vec<String>,
}

/// `ask` → `Result<String, String>`: [`schedule::TaskCreator`] behind the actor.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateForSchedule {
    /// Schedule name.
    pub schedule: String,
    /// Fire time.
    pub fire_ms: u64,
    /// Owner agent.
    pub agent: String,
    /// Brief.
    pub prompt: String,
    /// Project label.
    pub project: Option<String>,
}

/// `ask` → `Result<(), String>`: the schedule's `until` passed; its open tasks are done (67 §7.4).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CloseForSchedule {
    /// Schedule name.
    pub schedule: String,
    /// Why.
    pub why: String,
}

/// Internal `tell`: one dispatch pass.
#[derive(Clone, Copy, Debug)]
struct Dispatch;

/// Internal `tell`: one orphan sweep.
#[derive(Clone, Copy, Debug)]
struct Sweep;

/// Internal `tell`: a sweep's probe answers came back; apply them.
struct SweepProbed {
    reachable: Option<HashSet<String>>,
    peers: Vec<(String, String, bool)>,
    probed: std::collections::HashMap<TaskId, ledger::Probed>,
}

/// Internal `ask`: [`EpisodeClosing`] with the desk's children resolved.
struct EpisodeSessionsClosing {
    agent: String,
    sessions: Vec<String>,
}

/// Internal `tell`: a delivery returned.
struct Delivered {
    wake: Wake,
    ok: bool,
    session: Option<String>,
    error: Option<String>,
    held: bool,
}

/// Internal `tell`: the mesh told us who we are.
struct SetEngine(String);

/// `ask` → `Result<Task, String>`: 243 D9 `disposition: done` on a graph role stage.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompleteStageDone {
    /// Task id.
    pub id: TaskId,
    /// Optional note carried as `prev.note`.
    pub note: Option<String>,
    /// Actor (`agent:<name>` | `user` | `system`).
    pub actor: String,
    /// Calling session.
    pub session: Option<String>,
}

/// `ask` → `Result<Task, String>`: 243 D9 verdict (`accept` | `send_back`) on a verdict stage.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubmitVerdict {
    /// Task id.
    pub id: TaskId,
    /// Verdict (`accept` or `send_back`).
    pub verdict: StageVerdict,
    /// Optional note carried as `prev.note`.
    pub note: Option<String>,
    /// Actor (`agent:<name>` | `user` | `system`).
    pub actor: String,
    /// Calling session.
    pub session: Option<String>,
}

/// `ask` → `Result<Task, String>`: 243 D9 `disposition: returned { why }`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReturnTask {
    /// Task id.
    pub id: TaskId,
    /// Why the holder returned the task to its manager.
    pub why: String,
    /// Actor (`agent:<name>` | `user` | `system`).
    pub actor: String,
    /// Calling session.
    pub session: Option<String>,
}

/// `ask` → `Result<Task, String>`: 243 D9 `task_route(id, stage, graph?, why)`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RouteTask {
    /// Task id.
    pub id: TaskId,
    /// Target stage id (or `"end"` / `"manager"`).
    pub stage: String,
    /// Optional graph name to switch to (new pin, `rounds` cleared; `"freeform"` detaches).
    pub graph: Option<String>,
    /// Why the task is being routed.
    pub why: String,
    /// Actor (`agent:<name>` | `user` | `system`).
    pub actor: String,
    /// Calling session.
    pub session: Option<String>,
}

/// `ask` → `String`: 243 D9 refusal text when `disposition: review` is attempted on a graph task.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RefuseGraphReview(pub TaskId);

/// Internal `tell`: a mechanical action finished executing on the home engine.
struct ActionFinished {
    task_id: TaskId,
    stage_id: String,
    result: graph::runner::ActionResult,
}

/// Internal `tell`: recover any homed mechanical actions interrupted by an engine restart (D11).
struct RecoverActions;

/// The [`TASKS_ACTOR`] actor.
pub struct Tasks {
    ledger: ledger::Ledger,
    escalations: escalate::Escalations,
    action_runner: Arc<graph::runner::ActionRunner>,
}

impl Actor for Tasks {
    type Args = Self;
    type Error = Infallible;

    fn name() -> &'static str {
        "Tasks"
    }

    async fn on_start(args: Self, _: ActorRef<Self>) -> Result<Self, Infallible> {
        Ok(args)
    }

    /// An `Err` reply to a `tell` (or a panic in a handler) must not stop the
    /// ledger: every task RPC would fail with "tasks not running" until a
    /// restart (101 live proof F-4). Log it and keep going.
    async fn on_panic(
        &mut self,
        _: WeakActorRef<Self>,
        err: PanicError,
    ) -> Result<ControlFlow<ActorStopReason>, Infallible> {
        tracing::error!(%err, "tasks actor: handler failed; continuing");
        Ok(ControlFlow::Continue(()))
    }
}

impl Tasks {
    /// Drain any mechanical actions and tree cleanups queued by the ledger and spawn them
    /// off-mailbox through [`graph::runner::ActionRunner`] (243 D11).
    async fn spawn_pending_actions(&self, me: &ActorRef<Self>) {
        let actions = self.ledger.take_pending_actions();
        for pending in actions {
            if !self.action_runner.try_claim(&pending.task_id).await {
                continue;
            }
            if let Err(e) = self
                .ledger
                .record_action_start(&pending.task_id, &pending.stage_id)
                .await
            {
                tracing::warn!(task = %pending.task_id, stage = %pending.stage_id, "action_start not recorded: {e}");
            }
            let runner = self.action_runner.clone();
            let me = me.clone();
            tokio::spawn(async move {
                let result = runner.execute(&pending).await;
                runner.release(&pending.task_id).await;
                let _ = me
                    .tell(ActionFinished {
                        task_id: pending.task_id,
                        stage_id: pending.stage_id,
                        result,
                    })
                    .await;
            });
        }
        let cleanups = self.ledger.take_pending_cleanups();
        for tree in cleanups {
            let runner = self.action_runner.clone();
            tokio::spawn(async move {
                runner.cleanup_tree(&tree).await;
            });
        }
    }

    /// Flush any durably parked child results for continuing children whose
    /// claiming `Doing` task just left `Doing` without a new checkout, unless
    /// another `Doing` task on this engine still claims the same child.
    async fn flush_released_continuing_children(&mut self) {
        let released = self.ledger.take_released_continuing_children();
        if released.is_empty() {
            return;
        }
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        for (child_str, owner) in released {
            if self
                .ledger
                .is_continuing_child_claimed(&child_str)
                .await
                .unwrap_or(false)
            {
                continue;
            }
            let Ok(child) = child_str.parse::<runtime::SessionId>() else {
                continue;
            };
            let owner_desk = match &owner {
                Owner::Agent(agent_name) => self
                    .ledger
                    .router
                    .as_ref()
                    .and_then(|r| r.desk_for(agent_name))
                    .and_then(|s| s.parse::<runtime::SessionId>().ok()),
                _ => None,
            };
            let _ = agents
                .tell(agent::DeliverParkedChildResult { child, owner_desk })
                .await;
        }
    }

    /// The mesh's view: the connected engine set (ids and names, self
    /// included) and every paired peer as `(id, name, reachable)`; `None`
    /// when the mesh is not up (the sweep then triggers on staleness alone).
    async fn mesh_view() -> Option<(HashSet<String>, Vec<(String, String, bool)>)> {
        let status = mesh::actor()?.ask(mesh::Peers).await.ok()?;
        let mut set: HashSet<String> = HashSet::from([status.self_id.0]);
        let mut peers = Vec::with_capacity(status.peers.len());
        for p in status.peers {
            if p.reachable {
                set.insert(p.name.clone());
                set.insert(p.id.0.clone());
            }
            peers.push((p.id.0, p.name, p.reachable));
        }
        Some((set, peers))
    }

    /// Run one wake-dispatch pass inline: claim deliverable wakes in the ledger
    /// and spawn off-mailbox delivery tasks that report back via [`Delivered`].
    /// Calling this directly from handlers (`Dispatch`, `ReleaseStream`,
    /// `Unpaused`) avoids sending `Dispatch` to our own bounded mailbox, which
    /// can deadlock when the mailbox is full.
    async fn dispatch_now(&mut self, me: &ActorRef<Self>) {
        let Some(router) = self.ledger.router.clone() else {
            return;
        };
        if !(self.ledger.synced)() {
            return;
        }
        let deliveries = match self.ledger.dispatch().await {
            Ok(d) => d,
            Err(e) => {
                tracing::error!("wake dispatch: {e}");
                return;
            }
        };
        // Off the mailbox: opening a desk may be slow.
        for d in deliveries {
            let me = me.clone();
            let router = router.clone();
            tokio::spawn(async move {
                let (ok, session, error, held) = match router
                    .deliver_with_comments(&d.wake.agent, &d.wake, d.task.as_ref(), &d.comments)
                    .await
                {
                    Ok(session) => {
                        tracing::info!(agent = %d.wake.agent, wake = %d.wake.id, task = ?d.wake.task, reason = d.wake.reason.as_str(), session = ?session, "wake delivered");
                        (true, session, None, false)
                    }
                    // 179 D3: the roster's gate (`held: …`) is the backstop
                    // for a pause/busy/budget hold — never counts as a task failure.
                    Err(e) if e.to_string().starts_with("held: ") => {
                        tracing::debug!(agent = %d.wake.agent, "wake not delivered: {e:#}");
                        (false, None, Some(e.to_string()), true)
                    }
                    Err(e) => {
                        tracing::warn!(agent = %d.wake.agent, "wake not delivered: {e:#}");
                        (false, None, Some(format!("delivery failed: {e}")), false)
                    }
                };
                let _ = me
                    .tell(Delivered {
                        wake: d.wake,
                        ok,
                        session,
                        error,
                        held,
                    })
                    .await;
            });
        }
    }
}

impl Message<RegisterDeskRouter> for Tasks {
    type Reply = ();

    async fn handle(
        &mut self,
        m: RegisterDeskRouter,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger.router = Some(m.0);
    }
}

impl Message<RegisterCostProvider> for Tasks {
    type Reply = ();

    async fn handle(
        &mut self,
        m: RegisterCostProvider,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger.cost = Some(m.0);
        self.ledger.clear_cost_cache();
    }
}

impl Message<SetEngine> for Tasks {
    type Reply = ();

    async fn handle(&mut self, m: SetEngine, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        store::set_hlc_origin(&m.0);
        self.action_runner.set_engine_name(m.0.clone()).await;
        // 182 S3: the backfill homes `doing` rows only on engines it knows.
        if let Some((_, peers)) = Self::mesh_view().await {
            self.ledger.note_peers(&peers);
        }
        if let Err(e) = self.ledger.set_engine(m.0).await {
            tracing::error!("182: home backfill: {e}");
        }
        if let Err(e) = self.ledger.recover_actions().await {
            tracing::warn!("243: action recovery after SetEngine failed: {e}");
        }
        self.spawn_pending_actions(ctx.actor_ref()).await;
    }
}

impl Message<MoveHome> for Tasks {
    type Reply = Result<Task, String>;

    /// The mesh is asked here: it never asks tasks back.
    async fn handle(&mut self, m: MoveHome, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let view = Self::mesh_view().await;
        if let Some((_, peers)) = &view {
            self.ledger.note_peers(peers);
        }
        let reachable = view.as_ref().map(|(r, _)| r);
        let how = ledger::MoveHow {
            session: m.session.as_deref(),
            check_only: m.check_only,
            session_moved: m.session_moved,
        };
        self.ledger
            .move_home(&m.id, &m.to, &m.actor, reachable, how)
            .await
    }
}

impl Message<HomesOffline> for Tasks {
    type Reply = Result<Vec<HomeOffline>, String>;

    async fn handle(&mut self, _: HomesOffline, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let Some((_, peers)) = Self::mesh_view().await else {
            return Ok(Vec::new());
        };
        self.ledger.homes_offline(&peers).await
    }
}

impl Message<MoveWaiting> for Tasks {
    type Reply = Result<MovedHome, String>;

    async fn handle(&mut self, m: MoveWaiting, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let view = Self::mesh_view().await;
        if let Some((_, peers)) = &view {
            self.ledger.note_peers(peers);
        }
        self.ledger
            .move_waiting(&m.from, &m.to, &m.actor, view.as_ref().map(|(r, _)| r))
            .await
    }
}

impl Message<ListTasks> for Tasks {
    type Reply = Result<Vec<Task>, String>;

    async fn handle(&mut self, m: ListTasks, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.list(&m.0).await
    }
}

impl Message<WaitingOnUser> for Tasks {
    type Reply = Result<Vec<ledger::Waiting>, String>;

    async fn handle(
        &mut self,
        m: WaitingOnUser,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger.waiting_on_user(&m.0).await
    }
}

impl Message<GetTask> for Tasks {
    type Reply = Result<Task, String>;

    async fn handle(&mut self, m: GetTask, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.get(&m.0).await
    }
}

impl Message<CreateItem> for Tasks {
    type Reply = Result<Item, String>;

    async fn handle(&mut self, m: CreateItem, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.create_item(m.input, &m.actor).await
    }
}

impl Message<UpdateItem> for Tasks {
    type Reply = Result<Item, String>;

    async fn handle(&mut self, m: UpdateItem, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.update_item(&m.id, m.patch, &m.actor).await
    }
}

impl Message<GetItem> for Tasks {
    type Reply = Result<Item, String>;

    async fn handle(&mut self, m: GetItem, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.get_item(&m.0).await
    }
}

impl Message<ListItems> for Tasks {
    type Reply = Result<Vec<Item>, String>;

    async fn handle(&mut self, m: ListItems, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.list_items(&m.0).await
    }
}

impl Message<ResolveKeys> for Tasks {
    type Reply = Result<std::collections::BTreeMap<String, ResolvedKey>, String>;

    async fn handle(&mut self, m: ResolveKeys, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger
            .store
            .resolve_keys_batch(&m.0)
            .await
            .map_err(|e| format!("tasks store: {e:#}"))
    }
}

impl Message<SyncProjectKey> for Tasks {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SyncProjectKey,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger
            .store
            .set_project_key(&m.project, &m.key, platform::time::now_ms())
            .await
            .map_err(|e| format!("tasks store: {e:#}"))
    }
}

impl Message<ReadTaskThread> for Tasks {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: ReadTaskThread,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger.read_thread(&m.id, m.since_ms).await
    }
}

impl Message<GetPacket> for Tasks {
    type Reply = Result<Option<packet::Packet>, String>;

    async fn handle(&mut self, m: GetPacket, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.packet(&m.0).await
    }
}

impl Message<ListPackets> for Tasks {
    type Reply = Result<Vec<packet::Packet>, String>;

    async fn handle(&mut self, m: ListPackets, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.packets_for(&m.0).await
    }
}

impl Message<EffectiveReviewer> for Tasks {
    type Reply = Result<Owner, String>;

    async fn handle(
        &mut self,
        m: EffectiveReviewer,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let t = self.ledger.get(&m.id).await?;
        Ok(self.ledger.effective_reviewer(&t, m.reviewer.as_ref()))
    }
}

impl Message<ReviewPacket> for Tasks {
    type Reply = Result<packet::Packet, String>;

    async fn handle(&mut self, m: ReviewPacket, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.review_packet(m).await
    }
}

impl Message<CheckBoard> for Tasks {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: CheckBoard, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.check_board(m.kind, &m.board).await
    }
}

impl Message<TaskBlocks> for Tasks {
    type Reply = Result<Vec<TaskId>, String>;

    async fn handle(&mut self, m: TaskBlocks, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.blocks_of(&m.0).await
    }
}

impl Message<TaskChildren> for Tasks {
    type Reply = Result<Vec<Task>, String>;

    async fn handle(&mut self, m: TaskChildren, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.children(&m.0).await
    }
}

impl Message<CreateTask> for Tasks {
    type Reply = Result<Task, String>;

    async fn handle(&mut self, m: CreateTask, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let out = self
            .ledger
            .create(
                m.input,
                &m.created_by,
                m.session.as_deref(),
                WakeReason::Assigned,
            )
            .await?;
        self.spawn_pending_actions(ctx.actor_ref()).await;
        Ok(out)
    }
}

/// `ask` → `Result<(), String>`: validate whether `created_by` may set priority on a new
/// (or drafted) task owned by `owner`.
#[derive(Clone, Debug)]
pub struct CheckCreatePriority {
    /// Intended owner of the task.
    pub owner: Owner,
    /// Actor (`user` | `agent:<name>`).
    pub created_by: String,
}

impl Message<CheckCreatePriority> for Tasks {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: CheckCreatePriority,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger.check_create_priority(&m.created_by, &m.owner)
    }
}

/// `ask` → `Result<(), String>`: validate `graph`, `params`, `requires`, and explicit `assign`
/// for a proposed task (e.g. `task_draft`) before writing anything (243 D6, D7).
#[derive(Clone, Debug)]
pub struct ValidateGraphFiling {
    /// Execution graph name (`None` or `"freeform"` for freeform).
    pub graph: Option<String>,
    /// Proposed graph parameters.
    pub params: std::collections::BTreeMap<String, String>,
    /// Proposed explicit role assignments (`role` → `Owner`).
    pub assign: std::collections::BTreeMap<String, Owner>,
    /// Proposed acceptance criteria (`done_when`).
    pub done_when: Option<String>,
    /// Proposed external ticket URLs.
    pub external: Vec<String>,
    /// Proposed attachments.
    pub attachments: Vec<agent::attach::AttachRef>,
    /// Actor (`user` | `agent:<name>`).
    pub created_by: String,
}

impl Message<ValidateGraphFiling> for Tasks {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: ValidateGraphFiling,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let done_when = m
            .done_when
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        self.ledger
            .prepare_graph_filing(
                m.graph.as_deref(),
                &m.params,
                &m.assign,
                done_when,
                &m.external,
                &m.attachments,
                &m.created_by,
            )
            .await
            .map(|_| ())
    }
}

impl Message<UpdateTask> for Tasks {
    type Reply = Result<Task, String>;

    async fn handle(&mut self, m: UpdateTask, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let out = self
            .ledger
            .update(&m.id, m.patch, &m.actor, m.session.as_deref())
            .await?;
        self.flush_released_continuing_children().await;
        self.spawn_pending_actions(ctx.actor_ref()).await;
        Ok(out)
    }
}

impl Message<MoveTask> for Tasks {
    type Reply = Result<Task, String>;

    async fn handle(&mut self, m: MoveTask, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let out = self
            .ledger
            .move_to(
                &m.id,
                m.state,
                m.note.as_deref(),
                m.done_because,
                m.next,
                &m.actor,
                m.session.as_deref(),
            )
            .await?;
        self.flush_released_continuing_children().await;
        self.spawn_pending_actions(ctx.actor_ref()).await;
        Ok(out)
    }
}

impl Message<CompleteStageDone> for Tasks {
    type Reply = Result<Task, String>;

    async fn handle(
        &mut self,
        m: CompleteStageDone,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let out = self
            .ledger
            .complete_stage_done(&m.id, m.note.as_deref(), &m.actor, m.session.as_deref())
            .await?;
        self.flush_released_continuing_children().await;
        self.spawn_pending_actions(ctx.actor_ref()).await;
        Ok(out)
    }
}

impl Message<SubmitVerdict> for Tasks {
    type Reply = Result<Task, String>;

    async fn handle(
        &mut self,
        m: SubmitVerdict,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let out = self
            .ledger
            .submit_verdict(
                &m.id,
                m.verdict,
                m.note.as_deref(),
                &m.actor,
                m.session.as_deref(),
            )
            .await?;
        self.flush_released_continuing_children().await;
        self.spawn_pending_actions(ctx.actor_ref()).await;
        Ok(out)
    }
}

impl Message<ReturnTask> for Tasks {
    type Reply = Result<Task, String>;

    async fn handle(&mut self, m: ReturnTask, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let out = self
            .ledger
            .return_to_manager(&m.id, &m.why, &m.actor, m.session.as_deref())
            .await?;
        self.flush_released_continuing_children().await;
        self.spawn_pending_actions(ctx.actor_ref()).await;
        Ok(out)
    }
}

impl Message<RouteTask> for Tasks {
    type Reply = Result<Task, String>;

    async fn handle(&mut self, m: RouteTask, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let out = self
            .ledger
            .route_task(
                &m.id,
                &m.stage,
                m.graph.as_deref(),
                &m.why,
                &m.actor,
                m.session.as_deref(),
            )
            .await?;
        self.flush_released_continuing_children().await;
        self.spawn_pending_actions(ctx.actor_ref()).await;
        Ok(out)
    }
}

impl Message<RefuseGraphReview> for Tasks {
    type Reply = String;

    async fn handle(
        &mut self,
        m: RefuseGraphReview,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger.refuse_graph_review_disposition(&m.0).await
    }
}

impl Message<ActionFinished> for Tasks {
    type Reply = ();

    async fn handle(
        &mut self,
        m: ActionFinished,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self
            .ledger
            .complete_action(&m.task_id, &m.stage_id, m.result)
            .await
        {
            Ok(_) => {
                self.flush_released_continuing_children().await;
                self.spawn_pending_actions(ctx.actor_ref()).await;
            }
            Err(e) => {
                tracing::error!(task = %m.task_id, stage = %m.stage_id, "243: action completion failed: {e}");
            }
        }
    }
}

impl Message<RecoverActions> for Tasks {
    type Reply = ();

    async fn handle(
        &mut self,
        _: RecoverActions,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self.ledger.recover_actions().await {
            Ok(n) if n > 0 => {
                tracing::info!(n, "243: recovered interrupted graph actions");
                self.spawn_pending_actions(ctx.actor_ref()).await;
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("243: action recovery failed: {e}"),
        }
    }
}

impl Message<ReassignTask> for Tasks {
    type Reply = Result<Task, String>;

    async fn handle(&mut self, m: ReassignTask, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let out = self
            .ledger
            .reassign(&m.id, m.to, &m.why, &m.actor, m.session.as_deref())
            .await?;
        self.flush_released_continuing_children().await;
        Ok(out)
    }
}

impl Message<CommentTask> for Tasks {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: CommentTask, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger
            .comment(&m.id, &m.text, m.progress, &m.actor, m.session.as_deref())
            .await
    }
}

impl Message<WriteBudgetOf> for Tasks {
    type Reply = Result<Option<WriteBudget>, String>;

    async fn handle(
        &mut self,
        m: WriteBudgetOf,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger.write_budget(&m.actor, &m.session).await
    }
}

impl Message<TaskEvents> for Tasks {
    type Reply = Result<Vec<TaskEvent>, String>;

    async fn handle(&mut self, m: TaskEvents, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.events(&m.0).await
    }
}

impl Message<QueryTaskList> for Tasks {
    type Reply = Result<ledger::TaskListPage, String>;

    async fn handle(
        &mut self,
        m: QueryTaskList,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger.list_visible(&m.query, &m.actor).await
    }
}

impl Message<QueryTaskEvents> for Tasks {
    type Reply = Result<ledger::TaskEventsPage, String>;

    async fn handle(
        &mut self,
        m: QueryTaskEvents,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger.events_visible(&m.query, &m.actor).await
    }
}

impl Message<CheckoutTask> for Tasks {
    type Reply = Result<Task, String>;

    async fn handle(&mut self, m: CheckoutTask, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (task, transfer) = self
            .ledger
            .checkout_with_transfer(&m.id, &m.session, &m.actor)
            .await?;
        if let Some(xfer) = transfer
            && let (Ok(child), Ok(old_parent), Ok(new_parent)) = (
                xfer.child.parse::<runtime::SessionId>(),
                xfer.old_session.parse::<runtime::SessionId>(),
                xfer.new_session.parse::<runtime::SessionId>(),
            )
            && let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            && let Err(e) = agents
                .tell(agent::ReparentChild {
                    child,
                    old_parent: Some(old_parent),
                    new_parent,
                })
                .await
        {
            tracing::warn!(
                task = %task.id,
                %child,
                %old_parent,
                %new_parent,
                "reparent continuing child on checkout transfer failed: {e}"
            );
        }
        Ok(task)
    }
}

impl Message<PlaceTask> for Tasks {
    type Reply = Result<Task, String>;

    async fn handle(&mut self, m: PlaceTask, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger
            .place(
                &m.id,
                m.where_,
                m.harness,
                &m.reason,
                &m.actor,
                m.session.as_deref(),
            )
            .await
    }
}

impl Message<Escalate> for Tasks {
    type Reply = Result<String, String>;

    async fn handle(&mut self, m: Escalate, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let ask = packet::Ask {
            question: m.question,
            summary: m.summary,
            board: m.board,
            options: m.options,
            recommended: m.recommended,
            pointers: m.pointers,
            recommendation: m.recommendation,
            items: m.items,
            if_wrong: m.if_wrong,
            if_yes: m.if_yes,
            if_no: m.if_no,
        };
        let (decision, manager) = self
            .ledger
            .escalate(&m.task, ask, &m.actor, m.session.as_deref())
            .await?;
        self.flush_released_continuing_children().await;
        if manager == Owner::User {
            // The stored packet, not the message: a forward (103 F1) inherits
            // its question and options from the parent.
            let Ok(Some(p)) = self.ledger.packet(&decision).await else {
                tracing::warn!(%decision, "no packet stored for the user's decision; parked");
                return Ok(decision);
            };
            let title = self
                .ledger
                .get(&m.task)
                .await
                .map(|t| t.title)
                .unwrap_or_default();
            tokio::spawn(ask_user(ctx.actor_ref().clone(), p, m.session, title));
        }
        Ok(decision)
    }
}

/// The user is the manager (67 §11): the decision as an ask card on the
/// calling session — desktop, slack and signal already render `AskRequested`
/// — and the answer back through [`AnswerDecision`]. Without a session there
/// is no card; the task waits parked for a `decide`.
async fn ask_user(me: ActorRef<Tasks>, p: packet::Packet, session: Option<String>, title: String) {
    let decision = p.key.clone();
    let Some(session) = session
        .as_deref()
        .and_then(|s| s.parse::<runtime::SessionId>().ok())
    else {
        tracing::info!(%decision, "escalated to the user without a session; parked");
        return;
    };
    let Some(ask) = ActorRef::<::tools::AskUser>::lookup(::tools::ASK_ACTOR)
        .ok()
        .flatten()
    else {
        tracing::warn!(%decision, "ask actor is not running; parked");
        return;
    };
    let question = ::tools::Question {
        id: decision.clone(),
        question: card_question(&p, &title),
        options: p
            .options
            .iter()
            .map(|o| ::tools::Choice {
                label: o.label.clone(),
                description: o.description.clone(),
            })
            .collect(),
        // 103 F2: the forwarding manager's pick wins over the report's.
        recommended: p
            .recommendation
            .as_ref()
            .and_then(|r| r.option)
            .or(p.recommended)
            .map(|r| r as usize),
        if_yes: p.if_yes.clone(),
        if_no: p.if_no.clone(),
    };
    let Ok(out) = ask
        .ask(::tools::ask::Request {
            session,
            questions: vec![question],
            call_id: None,
        })
        .await
    else {
        return;
    };
    let answer = match out.answers.and_then(|v| v.into_iter().next()) {
        Some(::tools::Answer::Choice { index }) => p.options.get(index).map(|o| o.label.clone()),
        Some(::tools::Answer::Text { text }) => Some(text),
        _ => None,
    };
    if let Some(answer) = answer {
        // `ask`, not `tell`: an `Err` reply to a tell stops the actor (F-4).
        match me
            .ask(AnswerDecision {
                decision: decision.clone(),
                answer,
                actor: "user".into(),
                session: None,
            })
            .await
        {
            Ok(()) => {}
            Err(e) => {
                tracing::warn!(%decision, error = %e, "stale ask card: decision already answered elsewhere")
            }
        }
    }
}

/// The ask card [`ask_user`] raised for `decision` is dismissed once the
/// decision is answered by any path (`decide`, `task_decide`, the card
/// itself): the card's question id is the decision key, so the pending list
/// is the record. A dismissed card resolves `ask_user` with no answer.
async fn drop_card(decision: String) {
    let Some(ask) = ActorRef::<::tools::AskUser>::lookup(::tools::ASK_ACTOR)
        .ok()
        .flatten()
    else {
        return;
    };
    let Ok(pending) = ask.ask(::tools::PendingAsks).await else {
        return;
    };
    for req in pending {
        if req.questions.iter().any(|q| q.id == decision) {
            let _ = ask
                .ask(::tools::AnswerAsk {
                    id: req.id,
                    answers: None,
                })
                .await;
        }
    }
}

/// The ask card's text (101 D4, 103 item 5): the question, the bundle as
/// numbered lines (`packet::items_summary`), the task's short id and title.
fn card_question(p: &packet::Packet, title: &str) -> String {
    let mut s = p.question.clone().unwrap_or_default();
    if !p.items.is_empty() {
        s.push_str("\n\n");
        s.push_str(&packet::items_summary(&p.items));
    }
    s.push_str(&format!(
        "\n\n(task {} — {title})",
        p.task.0.get(..8).unwrap_or(&p.task.0)
    ));
    s
}

impl Message<AnswerDecision> for Tasks {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: AnswerDecision,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger
            .answer_decision(&m.decision, &m.answer, &m.actor, m.session.as_deref())
            .await?;
        self.escalations.answer(&m.decision, &m.answer);
        tokio::spawn(drop_card(m.decision));
        self.spawn_pending_actions(ctx.actor_ref()).await;
        Ok(())
    }
}

impl Message<LeaveDecision> for Tasks {
    type Reply = Result<LeftDecision, String>;

    async fn handle(
        &mut self,
        m: LeaveDecision,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let live = self.escalations.waiting(&m.decision);
        self.ledger
            .leave_decision(&m.decision, &m.actor, live)
            .await?;
        if live {
            self.escalations.answer(&m.decision, LEFT_ANSWER);
        }
        tokio::spawn(drop_card(m.decision));
        Ok(LeftDecision { live })
    }
}

impl Message<AwaitDecision> for Tasks {
    type Reply = DelegatedReply<Option<String>>;

    async fn handle(
        &mut self,
        m: AwaitDecision,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        // 207 E3: the user left the decision between `Escalate` and this wait
        // (recorded as parked): the escalate is live after all — answer now.
        let left = self
            .ledger
            .take_left_decision(&m.decision)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(decision = %m.decision, "take_left_decision: {e}");
                false
            });
        if left {
            if let Some(tx) = tx {
                tx.send(Some(LEFT_ANSWER.to_owned()));
            }
            return reply;
        }
        let rx = self.escalations.subscribe(&m.decision);
        tokio::spawn(async move {
            let answer = escalate::wait(rx, m.wait).await;
            if let Some(tx) = tx {
                tx.send(answer);
            }
        });
        reply
    }
}

impl Message<Mention> for Tasks {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: Mention, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.mention(&m.id, &m.text, &m.actor).await
    }
}

impl Message<MarkAnswered> for Tasks {
    type Reply = Result<bool, String>;

    async fn handle(&mut self, m: MarkAnswered, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let now = (self.ledger.clock)();
        self.ledger
            .store
            .mark_answered(&m.sender, m.timestamp, now)
            .await
            .map_err(|e| format!("tasks store: {e:#}"))
    }
}

impl Message<NoteDisposition> for Tasks {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: NoteDisposition,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger
            .note_disposition(&m.id, &m.text, &m.actor, m.session.as_deref())
            .await
    }
}

impl Message<EpisodeClosing> for Tasks {
    type Reply = DelegatedReply<Result<Vec<TaskId>, String>>;

    /// Off the mailbox: the agent actor asked here may be inside its own
    /// `Identity` handler asking tasks `ListTasks` (`roster::Identities`);
    /// holding this mailbox while asking it back deadlocks both. The children
    /// are resolved in a task and the ledger work comes back as an `ask`.
    async fn handle(
        &mut self,
        m: EpisodeClosing,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let me = ctx.actor_ref().clone();
        tokio::spawn(async move {
            // The desk's children (work sessions) go with it.
            let mut sessions = vec![m.session.clone()];
            if let Ok(id) = m.session.parse::<runtime::SessionId>()
                && let Some(agents) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
                    .ok()
                    .flatten()
                && let Ok(kids) = agents.ask(agent::ListAgents { session: id }).await
            {
                sessions.extend(kids.into_iter().map(|k| k.id.to_string()));
            }
            let r = me
                .ask(EpisodeSessionsClosing {
                    agent: m.agent,
                    sessions,
                })
                .await
                .map_err(|e| format!("tasks: {e}"));
            match tx {
                Some(tx) => tx.send(r),
                None => {
                    if let Err(e) = r {
                        tracing::error!("episode closing: {e}");
                    }
                }
            }
        });
        reply
    }
}

impl Message<EpisodeSessionsClosing> for Tasks {
    type Reply = Result<Vec<TaskId>, String>;

    async fn handle(
        &mut self,
        m: EpisodeSessionsClosing,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let out = self.ledger.episode_closing(&m.agent, &m.sessions).await?;
        self.flush_released_continuing_children().await;
        Ok(out)
    }
}

impl Message<FinishWake> for Tasks {
    type Reply = ();

    async fn handle(&mut self, m: FinishWake, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if let Err(e) = self.ledger.finish_wake(&m.0).await {
            tracing::error!(wake = %m.0.id, "wake not finished: {e}");
        }
    }
}

impl Message<ReleaseClaims> for Tasks {
    type Reply = ();

    async fn handle(
        &mut self,
        m: ReleaseClaims,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if let Err(e) = self.ledger.release_claims(&m.0).await {
            tracing::error!(session = %m.0, "wake claims not released: {e}");
        }
    }
}

impl Message<ReleaseStream> for Tasks {
    type Reply = ();

    async fn handle(
        &mut self,
        m: ReleaseStream,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self.ledger.release_stream(&m.0).await {
            Ok(orphaned) => {
                if !orphaned.is_empty() {
                    tracing::info!(
                        session = %m.0,
                        ?orphaned,
                        "238: closed stream checkouts fenced for re-dispatch"
                    );
                }
                self.dispatch_now(ctx.actor_ref()).await;
            }
            Err(e) => {
                tracing::error!(session = %m.0, "238: stream claims/checkouts not released: {e}");
            }
        }
    }
}

impl Message<ReleaseStreamLive> for Tasks {
    type Reply = ();

    async fn handle(
        &mut self,
        m: ReleaseStreamLive,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self
            .ledger
            .release_stream_with_live(&m.session, Some(&m.live_sessions))
            .await
        {
            Ok(orphaned) => {
                if !orphaned.is_empty() {
                    tracing::info!(
                        session = %m.session,
                        ?orphaned,
                        "238: closed stream checkouts fenced for re-dispatch"
                    );
                }
                self.dispatch_now(ctx.actor_ref()).await;
            }
            Err(e) => {
                tracing::error!(
                    session = %m.session,
                    "238: stream claims/checkouts not released: {e}"
                );
            }
        }
    }
}

impl Message<ContinuingChildFinished> for Tasks {
    type Reply = ();

    async fn handle(
        &mut self,
        m: ContinuingChildFinished,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self
            .ledger
            .continuing_child_finished(&m.child, m.summary.as_deref())
            .await
        {
            Ok(woken) if !woken.is_empty() => {
                tracing::info!(
                    child = %m.child,
                    ?woken,
                    "continuing child finished; waking task owner"
                );
                self.dispatch_now(ctx.actor_ref()).await;
            }
            Ok(_) => {
                // No unfenced task matched; if no fenced task awaiting resume
                // claims this child either, flush any result parked for an
                // archived stream parent so non-continuing children are not dropped.
                if !self
                    .ledger
                    .is_continuing_child_claimed(&m.child)
                    .await
                    .unwrap_or(false)
                    && let Ok(child) = m.child.parse::<runtime::SessionId>()
                    && let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
                {
                    let _ = agents
                        .tell(agent::DeliverParkedChildResult {
                            child,
                            owner_desk: None,
                        })
                        .await;
                }
            }
            Err(e) => {
                tracing::error!(child = %m.child, "continuing child finished handler failed: {e}");
            }
        }
    }
}

impl Message<ContinuingChildFailed> for Tasks {
    type Reply = ();

    async fn handle(
        &mut self,
        m: ContinuingChildFailed,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self
            .ledger
            .continuing_child_failed(&m.child, m.reason.as_deref())
            .await
        {
            Ok(orphaned) if !orphaned.is_empty() => {
                tracing::info!(
                    child = %m.child,
                    ?orphaned,
                    "continuing child ended without report; checkouts fenced"
                );
                self.dispatch_now(ctx.actor_ref()).await;
            }
            Ok(_) => {
                if !self
                    .ledger
                    .is_continuing_child_claimed(&m.child)
                    .await
                    .unwrap_or(false)
                    && let Ok(child) = m.child.parse::<runtime::SessionId>()
                    && let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
                {
                    let _ = agents
                        .tell(agent::DeliverParkedChildResult {
                            child,
                            owner_desk: None,
                        })
                        .await;
                }
            }
            Err(e) => {
                tracing::error!(child = %m.child, "continuing child failed handler failed: {e}");
            }
        }
    }
}

impl Message<ContinuingReminderFired> for Tasks {
    type Reply = ();

    async fn handle(
        &mut self,
        m: ContinuingReminderFired,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self
            .ledger
            .continuing_reminder_fired(&m.session, &m.reminder_id)
            .await
        {
            Ok(orphaned) if !orphaned.is_empty() => {
                tracing::info!(
                    session = %m.session,
                    reminder = %m.reminder_id,
                    ?orphaned,
                    "continuing backstop reminder fired; checkouts fenced"
                );
                self.dispatch_now(ctx.actor_ref()).await;
            }
            Ok(_) => {}
            Err(e) => {
                tracing::error!(
                    session = %m.session,
                    reminder = %m.reminder_id,
                    "continuing reminder fired handler failed: {e}"
                );
            }
        }
    }
}

impl Message<RaiseWake> for Tasks {
    type Reply = Result<Wake, String>;

    async fn handle(&mut self, m: RaiseWake, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let now = m.now_ms.unwrap_or_else(platform::time::now_ms);
        let wake = self
            .ledger
            .store
            .raise_with_body(
                &m.agent,
                m.task.as_ref(),
                m.reason,
                m.key.as_deref(),
                m.body.as_deref(),
                now,
            )
            .await
            .map_err(|e| format!("db: {e}"))?;
        self.dispatch_now(ctx.actor_ref()).await;
        Ok(wake)
    }
}

impl Message<ListWakes> for Tasks {
    type Reply = Result<Vec<Wake>, String>;
    async fn handle(&mut self, _: ListWakes, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger
            .store
            .wakes()
            .await
            .map_err(|e| format!("db: {e}"))
    }
}

impl Message<StaleDoing> for Tasks {
    type Reply = Result<std::collections::HashMap<String, Vec<StaleDoingTask>>, String>;

    async fn handle(&mut self, m: StaleDoing, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger
            .store
            .stale_doing(m.now_ms, m.stale_ms)
            .await
            .map_err(|e| format!("db: {e}"))
    }
}

impl Message<Unpaused> for Tasks {
    type Reply = ();

    async fn handle(&mut self, m: Unpaused, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if let Err(e) = self.ledger.unpaused(&m.0).await {
            tracing::error!(agent = %m.0, "back-off not cleared: {e}");
        }
        self.dispatch_now(ctx.actor_ref()).await;
    }
}

impl Message<HeldWakes> for Tasks {
    type Reply = u32;

    async fn handle(&mut self, m: HeldWakes, _: &mut Context<Self, Self::Reply>) -> u32 {
        self.ledger.held_wakes(&m.0).await.unwrap_or_else(|e| {
            tracing::error!(agent = %m.0, "held wakes not counted: {e}");
            0
        })
    }
}

impl Message<HasHeldWakes> for Tasks {
    type Reply = bool;

    async fn handle(&mut self, m: HasHeldWakes, _: &mut Context<Self, Self::Reply>) -> bool {
        self.ledger
            .has_held_wakes(&m.agent, &m.session)
            .await
            .unwrap_or_else(|e| {
                tracing::error!(agent = %m.agent, session = %m.session, "held wakes for session not checked: {e}");
                false
            })
    }
}

impl Message<ClaimedWake> for Tasks {
    type Reply = Option<Wake>;

    async fn handle(&mut self, m: ClaimedWake, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.claimed_by(&m.0).await.unwrap_or_else(|e| {
            tracing::error!(session = %m.0, "claimed wake not read: {e}");
            None
        })
    }
}

impl Message<IsPaused> for Tasks {
    type Reply = bool;

    async fn handle(&mut self, m: IsPaused, _: &mut Context<Self, Self::Reply>) -> bool {
        self.ledger
            .router
            .as_ref()
            .is_some_and(|r| r.is_paused(&m.0))
    }
}

impl Message<HasAgent> for Tasks {
    type Reply = bool;

    async fn handle(&mut self, m: HasAgent, _: &mut Context<Self, Self::Reply>) -> bool {
        self.ledger
            .router
            .as_ref()
            .and_then(|r| r.has_agent(&m.0))
            .unwrap_or(true)
    }
}

impl Message<EnginesWith> for Tasks {
    type Reply = Vec<String>;

    async fn handle(&mut self, m: EnginesWith, _: &mut Context<Self, Self::Reply>) -> Vec<String> {
        match &self.ledger.router {
            Some(r) => r.engines_with(&m.0).await,
            None => Vec::new(),
        }
    }
}

impl Message<ReleaseWake> for Tasks {
    type Reply = ();

    async fn handle(&mut self, m: ReleaseWake, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if let Err(e) = self
            .ledger
            .release_wake_with_reason(&m.wake, m.min_backoff_ms, m.reason.as_deref())
            .await
        {
            tracing::error!(wake = %m.wake.id, "wake not released: {e}");
        }
        self.flush_released_continuing_children().await;
    }
}

impl Message<HoldDeskUntil> for Tasks {
    type Reply = ();

    async fn handle(
        &mut self,
        m: HoldDeskUntil,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger.hold_agent_until(&m.agent, m.resume_at_ms);
    }
}

impl Message<ClearDeskHold> for Tasks {
    type Reply = ();

    async fn handle(
        &mut self,
        m: ClearDeskHold,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger.clear_agent_hold(&m.0);
    }
}

impl Message<NoContinuation> for Tasks {
    type Reply = Result<Task, String>;

    async fn handle(
        &mut self,
        m: NoContinuation,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let out = self
            .ledger
            .no_continuation_by_id(&m.id, &m.agent, &m.why)
            .await?;
        self.flush_released_continuing_children().await;
        Ok(out)
    }
}

impl Message<NoContinuationLive> for Tasks {
    type Reply = Result<Task, String>;

    async fn handle(
        &mut self,
        m: NoContinuationLive,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let out = self
            .ledger
            .no_continuation_by_id_with_live(&m.id, &m.agent, &m.why, Some(&m.live_sessions))
            .await?;
        self.flush_released_continuing_children().await;
        Ok(out)
    }
}

impl Message<CreateForSchedule> for Tasks {
    type Reply = Result<String, String>;

    async fn handle(
        &mut self,
        m: CreateForSchedule,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger
            .create_for_schedule(&m.schedule, m.fire_ms, &m.agent, &m.prompt, m.project)
            .await
            .map(|t| t.id.0)
    }
}

impl Message<CloseForSchedule> for Tasks {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: CloseForSchedule,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ledger.close_for_schedule(&m.schedule, &m.why).await?;
        self.flush_released_continuing_children().await;
        Ok(())
    }
}

impl Message<Dispatch> for Tasks {
    type Reply = ();

    /// 182 D4: every engine dispatches — the wakes of the tasks it works.
    /// M2a: not before the first sync with the mesh (a task may have moved).
    async fn handle(&mut self, _: Dispatch, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.dispatch_now(ctx.actor_ref()).await;
    }
}

impl Message<Delivered> for Tasks {
    type Reply = ();

    async fn handle(&mut self, m: Delivered, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let r = if m.ok {
            self.ledger.delivered(&m.wake, m.session.as_deref()).await
        } else {
            self.ledger
                .delivery_failed_with_reason(&m.wake, m.error.as_deref(), m.held)
                .await
        };
        if let Err(e) = r {
            tracing::error!("wake bookkeeping: {e}");
        }
        if !m.ok {
            self.flush_released_continuing_children().await;
        }
    }
}

impl Message<Sweep> for Tasks {
    type Reply = ();

    /// Off the mailbox: `mesh_view()` asks the mesh and the liveness probe
    /// asks the agent actor, which may be asking tasks back (`ListTasks` from
    /// `roster::Identities` inside its `Identity` handler). The answers
    /// return as [`SweepProbed`] and are applied against the rows as they
    /// are then. 182 D4: every engine sweeps the tasks it works — M2a: once
    /// the first sync with the mesh is done.
    async fn handle(&mut self, _: Sweep, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if !(self.ledger.synced)() {
            return;
        }
        let prober = self.ledger.prober();
        let now = (self.ledger.clock)();
        let me = ctx.actor_ref().clone();
        tokio::spawn(async move {
            let (reachable, peers) = match Self::mesh_view().await {
                Some((r, p)) => (Some(r), p),
                None => (None, Vec::new()),
            };
            match prober.probe(now, reachable.as_ref()).await {
                Ok(probed) => {
                    let _ = me
                        .tell(SweepProbed {
                            reachable,
                            peers,
                            probed,
                        })
                        .await;
                }
                Err(e) => tracing::error!("orphan sweep: {e}"),
            }
        });
    }
}

impl Message<SweepProbed> for Tasks {
    type Reply = ();

    async fn handle(&mut self, m: SweepProbed, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ledger.note_peers(&m.peers);
        match self
            .ledger
            .sweep_apply(m.reachable.as_ref(), &m.probed)
            .await
        {
            Ok(ids) if !ids.is_empty() => tracing::info!(n = ids.len(), "checkouts orphaned"),
            Ok(_) => {}
            Err(e) => tracing::error!("orphan sweep: {e}"),
        }
    }
}

/// [`schedule::TaskCreator`] over the tasks actor (67 §7.4).
pub struct ScheduleTasks;

/// Pick the newest session matching `cwd` whose project is present and NOT archived (233 §6.3).
fn pick_active_project_of_cwd<'a>(
    sessions: impl IntoIterator<Item = (Option<&'a str>, Option<&'a str>)>,
    cwd: &str,
) -> Option<String> {
    sessions
        .into_iter()
        .find(|(s_cwd, proj)| {
            *s_cwd == Some(cwd)
                && proj.is_some_and(|p| !::tools::project_gate::is_project_archived(p))
        })
        .and_then(|(_, proj)| proj.map(str::to_owned))
}

/// The project of the schedule: its `project:` key, else the project of the
/// newest session whose `cwd` is the schedule's (ignoring archived projects), else none.
async fn project_of_cwd(cwd: Option<&str>) -> Option<String> {
    let cwd = cwd?;
    let agents = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        .ok()
        .flatten()?;
    let sessions = agents.ask(agent::ListSessions).await.ok()?;
    pick_active_project_of_cwd(
        sessions
            .iter()
            .map(|s| (s.cwd.as_deref(), s.project.as_deref())),
        cwd,
    )
}

/// A session is at work: a turn is in flight, it waits on a peer or an
/// approval, or it runs a job or PTY.
fn session_active(a: &agent::SessionActivity) -> bool {
    a.turn_started_at.is_some()
        || matches!(
            a.state,
            agent::AgentState::Running
                | agent::AgentState::Awaiting { .. }
                | agent::AgentState::Approval { .. }
        )
        || a.jobs + a.ptys > 0
}

/// [`ledger::LivenessProbe`] over the agent actor (WAKE-LIVE-CHILD D4): the
/// session's own [`agent::ActivityOf`] plus every descendant from
/// [`agent::ListAgents`]. `None` without an agent actor or for an id this
/// engine has no row for.
pub struct AgentProbe;

#[async_trait::async_trait]
impl ledger::LivenessProbe for AgentProbe {
    async fn liveness(&self, session: &str) -> Option<ledger::Liveness> {
        let id: runtime::SessionId = session.parse().ok()?;
        let agents = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            .ok()
            .flatten()?;
        let own = agents
            .ask(agent::ActivityOf(vec![id]))
            .await
            .ok()?
            .remove(&id)?;
        let kids = agents.ask(agent::ListAgents { session: id }).await.ok()?;
        let ms = |t: Option<chrono::DateTime<chrono::Utc>>| t.map(|t| t.timestamp_millis() as u64);
        Some(ledger::Liveness {
            active_now: session_active(&own) || kids.iter().any(|k| session_active(&k.activity)),
            last_active_ms: kids
                .iter()
                .filter_map(|k| ms(k.activity.last_active))
                .chain(ms(own.last_active))
                .max(),
        })
    }
}

#[async_trait::async_trait]
impl schedule::TaskCreator for ScheduleTasks {
    async fn create_for_schedule(
        &self,
        schedule: &str,
        fire_ms: u64,
        agent: &str,
        prompt: &str,
        project: Option<&str>,
        cwd: Option<&str>,
    ) -> anyhow::Result<String> {
        let project = match project {
            Some(p) => Some(p.to_owned()),
            None => project_of_cwd(cwd).await,
        };
        actor()
            .ok_or_else(|| anyhow::anyhow!("tasks is not running"))?
            .ask(CreateForSchedule {
                schedule: schedule.to_owned(),
                fire_ms,
                agent: agent.to_owned(),
                prompt: prompt.to_owned(),
                project,
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    async fn close_for_schedule(&self, schedule: &str, why: &str) -> anyhow::Result<()> {
        actor()
            .ok_or_else(|| anyhow::anyhow!("tasks is not running"))?
            .ask(CloseForSchedule {
                schedule: schedule.to_owned(),
                why: why.to_owned(),
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    async fn agent_paused(&self, agent: &str) -> bool {
        match actor() {
            Some(t) => t.ask(IsPaused(agent.to_owned())).await.unwrap_or(false),
            None => false,
        }
    }

    async fn agent_exists(&self, agent: &str) -> bool {
        match actor() {
            Some(t) => t.ask(HasAgent(agent.to_owned())).await.unwrap_or(true),
            None => true,
        }
    }

    async fn engines_with(&self, agent: &str) -> Vec<String> {
        match actor() {
            Some(t) => t
                .ask(EnginesWith(agent.to_owned()))
                .await
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }
}

/// Declare wire contracts before starting producers.
pub async fn declare_wire(rt: &runtime::Runtime) -> anyhow::Result<()> {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<activity::ActivityAppended>()
        .await?;
    rt.register_wire_event::<TaskChanged>().await?;
    rt.register_wire_event::<ItemChanged>().await?;
    rt.register_wire_event::<graph::GraphChanged>().await
}

/// Tables of `tasks.sqlite` replicated across the mesh.
pub const REPLICATED_TABLES: &[&str] = &[
    "tasks",
    "wakes",
    "answered",
    "packets",
    "task_events",
    "items",
    "item_events",
    "graph_versions",
    "project_keys",
    "key_aliases",
];

/// Replicated merge policy for `tasks.state`:
///
/// - Terminal states (`done`, `cancelled`) win over concurrent non-terminal
///   writes (`backlog`, `todo`, `doing`, `review`, `blocked`) even when the
///   non-terminal write carries a newer HLC.
/// - Reopening is an explicit user action that observes the terminal row and
///   atomically records that prior row HLC in `tasks.reopened_after`. A
///   non-terminal write beats a terminal write at `terminal_hlc` if and only
///   if `reopened_after >= terminal_hlc` and the non-terminal write's own HLC
///   is strictly greater than `terminal_hlc`.
/// - Writes in the same class (both non-terminal, or both terminal such as
///   `done` vs `cancelled`) fall back to standard HLC last-writer-wins.
struct StateMergePolicy;

fn is_terminal_state(val: &replica::ColumnValue) -> bool {
    matches!(val.as_str(), Some("done" | "cancelled"))
}

impl replica::ColumnMerge for StateMergePolicy {
    fn context_columns(&self) -> &'static [&'static str] {
        &["reopened_after"]
    }

    fn wins(&self, ctx: &replica::ColumnMergeContext<'_>) -> bool {
        let local_term = is_terminal_state(ctx.local_value);
        let incoming_term = is_terminal_state(ctx.incoming_value);
        if local_term == incoming_term {
            return ctx.incoming_hlc > ctx.local_hlc;
        }
        let reopened_after = ctx
            .context
            .get("reopened_after")
            .and_then(replica::ColumnValue::as_str)
            .and_then(replica::Hlc::parse);
        if incoming_term {
            let local_reopened = reopened_after
                .as_ref()
                .is_some_and(|ra| ra >= ctx.incoming_hlc && ctx.local_hlc > ctx.incoming_hlc);
            !local_reopened
        } else {
            reopened_after
                .as_ref()
                .is_some_and(|ra| ra >= ctx.local_hlc && ctx.incoming_hlc > ctx.local_hlc)
        }
    }
}

/// Custom [`replica::ColumnMerge`] policy for `tasks.state` (terminal states win
/// over concurrent non-terminal writes; explicit reopens still propagate).
pub fn state_merge_policy() -> Arc<dyn replica::ColumnMerge> {
    Arc::new(StateMergePolicy)
}

/// Subscribe to replicated changes on `handle` and collapse any duplicate
/// per-project Upkeep items (e.g. legacy random-id rows created on separate
/// peers prior to deterministic Upkeep ids), re-pointing tasks and item events
/// to the deterministic winner and flushing the convergence back to peers.
fn watch_upkeep_dedup(store: store::Store, handle: replica::ReplicaHandle) {
    let mut feed = handle.subscribe();
    let origin = handle.origin().clone();
    tokio::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;

        let run_once = || {
            let store = store.clone();
            let handle = handle.clone();
            async move {
                match store.dedup_upkeep_items(platform::time::now_ms()).await {
                    Ok(changed) if changed > 0 => {
                        tracing::info!(
                            changed,
                            "tasks: converged duplicate Upkeep items after replica merge"
                        );
                        if let Err(e) = handle.flush().await {
                            tracing::debug!("tasks: flush after upkeep dedup failed: {e:#}");
                        }
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!("tasks: upkeep dedup failed: {e:#}"),
                }
            }
        };

        // 254 P5: the first pass sees what peers wrote while this engine was down.
        handle.settled().await;
        run_once().await;
        loop {
            match feed.recv().await {
                Ok(batch) => {
                    if batch.origin != origin
                        && batch
                            .changes
                            .iter()
                            .any(|c| matches!(c.table.as_str(), "items" | "tasks" | "item_events"))
                    {
                        run_once().await;
                    }
                }
                Err(RecvError::Lagged(_)) => run_once().await,
                Err(RecvError::Closed) => return,
            }
        }
    });
}

/// Subscribe to replicated changes on `handle` and reconcile any duplicate task or item keys
/// minted concurrently across partitioned nodes (deterministic tiebreak `(created_ms ASC, id ASC)`,
/// renumbering later rows above `max_used` and flushing convergence back to peers).
fn watch_key_reconcile(store: store::Store, handle: replica::ReplicaHandle) {
    let mut feed = handle.subscribe();
    let origin = handle.origin().clone();
    tokio::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;

        let run_once = || {
            let store = store.clone();
            let handle = handle.clone();
            async move {
                match store.reconcile_keys(platform::time::now_ms()).await {
                    Ok(changed) if changed > 0 => {
                        tracing::info!(
                            changed,
                            "tasks: reconciled duplicate/missing task or item keys after replica merge"
                        );
                        if let Err(e) = handle.flush().await {
                            tracing::debug!("tasks: flush after key reconcile failed: {e:#}");
                        }
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!("tasks: key reconcile failed: {e:#}"),
                }
            }
        };

        // 254 P5: the first pass sees what peers wrote while this engine was down.
        handle.settled().await;
        run_once().await;
        loop {
            match feed.recv().await {
                Ok(batch) => {
                    if batch.origin != origin
                        && batch.changes.iter().any(|c| {
                            matches!(
                                c.table.as_str(),
                                "tasks" | "items" | "project_keys" | "key_aliases"
                            )
                        })
                    {
                        run_once().await;
                    }
                }
                Err(RecvError::Lagged(_)) => run_once().await,
                Err(RecvError::Closed) => return,
            }
        }
    });
}

/// Attach `store` to a [`replica::Engine`] with the tasks merge policies and
/// Upkeep-dedup + key-reconcile watchers installed. Used by multi-node tests; [`TasksPlugin`]
/// registers the same policies and watchers on the process-wide replica actor.
pub async fn attach_replica(
    engine: &Arc<replica::Engine>,
    store: &store::Store,
) -> anyhow::Result<replica::ReplicaHandle> {
    engine.set_column_merge("tasks", "state", state_merge_policy());
    engine.set_column_merge("project_keys", "next_num", keys::max_int_merge_policy());
    let handle = engine.attach(store.pool(), REPLICATED_TABLES).await?;
    watch_upkeep_dedup(store.clone(), handle.clone());
    watch_key_reconcile(store.clone(), handle.clone());
    Ok(handle)
}

/// [`attach_replica`] the way [`TasksPlugin`] attaches (254 P5): returns before the
/// reconciliation; the watchers' first pass waits for it ([`replica::ReplicaHandle::settled`]).
pub async fn attach_replica_deferred(
    engine: &Arc<replica::Engine>,
    store: &store::Store,
) -> anyhow::Result<replica::ReplicaHandle> {
    engine.set_column_merge("tasks", "state", state_merge_policy());
    engine.set_column_merge("project_keys", "next_num", keys::max_int_merge_policy());
    let handle = engine
        .attach_deferred(store.pool(), REPLICATED_TABLES)
        .await?;
    watch_upkeep_dedup(store.clone(), handle.clone());
    watch_key_reconcile(store.clone(), handle.clone());
    Ok(handle)
}

/// Bridges `agent::projects` key edits into the `tasks` store (`project_keys`).
struct TaskProjectKeyListener(ActorRef<Tasks>);

#[async_trait::async_trait]
impl agent::projects::ProjectKeyListener for TaskProjectKeyListener {
    async fn on_project_key(&self, project: &str, key: &str) {
        if let Err(e) = self
            .0
            .ask(SyncProjectKey {
                project: project.to_owned(),
                key: key.to_owned(),
            })
            .await
        {
            tracing::warn!(project, key, "tasks: failed to mirror project key: {e}");
        }
    }
}

/// 01a25c7c-8688: bridges `tasks.sqlite` (`wakes` and blocked tasks waiting on
/// live blockers) into `agent::Agents`'s keep-warm ping scheduler.
struct TasksWakeProbe(store::Store);

#[async_trait::async_trait]
impl agent::TaskWakeProbe for TasksWakeProbe {
    async fn has_pending_wake(&self, session: runtime::SessionId, desk: Option<&str>) -> bool {
        self.0
            .has_pending_wake_for(&session.to_string(), desk)
            .await
            .unwrap_or(false)
    }
}

/// Bridges active task checkouts from `tasks.sqlite` into `agent::auto_archive`
/// so a subagent holding a checked-out task is never archived.
struct TaskCheckedOutSessionsProvider(store::Store);

#[async_trait::async_trait]
impl agent::auto_archive::CheckedOutSessionsProvider for TaskCheckedOutSessionsProvider {
    async fn checked_out_sessions(&self) -> Option<std::collections::HashSet<runtime::SessionId>> {
        match self.0.active_checkout_sessions().await {
            Ok(ids) => Some(ids),
            Err(e) => {
                tracing::warn!("tasks: active_checkout_sessions failed: {e:#}");
                None
            }
        }
    }
}

/// The plugin: reads `tasks`, opens the store, spawns [`Tasks`] as
/// [`TASKS_ACTOR`], starts the dispatch and sweep ticks, registers
/// [`ScheduleTasks`] with the schedule actor and the seven tools with the
/// registry once each is up.
pub struct TasksPlugin;

#[async_trait::async_trait]
impl runtime::Plugin for TasksPlugin {
    fn name(&self) -> &'static str {
        "tasks"
    }

    async fn declare_wire(&mut self, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;
        let mut cfg: TasksConfig = rt.section("tasks").unwrap_or_else(|e| {
            tracing::debug!("no [tasks] config section, using defaults: {e}");
            TasksConfig::default()
        });
        // 243 D11: allow top-level `graphs.max_actions` config override too.
        if let Some(max_actions) = rt
            .section::<serde_json::Value>("graphs")
            .ok()
            .and_then(|v| v.get("max_actions")?.as_u64())
        {
            cfg.graphs.max_actions = usize::try_from(max_actions).unwrap_or(2).max(1);
        }
        let max_actions = cfg.graphs.max_actions;
        let store = match store::Store::open(&rt.data_dir.join(DB)).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("tasks unavailable: {e:#}");
                return Ok(());
            }
        };
        let actor_store = store.clone();
        if let Err(e) = replica::set_column_merge("tasks", "state", state_merge_policy()).await {
            tracing::debug!("tasks: state merge policy not registered ({e})");
        }
        if let Err(e) =
            replica::set_column_merge("project_keys", "next_num", keys::max_int_merge_policy())
                .await
        {
            tracing::debug!("tasks: next_num merge policy not registered ({e})");
        }
        // 254 P5: the start does not wait for the tables' reconciliation (parked changes, col_clock
        // backfill — up to a minute on a large board); remote changes park until it is done.
        let replica_handle = match replica::attach_deferred(store.pool(), REPLICATED_TABLES).await {
            Ok(handle) => {
                tracing::info!(
                    "tasks: tasks, wakes, answered, packets, task_events, items, item_events, graph_versions, project_keys and key_aliases replicate"
                );
                watch_upkeep_dedup(store.clone(), handle.clone());
                watch_key_reconcile(store.clone(), handle.clone());
                // 182 M1: homes of open tasks reach a peer that attached the
                // column late (a staggered upgrade) — under their own clocks.
                mesh::reannounce_on_connect(
                    rt,
                    handle.clone(),
                    "tasks",
                    "home IS NOT NULL AND state NOT IN ('done', 'cancelled') AND id <> ?",
                    Some(&["home"]),
                );
                Some(handle)
            }
            Err(e) => {
                tracing::debug!("tasks: local only ({e})");
                None
            }
        };
        // `roster.decision_wait_secs` (67 §11) without a roster dependency.
        if let Some(secs) = rt
            .section::<serde_json::Value>("roster")
            .ok()
            .and_then(|v| v.get("decision_wait_secs")?.as_u64())
        {
            escalate::set_wait(Duration::from_secs(secs));
        }
        let mut ledger = ledger::Ledger::new(
            store,
            cfg,
            Arc::new(thread::DocThread),
            Arc::new(platform::time::now_ms),
            platform::process::hostname().to_owned(),
        );
        // 182 D2: creates before `SetEngine` leave `home` unset; `set_engine` stamps them.
        ledger.homed = false;
        ledger.pause_all = Some(rt.pause_all_gate());
        // 214 D3: the ledger's committed changes, published as `tasks.changed`.
        let (changed, mut changes) = tokio::sync::mpsc::unbounded_channel::<TaskChanged>();
        ledger.changed = Some(changed);
        let rt2 = rt.clone();
        tokio::spawn(async move {
            while let Some(c) = changes.recv().await {
                rt2.publish(c).await;
            }
        });
        // Item changes, published as `items.changed`.
        let (item_changed, mut item_changes) =
            tokio::sync::mpsc::unbounded_channel::<ItemChanged>();
        ledger.item_changed = Some(item_changed);
        let rt3 = rt.clone();
        tokio::spawn(async move {
            while let Some(c) = item_changes.recv().await {
                rt3.publish(c).await;
            }
        });
        // A `dispatching` placeholder claim only lives between one process's
        // claim and its delivery; one found at start never returned.
        if let Err(e) = ledger.release_claims(ledger::DISPATCHING).await {
            tracing::warn!("orphan wake claims not released: {e}");
        }
        let wake_probe: Arc<dyn agent::TaskWakeProbe> =
            Arc::new(TasksWakeProbe(actor_store.clone()));
        // Wire the read-only agent store handle for per-task cost rollups and
        // register the keep-warm task wake probe on `Agents`.
        // `AgentPlugin` starts before `TasksPlugin` in production; if it is not up yet,
        // a background task attaches both once `AGENT_ACTOR` registers.
        if let Some(agents) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            .ok()
            .flatten()
        {
            let _ = agents
                .tell(agent::RegisterTaskWakeProbe(Arc::clone(&wake_probe)))
                .await;
            if let Ok(agent_store) = agents.ask(agent::DurableStore).await {
                if let Ok(rows) = agent_store.project_rows().await {
                    let now = platform::time::now_ms();
                    for p in rows {
                        if let Some(k) = p.key.as_deref()
                            && let Err(e) = actor_store.set_project_key(&p.name, k, now).await
                        {
                            tracing::debug!(project = %p.name, key = k, "tasks: initial project key sync skipped: {e:#}");
                        }
                    }
                }
                ledger.cost = Some(Arc::new(cost::AgentCostProvider::new(agent_store)));
            }
        }
        let need_cost_provider = ledger.cost.is_none();
        let action_runner = Arc::new(graph::runner::ActionRunner::new(
            rt.data_dir.clone(),
            platform::process::hostname().to_owned(),
            max_actions,
        ));
        let actor = Tasks::spawn(Tasks {
            ledger,
            escalations: escalate::Escalations::default(),
            action_runner,
        });
        actor.register(TASKS_ACTOR)?;
        agent::projects::register_project_key_listener(Arc::new(TaskProjectKeyListener(
            actor.clone(),
        )));
        agent::auto_archive::register_checked_out_sessions_provider(Arc::new(
            TaskCheckedOutSessionsProvider(actor_store.clone()),
        ));
        let _ = actor.tell(RecoverActions).await;
        if need_cost_provider {
            let me = actor.clone();
            let rt2 = rt.clone();
            let sync_store = actor_store.clone();
            let probe = Arc::clone(&wake_probe);
            tokio::spawn(async move {
                if let Some(agents) = rt2.lookup_when::<agent::Agents>(agent::AGENT_ACTOR).await {
                    let _ = agents.tell(agent::RegisterTaskWakeProbe(probe)).await;
                    if let Ok(agent_store) = agents.ask(agent::DurableStore).await {
                        if let Ok(rows) = agent_store.project_rows().await {
                            let now = platform::time::now_ms();
                            for p in rows {
                                if let Some(k) = p.key.as_deref() {
                                    let _ = sync_store.set_project_key(&p.name, k, now).await;
                                }
                            }
                        }
                        let _ = me
                            .tell(RegisterCostProvider(Arc::new(
                                cost::AgentCostProvider::new(agent_store),
                            )))
                            .await;
                    }
                }
            });
        }
        let pool = actor_store.pool().clone();
        tokio::spawn(async move { thread::adopt_threads(&pool).await });
        if let Err(e) = activity::Activity::start(rt, &actor_store).await {
            tracing::warn!("activity feed not started: {e:#}");
        }

        // 243 (A): live-reloaded task execution graphs (`graphs/` + replicated `graph_versions`).
        let (graph_changed, mut graph_changes) =
            tokio::sync::mpsc::unbounded_channel::<graph::GraphChanged>();
        let rt_g = rt.clone();
        tokio::spawn(async move {
            while let Some(c) = graph_changes.recv().await {
                rt_g.publish(c).await;
            }
        });
        match graph::Graphs::load(
            rt.data_dir.clone(),
            graph::store::GraphStore::new(actor_store.clone()),
            Some(graph_changed),
            Some(actor.clone()),
        )
        .await
        {
            Ok(graphs_state) => {
                let graphs_actor = graph::Graphs::spawn(graphs_state);
                if let Err(e) = graphs_actor.register(graph::GRAPHS_ACTOR) {
                    tracing::warn!("graphs: failed to register actor: {e}");
                } else {
                    if let Err(e) = graph::spawn_watcher(&rt.data_dir, graphs_actor.clone()) {
                        tracing::warn!("graphs directory not watched: {e}; edits need a restart");
                    }
                    if let Some(handle) = replica_handle {
                        let mut feed = handle.subscribe();
                        let origin = handle.origin().clone();
                        let ga = graphs_actor.clone();
                        tokio::spawn(async move {
                            use tokio::sync::broadcast::error::RecvError;
                            // 254 P5: `Graphs::load` read `graph_versions` before the
                            // tables settled; reconcile once what peers wrote meanwhile landed.
                            handle.settled().await;
                            if ga.tell(graph::Reconcile).await.is_err() {
                                return;
                            }
                            loop {
                                match feed.recv().await {
                                    Ok(batch) => {
                                        if batch.origin != origin
                                            && batch
                                                .changes
                                                .iter()
                                                .any(|c| c.table == "graph_versions")
                                            && ga.tell(graph::Reconcile).await.is_err()
                                        {
                                            break;
                                        }
                                    }
                                    Err(RecvError::Lagged(_)) => {
                                        if ga.tell(graph::Reconcile).await.is_err() {
                                            break;
                                        }
                                    }
                                    Err(RecvError::Closed) => break,
                                }
                            }
                        });
                    }
                }
            }
            Err(e) => tracing::warn!("graphs unavailable: {e:#}"),
        }

        let me = actor.clone();
        let mut pause_watch = rt.pause_all_watch();
        tokio::spawn(async move {
            let mut dispatch = tokio::time::interval(DISPATCH_EVERY);
            let mut sweep = tokio::time::interval(SWEEP_EVERY);
            let mut was_paused = pause_watch.borrow().paused;
            loop {
                tokio::select! {
                    _ = dispatch.tick() => {
                        if me.tell(Dispatch).await.is_err() { break }
                    }
                    _ = sweep.tick() => {
                        if me.tell(Sweep).await.is_err() { break }
                    }
                    changed = pause_watch.changed() => {
                        if changed.is_err() { break }
                        let now_paused = pause_watch.borrow_and_update().paused;
                        if was_paused && !now_paused && me.tell(Dispatch).await.is_err() {
                            break;
                        }
                        was_paused = now_paused;
                    }
                }
            }
        });
        let me = actor.clone();
        let rt2 = rt.clone();
        tokio::spawn(async move {
            if let Some(mesh) = rt2.lookup_when::<mesh::Mesh>(mesh::MESH_ACTOR).await
                && let Ok(lease) = mesh.ask(mesh::Lease).await
            {
                let _ = me.tell(SetEngine(lease.self_id.0)).await;
            }
        });
        let rt2 = rt.clone();
        tokio::spawn(async move {
            if let Some(sched) = rt2
                .lookup_when::<schedule::Schedule>(schedule::SCHEDULE_ACTOR)
                .await
            {
                let _ = sched
                    .ask(schedule::RegisterTaskCreator(Arc::new(ScheduleTasks)))
                    .await;
            }
        });
        let rt2 = rt.clone();
        tokio::spawn(async move {
            if let Some(reg) = rt2
                .lookup_when::<::tools::ToolRegistry>(::tools::REGISTRY_ACTOR)
                .await
            {
                tools::register(&reg).await;
                let _ = reg
                    .ask(::tools::RegisterPrompt {
                        plugin: "tasks",
                        text: tools::PROMPT.into(),
                    })
                    .await;
            }
        });
        Ok(())
    }
}

/// The tasks actor; `None` before the plugin started or when its store failed.
pub fn actor() -> Option<ActorRef<Tasks>> {
    ActorRef::<Tasks>::lookup(TASKS_ACTOR).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 103 item 5: the ask card lists a bundle's items with their recommended pick.
    #[test]
    fn card_question_lists_the_bundle() {
        let opt = |l: &str| packet::PacketOption {
            label: l.into(),
            description: None,
        };
        let mut p = packet::Packet {
            key: "decision:d1".into(),
            task: TaskId("0123456789abcdef".into()),
            kind: packet::PacketKind::Decision,
            by: "agent:ops".into(),
            at_ms: 1,
            question: Some("DNS records?".into()),
            summary: String::new(),
            board: None,
            options: vec![],
            recommended: None,
            pointers: vec![],
            checks: vec![],
            recommendation: None,
            items: vec![],
            to: None,
            if_wrong: None,
            if_yes: None,
            if_no: None,
            left_to_agent_ms: None,
        };
        assert_eq!(
            card_question(&p, "portal"),
            "DNS records?\n\n(task 01234567 — portal)"
        );
        p.items = vec![
            packet::Item {
                id: "a".into(),
                title: "A record".into(),
                description: None,
                options: vec![opt("add"), opt("skip")],
                recommended: Some(0),
            },
            packet::Item {
                id: "mx".into(),
                title: "MX".into(),
                description: None,
                options: vec![],
                recommended: None,
            },
        ];
        assert_eq!(
            card_question(&p, "portal"),
            "DNS records?\n\n1. A record — recommended: add\n2. MX\n\n(task 01234567 — portal)"
        );
    }

    /// Serializes `tasks` tests that register global actors (`ASK_ACTOR`, `TASKS_ACTOR`, etc.).
    pub(crate) static GLOBAL_ACTOR_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// 106 F-4: answering a decision through `decide` dismisses its ask card;
    /// a stale card answered afterwards (or any `Err` reply to a `tell`) is
    /// logged and leaves the actor alive.
    #[tokio::test]
    async fn stale_card_and_fallible_tell_leave_the_actor_alive() {
        let _lock = GLOBAL_ACTOR_LOCK.lock().await;
        let mut r = ledger::tests::rig().await;
        let t = r.task("agent:lead").await; // lead reports to the user
        ledger::tests::board(&r.thread, "b1", &packet::DECISION_SECTIONS);
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        let ask = ::tools::AskUser::spawn(::tools::AskUser::new(rt, Duration::from_secs(30)));
        ask.register(::tools::ASK_ACTOR).unwrap();
        let actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        let session = runtime::SessionId::new().to_string();
        let opt = |l: &str| packet::PacketOption {
            label: l.into(),
            description: None,
        };
        let decision = actor
            .ask(Escalate {
                task: t.id.clone(),
                question: "ship?".into(),
                summary: Some("Ship the release.".into()),
                board: Some("b1".into()),
                options: vec![opt("yes"), opt("no")],
                recommended: Some(0),
                pointers: vec![],
                recommendation: None,
                items: vec![],
                if_wrong: Some("low, the release is a tag".into()),
                if_yes: None,
                if_no: None,
                actor: "agent:lead".into(),
                session: Some(session.clone()),
            })
            .await
            .unwrap();
        let pending = |n: usize| {
            let ask = ask.clone();
            async move {
                for _ in 0..200 {
                    let p = ask.ask(::tools::PendingAsks).await.unwrap();
                    if p.len() == n {
                        return p;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                panic!("pending asks never reached {n}");
            }
        };
        let card = pending(1).await.remove(0);
        assert_eq!(card.questions[0].id, decision);

        // the decision is answered elsewhere: the card goes
        actor
            .ask(AnswerDecision {
                decision: decision.clone(),
                answer: "yes".into(),
                actor: "user".into(),
                session: None,
            })
            .await
            .unwrap();
        pending(0).await;
        assert!(
            actor
                .ask(GetTask(t.id.clone()))
                .await
                .unwrap()
                .blockers
                .is_empty()
        );

        // a stale card for the answered decision (the F-4 race): answered → Err logged, actor alive
        let p = actor
            .ask(GetPacket(decision.clone()))
            .await
            .unwrap()
            .unwrap();
        let stale = tokio::spawn(ask_user(actor.clone(), p, Some(session), "t".into()));
        let card = pending(1).await.remove(0);
        ask.ask(::tools::AnswerAsk {
            id: card.id,
            answers: Some(vec![::tools::Answer::Choice { index: 1 }]),
        })
        .await
        .unwrap();
        stale.await.unwrap();
        assert!(
            actor.ask(GetTask(t.id.clone())).await.is_ok(),
            "actor stopped"
        );

        // on_panic: an Err reply to a tell no longer stops the ledger
        actor
            .tell(AnswerDecision {
                decision: "decision:nope".into(),
                answer: "x".into(),
                actor: "user".into(),
                session: None,
            })
            .await
            .unwrap();
        assert!(actor.ask(GetTask(t.id)).await.is_ok(), "actor stopped");
        ask.kill();
        kameo::registry::ACTOR_REGISTRY
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(::tools::ASK_ACTOR);
    }

    /// 207: `LeaveDecision` answers a live `escalate` with [`LEFT_ANSWER`] (`live: true`),
    /// reports a parked one as `live: false`, and refuses a decision nothing is blocked on.
    #[tokio::test]
    async fn leave_decision_reports_live_and_answers_the_waiter() {
        let mut r = ledger::tests::rig().await;
        let live_task = r.task("agent:lead").await;
        let parked_task = r.task("agent:lead").await;
        ledger::tests::board(&r.thread, "b1", &packet::DECISION_SECTIONS);
        let actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        let escalate = |task: &TaskId| Escalate {
            task: task.clone(),
            question: "ship?".into(),
            summary: Some("Ship the release.".into()),
            board: Some("b1".into()),
            options: vec![],
            recommended: None,
            pointers: vec![],
            recommendation: None,
            items: vec![],
            if_wrong: Some("low, the release is a tag".into()),
            if_yes: None,
            if_no: None,
            actor: "agent:lead".into(),
            session: None,
        };
        let live = actor.ask(escalate(&live_task.id)).await.unwrap();
        let parked = actor.ask(escalate(&parked_task.id)).await.unwrap();
        // the escalate tool's live wait is in the mailbox before the leave
        let waiter = actor
            .ask(AwaitDecision {
                decision: live.clone(),
                wait: Duration::from_secs(30),
            })
            .enqueue()
            .await
            .unwrap();
        let left = actor
            .ask(LeaveDecision {
                decision: live.clone(),
                actor: "user".into(),
            })
            .await
            .unwrap();
        assert!(left.live);
        assert_eq!(waiter.await.unwrap(), Some(LEFT_ANSWER.to_owned()));
        assert!(
            actor
                .ask(GetTask(live_task.id.clone()))
                .await
                .unwrap()
                .blockers
                .is_empty()
        );

        let left = actor
            .ask(LeaveDecision {
                decision: parked.clone(),
                actor: "user".into(),
            })
            .await
            .unwrap();
        assert!(!left.live);
        assert_eq!(
            actor
                .ask(GetTask(parked_task.id.clone()))
                .await
                .unwrap()
                .blockers,
            vec![format!("{LEFT_PREFIX}{parked}")]
        );
        // 207 E3: the escalate's live wait only arrives now (the leave landed
        // between Escalate and AwaitDecision): it gets the left answer at
        // once, and the task is unblocked as by a live leave.
        let late = tokio::time::timeout(
            Duration::from_secs(5),
            actor.ask(AwaitDecision {
                decision: parked.clone(),
                wait: Duration::from_secs(30),
            }),
        )
        .await
        .expect("answered at once, not after the wait")
        .unwrap();
        assert_eq!(late, Some(LEFT_ANSWER.to_owned()));
        let t = actor.ask(GetTask(parked_task.id.clone())).await.unwrap();
        assert!(t.blockers.is_empty(), "{:?}", t.blockers);
        assert_ne!(t.state, TaskState::Blocked);

        let err = actor
            .ask(LeaveDecision {
                decision: "decision:nope".into(),
                actor: "user".into(),
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("no task is blocked on decision:nope"), "{err}");
    }

    /// A liveness probe shaped like the real one (`AgentProbe` asks the agent
    /// actor, whose `Identity` handler asks tasks back): it asks the tasks
    /// actor `ListTasks` before answering, then waits for `gate`.
    struct AskingProbe {
        tasks: std::sync::OnceLock<ActorRef<Tasks>>,
        gate: tokio::sync::Notify,
        asked: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl ledger::LivenessProbe for AskingProbe {
        async fn liveness(&self, _: &str) -> Option<ledger::Liveness> {
            let tasks = self.tasks.get()?.clone();
            tasks.ask(ListTasks(TaskFilter::default())).await.ok()?;
            self.asked.notify_one();
            self.gate.notified().await;
            Some(ledger::Liveness {
                active_now: false,
                last_active_ms: None,
            })
        }
    }

    /// A stale `doing` checkout with a probe that asks back into the actor.
    async fn asking_rig() -> (ActorRef<Tasks>, Arc<AskingProbe>, TaskId, tempfile::TempDir) {
        let mut r = ledger::tests::rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        r.tick(3_600_000);
        let probe = Arc::new(AskingProbe {
            tasks: Default::default(),
            gate: Default::default(),
            asked: Default::default(),
        });
        r.ledger.probe = probe.clone();
        let actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        probe.tasks.set(actor.clone()).ok().unwrap();
        (actor, probe, t.id, r._dir)
    }

    async fn orphaned(actor: &ActorRef<Tasks>, id: &TaskId) -> bool {
        for _ in 0..500 {
            let t = actor.ask(GetTask(id.clone())).await.unwrap();
            if t.checkout.is_some_and(|c| c.orphaned) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    /// Audit #1: the sweep's probe asks the agent actor, which asks tasks
    /// back. With the probe on the mailbox neither ask ever answered; now
    /// the probe runs off it, the inbound ask answers and the sweep applies.
    #[tokio::test]
    async fn sweep_probe_may_ask_tasks_back() {
        let (actor, probe, id, _dir) = asking_rig().await;
        probe.gate.notify_one();
        actor.tell(Sweep).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), probe.asked.notified())
            .await
            .expect("the probe's ask into tasks never answered");
        tokio::time::timeout(
            Duration::from_secs(5),
            actor.ask(ListTasks(TaskFilter::default())),
        )
        .await
        .expect("tasks mailbox held by the sweep")
        .unwrap();
        assert!(orphaned(&actor, &id).await, "the sweep did not apply");
    }

    /// Audit #1, the other edge: `EpisodeClosing` answers while a sweep's
    /// probe is still out (its ask into tasks pending behind the gate).
    #[tokio::test]
    async fn episode_closing_answers_while_probe_is_out() {
        let (actor, probe, id, _dir) = asking_rig().await;
        actor.tell(Sweep).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), probe.asked.notified())
            .await
            .expect("the probe's ask into tasks never answered");
        let blocked = tokio::time::timeout(
            Duration::from_secs(5),
            actor.ask(EpisodeClosing {
                agent: "lead".into(),
                session: "s-lead".into(),
            }),
        )
        .await
        .expect("tasks mailbox held by the sweep")
        .unwrap();
        assert!(blocked.is_empty());
        probe.gate.notify_one();
        assert!(orphaned(&actor, &id).await, "the sweep did not apply");
    }

    /// 238: `ReleaseStream` dispatches inline instead of self-sending `Dispatch`
    /// onto our own bounded mailbox — even when the mailbox is full, it completes
    /// without deadlocking, fences the closed stream's checkout, and re-dispatches
    /// the released wake.
    #[tokio::test]
    async fn release_stream_dispatches_inline_with_full_mailbox() {
        let mut r = ledger::tests::rig().await;
        let router = r.router.clone();
        router.streams.lock().unwrap().insert("ops".into(), 2);
        let t1 = r.task("agent:ops").await;
        let t2 = r.task("agent:ops").await;
        let batch = r.ledger.dispatch().await.unwrap();
        assert_eq!(batch.len(), 2);
        r.ledger
            .delivered(&batch[0].wake, Some("d-ops"))
            .await
            .unwrap();
        r.ledger
            .delivered(&batch[1].wake, Some("s1-ops"))
            .await
            .unwrap();
        r.ledger
            .checkout(&t1.id, "d-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .checkout(&t2.id, "s1-ops", "agent:ops")
            .await
            .unwrap();
        router.delivered.lock().unwrap().clear();

        // Capacity-1 bounded mailbox: once `ReleaseStream` is popped by the actor
        // and we enqueue `GetTask` behind it, the mailbox is 100% full. A self-send
        // `ctx.actor_ref().tell(Dispatch).await` inside `ReleaseStream` would
        // deadlock permanently here.
        let actor = Tasks::spawn_with_mailbox(
            Tasks {
                ledger: r.ledger,
                escalations: Default::default(),
                action_runner: Default::default(),
            },
            kameo::mailbox::bounded(1),
        );
        actor
            .tell(ReleaseStream("s1-ops".into()))
            .try_send()
            .expect("initial slot free");
        tokio::task::yield_now().await;
        let get_task = tokio::time::timeout(
            Duration::from_secs(5),
            actor.ask(GetTask(t2.id.clone())).enqueue(),
        )
        .await
        .expect("enqueue GetTask timed out")
        .expect("enqueue GetTask failed");

        let t2_after = tokio::time::timeout(Duration::from_secs(5), get_task)
            .await
            .expect("ReleaseStream deadlocked on full bounded mailbox")
            .expect("GetTask failed");
        let co = t2_after.checkout.expect("t2 checkout kept as fenced");
        assert!(co.orphaned, "t2 checkout must be fenced");
        assert_eq!(co.epoch, 2);

        // Inline dispatch must have re-dispatched the released wake for ops.
        let mut saw_delivery = false;
        for _ in 0..200 {
            if !router.delivered.lock().unwrap().is_empty() {
                saw_delivery = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(saw_delivery, "ReleaseStream did not dispatch released wake");
    }

    #[tokio::test]
    async fn project_of_cwd_never_returns_archived_project() {
        let _g = crate::rank::tests::ARCHIVE_TEST_LOCK.lock().await;
        ::tools::project_gate::set_archived_projects(["Frozen".to_owned()]);
        let rows = [
            (Some("/repo/a"), Some("Frozen")),
            (Some("/repo/a"), Some("Active")),
            (Some("/repo/b"), Some("Frozen")),
        ];
        assert_eq!(
            pick_active_project_of_cwd(rows, "/repo/a").as_deref(),
            Some("Active")
        );
        assert_eq!(pick_active_project_of_cwd(rows, "/repo/b"), None);
        ::tools::project_gate::set_archived_projects(Vec::<String>::new());
    }
}
