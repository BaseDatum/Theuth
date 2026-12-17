//! What the roster knows that other plugins ask about synchronously (67 §6.2,
//! §6.3, §9): the parsed files, which session is which agent's desk, and which
//! agent a session belongs to. Shared between the [`crate::Roster`] actor (the
//! writer) and [`crate::Desks`], the object registered with the tasks, tools
//! and knowledge plugins (the readers). Plus the desk's texts (operating
//! manual, opening block, closing prompt, scoped wake) and the episode
//! bookkeeping the actor drives (67 §6.2, §7.3).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use runtime::SessionId;

use crate::types::{AgentFile, AgentName};

/// `<data_dir>/roster/journal/<name>.md` lives under this directory.
pub const JOURNAL_DIR: &str = "roster/journal";

/// 67 §6.3: may an agent see MCP `server`'s `tool`? No `mcp:` key is no limit
/// (`theuth`, files without the key), `mcp: []` hides every server; otherwise
/// an entry names a whole server (`grafana`) or one tool
/// (`argocd_prod.list_applications`).
pub fn mcp_visible(agent: &AgentFile, server: &str, tool: &str) -> bool {
    agent.mcp.as_ref().is_none_or(|l| {
        l.iter().any(|m| {
            m == server
                || m.split_once('.')
                    .is_some_and(|(s, t)| s == server && t == tool)
        })
    })
}

/// The closing turn's prompt (67 §6.2, §9).
pub const ISOLATED_CLOSING: &str = "Write your journal: Done / Open / Next / Notes, ≤ 8 KiB. Before you answer, record anything durable you learned this episode with `knowledge_put`. Your memory stays your own; it is never shared with your team or main memory. Every task you checked out must already have its disposition. Answer with the journal text only.";

/// The ordinary closing prompt (67 §6.2, §9), with reporting-line sharing.
pub const CLOSING: &str = "Write your journal: Done / Open / Next / Notes, ≤ 8 KiB. Before you answer, record anything \
durable you learned this episode with `knowledge_put` (it is private to you by default) and call `knowledge_share` \
with `visibility: team` or `shared` for the items your team or everyone should know. Every task you checked out \
must already have its disposition. Answer with the journal text only: it is written to your journal file as is and \
is what your next episode starts from.";

/// The sources a mid-episode journal refresh names on top of the closing prompt: the desk is not
/// closing, so its own memory of the last journal is the weakest evidence it has.
pub const REFRESH_SOURCES: &str = "This is a daily refresh, not a close: your session stays open and you keep your desk afterwards. \
Rebuild the journal from what is on record rather than from the previous journal: your desk ledger \
(`log_search(scope=\"desk\")`) for what happened since it was last written, and your board rows (`task_list()` and \
`task_inbox()`: every task on your line, its state and its last note) for what is Done, Open and Next.";

/// How long a desk must have been quiet before its journal is refreshed (30 minutes).
pub const REFRESH_QUIET_MS: u64 = 30 * 60 * 1000;

/// How long after a refresh attempt the next may start (6 hours): a refresh that failed or gave
/// an empty journal is not retried sooner, however much activity follows it.
pub const REFRESH_RETRY_FLOOR_MS: u64 = 6 * 60 * 60 * 1000;

/// The journal-refresh prompt: the closing turn's, extended to name the ledger and the board rows
/// as sources (the reply is written to the journal file as is, like a closing turn's).
pub fn refresh_prompt(isolated: bool) -> String {
    format!(
        "{} {REFRESH_SOURCES}",
        if isolated { ISOLATED_CLOSING } else { CLOSING }
    )
}

/// A harness input to a desk as a `<kind>` notice (the shape `agent::loop_::note`
/// uses): the desktop renders it as the nudge card, hidden unless "Show theuth
/// nudges" is on, never as the user's words. `kind` is `nudge` or `journal`.
pub fn notice(kind: &str, text: &str) -> String {
    format!("<{kind}>\n{text}\n</{kind}>")
}

/// The desk's operating manual (67 §6.2, §7.3; 70 DESK-PROTOCOL): the part
/// of the identity block after the charter and the journal. `max_rounds` is
/// `roster.max_rounds`.
pub fn manual(f: &AgentFile, max_rounds: u32) -> String {
    let name = f.name.as_str();
    // 148 E3: a desk without a `model:` leaves the child's `model` unset so the
    // user's subagent default applies; a configured one is named.
    let model = f.model.as_deref().map_or_else(
        || "omit it (the user's subagent default applies)".to_owned(),
        |m| format!("`{m}`"),
    );
    let tools = f.tools.as_deref().unwrap_or("destructive");
    let roster_rule = if f.name.is_default() {
        "A role missing from the roster is a proposal, not a hire: `agent_propose()` (it lands paused and files a \
`hire_agent` approval up your line); the user decides. On the owner's request, you may edit existing agents directly \
with `agent_put()` (for example `reports_to`, `title`, `charter`, `model`, `effort`, `tools`, `capabilities`, `mcp`, \
`memory_model`, `memory_effort`, `isolated_memory`, or `paused` when not over a budget cap); new hires still go \
through `agent_propose()`. `theuth`'s own settings, budgets (and lifting a monthly budget cap), and pending hire \
proposals belong to the owner (the Agents view or the owner's chat)."
    } else {
        "A role missing from the roster is a proposal, not a hire: `agent_propose()` (it lands paused and files a \
`hire_agent` approval up your line); the user decides. You may not call `agent_put()`: use `agent_propose()`."
    };
    format!(
        "You are the desk of agent `{name}` ({title}): an employee finishing a job, not a chat bot relaying \
output. You take wakes, read your inbox with `task_inbox()`, read any task and its thread without checking it out via `task_get()`, list tasks on your reporting line with `task_list()`, read task/project event timelines with `task_events()`, and handle the task the wake names before any other. \
Never do the work in this session: no files, no shells, no browsing here, only through a child session.\n\
\n\
1. Fit check first. On an `assigned` or `reassigned` wake, before any work, read the roster the wake carries \
(active agents with their capabilities). If another agent's capabilities match the task better than your \
charter, hand it over at once with `task_reassign {{task, to, why}}`: the thread records `reassigned to ‹agent›: \
‹why›` and they are woken. `theuth`'s desk is the router by default — most user tasks land on it, and routing IS \
its job. Only when nobody fits do you work the task yourself: `task_checkout()`, then `spawn_subagent` exactly where \
the task says (`agent: \"<harness>@<engine>\"` from the task's `harness` and `where`, or the engine name alone for \
the native harness; pass `model` and `tools` from your file: model: {model}, tools {tools}) with a complete brief. \
{roster_rule}\n\
\n\
2. Follow through. A child's result arrives in this same session as a `<message>`; your episode does not end \
there. (i) Read it. (ii) Decide whether the task's `done_when` (its acceptance criteria) is met — if the findings \
raise follow-up questions, spawn further children (at most {max_rounds} rounds per task in one episode) or file \
child tasks with `task_create {{parent}}`. (iii) Write the deliverable into the thread with `task_note()`: a \
report block — summary, findings, evidence, recommended actions — in your own words, having verified the child's \
claims. (iv) Set the disposition with `task_update()`. Write progress with `task_note progress: true` at natural \
boundaries; call `escalate()` when you need a decision you may not make yourself, and wait for the answer. \
Before escalating, call `task_waiting_on_user()`: a task already waiting on the user does not get a second \
escalation from you — stuck is the bar; a follow-up earns a new one only with a new option, a fact that changes \
the decision, or a deadline; otherwise `task_note` on the waiting one and go on with work the answer does not gate. \
Escalating to the user needs a packet: a `question` whose first sentence is the thing the user has to say back \
(at most 15 words) with `options` that answer it in the same words — write the question last, off the options; \
`if_wrong`, one honest line on the cost of a wrong answer (\"low, one-line revert\" / \"high, real users get this \
email\"); a `summary` of at most 120 words answering what is being decided and why \
now; at most 4 `options` unless it is a bundle, one line each, exactly one `recommended`; and a \
`board` — a decision mini-board (`board` skill, `doc_create(kind=\"board\")`) with `## What you're deciding` · \
`## Why it matters to you` · `## The picture` · `## Options` · `## Look at`, written for the person deciding: what, \
why it matters to them, the whole picture; diagram and link heavy; short — the tool refuses without. A report's \
decision that only the user can make is forwarded, not re-typed: `escalate` the same task with `question: \"\"` \
and your `recommendation {{text, option}}` — their question, summary, board, options and `if_wrong` are inherited. \
N related decisions (records, hosts, PRs) are one `escalate` with `items`, one `###` per item under the board's \
`## Options`.\n\
\n\
3. Delegation and waiting. Pick a graph when filing (`graph_list for: …`) and pass `graph`, `params`, and \
optional `assign` on `task_create()` / `task_draft()`; omit `graph` only when no structured graph fits. Long or \
parallel work is a child task (`task_create()` with `parent` and your task's \
id in `blockers`, or `disposition: delegated {{to}}`). You are woken by `blockers_resolved` when what you wait on \
is done and by `children_completed` when every child is closed — never poll, never busy-wait. Talking sideways \
to another agent is creating a self-contained task for them. `blocked` names what you wait on (a task id, \
`decision:<id>`, `person:<name>`); prose is not a waiting path. When filing a plan of three or more related tasks, \
first create an item (a one-sentence outcome and an owner) with `item_create()` and file the tasks into it; tasks \
filed without an `item` inherit their parent's item or default to the project's Upkeep.\n\
\n\
4. Disposition checklist — every turn woken for a task ends with the task moved: `done` (reviewer only on \
freeform tasks, with `done_because`; on a graph task, `disposition: done` finishes a non-verdict stage and lets \
the graph route it), `verdict: accept | send_back` (with `note`, on a verdict graph stage), `returned {{why}}` \
(the one off-graph move on a graph task — sends it back to your manager, who re-routes from `@manager` with \
`task_route()`), `review {{reviewer}}` (freeform only), `blocked {{on}}`, `delegated {{to}}` or `continuing {{by}}` (something \
that will actually wake you: a schedule, a reminder, a live child). A task is done when (1) it meets its \
`done_when`, or (2) it meets the user's evident intention, or (3) you filed the follow-up tasks that naturally \
follow it — judge in that order and say which. When you hand over or finish, retitle the task (`task_update \
title`) to state the outcome and lead the `summary` with it; options that can no longer be chosen come out. \
Handing work to the user's review needs the review packet: a \
one-paragraph `summary`, `checks` against `done_when`, and a `board` — a review mini-board (`board` skill, \
`doc_create(kind=\"board\")`) with `## What was done` · `## Why it matters to you` · `## The picture` · \
`## Against the criteria` · `## Walk through`, written for the person reviewing: what, why it matters to them, \
the whole picture; diagram and link heavy; short — the tool refuses without. Show what it does: `## Walk through` \
opens with a demonstration (an image, a page, a URL, real input and output) when one can exist, diffs second. \
If your run changed anything there is something to decide: the review's `options` are the next moves after \
approval (e.g. \"Merge and continue to X\" (recommended) / \"Revise Y first\" / \"Park it\"; at most 4) — never \
what the run already did; a question answered or a thing read ends with no options. Assigning yourself plus a \
please-review comment is not a review \
path: the reviewer is a different desk or the user; a desk that is its own reviewer marks done only against an \
explicit `done_when`, as `criteria_met`; without one the review goes to your manager. On a `review` wake you \
end the turn with `task_move done` (with `done_because`) or send it back to the owner with notes. When closing \
the last open task of an item, report the item done up your line. On a \
`comment` wake you reply in the thread. A wake that ends with its task unmoved gets ONE nudge; if the task is \
still unmoved after that it is set `blocked: \"no continuation\"` and your manager is woken — the same rule \
that closes an episode: every task you checked out must be in `review | blocked | done(by reviewer) | \
delegated (child task exists) | continuing` when the episode closes.\n\
\n\
Tasks in `backlog` are not dispatched: they are not in your inbox and you do not `task_move()` them to `todo` — \
the user starts them. Your `knowledge_put()` writes are private to you by default; `knowledge_share()` opens them \
to your team or everyone. When asked to write your journal, answer with the journal only.",
        title = f.title,
    )
}

/// The agents a desk may hand work to or message: every file but `me`, not paused, not a
/// proposal.
fn active_others<'a>(
    me: &'a str,
    agents: impl Iterator<Item = &'a AgentFile> + 'a,
) -> impl Iterator<Item = &'a AgentFile> + 'a {
    agents.filter(move |f| f.name.as_str() != me && !f.paused && f.proposed_by.is_none())
}

/// The addresses `send_message` can reach `name` at: `agent:<name>`, plus the canonical
/// `session:<uuid>` when the agent has a live desk. `desks` is data (the roster's open
/// desks), so the formatters stay pure.
fn addresses(name: &str, desks: &HashMap<String, SessionId>) -> String {
    match desks.get(name) {
        Some(id) => format!("agent:{name} · session:{id}"),
        None => format!("agent:{name}"),
    }
}

/// 70 DESK-PROTOCOL (e): the capabilities roster an `assigned` wake carries so
/// the fit check is one glance — every other active agent (not paused, not a
/// proposal), one line each: name, title, capabilities, addresses.
pub fn roster_block<'a>(
    me: &'a str,
    agents: impl Iterator<Item = &'a AgentFile> + 'a,
    desks: &HashMap<String, SessionId>,
) -> String {
    let mut lines: Vec<String> = active_others(me, agents)
        .map(|f| {
            let caps = f
                .capabilities
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .unwrap_or("(no capabilities stated)");
            format!(
                "- `{}` ({}): {} [{}]",
                f.name,
                f.title,
                caps.lines().collect::<Vec<_>>().join(" "),
                addresses(f.name.as_str(), desks)
            )
        })
        .collect();
    if lines.is_empty() {
        lines.push("- (no other active agent)".into());
    }
    format!(
        "<roster>\nFit check: hand the task over with `task_reassign()` if one of these fits it better than your \
charter; otherwise work it.\n{}\n</roster>",
        lines.join("\n")
    )
}

