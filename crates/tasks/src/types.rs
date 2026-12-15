//! Public types of tasks (67 §7). Everything that crosses the RPC surface
//! (`tasks_list`, `task_*`) is exported to TypeScript.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Task id: uuidv7 as text.
#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
    kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(transparent)]
pub struct TaskId(pub String);

impl TaskId {
    /// A fresh uuidv7 id.
    pub fn new() -> Self {
        Self(uuid::Uuid::now_v7().to_string())
    }
}

impl Default for TaskId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a task is in its life (67 §7.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// Created, not dispatched: no wake, no placement, not in any desk inbox.
    Backlog,
    /// Queued for the owner: woken, placed, in the desk inbox; not checked out.
    Todo,
    /// Checked out by the owner's session.
    Doing,
    /// Owner finished; waits for the reviewer.
    Review,
    /// Waiting on a decision, a person or another task.
    Blocked,
    /// Reviewer approved.
    Done,
    /// Dropped.
    Cancelled,
}

impl TaskState {
    /// The serde name (`todo`, `doing`, …), also the `tasks.state` column value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Backlog => "backlog",
            Self::Todo => "todo",
            Self::Doing => "doing",
            Self::Review => "review",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }
}

/// How soon a task wants attention (132 D4). The user alone sets it; one
/// [`crate::rank::rank`] orders the inbox and an agent's wake dispatch by it.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    /// Its own group at the top of the rail.
    Urgent,
    /// Before the ordinary.
    High,
    /// The default.
    #[default]
    Medium,
    /// When nothing else waits.
    Low,
}

impl Priority {
    /// agentbox weights: 9 / 7 / 5 / 2.
    pub const fn weight(self) -> u32 {
        match self {
            Self::Urgent => 9,
            Self::High => 7,
            Self::Medium => 5,
            Self::Low => 2,
        }
    }

    /// Column value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Urgent => "urgent",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }

    /// The inverse of [`Self::as_str`]; `None` for anything else.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "urgent" => Some(Self::Urgent),
            "high" => Some(Self::High),
            "medium" => Some(Self::Medium),
            "low" => Some(Self::Low),
            _ => None,
        }
    }
}

/// Who owns (or reviews) a task. JSON: `{ "type": "agent", "name": "ops" }` |
/// `{ "type": "user" }`; text (columns, filters, prompts): `agent:ops` | `user`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type", content = "name", rename_all = "snake_case")]
pub enum Owner {
    /// A roster agent by name.
    Agent(String),
    /// The user.
    User,
    /// The harness itself: reviewer of a schedule task its `until` closed (67 §7.4).
    System,
}

impl fmt::Display for Owner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Agent(name) => write!(f, "agent:{name}"),
            Self::User => f.write_str("user"),
            Self::System => f.write_str("system"),
        }
    }
}

impl Owner {
    /// Parse `agent:<name>`, `user`, `system`, or a bare agent name (same lenient rules as `task_create`).
    pub fn parse_flexible(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(format!(
                "expected agent:<name>, user, or bare agent name, got {raw:?}"
            ));
        }
        match trimmed {
            "user" => Ok(Self::User),
            "system" => Ok(Self::System),
            _ => match trimmed.strip_prefix("agent:") {
                Some(name) if !name.is_empty() => Ok(Self::Agent(name.to_owned())),
                Some(_) => Err(format!(
                    "expected agent:<name>, user, or bare agent name, got {raw:?}"
                )),
                None => Ok(Self::Agent(trimmed.to_owned())),
            },
        }
    }
}

impl FromStr for Owner {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "user" => Ok(Self::User),
            "system" => Ok(Self::System),
            _ => s
                .strip_prefix("agent:")
                .filter(|n| !n.is_empty())
                .map(|n| Self::Agent(n.to_owned()))
                .ok_or_else(|| format!("owner: expected agent:<name> or user, got {s:?}")),
        }
    }
}

/// The session working a task right now (67 §7.5, decision 21).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Checkout {
    /// Work session id.
    pub session: String,
    /// Engine the session runs on.
    pub engine: String,
    /// Bumped on every checkout, so a resumed task's stale writer loses.
    pub epoch: u32,
    /// Last progress note (ms since epoch); the orphan timer runs from here.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub progress_at_ms: u64,
    /// Set by the orphan sweep (67 §7.5): the session is presumed lost; the
    /// next checkout may take the task and bumps `epoch`.
    #[serde(default)]
    pub orphaned: bool,
    /// Set with `orphaned` when the sweep took the session onto `engine`
    /// (68 §4.4): the `Resume` wake continues that session.
    #[serde(default)]
    pub taken: bool,
}

/// Accent colours a task may carry: the project palette of the desktop
/// (`lib/project-style.ts` `COLORS`) — change both together.
pub const ACCENTS: &[&str] = &[
    "ochre",
    "carnelian",
    "malachite",
    "faience",
    "lapis",
    "nile",
    "umber",
    "slate",
    "sand",
    "plum",
];

