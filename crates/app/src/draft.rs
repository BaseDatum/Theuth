//! The `task_draft` tool (69 TASKS, Sky's rulings): when the user describes
//! work in chat, the agent proposes tasks as an OpenUI card set the user
//! approves in place. Each card carries the proposed fields and three
//! `@ToAssistant` buttons — *Add to backlog*, *Start now*, *Discard* — whose
//! press arrives in chat as the user's message naming the draft id and the
//! choice; the agent then calls `task_create` with `state: backlog | todo`, or
//! nothing. Drafts are never persisted as tasks: a draft id lives in the card
//! only. The card set goes through the same commit path as the `app` tool, so
//! it renders inline under the tool call and opens in the artifact panel.

use std::collections::BTreeMap;
use std::sync::Arc;

use agent::attach::AttachRef;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use crate::actor::Core;
use crate::tool::{AppArgs, Origin, commit_source};

/// App name every draft set is published under (a new version per call).
const APP_NAME: &str = "task-drafts";

/// One proposed task.
#[derive(Clone, Debug, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    /// One line, imperative: what done looks like.
    pub title: String,
    /// Markdown brief: context, constraints, acceptance, links. The whole of what the owner gets.
    pub brief: String,
    /// `agent:<name>` or `user`; default: you (the calling agent).
    #[serde(default)]
    pub owner: Option<String>,
    /// Project label; default: the session's project.
    #[serde(default)]
    pub project: Option<String>,
    /// Node the work must run on (a `mesh_peers` name); unset = theuth decides.
    #[serde(default, rename = "where")]
    pub where_: Option<String>,
    /// Task ids that wait on this one (set on them with `task_update` after approval).
    #[serde(default)]
    pub blocks: Vec<String>,
    /// What this one waits on: task ids, `decision:<id>`, `person:<name>`.
    #[serde(default)]
    pub blocked_by: Vec<String>,
    /// Acceptance criteria: one to three checkable lines; drafted from the brief when the user did not
    /// state them. The user sees and can correct them before approval.
    #[serde(default)]
    pub done_when: Option<String>,
    /// References the task is about (`{kind: note|knowledge|artifact|session|meeting, id, title}`). The
    /// `[attached …]` lines of the user's message are added for you; list here anything else you propose.
    #[serde(default)]
    pub attachments: Vec<AttachRef>,
    /// `urgent` | `high` | `medium` | `low` (default medium). Root `theuth` may set priority on any
    /// row, a manager on its reporting line, and an engineer on its own rows only (never above an owner
    /// or manager setting); an owner-set priority cannot be changed by a desk.
    #[serde(default)]
    pub priority: Option<tasks::Priority>,
    /// Optional short reason for setting `priority` (carried to `task_create` and recorded in the thread).
    #[serde(default)]
    pub why: Option<String>,
    /// Item id (or `"Upkeep"` for the project's built-in Upkeep item; `""` / `"none"` to leave
    /// unfiled). When omitted, `task_create` inherits the parent's item if any, else defaults to
    /// the project's Upkeep item.
    #[serde(default)]
    pub item: Option<String>,
    /// Execution graph name (pick a graph when filing via `graph_list for: …`; e.g.
    /// `"software-feature"`, `"software-fix"`, `"research"`, `"simple"`, `"content"`, `"errand"`,
    /// `"release"`). Omit or pass `"freeform"` for today's routing.
    #[serde(default)]
    pub graph: Option<String>,
    /// Filled parameters for the execution graph (validated before the card is published; carried
    /// through to `task_create`).
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// Explicit role assignments (`role` -> `agent:<name>` | `user` | bare agent name), validated
    /// before the card is published and carried through to `task_create`.
    #[serde(default)]
    pub assign: BTreeMap<String, String>,
}

/// Arguments of `task_draft`.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskDraftArgs {
    /// One or more proposed tasks, in the order they should be read.
    pub tasks: Vec<Draft>,
}

/// `task_draft`: proposed tasks as approval cards in chat.
pub struct TaskDraftTool {
    /// Shared with the actor.
    pub core: Arc<Core>,
}

#[async_trait::async_trait]
impl Tool for TaskDraftTool {
    const NAME: &'static str = "task_draft";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = TaskDraftArgs;

    fn description(&self) -> String {
        "Propose tasks for the user's approval before anything is created. Pick a graph when filing \
         (`graph_list for: …` to see available execution graphs, required `params`, and roles). When the user \
         describes work (\"we need to…\", \"can someone…\", a plan with several pieces), split it into tasks \
         and call this with 1..n drafts {title, brief, done_when, owner?, project?, item?, where?, blocks?, \
         blocked_by?, attachments?, priority?, why?, graph?, params?, assign?} — \
         `done_when` is the acceptance criteria, drafted from the brief when the user did not state them; \
         `attachments` are references the owner will read (the user's `[attached …]` lines are added by default); \
         `graph`, `params`, and `assign` are validated before the card renders and must be passed through to \
         `task_create` on approval; \
         `priority` (`urgent` | `high` | `medium` | `low`, with optional `why`) may be set by the owner, root \
         `theuth` on any row, a manager on its reporting line, or an engineer on its own rows (never above an \
         owner or manager setting; an owner-set priority cannot be changed by a desk). \
         Each renders as a card with three buttons: Add to backlog, Start now, Discard. Then STOP and wait: the \
         press arrives as the user's next message (it begins `[app task-drafts …]`) naming the draft id and the \
         choice — `add to backlog` → `task_create` with `state: backlog`; `start now` → `task_create` with \
         `state: todo`; `discard` → nothing. Create only what was approved, with ALL of the draft's fields \
         (`graph`, `params`, `assign`, `item`, `attachments`, `priority`, and `why` included; omitting `item` \
         defaults to the parent's item or the project's Upkeep); create blockers first and pass a draft's \
         `blocked_by` as `task_create`'s `blockers` (the created task ids) in the same call. Drafts are not \
         tasks: nothing exists until approval."
            .into()
    }