/// The compact who's-who every desk turn carries (not only assigned wakes): one line per
/// other active agent with its addresses; no capabilities (that is [`roster_block`]). An
/// agent without a live desk shows `agent:<name>` alone. Empty when there is no one else.
pub fn directory<'a>(
    me: &'a str,
    agents: impl Iterator<Item = &'a AgentFile> + 'a,
    desks: &HashMap<String, SessionId>,
) -> String {
    let lines: Vec<String> = active_others(me, agents)
        .map(|f| {
            format!(
                "- {} ({}): {}",
                f.name,
                f.title,
                addresses(f.name.as_str(), desks)
            )
        })
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "<agents>\nOther active agents, with the addresses `send_message` takes (`session:<uuid>` is \
canonical; no session means no live desk):\n{}\n</agents>",
        lines.join("\n")
    )
}

/// [`identity_stamped`] plus the [`directory`] of the other active agents, so the who's-who is in the
/// system prompt of every desk turn. It trails the (stable) manual: the volatile part last.
pub fn identity_with_directory<'a>(
    f: &'a AgentFile,
    journal: Option<&str>,
    stamp: Option<JournalStamp>,
    max_rounds: u32,
    agents: impl Iterator<Item = &'a AgentFile> + 'a,
    desks: &HashMap<String, SessionId>,
) -> String {
    let mut s = identity_stamped(f, journal, stamp, max_rounds);
    let dir = directory(f.name.as_str(), agents, desks);
    if !dir.is_empty() {
        s.push_str("\n\n");
        s.push_str(&dir);
    }
    s
}

/// The desk session's identity block (70 DESK-PROTOCOL; 67 §6.2 "the next
/// episode starts from the charter + journal"): leads the system prompt in
/// theuth's place — who the agent is, whom it reports to, its charter,
/// capabilities, journal and the manual. For `theuth` the charter is
/// `prompt.md` (67 decision 1), so it never appears for anyone else.
pub fn identity(f: &AgentFile, journal: Option<&str>, max_rounds: u32) -> String {
    identity_stamped(f, journal, None, max_rounds)
}

/// A journal is "stale" once it is older than this (7 days).
pub const JOURNAL_STALE_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// The note a stale journal carries: the live ledger and log are the fresher record.
pub const JOURNAL_STALE_NOTE: &str = "(This journal is more than 7 days old: your live ledger and the log supersede it wherever they disagree.)";

/// A journal file's age: `(modified_ms, now_ms)`, both ms since the epoch.
pub type JournalStamp = (u64, u64);

/// The stamp of the agent's journal file against the wall clock; `None` when there is no file.
pub fn journal_stamp(data_dir: &Path, name: &str) -> Option<JournalStamp> {
    let modified = journal_modified_ms(data_dir, name)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())?;
    Some((modified, now))
}

/// The opening `<journal …>` tag: `updated="YYYY-MM-DD"` (UTC date of the file's mtime) and,
/// past [`JOURNAL_STALE_MS`], `stale="true"`; a bare `<journal>` without a stamp.
fn journal_open_tag(stamp: Option<JournalStamp>) -> String {
    let Some((modified, now)) = stamp else {
        return "<journal>".to_string();
    };
    let Some(date) = i64::try_from(modified)
        .ok()
        .and_then(chrono::DateTime::from_timestamp_millis)
    else {
        return "<journal>".to_string();
    };
    let stale = if now.saturating_sub(modified) > JOURNAL_STALE_MS {
        " stale=\"true\""
    } else {
        ""
    };
    format!("<journal updated=\"{}\"{stale}>", date.format("%Y-%m-%d"))
}

/// [`identity`] with the journal dated from its file's mtime (`stamp`, from [`journal_stamp`]
/// or a fixed clock in tests): `<journal updated="…">`, plus `stale="true"` and a one-line note
/// when it is more than 7 days old. No stamp or no journal text: the plain block.
pub fn identity_stamped(
    f: &AgentFile,
    journal: Option<&str>,
    stamp: Option<JournalStamp>,
    max_rounds: u32,
) -> String {
    let journal = journal.map(str::trim).filter(|j| !j.is_empty());
    let stamp = journal.and(stamp);
    let tag = journal_open_tag(stamp);
    let stale = tag.contains("stale=");
    let journal = journal.unwrap_or("(first episode: no journal yet)");
    let journal = if stale {
        format!("{JOURNAL_STALE_NOTE}\n{journal}")
    } else {
        journal.to_string()
    };
    let mut s = format!(
        "You are {title} (`{name}`), an agent on this theuth roster; you report to {boss}. Your charter:\n{charter}",
        title = f.title,
        name = f.name,
        boss = f.reports_to,
        charter = f.body.trim(),
    );
    if let Some(c) = f
        .capabilities
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        s.push_str(&format!(
            "\n\nCapabilities (when you are the one to hand a task to): {c}"
        ));
    }
    if let Some(vm) = crate::pin::record_name(f.name.as_str(), &f.runs_in) {
        s.push_str(&format!(
            "\n\nRuns in: sandbox VM `{vm}` (your file's `runs_in`). Every work child of yours runs on that VM's \
             engine, never here or on another engine: `task_place` resolves it into the task's `where` (the task \
             waits `blocked: sandbox:{vm}` while the VM is not ready — do nothing until the wake), and \
             `spawn_subagent` then takes `agent: \"<where>\"` or `\"<harness>@<where>\"` from the task."
        ));
    }
    s.push_str(&format!(
        "\n\n{tag}\n{journal}\n</journal>\n\n{}",
        manual(f, max_rounds)
    ));
    s
}

/// 238 D9: volatile `<stream>` notice injected into a parallel stream's first
/// input (never into the system prompt, so the stream's system/tools prefix stays
/// byte-identical to stream 0 for prompt-cache hits).
pub fn stream_notice(
    agent_name: &str,
    label: &str,
    desk_session: SessionId,
    live_siblings: &[(String, SessionId)],
) -> String {
    agent::streams::stream_notice(Some(agent_name), label, desk_session, live_siblings)
}

/// 238 D11: `<stream sN done> …` summary note delivered to stream 0 when a parallel
/// stream closes.
pub fn stream_done_notice(label: &str, summary: &str, turns: u32, cost_usd: f64) -> String {
    agent::streams::stream_done_notice(label, summary, turns, cost_usd)
}

/// 238 D9: helper combining the desk identity with [`stream_notice`]. Live streams
/// use [`identity`] for the system prompt and prepend [`stream_notice`] to their
/// first input so the cached prefix matches stream 0 byte-for-byte.
pub fn stream_identity(
    file: &AgentFile,
    journal: Option<&str>,
    max_rounds: u32,
    label: &str,
    desk_session: SessionId,
    live_siblings: &[(String, SessionId)],
) -> String {
    let mut s = identity(file, journal, max_rounds);
    s.push_str("\n\n");
    s.push_str(&stream_notice(
        file.name.as_str(),
        label,
        desk_session,
        live_siblings,
    ));
    s
}

/// 183 §7.6, W-25: the identity block of a contact's inbox for an exported agent: who it
/// is and its charter, never its journal or the desk manual (a contact is outside the mesh,
/// as this block says).
pub fn inbox_identity(f: &AgentFile) -> String {
    let mut s = format!(
        "You are {title} (`{name}`), an agent on this theuth roster, answering a contact outside the mesh. \
         Your charter:\n{charter}",
        title = f.title,
        name = f.name,
        charter = f.body.trim(),
    );
    if let Some(c) = f
        .capabilities
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        s.push_str(&format!("\n\nCapabilities: {c}"));
    }
    s
}

/// The identity block of a session a desk spawned for a task (70
/// DESK-PROTOCOL): it works for the agent, not as theuth; `task` is the
/// desk's checked-out task when one is known.
pub fn child_identity(f: &AgentFile, task: Option<&tasks::Task>) -> String {
    let mut s = format!(
        "You are working for {title} (`{name}`), an agent on this theuth roster",
        title = f.title,
        name = f.name,
    );
    match task {
        Some(t) => s.push_str(&format!(", on task {} — {}.", t.id, t.title.trim())),
        None => s.push('.'),
    }
    s.push_str(
        " Its desk briefed you in your first message and reads your final message as your report: do the work \
         it asked for, state what you verified and what you did not, and stop.",
    );
    s
}

/// Maximum total characters included inside a `<comments>` wake block.
pub const WAKE_COMMENTS_MAX_CHARS: usize = 4000;

fn comment_stamp(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

/// Truncate `s` to at most `max_chars` Unicode scalar values on a UTF-8 char
/// boundary, appending `…` when cut.
fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let end = s.char_indices().nth(keep).map_or(s.len(), |(idx, _)| idx);
    let mut out = String::with_capacity(end + '…'.len_utf8());
    out.push_str(&s[..end]);
    out.push('…');
    out
}

/// Format new comments for a `comment` wake, keeping the newest entries within
/// `max_chars` characters, reporting how many earlier comments were omitted,
/// and truncating safely on UTF-8 char boundaries.
pub fn format_wake_comments(comments: &[tasks::WakeComment], max_chars: usize) -> String {
    if comments.is_empty() {
        return String::new();
    }
    let formatted: Vec<String> = comments
        .iter()
        .map(|c| {
            format!(
                "**{}** ({}): {}",
                c.actor,
                comment_stamp(c.at_ms),
                c.text.trim()
            )
        })
        .collect();

    let total_all: usize = formatted.iter().map(|s| s.chars().count()).sum::<usize>()
        + formatted.len().saturating_sub(1) * 2;
    if total_all <= max_chars {
        return formatted.join("\n\n");
    }

    let omission_line = |n: usize| -> String {
        let noun = if n == 1 { "comment" } else { "comments" };
        format!("({n} earlier {noun} omitted; call task_get to read the full thread)")
    };

    let mut kept: Vec<String> = Vec::new();
    let mut used = 0usize;
    let mut omitted = 0usize;

    for (idx, entry) in formatted.iter().enumerate().rev() {
        let entry_chars = entry.chars().count();
        let remaining_earlier = idx;
        let notice_overhead = if remaining_earlier > 0 {
            omission_line(remaining_earlier).chars().count() + 2
        } else {
            0
        };
        if kept.is_empty() {
            let budget = max_chars.saturating_sub(notice_overhead);
            if entry_chars <= budget {
                kept.push(entry.clone());
                used = entry_chars;
            } else {
                let cut_budget = if budget > 0 { budget } else { max_chars };
                kept.push(truncate_chars(entry, cut_budget));
                omitted = remaining_earlier;
                break;
            }
        } else {
            let needed = used + 2 + entry_chars;
            if needed + notice_overhead <= max_chars {
                kept.push(entry.clone());
                used = needed;
            } else {
                omitted = idx + 1;
                break;
            }
        }
    }

    kept.reverse();
    let mut body = String::new();
    if omitted > 0 {
        body.push_str(&omission_line(omitted));
        body.push_str("\n\n");
    }
    body.push_str(&kept.join("\n\n"));
    body
}

/// 67 §7.3's scoped wake, as one input: the header line, then the task
/// record the desk needs to act without another lookup.
pub fn wake_text(wake: &tasks::Wake, task: Option<&tasks::Task>) -> String {
    wake_text_in(wake, task, None)
}

/// [`wake_text`] with `data_dir` in scope so `Kind::File` attachments under `attachments/`
/// carry a resolved path note for immediate `read_file` access.
pub fn wake_text_in(
    wake: &tasks::Wake,
    task: Option<&tasks::Task>,
    data_dir: Option<&Path>,
) -> String {
    wake_text_with_comments(wake, task, data_dir, &[])
}