/// An `accent` as written (`task_update`, the tool): `""`/`"none"` clears it, a
/// palette name sets it, anything else is refused naming the palette.
pub fn parse_accent(s: &str) -> Result<Option<String>, String> {
    let s = s.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let lower = s.to_ascii_lowercase();
    match ACCENTS.contains(&lower.as_str()) {
        true => Ok(Some(lower)),
        false => Err(format!(
            "unknown accent {s:?}: one of {} or none",
            ACCENTS.join(", ")
        )),
    }
}

/// Rolled-up model-call cost over every session attributed to a task.
///
/// Checkout sessions contribute only calls whose `created_at` falls inside one
/// of the task's checkout windows; child sessions spawned in-window and their
/// transitive descendants contribute whole-session totals. Token sums count
/// `input_tokens + output_tokens` (excluding `cache_read_tokens` and
/// `cache_write_tokens`).
///
/// Because attribution is computed per task from each task's own checkout
/// windows, a single session holding overlapping checkouts on multiple `doing`
/// tasks attributes calls (and child sessions spawned) inside the overlap to
/// every overlapping task — summing `TaskCost` across tasks double-counts those
/// shared calls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TaskCost {
    /// Total model calls across attributed sessions (counts settled, failed, pending, and unresolved rows; excludes `not_dispatched`).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub calls: u64,
    /// Sum of `input_tokens` across attributed sessions (excludes `cache_read_tokens` and `cache_write_tokens`).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub input_tokens: u64,
    /// Sum of `output_tokens` across attributed sessions (excludes `cache_read_tokens` and `cache_write_tokens`).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub output_tokens: u64,
    /// Distinct child sessions attributed to the task.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub children: u64,
    /// Distinct sessions attributed to the task in total.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub sessions: u64,
}

/// Outlier cost flag set when a task's token spend exceeds 5x the median of
/// same-owner done peers (at least 3 done peers with non-null cost required).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TaskCostFlag {
    /// `metric / median`, rounded up (ceil) to 1 decimal place (always `>= 5.1` when flagged).
    pub ratio: f64,
    /// Median of the same metric across same-owner done peers.
    pub median: f64,
    /// Metric basis (`"tokens"` = `input_tokens + output_tokens`, excluding cache tokens).
    pub basis: String,
}

/// Warm working directory reused across stages of a graph task (243 D7, D12).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct StageTree {
    /// Engine (mesh id / hostname) on which `path` lives.
    pub engine: String,
    /// Absolute path on `engine` (e.g. `<data_dir>/trees/<task-id>`).
    pub path: String,
    /// Git branch checked out in the tree, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Git HEAD commit SHA, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

/// Verdict answered by the holder of a `verdict: true` graph stage (243 D9, D15).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum StageVerdict {
    /// Approve / accept the work and evaluate `when: accept`.
    Accept,
    /// Send the work back and evaluate `when: send_back`.
    SendBack,
}

impl StageVerdict {
    /// Lowercase wire name (`"accept"` or `"send_back"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::SendBack => "send_back",
        }
    }
}

/// User decision on a `role: user` graph stage with `approve`/`refuse` transitions (243 D4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum UserDecision {
    /// User approved (`when: approve`).
    Approve,
    /// User refused (`when: refuse`).
    Refuse,
}

