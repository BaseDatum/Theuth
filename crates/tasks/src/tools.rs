//! The task tools (67 §7, §8, §11), registered by `TasksPlugin::start` once
//! the tool registry is up: `task_create`, `task_inbox`, `task_list`, `task_get`, `task_events`,
//! `task_checkout`, `task_update`, `task_move`, `task_note`, `task_place`, `escalate`, `decide`.
//! Each is one message to the [`Tasks`] actor; the caller's identity comes from
//! the roster through [`CallerOf`].

use std::collections::BTreeMap;
use std::sync::Arc;

use agent::attach::AttachRef;
use kameo::actor::ActorRef;
use kameo::error::SendError;
use kameo::message::{Context, Message};
use kameo::reply::DelegatedReply;
use platform::time::now_ms;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{RegisterTool, Risk, Tool, ToolCx, ToolOutput, ToolRegistry};

use crate::packet::{self, Check, Item, PacketOption, Pointer, Recommendation};
use crate::place;
#[cfg(test)]
use crate::types::parse_accent;
use crate::types::{
    Disposition, DoneBecause, ItemCreate, ItemFilter, ItemId, ItemPatch, ItemStatus, Owner,
    Priority, StageTree, StageVerdict, Task, TaskCreate, TaskFilter, TaskId, TaskPatch, TaskState,
};
use crate::{
    AnswerDecision, AwaitDecision, CheckBoard, CheckoutTask, CommentTask, CompleteStageDone,
    CreateItem, CreateTask, EffectiveReviewer, Escalate, GetItem, GetTask, ListItems, ListTasks,
    MoveTask, NoteDisposition, PlaceTask, QueryTaskEvents, QueryTaskList, ReadTaskThread,
    ReassignTask, RefuseGraphReview, ReturnTask, ReviewPacket, RouteTask, SubmitVerdict,
    TaskChildren, Tasks, UpdateItem, UpdateTask, WriteBudgetOf, escalate,
};

/// Distinct non-owner identity used when a session cannot be positively
/// resolved (or when the `Tasks` actor mailbox fails). Never satisfies
/// `== "user"` / `user@*` / `Owner::User`.
pub(crate) fn unknown_caller(session: &str) -> String {
    format!("unknown:{session}")
}

/// Resolve a `CallerOf` reply, failing closed to [`unknown_caller`] on any
/// mailbox/transport error instead of defaulting to `"user"`.
fn resolve_caller_reply<E>(res: Result<String, E>, session: &str) -> String {
    res.unwrap_or_else(|_| unknown_caller(session))
}

/// Resolve a session that is not a roster agent desk/stream/subagent:
/// 1. Explicit schedule-run session (`schedule:<name>`) via router or live `schedule::Schedule`.
/// 2. Explicit Deck script session (`deck:<deck_id>`) via router or `tools::seat::deck_for_session`.
/// 3. Positive owner-chat check (`"user"`) via router or live `agent::Agents` (`agent::IsOwnerChat`).
/// 4. Anything else fails closed to `unknown:<session>`.
pub async fn resolve_non_agent_caller(
    router: Option<&dyn crate::DeskRouter>,
    session: &str,
) -> String {
    if let Some(r) = router
        && let Some(name) = r.schedule_for(session).await
    {
        return format!("schedule:{name}");
    }
    if let Ok(sid) = session.parse::<runtime::SessionId>()
        && let Ok(Some(sched)) = ActorRef::<schedule::Schedule>::lookup(schedule::SCHEDULE_ACTOR)
        && let Ok(Some(name)) = sched.ask(schedule::ScheduleFor(sid)).await
    {
        return format!("schedule:{name}");
    }
    if let Some(r) = router
        && let Some(deck_id) = r.deck_for(session).await
    {
        return format!("deck:{deck_id}");
    }
    if let Ok(sid) = session.parse::<runtime::SessionId>()
        && let Some(deck_id) = ::tools::seat::deck_for_session(sid)
    {
        return format!("deck:{deck_id}");
    }
    let owner_hint = match router {
        Some(r) => r.is_owner_chat(session).await,
        None => None,
    };
    match owner_hint {
        Some(true) => return "user".to_owned(),
        Some(false) => return unknown_caller(session),
        None => {}
    }
    if let Ok(sid) = session.parse::<runtime::SessionId>()
        && let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        && agents.ask(agent::IsOwnerChat(sid)).await.unwrap_or(false)
    {
        return "user".to_owned();
    }
    unknown_caller(session)
}

/// `ask` → `String`: the actor text of `session`'s caller — `agent:<name>`
/// when the roster knows the session, `schedule:<name>` for a schedule run
/// without `agent:`, `deck:<deck_id>` for a Deck script session, `user` only
/// on a positive owner-chat check, else `unknown:<session>` (fail closed).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CallerOf(pub String);

impl Message<CallerOf> for Tasks {
    type Reply = DelegatedReply<String>;

    async fn handle(&mut self, m: CallerOf, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let session = m.0;
        if let Some(agent) = self.ledger.agent_for(&session) {
            tx.send(format!("agent:{agent}"));
            return reply;
        }
        let router = self.ledger.router.clone();
        tokio::spawn(async move {
            let who = resolve_non_agent_caller(router.as_deref(), &session).await;
            tx.send(who);
        });
        reply
    }
}

/// The tasks plugin's system-prompt paragraph (`RegisterPrompt { plugin: "tasks" }`,
/// 69 TASKS): the board is primarily for observation; tasks are made in chat.
pub const PROMPT: &str = "## Tasks\n\
The board is for observation; work is filed from chat. Pick a graph when filing (`graph_list for: …` to see \
available execution graphs, their required `params`, and roles) and pass `graph`, `params`, and optional \
`assign` on `task_draft()` / `task_create()`; omit `graph` (or use `freeform`) only when no structured graph \
fits. When the user describes work to be done (a request \
with pieces, \"we should…\", \"have ops…\", a plan), do not create tasks straight away: call `task_draft()` with \
the proposed tasks and wait for the user's approval, which arrives as their next message (`[app task-drafts …]` \
naming a draft id and a choice). Then `task_create()` with `state: backlog` for \"add to backlog\", `state: todo` \
for \"start now\" (the owner is woken and the work placed), nothing for \"discard\", carrying the draft's \
`graph`, `params`, and `assign`. When tasks depend on \
each other (a plan), create them in dependency order and pass each one's `blockers` (the ids of the tasks it \
waits on) in the same `task_create()` call; the board's task graph shows those edges. When filing a plan of \
three or more related tasks, first create an item (a one-sentence outcome and an owner) with `item_create()` \
and file the tasks into it; tasks filed without an `item` inherit their parent's item or default to the \
project's Upkeep. Every task carries \
`done_when`, its acceptance criteria: take them from the user when stated, otherwise draft one to three \
checkable lines from the brief. A task created in `backlog` \
runs nothing until it is started. When the user asks to start, pull back, drop, approve or send back a task, \
use `task_move()` (it refuses illegal moves and lists what is allowed from the task's state); a move to `done` \
says why (`done_because`: criteria met, intent met, or follow-ups filed). On a task running an execution graph, \
finish non-verdict stages with `disposition: done`, verdict stages with `verdict: accept | send_back`, and hand \
off-graph problems back to your manager with `disposition: returned { why }` (managers re-route from `@manager` \
with `task_route()`). Reading a task and its thread without \
checking it out is `task_get()`. Listing tasks across your reporting line (with filters) is `task_list()`; \
reading full event/comment timelines for a task or project is `task_events()`. Your own work on a \
task is `task_checkout()`; finishing it is `task_update()` with a disposition; handing it to the agent whose \
capabilities fit it better is `task_reassign()`.";