/// [`wake_text_in`] plus any new comment(s) carried by the wake inside a
/// `<comments>` block after `<task>`.
pub fn wake_text_with_comments(
    wake: &tasks::Wake,
    task: Option<&tasks::Task>,
    data_dir: Option<&Path>,
    comments: &[tasks::WakeComment],
) -> String {
    let mut s = String::from("Wake: ");
    match (task, &wake.task) {
        (Some(t), _) => s.push_str(&format!("task {} — {}.", t.display_key(), t.title.trim())),
        (None, Some(id)) => s.push_str(&format!("task {id}.")),
        (None, None) => s.push_str("no task."),
    }
    s.push_str(&format!(
        " Reason: {}.{} Do not switch to another task until this wake is handled.",
        wake.reason.as_str(),
        if wake.count > 1 {
            format!(" (Raised {} times.)", wake.count)
        } else {
            String::new()
        }
    ));
    if let Some(t) = task {
        s.push_str(&format!(
            "\n\n<task id=\"{}\"",
            t.id,
        ));
        if let Some(k) = &t.key {
            s.push_str(&format!(" key=\"{k}\""));
        }
        s.push_str(&format!(
            " state=\"{}\" owner=\"{}\"",
            t.state.as_str(),
            t.owner
        ));
        if let Some(r) = &t.reviewer {
            s.push_str(&format!(" reviewer=\"{r}\""));
        }
        if let Some(p) = &t.project {
            s.push_str(&format!(" project=\"{p}\""));
        }
        if let Some(w) = &t.where_ {
            s.push_str(&format!(" where=\"{w}\""));
        }
        if let Some(h) = &t.harness {
            s.push_str(&format!(" harness=\"{h}\""));
        }
        if let Some(th) = &t.thread {
            s.push_str(&format!(" thread=\"{th}\""));
        }
        s.push_str(">\n");
        s.push_str(t.brief.trim());
        if let Some(w) = t
            .done_when
            .as_deref()
            .map(str::trim)
            .filter(|w| !w.is_empty())
        {
            s.push_str(&format!("\n\nDone when: {w}"));
        } else {
            s.push_str("\n\nDone when: (no acceptance criteria stated — judge on the user's evident intention; set them with `task_update done_when` once you know them)");
        }
        if !t.blockers.is_empty() {
            s.push_str(&format!("\n\nBlockers: {}", t.blockers.join("; ")));
        }
        // 207 §5.2: a decision the user left to the agent, until the agent drops the blocker.
        for b in &t.blockers {
            if let Some(rest) = b.strip_prefix(tasks::LEFT_PREFIX) {
                s.push_str(&format!(
                    "\n\nThe user left `{rest}` to you: choose yourself, record what you chose with task_note, then remove the `{b}` blocker with task_update."
                ));
            }
        }
        if !t.external.is_empty() {
            s.push_str(&format!("\n\nExternal: {}", t.external.join(", ")));
        }
        if !t.attachments.is_empty() {
            s.push_str("\n\nAttached (read with the tool for the kind, see Attachments):");
            for r in &t.attachments {
                s.push('\n');
                s.push_str(&agent::attach::marker(r));
                if r.kind == agent::attach::Kind::File
                    && r.id.starts_with("attachments/")
                    && let Some(dir) = data_dir
                {
                    s.push_str(&format!("\n  path: {}", dir.join(&r.id).display()));
                }
            }
        }
        s.push_str("\n</task>");
    }
    let stage_body = wake
        .body
        .as_deref()
        .map(str::trim)
        .filter(|b| b.starts_with("<stage "));
    if let Some(stage_block) = stage_body {
        s.push_str("\n\n");
        s.push_str(stage_block);
    }
    if !comments.is_empty() {
        let block = format_wake_comments(comments, WAKE_COMMENTS_MAX_CHARS);
        if !block.is_empty() {
            s.push_str("\n\n<comments>\n");
            s.push_str(&block);
            s.push_str("\n</comments>");
        }
    }
    if stage_body.is_none()
        && let Some(body) = wake
            .body
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
    {
        if wake.reason == tasks::WakeReason::Anomaly {
            s.push_str("\n\n<anomaly>\n");
            s.push_str(body);
            s.push_str("\n</anomaly>");
        } else {
            s.push_str("\n\n");
            s.push_str(body);
        }
    }
    s
}

/// Read `<data_dir>/roster/journal/<name>.md`; `None` when there is none.
pub fn read_journal(data_dir: &Path, name: &str) -> Option<String> {
    std::fs::read_to_string(journal_path(data_dir, name)).ok()
}

/// Overwrite the agent's journal with the closing turn's reply, cut to
/// `max_bytes` at a char boundary (67 §6.2: ≤ 8 KiB, private).
pub fn write_journal(
    data_dir: &Path,
    name: &str,
    text: &str,
    max_bytes: usize,
) -> std::io::Result<PathBuf> {
    let text = text.trim();
    let cut = text.floor_char_boundary(max_bytes);
    let path = journal_path(data_dir, name);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    platform::files::write_atomic(&path, format!("{}\n", &text[..cut]).as_bytes())?;
    Ok(path)
}

/// When the agent's journal file was last written (ms since the epoch); `None` when there is none.
pub fn journal_modified_ms(data_dir: &Path, name: &str) -> Option<u64> {
    let t = std::fs::metadata(journal_path(data_dir, name))
        .ok()?
        .modified()
        .ok()?;
    let d = t.duration_since(std::time::UNIX_EPOCH).ok()?;
    u64::try_from(d.as_millis()).ok()
}

fn journal_path(data_dir: &Path, name: &str) -> PathBuf {
    data_dir.join(JOURNAL_DIR).join(format!("{name}.md"))
}

/// 238 D5: one qualifying event buffered during a stream's turn for sibling-note fan-out.
pub use agent::streams::NoteClause;

/// 238 D11: one parallel stream running alongside a desk (stream 0).
#[derive(Clone, Debug)]
pub struct StreamServing {
    /// Episode label (`"s1"`, `"s2"`, …).
    pub label: String,
    /// The wake this stream is serving.
    pub serving: Serving,
    /// A turn is running on this stream.
    pub working: bool,
    /// Completed turns in this stream.
    pub turns: u32,
    /// Session cost USD snapshot when the stream started (for stream-end cost delta).
    pub start_cost_usd: f64,
    /// Qualifying clauses buffered during the current turn, flushed at `TurnFinished`.
    pub pending_notes: Vec<NoteClause>,
    /// Set if the stream finished a wake while another held wake for its task is pending.
    pub waiting_next_ms: Option<u64>,
    /// 238 Round-3 fix B: one-line outcome captured from the stream's `task_move`
    /// `summary` or `note` argument for the close ledger entry and `<stream sN done>` note.
    pub last_outcome: Option<String>,
}

/// 238 D9: live stream identity metadata stored in [`Shared`].
#[derive(Clone, Debug)]
pub struct StreamMeta {
    /// Desk session id (stream 0).
    pub desk: SessionId,
    /// Episode stream label (`"s1"`, `"s2"`, …).
    pub label: String,
    /// Bare agent name.
    pub agent: String,
}

/// One live desk as the actor tracks it (67 §6.2).
#[derive(Clone, Debug)]
pub struct Desk {
    /// The pinned session.
    pub session: SessionId,
    /// `episodes.id`.
    pub episode: String,
    /// Last wake delivered, turn started or turn finished (ms since epoch).
    pub last_active_ms: u64,
    /// A turn is running.
    pub working: bool,
    /// The opening block was delivered: the transcript holds context worth a journal.
    pub primed: bool,
    /// The model the desk runs on: as opened or switched (148 E3), then the
    /// last turn's (for the context window).
    pub model: Option<String>,
    /// The wake the desk is handling (70 DESK-PROTOCOL 3): set at delivery,
    /// judged at every turn end by [`nudges::TABLE`], cleared when handled.
    pub serving: Option<Serving>,
    /// 137 D12: `sessions.memory` of the desk session as last seen; an
    /// endless desk skips the context episode trigger (its frame is bounded).
    pub memory: agent::MemoryMode,
    /// 137 R1-D7 / D14: the mode the agents file (or the default) wants and
    /// the session does not have yet — applied at the next idle moment.
    pub pending_memory: Option<agent::MemoryMode>,
    /// 238: active parallel streams (`s1`, `s2`, …) forked from this desk.
    pub streams: HashMap<SessionId, StreamServing>,
    /// 238: next episode stream number (starts at `1` per episode).
    pub next_stream_n: u32,
    /// 238 D5: stream 0's qualifying clauses buffered during its current turn.
    pub pending_notes: Vec<NoteClause>,
    /// 238 D5: normalized file path → live streams (including `s0`) that touched it.
    pub file_touches: HashMap<PathBuf, HashSet<SessionId>>,
    /// 238 D5: in-flight tool calls `call_id → (session, tool_name, args)`.
    pub active_calls: HashMap<String, (SessionId, String, serde_json::Value)>,
}

/// What a desk was woken for, as it stood at delivery (70 DESK-PROTOCOL 3).
#[derive(Clone, Debug)]
pub struct Serving {
    /// The wake.
    pub wake: tasks::Wake,
    /// The task's state at delivery (`None`: no task or unknown).
    pub state: Option<tasks::TaskState>,
    /// Its owner at delivery.
    pub owner: Option<tasks::Owner>,
    /// `task_events` rows at delivery: anything after them is this wake's work.
    pub events: usize,
    /// The one nudge was sent.
    pub nudged: bool,
    /// Children spawned for it this episode (70 DESK-PROTOCOL 2: bounded by `roster.max_rounds`).
    pub rounds: u32,
    /// The direct children spawned under the desk while this wake was served
    /// (WAKE-LIVE-CHILD D1): only these count as "not started yet" when cold.
    pub children: HashSet<SessionId>,
    /// The "a child is still running" deferral was logged for this wake.
    pub logged_live_child: bool,
    /// 178 F3: a turn start, resume or finish of the desk was seen since the
    /// delivery. The `Tick` backstop judges only then: a resumed turn still
    /// waiting for its resume slot publishes nothing and is not "inactive".
    pub turn_seen: bool,
}

/// 70 DESK-PROTOCOL 3: the nudge points, in one table so Sky can rule on
/// more. A desk turn woken for a task that ends with the task unmoved gets
/// ONE nudge (fixed options, paperclip's successful-run-handoff shape) and the
/// turn is re-run; a second unmoved end applies the 67 §7.3 rule
/// (`blocked: no continuation`, manager woken). Every nudge is logged in the
/// thread as `nudged: …`.
pub mod nudges {
    use tasks::{Task, TaskEvent, TaskState, WakeReason};

    use super::Serving;

    /// What the desk sees after the nudged turn if the task is still unmoved.
    pub const THEN: &str = "One attempt: if the task is unchanged when this turn ends it is set `blocked: \"no \
continuation\"` and your manager is woken.";

    /// One row.
    pub enum Nudge {
        /// Judged when a desk turn ends.
        TurnEnd {
            /// Row name (the thread's `nudged: <name>` line).
            name: &'static str,
            /// Wake reasons it covers.
            reasons: &'static [WakeReason],
            /// Still unhandled? `(at delivery, task now, events since delivery by
            /// the desk's agent, a child of the desk is still running)`.
            unhandled: fn(&Serving, &Task, &[TaskEvent], bool) -> bool,
            /// The nudge input.
            text: fn(&Task) -> String,
        },
        /// Judged by the clock, in the tasks ledger; listed here for the ruling.
        Time {
            /// Row name.
            name: &'static str,
            /// Where and how it is enforced.
            rule: &'static str,
        },
    }

    /// A disposition event after delivery that names a real continuation.
    fn continued(events: &[TaskEvent]) -> bool {
        events.iter().any(|e| {
            e.field == "disposition"
                && e.after
                    .as_deref()
                    .is_some_and(|a| a.starts_with("continuing") || a.starts_with("delegated"))
        })
    }

    /// The task left the state it was delivered in, or changed hands.
    fn moved(s: &Serving, t: &Task) -> bool {
        Some(t.state) != s.state || s.owner.as_ref().is_some_and(|o| *o != t.owner)
    }

    /// The rows. Turn-end rows are matched by wake reason ([`for_reason`]).
    pub const TABLE: &[Nudge] = &[
        // (a) child result / assigned: a successful turn with no disposition.
        Nudge::TurnEnd {
            name: "disposition",
            reasons: &[
                WakeReason::Assigned,
                WakeReason::Reassigned,
                WakeReason::Manual,
                WakeReason::Schedule,
                WakeReason::Resume,
                WakeReason::Resumed,
                WakeReason::BlockersResolved,
                WakeReason::ChildrenCompleted,
            ],
            unhandled: |s, t, events, live_child| match t.state {
                // Not even checked out (or reassigned).
                TaskState::Todo => !moved(s, t),
                // Checked out, no live child, nothing that will wake the desk.
                TaskState::Doing => !live_child && !continued(events),
                _ => false,
            },
            text: |t| {
                format!(
                    "Task {} needs a disposition before this turn can end. Move it — exactly one of: `task_update \
disposition: done` with `done_because` (reviewers only) · `disposition: review {{reviewer}}` (a different desk or \
the user) · `disposition: blocked {{on}}` with what you wait on · `disposition: continuing {{by}}` / `delegated \
{{to}}` (something that will wake you next). If it is still `todo`, either `task_reassign()` it to the agent whose \
capabilities fit or `task_checkout()` and start the child now. Write the deliverable (`task_note()` report: summary, \
findings, evidence, recommended actions) before you dispose. {THEN}",
                    t.display_key()
                )
            },
        },
        // Review wake: the turn must end in a transition.
        Nudge::TurnEnd {
            name: "review",
            reasons: &[WakeReason::Review],
            unhandled: |_, t, _, _| t.state == TaskState::Review,
            text: |t| {
                format!(
                    "Task {} is still in `review`. Move it — one of: `task_move done` with `done_because` \
(criteria_met against its done_when · intent_met · follow_ups_filed) · `task_move todo` / `task_update state: \
doing` back to the owner with your notes in the thread · `task_update disposition: blocked {{on}}` with a reason. \
Your opinion alone is not a review: the transition is. {THEN}",
                    t.display_key()
                )
            },
        },
        // Comment / mention / answer: the thread wants a reply.
        Nudge::TurnEnd {
            name: "reply",
            reasons: &[WakeReason::Comment, WakeReason::Mention, WakeReason::Answer],
            unhandled: |s, t, events, _| events.is_empty() && !moved(s, t),
            text: |t| {
                format!(
                    "The thread of task {} got no reply from you. Answer it with `task_note()` (or move the task if \
the comment changes its disposition). {THEN}",
                    t.id
                )
            },
        },
        // (b) time-based rows, enforced in crates/tasks.
        Nudge::Time {
            name: "no-progress back-off",
            rule: "tasks::ledger::complete_wake / release_wake — a failing wake (turn error/timeout/cancel or \
unmoved task) increments no_progress_count with exponential back-off (tasks.backoff_min_secs / backoff_max_secs); \
after tasks.max_wake_retries consecutive failures the task is parked blocked with failure history and raises one \
attention item; a successful wake, task move or user comment resets it.",
        },
        Nudge::Time {
            name: "stale checkout",
            rule: "tasks::ledger::sweep — a `doing` checkout on a lost engine, or with no progress note and no \
session activity (own turn, job, PTY or any descendant) for tasks.stale_secs (15 min), is orphaned; a desk idle \
between its children's results is not. Its epoch is bumped and the owner is woken `resume` once; a task that stays \
orphaned is re-placed by task_place.",
        },
    ];