/// The task record (67 §7.1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Task {
    /// uuidv7.
    pub id: TaskId,
    /// Human-readable project-scoped key (e.g. `"T-412"`), assigned at create and backfilled.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub key: Option<String>,
    /// One line.
    pub title: String,
    /// Markdown.
    pub brief: String,
    /// Exactly one owner.
    pub owner: Owner,
    /// State.
    pub state: TaskState,
    /// Who marks it done; `None` = the owner's `reports_to`.
    pub reviewer: Option<Owner>,
    /// Task ids, `decision:<approval id>`, `person:<name>`.
    pub blockers: Vec<String>,
    /// Tasks whose `blockers` name this one (the inverse, computed on read, never stored).
    #[serde(default)]
    pub blocks: Vec<TaskId>,
    /// 214 A1: task ids that were in `blockers` until that task closed (done/cancelled) —
    /// the finished dependencies, kept for the graph. A manual removal does not add here.
    #[serde(default)]
    pub resolved_blockers: Vec<TaskId>,
    /// Delegation tree.
    pub parent: Option<TaskId>,
    /// Project label (`agent`'s `projects.name`, the session project); `None` = no project.
    pub project: Option<String>,
    /// Engine name, written by theuth at delegation (67 §8).
    #[serde(rename = "where")]
    pub where_: Option<String>,
    /// `native` | `omp` | `opencode` | `claude`, written by theuth (67 §8).
    pub harness: Option<String>,
    /// Linked external tickets (URLs).
    pub external: Vec<String>,
    /// Thread document id (59): comments, questions, answers, notes.
    pub thread: Option<String>,
    /// Current checkout, while `doing`.
    pub checkout: Option<Checkout>,
    /// Routine provenance: `(schedule name, fire time ms)`; the coalescing key (67 §7.4).
    #[cfg_attr(feature = "ts", ts(type = "[string, number] | null"))]
    pub schedule: Option<(String, u64)>,
    /// `agent:<name>` | `user` | `system`.
    pub created_by: String,
    /// ms since epoch.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub created_ms: u64,
    /// ms since epoch.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub updated_ms: u64,
    /// Consecutive wakes that changed no field (67 §7.3 back-off).
    pub no_progress_count: u32,
    /// Back-off: no wake is delivered before this (ms since epoch).
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub next_wake_after_ms: Option<u64>,
    /// Acceptance criteria (70 DESK-PROTOCOL): what `done` is judged against
    /// first. Drafted from the brief by whoever creates the task when the user
    /// did not state it; `None` = judged on the user's evident intention, and
    /// then self-review is not allowed.
    #[serde(default)]
    pub done_when: Option<String>,
    /// Things attached to the task (70 TASK-ATTACHMENTS): the same references a chat
    /// message carries (design 66) — notes, knowledge, artifacts, chats, meetings. A desk
    /// sees them as `[attached …]` lines under the brief and reads them with the per-kind tools.
    #[serde(default)]
    pub attachments: Vec<agent::attach::AttachRef>,
    /// How soon it wants attention (132 D4); the user alone sets it.
    #[serde(default)]
    pub priority: Priority,
    /// 182 D1: the engine (mesh id) that works the task — only it dispatches,
    /// checks out and sweeps it; `None` = a legacy row, worked by the hub
    /// lease holder. Stamped at creation; changed only by `task_move_home`.
    #[serde(default)]
    pub home: Option<String>,
    /// Rolled-up model-call cost over every session attributed to this task (computed on read).
    #[serde(default)]
    pub cost: Option<TaskCost>,
    /// Outlier cost flag when total tokens exceed 5x the median of same-owner done peers (computed on read).
    #[serde(default)]
    pub cost_flag: Option<TaskCostFlag>,
    /// Item this task belongs to (at most one); `None` = not in any item.
    #[serde(default)]
    pub item: Option<ItemId>,
    /// Accent colour, a palette name from [`ACCENTS`]; `None` = no accent. Display only
    /// (graph cards, board cards); a child without one may show its nearest ancestor's.
    #[serde(default)]
    pub accent: Option<String>,
    /// 243 D7: pinned graph `<name>@<version>`; `None` = `freeform` (today's routing).
    #[serde(default)]
    pub graph: Option<String>,
    /// 243 D7: current stage id; `None` under freeform; `"@manager"` while sent back (D9).
    #[serde(default)]
    pub stage: Option<String>,
    /// 243 D7: filled `params` of the graph.
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// 243 D7: filer's explicit role holders (`role` → `Owner`).
    #[serde(default)]
    pub assign: BTreeMap<String, Owner>,
    /// 243 D7: traversals per back edge, e.g. `"gate>build"` → `1`.
    #[serde(default)]
    pub rounds: BTreeMap<String, u32>,
    /// 243 D7, D12: warm stage tree directory.
    #[serde(default)]
    pub tree: Option<StageTree>,
}

impl Task {
    /// Human-readable key (`"T-412"`) when assigned, falling back to the raw UUID.
    pub fn display_key(&self) -> &str {
        self.key.as_deref().unwrap_or(self.id.0.as_str())
    }
}

/// Why an agent is woken (67 §7.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WakeReason {
    /// A task was assigned to it.
    Assigned,
    /// A thread entry on one of its tasks.
    Comment,
    /// Named in a chat message or a thread.
    Mention,
    /// A schedule fired (67 §7.4).
    Schedule,
    /// A decision or question it waited on was answered.
    Answer,
    /// A task it reviews entered `review`.
    Review,
    /// Its checkout's engine was lost; resume elsewhere (67 §7.5).
    Resume,
    /// Sent back from review to `doing`/`todo`; pick it up again.
    Resumed,
    /// `/wake`, the board, the CLI.
    Manual,
    /// A task was handed to it by its previous owner (70 DESK-PROTOCOL: the
    /// fit check); the thread says why.
    Reassigned,
    /// Every blocker of a task it owns is resolved: the work it delegated or
    /// waited on is in.
    BlockersResolved,
    /// Every child of a task it owns is done or cancelled.
    ChildrenCompleted,
    /// Engine-detected team health anomaly on a direct report.
    Anomaly,
}