/// Register the fifteen tools on `reg`.
pub async fn register(reg: &ActorRef<ToolRegistry>) {
    let _ = reg.ask(RegisterTool(Arc::new(TaskCreateTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(TaskInboxTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(TaskListTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(TaskGetTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(TaskEventsTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(TaskWaitingOnUserTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(TaskCheckoutTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(TaskUpdateTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(TaskMoveTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(TaskReassignTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(TaskRouteTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(TaskMoveHomeTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(TaskNoteTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(TaskPlaceTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(EscalateTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(DecideTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(ItemCreateTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(ItemUpdateTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(ItemListTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(ItemGetTool))).await;
    crate::graph::tools::register(reg).await;
    crate::project_tools::register(reg).await;
}

fn actor() -> anyhow::Result<ActorRef<Tasks>> {
    crate::actor().ok_or_else(|| anyhow::anyhow!("tasks is not running"))
}

/// The actor's own `Err` and a mailbox failure, as one string for the model.
fn flat<T, M>(r: Result<T, SendError<M, String>>) -> Result<T, String> {
    r.map_err(|e| match e {
        SendError::HandlerError(msg) => msg,
        other => format!("tasks actor: {other}"),
    })
}

async fn caller(a: &ActorRef<Tasks>, cx: &ToolCx) -> String {
    let session = cx.session.to_string();
    resolve_caller_reply(a.ask(CallerOf(session.clone())).await, &session)
}

/// The calling session's project label, from the agent's session list.
async fn session_project(cx: &ToolCx) -> Option<String> {
    let agents = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        .ok()
        .flatten()?;
    agents
        .ask(agent::ListSessions)
        .await
        .ok()?
        .into_iter()
        .find(|s| s.id == cx.session)
        .and_then(|s| s.project)
}

/// True when `candidate` is a strict descendant of `ancestor` in `Agents`'
/// durable session store (runs off the `Tasks` mailbox).
async fn is_descendant_session(
    ancestor: runtime::SessionId,
    candidate: runtime::SessionId,
) -> Result<bool, String> {
    if candidate == ancestor {
        return Ok(false);
    }
    let agents = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        .ok()
        .flatten()
        .ok_or_else(|| {
            "agents service is not running; cannot verify continuing session".to_owned()
        })?;
    let store = agents
        .ask(agent::DurableStore)
        .await
        .map_err(|e| format!("cannot query session lineage: {e}"))?;
    let mut cur = candidate;
    let mut visited = std::collections::HashSet::new();
    for _ in 0..32 {
        if !visited.insert(cur) {
            return Ok(false);
        }
        let Some(row) = store
            .session(cur)
            .await
            .map_err(|e| format!("cannot read session {cur}: {e}"))?
        else {
            return Ok(false);
        };
        let Some(parent) = row.parent else {
            return Ok(false);
        };
        if parent == ancestor {
            return Ok(true);
        }
        cur = parent;
    }
    Ok(false)
}

/// Validate `Disposition::Continuing { by }` and qualify bare `reminder:<rid>`
/// tokens with the caller session (`reminder:<session>/<rid>`).
/// - Any `session:<id>` token requires the caller to hold an active (unfenced
///   `Doing`) checkout on `current` and `<id>` to be a strict descendant of
///   `caller_session`.
/// - Bare `reminder:<rid>` tokens are rewritten to `reminder:<session>/<rid>`;
///   a qualified `reminder:<other>/<rid>` for another session is refused.
async fn validate_and_normalize_continuing(
    current: &Task,
    caller_session: runtime::SessionId,
    by: &str,
) -> Result<String, String> {
    let caller_str = caller_session.to_string();
    let tokens: Vec<&str> = by.split_whitespace().collect();
    if tokens.is_empty() {
        return Ok(by.to_owned());
    }
    let mut out = Vec::with_capacity(tokens.len());
    for tok in tokens {
        if let Some(rest) = tok.strip_prefix("session:") {
            let raw = rest.trim_end_matches([',', ';', ')', ']']);
            if raw.is_empty() {
                return Err("continuing `session:` requires a session id".to_owned());
            }
            let holds_checkout = current.state == TaskState::Doing
                && current
                    .checkout
                    .as_ref()
                    .is_some_and(|c| !c.orphaned && c.session == caller_str);
            if !holds_checkout {
                return Err(format!(
                    "continuing with session:{raw} requires this session to hold an active checkout on {}",
                    current.id
                ));
            }
            let target_sid = raw
                .parse::<runtime::SessionId>()
                .map_err(|_| format!("continuing session:{raw} is not a valid session id"))?;
            if !is_descendant_session(caller_session, target_sid).await? {
                return Err(format!(
                    "continuing session:{raw} is not a descendant of this session"
                ));
            }
            out.push(tok.to_owned());
        } else if let Some(rest) = tok.strip_prefix("reminder:") {
            let trimmed = rest.trim_end_matches([',', ';', ')', ']']);
            let suffix = &rest[trimmed.len()..];
            if trimmed.is_empty() {
                return Err("continuing `reminder:` requires a reminder id".to_owned());
            }
            if let Some((sess, rid)) = trimmed.split_once('/') {
                if sess != caller_str || rid.is_empty() {
                    return Err(format!(
                        "continuing reminder:{trimmed} must belong to this session ({caller_str})"
                    ));
                }
                out.push(tok.to_owned());
            } else {
                out.push(format!("reminder:{caller_str}/{trimmed}{suffix}"));
            }
        } else {
            out.push(tok.to_owned());
        }
    }
    Ok(out.join(" "))
}

fn out<T: Serialize>(r: Result<T, String>) -> anyhow::Result<ToolOutput> {
    Ok(match r {
        Ok(v) => ToolOutput::ok(serde_json::to_string_pretty(&v)?),
        Err(e) => ToolOutput::err(e),
    })
}

fn parse_owner(s: Option<&str>) -> anyhow::Result<Option<Owner>> {
    s.map(|s| s.parse::<Owner>().map_err(anyhow::Error::msg))
        .transpose()
}

fn parse_assign(raw: &BTreeMap<String, String>) -> Result<BTreeMap<String, Owner>, String> {
    let mut out = BTreeMap::new();
    for (role, who) in raw {
        let owner =
            Owner::parse_flexible(who).map_err(|e| format!("assign for role '{role}': {e}"))?;
        out.insert(role.clone(), owner);
    }
    Ok(out)
}

/// `task_create`'s `state`: `backlog` unless the caller passed `todo`; anything else is refused.
fn create_state(s: Option<TaskState>) -> Result<TaskState, String> {
    match s.unwrap_or(TaskState::Backlog) {
        s @ (TaskState::Backlog | TaskState::Todo) => Ok(s),
        s => Err(format!("state is backlog or todo, not {}", s.as_str())),
    }
}

/// What read tools show of `t`'s place in the hierarchy and its accent, as one line:
/// `parent <id> "<title>" · children 1 of 3 done · accent lapis`; empty when none applies.
async fn hierarchy_of(a: &ActorRef<Tasks>, t: &Task) -> String {
    let parent = match &t.parent {
        Some(p) => Some((
            p.clone(),
            flat(a.ask(GetTask(p.clone())).await).ok().map(|p| p.title),
        )),
        None => None,
    };
    let children = flat(a.ask(TaskChildren(t.id.clone())).await).unwrap_or_default();
    hierarchy_text(parent, &children, t.accent.as_deref())
}

/// [`hierarchy_of`] without the lookups. Cancelled children do not count; `done` of the rest.
fn hierarchy_text(
    parent: Option<(TaskId, Option<String>)>,
    children: &[Task],
    accent: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    if let Some((id, title)) = parent {
        parts.push(match title {
            Some(t) => format!("parent {id} \"{t}\""),
            None => format!("parent {id} (not found)"),
        });
    }
    let live: Vec<_> = children
        .iter()
        .filter(|c| c.state != TaskState::Cancelled)
        .collect();
    if !live.is_empty() {
        let done = live.iter().filter(|c| c.state == TaskState::Done).count();
        parts.push(format!("children {done} of {} done", live.len()));
    }
    if let Some(a) = accent {
        parts.push(format!("accent {a}"));
    }
    parts.join(" · ")
}

/// Arguments for [`TaskCreateTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCreateArgs {
    /// One line, imperative: what done looks like.
    pub title: String,
    /// Markdown brief: context, constraints, acceptance. The whole of what the owner gets.
    pub brief: String,
    /// `backlog` (default: on the board, not dispatched — nobody is woken) or `todo` (the owner is
    /// woken and the work is placed). Pass `todo` only when the user asked to start it now.
    #[serde(default)]
    pub state: Option<TaskState>,
    /// `agent:<name>` or `user`. Default: the calling agent.
    #[serde(default)]
    pub owner: Option<String>,
    /// `agent:<name>` or `user`; default: the owner's `reports_to`.
    #[serde(default)]
    pub reviewer: Option<String>,
    /// Parent task id: the untyped hierarchy — any task may be a parent and a child, at any depth
    /// (levels live in titles, e.g. "E3 …"). Set it to your current task when delegating, or to
    /// the task this one is a part of. Change or clear it later with `task_update`.
    #[serde(default)]
    pub parent: Option<String>,
    /// Project the task belongs to (a name from `project_list`); default: the calling session's.
    #[serde(default)]
    pub project: Option<String>,
    /// Engine name the work must run on (from `mesh_peers`); leave unset to let theuth place it.
    #[serde(default, rename = "where")]
    pub where_: Option<String>,
    /// `native` | `omp` | `opencode` | `claude`; leave unset to let theuth choose.
    #[serde(default)]
    pub harness: Option<String>,
    /// Linked external tickets (URLs).
    #[serde(default)]
    pub external: Vec<String>,
    /// Acceptance criteria: the checkable conditions under which this task is done. Required in
    /// spirit — when the user did not state them, draft them from the brief (one to three
    /// checkable lines); the reviewer judges `done` against them first.
    #[serde(default)]
    pub done_when: Option<String>,
    /// Things the task is about, as references the owner reads with the per-kind tools (design 66):
    /// `{kind: note|knowledge|artifact|session|meeting|notebook|source|whiteboard|file, id, title}`. Carry over the `[attached …]` lines of the
    /// user's message when the task is drafted from it.
    #[serde(default)]
    pub attachments: Vec<AttachRef>,
    /// `urgent` | `high` | `medium` | `low` (default medium). Root `theuth` may set priority on any
    /// row, a manager on its reporting line, and an engineer on its own rows only (never above an owner
    /// or manager setting); an owner-set priority cannot be changed by a desk.
    #[serde(default)]
    pub priority: Option<Priority>,
    /// What this task waits on: ids of tasks that must finish first (the edges of a plan's
    /// dependency graph), `decision:<id>` or `person:<name>`. Set them here when you create the
    /// dependent task; an unknown task id or a cycle is refused. With `state: todo` and a blocker
    /// still open the task starts `blocked`; its owner is woken when the last one closes.
    #[serde(default)]
    pub blockers: Vec<String>,
    /// Accent colour shown on the task's card: one of ochre, carnelian, malachite, faience, lapis,
    /// nile, umber, slate, sand, plum (or none). Display only; a child without one shows its
    /// parent's faded.
    #[serde(default)]
    pub accent: Option<String>,
    /// Optional short reason for setting `priority` (recorded in the task thread).
    #[serde(default)]
    pub why: Option<String>,
    /// Item id (or `"Upkeep"` to auto-create/use the project's built-in Upkeep item; `""` / `"none"`
    /// explicitly detaches even when `parent` belongs to an item). Omitted: inherits `parent`'s item
    /// if `parent` has one, else defaults to the project's built-in Upkeep item (auto-created when
    /// missing; tasks with no project stay unfiled).
    #[serde(default)]
    pub item: Option<String>,
    /// Execution graph name (from `graph_list for: …`; e.g. `"software-feature"`, `"software-fix"`,
    /// `"research"`, `"simple"`, `"content"`, `"errand"`, `"release"`). Pinned to `<name>@<version>`
    /// at creation; omit or pass `"freeform"` for today's freeform routing.
    #[serde(default)]
    pub graph: Option<String>,
    /// Filled parameters for the execution graph (validated against the graph's `params` before
    /// anything is written; defaults are applied automatically).
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// Explicit role assignments (`role` -> `agent:<name>` | `user` | bare agent name), validated
    /// against the graph's roles and your reporting line before anything is written.
    #[serde(default)]
    pub assign: BTreeMap<String, String>,
}

/// `task_create`: a new task record; owner and reviewer default per the line.
pub struct TaskCreateTool;

#[async_trait::async_trait]
impl Tool for TaskCreateTool {
    const NAME: &'static str = "task_create";
    const RISK: Risk = Risk::Mutating;
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskCreateArgs;

    fn description(&self) -> String {
        "Create a task: a first-class record on the board with one owner (an agent or the user), a state \
         (`backlog` by default — not dispatched; `todo` when the user wants it started now: the owner is woken \
         with reason `assigned`), a project (a name from `project_list`; defaults to your session's), \
         an optional reviewer, blockers (ids of the tasks this one waits on — set them at create time), a \
         parent for delegation, an optional execution `graph` (pick a graph when filing; call `graph_list for: …` \
         to see available graphs, their required `params`, and roles) with `params` and explicit role `assign`, \
         and a placement (`where` engine, `harness`). Missing required params, unknown/broken graphs, or invalid \
         role assignments are refused before anything is written. Use it to delegate work to another \
         agent (set `parent` to your current task so the tree shows it), to hand something to the user, or to \
         put your own future work on the board. Planning a project: create the tasks in dependency order and \
         give each its `blockers` (the ids returned for the tasks it depends on) — the board's task graph draws \
         those edges. When the user describes work in chat, prefer `task_draft` first and create only after \
         approval. External tickets (Jira, GitHub) are links on the task, never the source of truth. Returns \
         the task id and its line."
            .into()
    }

    async fn call(&self, a: TaskCreateArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let owner = match parse_owner(a.owner.as_deref())? {
            Some(o) => o,
            None => match me.parse() {
                Ok(o) => o,
                Err(_) => {
                    return Ok(ToolOutput::err(format!(
                        "caller `{me}` is not a task owner; pass `owner` explicitly (`agent:<name>` or `user`)"
                    )));
                }
            },
        };
        let project = match a.project {
            Some(p) if p.trim().is_empty() || p.trim().eq_ignore_ascii_case("none") => None,
            Some(p) => Some(p),
            None => session_project(&cx).await,
        };
        let state = match create_state(a.state) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let assign = match parse_assign(&a.assign) {
            Ok(m) => m,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let input = TaskCreate {
            state,
            title: a.title,
            brief: a.brief,
            owner,
            reviewer: parse_owner(a.reviewer.as_deref())?,
            parent: a
                .parent
                .filter(|p| !p.trim().is_empty() && !p.trim().eq_ignore_ascii_case("none"))
                .map(|p| TaskId(p.trim().to_owned())),
            project,
            where_: a.where_,
            harness: a.harness,
            external: a.external,
            done_when: a.done_when,
            attachments: a.attachments,
            priority: a.priority,
            blockers: a.blockers,
            accent: a.accent,
            why: a.why,
            item: a.item,
            graph: a.graph,
            params: a.params,
            assign,
        };
        let r = flat(
            actor
                .ask(CreateTask {
                    input,
                    created_by: me,
                    session: Some(cx.session.to_string()),
                })
                .await,
        );
        Ok(match r {
            Ok(t) => {
                let graph_suffix = match (&t.graph, &t.stage) {
                    (Some(g), Some(s)) => format!(", graph {g} (stage {s})"),
                    (Some(g), None) => format!(", graph {g}"),
                    _ => String::new(),
                };
                let id_label = match &t.key {
                    Some(k) => format!("{k} ({})", t.id),
                    None => t.id.0.clone(),
                };
                ToolOutput::ok(format!(
                    "created task {} — owner {}, reviewer {}, project {}, state {}{}{}",
                    id_label,
                    t.owner,
                    t.reviewer
                        .as_ref()
                        .map_or("none".to_owned(), ToString::to_string),
                    t.project.as_deref().unwrap_or("none"),
                    t.state.as_str(),
                    graph_suffix,
                    match hierarchy_of(&actor, &t).await {
                        h if h.is_empty() => String::new(),
                        h => format!(", {h}"),
                    }
                ))
            }
            Err(e) => ToolOutput::err(e),
        })
    }
}

/// Arguments for [`TaskInboxTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskInboxArgs {
    /// States to show; default `todo`, `doing`, `blocked`.
    #[serde(default)]
    pub state: Option<Vec<TaskState>>,
    /// Only tasks in this project (a name from `project_list`); default: every project.
    #[serde(default)]
    pub project: Option<String>,
}

/// `task_inbox`: the calling agent's own open tasks.
pub struct TaskInboxTool;

#[async_trait::async_trait]
impl Tool for TaskInboxTool {
    const NAME: &'static str = "task_inbox";
    const RISK: Risk = Risk::ReadOnly;
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskInboxArgs;

    fn description(&self) -> String {
        "Your inbox: the tasks you own in `todo`, `doing` or `blocked` (or the states you pass), grouped by \
         project (tasks without one last), oldest first within a group, one line each — id, state, title, \
         placement, blockers, the hierarchy (parent id and title, children n of m done) and accent, when it \
         last moved. Pass `project` to see one project only. It shows only \
         your own tasks: do not go looking for other agents' work. Read it at the start of a wake, then \
         `task_checkout` the one the wake named."
            .into()
    }

    async fn call(&self, a: TaskInboxArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let filter = TaskFilter {
            owner: Some(me.clone()),
            state: Some(
                a.state
                    .unwrap_or_else(|| vec![TaskState::Todo, TaskState::Doing, TaskState::Blocked]),
            ),
            engine: None,
            project: a.project,
            item: None,
            // 182 D3: a desk sees the tasks homed on its own engine.
            here: true,
        };
        let tasks = match flat(actor.ask(ListTasks(filter)).await) {
            Ok(t) => t,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let now = now_ms();
        let mut text = String::new();
        let mut group: Option<Option<String>> = None;
        for t in tasks
            .iter()
            .filter(|t| t.next_wake_after_ms.is_none_or(|w| w <= now))
        {
            if group.as_ref() != Some(&t.project) {
                group = Some(t.project.clone());
                text.push_str(&format!(
                    "## {}\n",
                    t.project.as_deref().unwrap_or("(no project)")
                ));
            }
            let place = match (&t.where_, &t.harness) {
                (None, None) => "unplaced".to_owned(),
                (w, h) => format!(
                    "{}/{}",
                    w.as_deref().unwrap_or("?"),
                    h.as_deref().unwrap_or("?")
                ),
            };
            let hierarchy = hierarchy_of(&actor, t).await;
            let id_label = match &t.key {
                Some(k) => format!("{k} ({})", t.id),
                None => t.id.0.clone(),
            };
            text.push_str(&format!(
                "- {} [{}] {} — {}{}{}{} — moved {}\n",
                id_label,
                t.state.as_str(),
                t.title,
                place,
                if t.blockers.is_empty() {
                    String::new()
                } else {
                    format!(" — blocked on {}", t.blockers.join(", "))
                },
                if hierarchy.is_empty() {
                    String::new()
                } else {
                    format!(" — {hierarchy}")
                },
                if t.attachments.is_empty() {
                    String::new()
                } else {
                    format!(
                        " — attached: {}",
                        t.attachments
                            .iter()
                            .map(crate::ledger::attachment_label)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                },
                chrono::DateTime::from_timestamp_millis(t.updated_ms as i64)
                    .map(|d| d
                        .with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M")
                        .to_string())
                    .unwrap_or_default()
            ));
        }
        if text.is_empty() {
            text.push_str("inbox empty");
        }
        // 99 D6: a capped caller sees where it stands; uncapped callers and 0 see nothing.
        if let Ok(Some(b)) = actor
            .ask(WriteBudgetOf {
                actor: me,
                session: cx.session.to_string(),
            })
            .await
            && b.used > 0
        {
            let when = if b.window_secs == 0 {
                "for this session's lifetime".to_owned()
            } else {
                format!("in the last {}", crate::ledger::window_text(b.window_secs))
            };
            text.push_str(&format!(
                "\n_cross-task writes: {}/{} {when}_",
                b.used, b.cap
            ));
        }
        Ok(ToolOutput::ok(text))
    }
}

/// Arguments for [`TaskWaitingOnUserTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskWaitingOnUserArgs {
    /// Only tasks in this project (a name from `project_list`); default: every project.
    #[serde(default)]
    pub project: Option<String>,
}

/// `task_waiting_on_user` (132 D5): what of the caller's line already waits on the user.
pub struct TaskWaitingOnUserTool;

/// `3d` | `5h` | `12m` | `40s` since `then_ms`.
fn age(now_ms: u64, then_ms: u64) -> String {
    platform::fmt::age(now_ms.saturating_sub(then_ms) / 1000)
}

#[async_trait::async_trait]
impl Tool for TaskWaitingOnUserTool {
    const NAME: &'static str = "task_waiting_on_user";
    const RISK: Risk = Risk::ReadOnly;
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskWaitingOnUserArgs;

    fn description(&self) -> String {
        "The decisions and reviews of your reporting line that already wait on the user, oldest first — one \
         line each: kind, key, task title, how long it has waited, the question or outcome. Call it before \
         `escalate`: a task already waiting on the user does not get a second escalation from you (the tool \
         refuses with `ALREADY_WAITING`). Stuck is the bar for a new one; a follow-up earns its own escalation \
         only with a new option, a fact that changes the decision, or a deadline — otherwise add what you \
         learned with `task_note` on the waiting one and go on with work the answer does not gate."
            .into()
    }

    async fn call(&self, a: TaskWaitingOnUserArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let rows = match flat(actor.ask(crate::WaitingOnUser(me)).await) {
            Ok(r) => r,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let now = now_ms();
        let mut lines = Vec::new();
        for w in rows {
            if let Some(p) = &a.project
                && !flat(actor.ask(GetTask(w.task.clone())).await)
                    .is_ok_and(|t| t.project.as_deref() == Some(p))
            {
                continue;
            }
            lines.push(format!(
                "{} {} · {} · waiting {} · {}",
                w.kind.as_str(),
                w.key,
                w.title,
                age(now, w.since_ms),
                w.head
            ));
        }
        Ok(ToolOutput::ok(if lines.is_empty() {
            "nothing of yours is waiting on the user".to_owned()
        } else {
            lines.join("\n")
        }))
    }
}

/// Render a task record (JSON, hierarchy, attachments, thread) for `task_get` and `task_checkout`.
async fn render_task(
    actor: &ActorRef<Tasks>,
    t: &Task,
    root: &std::path::Path,
    since_ms: Option<u64>,
) -> anyhow::Result<String> {
    let mut text = serde_json::to_string_pretty(t)?;
    let hierarchy = hierarchy_of(actor, t).await;
    if !hierarchy.is_empty() {
        text.push_str(&format!("\n\n--- hierarchy ---\n{hierarchy}"));
    }
    if !t.attachments.is_empty() {
        text.push_str("\n\n--- attachments ---\n");
        for r in &t.attachments {
            text.push_str(&agent::attach::marker(r));
            text.push('\n');
            if r.kind == agent::attach::Kind::File && r.id.starts_with("attachments/") {
                text.push_str(&format!("  path: {}\n", root.join(&r.id).display()));
            }
        }
    }
    if let Ok(Some(md)) = flat(
        actor
            .ask(ReadTaskThread {
                id: t.id.clone(),
                since_ms,
            })
            .await,
    ) {
        text.push_str("\n\n--- thread ---\n");
        text.push_str(&md);
    }
    Ok(text)
}

/// Arguments for [`TaskGetTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskGetArgs {
    /// Task id.
    pub id: TaskId,
    /// Optional timestamp (ms since epoch): include only thread entries at or after this time.
    #[serde(default)]
    pub since_ms: Option<u64>,
}

/// `task_get`: read a task record and its thread without changing state.
pub struct TaskGetTool;

#[async_trait::async_trait]
impl Tool for TaskGetTool {
    const NAME: &'static str = "task_get";
    const RISK: Risk = Risk::ReadOnly;
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskGetArgs;

    fn description(&self) -> String {
        "Read a task and its thread without checking it out or changing state (read-only). Returns the same \
         full record as `task_checkout`: task JSON (brief, blockers, blocks, placement, checkout), hierarchy \
         (parent, children, accent), attachments, and `--- thread ---`. Pass optional `since_ms` (ms since \
         epoch) to include only thread entries at or after that time."
            .into()
    }

    async fn call(&self, a: TaskGetArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let t = match flat(actor.ask(GetTask(a.id)).await) {
            Ok(t) => t,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        Ok(ToolOutput::ok(
            render_task(&actor, &t, &cx.resources.root, a.since_ms).await?,
        ))
    }
}

/// Default and maximum row limits for `task_list`.
const TASK_LIST_DEFAULT_LIMIT: u32 = 200;
const TASK_LIST_MAX_LIMIT: u32 = 1000;
/// Default and maximum row limits for `task_events`.
const TASK_EVENTS_DEFAULT_LIMIT: u32 = 500;
const TASK_EVENTS_MAX_LIMIT: u32 = 2000;

/// Default columns returned per task row by `task_list`.
const TASK_LIST_DEFAULT_FIELDS: &[&str] = &[
    "id",
    "key",
    "title",
    "brief",
    "state",
    "owner",
    "reviewer",
    "project",
    "parent",
    "item",
    "blockers",
    "priority",
    "created_ms",
    "updated_ms",
    "done_when",
    "cost",
    "cost_flag",
];

/// Optional extra columns accepted by `task_list(fields=...)`.
const TASK_LIST_EXTRA_FIELDS: &[&str] = &["where", "harness", "accent", "created_by"];

/// Single task state or list of task states for `task_list(state=...)`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum StateFilterArg {
    /// One task state (`"todo"`, `"doing"`, `"blocked"`, …).
    One(TaskState),
    /// Multiple task states (`["todo", "doing", "blocked"]`).
    Many(Vec<TaskState>),
}

impl StateFilterArg {
    fn into_vec(self) -> Vec<TaskState> {
        match self {
            Self::One(s) => vec![s],
            Self::Many(v) => v,
        }
    }
}

/// Single string or list of strings (used by `task_events(kinds=...)`).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum StringOrList {
    /// One string.
    One(String),
    /// Multiple strings.
    Many(Vec<String>),
}

impl StringOrList {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::One(s) => vec![s],
            Self::Many(v) => v,
        }
    }
}

/// Parse `agent:<name>`, `user`, `system`, or a bare agent name.
fn parse_flexible_owner(s: Option<&str>) -> Result<Option<Owner>, String> {
    match s.map(str::trim).filter(|s| !s.is_empty()) {
        Some(trimmed) => Owner::parse_flexible(trimmed).map(Some),
        None => Ok(None),
    }
}

fn task_list_field_value(t: &Task, field: &str) -> Result<serde_json::Value, String> {
    let v = match field {
        "id" => serde_json::Value::String(t.id.0.clone()),
        "key" => match &t.key {
            Some(k) => serde_json::Value::String(k.clone()),
            None => serde_json::Value::Null,
        },
        "title" => serde_json::Value::String(t.title.clone()),
        "brief" => serde_json::Value::String(t.brief.clone()),
        "state" => serde_json::Value::String(t.state.as_str().to_owned()),
        "owner" => serde_json::Value::String(t.owner.to_string()),
        "reviewer" => match &t.reviewer {
            Some(r) => serde_json::Value::String(r.to_string()),
            None => serde_json::Value::Null,
        },
        "project" => match &t.project {
            Some(p) => serde_json::Value::String(p.clone()),
            None => serde_json::Value::Null,
        },
        "parent" => match &t.parent {
            Some(p) => serde_json::Value::String(p.0.clone()),
            None => serde_json::Value::Null,
        },
        "item" => match &t.item {
            Some(i) => serde_json::Value::String(i.0.clone()),
            None => serde_json::Value::Null,
        },
        "blockers" => serde_json::Value::Array(
            t.blockers
                .iter()
                .cloned()
                .map(serde_json::Value::String)
                .collect(),
        ),
        "priority" => serde_json::Value::String(t.priority.as_str().to_owned()),
        "created_ms" => serde_json::Value::from(t.created_ms),
        "updated_ms" => serde_json::Value::from(t.updated_ms),
        "done_when" => match &t.done_when {
            Some(d) => serde_json::Value::String(d.clone()),
            None => serde_json::Value::Null,
        },
        "where" => match &t.where_ {
            Some(w) => serde_json::Value::String(w.clone()),
            None => serde_json::Value::Null,
        },
        "harness" => match &t.harness {
            Some(h) => serde_json::Value::String(h.clone()),
            None => serde_json::Value::Null,
        },
        "accent" => match &t.accent {
            Some(a) => serde_json::Value::String(a.clone()),
            None => serde_json::Value::Null,
        },
        "created_by" => serde_json::Value::String(t.created_by.clone()),
        "cost" => serde_json::to_value(&t.cost).unwrap_or(serde_json::Value::Null),
        "cost_flag" => serde_json::to_value(&t.cost_flag).unwrap_or(serde_json::Value::Null),
        other => {
            let valid: Vec<&str> = TASK_LIST_DEFAULT_FIELDS
                .iter()
                .chain(TASK_LIST_EXTRA_FIELDS.iter())
                .copied()
                .collect();
            return Err(format!(
                "unknown field `{other}`; valid fields: {}",
                valid.join(", ")
            ));
        }
    };
    Ok(v)
}

fn resolve_task_list_fields(fields: Option<Vec<String>>) -> Result<Vec<String>, String> {
    let Some(requested) = fields else {
        return Ok(TASK_LIST_DEFAULT_FIELDS
            .iter()
            .map(|s| (*s).to_owned())
            .collect());
    };
    let mut out = vec!["id".to_owned()];
    for f in requested {
        let f = f.trim().to_owned();
        if f.is_empty() {
            continue;
        }
        if !TASK_LIST_DEFAULT_FIELDS.contains(&f.as_str())
            && !TASK_LIST_EXTRA_FIELDS.contains(&f.as_str())
        {
            let valid: Vec<&str> = TASK_LIST_DEFAULT_FIELDS
                .iter()
                .chain(TASK_LIST_EXTRA_FIELDS.iter())
                .copied()
                .collect();
            return Err(format!(
                "unknown field `{f}`; valid fields: {}",
                valid.join(", ")
            ));
        }
        if !out.contains(&f) {
            out.push(f);
        }
    }
    Ok(out)
}

/// Arguments for [`TaskListTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskListArgs {
    /// Only tasks in this project (exact match).
    #[serde(default)]
    pub project: Option<String>,
    /// Filter by one state (`"doing"`) or a list of states (`["todo", "doing", "blocked"]`).
    #[serde(default)]
    pub state: Option<StateFilterArg>,
    /// Filter by owner (`agent:<name>`, `user`, or bare agent name).
    #[serde(default)]
    pub owner: Option<String>,
    /// Filter by parent task id (full id; returns direct children of that task).
    #[serde(default)]
    pub parent: Option<String>,
    /// Filter by item id (full item id).
    #[serde(default)]
    pub item: Option<String>,
    /// Filter by reviewer (`agent:<name>`, `user`, or bare agent name).
    #[serde(default)]
    pub reviewer: Option<String>,
    /// Maximum rows to return (default 200, max 1000). Ordered by `updated_ms` descending.
    #[serde(default)]
    pub limit: Option<u32>,
    /// Optional subset of columns to include per row (`id` is always included).
    #[serde(default)]
    pub fields: Option<Vec<String>>,
}

/// `task_list`: structured, read-only query over tasks visible on the caller's reporting line.
pub struct TaskListTool;

#[async_trait::async_trait]
impl Tool for TaskListTool {
    const NAME: &'static str = "task_list";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskListArgs;

    fn description(&self) -> String {
        "List tasks across your reporting line (read-only) with structured JSON output and compact text. \
         The user and `agent:theuth` see all tasks; other agents see tasks owned by or reviewed by \
         themselves or any agent reporting (transitively) to them. Filter by `project`, `state` (string \
         or list of strings), `owner` / `reviewer` (`agent:<name>`, `user`, or bare agent name), or \
         `parent` (full task id). Ordered by `updated_ms` descending; default limit 200 (max 1000), \
         reporting `truncated` and `total`. Each row includes full `id`, `title`, `brief`, `state`, \
         `owner`, `reviewer`, `project`, `parent`, `blockers` (full ids), `priority`, `created_ms`, \
         `updated_ms`, `done_when`, `cost`, and `cost_flag`; pass `fields` to restrict columns (`id` is always kept)."
            .into()
    }

    async fn call(&self, a: TaskListArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let owner = match parse_flexible_owner(a.owner.as_deref()) {
            Ok(o) => o,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let reviewer = match parse_flexible_owner(a.reviewer.as_deref()) {
            Ok(r) => r,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let fields = match resolve_task_list_fields(a.fields) {
            Ok(f) => f,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let project = a
            .project
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty());
        let parent = a
            .parent
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty())
            .map(TaskId);
        let item = a
            .item
            .map(|i| i.trim().to_owned())
            .filter(|i| !i.is_empty())
            .map(ItemId);
        let limit = a
            .limit
            .unwrap_or(TASK_LIST_DEFAULT_LIMIT)
            .clamp(1, TASK_LIST_MAX_LIMIT) as usize;
        let query = crate::ledger::TaskListQuery {
            project,
            state: a.state.map(StateFilterArg::into_vec),
            owner,
            reviewer,
            parent,
            item,
            limit,
        };
        let page = match flat(actor.ask(QueryTaskList { query, actor: me }).await) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let mut rows = Vec::with_capacity(page.tasks.len());
        let mut lines = Vec::with_capacity(page.tasks.len() + 1);
        if page.truncated {
            lines.push(format!(
                "[truncated: showing {} of {} tasks; raise limit or narrow filters]",
                page.tasks.len(),
                page.total
            ));
        }
        for t in &page.tasks {
            let mut map = serde_json::Map::with_capacity(fields.len());
            for col in &fields {
                let val = match task_list_field_value(t, col) {
                    Ok(v) => v,
                    Err(e) => return Ok(ToolOutput::err(e)),
                };
                map.insert(col.clone(), val);
            }
            rows.push(serde_json::Value::Object(map));
            let id_label = match &t.key {
                Some(k) => format!("{k} ({})", t.id),
                None => t.id.0.clone(),
            };
            let mut line = format!(
                "- {} [{}] {} · owner {}",
                id_label,
                t.state.as_str(),
                t.title,
                t.owner
            );
            if let Some(p) = &t.project {
                line.push_str(&format!(" · project {p}"));
            }
            if !t.blockers.is_empty() {
                line.push_str(&format!(" · blocked on {}", t.blockers.join(", ")));
            }
            lines.push(line);
        }
        let text = if page.tasks.is_empty() {
            "no matching tasks".to_owned()
        } else {
            lines.join("\n")
        };
        let structured = serde_json::json!({
            "tasks": rows,
            "count": page.tasks.len(),
            "total": page.total,
            "truncated": page.truncated,
        });
        Ok(ToolOutput {
            structured: Some(structured),
            ..ToolOutput::ok(text)
        })
    }
}

/// Arguments for [`TaskEventsTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskEventsArgs {
    /// Full task id (mutually exclusive with `project`).
    #[serde(default)]
    pub task: Option<String>,
    /// Project label (mutually exclusive with `task`).
    #[serde(default)]
    pub project: Option<String>,
    /// Optional lower bound timestamp (ms since epoch, inclusive).
    #[serde(default)]
    pub since_ms: Option<u64>,
    /// Filter by event kind(s) (`comment`, `note`, `state`, `owner`, `wake`, `checkout`, …).
    #[serde(default)]
    pub kinds: Option<StringOrList>,
    /// Maximum rows to return (default 500, max 2000). Ordered by `hlc` ascending.
    #[serde(default)]
    pub limit: Option<u32>,
}

/// `task_events`: structured, read-only event and full-comment timeline for a task or project.
pub struct TaskEventsTool;

#[async_trait::async_trait]
impl Tool for TaskEventsTool {
    const NAME: &'static str = "task_events";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskEventsArgs;

    fn description(&self) -> String {
        "Read the structured event timeline for one task or an entire project (read-only; pass exactly \
         one of `task` or `project`). Enforces the caller's reporting-line visibility. Rows carry full \
         `task_id`, `at_ms`, `actor`, `kind` (`comment` | `note` | `state` | `owner` | `wake` | \
         `checkout` | …), `text` (full comment/note text from `task_thread_entries` when present, else \
         the event diff), and `truncated` (`true` when only a legacy 80-char snippet exists). Filter \
         with optional `since_ms` (inclusive) and `kinds`; ordered by `hlc` ascending, default limit 500."
            .into()
    }

    async fn call(&self, a: TaskEventsArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let task = a
            .task
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .map(TaskId);
        let project = a
            .project
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty());
        match (&task, &project) {
            (Some(_), Some(_)) => {
                return Ok(ToolOutput::err(
                    "pass exactly one of `task` or `project`, not both",
                ));
            }
            (None, None) => {
                return Ok(ToolOutput::err("pass exactly one of `task` or `project`"));
            }
            _ => {}
        }
        let kinds = a.kinds.map(|k| {
            k.into_vec()
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        });
        let limit = a
            .limit
            .unwrap_or(TASK_EVENTS_DEFAULT_LIMIT)
            .clamp(1, TASK_EVENTS_MAX_LIMIT) as usize;
        let query = crate::ledger::TaskEventsQuery {
            task,
            project,
            since_ms: a.since_ms,
            kinds,
            limit,
        };
        let page = match flat(actor.ask(QueryTaskEvents { query, actor: me }).await) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let mut lines = Vec::with_capacity(page.events.len() + 1);
        if page.truncated {
            lines.push(format!(
                "[truncated: showing {} of {} events; pass since_ms or raise limit]",
                page.events.len(),
                page.total
            ));
        }
        for ev in &page.events {
            let ts = chrono::DateTime::from_timestamp_millis(ev.at_ms as i64)
                .map(|d| {
                    d.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M:%S")
                        .to_string()
                })
                .unwrap_or_else(|| ev.at_ms.to_string());
            let suffix = if ev.truncated { " [truncated]" } else { "" };
            lines.push(format!(
                "- {ts} {} [{}] {}: {}{suffix}",
                ev.task_id, ev.kind, ev.actor, ev.text
            ));
        }
        let text = if page.events.is_empty() {
            "no matching events".to_owned()
        } else {
            lines.join("\n")
        };
        let structured = serde_json::json!({
            "events": page.events,
            "count": page.events.len(),
            "total": page.total,
            "truncated": page.truncated,
        });
        Ok(ToolOutput {
            structured: Some(structured),
            ..ToolOutput::ok(text)
        })
    }
}

/// Arguments for [`TaskCheckoutTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCheckoutArgs {
    /// Task id.
    pub id: TaskId,
}

/// `task_checkout`: take a task into `doing` under the calling session.
pub struct TaskCheckoutTool;

#[async_trait::async_trait]
impl Tool for TaskCheckoutTool {
    const NAME: &'static str = "task_checkout";
    const RISK: Risk = Risk::Mutating;
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskCheckoutArgs;

    fn description(&self) -> String {
        "Check a task out: moves it `todo`/`blocked` → `doing` with this session as its checkout (session, \
         engine, epoch), so no other session can move it until you dispose of it. Idempotent when this same \
         session already holds the checkout on this engine (returns the current record and thread without \
         bumping epoch or changing state); refused if another live session holds it or you are not the owner. \
         For a read-only view without checking out, use `task_get`. Returns the full record: brief, \
         attachments as `[attached <kind> <id> \"<title>\"]` lines (read them with the tool for their kind), \
         thread (comments, answers, the last progress note), placement (`where`, `harness`) — open the work \
         session exactly as the placement says."
            .into()
    }

    async fn call(&self, a: TaskCheckoutArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let t = match flat(
            actor
                .ask(CheckoutTask {
                    id: a.id,
                    session: cx.session.to_string(),
                    actor: me,
                })
                .await,
        ) {
            Ok(t) => t,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        Ok(ToolOutput::ok(
            render_task(&actor, &t, &cx.resources.root, None).await?,
        ))
    }
}

/// Arguments for [`TaskUpdateTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskUpdateArgs {
    /// Task id.
    pub id: TaskId,
    /// Project label or short project key (from `project_list`, e.g. `"Theuth"` or `"T"`); `""` or
    /// `"none"` unfiles the task. Moving projects mints the next key in the target project's
    /// sequence, keeps the old key resolvable as an alias, logs `project_moved` in the thread, and
    /// detaches an existing item that belongs to a different project.
    #[serde(default)]
    pub project: Option<String>,
    /// How you leave a task you worked on: `done` (reviewers only), `review {reviewer}`, `blocked {on}`, `delegated {to}` (a child task exists; the task waits on it), `continuing {by}` (a schedule, reminder or live descendant `session:<id>` will wake it; when naming `session:<id>`, you must hold the task's checkout and `<id>` must be a descendant of your session — the child's next yielded turn ending with a non-empty reply is treated as its final report). State changes other than `cancelled` and send-back go through this.
    #[serde(default)]
    pub disposition: Option<Disposition>,
    /// `cancelled`, or `doing` to send a reviewed task back to its owner. Other states: use `disposition`.
    #[serde(default)]
    pub state: Option<TaskState>,
    /// New owner (`agent:<name>` | `user`); the new owner is woken.
    #[serde(default)]
    pub owner: Option<String>,
    /// New reviewer (`agent:<name>` | `user`).
    #[serde(default)]
    pub reviewer: Option<String>,
    /// Blockers, replaced whole: task ids, `decision:<id>`, `person:<name>`. To add one pass the
    /// current list plus it; to remove one pass the list without it; `[]` clears them. A task id
    /// that would close a blocker cycle (or the task itself) is refused.
    #[serde(default)]
    pub blockers: Option<Vec<String>>,
    /// Parent task id (the untyped hierarchy: any task may be a parent and a child, at any depth;
    /// levels live in titles, e.g. "E3 …"). `""` or `"none"` clears it; omitted leaves it. A parent
    /// that would make the task its own ancestor is refused.
    #[serde(default)]
    pub parent: Option<String>,
    /// Accent colour: one of ochre, carnelian, malachite, faience, lapis, nile, umber, slate, sand,
    /// plum; `"none"` clears it; omitted leaves it.
    #[serde(default)]
    pub accent: Option<String>,
    /// New title.
    #[serde(default)]
    pub title: Option<String>,
    /// New brief.
    #[serde(default)]
    pub brief: Option<String>,
    /// External ticket URLs, replaced whole.
    #[serde(default)]
    pub external: Option<Vec<String>>,
    /// Acceptance criteria (replaces `done_when`).
    #[serde(default)]
    pub done_when: Option<String>,
    /// Attached references, replaced whole (pass the current list plus or minus the change).
    #[serde(default)]
    pub attachments: Option<Vec<AttachRef>>,
    /// With `disposition: done`: why — `criteria_met` (against `done_when`), `intent_met` (the user's
    /// evident intention), or `follow_ups_filed {tasks}` (the work continues in those tasks).
    #[serde(default)]
    pub done_because: Option<DoneBecause>,
    /// `urgent` | `high` | `medium` | `low`. Root `theuth` may set priority on any row, a manager on
    /// its reporting line, and an engineer on its own rows only (never above an owner or manager setting);
    /// an owner-set priority cannot be changed by a desk.
    #[serde(default)]
    pub priority: Option<Priority>,
    /// Optional short reason for changing `priority` (recorded in the task thread).
    #[serde(default)]
    pub why: Option<String>,
    /// Move task to this item id (or `"Upkeep"` for the project's built-in Upkeep item; `""` /
    /// `"none"` detaches). Records a move event on both items and closes the source item as done
    /// when its last open task leaves (Upkeep never closes).
    #[serde(default)]
    pub item: Option<String>,
    /// With `disposition: review`: the review packet's one-paragraph summary (≤ 16 KiB). Required when the
    /// reviewer is the user.
    #[serde(default)]
    pub summary: Option<String>,
    /// With `disposition: review`: the `doc` id of the review mini-board (`doc_create(kind="board")`, sections
    /// `## What was done` · `## Why it matters to you` · `## The picture` · `## Against the criteria` ·
    /// `## Walk through`). Required when the reviewer is the user.
    #[serde(default)]
    pub board: Option<String>,
    /// With `disposition: review`: exactly what to review (≤ 12), evidence inline:
    /// `code` = `ref: "path#L10-L24"` + `text` the lines verbatim (+ `root`); `diff` = `text` a unified diff;
    /// `artifact` / `note` / `knowledge` / `session` / `meeting` / `task` by id; `url` by `http(s)` URL.
    /// `title` and a one-line `note` each; `text` ≤ 32 KiB. Optional — the board's Excerpts are the primary evidence.
    #[serde(default)]
    pub pointers: Option<Vec<Pointer>>,
    /// With `disposition: review`: your status against each `done_when` line (`{text, done, note}`).
    #[serde(default)]
    pub checks: Option<Vec<Check>>,
    /// With `disposition: review`: the next moves after approval (≤ 4, labels ≤ 80 chars) — e.g. "Merge and
    /// continue to X" (recommended) / "Revise Y first" / "Park it". Never what the run already did; a thing read
    /// or a question answered ends with none. The reviewer's pick is written to the thread as `**next** (n) <label>`.
    #[serde(default)]
    pub options: Vec<OptionArg>,
    /// With `disposition: review`: index into `options` of the move you would make.
    #[serde(default)]
    pub recommended: Option<u32>,
    /// With `disposition: review`: one honest line (≤ 200 chars) on the cost of approving wrongly; optional.
    #[serde(default)]
    pub if_wrong: Option<String>,
    /// 243 D9/D15: verdict (`accept` | `send_back`) for a `verdict: true` graph stage.
    #[serde(default)]
    pub verdict: Option<StageVerdict>,
    /// 243 D9/D15: note carried into the next graph stage as `{{prev.note}}`.
    #[serde(default)]
    pub note: Option<String>,
    /// 243 D12/D15: set or update the task's warm stage tree (`tree: new` stages).
    #[serde(default)]
    pub tree: Option<StageTree>,
    /// 243 D7/D15: set or switch execution graph on a `backlog` (unstarted) task (`"freeform"` /
    /// `""` detaches); once started, switching graphs requires `task_route`.
    #[serde(default)]
    pub graph: Option<String>,
    /// 243 D7/D15: update graph parameters (validated against the task's graph).
    #[serde(default)]
    pub params: Option<BTreeMap<String, String>>,
    /// 243 D7/D15: replace explicit role assignments (`role` -> `agent:<name>` | `user` | bare
    /// agent name), validated against the graph's roles and your reporting line.
    #[serde(default)]
    pub assign: Option<BTreeMap<String, String>>,
}

/// `task_update`: change fields and state; every change is a thread event.
pub struct TaskUpdateTool;

#[async_trait::async_trait]
impl Tool for TaskUpdateTool {
    const NAME: &'static str = "task_update";
    const RISK: Risk = Risk::Mutating;
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskUpdateArgs;

    fn description(&self) -> String {
        "Update a task's fields or dispose of it. Dispositions: `review` when you finished (the reviewer \
         is woken; without a `done_when` on the task the reviewer is your manager, never yourself), \
         `blocked` naming what you wait on, `delegated` naming the child task that now carries \
         the work, `continuing` naming what will wake the task again (for `session:<id>`, you must hold the \
         checkout and `<id>` must be a descendant of your session; that child's next yielded turn ending with \
         a non-empty reply is treated as its final report and wakes you), `done` (reviewers only, with \
         `done_because`; a desk that is its own reviewer marks done only against an explicit `done_when` and \
         only as `criteria_met`). When you hand over or finish, retitle the task (`title`) to state the outcome \
         — the inbox row leads with it — and open the `summary` with the same sentence. A hand-over to review \
         carries the review packet the reviewer reads instead \
         of the thread: `summary` (one short paragraph: the outcome first), `board` — the id of \
         a review mini-board you wrote for the reviewer (`doc_create(kind=\"board\", root=…)` then `doc_insert`, \
         see the `board` skill) with the sections `## What was done`, `## Why it matters to you`, `## The picture` \
         (one diagram, `ref` on every unit), `## Against the criteria` (each `done_when` line with its evidence \
         anchor), `## Walk through` (open with a demonstration — image, page, URL, real input and output — when \
         one can exist, diffs second; Excerpts in reading order), optionally `## Open questions`; write for the \
         person reviewing — what, why it matters to them, the whole picture; diagram and link heavy; short — \
         `checks` (your status against each `done_when` line) and optional `pointers` with the evidence inline \
         (`code` = `path#L10-L24` plus the lines verbatim, `diff` = a unified diff, artifacts / notes / sessions / \
         URLs by id or URL; a one-line `note` each). If your run changed anything there is something to decide: \
         `options` are the next moves after approval (\"Merge and continue to X\" (recommended) / \"Revise Y \
         first\" / \"Park it\"; at most 4, one `recommended`) — never what the run already did; a question \
         answered or a thing read ends with no options, and options that can no longer be chosen come out. \
         `if_wrong` (optional): one honest line on the cost of approving wrongly. When the reviewer is the user \
         the `summary` and the `board` are required (the board must exist, be a board and open with those \
         sections) and the tool refuses without them, naming what to fix. Caps: summary 16 KiB, 12 pointers \
         (text 32 KiB each), 4 options, `if_wrong` 200 chars. `priority` may be set by the owner, root \
         `theuth` on any row, a manager on its reporting line, or an engineer on its own rows (never \
         above an owner or manager setting; an owner-set priority cannot be changed by a desk), with \
         optional `why` logged to the thread. `state: doing` \
         sends a reviewed task back to its owner; `state: cancelled` drops it. A write by a session that does \
         not hold the checkout is refused once the checkout moved on (`superseded`). One session may write to \
         at most 20 tasks it does not own. Every change is logged to the thread with your session and \
         before/after. `parent` moves the task in the untyped hierarchy (set or clear; levels live in \
         titles; a cycle is refused), `project` moves the task to another project by name or short key \
         (`\"\"` or `\"none\"` unfiles; mints the next key in the target project, keeps the old key as an \
         alias, records `project_moved` in the thread, and detaches any item from a different project; \
         moving into an `item` of another project moves the task's project and key to match), `accent` \
         sets its card colour from the palette (ochre, carnelian, malachite, faience, lapis, nile, \
         umber, slate, sand, plum, or none), `blockers` replaces the whole list (pass the current list \
         plus or minus the change). Unknown fields are refused."
            .into()
    }

    async fn call(&self, a: TaskUpdateArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let session = Some(cx.session.to_string());
        let assign = match a.assign.as_ref().map(parse_assign).transpose() {
            Ok(m) => m,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let mut patch = TaskPatch {
            title: a.title,
            brief: a.brief,
            owner: parse_owner(a.owner.as_deref())?,
            reviewer: parse_owner(a.reviewer.as_deref())?,
            state: None,
            blockers: a.blockers,
            project: a.project,
            external: a.external,
            done_when: a.done_when,
            attachments: a.attachments,
            done_because: a.done_because,
            priority: a.priority,
            parent: a.parent,
            accent: a.accent,
            why: a.why,
            item: a.item,
            tree: a.tree,
            graph: a.graph,
            params: a.params,
            assign,
            ..Default::default()
        };
        match a.state {
            None => {}
            Some(TaskState::Cancelled | TaskState::Doing) => patch.state = a.state,
            Some(s) => {
                return Ok(ToolOutput::err(format!(
                    "state {} goes through `disposition`",
                    s.as_str()
                )));
            }
        }
        let mut note = None;
        let mut packet = None;
        let mut graph_done = false;
        let mut graph_return_why: Option<String> = None;
        let stage_note = a.note.clone();
        let stage_verdict = a.verdict;
        let checks_for_stage = a.checks.clone();
        if let Some(d) = a.disposition {
            let current = match flat(actor.ask(GetTask(a.id.clone())).await) {
                Ok(t) => t,
                Err(e) => return Ok(ToolOutput::err(e)),
            };
            let is_graph = current.graph.is_some();
            let mut blockers = patch
                .blockers
                .take()
                .unwrap_or_else(|| current.blockers.clone());
            match d {
                Disposition::Done => {
                    if is_graph {
                        graph_done = true;
                        if let Some(checks) = checks_for_stage {
                            packet = Some(ReviewPacket {
                                id: a.id.clone(),
                                summary: a.summary.unwrap_or_default(),
                                board: a.board,
                                pointers: a.pointers.unwrap_or_default(),
                                checks,
                                options: Vec::new(),
                                recommended: None,
                                if_wrong: a.if_wrong,
                                actor: me.clone(),
                            });
                        }
                    } else {
                        patch.state = Some(TaskState::Done);
                    }
                }
                Disposition::Review { reviewer } => {
                    if is_graph {
                        let refusal = actor
                            .ask(RefuseGraphReview(a.id.clone()))
                            .await
                            .unwrap_or_else(|_| {
                                "this task runs a graph; finish the stage with disposition done"
                                    .into()
                            });
                        return Ok(ToolOutput::err(refusal));
                    }
                    packet = match review_gate(
                        &actor,
                        &a.id,
                        Some(reviewer.clone()),
                        a.summary,
                        a.board,
                        a.pointers,
                        a.checks,
                        a.options,
                        a.recommended,
                        a.if_wrong,
                        &me,
                    )
                    .await
                    {
                        Ok(p) => p,
                        Err(e) => return Ok(ToolOutput::err(e)),
                    };
                    patch.state = Some(TaskState::Review);
                    patch.reviewer = Some(reviewer);
                }
                Disposition::Blocked { on } => {
                    patch.state = Some(TaskState::Blocked);
                    if !blockers.contains(&on) {
                        blockers.push(on);
                    }
                }
                Disposition::Delegated { to } => {
                    if let Err(e) = flat(actor.ask(GetTask(to.clone())).await) {
                        return Ok(ToolOutput::err(format!("delegated to {to}: {e}")));
                    }
                    patch.state = Some(TaskState::Blocked);
                    if !blockers.contains(&to.0) {
                        blockers.push(to.0.clone());
                    }
                    note = Some(format!("delegated:{to}"));
                }
                Disposition::Continuing { by } => {
                    let normalized =
                        match validate_and_normalize_continuing(&current, cx.session, &by).await {
                            Ok(s) => s,
                            Err(e) => return Ok(ToolOutput::err(e)),
                        };
                    note = Some(format!("continuing:{normalized}"));
                }
                Disposition::Returned { why } => {
                    graph_return_why = Some(why);
                }
            }
            if !graph_done && graph_return_why.is_none() {
                patch.blockers = Some(blockers);
            }
        }
        let r = flat(
            actor
                .ask(UpdateTask {
                    id: a.id.clone(),
                    patch,
                    actor: me.clone(),
                    session: session.clone(),
                })
                .await,
        );
        if r.is_ok()
            && let Some(p) = packet
            && let Err(e) = flat(actor.ask(p).await)
        {
            return Ok(ToolOutput::err(format!(
                "task {} is in review but its packet was not stored: {e}",
                a.id
            )));
        }
        if r.is_ok() {
            if let Some(why) = graph_return_why {
                let rr = flat(
                    actor
                        .ask(ReturnTask {
                            id: a.id,
                            why,
                            actor: me,
                            session,
                        })
                        .await,
                );
                return out(rr);
            }
            if let Some(verdict) = stage_verdict {
                let vr = flat(
                    actor
                        .ask(SubmitVerdict {
                            id: a.id,
                            verdict,
                            note: stage_note,
                            actor: me,
                            session,
                        })
                        .await,
                );
                return out(vr);
            }
            if graph_done {
                let dr = flat(
                    actor
                        .ask(CompleteStageDone {
                            id: a.id,
                            note: stage_note,
                            actor: me,
                            session,
                        })
                        .await,
                );
                return out(dr);
            }
            if let Some(text) = note {
                let _ = actor
                    .ask(NoteDisposition {
                        id: a.id,
                        text,
                        actor: me,
                        session,
                    })
                    .await;
            }
        }
        out(r)
    }
}

/// Arguments for [`TaskRouteTool`] (243 D9, D15).
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskRouteArgs {
    /// Task id.
    pub id: TaskId,
    /// Target stage id in the graph (or `"end"` / `"manager"`).
    pub stage: String,
    /// Optional graph name to switch to (new pin, `rounds` cleared; `"freeform"` detaches).
    #[serde(default)]
    pub graph: Option<String>,
    /// Why the task is being routed (recorded in the thread and passed as `{{prev.note}}`).
    pub why: String,
}

/// `task_route`: re-enter any graph stage (optionally switching graph) from `@manager` (243 D9).
pub struct TaskRouteTool;

#[async_trait::async_trait]
impl Tool for TaskRouteTool {
    const NAME: &'static str = "task_route";
    const RISK: Risk = Risk::Mutating;
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskRouteArgs;

    fn description(&self) -> String {
        "Route a task running an execution graph to a target stage (and optionally switch its \
         graph, clearing round counters). Callable by the holder of `@manager`, any manager \
         above them in the reporting line, or the user."
            .into()
    }

    async fn call(&self, a: TaskRouteArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let r = flat(
            actor
                .ask(RouteTask {
                    id: a.id,
                    stage: a.stage,
                    graph: a.graph,
                    why: a.why,
                    actor: me,
                    session: Some(cx.session.to_string()),
                })
                .await,
        );
        out(r)
    }
}

/// Arguments for [`TaskMoveTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskMoveArgs {
    /// Task id.
    pub task: TaskId,
    /// Target state: `todo` (start a backlog task; resume a blocked one; send a reviewed one back),
    /// `backlog` (pull a queued task back), `review` (owner hands over), `done` (reviewer approves;
    /// or from `doing`/`todo`/`blocked`/`review` when called by the owner or the root `theuth` desk
    /// on the owner's explicit request, releasing any live checkout), `cancelled` (drop).
    pub state: TaskState,
    /// Why, for the thread (optional).
    #[serde(default)]
    pub note: Option<String>,
    /// With `state: done`: why — `criteria_met`, `intent_met`, or `follow_ups_filed {tasks}`. Required
    /// from an agent; the user's approval defaults to `intent_met`.
    #[serde(default)]
    pub done_because: Option<DoneBecause>,
    /// With `state: review`: the review packet's one-paragraph summary (≤ 16 KiB). Required when the reviewer is the user.
    #[serde(default)]
    pub summary: Option<String>,
    /// With `state: review`: the `doc` id of the review mini-board (see `task_update`). Required when the reviewer is the user.
    #[serde(default)]
    pub board: Option<String>,
    /// With `state: review`: exactly what to review (≤ 12), evidence inline (see `task_update`); optional.
    #[serde(default)]
    pub pointers: Option<Vec<Pointer>>,
    /// With `state: review`: your status against each `done_when` line.
    #[serde(default)]
    pub checks: Option<Vec<Check>>,
    /// With `state: done` on a review that offered next moves: the index of the move the reviewer picks.
    /// Written to the thread as `**next** (n) <label>`; the owner is woken with reason `answer`.
    #[serde(default)]
    pub next: Option<u32>,
    /// With `state: review`: the next moves after approval (≤ 4; see `task_update`).
    #[serde(default)]
    pub options: Vec<OptionArg>,
    /// With `state: review`: index into `options` of the move you would make.
    #[serde(default)]
    pub recommended: Option<u32>,
    /// With `state: review`: one honest line on the cost of approving wrongly; optional.
    #[serde(default)]
    pub if_wrong: Option<String>,
}

/// `task_move`: a state change on the user's (or the caller's) intent.
pub struct TaskMoveTool;

#[async_trait::async_trait]
impl Tool for TaskMoveTool {
    const NAME: &'static str = "task_move";
    const RISK: Risk = Risk::Mutating;
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskMoveArgs;

    fn description(&self) -> String {
        "Move a task between states when the user asks (\"start that\", \"put it back\", \"drop it\", \
         \"approve it\", \"mark it done\"): backlog ↔ todo, anything → cancelled, review → done | todo \
         (reviewer), blocked → todo (the user's move clears system blockers such as `no continuation`; a \
         decision needs its answer, a task blocker its task), doing → review (owner). From `doing`, \
         `todo`, `blocked`, or `review`, moving directly to `done` (with `done_because`) succeeds for the \
         owner and for the root `theuth` desk acting on the owner's explicit request — recorded in the \
         thread as closed on the owner's word and releasing any live checkout; other agent desks keep the \
         normal path (`doing → review → done` by the reviewer). `todo` from backlog wakes the owner. \
         Illegal moves are refused \
         with the list of states allowed from where the task is. Approving a review that offered next moves: \
         `done` with `next` (the index of the move the user picked) writes `**next** (n) <label>` to the thread \
         and wakes the owner with reason `answer`. A move to `review` whose reviewer is the user \
         needs the review packet — `summary` (one paragraph, the outcome first) and `board`, the id of a review \
         mini-board (`doc_create(kind=\"board\")`, sections `## What was done`, `## Why it matters to you`, \
         `## The picture`, `## Against the criteria`, `## Walk through`; write for the person reviewing — what, \
         why it matters to them, the whole picture; diagram and link heavy; short), plus `checks` against \
         `done_when` and, if the run changed anything, `options` — the next moves after approval (at most 4, one \
         `recommended`; never what the run already did) — and is \
         refused without it. Working a task yourself is `task_checkout`; \
         finishing one is `task_update` with a disposition."
            .into()
    }

    async fn call(&self, a: TaskMoveArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        // 243 D9: on a graph task, a non-user agent moving directly to `review` is refused by the
        // ledger with the D9 graph refusal rather than the freeform review-packet gate.
        let skip_review_gate = a.state == TaskState::Review
            && me != "user"
            && !me.starts_with("user@")
            && me != "system"
            && flat(actor.ask(GetTask(a.task.clone())).await)
                .ok()
                .is_some_and(|t| t.graph.is_some());
        let packet = if a.state == TaskState::Review && !skip_review_gate {
            match review_gate(
                &actor,
                &a.task,
                None,
                a.summary,
                a.board,
                a.pointers,
                a.checks,
                a.options,
                a.recommended,
                a.if_wrong,
                &me,
            )
            .await
            {
                Ok(p) => p,
                Err(e) => return Ok(ToolOutput::err(e)),
            }
        } else {
            None
        };
        let r = flat(
            actor
                .ask(MoveTask {
                    id: a.task,
                    state: a.state,
                    note: a.note,
                    done_because: a.done_because,
                    next: a.next,
                    actor: me,
                    session: Some(cx.session.to_string()),
                })
                .await,
        );
        Ok(match r {
            Ok(t) => {
                if let Some(p) = packet
                    && let Err(e) = flat(actor.ask(p).await)
                {
                    return Ok(ToolOutput::err(format!(
                        "task {} is in review but its packet was not stored: {e}",
                        t.id
                    )));
                }
                ToolOutput::ok(format!(
                    "task {} is now {} (owner {})",
                    t.id,
                    t.state.as_str(),
                    t.owner
                ))
            }
            Err(e) => ToolOutput::err(e),
        })
    }
}

/// 101 D1/R1/R2, before any write: who reviews `id` if it goes to review now;
/// the user needs a `summary` and a `board` with the review skeleton, every
/// audience gets the caps checked. `Ok(Some(_))` is the packet to store once
/// the task is in review; `Ok(None)` = an agent audience with nothing given.
// Every argument is a distinct per-call input of the two `disposition: review` call sites; a struct would only be built there.
#[allow(clippy::too_many_arguments)]
async fn review_gate(
    actor: &ActorRef<Tasks>,
    id: &TaskId,
    reviewer: Option<Owner>,
    summary: Option<String>,
    board: Option<String>,
    pointers: Option<Vec<Pointer>>,
    checks: Option<Vec<Check>>,
    options: Vec<OptionArg>,
    recommended: Option<u32>,
    if_wrong: Option<String>,
    me: &str,
) -> Result<Option<ReviewPacket>, String> {
    let who = flat(
        actor
            .ask(EffectiveReviewer {
                id: id.clone(),
                reviewer,
            })
            .await,
    )?;
    let given = summary.is_some()
        || board.is_some()
        || pointers.is_some()
        || checks.is_some()
        || !options.is_empty();
    let p = packet::Packet {
        key: packet::review_key(id),
        task: id.clone(),
        kind: packet::PacketKind::Review,
        by: me.to_owned(),
        at_ms: 0,
        question: None,
        summary: summary.unwrap_or_default(),
        board,
        options: options.into_iter().map(Into::into).collect(),
        recommended,
        pointers: pointers.unwrap_or_default(),
        checks: checks.unwrap_or_default(),
        recommendation: None,
        items: vec![],
        to: None,
        if_wrong: if_wrong
            .map(|w| w.trim().to_owned())
            .filter(|w| !w.is_empty()),
        if_yes: None,
        if_no: None,
        left_to_agent_ms: None,
    };
    if who == Owner::User {
        packet::require_for_user(&p)?;
        flat(
            actor
                .ask(CheckBoard {
                    kind: p.kind,
                    board: p.board.clone().unwrap_or_default(),
                })
                .await,
        )?;
    }
    packet::validate(&p)?;
    Ok((who == Owner::User || given).then_some(ReviewPacket {
        id: id.clone(),
        summary: p.summary,
        board: p.board,
        pointers: p.pointers,
        checks: p.checks,
        options: p.options,
        recommended: p.recommended,
        if_wrong: p.if_wrong,
        actor: me.to_owned(),
    }))
}

/// Arguments for [`TaskReassignTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskReassignArgs {
    /// Task id.
    pub task: TaskId,
    /// New owner: `agent:<name>` (an active roster agent) or `user`.
    pub to: String,
    /// The fit: which of their capabilities match the task better than yours.
    pub why: String,
}

/// `task_reassign`: the fit check's hand-off (70 DESK-PROTOCOL 1).
pub struct TaskReassignTool;

#[async_trait::async_trait]
impl Tool for TaskReassignTool {
    const NAME: &'static str = "task_reassign";
    const RISK: Risk = Risk::Mutating;
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskReassignArgs;

    fn description(&self) -> String {
        "Hand a task you own to the agent whose capabilities fit it better (see `agents_list`). The task \
         returns to `todo`, its checkout is released, the thread records `reassigned to <agent>: <why>` and \
         the new owner is woken with reason `reassigned`. Do this before any work when the fit check says \
         someone else is the specialist; do not do it to get rid of a task nobody fits — work that yourself."
            .into()
    }

    async fn call(&self, a: TaskReassignArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let Some(to) = parse_owner(Some(&a.to))? else {
            return Ok(ToolOutput::err("`to` names the new owner"));
        };
        let r = flat(
            actor
                .ask(ReassignTask {
                    id: a.task,
                    to,
                    why: a.why,
                    actor: me,
                    session: Some(cx.session.to_string()),
                })
                .await,
        );
        Ok(match r {
            Ok(t) => ToolOutput::ok(format!(
                "task {} reassigned to {} ({})",
                t.id,
                t.owner,
                t.state.as_str()
            )),
            Err(e) => ToolOutput::err(e),
        })
    }
}

/// Arguments for [`TaskMoveHomeTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskMoveHomeArgs {
    /// Task id.
    pub task: TaskId,
    /// The paired engine (machine) to move it to: its name or id.
    pub to: String,
}

/// `task_move_home` (182 D10): the task lives on another machine from now on.
pub struct TaskMoveHomeTool;

#[async_trait::async_trait]
impl Tool for TaskMoveHomeTool {
    const NAME: &'static str = "task_move_home";
    const RISK: Risk = Risk::Mutating;
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskMoveHomeArgs;

    fn description(&self) -> String {
        "Move a task to another paired machine (engine): only that machine's desk works it from then on. \
         The target must be online and have the task's agent (theuth is on every machine); a done or \
         cancelled task does not move. Its checkout is released and the owner there is woken `reassigned`; \
         a work session it had stays here — the user moves one with the board's Move to. Only for tasks that \
         live on this machine."
            .into()
    }

    async fn call(&self, a: TaskMoveHomeArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let to = match mesh::actor() {
            Some(m) => match m.ask(mesh::Peers).await {
                Ok(s) if s.self_name == a.to || s.self_id.0 == a.to => s.self_id.0,
                Ok(s) => s
                    .peers
                    .into_iter()
                    .find(|p| p.name == a.to || p.id.0 == a.to)
                    .map_or(a.to, |p| p.id.0),
                Err(_) => a.to,
            },
            None => a.to,
        };
        let r = flat(
            actor
                .ask(crate::MoveHome {
                    id: a.task,
                    to,
                    actor: me,
                    session: Some(cx.session.to_string()),
                    check_only: false,
                    session_moved: false,
                })
                .await,
        );
        Ok(match r {
            Ok(t) => ToolOutput::ok(format!(
                "task {} now lives on {}",
                t.id,
                t.home.as_deref().unwrap_or("?")
            )),
            Err(e) => ToolOutput::err(e),
        })
    }
}

/// Arguments for [`TaskNoteTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskNoteArgs {
    /// Task id.
    pub id: TaskId,
    /// Markdown; a comment, a question to the owner or reviewer, an answer, or a progress note.
    pub text: String,
    /// `true`: this is a progress note (where you are, what is left) that a resumed session starts from; default `false` = a comment.
    #[serde(default)]
    pub progress: bool,
}

/// `task_note`: write to the task thread.
pub struct TaskNoteTool;

#[async_trait::async_trait]
impl Tool for TaskNoteTool {
    const NAME: &'static str = "task_note";
    const RISK: Risk = Risk::Mutating;
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskNoteArgs;

    fn description(&self) -> String {
        "Write to a task's thread. A comment wakes the owner (and the reviewer when the task is in review) \
         with reason `comment`, plus any agent explicitly mentioned with `@name` (only `@name` wakes an \
         agent); a question to the user reaches them through their channels. With \
         `progress: true` it is a progress note: a few lines on what is done and what is next, written at \
         natural boundaries (after a batch of tool results, every few minutes, and before you dispose of \
         the task) so that if this engine is lost the task can be resumed elsewhere from your note. \
         Progress notes wake nobody."
            .into()
    }

    async fn call(&self, a: TaskNoteArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let r = flat(
            actor
                .ask(CommentTask {
                    id: a.id,
                    text: a.text,
                    progress: a.progress,
                    actor: me,
                    session: Some(cx.session.to_string()),
                })
                .await,
        );
        Ok(match r {
            Ok(()) => ToolOutput::ok(if a.progress {
                "progress noted"
            } else {
                "comment added"
            }),
            Err(e) => ToolOutput::err(e),
        })
    }
}

/// Arguments for [`TaskPlaceTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskPlaceArgs {
    /// Task id.
    pub id: TaskId,
    /// What the work needs, in plain words: a repo path, a display, a signed-in browser, a GPU, a harness.
    #[serde(default)]
    pub needs: Option<String>,
    /// The engine theuth's desk chose.
    #[serde(default, rename = "where")]
    pub where_: Option<String>,
    /// The harness theuth's desk chose: `native` | `omp` | `opencode` | `claude`.
    #[serde(default)]
    pub harness: Option<String>,
    /// One line: why this placement.
    #[serde(default)]
    pub reason: Option<String>,
}

/// `ask` → [`PlaceContextReply`]: what `task_place` needs from the ledger.
#[derive(Clone, Debug)]
pub struct PlaceContext {
    /// The task owner's bare agent name (`user` for the user).
    pub owner: String,
}

/// Reply to [`PlaceContext`].
#[derive(Clone, Debug, kameo::Reply)]
pub struct PlaceContextReply {
    /// theuth's desk session, when open.
    pub desk: Option<String>,
    /// The owner's `tools` ceiling is `read_only`.
    pub read_only: bool,
    /// `tasks.place_prefer`.
    pub prefer: Vec<String>,
    /// The owner's pin (79 §4.9): `Err(blocker)` when pinned but not placeable now.
    pub pin: Result<Option<place::Pin>, String>,
}

impl Default for PlaceContextReply {
    fn default() -> Self {
        Self {
            desk: None,
            read_only: false,
            prefer: Vec::new(),
            pin: Ok(None),
        }
    }
}

impl Message<PlaceContext> for Tasks {
    type Reply = PlaceContextReply;

    async fn handle(&mut self, m: PlaceContext, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let router = self.ledger.router.as_ref();
        let pin = match router {
            Some(r) => r.pin_of(&m.owner).await,
            None => Ok(None),
        };
        PlaceContextReply {
            desk: router.and_then(|r| r.desk_for("theuth")),
            read_only: router
                .and_then(|r| r.tools_of(&m.owner))
                .is_some_and(|t| t == "read_only"),
            prefer: self.ledger.cfg.place_prefer.clone(),
            pin,
        }
    }
}

/// How long one desk turn may take before the placement gives up (the
/// question stands; the desk's late answer arrives as an ordinary message).
const DESK_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// The engines that can start work now: this one (by its `mesh.name`, hostname
/// by default — as the mesh's peers know it) and every reachable peer, with
/// what each advertises.
async fn engines() -> Vec<place::Engine> {
    let Some(mesh) = mesh::actor() else {
        return Vec::new();
    };
    let Ok(status) = mesh.ask(mesh::Peers).await else {
        return Vec::new();
    };
    let stats = mesh.ask(mesh::ListStats).await.unwrap_or_default();
    let me = (status.self_name, status.self_id);
    std::iter::once(me)
        .chain(
            status
                .peers
                .into_iter()
                .filter(|p| p.reachable)
                .map(|p| (p.name, p.id)),
        )
        .filter_map(|(name, id)| {
            let stats = stats.iter().find(|s| s.id == id)?.clone();
            Some(place::Engine { name, stats })
        })
        .collect()
}

/// Working directories of the sessions in `project`.
async fn project_cwds(project: Option<&str>) -> Vec<String> {
    let Some(project) = project else {
        return Vec::new();
    };
    let Some(agents) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        .ok()
        .flatten()
    else {
        return Vec::new();
    };
    let mut cwds: Vec<String> = agents
        .ask(agent::ListSessions)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.project.as_deref() == Some(project))
        .filter_map(|s| s.cwd)
        .collect();
    cwds.sort();
    cwds.dedup();
    cwds
}

/// One turn of theuth's desk over the 50 peer-message path: `prompt` as a
/// `<message>` from the calling session with `await_reply`, the reply text
/// back. The desk asking about its own task answers itself instead.
async fn ask_desk(
    desk: Option<String>,
    from: runtime::SessionId,
    task: &TaskId,
    prompt: String,
) -> Result<String, String> {
    let desk = desk.ok_or("theuth's desk is not open")?;
    if desk == from.to_string() {
        return Err(format!(
            "you are theuth's desk: decide and call task_place again with `where`, `harness` and `reason`.\n{prompt}"
        ));
    }
    let agents = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        .ok()
        .flatten()
        .ok_or("agent supervisor not running")?;
    let admitted =
        tools::communication::current().ok_or("peer messaging is off in this session")?;
    let d = agents
        .ask(agent::supervisor::Deliver {
            from,
            to: format!("session:{desk}"),
            text: prompt,
            await_reply: true,
            reply_to: None,
            request_id: Some(format!("place:{task}:{}", now_ms())),
            admitted: admitted.token().clone(),
        })
        .await
        .map_err(|e| match e {
            SendError::HandlerError(m) => format!("theuth's desk: {m}"),
            other => format!("agent supervisor: {other}"),
        })?;
    let rx = d.reply.ok_or("theuth's desk did not take the question")?;
    match tokio::time::timeout(DESK_WAIT, rx).await {
        Ok(Ok(r)) => r.reply.ok_or_else(|| {
            r.error
                .unwrap_or_else(|| "theuth's desk answered nothing".into())
        }),
        Ok(Err(_)) => Err("theuth's desk: wait dropped".into()),
        Err(_) => {
            let _ = agents.tell(agent::supervisor::DropWait(d.receipt.id)).await;
            Err(format!(
                "theuth's desk did not answer within {}s",
                DESK_WAIT.as_secs()
            ))
        }
    }
}

/// `task_place`: where and in what a task runs (67 §8, decision 3) — policy
/// first ([`place::decide`]), theuth's desk when several engines fit.
pub struct TaskPlaceTool;

#[async_trait::async_trait]
impl Tool for TaskPlaceTool {
    const NAME: &'static str = "task_place";
    const RISK: Risk = Risk::Mutating;
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskPlaceArgs;

    fn description(&self) -> String {
        "Place a task that reached you without a placement: policy reads the task, what it needs \
         (`needs`, plus the brief) and what engines advertise (`mesh_peers`) — a repo on one engine, a display, \
         a GPU, the owner's `tools` ceiling — and writes `where` (an engine) and `harness` (native / omp / opencode / \
         claude) onto the task; when several engines fit, theuth's desk is asked for the pick. Call it before \
         opening a work session for a task whose `where` is empty; never choose an engine yourself. Pass `where` \
         and `harness` only when you are theuth's desk answering. When no engine satisfies the needs the task is set \
         `blocked: engine:<what is missing>`. An owner whose file says `runs_in: vm` or `vm:<name>` is pinned: the \
         task goes to that sandbox VM's engine or waits `blocked: sandbox:<name>` until it is ready — never elsewhere."
            .into()
    }

    async fn call(&self, a: TaskPlaceArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let session = Some(cx.session.to_string());
        let mut task = match flat(actor.ask(GetTask(a.id.clone())).await) {
            Ok(t) => t,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        // An explicit answer (theuth's desk, or a human) overrides what the task says.
        if a.where_.is_some() {
            task.where_ = a.where_;
        }
        if a.harness.is_some() {
            task.harness = a.harness;
        }
        let owner = match &task.owner {
            Owner::Agent(n) => n.clone(),
            _ => "user".to_owned(),
        };
        let ctx = actor.ask(PlaceContext { owner }).await.unwrap_or_default();
        let placed = match ctx.pin {
            Err(blocker) => Err(blocker),
            Ok(pin) => {
                let (engines, cwds) =
                    tokio::join!(engines(), project_cwds(task.project.as_deref()));
                let inputs = place::Inputs {
                    task: &task,
                    needs: a.needs.as_deref(),
                    read_only: ctx.read_only,
                    project_cwds: &cwds,
                    engines: &engines,
                    prefer: &ctx.prefer,
                    pin,
                };
                let desk = ctx.desk.clone();
                place::place(&inputs, |prompt| ask_desk(desk, cx.session, &a.id, prompt)).await
            }
        };
        match placed {
            Ok(p) => {
                let reason = match a.reason {
                    Some(r) if p.reason == "set on the task" => r,
                    _ => p.reason,
                };
                out(flat(
                    actor
                        .ask(PlaceTask {
                            id: a.id,
                            where_: Some(p.where_),
                            harness: Some(p.harness),
                            reason,
                            actor: me,
                            session,
                        })
                        .await,
                ))
            }
            Err(missing) if missing.starts_with("engine:") || missing.starts_with("sandbox:") => {
                let blocked = TaskPatch {
                    state: Some(TaskState::Blocked),
                    blockers: Some(vec![missing.clone()]),
                    ..Default::default()
                };
                let r = flat(
                    actor
                        .ask(UpdateTask {
                            id: a.id,
                            patch: blocked,
                            actor: me,
                            session,
                        })
                        .await,
                );
                let what = if missing.starts_with("sandbox:") {
                    "the owner is pinned to a sandbox VM that is not ready"
                } else {
                    "no engine satisfies the needs"
                };
                Ok(ToolOutput::err(match r {
                    Ok(_) => format!("{what}; task set blocked on `{missing}`"),
                    Err(e) => format!("{what} (`{missing}`); could not block the task: {e}"),
                }))
            }
            Err(e) => Ok(ToolOutput::err(e)),
        }
    }
}

/// One `escalate` option (101 D2): a bare label or `{label, description}`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum OptionArg {
    /// Just the label.
    Label(String),
    /// Label with its one-line trade-off.
    Full {
        /// A few words.
        label: String,
        /// One line: the trade-off.
        #[serde(default)]
        description: Option<String>,
    },
}

impl From<OptionArg> for PacketOption {
    fn from(o: OptionArg) -> Self {
        match o {
            OptionArg::Label(label) => Self {
                label,
                description: None,
            },
            OptionArg::Full { label, description } => Self { label, description },
        }
    }
}

/// Arguments for [`EscalateTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EscalateArgs {
    /// Task id the decision is about.
    pub task: TaskId,
    /// The question; the inbox row leads with it. Its first sentence is the thing the user has to say back
    /// (≤ 15 words) and the `options` answer it in the same words — write it last, off the options.
    /// Forwarding a report's decision (the task is already blocked on their `decision:<id>`): pass `""` to
    /// inherit their question, summary, board, options, pointers, items and `if_wrong` — never re-type them.
    pub question: String,
    /// Markdown (≤ 16 KiB): the abstract — at most 120 words answering what is being decided and why now;
    /// the inbox row, the thread and the channel card show it, the detail goes on the `board`. Required when
    /// your manager is the user.
    #[serde(default)]
    pub summary: Option<String>,
    /// The `doc` id of the mini-board you wrote for the decider (`doc_create(kind="board")`, sections
    /// `## What you're deciding` · `## Why it matters to you` · `## The picture` · `## Options` · `## Look at`).
    /// Required when your manager is the user.
    #[serde(default)]
    pub board: Option<String>,
    /// Concrete options (at most 4 unless a bundle; cap 6, labels ≤ 80 chars): `"label"` or
    /// `{label, description}` with a one-line trade-off each; the decider may still answer freely.
    #[serde(default)]
    pub options: Vec<OptionArg>,
    /// Index into `options` of the one you would pick — exactly one.
    #[serde(default)]
    pub recommended: Option<u32>,
    /// Exactly what to look at (≤ 12), evidence inline: `code` = `ref: "path#L10-L24"` + `text` the lines verbatim
    /// (+ `root`); `diff` = `text` a unified diff; `artifact` / `note` / `knowledge` / `session` / `meeting` /
    /// `task` by id; `url` by `http(s)` URL. `title` and a one-line `note` each; `text` ≤ 32 KiB.
    #[serde(default)]
    pub pointers: Vec<Pointer>,
    /// Forwarding a report's decision: your view in one or two sentences (`text`, ≤ 1 KiB) and the index of
    /// the option you back (`option`). With an empty `question` this is the whole call.
    #[serde(default)]
    pub recommendation: Option<Recommendation>,
    /// A bundle (≤ 20): N related sub-decisions, each `{id, title, description?, options?, recommended?}` —
    /// `id` unique, the slug of the item's `###` heading under the board's `## Options`; options as
    /// `{label, description}` (≤ 6). The decider answers all at once (`1. <title>: <pick>` per line).
    #[serde(default)]
    pub items: Vec<Item>,
    /// One honest line (≤ 200 chars) on the cost of a wrong answer — "low, one-line revert" or "high, real users
    /// get this email". Required when your manager is the user; inherited on a forward.
    #[serde(default)]
    pub if_wrong: Option<String>,
    /// 248 §6.2: plain-language consequence of picking the affirmative / first option.
    #[serde(default)]
    pub if_yes: Option<String>,
    /// 248 §6.2: plain-language consequence of declining / picking the alternative.
    #[serde(default)]
    pub if_no: Option<String>,
}

/// `escalate`: a decision request up the reporting line (67 §11, decision 8).
pub struct EscalateTool;

#[async_trait::async_trait]
impl Tool for EscalateTool {
    const NAME: &'static str = "escalate";
    const RISK: Risk = Risk::Mutating;
    const CONSUMES_SECRETS: bool = false;
    type Args = EscalateArgs;

    fn description(&self) -> String {
        "Ask your manager for a decision you cannot make yourself. The request goes up your reporting \
         line as a wake with reason `answer`: a manager that is an agent answers with `decide` or \
         escalates further; the user gets it on their attention surface and as a card on their channels \
         with the options as buttons. First call `task_waiting_on_user`: a task already waiting on the \
         user does not get a second escalation from you (refused with `ALREADY_WAITING`); stuck is the bar, \
         and a follow-up earns a new one only with a new option, a fact that changes the decision, or a \
         deadline — otherwise `task_note` on the waiting one. The row the user reads leads with your \
         `question`: its first sentence is the thing they have to say back (at most 15 words) and the \
         `options` answer it in the same words — write the question last, off the options. `if_wrong`: one \
         honest line on the cost of a wrong answer (\"low, one-line revert\" / \"high, real users get this \
         email\"); the user sees it above the options. Prepare the packet the decider reads instead of the \
         thread: `summary` — the abstract, at most 120 words answering what is being decided and why now \
         (the thread and the card show it); `board` — the id of a mini-board you wrote for the decider \
         (`doc_create(kind=\"board\", root=…)` then `doc_insert`, see the `board` skill) with the sections \
         `## What you're deciding`, `## Why it matters to you`, `## The picture` (one diagram, `ref` on \
         every unit), `## Options` (one `###` per option: consequence, cost/risk, reversibility, \
         recommendation), `## Look at` (Excerpts), optionally `## Open questions`; write for the person \
         deciding — what, why it matters to them, the whole picture; diagram and link heavy; short. Then \
         `options`: at most 4 unless it is a bundle, one line each, exactly one `recommended`; optional \
         `pointers` with the evidence inline (`code` = `path#L10-L24` plus the lines verbatim, `diff` = a \
         unified diff, artifacts / notes / sessions / URLs by id or URL), a one-line `note` each. \
         Forwarding a report's decision (the task is already blocked on their `decision:<id>`): pass \
         `question: \"\"` and your `recommendation` {text, option}; their question, summary, board, options, \
         pointers and `if_wrong` are inherited — do not re-type the report into `question`. N related \
         decisions (records, hosts, PRs): one call with `items`, one `{id, title, options, recommended}` each, \
         and one `###` per item under the board's `## Options` whose heading slug is the item `id`. When your \
         manager is the user the `summary`, the `board` and `if_wrong` are required (the board must exist, be \
         a board and open with those sections) and the tool refuses without them, naming what to fix. Caps: \
         summary 16 KiB, 6 options (labels 80 chars), 20 items, 12 pointers (text 32 KiB each), `if_wrong` \
         200 chars. You wait up to `roster.decision_wait_secs` (two minutes) for a live answer; if it comes \
         it is in this tool's output and the task is unblocked. If none comes the task stays \
         `blocked: decision:<id>`, your episode ends with its journal, and the answer re-wakes you. \
         Do not poll: either the reply is in this tool's output or you should end your turn."
            .into()
    }

    async fn call(&self, a: EscalateArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let decision = match flat(
            actor
                .ask(Escalate {
                    task: a.task.clone(),
                    question: a.question,
                    summary: a.summary,
                    board: a.board,
                    options: a.options.into_iter().map(Into::into).collect(),
                    recommended: a.recommended,
                    pointers: a.pointers,
                    recommendation: a.recommendation,
                    items: a.items,
                    if_wrong: a.if_wrong,
                    if_yes: a.if_yes,
                    if_no: a.if_no,
                    actor: me,
                    session: Some(cx.session.to_string()),
                })
                .await,
        ) {
            Ok(d) => d,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let answer = actor
            .ask(AwaitDecision {
                decision: decision.clone(),
                wait: escalate::wait_secs(),
            })
            .await
            .ok()
            .flatten();
        Ok(match answer {
            Some(answer) => ToolOutput::ok(format!("decision: {answer}")),
            None => ToolOutput::ok(format!(
                "parked: task {} is blocked on `{decision}`; the answer re-wakes you. End your turn.",
                a.task
            )),
        })
    }
}

/// Arguments for [`DecideTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecideArgs {
    /// The task the decision is about (from the wake).
    pub task: TaskId,
    /// The `decision:<id>` named in the task thread.
    pub decision: String,
    /// Your answer: one of the options, or your own words.
    pub answer: String,
}

/// `decide`: a manager answers an escalation (67 §11).
pub struct DecideTool;

#[async_trait::async_trait]
impl Tool for DecideTool {
    const NAME: &'static str = "decide";
    const RISK: Risk = Risk::Mutating;
    const CONSUMES_SECRETS: bool = false;
    type Args = DecideArgs;

    fn description(&self) -> String {
        "Answer a decision a report escalated to you (a wake with reason `answer`; the question and its \
         `decision:<id>` are in the task thread). The answer goes into the thread, the blocker is \
         cleared and the asking agent is re-woken. If you cannot decide it either, `escalate` the same \
         task further instead."
            .into()
    }

    async fn call(&self, a: DecideArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        Ok(
            match flat(
                actor
                    .ask(AnswerDecision {
                        decision: a.decision.clone(),
                        answer: a.answer,
                        actor: me,
                        session: Some(cx.session.to_string()),
                    })
                    .await,
            ) {
                Ok(()) => ToolOutput::ok(format!(
                    "decided `{}` on task {}; the owner is re-woken.",
                    a.decision, a.task
                )),
                Err(e) => ToolOutput::err(e),
            },
        )
    }
}

/// Arguments for [`ItemCreateTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemCreateArgs {
    /// Short name of the item (passing `"Upkeep"` returns or auto-creates the project's built-in Upkeep item).
    pub name: String,
    /// One-sentence outcome describing what done looks like for this item.
    #[serde(default)]
    pub outcome: String,
    /// Project label (a name from `project_list`; defaults to the calling session's project).
    #[serde(default)]
    pub project: Option<String>,
    /// Owner (`agent:<name>` or `user`; defaults to the calling actor).
    #[serde(default)]
    pub owner: Option<String>,
}

/// `item_create`: create an item above tasks.
pub struct ItemCreateTool;

#[async_trait::async_trait]
impl Tool for ItemCreateTool {
    const NAME: &'static str = "item_create";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = ItemCreateArgs;

    fn description(&self) -> String {
        "Create an item (the level above tasks) with a name, one-sentence outcome, owner, and project. \
         Computed status is derived automatically from its tasks (an empty item is Ready). Naming an item \
         \"Upkeep\" returns or auto-creates the project's built-in Upkeep item (which never closes)."
            .into()
    }

    async fn call(&self, a: ItemCreateArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let owner = match parse_flexible_owner(a.owner.as_deref()) {
            Ok(Some(o)) => o,
            Ok(None) => me.parse().unwrap_or(Owner::User),
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let project = match a.project {
            Some(p) if p.trim().is_empty() || p.trim().eq_ignore_ascii_case("none") => None,
            Some(p) => Some(p),
            None => session_project(&cx).await,
        };
        let input = ItemCreate {
            name: a.name,
            outcome: a.outcome,
            project,
            owner,
        };
        let item = match flat(actor.ask(CreateItem { input, actor: me }).await) {
            Ok(it) => it,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let text = format!(
            "created item {} — {} ({}), owner {}, project {}, status {}",
            item.id,
            item.name,
            item.outcome,
            item.owner,
            item.project.as_deref().unwrap_or("none"),
            item.status.as_str()
        );
        Ok(ToolOutput {
            structured: Some(serde_json::to_value(&item)?),
            ..ToolOutput::ok(text)
        })
    }
}

/// Arguments for [`ItemUpdateTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemUpdateArgs {
    /// Item id.
    pub id: ItemId,
    /// New name.
    #[serde(default)]
    pub name: Option<String>,
    /// New one-sentence outcome.
    #[serde(default)]
    pub outcome: Option<String>,
    /// New owner (`agent:<name>` or `user`).
    #[serde(default)]
    pub owner: Option<String>,
    /// New project label (`""` clears it).
    #[serde(default)]
    pub project: Option<String>,
    /// Explicit ordering of task ids within this item.
    #[serde(default)]
    pub task_order: Option<Vec<TaskId>>,
}

/// `item_update`: update an item's editable fields (status is computed and never set by hand).
pub struct ItemUpdateTool;

#[async_trait::async_trait]
impl Tool for ItemUpdateTool {
    const NAME: &'static str = "item_update";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = ItemUpdateArgs;

    fn description(&self) -> String {
        "Update an item's editable fields (`name`, `outcome`, `owner`, `project`, `task_order`). \
         Item status is always computed from its tasks and cannot be set by hand."
            .into()
    }

    async fn call(&self, a: ItemUpdateArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let me = caller(&actor, &cx).await;
        let owner = match parse_flexible_owner(a.owner.as_deref()) {
            Ok(o) => o,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let patch = ItemPatch {
            name: a.name,
            outcome: a.outcome,
            owner,
            project: a.project,
            task_order: a.task_order,
        };
        let item = match flat(
            actor
                .ask(UpdateItem {
                    id: a.id,
                    patch,
                    actor: me,
                })
                .await,
        ) {
            Ok(it) => it,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let text = format!(
            "updated item {} — {} · status {}",
            item.id,
            item.name,
            item.status.as_str()
        );
        Ok(ToolOutput {
            structured: Some(serde_json::to_value(&item)?),
            ..ToolOutput::ok(text)
        })
    }
}

/// Single item status or list of item statuses for `item_list(status=...)`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ItemStatusFilterArg {
    /// One status (`"moving"`, `"in_review"`, `"waiting"`, `"blocked"`, `"ready"`, `"done"`).
    One(ItemStatus),
    /// Multiple statuses.
    Many(Vec<ItemStatus>),
}

impl ItemStatusFilterArg {
    fn into_vec(self) -> Vec<ItemStatus> {
        match self {
            Self::One(s) => vec![s],
            Self::Many(v) => v,
        }
    }
}

/// Arguments for [`ItemListTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemListArgs {
    /// Filter by project label.
    #[serde(default)]
    pub project: Option<String>,
    /// Filter by owner (`agent:<name>`, `user`, or bare agent name).
    #[serde(default)]
    pub owner: Option<String>,
    /// Filter by computed status (`moving` | `in_review` | `waiting` | `blocked` | `ready` | `done`).
    #[serde(default)]
    pub status: Option<ItemStatusFilterArg>,
    /// Pass `false` to hide closed (`done`) items.
    #[serde(default)]
    pub include_closed: Option<bool>,
}

/// `item_list`: list hydrated items with computed status, counts, waiting_on_you, depends_on, blocks, cross_item_edges, and tasks.
pub struct ItemListTool;

#[async_trait::async_trait]
impl Tool for ItemListTool {
    const NAME: &'static str = "item_list";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = ItemListArgs;

    fn description(&self) -> String {
        "List items (read-only) with computed status, task counts by state, `waiting_on_you` reviews and \
         decisions addressed to the user, derived `depends_on` / `blocks` item dependencies with counts, \
         `cross_item_edges` between items, and each item's ordered tasks. \
         Filter by `project`, `owner`, `status`, or `include_closed`."
            .into()
    }

    async fn call(&self, a: ItemListArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let owner = match parse_flexible_owner(a.owner.as_deref()) {
            Ok(o) => o.map(|o| o.to_string()),
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let filter = ItemFilter {
            project: a
                .project
                .map(|p| p.trim().to_owned())
                .filter(|p| !p.is_empty()),
            owner,
            status: a.status.map(ItemStatusFilterArg::into_vec),
            include_closed: a.include_closed,
        };
        let items = match flat(actor.ask(ListItems(filter)).await) {
            Ok(v) => v,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let text = if items.is_empty() {
            "no matching items".to_owned()
        } else {
            items
                .iter()
                .map(|it| {
                    let you = if it.waiting_on_you.is_empty() {
                        String::new()
                    } else {
                        format!(" · {} waiting on you", it.waiting_on_you.len())
                    };
                    let deps = if it.depends_on.is_empty() {
                        String::new()
                    } else {
                        let names = it
                            .depends_on
                            .iter()
                            .map(|d| format!("{} ({})", d.name, d.count))
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!(" · waiting on {names}")
                    };
                    let id_label = match &it.key {
                        Some(k) => format!("{k} ({})", it.id),
                        None => it.id.0.clone(),
                    };
                    format!(
                        "- {} [{}] {} ({} tasks{you}{deps}) — {}",
                        id_label,
                        it.status.as_str(),
                        it.name,
                        it.tasks.len(),
                        it.outcome
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let structured = serde_json::json!({
            "items": items,
            "count": items.len(),
        });
        Ok(ToolOutput {
            structured: Some(structured),
            ..ToolOutput::ok(text)
        })
    }
}

/// Arguments for [`ItemGetTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemGetArgs {
    /// Item id.
    pub id: ItemId,
}

/// `item_get`: read one hydrated item with ordered tasks, counts, waiting_on_you, depends_on, blocks, cross_item_edges, and events.
pub struct ItemGetTool;

#[async_trait::async_trait]
impl Tool for ItemGetTool {
    const NAME: &'static str = "item_get";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = ItemGetArgs;

    fn description(&self) -> String {
        "Read one item by id (read-only): returns its metadata, computed status, counts by state, \
         `waiting_on_you` reviews/decisions, derived `depends_on` / `blocks` item dependencies with counts, \
         `cross_item_edges`, ordered `tasks`, and item-level `events` (including task move events)."
            .into()
    }

    async fn call(&self, a: ItemGetArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let actor = actor()?;
        let item = match flat(actor.ask(GetItem(a.id)).await) {
            Ok(it) => it,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let text = serde_json::to_string_pretty(&item)?;
        Ok(ToolOutput {
            structured: Some(serde_json::to_value(&item)?),
            ..ToolOutput::ok(text)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_prompt_includes_item_filing_rule() {
        assert!(
            PROMPT.contains("three or more related tasks")
                && PROMPT.contains("item_create()")
                && PROMPT.contains("Upkeep"),
            "tasks PROMPT must include item filing guidance: {PROMPT}"
        );
    }

    #[test]
    fn tasks_prompt_includes_graph_filing_guidance() {
        let low = PROMPT.to_ascii_lowercase();
        assert!(
            low.contains("pick a graph when filing") && PROMPT.contains("graph_list for:"),
            "tasks PROMPT must include graph filing guidance (243 D): {PROMPT}"
        );
    }

    #[test]
    fn task_create_and_update_args_parse_graph_params_assign() {
        let c: TaskCreateArgs = serde_json::from_value(serde_json::json!({
            "title": "Build feature",
            "brief": "Implement it",
            "graph": "software-feature",
            "params": { "repo": "/tmp/repo", "base": "main" },
            "assign": { "reviewer": "rev-1", "builder": "agent:dev-1" }
        }))
        .unwrap();
        assert_eq!(c.graph.as_deref(), Some("software-feature"));
        assert_eq!(c.params.get("repo").map(String::as_str), Some("/tmp/repo"));
        let parsed = parse_assign(&c.assign).unwrap();
        assert_eq!(parsed.get("reviewer"), Some(&Owner::Agent("rev-1".into())));
        assert_eq!(parsed.get("builder"), Some(&Owner::Agent("dev-1".into())));

        let u: TaskUpdateArgs = serde_json::from_value(serde_json::json!({
            "id": "t1",
            "graph": "simple",
            "params": { "check": "just test" },
            "assign": { "reviewer": "agent:rev-1" }
        }))
        .unwrap();
        assert_eq!(u.graph.as_deref(), Some("simple"));
        assert_eq!(
            u.params
                .as_ref()
                .and_then(|p| p.get("check"))
                .map(String::as_str),
            Some("just test")
        );
        assert_eq!(
            u.assign
                .as_ref()
                .and_then(|a| a.get("reviewer"))
                .map(String::as_str),
            Some("agent:rev-1")
        );
    }

    #[test]
    fn task_create_defaults_to_backlog_and_refuses_other_states() {
        assert_eq!(create_state(None), Ok(TaskState::Backlog));
        assert_eq!(create_state(Some(TaskState::Todo)), Ok(TaskState::Todo));
        assert!(
            create_state(Some(TaskState::Doing))
                .unwrap_err()
                .contains("backlog or todo")
        );
        let a: TaskCreateArgs =
            serde_json::from_value(serde_json::json!({ "title": "t", "brief": "b" })).unwrap();
        assert_eq!(
            a.state, None,
            "the schema does not force a state; the default is backlog"
        );
    }

    #[test]
    fn task_update_args_take_parent_accent_and_blockers() {
        let args = |mut v: serde_json::Value| -> TaskUpdateArgs {
            v["id"] = "t1".into();
            serde_json::from_value(v).unwrap()
        };
        // parent: omitted / null leave it, "" clears it, an id sets it
        assert_eq!(args(serde_json::json!({})).parent, None);
        assert_eq!(args(serde_json::json!({ "parent": null })).parent, None);
        assert_eq!(
            args(serde_json::json!({ "parent": "" })).parent.as_deref(),
            Some("")
        );
        assert_eq!(
            args(serde_json::json!({ "parent": "p1" }))
                .parent
                .as_deref(),
            Some("p1")
        );
        // accent: a palette name or none
        assert_eq!(
            args(serde_json::json!({ "accent": "lapis" }))
                .accent
                .as_deref(),
            Some("lapis")
        );
        assert_eq!(parse_accent("none"), Ok(None));
        assert!(
            parse_accent("teal")
                .unwrap_err()
                .contains("ochre, carnelian")
        );
        // blockers: replaced whole
        assert_eq!(
            args(serde_json::json!({ "blockers": ["a", "b"] })).blockers,
            Some(vec!["a".to_owned(), "b".to_owned()])
        );
        let c: TaskCreateArgs = serde_json::from_value(
            serde_json::json!({ "title": "t", "brief": "", "parent": "p1", "accent": "plum" }),
        )
        .unwrap();
        assert_eq!(
            (c.parent.as_deref(), c.accent.as_deref()),
            (Some("p1"), Some("plum"))
        );
    }

    #[tokio::test]
    async fn read_tools_show_parent_children_and_accent_and_updates_reach_the_ledger() {
        use kameo::actor::Spawn;
        let mut r = crate::ledger::tests::rig().await;
        let epic = r.task("user").await;
        let a = r.task("user").await;
        let b = r.task("user").await;
        let actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        let update = async |id: &TaskId, patch: TaskPatch| {
            flat(
                actor
                    .ask(UpdateTask {
                        id: id.clone(),
                        patch,
                        actor: "user".into(),
                        session: None,
                    })
                    .await,
            )
        };
        for c in [&a, &b] {
            update(
                &c.id,
                TaskPatch {
                    parent: Some(epic.id.0.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        update(
            &a.id,
            TaskPatch {
                state: Some(TaskState::Cancelled),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let epic = update(
            &epic.id,
            TaskPatch {
                accent: Some("lapis".into()),
                title: Some("E3 ship".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        // a cancelled child does not count
        assert_eq!(
            hierarchy_of(&actor, &epic).await,
            "children 0 of 1 done · accent lapis"
        );
        let b2 = flat(actor.ask(GetTask(b.id.clone())).await).unwrap();
        assert_eq!(
            hierarchy_of(&actor, &b2).await,
            format!("parent {} \"E3 ship\"", epic.id)
        );
        // a cycle and an unknown accent are refused; "" clears the parent
        let e = update(
            &epic.id,
            TaskPatch {
                parent: Some(b.id.0.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(e.contains("its own ancestor"), "{e}");
        assert!(
            update(
                &b.id,
                TaskPatch {
                    accent: Some("teal".into()),
                    ..Default::default()
                }
            )
            .await
            .is_err()
        );
        let b3 = update(
            &b.id,
            TaskPatch {
                parent: Some(String::new()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(hierarchy_of(&actor, &b3).await, "");
    }
}

#[cfg(test)]
mod review_gate_tests {
    use kameo::actor::Spawn;

    use super::*;
    use crate::ledger::tests::{board, rig};
    use crate::{GetPacket, ListPackets};

    fn code_pointer() -> Pointer {
        Pointer {
            kind: packet::PointerKind::Code,
            ref_: "src/x.rs#L1-L2".into(),
            title: "the fix".into(),
            note: None,
            text: Some("a\nb".into()),
            root: None,
        }
    }

    /// 101 D1/R1/R2 at the tool boundary: a hand-over whose effective reviewer is
    /// the user needs a summary and a board with the review skeleton (refused
    /// before any write); an agent reviewer needs nothing; the packet is stored
    /// (and replaced) once the task is in review; `GetPacket` answers by key.
    #[tokio::test]
    async fn review_gate_enforces_the_user_audience() {
        let mut r = rig().await;
        let ops = r.task("agent:ops").await; // ops reports to lead
        r.ledger
            .checkout(&ops.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        let lead = r.task("agent:lead").await; // lead reports to the user
        r.ledger
            .checkout(&lead.id, "s-lead", "agent:lead")
            .await
            .unwrap();
        let actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });

        // task_move {state: review}: the effective reviewer decides.
        let e = review_gate(
            &actor,
            &lead.id,
            None,
            None,
            None,
            None,
            None,
            vec![],
            None,
            None,
            "agent:lead",
        )
        .await
        .unwrap_err();
        assert!(e.contains("needs a `board`"), "{e}");
        assert_eq!(
            flat(actor.ask(GetTask(lead.id.clone())).await)
                .unwrap()
                .state,
            TaskState::Doing,
            "nothing written"
        );
        let e = review_gate(
            &actor,
            &lead.id,
            None,
            Some("done".into()),
            None,
            None,
            None,
            vec![],
            None,
            None,
            "agent:lead",
        )
        .await
        .unwrap_err();
        assert!(
            e.contains("needs a `board`") && e.contains("`## What was done`"),
            "summary alone is not enough: {e}"
        );
        assert!(
            review_gate(
                &actor,
                &ops.id,
                None,
                None,
                None,
                None,
                None,
                vec![],
                None,
                None,
                "agent:ops"
            )
            .await
            .unwrap()
            .is_none(),
            "agent reviewer, nothing given: no packet"
        );
        // task_update {disposition: review {reviewer: user}} names the user outright.
        let e = review_gate(
            &actor,
            &ops.id,
            Some(Owner::User),
            None,
            None,
            None,
            None,
            vec![],
            None,
            None,
            "agent:ops",
        )
        .await
        .unwrap_err();
        assert!(e.contains("`board`"), "{e}");
        // caps apply to every audience
        let e = review_gate(
            &actor,
            &ops.id,
            None,
            Some("x".repeat(packet::SUMMARY_MAX + 1)),
            None,
            None,
            None,
            vec![],
            None,
            None,
            "agent:ops",
        )
        .await
        .unwrap_err();
        assert!(e.contains("`summary`") && e.contains("16 KiB"), "{e}");
        // R2 through the actor: the board must exist, be a board, and open with the review skeleton
        board(&r.thread, "rb-bad", &["What was done", "The picture"]);
        for (b, want) in [
            ("nope", "board `nope` does not exist"),
            (
                "rb-bad",
                "board `rb-bad`: section 2 of a review board must be `## Why it matters to you`",
            ),
        ] {
            let e = review_gate(
                &actor,
                &lead.id,
                None,
                Some("done".into()),
                Some(b.into()),
                None,
                None,
                vec![],
                None,
                None,
                "agent:lead",
            )
            .await
            .unwrap_err();
            assert!(e.starts_with(want), "{e}");
        }
        assert_eq!(
            flat(actor.ask(GetTask(lead.id.clone())).await)
                .unwrap()
                .state,
            TaskState::Doing,
            "nothing written"
        );
        board(&r.thread, "rb", &packet::REVIEW_SECTIONS);

        // the happy path: gate, move, store; then replace
        let key = packet::review_key(&lead.id);
        for summary in ["first", "second"] {
            let rp = review_gate(
                &actor,
                &lead.id,
                None,
                Some(summary.into()),
                Some("rb".into()),
                Some(vec![code_pointer()]),
                None,
                vec![],
                None,
                None,
                "agent:lead",
            )
            .await
            .unwrap()
            .expect("a packet for the user");
            assert_eq!(rp.board.as_deref(), Some("rb"));
            if summary == "first" {
                let t = flat(
                    actor
                        .ask(MoveTask {
                            id: lead.id.clone(),
                            state: TaskState::Review,
                            note: None,
                            done_because: None,
                            next: None,
                            actor: "agent:lead".into(),
                            session: Some("s-lead".into()),
                        })
                        .await,
                )
                .unwrap();
                assert_eq!(
                    (t.state, t.reviewer),
                    (TaskState::Review, Some(Owner::User))
                );
            }
            flat(actor.ask(rp).await).unwrap();
            let p = flat(actor.ask(GetPacket(key.clone())).await)
                .unwrap()
                .expect("stored");
            assert_eq!(
                (p.summary.as_str(), p.board.as_deref(), p.pointers.len()),
                (summary, Some("rb"), 1)
            );
        }
        assert_eq!(
            flat(
                actor
                    .ask(ListPackets(vec![lead.id.clone(), ops.id.clone()]))
                    .await
            )
            .unwrap()
            .len(),
            1,
            "replaced, one row"
        );
        assert_eq!(
            flat(actor.ask(GetPacket("review:nope".into())).await).unwrap(),
            None
        );
        let doc = lead.thread.clone().unwrap();
        assert_eq!(
            r.thread.0.lock().unwrap()[&doc]
                .iter()
                .filter(|b| b.contains("**review requested**"))
                .count(),
            2
        );
    }

    /// 101 D2: `options` takes bare labels and `{label, description}`; the schema still generates.
    #[test]
    fn escalate_options_take_both_shapes() {
        let a: EscalateArgs = serde_json::from_value(serde_json::json!({
            "task": "t", "question": "q",
            "options": ["yes", {"label": "no", "description": "later"}],
            "recommended": 1
        }))
        .unwrap();
        let opts: Vec<PacketOption> = a.options.into_iter().map(Into::into).collect();
        assert_eq!(opts[0].label, "yes");
        assert_eq!(opts[0].description, None);
        assert_eq!(opts[1].description.as_deref(), Some("later"));
        assert!(a.pointers.is_empty() && a.summary.is_none());
        assert!(a.recommendation.is_none() && a.items.is_empty());
        let schema = serde_json::to_value(schemars::schema_for!(EscalateArgs)).unwrap();
        assert!(schema.to_string().contains("description"));
        // 103: a forward and a bundle parse; an item needs only `id` and `title`
        let a: EscalateArgs = serde_json::from_value(serde_json::json!({
            "task": "t", "question": "",
            "recommendation": {"text": "approve"},
            "items": [{"id": "a-rec", "title": "A record", "options": [{"label": "add"}], "recommended": 0},
                      {"id": "mx", "title": "MX"}]
        }))
        .unwrap();
        assert_eq!(a.recommendation.unwrap().option, None);
        assert_eq!(a.items[0].options[0].label, "add");
        assert_eq!(
            (a.items[1].recommended, a.items[1].options.len()),
            (None, 0)
        );
    }

    #[tokio::test]
    async fn task_get_reads_without_mutating_and_filters_since_ms() {
        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        struct UnregisterGuard;
        impl Drop for UnregisterGuard {
            fn drop(&mut self) {
                let mut reg = kameo::registry::ACTOR_REGISTRY
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                reg.remove(crate::TASKS_ACTOR);
                reg.remove(::tools::REGISTRY_ACTOR);
                reg.remove(::tools::APPROVAL_ACTOR);
                reg.remove(::tools::ASK_ACTOR);
                reg.remove(::tools::JOBS_ACTOR);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let mut r = rig().await;
        let parent = r.task("agent:lead").await;
        let blocker = r.task("agent:lead").await;
        let child = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "inspect me".into(),
                    brief: "brief body".into(),
                    owner: Owner::Agent("ops".into()),
                    reviewer: None,
                    parent: Some(parent.id.clone()),
                    project: Some("ops".into()),
                    where_: None,
                    harness: None,
                    external: vec![],
                    done_when: Some("verified".into()),
                    attachments: vec![],
                    priority: None,
                    blockers: vec![blocker.id.0.clone()],
                    accent: None,
                    why: None,
                    item: None,
                    graph: None,
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        r.tick(1_000);
        let t1_ms = (r.ledger.clock)();
        r.ledger
            .comment(
                &child.id,
                "first comment before cutoff",
                false,
                "user",
                None,
            )
            .await
            .unwrap();
        r.tick(5_000);
        let t2_ms = (r.ledger.clock)();
        r.ledger
            .comment(
                &child.id,
                "second comment after cutoff",
                false,
                "user",
                None,
            )
            .await
            .unwrap();
        let before = r.ledger.get(&child.id).await.unwrap();

        let _guard = UnregisterGuard;
        let tasks_actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        tasks_actor.register(crate::TASKS_ACTOR).unwrap();
        let reg = ::tools::registry::start(&rt).await.unwrap();
        crate::tools::register(&reg).await;

        let specs = reg.ask(::tools::ListTools(None)).await.unwrap();
        let spec = specs
            .iter()
            .find(|s| s.name == "task_get")
            .expect("task_get must be registered in ToolRegistry");
        assert_eq!(spec.risk, Risk::ReadOnly);

        let session = runtime::SessionId::new();
        let full = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "c1".into(),
                name: "task_get".into(),
                args: serde_json::json!({ "id": child.id }),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!full.is_error, "task_get failed: {}", full.content);
        assert!(full.content.contains("inspect me"), "{}", full.content);
        assert!(
            full.content.contains("--- hierarchy ---"),
            "{}",
            full.content
        );
        assert!(full.content.contains(&parent.id.0), "{}", full.content);
        assert!(full.content.contains(&blocker.id.0), "{}", full.content);
        assert!(full.content.contains("--- thread ---"), "{}", full.content);
        assert!(
            full.content.contains("first comment before cutoff"),
            "{}",
            full.content
        );
        assert!(
            full.content.contains("second comment after cutoff"),
            "{}",
            full.content
        );

        let after = flat(tasks_actor.ask(GetTask(child.id.clone())).await).unwrap();
        assert_eq!(after.state, before.state);
        assert_eq!(after.updated_ms, before.updated_ms);
        assert_eq!(after.checkout, None);

        let filtered = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "c2".into(),
                name: "task_get".into(),
                args: serde_json::json!({ "id": child.id, "since_ms": t2_ms }),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(
            !filtered.is_error,
            "task_get(since_ms) failed: {}",
            filtered.content
        );
        assert!(
            !filtered.content.contains("first comment before cutoff"),
            "older comment (at {t1_ms}) must be excluded by since_ms={t2_ms}: {}",
            filtered.content
        );
        assert!(
            filtered.content.contains("second comment after cutoff"),
            "newer comment (at {t2_ms}) must be included: {}",
            filtered.content
        );

        tasks_actor.kill();
        reg.kill();
    }

    /// Item A: a desk's own `task_note` (both `progress: true` and `progress: false`,
    /// even mentioning its own name) through the real `ToolRegistry` + `CallerOf`
    /// actor derivation never wakes the owner desk.
    #[tokio::test]
    async fn task_note_from_owner_desk_never_wakes_owner() {
        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        struct UnregisterGuard;
        impl Drop for UnregisterGuard {
            fn drop(&mut self) {
                let mut reg = kameo::registry::ACTOR_REGISTRY
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                reg.remove(crate::TASKS_ACTOR);
                reg.remove(::tools::REGISTRY_ACTOR);
                reg.remove(::tools::APPROVAL_ACTOR);
                reg.remove(::tools::ASK_ACTOR);
                reg.remove(::tools::JOBS_ACTOR);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let cfg = figment::Figment::new()
            .merge(("tools.approvals", false))
            .merge(("tools.login_path", false));
        let rt = runtime::Runtime::new(cfg, dir.path().to_path_buf());
        let mut r = rig().await;
        let desk_session = runtime::SessionId::new();
        let mut router = crate::ledger::tests::MemRouter::default();
        router.managers.insert("backend-c".into(), "lead".into());
        router
            .sessions
            .insert(desk_session.to_string(), "backend-c".into());
        router
            .desks
            .lock()
            .unwrap()
            .insert("backend-c".into(), desk_session.to_string());
        r.ledger.router = Some(Arc::new(router));

        let task = r.task("agent:backend-c").await;
        // Dispatch and clear the initial `assigned` wake, then check out from the desk session.
        let initial = r.ledger.dispatch().await.unwrap();
        assert_eq!(initial.len(), 1);
        r.ledger
            .delivered(&initial[0].wake, Some(&desk_session.to_string()))
            .await
            .unwrap();
        r.ledger.finish_wake(&initial[0].wake).await.unwrap();
        r.ledger
            .checkout(&task.id, &desk_session.to_string(), "agent:backend-c")
            .await
            .unwrap();
        assert!(r.ledger.wakes().await.unwrap().is_empty());

        let store = r.ledger.store.clone();
        let _guard = UnregisterGuard;
        let tasks_actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        tasks_actor.register(crate::TASKS_ACTOR).unwrap();
        let reg = ::tools::registry::start(&rt).await.unwrap();
        crate::tools::register(&reg).await;

        // 1. Progress note from owner desk session -> no wake for owner.
        let prog = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "n1".into(),
                name: "task_note".into(),
                args: serde_json::json!({
                    "id": task.id,
                    "text": "backend-c finished phase 1",
                    "progress": true
                }),
                session: desk_session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(
            !prog.is_error,
            "progress task_note failed: {}",
            prog.content
        );
        let wakes_after_progress = store.wakes().await.unwrap();
        assert!(
            wakes_after_progress.is_empty(),
            "owner's progress note must never wake owner: {wakes_after_progress:?}"
        );

        // 2. Non-progress comment from owner desk session (even mentioning itself) -> no wake for owner.
        let cmt = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "n2".into(),
                name: "task_note".into(),
                args: serde_json::json!({
                    "id": task.id,
                    "text": "backend-c status update without progress flag",
                    "progress": false
                }),
                session: desk_session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!cmt.is_error, "comment task_note failed: {}", cmt.content);
        let wakes_after_comment = store.wakes().await.unwrap();
        assert!(
            wakes_after_comment.is_empty(),
            "owner's non-progress comment must never wake owner: {wakes_after_comment:?}"
        );

        // Verify actor derivation produced exact `agent:backend-c` on both events.
        let events = store.events(&task.id).await.unwrap();
        let note_actors: Vec<(&str, &str)> = events
            .iter()
            .filter(|e| matches!(e.field.as_str(), "note" | "comment"))
            .map(|e| (e.field.as_str(), e.actor.as_str()))
            .collect();
        assert_eq!(
            note_actors,
            vec![("note", "agent:backend-c"), ("comment", "agent:backend-c")]
        );

        // 3. `task_update` (continuing / disposition path) from owner desk -> no Comment wake.
        let upd = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "u1".into(),
                name: "task_update".into(),
                args: serde_json::json!({
                    "id": task.id,
                    "title": "updated by desk",
                    "disposition": { "type": "continuing", "by": "next turn" }
                }),
                session: desk_session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!upd.is_error, "task_update failed: {}", upd.content);
        let wakes_after_update = store.wakes().await.unwrap();
        assert!(
            wakes_after_update.is_empty(),
            "owner's task_update must not raise a wake: {wakes_after_update:?}"
        );

        tasks_actor.kill();
        reg.kill();
    }
}

#[cfg(test)]
mod task_list_events_tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use kameo::actor::Spawn;

    use super::*;
    use crate::ledger::tests::{MemRouter, rig};
    use crate::types::TaskEvent;

    struct UnregisterGuard;
    impl Drop for UnregisterGuard {
        fn drop(&mut self) {
            let mut reg = kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            reg.remove(crate::TASKS_ACTOR);
            reg.remove(::tools::REGISTRY_ACTOR);
            reg.remove(::tools::APPROVAL_ACTOR);
            reg.remove(::tools::ASK_ACTOR);
            reg.remove(::tools::JOBS_ACTOR);
        }
    }

    async fn invoke(
        reg: &ActorRef<::tools::ToolRegistry>,
        id: &str,
        name: &str,
        args: serde_json::Value,
        session: runtime::SessionId,
    ) -> ::tools::ToolOutput {
        reg.ask(::tools::Invoke(::tools::ToolCall {
            id: id.into(),
            name: name.into(),
            args,
            session,
            quiet: true,
        }))
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn task_list_filters_by_project_state_owner_parent() {
        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let r = rig().await;

        let epic = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "Alpha Epic".into(),
                    brief: "parent brief".into(),
                    owner: Owner::Agent("lead".into()),
                    reviewer: Some(Owner::User),
                    parent: None,
                    project: Some("alpha".into()),
                    where_: None,
                    harness: None,
                    external: vec![],
                    done_when: Some("epic done".into()),
                    attachments: vec![],
                    priority: None,
                    blockers: vec![],
                    accent: None,
                    why: None,
                    item: None,
                    graph: None,
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        r.tick(1_000);

        let blocker = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "Alpha Blocker".into(),
                    brief: "blocks child".into(),
                    owner: Owner::Agent("lead".into()),
                    reviewer: Some(Owner::User),
                    parent: None,
                    project: Some("alpha".into()),
                    where_: None,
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
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        r.tick(1_000);

        let tricky_brief = "line1\u{0001}\tcol2\nline2 café→ü 🚀 \"quoted\" \\slash";
        let child = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "Alpha Child".into(),
                    brief: tricky_brief.into(),
                    owner: Owner::Agent("ops".into()),
                    reviewer: Some(Owner::Agent("lead".into())),
                    parent: Some(epic.id.clone()),
                    project: Some("alpha".into()),
                    where_: None,
                    harness: None,
                    external: vec![],
                    done_when: Some("all checks pass".into()),
                    attachments: vec![],
                    priority: None,
                    blockers: vec![blocker.id.0.clone()],
                    accent: None,
                    why: None,
                    item: None,
                    graph: None,
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        // Open blocker starts `child` in `blocked`.
        assert_eq!(child.state, TaskState::Blocked);
        r.tick(1_000);

        let alpha_backlog = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Backlog,
                    title: "Alpha Backlog".into(),
                    brief: "not started".into(),
                    owner: Owner::Agent("ops".into()),
                    reviewer: Some(Owner::Agent("lead".into())),
                    parent: None,
                    project: Some("alpha".into()),
                    where_: None,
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
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        r.tick(1_000);

        let beta_task = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "Beta Task".into(),
                    brief: "other project".into(),
                    owner: Owner::User,
                    reviewer: Some(Owner::User),
                    parent: None,
                    project: Some("beta".into()),
                    where_: None,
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
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();

        let user_session = runtime::SessionId::new();
        r.router
            .owner_sessions
            .lock()
            .unwrap()
            .insert(user_session.to_string());

        let _guard = UnregisterGuard;
        let tasks_actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        tasks_actor.register(crate::TASKS_ACTOR).unwrap();
        let reg = ::tools::registry::start(&rt).await.unwrap();
        crate::tools::register(&reg).await;

        let specs = reg.ask(::tools::ListTools(None)).await.unwrap();
        let spec = specs
            .iter()
            .find(|s| s.name == "task_list")
            .expect("task_list must be registered in ToolRegistry");
        assert_eq!(spec.risk, Risk::ReadOnly);

        // Filter by project + state list: must return child, blocker, epic (updated desc), not backlog or beta.
        let out = invoke(
            &reg,
            "tl1",
            "task_list",
            serde_json::json!({
                "project": "alpha",
                "state": ["todo", "blocked"]
            }),
            user_session,
        )
        .await;
        assert!(!out.is_error, "task_list failed: {}", out.content);
        let structured = out
            .structured
            .expect("task_list must return structured JSON");
        let serialized = serde_json::to_string(&structured).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&serialized).unwrap();
        let rows = parsed["tasks"].as_array().expect("tasks array");
        let ids: Vec<&str> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
        assert_eq!(
            ids,
            vec![
                child.id.0.as_str(),
                blocker.id.0.as_str(),
                epic.id.0.as_str()
            ],
            "ordered by updated_ms desc and filtered by project+state list; got {ids:?}"
        );
        assert!(!ids.contains(&alpha_backlog.id.0.as_str()));
        assert!(!ids.contains(&beta_task.id.0.as_str()));

        let child_row = &rows[0];
        assert_eq!(child_row["id"], child.id.0);
        assert_eq!(child_row["title"], "Alpha Child");
        assert_eq!(child_row["state"], "blocked");
        assert_eq!(child_row["owner"], "agent:ops");
        assert_eq!(child_row["reviewer"], "agent:lead");
        assert_eq!(child_row["project"], "alpha");
        assert_eq!(child_row["parent"], epic.id.0);
        assert_eq!(child_row["blockers"], serde_json::json!([blocker.id.0]));
        assert_eq!(child_row["priority"], "medium");
        assert_eq!(child_row["done_when"], "all checks pass");
        assert!(child_row["created_ms"].is_u64());
        assert!(child_row["updated_ms"].is_u64());
        assert_eq!(
            child_row["brief"].as_str(),
            Some(tricky_brief),
            "brief with control chars and multi-byte text must round-trip cleanly"
        );

        // Filter by bare owner name and state as single string.
        let out_owner = invoke(
            &reg,
            "tl2",
            "task_list",
            serde_json::json!({ "owner": "ops", "state": "backlog" }),
            user_session,
        )
        .await;
        assert!(!out_owner.is_error, "{}", out_owner.content);
        let owner_rows = out_owner.structured.unwrap()["tasks"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(owner_rows.len(), 1);
        assert_eq!(owner_rows[0]["id"], alpha_backlog.id.0);

        // Filter by parent full id + reviewer bare name.
        let out_parent = invoke(
            &reg,
            "tl3",
            "task_list",
            serde_json::json!({ "parent": epic.id.0, "reviewer": "lead" }),
            user_session,
        )
        .await;
        assert!(!out_parent.is_error, "{}", out_parent.content);
        let parent_rows = out_parent.structured.unwrap()["tasks"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(parent_rows.len(), 1);
        assert_eq!(parent_rows[0]["id"], child.id.0);

        // `fields` restricts columns, always keeping `id`.
        let out_fields = invoke(
            &reg,
            "tl4",
            "task_list",
            serde_json::json!({ "parent": epic.id.0, "fields": ["title", "state"] }),
            user_session,
        )
        .await;
        assert!(!out_fields.is_error, "{}", out_fields.content);
        let obj = out_fields.structured.unwrap()["tasks"][0]
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(
            obj.get("id").and_then(|v| v.as_str()),
            Some(child.id.0.as_str())
        );
        assert_eq!(
            obj.get("title").and_then(|v| v.as_str()),
            Some("Alpha Child")
        );
        assert_eq!(obj.get("state").and_then(|v| v.as_str()), Some("blocked"));
        assert!(!obj.contains_key("brief"));
        assert!(!obj.contains_key("done_when"));

        // `limit` truncates and reports `truncated: true`.
        let out_lim = invoke(
            &reg,
            "tl5",
            "task_list",
            serde_json::json!({ "limit": 2 }),
            user_session,
        )
        .await;
        assert!(!out_lim.is_error, "{}", out_lim.content);
        let lim_s = out_lim.structured.unwrap();
        assert_eq!(lim_s["tasks"].as_array().unwrap().len(), 2);
        assert_eq!(lim_s["truncated"], true);
        assert!(out_lim.content.contains("truncated"), "{}", out_lim.content);

        tasks_actor.kill();
        reg.kill();
    }

    #[tokio::test]
    async fn task_events_returns_full_comment_text() {
        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let r = rig().await;

        let t_a1 = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "Alpha One".into(),
                    brief: "b1".into(),
                    owner: Owner::Agent("ops".into()),
                    reviewer: None,
                    parent: None,
                    project: Some("alpha".into()),
                    where_: None,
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
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        let t_a2 = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "Alpha Two".into(),
                    brief: "b2".into(),
                    owner: Owner::Agent("lead".into()),
                    reviewer: None,
                    parent: None,
                    project: Some("alpha".into()),
                    where_: None,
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
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        let t_b1 = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "Beta One".into(),
                    brief: "b3".into(),
                    owner: Owner::Agent("ops".into()),
                    reviewer: None,
                    parent: None,
                    project: Some("beta".into()),
                    where_: None,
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
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();

        r.tick(1_000);
        r.ledger
            .comment(&t_a1.id, "early comment before cutoff", false, "user", None)
            .await
            .unwrap();

        r.tick(5_000);
        let cutoff_ms = (r.ledger.clock)();
        let long_comment = format!(
            "Header café→ü 🚀\n{}\nTail end marker",
            "αβγδεζηθικ ".repeat(30)
        );
        assert!(
            long_comment.chars().count() >= 300,
            "test comment must be >= 300 chars"
        );
        r.ledger
            .comment(&t_a1.id, &long_comment, false, "user", None)
            .await
            .unwrap();

        r.tick(1_000);
        let long_note = format!("Progress note {}", "1234567890".repeat(15));
        r.ledger
            .comment(&t_a1.id, &long_note, true, "agent:ops", None)
            .await
            .unwrap();

        r.tick(1_000);
        r.ledger
            .comment(&t_a2.id, "second task alpha comment", false, "user", None)
            .await
            .unwrap();

        r.tick(1_000);
        // Simulate a legacy pre-0012 comment event with only an 80-char snippet in task_events.
        let legacy_at = (r.ledger.clock)();
        r.ledger
            .store
            .add_event(
                &t_a2.id,
                &TaskEvent {
                    at_ms: legacy_at,
                    actor: "user".into(),
                    session: None,
                    field: "comment".into(),
                    before: None,
                    after: Some("legacy 80-char snippet without thread entry".into()),
                },
            )
            .await
            .unwrap();

        r.tick(1_000);
        r.ledger
            .comment(&t_b1.id, "beta project comment", false, "user", None)
            .await
            .unwrap();

        let user_session = runtime::SessionId::new();
        r.router
            .owner_sessions
            .lock()
            .unwrap()
            .insert(user_session.to_string());

        let _guard = UnregisterGuard;
        let tasks_actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        tasks_actor.register(crate::TASKS_ACTOR).unwrap();
        let reg = ::tools::registry::start(&rt).await.unwrap();
        crate::tools::register(&reg).await;

        let specs = reg.ask(::tools::ListTools(None)).await.unwrap();
        let spec = specs
            .iter()
            .find(|s| s.name == "task_events")
            .expect("task_events must be registered in ToolRegistry");
        assert_eq!(spec.risk, Risk::ReadOnly);

        // Single task with since_ms: early comment excluded, full 300+ char multi-byte comment returned whole.
        let out_task = invoke(
            &reg,
            "te1",
            "task_events",
            serde_json::json!({
                "task": t_a1.id.0,
                "since_ms": cutoff_ms
            }),
            user_session,
        )
        .await;
        assert!(
            !out_task.is_error,
            "task_events failed: {}",
            out_task.content
        );
        let s = out_task
            .structured
            .expect("task_events must return structured JSON");
        let events = s["events"].as_array().expect("events array");
        assert!(
            events
                .iter()
                .all(|e| e["text"].as_str() != Some("early comment before cutoff")),
            "early comment must be filtered out by since_ms"
        );
        let comment_ev = events
            .iter()
            .find(|e| e["kind"] == "comment")
            .expect("full comment event must be present");
        assert_eq!(comment_ev["task_id"], t_a1.id.0);
        assert_eq!(comment_ev["actor"], "user");
        assert_eq!(
            comment_ev["text"].as_str(),
            Some(long_comment.as_str()),
            "300-char multi-byte comment must come back whole, not truncated to 80 chars"
        );
        assert_eq!(comment_ev["truncated"], false);

        let note_ev = events
            .iter()
            .find(|e| e["kind"] == "note")
            .expect("full note event must be present");
        assert_eq!(note_ev["text"].as_str(), Some(long_note.as_str()));
        assert_eq!(note_ev["truncated"], false);

        // Project scope collects events from both alpha tasks (not beta), ordered by at_ms asc,
        // and flags legacy comment without thread entry as truncated: true.
        let out_proj = invoke(
            &reg,
            "te2",
            "task_events",
            serde_json::json!({
                "project": "alpha",
                "since_ms": cutoff_ms,
                "kinds": ["comment"]
            }),
            user_session,
        )
        .await;
        assert!(!out_proj.is_error, "{}", out_proj.content);
        let proj_events = out_proj.structured.unwrap()["events"]
            .as_array()
            .unwrap()
            .clone();
        let proj_task_ids: HashSet<&str> = proj_events
            .iter()
            .map(|e| e["task_id"].as_str().unwrap())
            .collect();
        assert!(proj_task_ids.contains(t_a1.id.0.as_str()));
        assert!(proj_task_ids.contains(t_a2.id.0.as_str()));
        assert!(!proj_task_ids.contains(t_b1.id.0.as_str()));
        // Verify ascending at_ms order.
        let times: Vec<u64> = proj_events
            .iter()
            .map(|e| e["at_ms"].as_u64().unwrap())
            .collect();
        assert!(
            times.windows(2).all(|w| w[0] <= w[1]),
            "must be ordered by at_ms asc: {times:?}"
        );
        let legacy_ev = proj_events
            .iter()
            .find(|e| e["text"] == "legacy 80-char snippet without thread entry")
            .expect("legacy comment event must be present");
        assert_eq!(legacy_ev["truncated"], true);

        // Exactly one of task/project required.
        let err_neither = invoke(
            &reg,
            "te3",
            "task_events",
            serde_json::json!({}),
            user_session,
        )
        .await;
        assert!(err_neither.is_error);
        let err_both = invoke(
            &reg,
            "te4",
            "task_events",
            serde_json::json!({ "task": t_a1.id.0, "project": "alpha" }),
            user_session,
        )
        .await;
        assert!(err_both.is_error);

        tasks_actor.kill();
        reg.kill();
    }

    #[tokio::test]
    async fn task_list_respects_reporting_line() {
        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let mut r = rig().await;

        let sess_user = runtime::SessionId::new();
        let sess_theuth = runtime::SessionId::new();
        let sess_eng_mgr = runtime::SessionId::new();
        let sess_alice = runtime::SessionId::new();
        let sess_bob = runtime::SessionId::new();
        let sess_charlie = runtime::SessionId::new();

        // Hierarchy: bob -> alice -> eng_mgr -> user; charlie -> sales_mgr -> user.
        let mut router = MemRouter::default();
        router
            .owner_sessions
            .lock()
            .unwrap()
            .insert(sess_user.to_string());
        router.managers.insert("bob".into(), "alice".into());
        router.managers.insert("alice".into(), "eng_mgr".into());
        router.managers.insert("charlie".into(), "sales_mgr".into());
        router
            .sessions
            .insert(sess_theuth.to_string(), "theuth".into());
        router
            .sessions
            .insert(sess_eng_mgr.to_string(), "eng_mgr".into());
        router
            .sessions
            .insert(sess_alice.to_string(), "alice".into());
        router.sessions.insert(sess_bob.to_string(), "bob".into());
        router
            .sessions
            .insert(sess_charlie.to_string(), "charlie".into());
        r.ledger.router = Some(Arc::new(router));

        let mk = |title: &str, owner: Owner, reviewer: Option<Owner>| TaskCreate {
            state: TaskState::Todo,
            title: title.into(),
            brief: "b".into(),
            owner,
            reviewer,
            parent: None,
            project: Some("org".into()),
            where_: None,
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
            params: Default::default(),
            assign: Default::default(),
        };

        let t_bob = r
            .ledger
            .create(
                mk("Bob task", Owner::Agent("bob".into()), None),
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        let t_alice = r
            .ledger
            .create(
                mk("Alice task", Owner::Agent("alice".into()), None),
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        let t_charlie = r
            .ledger
            .create(
                mk("Charlie task", Owner::Agent("charlie".into()), None),
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        let t_reviewed_by_bob = r
            .ledger
            .create(
                mk(
                    "Charlie task reviewed by Bob",
                    Owner::Agent("charlie".into()),
                    Some(Owner::Agent("bob".into())),
                ),
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        let t_user = r
            .ledger
            .create(
                mk("User task", Owner::User, Some(Owner::User)),
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();

        let _guard = UnregisterGuard;
        let tasks_actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        tasks_actor.register(crate::TASKS_ACTOR).unwrap();
        let reg = ::tools::registry::start(&rt).await.unwrap();
        crate::tools::register(&reg).await;

        let list_ids = async |call_id: &str, session: runtime::SessionId| -> HashSet<String> {
            let out = invoke(&reg, call_id, "task_list", serde_json::json!({}), session).await;
            assert!(
                !out.is_error,
                "task_list failed for {call_id}: {}",
                out.content
            );
            out.structured.unwrap()["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["id"].as_str().unwrap().to_owned())
                .collect()
        };

        let all: HashSet<String> = [
            t_bob.id.0.clone(),
            t_alice.id.0.clone(),
            t_charlie.id.0.clone(),
            t_reviewed_by_bob.id.0.clone(),
            t_user.id.0.clone(),
        ]
        .into_iter()
        .collect();

        assert_eq!(list_ids("v_user", sess_user).await, all, "user sees all");
        assert_eq!(
            list_ids("v_theuth", sess_theuth).await,
            all,
            "theuth sees all"
        );

        // eng_mgr sees direct report (alice), transitive report (bob), and task reviewed by bob; not charlie or user.
        let eng_expected: HashSet<String> = [
            t_bob.id.0.clone(),
            t_alice.id.0.clone(),
            t_reviewed_by_bob.id.0.clone(),
        ]
        .into_iter()
        .collect();
        assert_eq!(list_ids("v_eng_mgr", sess_eng_mgr).await, eng_expected);
        assert_eq!(list_ids("v_alice", sess_alice).await, eng_expected);

        // bob sees own task and task it reviews, not alice/charlie/user.
        let bob_expected: HashSet<String> = [t_bob.id.0.clone(), t_reviewed_by_bob.id.0.clone()]
            .into_iter()
            .collect();
        assert_eq!(list_ids("v_bob", sess_bob).await, bob_expected);

        // charlie is outside eng line: sees only its own tasks, never bob/alice/user.
        let charlie_expected: HashSet<String> =
            [t_charlie.id.0.clone(), t_reviewed_by_bob.id.0.clone()]
                .into_iter()
                .collect();
        assert_eq!(list_ids("v_charlie", sess_charlie).await, charlie_expected);

        // task_events also enforces reporting line.
        let ev_denied = invoke(
            &reg,
            "ev_charlie",
            "task_events",
            serde_json::json!({ "task": t_bob.id.0 }),
            sess_charlie,
        )
        .await;
        assert!(
            ev_denied.is_error,
            "charlie must not read bob's task events"
        );

        let ev_mgr = invoke(
            &reg,
            "ev_mgr",
            "task_events",
            serde_json::json!({ "task": t_bob.id.0 }),
            sess_eng_mgr,
        )
        .await;
        assert!(
            !ev_mgr.is_error,
            "eng_mgr must read transitive report bob's task events: {}",
            ev_mgr.content
        );

        tasks_actor.kill();
        reg.kill();
    }

    /// An unknown / unlinked session (not in roster, not an owner chat) must
    /// fail closed to `unknown:<session>` and be refused every owner-only
    /// action through the real `ToolRegistry` + `CallerOf` boundary.
    #[tokio::test]
    async fn unknown_session_cannot_act_as_owner_through_tools() {
        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = figment::Figment::new()
            .merge(("tools.approvals", false))
            .merge(("tools.login_path", false));
        let rt = runtime::Runtime::new(cfg, dir.path().to_path_buf());
        let mut r = rig().await;
        r.ledger.cfg.cross_task_write_cap = 1;

        let backlog = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Backlog,
                    title: "Backlog item".into(),
                    brief: "b".into(),
                    owner: Owner::Agent("ops".into()),
                    reviewer: Some(Owner::User),
                    parent: None,
                    project: None,
                    where_: None,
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
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        let second = r.task("agent:lead").await;
        // File a review packet waiting on user so `task_waiting_on_user` has a real item.
        let waiting = r.task("agent:lead").await;
        r.ledger
            .checkout(&waiting.id, "s-lead", "agent:lead")
            .await
            .unwrap();
        crate::ledger::tests::board(&r.thread, "rb", &packet::REVIEW_SECTIONS);
        r.ledger
            .move_to(
                &waiting.id,
                TaskState::Review,
                None,
                None,
                None,
                "agent:lead",
                Some("s-lead"),
            )
            .await
            .unwrap();
        r.ledger
            .review_packet(ReviewPacket {
                id: waiting.id.clone(),
                summary: "ready".into(),
                board: Some("rb".into()),
                pointers: vec![],
                checks: vec![],
                options: vec![],
                recommended: None,
                if_wrong: None,
                actor: "agent:lead".into(),
            })
            .await
            .unwrap();

        let _guard = UnregisterGuard;
        let tasks_actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        tasks_actor.register(crate::TASKS_ACTOR).unwrap();
        let reg = ::tools::registry::start(&rt).await.unwrap();
        crate::tools::register(&reg).await;

        let unknown = runtime::SessionId::new();
        let resolved = tasks_actor
            .ask(CallerOf(unknown.to_string()))
            .await
            .unwrap();
        assert_eq!(resolved, format!("unknown:{unknown}"));
        assert_ne!(resolved, "user");

        // 1. Owner-only priority on create is refused.
        let create_prio = invoke(
            &reg,
            "u_create_prio",
            "task_create",
            serde_json::json!({
                "title": "urgent hijack",
                "brief": "b",
                "owner": "agent:ops",
                "priority": "urgent"
            }),
            unknown,
        )
        .await;
        assert!(
            create_prio.is_error,
            "unknown must not set priority on create"
        );
        assert!(
            create_prio
                .content
                .contains("only the user or a desk may set priority"),
            "{}",
            create_prio.content
        );

        // 2. Owner-only priority on update is refused.
        let upd_prio = invoke(
            &reg,
            "u_upd_prio",
            "task_update",
            serde_json::json!({
                "id": backlog.id,
                "priority": "high"
            }),
            unknown,
        )
        .await;
        assert!(upd_prio.is_error, "unknown must not set priority on update");
        assert!(
            upd_prio
                .content
                .contains("only the user or a desk may set priority"),
            "{}",
            upd_prio.content
        );

        // 3. User-only transition shortcut (backlog -> done) is refused.
        let move_shortcut = invoke(
            &reg,
            "u_move_done",
            "task_move",
            serde_json::json!({
                "task": backlog.id,
                "state": "done"
            }),
            unknown,
        )
        .await;
        assert!(
            move_shortcut.is_error,
            "unknown must not bypass backlog -> done guard: {}",
            move_shortcut.content
        );

        // 4. Default owner in task_create must NOT fall back to Owner::User.
        let create_no_owner = invoke(
            &reg,
            "u_no_owner",
            "task_create",
            serde_json::json!({
                "title": "implicit owner",
                "brief": "b"
            }),
            unknown,
        )
        .await;
        assert!(
            create_no_owner.is_error,
            "unknown without explicit owner must not default to user: {}",
            create_no_owner.content
        );

        // 5. task_list returns 0 tasks (not all tasks).
        let listed = invoke(&reg, "u_list", "task_list", serde_json::json!({}), unknown).await;
        assert!(!listed.is_error, "{}", listed.content);
        assert_eq!(
            listed.structured.unwrap()["tasks"]
                .as_array()
                .unwrap()
                .len(),
            0,
            "unknown session must see no tasks"
        );

        // 6. task_waiting_on_user returns empty (must not leak user's waiting items).
        let wait_out = invoke(
            &reg,
            "u_wait",
            "task_waiting_on_user",
            serde_json::json!({}),
            unknown,
        )
        .await;
        assert!(!wait_out.is_error, "{}", wait_out.content);
        assert!(
            wait_out.content.contains("nothing of yours"),
            "unknown session must not see user's waiting items: {}",
            wait_out.content
        );

        // 7. Cross-task write cap applies to unknown sessions (cap = 1).
        let first_edit = invoke(
            &reg,
            "u_cap1",
            "task_update",
            serde_json::json!({ "id": backlog.id, "title": "first edit" }),
            unknown,
        )
        .await;
        assert!(!first_edit.is_error, "{}", first_edit.content);
        let second_edit = invoke(
            &reg,
            "u_cap2",
            "task_update",
            serde_json::json!({ "id": second.id, "title": "second edit" }),
            unknown,
        )
        .await;
        assert!(
            second_edit.is_error && second_edit.content.contains("cross_task_write_cap"),
            "unknown session must be subject to cross_task_write_cap: {}",
            second_edit.content
        );

        tasks_actor.kill();
        reg.kill();
    }

    /// A mailbox error in `caller()` must fail closed to `unknown:<session>`,
    /// never `"user"`. Tests both the factored helper and a real killed actor.
    #[tokio::test]
    async fn caller_mailbox_error_fails_closed_to_unknown() {
        let sid = runtime::SessionId::new();
        let sid_str = sid.to_string();

        // Factored helper directly.
        let fallback = resolve_caller_reply::<&str>(Err("actor stopped"), &sid_str);
        assert_eq!(fallback, format!("unknown:{sid_str}"));
        assert_ne!(fallback, "user");
        assert_eq!(
            resolve_caller_reply::<&str>(Ok("agent:ops".into()), &sid_str),
            "agent:ops"
        );

        // Real killed Tasks actor -> mailbox send error.
        let r = rig().await;
        let dead = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        dead.kill();
        dead.wait_for_shutdown().await;
        let dir = tempfile::tempdir().unwrap();
        let cx = ToolCx {
            session: sid,
            call_id: "c".into(),
            quiet: false,
            resources: ::tools::SessionResources::durable_arc(dir.path()),
            cancel: ::tools::CancellationToken::new(),
            promote_after: None,
        };
        let resolved = caller(&dead, &cx).await;
        assert_eq!(resolved, format!("unknown:{sid_str}"));
        assert_ne!(resolved, "user");
    }

    /// Caller fail-closed through the live actors, not router hints: the
    /// router defers (`None`), so `CallerOf` asks the real `agent::Agents`
    /// (`IsOwnerChat`) and `schedule::Schedule` (`ScheduleFor`). The owner's
    /// root chat is `user` and theuth's desk `agent:theuth`, both uncapped;
    /// a subagent of the owner chat, an unknown session and a forged
    /// non-uuid session (`"user"`) fail closed to `unknown:` and are capped;
    /// a schedule run is `schedule:<name>` and capped.
    #[tokio::test]
    async fn live_caller_of_resolves_through_agents_and_schedule_actors() {
        use runtime::Plugin as _;

        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        struct Unregister(
            Vec<ActorRef<agent::Agents>>,
            Vec<ActorRef<schedule::Schedule>>,
        );
        impl Drop for Unregister {
            fn drop(&mut self) {
                for a in &self.0 {
                    a.kill();
                }
                for s in &self.1 {
                    s.kill();
                }
                let mut reg = kameo::registry::ACTOR_REGISTRY
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                reg.remove(crate::TASKS_ACTOR);
                reg.remove(agent::AGENT_ACTOR);
                reg.remove(schedule::SCHEDULE_ACTOR);
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let mut guard = Unregister(Vec::new(), Vec::new());

        let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
            .await
            .unwrap();
        guard.0.push(agents.clone());
        let owner_chat = agents
            .ask(agent::NewRootSession {
                cwd: None,
                scope: agent::PeerScope::Owner,
            })
            .await
            .unwrap();
        let agent_store = agent::store::Store::open(&dir.path().join("sessions.sqlite"), None)
            .await
            .unwrap();
        let subagent = runtime::SessionId::new();
        agent_store
            .create_session(subagent, "m", Some(owner_chat), Some("helper"), None)
            .await
            .unwrap();
        let unknown = runtime::SessionId::new();
        assert!(agents.ask(agent::IsOwnerChat(owner_chat)).await.unwrap());
        assert!(!agents.ask(agent::IsOwnerChat(subagent)).await.unwrap());
        assert!(!agents.ask(agent::IsOwnerChat(unknown)).await.unwrap());

        let sched_session = runtime::SessionId::new();
        let sched_store = schedule::store::Store::open(&dir.path().join(schedule::DB))
            .await
            .unwrap();
        sched_store
            .insert_run(
                "nightly-triage",
                Some(sched_session),
                chrono::Local::now(),
                None,
            )
            .await
            .unwrap();
        drop(sched_store);
        Box::new(schedule::SchedulePlugin).start(&rt).await.unwrap();
        let sched = ActorRef::<schedule::Schedule>::lookup(schedule::SCHEDULE_ACTOR)
            .unwrap()
            .expect("schedule actor registered");
        guard.1.push(sched.clone());
        assert_eq!(
            sched
                .ask(schedule::ScheduleFor(sched_session))
                .await
                .unwrap()
                .as_deref(),
            Some("nightly-triage")
        );
        assert_eq!(
            sched.ask(schedule::ScheduleFor(owner_chat)).await.unwrap(),
            None
        );

        // The router knows only theuth's desk; owner chats and schedule runs
        // are left to the live actors.
        let mut r = rig().await;
        let desk = runtime::SessionId::new().to_string();
        let router = Arc::new(MemRouter {
            managers: r.router.managers.clone(),
            sessions: std::collections::HashMap::from([(desk.clone(), "theuth".to_owned())]),
            desks: std::sync::Mutex::new(std::collections::HashMap::from([(
                "theuth".to_owned(),
                desk.clone(),
            )])),
            ..Default::default()
        });
        r.ledger.router = Some(router);
        let tasks_actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        tasks_actor.register(crate::TASKS_ACTOR).unwrap();

        let cases: [(String, String, bool); 6] = [
            (owner_chat.to_string(), "user".into(), false),
            (desk.clone(), "agent:theuth".into(), false),
            (
                sched_session.to_string(),
                "schedule:nightly-triage".into(),
                true,
            ),
            (subagent.to_string(), format!("unknown:{subagent}"), true),
            (unknown.to_string(), format!("unknown:{unknown}"), true),
            ("user".into(), "unknown:user".into(), true),
        ];
        for (session, want, capped) in cases {
            let who = tasks_actor.ask(CallerOf(session.clone())).await.unwrap();
            assert_eq!(who, want, "CallerOf({session})");
            let budget = tasks_actor
                .ask(crate::WriteBudgetOf {
                    actor: who.clone(),
                    session: session.clone(),
                })
                .await
                .unwrap();
            assert_eq!(
                budget.is_some(),
                capped,
                "{who} ({session}) capped={capped}: {budget:?}"
            );
        }

        tasks_actor.kill();
    }

    /// Owner's own chat session (positively marked) and direct Inbox/RPC owner
    /// calls still resolve as `user` and pass owner-only checks.
    #[tokio::test]
    async fn owner_chat_and_inbox_rpc_still_resolve_as_user() {
        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = figment::Figment::new()
            .merge(("tools.approvals", false))
            .merge(("tools.login_path", false));
        let rt = runtime::Runtime::new(cfg, dir.path().to_path_buf());
        let r = rig().await;

        let owner_session = runtime::SessionId::new();
        r.router
            .owner_sessions
            .lock()
            .unwrap()
            .insert(owner_session.to_string());

        let _guard = UnregisterGuard;
        let tasks_actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        tasks_actor.register(crate::TASKS_ACTOR).unwrap();
        let reg = ::tools::registry::start(&rt).await.unwrap();
        crate::tools::register(&reg).await;

        // Owner chat resolves to "user".
        assert_eq!(
            tasks_actor
                .ask(CallerOf(owner_session.to_string()))
                .await
                .unwrap(),
            "user"
        );

        // Owner chat can create a task with owner-only priority and default Owner::User.
        let created = invoke(
            &reg,
            "o_create",
            "task_create",
            serde_json::json!({
                "title": "Owner urgent task",
                "brief": "do it",
                "priority": "urgent"
            }),
            owner_session,
        )
        .await;
        assert!(
            !created.is_error,
            "owner chat task_create failed: {}",
            created.content
        );
        assert!(
            created.content.contains("owner user"),
            "{}",
            created.content
        );

        // Owner chat can list all tasks.
        let listed = invoke(
            &reg,
            "o_list",
            "task_list",
            serde_json::json!({}),
            owner_session,
        )
        .await;
        assert!(!listed.is_error, "{}", listed.content);
        let rows = listed.structured.unwrap()["tasks"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(rows.len(), 1);
        let tid = TaskId(rows[0]["id"].as_str().unwrap().to_owned());

        // Owner chat can use user-only backlog -> done shortcut.
        let moved = invoke(
            &reg,
            "o_move",
            "task_move",
            serde_json::json!({ "task": tid, "state": "done" }),
            owner_session,
        )
        .await;
        assert!(
            !moved.is_error,
            "owner chat task_move failed: {}",
            moved.content
        );

        // Direct Inbox/RPC/CLI actor messages with "user" / "user@desktop" keep owner privileges.
        let reopened = flat(
            tasks_actor
                .ask(MoveTask {
                    id: tid,
                    state: TaskState::Todo,
                    note: None,
                    done_because: None,
                    next: None,
                    actor: "user@desktop".into(),
                    session: None,
                })
                .await,
        )
        .unwrap();
        assert_eq!(reopened.state, TaskState::Todo);

        tasks_actor.kill();
        reg.kill();
    }

    /// A schedule-run session without `agent:` resolves positively to explicit
    /// `schedule:<name>`, never `"user"` and never `"unknown:<session>"`. It
    /// can create tasks with an explicit owner and write notes under its own
    /// identity, while being refused owner-only actions.
    #[tokio::test]
    async fn schedule_session_resolves_to_explicit_schedule_identity() {
        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = figment::Figment::new()
            .merge(("tools.approvals", false))
            .merge(("tools.login_path", false));
        let rt = runtime::Runtime::new(cfg, dir.path().to_path_buf());
        let r = rig().await;

        let sched_session = runtime::SessionId::new();
        r.router
            .schedule_sessions
            .lock()
            .unwrap()
            .insert(sched_session.to_string(), "nightly-triage".into());

        let store = r.ledger.store.clone();
        let _guard = UnregisterGuard;
        let tasks_actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        tasks_actor.register(crate::TASKS_ACTOR).unwrap();
        let reg = ::tools::registry::start(&rt).await.unwrap();
        crate::tools::register(&reg).await;

        assert_eq!(
            tasks_actor
                .ask(CallerOf(sched_session.to_string()))
                .await
                .unwrap(),
            "schedule:nightly-triage"
        );

        // Schedule session cannot set owner-only priority.
        let prio_err = invoke(
            &reg,
            "s_prio",
            "task_create",
            serde_json::json!({
                "title": "scheduled urgent",
                "brief": "b",
                "owner": "agent:ops",
                "priority": "urgent"
            }),
            sched_session,
        )
        .await;
        assert!(prio_err.is_error, "schedule session must not set priority");
        assert!(
            prio_err
                .content
                .contains("only the user or a desk may set priority"),
            "{}",
            prio_err.content
        );

        // Schedule session CAN create a task with explicit owner (and no priority);
        // `created_by` records `schedule:nightly-triage`.
        let ok_create = invoke(
            &reg,
            "s_create",
            "task_create",
            serde_json::json!({
                "title": "nightly check",
                "brief": "check logs",
                "owner": "agent:ops"
            }),
            sched_session,
        )
        .await;
        assert!(
            !ok_create.is_error,
            "schedule task_create failed: {}",
            ok_create.content
        );
        let all = store.list(&TaskFilter::default()).await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].created_by, "schedule:nightly-triage");
        let tid = all[0].id.clone();

        // Schedule session cannot use user-only backlog -> done shortcut.
        let move_err = invoke(
            &reg,
            "s_move",
            "task_move",
            serde_json::json!({ "task": tid, "state": "done" }),
            sched_session,
        )
        .await;
        assert!(
            move_err.is_error,
            "schedule session must not bypass backlog -> done guard: {}",
            move_err.content
        );

        // Schedule session CAN comment via task_note, attributed to `schedule:nightly-triage`.
        let noted = invoke(
            &reg,
            "s_note",
            "task_note",
            serde_json::json!({ "id": tid, "text": "triage run complete" }),
            sched_session,
        )
        .await;
        assert!(
            !noted.is_error,
            "schedule task_note failed: {}",
            noted.content
        );
        let events = store.events(&tid).await.unwrap();
        assert!(
            events
                .iter()
                .any(|e| e.field == "comment" && e.actor == "schedule:nightly-triage"),
            "expected comment event attributed to schedule:nightly-triage: {events:?}"
        );

        tasks_actor.kill();
        reg.kill();
    }

    /// B1 + B4 (tools.rs): `task_update` qualifies bare `reminder:<rid>` as
    /// `reminder:<session>/<rid>`, rejects a foreign-session `reminder:<other>/<rid>`,
    /// and refuses `continuing:session:<id>` when the caller does not hold an
    /// active checkout on the task.
    #[tokio::test]
    async fn continuing_tool_qualifies_reminder_and_requires_checkout_for_session() {
        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = figment::Figment::new()
            .merge(("tools.approvals", false))
            .merge(("tools.login_path", false));
        let rt = runtime::Runtime::new(cfg, dir.path().to_path_buf());
        let sess_bob = runtime::SessionId::new();
        let mut r = rig().await;
        let mut router = MemRouter::default();
        router.sessions.insert(sess_bob.to_string(), "bob".into());
        r.ledger.router = Some(Arc::new(router));
        let store = r.ledger.store.clone();
        let t = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "continuing validation".into(),
                    brief: "b".into(),
                    owner: Owner::Agent("bob".into()),
                    reviewer: None,
                    parent: None,
                    project: None,
                    where_: None,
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
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();

        let _guard = UnregisterGuard;
        let tasks_actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        tasks_actor.register(crate::TASKS_ACTOR).unwrap();
        let reg = ::tools::registry::start(&rt).await.unwrap();
        crate::tools::register(&reg).await;

        // 1. Bare reminder:r9 is qualified as reminder:<sess_bob>/r9.
        let ok = invoke(
            &reg,
            "c_rem",
            "task_update",
            serde_json::json!({
                "id": t.id,
                "disposition": { "type": "continuing", "by": "reminder:r9" }
            }),
            sess_bob,
        )
        .await;
        assert!(!ok.is_error, "bare reminder should succeed: {}", ok.content);
        let events = store.events(&t.id).await.unwrap();
        let last_disp = events
            .iter()
            .rev()
            .find(|e| e.field == "disposition")
            .and_then(|e| e.after.as_deref());
        assert_eq!(
            last_disp,
            Some(format!("continuing:reminder:{sess_bob}/r9").as_str()),
            "bare reminder token must be qualified with caller session"
        );

        // 2. Foreign-session qualified reminder is refused.
        let other = runtime::SessionId::new();
        let bad_rem = invoke(
            &reg,
            "c_bad_rem",
            "task_update",
            serde_json::json!({
                "id": t.id,
                "disposition": { "type": "continuing", "by": format!("reminder:{other}/r9") }
            }),
            sess_bob,
        )
        .await;
        assert!(
            bad_rem.is_error,
            "foreign-session reminder must be refused: {}",
            bad_rem.content
        );

        // 3. Naming session:<id> without holding checkout is refused.
        let target = runtime::SessionId::new();
        let no_co = invoke(
            &reg,
            "c_no_co",
            "task_update",
            serde_json::json!({
                "id": t.id,
                "disposition": { "type": "continuing", "by": format!("session:{target}") }
            }),
            sess_bob,
        )
        .await;
        assert!(
            no_co.is_error,
            "continuing with session:<id> without checkout must be refused: {}",
            no_co.content
        );

        tasks_actor.kill();
        reg.kill();
    }

    /// A Deck script session (registered via `tools::seat::set_deck_session`)
    /// resolves to `deck:<deck_id>`, reads the whole task board via `task_list`
    /// and `task_events` across all owners/projects, and keeps write tools
    /// fail-closed. Inherited child sessions and forgotten Deck sessions never
    /// retain the Deck read scope.
    #[tokio::test]
    async fn deck_session_reads_whole_board_while_writes_stay_gated() {
        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = figment::Figment::new()
            .merge(("tools.approvals", false))
            .merge(("tools.login_path", false));
        let rt = runtime::Runtime::new(cfg, dir.path().to_path_buf());
        let mut r = rig().await;
        r.ledger.cfg.cross_task_write_cap = 1;

        let t_ops = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "Ops migration".into(),
                    brief: "b".into(),
                    owner: Owner::Agent("ops".into()),
                    reviewer: None,
                    parent: None,
                    project: Some("alpha".into()),
                    where_: None,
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
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        let t_user = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Backlog,
                    title: "Owner review".into(),
                    brief: "b".into(),
                    owner: Owner::User,
                    reviewer: Some(Owner::User),
                    parent: None,
                    project: Some("alpha".into()),
                    where_: None,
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
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        let t_lead = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "Lead planning".into(),
                    brief: "b".into(),
                    owner: Owner::Agent("lead".into()),
                    reviewer: None,
                    parent: None,
                    project: Some("beta".into()),
                    where_: None,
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
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();

        let _guard = UnregisterGuard;
        let tasks_actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        tasks_actor.register(crate::TASKS_ACTOR).unwrap();
        let reg = ::tools::registry::start(&rt).await.unwrap();
        crate::tools::register(&reg).await;

        let deck_session = runtime::SessionId::new();
        ::tools::seat::set_deck_session(deck_session, "dk-command-center");

        assert_eq!(
            tasks_actor
                .ask(CallerOf(deck_session.to_string()))
                .await
                .unwrap(),
            "deck:dk-command-center"
        );

        // 1. task_list(limit=1000) returns all 3 tasks across owners and projects.
        let listed = invoke(
            &reg,
            "d_list_all",
            "task_list",
            serde_json::json!({ "limit": 1000 }),
            deck_session,
        )
        .await;
        assert!(
            !listed.is_error,
            "deck task_list failed: {}",
            listed.content
        );
        let listed_json = listed.structured.expect("task_list structured JSON");
        assert_eq!(listed_json["total"].as_u64(), Some(3));
        assert_eq!(listed_json["count"].as_u64(), Some(3));
        assert_eq!(listed_json["truncated"].as_bool(), Some(false));

        // Project and owner filters work in the Deck session.
        let listed_alpha = invoke(
            &reg,
            "d_list_alpha",
            "task_list",
            serde_json::json!({ "project": "alpha" }),
            deck_session,
        )
        .await;
        assert!(!listed_alpha.is_error, "{}", listed_alpha.content);
        assert_eq!(
            listed_alpha.structured.unwrap()["total"].as_u64(),
            Some(2),
            "project filter should return both alpha tasks"
        );

        let listed_ops = invoke(
            &reg,
            "d_list_ops",
            "task_list",
            serde_json::json!({ "owner": "agent:ops" }),
            deck_session,
        )
        .await;
        assert!(!listed_ops.is_error, "{}", listed_ops.content);
        assert_eq!(listed_ops.structured.unwrap()["total"].as_u64(), Some(1));

        // 2. task_events(project="alpha") returns events for all tasks in project alpha.
        let ev_proj = invoke(
            &reg,
            "d_ev_proj",
            "task_events",
            serde_json::json!({ "project": "alpha" }),
            deck_session,
        )
        .await;
        assert!(
            !ev_proj.is_error,
            "deck task_events(project) failed: {}",
            ev_proj.content
        );
        let ev_proj_json = ev_proj.structured.expect("task_events structured JSON");
        let ev_task_ids: std::collections::HashSet<String> = ev_proj_json["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["task_id"].as_str().unwrap().to_owned())
            .collect();
        assert!(
            ev_task_ids.contains(&t_ops.id.0) && ev_task_ids.contains(&t_user.id.0),
            "expected events for both alpha tasks, got {ev_task_ids:?}"
        );
        assert!(
            !ev_task_ids.contains(&t_lead.id.0),
            "beta task events must not leak into alpha query"
        );

        // task_events(task=...) also succeeds for agent-owned tasks.
        let ev_task = invoke(
            &reg,
            "d_ev_task",
            "task_events",
            serde_json::json!({ "task": t_ops.id }),
            deck_session,
        )
        .await;
        assert!(
            !ev_task.is_error,
            "deck task_events(task) failed: {}",
            ev_task.content
        );
        assert!(ev_task.structured.unwrap()["total"].as_u64().unwrap() > 0);

        // 3. Write tools stay fail-closed (no owner escalation).
        let create_prio = invoke(
            &reg,
            "d_create_prio",
            "task_create",
            serde_json::json!({
                "title": "urgent by deck",
                "brief": "b",
                "owner": "agent:ops",
                "priority": "urgent"
            }),
            deck_session,
        )
        .await;
        assert!(create_prio.is_error, "deck session must not set priority");

        let create_no_owner = invoke(
            &reg,
            "d_create_no_owner",
            "task_create",
            serde_json::json!({ "title": "implicit owner", "brief": "b" }),
            deck_session,
        )
        .await;
        assert!(
            create_no_owner.is_error,
            "deck session must not default owner to user: {}",
            create_no_owner.content
        );

        let move_shortcut = invoke(
            &reg,
            "d_move_done",
            "task_move",
            serde_json::json!({ "task": t_user.id, "state": "done" }),
            deck_session,
        )
        .await;
        assert!(
            move_shortcut.is_error,
            "deck session must not bypass backlog -> done guard"
        );

        let checkout_err = invoke(
            &reg,
            "d_checkout",
            "task_checkout",
            serde_json::json!({ "id": t_ops.id }),
            deck_session,
        )
        .await;
        assert!(
            checkout_err.is_error,
            "deck session must not check out tasks"
        );

        // Cross-task write cap still applies to deck sessions.
        let upd1 = invoke(
            &reg,
            "d_upd1",
            "task_update",
            serde_json::json!({ "id": t_user.id, "title": "deck edit 1" }),
            deck_session,
        )
        .await;
        assert!(!upd1.is_error, "{}", upd1.content);
        let upd2 = invoke(
            &reg,
            "d_upd2",
            "task_update",
            serde_json::json!({ "id": t_lead.id, "title": "deck edit 2" }),
            deck_session,
        )
        .await;
        assert!(
            upd2.is_error && upd2.content.contains("cross_task_write_cap"),
            "deck session must remain subject to cross_task_write_cap: {}",
            upd2.content
        );

        // 4. Child session inheriting seat does NOT inherit Deck read scope.
        let child_session = runtime::SessionId::new();
        ::tools::seat::inherit(child_session, deck_session);
        let child_list = invoke(
            &reg,
            "d_child_list",
            "task_list",
            serde_json::json!({ "limit": 1000 }),
            child_session,
        )
        .await;
        assert!(!child_list.is_error, "{}", child_list.content);
        assert_eq!(
            child_list.structured.unwrap()["total"].as_u64(),
            Some(0),
            "child session must not inherit deck read scope"
        );

        // 5. Forgetting the Deck session revokes board read scope immediately.
        ::tools::seat::forget(deck_session);
        assert_eq!(
            tasks_actor
                .ask(CallerOf(deck_session.to_string()))
                .await
                .unwrap(),
            format!("unknown:{deck_session}")
        );
        let after_forget = invoke(
            &reg,
            "d_after_forget",
            "task_list",
            serde_json::json!({ "limit": 1000 }),
            deck_session,
        )
        .await;
        assert!(!after_forget.is_error, "{}", after_forget.content);
        assert_eq!(
            after_forget.structured.unwrap()["total"].as_u64(),
            Some(0),
            "forgotten deck session must fail closed to 0 tasks"
        );

        ::tools::seat::forget(child_session);
        tasks_actor.kill();
        reg.kill();
    }

    #[tokio::test]
    async fn task_update_project_moves_rekeys_aliases_logs_and_keeps_item_consistent() {
        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = figment::Figment::new()
            .merge(("tools.approvals", false))
            .merge(("tools.login_path", false));
        let rt = runtime::Runtime::new(cfg, dir.path().to_path_buf());
        let r = rig().await;

        let owner_session = runtime::SessionId::new();
        r.router
            .owner_sessions
            .lock()
            .unwrap()
            .insert(owner_session.to_string());

        // Create an unfiled task (UNF-1) and a Theuth item (T-1) + Ops project.
        let unfiled = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "Unfiled work".into(),
                    brief: "needs a project".into(),
                    owner: Owner::Agent("ops".into()),
                    reviewer: None,
                    parent: None,
                    project: None,
                    where_: None,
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
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        assert_eq!(unfiled.key.as_deref(), Some("UNF-1"));
        assert_eq!(unfiled.project, None);

        let theuth_item = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Core Engine".into(),
                    outcome: "Ship engine improvements".into(),
                    project: Some("Theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        assert_eq!(theuth_item.key.as_deref(), Some("T-1"));

        let unfiled2 = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "Second unfiled".into(),
                    brief: "move by key".into(),
                    owner: Owner::Agent("ops".into()),
                    reviewer: None,
                    parent: None,
                    project: None,
                    where_: None,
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
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        assert_eq!(unfiled2.key.as_deref(), Some("UNF-2"));

        let unfiled3 = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "Third unfiled".into(),
                    brief: "move via item".into(),
                    owner: Owner::Agent("ops".into()),
                    reviewer: None,
                    parent: None,
                    project: None,
                    where_: None,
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
                    params: Default::default(),
                    assign: Default::default(),
                },
                "user",
                None,
                crate::WakeReason::Assigned,
            )
            .await
            .unwrap();
        assert_eq!(unfiled3.key.as_deref(), Some("UNF-3"));

        let _guard = UnregisterGuard;
        let tasks_actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        tasks_actor.register(crate::TASKS_ACTOR).unwrap();
        let reg = ::tools::registry::start(&rt).await.unwrap();
        crate::tools::register(&reg).await;

        // 1. task_update(project="Theuth") moves UNF-1 -> T-2, aliases UNF-1, logs project_moved.
        let upd = invoke(
            &reg,
            "pm_1",
            "task_update",
            serde_json::json!({ "id": "UNF-1", "project": "Theuth" }),
            owner_session,
        )
        .await;
        assert!(
            !upd.is_error,
            "task_update(project) failed: {}",
            upd.content
        );
        let moved: Task = serde_json::from_str(&upd.content).unwrap();
        assert_eq!(moved.project.as_deref(), Some("Theuth"));
        assert_eq!(moved.key.as_deref(), Some("T-2"));

        // Old key "UNF-1" still resolves in task_get, task_update, and task_move.
        let got_alias = invoke(
            &reg,
            "pm_get_alias",
            "task_get",
            serde_json::json!({ "id": "UNF-1" }),
            owner_session,
        )
        .await;
        assert!(
            !got_alias.is_error && got_alias.content.contains("\"T-2\""),
            "old key UNF-1 must resolve in task_get: {}",
            got_alias.content
        );
        assert!(
            got_alias.content.contains("project_moved")
                && got_alias.content.contains("UNF-1")
                && got_alias.content.contains("T-2"),
            "thread must record project_moved: {}",
            got_alias.content
        );
        let events = flat(tasks_actor.ask(crate::TaskEvents(unfiled.id.clone())).await).unwrap();
        let pm_ev = events
            .iter()
            .find(|e| e.field == "project_moved")
            .expect("project_moved event must be recorded");
        let pm_json: serde_json::Value =
            serde_json::from_str(pm_ev.after.as_deref().unwrap()).unwrap();
        assert_eq!(pm_json["from"], serde_json::Value::Null);
        assert_eq!(pm_json["to"], "Theuth");
        assert_eq!(pm_json["old_key"], "UNF-1");
        assert_eq!(pm_json["new_key"], "T-2");

        let upd_alias = invoke(
            &reg,
            "pm_upd_alias",
            "task_update",
            serde_json::json!({ "id": "UNF-1", "title": "Renamed via alias" }),
            owner_session,
        )
        .await;
        assert!(
            !upd_alias.is_error,
            "old key UNF-1 must resolve in task_update: {}",
            upd_alias.content
        );

        let move_alias = invoke(
            &reg,
            "pm_move_alias",
            "task_move",
            serde_json::json!({ "task": "UNF-1", "state": "backlog" }),
            owner_session,
        )
        .await;
        assert!(
            !move_alias.is_error,
            "old key UNF-1 must resolve in task_move: {}",
            move_alias.content
        );

        // 2. Moving by project key ("T") resolves to "Theuth" and mints T-3.
        let upd_by_key = invoke(
            &reg,
            "pm_by_key",
            "task_update",
            serde_json::json!({ "id": "UNF-2", "project": "T" }),
            owner_session,
        )
        .await;
        assert!(
            !upd_by_key.is_error,
            "task_update(project by key) failed: {}",
            upd_by_key.content
        );
        let moved2: Task = serde_json::from_str(&upd_by_key.content).unwrap();
        assert_eq!(moved2.project.as_deref(), Some("Theuth"));
        assert_eq!(moved2.key.as_deref(), Some("T-3"));

        // 3. Moving an unfiled task into an item of "Theuth" moves its project + key too.
        let via_item = invoke(
            &reg,
            "pm_via_item",
            "task_update",
            serde_json::json!({ "id": "UNF-3", "item": theuth_item.id }),
            owner_session,
        )
        .await;
        assert!(
            !via_item.is_error,
            "task_update(item in another project) failed: {}",
            via_item.content
        );
        let moved3: Task = serde_json::from_str(&via_item.content).unwrap();
        assert_eq!(moved3.item.as_ref(), Some(&theuth_item.id));
        assert_eq!(moved3.project.as_deref(), Some("Theuth"));
        assert_eq!(moved3.key.as_deref(), Some("T-4"));
        // Old UNF-3 alias still resolves.
        assert_eq!(
            flat(tasks_actor.ask(GetTask(TaskId("UNF-3".into()))).await)
                .unwrap()
                .id,
            unfiled3.id
        );

        // 4. Moving a task out of "Theuth" to "Ops" detaches its Theuth item.
        let to_ops = invoke(
            &reg,
            "pm_to_ops",
            "task_update",
            serde_json::json!({ "id": "T-4", "project": "Ops" }),
            owner_session,
        )
        .await;
        assert!(
            !to_ops.is_error,
            "task_update(project=Ops) failed: {}",
            to_ops.content
        );
        let moved4: Task = serde_json::from_str(&to_ops.content).unwrap();
        assert_eq!(moved4.project.as_deref(), Some("Ops"));
        assert_eq!(moved4.key.as_deref(), Some("O-1"));
        assert_eq!(
            moved4.item, None,
            "item from previous project must be detached on project move"
        );

        // 5. Passing project="none" unfiles the task and mints next UNF-n key.
        let unfile = invoke(
            &reg,
            "pm_unfile",
            "task_update",
            serde_json::json!({ "id": "O-1", "project": "none" }),
            owner_session,
        )
        .await;
        assert!(
            !unfile.is_error,
            "task_update(project='none') failed: {}",
            unfile.content
        );
        let unfiled_again: Task = serde_json::from_str(&unfile.content).unwrap();
        assert_eq!(unfiled_again.project, None);
        assert_eq!(unfiled_again.key.as_deref(), Some("UNF-4"));

        // 6. Contradictory project + item from different projects is refused.
        let bad_combo = invoke(
            &reg,
            "pm_bad_combo",
            "task_update",
            serde_json::json!({ "id": "UNF-4", "project": "Ops", "item": theuth_item.id }),
            owner_session,
        )
        .await;
        assert!(
            bad_combo.is_error,
            "contradictory project and item must be refused: {}",
            bad_combo.content
        );

        tasks_actor.kill();
        reg.kill();
    }

    #[tokio::test]
    async fn task_tools_refuse_unknown_fields() {
        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = figment::Figment::new()
            .merge(("tools.approvals", false))
            .merge(("tools.login_path", false));
        let rt = runtime::Runtime::new(cfg, dir.path().to_path_buf());
        let r = rig().await;
        let owner_session = runtime::SessionId::new();
        r.router
            .owner_sessions
            .lock()
            .unwrap()
            .insert(owner_session.to_string());

        let _guard = UnregisterGuard;
        let tasks_actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        tasks_actor.register(crate::TASKS_ACTOR).unwrap();
        let reg = ::tools::registry::start(&rt).await.unwrap();
        crate::tools::register(&reg).await;

        let cases: &[(&str, serde_json::Value)] = &[
            (
                "task_update",
                serde_json::json!({ "id": "T-1", "bogus_field": "x" }),
            ),
            (
                "task_move",
                serde_json::json!({ "task": "T-1", "state": "done", "bogus_field": 1 }),
            ),
            (
                "task_create",
                serde_json::json!({ "title": "t", "brief": "b", "bogus_field": true }),
            ),
            (
                "task_get",
                serde_json::json!({ "id": "T-1", "bogus_field": true }),
            ),
            (
                "task_list",
                serde_json::json!({ "limit": 10, "bogus_field": true }),
            ),
            ("task_inbox", serde_json::json!({ "bogus_field": true })),
            (
                "task_events",
                serde_json::json!({ "task": "T-1", "bogus_field": true }),
            ),
            (
                "task_checkout",
                serde_json::json!({ "id": "T-1", "bogus_field": true }),
            ),
            (
                "task_note",
                serde_json::json!({ "id": "T-1", "text": "hi", "bogus_field": true }),
            ),
            (
                "task_reassign",
                serde_json::json!({ "task": "T-1", "to": "user", "why": "fit", "bogus_field": true }),
            ),
            (
                "task_route",
                serde_json::json!({ "id": "T-1", "stage": "end", "why": "done", "bogus_field": true }),
            ),
            (
                "task_move_home",
                serde_json::json!({ "task": "T-1", "to": "node-b", "bogus_field": true }),
            ),
            (
                "task_place",
                serde_json::json!({ "id": "T-1", "bogus_field": true }),
            ),
            (
                "task_waiting_on_user",
                serde_json::json!({ "bogus_field": true }),
            ),
        ];

        for (i, (tool_name, args)) in cases.iter().enumerate() {
            let out = invoke(
                &reg,
                &format!("unk_{i}"),
                tool_name,
                args.clone(),
                owner_session,
            )
            .await;
            assert!(
                out.is_error && out.content.contains("unknown field"),
                "{tool_name} must refuse unknown field with a clear error, got: is_error={} content={}",
                out.is_error,
                out.content
            );
        }

        tasks_actor.kill();
        reg.kill();
    }

    #[tokio::test]
    async fn task_move_doing_to_done_authority_and_checkout_release() {
        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = figment::Figment::new()
            .merge(("tools.approvals", false))
            .merge(("tools.login_path", false));
        let rt = runtime::Runtime::new(cfg, dir.path().to_path_buf());
        let mut r = rig().await;

        let owner_session = runtime::SessionId::new();
        let theuth_desk = runtime::SessionId::new();
        let theuth_subagent = runtime::SessionId::new();
        let ops_desk = runtime::SessionId::new();
        let lead_desk = runtime::SessionId::new();

        let mut router = crate::ledger::tests::MemRouter::default();
        router
            .owner_sessions
            .lock()
            .unwrap()
            .insert(owner_session.to_string());
        router.managers.insert("ops".into(), "lead".into());
        router
            .desks
            .lock()
            .unwrap()
            .insert("theuth".into(), theuth_desk.to_string());
        router
            .desks
            .lock()
            .unwrap()
            .insert("ops".into(), ops_desk.to_string());
        router
            .desks
            .lock()
            .unwrap()
            .insert("lead".into(), lead_desk.to_string());
        router
            .sessions
            .insert(theuth_desk.to_string(), "theuth".into());
        router
            .sessions
            .insert(theuth_subagent.to_string(), "theuth".into());
        router.sessions.insert(ops_desk.to_string(), "ops".into());
        router.sessions.insert(lead_desk.to_string(), "lead".into());
        r.ledger.router = Some(Arc::new(router));

        // Helper tasks:
        // t_owner_doing: doing with live checkout (closed by owner)
        // t_root_doing: doing with live checkout (closed by root theuth desk)
        // t_root_todo: todo (closed by root theuth desk)
        // t_root_blocked: blocked (closed by root theuth desk)
        // t_root_review: review with reviewer=user (closed by root theuth desk)
        // t_ops_doing: doing with live checkout (attempted by ops, lead, and theuth subagent -> refused)
        let t_owner_doing = r.task("agent:ops").await;
        r.ledger
            .checkout(&t_owner_doing.id, &ops_desk.to_string(), "agent:ops")
            .await
            .unwrap();

        let t_root_doing = r.task("agent:ops").await;
        r.ledger
            .checkout(&t_root_doing.id, &ops_desk.to_string(), "agent:ops")
            .await
            .unwrap();

        let t_root_todo = r.task("agent:ops").await;
        let t_root_blocked = r.task("agent:ops").await;
        r.blocked(&t_root_blocked.id, "person:alice", "agent:ops")
            .await
            .unwrap();

        let t_root_review = r.task("agent:ops").await;
        r.ledger
            .checkout(&t_root_review.id, &ops_desk.to_string(), "agent:ops")
            .await
            .unwrap();
        r.ledger
            .update(
                &t_root_review.id,
                TaskPatch {
                    state: Some(TaskState::Review),
                    reviewer: Some(Owner::User),
                    ..Default::default()
                },
                "agent:ops",
                Some(&ops_desk.to_string()),
            )
            .await
            .unwrap();

        let t_ops_doing = r.task("agent:ops").await;
        r.ledger
            .checkout(&t_ops_doing.id, &ops_desk.to_string(), "agent:ops")
            .await
            .unwrap();

        let _guard = UnregisterGuard;
        let tasks_actor = Tasks::spawn(Tasks {
            ledger: r.ledger,
            escalations: Default::default(),
            action_runner: Default::default(),
        });
        tasks_actor.register(crate::TASKS_ACTOR).unwrap();
        let reg = ::tools::registry::start(&rt).await.unwrap();
        crate::tools::register(&reg).await;

        // 1. Owner chat: doing -> done succeeds, releases checkout, records thread.
        let owner_res = invoke(
            &reg,
            "m_owner_doing",
            "task_move",
            serde_json::json!({
                "task": t_owner_doing.id,
                "state": "done",
                "done_because": { "type": "intent_met" }
            }),
            owner_session,
        )
        .await;
        assert!(
            !owner_res.is_error,
            "owner doing->done must succeed: {}",
            owner_res.content
        );
        let owner_after = flat(tasks_actor.ask(GetTask(t_owner_doing.id.clone())).await).unwrap();
        assert_eq!(owner_after.state, TaskState::Done);
        assert!(
            owner_after.checkout.is_none(),
            "closing a doing task must release live checkout"
        );
        let owner_thread = flat(
            tasks_actor
                .ask(ReadTaskThread {
                    id: t_owner_doing.id.clone(),
                    since_ms: None,
                })
                .await,
        )
        .unwrap()
        .unwrap_or_default();
        assert!(
            owner_thread.contains("owner's word") && owner_thread.contains("intent met"),
            "owner doing->done thread must record closed on owner's word with done_because: {owner_thread}"
        );

        // 2. Root theuth desk: doing -> done succeeds, releases checkout, records thread.
        let root_doing_res = invoke(
            &reg,
            "m_root_doing",
            "task_move",
            serde_json::json!({
                "task": t_root_doing.id,
                "state": "done",
                "done_because": { "type": "intent_met" }
            }),
            theuth_desk,
        )
        .await;
        assert!(
            !root_doing_res.is_error,
            "root theuth desk doing->done must succeed: {}",
            root_doing_res.content
        );
        let root_after = flat(tasks_actor.ask(GetTask(t_root_doing.id.clone())).await).unwrap();
        assert_eq!(root_after.state, TaskState::Done);
        assert!(
            root_after.checkout.is_none(),
            "root theuth desk closing a doing task must release live checkout"
        );
        let root_thread = flat(
            tasks_actor
                .ask(ReadTaskThread {
                    id: t_root_doing.id.clone(),
                    since_ms: None,
                })
                .await,
        )
        .unwrap()
        .unwrap_or_default();
        assert!(
            root_thread.contains("owner's word") && root_thread.contains("intent met"),
            "root theuth desk doing->done thread must record closed on owner's word with done_because: {root_thread}"
        );

        // 3. Root theuth desk: todo / blocked / review -> done all succeed.
        for (call_id, tid) in [
            ("m_root_todo", &t_root_todo.id),
            ("m_root_blocked", &t_root_blocked.id),
            ("m_root_review", &t_root_review.id),
        ] {
            let res = invoke(
                &reg,
                call_id,
                "task_move",
                serde_json::json!({
                    "task": tid,
                    "state": "done",
                    "done_because": { "type": "intent_met" }
                }),
                theuth_desk,
            )
            .await;
            assert!(
                !res.is_error,
                "root theuth desk {call_id} must succeed: {}",
                res.content
            );
            let after = flat(tasks_actor.ask(GetTask(tid.clone())).await).unwrap();
            assert_eq!(after.state, TaskState::Done);
        }

        // 4. Non-root agent desks (ops, lead) and a theuth subagent are STILL refused doing -> done.
        for (label, sess) in [
            ("ops desk", ops_desk),
            ("lead desk", lead_desk),
            ("theuth subagent", theuth_subagent),
        ] {
            let res = invoke(
                &reg,
                &format!("m_refused_{label}"),
                "task_move",
                serde_json::json!({
                    "task": t_ops_doing.id,
                    "state": "done",
                    "done_because": { "type": "intent_met" }
                }),
                sess,
            )
            .await;
            assert!(
                res.is_error,
                "{label} must be refused doing->done, got: {}",
                res.content
            );
        }
        let still_doing = flat(tasks_actor.ask(GetTask(t_ops_doing.id.clone())).await).unwrap();
        assert_eq!(still_doing.state, TaskState::Doing);
        assert!(
            still_doing.checkout.is_some(),
            "refused close must keep checkout intact"
        );

        tasks_actor.kill();
        reg.kill();
    }
}