    /// The turn-end row for a wake reason.
    pub fn for_reason(reason: WakeReason) -> Option<&'static Nudge> {
        TABLE
            .iter()
            .find(|n| matches!(n, Nudge::TurnEnd { reasons, .. } if reasons.contains(&reason)))
    }

    /// A child of the desk whose result is still to come (WAKE-LIVE-CHILD D1):
    /// running now (whichever turn spawned it), or spawned while `s` was
    /// served and not finished. A descendant that is cold and was not spawned
    /// for this wake never counts — after a restart every pre-restart child
    /// is `Idle` with `finished_at: None`, and that must not park the wake.
    pub fn live_child(s: &Serving, kids: &[agent::AgentInfo]) -> bool {
        kids.iter().any(|k| is_live(s, k))
    }

    /// One kid of [`live_child`]: running now, or spawned for `s` and unfinished.
    pub fn is_live(s: &Serving, k: &agent::AgentInfo) -> bool {
        matches!(
            k.state,
            agent::AgentState::Running
                | agent::AgentState::Awaiting { .. }
                | agent::AgentState::Approval { .. }
        ) || (s.children.contains(&k.id) && k.finished_at.is_none())
    }

    /// 178 W4: the kids holding `s` ([`is_live`]), by peer name — or
    /// `session:<8>` for a nameless one — for `AgentSummary::waiting_on`.
    pub fn waiting_on(s: &Serving, kids: &[agent::AgentInfo]) -> Vec<String> {
        kids.iter()
            .filter(|k| is_live(s, k))
            .map(|k| {
                if k.name.is_empty() {
                    format!("session:{}", &k.id.to_string()[..8])
                } else {
                    k.name.clone()
                }
            })
            .collect()
    }

    /// What a desk turn's end decides for the wake it served (70
    /// DESK-PROTOCOL 3, WAKE-LIVE-CHILD D1/D2). Pure: `Roster::judge_turn`
    /// acts on it at a turn end, and the roster `Tick` backstop (178 W5)
    /// re-runs it as for a yielded end when nothing of the desk is alive.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Verdict {
        /// Not a yield: hand the wake back, re-delivered after the back-off
        /// or `min_backoff_ms` (5 min after a cancel), whichever is later.
        Release {
            /// The floor.
            min_backoff_ms: u64,
        },
        /// Handled (or nothing to judge): finish the wake.
        Handled,
        /// A live child's result continues this episode; judged again then.
        Defer,
        /// Unhandled, not nudged yet: the one nudge.
        Nudge,
        /// Unhandled after the nudge: `blocked: no continuation`.
        Block,
    }

    /// For an `assigned` / `reassigned` wake on a `doing` task that `session`
    /// itself holds checked out (unfenced), returns the child session id if the
    /// latest non-`left_to_agent:` disposition recorded at any time since that
    /// checkout is `continuing:session:<child>`.
    pub fn continuing_session_since_checkout(
        s: &Serving,
        t: &Task,
        session: &str,
        all_events: &[TaskEvent],
    ) -> Option<String> {
        if !matches!(s.wake.reason, WakeReason::Assigned | WakeReason::Reassigned) {
            return None;
        }
        if t.state != TaskState::Doing {
            return None;
        }
        let checkout = t.checkout.as_ref()?;
        if checkout.orphaned || checkout.session != session {
            return None;
        }
        for e in all_events.iter().rev() {
            if e.field == "checkout" {
                break;
            }
            if e.field == "disposition"
                && !e
                    .after
                    .as_deref()
                    .is_some_and(|a| a.starts_with("left_to_agent:"))
            {
                if e.session.as_deref() != Some(session) {
                    return None;
                }
                return e
                    .after
                    .as_deref()
                    .and_then(tasks::ledger::continuing_session)
                    .map(str::to_owned);
            }
        }
        None
    }

    /// The verdict on serving `s` after a turn that stopped with
    /// `stop_reason`. `judged` is the wake's task and the desk agent's events
    /// on it since delivery; `None` for a wake without a task.
    pub fn verdict(
        stop_reason: &str,
        s: &Serving,
        judged: Option<(&Task, &[TaskEvent])>,
        live_child: bool,
    ) -> Verdict {
        verdict_with_continuing(stop_reason, s, judged, live_child, false)
    }

    /// Like [`verdict`], also accepting `live_continuing`: `true` when the
    /// waking session itself holds the `doing` checkout and the latest
    /// disposition since that checkout is `continuing:session:<child>` for a
    /// currently live session. An `assigned` / `reassigned` wake then needs no
    /// restated disposition (no nudge, no `blocked: no continuation`).
    pub fn verdict_with_continuing(
        stop_reason: &str,
        s: &Serving,
        judged: Option<(&Task, &[TaskEvent])>,
        live_child: bool,
        live_continuing: bool,
    ) -> Verdict {
        if !yielded(stop_reason) {
            return Verdict::Release {
                min_backoff_ms: if stop_reason == "cancelled" {
                    300_000
                } else {
                    0
                },
            };
        }
        let Some((task, mine)) = judged else {
            return Verdict::Handled;
        };
        let Some(Nudge::TurnEnd { unhandled, .. }) = for_reason(s.wake.reason) else {
            return Verdict::Handled;
        };
        if live_continuing
            && matches!(s.wake.reason, WakeReason::Assigned | WakeReason::Reassigned)
            && task.state == TaskState::Doing
        {
            return Verdict::Handled;
        }
        if !unhandled(s, task, mine, live_child) {
            Verdict::Handled
        } else if live_child {
            Verdict::Defer
        } else if !s.nudged {
            Verdict::Nudge
        } else {
            Verdict::Block
        }
    }

    /// The turn ended by the model's own hand (`agent::AgentEvent::TurnFinished::stop_reason`
    /// is a provider stop such as `end_turn`). A user cancel or the engine
    /// shutting down (`cancelled`), a timeout (`timed_out`) or a provider
    /// error (`error`) is not a yield: nothing is judged, the task keeps its
    /// checkout and the wake is released for re-delivery (WAKE-LIVE-CHILD D2).
    pub fn yielded(stop_reason: &str) -> bool {
        !matches!(stop_reason, "cancelled" | "timed_out" | "error")
    }
}

impl Desk {
    /// Idle > `idle_secs` since the last activity, with something in the
    /// transcript, no turn running, no live parallel streams (238 D11), and
    /// no child or job at work (`live_work`, WAKE-LIVE-CHILD D5) (67 §6.2 "idle 6 h").
    pub fn idle_due(&self, now_ms: u64, idle_secs: u64, live_work: bool) -> bool {
        self.primed
            && !self.working
            && self.streams.is_empty()
            && !live_work
            && now_ms.saturating_sub(self.last_active_ms) > idle_secs * 1000
    }

    /// Is this desk's journal due a mid-episode refresh? A primed `Log`/`Endless` desk (the modes
    /// whose context trigger is off, so only the 6 h idle close ever writes the journal) that is
    /// idle — no turn, no live stream, no wake in service, no child or job at work (`live_work`),
    /// quiet for [`REFRESH_QUIET_MS`] — whose journal (`journal_ms`, `None` = none yet) is older
    /// than `refresh_secs` (`0` = off) and which has been active since the journal was written
    /// and since the last attempt (`attempted_ms`, so a failed refresh is not retried every tick),
    /// and the last attempt is more than [`REFRESH_RETRY_FLOOR_MS`] ago.
    pub fn journal_refresh_due(
        &self,
        now_ms: u64,
        journal_ms: Option<u64>,
        attempted_ms: u64,
        refresh_secs: u64,
        live_work: bool,
    ) -> bool {
        refresh_secs > 0
            && matches!(
                self.memory,
                agent::MemoryMode::Log | agent::MemoryMode::Endless
            )
            && self.primed
            && !self.working
            && self.streams.is_empty()
            && self.serving.is_none()
            && !live_work
            && now_ms.saturating_sub(self.last_active_ms) > REFRESH_QUIET_MS
            && journal_ms.is_none_or(|j| {
                now_ms.saturating_sub(j) > refresh_secs * 1000 && self.last_active_ms > j
            })
            && self.last_active_ms > attempted_ms
            && now_ms.saturating_sub(attempted_ms) > REFRESH_RETRY_FLOOR_MS
    }
}

/// `context` tokens exceed `pct` percent of a `window` of known size (67 §6.2 "60 % of context").
pub fn context_due(context: u32, window: u32, pct: u8) -> bool {
    window > 0 && u64::from(context) * 100 > u64::from(window) * u64::from(pct)
}

/// One roster file as last read: parsed, or the reason it did not parse.
pub type Parsed = Result<AgentFile, String>;

#[derive(Default)]
struct State {
    /// Every `agents/<name>.md`, by stem. Never holds `theuth`.
    files: BTreeMap<String, Parsed>,
    /// The synthesised default agent (`file::default_agent`).
    theuth: Option<AgentFile>,
    /// Agent → its current desk session.
    desks: HashMap<String, SessionId>,
    /// Session → the agent it works for: desks and every descendant.
    sessions: HashMap<SessionId, String>,
    /// 179 D2: un-paused agents whose desk resumed its suspended turn; their
    /// held wakes wait for that turn's end.
    resuming: HashSet<String>,
    /// 238 D9: live parallel stream session → its desk/label/agent metadata.
    streams: HashMap<SessionId, StreamMeta>,
    /// 238 D7/S7: agent → its open desk's active/resolved `MemoryMode`.
    desk_memories: HashMap<String, agent::MemoryMode>,
}

/// The roster's shared read model.
#[derive(Default)]
pub struct Shared {
    state: RwLock<State>,
    /// 182 D8: the roster store, for the replicated per-engine agent list
    /// the tasks router reads (`engines_with`); set once at plugin start.
    pub store: std::sync::OnceLock<crate::store::Store>,
}

impl Shared {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(|p| p.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(|p| p.into_inner())
    }

    /// Replace the file set (a reconcile).
    pub fn set_files(&self, files: BTreeMap<String, Parsed>, theuth: AgentFile) {
        let mut s = self.write();
        s.files = files;
        s.theuth = Some(theuth);
    }

    /// 148 E3: the synthesised default agent changed (its live model).
    pub fn set_theuth(&self, theuth: AgentFile) {
        self.write().theuth = Some(theuth);
    }

    /// One file changed or appeared.
    pub fn set_file(&self, name: &str, parsed: Parsed) {
        self.write().files.insert(name.to_owned(), parsed);
    }

    /// One file is gone.
    pub fn remove_file(&self, name: &str) {
        self.write().files.remove(name);
    }

    /// Every roster file (not `theuth`), by name.
    pub fn files(&self) -> BTreeMap<String, Parsed> {
        self.read().files.clone()
    }

    /// The agent's file, `theuth` included; `None` for an unknown or invalid name.
    pub fn file(&self, name: &str) -> Option<AgentFile> {
        let s = self.read();
        if name == AgentName::DEFAULT {
            return s.theuth.clone();
        }
        s.files.get(name).and_then(|r| r.as_ref().ok()).cloned()
    }

    /// The synthesised default agent.
    pub fn theuth(&self) -> Option<AgentFile> {
        self.read().theuth.clone()
    }

    /// A desk opened: the session (and later its children) belongs to `agent`.
    pub fn set_desk(&self, agent: &str, session: SessionId) {
        let mut s = self.write();
        s.desks.insert(agent.to_owned(), session);
        s.sessions.insert(session, agent.to_owned());
    }

    /// The agent's desk session is retired (superseded for context) or gone.
    /// A mere episode close does not call this: the mapping survives it, so
    /// the row is reused (STALE-WAKE-DESKS). Descendants keep their agent
    /// (their work is still the agent's).
    pub fn clear_desk(&self, agent: &str) -> Option<SessionId> {
        self.write().desks.remove(agent)
    }

    /// Every agent's current desk session (a snapshot, for the pure address formatters).
    pub fn desks(&self) -> HashMap<String, SessionId> {
        self.read().desks.clone()
    }

    /// The agent's current desk session.
    pub fn desk(&self, agent: &str) -> Option<SessionId> {
        self.read().desks.get(agent).copied()
    }

    /// 179 D3: the agent's wakes are held — its file says `paused`, or its
    /// desk is finishing the turn a pause suspended.
    pub fn is_paused(&self, agent: &str) -> bool {
        let s = self.read();
        s.resuming.contains(agent)
            || s.files
                .get(agent)
                .is_some_and(|r| r.as_ref().is_ok_and(|f| f.paused))
    }

    /// 179 D2: `agent`'s desk is (`true`) / is no longer finishing a resumed turn.
    /// `true` when this call ended the hold.
    pub fn set_resuming(&self, agent: &str, on: bool) -> bool {
        let mut s = self.write();
        if on {
            s.resuming.insert(agent.to_owned());
            false
        } else {
            s.resuming.remove(agent)
        }
    }