impl WakeReason {
    /// The serde name, also the `wakes.reason` column value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Assigned => "assigned",
            Self::Comment => "comment",
            Self::Mention => "mention",
            Self::Schedule => "schedule",
            Self::Answer => "answer",
            Self::Review => "review",
            Self::Resume => "resume",
            Self::Resumed => "resumed",
            Self::Manual => "manual",
            Self::Reassigned => "reassigned",
            Self::BlockersResolved => "blockers_resolved",
            Self::ChildrenCompleted => "children_completed",
            Self::Anomaly => "anomaly",
        }
    }

    /// Every reason, for the store's "not applicable" filters.
    pub const ALL: [Self; 13] = [
        Self::Assigned,
        Self::Comment,
        Self::Mention,
        Self::Schedule,
        Self::Answer,
        Self::Review,
        Self::Resume,
        Self::Resumed,
        Self::Manual,
        Self::Reassigned,
        Self::BlockersResolved,
        Self::ChildrenCompleted,
        Self::Anomaly,
    ];

    /// Whether a wake with this reason still has a purpose on a task in
    /// `state` (STALE-WAKE-DESKS). A closed task wants nobody — except an
    /// `answer` on a `done` one (132 D3: the reviewer's next move, `**next**`
    /// in the thread, is the owner's to pick up); `review` is the reviewer's
    /// move (and the manager's on a `blocked: no continuation`); the "pick it
    /// up" reasons need the task open for work; the rest (comment, mention,
    /// answer, manual, schedule, anomaly) hold in any open state.
    pub const fn applies_to(self, state: TaskState) -> bool {
        use TaskState::*;
        match self {
            Self::Answer if matches!(state, Done) => true,
            _ if matches!(state, Done | Cancelled) => false,
            Self::Review => matches!(state, Review | Blocked),
            Self::Assigned
            | Self::Reassigned
            | Self::Resume
            | Self::Resumed
            | Self::BlockersResolved
            | Self::ChildrenCompleted => {
                matches!(state, Todo | Doing)
            }
            Self::Comment
            | Self::Mention
            | Self::Schedule
            | Self::Answer
            | Self::Manual
            | Self::Anomaly => true,
        }
    }

    /// Coalescing priority when multiple unclaimed wakes arrive for the same
    /// `(agent, task)`. Higher wins:
    /// `assigned / reassigned / review / blockers_resolved / children_completed`
    /// (and `resume / resumed / schedule / manual / anomaly`) > `answer` > `mention` > `comment`.
    pub const fn priority(self) -> u8 {
        match self {
            Self::Assigned
            | Self::Reassigned
            | Self::Review
            | Self::BlockersResolved
            | Self::ChildrenCompleted
            | Self::Resume
            | Self::Resumed
            | Self::Schedule
            | Self::Manual
            | Self::Anomaly => 4,
            Self::Answer => 3,
            Self::Mention => 2,
            Self::Comment => 1,
        }
    }

    /// Whether this wake is a thread-activity chatter wake (`comment` or
    /// `mention`) whose payload is carried by `<comments>` on any co-occurring
    /// wake and may therefore be absorbed into an unclaimed wake for the same
    /// `(agent, task)`.
    ///
    /// Distinct lifecycle wakes (`assigned`, `reassigned`, `review`,
    /// `blockers_resolved`, `children_completed`, `resume`, `resumed`,
    /// `schedule`, `manual`, `answer`) carry distinct protocol semantics
    /// (`applies_to`, blocked-gate bypass, taken-session resume, nudge row,
    /// answer-class priority) and must never absorb each other.
    pub const fn is_absorbable(self) -> bool {
        matches!(self, Self::Comment | Self::Mention)
    }
}

/// One row of `wakes` (67 §7.3): coalesced on `key`.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Wake {
    /// uuidv7.
    pub id: String,
    /// Agent name (no `agent:` prefix).
    pub agent: String,
    /// The task, when the wake is about one.
    pub task: Option<TaskId>,
    /// Why.
    pub reason: WakeReason,
    /// Idempotency key `(agent, task, reason)` as text.
    pub key: String,
    /// Times it was raised before being claimed.
    pub count: u32,
    /// Desk session that took it; `None` while queued.
    pub claimed_by: Option<String>,
    /// ms since epoch.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub created_ms: u64,
    /// Optional structured/plain-text payload carried by the wake (e.g. team-health anomaly evidence).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub body: Option<String>,
}

/// Summary of a stale `doing` task returned by [`crate::StaleDoing`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleDoingTask {
    /// Stale task id.
    pub id: TaskId,
    /// Checkout session id, when the task has one.
    pub session: Option<String>,
}

impl Wake {
    /// The coalescing key for `(agent, task, reason)` (67 §7.3).
    pub fn key_of(agent: &str, task: Option<&TaskId>, reason: WakeReason) -> String {
        format!(
            "{agent}|{}|{}",
            task.map_or("", |t| t.0.as_str()),
            reason.as_str()
        )
    }
}

/// One comment carried alongside a `comment` wake delivery (internal, not on the RPC wire).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WakeComment {
    /// Author (`user`, `agent:<name>`, …).
    pub actor: String,
    /// When the comment was posted (ms since epoch).
    pub at_ms: u64,
    /// Full markdown text of the comment.
    pub text: String,
}