    async fn call(&self, mut args: TaskDraftArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        if args.tasks.is_empty() {
            return Ok(ToolOutput::err("task_draft: at least one task"));
        }
        if let Some(i) = args.tasks.iter().position(|d| d.title.trim().is_empty()) {
            return Ok(ToolOutput::err(format!(
                "task_draft: task {} has no title",
                i + 1
            )));
        }
        let context = turn_attachments(cx.session).await;
        for d in &mut args.tasks {
            offer(&mut d.attachments, &context);
        }
        let needs_priority_check = args.tasks.iter().any(|d| d.priority.is_some());
        let needs_graph_check = args
            .tasks
            .iter()
            .any(|d| d.graph.is_some() || !d.params.is_empty() || !d.assign.is_empty());
        if (needs_priority_check || needs_graph_check)
            && let Some(tasks_actor) = tasks::actor()
        {
            let session = cx.session.to_string();
            let me = tasks_actor
                .ask(tasks::tools::CallerOf(session.clone()))
                .await
                .unwrap_or_else(|_| format!("unknown:{session}"));
            if needs_priority_check
                && let Err(e) = validate_draft_priorities(&tasks_actor, &args.tasks, &me).await
            {
                return Ok(ToolOutput::err(format!("task_draft: {e}")));
            }
            if needs_graph_check
                && let Err(e) = validate_draft_graphs(&tasks_actor, &args.tasks, &me).await
            {
                return Ok(ToolOutput::err(format!("task_draft: {e}")));
            }
        } else if needs_graph_check {
            for d in &args.tasks {
                if let Err(e) = parse_draft_assign(&d.assign) {
                    return Ok(ToolOutput::err(format!("task_draft: {e}")));
                }
            }
        }
        let alnum: Vec<char> = cx
            .call_id
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        let suffix: String = alnum[alnum.len().saturating_sub(4)..].iter().collect();
        let (source, ids) = source(&args.tasks, &suffix);
        let app = AppArgs {
            name: APP_NAME.into(),
            source,
            title: Some(if ids.len() == 1 {
                "Task draft".into()
            } else {
                format!("{} task drafts", ids.len())
            }),
            edit: false,
            base_call_id: None,
        };
        let (loaded, _) = match commit_source(
            &self.core,
            app,
            cx.session,
            cx.call_id.clone(),
            Origin::Tool,
        )
        .await
        {
            Ok(v) => v,
            Err(e) => return Ok(ToolOutput::err(format!("task_draft: {e}"))),
        };
        let lines: Vec<String> = ids
            .iter()
            .zip(&args.tasks)
            .map(|(id, d)| {
                let mut l = format!("{id} · {}", d.title.trim());
                if let Some(g) = d.graph.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    l.push_str(&format!(" · graph {g}"));
                }
                if !d.params.is_empty() {
                    let pairs: Vec<String> =
                        d.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    l.push_str(&format!(" · params {}", pairs.join(", ")));
                }
                if !d.assign.is_empty() {
                    let pairs: Vec<String> =
                        d.assign.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    l.push_str(&format!(" · assign {}", pairs.join(", ")));
                }
                if let Some(it) = d.item.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    l.push_str(&format!(" · item {it}"));
                }
                if let Some(p) = d.priority {
                    l.push_str(&format!(" · priority {}", p.as_str()));
                    if let Some(w) = d.why.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
                        l.push_str(&format!(" ({w})"));
                    }
                }
                if !d.attachments.is_empty() {
                    l.push_str(&format!(
                        " · attachments: {}",
                        d.attachments
                            .iter()
                            .map(label)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                l
            })
            .collect();
        let content = format!(
            "drafted {} task card{} (record_call_id {}):\n{}\nWait for the user. Their press arrives as a message \
             beginning `[app {APP_NAME} …]` with `draft <id>: add to backlog | start now | discard`. Then call \
             `task_create` with `state: backlog` or `state: todo` using that draft's fields — `graph`, `params` \
             and `assign` if set, `item` if set \
             (omitted defaults to the parent's item or the project's Upkeep), `attachments` \
             included, as `{{kind, id, title}}`, `priority` and `why` if set, and `blockers` as the ids of the tasks it waits on, created \
             first — (nothing for discard).",
            ids.len(),
            if ids.len() == 1 { "" } else { "s" },
            loaded.artifact.call_id,
            lines.join("\n"),
        );
        Ok(ToolOutput {
            structured: Some(serde_json::json!({
                "record_call_id": loaded.artifact.call_id,
                "drafts": ids.iter().zip(&args.tasks).map(|(id, d)| serde_json::json!({
                    "id": id,
                    "title": d.title,
                    "graph": d.graph,
                    "params": d.params,
                    "assign": d.assign,
                    "item": d.item,
                    "attachments": d.attachments,
                    "priority": d.priority,
                    "why": d.why,
                })).collect::<Vec<_>>(),
            })),
            ..ToolOutput::ok(content)
        })
    }
}

/// Parse `assign: { role: owner_str }` leniently (`agent:<name>`, `user`, or bare agent name).
fn parse_draft_assign(
    raw: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, tasks::Owner>, String> {
    let mut out = BTreeMap::new();
    for (role, who) in raw {
        let owner = tasks::Owner::parse_flexible(who)
            .map_err(|e| format!("assign for role '{role}': {e}"))?;
        out.insert(role.clone(), owner);
    }
    Ok(out)
}

/// Validate `graph`, `params`, `requires`, and `assign` on every draft that specifies them (243 D6, D7).
async fn validate_draft_graphs(
    tasks_actor: &kameo::actor::ActorRef<tasks::Tasks>,
    drafts: &[Draft],
    actor: &str,
) -> Result<(), String> {
    for d in drafts {
        if d.graph.is_none() && d.params.is_empty() && d.assign.is_empty() {
            continue;
        }
        let assign = parse_draft_assign(&d.assign)?;
        match tasks_actor
            .ask(tasks::ValidateGraphFiling {
                graph: d.graph.clone(),
                params: d.params.clone(),
                assign,
                done_when: d.done_when.clone(),
                external: Vec::new(),
                attachments: d.attachments.clone(),
                created_by: actor.to_owned(),
            })
            .await
        {
            Ok(()) => {}
            Err(kameo::error::SendError::HandlerError(msg)) => return Err(msg),
            Err(other) => return Err(format!("tasks actor: {other}")),
        }
    }
    Ok(())
}

/// Validate that `actor` may set priority on every draft that specifies one.
async fn validate_draft_priorities(
    tasks_actor: &kameo::actor::ActorRef<tasks::Tasks>,
    drafts: &[Draft],
    actor: &str,
) -> Result<(), String> {
    for d in drafts {
        if d.priority.is_none() {
            continue;
        }
        let owner = match d.owner.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => tasks::Owner::parse_flexible(s)?,
            None => actor.parse::<tasks::Owner>().map_err(|_| {
                format!(
                    "caller `{actor}` is not a task owner; pass `owner` explicitly (`agent:<name>` or `user`)"
                )
            })?,
        };
        match tasks_actor
            .ask(tasks::CheckCreatePriority {
                owner,
                created_by: actor.to_owned(),
            })
            .await
        {
            Ok(()) => {}
            Err(kameo::error::SendError::HandlerError(msg)) => return Err(msg),
            Err(other) => return Err(format!("tasks actor: {other}")),
        }
    }
    Ok(())
}