    /// A child of an agent's session is the agent's too (67 §6.3: caps and
    /// allowlists inherit). No-op when the parent is nobody's.
    pub fn inherit(&self, parent: SessionId, child: SessionId) {
        let mut s = self.write();
        if let Some(agent) = s.sessions.get(&parent).cloned() {
            s.sessions.insert(child, agent);
        }
    }

    /// The session's rows are gone.
    pub fn forget(&self, session: SessionId) {
        let mut s = self.write();
        s.sessions.remove(&session);
        s.streams.remove(&session);
    }

    /// Rehydrate the read model from durable session provenance.
    pub fn associate(&self, session: SessionId, agent: &str) {
        self.write().sessions.insert(session, agent.to_owned());
    }

    /// Which agent the session works for; absent for an ordinary owner chat.
    pub fn agent_of(&self, session: SessionId) -> Option<String> {
        self.read().sessions.get(&session).cloned()
    }

    /// 238 D9: register a newly forked live parallel stream and associate it
    /// with `agent` so MCP access, charging, and `agent_for` treat it as the desk.
    pub fn register_stream(&self, stream: SessionId, desk: SessionId, label: &str, agent: &str) {
        let mut s = self.write();
        s.sessions.insert(stream, agent.to_owned());
        s.streams.insert(
            stream,
            StreamMeta {
                desk,
                label: label.to_owned(),
                agent: agent.to_owned(),
            },
        );
    }

    /// 238 D11: remove `stream` from the live stream registry while keeping its
    /// `sessions` association so cost and reads stay attributed to the agent.
    pub fn unregister_stream(&self, stream: SessionId) {
        self.write().streams.remove(&stream);
    }

    /// 238 D9: live stream metadata for `session`, if it is currently an active stream.
    pub fn stream_meta(&self, session: SessionId) -> Option<StreamMeta> {
        self.read().streams.get(&session).cloned()
    }