/// How an episode leaves a task it checked out (67 §7.3, decision 12).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Disposition {
    /// Marked done by its reviewer.
    Done,
    /// Handed to a reviewer.
    Review {
        /// Who reviews.
        reviewer: Owner,
    },
    /// Waiting on something named.
    Blocked {
        /// `decision:<id>`, `person:<name>`, a task id, or free text.
        on: String,
    },
    /// A child task exists with another owner.
    Delegated {
        /// The child.
        to: TaskId,
    },
    /// Something will wake it: a schedule, a reminder, a live child.
    Continuing {
        /// What will.
        by: String,
    },
    /// 243 D9: return a graph task to the holder's manager (`@manager`).
    Returned {
        /// Why the holder returned the task.
        why: String,
    },
}

/// Why a task is `done` (70 DESK-PROTOCOL, Sky's ruling): the reviewer judges
/// against `done_when` first, the user's evident intention second, and third
/// the follow-up tasks that carry the work on. Written into the thread as
/// `done because: …`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DoneBecause {
    /// `done_when` is met.
    CriteriaMet,
    /// No explicit criteria, or they miss the point: the user's evident intention is met.
    IntentMet,
    /// The work continues in follow-up tasks that naturally follow this one.
    FollowUpsFiled {
        /// The follow-ups.
        tasks: Vec<TaskId>,
    },
}

impl std::fmt::Display for DoneBecause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CriteriaMet => f.write_str("criteria met"),
            Self::IntentMet => f.write_str("intent met"),
            Self::FollowUpsFiled { tasks } => {
                write!(
                    f,
                    "follow-ups filed ({})",
                    tasks
                        .iter()
                        .map(|t| t.0.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        }
    }
}

/// One row of `task_events`: a field-level change (67 §7.2).
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TaskEvent {
    /// ms since epoch.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub at_ms: u64,
    /// `agent:<name>` | `user` | `system`.
    pub actor: String,
    /// Session that wrote it, when one did.
    pub session: Option<String>,
    /// Field name (`state`, `owner`, `comment`, …).
    pub field: String,
    /// Previous value as text.
    pub before: Option<String>,
    /// New value as text.
    pub after: Option<String>,
}

/// `tasks_list` filter; every field narrows, all `None` = every task.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(default)]
pub struct TaskFilter {
    /// `agent:<name>` | `user`.
    pub owner: Option<String>,
    /// Any of these states.
    pub state: Option<Vec<TaskState>>,
    /// `where` equals this engine name.
    pub engine: Option<String>,
    /// `project` equals this label.
    pub project: Option<String>,
    /// `item` equals this item id.
    pub item: Option<String>,
    /// 182 D3: only tasks this engine works (homed here; a legacy row while
    /// it holds the lease) — `task_inbox`.
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub here: bool,
}

/// `task_create` input. Missing `owner` = `user`; `reviewer` defaults per 67 §7.1;
/// `state` (`backlog` | `todo`) defaults to `backlog` on the wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TaskCreate {
    /// `backlog` (default: created, not dispatched) or `todo` (the owner is woken).
    #[serde(default = "TaskCreate::default_state")]
    pub state: TaskState,
    /// One line.
    pub title: String,
    /// Markdown.
    pub brief: String,
    /// Owner.
    pub owner: Owner,
    /// Reviewer; `None` = the owner's `reports_to`.
    #[serde(default)]
    pub reviewer: Option<Owner>,
    /// Parent task for delegation.
    #[serde(default)]
    pub parent: Option<TaskId>,
    /// Project label.
    #[serde(default)]
    pub project: Option<String>,
    /// Engine name.
    #[serde(default, rename = "where")]
    pub where_: Option<String>,
    /// Harness.
    #[serde(default)]
    pub harness: Option<String>,
    /// External ticket URLs.
    #[serde(default)]
    pub external: Vec<String>,
    /// Acceptance criteria; `None` = none stated (the creator should draft them from the brief).
    #[serde(default)]
    pub done_when: Option<String>,
    /// Attached references (design 66 refs), deduplicated by kind + id.
    #[serde(default)]
    pub attachments: Vec<agent::attach::AttachRef>,
    /// Priority; `None` = medium. The ledger refuses it from an agent.
    #[serde(default)]
    pub priority: Option<Priority>,
    /// Task ids or `decision:<id>` / `person:<name>` entries this task waits on — the
    /// dependency edges of a plan, set at create time. Checked as in `task_update`: duplicates
    /// dropped; an unknown task id or a list that would form a cycle refused. A `todo` task
    /// with an open blocker is created `blocked`.
    #[serde(default)]
    pub blockers: Vec<String>,
    /// Accent colour: a name from [`ACCENTS`]; `""` or `"none"` clears it.
    #[serde(default)]
    pub accent: Option<String>,
    /// Optional short reason for setting `priority` (recorded in the task thread).
    #[serde(default)]
    pub why: Option<String>,
    /// Item id (or `"Upkeep"` to auto-create/use the project's built-in Upkeep item; `""` /
    /// `"none"` explicitly detaches even when `parent` belongs to an item). When omitted, a
    /// child task inherits its parent's item.
    #[serde(default)]
    pub item: Option<String>,
    /// 243 D7: execution graph name (pinned to `<name>@<version>` at creation); `None` or
    /// `"freeform"` runs today's freeform routing.
    #[serde(default)]
    pub graph: Option<String>,
    /// 243 D7: filled parameters for the execution graph.
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// 243 D7: filer's explicit role assignments (`role` → `Owner`).
    #[serde(default)]
    pub assign: BTreeMap<String, Owner>,
}