/// A double-quoted OpenUI string literal: the tokenizer reads it as JSON.
pub(crate) fn lit(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// `<kind> "<title>"`.
fn label(r: &AttachRef) -> String {
    format!(
        "{} \"{}\"",
        r.kind,
        if r.title.is_empty() { &r.id } else { &r.title }
    )
}

/// Add `context` refs (the user's message attachments) that `refs` lacks, by kind + id.
pub fn offer(refs: &mut Vec<AttachRef>, context: &[AttachRef]) {
    for r in context {
        if !refs.iter().any(|x| x.kind == r.kind && x.id == r.id) {
            refs.push(r.clone());
        }
    }
}

/// The `[attached …]` references of the calling session's latest user turn — the
/// message the drafts are being made from. Empty when the transcript is unreadable.
async fn turn_attachments(session: runtime::SessionId) -> Vec<AttachRef> {
    let Ok(Some(agents)) = kameo::actor::ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
    else {
        return vec![];
    };
    let Ok(read) = agents
        .ask(agent::ReadSession {
            session,
            caller: session,
        })
        .await
    else {
        return vec![];
    };
    read.history
        .iter()
        .rev()
        .find_map(|e| match e {
            agent::HistoryEntry::User { text, .. } => {
                Some(agent::attach::parse(text.as_str()).refs)
            }
            _ => None,
        })
        .unwrap_or_default()
}

/// The card set's OpenUI source and the draft ids, one per task (`d1-<suffix>`, …).
/// Every button's `@ToAssistant` message is `draft <id>: <choice>` so the approval
/// names the card without any state on the engine.
pub fn source(tasks: &[Draft], suffix: &str) -> (String, Vec<String>) {
    let ids: Vec<String> = (1..=tasks.len())
        .map(|i| {
            if suffix.is_empty() {
                format!("d{i}")
            } else {
                format!("d{i}-{suffix}")
            }
        })
        .collect();
    let mut out = String::new();
    let cards: Vec<String> = (1..=tasks.len()).map(|i| format!("c{i}")).collect();
    out.push_str(&format!(
        "root = Card([intro, drafts], \"clear\")\ndrafts = Stack([{}])\n",
        cards.join(", ")
    ));
    out.push_str(&format!(
        "intro = TextContent({}, \"small\")\n",
        lit(&format!(
            "**{} task draft{}** — for each: *Add to backlog* (on the board, not started), *Start now* (queued for the owner's desk), or *Discard*.",
            tasks.len(),
            if tasks.len() == 1 { "" } else { "s" }
        ))
    ));
    for (i, (d, id)) in tasks.iter().zip(&ids).enumerate() {
        let c = &cards[i];
        let mut meta = vec![
            format!("owner `{}`", d.owner.as_deref().unwrap_or("you")),
            format!("project `{}`", d.project.as_deref().unwrap_or("session's")),
            format!(
                "where `{}`",
                d.where_.as_deref().unwrap_or("theuth decides")
            ),
        ];
        if let Some(g) = d.graph.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            meta.push(format!("graph `{g}`"));
        }
        if !d.params.is_empty() {
            let pairs: Vec<String> = d.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
            meta.push(format!("params `{}`", pairs.join(", ")));
        }
        if !d.assign.is_empty() {
            let pairs: Vec<String> = d.assign.iter().map(|(k, v)| format!("{k}={v}")).collect();
            meta.push(format!("assign `{}`", pairs.join(", ")));
        }
        if let Some(it) = d.item.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            meta.push(format!("item `{it}`"));
        }
        if let Some(p) = d.priority {
            let mut item = format!("priority `{}`", p.as_str());
            if let Some(w) = d.why.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
                item.push_str(&format!(" ({w})"));
            }
            meta.push(item);
        }
        if !d.blocked_by.is_empty() {
            meta.push(format!("blocked by {}", d.blocked_by.join(", ")));
        }
        if !d.blocks.is_empty() {
            meta.push(format!("blocks {}", d.blocks.join(", ")));
        }
        let brief = if d.brief.trim().is_empty() {
            "_No brief._"
        } else {
            d.brief.trim()
        };
        let brief = match d
            .done_when
            .as_deref()
            .map(str::trim)
            .filter(|w| !w.is_empty())
        {
            Some(w) => format!("{brief}\n\n**Done when:** {w}"),
            None => brief.to_owned(),
        };
        let brief = if d.attachments.is_empty() {
            brief
        } else {
            format!(
                "{brief}\n\n**Attached:** {}",
                d.attachments
                    .iter()
                    .map(label)
                    .collect::<Vec<_>>()
                    .join(" · ")
            )
        };
        out.push_str(&format!(
            "{c} = Card([{c}_head, {c}_brief, {c}_meta, {c}_buttons])\n"
        ));
        out.push_str(&format!(
            "{c}_head = CardHeader({}, {})\n",
            lit(d.title.trim()),
            lit(&format!("draft {id}"))
        ));
        out.push_str(&format!("{c}_brief = TextContent({})\n", lit(&brief)));
        out.push_str(&format!(
            "{c}_meta = TextContent({}, \"small\")\n",
            lit(&meta.join(" · "))
        ));
        out.push_str(&format!(
            "{c}_buttons = Buttons([{c}_backlog, {c}_start, {c}_discard])\n"
        ));
        out.push_str(&format!(
            "{c}_backlog = Button(\"Add to backlog\", @ToAssistant({}))\n",
            lit(&format!("draft {id}: add to backlog"))
        ));
        out.push_str(&format!(
            "{c}_start = Button(\"Start now\", @ToAssistant({}), \"secondary\")\n",
            lit(&format!("draft {id}: start now"))
        ));
        out.push_str(&format!(
            "{c}_discard = Button(\"Discard\", @ToAssistant({}), \"tertiary\", \"destructive\")\n",
            lit(&format!("draft {id}: discard"))
        ));
    }
    (out, ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_buttons_carry_the_draft_id_and_choice() {
        let drafts = vec![
            Draft {
                title: "Fix the \"flaky\" deploy".into(),
                brief: "line one\nline two".into(),
                owner: Some("agent:ops".into()),
                project: Some("sre".into()),
                ..Default::default()
            },
            Draft {
                title: "Write release notes".into(),
                brief: String::new(),
                blocked_by: vec!["0192-abc".into()],
                ..Default::default()
            },
        ];
        let (src, ids) = source(&drafts, "ab12");
        assert_eq!(ids, ["d1-ab12", "d2-ab12"]);
        assert!(
            src.starts_with("root = Card([intro, drafts], \"clear\")\ndrafts = Stack([c1, c2])\n")
        );
        for (id, c) in ids.iter().zip(["c1", "c2"]) {
            assert!(src.contains(&format!("{c}_backlog = Button(\"Add to backlog\", @ToAssistant(\"draft {id}: add to backlog\"))")), "{src}");
            assert!(src.contains(&format!("{c}_start = Button(\"Start now\", @ToAssistant(\"draft {id}: start now\"), \"secondary\")")), "{src}");
            assert!(src.contains(&format!("{c}_discard = Button(\"Discard\", @ToAssistant(\"draft {id}: discard\"), \"tertiary\", \"destructive\")")), "{src}");
            assert!(
                src.contains(&format!("\"draft {id}\"")),
                "the header names the draft"
            );
        }
        // strings are JSON literals: quotes and newlines survive the tokenizer
        assert!(
            src.contains(r#"c1_head = CardHeader("Fix the \"flaky\" deploy", "draft d1-ab12")"#)
        );
        assert!(src.contains(r#"c1_brief = TextContent("line one\nline two")"#));
        assert!(src.contains("owner `agent:ops` · project `sre` · where `theuth decides`"));
        assert!(src.contains(
            "owner `you` · project `session's` · where `theuth decides` · blocked by 0192-abc"
        ));
        assert!(src.contains(r#"c2_brief = TextContent("_No brief._")"#));
        // one statement per line, every card reachable from root
        assert!(src.lines().all(|l| l.contains(" = ")));
        assert_eq!(source(&drafts[..1], "").1, ["d1"]);
    }

    /// 70 TASK-ATTACHMENTS: the card names what is attached; the user's message
    /// refs are offered on top of the model's, once each.
    #[test]
    fn drafts_carry_attachments() {
        use agent::attach::Kind;
        let note = AttachRef {
            kind: Kind::Note,
            id: "n1".into(),
            title: "Groceries".into(),
            meta: String::new(),
        };
        let art = AttachRef {
            kind: Kind::Artifact,
            id: "toolu_1".into(),
            title: "Q3 \"report\"".into(),
            meta: "pdf".into(),
        };
        let mut refs = vec![note.clone()];
        offer(&mut refs, &[note.clone(), art.clone()]);
        assert_eq!(refs, vec![note, art]);
        let d = Draft {
            title: "Fold it".into(),
            brief: "b".into(),
            attachments: refs,
            ..Default::default()
        };
        let (src, _) = source(&[d], "");
        assert!(src.contains(r#"c1_brief = TextContent("b\n\n**Attached:** note \"Groceries\" · artifact \"Q3 \"report\"\"")"#), "{src}");
    }

    static GLOBAL_TASKS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct TasksActorGuard {
        actor: Option<kameo::actor::ActorRef<tasks::Tasks>>,
        graphs: Option<kameo::actor::ActorRef<tasks::Graphs>>,
    }

    impl Drop for TasksActorGuard {
        fn drop(&mut self) {
            if let Some(a) = self.actor.take() {
                a.kill();
            }
            if let Some(g) = self.graphs.take() {
                g.kill();
            }
            let mut reg = kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            reg.remove(tasks::TASKS_ACTOR);
            reg.remove(tasks::GRAPHS_ACTOR);
        }
    }

    struct TestDeskRouter {
        managers: std::collections::HashMap<String, String>,
    }

    #[async_trait::async_trait]
    impl tasks::DeskRouter for TestDeskRouter {
        fn desk_for(&self, _agent: &str) -> Option<String> {
            None
        }

        async fn deliver(
            &self,
            _agent: &str,
            _wake: &tasks::Wake,
            _task: Option<&tasks::Task>,
        ) -> anyhow::Result<()> {
            Ok(())
        }

        fn manager_of(&self, agent: &str) -> Option<String> {
            self.managers.get(agent).cloned()
        }

        fn agents(&self) -> Vec<String> {
            let mut set: std::collections::BTreeSet<String> =
                self.managers.keys().cloned().collect();
            set.extend(self.managers.values().cloned());
            set.into_iter().collect()
        }
    }

    async fn start_tasks_actor() -> (
        tempfile::TempDir,
        kameo::actor::ActorRef<tasks::Tasks>,
        TasksActorGuard,
    ) {
        use runtime::Plugin as _;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
        let tasks_actor = tasks::actor().expect("tasks actor started");
        let graphs_actor = tasks::graph::actor();
        let guard = TasksActorGuard {
            actor: Some(tasks_actor.clone()),
            graphs: graphs_actor,
        };
        (dir, tasks_actor, guard)
    }

    #[tokio::test]
    async fn task_draft_accepts_priority_from_root() {
        let _lock = GLOBAL_TASKS_LOCK.lock().await;
        let d: Draft = serde_json::from_value(serde_json::json!({
            "title": "Mitigate incident",
            "brief": "Page on-call and roll back.",
            "owner": "agent:ops",
            "priority": "high",
            "why": "customer traffic affected"
        }))
        .unwrap();
        let val = serde_json::to_value(&d).unwrap();
        assert_eq!(
            val.get("priority").and_then(|v| v.as_str()),
            Some("high"),
            "Draft should retain priority: {val}"
        );
        assert_eq!(
            val.get("why").and_then(|v| v.as_str()),
            Some("customer traffic affected"),
            "Draft should retain why: {val}"
        );
        let (src, _) = source(std::slice::from_ref(&d), "ab12");
        assert!(
            src.contains("priority `high` (customer traffic affected)"),
            "draft card should show priority and why: {src}"
        );

        let (_dir, tasks_actor, _guard) = start_tasks_actor().await;
        validate_draft_priorities(&tasks_actor, std::slice::from_ref(&d), "agent:theuth")
            .await
            .expect("root theuth should be allowed to draft priority on any row");
        let err = validate_draft_priorities(&tasks_actor, std::slice::from_ref(&d), "agent:mkt")
            .await
            .unwrap_err();
        assert!(
            err.contains("own rows"),
            "engineer drafting priority on another agent's row should be refused: {err}"
        );
    }

    #[tokio::test]
    async fn task_draft_accepts_bare_owner_with_priority() {
        let _lock = GLOBAL_TASKS_LOCK.lock().await;
        let d: Draft = serde_json::from_value(serde_json::json!({
            "title": "Bare owner priority draft",
            "brief": "Check bare owner parsing.",
            "owner": "ops",
            "priority": "high",
            "why": "customer impact"
        }))
        .unwrap();

        let (_dir, tasks_actor, _guard) = start_tasks_actor().await;
        validate_draft_priorities(&tasks_actor, std::slice::from_ref(&d), "agent:theuth")
            .await
            .expect("root theuth should be allowed to draft priority with bare owner name");
        validate_draft_priorities(&tasks_actor, std::slice::from_ref(&d), "agent:ops")
            .await
            .expect("engineer should be allowed to draft priority on its own bare-named row");
        let err = validate_draft_priorities(&tasks_actor, std::slice::from_ref(&d), "agent:mkt")
            .await
            .unwrap_err();
        assert!(
            err.contains("own rows"),
            "bare owner 'ops' should resolve to agent:ops and refuse other engineers: {err}"
        );
    }

    #[tokio::test]
    async fn task_draft_manager_priority_on_line_and_refused_outside_line() {
        let _lock = GLOBAL_TASKS_LOCK.lock().await;
        let (_dir, tasks_actor, _guard) = start_tasks_actor().await;
        let mut managers = std::collections::HashMap::new();
        managers.insert("ops".into(), "lead".into());
        managers.insert("mkt".into(), "sales_lead".into());
        tasks_actor
            .ask(tasks::RegisterDeskRouter(Arc::new(TestDeskRouter {
                managers,
            })))
            .await
            .unwrap();

        let d_report: Draft = serde_json::from_value(serde_json::json!({
            "title": "Report task",
            "brief": "In manager's line.",
            "owner": "agent:ops",
            "priority": "high",
            "why": "sprint priority"
        }))
        .unwrap();
        let d_bare_report: Draft = serde_json::from_value(serde_json::json!({
            "title": "Bare report task",
            "brief": "In manager's line with bare owner.",
            "owner": "ops",
            "priority": "high"
        }))
        .unwrap();
        let d_outside: Draft = serde_json::from_value(serde_json::json!({
            "title": "Outside line task",
            "brief": "Not in manager's line.",
            "owner": "agent:mkt",
            "priority": "high"
        }))
        .unwrap();

        validate_draft_priorities(&tasks_actor, &[d_report, d_bare_report], "agent:lead")
            .await
            .expect("manager should be allowed to draft priority on report's row");
        let err = validate_draft_priorities(&tasks_actor, &[d_outside], "agent:lead")
            .await
            .unwrap_err();
        assert!(
            err.contains("reporting line"),
            "manager drafting priority outside reporting line should be refused: {err}"
        );
    }

    struct FailingCallerRouter;

    #[async_trait::async_trait]
    impl tasks::DeskRouter for FailingCallerRouter {
        fn desk_for(&self, _agent: &str) -> Option<String> {
            None
        }

        async fn deliver(
            &self,
            _agent: &str,
            _wake: &tasks::Wake,
            _task: Option<&tasks::Task>,
        ) -> anyhow::Result<()> {
            Ok(())
        }

        async fn schedule_for(&self, _session: &str) -> Option<String> {
            panic!("simulated CallerOf failure");
        }
    }

    struct DraftActorsGuard {
        shutdown: tokio_util::sync::CancellationToken,
        registry: Option<kameo::actor::ActorRef<tools::ToolRegistry>>,
    }

    impl Drop for DraftActorsGuard {
        fn drop(&mut self) {
            self.shutdown.cancel();
            if let Some(r) = self.registry.take() {
                r.kill();
            }
            if let Ok(Some(a)) =
                kameo::actor::ActorRef::<artifact::ArtifactActor>::lookup(artifact::ARTIFACT_ACTOR)
            {
                a.kill();
            }
            let mut reg = kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            for name in [
                tools::REGISTRY_ACTOR,
                tools::APPROVAL_ACTOR,
                tools::ASK_ACTOR,
                tools::JOBS_ACTOR,
                artifact::ARTIFACT_ACTOR,
            ] {
                reg.remove(name);
            }
        }
    }

    #[tokio::test]
    async fn task_draft_priority_caller_lookup_error_fails_closed() {
        use runtime::Plugin as _;

        let _lock = GLOBAL_TASKS_LOCK.lock().await;
        let (dir, tasks_actor, _tasks_guard) = start_tasks_actor().await;
        tasks_actor
            .ask(tasks::RegisterDeskRouter(Arc::new(FailingCallerRouter)))
            .await
            .unwrap();

        let cfg = figment::Figment::new()
            .merge(("tools.approvals", false))
            .merge(("tools.login_path", false));
        let rt = runtime::Runtime::new(cfg, dir.path().to_path_buf());
        let reg = tools::registry::start(&rt).await.unwrap();
        Box::new(artifact::ArtifactPlugin).start(&rt).await.unwrap();
        let _actors_guard = DraftActorsGuard {
            shutdown: rt.shutdown.clone(),
            registry: Some(reg),
        };

        let session = runtime::SessionId::new();
        assert!(
            tasks_actor
                .ask(tasks::tools::CallerOf(session.to_string()))
                .await
                .is_err(),
            "test fixture requires CallerOf to fail while tasks actor remains alive"
        );

        let helper = Arc::new(crate::helper::Helper::new(rt.shutdown.clone()));
        let tool = TaskDraftTool {
            core: Arc::new(Core::new(rt, helper)),
        };
        let cx = ToolCx {
            session,
            call_id: "call_draft_fail_closed".into(),
            quiet: false,
            resources: tools::SessionResources::durable_arc(dir.path()),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        };
        let out = tool
            .call(
                TaskDraftArgs {
                    tasks: vec![Draft {
                        title: "High-priority draft without owner".into(),
                        brief: "Must fail closed if CallerOf errors.".into(),
                        owner: None,
                        priority: Some(tasks::Priority::High),
                        ..Default::default()
                    }],
                },
                cx,
            )
            .await
            .unwrap();

        assert!(
            out.is_error,
            "CallerOf failure must refuse drafting priority rather than treating caller as user: {}",
            out.content
        );
        assert!(
            out.structured.is_none(),
            "refused draft must not return a draft card: {:?}",
            out.structured
        );
        assert!(
            out.content.contains("is not a task owner"),
            "refusal should explain that unknown caller is not a task owner: {}",
            out.content
        );
    }

    #[tokio::test]
    async fn validate_draft_priorities_refuses_unparseable_actor_without_owner() {
        let _lock = GLOBAL_TASKS_LOCK.lock().await;
        let (_dir, tasks_actor, _guard) = start_tasks_actor().await;

        let without_owner = Draft {
            title: "Unparseable caller priority".into(),
            brief: "Must not fall back to Owner::User when actor is unparseable.".into(),
            owner: None,
            priority: Some(tasks::Priority::High),
            ..Default::default()
        };
        let err = validate_draft_priorities(
            &tasks_actor,
            std::slice::from_ref(&without_owner),
            "unknown:abc",
        )
        .await
        .expect_err("unparseable actor without explicit owner must be refused");
        assert!(
            err.contains("is not a task owner"),
            "expected unparseable-actor refusal, got: {err}"
        );

        let with_owner = Draft {
            owner: Some("user".into()),
            ..without_owner
        };
        if let Err(explicit_err) = validate_draft_priorities(
            &tasks_actor,
            std::slice::from_ref(&with_owner),
            "unknown:abc",
        )
        .await
        {
            assert!(
                !explicit_err.contains("is not a task owner"),
                "explicit owner should not hit the unparseable-actor owner error: {explicit_err}"
            );
        }
    }

    #[tokio::test]
    async fn task_draft_accept_follows_item_defaulting_and_explicit_item() {
        use runtime::Plugin as _;

        let _lock = GLOBAL_TASKS_LOCK.lock().await;
        let (dir, tasks_actor, _tasks_guard) = start_tasks_actor().await;

        let cfg = figment::Figment::new()
            .merge(("tools.approvals", false))
            .merge(("tools.login_path", false));
        let rt = runtime::Runtime::new(cfg, dir.path().to_path_buf());
        let reg = tools::registry::start(&rt).await.unwrap();
        tasks::tools::register(&reg).await;
        Box::new(artifact::ArtifactPlugin).start(&rt).await.unwrap();
        let _actors_guard = DraftActorsGuard {
            shutdown: rt.shutdown.clone(),
            registry: Some(reg.clone()),
        };

        let session = runtime::SessionId::new();

        // Create an explicit item in project "theuth".
        let plan_item = tasks_actor
            .ask(tasks::CreateItem {
                input: tasks::ItemCreate {
                    name: "Launch plan".into(),
                    outcome: "Ship the launch plan cleanly".into(),
                    project: Some("theuth".into()),
                    owner: tasks::Owner::User,
                },
                actor: "user".into(),
            })
            .await
            .unwrap();

        let helper = Arc::new(crate::helper::Helper::new(rt.shutdown.clone()));
        let tool = TaskDraftTool {
            core: Arc::new(Core::new(rt, helper)),
        };
        let cx = ToolCx {
            session,
            call_id: "call_draft_items".into(),
            quiet: false,
            resources: tools::SessionResources::durable_arc(dir.path()),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        };
        let d_upkeep = Draft {
            title: "Triage flaky CI".into(),
            brief: "Investigate intermittent timeout.".into(),
            owner: Some("user".into()),
            project: Some("theuth".into()),
            done_when: Some("CI passes cleanly".into()),
            ..Default::default()
        };
        let d_explicit = Draft {
            title: "Write launch blog".into(),
            brief: "Draft and publish launch post.".into(),
            owner: Some("user".into()),
            project: Some("theuth".into()),
            done_when: Some("Post published".into()),
            item: Some(plan_item.id.0.clone()),
            ..Default::default()
        };

        // Card source surfaces explicit item when provided.
        let (card_src, _) = source(&[d_upkeep.clone(), d_explicit.clone()], "i123");
        assert!(
            card_src.contains(&format!("item `{}`", plan_item.id.0)),
            "draft card should show explicit item: {card_src}"
        );

        let draft_out = tool
            .call(
                TaskDraftArgs {
                    tasks: vec![d_upkeep.clone(), d_explicit.clone()],
                },
                cx,
            )
            .await
            .unwrap();
        assert!(
            !draft_out.is_error,
            "task_draft failed: {}",
            draft_out.content
        );
        let drafts_json = draft_out.structured.unwrap();
        assert!(drafts_json["drafts"][0]["item"].is_null());
        assert_eq!(
            drafts_json["drafts"][1]["item"].as_str(),
            Some(plan_item.id.0.as_str())
        );

        // Accept draft 0 (no item -> state: backlog via task_create) -> lands in project Upkeep.
        let mut accept_upkeep_args = serde_json::json!({
            "title": d_upkeep.title,
            "brief": d_upkeep.brief,
            "state": "backlog",
            "owner": d_upkeep.owner,
            "project": d_upkeep.project,
            "done_when": d_upkeep.done_when,
        });
        if let Some(it) = drafts_json["drafts"][0]["item"].as_str() {
            accept_upkeep_args["item"] = serde_json::Value::String(it.to_owned());
        }
        let tc0 = reg
            .ask(tools::Invoke(tools::ToolCall {
                id: "tc_draft_0".into(),
                name: "task_create".into(),
                args: accept_upkeep_args,
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!tc0.is_error, "accept draft 0 failed: {}", tc0.content);

        // Accept draft 1 (explicit item -> state: todo via task_create) -> lands in plan_item.
        let mut accept_explicit_args = serde_json::json!({
            "title": d_explicit.title,
            "brief": d_explicit.brief,
            "state": "todo",
            "owner": d_explicit.owner,
            "project": d_explicit.project,
            "done_when": d_explicit.done_when,
        });
        if let Some(it) = drafts_json["drafts"][1]["item"].as_str() {
            accept_explicit_args["item"] = serde_json::Value::String(it.to_owned());
        }
        let tc1 = reg
            .ask(tools::Invoke(tools::ToolCall {
                id: "tc_draft_1".into(),
                name: "task_create".into(),
                args: accept_explicit_args,
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!tc1.is_error, "accept draft 1 failed: {}", tc1.content);

        let all_tasks = tasks_actor
            .ask(tasks::ListTasks(tasks::TaskFilter {
                project: Some("theuth".into()),
                ..Default::default()
            }))
            .await
            .unwrap();
        let t_upkeep = all_tasks
            .iter()
            .find(|t| t.title == "Triage flaky CI")
            .expect("accepted draft 0 task exists");
        let upkeep_id = t_upkeep
            .item
            .clone()
            .expect("accepted draft with no item must default to project Upkeep");
        let upkeep_item = tasks_actor.ask(tasks::GetItem(upkeep_id)).await.unwrap();
        assert!(upkeep_item.is_upkeep);
        assert_eq!(upkeep_item.name, "Upkeep");
        assert_eq!(upkeep_item.project.as_deref(), Some("theuth"));

        let t_explicit = all_tasks
            .iter()
            .find(|t| t.title == "Write launch blog")
            .expect("accepted draft 1 task exists");
        assert_eq!(t_explicit.item.as_ref(), Some(&plan_item.id));
    }

    struct RoleTestRouter {
        managers: std::collections::HashMap<String, String>,
        roles: std::collections::HashMap<String, Vec<String>>,
    }

    #[async_trait::async_trait]
    impl tasks::DeskRouter for RoleTestRouter {
        fn desk_for(&self, _agent: &str) -> Option<String> {
            None
        }

        async fn deliver(
            &self,
            _agent: &str,
            _wake: &tasks::Wake,
            _task: Option<&tasks::Task>,
        ) -> anyhow::Result<()> {
            Ok(())
        }

        fn manager_of(&self, agent: &str) -> Option<String> {
            self.managers.get(agent).cloned()
        }

        fn roles_of(&self, agent: &str) -> Vec<String> {
            self.roles.get(agent).cloned().unwrap_or_default()
        }

        fn has_agent(&self, agent: &str) -> Option<bool> {
            Some(self.roles.contains_key(agent))
        }

        fn agents(&self) -> Vec<String> {
            self.roles.keys().cloned().collect()
        }
    }

    /// 243 §3 D: a draft card carries `graph`, `params`, and `assign`, refuses invalid graphs /
    /// missing required params / invalid assigns before publishing a card, and pressing 'add to
    /// backlog' / 'start now' files the task with them intact.
    #[tokio::test]
    async fn task_draft_carries_graph_params_assign_and_files_them() {
        use runtime::Plugin as _;

        let _lock = GLOBAL_TASKS_LOCK.lock().await;
        let (dir, tasks_actor, _tasks_guard) = start_tasks_actor().await;
        tasks_actor
            .ask(tasks::RegisterDeskRouter(Arc::new(RoleTestRouter {
                managers: std::collections::HashMap::from([
                    ("dev-1".into(), "lead".into()),
                    ("rev-1".into(), "lead".into()),
                ]),
                roles: std::collections::HashMap::from([
                    ("lead".into(), vec!["lead".into()]),
                    ("dev-1".into(), vec!["builder".into(), "doer".into()]),
                    ("rev-1".into(), vec!["reviewer".into()]),
                ]),
            })))
            .await
            .unwrap();

        let cfg = figment::Figment::new()
            .merge(("tools.approvals", false))
            .merge(("tools.login_path", false));
        let rt = runtime::Runtime::new(cfg, dir.path().to_path_buf());
        let reg = tools::registry::start(&rt).await.unwrap();
        tasks::tools::register(&reg).await;
        Box::new(artifact::ArtifactPlugin).start(&rt).await.unwrap();
        let _actors_guard = DraftActorsGuard {
            shutdown: rt.shutdown.clone(),
            registry: Some(reg.clone()),
        };

        let session = runtime::SessionId::new();
        let helper = Arc::new(crate::helper::Helper::new(rt.shutdown.clone()));
        let tool = TaskDraftTool {
            core: Arc::new(Core::new(rt, helper)),
        };
        let make_cx = |call_id: &str| ToolCx {
            session,
            call_id: call_id.into(),
            quiet: false,
            resources: tools::SessionResources::durable_arc(dir.path()),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        };

        // 1. Draft missing required param `repo` on `software-feature` is refused before publishing.
        let bad = tool
            .call(
                TaskDraftArgs {
                    tasks: vec![Draft {
                        title: "Add feature without repo".into(),
                        brief: "Missing repo param".into(),
                        owner: Some("user".into()),
                        graph: Some("software-feature".into()),
                        ..Default::default()
                    }],
                },
                make_cx("call_bad_graph_param"),
            )
            .await
            .unwrap();
        assert!(bad.is_error, "expected error: {}", bad.content);
        assert!(bad.structured.is_none());
        assert!(
            bad.content.contains("missing required param 'repo'"),
            "got: {}",
            bad.content
        );

        // 2. Draft with invalid explicit assign (dev-1 does not hold `reviewer`) is refused.
        let bad_assign = tool
            .call(
                TaskDraftArgs {
                    tasks: vec![Draft {
                        title: "Bad assign".into(),
                        brief: "b".into(),
                        owner: Some("user".into()),
                        graph: Some("simple".into()),
                        assign: BTreeMap::from([("reviewer".into(), "dev-1".into())]),
                        ..Default::default()
                    }],
                },
                make_cx("call_bad_graph_assign"),
            )
            .await
            .unwrap();
        assert!(
            bad_assign.is_error,
            "expected error: {}",
            bad_assign.content
        );
        assert!(
            bad_assign.content.contains("does not hold role reviewer"),
            "got: {}",
            bad_assign.content
        );

        // 3. Valid drafts carrying graph, params, and assign render on cards and file cleanly.
        let d_backlog = Draft {
            title: "Ship feature via graph".into(),
            brief: "Implement feature X.".into(),
            owner: Some("user".into()),
            project: Some("theuth".into()),
            done_when: Some("Tests pass".into()),
            graph: Some("software-feature".into()),
            params: BTreeMap::from([("repo".into(), "/tmp/repo".into())]),
            assign: BTreeMap::from([("reviewer".into(), "rev-1".into())]),
            ..Default::default()
        };
        let d_start = Draft {
            title: "Run simple check".into(),
            brief: "Do and check.".into(),
            owner: Some("user".into()),
            project: Some("theuth".into()),
            done_when: Some("Checked".into()),
            graph: Some("simple".into()),
            assign: BTreeMap::from([
                ("doer".into(), "dev-1".into()),
                ("reviewer".into(), "rev-1".into()),
            ]),
            ..Default::default()
        };
        let (card_src, _) = source(&[d_backlog.clone(), d_start.clone()], "g123");
        assert!(
            card_src.contains("graph `software-feature`")
                && card_src.contains("params `repo=/tmp/repo`")
                && card_src.contains("assign `reviewer=rev-1`"),
            "draft card must surface graph/params/assign: {card_src}"
        );

        let draft_out = tool
            .call(
                TaskDraftArgs {
                    tasks: vec![d_backlog.clone(), d_start.clone()],
                },
                make_cx("call_valid_graph_drafts"),
            )
            .await
            .unwrap();
        assert!(
            !draft_out.is_error,
            "task_draft failed: {}",
            draft_out.content
        );
        let drafts_json = draft_out.structured.unwrap();
        assert_eq!(
            drafts_json["drafts"][0]["graph"].as_str(),
            Some("software-feature")
        );
        assert_eq!(
            drafts_json["drafts"][0]["params"]["repo"].as_str(),
            Some("/tmp/repo")
        );
        assert_eq!(
            drafts_json["drafts"][0]["assign"]["reviewer"].as_str(),
            Some("rev-1")
        );

        // Press 'Add to backlog' on draft 0 -> files via task_create with graph, params, assign.
        let tc0 = reg
            .ask(tools::Invoke(tools::ToolCall {
                id: "tc_graph_backlog".into(),
                name: "task_create".into(),
                args: serde_json::json!({
                    "title": d_backlog.title,
                    "brief": d_backlog.brief,
                    "state": "backlog",
                    "owner": d_backlog.owner,
                    "project": d_backlog.project,
                    "done_when": d_backlog.done_when,
                    "graph": drafts_json["drafts"][0]["graph"],
                    "params": drafts_json["drafts"][0]["params"],
                    "assign": drafts_json["drafts"][0]["assign"],
                }),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!tc0.is_error, "backlog task_create failed: {}", tc0.content);

        // Press 'Start now' on draft 1 -> files via task_create with state: todo, enters stage `do`.
        let tc1 = reg
            .ask(tools::Invoke(tools::ToolCall {
                id: "tc_graph_start".into(),
                name: "task_create".into(),
                args: serde_json::json!({
                    "title": d_start.title,
                    "brief": d_start.brief,
                    "state": "todo",
                    "owner": d_start.owner,
                    "project": d_start.project,
                    "done_when": d_start.done_when,
                    "graph": drafts_json["drafts"][1]["graph"],
                    "params": drafts_json["drafts"][1]["params"],
                    "assign": drafts_json["drafts"][1]["assign"],
                }),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(
            !tc1.is_error,
            "start-now task_create failed: {}",
            tc1.content
        );

        let all_tasks = tasks_actor
            .ask(tasks::ListTasks(tasks::TaskFilter {
                project: Some("theuth".into()),
                ..Default::default()
            }))
            .await
            .unwrap();

        let t_backlog = all_tasks
            .iter()
            .find(|t| t.title == "Ship feature via graph")
            .expect("backlog graph task created");
        assert_eq!(t_backlog.state, tasks::TaskState::Backlog);
        assert_eq!(t_backlog.graph.as_deref(), Some("software-feature@0"));
        assert_eq!(
            t_backlog.params.get("repo").map(String::as_str),
            Some("/tmp/repo")
        );
        assert_eq!(
            t_backlog.params.get("base").map(String::as_str),
            Some("main")
        );
        assert_eq!(
            t_backlog.assign.get("reviewer"),
            Some(&tasks::Owner::Agent("rev-1".into()))
        );

        let t_start = all_tasks
            .iter()
            .find(|t| t.title == "Run simple check")
            .expect("start-now graph task created");
        assert_eq!(t_start.state, tasks::TaskState::Todo);
        assert_eq!(t_start.graph.as_deref(), Some("simple@0"));
        assert_eq!(t_start.stage.as_deref(), Some("do"));
        assert_eq!(t_start.owner, tasks::Owner::Agent("dev-1".into()));
        assert_eq!(
            t_start.assign.get("reviewer"),
            Some(&tasks::Owner::Agent("rev-1".into()))
        );
    }

    #[test]
    fn task_draft_refuses_unknown_fields() {
        let err = serde_json::from_value::<TaskDraftArgs>(serde_json::json!({
            "tasks": [{ "title": "t", "brief": "b" }],
            "bogus": true
        }))
        .unwrap_err()
        .to_string();
        assert!(err.contains("unknown field"), "{err}");

        let err = serde_json::from_value::<TaskDraftArgs>(serde_json::json!({
            "tasks": [{ "title": "t", "brief": "b", "bogus_draft_field": 1 }]
        }))
        .unwrap_err()
        .to_string();
        assert!(err.contains("unknown field"), "{err}");
    }
}