    /// 238 D9: all live parallel streams belonging to `desk`, sorted by label.
    pub fn live_streams_of(&self, desk: SessionId) -> Vec<(String, SessionId)> {
        let mut v: Vec<(String, SessionId)> = self
            .read()
            .streams
            .iter()
            .filter(|(_, m)| m.desk == desk)
            .map(|(id, m)| (m.label.clone(), *id))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.0.cmp(&b.1.0)));
        v
    }

    /// 238 D7/S7: the open desk's active/resolved memory mode for `agent`.
    pub fn desk_memory(&self, agent: &str) -> Option<agent::MemoryMode> {
        self.read().desk_memories.get(agent).copied()
    }

    /// 238 D7/S7: record `agent`'s active/resolved desk memory mode.
    pub fn set_desk_memory(&self, agent: &str, mode: agent::MemoryMode) {
        self.write().desk_memories.insert(agent.to_owned(), mode);
    }

    /// Normalize a raw `reports_to` string: trimmed, with empty/blank defaulting to `theuth`.
    pub fn normalize_reports_to(raw: &str) -> String {
        let manager = raw.trim();
        if manager.is_empty() {
            AgentName::DEFAULT.to_owned()
        } else {
            manager.to_owned()
        }
    }

    /// Validate and normalize `reports_to` for agent `name`.
    ///
    /// Empty or whitespace `reports_to` defaults to `theuth`. When `stored` is
    /// `Some(current)` (editing an existing agent) and the normalized value is
    /// unchanged, existence and cycle checks are skipped so unrelated saves
    /// (title/charter/paused) on an orphan or pre-existing cyclic agent succeed.
    /// Otherwise `reports_to` must name `theuth` or an existing valid agent on
    /// the roster and must not form a reporting cycle (`name` reporting to
    /// itself or any descendant).
    pub fn validate_reports_to(
        &self,
        name: &str,
        raw_reports_to: &str,
        stored: Option<&str>,
    ) -> Result<String, String> {
        let manager = Self::normalize_reports_to(raw_reports_to);
        if let Some(current) = stored
            && manager == Self::normalize_reports_to(current)
        {
            return Ok(manager);
        }
        if manager == name {
            return Err(format!(
                "reports_to cycle: {name} → {name} (an agent cannot report to itself)"
            ));
        }
        if manager == AgentName::DEFAULT {
            return Ok(AgentName::DEFAULT.to_owned());
        }
        let s = self.read();
        if !s.files.get(manager.as_str()).is_some_and(Result::is_ok) {
            return Err(format!(
                "reports_to {manager:?}: no such agent (see agents_list); use `theuth` or an existing name"
            ));
        }
        let mut chain = vec![name.to_owned(), manager.clone()];
        let mut visited = HashSet::new();
        visited.insert(name.to_owned());
        visited.insert(manager.clone());
        let mut cur = manager.clone();
        while let Some(next) = s
            .files
            .get(&cur)
            .and_then(|r| r.as_ref().ok())
            .map(|f| f.reports_to.trim())
            .filter(|r| !r.is_empty() && *r != AgentName::DEFAULT && *r != "user")
        {
            chain.push(next.to_owned());
            if next == name {
                return Err(format!(
                    "reports_to cycle: {} (cannot form a reporting cycle)",
                    chain.join(" → ")
                ));
            }
            if !visited.insert(next.to_owned()) {
                // Pre-existing loop elsewhere that does not contain `name`; stop walking and accept.
                break;
            }
            cur = next.to_owned();
        }
        Ok(manager)
    }

    /// The agent's reporting line, up and down (67 §9): its managers to the
    /// root, and every agent that reports to it, transitively. Includes the
    /// agent itself. Names are bare (`ops`), plus `user` at the top.
    pub fn line(&self, agent: &str) -> BTreeSet<String> {
        let s = self.read();
        let manager = |name: &str| -> Option<String> {
            if name == AgentName::DEFAULT {
                return s.theuth.as_ref().map(|t| t.reports_to.clone());
            }
            s.files
                .get(name)
                .and_then(|r| r.as_ref().ok())
                .map(|f| f.reports_to.clone())
        };
        let mut line = BTreeSet::new();
        line.insert(agent.to_owned());
        // Up.
        let mut cur = agent.to_owned();
        while let Some(m) = manager(&cur) {
            if !line.insert(m.clone()) {
                break; // a cycle in `reports_to`; stop
            }
            cur = m;
        }
        // Down.
        let mut frontier = vec![agent.to_owned()];
        while let Some(boss) = frontier.pop() {
            for (name, f) in &s.files {
                if let Ok(f) = f
                    && f.reports_to == boss
                    && line.insert(name.clone())
                {
                    frontier.push(name.clone());
                }
            }
        }
        line
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::file::parse;

    fn shared() -> Shared {
        let s = Shared::default();
        let mut files = BTreeMap::new();
        files.insert("cto".into(), parse("cto", "Boss."));
        files.insert(
            "ops".into(),
            parse("ops", "---\nreports_to: cto\n---\nOps."),
        );
        files.insert(
            "sre".into(),
            parse("sre", "---\nreports_to: ops\n---\nSre."),
        );
        files.insert("mkt".into(), parse("mkt", "Marketing."));
        s.set_files(
            files,
            crate::file::default_agent(std::path::Path::new("/nonexistent"), None),
        );
        s
    }

    #[test]
    fn manual_names_the_model_or_says_to_omit_it() {
        let none = parse("ops", "Ops.").unwrap();
        assert!(
            manual(&none, 3).contains("model: omit it (the user's subagent default applies)"),
            "148 E3: no `model:` = leave the child's unset"
        );
        let some = parse("ops", "---\nmodel: testvis/eyes\n---\nOps.").unwrap();
        assert!(manual(&some, 3).contains("model: `testvis/eyes`"));
        let theuth =
            crate::file::default_agent(std::path::Path::new("/nonexistent"), Some("a/b".into()));
        assert!(manual(&theuth, 3).contains("model: `a/b`"));
    }

    #[test]
    fn line_walks_up_and_down() {
        let s = shared();
        let line: Vec<_> = s.line("ops").into_iter().collect();
        assert_eq!(line, ["cto", "ops", "sre", "theuth", "user"]);
        assert!(!s.line("mkt").contains("ops"));
        assert!(
            s.line("theuth").contains("mkt"),
            "everyone reports up to theuth"
        );
    }

    #[test]
    fn mcp_allowlist_forms() {
        let ops = parse(
            "ops",
            "---\nmcp: [grafana, argocd_prod.list_applications]\n---\nOps.",
        )
        .unwrap();
        assert!(mcp_visible(&ops, "grafana", "query"));
        assert!(mcp_visible(&ops, "grafana", "anything"));
        assert!(mcp_visible(&ops, "argocd_prod", "list_applications"));
        assert!(!mcp_visible(&ops, "argocd_prod", "sync_application"));
        assert!(!mcp_visible(&ops, "slack", "post"));
        let open = parse("qa", "QA.").unwrap();
        assert!(mcp_visible(&open, "slack", "post"), "no `mcp:` = no limit");
        let theuth = crate::file::default_agent(std::path::Path::new("/nonexistent"), None);
        assert!(mcp_visible(&theuth, "argocd_prod", "sync_application"));
        let none = parse("intern", "---\nmcp: []\n---\nIntern.").unwrap();
        assert!(
            !mcp_visible(&none, "grafana", "query"),
            "`mcp: []` = nothing visible"
        );
    }

    #[test]
    fn mcp_access_follows_sessions_and_children() {
        use ::tools::McpAccess as _;
        let s = Shared::default();
        let mut files = BTreeMap::new();
        files.insert("ops".into(), parse("ops", "---\nmcp: [grafana]\n---\nOps."));
        s.set_files(
            files,
            crate::file::default_agent(std::path::Path::new("/nonexistent"), None),
        );
        let s = std::sync::Arc::new(s);
        let desks = crate::Desks(s.clone());
        let ops_desk = SessionId::new();
        let ops_child = SessionId::new();
        let theuth_desk = SessionId::new();
        let user = SessionId::new();
        s.set_desk("ops", ops_desk);
        s.inherit(ops_desk, ops_child);
        s.set_desk("theuth", theuth_desk);
        assert!(desks.allows(ops_desk, "grafana", "query"));
        assert!(!desks.allows(ops_desk, "slack", "post"));
        assert!(
            !desks.allows(ops_child, "slack", "post"),
            "a child inherits the allowlist"
        );
        assert!(
            desks.allows(theuth_desk, "slack", "post"),
            "theuth is unaffected"
        );
        assert!(
            desks.allows(user, "slack", "post"),
            "a session of no agent is unaffected"
        );
    }

    #[test]
    fn sessions_follow_the_desk() {
        let s = shared();
        let desk = SessionId(uuid::Uuid::now_v7());
        let child = SessionId(uuid::Uuid::now_v7());
        let stranger = SessionId(uuid::Uuid::now_v7());
        s.set_desk("ops", desk);
        s.inherit(desk, child);
        s.inherit(stranger, SessionId(uuid::Uuid::now_v7()));
        assert_eq!(s.desk("ops"), Some(desk));
        assert_eq!(s.agent_of(child).as_deref(), Some("ops"));
        assert_eq!(s.agent_of(stranger), None);
        assert_eq!(s.clear_desk("ops"), Some(desk));
        assert_eq!(
            s.agent_of(desk).as_deref(),
            Some("ops"),
            "the closing turn is still the agent's"
        );
        s.forget(desk);
        assert_eq!(s.agent_of(desk), None);
        assert_eq!(s.agent_of(child).as_deref(), Some("ops"));
    }

    #[test]
    fn wake_text_snapshot() {
        let task = tasks::Task {
            id: tasks::TaskId("12".into()),
            key: None,
            title: "Rotate the relay certificate".into(),
            brief: "The wildcard cert expires Friday.\nRenew and reload.".into(),
            owner: "agent:ops".parse().unwrap(),
            state: tasks::TaskState::Todo,
            reviewer: Some("agent:cto".parse().unwrap()),
            blockers: vec![],
            blocks: vec![],
            parent: None,
            accent: None,
            project: Some("relay".into()),
            where_: Some("build-A".into()),
            harness: Some("omp".into()),
            external: vec!["https://jira/SRE-1".into()],
            thread: Some("doc-7".into()),
            checkout: None,
            schedule: None,
            created_by: "user".into(),
            created_ms: 0,
            updated_ms: 0,
            no_progress_count: 0,
            resolved_blockers: vec![],
            next_wake_after_ms: None,
            done_when: Some("curl shows the new expiry".into()),
            attachments: vec![agent::attach::AttachRef {
                kind: agent::attach::Kind::Note,
                id: "agqmlbgmk57ybm2rdgyj7kcery".into(),
                title: "Cert runbook".into(),
                meta: "updated Sep 24".into(),
            }],
            priority: tasks::Priority::Medium,
            home: None,
            cost: None,
            cost_flag: None,
            item: None,
            graph: None,
            stage: None,
            params: Default::default(),
            assign: Default::default(),
            rounds: Default::default(),
            tree: None,
        };
        let wake = tasks::Wake {
            id: "w1".into(),
            agent: "ops".into(),
            task: Some(task.id.clone()),
            reason: tasks::WakeReason::Comment,
            key: tasks::Wake::key_of("ops", Some(&task.id), tasks::WakeReason::Comment),
            count: 2,
            claimed_by: None,
            created_ms: 0,
            body: None,
        };
        assert_eq!(
            wake_text(&wake, Some(&task)),
            "Wake: task 12 — Rotate the relay certificate. Reason: comment. (Raised 2 times.) Do not switch to \
another task until this wake is handled.\n\n\
<task id=\"12\" state=\"todo\" owner=\"agent:ops\" reviewer=\"agent:cto\" project=\"relay\" where=\"build-A\" \
harness=\"omp\" thread=\"doc-7\">\nThe wildcard cert expires Friday.\nRenew and reload.\n\n\
Done when: curl shows the new expiry\n\n\
External: https://jira/SRE-1\n\n\
Attached (read with the tool for the kind, see Attachments):\n\
[attached note agqmlbgmk57ybm2rdgyj7kcery \"Cert runbook\" · updated Sep 24]\n</task>"
        );
        let manual = tasks::Wake {
            task: None,
            reason: tasks::WakeReason::Manual,
            count: 1,
            ..wake
        };
        assert_eq!(
            wake_text(&manual, None),
            "Wake: no task. Reason: manual. Do not switch to another task until this wake is handled."
        );
        let left = tasks::Task {
            blockers: vec!["left:decision:d7".into()],
            attachments: vec![],
            external: vec![],
            ..task.clone()
        };
        let text = wake_text(&manual, Some(&left));
        assert!(
            text.contains(
                "\n\nBlockers: left:decision:d7\n\nThe user left `decision:d7` to you: choose yourself, record what you \
chose with task_note, then remove the `left:decision:d7` blocker with task_update.\n</task>"
            ),
            "{text}"
        );
        let keyed = tasks::Task {
            key: Some("T-412".into()),
            ..task.clone()
        };
        let keyed_wake = tasks::Wake {
            task: Some(keyed.id.clone()),
            reason: tasks::WakeReason::Assigned,
            count: 1,
            ..manual.clone()
        };
        let keyed_text = wake_text(&keyed_wake, Some(&keyed));
        assert!(
            keyed_text.starts_with("Wake: task T-412 — Rotate the relay certificate."),
            "wake header must carry human-readable key: {keyed_text}"
        );
        assert!(
            keyed_text.contains("<task id=\"12\" key=\"T-412\""),
            "<task> tag must carry key attribute: {keyed_text}"
        );
        let with_file = tasks::Task {
            attachments: vec![agent::attach::AttachRef {
                kind: agent::attach::Kind::File,
                id: "attachments/deadbeef12345678.pdf".into(),
                title: "spec.pdf".into(),
                meta: "pdf · 420 KB".into(),
            }],
            external: vec![],
            ..task
        };
        let file_text = wake_text_in(
            &manual,
            Some(&with_file),
            Some(Path::new("/tmp/theuth-data")),
        );
        assert!(
            file_text.contains(
                "[attached file attachments/deadbeef12345678.pdf \"spec.pdf\" · pdf · 420 KB]\n  path: /tmp/theuth-data/attachments/deadbeef12345678.pdf\n</task>"
            ),
            "{file_text}"
        );
    }

    #[test]
    fn wake_comments_render_and_truncate_utf8_safely() {
        let task = task_in(tasks::TaskState::Doing);
        let wake = tasks::Wake {
            id: "w-c".into(),
            agent: "ops".into(),
            task: Some(task.id.clone()),
            reason: tasks::WakeReason::Comment,
            key: tasks::Wake::key_of("ops", Some(&task.id), tasks::WakeReason::Comment),
            count: 2,
            claimed_by: None,
            created_ms: 0,
            body: None,
        };
        let comments = vec![
            tasks::WakeComment {
                actor: "user".into(),
                at_ms: 1_700_000_000_000,
                text: "first note".into(),
            },
            tasks::WakeComment {
                actor: "agent:lead".into(),
                at_ms: 1_700_000_060_000,
                text: "second note".into(),
            },
        ];
        let rendered = wake_text_with_comments(&wake, Some(&task), None, &comments);
        assert!(rendered.contains("</task>\n\n<comments>\n"), "{rendered}");
        assert!(rendered.contains("**user** ("), "{rendered}");
        assert!(rendered.contains("first note"), "{rendered}");
        assert!(rendered.contains("**agent:lead** ("), "{rendered}");
        assert!(rendered.contains("second note"), "{rendered}");
        assert!(rendered.ends_with("\n</comments>"), "{rendered}");

        // Multi-byte UTF-8 cap: must never panic across varied char boundaries.
        let mb = vec![
            tasks::WakeComment {
                actor: "user".into(),
                at_ms: 1_700_000_000_000,
                text: "older comment".into(),
            },
            tasks::WakeComment {
                actor: "user".into(),
                at_ms: 1_700_000_060_000,
                text: "é→ü".repeat(2000),
            },
        ];
        for cap in [80, 120, 500, WAKE_COMMENTS_MAX_CHARS] {
            let out = format_wake_comments(&mb, cap);
            assert!(
                out.contains("1 earlier comment omitted"),
                "cap={cap}: {out}"
            );
            assert!(out.ends_with('…'), "cap={cap}: {out}");
            if cap >= 120 {
                assert!(
                    out.chars().count() <= cap,
                    "cap={cap} exceeded: {}",
                    out.chars().count()
                );
            }
        }
    }

    #[test]
    fn assigned_wake_renders_comments_block_when_present() {
        let task = task_in(tasks::TaskState::Todo);
        let wake = tasks::Wake {
            id: "w-a".into(),
            agent: "ops".into(),
            task: Some(task.id.clone()),
            reason: tasks::WakeReason::Assigned,
            key: tasks::Wake::key_of("ops", Some(&task.id), tasks::WakeReason::Assigned),
            count: 2,
            claimed_by: None,
            created_ms: 0,
            body: None,
        };
        let comments = vec![tasks::WakeComment {
            actor: "user".into(),
            at_ms: 1_700_000_000_000,
            text: "start with module X".into(),
        }];
        let rendered = wake_text_with_comments(&wake, Some(&task), None, &comments);
        assert!(rendered.contains("Reason: assigned."), "{rendered}");
        assert!(rendered.contains("</task>\n\n<comments>\n"), "{rendered}");
        assert!(rendered.contains("start with module X"), "{rendered}");
        assert!(rendered.ends_with("\n</comments>"), "{rendered}");
    }

    #[test]
    fn graph_stage_block_renders_between_task_and_comments() {
        let mut task = task_in(tasks::TaskState::Review);
        task.graph = Some("software-feature@3".into());
        task.stage = Some("review".into());
        let wake = tasks::Wake {
            id: "w-stage".into(),
            agent: "rev-1".into(),
            task: Some(task.id.clone()),
            reason: tasks::WakeReason::Review,
            key: tasks::Wake::key_of("rev-1", Some(&task.id), tasks::WakeReason::Review),
            count: 1,
            claimed_by: None,
            created_ms: 0,
            body: Some(
                "<stage graph=\"software-feature@3\" stage=\"review\" round=\"1/2\" verdict=\"true\" next=\"accept → merge · send_back → build\">\nReview the diff.\n</stage>".into(),
            ),
        };
        let comments = vec![tasks::WakeComment {
            actor: "user".into(),
            at_ms: 1_700_000_000_000,
            text: "looks close".into(),
        }];
        let rendered = wake_text_with_comments(&wake, Some(&task), None, &comments);
        let task_end = rendered.find("</task>").expect("</task>");
        let stage_start = rendered.find("<stage ").expect("<stage>");
        let stage_end = rendered.find("</stage>").expect("</stage>");
        let comments_start = rendered.find("<comments>").expect("<comments>");
        assert!(task_end < stage_start, "{rendered}");
        assert!(stage_end < comments_start, "{rendered}");
        assert_eq!(rendered.matches("<stage ").count(), 1, "{rendered}");
    }

    #[test]
    fn identity_stamps_journal_date_and_marks_stale() {
        let f = parse(
            "karol",
            "---\ntitle: Infrastructure\nmodel: m1\n---\nYou run the clusters.",
        )
        .unwrap();
        const DAY: u64 = 24 * 60 * 60 * 1000;
        // 2026-12-01T12:00:00Z
        let written = 1_796_126_400_000_u64;
        let j = Some("## Done\n- x\n");
        let old = identity_stamped(&f, j, Some((written, written + 9 * DAY)), 3);
        assert!(
            old.contains("<journal updated=\"2026-12-01\" stale=\"true\">\n"),
            "{old}"
        );
        assert!(
            old.contains(JOURNAL_STALE_NOTE) && old.contains("live ledger"),
            "{old}"
        );
        let fresh = identity_stamped(&f, j, Some((written, written + 2 * DAY)), 3);
        assert!(
            fresh.contains("<journal updated=\"2026-12-01\">\n## Done\n- x\n</journal>"),
            "{fresh}"
        );
        assert!(!fresh.contains("stale"), "{fresh}");
        // exactly 7 days is not yet stale; no journal gets no stamp.
        let edge = identity_stamped(&f, Some("x"), Some((written, written + 7 * DAY)), 3);
        assert!(!edge.contains("stale"), "{edge}");
        let none = identity_stamped(&f, None, Some((written, written)), 3);
        assert!(
            none.contains("<journal>\n(first episode: no journal yet)\n</journal>"),
            "{none}"
        );
    }

    #[test]
    fn identity_leads_with_the_agent_and_has_the_disposition_rule() {
        let f = parse(
            "karol",
            "---\ntitle: Infrastructure\nmodel: m1\ntools: mutating\ncapabilities: k8s, networks\n---\nYou run the clusters.",
        )
        .unwrap();
        let text = identity(&f, Some("## Done\n- x\n"), 3);
        assert!(text.starts_with(
            "You are Infrastructure (`karol`), an agent on this theuth roster; you report to theuth. Your charter:\n\
             You run the clusters.\n\nCapabilities (when you are the one to hand a task to): k8s, networks\n\n\
             <journal>\n## Done\n- x\n</journal>\n\nYou are the desk of agent `karol`"
        ), "{text}");
        assert!(text.contains("model: `m1`, tools mutating"), "{text}");
        assert!(text.contains("at most 3 rounds per task"));
        assert!(text.contains("`task_reassign {task, to, why}`"));
        assert!(
            text.contains("Assigning yourself plus a please-review comment is not a review path")
        );
        assert!(
            text.contains("`blockers_resolved`")
                && text.contains("`children_completed`")
                && text.contains("never poll")
        );
        assert!(text.contains(
            "`review | blocked | done(by reviewer) | delegated (child task exists) | continuing`"
        ));
        assert!(text.contains("`blocked: \"no continuation\"` and your manager is woken"));
        assert!(!text.contains("You are theuth"));
        assert!(identity(&f, None, 3).contains("(first episode: no journal yet)"));
        let child = child_identity(&f, None);
        assert!(child.starts_with(
            "You are working for Infrastructure (`karol`), an agent on this theuth roster. Its desk"
        ));
    }

    /// 79 §4.9: a pinned agent's desk is told its children run on the VM's
    /// engine; an unpinned one has no such line.
    #[test]
    fn identity_names_the_pin() {
        let unpinned = parse("ops", "---\ntitle: Ops\n---\nx").unwrap();
        assert!(!identity(&unpinned, None, 3).contains("Runs in:"));
        let own = parse("ops", "---\ntitle: Ops\nruns_in: vm\n---\nx").unwrap();
        let text = identity(&own, None, 3);
        assert!(
            text.contains("Runs in: sandbox VM `vm-ops`")
                && text.contains("`blocked: sandbox:vm-ops`"),
            "{text}"
        );
        let named = parse("ops", "---\ntitle: Ops\nruns_in: vm:lab\n---\nx").unwrap();
        assert!(identity(&named, None, 3).contains("Runs in: sandbox VM `lab`"));
    }

    /// 70 DESK-PROTOCOL (e): the fit-check roster lists every other active agent with capabilities.
    #[test]
    fn roster_block_lists_active_others_with_capabilities() {
        let karol = parse(
            "karol",
            "---\ntitle: Infrastructure\ncapabilities: k8s clusters,\n  networks\n---\nK.",
        )
        .unwrap();
        let paused = parse("mkt", "---\npaused: true\ncapabilities: ads\n---\nM.").unwrap();
        let plain = parse("ops", "Ops.").unwrap();
        let files = [karol.clone(), paused, plain.clone()];
        let block = roster_block("theuth", files.iter(), &HashMap::new());
        assert!(
            block.contains("- `karol` (Infrastructure): k8s clusters, networks"),
            "{block}"
        );
        assert!(
            block.contains("- `ops` (ops): (no capabilities stated)"),
            "{block}"
        );
        assert!(
            !block.contains("mkt"),
            "paused agents are not offered: {block}"
        );
        assert!(block.contains("`task_reassign()`"));
        assert!(
            roster_block("karol", [karol].iter(), &HashMap::new())
                .contains("(no other active agent)")
        );
    }

    /// Every active desk line carries the addresses `send_message` takes: `agent:<name>` and,
    /// for a live desk, the canonical `session:<uuid>`.
    #[test]
    fn roster_block_includes_canonical_desk_addresses() {
        let karol = parse(
            "karol",
            "---\ntitle: Infrastructure\ncapabilities: k8s\n---\nK.",
        )
        .unwrap();
        let ops = parse("ops", "---\ntitle: Operations\n---\nO.").unwrap();
        let idle = parse("idle", "I.").unwrap();
        let files = [karol, ops, idle];
        let (k, o) = (SessionId::new(), SessionId::new());
        let desks = HashMap::from([("karol".to_owned(), k), ("ops".to_owned(), o)]);
        let block = roster_block("theuth", files.iter(), &desks);
        let line = |name: &str| {
            block
                .lines()
                .find(|l| l.starts_with(&format!("- `{name}`")))
                .unwrap_or_else(|| panic!("no line for {name}: {block}"))
        };
        assert!(
            line("karol").contains("agent:karol")
                && line("karol").contains(&format!("session:{k}")),
            "{block}"
        );
        assert!(
            line("ops").contains("agent:ops") && line("ops").contains(&format!("session:{o}")),
            "{block}"
        );
        // No live desk: the agent address alone, honestly.
        assert!(
            line("idle").contains("agent:idle") && !line("idle").contains("session:"),
            "{block}"
        );
    }

    /// The compact who's-who: one line per other active agent, addresses only.
    #[test]
    fn directory_lists_other_active_agents_with_addresses() {
        let karol = parse(
            "karol",
            "---\ntitle: Infrastructure\ncapabilities: k8s\n---\nK.",
        )
        .unwrap();
        let paused = parse("mkt", "---\npaused: true\n---\nM.").unwrap();
        let idle = parse("idle", "I.").unwrap();
        let me = parse("ops", "---\ntitle: Operations\n---\nO.").unwrap();
        let files = [karol, paused, idle, me.clone()];
        let k = SessionId::new();
        let desks = HashMap::from([("karol".to_owned(), k)]);
        let dir = directory("ops", files.iter(), &desks);
        assert!(
            dir.contains(&format!(
                "- karol (Infrastructure): agent:karol · session:{k}\n"
            )),
            "{dir}"
        );
        assert!(dir.contains("- idle (idle): agent:idle\n"), "{dir}");
        assert!(
            !dir.contains("mkt") && !dir.contains("`ops`") && !dir.contains("- ops"),
            "{dir}"
        );
        assert!(!dir.contains("k8s"), "no capabilities paragraph: {dir}");
        assert_eq!(directory("karol", [files[0].clone()].iter(), &desks), "");
        // `identity_with_directory` appends it; with no one else it is plain `identity`.
        let with = identity_with_directory(&me, None, None, 3, files.iter(), &desks);
        assert!(
            with.starts_with(&identity(&me, None, 3)) && with.ends_with("</agents>"),
            "{with}"
        );
        assert_eq!(
            identity_with_directory(&me, None, None, 3, [me.clone()].iter(), &desks),
            identity(&me, None, 3)
        );
    }

    /// A user's stop (or a shutdown, timeout, provider error) is not a model yield: nothing is judged.
    #[test]
    fn interrupted_turns_are_not_yields() {
        use super::nudges::yielded;
        for natural in ["end_turn", "stop", "STOP", "max_tokens", "length", ""] {
            assert!(yielded(natural), "{natural}");
        }
        for interrupted in ["cancelled", "timed_out", "error"] {
            assert!(!yielded(interrupted), "{interrupted}");
        }
    }

    /// 70 DESK-PROTOCOL 3: the table's rows judge a turn end — an assigned wake
    /// left in `todo` or in `doing` with nothing to wait on is unhandled; a
    /// live child or a continuation is not; a review wake needs the transition;
    /// a comment wake needs a reply.
    #[test]
    fn nudge_table_judges_turn_ends() {
        use tasks::{TaskEvent, TaskState as S, WakeReason as R};
        let mut t = tasks::Task {
            id: tasks::TaskId("12".into()),
            key: None,
            title: "Check cluster health".into(),
            brief: String::new(),
            owner: "agent:karol".parse().unwrap(),
            state: S::Todo,
            reviewer: None,
            blockers: vec![],
            blocks: vec![],
            parent: None,
            accent: None,
            project: None,
            where_: None,
            harness: None,
            external: vec![],
            thread: None,
            checkout: None,
            schedule: None,
            created_by: "user".into(),
            created_ms: 0,
            updated_ms: 0,
            no_progress_count: 0,
            resolved_blockers: vec![],
            next_wake_after_ms: None,
            done_when: None,
            attachments: vec![],
            priority: tasks::Priority::Medium,
            home: None,
            cost: None,
            cost_flag: None,
            item: None,
            graph: None,
            stage: None,
            params: Default::default(),
            assign: Default::default(),
            rounds: Default::default(),
            tree: None,
        };
        let id = t.id.clone();
        let wake = move |reason| tasks::Wake {
            id: "w".into(),
            agent: "karol".into(),
            task: Some(id.clone()),
            reason,
            key: String::new(),
            count: 1,
            claimed_by: None,
            created_ms: 0,
            body: None,
        };
        let serving = |reason, state, owner: &str| Serving {
            wake: wake(reason),
            state: Some(state),
            owner: Some(owner.parse().unwrap()),
            events: 0,
            nudged: false,
            rounds: 0,
            children: HashSet::new(),
            logged_live_child: false,
            turn_seen: false,
        };
        let ev = |field: &str, after: &str| TaskEvent {
            at_ms: 0,
            actor: "agent:karol".into(),
            session: None,
            field: field.into(),
            before: None,
            after: Some(after.into()),
        };
        let judge = |s: &Serving, t: &tasks::Task, events: &[TaskEvent], live: bool| {
            match nudges::for_reason(s.wake.reason) {
                Some(nudges::Nudge::TurnEnd {
                    unhandled, text, ..
                }) => (unhandled(s, t, events, live), text(t)),
                _ => panic!("no row for {:?}", s.wake.reason),
            }
        };

        // assigned: still todo → nudge names the four options
        let s = serving(R::Assigned, S::Todo, "agent:karol");
        let (u, text) = judge(&s, &t, &[], false);
        assert!(u);
        for opt in [
            "disposition: done",
            "disposition: review {reviewer}",
            "disposition: blocked {on}",
            "disposition: continuing {by}",
        ] {
            assert!(text.contains(opt), "{text}");
        }
        assert!(text.contains(nudges::THEN));
        // reassigned → handled
        t.owner = "agent:ops".parse().unwrap();
        assert!(!judge(&s, &t, &[], false).0);
        t.owner = "agent:karol".parse().unwrap();
        // checked out, child running → handled; child gone, nothing filed → unhandled
        t.state = S::Doing;
        assert!(!judge(&s, &t, &[], true).0);
        assert!(
            judge(&s, &t, &[], false).0,
            "child returned, no disposition: the follow-through nudge"
        );
        assert!(!judge(&s, &t, &[ev("disposition", "delegated:77")], false).0);
        assert!(!judge(&s, &t, &[ev("disposition", "continuing:nightly")], false).0);
        // a disposition moved it → handled
        t.state = S::Review;
        assert!(!judge(&s, &t, &[], false).0);

        // review wake: only the transition counts
        let s = serving(R::Review, S::Review, "agent:ops");
        assert!(
            judge(&s, &t, &[ev("comment", "looks fine to me")], false).0,
            "an opinion is not a review"
        );
        t.state = S::Done;
        assert!(!judge(&s, &t, &[], false).0);

        // comment wake: any event by the agent is a reply
        t.state = S::Doing;
        let s = serving(R::Comment, S::Doing, "agent:karol");
        assert!(judge(&s, &t, &[], false).0);
        assert!(!judge(&s, &t, &[ev("comment", "answered")], false).0);

        // the time rows exist for the ruling
        assert!(
            nudges::TABLE
                .iter()
                .filter(|n| matches!(n, nudges::Nudge::Time { .. }))
                .count()
                >= 2
        );

        // continuing_session_since_checkout: honours pre-delivery continuing on Assigned/Reassigned
        // only when held unfenced by the waking session and recorded since its checkout.
        let mut t_co = t.clone();
        t_co.state = S::Doing;
        t_co.checkout = Some(tasks::Checkout {
            session: "s-karol".into(),
            engine: "mac".into(),
            epoch: 1,
            progress_at_ms: 0,
            orphaned: false,
            taken: false,
        });
        let s_assigned = serving(R::Assigned, S::Doing, "agent:karol");
        let mut pre_disp = ev("disposition", "continuing:session:child-42");
        pre_disp.session = Some("s-karol".into());
        let pre_events = vec![
            ev("checkout", "s-karol@mac#1"),
            pre_disp,
            ev("disposition", "left_to_agent:d1"),
        ];
        assert_eq!(
            nudges::continuing_session_since_checkout(&s_assigned, &t_co, "s-karol", &pre_events),
            Some("child-42".into())
        );
        // Disposition written by another session does not match even when s-karol holds checkout.
        let mut foreign_disp = ev("disposition", "continuing:session:child-42");
        foreign_disp.session = Some("s-other".into());
        let foreign_events = vec![ev("checkout", "s-karol@mac#1"), foreign_disp];
        assert_eq!(
            nudges::continuing_session_since_checkout(
                &s_assigned,
                &t_co,
                "s-karol",
                &foreign_events
            ),
            None
        );
        // Different session holding checkout does not match.
        assert_eq!(
            nudges::continuing_session_since_checkout(&s_assigned, &t_co, "s-other", &pre_events),
            None
        );
        // Disposition from before the latest checkout does not carry over.
        let stale_events = vec![
            ev("disposition", "continuing:session:old-child"),
            ev("checkout", "s-karol@mac#2"),
        ];
        assert_eq!(
            nudges::continuing_session_since_checkout(&s_assigned, &t_co, "s-karol", &stale_events),
            None
        );
        assert_eq!(
            nudges::verdict_with_continuing(
                "end_turn",
                &s_assigned,
                Some((&t_co, &[])),
                false,
                true
            ),
            nudges::Verdict::Handled
        );
        assert_eq!(
            nudges::verdict_with_continuing(
                "end_turn",
                &s_assigned,
                Some((&t_co, &[])),
                false,
                false
            ),
            nudges::Verdict::Nudge
        );
    }

    /// WAKE-LIVE-CHILD D1: a cold descendant that was not spawned for this
    /// wake is not a live child — after a restart every pre-restart child
    /// is `Idle` with `finished_at: None`, and that must not park the wake.
    #[test]
    fn cold_children_are_not_live() {
        use agent::AgentState as A;
        let kid = |id, state, finished: bool| agent::AgentInfo {
            id,
            name: "kid".into(),
            parent: SessionId::new(),
            depth: 1,
            agent: None,
            model: String::new(),
            state,
            started_at: None,
            finished_at: finished.then(chrono::Utc::now),
            last: String::new(),
            project: None,
            retention: Default::default(),
            activity: Default::default(),
            cap: None,
            kind: Default::default(),
            observed: None,
            stream_fork_seq: None,
        };
        let mine = SessionId::new();
        let other = SessionId::new();
        let s = Serving {
            wake: tasks::Wake {
                id: "w".into(),
                agent: "theuth".into(),
                task: None,
                reason: tasks::WakeReason::Mention,
                key: String::new(),
                count: 1,
                claimed_by: None,
                created_ms: 0,
                body: None,
            },
            state: None,
            owner: None,
            events: 0,
            nudged: false,
            rounds: 0,
            children: HashSet::from([mine]),
            logged_live_child: false,
            turn_seen: false,
        };
        // (a) the restart case: cold, never seen finishing, not ours
        assert!(!nudges::live_child(&s, &[kid(other, A::Idle, false)]));
        // (b) spawned for this wake, not started yet
        assert!(nudges::live_child(&s, &[kid(mine, A::Idle, false)]));
        // (c) running now, whoever spawned it
        assert!(nudges::live_child(&s, &[kid(other, A::Running, false)]));
        assert!(nudges::live_child(
            &s,
            &[kid(
                other,
                A::Awaiting {
                    from: "parent".into()
                },
                false
            )]
        ));
        // (d) ours and finished
        assert!(!nudges::live_child(&s, &[kid(mine, A::Idle, true)]));
        // (e) failed or cancelled strangers
        assert!(!nudges::live_child(
            &s,
            &[kid(other, A::Error, false), kid(other, A::Cancelled, false)]
        ));
        assert!(!nudges::live_child(&s, &[]));
    }

    /// A task in `state`, owned by `agent:karol`, for the verdict tests.
    pub(crate) fn task_in(state: tasks::TaskState) -> tasks::Task {
        tasks::Task {
            id: tasks::TaskId("12".into()),
            key: None,
            title: "t".into(),
            brief: String::new(),
            owner: "agent:karol".parse().unwrap(),
            state,
            reviewer: None,
            blockers: vec![],
            blocks: vec![],
            parent: None,
            accent: None,
            project: None,
            where_: None,
            harness: None,
            external: vec![],
            thread: None,
            checkout: None,
            schedule: None,
            created_by: "user".into(),
            created_ms: 0,
            updated_ms: 0,
            no_progress_count: 0,
            resolved_blockers: vec![],
            next_wake_after_ms: None,
            done_when: None,
            attachments: vec![],
            priority: tasks::Priority::Medium,
            home: None,
            cost: None,
            cost_flag: None,
            item: None,
            graph: None,
            stage: None,
            params: Default::default(),
            assign: Default::default(),
            rounds: Default::default(),
            tree: None,
        }
    }

    /// Serving a `reason` wake on task 12, delivered in `state`.
    fn serving_on(reason: tasks::WakeReason, state: tasks::TaskState) -> Serving {
        Serving {
            wake: tasks::Wake {
                id: "w".into(),
                agent: "karol".into(),
                task: Some(tasks::TaskId("12".into())),
                reason,
                key: String::new(),
                count: 1,
                claimed_by: None,
                created_ms: 0,
                body: None,
            },
            state: Some(state),
            owner: Some("agent:karol".parse().unwrap()),
            events: 0,
            nudged: false,
            rounds: 0,
            children: HashSet::new(),
            logged_live_child: false,
            turn_seen: false,
        }
    }

    /// WAKE-LIVE-CHILD D2 through the pure verdict: a turn that did not
    /// yield hands the wake back — 5 min after a cancel, the plain back-off
    /// after an error or a timeout — whatever the task or children say.
    #[test]
    fn non_yield_verdicts_release_with_floor() {
        use nudges::{Verdict, verdict};
        use tasks::{TaskState as S, WakeReason as R};
        let s = serving_on(R::Assigned, S::Todo);
        let t = task_in(S::Todo);
        for live in [false, true] {
            assert_eq!(
                verdict("cancelled", &s, Some((&t, &[])), live),
                Verdict::Release {
                    min_backoff_ms: 300_000
                }
            );
            for stop in ["error", "timed_out"] {
                assert_eq!(
                    verdict(stop, &s, Some((&t, &[])), live),
                    Verdict::Release { min_backoff_ms: 0 },
                    "{stop}"
                );
            }
        }
        assert_eq!(
            verdict("cancelled", &s, None, false),
            Verdict::Release {
                min_backoff_ms: 300_000
            },
            "a task-less wake too"
        );
    }

    /// WAKE-LIVE-CHILD D1 through the pure verdict: a live child defers the
    /// rows whose `unhandled` ignores children (todo, review, reply); the
    /// `doing` row reads a live child as the continuation (handled). Without
    /// one: nudge first, then block; a yield on a task-less wake is handled.
    #[test]
    fn live_child_defers_only_rows_that_ignore_children() {
        use nudges::{Verdict, verdict};
        use tasks::{TaskState as S, WakeReason as R};
        let rows = [
            (R::Assigned, S::Todo),
            (R::Review, S::Review),
            (R::Comment, S::Doing),
        ];
        for (reason, state) in rows {
            let mut s = serving_on(reason, state);
            let t = task_in(state);
            let at = |s: &Serving, live| verdict("end_turn", s, Some((&t, &[])), live);
            assert_eq!(at(&s, true), Verdict::Defer, "{reason:?}");
            assert_eq!(at(&s, false), Verdict::Nudge, "{reason:?}");
            s.nudged = true;
            assert_eq!(at(&s, true), Verdict::Defer, "{reason:?} nudged");
            assert_eq!(at(&s, false), Verdict::Block, "{reason:?} nudged");
        }
        let s = serving_on(R::Assigned, S::Todo);
        let doing = task_in(S::Doing);
        assert_eq!(
            verdict("end_turn", &s, Some((&doing, &[])), true),
            Verdict::Handled
        );
        assert_eq!(
            verdict("end_turn", &s, Some((&doing, &[])), false),
            Verdict::Nudge
        );
        assert_eq!(verdict("end_turn", &s, None, true), Verdict::Handled);
    }

    #[test]
    fn idle_rotation_uses_the_given_clock() {
        let mut d = Desk {
            session: SessionId::new(),
            episode: "e".into(),
            last_active_ms: 1_000_000,
            working: false,
            primed: true,
            model: None,
            serving: None,
            memory: agent::MemoryMode::Epochs,
            pending_memory: None,
            streams: HashMap::new(),
            next_stream_n: 1,
            pending_notes: Vec::new(),
            file_touches: HashMap::new(),
            active_calls: HashMap::new(),
        };
        let idle = 21_600;
        assert!(
            !d.idle_due(1_000_000 + idle * 1000, idle, false),
            "exactly the limit is not over it"
        );
        assert!(d.idle_due(1_000_000 + idle * 1000 + 1, idle, false));
        d.working = true;
        assert!(
            !d.idle_due(u64::MAX / 2, idle, false),
            "a running turn is not idle"
        );
        d.working = false;
        d.primed = false;
        assert!(
            !d.idle_due(u64::MAX / 2, idle, false),
            "an empty desk has nothing to journal"
        );
        assert!(context_due(61, 100, 60));
        assert!(!context_due(60, 100, 60));
        assert!(
            !context_due(1_000_000, 0, 60),
            "unknown window never rotates"
        );
    }

    /// WAKE-LIVE-CHILD D5: a desk waiting on a running child or job is not idle.
    #[test]
    fn desk_with_running_child_is_not_idle() {
        let d = Desk {
            session: SessionId::new(),
            episode: "e".into(),
            last_active_ms: 0,
            working: false,
            primed: true,
            model: None,
            serving: None,
            memory: agent::MemoryMode::Epochs,
            pending_memory: None,
            streams: HashMap::new(),
            next_stream_n: 1,
            pending_notes: Vec::new(),
            file_touches: HashMap::new(),
            active_calls: HashMap::new(),
        };
        assert!(d.idle_due(u64::MAX / 2, 1, false));
        assert!(!d.idle_due(u64::MAX / 2, 1, true));
    }

    /// A failed or empty refresh is not retried within [`REFRESH_RETRY_FLOOR_MS`] of the
    /// attempt, even when the desk was active and has been quiet again since.
    #[test]
    fn failed_refresh_is_not_retried_within_the_floor() {
        let attempted = 100 * 3_600_000;
        let mut d = Desk {
            session: SessionId::new(),
            episode: "e".into(),
            last_active_ms: attempted + 60_000,
            working: false,
            primed: true,
            model: None,
            serving: None,
            memory: agent::MemoryMode::Log,
            pending_memory: None,
            streams: HashMap::new(),
            next_stream_n: 1,
            pending_notes: Vec::new(),
            file_touches: HashMap::new(),
            active_calls: HashMap::new(),
        };
        let journal = Some(0);
        let quiet = d.last_active_ms + REFRESH_QUIET_MS + 1;
        assert!(
            !d.journal_refresh_due(quiet, journal, attempted, 86_400, false),
            "active, then quiet 30 min: still within the floor"
        );
        let floor = attempted + REFRESH_RETRY_FLOOR_MS;
        d.last_active_ms = floor - REFRESH_QUIET_MS - 2;
        assert!(!d.journal_refresh_due(floor, journal, attempted, 86_400, false));
        assert!(d.journal_refresh_due(floor + 1, journal, attempted, 86_400, false));
    }

    #[test]
    fn journal_is_written_and_capped() {
        let dir = std::env::temp_dir().join(format!(
            "roster-journal-{}-{}",
            std::process::id(),
            uuid::Uuid::now_v7()
        ));
        assert_eq!(read_journal(&dir, "ops"), None);
        let path = write_journal(&dir, "ops", "  ## Done\n- rotated cert\n", 8192).unwrap();
        assert_eq!(path, dir.join("roster/journal/ops.md"));
        assert_eq!(
            read_journal(&dir, "ops").unwrap(),
            "## Done\n- rotated cert\n"
        );
        // Cap at a char boundary: "éé" is 4 bytes; a 3-byte cap keeps one char.
        write_journal(&dir, "ops", "éé", 3).unwrap();
        assert_eq!(read_journal(&dir, "ops").unwrap(), "é\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_identity_includes_desk_charter_and_siblings() {
        let f = parse(
            "ops",
            "---\ntitle: Operations\nmemory: log\nstreams: 3\n---\nYou keep production healthy.",
        )
        .unwrap();
        let s0 = SessionId::new();
        let s2 = SessionId::new();
        let siblings = vec![("s0".to_owned(), s0), ("s2".to_owned(), s2)];
        let text = stream_identity(
            &f,
            Some("## Done\n- checked certs\n"),
            3,
            "s1",
            s0,
            &siblings,
        );

        // Contains full desk identity (charter, journal, manual).
        assert!(text.contains("You are Operations (`ops`)"), "{text}");
        assert!(text.contains("You keep production healthy."), "{text}");
        assert!(text.contains("## Done\n- checked certs"), "{text}");
        assert!(text.contains("You are the desk of agent `ops`"), "{text}");

        // Contains `<stream>` notice naming s1, s0, live siblings, shared log, and journal rule.
        assert!(
            text.contains("<stream>") && text.contains("</stream>"),
            "{text}"
        );
        assert!(text.contains("`s1`"), "{text}");
        assert!(text.contains(&format!("session:{s0}")), "{text}");
        assert!(text.contains(&format!("s2 (session:{s2})")), "{text}");
        assert!(text.contains("log_search(scope=\"desk\")"), "{text}");
        assert!(
            text.contains("send_message") && text.contains("discover_peers"),
            "{text}"
        );
        assert!(
            text.to_ascii_lowercase()
                .contains("never write the desk journal"),
            "{text}"
        );
        assert!(
            text.to_ascii_lowercase()
                .contains("finish your assigned request and stop"),
            "{text}"
        );
    }

    #[test]
    fn desk_charter_has_no_next_section() {
        let hired = parse("ops", "---\ntitle: Ops\n---\nYou keep production healthy.").unwrap();
        let m = manual(&hired, 3);
        let id = identity(&hired, None, 3);
        assert!(!m.contains("## Next"), "{m}");
        assert!(!id.contains("## Next"), "{id}");

        let dir = std::env::temp_dir().join(format!("roster-desk-next-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = crate::file::default_agent(&dir, None);
        assert!(!manual(&root, 3).contains("## Next"));
        assert!(!identity(&root, None, 3).contains("## Next"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn desk_manual_has_item_filing_and_close_reports_up_rules() {
        let hired = parse("ops", "---\ntitle: Ops\n---\nYou keep production healthy.").unwrap();
        let m = manual(&hired, 3);
        assert!(
            m.contains("three or more related tasks")
                && m.contains("one-sentence outcome")
                && m.contains("item_create()"),
            "desk manual must include item filing rule: {m}"
        );
        assert!(
            m.contains("last open task of an item")
                && m.contains("report the item done up your line"),
            "desk manual must include close-reports-up rule: {m}"
        );

        let dir = std::env::temp_dir().join(format!("roster-desk-items-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = crate::file::default_agent(&dir, None);
        let rm = manual(&root, 3);
        assert!(rm.contains("item_create()"), "{rm}");
        assert!(rm.contains("report the item done up your line"), "{rm}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_notices_recognized_as_harness_openers() {
        let s0 = SessionId::new();
        let s2 = SessionId::new();
        let notice = stream_notice(
            "ops",
            "s1",
            s0,
            &[("s0".to_owned(), s0), ("s2".to_owned(), s2)],
        );
        let first_input = format!(
            "{notice}\n\nWake: task t-1 — Fix CI. Reason: assigned. Do not switch to another task until this wake is handled."
        );
        let done_note = stream_done_notice("s1", "checked CI", 2, 0.05);

        assert!(
            agent::is_harness_opener(&notice),
            "bare stream_notice must be recognized as harness input: {notice}"
        );
        assert!(
            agent::is_harness_opener(&first_input),
            "stream_notice + wake first input must be recognized as harness input: {first_input}"
        );
        assert!(
            agent::is_harness_opener(&done_note),
            "stream_done_notice must be recognized as harness input: {done_note}"
        );
        assert!(
            agent::is_harness_opener("<sibling s1> checked out t-1"),
            "sibling note must be recognized as harness input"
        );
        assert!(
            !agent::is_harness_opener("<streamer> hello"),
            "unrelated tag prefix must not match <stream>"
        );
        assert!(
            !agent::is_harness_opener("Check the deploy logs"),
            "person-typed message must not be recognized as harness input"
        );
    }

    #[test]
    fn real_roster_wake_with_time_prefix_and_task_tail_is_harness_opener() {
        let mut task = task_in(tasks::TaskState::Todo);
        task.title = "Fix CI build".into();
        task.brief = "Investigate the flaky test on main.".into();
        task.done_when = Some("CI is green.".into());
        let wake = tasks::Wake {
            id: "w-1".into(),
            agent: "ops".into(),
            task: Some(task.id.clone()),
            reason: tasks::WakeReason::Assigned,
            key: tasks::Wake::key_of("ops", Some(&task.id), tasks::WakeReason::Assigned),
            count: 1,
            claimed_by: None,
            created_ms: 0,
            body: None,
        };
        let comments = vec![tasks::WakeComment {
            actor: "user".into(),
            at_ms: 1_700_000_000_000,
            text: "please check the failing test".into(),
        }];
        let mut body = wake_text_with_comments(&wake, Some(&task), None, &comments);
        body.push_str("\n\n");
        body.push_str(&roster_block("ops", std::iter::empty(), &HashMap::new()));

        let stamp = agent::clock::stamp(chrono::Local::now(), None);
        let stamped = format!("{stamp}\n{body}");

        assert!(stamped.starts_with("<time now=\""), "{stamped}");
        assert!(stamped.contains("\nWake: task "), "{stamped}");
        assert!(stamped.contains("<task id=\""), "{stamped}");
        assert!(stamped.contains("</task>"), "{stamped}");
        assert!(stamped.contains("<comments>"), "{stamped}");
        assert!(
            agent::is_harness_opener(&body),
            "production roster wake body must be recognized as harness opener: {body}"
        );
        assert!(
            agent::is_harness_opener(&stamped),
            "production roster wake with <time now=…/> prefix and task tail must be recognized as harness opener: {stamped}"
        );

        let s0 = SessionId::new();
        let notice = stream_notice("ops", "s1", s0, &[("s0".to_owned(), s0)]);
        let stamped_stream_wake = format!("{stamp}\n{notice}\n\n{body}");
        assert!(
            agent::is_harness_opener(&stamped_stream_wake),
            "stamped forked stream wake must be recognized as harness opener: {stamped_stream_wake}"
        );
    }

    #[test]
    fn desk_manual_has_graph_filing_guidance() {
        let hired = parse("eng-lead", "---\ntitle: Eng Lead\n---\nLead engineering.").unwrap();
        let m = manual(&hired, 4);
        let low = m.to_ascii_lowercase();
        assert!(
            low.contains("pick a graph when filing") && m.contains("graph_list for:"),
            "desk manual must include graph filing guidance (243 D): {m}"
        );
    }
}