impl TaskCreate {
    const fn default_state() -> TaskState {
        TaskState::Backlog
    }
}

/// What a [`TaskChanged`] reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TaskChangeKind {
    /// A new task.
    Created,
    /// Any field (title, brief, priority, project, blockers, owner, …) but the state.
    Updated,
    /// The state.
    Moved,
    /// A comment or progress note in the thread.
    Commented,
    /// The row is gone.
    Deleted,
}

/// Bus event (214 D3): a task row changed — the UI's live board and graph refetch on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct TaskChanged {
    /// The task.
    pub id: TaskId,
    /// Its project label after the change.
    pub project: Option<String>,
    /// What changed.
    pub kind: TaskChangeKind,
}

impl wire::WireEvent for TaskChanged {
    const TOPIC: &'static str = "tasks.changed";
}

/// `task_update` patch: `Some` = set, `None` = leave. Guarded transitions
/// (`state` under a checkout, `done` needing a reviewer) are checked by the actor.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, optional_fields = nullable))]
#[serde(default)]
pub struct TaskPatch {
    /// Title.
    pub title: Option<String>,
    /// Brief.
    pub brief: Option<String>,
    /// Owner.
    pub owner: Option<Owner>,
    /// Reviewer.
    pub reviewer: Option<Owner>,
    /// State.
    pub state: Option<TaskState>,
    /// Blockers, replaced whole.
    pub blockers: Option<Vec<String>>,
    /// Engine name.
    #[serde(rename = "where")]
    pub where_: Option<String>,
    /// Project label; `""` clears it.
    pub project: Option<String>,
    /// Harness.
    pub harness: Option<String>,
    /// External URLs, replaced whole.
    pub external: Option<Vec<String>>,
    /// Acceptance criteria.
    pub done_when: Option<String>,
    /// Attached references, replaced whole; each added/removed one is an `attached`/`detached` event.
    pub attachments: Option<Vec<agent::attach::AttachRef>>,
    /// Required from an agent moving a task to `done`; `user`/`system` default to intent met.
    pub done_because: Option<DoneBecause>,
    /// Priority; the user only (the ledger refuses agents).
    pub priority: Option<Priority>,
    /// Parent task id (the untyped hierarchy: any task may be a parent and a child, at any
    /// depth); `""` or `"none"` clears it. A parent that would make the task its own
    /// ancestor is refused.
    pub parent: Option<String>,
    /// Accent colour: a name from [`ACCENTS`]; `""` or `"none"` clears it.
    pub accent: Option<String>,
    /// Optional short reason for changing `priority` (recorded in the task thread).
    pub why: Option<String>,
    /// Move task to this item id (or `"Upkeep"` for the project's built-in Upkeep item; `""` /
    /// `"none"` clears it). Moving records an event on both items; when the last open task
    /// leaves, the source item closes as done (Upkeep never closes).
    pub item: Option<String>,
    /// 243 D12: set or update the stage tree (`tree: new` stages).
    pub tree: Option<StageTree>,
    /// 243 D7/D15: set or switch execution graph on a `backlog` (unstarted) task (`"freeform"` /
    /// `""` detaches); once started, switching graphs requires `task_route`.
    pub graph: Option<String>,
    /// 243 D7/D15: update graph parameters (merged onto existing params when keeping the same
    /// graph; validated against the graph's `params`).
    pub params: Option<BTreeMap<String, String>>,
    /// 243 D7/D15: replace explicit role assignments (`role` → `Owner`), validated with D6
    /// `validate_explicit_assign`.
    pub assign: Option<BTreeMap<String, Owner>>,
}

/// Item id: uuidv7 as text (same scheme as [`TaskId`]).
#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
    kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(transparent)]
pub struct ItemId(pub String);

impl ItemId {
    /// A fresh uuidv7 id.
    pub fn new() -> Self {
        Self(uuid::Uuid::now_v7().to_string())
    }

    /// Deterministic per-project Upkeep item id (UUIDv5 over `NAMESPACE_OID`).
    ///
    /// Expects an already-normalized project name (`None` = unfiled). Uses no
    /// per-engine salt so concurrent callers and replicated mesh peers derive
    /// the exact same primary key and converge via `ON CONFLICT(id)` / LWW.
    pub fn upkeep_for(project: Option<&str>) -> Self {
        let mut key = Vec::with_capacity(32 + project.map_or(0, str::len));
        match project {
            None => key.extend_from_slice(b"theuth/tasks/upkeep/unfiled"),
            Some(p) => {
                key.extend_from_slice(b"theuth/tasks/upkeep/project/");
                key.extend_from_slice(p.as_bytes());
            }
        }
        Self(uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, &key).to_string())
    }
}

impl Default for ItemId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for ItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Computed status of an item (never set by hand).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    /// Any task is `doing`.
    Moving,
    /// None `doing`, some in `review`.
    InReview,
    /// Everything open is `blocked` ONLY on open tasks in other items.
    Waiting,
    /// Only `todo` (or empty item).
    Ready,
    /// Every task is `done` or `cancelled` (or the last open task left).
    Done,
    /// Everything open is `blocked`, with at least one task blocked inside this item or on a non-task blocker.
    Blocked,
}

impl ItemStatus {
    /// Serde / display name (`moving`, `in_review`, `waiting`, `ready`, `done`, `blocked`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Moving => "moving",
            Self::InReview => "in_review",
            Self::Waiting => "waiting",
            Self::Ready => "ready",
            Self::Done => "done",
            Self::Blocked => "blocked",
        }
    }
}

/// Counts of tasks in an item by [`TaskState`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ItemCounts {
    /// Tasks in `backlog`.
    pub backlog: u32,
    /// Tasks in `todo`.
    pub todo: u32,
    /// Tasks in `doing`.
    pub doing: u32,
    /// Tasks in `review`.
    pub review: u32,
    /// Tasks in `blocked`.
    pub blocked: u32,
    /// Tasks in `done`.
    pub done: u32,
    /// Tasks in `cancelled`.
    pub cancelled: u32,
}

/// A review or decision on a task in an item whose reviewer or target is the user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ItemWaiting {
    /// Task id.
    pub task: TaskId,
    /// Human-readable key of `task` (e.g. `"T-412"`).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub task_key: Option<String>,
    /// Task title.
    pub title: String,
    /// `review` or `decision`.
    pub kind: crate::packet::PacketKind,
    /// Packet key (`review:<task>` or `decision:<id>`).
    pub key: String,
    /// When it began waiting (ms since epoch).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub since_ms: u64,
    /// Summary or question head sentence.
    pub head: String,
}

/// Cross-item dependency edge: `count` blocker links from tasks in `from` (A) to tasks in `to` (B).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct CrossItemEdge {
    /// Item containing the blocked task(s).
    pub from: ItemId,
    /// Item containing the blocker task(s).
    pub to: ItemId,
    /// Number of blocker links for the `(from, to)` pair.
    pub count: u32,
}

/// One derived item-to-item dependency (`depends_on` or `blocks`), computed at read time from open crossing task blockers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ItemDep {
    /// The other item's id.
    pub item: ItemId,
    /// The other item's name.
    pub name: String,
    /// Number of open crossing blocker edges between the two items.
    pub count: u32,
}

/// One row of `item_events`: an item-level lifecycle or task-move event.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ItemEvent {
    /// uuidv7 event id.
    pub id: String,
    /// Item this event belongs to.
    pub item: ItemId,
    /// Event kind (`created`, `updated`, `task_moved`, `closed`, `reopened`).
    pub kind: String,
    /// Task involved (e.g. moved task).
    pub task: Option<TaskId>,
    /// Source item on a task move.
    pub from_item: Option<ItemId>,
    /// Target item on a task move.
    pub to_item: Option<ItemId>,
    /// Actor (`user`, `agent:<name>`, `system`).
    pub actor: String,
    /// ms since epoch.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub at_ms: u64,
}

/// The item record: the level above tasks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Item {
    /// uuidv7.
    pub id: ItemId,
    /// Human-readable project-scoped item key (e.g. `"T-I7"`).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub key: Option<String>,
    /// Project label (`None` = unfiled).
    pub project: Option<String>,
    /// Short name.
    pub name: String,
    /// One-sentence outcome.
    pub outcome: String,
    /// Owner.
    pub owner: Owner,
    /// Whether this is the project's built-in Upkeep item (auto-created on first use; never closes).
    #[serde(default)]
    pub is_upkeep: bool,
    /// ms since epoch.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub created_ms: u64,
    /// ms since epoch when closed (`None` while open; always `None` for Upkeep).
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub closed_ms: Option<u64>,
    /// Computed status (never set by hand).
    pub status: ItemStatus,
    /// Task counts by state.
    pub counts: ItemCounts,
    /// Reviews or decisions on this item's tasks whose reviewer or target is the user.
    #[serde(default)]
    pub waiting_on_you: Vec<ItemWaiting>,
    /// Cross-item edges: tasks in this item (`from`) blocked on tasks in another item (`to`), counted per `(from, to)` pair.
    #[serde(default)]
    pub cross_item_edges: Vec<CrossItemEdge>,
    /// Derived item dependencies: other items holding open blocker tasks that open tasks in this item wait on.
    #[serde(default)]
    pub depends_on: Vec<ItemDep>,
    /// Derived reverse dependencies: other items whose open tasks wait on open blocker tasks in this item.
    #[serde(default)]
    pub blocks: Vec<ItemDep>,
    /// Ordered list of tasks in this item.
    #[serde(default)]
    pub tasks: Vec<Task>,
    /// Item-level events (populated on `item_get`, including task move events recorded on both items).
    #[serde(default)]
    pub events: Vec<ItemEvent>,
}

impl Item {
    /// Human-readable key (`"T-I7"`) when assigned, falling back to the raw UUID.
    pub fn display_key(&self) -> &str {
        self.key.as_deref().unwrap_or(self.id.0.as_str())
    }
}

/// Resolution result for one human-readable task or item key (`resolve_task_keys`).
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ResolvedKey {
    /// `"task"` or `"item"`.
    pub kind: String,
    /// Canonical UUID of the resolved task or item.
    pub id: String,
    /// Current human-readable key of the task or item (e.g. `"T-412"` or `"T-I7"`).
    pub key: String,
    /// Task title or item name.
    pub title: String,
}

/// `item_create` input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ItemCreate {
    /// Short name.
    pub name: String,
    /// One-sentence outcome.
    #[serde(default)]
    pub outcome: String,
    /// Project label (`None` = unfiled).
    #[serde(default)]
    pub project: Option<String>,
    /// Owner (`user` by default on the wire).
    #[serde(default = "ItemCreate::default_owner")]
    pub owner: Owner,
}

impl ItemCreate {
    fn default_owner() -> Owner {
        Owner::User
    }
}

/// `item_update` patch: `Some` = set, `None` = leave. Status is computed and never set by hand.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, optional_fields = nullable))]
#[serde(default)]
pub struct ItemPatch {
    /// New name.
    pub name: Option<String>,
    /// New one-sentence outcome.
    pub outcome: Option<String>,
    /// New owner.
    pub owner: Option<Owner>,
    /// New project label; `""` clears it.
    pub project: Option<String>,
    /// Explicit ordering of task ids within this item (any remaining tasks follow by `created_ms`).
    pub task_order: Option<Vec<TaskId>>,
}

/// `item_list` filter; every field narrows, all `None` = every item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(default)]
pub struct ItemFilter {
    /// Project label filter.
    pub project: Option<String>,
    /// Owner filter (`agent:<name>` | `user`).
    pub owner: Option<String>,
    /// Filter by computed status.
    pub status: Option<Vec<ItemStatus>>,
    /// When `Some(false)`, excludes closed (`closed_ms.is_some()`) items.
    pub include_closed: Option<bool>,
}

/// What an [`ItemChanged`] reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ItemChangeKind {
    /// A new item.
    Created,
    /// Item metadata, tasks, or computed fields changed.
    Updated,
    /// A task moved into or out of this item.
    TaskMoved,
    /// The item closed as done.
    Closed,
}

/// Bus event: an item changed — the UI's live items board and graph refetch on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct ItemChanged {
    /// The item.
    pub id: ItemId,
    /// Its project label after the change.
    pub project: Option<String>,
    /// What changed.
    pub kind: ItemChangeKind,
}

impl wire::WireEvent for ItemChanged {
    const TOPIC: &'static str = "items.changed";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_text_round_trip() {
        assert_eq!("agent:ops".parse::<Owner>(), Ok(Owner::Agent("ops".into())));
        assert_eq!("user".parse::<Owner>(), Ok(Owner::User));
        assert!("agent:".parse::<Owner>().is_err());
        assert!("bob".parse::<Owner>().is_err());
        assert_eq!(Owner::Agent("ops".into()).to_string(), "agent:ops");
        assert_eq!(Owner::User.to_string(), "user");
    }

    #[test]
    fn owner_json_is_tagged() {
        let v = serde_json::to_value(Owner::Agent("ops".into())).unwrap();
        assert_eq!(v, serde_json::json!({ "type": "agent", "name": "ops" }));
        let v = serde_json::to_value(Owner::User).unwrap();
        assert_eq!(v, serde_json::json!({ "type": "user" }));
    }

    #[test]
    fn where_is_renamed_on_the_wire() {
        let t = TaskCreate {
            state: TaskState::Todo,
            title: "t".into(),
            brief: String::new(),
            owner: Owner::User,
            reviewer: None,
            parent: None,
            project: None,
            where_: Some("build-A".into()),
            harness: None,
            external: vec![],
            done_when: None,
            attachments: vec![],
            priority: None,
            blockers: vec![],
            accent: None,
            why: None,
            item: None,
            graph: None,
            params: BTreeMap::new(),
            assign: BTreeMap::new(),
        };
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v["where"], "build-A");
        assert!(v.get("where_").is_none());
    }

    #[test]
    fn create_state_defaults_to_backlog_on_the_wire() {
        let t: TaskCreate = serde_json::from_value(
            serde_json::json!({ "title": "t", "brief": "", "owner": { "type": "user" } }),
        )
        .unwrap();
        assert_eq!(t.state, TaskState::Backlog);
        assert_eq!(serde_json::to_value(TaskState::Backlog).unwrap(), "backlog");
    }
}
