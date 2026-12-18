//! The rules (67 §7.2–7.5) over [`Store`]: transitions, checkout and
//! epochs, the event log and thread, wakes (coalesce, dispatch, back-off),
//! the cross-task write cap, the orphan sweep, disposition enforcement.
//! No actor, no runtime: the actor in `lib.rs` delegates here and tests
//! drive it with a mock clock, router and thread.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

#[path = "ledger_graph.rs"]
mod graph_exec;
pub use graph_exec::stage_decision_key;

use crate::DeskRouter;
use crate::config::TasksConfig;
use crate::packet;
use crate::store::Store;
use crate::thread::Thread;
use crate::types::{
    Checkout, DoneBecause, ItemChangeKind, ItemChanged, ItemId, Owner, Priority, StageTree,
    StageVerdict, Task, TaskChangeKind, TaskChanged, TaskCreate, TaskEvent, TaskFilter, TaskId,
    TaskPatch, TaskState, Wake, WakeComment, WakeReason, parse_accent,
};
use serde::{Deserialize, Serialize};

/// ms since the epoch, injectable for tests.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// Blocker text of a task that its episode closed without a disposition (67 §7.3).
pub const NO_CONTINUATION: &str = "no continuation";

/// Blocker text of a task parked after hitting `tasks.max_wake_retries`
/// consecutive failing wakes or turn restarts. Cleared by a user's unblock
/// ([`system_blocker`]).
pub const WAKE_RETRY_CAP: &str = "wake_retries:exhausted";

/// `task_events.field` recording one consecutive wake/turn failure attempt
/// (`before` = attempt number, `after` = failure reason).
pub const WAKE_FAILED_FIELD: &str = "wake_failed";

/// A blocker the system (or an agent's disposition) wrote, which a user's
/// unblock clears: `no continuation`, `wake_retries:exhausted`, `engine:*`, `person:*`.
/// A `decision:*` needs its answer and a task id (no colon) its task; those stay.
pub fn system_blocker(b: &str) -> bool {
    b == NO_CONTINUATION || (b.contains(':') && !b.starts_with("decision:"))
}

/// 132 D5: one decision or review of the caller's line that waits on the user
/// (`task_waiting_on_user`).
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Waiting {
    /// The task.
    pub task: TaskId,
    /// Its title.
    pub title: String,
    /// Decision or review.
    pub kind: packet::PacketKind,
    /// `decision:<id>` | `review:<task>`.
    pub key: String,
    /// When it was raised (ms since epoch).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub since_ms: u64,
    /// The question (decision) or the outcome (review), sentence-clipped.
    pub head: String,
}

/// Placeholder `claimed_by` between claim and a successful delivery when the
/// agent has no desk yet; replaced by the desk id once delivery returns.
pub const DISPATCHING: &str = "dispatching";

/// `<kind> "<title>"` — how an attachment is named in events and thread lines (the id when the title is empty).
pub fn attachment_label(r: &agent::attach::AttachRef) -> String {
    let title = if r.title.is_empty() {
        r.id.as_str()
    } else {
        r.title.as_str()
    };
    format!("{} \"{}\"", r.kind, title)
}

/// Attachments deduplicated by kind + id, first occurrence kept, blank ids dropped.
pub fn dedupe_attachments(refs: Vec<agent::attach::AttachRef>) -> Vec<agent::attach::AttachRef> {
    let mut seen = HashSet::new();
    refs.into_iter()
        .filter(|r| !r.id.trim().is_empty() && seen.insert((r.kind, r.id.clone())))
        .collect()
}

/// 68 §4.4: takes an orphaned checkout's session here before the `Resume`
/// wake, so the resumed desk continues the replicated transcript instead of
/// starting over from the progress note.
#[async_trait::async_trait]
pub trait SessionTaker: Send + Sync {
    /// `Ok` once `session` is owned here; `Err` keeps the progress-note fallback.
    async fn take(&self, session: &str) -> Result<(), String>;
}

/// The real taker: `TakeSession { reason: Orphan }` on the sessions actor.
pub struct MeshTaker;

#[async_trait::async_trait]
impl SessionTaker for MeshTaker {
    async fn take(&self, session: &str) -> Result<(), String> {
        let id = session.parse().map_err(|e| format!("{session}: {e}"))?;
        let actor =
            sessionsync::actor().ok_or_else(|| "sessions actor is not running".to_owned())?;
        actor
            .ask(sessionsync::TakeSession {
                id,
                reason: sessionsync::TakeReason::Orphan,
                by_user: false,
                caller: None,
            })
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// What the sweep knows about a checkout's session before calling it stale
/// (WAKE-LIVE-CHILD D4): whether it or any descendant works right now, and
/// when any of them was last active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Liveness {
    /// A turn, job, PTY or child is running now.
    pub active_now: bool,
    /// Newest `last_active` over the session and its descendants (epoch ms).
    pub last_active_ms: Option<u64>,
}

/// Answers [`Liveness`] for a session; `None` = unknown (no agent actor, a
/// session this engine never saw), which keeps the progress-note rule alone.
#[async_trait::async_trait]
pub trait LivenessProbe: Send + Sync {
    /// Liveness of `session` and its subtree.
    async fn liveness(&self, session: &str) -> Option<Liveness>;
}

/// One checkout's probe answer, pinned to the checkout it was asked for so
/// [`Ledger::sweep_apply`] can tell a checkout that moved on meanwhile.
#[derive(Clone, Debug)]
pub struct Probed {
    /// `Checkout::session` when probed.
    pub session: String,
    /// `Checkout::epoch` when probed.
    pub epoch: u32,
    /// The probe's answer.
    pub live: Option<Liveness>,
}

/// The asking half of the orphan sweep ([`Ledger::prober`]). It runs off the
/// tasks mailbox: the probe asks the agent actor, which may be asking tasks
/// back at that moment (`Identities::identity` → `ListTasks`).
#[derive(Clone)]
pub struct SweepProber {
    store: Store,
    probe: Arc<dyn LivenessProbe>,
    stale_ms: u64,
}

impl SweepProber {
    /// Probes every `doing` checkout on a reachable (or unknown) engine
    /// whose progress note is already stale at `now`; the rest need no answer.
    pub async fn probe(
        &self,
        now: u64,
        reachable: Option<&HashSet<String>>,
    ) -> R<HashMap<TaskId, Probed>> {
        let doing = self
            .store
            .list(&TaskFilter {
                state: Some(vec![TaskState::Doing]),
                ..Default::default()
            })
            .await
            .map_err(db)?;
        let mut out = HashMap::new();
        for t in doing {
            let Some(c) = t.checkout else { continue };
            if c.orphaned
                || reachable.is_some_and(|r| !r.contains(&c.engine))
                || now.saturating_sub(c.progress_at_ms) < self.stale_ms
            {
                continue;
            }
            let mut live = self.probe.liveness(&c.session).await;
            if let Some(child) =
                continuing_child_since_checkout(&self.store, &t.id, &c.session).await?
                && let Some(child_live) = self.probe.liveness(&child).await
            {
                live = Some(match live {
                    Some(l) => Liveness {
                        active_now: l.active_now || child_live.active_now,
                        last_active_ms: l.last_active_ms.max(child_live.last_active_ms),
                    },
                    None => child_live,
                });
            }
            out.insert(
                t.id,
                Probed {
                    session: c.session,
                    epoch: c.epoch,
                    live,
                },
            );
        }
        Ok(out)
    }
}

/// One claimed wake the actor must deliver off the mailbox.
pub struct Delivery {
    /// The wake, `claimed_by` set.
    pub wake: Wake,
    /// Its task.
    pub task: Option<Task>,
    /// New comments since the desk's last wake on this task (excluding the woken agent's own).
    pub comments: Vec<WakeComment>,
}

/// 238 D8: tracking for a delivered wake, keyed by `wake.id` so closing one
/// stream never clears a sibling stream's delivery state.
#[derive(Clone, Debug)]
struct DeliveredWake {
    agent: String,
    task: TaskId,
    session: Option<String>,
    updated_ms: u64,
    /// Highest `task_thread_entries.id` covered by this wake delivery.
    thread_cursor: i64,
}

/// Parse a continuing child session id from a disposition value
/// (`continuing:session:<id>`, optionally followed by extra tokens such as a
/// backstop `reminder:<rid>`).
pub fn continuing_session(disposition: &str) -> Option<&str> {
    let rest = disposition.strip_prefix("continuing:")?;
    rest.split_whitespace().find_map(|tok| {
        tok.strip_prefix("session:")
            .map(|id| id.trim_matches(|c: char| matches!(c, ',' | ';' | ')' | ']')))
            .filter(|id| !id.is_empty())
    })
}

/// Parse a backstop reminder token from a `continuing:` disposition value:
/// - qualified form: `reminder:<session>/<rid>` → `Some((Some(session), rid))`
/// - legacy bare form: `reminder:<rid>` → `Some((None, rid))`
pub fn continuing_reminder(disposition: &str) -> Option<(Option<&str>, &str)> {
    let rest = disposition.strip_prefix("continuing:")?;
    rest.split_whitespace().find_map(|tok| {
        let raw = tok
            .strip_prefix("reminder:")?
            .trim_matches(|c: char| matches!(c, ',' | ';' | ')' | ']'));
        if raw.is_empty() {
            return None;
        }
        if let Some((sess, rid)) = raw.split_once('/') {
            if sess.is_empty() || rid.is_empty() {
                None
            } else {
                Some((Some(sess), rid))
            }
        } else {
            Some((None, raw))
        }
    })
}

/// A recorded non-`left_to_agent:` disposition event together with the session
/// that recorded it.
#[derive(Clone, Debug)]
struct RecordedDisposition {
    session: Option<String>,
    text: String,
}

/// Whether `disp` names a backstop reminder that matches `(firing_session, reminder_id)`
/// on a checkout held by `checkout_session`.
/// - The disposition must have been recorded by `checkout_session`.
/// - Qualified `reminder:<sess>/<rid>` requires `<sess> == firing_session` and
///   matches the recorder.
/// - Legacy bare `reminder:<rid>` matches only when `firing_session` equals the
///   session that recorded the disposition.
fn continuing_reminder_matches(
    disp: &RecordedDisposition,
    checkout_session: &str,
    firing_session: &str,
    reminder_id: &str,
) -> bool {
    if disp.session.as_deref() != Some(checkout_session) {
        return false;
    }
    let Some((token_session, token_rid)) = continuing_reminder(&disp.text) else {
        return false;
    };
    if token_rid != reminder_id {
        return false;
    }
    match token_session {
        Some(ts) => ts == firing_session && disp.session.as_deref() == Some(firing_session),
        None => disp.session.as_deref() == Some(firing_session),
    }
}

/// The task's latest non-`left_to_agent:` disposition event recorded since the
/// latest `checkout` event (dispositions from earlier checkouts never carry over).
async fn last_disposition_since_checkout_in_store(
    store: &Store,
    id: &TaskId,
) -> R<Option<RecordedDisposition>> {
    for e in store.events(id).await.map_err(db)?.into_iter().rev() {
        if e.field == "checkout" {
            break;
        }
        if e.field == "disposition"
            && !e
                .after
                .as_deref()
                .is_some_and(|a| a.starts_with("left_to_agent:"))
            && let Some(text) = e.after
        {
            return Ok(Some(RecordedDisposition {
                session: e.session,
                text,
            }));
        }
    }
    Ok(None)
}

/// The continuing child session named in the latest disposition recorded by
/// `checkout_session` since the latest `checkout` event.
async fn continuing_child_since_checkout(
    store: &Store,
    id: &TaskId,
    checkout_session: &str,
) -> R<Option<String>> {
    let Some(disp) = last_disposition_since_checkout_in_store(store, id).await? else {
        return Ok(None);
    };
    if disp.session.as_deref() != Some(checkout_session) {
        return Ok(None);
    }
    Ok(continuing_session(&disp.text).map(str::to_owned))
}

/// True when `e` is a system fence checkout event for `checkout_session`
/// (`<session>@<engine>#<epoch> (orphaned)`).
fn is_fence_event_for(e: &TaskEvent, checkout_session: &str) -> bool {
    e.field == "checkout"
        && e.actor == "system"
        && e.session.is_none()
        && e.after.as_deref().is_some_and(|a| {
            a.strip_prefix(checkout_session)
                .is_some_and(|rest| rest.starts_with('@') && rest.ends_with(" (orphaned)"))
        })
}

/// The continuing child session named in the latest disposition recorded by
/// `checkout_session` during its checkout episode (walking past any trailing
/// system fence event for `checkout_session` and any system
/// `continuing:reported:` retirement marker, stopping at any other `checkout`
/// event). Used by checkout transfer, unclaimed-child detection, and
/// leave-Doing flush so a child that keeps running after reporting is still
/// reparented on resume checkout (or flushed on close).
async fn continuing_child_for_episode(
    store: &Store,
    id: &TaskId,
    checkout_session: &str,
) -> R<Option<String>> {
    for e in store.events(id).await.map_err(db)?.into_iter().rev() {
        if e.field == "checkout" {
            if is_fence_event_for(&e, checkout_session) {
                continue;
            }
            break;
        }
        if e.field == "disposition"
            && !e
                .after
                .as_deref()
                .is_some_and(|a| a.starts_with("left_to_agent:"))
        {
            if e.actor == "system"
                && e.session.is_none()
                && e.after
                    .as_deref()
                    .is_some_and(|a| a.starts_with("continuing:reported:"))
            {
                continue;
            }
            if e.session.as_deref() != Some(checkout_session) {
                return Ok(None);
            }
            return Ok(e
                .after
                .as_deref()
                .and_then(continuing_session)
                .map(str::to_owned));
        }
    }
    Ok(None)
}

/// Metadata emitted when [`Ledger::checkout_with_transfer`] moves a task's
/// checkout from `old_session` to `new_session` while its last disposition
/// names a continuing child session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckoutTransfer {
    /// Previous checkout session that held the task.
    pub old_session: String,
    /// New checkout session taking over the task.
    pub new_session: String,
    /// Child session id named in `continuing:session:<child>`.
    pub child: String,
}

/// The rules over the store.
pub struct Ledger {
    /// Rows.
    pub store: Store,
    /// Knobs.
    pub cfg: TasksConfig,
    /// The roster's desks, once registered.
    pub router: Option<Arc<dyn DeskRouter>>,
    /// Thread documents.
    pub thread: Arc<dyn Thread>,
    /// Now.
    pub clock: Clock,
    /// This engine, written into every checkout and (182 D2) every new task's `home`.
    pub engine: String,
    /// 182 D2: `engine` is the mesh id (`SetEngine` arrived); until then a
    /// create leaves `home` unset and [`Self::set_engine`] stamps it.
    pub homed: bool,
    /// 182 D3: this engine holds the hub lease — it works the legacy
    /// (`home` NULL) rows. [`mesh::is_hub`] outside tests.
    pub lease: Arc<dyn Fn() -> bool + Send + Sync>,
    /// 182 M2a: the first sync with the mesh is done — owner writes, checkouts,
    /// dispatch and sweeps wait for it. [`mesh::synced`] outside tests.
    pub synced: Arc<dyn Fn() -> bool + Send + Sync>,
    /// 182: engine id → display name (the mesh's peers), for refusal texts.
    pub names: HashMap<String, String>,
    /// When this ledger was made: creates since then are this process's.
    started_ms: u64,
    /// Takes a lost engine's session here before its `Resume` wake (68 §4.4).
    pub taker: Arc<dyn SessionTaker>,
    /// Whether a checkout's session still works (WAKE-LIVE-CHILD D4).
    pub probe: Arc<dyn LivenessProbe>,
    /// 238 D8: `wake.id` → delivered wake tracking (the no-progress comparison
    /// point, 67 §7.3, scoped per wake/session so one stream closing never
    /// clears a sibling's deliveries). Local: a hub move restarts the count.
    delivered: HashMap<String, DeliveredWake>,
    /// Delivery failures per wake id: `(attempts, not before ms)`.
    retry: HashMap<String, (u32, u64)>,
    /// Agent → Unix ms until which wakes are held because the desk's turn
    /// parked on a provider usage limit (`resume_at`).
    usage_hold_until: HashMap<String, u64>,
    /// Engine → first sweep that saw it unreachable (ms).
    unreachable_since: HashMap<String, u64>,
    /// Agent → the claimed wake id its waiting wakes were last reported held
    /// behind (WAKE-LIVE-CHILD D3): one log line per blocking wake.
    reported_busy: HashMap<String, String>,
    /// 182 S1: wakes already noted in their thread as undeliverable here
    /// (the agent lives on another engine).
    misplaced: HashSet<String>,
    /// Continuing children released when their claiming `Doing` task left
    /// `Doing` without a new checkout, paired with the task's owner before the
    /// transition so `Tasks` can flush any durably parked result once to the
    /// owner desk.
    released_continuing_children: Vec<(String, Owner)>,
    /// 214 D3: every committed change goes here as a [`TaskChanged`]; the
    /// plugin publishes it on the bus. `None` = nobody listens.
    pub changed: Option<tokio::sync::mpsc::UnboundedSender<TaskChanged>>,
    /// Every committed item change goes here as an [`ItemChanged`]; the plugin
    /// publishes it on the bus as `items.changed`. `None` = nobody listens.
    pub item_changed: Option<tokio::sync::mpsc::UnboundedSender<ItemChanged>>,
    /// Master kill switch (`pause_all`): while paused, every wake is held
    /// unclaimed in SQLite without back-off and dispatched once on resume.
    pub pause_all: Option<runtime::PauseAllGate>,
    /// Per-task model-call cost rollup provider (`None` = skip cost rollup).
    pub cost: Option<Arc<dyn crate::cost::CostProvider>>,
    /// Per-owner done-peer token cache (N1) and error-log rate limiter (N5).
    pub(crate) cost_cache: std::sync::Mutex<crate::cost::CostCache>,
    /// 243 D11: mechanical stage actions queued for execution by the action runner.
    pub(crate) pending_actions: std::sync::Mutex<Vec<crate::graph::runner::PendingAction>>,
    /// 243 D11: stage trees queued for automatic cleanup after `end` or `cancelled`.
    pub(crate) pending_cleanups: std::sync::Mutex<Vec<StageTree>>,
}

type R<T> = Result<T, String>;

fn db(e: anyhow::Error) -> String {
    format!("tasks store: {e:#}")
}

/// The built-in default agent (`roster::types::AgentName::DEFAULT`; tasks must
/// not depend on roster): its desk and every descendant are uncapped (99 D1).
const UNCAPPED_AGENT: &str = "theuth";

/// A window in seconds as `{n} h` | `{n} min` | `{n} s` for error and inbox text (99 D5).
pub fn window_text(secs: u64) -> String {
    if secs.is_multiple_of(3600) {
        format!("{} h", secs / 3600)
    } else if secs.is_multiple_of(60) {
        format!("{} min", secs / 60)
    } else {
        format!("{secs} s")
    }
}

/// `user` or `user@<client>` (130 E4: the client the user acted from).
fn is_user(actor: &str) -> bool {
    actor == "user" || actor.starts_with("user@")
}

/// The callers the cross-task write cap never applies to (99 D1): the user,
/// `system` and theuth's own desk. [`Ledger::charge`] and
/// [`Ledger::write_budget`] both key on this.
fn uncapped_actor(actor: &str) -> bool {
    is_user(actor) || actor == "system" || actor.strip_prefix("agent:") == Some(UNCAPPED_AGENT)
}

/// 182 M2a: an owner's write before the engine's first sync with the mesh.
pub const NOT_SYNCED: &str = "this machine is still catching up with the others (first sync after a restart); try again in a minute";

/// 182 M2c: a checkout no longer holds — orphaned, or its engine is not the
/// task's home (moved away; robust to a stale `checkout` arriving late).
fn fenced(t: &Task, c: &Checkout) -> bool {
    c.orphaned || t.home.as_deref().is_some_and(|h| h != c.engine)
}

/// 182 D10: how [`Ledger::move_home`] moves (see [`crate::MoveHome`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct MoveHow<'a> {
    /// The calling session: an agent's move spends the cross-task write cap.
    pub session: Option<&'a str>,
    /// Only check; change nothing.
    pub check_only: bool,
    /// The checkout's session moved to the new home first and keeps the checkout.
    pub session_moved: bool,
}

/// Maximum character length of the optional `why` reason in a priority thread line.
const PRIORITY_WHY_MAX_CHARS: usize = 200;

/// Sanitize a priority `why` reason: replace newlines and control characters with spaces,
/// collapse runs of whitespace, trim, and cap at [`PRIORITY_WHY_MAX_CHARS`] Unicode scalar values.
fn sanitize_priority_why(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut prev_space = false;
    let mut chars = 0usize;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !out.is_empty() && !prev_space {
                prev_space = true;
            }
            continue;
        }
        if prev_space {
            if chars + 2 > PRIORITY_WHY_MAX_CHARS {
                break;
            }
            out.push(' ');
            chars += 1;
            prev_space = false;
        }
        if chars >= PRIORITY_WHY_MAX_CHARS {
            break;
        }
        out.push(ch);
        chars += 1;
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Thread line written on every accepted priority change (create or update).
fn priority_note(actor: &str, from: Priority, to: Priority, why: Option<&str>) -> String {
    match why.and_then(sanitize_priority_why) {
        Some(w) => format!(
            "{actor} set priority {} → {}: {w}",
            from.as_str(),
            to.as_str()
        ),
        None => format!("{actor} set priority {} → {}", from.as_str(), to.as_str()),
    }
}

/// 132 D5: the same actor's second escalation to the user on a task already waiting on one.
pub fn already_waiting(decision: &str) -> String {
    format!(
        "{decision} is already waiting on the user for this task — add what you learned with `task_note` \
         and go on with work the answer does not gate; a new escalation needs a new option, a fact that \
         changes the decision, or a deadline"
    )
}

/// `actor` may act as `who`: the user (and the harness) may act as anyone.
fn acts_for(actor: &str, who: &Owner) -> bool {
    is_user(actor) || actor == "system" || actor == who.to_string()
}

fn short(id: &TaskId) -> &str {
    id.0.get(..8).unwrap_or(&id.0)
}

fn agent_name(o: &Owner) -> Option<&str> {
    match o {
        Owner::Agent(a) => Some(a),
        _ => None,
    }
}

/// Extract roster agent names explicitly mentioned with `@name` in `text`.
///
/// Only `@name` wakes an agent: `@` must not be preceded by an alphanumeric
/// character (so `user@frontend.example` and `é@frontend` do not match), and
/// the name is the maximal immediately following run of `[A-Za-z0-9_-]`,
/// matched ASCII case-insensitively against `agents`. All slicing stays on
/// UTF-8 char boundaries.
fn mentioned_agents(text: &str, agents: &[String]) -> Vec<String> {
    if agents.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut prev: Option<char> = None;
    for (idx, ch) in text.char_indices() {
        if ch == '@' && !prev.is_some_and(char::is_alphanumeric) {
            let after = &text[idx + ch.len_utf8()..];
            let end = after
                .char_indices()
                .find(|&(_, c)| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                .map_or(after.len(), |(i, _)| i);
            let candidate = &after[..end];
            if !candidate.is_empty()
                && let Some(agent) = agents.iter().find(|a| a.eq_ignore_ascii_case(candidate))
                && seen.insert(agent.as_str())
            {
                out.push(agent.clone());
            }
        }
        prev = Some(ch);
    }
    out
}

fn stamp(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

/// UTC timestamp with seconds precision for per-attempt wake failure history notes.
fn stamp_utc_secs(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|t| t.format("%Y-%m-%d %H:%M:%SZ").to_string())
        .unwrap_or_else(|| format!("{ms}ms"))
}

/// Parse a `YYYY-MM-DD HH:MM` local stamp in a legacy thread entry header into
/// the end of that minute (ms since epoch) so minute-granular entries are never
/// falsely dropped when `since_ms` falls within the same minute.
fn parse_entry_minute_end_ms(line: &str) -> Option<u64> {
    use chrono::TimeZone as _;
    let raw = if let Some(rest) = line.strip_prefix("- ") {
        rest.get(..16)?
    } else if line.starts_with("**") {
        let open = line.find(" (")?;
        line.get(open + 2..open + 18)?
    } else {
        return None;
    };
    let naive = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M").ok()?;
    let dt = chrono::Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| chrono::Local.from_local_datetime(&naive).latest())?;
    let start_ms = u64::try_from(dt.timestamp_millis()).ok()?;
    Some(start_ms.saturating_add(59_999))
}

/// Fallback `since_ms` filter over markdown blocks when a task has no local
/// `task_thread_entries` rows (legacy or remotely replicated threads).
fn filter_markdown_thread_since(md: &str, since_ms: u64) -> String {
    let mut kept: Vec<String> = Vec::new();
    let mut cur: Vec<&str> = Vec::new();
    let mut cur_keep = false;
    for line in md.lines() {
        if let Some(end_ms) = parse_entry_minute_end_ms(line) {
            if !cur.is_empty() && cur_keep {
                kept.push(cur.join("\n").trim_end().to_owned());
            }
            cur.clear();
            cur_keep = end_ms >= since_ms;
            cur.push(line);
        } else if !cur.is_empty() {
            cur.push(line);
        }
    }
    if !cur.is_empty() && cur_keep {
        kept.push(cur.join("\n").trim_end().to_owned());
    }
    kept.join("\n\n")
}

fn checkout_text(c: &Checkout) -> String {
    format!(
        "{}@{}#{}{}",
        c.session,
        c.engine,
        c.epoch,
        if c.orphaned { " (orphaned)" } else { "" }
    )
}

impl Ledger {
    /// A ledger over `store`.
    pub fn new(
        store: Store,
        cfg: TasksConfig,
        thread: Arc<dyn Thread>,
        clock: Clock,
        engine: String,
    ) -> Self {
        let started_ms = clock();
        Self {
            store,
            cfg,
            router: None,
            thread,
            clock,
            engine,
            homed: true,
            lease: Arc::new(mesh::is_hub),
            synced: Arc::new(mesh::synced),
            names: HashMap::new(),
            started_ms,
            taker: Arc::new(MeshTaker),
            probe: Arc::new(crate::AgentProbe),
            delivered: HashMap::new(),
            retry: HashMap::new(),
            usage_hold_until: HashMap::new(),
            unreachable_since: HashMap::new(),
            reported_busy: HashMap::new(),
            misplaced: HashSet::new(),
            released_continuing_children: Vec::new(),
            changed: None,
            item_changed: None,
            pause_all: None,
            cost: None,
            cost_cache: std::sync::Mutex::new(crate::cost::CostCache::default()),
            pending_actions: std::sync::Mutex::new(Vec::new()),
            pending_cleanups: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Drain `(child_session_id, previous_owner)` entries recorded when a
    /// claiming `Doing` task left `Doing` without a new checkout.
    pub fn take_released_continuing_children(&mut self) -> Vec<(String, Owner)> {
        std::mem::take(&mut self.released_continuing_children)
    }

    /// Record any continuing child claimed by `before` when a `Doing` task
    /// leaves `Doing` without a new checkout, so `Tasks` can flush any durably
    /// parked result once to the owner desk.
    async fn note_left_doing(&mut self, before: &Task) {
        if before.state != TaskState::Doing {
            return;
        }
        let Some(c) = before.checkout.as_ref() else {
            return;
        };
        if let Ok(Some(child)) =
            continuing_child_for_episode(&self.store, &before.id, &c.session).await
            && !self
                .released_continuing_children
                .iter()
                .any(|(existing, _)| existing == &child)
        {
            self.released_continuing_children
                .push((child, before.owner.clone()));
        }
    }

    /// 182 D3: this engine works `t` — it is homed here, or it is a legacy
    /// row and this engine holds the lease.
    pub fn works(&self, t: &Task) -> bool {
        match &t.home {
            Some(h) => *h == self.engine,
            None => (self.lease)(),
        }
    }

    /// An engine's display name; its short id when the mesh never named it.
    pub fn engine_name(&self, id: &str) -> String {
        if id == self.engine {
            return mesh::self_name();
        }
        self.names
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.get(..8).unwrap_or(id).to_owned())
    }

    /// 182 S3: an engine this one knows — itself or a paired peer.
    fn known(&self, id: &str) -> bool {
        id == self.engine || self.names.contains_key(id)
    }

    /// 182 D3: the checkout refusal of a task this engine does not work.
    fn lives_elsewhere(&self, t: &Task) -> String {
        match &t.home {
            Some(h) => format!(
                "task {} lives on {} — move it here first",
                short(&t.id),
                self.engine_name(h)
            ),
            None => format!(
                "task {} has no home yet; the hub lease holder works it — move it here first",
                short(&t.id)
            ),
        }
    }

    /// 182 D10: the owner's own writes (its desk's task tools) on a task this
    /// engine does not work — it moved to another machine. Every other actor
    /// (the user, a manager, the system) may still write it from here.
    /// M2a: before the first sync, an owner's write is refused outright — the
    /// task may have moved while this engine was away.
    fn check_home(&self, actor: &str, t: &Task) -> R<()> {
        if agent_name(&t.owner).is_none_or(|a| actor != format!("agent:{a}")) {
            return Ok(());
        }
        if !(self.synced)() {
            return Err(NOT_SYNCED.to_owned());
        }
        if self.works(t) {
            return Ok(());
        }
        Err(self.moved_away(t))
    }

    /// 182 D10: why work on `t` stops here — it lives on another engine.
    fn moved_away(&self, t: &Task) -> String {
        match &t.home {
            Some(h) => format!(
                "task {} moved to {}; stop, it is worked there",
                short(&t.id),
                self.engine_name(h)
            ),
            None => self.lives_elsewhere(t),
        }
    }

    /// 182 D2/D7: the mesh named this engine. Tasks this process created
    /// before are homed here now; once per engine (a marker row), legacy
    /// rows are homed too — `doing` on its checkout's engine, a task with a
    /// local `created` event here; every other row stays legacy (NULL).
    pub async fn set_engine(&mut self, id: String) -> R<()> {
        // A checkout this process took before the mesh named us carries the placeholder.
        let before = std::mem::replace(&mut self.engine, id);
        self.homed = true;
        let first = !self.store.backfilled(&self.engine).await.map_err(db)?;
        let here = self
            .store
            .created_here(if first { 0 } else { self.started_ms }, &self.engine)
            .await
            .map_err(db)?;
        let (mut doing, mut created, mut legacy) = (0u32, 0u32, 0u32);
        for mut t in self.store.list(&TaskFilter::default()).await.map_err(db)? {
            if t.home.is_some() {
                continue;
            }
            t.home = match &t.checkout {
                // 182 S3: never a home this engine does not know (a hostname
                // checkout of an older build, an engine unpaired since).
                Some(c) if first && t.state == TaskState::Doing && self.known(&c.engine) => {
                    doing += 1;
                    Some(c.engine.clone())
                }
                _ if here.contains(&t.id.0) => {
                    created += 1;
                    Some(self.engine.clone())
                }
                _ => {
                    legacy += 1;
                    continue;
                }
            };
            if t.home.as_deref() == Some(self.engine.as_str())
                && let Some(c) = t.checkout.as_mut().filter(|c| c.engine == before)
            {
                c.engine = self.engine.clone();
            }
            self.store.put(&t).await.map_err(db)?;
        }
        if first {
            self.store
                .mark_backfilled(&self.engine, self.now())
                .await
                .map_err(db)?;
            tracing::info!(
                doing,
                created,
                legacy,
                "182: home backfill: doing homed on their checkout's engine, created here homed here, the rest stay legacy"
            );
        } else if created > 0 {
            tracing::info!(
                created,
                "182: tasks created before the mesh named this engine homed here"
            );
        }
        Ok(())
    }

    pub(crate) fn now(&self) -> u64 {
        (self.clock)()
    }

    /// The agent behind `session`, per the roster.
    pub fn agent_for(&self, session: &str) -> Option<String> {
        self.router.as_ref().and_then(|r| r.agent_for(session))
    }

    /// `agent`'s manager as an owner: the roster's answer, else the user.
    pub fn manager_of(&self, agent: &str) -> Owner {
        self.router
            .as_ref()
            .and_then(|r| r.manager_of(agent))
            .map_or(Owner::User, Owner::Agent)
    }

    /// 179 D3 + `pause_all`: the engine is globally paused, or the roster says `agent` is paused.
    fn paused(&self, agent: &str) -> bool {
        self.pause_all
            .as_ref()
            .is_some_and(runtime::PauseAllGate::is_paused)
            || self.router.as_ref().is_some_and(|r| r.is_paused(agent))
    }

    // ---- events, thread, wakes -------------------------------------------

    async fn event(
        &self,
        t: &Task,
        actor: &str,
        session: Option<&str>,
        field: &str,
        before: Option<String>,
        after: Option<String>,
    ) {
        let e = TaskEvent {
            at_ms: self.now(),
            actor: actor.to_owned(),
            session: session.map(str::to_owned),
            field: field.to_owned(),
            before,
            after,
        };
        let line = match (&e.before, &e.after) {
            (Some(b), Some(a)) => format!("- {} **{actor}** {field}: {b} → {a}", stamp(e.at_ms)),
            (None, Some(a)) => format!("- {} **{actor}** {field}: {a}", stamp(e.at_ms)),
            (Some(b), None) => format!("- {} **{actor}** {field}: {b} → ∅", stamp(e.at_ms)),
            (None, None) => format!("- {} **{actor}** {field}", stamp(e.at_ms)),
        };
        self.record(t, &e, &line).await;
        let kind = match field {
            "created" => TaskChangeKind::Created,
            "state" => TaskChangeKind::Moved,
            _ => TaskChangeKind::Updated,
        };
        self.changed(t, kind);
    }

    /// 214 D3: tell the listener `t` changed (`kind`).
    fn changed(&self, t: &Task, kind: TaskChangeKind) {
        if let Some(tx) = &self.changed {
            let _ = tx.send(TaskChanged {
                id: t.id.clone(),
                project: t.project.clone(),
                kind,
            });
        }
        if let Some(item_id) = &t.item {
            self.emit_item_changed(item_id, t.project.as_deref(), ItemChangeKind::Updated);
        }
    }

    /// An event row plus its thread line.
    async fn record(&self, t: &Task, e: &TaskEvent, line: &str) {
        if let Err(err) = self.store.add_event(&t.id, e).await {
            tracing::error!(task = %t.id, "event not recorded: {err:#}");
        }
        if let Err(err) = self
            .store
            .add_thread_entry(&t.id, e.at_ms, &e.actor, "event", line, line)
            .await
        {
            tracing::error!(task = %t.id, "thread entry not recorded: {err:#}");
        }
        if let Some(doc) = &t.thread {
            self.thread.append(doc, line).await;
        }
    }

    async fn say(&self, t: &Task, actor: &str, text: &str) {
        self.say_at_kind(t, actor, "say", self.now(), text, text)
            .await;
    }

    async fn say_at_kind(
        &self,
        t: &Task,
        actor: &str,
        kind: &str,
        at_ms: u64,
        raw_text: &str,
        body: &str,
    ) {
        let rendered = format!("**{actor}** ({}): {body}", stamp(at_ms));
        if let Err(err) = self
            .store
            .add_thread_entry(&t.id, at_ms, actor, kind, raw_text, &rendered)
            .await
        {
            tracing::error!(task = %t.id, "thread entry not recorded: {err:#}");
        }
        if let Some(doc) = &t.thread {
            self.thread.append(doc, &rendered).await;
        }
    }

    /// Raise a wake for `who` about `t` (nothing for the user or the harness)
    /// and record it: a `wake` event and a `woke <agent> (<reason>)` thread
    /// line — 179 D3: `queued for <agent> (paused) (<reason>)` while the
    /// agent is paused (the wake waits for the un-pause).
    /// A reason with no purpose in the task's state (STALE-WAKE-DESKS:
    /// a `comment` on a done task) raises nothing.
    pub async fn wake(&self, t: &Task, who: &Owner, reason: WakeReason, actor: &str) {
        let Some(agent) = agent_name(who) else { return };
        if Self::is_retry_capped(t)
            && !matches!(
                reason,
                WakeReason::Comment | WakeReason::Mention | WakeReason::Answer
            )
        {
            tracing::debug!(
                agent,
                task = %t.id,
                reason = reason.as_str(),
                "wake not raised: task parked on retry cap"
            );
            return;
        }
        if !reason.applies_to(t.state) {
            tracing::debug!(agent, task = %t.id, reason = reason.as_str(), state = t.state.as_str(), "wake not raised: stale");
            return;
        }
        if let Err(e) = self
            .store
            .raise(agent, Some(&t.id), reason, self.now())
            .await
        {
            tracing::error!(agent, "wake not raised: {e:#}");
            return;
        }
        let e = TaskEvent {
            at_ms: self.now(),
            actor: actor.to_owned(),
            session: None,
            field: "wake".to_owned(),
            before: None,
            after: Some(agent.to_owned()),
        };
        let line = if self.paused(agent) {
            format!(
                "- {} **{actor}** queued for {agent} (paused) ({})",
                stamp(e.at_ms),
                reason.as_str()
            )
        } else {
            format!(
                "- {} **{actor}** woke {agent} ({})",
                stamp(e.at_ms),
                reason.as_str()
            )
        };
        self.record(t, &e, &line).await;
    }

    /// Invalidate cached done-peer cost totals for `owner`.
    pub(crate) fn invalidate_cost_owner(&self, owner: &Owner) {
        self.cost_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .invalidate_owner(owner);
    }

    /// Clear all cached done-peer cost totals (e.g. when the cost provider changes).
    pub(crate) fn clear_cost_cache(&self) {
        self.cost_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear_peers();
    }

    /// Fill `cost` and `cost_flag` on `tasks` using batched store/provider queries.
    pub(crate) async fn enrich_costs(&self, tasks: &mut [Task]) {
        let Some(provider) = &self.cost else {
            return;
        };
        let now_ms = self.now();
        if let Err(e) = crate::cost::enrich_tasks_cached(
            &self.store,
            provider.as_ref(),
            &self.cost_cache,
            now_ms,
            tasks,
        )
        .await
        {
            let mut seen = HashSet::new();
            let mut cache = self.cost_cache.lock().unwrap_or_else(|p| p.into_inner());
            for t in tasks.iter() {
                if seen.insert(t.owner.clone()) && cache.should_log_error(&t.owner, now_ms) {
                    tracing::warn!(owner = %t.owner, "tasks: cost rollup failed: {e:#}");
                }
            }
        }
    }

    /// Fill `blocks` (the inverse of `blockers`, computed) and cost rollup fields.
    async fn with_blocks(&self, mut t: Task) -> R<Task> {
        t.blocks = self.blocks_of(&t.id).await?;
        self.enrich_costs(std::slice::from_mut(&mut t)).await;
        Ok(t)
    }

    /// Tasks whose blockers name `id`.
    pub async fn blocks_of(&self, id: &TaskId) -> R<Vec<TaskId>> {
        let resolved = self
            .store
            .resolve_task_id(&id.0)
            .await
            .map_err(db)?
            .unwrap_or_else(|_| id.clone());
        Ok(self
            .store
            .blocked_on(&resolved.0)
            .await
            .map_err(db)?
            .into_iter()
            .map(|t| t.id)
            .collect())
    }

    async fn load(&self, id: &TaskId) -> R<Task> {
        let resolved = self.store.resolve_task_id(&id.0).await.map_err(db)??;
        self.store
            .get(&resolved)
            .await
            .map_err(db)?
            .ok_or_else(|| "no such task".to_owned())
    }

    /// Write the row; wakes whose reason has no purpose in the saved state go
    /// with it (STALE-WAKE-DESKS: every state transition routes through here,
    /// so a `review` wake dies with `review → done`, whoever moved it).
    async fn save(&self, t: &Task) -> R<()> {
        self.save_inner(t, false).await
    }

    /// Like [`Self::save`], marking an explicit reopen out of a terminal state
    /// (`done` / `cancelled`) so replicated merges allow the non-terminal state
    /// to supersede the terminal write it observed.
    async fn save_reopen(&self, t: &Task) -> R<()> {
        self.save_inner(t, true).await
    }

    async fn save_inner(&self, t: &Task, reopen: bool) -> R<()> {
        if reopen {
            self.store.put_reopen(t).await.map_err(db)?;
        } else {
            self.store.put(t).await.map_err(db)?;
        }
        if t.state == TaskState::Done || reopen {
            self.invalidate_cost_owner(&t.owner);
        }
        match self.store.drop_stale_wakes(&t.id, t.state).await {
            Ok(0) => {}
            Ok(n) => {
                tracing::info!(task = %t.id, state = t.state.as_str(), n, "stale wakes dropped")
            }
            Err(e) => tracing::error!(task = %t.id, "stale wakes not dropped: {e:#}"),
        }
        Ok(())
    }

    /// The cross-task write cap (67 §7.3, 99 WRITE-CAP-LINE): a hired agent's
    /// session (or an unresolved / non-owner session) changing a task outside
    /// its reporting line spends one of `cross_task_write_cap` distinct tasks
    /// within the window. theuth's desk, the user's own sessions and `system`
    /// are uncapped (D1).
    async fn charge(&self, actor: &str, session: Option<&str>, t: &Task) -> R<()> {
        let Some(session) = session else {
            return Ok(());
        };
        if uncapped_actor(actor) {
            return Ok(());
        }
        let agent = self.capped_agent(session);
        let mine = t.checkout.as_ref().is_some_and(|c| c.session == session)
            || agent.as_deref().is_some_and(|a| self.in_line(a, &t.owner));
        if mine {
            return Ok(());
        }
        let cap = self.cfg.cross_task_write_cap;
        let window_secs = self.cfg.cross_task_write_window_secs;
        let budget_session = self.budget_key(session);
        let c = self
            .store
            .budget_write(&budget_session, &t.id, cap, self.now(), window_secs * 1000)
            .await
            .map_err(db)?;
        if c.allowed {
            return Ok(());
        }
        let when = if window_secs == 0 {
            "for this session's lifetime".to_owned()
        } else {
            format!("in the last {}", window_text(window_secs))
        };
        let scope = match agent {
            Some(a) => format!("outside {a}'s reporting line"),
            None => format!("as non-owner caller `{actor}`"),
        };
        Err(format!(
            "tasks.cross_task_write_cap: this session has written to {} tasks {scope} {when}; \
             the cap is {cap}. Wait for older writes to age out, delegate with task_create, \
             or ask the owner's manager to make the change.",
            c.used
        ))
    }

    /// The hired agent behind `session` when the cap applies to it; `None`
    /// for the user's own sessions and theuth's line (D1).
    fn capped_agent(&self, session: &str) -> Option<String> {
        self.agent_for(session).filter(|a| a != UNCAPPED_AGENT)
    }

    /// Whether `(actor, session)` is the root `theuth` desk itself (not a subagent,
    /// forked stream, or another agent's desk). Matches `DeskRouter::is_root_theuth_desk`
    /// when a session is present; fails closed for non-`theuth` actors or non-root sessions.
    pub(crate) fn is_root_theuth_desk(&self, actor: &str, session: Option<&str>) -> bool {
        if actor.strip_prefix("agent:") != Some(UNCAPPED_AGENT) {
            return false;
        }
        match (self.router.as_ref(), session) {
            (Some(r), Some(s)) => r.is_root_theuth_desk(s),
            (None, None) => true,
            (Some(r), None) => r.desk_for(UNCAPPED_AGENT).is_none(),
            (None, Some(_)) => false,
        }
    }

    /// `owner` is `agent` or reports to it, transitively (D2). Bounded:
    /// `reports_to` can loop.
    fn in_line(&self, agent: &str, owner: &Owner) -> bool {
        let Some(mut o) = agent_name(owner).map(str::to_owned) else {
            return false;
        };
        let mut seen = HashSet::new();
        for _ in 0..32 {
            if o == agent {
                return true;
            }
            if !seen.insert(o.clone()) {
                return false;
            }
            match self.manager_of(&o) {
                Owner::Agent(m) => o = m,
                _ => return false,
            }
        }
        false
    }

    /// Whether any other agent in the roster reports to `agent`.
    fn has_reports(&self, agent: &str) -> bool {
        self.router.as_ref().is_some_and(|r| {
            r.agents()
                .into_iter()
                .any(|a| a != agent && r.manager_of(&a).as_deref() == Some(agent))
        })
    }

    /// Whether `actor` is the owner (user) or a manager above `agent`
    /// (root `theuth` or any ancestor via `manager_of`).
    fn is_superior_of(&self, actor: &str, agent: &str) -> bool {
        if is_user(actor) {
            return true;
        }
        let Some(other) = actor.strip_prefix("agent:") else {
            return false;
        };
        if other == agent {
            return false;
        }
        other == UNCAPPED_AGENT || self.in_line(other, &Owner::Agent(agent.to_owned()))
    }

    /// Latest priority set on `t` by a superior of `agent` (the owner, root `theuth`,
    /// or an ancestor manager). Legacy rows with no `priority` event and a non-default
    /// priority were set by the owner before desks could set priority, so they count as
    /// owner-set.
    fn superior_priority_cap<'a>(
        &self,
        t: &Task,
        events: &'a [TaskEvent],
        agent: &str,
    ) -> Option<(&'a str, Priority)> {
        let mut saw_priority_event = false;
        for e in events.iter().rev().filter(|e| e.field == "priority") {
            saw_priority_event = true;
            if !self.is_superior_of(&e.actor, agent) {
                continue;
            }
            if let Some(p) = e.after.as_deref().and_then(Priority::parse) {
                return Some((e.actor.as_str(), p));
            }
        }
        if !saw_priority_event && t.priority != Priority::default() {
            return Some(("user", t.priority));
        }
        None
    }

    /// Whether `actor` may set priority when creating (or drafting) a task owned by `owner`.
    ///
    /// - User and root `theuth` desk: any row.
    /// - Manager desk (agent with reports): rows owned by itself or any agent on its reporting line.
    /// - Engineer desk (agent with no reports): its own rows only (top-level rows are uncapped;
    ///   child rows also check [`Self::check_create_child_priority`]).
    pub fn check_create_priority(&self, actor: &str, owner: &Owner) -> R<()> {
        if is_user(actor) {
            return Ok(());
        }
        let Some(agent) = actor.strip_prefix("agent:") else {
            return Err("only the user or a desk may set priority".into());
        };
        if agent == UNCAPPED_AGENT {
            return Ok(());
        }
        if self.has_reports(agent) {
            if self.in_line(agent, owner) {
                return Ok(());
            }
            return Err(format!(
                "cannot set priority on task owned by {owner}: outside {agent}'s reporting line"
            ));
        }
        if matches!(owner, Owner::Agent(o) if o == agent) {
            return Ok(());
        }
        Err(format!(
            "cannot set priority on task owned by {owner}: an engineer desk may only set priority on its own rows"
        ))
    }

    /// An engineer creating a child row inherits its parent's latest superior-set priority cap.
    async fn check_create_child_priority(
        &self,
        actor: &str,
        parent: &Task,
        desired: Priority,
    ) -> R<()> {
        let Some(agent) = actor.strip_prefix("agent:") else {
            return Ok(());
        };
        if agent == UNCAPPED_AGENT || self.has_reports(agent) {
            return Ok(());
        }
        let events = self.store.events(&parent.id).await.map_err(db)?;
        if let Some((cap_actor, cap)) = self.superior_priority_cap(parent, &events, agent)
            && desired.weight() > cap.weight()
        {
            return Err(format!(
                "cannot set priority to {} above parent's {} (set by {cap_actor}); ask your manager or the owner",
                desired.as_str(),
                cap.as_str(),
            ));
        }
        Ok(())
    }

    /// Whether `actor` may set priority to `desired` on existing task `t`.
    ///
    /// - User: always allowed.
    /// - Any desk: refused if the latest `priority` event on `t` was by the user, or if `t` is a
    ///   legacy row with no `priority` event and a non-default priority.
    /// - Root `theuth` desk: any row.
    /// - Manager desk (agent with reports): rows owned by itself or any agent on its reporting
    ///   line, and never above the latest priority set on `t` by root or an ancestor manager.
    /// - Engineer desk (agent with no reports): its own rows only, and never above the latest
    ///   priority set by the owner (user) or a manager above it (no cap if neither has set one).
    async fn check_update_priority(&self, t: &Task, actor: &str, desired: Priority) -> R<()> {
        if is_user(actor) {
            return Ok(());
        }
        let Some(agent) = actor.strip_prefix("agent:") else {
            return Err("only the user or a desk may set priority".into());
        };
        let events = self.store.events(&t.id).await.map_err(db)?;
        let latest = events.iter().rev().find(|e| e.field == "priority");
        let owner_set = match latest {
            Some(e) if is_user(&e.actor) => Some(e.after.as_deref().unwrap_or(t.priority.as_str())),
            None if t.priority != Priority::default() => Some(t.priority.as_str()),
            _ => None,
        };
        if let Some(level) = owner_set {
            return Err(format!(
                "priority on this row was set by the owner ({level}); a desk can't change it — ask the owner"
            ));
        }
        if agent == UNCAPPED_AGENT {
            return Ok(());
        }
        if self.has_reports(agent) {
            if !self.in_line(agent, &t.owner) {
                return Err(format!(
                    "cannot set priority on task owned by {}: outside {agent}'s reporting line",
                    t.owner
                ));
            }
        } else if !matches!(&t.owner, Owner::Agent(o) if o == agent) {
            return Err(format!(
                "cannot set priority on task owned by {}: an engineer desk may only set priority on its own rows",
                t.owner
            ));
        }
        if let Some((cap_actor, cap)) = self.superior_priority_cap(t, &events, agent)
            && desired.weight() > cap.weight()
        {
            return Err(format!(
                "cannot raise priority to {} above {} (set by {cap_actor}); ask your manager or the owner",
                desired.as_str(),
                cap.as_str(),
            ));
        }
        Ok(())
    }

    /// 238 D8: canonical session key for cross-task `write_budget` — maps a
    /// desk stream back to its desk session so all streams share the desk cap.
    fn budget_key<'a>(&self, session: &'a str) -> std::borrow::Cow<'a, str> {
        match self
            .router
            .as_ref()
            .and_then(|r| r.desk_of_session(session))
        {
            Some(desk) => std::borrow::Cow::Owned(desk),
            None => std::borrow::Cow::Borrowed(session),
        }
    }

    /// 238 D8: pop the tracked delivery for `(agent, task)`, preferring an
    /// exact `session` match when available.
    fn take_delivered(
        &mut self,
        agent: &str,
        task: &TaskId,
        session: Option<&str>,
    ) -> Option<DeliveredWake> {
        let key = session
            .and_then(|s| {
                self.delivered
                    .iter()
                    .find(|(_, d)| {
                        d.agent == agent && d.task == *task && d.session.as_deref() == Some(s)
                    })
                    .map(|(k, _)| k.clone())
            })
            .or_else(|| {
                self.delivered
                    .iter()
                    .find(|(_, d)| d.agent == agent && d.task == *task)
                    .map(|(k, _)| k.clone())
            });
        key.and_then(|k| self.delivered.remove(&k))
    }

    /// Where `actor` in `session` stands against the cap (D6); `None` =
    /// uncapped. Agrees with [`Self::charge`]: a non-agent caller
    /// (`unknown:`, `schedule:`, `deck:`) is capped, so it sees its budget.
    pub async fn write_budget(&self, actor: &str, session: &str) -> R<Option<crate::WriteBudget>> {
        if uncapped_actor(actor) {
            return Ok(None);
        }
        let window_secs = self.cfg.cross_task_write_window_secs;
        let budget_session = self.budget_key(session);
        let used = self
            .store
            .budget_used(&budget_session, self.now(), window_secs * 1000)
            .await
            .map_err(db)?;
        Ok(Some(crate::WriteBudget {
            used,
            cap: self.cfg.cross_task_write_cap,
            window_secs,
        }))
    }

    /// 67 §7.5: a session that once held the checkout but no longer does was
    /// superseded — its cue to stop.
    async fn check_epoch(&self, session: Option<&str>, t: &Task) -> R<()> {
        let (Some(session), Some(c)) = (session, &t.checkout) else {
            return Ok(());
        };
        if c.session == session {
            // 182 M2c: the task moved — the checkout's own session is superseded
            // too (unless it moved along: then its engine is the home).
            if let Some(h) = t.home.as_ref().filter(|h| **h != c.engine) {
                return Err(format!(
                    "superseded: task {} moved to {}; stop, it is worked there",
                    short(&t.id),
                    self.engine_name(h)
                ));
            }
            return Ok(());
        }
        let held = self.store.events(&t.id).await.map_err(db)?.iter().any(|e| {
            e.field == "checkout" && e.after.as_deref().is_some_and(|a| a.starts_with(session))
        });
        if held {
            return Err(format!(
                "superseded: task {} is now checked out by {} on {} (epoch {}); stop, your work is stale",
                short(&t.id),
                c.session,
                c.engine,
                c.epoch
            ));
        }
        Ok(())
    }

    // ---- records -----------------------------------------------------------

    /// One task with `blocks`.
    pub async fn get(&self, id: &TaskId) -> R<Task> {
        let t = self.load(id).await?;
        self.with_blocks(t).await
    }

    /// Direct children of `id` (its `parent` names it), any state, oldest first.
    pub async fn children(&self, id: &TaskId) -> R<Vec<Task>> {
        let resolved = self
            .store
            .resolve_task_id(&id.0)
            .await
            .map_err(db)?
            .unwrap_or_else(|_| id.clone());
        let mut v = self.store.children(&resolved).await.map_err(db)?;
        self.enrich_costs(&mut v).await;
        Ok(v)
    }

    /// Tasks by filter, project then oldest first; `here` keeps the ones this engine works.
    pub async fn list(&self, f: &TaskFilter) -> R<Vec<Task>> {
        let mut filter = f.clone();
        if let Some(raw_item) = filter.item.as_deref()
            && let Ok(Ok(resolved_item)) = self.store.resolve_item_id(raw_item).await
        {
            filter.item = Some(resolved_item.0);
        }
        let mut v = self.store.list(&filter).await.map_err(db)?;
        if filter.here {
            v.retain(|t| self.works(t));
        }
        self.enrich_costs(&mut v).await;
        Ok(v)
    }

    /// Events, ordered by `hlc` ascending (then `id`).
    pub async fn events(&self, id: &TaskId) -> R<Vec<TaskEvent>> {
        let resolved = self
            .store
            .resolve_task_id(&id.0)
            .await
            .map_err(db)?
            .unwrap_or_else(|_| id.clone());
        self.store.events(&resolved).await.map_err(db)
    }

    /// Read a task's thread markdown, optionally limiting to entries at or after `since_ms`.
    pub async fn read_thread(&self, id: &TaskId, since_ms: Option<u64>) -> R<Option<String>> {
        let t = self.load(id).await?;
        let Some(since) = since_ms else {
            if let Some(doc) = &t.thread
                && let Some(md) = self.thread.read(doc).await
            {
                return Ok(Some(md));
            }
            if self.store.has_thread_entries(&t.id).await.map_err(db)? {
                let entries = self
                    .store
                    .thread_entries_since(&t.id, 0)
                    .await
                    .map_err(db)?;
                if !entries.is_empty() {
                    return Ok(Some(entries.join("\n\n")));
                }
            }
            let events = self.store.events(&t.id).await.map_err(db)?;
            if !events.is_empty() {
                let lines: Vec<String> = events.iter().map(format_event_line).collect();
                return Ok(Some(lines.join("\n")));
            }
            return Ok(None);
        };
        if self.store.has_thread_entries(&t.id).await.map_err(db)? {
            let entries = self
                .store
                .thread_entries_since(&t.id, since)
                .await
                .map_err(db)?;
            return Ok(Some(if entries.is_empty() {
                "(no entries since requested timestamp)".to_owned()
            } else {
                entries.join("\n\n")
            }));
        }
        if let Some(doc) = &t.thread
            && let Some(md) = self.thread.read(doc).await
        {
            let filtered = filter_markdown_thread_since(&md, since);
            return Ok(Some(if filtered.is_empty() {
                "(no entries since requested timestamp)".to_owned()
            } else {
                filtered
            }));
        }
        let events = self.store.events(&t.id).await.map_err(db)?;
        if events.is_empty() {
            return Ok(None);
        }
        let lines: Vec<String> = events
            .iter()
            .filter(|e| e.at_ms >= since)
            .map(format_event_line)
            .collect();
        Ok(Some(if lines.is_empty() {
            "(no entries since requested timestamp)".to_owned()
        } else {
            lines.join("\n")
        }))
    }

    /// Create (67 §7.1): reviewer defaults to the owner's manager (the user
    /// when none), project to the parent's; a thread document. `todo` wakes
    /// the owner with `wake`; `backlog` wakes nobody (not dispatched).
    pub async fn create(
        &self,
        input: TaskCreate,
        created_by: &str,
        session: Option<&str>,
        wake: WakeReason,
    ) -> R<Task> {
        if !matches!(input.state, TaskState::Backlog | TaskState::Todo) {
            return Err(format!(
                "a task is created in backlog or todo, not {}",
                input.state.as_str()
            ));
        }
        if input.priority.is_some() {
            self.check_create_priority(created_by, &input.owner)?;
        }
        let accent = input
            .accent
            .as_deref()
            .map(parse_accent)
            .transpose()?
            .flatten();
        let now = self.now();
        let parent = match &input.parent {
            Some(p) => Some(
                self.load(p)
                    .await
                    .map_err(|_| format!("parent {p}: no such task"))?,
            ),
            None => None,
        };
        if let (Some(desired), Some(parent_task)) = (input.priority, parent.as_ref()) {
            self.check_create_child_priority(created_by, parent_task, desired)
                .await?;
        }
        // 182 D2/S1: where the owner's agent is — here, else the one engine with it.
        let home = match self.homed {
            true => Some(self.home_for(&input.owner).await),
            false => None,
        };
        let reviewer = input.reviewer.or_else(|| match &input.owner {
            Owner::Agent(a) => Some(self.manager_of(a)),
            _ => Some(Owner::User),
        });
        // 214 D2: blockers at create time, checked like an update's.
        let mut blockers = self.check_blockers(input.blockers, &[]).await?;
        let id = TaskId::new();
        self.check_cycle(&id, &blockers).await?;
        // 214 A1: a task blocker already closed is a finished dependency.
        let mut resolved_blockers = Vec::new();
        for b in std::mem::take(&mut blockers) {
            match self.closed_task(&b).await? {
                true => resolved_blockers.push(TaskId(b)),
                false => blockers.push(b),
            }
        }
        // A `todo` task that already waits on something open starts `blocked`
        // (its owner is woken `blockers_resolved` when the last one closes).
        let state = if input.state == TaskState::Todo && self.any_open(&blockers).await? {
            TaskState::Blocked
        } else {
            input.state
        };
        let explicit_project = match input.project.as_deref() {
            Some(raw) => self.store.resolve_project_ref(raw).await.map_err(db)??,
            None => None,
        };
        let inherited_project = parent
            .as_ref()
            .and_then(|p| p.project.as_deref())
            .and_then(|p| agent::project::normalize_project(Some(p)).ok().flatten());
        let mut project = explicit_project.or(inherited_project);
        tools::project_gate::check_not_archived(project.as_deref())?;
        let done_when = input
            .done_when
            .map(|d| d.trim().to_owned())
            .filter(|d| !d.is_empty());
        let attachments = dedupe_attachments(input.attachments);
        // 243 D6/D7: validate graph, params, requires, and explicit assign BEFORE writing
        // anything (including auto-creating an Upkeep item).
        let prepared_graph = self
            .prepare_graph_filing(
                input.graph.as_deref(),
                &input.params,
                &input.assign,
                done_when.as_deref(),
                &input.external,
                &attachments,
                created_by,
            )
            .await?;
        let (graph_pin, graph_spec, resolved_params, initial_assign) = match prepared_graph {
            Some((resolved, params)) => (
                Some(resolved.pin),
                Some(resolved.spec),
                params,
                input.assign,
            ),
            None => (None, None, BTreeMap::new(), BTreeMap::new()),
        };
        let resolved_item = self
            .resolve_create_item(input.item.as_deref(), parent.as_ref(), project.as_deref())
            .await?;
        if project.is_none()
            && let Some(it) = &resolved_item
        {
            project = it.project.clone();
        }
        let item_id = resolved_item.as_ref().map(|it| it.id.clone());
        tools::project_gate::check_not_archived(project.as_deref())?;
        let initial_stage = if state == TaskState::Blocked {
            graph_spec.as_ref().and_then(|s| s.start.clone())
        } else {
            None
        };
        let key = Some(
            self.store
                .mint_task_key(project.as_deref(), now)
                .await
                .map_err(db)?,
        );
        let parent_id = parent.as_ref().map(|p| p.id.clone());
        let mut t = Task {
            key,
            title: input.title,
            brief: input.brief,
            owner: input.owner,
            state,
            reviewer,
            blockers,
            blocks: vec![],
            parent: parent_id,
            project,
            where_: input.where_,
            harness: input.harness,
            external: input.external,
            thread: None,
            checkout: None,
            schedule: None,
            created_by: created_by.to_owned(),
            created_ms: now,
            updated_ms: now,
            no_progress_count: 0,
            resolved_blockers,
            next_wake_after_ms: None,
            done_when,
            attachments,
            priority: input.priority.unwrap_or_default(),
            // 182 D2: before the mesh named us, `set_engine` stamps it.
            home,
            accent,
            item: item_id,
            cost: None,
            cost_flag: None,
            graph: graph_pin,
            stage: initial_stage,
            params: resolved_params,
            assign: initial_assign,
            rounds: BTreeMap::new(),
            tree: None,
            id,
        };
        t.thread = self
            .thread
            .create(
                &t.id.0,
                &format!("Task {}: {}", t.display_key(), t.title),
                &t.brief,
                t.home.as_deref(),
            )
            .await;
        self.save(&t).await?;
        if let Some(ref iid) = t.item {
            self.on_task_added_to_item(iid, &t).await?;
        }
        self.event(
            &t,
            created_by,
            session,
            "created",
            None,
            Some(format!("owner {}", t.owner)),
        )
        .await;
        if let Some(to) = input.priority {
            let from = Priority::default();
            self.event(
                &t,
                created_by,
                session,
                "priority",
                Some(from.as_str().into()),
                Some(to.as_str().into()),
            )
            .await;
            self.say(
                &t,
                created_by,
                &priority_note(created_by, from, to, input.why.as_deref()),
            )
            .await;
        }
        if let Some(spec) = graph_spec {
            // 243 D8: `backlog` is filed, not started; `todo` starts the graph at `start`.
            if t.state == TaskState::Todo
                && let Some(start) = spec.start.clone()
            {
                let _ = self
                    .enter_stage(&mut t, &spec, &start, None, None, created_by, session)
                    .await?;
            }
        } else if t.state == TaskState::Todo {
            self.wake(&t, &t.owner, wake, created_by).await;
        }
        Ok(t)
    }

    /// Create the task of a schedule fire, or re-raise on the one that exists (67 §7.4).
    pub async fn create_for_schedule(
        &self,
        schedule: &str,
        fire_ms: u64,
        agent: &str,
        prompt: &str,
        project: Option<String>,
    ) -> R<Task> {
        if let Some(t) = self
            .store
            .by_schedule(schedule, fire_ms)
            .await
            .map_err(db)?
        {
            tools::project_gate::check_not_archived(t.project.as_deref())?;
            let w = self
                .store
                .raise(agent, Some(&t.id), WakeReason::Schedule, self.now())
                .await
                .map_err(db)?;
            self.say(
                &t,
                "system",
                &format!("schedule `{schedule}` fired again ({}×)", w.count),
            )
            .await;
            tracing::info!(schedule, agent, task = %t.id, count = w.count, "schedule fire: wake re-raised on the existing task");
            return Ok(t);
        }
        let input = TaskCreate {
            state: TaskState::Todo,
            title: format!("{schedule} @ {}", stamp(fire_ms)),
            brief: prompt.to_owned(),
            owner: Owner::Agent(agent.to_owned()),
            reviewer: None,
            parent: None,
            project,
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
            params: BTreeMap::new(),
            assign: BTreeMap::new(),
        };
        let mut t = self
            .create(input, "system", None, WakeReason::Schedule)
            .await?;
        t.schedule = Some((schedule.to_owned(), fire_ms));
        self.save(&t).await?;
        tracing::info!(schedule, agent, task = %t.id, "schedule fire: task created, wake raised");
        Ok(t)
    }

    /// 182 D2/D6/S1: where a new task of `owner` lives — here when this engine
    /// has its agent (theuth is everywhere; a user-owned task is the creating
    /// engine's), else the one engine that has it, else here (Attention then
    /// names the missing agent and dispatch never delivers it here).
    async fn home_for(&self, owner: &Owner) -> String {
        let here = self.engine.clone();
        let (Some(agent), Some(router)) = (agent_name(owner), self.router.as_ref()) else {
            return here;
        };
        if agent == UNCAPPED_AGENT || router.has_agent(agent) != Some(false) {
            return here;
        }
        let mut on = router.engines_with(agent).await;
        on.retain(|e| *e != self.engine);
        if on.len() == 1 { on.remove(0) } else { here }
    }

    /// The schedule's `until` passed (67 §7.4): its open tasks are `done`,
    /// reviewer `system`.
    pub async fn close_for_schedule(&mut self, schedule: &str, why: &str) -> R<()> {
        let open: Vec<Task> = self
            .store
            .list(&TaskFilter::default())
            .await
            .map_err(db)?
            .into_iter()
            .filter(|t| {
                t.schedule.as_ref().is_some_and(|s| s.0 == schedule)
                    && !matches!(t.state, TaskState::Done | TaskState::Cancelled)
            })
            .collect();
        for mut t in open {
            let before_task = t.clone();
            let before = t.state;
            t.reviewer = Some(Owner::System);
            t.state = TaskState::Done;
            t.checkout = None;
            t.updated_ms = self.now();
            self.save(&t).await?;
            self.event(
                &t,
                "system",
                None,
                "state",
                Some(before.as_str().into()),
                Some("done".into()),
            )
            .await;
            self.say(&t, "system", why).await;
            self.on_closed(&t).await?;
            self.note_left_doing(&before_task).await;
        }
        Ok(())
    }

    /// 214: a blockers list as stored — duplicates dropped (first wins), and a
    /// bare entry shaped like a task id that `known` does not hold must name an
    /// existing task. Human-readable task keys (`T-412`), aliases, and unique UUID prefixes
    /// resolve to their canonical task UUID. Free text (`blocked {on}`) and `kind:` entries pass.
    async fn check_blockers(&self, blockers: Vec<String>, known: &[String]) -> R<Vec<String>> {
        let mut out: Vec<String> = Vec::with_capacity(blockers.len());
        for raw in blockers {
            let mut b = raw;
            if !b.contains(':') && !known.contains(&b) {
                if crate::keys::is_key_syntax(&b) {
                    let resolved = self.store.resolve_task_id(&b).await.map_err(db)?.map_err(|e| {
                        if e.contains("is an item") {
                            format!("blocker {e}")
                        } else {
                            format!(
                                "blocker {b}: no such task (use decision:<id> or person:<name> for others)"
                            )
                        }
                    })?;
                    b = resolved.0;
                } else if uuid::Uuid::parse_str(&b).is_ok() {
                    if self
                        .store
                        .get(&TaskId(b.clone()))
                        .await
                        .map_err(db)?
                        .is_none()
                    {
                        return Err(format!(
                            "blocker {b}: no such task (use decision:<id> or person:<name> for others)"
                        ));
                    }
                } else if let Ok(Ok(resolved)) = self.store.resolve_task_id(&b).await {
                    b = resolved.0;
                }
            }
            if out.contains(&b) {
                continue;
            }
            out.push(b);
        }
        Ok(out)
    }

    /// Whether any of `blockers` still holds: anything but a task that is
    /// `done`/`cancelled` (or gone).
    async fn any_open(&self, blockers: &[String]) -> R<bool> {
        for b in blockers {
            if !self.closed_task(b).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `b` names a task that is `done`/`cancelled` (or gone).
    async fn closed_task(&self, b: &str) -> R<bool> {
        if b.contains(':') || uuid::Uuid::parse_str(b).is_err() {
            return Ok(false);
        }
        Ok(self
            .store
            .get(&TaskId(b.to_owned()))
            .await
            .map_err(db)?
            .is_none_or(|t| matches!(t.state, TaskState::Done | TaskState::Cancelled)))
    }

    // ---- blockers ------------------------------------------------------------

    /// Refuse `parent` for `id` when it is `id` itself, unknown, or has `id`
    /// among its ancestors (the hierarchy stays a forest). Walks `parent` links
    /// up from `parent`; a pre-existing loop above it ends the walk.
    async fn check_parent(&self, id: &TaskId, parent: &TaskId) -> R<()> {
        if parent == id {
            return Err("a task cannot be its own parent".into());
        }
        let mut cur = self
            .load(parent)
            .await
            .map_err(|_| format!("parent {parent}: no such task"))?;
        let mut path = vec![short(id).to_owned(), short(parent).to_owned()];
        let mut seen = HashSet::from([parent.clone()]);
        while let Some(up) = cur.parent.clone() {
            path.push(short(&up).to_owned());
            if up == *id {
                return Err(format!(
                    "parent would make the task its own ancestor: {}",
                    path.join(" → ")
                ));
            }
            if !seen.insert(up.clone()) {
                break;
            }
            let Some(next) = self.store.get(&up).await.map_err(db)? else {
                break;
            };
            cur = next;
        }
        Ok(())
    }

    /// Refuse a `blockers` list that would put `id` on a cycle: walk the
    /// blocker graph from each task-id entry; reaching `id` names the path.
    async fn check_cycle(&self, id: &TaskId, blockers: &[String]) -> R<()> {
        // ponytail: DFS with one `get` per hop; fine for boards of hundreds.
        let mut stack: Vec<(TaskId, Vec<String>)> = blockers
            .iter()
            .filter(|b| !b.contains(':'))
            .map(|b| (TaskId(b.clone()), vec![short(id).to_owned()]))
            .collect();
        let mut seen = HashSet::new();
        while let Some((cur, path)) = stack.pop() {
            let mut path = path;
            path.push(short(&cur).to_owned());
            if cur == *id {
                return Err(format!("blockers would form a cycle: {}", path.join(" → ")));
            }
            if !seen.insert(cur.clone()) {
                continue;
            }
            let Some(t) = self.store.get(&cur).await.map_err(db)? else {
                continue;
            };
            for b in t.blockers.iter().filter(|b| !b.contains(':')) {
                stack.push((TaskId(b.clone()), path.clone()));
            }
        }
        Ok(())
    }

    /// `t` left its blocked state: back to `doing` under a live checkout, else `todo`.
    /// For a graph task (243 D8/D9), resumes its current stage (action, verdict, or role).
    async fn unblock(&self, t: &mut Task, actor: &str, reason: WakeReason) -> R<()> {
        if let Some(pin) = t.graph.clone()
            && let Ok(resolved) = self.resolve_pinned_graph(&pin).await
        {
            let target = t.stage.clone().or_else(|| resolved.spec.start.clone());
            if let Some(stage_id) = target
                && let Some(stage) = resolved.spec.stage(&stage_id)
            {
                if let Some(action) = &stage.action {
                    let before = t.state;
                    t.state = TaskState::Doing;
                    t.checkout = None;
                    t.updated_ms = self.now();
                    self.save(t).await?;
                    self.event(
                        t,
                        actor,
                        None,
                        "state",
                        Some(before.as_str().into()),
                        Some("doing".into()),
                    )
                    .await;
                    if self.works(t) {
                        self.queue_action(crate::graph::runner::PendingAction {
                            task_id: t.id.clone(),
                            stage_id: stage.id.clone(),
                            action: action.clone(),
                            params: t.params.clone(),
                            tree: t.tree.clone(),
                            lock: resolved.spec.lock.clone(),
                        });
                    }
                    return Ok(());
                }
                if stage.verdict {
                    let before = t.state;
                    t.state = TaskState::Review;
                    t.updated_ms = self.now();
                    self.save(t).await?;
                    self.event(
                        t,
                        actor,
                        None,
                        "state",
                        Some(before.as_str().into()),
                        Some("review".into()),
                    )
                    .await;
                    let holder = Self::current_stage_holder(t, Some(stage));
                    self.wake(t, &holder, WakeReason::Review, actor).await;
                    return Ok(());
                }
                if t.stage.is_none() {
                    let _ = Box::pin(self.enter_stage(
                        t,
                        &resolved.spec,
                        &stage_id,
                        None,
                        None,
                        actor,
                        None,
                    ))
                    .await?;
                    return Ok(());
                }
            }
        }
        self.resume(t, actor).await?;
        self.wake(t, &t.owner, reason, actor).await;
        Ok(())
    }

    /// [`Self::unblock`] without the wake (207: a decision left to the agent wakes no one).
    async fn resume(&self, t: &mut Task, actor: &str) -> R<()> {
        let to = match &t.checkout {
            Some(c) if !fenced(t, c) => TaskState::Doing,
            _ => TaskState::Todo,
        };
        let before = t.state;
        t.state = to;
        t.no_progress_count = 0;
        t.next_wake_after_ms = None;
        t.updated_ms = self.now();
        self.save(t).await?;
        self.event(
            t,
            actor,
            None,
            "state",
            Some(before.as_str().into()),
            Some(to.as_str().into()),
        )
        .await;
        Ok(())
    }

    /// `t` reached `done`/`cancelled` (70 DESK-PROTOCOL (c): results come
    /// back as wakes, never by polling): drop it from every blockers list — a
    /// blocked task left with no open blocker (none, or only closed tasks)
    /// returns to `todo` (`doing` under a live checkout) and its owner is
    /// woken `blockers_resolved`; when every child of its parent is now
    /// closed, the parent's owner is woken `children_completed`.
    async fn on_closed(&self, t: &Task) -> R<()> {
        for mut b in self.store.blocked_on(&t.id.0).await.map_err(db)? {
            let before = b.blockers.join(", ");
            b.blockers.retain(|x| *x != t.id.0);
            if !b.resolved_blockers.contains(&t.id) {
                b.resolved_blockers.push(t.id.clone());
            }
            b.updated_ms = self.now();
            self.save(&b).await?;
            self.event(
                &b,
                "system",
                None,
                "blockers",
                Some(before),
                Some(b.blockers.join(", ")),
            )
            .await;
            if b.state == TaskState::Blocked && !self.any_open(&b.blockers).await? {
                self.unblock(&mut b, "system", WakeReason::BlockersResolved)
                    .await?;
            }
        }
        if let Some(p) = &t.parent
            && let Ok(parent) = self.load(p).await
            && !matches!(parent.state, TaskState::Done | TaskState::Cancelled)
        {
            let open = self
                .store
                .children(p)
                .await
                .map_err(db)?
                .into_iter()
                .any(|c| {
                    c.id != t.id && !matches!(c.state, TaskState::Done | TaskState::Cancelled)
                });
            if !open {
                self.say(
                    &parent,
                    "system",
                    &format!(
                        "every child is closed (last: {} {})",
                        short(&t.id),
                        t.state.as_str()
                    ),
                )
                .await;
                self.wake(
                    &parent,
                    &parent.owner,
                    WakeReason::ChildrenCompleted,
                    "system",
                )
                .await;
            }
        }
        Ok(())
    }

    // ---- transitions -----------------------------------------------------------

    /// 67 §7.2. `blockers` is the list as it will be after this update.
    /// `root_theuth` is true only when the caller is the root `theuth` desk itself
    /// (acting on the owner's explicit request), which may close directly to `done`
    /// from `doing`, `todo`, `blocked`, or `review`.
    fn guard_with(
        t: &Task,
        to: TaskState,
        actor: &str,
        blockers: &[String],
        root_theuth: bool,
    ) -> R<()> {
        use TaskState::*;
        let from = t.state;
        // The board's owner moves a task anywhere: any column to any other,
        // reopening a closed one included; no blockers or reviewer asked of a human.
        if is_user(actor) {
            // Except a decision or task blocker: that still has to be answered.
            if from == Blocked && matches!(to, Todo | Doing) && !blockers.is_empty() {
                let hint = if blockers.iter().any(|b| b.starts_with("decision:")) {
                    "; a decision needs its answer"
                } else {
                    ""
                };
                return Err(format!("still blocked on {}{hint}", blockers.join(", ")));
            }
            return Ok(());
        }
        if matches!(from, Done | Cancelled) {
            return Err(format!("task is {}", from.as_str()));
        }
        if root_theuth && to == Done && matches!(from, Doing | Todo | Blocked | Review) {
            return Ok(());
        }
        match (from, to) {
            (_, Cancelled) => Ok(()),
            (Backlog, Todo) | (Todo, Backlog) => Ok(()),
            (Backlog, _) => Err("a backlog task is started first (todo), then checked out".into()),
            (Todo, Doing) => Err("todo → doing is task_checkout".into()),
            (Review, Doing | Todo) => {
                let r = t.reviewer.clone().unwrap_or(Owner::User);
                if acts_for(actor, &r) {
                    Ok(())
                } else {
                    Err(format!("send back is the reviewer's ({r})"))
                }
            }
            (Blocked, Doing | Todo) => {
                if !blockers.is_empty() {
                    let hint = if blockers.iter().any(|b| b.starts_with("decision:")) {
                        "; a decision needs its answer"
                    } else {
                        ""
                    };
                    Err(format!("still blocked on {}{hint}", blockers.join(", ")))
                } else if acts_for(actor, &t.owner) {
                    Ok(())
                } else {
                    Err(format!(
                        "only the owner ({}) resumes a blocked task",
                        t.owner
                    ))
                }
            }
            (Doing, Review) => {
                if acts_for(actor, &t.owner) {
                    Ok(())
                } else {
                    Err(format!("review is the owner's ({}) move", t.owner))
                }
            }
            (Doing | Todo, Blocked) => {
                if blockers.is_empty() {
                    Err("blocked needs a blockers entry".into())
                } else {
                    Ok(())
                }
            }
            (Review, Done) => {
                let r = t.reviewer.clone().unwrap_or(Owner::User);
                // 70 DESK-PROTOCOL: "assigning yourself plus a please-review comment is
                // not a review path" — self-review only against explicit criteria.
                if r == t.owner && t.owner != Owner::User && t.done_when.is_none() {
                    return Err("done needs a reviewer other than the owner (self-review is only allowed against an explicit done_when)".into());
                }
                if acts_for(actor, &r) {
                    Ok(())
                } else {
                    Err(format!("done is the reviewer's ({r}) move"))
                }
            }
            _ => Err(format!(
                "{} → {} is not a transition",
                from.as_str(),
                to.as_str()
            )),
        }
    }

    /// Apply `patch` (67 §7.2 guards), log every changed field, wake whoever
    /// the change concerns.
    pub async fn update(
        &mut self,
        id: &TaskId,
        patch: TaskPatch,
        actor: &str,
        session: Option<&str>,
    ) -> R<Task> {
        let mut t = self.load(id).await?;
        let canonical_id = t.id.clone();
        let id = &canonical_id;
        self.reconcile_terminal_graph_stage(&mut t).await?;
        self.check_home(actor, &t)?;
        self.charge(actor, session, &t).await?;
        let root_theuth = self.is_root_theuth_desk(actor, session);
        if !is_user(actor) && !(root_theuth && patch.state == Some(TaskState::Done)) {
            self.check_epoch(session, &t).await?;
        }
        let before = t.clone();
        if let Some(desired) = patch.priority {
            self.check_update_priority(&t, actor, desired).await?;
        }

        let mut patch = patch;
        // 233 §6.2–6.3: resolve project by name or key ("" / "none" unfiles); allow moving
        // out of an archived project (to None or an active project), refuse staying in or
        // moving into one.
        let explicit_project_change = patch.project.is_some();
        let mut next_project = match patch.project.take() {
            Some(raw) => self.store.resolve_project_ref(&raw).await.map_err(db)??,
            None => t.project.clone(),
        };
        tools::project_gate::check_not_archived(next_project.as_deref())?;
        if let Some(b) = patch.blockers.take() {
            let b = self.check_blockers(b, &t.blockers).await?;
            if b.contains(&id.0) {
                return Err("a task cannot block itself (a blocker cycle of one)".into());
            }
            if b != t.blockers {
                self.check_cycle(id, &b).await?;
            }
            patch.blockers = Some(b);
        }
        // The hierarchy: `""`/`none` clears the parent; a set one must not loop.
        let parent = match patch.parent.take() {
            None => None,
            Some(p) => {
                let p = p.trim();
                if p.is_empty() || p.eq_ignore_ascii_case("none") {
                    Some(None)
                } else {
                    let p = self.store.resolve_task_id(p).await.map_err(db)??;
                    if t.parent.as_ref() != Some(&p) {
                        self.check_parent(id, &p).await?;
                    }
                    Some(Some(p))
                }
            }
        };
        let accent = patch.accent.take().map(|a| parse_accent(&a)).transpose()?;
        let next_item: Option<Option<ItemId>> = match patch.item.take() {
            None => {
                // Moving projects without an explicit `item` detaches an existing item
                // belonging to a different project so task/item membership stays consistent.
                if next_project != t.project
                    && let Some(ref cur_item_id) = t.item
                    && let Some(cur_item) = self.store.get_item(cur_item_id).await.map_err(db)?
                    && cur_item.project != next_project
                {
                    Some(None)
                } else {
                    None
                }
            }
            Some(raw) => {
                let resolved = self.resolve_item_ref(&raw, next_project.as_deref()).await?;
                if let Some(ref it) = resolved {
                    if explicit_project_change {
                        if it.project != next_project {
                            return Err(format!(
                                "item {} belongs to project {}, not {}",
                                it.key.as_deref().unwrap_or(it.id.0.as_str()),
                                it.project.as_deref().unwrap_or("none"),
                                next_project.as_deref().unwrap_or("none"),
                            ));
                        }
                    } else if it.project != next_project {
                        // Moving a task into an item of another project moves the task's
                        // project (and re-keys it) to match the target item's project.
                        tools::project_gate::check_not_archived(it.project.as_deref())?;
                        next_project = it.project.clone();
                    }
                }
                Some(resolved.map(|it| it.id))
            }
        };
        let blockers = patch.blockers.clone().unwrap_or_else(|| t.blockers.clone());
        // 243 D6/D7: validate `graph`, `params`, `assign`, and `requires` before writing anything.
        let eff_done_when = match patch.done_when.as_deref() {
            Some(s) => {
                let s = s.trim();
                (!s.is_empty()).then_some(s)
            }
            None => t.done_when.as_deref(),
        };
        let eff_external = patch.external.as_deref().unwrap_or(&t.external);
        let eff_attachments = patch.attachments.as_deref().unwrap_or(&t.attachments);
        type GraphUpdate = (
            Option<String>,
            BTreeMap<String, String>,
            BTreeMap<String, Owner>,
        );
        let mut graph_update: Option<GraphUpdate> = None;
        let mut params_update: Option<BTreeMap<String, String>> = None;
        let mut assign_update: Option<BTreeMap<String, Owner>> = None;
        if let Some(raw_graph) = patch.graph.take() {
            let raw = raw_graph.trim();
            if t.state != TaskState::Backlog || t.stage.is_some() {
                return Err(if is_user(actor) {
                    "use task_route to switch the graph of a started task".into()
                } else {
                    "cannot change graph on a started task via task_update; send it back to your manager (disposition returned) and use task_route".into()
                });
            }
            let req_params = patch.params.take().unwrap_or_default();
            let req_assign = patch.assign.take().unwrap_or_default();
            match self
                .prepare_graph_filing(
                    Some(raw),
                    &req_params,
                    &req_assign,
                    eff_done_when,
                    eff_external,
                    eff_attachments,
                    actor,
                )
                .await?
            {
                Some((resolved, resolved_params)) => {
                    graph_update = Some((Some(resolved.pin), resolved_params, req_assign));
                }
                None => {
                    graph_update = Some((None, BTreeMap::new(), BTreeMap::new()));
                }
            }
        } else if patch.params.is_some() || patch.assign.is_some() {
            if let Some(pin) = t.graph.as_deref() {
                let resolved = self.resolve_pinned_graph(pin).await?;
                if let Some(new_p) = patch.params.take() {
                    let mut merged = t.params.clone();
                    merged.extend(new_p);
                    params_update = Some(crate::graph::engine::resolve_params(
                        &resolved.spec,
                        &merged,
                    )?);
                }
                if let Some(new_a) = patch.assign.take() {
                    self.validate_graph_assign(&resolved.spec, &new_a, actor)?;
                    assign_update = Some(new_a);
                }
            } else {
                if patch.params.as_ref().is_some_and(|p| !p.is_empty()) {
                    return Err("cannot set params on a freeform task; specify a graph".into());
                }
                if patch.assign.as_ref().is_some_and(|a| !a.is_empty()) {
                    return Err("cannot set assign on a freeform task; specify a graph".into());
                }
                patch.params = None;
                patch.assign = None;
            }
        } else if let Some(pin) = t.graph.as_deref()
            && (patch.done_when.is_some()
                || patch.external.is_some()
                || patch.attachments.is_some())
            && let Ok(resolved) = self.resolve_pinned_graph(pin).await
        {
            crate::graph::engine::check_requires(
                &resolved.spec,
                eff_done_when,
                eff_external,
                eff_attachments,
            )?;
        }
        // 243 D9: refuse off-graph state moves (and direct owner/reviewer patches on started graph tasks).
        if let Some(to) = patch.state
            && to != t.state
        {
            self.guard_graph_transition(&t, to, actor, session, &blockers)
                .await?;
            Self::guard_with(&t, to, actor, &blockers, root_theuth)?;
        }
        let closed_on_owners_word = patch.state == Some(TaskState::Done)
            && before.state != TaskState::Done
            && (if is_user(actor) {
                before.state != TaskState::Review
            } else if root_theuth {
                before.state != TaskState::Review
                    || Self::guard_with(&before, TaskState::Done, actor, &blockers, false).is_err()
            } else {
                false
            });
        if t.graph.is_some()
            && t.stage.is_some()
            && !is_user(actor)
            && actor != "system"
            && (patch.owner.as_ref().is_some_and(|o| o != &t.owner)
                || patch
                    .reviewer
                    .as_ref()
                    .is_some_and(|r| t.reviewer.as_ref() != Some(r)))
        {
            return Err(self.refuse_graph_owner_or_reviewer_patch(&t));
        }
        // 70 DESK-PROTOCOL: `done` says why, judged against `done_when` first;
        // a self-reviewer may only claim the criteria. `user`/`system` default to intent.
        let done_because = match (patch.state, &patch.done_because) {
            (Some(TaskState::Done), Some(b)) if t.state != TaskState::Done => {
                if !is_user(actor)
                    && !closed_on_owners_word
                    && t.reviewer.as_ref().is_some_and(|r| *r == t.owner)
                    && t.owner != Owner::User
                    && *b != DoneBecause::CriteriaMet
                {
                    return Err(
                        "a self-reviewed task is done only because its done_when criteria are met"
                            .into(),
                    );
                }
                if *b == DoneBecause::CriteriaMet
                    && t.done_when.is_none()
                    && patch.done_when.is_none()
                {
                    return Err("criteria met needs a done_when on the task".into());
                }
                Some(b.clone())
            }
            (Some(TaskState::Done), None) if t.state != TaskState::Done => {
                if !is_user(actor) && actor != "system" {
                    return Err("done needs done_because: criteria_met | intent_met | follow_ups_filed{tasks}".into());
                }
                Some(DoneBecause::IntentMet)
            }
            _ => None,
        };
        if let Some(DoneBecause::FollowUpsFiled { tasks }) = &done_because {
            if tasks.is_empty() {
                return Err("follow_ups_filed names the follow-up tasks".into());
            }
            for f in tasks {
                self.load(f)
                    .await
                    .map_err(|_| format!("follow-up {f}: no such task"))?;
            }
        }

        let mut changes: Vec<(&str, Option<String>, Option<String>)> = vec![];
        macro_rules! set {
            ($field:ident, $name:literal) => {
                if let Some(v) = patch.$field
                    && Some(&v) != t.$field.as_ref()
                {
                    changes.push((
                        $name,
                        t.$field.as_ref().map(|x| format!("{x}")),
                        Some(format!("{v}")),
                    ));
                    t.$field = Some(v);
                }
            };
        }
        if let Some(v) = patch.title
            && v != t.title
        {
            changes.push(("title", Some(t.title.clone()), Some(v.clone())));
            t.title = v;
        }
        if let Some(v) = patch.brief
            && v != t.brief
        {
            changes.push(("brief", None, Some("edited".into())));
            t.brief = v;
        }
        if let Some(v) = patch.owner
            && v != t.owner
        {
            changes.push(("owner", Some(t.owner.to_string()), Some(v.to_string())));
            t.owner = v;
        }
        set!(reviewer, "reviewer");
        set!(where_, "where");
        if next_project != t.project {
            changes.push(("project", t.project.clone(), next_project.clone()));
            t.project = next_project;
        }
        struct ProjectMoveInfo {
            from: Option<String>,
            to: Option<String>,
            old_key: Option<String>,
            new_key: String,
        }
        let mut project_moved_event: Option<ProjectMoveInfo> = None;
        if t.project != before.project {
            let now = self.now();
            if let Some(old_k) = before.key.as_deref() {
                self.store
                    .add_key_alias(old_k, "task", &t.id.0, now)
                    .await
                    .map_err(db)?;
            }
            let new_key = self
                .store
                .mint_task_key(t.project.as_deref(), now)
                .await
                .map_err(db)?;
            changes.push(("key", t.key.clone(), Some(new_key.clone())));
            project_moved_event = Some(ProjectMoveInfo {
                from: before.project.clone(),
                to: t.project.clone(),
                old_key: before.key.clone(),
                new_key: new_key.clone(),
            });
            t.key = Some(new_key);
        }
        set!(harness, "harness");
        if let Some(v) = patch.blockers
            && v != t.blockers
        {
            changes.push(("blockers", Some(t.blockers.join(", ")), Some(v.join(", "))));
            t.blockers = v;
        }
        if let Some(v) = patch.external
            && v != t.external
        {
            changes.push(("external", Some(t.external.join(", ")), Some(v.join(", "))));
            t.external = v;
        }
        if let Some(v) = patch.attachments {
            let v = dedupe_attachments(v);
            if v != t.attachments {
                for r in t.attachments.iter().filter(|r| !v.contains(r)) {
                    changes.push(("detached", None, Some(attachment_label(r))));
                }
                for r in v.iter().filter(|r| !t.attachments.contains(r)) {
                    changes.push(("attached", None, Some(attachment_label(r))));
                }
                t.attachments = v;
            }
        }
        set!(done_when, "done_when");
        let mut priority_change = None;
        if let Some(v) = patch.priority
            && v != t.priority
        {
            priority_change = Some((t.priority, v));
            changes.push((
                "priority",
                Some(t.priority.as_str().into()),
                Some(v.as_str().into()),
            ));
            t.priority = v;
        }
        if let Some(v) = parent
            && v != t.parent
        {
            changes.push((
                "parent",
                t.parent.as_ref().map(|p| p.0.clone()),
                v.as_ref().map(|p| p.0.clone()),
            ));
            t.parent = v;
        }
        if let Some(v) = accent
            && v != t.accent
        {
            changes.push(("accent", t.accent.clone(), v.clone()));
            t.accent = v;
        }
        let mut item_moved: Option<(Option<ItemId>, Option<ItemId>)> = None;
        if let Some(v) = next_item
            && v != t.item
        {
            changes.push((
                "item",
                t.item.as_ref().map(|i| i.0.clone()),
                v.as_ref().map(|i| i.0.clone()),
            ));
            item_moved = Some((t.item.clone(), v.clone()));
            t.item = v;
        }
        if let Some((new_graph, new_params, new_assign)) = graph_update {
            if new_graph != t.graph {
                changes.push(("graph", t.graph.clone(), new_graph.clone()));
                t.graph = new_graph;
                t.rounds.clear();
            }
            if new_params != t.params {
                changes.push((
                    "params",
                    serde_json::to_string(&t.params).ok(),
                    serde_json::to_string(&new_params).ok(),
                ));
                t.params = new_params;
            }
            if new_assign != t.assign {
                changes.push((
                    "assign",
                    serde_json::to_string(&t.assign).ok(),
                    serde_json::to_string(&new_assign).ok(),
                ));
                t.assign = new_assign;
            }
        }
        if let Some(new_params) = params_update
            && new_params != t.params
        {
            changes.push((
                "params",
                serde_json::to_string(&t.params).ok(),
                serde_json::to_string(&new_params).ok(),
            ));
            t.params = new_params;
        }
        if let Some(new_assign) = assign_update
            && new_assign != t.assign
        {
            changes.push((
                "assign",
                serde_json::to_string(&t.assign).ok(),
                serde_json::to_string(&new_assign).ok(),
            ));
            t.assign = new_assign;
        }
        if let Some(new_tree) = patch.tree
            && t.tree.as_ref() != Some(&new_tree)
        {
            changes.push((
                "tree",
                t.tree.as_ref().map(|tr| tr.path.clone()),
                Some(new_tree.path.clone()),
            ));
            if t.where_.as_deref() != Some(new_tree.engine.as_str()) {
                changes.push(("where", t.where_.clone(), Some(new_tree.engine.clone())));
                t.where_ = Some(new_tree.engine.clone());
            }
            t.tree = Some(new_tree);
        }
        if let Some(to) = patch.state
            && to != t.state
        {
            changes.push((
                "state",
                Some(t.state.as_str().into()),
                Some(to.as_str().into()),
            ));
            t.state = to;
            if to == TaskState::Review
                || to == TaskState::Cancelled
                || to == TaskState::Done
                || (is_user(actor) && before.state == TaskState::Doing)
            {
                t.checkout = None;
            }
            // 70 DESK-PROTOCOL: without explicit criteria a desk cannot review itself;
            // the review goes to its manager.
            if to == TaskState::Review
                && t.done_when.is_none()
                && let Owner::Agent(a) = &t.owner
                && t.reviewer.as_ref().is_none_or(|r| *r == t.owner)
            {
                let m = self.manager_of(a);
                changes.push((
                    "reviewer",
                    t.reviewer.as_ref().map(ToString::to_string),
                    Some(m.to_string()),
                ));
                t.reviewer = Some(m);
            }
        }

        // 67 §7.3 back-off: the acting agent's write after its wake is that wake's
        // completion — the owner's, or a reviewer's (STALE-WAKE-DESKS: a reviewer's
        // `review → done` used to leave its wake claimed for ever). Only the
        // owner's unmoved write counts as no progress.
        let mut completed = false;
        let mut parked_on_cap = false;
        if let Some(agent) = actor.strip_prefix("agent:")
            && let Some(dw) = self.take_delivered(agent, id, session)
        {
            let owner = actor == before.owner.to_string();
            parked_on_cap = self
                .complete_wake(
                    &mut t,
                    agent,
                    owner && dw.updated_ms == before.updated_ms && changes.is_empty(),
                )
                .await?;
            completed = true;
        }

        if changes.is_empty() {
            if completed && !parked_on_cap {
                self.save(&t).await?;
            }
            return self.with_blocks(t).await;
        }
        if is_user(actor)
            || (actor != "system" && (t.state != before.state || t.owner != before.owner))
        {
            // A human touched the task or an agent moved it: reset retry count and back-off.
            t.no_progress_count = 0;
            t.next_wake_after_ms = None;
        }
        t.updated_ms = self.now();
        let reopened = matches!(before.state, TaskState::Done | TaskState::Cancelled)
            && !matches!(t.state, TaskState::Done | TaskState::Cancelled);
        if reopened {
            self.save_reopen(&t).await?;
        } else {
            self.save(&t).await?;
        }
        if before.state == TaskState::Done || t.state == TaskState::Done {
            self.invalidate_cost_owner(&before.owner);
            if t.owner != before.owner {
                self.invalidate_cost_owner(&t.owner);
            }
        }
        for (field, b, a) in changes {
            self.event(&t, actor, session, field, b, a).await;
        }
        if let Some(ProjectMoveInfo {
            from: from_proj,
            to: to_proj,
            old_key,
            new_key,
        }) = project_moved_event
        {
            let payload = serde_json::json!({
                "from": from_proj,
                "to": to_proj,
                "old_key": old_key,
                "new_key": new_key,
            });
            let e = TaskEvent {
                at_ms: self.now(),
                actor: actor.to_owned(),
                session: session.map(str::to_owned),
                field: "project_moved".to_owned(),
                before: from_proj.clone(),
                after: Some(payload.to_string()),
            };
            let from_label = from_proj.as_deref().unwrap_or("unfiled");
            let to_label = to_proj.as_deref().unwrap_or("unfiled");
            let old_k = old_key.as_deref().unwrap_or("∅");
            let line = format!(
                "- {} **{actor}** project_moved: {from_label} → {to_label} ({old_k} → {new_key})",
                stamp(e.at_ms),
            );
            self.record(&t, &e, &line).await;
        }
        if let Some((from_item, to_item)) = item_moved {
            self.handle_task_item_move(&t, from_item.as_ref(), to_item.as_ref(), actor)
                .await?;
        }
        if t.state != before.state
            && let Some(ref iid) = t.item
        {
            self.reconcile_item_state(iid, actor).await?;
        }
        if let Some((from, to)) = priority_change {
            self.say(
                &t,
                actor,
                &priority_note(actor, from, to, patch.why.as_deref()),
            )
            .await;
        }
        if let Some(b) = &done_because {
            let line = if closed_on_owners_word {
                format!("closed on the owner's word — done because: {b}")
            } else {
                format!("done because: {b}")
            };
            self.say(&t, actor, &line).await;
        }

        if t.owner != before.owner {
            self.wake(&t, &t.owner, WakeReason::Assigned, actor).await;
        }
        if t.state != before.state {
            if before.state == TaskState::Doing {
                self.note_left_doing(&before).await;
            }
            // 243 D8/D11: graph task starting from backlog (`backlog → todo`) enters `start`;
            // closing/cancelling sets `stage = end` (on done) and runs cleanup if configured.
            if let Some(pin) = t.graph.clone() {
                if before.state == TaskState::Backlog
                    && t.state == TaskState::Todo
                    && t.stage.is_none()
                {
                    let resolved = self.resolve_pinned_graph(&pin).await?;
                    if let Some(start) = resolved.spec.start.clone() {
                        let _ = self
                            .enter_stage(&mut t, &resolved.spec, &start, None, None, actor, session)
                            .await?;
                    }
                    return self.with_blocks(t).await;
                }
                match t.state {
                    TaskState::Done => {
                        if t.stage.as_deref() != Some(crate::graph::engine::STAGE_END) {
                            let prev_stage = t.stage.clone();
                            t.stage = Some(crate::graph::engine::STAGE_END.to_owned());
                            self.save(&t).await?;
                            self.event(&t, actor, session, "stage", prev_stage, t.stage.clone())
                                .await;
                        }
                        self.maybe_cleanup_on_cancel(&t).await;
                        self.on_closed(&t).await?;
                        return self.with_blocks(t).await;
                    }
                    TaskState::Cancelled => {
                        self.maybe_cleanup_on_cancel(&t).await;
                        self.on_closed(&t).await?;
                        return self.with_blocks(t).await;
                    }
                    _ => {}
                }
            }
            match t.state {
                TaskState::Review => {
                    if let Some(r) = &t.reviewer {
                        self.wake(&t, r, WakeReason::Review, actor).await;
                    }
                }
                TaskState::Todo if before.state == TaskState::Backlog => {
                    self.wake(&t, &t.owner, WakeReason::Assigned, actor).await;
                }
                TaskState::Doing | TaskState::Todo => {
                    self.wake(&t, &t.owner, WakeReason::Resumed, actor).await;
                }
                TaskState::Done | TaskState::Cancelled => self.on_closed(&t).await?,
                _ => {}
            }
        } else if t.state == TaskState::Blocked
            && t.blockers.is_empty()
            && !before.blockers.is_empty()
        {
            // Blockers cleared by hand (a decision answered): back to work.
            self.unblock(&mut t, actor, WakeReason::Answer).await?;
        }
        self.with_blocks(t).await
    }

    /// The states `actor` may move `t` to right now (67 §7.2 guards, current blockers).
    pub fn allowed_moves(t: &Task, actor: &str) -> Vec<TaskState> {
        Self::allowed_moves_with(t, actor, false)
    }

    fn allowed_moves_with(t: &Task, actor: &str, root_theuth: bool) -> Vec<TaskState> {
        use TaskState::*;
        [Backlog, Todo, Doing, Review, Blocked, Done, Cancelled]
            .into_iter()
            .filter(|&to| {
                to != t.state && Self::guard_with(t, to, actor, &t.blockers, root_theuth).is_ok()
            })
            .collect()
    }

    /// `task_move`: a state change on `actor`'s intent (backlog ↔ todo, → cancelled,
    /// review → done | todo, blocked → todo …). Refuses with the allowed list;
    /// `note` goes to the thread as a comment; `done_because` is the verdict a
    /// move to `done` records (70 DESK-PROTOCOL). `next` (132 D3): with
    /// `review → done` and a review packet that offered next moves, the pick —
    /// `**next** (n) <label>` in the thread and the owner woken `answer`.
    #[allow(clippy::too_many_arguments)]
    pub async fn move_to(
        &mut self,
        id: &TaskId,
        to: TaskState,
        note: Option<&str>,
        done_because: Option<DoneBecause>,
        next: Option<u32>,
        actor: &str,
        session: Option<&str>,
    ) -> R<Task> {
        let mut t = self.load(id).await?;
        let canonical_id = t.id.clone();
        let id = &canonical_id;
        tools::project_gate::check_not_archived(t.project.as_deref())?;
        self.check_home(actor, &t)?;
        let root_theuth = self.is_root_theuth_desk(actor, session);
        // 243 D9: `task_move review → done | todo | doing` on a graph verdict stage maps to
        // `accept` / `send_back` (except when root `theuth` desk closes on the owner's word
        // without being the stage holder).
        if let Some(pin) = t.graph.clone()
            && t.state == TaskState::Review
            && matches!(to, TaskState::Done | TaskState::Todo | TaskState::Doing)
        {
            let resolved = self.resolve_pinned_graph(&pin).await?;
            if let Some(stage_id) = t.stage.as_deref()
                && let Some(st) = resolved.spec.stage(stage_id)
                && st.verdict
                && (acts_for(actor, &Self::current_stage_holder(&t, Some(st)))
                    || !(to == TaskState::Done && root_theuth))
            {
                let mut next_move = None;
                if let Some(n) = next {
                    if to != TaskState::Done {
                        return Err("`next` goes with `done` on a task in review".into());
                    }
                    let options = self
                        .store
                        .packet(&packet::review_key(id))
                        .await
                        .map_err(db)?
                        .map(|p| p.options)
                        .unwrap_or_default();
                    match options.get(n as usize) {
                        Some(o) if !options.is_empty() => next_move = Some((n, o.label.clone())),
                        _ if options.is_empty() => {
                            return Err(
                                "`next`: this review offered no next moves; approve without it"
                                    .into(),
                            );
                        }
                        _ => {
                            return Err(format!(
                                "`next` is {n} but the review offers {} moves (0..{})",
                                options.len(),
                                options.len() - 1
                            ));
                        }
                    }
                }
                let verdict = if to == TaskState::Done {
                    StageVerdict::Accept
                } else {
                    StageVerdict::SendBack
                };
                let out = self
                    .submit_verdict(id, verdict, note, actor, session)
                    .await?;
                if let Some((n, label)) = next_move {
                    self.say(&out, actor, &format!("**next** ({}) {label}", n + 1))
                        .await;
                    self.wake(&out, &out.owner, WakeReason::Answer, actor).await;
                }
                return Ok(out);
            }
        }
        let mut next_move = None;
        if let Some(n) = next {
            if !(to == TaskState::Done && t.state == TaskState::Review) {
                return Err("`next` goes with `done` on a task in review".into());
            }
            let options = self
                .store
                .packet(&packet::review_key(id))
                .await
                .map_err(db)?
                .map(|p| p.options)
                .unwrap_or_default();
            match options.get(n as usize) {
                Some(o) if !options.is_empty() => next_move = Some((n, o.label.clone())),
                _ if options.is_empty() => {
                    return Err(
                        "`next`: this review offered no next moves; approve without it".into(),
                    );
                }
                _ => {
                    return Err(format!(
                        "`next` is {n} but the review offers {} moves (0..{})",
                        options.len(),
                        options.len() - 1
                    ));
                }
            }
        }
        // A user's blocked → todo|doing is an unblock: the system-owned blockers go
        // first (`no continuation`, `engine:*`, `person:*`); a `decision:*` or a task
        // blocker stays and the refusal names it. One place for the board, the
        // Attention card and the chat tool.
        let mut blockers = None;
        if is_user(actor)
            && t.state == TaskState::Blocked
            && matches!(to, TaskState::Todo | TaskState::Doing)
        {
            let kept: Vec<String> = t
                .blockers
                .iter()
                .filter(|b| !system_blocker(b))
                .cloned()
                .collect();
            if kept.len() != t.blockers.len() {
                t.blockers = kept.clone();
                blockers = Some(kept);
            }
        }
        if to != t.state {
            self.guard_graph_transition(&t, to, actor, session, &t.blockers)
                .await?;
        }
        if to != t.state
            && let Err(why) = Self::guard_with(&t, to, actor, &t.blockers, root_theuth)
        {
            let allowed: Vec<_> = Self::allowed_moves_with(&t, actor, root_theuth)
                .into_iter()
                .map(TaskState::as_str)
                .collect();
            return Err(format!(
                "{} → {} is not allowed ({why}); from {} you may move to: {}",
                t.state.as_str(),
                to.as_str(),
                t.state.as_str(),
                if allowed.is_empty() {
                    "nothing".to_owned()
                } else {
                    allowed.join(", ")
                }
            ));
        }
        let t = self
            .update(
                id,
                TaskPatch {
                    state: Some(to),
                    blockers,
                    done_because,
                    ..Default::default()
                },
                actor,
                session,
            )
            .await?;
        if let Some(n) = note.map(str::trim).filter(|n| !n.is_empty()) {
            self.comment(id, n, false, actor, session).await?;
        }
        if let Some((n, label)) = next_move {
            self.say(&t, actor, &format!("**next** ({}) {label}", n + 1))
                .await;
            self.wake(&t, &t.owner, WakeReason::Answer, actor).await;
        }
        Ok(t)
    }

    /// `task_reassign` (70 DESK-PROTOCOL 1, the fit check): the owner (or the
    /// user) hands a `todo`/`doing`/`blocked` task to `to`; a checkout is
    /// released and the task returns to `todo` (or stays `blocked`), the
    /// thread says `reassigned to <to>: <why>`, and `to` is woken `reassigned`.
    pub async fn reassign(
        &mut self,
        id: &TaskId,
        to: Owner,
        why: &str,
        actor: &str,
        session: Option<&str>,
    ) -> R<Task> {
        let mut t = self.load(id).await?;
        let canonical_id = t.id.clone();
        let id = &canonical_id;
        tools::project_gate::check_not_archived(t.project.as_deref())?;
        self.check_home(actor, &t)?;
        let why = why.trim();
        if why.is_empty() {
            return Err("reassign says why (the fit)".into());
        }
        // 243 D9: on a graph task, `task_reassign` is allowed only to another eligible holder of
        // the current stage's role (same stage); anything else is refused.
        if t.graph.is_some() {
            if !matches!(
                t.state,
                TaskState::Todo | TaskState::Doing | TaskState::Review | TaskState::Blocked
            ) {
                return Err(format!("a {} task is not reassigned", t.state.as_str()));
            }
            return self.reassign_graph(&mut t, to, why, actor, session).await;
        }
        if !acts_for(actor, &t.owner) {
            return Err(format!(
                "only the owner ({}) or the user reassigns",
                t.owner
            ));
        }
        if !matches!(
            t.state,
            TaskState::Todo | TaskState::Doing | TaskState::Blocked
        ) {
            return Err(format!("a {} task is not reassigned", t.state.as_str()));
        }
        if to == t.owner {
            return Err(format!("{to} already owns it"));
        }
        self.charge(actor, session, &t).await?;
        self.check_epoch(session, &t).await?;
        let before = t.clone();
        t.owner = to.clone();
        t.checkout = None;
        if t.state == TaskState::Doing {
            t.state = TaskState::Todo;
        }
        if t.reviewer.as_ref() == Some(&to) {
            t.reviewer = Some(match &to {
                Owner::Agent(a) => self.manager_of(a),
                _ => Owner::User,
            });
        }
        t.updated_ms = self.now();
        t.no_progress_count = 0;
        t.next_wake_after_ms = None;
        if let Some(agent) = actor.strip_prefix("agent:")
            && self.take_delivered(agent, id, session).is_some()
        {
            self.complete_wake(&mut t, agent, false).await?;
        }
        self.save(&t).await?;
        if before.state == TaskState::Done || t.state == TaskState::Done {
            self.invalidate_cost_owner(&before.owner);
            self.invalidate_cost_owner(&t.owner);
        }
        self.event(
            &t,
            actor,
            session,
            "owner",
            Some(before.owner.to_string()),
            Some(to.to_string()),
        )
        .await;
        if t.state != before.state {
            if before.state == TaskState::Doing {
                self.note_left_doing(&before).await;
            }
            self.event(
                &t,
                actor,
                session,
                "state",
                Some(before.state.as_str().into()),
                Some(t.state.as_str().into()),
            )
            .await;
        }
        if t.reviewer != before.reviewer {
            self.event(
                &t,
                actor,
                session,
                "reviewer",
                before.reviewer.as_ref().map(ToString::to_string),
                t.reviewer.as_ref().map(ToString::to_string),
            )
            .await;
        }
        self.say(&t, actor, &format!("reassigned to {to}: {why}"))
            .await;
        if t.state != TaskState::Blocked {
            self.wake(&t, &to, WakeReason::Reassigned, actor).await;
        }
        self.with_blocks(t).await
    }

    /// 182 D10 `task_move_home`: the task lives on `to` from now on — its
    /// checkout (if any) is fenced (`orphaned`, `epoch + 1`: the old session
    /// is superseded) unless its session moved along (`how.session_moved`, S4:
    /// it keeps the checkout there), and its owner is woken `reassigned` there.
    /// `to` must be this engine or a connected one (`reachable`) whose roster
    /// has the owner and an agent reviewer (182 D8; theuth is everywhere). The
    /// user moves from any engine; an agent (S6) only a task it acts for — its
    /// own or a report's — from the engine that works it, under the write cap.
    /// Applied here, so a move off an offline home lands at once and
    /// replicates when it returns. `how.check_only`: the checks alone.
    pub async fn move_home(
        &mut self,
        id: &TaskId,
        to: &str,
        actor: &str,
        reachable: Option<&HashSet<String>>,
        how: MoveHow<'_>,
    ) -> R<Task> {
        let mut t = self.load(id).await?;
        if matches!(t.state, TaskState::Done | TaskState::Cancelled) {
            return Err(format!("task is {}", t.state.as_str()));
        }
        let name = self.engine_name(to);
        if t.home.as_deref() == Some(to) {
            return Err(format!("task {} already lives on {name}", short(&t.id)));
        }
        if !is_user(actor) && actor != "system" {
            let agent = actor.strip_prefix("agent:").unwrap_or(actor);
            if !self.works(&t) || !(acts_for(actor, &t.owner) || self.in_line(agent, &t.owner)) {
                return Err(format!(
                    "only the user, or its owner or the owner's manager on the engine it lives on, moves task {}",
                    short(&t.id)
                ));
            }
            if !how.check_only {
                self.charge(actor, how.session, &t).await?;
            }
        }
        if to != self.engine && !reachable.is_some_and(|r| r.contains(to)) {
            return Err(format!("{name} is offline"));
        }
        for (who, role) in [
            (Some(&t.owner), ""),
            (t.reviewer.as_ref(), ", the reviewer"),
        ] {
            if let Some(agent) = who.and_then(agent_name)
                && agent != UNCAPPED_AGENT
                && !self.agent_on(agent, to).await
            {
                return Err(format!("{name} — no {agent} agent there{role}"));
            }
        }
        if how.check_only {
            return Ok(t);
        }
        let before = t.home.replace(to.to_owned());
        if let Some(c) = t.checkout.as_mut()
            && !c.orphaned
        {
            if how.session_moved {
                c.engine = to.to_owned();
            } else {
                c.orphaned = true;
                c.epoch += 1;
            }
        }
        t.updated_ms = self.now();
        self.save(&t).await?;
        // 184 §4.8: the thread follows its task.
        if let Some(doc) = t.thread.as_deref() {
            self.thread.set_home(doc, to).await;
        }
        // Delivered to the old home's desks: not delivered again here (the move's
        // `reassigned` wake below is the new home's), and no claim holds its agent busy.
        self.store.drop_claimed_wakes(&t.id).await.map_err(db)?;
        let from = before
            .as_deref()
            .map_or_else(|| "the hub".to_owned(), |h| self.engine_name(h));
        self.event(
            &t,
            actor,
            None,
            "home",
            Some(from.clone()),
            Some(name.clone()),
        )
        .await;
        self.say(&t, actor, &format!("moved from {from} to {name}"))
            .await;
        // A session that moved along keeps working it; nobody new is woken.
        if !how.session_moved {
            self.wake(&t, &t.owner, WakeReason::Reassigned, actor).await;
        }
        tracing::info!(task = %t.id, from, to = %name, %actor, "182: task moved");
        self.with_blocks(t).await
    }

    /// 182 D8: `engine`'s roster has `agent`.
    async fn agent_on(&self, agent: &str, engine: &str) -> bool {
        match &self.router {
            Some(r) if engine == self.engine => r.has_agent(agent) == Some(true),
            Some(r) => r.engines_with(agent).await.iter().any(|e| e == engine),
            None => false,
        }
    }

    /// 182 D9: the paired engines as the mesh sees them (`(id, name,
    /// reachable)`): names for refusal texts, and the clock of each one
    /// unreachable starts at the first sight (the orphan sweep's clock).
    pub fn note_peers(&mut self, peers: &[(String, String, bool)]) {
        let now = self.now();
        for (id, name, up) in peers {
            let name = match name.is_empty() {
                true => id.get(..8).unwrap_or(id).to_owned(),
                false => name.clone(),
            };
            self.names.insert(id.clone(), name);
            if *up {
                self.unreachable_since.remove(id);
            } else {
                self.unreachable_since.entry(id.clone()).or_insert(now);
            }
        }
    }

    /// 182 D9: every paired engine unreachable for `home_offline_ask_secs`
    /// with tasks waiting on it — agent-owned tasks homed there in `todo` or
    /// `doing`, or `blocked` with a wake pending. Nothing moves on its own.
    /// S3: a home that is neither this engine nor a paired one is an unknown
    /// machine — listed the same way, its clock from the first sight.
    pub async fn homes_offline(
        &mut self,
        peers: &[(String, String, bool)],
    ) -> R<Vec<crate::HomeOffline>> {
        self.note_peers(peers);
        let now = self.now();
        let wait_ms = self.cfg.home_offline_ask_secs * 1000;
        let waiting = self.waiting_on().await?;
        for h in waiting.iter().filter_map(|t| t.home.as_ref()) {
            if *h != self.engine && !peers.iter().any(|(id, _, _)| id == h) {
                self.unreachable_since.entry(h.clone()).or_insert(now);
            }
        }
        let mut out = Vec::new();
        for (engine, since_ms) in &self.unreachable_since {
            let name = match peers.iter().find(|(id, _, _)| id == engine) {
                Some((_, _, true)) => continue,
                Some(_) => self.engine_name(engine),
                None => format!("an unknown machine ({})", engine.get(..8).unwrap_or(engine)),
            };
            if now.saturating_sub(*since_ms) < wait_ms {
                continue;
            }
            let tasks: Vec<Task> = waiting
                .iter()
                .filter(|t| t.home.as_ref() == Some(engine))
                .cloned()
                .collect();
            if !tasks.is_empty() {
                out.push(crate::HomeOffline {
                    engine: engine.clone(),
                    name,
                    since_ms: *since_ms,
                    tasks,
                });
            }
        }
        out.sort_by_key(|h| h.since_ms);
        Ok(out)
    }

    /// 182 D9: tasks that wait for their home engine — agent-owned, in
    /// `todo` or `doing`, or `blocked` with a wake pending.
    async fn waiting_on(&self) -> R<Vec<Task>> {
        let wakes = self.store.wakes().await.map_err(db)?;
        let mut tasks = self.store.list(&TaskFilter::default()).await.map_err(db)?;
        tasks.retain(|t| {
            t.home.is_some()
                && agent_name(&t.owner).is_some()
                && match t.state {
                    TaskState::Todo | TaskState::Doing => true,
                    TaskState::Blocked => wakes.iter().any(|w| w.task.as_ref() == Some(&t.id)),
                    _ => false,
                }
        });
        Ok(tasks)
    }

    /// 182 D9 "Move them to <this engine>": every task waiting on `from`
    /// moved to `to` ([`Self::move_home`]); the ones that cannot (no such
    /// agent there) are named with the reason.
    pub async fn move_waiting(
        &mut self,
        from: &str,
        to: &str,
        actor: &str,
        reachable: Option<&HashSet<String>>,
    ) -> R<crate::MovedHome> {
        let mut out = crate::MovedHome::default();
        for t in self.waiting_on().await? {
            if t.home.as_deref() != Some(from) {
                continue;
            }
            match self
                .move_home(&t.id, to, actor, reachable, MoveHow::default())
                .await
            {
                Ok(_) => out.moved.push(t.id),
                Err(e) => out.refused.push(format!("{}: {e}", t.title)),
            }
        }
        Ok(out)
    }

    /// `task_checkout`: `todo`/`blocked`/unheld `doing` → `doing` under
    /// `session` on this engine, `epoch + 1`. Re-checking out from the same
    /// session on the same engine while `doing` is idempotent (no epoch bump,
    /// no state change, no new thread entry). A checkout held by another
    /// session is `conflict`.
    /// 182 D3: only the engine that works the task checks it out; a legacy
    /// row checked out by the lease holder is homed here from then on.
    pub async fn checkout(&self, id: &TaskId, session: &str, actor: &str) -> R<Task> {
        self.checkout_with_transfer(id, session, actor)
            .await
            .map(|(t, _)| t)
    }

    /// Like [`Self::checkout`], also returning a [`CheckoutTransfer`] when the
    /// checkout moved from an earlier session to `session` and the task's last
    /// disposition names a continuing child (`continuing:session:<child>`).
    pub async fn checkout_with_transfer(
        &self,
        id: &TaskId,
        session: &str,
        actor: &str,
    ) -> R<(Task, Option<CheckoutTransfer>)> {
        let mut t = self.load(id).await?;
        let canonical_id = t.id.clone();
        let _id = &canonical_id;
        tools::project_gate::check_not_archived(t.project.as_deref())?;
        if !acts_for(actor, &t.owner) {
            return Err(format!("not the owner ({})", t.owner));
        }
        if !self.works(&t) {
            return Err(self.lives_elsewhere(&t));
        }
        if !is_user(actor) && !(self.synced)() {
            return Err(NOT_SYNCED.to_owned());
        }
        match (t.state, &t.checkout) {
            // 182 M2c: a checkout of an engine the task moved away from never holds.
            (TaskState::Doing, Some(c)) if !fenced(&t, c) => {
                if c.session == session && c.engine == self.engine {
                    return Ok((self.with_blocks(t).await?, None));
                }
                return Err(format!(
                    "conflict: checked out by {} on {} (epoch {})",
                    c.session, c.engine, c.epoch
                ));
            }
            (TaskState::Todo | TaskState::Blocked | TaskState::Doing, _) => {}
            (s, _) => return Err(format!("task is {}", s.as_str())),
        }
        if t.state == TaskState::Blocked && !t.blockers.is_empty() {
            return Err(format!("still blocked on {}", t.blockers.join(", ")));
        }
        if t.home.is_none() && self.homed {
            t.home = Some(self.engine.clone());
        }
        let now = self.now();
        let prev = t.checkout.take();
        // Inspect the previous holder's checkout episode BEFORE recording the
        // new checkout event, so earlier episodes never carry over (N2) and
        // only dispositions written by `old.session` match (B4).
        let transfer = if let Some(old) = prev.as_ref().filter(|old| old.session != session)
            && let Some(child) =
                continuing_child_for_episode(&self.store, &t.id, &old.session).await?
        {
            Some(CheckoutTransfer {
                old_session: old.session.clone(),
                new_session: session.to_owned(),
                child,
            })
        } else {
            None
        };
        let c = Checkout {
            session: session.to_owned(),
            engine: self.engine.clone(),
            epoch: prev.as_ref().map_or(0, |c| c.epoch) + 1,
            progress_at_ms: now,
            orphaned: false,
            taken: false,
        };
        let before = t.state;
        t.checkout = Some(c.clone());
        t.state = TaskState::Doing;
        if before != TaskState::Doing {
            // Moving into `doing` (initial checkout, not an orphaned-checkout restart) resets retries.
            t.no_progress_count = 0;
            t.next_wake_after_ms = None;
        }
        t.updated_ms = now;
        self.save(&t).await?;
        self.event(
            &t,
            actor,
            Some(session),
            "checkout",
            prev.as_ref().map(checkout_text),
            Some(checkout_text(&c)),
        )
        .await;
        if before != TaskState::Doing {
            self.event(
                &t,
                actor,
                Some(session),
                "state",
                Some(before.as_str().into()),
                Some("doing".into()),
            )
            .await;
        }
        Ok((self.with_blocks(t).await?, transfer))
    }

    /// `task_comment` / `task_note`: a block in the thread. A comment wakes
    /// the owner (and the reviewer under review) unless they wrote it, plus
    /// every agent explicitly mentioned as `@name` (only `@name` wakes an
    /// agent); a human comment clears the back-off. A progress note bumps
    /// `checkout.progress_at` and wakes nobody.
    pub async fn comment(
        &self,
        id: &TaskId,
        text: &str,
        progress: bool,
        actor: &str,
        session: Option<&str>,
    ) -> R<()> {
        let mut t = self.load(id).await?;
        tools::project_gate::check_not_archived(t.project.as_deref())?;
        self.check_home(actor, &t)?;
        // 99 D3: notes are free — a desk woken by a mention must be able to answer.
        self.check_epoch(session, &t).await?;
        let now = self.now();
        let mut dirty = false;
        if progress {
            self.say_at_kind(
                &t,
                actor,
                "note",
                now,
                text,
                &format!("_progress note_\n\n{text}"),
            )
            .await;
            if let Some(c) = &mut t.checkout
                && session.is_some_and(|s| s == c.session)
            {
                c.progress_at_ms = now;
                dirty = true;
            }
        } else {
            self.say_at_kind(&t, actor, "comment", now, text, text)
                .await;
            if is_user(actor) && (t.no_progress_count > 0 || t.next_wake_after_ms.is_some()) {
                t.no_progress_count = 0;
                t.next_wake_after_ms = None;
                dirty = true;
            }
        }
        if dirty {
            self.save(&t).await?;
        }
        let first = text
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(80)
            .collect::<String>();
        let field = if progress { "note" } else { "comment" };
        if let Err(e) = self
            .store
            .add_event(
                &t.id,
                &TaskEvent {
                    at_ms: now,
                    actor: actor.to_owned(),
                    session: session.map(str::to_owned),
                    field: field.to_owned(),
                    before: None,
                    after: Some(first),
                },
            )
            .await
        {
            tracing::error!(task = %t.id, "event not recorded: {e:#}");
        }
        self.changed(&t, TaskChangeKind::Commented);
        if progress {
            return Ok(());
        }
        let mut woken: HashSet<String> = HashSet::new();
        if actor != t.owner.to_string()
            && let Some(a) = agent_name(&t.owner)
        {
            woken.insert(a.to_owned());
            self.wake(&t, &t.owner, WakeReason::Comment, actor).await;
        }
        if t.state == TaskState::Review
            && let Some(r) = &t.reviewer
            && actor != r.to_string()
            && let Some(a) = agent_name(r)
            && woken.insert(a.to_owned())
        {
            self.wake(&t, r, WakeReason::Comment, actor).await;
        }
        // Explicit `@name` mentions: only `@name` wakes an agent.
        if let Some(router) = &self.router {
            let me = actor.strip_prefix("agent:").unwrap_or("");
            for a in mentioned_agents(text, &router.agents()) {
                if !a.eq_ignore_ascii_case(me) && woken.insert(a.clone()) {
                    self.wake(&t, &Owner::Agent(a), WakeReason::Mention, actor)
                        .await;
                }
            }
        }
        Ok(())
    }

    /// `task_place`: record theuth's answer (67 §8) and its reason.
    pub async fn place(
        &mut self,
        id: &TaskId,
        where_: Option<String>,
        harness: Option<String>,
        reason: &str,
        actor: &str,
        session: Option<&str>,
    ) -> R<Task> {
        let patch = TaskPatch {
            where_,
            harness,
            ..Default::default()
        };
        let t = self.update(id, patch, actor, session).await?;
        self.say(
            &t,
            actor,
            &format!(
                "placed on `{}` / `{}`: {reason}",
                t.where_.as_deref().unwrap_or("?"),
                t.harness.as_deref().unwrap_or("?")
            ),
        )
        .await;
        Ok(t)
    }

    /// A chat message into a task's thread (67 §4.6): a comment by `actor`
    /// and a `mention` wake for the owner.
    pub async fn mention(&self, id: &TaskId, text: &str, actor: &str) -> R<()> {
        let t = self.load(id).await?;
        self.say_at_kind(&t, actor, "comment", self.now(), text, text)
            .await;
        self.wake(&t, &t.owner, WakeReason::Mention, actor).await;
        self.changed(&t, TaskChangeKind::Commented);
        Ok(())
    }

    /// `escalate` (67 §11, 101, 103): the question in the thread, `blocked: decision:<id>`,
    /// the **caller's** manager woken (`answer`). When the manager is the user
    /// the request needs a `summary` and a `board` with the decision skeleton
    /// (D1, R1, R2) and nothing is written without them; with a summary, board,
    /// pointers, recommendation or items (any audience) the request is stored as
    /// the `decision:<id>` packet and the thread block is its markdown (D3).
    /// 103 F1: when the task is already blocked on a decision somebody else
    /// raised (the newest such packet is the parent) every field the caller
    /// left empty — `question` (`""`), `summary`, `board`, `options` (with
    /// `recommended`), `pointers`, `items` — is inherited from it, D1 is judged
    /// on the merged packet, and the thread block's second line says
    /// `forwarded from <parent> by <actor>`. Returns the decision and the
    /// manager; `Owner::User` means the actor handler asks the user. The user
    /// has nobody to escalate to.
    pub async fn escalate(
        &mut self,
        id: &TaskId,
        mut ask: packet::Ask,
        actor: &str,
        session: Option<&str>,
    ) -> R<(String, Owner)> {
        let manager = match actor.strip_prefix("agent:") {
            Some(a) => self.manager_of(a),
            None if is_user(actor) => return Err("you are the top of the line; decide it".into()),
            None => {
                return Err(format!(
                    "only an agent can escalate a decision (caller: {actor})"
                ));
            }
        };
        let t = self.load(id).await?;
        let canonical_id = t.id.clone();
        let id = &canonical_id;
        tools::project_gate::check_not_archived(t.project.as_deref())?;
        let mut parent = None;
        for b in t
            .blockers
            .iter()
            .rev()
            .filter(|b| b.starts_with("decision:"))
        {
            let Some(p) = self.store.packet(b).await.map_err(db)? else {
                continue;
            };
            if p.by == actor {
                // 132 D5: dedupe before you file — nothing is written.
                if p.to.as_deref() == Some("user") {
                    return Err(already_waiting(&p.key));
                }
            } else if parent.is_none() {
                parent = Some(p);
            }
        }
        if let Some(par) = &parent {
            if ask.question.trim().is_empty() {
                ask.question = par.question.clone().unwrap_or_default();
            }
            if ask.summary.as_deref().is_none_or(|s| s.trim().is_empty()) {
                ask.summary = Some(par.summary.clone()).filter(|s| !s.trim().is_empty());
            }
            if ask.board.is_none() {
                ask.board = par.board.clone();
            }
            if ask.options.is_empty() {
                ask.options = par.options.clone();
                if ask.recommended.is_none() {
                    ask.recommended = par.recommended;
                }
            }
            if ask.pointers.is_empty() {
                ask.pointers = par.pointers.clone();
            }
            if ask.items.is_empty() {
                ask.items = par.items.clone();
            }
            if ask.if_wrong.as_deref().is_none_or(|w| w.trim().is_empty()) {
                ask.if_wrong = par.if_wrong.clone();
            }
            if ask.if_yes.as_deref().is_none_or(|w| w.trim().is_empty()) {
                ask.if_yes = par.if_yes.clone();
            }
            if ask.if_no.as_deref().is_none_or(|w| w.trim().is_empty()) {
                ask.if_no = par.if_no.clone();
            }
        }
        let decision = format!("decision:{}", uuid::Uuid::now_v7());
        let packet_wanted = parent.is_some()
            || ask.summary.is_some()
            || ask.board.is_some()
            || !ask.pointers.is_empty()
            || ask.recommendation.is_some()
            || !ask.items.is_empty();
        let p = packet::Packet {
            key: decision.clone(),
            task: id.clone(),
            kind: packet::PacketKind::Decision,
            by: actor.to_owned(),
            at_ms: self.now(),
            question: Some(ask.question),
            summary: ask.summary.unwrap_or_default(),
            board: ask.board,
            options: ask.options,
            recommended: ask.recommended,
            pointers: ask.pointers,
            checks: vec![],
            recommendation: ask.recommendation,
            items: ask.items,
            to: Some(manager.to_string()),
            if_wrong: ask
                .if_wrong
                .map(|w| w.trim().to_owned())
                .filter(|w| !w.is_empty()),
            if_yes: ask
                .if_yes
                .map(|w| w.trim().to_owned())
                .filter(|w| !w.is_empty()),
            if_no: ask
                .if_no
                .map(|w| w.trim().to_owned())
                .filter(|w| !w.is_empty()),
            left_to_agent_ms: None,
        };
        if manager == Owner::User {
            packet::require_for_user(&p)?;
            self.check_board(p.kind, p.board.as_deref().unwrap_or_default())
                .await?;
        }
        packet::validate(&p)?;
        if manager == Owner::User || packet_wanted {
            self.store.put_packet(&p).await.map_err(db)?;
        }
        let mut text = packet::thread_markdown(&p);
        if let Some(par) = &parent {
            let eol = text.find('\n').unwrap_or(text.len());
            text.insert_str(eol, &format!("\nforwarded from {} by {actor}", par.key));
        }
        text.push_str(&format!(
            "\n\nManager: answer with `decide {{ task, decision: \"{decision}\", answer }}`, or `escalate` the same task further."
        ));
        self.say(&t, actor, &text).await;
        let mut blockers = t.blockers.clone();
        blockers.push(decision.clone());
        let state = if matches!(t.state, TaskState::Doing | TaskState::Todo) {
            Some(TaskState::Blocked)
        } else {
            None
        };
        self.update(
            id,
            TaskPatch {
                blockers: Some(blockers),
                state,
                ..Default::default()
            },
            actor,
            session,
        )
        .await?;
        self.wake(&t, &manager, WakeReason::Answer, actor).await;
        Ok((decision, manager))
    }

    /// Who reviews `t` if it goes to review now: `reviewer` when given, else
    /// the task's; a desk naming itself without a `done_when` gets its
    /// manager (as [`Self::update`] resolves it); nobody named → the owner's
    /// manager (the user owns a task → the user).
    pub fn effective_reviewer(&self, t: &Task, reviewer: Option<&Owner>) -> Owner {
        let named = reviewer.or(t.reviewer.as_ref());
        match (&t.owner, named) {
            (Owner::Agent(a), None) => self.manager_of(a),
            (Owner::Agent(a), Some(r)) if *r == t.owner && t.done_when.is_none() => {
                self.manager_of(a)
            }
            (_, Some(r)) => r.clone(),
            (owner, None) => owner.clone(),
        }
    }

    /// A hand-over to review (101 D3): the `review:<task>` packet stored
    /// (the latest replaces) and its `**review requested**` block in the thread.
    /// 132 D3: `options` are the next moves after approval (≤ 4, one `recommended`).
    pub async fn review_packet(&self, m: crate::ReviewPacket) -> R<packet::Packet> {
        let t = self.load(&m.id).await?;
        let id = &t.id;
        let p = packet::Packet {
            key: packet::review_key(id),
            task: id.clone(),
            kind: packet::PacketKind::Review,
            by: m.actor.clone(),
            at_ms: self.now(),
            question: None,
            summary: m.summary,
            board: m.board,
            options: m.options,
            recommended: m.recommended,
            pointers: m.pointers,
            checks: m.checks,
            recommendation: None,
            items: vec![],
            to: Some(self.effective_reviewer(&t, None).to_string()),
            if_wrong: m.if_wrong,
            if_yes: None,
            if_no: None,
            left_to_agent_ms: None,
        };
        packet::validate(&p)?;
        self.store.put_packet(&p).await.map_err(db)?;
        self.say(&t, &m.actor, &packet::thread_markdown(&p)).await;
        Ok(p)
    }

    /// 101 R2: `board` exists, is a board, and its first `##` sections are the
    /// skeleton of `kind` ([`packet::check_board`]). Run for the user audience
    /// before any write.
    pub async fn check_board(&self, kind: packet::PacketKind, board: &str) -> R<()> {
        let Some(d) = self.thread.headings(board).await? else {
            return Err(format!("board `{board}` does not exist"));
        };
        if d.kind != document::DocKind::Board {
            return Err(format!(
                "`{board}` is a {}, not a board (create it with doc_create(kind=\"board\"))",
                d.kind
            ));
        }
        packet::check_board(kind, &d.headings).map_err(|e| format!("board `{board}`: {e}"))
    }

    /// One packet by key.
    pub async fn packet(&self, key: &str) -> R<Option<packet::Packet>> {
        self.store.packet(key).await.map_err(db)
    }

    /// Every packet of `tasks`, newest first.
    pub async fn packets_for(&self, tasks: &[TaskId]) -> R<Vec<packet::Packet>> {
        self.store.packets_for(tasks).await.map_err(db)
    }

    /// 132 D5: decisions and reviews addressed to the user on tasks in
    /// `actor`'s reporting line (every task for the user), oldest first. A
    /// decision waits while its key is among the task's blockers; a review
    /// while the task is in `review`.
    pub async fn waiting_on_user(&mut self, actor: &str) -> R<Vec<Waiting>> {
        let agent = actor.strip_prefix("agent:");
        let mine: Vec<Task> = self
            .store
            .list(&TaskFilter::default())
            .await
            .map_err(db)?
            .into_iter()
            .filter(|t| !matches!(t.state, TaskState::Done | TaskState::Cancelled))
            .filter(|t| {
                is_user(actor)
                    || actor == "system"
                    || agent == Some(UNCAPPED_AGENT)
                    || agent.is_some_and(|a| self.in_line(a, &t.owner))
            })
            .collect();
        let ids: Vec<TaskId> = mine.iter().map(|t| t.id.clone()).collect();
        let mut out = Vec::new();
        for p in self.packets_for(&ids).await? {
            if p.to.as_deref() != Some("user") {
                continue;
            }
            let Some(t) = mine.iter().find(|t| t.id == p.task) else {
                continue;
            };
            let (pending, head) = match p.kind {
                packet::PacketKind::Decision => (
                    t.blockers.contains(&p.key),
                    packet::head_sentence(
                        p.question.as_deref().unwrap_or_default(),
                        packet::ROW_BUDGET,
                    ),
                ),
                packet::PacketKind::Review => (
                    t.state == TaskState::Review,
                    packet::head_sentence(&p.summary, packet::ROW_BUDGET),
                ),
            };
            if pending {
                out.push(Waiting {
                    task: t.id.clone(),
                    title: t.title.clone(),
                    kind: p.kind,
                    key: p.key,
                    since_ms: p.at_ms,
                    head,
                });
            }
        }
        out.sort_by_key(|w| w.since_ms);
        Ok(out)
    }

    /// `decide` (67 §11): the answer in the thread, the `decision:<id>` blocker
    /// dropped — the last blocker going re-wakes the owner (`answer`). 106 F-3:
    /// when the packet was raised by an agent other than the owner (a
    /// forwarding manager, 103 F1) that agent is woken `answer` too — the
    /// parent decision still blocks, so the owner wake alone never comes.
    pub async fn answer_decision(
        &mut self,
        decision: &str,
        answer: &str,
        actor: &str,
        session: Option<&str>,
    ) -> R<()> {
        // 243 D4: `role: user` stage decision packet (`approve` | `refuse`).
        if let Some((tid, stage_id)) = Self::parse_stage_decision_key(decision) {
            let t = self.load(&tid).await?;
            if t.graph.is_some() && t.stage.as_deref() == Some(stage_id.as_str()) {
                let Some(ud) = Self::parse_user_decision_answer(answer) else {
                    return Err(format!(
                        "stage decision `{decision}` expects `approve` or `refuse`, got {answer:?}"
                    ));
                };
                self.say(&t, actor, &format!("**decision** (`{decision}`): {answer}"))
                    .await;
                self.submit_user_decision(&tid, ud, Some(answer), actor, session)
                    .await?;
                return Ok(());
            }
        }
        let t = self
            .store
            .blocked_on(decision)
            .await
            .map_err(db)?
            .into_iter()
            .next()
            .ok_or_else(|| format!("no task is blocked on {decision}"))?;
        // The escalation's target answers it (the user, top of the line, may
        // answer any). Packet-less escalations went to the owner's manager;
        // pre-106 packets carry no target and stay open to any caller.
        if !is_user(actor) && actor != "system" {
            let target = match self.store.packet(decision).await.map_err(db)? {
                Some(p) => p.to,
                None => match &t.owner {
                    Owner::Agent(a) => Some(self.manager_of(a).to_string()),
                    other => Some(other.to_string()),
                },
            };
            if let Some(target) = target
                && target != actor
            {
                return Err(format!(
                    "{decision} was escalated to {target}; only they (or the user) can decide it (caller: {actor})"
                ));
            }
        }
        self.say(&t, actor, &format!("**decision** (`{decision}`): {answer}"))
            .await;
        let blockers = t
            .blockers
            .iter()
            .filter(|b| *b != decision)
            .cloned()
            .collect();
        self.update(
            &t.id,
            TaskPatch {
                blockers: Some(blockers),
                ..Default::default()
            },
            actor,
            session,
        )
        .await?;
        if let Ok(Some(p)) = self.store.packet(decision).await
            && let Ok(by @ Owner::Agent(_)) = p.by.parse::<Owner>()
            && by != t.owner
            && p.by != actor
        {
            self.wake(&t, &by, WakeReason::Answer, actor).await;
        }
        Ok(())
    }

    /// 207: the thread line, `Packet.left_to_agent_ms`, a `disposition` event `left_to_agent:<decision>`; then
    /// live → drop the blocker and, when none is left on a blocked task, `doing` under a live unfenced checkout
    /// else `todo`; parked → replace the blocker by `left:<decision>`, state unchanged. Never calls `wake`.
    pub async fn leave_decision(&mut self, decision: &str, actor: &str, live: bool) -> R<()> {
        let mut t = self
            .store
            .blocked_on(decision)
            .await
            .map_err(db)?
            .into_iter()
            .next()
            .ok_or_else(|| format!("no task is blocked on {decision}"))?;
        self.check_home(actor, &t)?;
        self.say(
            &t,
            actor,
            &format!(
                "**decision** (`{decision}`): left to the agent — the user did not decide; choose yourself"
            ),
        )
        .await;
        if let Some(mut p) = self.store.packet(decision).await.map_err(db)? {
            p.left_to_agent_ms = Some(self.now());
            self.store.put_packet(&p).await.map_err(db)?;
        }
        self.event(
            &t,
            actor,
            None,
            "disposition",
            None,
            Some(format!("left_to_agent:{decision}")),
        )
        .await;
        let before = t.blockers.join(", ");
        if live {
            t.blockers.retain(|b| b != decision);
        } else {
            for b in &mut t.blockers {
                if b.as_str() == decision {
                    *b = format!("{}{decision}", crate::LEFT_PREFIX);
                }
            }
        }
        t.updated_ms = self.now();
        self.save(&t).await?;
        self.event(
            &t,
            actor,
            None,
            "blockers",
            Some(before),
            Some(t.blockers.join(", ")),
        )
        .await;
        if live && t.state == TaskState::Blocked && t.blockers.is_empty() {
            self.resume(&mut t, actor).await?;
        }
        Ok(())
    }

    /// 207 E3: `decision` was left to the agent while it looked parked, but its
    /// `escalate` is only now waiting (the leave landed between `Escalate` and
    /// `AwaitDecision`): drop `left:<decision>` and, when no blocker is left,
    /// resume as a live leave does. `false` when no task carries it. Never wakes.
    pub async fn take_left_decision(&mut self, decision: &str) -> R<bool> {
        let left = format!("{}{decision}", crate::LEFT_PREFIX);
        let Some(mut t) = self
            .store
            .blocked_on(&left)
            .await
            .map_err(db)?
            .into_iter()
            .next()
        else {
            return Ok(false);
        };
        let before = t.blockers.join(", ");
        t.blockers.retain(|b| *b != left);
        t.updated_ms = self.now();
        self.save(&t).await?;
        self.event(
            &t,
            "system",
            None,
            "blockers",
            Some(before),
            Some(t.blockers.join(", ")),
        )
        .await;
        if t.state == TaskState::Blocked && t.blockers.is_empty() {
            self.resume(&mut t, "system").await?;
        }
        Ok(true)
    }

    // ---- wakes: dispatch, completion, back-off -------------------------------------

    /// One dispatch pass (67 §7.3): per agent with nothing claimed, one
    /// unclaimed wake whose task is not in back-off is claimed by the agent's
    /// desk and returned for delivery — 132 D4: the highest
    /// [`crate::rank::rank`] first, then `answer` / `blockers_resolved` before
    /// the rest, then the oldest. A wake whose reason has no purpose in its
    /// task's current state (STALE-WAKE-DESKS: a `review` wake on a task
    /// already `done`) is dropped here with a thread line, not dispatched —
    /// this is also the startup sweep over rows left by earlier builds.
    pub async fn dispatch(&mut self) -> R<Vec<Delivery>> {
        let now = self.now();
        let all = self.store.wakes().await.map_err(db)?;
        // 178 W7: counters outlive deliveries; a wake that left the table
        // (finished, completed, stale) takes its counter with it.
        self.retry.retain(|id, _| all.iter().any(|w| w.id == *id));
        self.usage_hold_until.retain(|_, &mut until| until > now);
        self.misplaced.retain(|id| all.iter().any(|w| w.id == *id));
        // 182 D3: only wakes of tasks this engine works; a peer's claims
        // (its desks serving its tasks) never make a local agent busy.
        // 179 D3: a paused agent's wakes stay in the table, unclaimed and
        // unattempted: no delivery, no back-off, no "held" line.
        // Usage-limit park: a desk parked until `resume_at` has its wakes
        // held until the clock passes `resume_at` so it is not re-woken into
        // the same exhausted quota window.
        let wakes: Vec<(Wake, Option<Task>)> = self
            .ours(all)
            .await?
            .into_iter()
            .filter(|(w, _)| !self.paused(&w.agent) && !self.usage_held(&w.agent, now))
            .collect();
        let mut active_claims: HashMap<&str, usize> = HashMap::new();
        let mut active_tasks: HashSet<(&str, &TaskId)> = HashSet::new();
        for (w, _) in &wakes {
            if w.claimed_by.is_some() {
                *active_claims.entry(w.agent.as_str()).or_default() += 1;
                if let Some(tid) = &w.task {
                    active_tasks.insert((w.agent.as_str(), tid));
                }
            }
        }
        let cap_of = |agent: &str| {
            self.router
                .as_ref()
                .map_or(1, |r| r.streams_cap(agent))
                .max(1)
        };
        // WAKE-LIVE-CHILD D3: say once, per blocking wake, that an agent's
        // newer wakes wait behind a claim its desk still holds.
        // ponytail: O(claimed × wakes) scan; the table holds a handful of rows.
        self.reported_busy.retain(|agent, _| {
            active_claims.get(agent.as_str()).copied().unwrap_or(0) >= cap_of(agent)
        });
        for (w, _) in wakes.iter().filter(|(w, _)| w.claimed_by.is_some()) {
            if active_claims.get(w.agent.as_str()).copied().unwrap_or(0) < cap_of(&w.agent) {
                continue;
            }
            let waiting = wakes
                .iter()
                .filter(|(x, _)| x.agent == w.agent && x.claimed_by.is_none())
                .count();
            if waiting == 0 || self.reported_busy.get(&w.agent) == Some(&w.id) {
                continue;
            }
            tracing::info!(
                agent = %w.agent,
                behind = %w.id,
                reason = w.reason.as_str(),
                task = ?w.task,
                claimed_by = ?w.claimed_by,
                waiting,
                "wakes held: desk still serving an earlier wake"
            );
            self.reported_busy.insert(w.agent.clone(), w.id.clone());
        }
        struct Candidate {
            key: (u32, bool),
            created_ms: u64,
            to_holder: bool,
            delivery: Delivery,
            absorbed: Vec<String>,
        }
        let mut candidates: HashMap<String, Vec<Candidate>> = HashMap::new();
        for (w, task) in &wakes {
            if w.claimed_by.is_some() {
                continue;
            }
            // 238 S4: a task with a claimed wake in flight never runs on a second stream.
            if let Some(tid) = &w.task
                && active_tasks.contains(&(w.agent.as_str(), tid))
            {
                continue;
            }
            // 238 S4: a wake for a task already checked out by a live session of
            // `w.agent` on this engine routes straight to that holder without
            // forking a new stream, so it bypasses the stream concurrency cap.
            let to_holder = task.as_ref().is_some_and(|t| {
                t.state == TaskState::Doing
                    && t.checkout.as_ref().is_some_and(|c| {
                        !fenced(t, c)
                            && c.engine == self.engine
                            && self
                                .router
                                .as_ref()
                                .and_then(|r| r.agent_for(&c.session))
                                .as_deref()
                                == Some(w.agent.as_str())
                    })
            });
            let in_flight = active_claims.get(w.agent.as_str()).copied().unwrap_or(0);
            if !to_holder && in_flight >= cap_of(&w.agent) {
                continue;
            }
            // 233 §6.2: tasks in archived projects are skipped by wake dispatch.
            if task
                .as_ref()
                .and_then(|t| t.project.as_deref())
                .is_some_and(tools::project_gate::is_project_archived)
            {
                continue;
            }
            if self
                .retry
                .get(&w.id)
                .is_some_and(|(_, not_before)| *not_before > now)
            {
                continue;
            }
            if let Some(id) = &w.task {
                let stale = match &task {
                    Some(t)
                        if Self::is_retry_capped(t)
                            && !matches!(
                                w.reason,
                                WakeReason::Comment | WakeReason::Mention | WakeReason::Answer
                            ) =>
                    {
                        Some("task parked on wake retry cap".to_owned())
                    }
                    Some(t) => (!w.reason.applies_to(t.state))
                        .then(|| format!("task is {}", t.state.as_str())),
                    None => Some("task is gone".to_owned()),
                };
                if let Some(why) = stale {
                    tracing::info!(agent = %w.agent, task = %id, reason = w.reason.as_str(), "wake dropped: stale ({why})");
                    if let Some(t) = &task {
                        self.say(
                            t,
                            "system",
                            &format!(
                                "wake `{}` for {} dropped: stale ({why})",
                                w.reason.as_str(),
                                w.agent
                            ),
                        )
                        .await;
                    }
                    self.store.finish_wake(&w.id).await.map_err(db)?;
                    continue;
                }
            }
            // 182 S1: an agent this engine's roster lacks never gets the wake
            // here — it waits, unclaimed, for a move to an engine that has the
            // agent; one thread line says so (Attention names the task too).
            let here = self
                .router
                .as_ref()
                .map_or(Some(true), |r| r.has_agent(&w.agent));
            // An invalid file here (an edit in flight): skip quietly, no note.
            if here.is_none() {
                continue;
            }
            if here == Some(false) {
                if let Some(t) = task
                    && self.misplaced.insert(w.id.clone())
                {
                    tracing::info!(agent = %w.agent, task = %t.id, "182: wake not delivered: no such agent here");
                    let here = self.engine_name(&self.engine);
                    self.say(
                        t,
                        "system",
                        &format!(
                            "{} isn't on {here}; this task waits until it is moved to a machine that has {} (Move to ▸)",
                            w.agent, w.agent
                        ),
                    )
                    .await;
                }
                continue;
            }
            if task
                .as_ref()
                .and_then(|t| t.next_wake_after_ms)
                .is_some_and(|after| after > now)
            {
                continue;
            }
            let key = (
                task.as_ref().map_or(Priority::Medium.weight(), |t| {
                    crate::rank::rank(t.priority, t.project.as_deref(), &self.cfg.project_order)
                }),
                matches!(w.reason, WakeReason::Answer | WakeReason::BlockersResolved),
            );
            candidates
                .entry(w.agent.clone())
                .or_default()
                .push(Candidate {
                    key,
                    created_ms: w.created_ms,
                    to_holder,
                    delivery: Delivery {
                        wake: w.clone(),
                        task: task.clone(),
                        comments: Vec::new(),
                    },
                    absorbed: Vec::new(),
                });
        }
        let mut out = Vec::new();
        for (agent, raw_list) in candidates {
            // Defense-in-depth coalescing for multiple unclaimed wakes on the same
            // `(agent, task)` (e.g. after `release_wake` or mesh replication):
            // absorb `Comment` / `Mention` chatter into a co-occurring wake on the
            // same `(agent, task)` (highest priority, oldest on tie) while keeping
            // distinct non-absorbable lifecycle wakes separate so no reason is lost.
            let mut by_task: HashMap<TaskId, usize> = HashMap::new();
            let mut groups: Vec<Vec<Candidate>> = Vec::with_capacity(raw_list.len());
            for cand in raw_list {
                if let Some(tid) = cand.delivery.wake.task.clone() {
                    if let Some(&idx) = by_task.get(&tid) {
                        groups[idx].push(cand);
                    } else {
                        by_task.insert(tid, groups.len());
                        groups.push(vec![cand]);
                    }
                } else {
                    groups.push(vec![cand]);
                }
            }
            let mut list: Vec<Candidate> = Vec::with_capacity(groups.len());
            for group in groups {
                if group.len() == 1 {
                    list.extend(group);
                    continue;
                }
                let mut lifecycle: Vec<Candidate> = Vec::new();
                let mut absorbable: Vec<Candidate> = Vec::new();
                for cand in group {
                    if cand.delivery.wake.reason.is_absorbable() {
                        absorbable.push(cand);
                    } else {
                        lifecycle.push(cand);
                    }
                }
                if !lifecycle.is_empty() {
                    if !absorbable.is_empty() {
                        let anchor_idx = lifecycle
                            .iter()
                            .enumerate()
                            .max_by(|(_, a), (_, b)| {
                                a.delivery
                                    .wake
                                    .reason
                                    .priority()
                                    .cmp(&b.delivery.wake.reason.priority())
                                    .then_with(|| b.created_ms.cmp(&a.created_ms))
                            })
                            .map(|(i, _)| i)
                            .unwrap_or(0);
                        let anchor = &mut lifecycle[anchor_idx];
                        for extra in absorbable {
                            anchor.delivery.wake.count = anchor
                                .delivery
                                .wake
                                .count
                                .saturating_add(extra.delivery.wake.count);
                            anchor.absorbed.push(extra.delivery.wake.id);
                        }
                    }
                    list.extend(lifecycle);
                } else if let Some((best_idx, _)) =
                    absorbable.iter().enumerate().max_by(|(_, a), (_, b)| {
                        a.delivery
                            .wake
                            .reason
                            .priority()
                            .cmp(&b.delivery.wake.reason.priority())
                            .then_with(|| b.created_ms.cmp(&a.created_ms))
                    })
                {
                    let mut winner = absorbable.swap_remove(best_idx);
                    for extra in absorbable {
                        winner.delivery.wake.count = winner
                            .delivery
                            .wake
                            .count
                            .saturating_add(extra.delivery.wake.count);
                        winner.absorbed.push(extra.delivery.wake.id);
                    }
                    list.push(winner);
                }
            }
            list.sort_by(|a, b| {
                b.key
                    .cmp(&a.key)
                    .then_with(|| a.created_ms.cmp(&b.created_ms))
            });
            let cap = cap_of(&agent);
            let in_flight = active_claims.get(agent.as_str()).copied().unwrap_or(0);
            let mut picked_slots = 0usize;
            let mut picked_for_agent = 0usize;
            let mut picked_tasks: HashSet<TaskId> = HashSet::new();
            for cand in list {
                if let Some(tid) = &cand.delivery.wake.task
                    && picked_tasks.contains(tid)
                {
                    continue;
                }
                if !cand.to_holder {
                    if in_flight + picked_slots >= cap {
                        continue;
                    }
                    picked_slots += 1;
                }
                if let Some(tid) = &cand.delivery.wake.task {
                    picked_tasks.insert(tid.clone());
                }
                let absorbed = cand.absorbed;
                let mut d = cand.delivery;
                let use_desk = in_flight == 0 && picked_for_agent == 0 && !cand.to_holder;
                picked_for_agent += 1;
                let claim = if use_desk {
                    self.router
                        .as_ref()
                        .and_then(|r| r.desk_for(&d.wake.agent))
                        .unwrap_or_else(|| DISPATCHING.to_owned())
                } else {
                    DISPATCHING.to_owned()
                };
                self.store
                    .claim(&d.wake.id, Some(&claim), now)
                    .await
                    .map_err(db)?;
                for old_id in absorbed {
                    self.retry.remove(&old_id);
                    self.misplaced.remove(&old_id);
                    self.store.finish_wake(&old_id).await.map_err(db)?;
                }
                d.wake.claimed_by = Some(claim.clone());
                if let Some(t) = &d.task {
                    let latest_id = self.store.latest_thread_entry_id(&t.id).await.map_err(db)?;
                    let cursor = self
                        .store
                        .wake_cursor(&d.wake.agent, &t.id)
                        .await
                        .map_err(db)?;
                    let self_actor = format!("agent:{}", d.wake.agent);
                    let rows = self
                        .store
                        .comments_since(&t.id, cursor, &self_actor)
                        .await
                        .map_err(db)?;
                    let thread_cursor = rows
                        .last()
                        .map_or(latest_id, |(id, _)| (*id).max(latest_id));
                    d.comments = rows.into_iter().map(|(_, c)| c).collect();
                    self.delivered.insert(
                        d.wake.id.clone(),
                        DeliveredWake {
                            agent: d.wake.agent.clone(),
                            task: t.id.clone(),
                            session: (claim != DISPATCHING).then_some(claim),
                            updated_ms: t.updated_ms,
                            thread_cursor,
                        },
                    );
                }
                out.push(d);
            }
        }
        Ok(out)
    }

    /// 182 D3: the wakes this engine works, each with its task — homed here,
    /// or (a legacy row, a task-less wake) while it holds the lease; a wake
    /// whose task has not replicated here is nobody's for an hour (then the
    /// holder drops it as gone). Oldest first, as [`Store::wakes`].
    async fn ours(&self, wakes: Vec<Wake>) -> R<Vec<(Wake, Option<Task>)>> {
        let mut tasks: HashMap<TaskId, Option<Task>> = HashMap::new();
        let mut out = Vec::with_capacity(wakes.len());
        for w in wakes {
            let task = match &w.task {
                Some(id) => match tasks.get(id) {
                    Some(t) => t.clone(),
                    None => {
                        let t = self.store.get(id).await.map_err(db)?;
                        tasks.insert(id.clone(), t.clone());
                        t
                    }
                },
                None => None,
            };
            let works = match (&w.task, &task) {
                (_, Some(t)) => self.works(t),
                // 182 S2: a task not replicated here yet is its home's to work;
                // the lease holder drops the wake as gone only after an hour.
                // ponytail: fixed hour, far past any replication lag seen.
                (Some(_), None) => {
                    (self.lease)() && self.now().saturating_sub(w.created_ms) >= 3_600_000
                }
                (None, None) => (self.lease)(),
            };
            if works {
                out.push((w, task));
            }
        }
        Ok(out)
    }

    /// Delivery returned: fix the placeholder claim to the concrete session
    /// (forked stream, checked-out holder, or newly opened desk).
    /// 178 W7: the wake's retry counter stays until [`Self::finish_wake`], so
    /// a desk whose turns keep failing backs off doubling across deliveries.
    pub async fn delivered(&mut self, wake: &Wake, session: Option<&str>) -> R<()> {
        let target = session.map(str::to_owned).or_else(|| {
            (wake.claimed_by.as_deref() == Some(DISPATCHING))
                .then(|| self.router.as_ref().and_then(|r| r.desk_for(&wake.agent)))
                .flatten()
        });
        if let Some(s) = target {
            if wake.claimed_by.as_deref() != Some(s.as_str()) {
                self.store
                    .claim(&wake.id, Some(&s), self.now())
                    .await
                    .map_err(db)?;
            }
            if let Some(entry) = self.delivered.get_mut(&wake.id) {
                entry.session = Some(s);
            }
        }
        if let Some(entry) = self.delivered.get(&wake.id) {
            let agent = entry.agent.clone();
            let task = entry.task.clone();
            let cursor = entry.thread_cursor;
            if let Err(e) = self
                .store
                .advance_wake_cursor(&agent, &task, cursor, self.now())
                .await
            {
                tracing::error!(agent = %agent, task = %task, "wake cursor not saved: {e:#}");
            }
        }
        Ok(())
    }

    /// Whether `count` consecutive wake/turn failures have hit the configured cap.
    pub fn retry_cap_reached(&self, count: u32) -> bool {
        self.cfg.max_wake_retries > 0 && count >= self.cfg.max_wake_retries
    }

    /// Whether `t` is currently parked `blocked` because it exhausted its wake retry cap.
    pub fn is_retry_capped(t: &Task) -> bool {
        t.state == TaskState::Blocked && t.blockers.iter().any(|b| b == WAKE_RETRY_CAP)
    }

    /// Record one persisted `wake_failed` event (attempt number + reason + timestamp).
    async fn record_wake_failed_event(&self, t: &Task, attempt: u32, reason: &str, now: u64) {
        let ev = TaskEvent {
            at_ms: now,
            actor: "system".to_owned(),
            session: None,
            field: WAKE_FAILED_FIELD.to_owned(),
            before: Some(attempt.to_string()),
            after: Some(reason.to_owned()),
        };
        if let Err(e) = self.store.add_event(&t.id, &ev).await {
            tracing::error!(task = %t.id, "wake_failed event not recorded: {e:#}");
        }
    }

    /// Park `t` as `blocked` after hitting `tasks.max_wake_retries` consecutive
    /// failing wakes or turn restarts: clear checkout and backoff, add
    /// `WAKE_RETRY_CAP`, purge every queued/claimed wake for `t`, and write one
    /// failure-history note (timestamp and reason per attempt) to the thread.
    /// Does not raise any new wake — `Attention` derives one `blocked:<task>` item.
    async fn park_retry_exhausted(&mut self, t: &mut Task) -> R<()> {
        if matches!(t.state, TaskState::Done | TaskState::Cancelled) {
            return Ok(());
        }
        let now = self.now();
        let before_task = t.clone();
        let before_state = t.state;
        let before_blockers = t.blockers.join(", ");
        let count = t.no_progress_count;
        let cap = self.cfg.max_wake_retries;

        if !t.blockers.iter().any(|b| b == WAKE_RETRY_CAP) {
            t.blockers.push(WAKE_RETRY_CAP.to_owned());
        }
        t.state = TaskState::Blocked;
        t.checkout = None;
        t.next_wake_after_ms = None;
        t.updated_ms = now;
        self.save(t).await?;

        if before_state != TaskState::Blocked {
            self.event(
                t,
                "system",
                None,
                "state",
                Some(before_state.as_str().into()),
                Some("blocked".into()),
            )
            .await;
            if before_state == TaskState::Doing {
                self.note_left_doing(&before_task).await;
            }
        }
        let after_blockers = t.blockers.join(", ");
        if after_blockers != before_blockers {
            self.event(
                t,
                "system",
                None,
                "blockers",
                Some(before_blockers),
                Some(after_blockers),
            )
            .await;
        }
        if t.state != before_state
            && let Some(ref iid) = t.item
        {
            let _ = self.reconcile_item_state(iid, "system").await;
        }

        let wakes = self.store.wakes().await.map_err(db)?;
        for w in &wakes {
            if w.task.as_ref() == Some(&t.id) {
                self.retry.remove(&w.id);
                self.delivered.remove(&w.id);
                self.misplaced.remove(&w.id);
            }
        }
        self.delivered.retain(|_, d| d.task != t.id);
        if let Err(e) = self.store.finish_all_wakes_for_task(&t.id).await {
            tracing::error!(task = %t.id, "wakes not cleared on retry cap: {e:#}");
        }

        let events = self.store.events(&t.id).await.unwrap_or_default();
        let mut attempts: Vec<&TaskEvent> = events
            .iter()
            .rev()
            .filter(|e| e.field == WAKE_FAILED_FIELD)
            .take(count.max(1) as usize)
            .collect();
        attempts.reverse();

        let mut note = format!(
            "Stopped re-waking after {count} consecutive failed wakes (cap: {cap}); task parked as blocked:"
        );
        for (idx, ev) in attempts.iter().enumerate() {
            let reason = ev.after.as_deref().unwrap_or("wake failed");
            note.push_str(&format!(
                "\n- attempt {} ({}): {}",
                idx + 1,
                stamp_utc_secs(ev.at_ms),
                reason
            ));
        }
        self.say(t, "system", &note).await;
        tracing::warn!(
            task = %t.id,
            attempts = count,
            cap,
            "task parked blocked after hitting max_wake_retries"
        );
        Ok(())
    }

    /// Unclaim `wake` with exponential in-memory retry back-off (5 s doubling to
    /// 5 min, floored at `min_backoff_ms`) without counting against the task's
    /// retry cap — used for transient holds (pause, busy desk, budget, usage limit).
    async fn release_wake_held(&mut self, wake: &Wake, min_backoff_ms: u64) -> R<()> {
        let now = self.now();
        let e = self.retry.entry(wake.id.clone()).or_insert((0, 0));
        e.0 += 1;
        e.1 = now
            + (5_000u64 << (e.0 - 1).min(6))
                .min(300_000)
                .max(min_backoff_ms);
        self.store.claim(&wake.id, None, now).await.map_err(db)
    }

    /// Delivery failed: unclaim; retry after 5 s doubling to 5 min (capped at
    /// `tasks.max_wake_retries`).
    pub async fn delivery_failed(&mut self, wake: &Wake) -> R<()> {
        self.delivery_failed_with_reason(wake, Some("delivery failed"), false)
            .await
    }

    /// Delivery failed with context: `held` gates (paused agent, busy desk,
    /// budget cap) unclaim without counting against the task's failure cap;
    /// actual delivery errors count as failing wakes.
    pub async fn delivery_failed_with_reason(
        &mut self,
        wake: &Wake,
        reason: Option<&str>,
        held: bool,
    ) -> R<()> {
        if held {
            self.release_wake_held(wake, 0).await
        } else {
            let why = reason.unwrap_or("delivery failed");
            self.release_wake_with_reason(wake, 0, Some(why)).await?;
            Ok(())
        }
    }

    /// The desk turn that took `wake` did not yield (WAKE-LIVE-CHILD D2: a
    /// cancel, timeout or provider error): unclaim it so dispatch delivers it
    /// again, not before the delivery back-off (5 s doubling to 5 min) or
    /// `min_backoff_ms`, whichever is later, up to `tasks.max_wake_retries`.
    pub async fn release_wake(&mut self, wake: &Wake, min_backoff_ms: u64) -> R<()> {
        self.release_wake_with_reason(wake, min_backoff_ms, None)
            .await?;
        Ok(())
    }

    /// Like [`Self::release_wake`], recording `reason` in the task's failure
    /// history and parking the task `blocked` once `tasks.max_wake_retries`
    /// consecutive failing wakes are reached. Returns `true` if parked.
    pub async fn release_wake_with_reason(
        &mut self,
        wake: &Wake,
        min_backoff_ms: u64,
        reason: Option<&str>,
    ) -> R<bool> {
        let now = self.now();
        if let Some(tid) = &wake.task
            && let Some(mut t) = self.store.get(tid).await.map_err(db)?
            && !matches!(t.state, TaskState::Done | TaskState::Cancelled)
        {
            t.no_progress_count = t.no_progress_count.saturating_add(1);
            let why = reason
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("wake failed");
            self.record_wake_failed_event(&t, t.no_progress_count, why, now)
                .await;
            if self.retry_cap_reached(t.no_progress_count) {
                self.park_retry_exhausted(&mut t).await?;
                return Ok(true);
            }
            let attempt = t.no_progress_count;
            let delay_ms = (5_000u64 << attempt.saturating_sub(1).min(6))
                .min(300_000)
                .max(min_backoff_ms);
            let until = now.saturating_add(delay_ms);
            t.next_wake_after_ms = Some(t.next_wake_after_ms.map_or(until, |prev| prev.max(until)));
            self.save(&t).await?;
            self.retry.insert(wake.id.clone(), (attempt, until));
            self.store.claim(&wake.id, None, now).await.map_err(db)?;
            return Ok(false);
        }
        self.release_wake_held(wake, min_backoff_ms).await?;
        Ok(false)
    }

    /// Hold every wake for `agent` until `resume_at_ms` (a desk turn parked on
    /// a provider usage limit).
    pub fn hold_agent_until(&mut self, agent: &str, resume_at_ms: u64) {
        let entry = self
            .usage_hold_until
            .entry(agent.to_owned())
            .or_insert(resume_at_ms);
        *entry = (*entry).max(resume_at_ms);
    }

    /// Clear any usage-limit wake hold for `agent` (turn resumed or finished).
    pub fn clear_agent_hold(&mut self, agent: &str) {
        self.usage_hold_until.remove(agent);
    }

    /// Whether `agent`'s wakes are currently held for a usage-limit park at `now`.
    pub fn usage_held(&self, agent: &str, now: u64) -> bool {
        self.usage_hold_until
            .get(agent)
            .is_some_and(|&until| until > now)
    }

    /// Release `wake` and hold both `wake` and `wake.agent` until `resume_at_ms`
    /// (quota wait, never counts against `tasks.max_wake_retries`).
    pub async fn release_wake_until(&mut self, wake: &Wake, resume_at_ms: u64) -> R<()> {
        let now = self.now();
        self.hold_agent_until(&wake.agent, resume_at_ms);
        let floor = resume_at_ms.saturating_sub(now);
        self.release_wake_held(wake, floor).await
    }

    /// The wake on `t` completed (67 §7.3): no field change since delivery —
    /// including none in the completing write itself — counts against it; two
    /// in a row start the back-off; hitting `tasks.max_wake_retries` parks the
    /// task `blocked` with failure history and clears its wakes. Returns `true`
    /// if the task was parked on the retry cap.
    async fn complete_wake(&mut self, t: &mut Task, agent: &str, no_progress: bool) -> R<bool> {
        if no_progress {
            let now = self.now();
            t.no_progress_count = t.no_progress_count.saturating_add(1);
            self.record_wake_failed_event(
                t,
                t.no_progress_count,
                "wake ended without moving task",
                now,
            )
            .await;
            if self.retry_cap_reached(t.no_progress_count) {
                self.park_retry_exhausted(t).await?;
                return Ok(true);
            }
            if t.no_progress_count >= 2 {
                let n = t.no_progress_count - 2;
                let secs = (self.cfg.backoff_min_secs << n.min(20)).min(self.cfg.backoff_max_secs);
                t.next_wake_after_ms = Some(now + secs * 1000);
            }
        } else {
            t.no_progress_count = 0;
            t.next_wake_after_ms = None;
        }
        if let Err(e) = self.store.finish_wakes(agent, &t.id).await {
            tracing::error!(task = %t.id, "wakes not finished: {e:#}");
        }
        Ok(false)
    }

    /// Wakes that are not claimed by a desk, for tests and the board.
    pub async fn wakes(&self) -> R<Vec<Wake>> {
        self.store.wakes().await.map_err(db)
    }

    /// The desk turn that took `wake` is over (the roster judged it handled or
    /// blocked it): the row goes, whether or not the agent wrote the task.
    /// When the wake completed successfully (not already consumed as no-progress
    /// or `no_continuation`), resets the task's consecutive failure counter.
    pub async fn finish_wake(&mut self, wake: &Wake) -> R<()> {
        let dw = self.delivered.remove(&wake.id);
        self.retry.remove(&wake.id);
        self.store.finish_wake(&wake.id).await.map_err(db)?;
        if let Some(dw) = dw
            && let Some(mut t) = self.store.get(&dw.task).await.map_err(db)?
            && !Self::is_retry_capped(&t)
            && (t.no_progress_count > 0 || t.next_wake_after_ms.is_some())
        {
            t.no_progress_count = 0;
            t.next_wake_after_ms = None;
            self.save(&t).await?;
        }
        Ok(())
    }

    /// A desk (re)opened on `session`: any wake still claimed by it belongs
    /// to a turn that no longer runs — released for dispatch.
    pub async fn release_claims(&self, session: &str) -> R<()> {
        self.store
            .release_claimed_by(session, self.now())
            .await
            .map_err(db)
    }

    /// Mark a `Doing` task checkout fenced (`orphaned = true`, `epoch + 1`)
    /// and record the system `checkout` event.
    async fn fence_checkout(&mut self, t: &mut Task, c: &Checkout) -> R<()> {
        let now = self.now();
        let mut n = c.clone();
        n.orphaned = true;
        n.epoch += 1;
        t.checkout = Some(n.clone());
        t.updated_ms = now;
        self.save(t).await?;
        self.event(
            t,
            "system",
            None,
            "checkout",
            Some(checkout_text(c)),
            Some(checkout_text(&n)),
        )
        .await;
        Ok(())
    }

    /// Fence a `Doing` task checkout (`orphaned = true`, `epoch + 1`), record
    /// the checkout event and system thread note, and ensure an unclaimed
    /// `Resume` wake exists if no applicable unclaimed wake is already queued —
    /// unless consecutive turn restarts hit `tasks.max_wake_retries`, in which
    /// case the task is parked `blocked` with failure history instead of
    /// re-waking.
    async fn fence_task(
        &mut self,
        t: &mut Task,
        c: &Checkout,
        wakes: &[Wake],
        note: &str,
    ) -> R<()> {
        let now = self.now();
        t.no_progress_count = t.no_progress_count.saturating_add(1);
        self.record_wake_failed_event(t, t.no_progress_count, note, now)
            .await;
        if self.retry_cap_reached(t.no_progress_count) {
            self.park_retry_exhausted(t).await?;
            return Ok(());
        }
        if t.no_progress_count >= 2 {
            let delay_ms = (5_000u64 << (t.no_progress_count - 2).min(6)).min(300_000);
            let until = now.saturating_add(delay_ms);
            t.next_wake_after_ms = Some(t.next_wake_after_ms.map_or(until, |prev| prev.max(until)));
        }
        self.fence_checkout(t, c).await?;
        self.say(t, "system", note).await;
        let has_wake = wakes.iter().any(|w| {
            w.task.as_ref() == Some(&t.id)
                && w.claimed_by.is_none()
                && w.reason.applies_to(TaskState::Doing)
        });
        if !has_wake {
            self.wake(t, &t.owner, WakeReason::Resume, "system").await;
        }
        Ok(())
    }

    /// 238: a parallel stream `session` closed (or was found orphaned on boot)
    /// and will never run again. Release any wakes still claimed by it, drop
    /// its delivery tracking, and fence (`orphaned = true`, `epoch + 1`) any
    /// `Doing` task checkout it still holds. Without a caller-supplied live
    /// session set, continuing children are treated as dead (never probes
    /// `Agents` from the `Tasks` mailbox). Ensures a `Resume` wake exists for
    /// each fenced task if no unclaimed wake for that task is already queued.
    pub async fn release_stream(&mut self, session: &str) -> R<Vec<TaskId>> {
        self.release_stream_with_live(session, None).await
    }

    /// Like [`Self::release_stream`], using a caller-supplied set of currently
    /// live session ids (`Some`) to keep unfenced checkouts whose continuing
    /// child (recorded by `session` since checkout) is still alive. `None`
    /// treats liveness as unknown (dead) and never calls `self.probe`.
    pub async fn release_stream_with_live(
        &mut self,
        session: &str,
        live_sessions: Option<&HashSet<String>>,
    ) -> R<Vec<TaskId>> {
        let now = self.now();
        self.store
            .release_claimed_by(session, now)
            .await
            .map_err(db)?;
        self.delivered
            .retain(|_, d| d.session.as_deref() != Some(session));
        let doing = self
            .store
            .list(&TaskFilter {
                state: Some(vec![TaskState::Doing]),
                ..Default::default()
            })
            .await
            .map_err(db)?;
        let wakes = self.store.wakes().await.map_err(db)?;
        let mut orphaned = Vec::new();
        for mut t in doing {
            let Some(c) = t.checkout.clone() else {
                continue;
            };
            if c.session != session || fenced(&t, &c) || !self.works(&t) {
                continue;
            }
            if let Some(child) =
                continuing_child_since_checkout(&self.store, &t.id, &c.session).await?
                && live_sessions.is_some_and(|live| live.contains(&child))
            {
                continue;
            }
            let note = format!(
                "stream session {session} closed without finishing; resume from the last progress note"
            );
            self.fence_task(&mut t, &c, &wakes, &note).await?;
            orphaned.push(t.id);
        }
        Ok(orphaned)
    }

    /// Whether any `Doing` task on this engine currently claims `child` as its
    /// continuing child (unfenced, or recently fenced awaiting resume checkout).
    pub async fn is_continuing_child_claimed(&self, child: &str) -> R<bool> {
        let doing = self
            .store
            .list(&TaskFilter {
                state: Some(vec![TaskState::Doing]),
                ..Default::default()
            })
            .await
            .map_err(db)?;
        for t in doing {
            let Some(c) = t.checkout.as_ref() else {
                continue;
            };
            if !self.works(&t) {
                continue;
            }
            if continuing_child_for_episode(&self.store, &t.id, &c.session)
                .await?
                .as_deref()
                == Some(child)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// A child subagent named in a `Doing` task's `continuing:session:<child>`
    /// disposition finished with a final report: wake the task's owner desk
    /// (`WakeReason::ChildrenCompleted`) with a thread note. If the holding
    /// stream session is already closed (neither the agent's open desk nor a
    /// live stream), mark the old checkout fenced so the woken owner can check
    /// the task out without conflict. If the holder is still alive, retire the
    /// continuing disposition (`continuing:reported:<child>`) so a later
    /// backstop reminder, failure, or repeated child turn cannot fence the live
    /// holder or queue duplicate wakes.
    pub async fn continuing_child_finished(
        &mut self,
        child: &str,
        summary: Option<&str>,
    ) -> R<Vec<TaskId>> {
        let doing = self
            .store
            .list(&TaskFilter {
                state: Some(vec![TaskState::Doing]),
                ..Default::default()
            })
            .await
            .map_err(db)?;
        let mut woken = Vec::new();
        for mut t in doing {
            let Some(c) = t.checkout.clone() else {
                continue;
            };
            if fenced(&t, &c) || !self.works(&t) {
                continue;
            }
            if continuing_child_since_checkout(&self.store, &t.id, &c.session)
                .await?
                .as_deref()
                != Some(child)
            {
                continue;
            }
            let note = match summary.map(str::trim).filter(|s| !s.is_empty()) {
                Some(s) => format!("continuing child session:{child} finished: {s}"),
                None => {
                    format!("continuing child session:{child} finished; follow up on its report")
                }
            };
            self.say(&t, "system", &note).await;
            let holder_closed = self.router.as_ref().is_some_and(|r| {
                agent_name(&t.owner).is_some_and(|a| {
                    r.desk_for(a).as_deref() != Some(c.session.as_str())
                        && r.desk_of_session(&c.session).is_none()
                })
            });
            if holder_closed {
                self.fence_checkout(&mut t, &c).await?;
            } else {
                self.event(
                    &t,
                    "system",
                    None,
                    "disposition",
                    None,
                    Some(format!("continuing:reported:{child}")),
                )
                .await;
            }
            self.wake(&t, &t.owner, WakeReason::ChildrenCompleted, "system")
                .await;
            woken.push(t.id);
        }
        Ok(woken)
    }

    /// Deferred fence when a continuing child (`continuing:session:<child>`)
    /// ended without a final report, died, or was deleted: fence every matching
    /// unfenced `Doing` checkout and ensure a `Resume` wake is queued.
    pub async fn continuing_child_failed(
        &mut self,
        child: &str,
        reason: Option<&str>,
    ) -> R<Vec<TaskId>> {
        let doing = self
            .store
            .list(&TaskFilter {
                state: Some(vec![TaskState::Doing]),
                ..Default::default()
            })
            .await
            .map_err(db)?;
        let wakes = self.store.wakes().await.map_err(db)?;
        let mut orphaned = Vec::new();
        for mut t in doing {
            let Some(c) = t.checkout.clone() else {
                continue;
            };
            if fenced(&t, &c) || !self.works(&t) {
                continue;
            }
            if continuing_child_since_checkout(&self.store, &t.id, &c.session)
                .await?
                .as_deref()
                != Some(child)
            {
                continue;
            }
            let detail = reason
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|r| format!(" ({r})"))
                .unwrap_or_default();
            let note = format!(
                "continuing child session:{child} ended without a final report{detail}; resume from the last progress note"
            );
            self.fence_task(&mut t, &c, &wakes, &note).await?;
            orphaned.push(t.id);
        }
        Ok(orphaned)
    }

    /// Deferred fence when a backstop reminder named in a `Doing` task's
    /// `continuing:` disposition (`continuing:reminder:<session>/<id>` or legacy
    /// `continuing:reminder:<id>` recorded by the firing session) fires: fence
    /// the checkout and ensure a `Resume` wake is queued.
    pub async fn continuing_reminder_fired(
        &mut self,
        session: &str,
        reminder_id: &str,
    ) -> R<Vec<TaskId>> {
        let doing = self
            .store
            .list(&TaskFilter {
                state: Some(vec![TaskState::Doing]),
                ..Default::default()
            })
            .await
            .map_err(db)?;
        let wakes = self.store.wakes().await.map_err(db)?;
        let mut orphaned = Vec::new();
        for mut t in doing {
            let Some(c) = t.checkout.clone() else {
                continue;
            };
            if fenced(&t, &c) || !self.works(&t) {
                continue;
            }
            let Some(disp) = last_disposition_since_checkout_in_store(&self.store, &t.id).await?
            else {
                continue;
            };
            if !continuing_reminder_matches(&disp, &c.session, session, reminder_id) {
                continue;
            }
            let note = format!(
                "backstop reminder {reminder_id} on session {session} fired; resume from the last progress note"
            );
            self.fence_task(&mut t, &c, &wakes, &note).await?;
            orphaned.push(t.id);
        }
        Ok(orphaned)
    }

    /// 179 D3: `agent` was un-paused — the delivery back-off of its wakes
    /// (from before the pause) is forgotten, so the next pass delivers.
    pub async fn unpaused(&mut self, agent: &str) -> R<()> {
        let wakes = self.store.wakes().await.map_err(db)?;
        self.retry
            .retain(|id, _| !wakes.iter().any(|w| w.id == *id && w.agent == agent));
        let mut seen = HashSet::new();
        for w in wakes.iter().filter(|w| w.agent == agent) {
            if let Some(tid) = &w.task
                && seen.insert(tid.clone())
                && let Some(mut t) = self.store.get(tid).await.map_err(db)?
                && !Self::is_retry_capped(&t)
                && t.next_wake_after_ms.is_some()
            {
                t.next_wake_after_ms = None;
                self.save(&t).await?;
            }
        }
        Ok(())
    }

    /// 179 D9: `agent`'s wakes waiting to be delivered (unclaimed) — 182 D3:
    /// on the tasks this engine works.
    pub async fn held_wakes(&self, agent: &str) -> R<u32> {
        let wakes = self.store.wakes().await.map_err(db)?;
        Ok(self
            .ours(wakes)
            .await?
            .iter()
            .filter(|(w, _)| w.agent == agent && w.claimed_by.is_none())
            .count() as u32)
    }

    /// 238 D11: whether any unclaimed wake exists for a task currently checked
    /// out by `session`.
    pub async fn has_held_wakes(&self, agent: &str, session: &str) -> R<bool> {
        let wakes = self.store.wakes().await.map_err(db)?;
        for (w, task) in self.ours(wakes).await? {
            if w.agent != agent || w.claimed_by.is_some() {
                continue;
            }
            if let Some(t) = task
                && t.state == TaskState::Doing
                && w.reason.applies_to(t.state)
                && t.checkout.as_ref().is_some_and(|c| c.session == session)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 179 D2: the wake `session` (a desk) holds claimed, if any — the one
    /// its suspended turn was serving when the agent was paused.
    pub async fn claimed_by(&self, session: &str) -> R<Option<Wake>> {
        let wakes = self.store.wakes().await.map_err(db)?;
        Ok(wakes
            .into_iter()
            .find(|w| w.claimed_by.as_deref() == Some(session)))
    }

    // ---- orphan sweep, disposition enforcement -----------------------------------------

    /// 67 §7.5 every 30 s. `reachable`: the connected engines (self included)
    /// when the mesh is up; `None` = staleness only. A reachable checkout is
    /// stale when neither its session nor any descendant works right now
    /// ([`LivenessProbe`], WAKE-LIVE-CHILD D4) and both its last progress
    /// note and its last activity are older than `tasks.stale_secs` — a desk
    /// idle between its children's results is not lost. Orphans: the checkout
    /// is kept, marked, `epoch + 1`; the owner is woken with `resume`. Wakes
    /// claimed by a desk that is no longer the agent's are un-claimed.
    pub async fn sweep(&mut self, reachable: Option<&HashSet<String>>) -> R<Vec<TaskId>> {
        let probed = self.prober().probe(self.now(), reachable).await?;
        self.sweep_apply(reachable, &probed).await
    }

    /// The sweep's asking half, cheap to clone off the actor: the pieces
    /// [`SweepProber::probe`] needs and nothing the apply half mutates.
    pub fn prober(&self) -> SweepProber {
        SweepProber {
            store: self.store.clone(),
            probe: self.probe.clone(),
            stale_ms: self.cfg.stale_secs * 1000,
        }
    }

    /// The sweep's applying half: [`sweep`](Self::sweep) with the probe
    /// answers already in hand. A checkout that needs an answer but has none
    /// in `probed` — or whose session or epoch changed since it was probed —
    /// is left alone until the next sweep.
    pub async fn sweep_apply(
        &mut self,
        reachable: Option<&HashSet<String>>,
        probed: &HashMap<TaskId, Probed>,
    ) -> R<Vec<TaskId>> {
        let now = self.now();
        if let Some(r) = reachable {
            self.unreachable_since.retain(|e, _| !r.contains(e));
        }
        let doing = self
            .store
            .list(&TaskFilter {
                state: Some(vec![TaskState::Doing]),
                ..Default::default()
            })
            .await
            .map_err(db)?;
        let mut orphaned = vec![];
        for mut t in doing {
            let Some(c) = t.checkout.clone() else {
                continue;
            };
            // 179 D4: a paused owner's checkout is suspended with its turn,
            // not lost — no "presumed lost" note, no `resume` wake.
            // 182 D3: another engine's task is that engine's to sweep; M2c: a
            // checkout of an engine the task moved away from is fenced.
            if fenced(&t, &c)
                || !self.works(&t)
                || agent_name(&t.owner).is_some_and(|a| self.paused(a))
            {
                continue;
            }
            let mut last_active_ms = None;
            let lost = match reachable {
                Some(r) if !r.contains(&c.engine) => {
                    let since = *self
                        .unreachable_since
                        .entry(c.engine.clone())
                        .or_insert(now);
                    now.saturating_sub(since) >= self.cfg.orphan_secs * 1000
                }
                _ => {
                    let stale_ms = self.cfg.stale_secs * 1000;
                    if now.saturating_sub(c.progress_at_ms) < stale_ms {
                        continue;
                    }
                    let Some(p) = probed
                        .get(&t.id)
                        .filter(|p| p.session == c.session && p.epoch == c.epoch)
                    else {
                        continue;
                    };
                    last_active_ms = p.live.and_then(|l| l.last_active_ms);
                    !p.live.is_some_and(|l| l.active_now)
                        && now.saturating_sub(c.progress_at_ms.max(last_active_ms.unwrap_or(0)))
                            >= stale_ms
                }
            };
            if !lost {
                continue;
            }
            let since = match last_active_ms {
                Some(ms) => format!(
                    "; last activity {} min ago",
                    now.saturating_sub(ms) / 60_000
                ),
                None => String::new(),
            };
            let failure_reason =
                format!("session {} on {} presumed lost{since}", c.session, c.engine);
            t.no_progress_count = t.no_progress_count.saturating_add(1);
            self.record_wake_failed_event(&t, t.no_progress_count, &failure_reason, now)
                .await;
            if self.retry_cap_reached(t.no_progress_count) {
                self.park_retry_exhausted(&mut t).await?;
                orphaned.push(t.id);
                continue;
            }
            if t.no_progress_count >= 2 {
                let delay_ms = (5_000u64 << (t.no_progress_count - 2).min(6)).min(300_000);
                let until = now.saturating_add(delay_ms);
                t.next_wake_after_ms =
                    Some(t.next_wake_after_ms.map_or(until, |prev| prev.max(until)));
            }
            let mut n = c.clone();
            n.orphaned = true;
            n.epoch += 1;
            // 68 §4.4: a session on a lost engine follows the work here; the
            // checkout then names this engine and the `Resume` wake lands on
            // it. A hung local session (staleness) is not taken.
            let taken = if c.engine != self.engine && !c.session.is_empty() {
                self.taker.take(&c.session).await.map_err(|e| {
                    tracing::info!(task = %t.id, "session {} not taken from {}: {e}", c.session, c.engine);
                })
            } else {
                Err(())
            };
            if taken.is_ok() {
                n.engine = self.engine.clone();
                n.taken = true;
            }
            t.checkout = Some(n.clone());
            t.updated_ms = now;
            self.save(&t).await?;
            self.event(
                &t,
                "system",
                None,
                "checkout",
                Some(checkout_text(&c)),
                Some(checkout_text(&n)),
            )
            .await;
            let note = if taken.is_ok() {
                format!(
                    "session {} on {} is presumed lost{since}; taken here ({}), resume it",
                    c.session, c.engine, self.engine
                )
            } else {
                format!(
                    "session {} on {} is presumed lost{since}; resume from the last progress note",
                    c.session, c.engine
                )
            };
            self.say(&t, "system", &note).await;
            self.wake(&t, &t.owner, WakeReason::Resume, "system").await;
            orphaned.push(t.id);
        }
        // A claim is only good while the claiming session is the agent's desk
        // here: a moved desk, or none at all (a fresh hub before the agent's
        // desk opened — theuth's opens on its first delivered wake, which a
        // stale claim would otherwise hold back for ever), releases it.
        // 182 D3: only claims on the tasks this engine works — a peer's
        // claims are its own desks'.
        if self.router.is_some() {
            let wakes = self.store.wakes().await.map_err(db)?;
            for (w, _) in self.ours(wakes).await? {
                let Some(router) = &self.router else { break };
                let Some(by) = &w.claimed_by else { continue };
                // 179 D2: a paused agent's claim is its suspended turn's wake.
                if by == DISPATCHING || router.is_paused(&w.agent) {
                    continue;
                }
                let owned = router.desk_for(&w.agent).as_deref() == Some(by.as_str())
                    || router
                        .desk_of_session(by)
                        .is_some_and(|d| router.desk_for(&w.agent).as_deref() == Some(d.as_str()));
                if !owned {
                    self.store.claim(&w.id, None, now).await.map_err(db)?;
                }
            }
        }
        Ok(orphaned)
    }

    /// `EpisodeClosing` (67 §7.3 last rule): every `doing` task checked out
    /// by one of `sessions` with no `continuing` disposition since its
    /// checkout is `blocked: no continuation` and the manager is woken.
    /// Wakes still claimed by the closing sessions are released, not deleted
    /// (67 §4.6: a wake the closed desk did not finish is delivered again —
    /// and validated then — by whoever holds the lease next).
    pub async fn episode_closing(&mut self, agent: &str, sessions: &[String]) -> R<Vec<TaskId>> {
        let now = self.now();
        for s in sessions {
            self.store.release_claimed_by(s, now).await.map_err(db)?;
        }
        self.delivered.retain(|_, d| {
            d.agent != agent
                || d.session
                    .as_deref()
                    .is_none_or(|s| !sessions.iter().any(|x| x == s))
        });
        let doing = self
            .store
            .list(&TaskFilter {
                state: Some(vec![TaskState::Doing]),
                ..Default::default()
            })
            .await
            .map_err(db)?;
        let mut blocked = vec![];
        for mut t in doing {
            let Some(c) = &t.checkout else { continue };
            // 182 D10: a task moved away is its new home's; this desk's end does not block it.
            if !sessions.contains(&c.session) || !self.works(&t) {
                continue;
            }
            // 207: `left_to_agent:` is the user's move on a decision, not the agent's
            // disposition; leaving a decision never changes what closing the episode does.
            // N4: scope to the current unfenced checkout episode and holder session,
            // matching every other continuing matcher.
            let continuing = !fenced(&t, c)
                && last_disposition_since_checkout_in_store(&self.store, &t.id)
                    .await?
                    .is_some_and(|disp| {
                        disp.session.as_deref() == Some(c.session.as_str())
                            && disp.text.starts_with("continuing")
                            && !disp.text.starts_with("continuing:reported:")
                    });
            if continuing {
                continue;
            }
            self.no_continuation(
                &mut t,
                agent,
                &format!("episode of {agent} closed without a disposition"),
            )
            .await?;
            blocked.push(t.id);
        }
        Ok(blocked)
    }

    /// The 67 §7.3 rule on one task (70 DESK-PROTOCOL nudges: the second
    /// unhandled turn): `blocked: no continuation`, `why` in the thread, the
    /// agent's manager woken `review`. Any open state; `done`/`cancelled` are left.
    /// Without a caller-supplied live session set, continuing children are
    /// treated as dead (never probes `Agents` from the `Tasks` mailbox).
    pub async fn no_continuation(&mut self, t: &mut Task, agent: &str, why: &str) -> R<()> {
        self.no_continuation_with_live(t, agent, why, None).await
    }

    /// Like [`Self::no_continuation`], using a caller-supplied set of currently
    /// live session ids (`Some`) to keep a `doing` task whose continuing child
    /// (recorded by the checkout holder since checkout) is still alive. `None`
    /// treats liveness as unknown (dead) and never calls `self.probe`.
    pub async fn no_continuation_with_live(
        &mut self,
        t: &mut Task,
        agent: &str,
        why: &str,
        live_sessions: Option<&HashSet<String>>,
    ) -> R<()> {
        if matches!(t.state, TaskState::Done | TaskState::Cancelled) {
            return Ok(());
        }
        if t.state == TaskState::Doing
            && let Some(c) = t.checkout.as_ref()
            && !fenced(t, c)
            && let Some(child) =
                continuing_child_since_checkout(&self.store, &t.id, &c.session).await?
            && live_sessions.is_some_and(|live| live.contains(&child))
        {
            tracing::info!(
                task = %t.id,
                agent = %agent,
                child = %child,
                "no_continuation skipped: continuing child session is still alive"
            );
            return Ok(());
        }
        let now = self.now();
        t.no_progress_count = t.no_progress_count.saturating_add(1);
        self.record_wake_failed_event(t, t.no_progress_count, why, now)
            .await;
        if self.retry_cap_reached(t.no_progress_count) {
            self.park_retry_exhausted(t).await?;
            return Ok(());
        }
        // 243 D9: on a graph task, an episode closing without a disposition is treated as
        // `returned` with that reason (routed to `@manager`, wake `reassigned`).
        if t.graph.is_some() {
            return self.no_continuation_graph(t, agent, why).await;
        }
        let before_task = t.clone();
        let before = t.state;
        if !t.blockers.iter().any(|b| b == NO_CONTINUATION) {
            t.blockers.push(NO_CONTINUATION.to_owned());
        }
        t.state = TaskState::Blocked;
        t.checkout = None;
        t.updated_ms = self.now();
        self.save(t).await?;
        if before != TaskState::Blocked {
            self.event(
                t,
                "system",
                None,
                "state",
                Some(before.as_str().into()),
                Some("blocked".into()),
            )
            .await;
            if before == TaskState::Doing {
                self.note_left_doing(&before_task).await;
            }
        }
        self.say(t, "system", why).await;
        self.wake(t, &self.manager_of(agent), WakeReason::Review, "system")
            .await;
        self.delivered
            .retain(|_, d| !(d.agent == agent && d.task == t.id));
        Ok(())
    }

    /// [`Self::no_continuation`] by id (the actor's `NoContinuation`) —
    /// 182 D10: not on a task another engine works (a desk here judging the
    /// turn it ran before the task moved).
    pub async fn no_continuation_by_id(&mut self, id: &TaskId, agent: &str, why: &str) -> R<Task> {
        self.no_continuation_by_id_with_live(id, agent, why, None)
            .await
    }

    /// Like [`Self::no_continuation_by_id`], using a caller-supplied live
    /// session set (`Some`) instead of querying `self.probe` (`None`).
    pub async fn no_continuation_by_id_with_live(
        &mut self,
        id: &TaskId,
        agent: &str,
        why: &str,
        live_sessions: Option<&HashSet<String>>,
    ) -> R<Task> {
        let mut t = self.load(id).await?;
        if !self.works(&t) {
            return Err(self.moved_away(&t));
        }
        self.no_continuation_with_live(&mut t, agent, why, live_sessions)
            .await?;
        self.with_blocks(t).await
    }

    /// Record a disposition that changes no field (`continuing`, `delegated`).
    pub async fn note_disposition(
        &self,
        id: &TaskId,
        text: &str,
        actor: &str,
        session: Option<&str>,
    ) -> R<()> {
        let t = self.load(id).await?;
        let canonical_id = t.id.clone();
        let id = &canonical_id;
        let _ = id;
        self.check_home(actor, &t)?;
        self.event(
            &t,
            actor,
            session,
            "disposition",
            None,
            Some(text.to_owned()),
        )
        .await;
        Ok(())
    }
}

/// Query parameters for `task_list` (visibility-filtered board query).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TaskListQuery {
    /// Exact project label filter.
    pub project: Option<String>,
    /// Allowed task states.
    pub state: Option<Vec<TaskState>>,
    /// Exact owner filter.
    pub owner: Option<Owner>,
    /// Exact reviewer filter.
    pub reviewer: Option<Owner>,
    /// Exact parent task id filter.
    pub parent: Option<TaskId>,
    /// Exact item id filter.
    pub item: Option<ItemId>,
    /// Maximum number of rows to return.
    pub limit: usize,
}

/// Result of `task_list`.
#[derive(Clone, Debug, Serialize, Deserialize, kameo::Reply)]
pub struct TaskListPage {
    /// Matching visible tasks, ordered by `updated_ms` descending.
    pub tasks: Vec<Task>,
    /// Total matching visible tasks before applying `limit`.
    pub total: usize,
    /// `true` when `total > tasks.len()`.
    pub truncated: bool,
}

/// Query parameters for `task_events` (visibility-filtered event timeline).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TaskEventsQuery {
    /// Single task id (mutually exclusive with `project`).
    pub task: Option<TaskId>,
    /// Project label (mutually exclusive with `task`).
    pub project: Option<String>,
    /// Inclusive lower bound timestamp (ms since epoch).
    pub since_ms: Option<u64>,
    /// Allowed event kinds (`task_events.field`).
    pub kinds: Option<Vec<String>>,
    /// Maximum number of rows to return.
    pub limit: usize,
}

/// One resolved event row returned by `task_events`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEventRow {
    /// Full task id.
    pub task_id: String,
    /// Event timestamp (ms since epoch).
    pub at_ms: u64,
    /// Actor (`user`, `agent:<name>`, `system`).
    pub actor: String,
    /// Event kind (`comment`, `note`, `state`, `owner`, `wake`, `checkout`, …).
    pub kind: String,
    /// Full comment/note text when present in `task_thread_entries`, else `before`/`after`.
    pub text: String,
    /// `true` when a comment/note fell back to the 80-char `task_events.after` snippet.
    pub truncated: bool,
}

/// Result of `task_events`.
#[derive(Clone, Debug, Serialize, Deserialize, kameo::Reply)]
pub struct TaskEventsPage {
    /// Matching events, ordered by `hlc` ascending (then `id`).
    pub events: Vec<TaskEventRow>,
    /// Total matching events before applying `limit`.
    pub total: usize,
    /// `true` when `total > events.len()`.
    pub truncated: bool,
}

fn snippet_80(text: &str) -> String {
    text.lines().next().unwrap_or("").chars().take(80).collect()
}

fn format_event_line(e: &TaskEvent) -> String {
    match (&e.before, &e.after) {
        (Some(b), Some(a)) => format!(
            "- {} **{}** {}: {b} → {a}",
            stamp(e.at_ms),
            e.actor,
            e.field
        ),
        (None, Some(a)) => format!("- {} **{}** {}: {a}", stamp(e.at_ms), e.actor, e.field),
        (Some(b), None) => format!("- {} **{}** {}: {b} → ∅", stamp(e.at_ms), e.actor, e.field),
        (None, None) => format!("- {} **{}** {}", stamp(e.at_ms), e.actor, e.field),
    }
}

fn format_event_diff(before: Option<&str>, after: Option<&str>) -> String {
    match (before, after) {
        (Some(b), Some(a)) => format!("{b} → {a}"),
        (None, Some(a)) => a.to_owned(),
        (Some(b), None) => format!("{b} → ∅"),
        (None, None) => String::new(),
    }
}

impl Ledger {
    /// Whether `actor` may read `t`: the user, `system`, `agent:theuth`, scheduled
    /// routines (`schedule:<name>`), and Deck scripts (`deck:<deck_id>`) see
    /// everything; any other agent sees tasks owned by or reviewed by itself or by
    /// any agent that reports (transitively) to it via `DeskRouter::manager_of`.
    ///
    /// Schedule routines and Deck scripts read the whole board; they never get
    /// owner write authority — all write and authority checks stay fail-closed.
    pub fn can_see(&self, actor: &str, t: &Task) -> bool {
        if is_user(actor)
            || actor == "system"
            || actor.strip_prefix("agent:") == Some(UNCAPPED_AGENT)
            // Schedule routines and Deck scripts read the whole board; they never
            // get owner write authority.
            || actor.starts_with("schedule:")
            || actor.starts_with("deck:")
        {
            return true;
        }
        let Some(agent) = actor.strip_prefix("agent:") else {
            return false;
        };
        self.in_line(agent, &t.owner) || t.reviewer.as_ref().is_some_and(|r| self.in_line(agent, r))
    }

    /// Visibility-filtered `task_list` query ordered by `updated_ms` descending.
    pub async fn list_visible(&self, query: &TaskListQuery, actor: &str) -> R<TaskListPage> {
        let resolved_parent = match &query.parent {
            Some(p) => Some(
                self.store
                    .resolve_task_id(&p.0)
                    .await
                    .map_err(db)?
                    .unwrap_or_else(|_| p.clone()),
            ),
            None => None,
        };
        let resolved_item = match &query.item {
            Some(i) => Some(
                self.store
                    .resolve_item_id(&i.0)
                    .await
                    .map_err(db)?
                    .unwrap_or_else(|_| i.clone()),
            ),
            None => None,
        };
        let filter = TaskFilter {
            owner: query.owner.as_ref().map(ToString::to_string),
            state: query.state.clone(),
            engine: None,
            project: query.project.clone(),
            item: resolved_item.as_ref().map(|i| i.0.clone()),
            here: false,
        };
        let mut tasks = self.store.list(&filter).await.map_err(db)?;
        tasks.retain(|t| {
            if !self.can_see(actor, t) {
                return false;
            }
            if let Some(p) = &resolved_parent
                && t.parent.as_ref() != Some(p)
            {
                return false;
            }
            if let Some(rev) = &query.reviewer {
                let matches_rev = match &t.reviewer {
                    Some(r) => r == rev,
                    None => &self.effective_reviewer(t, None) == rev,
                };
                if !matches_rev {
                    return false;
                }
            }
            true
        });
        tasks.sort_by(|a, b| {
            b.updated_ms
                .cmp(&a.updated_ms)
                .then_with(|| b.id.0.cmp(&a.id.0))
        });
        let total = tasks.len();
        let truncated = total > query.limit;
        tasks.truncate(query.limit);
        self.enrich_costs(&mut tasks).await;
        Ok(TaskListPage {
            tasks,
            total,
            truncated,
        })
    }

    /// Visibility-filtered `task_events` timeline ordered by `hlc` ascending (then `id`), enriching
    /// `comment` and `note` rows with full text from `task_thread_entries` when present.
    pub async fn events_visible(&self, query: &TaskEventsQuery, actor: &str) -> R<TaskEventsPage> {
        let task_ids = match (&query.task, &query.project) {
            (Some(id), None) => {
                let t = self.load(id).await?;
                if !self.can_see(actor, &t) {
                    return Err(format!(
                        "task {} is outside your reporting line",
                        short(&t.id)
                    ));
                }
                vec![t.id]
            }
            (None, Some(project)) => {
                let filter = TaskFilter {
                    project: Some(project.clone()),
                    ..Default::default()
                };
                self.store
                    .list(&filter)
                    .await
                    .map_err(db)?
                    .into_iter()
                    .filter(|t| self.can_see(actor, t))
                    .map(|t| t.id)
                    .collect()
            }
            (Some(_), Some(_)) => {
                return Err("pass exactly one of `task` or `project`, not both".to_owned());
            }
            (None, None) => {
                return Err("pass exactly one of `task` or `project`".to_owned());
            }
        };
        if task_ids.is_empty() {
            return Ok(TaskEventsPage {
                events: Vec::new(),
                total: 0,
                truncated: false,
            });
        }
        let raw_events = self
            .store
            .events_for_tasks(&task_ids, query.since_ms, query.kinds.as_deref())
            .await
            .map_err(db)?;
        let need_entries = raw_events
            .iter()
            .any(|e| e.field == "comment" || e.field == "note");
        let mut entry_map: HashMap<(String, u64, String, String), Vec<String>> = HashMap::new();
        if need_entries {
            let entries = self
                .store
                .comment_thread_entries_for_tasks(&task_ids, query.since_ms)
                .await
                .map_err(db)?;
            for entry in entries {
                entry_map
                    .entry((entry.task.0, entry.at_ms, entry.actor, entry.kind))
                    .or_default()
                    .push(entry.text);
            }
        }
        let mut rows = Vec::with_capacity(raw_events.len());
        for ev in raw_events {
            let (text, truncated) = if ev.field == "comment" || ev.field == "note" {
                let key = (
                    ev.task.0.clone(),
                    ev.at_ms,
                    ev.actor.clone(),
                    ev.field.clone(),
                );
                if let Some(bucket) = entry_map.get_mut(&key)
                    && !bucket.is_empty()
                {
                    let idx = ev
                        .after
                        .as_deref()
                        .and_then(|after| bucket.iter().position(|t| snippet_80(t) == after))
                        .unwrap_or(0);
                    (bucket.remove(idx), false)
                } else {
                    (
                        format_event_diff(ev.before.as_deref(), ev.after.as_deref()),
                        true,
                    )
                }
            } else {
                (
                    format_event_diff(ev.before.as_deref(), ev.after.as_deref()),
                    false,
                )
            };
            rows.push(TaskEventRow {
                task_id: ev.task.0,
                at_ms: ev.at_ms,
                actor: ev.actor,
                kind: ev.field,
                text,
                truncated,
            });
        }
        let total = rows.len();
        let truncated = total > query.limit;
        rows.truncate(query.limit);
        Ok(TaskEventsPage {
            events: rows,
            total,
            truncated,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;

    /// Thread blocks in memory: `doc id → blocks`.
    #[derive(Default)]
    pub struct MemThread(pub Mutex<HashMap<String, Vec<String>>>);

    #[async_trait::async_trait]
    impl Thread for MemThread {
        async fn create(
            &self,
            _task: &str,
            title: &str,
            body: &str,
            _home: Option<&str>,
        ) -> Option<String> {
            let id = format!("doc-{}", self.0.lock().unwrap().len() + 1);
            self.0
                .lock()
                .unwrap()
                .insert(id.clone(), vec![format!("# {title}"), body.to_owned()]);
            Some(id)
        }
        async fn set_home(&self, _doc: &str, _home: &str) {}
        async fn append(&self, doc: &str, markdown: &str) {
            self.0
                .lock()
                .unwrap()
                .entry(doc.to_owned())
                .or_default()
                .push(markdown.to_owned());
        }
        async fn read(&self, doc: &str) -> Option<String> {
            self.0.lock().unwrap().get(doc).map(|b| b.join("\n\n"))
        }
        /// A doc whose first block is a `root:` frontmatter is a board; headings are its `#` lines.
        async fn headings(&self, doc: &str) -> Result<Option<document::DocHeadings>, String> {
            let map = self.0.lock().unwrap();
            let Some(blocks) = map.get(doc) else {
                return Ok(None);
            };
            let board = blocks.first().is_some_and(|b| b.starts_with("---\nroot:"));
            let headings = blocks
                .iter()
                .flat_map(|b| b.lines())
                .filter_map(|l| {
                    let text = l.trim_start_matches('#');
                    let level = l.len() - text.len();
                    (level > 0 && text.starts_with(' '))
                        .then(|| (level as u8, text.trim().to_owned()))
                })
                .collect();
            Ok(Some(document::DocHeadings {
                kind: if board {
                    document::DocKind::Board
                } else {
                    document::DocKind::Note
                },
                headings,
            }))
        }
    }

    /// A board document under `id` whose `##` sections are `sections`, in order.
    pub fn board(thread: &MemThread, id: &str, sections: &[&str]) {
        let mut blocks = vec!["---\nroot: /repo\n---".to_owned(), "# Board".to_owned()];
        blocks.extend(sections.iter().map(|s| format!("## {s}\n\nOne block.")));
        thread.0.lock().unwrap().insert(id.to_owned(), blocks);
    }

    /// A roster: `agent → manager`, `agent → desk`, `session → agent`, delivery log,
    /// paused agents.
    #[derive(Default)]
    pub struct MemRouter {
        pub managers: HashMap<String, String>,
        pub desks: Mutex<HashMap<String, String>>,
        pub sessions: HashMap<String, String>,
        pub delivered: Mutex<Vec<(String, WakeReason)>>,
        pub fail: Mutex<bool>,
        pub paused: Mutex<HashSet<String>>,
        /// 182 D8: agent → the engines whose roster has it.
        pub engines: Mutex<HashMap<String, Vec<String>>>,
        /// 238 D8: agent → concurrent streams cap (defaults to 1).
        pub streams: Mutex<HashMap<String, usize>>,
        /// 238 D8: stream session → canonical desk session id.
        pub stream_desks: Mutex<HashMap<String, String>>,
        /// Sessions positively marked as owner interactive chat roots.
        pub owner_sessions: Mutex<HashSet<String>>,
        /// Schedule-run sessions without `agent:` → schedule name.
        pub schedule_sessions: Mutex<HashMap<String, String>>,
    }

    #[async_trait::async_trait]
    impl DeskRouter for MemRouter {
        fn desk_for(&self, agent: &str) -> Option<String> {
            self.desks.lock().unwrap().get(agent).cloned()
        }
        async fn deliver(&self, agent: &str, wake: &Wake, _: Option<&Task>) -> anyhow::Result<()> {
            if *self.fail.lock().unwrap() {
                anyhow::bail!("desk down");
            }
            self.delivered
                .lock()
                .unwrap()
                .push((agent.to_owned(), wake.reason));
            Ok(())
        }
        fn manager_of(&self, agent: &str) -> Option<String> {
            self.managers.get(agent).cloned()
        }
        fn agent_for(&self, session: &str) -> Option<String> {
            self.sessions.get(session).cloned()
        }
        async fn is_owner_chat(&self, session: &str) -> Option<bool> {
            self.owner_sessions
                .lock()
                .unwrap()
                .contains(session)
                .then_some(true)
        }
        async fn schedule_for(&self, session: &str) -> Option<String> {
            self.schedule_sessions.lock().unwrap().get(session).cloned()
        }
        fn agents(&self) -> Vec<String> {
            let mut v: Vec<String> = self.managers.keys().cloned().collect();
            v.extend(self.managers.values().cloned());
            v.sort();
            v.dedup();
            v
        }
        fn is_paused(&self, agent: &str) -> bool {
            self.paused.lock().unwrap().contains(agent)
        }
        async fn engines_with(&self, agent: &str) -> Vec<String> {
            self.engines
                .lock()
                .unwrap()
                .get(agent)
                .cloned()
                .unwrap_or_default()
        }
        /// Here unless the test placed the agent on other engines only.
        fn has_agent(&self, agent: &str) -> Option<bool> {
            Some(
                !self.engines.lock().unwrap().contains_key(agent)
                    || self.agents().iter().any(|a| a == agent),
            )
        }
        fn streams_cap(&self, agent: &str) -> usize {
            self.streams
                .lock()
                .unwrap()
                .get(agent)
                .copied()
                .unwrap_or(1)
        }
        fn desk_of_session(&self, session: &str) -> Option<String> {
            self.stream_desks.lock().unwrap().get(session).cloned()
        }
    }

    /// A sessions actor: records takes; `fail` = the owner refused.
    #[derive(Default)]
    pub struct MemTaker {
        pub taken: Mutex<Vec<String>>,
        pub fail: Mutex<bool>,
    }

    #[async_trait::async_trait]
    impl SessionTaker for MemTaker {
        async fn take(&self, session: &str) -> Result<(), String> {
            if *self.fail.lock().unwrap() {
                return Err("owner busy".into());
            }
            self.taken.lock().unwrap().push(session.to_owned());
            Ok(())
        }
    }

    /// A liveness probe: `session → answer`; unknown sessions answer `None`.
    #[derive(Default)]
    pub struct MemProbe(pub tokio::sync::Mutex<HashMap<String, Liveness>>);

    #[async_trait::async_trait]
    impl LivenessProbe for MemProbe {
        async fn liveness(&self, session: &str) -> Option<Liveness> {
            self.0.lock().await.get(session).copied()
        }
    }

    pub struct Rig {
        pub ledger: Ledger,
        pub clock: Arc<AtomicU64>,
        pub thread: Arc<MemThread>,
        pub router: Arc<MemRouter>,
        pub taker: Arc<MemTaker>,
        pub probe: Arc<MemProbe>,
        pub _dir: tempfile::TempDir,
    }

    pub async fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("tasks.sqlite")).await.unwrap();
        let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
        let thread = Arc::new(MemThread::default());
        let c = clock.clone();
        let mut ledger = Ledger::new(
            store,
            TasksConfig::default(),
            thread.clone(),
            Arc::new(move || c.load(Ordering::SeqCst)),
            "mac".into(),
        );
        let mut router = MemRouter::default();
        router.managers.insert("ops".into(), "lead".into());
        router.sessions.insert("s-ops".into(), "ops".into());
        router.sessions.insert("s-lead".into(), "lead".into());
        router.sessions.insert("s-desk-ops".into(), "ops".into());
        let router = Arc::new(router);
        ledger.router = Some(router.clone());
        let taker = Arc::new(MemTaker::default());
        ledger.taker = taker.clone();
        let probe = Arc::new(MemProbe::default());
        ledger.probe = probe.clone();
        Rig {
            ledger,
            clock,
            thread,
            router,
            taker,
            probe,
            _dir: dir,
        }
    }

    impl Rig {
        pub fn tick(&self, ms: u64) {
            self.clock.fetch_add(ms, Ordering::SeqCst);
        }
        pub async fn task(&mut self, owner: &str) -> Task {
            self.ledger
                .create(
                    TaskCreate {
                        state: TaskState::Todo,
                        title: "fix deploy".into(),
                        brief: "the flaky one".into(),
                        owner: owner.parse().unwrap(),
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
                    WakeReason::Assigned,
                )
                .await
                .unwrap()
        }
        pub async fn set_state(&mut self, id: &TaskId, s: TaskState, actor: &str) -> R<Task> {
            self.ledger
                .update(
                    id,
                    TaskPatch {
                        state: Some(s),
                        ..Default::default()
                    },
                    actor,
                    None,
                )
                .await
        }
        pub async fn blockers(&mut self, id: &TaskId, b: &[&str], actor: &str) -> R<Task> {
            let b = b.iter().map(|s| (*s).to_owned()).collect();
            self.ledger
                .update(
                    id,
                    TaskPatch {
                        blockers: Some(b),
                        ..Default::default()
                    },
                    actor,
                    None,
                )
                .await
        }
        pub async fn blocked(&mut self, id: &TaskId, on: &str, actor: &str) -> R<Task> {
            self.ledger
                .update(
                    id,
                    TaskPatch {
                        state: Some(TaskState::Blocked),
                        blockers: Some(vec![on.into()]),
                        ..Default::default()
                    },
                    actor,
                    None,
                )
                .await
        }
        pub async fn done(&mut self, id: &TaskId, because: DoneBecause, actor: &str) -> R<Task> {
            self.ledger
                .update(
                    id,
                    TaskPatch {
                        state: Some(TaskState::Done),
                        done_because: Some(because),
                        ..Default::default()
                    },
                    actor,
                    None,
                )
                .await
        }
    }

    #[tokio::test]
    async fn create_defaults_reviewer_thread_and_events() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        assert_eq!(t.reviewer, Some(Owner::Agent("lead".into())));
        assert_eq!(t.state, TaskState::Todo);
        let doc = t.thread.clone().expect("thread document");
        let blocks = r.thread.0.lock().unwrap().get(&doc).cloned().unwrap();
        assert!(blocks[0].starts_with("# Task ") && blocks[0].ends_with(": fix deploy"));
        assert!(blocks.iter().any(|b| b.contains("created")));
        let ev = r.ledger.events(&t.id).await.unwrap();
        assert_eq!(ev[0].field, "created");
        let wakes = r.ledger.wakes().await.unwrap();
        assert_eq!(
            (wakes[0].agent.as_str(), wakes[0].reason),
            ("ops", WakeReason::Assigned)
        );

        let u = r.task("user").await;
        assert_eq!(u.reviewer, Some(Owner::User));
        let mut nobody = rig().await;
        nobody.ledger.router = None;
        let t = nobody.task("agent:solo").await;
        assert_eq!(
            t.reviewer,
            Some(Owner::User),
            "no manager → the user reviews"
        );
    }

    /// Desk priority rule: engineers may set priority on their own rows (uncapped when no
    /// owner/manager has set one, never on another agent's row); the user can always set it and
    /// an owner-set priority cannot be changed by a desk.
    #[tokio::test]
    async fn desk_priority_rules_and_owner_wins() {
        use crate::types::Priority;
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        assert_eq!(t.priority, Priority::Medium);
        let patch = |p| TaskPatch {
            priority: Some(p),
            ..Default::default()
        };
        // Engineer on its own row with no prior owner/manager setting can set priority.
        let t = r
            .ledger
            .update(&t.id, patch(Priority::High), "agent:ops", None)
            .await
            .unwrap();
        assert_eq!(t.priority, Priority::High);
        // Another engineer cannot set priority on ops's row.
        let e = r
            .ledger
            .update(&t.id, patch(Priority::Low), "agent:mkt", None)
            .await
            .unwrap_err();
        assert!(e.contains("own rows"), "{e}");
        // The user can always change it; the change is stored and logged.
        let t = r
            .ledger
            .update(&t.id, patch(Priority::Urgent), "user@desktop", None)
            .await
            .unwrap();
        assert_eq!(t.priority, Priority::Urgent);
        assert_eq!(
            r.ledger.get(&t.id).await.unwrap().priority,
            Priority::Urgent,
            "stored"
        );
        let ev = r.ledger.events(&t.id).await.unwrap();
        assert!(
            ev.iter()
                .any(|e| e.field == "priority" && e.after.as_deref() == Some("urgent"))
        );
        // Once set by the user, a desk cannot override it.
        let e = r
            .ledger
            .update(&t.id, patch(Priority::Low), "agent:ops", None)
            .await
            .unwrap_err();
        assert!(e.contains("set by the owner"), "{e}");
        let mut input = TaskCreate {
            state: TaskState::Todo,
            title: "hot".into(),
            brief: String::new(),
            owner: Owner::Agent("ops".into()),
            reviewer: None,
            parent: None,
            project: None,
            where_: None,
            harness: None,
            external: vec![],
            done_when: None,
            attachments: vec![],
            priority: Some(Priority::Low),
            blockers: vec![],
            accent: None,
            why: None,
            item: None,
            graph: None,
            params: BTreeMap::new(),
            assign: BTreeMap::new(),
        };
        // Engineer cannot set priority on another agent's row at create time.
        let e = r
            .ledger
            .create(input.clone(), "agent:mkt", None, WakeReason::Assigned)
            .await
            .unwrap_err();
        assert!(e.contains("own rows"), "{e}");
        // Engineer can set priority on its own row at create time.
        let own = r
            .ledger
            .create(input.clone(), "agent:ops", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(own.priority, Priority::Low);
        // Without priority, another agent can still create a task for ops.
        input.priority = None;
        assert!(
            r.ledger
                .create(input.clone(), "agent:mkt", None, WakeReason::Assigned)
                .await
                .is_ok()
        );
        // User can create with priority, and a desk cannot then change it.
        input.priority = Some(Priority::Low);
        let t = r
            .ledger
            .create(input, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(t.priority, Priority::Low);
        let e = r
            .ledger
            .update(&t.id, patch(Priority::High), "agent:theuth", None)
            .await
            .unwrap_err();
        assert!(e.contains("set by the owner"), "{e}");
    }

    #[tokio::test]
    async fn root_theuth_sets_priority_on_create_and_update() {
        let mut r = rig().await;
        let input = TaskCreate {
            state: TaskState::Todo,
            title: "root prioritized".into(),
            brief: String::new(),
            owner: Owner::Agent("ops".into()),
            reviewer: None,
            parent: None,
            project: None,
            where_: None,
            harness: None,
            external: vec![],
            done_when: None,
            attachments: vec![],
            priority: Some(Priority::High),
            blockers: vec![],
            accent: None,
            why: Some("customer impact".into()),
            item: None,
            graph: None,
            params: Default::default(),
            assign: Default::default(),
        };
        let t = r
            .ledger
            .create(input, "agent:theuth", None, WakeReason::Assigned)
            .await
            .expect("root theuth should be allowed to set priority on create");
        assert_eq!(t.priority, Priority::High);
        let doc = t.thread.clone().unwrap();
        {
            let lines = r.thread.0.lock().unwrap();
            assert!(
                lines[&doc].iter().any(|l| {
                    l.contains("agent:theuth set priority medium → high: customer impact")
                }),
                "thread should contain create priority line with why: {:?}",
                lines[&doc]
            );
        }
        let t = r
            .ledger
            .update(
                &t.id,
                TaskPatch {
                    priority: Some(Priority::Urgent),
                    why: Some("escalated to sev0".into()),
                    ..Default::default()
                },
                "agent:theuth",
                None,
            )
            .await
            .expect("root theuth should be allowed to set priority on update");
        assert_eq!(t.priority, Priority::Urgent);
        let lines = r.thread.0.lock().unwrap();
        assert!(
            lines[&doc].iter().any(|l| {
                l.contains("agent:theuth set priority high → urgent: escalated to sev0")
            }),
            "thread should contain update priority line with why: {:?}",
            lines[&doc]
        );
    }

    #[tokio::test]
    async fn manager_sets_priority_on_report_and_refused_outside_line() {
        let mut r = rig().await;
        let mut router = MemRouter::default();
        router.managers.insert("ops".into(), "lead".into());
        router.managers.insert("mkt".into(), "sales_lead".into());
        r.ledger.router = Some(Arc::new(router));

        let t_in_line = r.task("agent:ops").await;
        let t_out_line = r.task("agent:mkt").await;

        let updated = r
            .ledger
            .update(
                &t_in_line.id,
                TaskPatch {
                    priority: Some(Priority::High),
                    ..Default::default()
                },
                "agent:lead",
                None,
            )
            .await
            .expect("manager should be allowed to set priority on report's row");
        assert_eq!(updated.priority, Priority::High);
        let in_doc = updated.thread.clone().unwrap();
        {
            let lines = r.thread.0.lock().unwrap();
            let pri_lines: Vec<_> = lines[&in_doc]
                .iter()
                .filter(|l| l.contains("set priority"))
                .collect();
            assert_eq!(
                pri_lines.len(),
                1,
                "expected exactly one priority thread line: {:?}",
                lines[&in_doc]
            );
            assert!(
                pri_lines[0].ends_with("agent:lead set priority medium → high"),
                "unexpected manager thread line: {}",
                pri_lines[0]
            );
        }

        let err = r
            .ledger
            .update(
                &t_out_line.id,
                TaskPatch {
                    priority: Some(Priority::High),
                    ..Default::default()
                },
                "agent:lead",
                None,
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("reporting line"),
            "expected reporting line refusal, got: {err}"
        );
        assert_eq!(
            r.ledger.get(&t_out_line.id).await.unwrap().priority,
            Priority::Medium
        );
        let out_doc = t_out_line.thread.clone().unwrap();
        {
            let lines = r.thread.0.lock().unwrap();
            assert_eq!(
                lines[&out_doc]
                    .iter()
                    .filter(|l| l.contains("set priority"))
                    .count(),
                0,
                "refusal must not write a priority thread line: {:?}",
                lines[&out_doc]
            );
        }
    }

    #[tokio::test]
    async fn manager_create_priority_on_line_and_refused_outside_line() {
        let mut r = rig().await;
        let mut router = MemRouter::default();
        router.managers.insert("ops".into(), "lead".into());
        router.managers.insert("mkt".into(), "sales_lead".into());
        r.ledger.router = Some(Arc::new(router));

        let make = |owner: &str, priority: Priority, why: Option<&str>| TaskCreate {
            state: TaskState::Todo,
            title: "manager prioritized".into(),
            brief: String::new(),
            owner: Owner::Agent(owner.into()),
            reviewer: None,
            parent: None,
            project: None,
            where_: None,
            harness: None,
            external: vec![],
            done_when: None,
            attachments: vec![],
            priority: Some(priority),
            blockers: vec![],
            accent: None,
            why: why.map(str::to_owned),
            item: None,
            graph: None,
            params: Default::default(),
            assign: Default::default(),
        };

        // Manager creating a report's row with priority is allowed and logs one thread line.
        let created = r
            .ledger
            .create(
                make("ops", Priority::High, Some("unblock release")),
                "agent:lead",
                None,
                WakeReason::Assigned,
            )
            .await
            .expect("manager should be allowed to set priority on report's row at create");
        assert_eq!(created.priority, Priority::High);
        let doc = created.thread.clone().unwrap();
        {
            let lines = r.thread.0.lock().unwrap();
            let pri_lines: Vec<_> = lines[&doc]
                .iter()
                .filter(|l| l.contains("set priority"))
                .collect();
            assert_eq!(
                pri_lines.len(),
                1,
                "create with priority must write exactly one thread line: {:?}",
                lines[&doc]
            );
            assert!(
                pri_lines[0].contains("agent:lead set priority medium → high: unblock release"),
                "unexpected manager create thread line: {}",
                pri_lines[0]
            );
        }

        // Updating priority writes exactly one more line; repeating the same priority writes none.
        r.ledger
            .update(
                &created.id,
                TaskPatch {
                    priority: Some(Priority::Urgent),
                    ..Default::default()
                },
                "agent:lead",
                None,
            )
            .await
            .unwrap();
        r.ledger
            .update(
                &created.id,
                TaskPatch {
                    priority: Some(Priority::Urgent),
                    ..Default::default()
                },
                "agent:lead",
                None,
            )
            .await
            .unwrap();
        {
            let lines = r.thread.0.lock().unwrap();
            let pri_lines: Vec<_> = lines[&doc]
                .iter()
                .filter(|l| l.contains("set priority"))
                .collect();
            assert_eq!(
                pri_lines.len(),
                2,
                "expected exactly one thread line per actual priority change: {:?}",
                lines[&doc]
            );
            assert!(
                pri_lines[1].ends_with("agent:lead set priority high → urgent"),
                "expected no-why thread line format: {}",
                pri_lines[1]
            );
        }

        // Manager creating its own row with priority is allowed.
        let own = r
            .ledger
            .create(
                make("lead", Priority::Low, None),
                "agent:lead",
                None,
                WakeReason::Assigned,
            )
            .await
            .expect("manager should be allowed to set priority on its own row");
        assert_eq!(own.priority, Priority::Low);

        // Manager creating a row outside its reporting line with priority is refused.
        let err = r
            .ledger
            .create(
                make("mkt", Priority::High, Some("out of line")),
                "agent:lead",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("reporting line"),
            "expected reporting line refusal on manager create, got: {err}"
        );
    }

    #[tokio::test]
    async fn legacy_non_medium_row_without_priority_event_is_owner_set() {
        let mut r = rig().await;
        let mut router = MemRouter::default();
        router.managers.insert("ops".into(), "lead".into());
        r.ledger.router = Some(Arc::new(router));

        // Insert a pre-branch row directly into the store: priority = High, no `priority` event.
        let mut legacy = r.task("agent:ops").await;
        legacy.priority = Priority::High;
        r.ledger.store.put(&legacy).await.unwrap();
        let events = r.ledger.events(&legacy.id).await.unwrap();
        assert!(
            events.iter().all(|e| e.field != "priority"),
            "legacy fixture must have no priority event: {events:?}"
        );

        // Root, manager, and engineer are all refused with the owner-set message.
        for actor in ["agent:theuth", "agent:lead", "agent:ops"] {
            let err = r
                .ledger
                .update(
                    &legacy.id,
                    TaskPatch {
                        priority: Some(Priority::Low),
                        ..Default::default()
                    },
                    actor,
                    None,
                )
                .await
                .unwrap_err();
            assert!(
                err.contains("set by the owner") && err.contains("high"),
                "{actor} should get owner-set refusal on legacy high row, got: {err}"
            );
        }
        assert_eq!(
            r.ledger.get(&legacy.id).await.unwrap().priority,
            Priority::High
        );

        // Engineer cap also treats the legacy row as owner-set (child create cannot exceed High).
        let child_input = |priority: Priority| TaskCreate {
            state: TaskState::Todo,
            title: "child of legacy high".into(),
            brief: String::new(),
            owner: Owner::Agent("ops".into()),
            reviewer: None,
            parent: Some(legacy.id.clone()),
            project: None,
            where_: None,
            harness: None,
            external: vec![],
            done_when: None,
            attachments: vec![],
            priority: Some(priority),
            blockers: vec![],
            accent: None,
            why: None,
            item: None,
            graph: None,
            params: BTreeMap::new(),
            assign: BTreeMap::new(),
        };
        let err = r
            .ledger
            .create(
                child_input(Priority::Urgent),
                "agent:ops",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("high") && err.contains("user"),
            "engineer child above legacy owner-set High must be refused: {err}"
        );
        let child_ok = r
            .ledger
            .create(
                child_input(Priority::High),
                "agent:ops",
                None,
                WakeReason::Assigned,
            )
            .await
            .expect("engineer child at legacy owner-set High should be allowed");
        assert_eq!(child_ok.priority, Priority::High);

        // The owner can still update the legacy row.
        let updated = r
            .ledger
            .update(
                &legacy.id,
                TaskPatch {
                    priority: Some(Priority::Urgent),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(updated.priority, Priority::Urgent);
    }

    #[tokio::test]
    async fn priority_note_sanitizes_why_and_caps_utf8_at_200_chars() {
        let r = rig().await;
        // Newlines, control characters, and surrounding whitespace collapse to single spaces.
        let raw_ctrl = "  first line\n\nsecond\r\n\tline\x00with\x1bctrl\x07  ";
        let note = priority_note(
            "agent:theuth",
            Priority::Medium,
            Priority::High,
            Some(raw_ctrl),
        );
        assert_eq!(
            note,
            "agent:theuth set priority medium → high: first line second line with ctrl"
        );
        assert!(!note.chars().any(char::is_control));

        // Whitespace/control-only `why` omits the `: ...` suffix.
        assert_eq!(
            priority_note(
                "agent:theuth",
                Priority::Medium,
                Priority::Low,
                Some(" \n\t\x00 ")
            ),
            "agent:theuth set priority medium → low"
        );

        // UTF-8 multibyte characters crossing the 200-char cut never panic or split scalar values.
        let utf8_long = format!("{}🚀🔥🎉", "é".repeat(198));
        assert_eq!(utf8_long.chars().count(), 201);
        let utf8_note = priority_note(
            "agent:theuth",
            Priority::Medium,
            Priority::Urgent,
            Some(&utf8_long),
        );
        let why_part = utf8_note
            .strip_prefix("agent:theuth set priority medium → urgent: ")
            .expect("prefix present");
        assert_eq!(why_part.chars().count(), 200);
        assert!(why_part.ends_with("🚀🔥"), "unexpected cut: {why_part}");

        // End-to-end thread line check via Ledger::create.
        let t = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "sanitized why".into(),
                    brief: String::new(),
                    owner: Owner::Agent("ops".into()),
                    reviewer: None,
                    parent: None,
                    project: None,
                    where_: None,
                    harness: None,
                    external: vec![],
                    done_when: None,
                    attachments: vec![],
                    priority: Some(Priority::High),
                    blockers: vec![],
                    accent: None,
                    why: Some(format!("  line1\nline2\t{}🚀🔥🎉", "é".repeat(190))),
                    item: None,
                    graph: None,
                    params: Default::default(),
                    assign: Default::default(),
                },
                "agent:theuth",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        let doc = t.thread.clone().unwrap();
        let lines = r.thread.0.lock().unwrap();
        let pri_line = lines[&doc]
            .iter()
            .find(|l| l.contains("set priority"))
            .expect("priority thread line");
        assert!(!pri_line.contains('\n'), "newline leaked: {pri_line:?}");
        assert!(
            pri_line.contains("line1 line2 "),
            "collapsed spaces missing: {pri_line:?}"
        );
        let suffix = pri_line
            .split("agent:theuth set priority medium → high: ")
            .nth(1)
            .expect("reason suffix");
        assert_eq!(suffix.chars().count(), 200);
    }

    #[tokio::test]
    async fn engineer_child_create_inherits_parent_superior_priority_cap() {
        let mut r = rig().await;
        let mut router = MemRouter::default();
        router.managers.insert("ops".into(), "lead".into());
        r.ledger.router = Some(Arc::new(router));

        let parent = r.task("agent:ops").await;
        // Manager sets parent to High, then engineer lowers parent to Low.
        r.ledger
            .update(
                &parent.id,
                TaskPatch {
                    priority: Some(Priority::High),
                    ..Default::default()
                },
                "agent:lead",
                None,
            )
            .await
            .unwrap();
        r.ledger
            .update(
                &parent.id,
                TaskPatch {
                    priority: Some(Priority::Low),
                    ..Default::default()
                },
                "agent:ops",
                None,
            )
            .await
            .unwrap();

        let make = |parent: Option<TaskId>, priority: Priority| TaskCreate {
            state: TaskState::Todo,
            title: "subtask".into(),
            brief: String::new(),
            owner: Owner::Agent("ops".into()),
            reviewer: None,
            parent,
            project: None,
            where_: None,
            harness: None,
            external: vec![],
            done_when: None,
            attachments: vec![],
            priority: Some(priority),
            blockers: vec![],
            accent: None,
            why: None,
            item: None,
            graph: None,
            params: BTreeMap::new(),
            assign: BTreeMap::new(),
        };

        // Child above parent's superior-set cap (High) is refused.
        let err = r
            .ledger
            .create(
                make(Some(parent.id.clone()), Priority::Urgent),
                "agent:ops",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("high") && err.contains("agent:lead"),
            "expected parent superior cap refusal, got: {err}"
        );

        // Child at or below parent's superior-set cap (High) is allowed.
        let at_cap = r
            .ledger
            .create(
                make(Some(parent.id.clone()), Priority::High),
                "agent:ops",
                None,
                WakeReason::Assigned,
            )
            .await
            .expect("engineer child at parent's superior cap should be allowed");
        assert_eq!(at_cap.priority, Priority::High);

        let below_cap = r
            .ledger
            .create(
                make(Some(parent.id.clone()), Priority::Low),
                "agent:ops",
                None,
                WakeReason::Assigned,
            )
            .await
            .expect("engineer child below parent's superior cap should be allowed");
        assert_eq!(below_cap.priority, Priority::Low);

        // A new top-level row stays uncapped.
        let top = r
            .ledger
            .create(
                make(None, Priority::Urgent),
                "agent:ops",
                None,
                WakeReason::Assigned,
            )
            .await
            .expect("engineer top-level row stays uncapped");
        assert_eq!(top.priority, Priority::Urgent);
    }

    #[tokio::test]
    async fn manager_cannot_raise_above_root_or_ancestor_manager_priority() {
        let mut r = rig().await;
        let mut router = MemRouter::default();
        router.managers.insert("ops".into(), "lead".into());
        router.managers.insert("lead".into(), "director".into());
        r.ledger.router = Some(Arc::new(router));

        // 1. Root sets priority to High; manager can lower and return to High, not raise to Urgent.
        let t_root = r.task("agent:ops").await;
        r.ledger
            .update(
                &t_root.id,
                TaskPatch {
                    priority: Some(Priority::High),
                    ..Default::default()
                },
                "agent:theuth",
                None,
            )
            .await
            .unwrap();
        let lowered = r
            .ledger
            .update(
                &t_root.id,
                TaskPatch {
                    priority: Some(Priority::Low),
                    ..Default::default()
                },
                "agent:lead",
                None,
            )
            .await
            .expect("manager can lower below root's priority");
        assert_eq!(lowered.priority, Priority::Low);
        let err = r
            .ledger
            .update(
                &t_root.id,
                TaskPatch {
                    priority: Some(Priority::Urgent),
                    ..Default::default()
                },
                "agent:lead",
                None,
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("high") && err.contains("agent:theuth"),
            "manager must not raise above root's priority: {err}"
        );
        let back = r
            .ledger
            .update(
                &t_root.id,
                TaskPatch {
                    priority: Some(Priority::High),
                    ..Default::default()
                },
                "agent:lead",
                None,
            )
            .await
            .expect("manager can raise back to root's cap");
        assert_eq!(back.priority, Priority::High);

        // 2. Ancestor manager (`director`) sets priority to High; `lead` cannot raise above it.
        let t_anc = r.task("agent:ops").await;
        r.ledger
            .update(
                &t_anc.id,
                TaskPatch {
                    priority: Some(Priority::High),
                    ..Default::default()
                },
                "agent:director",
                None,
            )
            .await
            .unwrap();
        r.ledger
            .update(
                &t_anc.id,
                TaskPatch {
                    priority: Some(Priority::Low),
                    ..Default::default()
                },
                "agent:lead",
                None,
            )
            .await
            .expect("manager can lower below ancestor manager's priority");
        let err = r
            .ledger
            .update(
                &t_anc.id,
                TaskPatch {
                    priority: Some(Priority::Urgent),
                    ..Default::default()
                },
                "agent:lead",
                None,
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("high") && err.contains("agent:director"),
            "manager must not raise above ancestor manager's priority: {err}"
        );
        // Ancestor manager itself is not capped by its own prior setting.
        let raised = r
            .ledger
            .update(
                &t_anc.id,
                TaskPatch {
                    priority: Some(Priority::Urgent),
                    ..Default::default()
                },
                "agent:director",
                None,
            )
            .await
            .expect("ancestor manager can raise its own setting");
        assert_eq!(raised.priority, Priority::Urgent);

        // 3. Owner-wins stays above everything (blocks manager, ancestor manager, and root).
        let t_owner = r.task("agent:ops").await;
        r.ledger
            .update(
                &t_owner.id,
                TaskPatch {
                    priority: Some(Priority::High),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        for actor in ["agent:lead", "agent:director", "agent:theuth"] {
            let err = r
                .ledger
                .update(
                    &t_owner.id,
                    TaskPatch {
                        priority: Some(Priority::Low),
                        ..Default::default()
                    },
                    actor,
                    None,
                )
                .await
                .unwrap_err();
            assert!(
                err.contains("set by the owner"),
                "owner-wins must block {actor}: {err}"
            );
        }
    }

    #[tokio::test]
    async fn desk_cannot_override_owner_set_priority() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        let t = r
            .ledger
            .update(
                &t.id,
                TaskPatch {
                    priority: Some(Priority::High),
                    ..Default::default()
                },
                "user@desktop",
                None,
            )
            .await
            .unwrap();
        assert_eq!(t.priority, Priority::High);

        let err = r
            .ledger
            .update(
                &t.id,
                TaskPatch {
                    priority: Some(Priority::Low),
                    ..Default::default()
                },
                "agent:theuth",
                None,
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("set by the owner"),
            "expected owner-set refusal, got: {err}"
        );
        assert_eq!(r.ledger.get(&t.id).await.unwrap().priority, Priority::High);

        // The owner can still change it.
        let t = r
            .ledger
            .update(
                &t.id,
                TaskPatch {
                    priority: Some(Priority::Urgent),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(t.priority, Priority::Urgent);
    }

    #[tokio::test]
    async fn engineer_can_lower_but_not_raise_above_manager_priority() {
        let mut r = rig().await;
        let mut router = MemRouter::default();
        router.managers.insert("ops".into(), "lead".into());
        r.ledger.router = Some(Arc::new(router));

        let t = r.task("agent:ops").await;
        // Manager sets priority to High.
        let t = r
            .ledger
            .update(
                &t.id,
                TaskPatch {
                    priority: Some(Priority::High),
                    ..Default::default()
                },
                "agent:lead",
                None,
            )
            .await
            .expect("manager sets High");
        assert_eq!(t.priority, Priority::High);

        // Engineer on its own row can lower it.
        let t = r
            .ledger
            .update(
                &t.id,
                TaskPatch {
                    priority: Some(Priority::Low),
                    ..Default::default()
                },
                "agent:ops",
                None,
            )
            .await
            .expect("engineer can lower priority on own row");
        assert_eq!(t.priority, Priority::Low);

        // Engineer cannot raise it above the manager-set High.
        let err = r
            .ledger
            .update(
                &t.id,
                TaskPatch {
                    priority: Some(Priority::Urgent),
                    ..Default::default()
                },
                "agent:ops",
                None,
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("high"),
            "expected refusal citing manager cap (high), got: {err}"
        );
        assert_eq!(r.ledger.get(&t.id).await.unwrap().priority, Priority::Low);
    }

    #[tokio::test]
    async fn transition_table() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        let id = t.id.clone();
        // todo → doing only by checkout
        assert!(
            r.set_state(&id, TaskState::Doing, "agent:ops")
                .await
                .unwrap_err()
                .contains("task_checkout")
        );
        assert!(
            r.set_state(&id, TaskState::Review, "agent:ops")
                .await
                .is_err()
        );
        assert!(
            r.set_state(&id, TaskState::Done, "agent:ops")
                .await
                .is_err()
        );
        // blocked needs a blocker
        assert!(
            r.set_state(&id, TaskState::Blocked, "agent:ops")
                .await
                .unwrap_err()
                .contains("blockers")
        );
        assert_eq!(
            r.blocked(&id, "person:sky", "agent:ops")
                .await
                .unwrap()
                .state,
            TaskState::Blocked
        );
        // blocked → doing only when clear; then it lands in todo (no checkout)
        assert!(
            r.set_state(&id, TaskState::Doing, "agent:ops")
                .await
                .unwrap_err()
                .contains("still blocked")
        );
        let t = r.blockers(&id, &[], "agent:ops").await.unwrap();
        assert_eq!(t.state, TaskState::Todo);
        // checkout → doing; owner only
        assert!(
            r.ledger
                .checkout(&id, "s-lead", "agent:lead")
                .await
                .unwrap_err()
                .contains("not the owner")
        );
        let t = r.ledger.checkout(&id, "s-ops", "agent:ops").await.unwrap();
        assert_eq!(t.state, TaskState::Doing);
        assert_eq!(t.checkout.as_ref().unwrap().epoch, 1);
        // doing → review is the owner's
        assert!(
            r.set_state(&id, TaskState::Review, "agent:lead")
                .await
                .is_err()
        );
        assert!(
            r.set_state(&id, TaskState::Done, "agent:lead")
                .await
                .is_err()
        );
        let t = r
            .set_state(&id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        assert_eq!(t.state, TaskState::Review);
        assert!(t.checkout.is_none());
        // review → doing is the reviewer's (send back), then review again, then done by reviewer
        assert!(
            r.set_state(&id, TaskState::Doing, "agent:ops")
                .await
                .is_err()
        );
        assert_eq!(
            r.set_state(&id, TaskState::Doing, "agent:lead")
                .await
                .unwrap()
                .state,
            TaskState::Doing
        );
        r.set_state(&id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        assert!(
            r.set_state(&id, TaskState::Done, "agent:ops")
                .await
                .unwrap_err()
                .contains("reviewer")
        );
        // an agent's `done` says why; the verdict lands in the thread
        assert!(
            r.set_state(&id, TaskState::Done, "agent:lead")
                .await
                .unwrap_err()
                .contains("done_because")
        );
        let t = r
            .done(&id, DoneBecause::IntentMet, "agent:lead")
            .await
            .unwrap();
        assert_eq!(t.state, TaskState::Done);
        // terminal
        assert!(
            r.set_state(&id, TaskState::Cancelled, "agent:lead")
                .await
                .unwrap_err()
                .contains("is done")
        );
        // * → cancelled
        let t2 = r.task("agent:ops").await;
        assert_eq!(
            r.set_state(&t2.id, TaskState::Cancelled, "agent:ops")
                .await
                .unwrap()
                .state,
            TaskState::Cancelled
        );
        assert!(
            r.set_state(&t2.id, TaskState::Doing, "agent:ops")
                .await
                .is_err()
        );
        // every state change is an event
        let states: Vec<_> = r
            .ledger
            .events(&id)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.field == "state")
            .map(|e| e.after.unwrap())
            .collect();
        assert_eq!(
            states,
            [
                "blocked", "todo", "doing", "review", "doing", "review", "done"
            ]
        );
    }

    #[tokio::test]
    async fn user_moves_a_task_to_any_state() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        let id = t.id.clone();
        // every other state is allowed to the user, whatever the state
        let all = Ledger::allowed_moves(&t, "user");
        assert_eq!(all.len(), 6);
        assert!(!all.contains(&t.state));
        // todo → done, then reopen done → todo
        let t = r.set_state(&id, TaskState::Done, "user").await.unwrap();
        assert_eq!(t.state, TaskState::Done);
        let t = r.set_state(&id, TaskState::Todo, "user").await.unwrap();
        assert_eq!(t.state, TaskState::Todo);
        // todo → backlog → doing (no checkout), doing → backlog
        r.set_state(&id, TaskState::Backlog, "user").await.unwrap();
        let t = r.set_state(&id, TaskState::Doing, "user").await.unwrap();
        assert_eq!(t.state, TaskState::Doing);
        let t = r.set_state(&id, TaskState::Backlog, "user").await.unwrap();
        assert_eq!(t.state, TaskState::Backlog);
        // review → backlog drops the checkout
        r.set_state(&id, TaskState::Todo, "user").await.unwrap();
        r.ledger.checkout(&id, "s-ops", "agent:ops").await.unwrap();
        let t = r.set_state(&id, TaskState::Review, "user").await.unwrap();
        assert!(t.checkout.is_none());
        let t = r.set_state(&id, TaskState::Backlog, "user").await.unwrap();
        assert_eq!(t.state, TaskState::Backlog);
        // an agent is still refused backlog → done
        assert!(
            r.set_state(&id, TaskState::Done, "agent:ops")
                .await
                .is_err()
        );
        assert_eq!(
            Ledger::allowed_moves(&t, "agent:ops"),
            [TaskState::Todo, TaskState::Cancelled]
        );
    }

    #[tokio::test]
    async fn backlog_is_not_dispatched_and_moves_by_intent() {
        let mut r = rig().await;
        let mut input = TaskCreate {
            state: TaskState::Backlog,
            title: "later".into(),
            brief: String::new(),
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
            params: BTreeMap::new(),
            assign: BTreeMap::new(),
        };
        let t = r
            .ledger
            .create(input.clone(), "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(t.state, TaskState::Backlog);
        assert!(
            r.ledger.wakes().await.unwrap().is_empty(),
            "backlog wakes nobody"
        );
        // only backlog | todo at creation
        input.state = TaskState::Doing;
        assert!(
            r.ledger
                .create(input, "user", None, WakeReason::Assigned)
                .await
                .unwrap_err()
                .contains("backlog or todo")
        );
        // backlog → doing / review / blocked refused; checkout refused
        assert!(
            r.set_state(&t.id, TaskState::Doing, "agent:ops")
                .await
                .unwrap_err()
                .contains("started first")
        );
        assert!(
            r.set_state(&t.id, TaskState::Review, "agent:ops")
                .await
                .is_err()
        );
        assert!(
            r.ledger
                .checkout(&t.id, "s-ops", "agent:ops")
                .await
                .unwrap_err()
                .contains("is backlog")
        );
        // task_move refusal names the allowed list
        let e = r
            .ledger
            .move_to(&t.id, TaskState::Done, None, None, None, "agent:ops", None)
            .await
            .unwrap_err();
        assert!(
            e.contains("backlog → done is not allowed")
                && e.contains("todo")
                && e.contains("cancelled"),
            "{e}"
        );
        assert!(!e.contains("doing"), "{e}");
        // backlog → todo wakes the owner `assigned` (the note is a comment: its own wake); the note lands in the thread
        let t = r
            .ledger
            .move_to(
                &t.id,
                TaskState::Todo,
                Some("go ahead"),
                None,
                None,
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(t.state, TaskState::Todo);
        let w = r.ledger.wakes().await.unwrap();
        assert!(
            w.iter()
                .any(|w| w.agent == "ops" && w.reason == WakeReason::Assigned),
            "{w:?}"
        );
        let doc = t.thread.clone().unwrap();
        assert!(
            r.thread.0.lock().unwrap()[&doc]
                .iter()
                .any(|b| b.ends_with("go ahead"))
        );
        // todo → backlog pulls it back; review → todo is the reviewer's send-back
        assert_eq!(
            r.ledger
                .move_to(&t.id, TaskState::Backlog, None, None, None, "user", None)
                .await
                .unwrap()
                .state,
            TaskState::Backlog
        );
        r.ledger
            .move_to(&t.id, TaskState::Todo, None, None, None, "user", None)
            .await
            .unwrap();
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        r.set_state(&t.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        assert!(
            r.ledger
                .move_to(&t.id, TaskState::Todo, None, None, None, "agent:ops", None)
                .await
                .unwrap_err()
                .contains("reviewer")
        );
        assert_eq!(
            r.ledger
                .move_to(&t.id, TaskState::Todo, None, None, None, "agent:lead", None)
                .await
                .unwrap()
                .state,
            TaskState::Todo
        );
        assert!(
            Ledger::allowed_moves(&r.ledger.get(&t.id).await.unwrap(), "user")
                .contains(&TaskState::Backlog)
        );
    }

    /// 70 DESK-PROTOCOL (d): "assigning yourself plus a please-review comment is
    /// not a review path". Without `done_when` a self-reviewed task goes to the
    /// manager; with it the owner may close it, but only as `criteria met`.
    #[tokio::test]
    async fn self_review_only_against_explicit_criteria() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .update(
                &t.id,
                TaskPatch {
                    reviewer: Some(Owner::Agent("ops".into())),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        let t = r
            .set_state(&t.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        assert_eq!(
            t.reviewer,
            Some(Owner::Agent("lead".into())),
            "no criteria: the manager reviews"
        );
        let w = r.ledger.wakes().await.unwrap();
        assert!(
            w.iter()
                .any(|w| w.agent == "lead" && w.reason == WakeReason::Review),
            "{w:?}"
        );
        assert!(
            r.done(&t.id, DoneBecause::IntentMet, "agent:ops")
                .await
                .unwrap_err()
                .contains("reviewer")
        );

        let t2 = r.task("agent:ops").await;
        r.ledger
            .update(
                &t2.id,
                TaskPatch {
                    reviewer: Some(Owner::Agent("ops".into())),
                    done_when: Some("the cert is renewed and curl shows the new expiry".into()),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        r.ledger
            .checkout(&t2.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        let t2 = r
            .set_state(&t2.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        assert_eq!(
            t2.reviewer,
            Some(Owner::Agent("ops".into())),
            "explicit criteria: self-review stays"
        );
        let e = r
            .done(&t2.id, DoneBecause::IntentMet, "agent:ops")
            .await
            .unwrap_err();
        assert!(e.contains("criteria"), "{e}");
        assert_eq!(
            r.done(&t2.id, DoneBecause::CriteriaMet, "agent:ops")
                .await
                .unwrap()
                .state,
            TaskState::Done
        );
        let doc = r.ledger.get(&t2.id).await.unwrap().thread.unwrap();
        let thread = r.thread.0.lock().unwrap()[&doc].join("\n");
        assert!(thread.contains("done because: criteria met"), "{thread}");

        let u = r.task("user").await;
        r.ledger.checkout(&u.id, "s-user", "user").await.unwrap();
        r.set_state(&u.id, TaskState::Review, "user").await.unwrap();
        assert_eq!(
            r.set_state(&u.id, TaskState::Done, "user")
                .await
                .unwrap()
                .state,
            TaskState::Done
        );
    }

    /// Sky's ruling: done because the criteria are met, the intent is met, or
    /// follow-ups carry the work on — each recorded in the thread; follow-ups
    /// must exist; `criteria met` needs a `done_when`.
    #[tokio::test]
    async fn done_because_three_reasons() {
        let mut r = rig().await;
        async fn review(r: &mut Rig, done_when: Option<&str>) -> Task {
            let t = r.task("agent:ops").await;
            if let Some(dw) = done_when {
                r.ledger
                    .update(
                        &t.id,
                        TaskPatch {
                            done_when: Some(dw.to_owned()),
                            ..Default::default()
                        },
                        "user",
                        None,
                    )
                    .await
                    .unwrap();
            }
            r.ledger
                .checkout(&t.id, "s-ops", "agent:ops")
                .await
                .unwrap();
            r.set_state(&t.id, TaskState::Review, "agent:ops")
                .await
                .unwrap()
        }
        let thread_of =
            |r: &Rig, t: &Task| r.thread.0.lock().unwrap()[t.thread.as_ref().unwrap()].join("\n");

        // (1) criteria met — only with a done_when
        let a = review(&mut r, None).await;
        assert!(
            r.done(&a.id, DoneBecause::CriteriaMet, "agent:lead")
                .await
                .unwrap_err()
                .contains("done_when")
        );
        let a = review(&mut r, Some("all three checks pass")).await;
        let a = r
            .done(&a.id, DoneBecause::CriteriaMet, "agent:lead")
            .await
            .unwrap();
        assert!(
            thread_of(&r, &a).contains("**agent:lead**")
                && thread_of(&r, &a).contains("done because: criteria met")
        );

        // (2) intent met — the user's approval defaults to it
        let b = review(&mut r, None).await;
        let b = r
            .ledger
            .move_to(
                &b.id,
                TaskState::Done,
                Some("good enough"),
                None,
                None,
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(b.state, TaskState::Done);
        assert!(
            thread_of(&r, &b).contains("done because: intent met"),
            "{}",
            thread_of(&r, &b)
        );

        // (3) follow-ups filed — they must exist and be named
        let c = review(&mut r, None).await;
        let e = r
            .done(
                &c.id,
                DoneBecause::FollowUpsFiled { tasks: vec![] },
                "agent:lead",
            )
            .await
            .unwrap_err();
        assert!(e.contains("names"), "{e}");
        let e = r
            .done(
                &c.id,
                DoneBecause::FollowUpsFiled {
                    tasks: vec![TaskId("nope".into())],
                },
                "agent:lead",
            )
            .await
            .unwrap_err();
        assert!(e.contains("no such task"), "{e}");
        let f = r.task("agent:ops").await;
        let c = r
            .done(
                &c.id,
                DoneBecause::FollowUpsFiled {
                    tasks: vec![f.id.clone()],
                },
                "agent:lead",
            )
            .await
            .unwrap();
        assert_eq!(c.state, TaskState::Done);
        assert!(thread_of(&r, &c).contains(&format!("done because: follow-ups filed ({})", f.id)));
    }

    /// 70 TASK-ATTACHMENTS: refs survive the sqlite round trip (migration 0005),
    /// are deduplicated by kind + id, and each change is an `attached`/`detached`
    /// event with a thread line naming the kind and title.
    #[tokio::test]
    async fn attachments_round_trip_and_events() {
        use agent::attach::{AttachRef, Kind};
        let note = AttachRef {
            kind: Kind::Note,
            id: "n1".into(),
            title: "Groceries".into(),
            meta: "updated Sep 24".into(),
        };
        let art = AttachRef {
            kind: Kind::Artifact,
            id: "toolu_1".into(),
            title: "Q3 report".into(),
            meta: String::new(),
        };
        let mut r = rig().await;
        let t = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Backlog,
                    title: "fold the report".into(),
                    brief: String::new(),
                    owner: Owner::User,
                    reviewer: None,
                    parent: None,
                    project: None,
                    where_: None,
                    harness: None,
                    external: vec![],
                    done_when: None,
                    attachments: vec![
                        note.clone(),
                        note.clone(),
                        AttachRef {
                            kind: Kind::Session,
                            id: " ".into(),
                            title: "x".into(),
                            meta: String::new(),
                        },
                    ],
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
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        assert_eq!(
            t.attachments,
            vec![note.clone()],
            "duplicates and blank ids are dropped"
        );
        assert_eq!(
            r.ledger.load(&t.id).await.unwrap().attachments,
            vec![note.clone()],
            "read back from sqlite"
        );

        // replace whole: one detached, one attached; order as given
        let t = r
            .ledger
            .update(
                &t.id,
                TaskPatch {
                    attachments: Some(vec![art.clone()]),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(t.attachments, vec![art.clone()]);
        let ev = r.ledger.events(&t.id).await.unwrap();
        let names: Vec<(&str, &str)> = ev
            .iter()
            .filter(|e| e.field == "attached" || e.field == "detached")
            .map(|e| (e.field.as_str(), e.after.as_deref().unwrap()))
            .collect();
        assert_eq!(
            names,
            [
                ("detached", "note \"Groceries\""),
                ("attached", "artifact \"Q3 report\"")
            ]
        );
        let thread = r.thread.0.lock().unwrap()[t.thread.as_ref().unwrap()].join("\n");
        assert!(
            thread.contains("**user** detached: note \"Groceries\""),
            "{thread}"
        );
        assert!(
            thread.contains("**user** attached: artifact \"Q3 report\""),
            "{thread}"
        );

        // same set again = no change, no event
        let before = ev.len();
        r.ledger
            .update(
                &t.id,
                TaskPatch {
                    attachments: Some(vec![art.clone()]),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(r.ledger.events(&t.id).await.unwrap().len(), before);
    }

    /// 70 DESK-PROTOCOL (c): a closed child wakes the parent's owner
    /// `children_completed` once every child is closed; a resolved blocker
    /// wakes `blockers_resolved`.
    #[tokio::test]
    async fn children_completed_and_blockers_resolved_wakes() {
        let mut r = rig().await;
        let parent = r.task("agent:lead").await;
        async fn child(r: &mut Rig, parent: &TaskId, title: &str) -> Task {
            r.ledger
                .create(
                    TaskCreate {
                        state: TaskState::Todo,
                        title: title.to_owned(),
                        brief: String::new(),
                        owner: Owner::Agent("ops".into()),
                        reviewer: Some(Owner::User),
                        parent: Some(parent.clone()),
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
                    "agent:lead",
                    None,
                    WakeReason::Assigned,
                )
                .await
                .unwrap()
        }
        let c1 = child(&mut r, &parent.id, "c1").await;
        let c2 = child(&mut r, &parent.id, "c2").await;
        r.ledger
            .checkout(&parent.id, "s-lead", "agent:lead")
            .await
            .unwrap();
        r.blocked(&parent.id, &c1.id.0, "agent:lead").await.unwrap();
        r.set_state(&c1.id, TaskState::Cancelled, "user")
            .await
            .unwrap();
        let w = r.ledger.wakes().await.unwrap();
        assert!(
            w.iter()
                .any(|w| w.agent == "lead" && w.reason == WakeReason::BlockersResolved),
            "{w:?}"
        );
        assert!(
            !w.iter().any(|w| w.reason == WakeReason::ChildrenCompleted),
            "c2 is still open: {w:?}"
        );
        r.set_state(&c2.id, TaskState::Cancelled, "user")
            .await
            .unwrap();
        let w = r.ledger.wakes().await.unwrap();
        assert!(
            w.iter().any(|w| w.agent == "lead"
                && w.task == Some(parent.id.clone())
                && w.reason == WakeReason::ChildrenCompleted),
            "{w:?}"
        );
    }

    /// 70 DESK-PROTOCOL 1: the fit check hands a task over — owner changes,
    /// checkout released, back to `todo`, thread says why, new owner woken `reassigned`.
    #[tokio::test]
    async fn reassign_wakes_the_specialist() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        assert!(
            r.ledger
                .reassign(&t.id, Owner::Agent("karol".into()), "", "agent:ops", None)
                .await
                .unwrap_err()
                .contains("why")
        );
        assert!(
            r.ledger
                .reassign(
                    &t.id,
                    Owner::Agent("karol".into()),
                    "k8s",
                    "agent:lead",
                    None
                )
                .await
                .unwrap_err()
                .contains("owner")
        );
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        let t = r
            .ledger
            .reassign(
                &t.id,
                Owner::Agent("karol".into()),
                "k8s cluster health is karol's capability",
                "agent:ops",
                Some("s-ops"),
            )
            .await
            .unwrap();
        assert_eq!(t.owner, Owner::Agent("karol".into()));
        assert_eq!(t.state, TaskState::Todo);
        assert!(t.checkout.is_none());
        let w = r.ledger.wakes().await.unwrap();
        assert!(
            w.iter()
                .any(|w| w.agent == "karol" && w.reason == WakeReason::Reassigned),
            "{w:?}"
        );
        let thread = r.thread.0.lock().unwrap()[t.thread.as_ref().unwrap()].join("\n");
        assert!(
            thread.contains("reassigned to agent:karol: k8s cluster health is karol's capability"),
            "{thread}"
        );
        assert!(
            r.ledger
                .reassign(&t.id, Owner::Agent("karol".into()), "again", "user", None)
                .await
                .unwrap_err()
                .contains("already owns")
        );
    }

    #[tokio::test]
    async fn checkout_conflict_and_epoch() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        let e = r
            .ledger
            .checkout(&t.id, "s-ops-2", "agent:ops")
            .await
            .unwrap_err();
        assert!(e.starts_with("conflict"), "{e}");
        assert!(
            r.ledger
                .checkout(&t.id, "s-ops-2", "user")
                .await
                .unwrap_err()
                .starts_with("conflict")
        );
        // sent back → checkout is gone → a new checkout bumps the epoch
        r.set_state(&t.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        r.set_state(&t.id, TaskState::Doing, "agent:lead")
            .await
            .unwrap();
        let t = r
            .ledger
            .checkout(&t.id, "s-ops-2", "agent:ops")
            .await
            .unwrap();
        assert_eq!(
            t.checkout.as_ref().unwrap().epoch,
            1,
            "epoch restarts once the checkout was cleared"
        );
        assert_eq!(t.checkout.as_ref().unwrap().engine, "mac");
    }

    #[tokio::test]
    async fn project_defaults_and_filter() {
        let mut r = rig().await;
        let parent = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "parent".into(),
                    brief: String::new(),
                    owner: Owner::User,
                    reviewer: None,
                    parent: None,
                    project: Some("argo".into()),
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
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        let child = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "child".into(),
                    brief: String::new(),
                    owner: Owner::Agent("ops".into()),
                    reviewer: None,
                    parent: Some(parent.id.clone()),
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
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        assert_eq!(child.project.as_deref(), Some("argo"));
        let loose = r.task("agent:ops").await;
        assert_eq!(loose.project, None);
        let argo = r
            .ledger
            .list(&TaskFilter {
                project: Some("argo".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            argo.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(),
            ["parent", "child"]
        );
        let all = r.ledger.list(&TaskFilter::default()).await.unwrap();
        assert_eq!(all.last().unwrap().id, loose.id, "no project sorts last");
        let ops = r
            .ledger
            .list(&TaskFilter {
                owner: Some("agent:ops".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(ops.len(), 2);
        // project is patchable and logged
        let t = r
            .ledger
            .update(
                &loose.id,
                TaskPatch {
                    project: Some("argo".into()),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(t.project.as_deref(), Some("argo"));
        assert!(
            r.ledger
                .events(&loose.id)
                .await
                .unwrap()
                .iter()
                .any(|e| e.field == "project" && e.after.as_deref() == Some("argo"))
        );
    }

    #[tokio::test]
    async fn blocker_cycle_refused() {
        let mut r = rig().await;
        let a = r.task("agent:ops").await;
        let b = r.task("agent:ops").await;
        let c = r.task("agent:ops").await;
        r.blockers(&a.id, &[&b.id.0], "user").await.unwrap();
        r.blockers(&b.id, &[&c.id.0], "user").await.unwrap();
        let e = r.blockers(&c.id, &[&a.id.0], "user").await.unwrap_err();
        assert!(e.starts_with("blockers would form a cycle"), "{e}");
        assert!(e.contains(&a.id.0[..8]) && e.contains(&c.id.0[..8]), "{e}");
        let e = r.blockers(&a.id, &[&a.id.0], "user").await.unwrap_err();
        assert_eq!(e, "a task cannot block itself (a blocker cycle of one)");
        // non-task entries and the parent link never cycle
        r.blockers(&c.id, &["decision:x", "person:sky"], "user")
            .await
            .unwrap();
    }

    async fn patch(r: &mut Rig, id: &TaskId, p: TaskPatch) -> R<Task> {
        r.ledger.update(id, p, "user", None).await
    }
    fn parent_of(p: &str) -> TaskPatch {
        TaskPatch {
            parent: Some(p.to_owned()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn parent_sets_clears_and_refuses_ancestor_cycles() {
        let mut r = rig().await;
        let e3 = r.task("user").await;
        let s1 = r.task("user").await;
        let t1 = r.task("user").await;
        // set, then a grandchild; the record and the event log carry it
        let s = patch(&mut r, &s1.id, parent_of(&e3.id.0)).await.unwrap();
        assert_eq!(s.parent.as_ref(), Some(&e3.id));
        patch(&mut r, &t1.id, parent_of(&s1.id.0)).await.unwrap();
        assert_eq!(
            r.ledger.get(&t1.id).await.unwrap().parent,
            Some(s1.id.clone())
        );
        assert!(
            r.ledger
                .events(&s1.id)
                .await
                .unwrap()
                .iter()
                .any(|e| e.field == "parent" && e.after.as_deref() == Some(e3.id.0.as_str()))
        );
        // the root under its grandchild, or under itself, is refused; nothing changed
        let e = patch(&mut r, &e3.id, parent_of(&t1.id.0))
            .await
            .unwrap_err();
        assert!(
            e.starts_with("parent would make the task its own ancestor"),
            "{e}"
        );
        assert_eq!(
            patch(&mut r, &e3.id, parent_of(&e3.id.0))
                .await
                .unwrap_err(),
            "a task cannot be its own parent"
        );
        assert!(
            patch(
                &mut r,
                &e3.id,
                parent_of("01a1a796-6cf2-73ce-8cbe-f722a52a6229")
            )
            .await
            .unwrap_err()
            .contains("no such task")
        );
        assert_eq!(r.ledger.get(&e3.id).await.unwrap().parent, None);
        // a child may still block its own parent: the hierarchy is not a blocker edge
        r.blockers(&e3.id, &[&s1.id.0], "user").await.unwrap();
        // clear with "" or "none"; the children list follows
        assert_eq!(r.ledger.children(&e3.id).await.unwrap().len(), 1);
        assert_eq!(
            patch(&mut r, &s1.id, parent_of("")).await.unwrap().parent,
            None
        );
        assert_eq!(
            patch(&mut r, &t1.id, parent_of("none"))
                .await
                .unwrap()
                .parent,
            None
        );
        assert!(r.ledger.children(&e3.id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn accent_is_a_palette_name_or_none() {
        let mut r = rig().await;
        let t = r.task("user").await;
        let accent = |a: &str| TaskPatch {
            accent: Some(a.to_owned()),
            ..Default::default()
        };
        assert_eq!(
            patch(&mut r, &t.id, accent("Lapis"))
                .await
                .unwrap()
                .accent
                .as_deref(),
            Some("lapis")
        );
        assert_eq!(
            r.ledger.get(&t.id).await.unwrap().accent.as_deref(),
            Some("lapis")
        );
        let e = patch(&mut r, &t.id, accent("teal")).await.unwrap_err();
        assert!(
            e.starts_with("unknown accent \"teal\": one of ochre"),
            "{e}"
        );
        assert_eq!(
            r.ledger.get(&t.id).await.unwrap().accent.as_deref(),
            Some("lapis")
        );
        assert_eq!(
            patch(&mut r, &t.id, accent("none")).await.unwrap().accent,
            None
        );
    }

    #[tokio::test]
    async fn closing_a_blocker_unblocks_to_previous_state() {
        let mut r = rig().await;
        let dep = r.task("agent:lead").await;
        let waiting = r.task("agent:ops").await;
        let held = r.task("agent:ops").await;
        r.ledger
            .checkout(&held.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        r.blocked(&waiting.id, &dep.id.0, "agent:ops")
            .await
            .unwrap();
        r.blocked(&held.id, &dep.id.0, "agent:ops").await.unwrap();
        // inverse
        assert_eq!(
            r.ledger.blocks_of(&dep.id).await.unwrap(),
            vec![waiting.id.clone(), held.id.clone()]
        );
        assert_eq!(r.ledger.get(&dep.id).await.unwrap().blocks.len(), 2);
        assert!(r.ledger.get(&waiting.id).await.unwrap().blocks.is_empty());
        // dep is cancelled → both are free; one had a checkout
        r.set_state(&dep.id, TaskState::Cancelled, "user")
            .await
            .unwrap();
        let w = r.ledger.get(&waiting.id).await.unwrap();
        assert_eq!((w.state, w.blockers.is_empty()), (TaskState::Todo, true));
        let h = r.ledger.get(&held.id).await.unwrap();
        assert_eq!(h.state, TaskState::Doing);
        assert!(r.ledger.blocks_of(&dep.id).await.unwrap().is_empty());
        let resumes = r
            .ledger
            .wakes()
            .await
            .unwrap()
            .into_iter()
            .filter(|w| w.reason == WakeReason::BlockersResolved)
            .count();
        assert_eq!(resumes, 2, "one blockers_resolved wake per freed task");
        // a task with two blockers waits for both
        let two = r.task("agent:ops").await;
        let d1 = r.task("user").await;
        let d2 = r.task("user").await;
        r.ledger
            .update(
                &two.id,
                TaskPatch {
                    state: Some(TaskState::Blocked),
                    blockers: Some(vec![d1.id.0.clone(), d2.id.0.clone()]),
                    ..Default::default()
                },
                "agent:ops",
                None,
            )
            .await
            .unwrap();
        r.set_state(&d1.id, TaskState::Cancelled, "user")
            .await
            .unwrap();
        assert_eq!(
            r.ledger.get(&two.id).await.unwrap().state,
            TaskState::Blocked
        );
        r.set_state(&d2.id, TaskState::Cancelled, "user")
            .await
            .unwrap();
        assert_eq!(r.ledger.get(&two.id).await.unwrap().state, TaskState::Todo);
    }

    // ---- wakes (commit 2) ----------------------------------------------------------

    #[tokio::test]
    async fn wakes_coalesce_on_key() {
        let r = rig().await;
        let id = TaskId::new();
        let w1 = r
            .ledger
            .store
            .raise("ops", Some(&id), WakeReason::Comment, 1)
            .await
            .unwrap();
        let w2 = r
            .ledger
            .store
            .raise("ops", Some(&id), WakeReason::Comment, 2)
            .await
            .unwrap();
        assert_eq!((w1.id.as_str(), w1.count, w2.count), (w2.id.as_str(), 1, 2));
        let w3 = r
            .ledger
            .store
            .raise("ops", Some(&id), WakeReason::Mention, 3)
            .await
            .unwrap();
        assert_eq!(
            (w3.id.as_str(), w3.reason, w3.count),
            (w1.id.as_str(), WakeReason::Mention, 3)
        );
        r.ledger
            .store
            .raise("ops", None, WakeReason::Manual, 4)
            .await
            .unwrap();
        let all = r.ledger.wakes().await.unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].key, format!("ops|{id}|mention"));
        assert_eq!(all[1].key, "ops||manual");
    }

    #[tokio::test]
    async fn dispatch_claims_oldest_per_agent_and_retries() {
        let mut r = rig().await;
        r.router
            .desks
            .lock()
            .unwrap()
            .insert("ops".into(), "d-ops".into());
        let t1 = r.task("agent:ops").await;
        r.tick(10);
        let t2 = r.task("agent:ops").await;
        r.tick(10);
        let t3 = r.task("agent:lead").await;
        let mut d = r.ledger.dispatch().await.unwrap();
        d.sort_by(|a, b| a.wake.agent.cmp(&b.wake.agent));
        assert_eq!(d.len(), 2);
        assert_eq!(
            (
                d[0].wake.agent.as_str(),
                d[0].wake.task.as_ref(),
                d[0].wake.claimed_by.as_deref()
            ),
            ("lead", Some(&t3.id), Some(DISPATCHING))
        );
        assert_eq!(
            (
                d[1].wake.agent.as_str(),
                d[1].wake.task.as_ref(),
                d[1].wake.claimed_by.as_deref()
            ),
            ("ops", Some(&t1.id), Some("d-ops"))
        );
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "one in flight per agent"
        );
        // lead's desk opened during delivery: the placeholder becomes the desk id
        r.router
            .desks
            .lock()
            .unwrap()
            .insert("lead".into(), "d-lead".into());
        r.ledger.delivered(&d[0].wake, None).await.unwrap();
        let w = r.ledger.wakes().await.unwrap();
        assert_eq!(
            w.iter()
                .find(|w| w.agent == "lead")
                .unwrap()
                .claimed_by
                .as_deref(),
            Some("d-lead")
        );
        // ops's desk disposes of t1 → its wake is finished → t2 is next
        r.ledger
            .checkout(&t1.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        r.set_state(&t1.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(
            d.iter()
                .map(|d| d.wake.task.clone().unwrap())
                .collect::<Vec<_>>(),
            vec![t2.id.clone()]
        );
        // a failed delivery is unclaimed and held back, then retried
        r.ledger.delivery_failed(&d[0].wake).await.unwrap();
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "held back 5 s"
        );
        r.tick(5_001);
        let again = r.ledger.dispatch().await.unwrap();
        assert_eq!(again[0].wake.task, Some(t2.id.clone()));
    }

    #[tokio::test]
    async fn no_progress_backoff_and_human_reset() {
        let mut r = rig().await;
        // Disable the retry cap so this test exercises the full backoff_max_secs doubling curve.
        r.ledger.cfg.max_wake_retries = 0;
        let t = r.task("agent:ops").await;
        let id = t.id.clone();
        let cycle = async |r: &mut Rig| {
            r.ledger
                .store
                .raise("ops", Some(&id), WakeReason::Manual, 0)
                .await
                .unwrap();
            let d = r.ledger.dispatch().await.unwrap();
            assert_eq!(d.len(), 1, "wake dispatched");
            // the desk ends the wake with no field change (`continuing`)
            r.ledger
                .update(&id, TaskPatch::default(), "agent:ops", Some("s-desk-ops"))
                .await
                .unwrap()
        };
        let t = cycle(&mut r).await;
        assert_eq!((t.no_progress_count, t.next_wake_after_ms), (1, None));
        let now = r.clock.load(Ordering::SeqCst);
        let t = cycle(&mut r).await;
        assert_eq!(
            (t.no_progress_count, t.next_wake_after_ms),
            (2, Some(now + 120_000))
        );
        // in back-off: the wake waits
        r.ledger
            .store
            .raise("ops", Some(&id), WakeReason::Manual, 0)
            .await
            .unwrap();
        assert!(r.ledger.dispatch().await.unwrap().is_empty());
        r.tick(120_001);
        let t = cycle(&mut r).await;
        assert_eq!(
            t.next_wake_after_ms,
            Some(r.clock.load(Ordering::SeqCst) + 240_000)
        );
        r.tick(240_001);
        for _ in 0..5 {
            let after = r.clock.load(Ordering::SeqCst);
            let t = cycle(&mut r).await;
            r.tick(t.next_wake_after_ms.unwrap() - after + 1);
        }
        let t = r.ledger.get(&id).await.unwrap();
        assert_eq!(t.no_progress_count, 8);
        // capped at backoff_max
        r.ledger
            .store
            .raise("ops", Some(&id), WakeReason::Manual, 0)
            .await
            .unwrap();
        r.ledger.dispatch().await.unwrap();
        let before = r.clock.load(Ordering::SeqCst);
        let t = r
            .ledger
            .update(&id, TaskPatch::default(), "agent:ops", Some("s-desk-ops"))
            .await
            .unwrap();
        assert_eq!(t.next_wake_after_ms, Some(before + 1_800_000));
        // a human comment clears it; a real field change resets the count
        r.ledger
            .comment(&id, "still needed?", false, "user", None)
            .await
            .unwrap();
        let t = r.ledger.get(&id).await.unwrap();
        assert_eq!((t.no_progress_count, t.next_wake_after_ms), (0, None));
        assert!(
            !r.ledger.dispatch().await.unwrap().is_empty(),
            "the comment wake goes out at once"
        );
        r.ledger
            .update(
                &id,
                TaskPatch {
                    title: Some("renamed".into()),
                    ..Default::default()
                },
                "agent:ops",
                None,
            )
            .await
            .unwrap();
        r.ledger
            .store
            .raise("ops", Some(&id), WakeReason::Manual, 0)
            .await
            .unwrap();
        cycle(&mut r).await;
        let t = r.ledger.get(&id).await.unwrap();
        assert_eq!(
            t.no_progress_count, 1,
            "progress in between restarted the count"
        );
    }

    /// `update()` from `session` on `t` with a fresh title.
    async fn retitle(r: &mut Rig, t: &Task, actor: &str, session: &str) -> R<Task> {
        r.ledger
            .update(
                &t.id,
                TaskPatch {
                    title: Some(format!("retitled by {session}")),
                    ..Default::default()
                },
                actor,
                Some(session),
            )
            .await
    }

    async fn used(r: &Rig, session: &str) -> u32 {
        let actor = r
            .ledger
            .agent_for(session)
            .map_or_else(|| format!("unknown:{session}"), |a| format!("agent:{a}"));
        r.ledger
            .write_budget(&actor, session)
            .await
            .unwrap()
            .unwrap()
            .used
    }

    /// A router with the `rig()` wiring plus `extra` (`(kind, from, to)`;
    /// kind `m` = manager, `s` = session), swapped into the ledger.
    fn reroute(r: &mut Rig, extra: &[(&str, &str, &str)]) {
        let mut router = MemRouter::default();
        router.managers.insert("ops".into(), "lead".into());
        router.sessions.insert("s-ops".into(), "ops".into());
        router.sessions.insert("s-lead".into(), "lead".into());
        router.sessions.insert("s-desk-ops".into(), "ops".into());
        for (kind, from, to) in extra {
            match *kind {
                "m" => router.managers.insert((*from).into(), (*to).into()),
                _ => router.sessions.insert((*from).into(), (*to).into()),
            };
        }
        r.ledger.router = Some(Arc::new(router));
    }

    #[tokio::test]
    async fn cross_task_write_cap() {
        let mut r = rig().await;
        r.ledger.cfg.cross_task_write_cap = 2;
        let a = r.task("agent:lead").await;
        let b = r.task("agent:lead").await;
        let c = r.task("agent:lead").await;
        let mine = r.task("agent:ops").await;
        retitle(&mut r, &a, "agent:ops", "s-ops").await.unwrap();
        retitle(&mut r, &b, "agent:ops", "s-ops").await.unwrap();
        let e = retitle(&mut r, &c, "agent:ops", "s-ops").await.unwrap_err();
        assert!(e.starts_with("tasks.cross_task_write_cap"), "{e}");
        assert!(e.contains("2 tasks") && e.contains("24 h"), "{e}");
        // D3: notes are free
        r.ledger
            .comment(&c.id, "three", false, "agent:ops", Some("s-ops"))
            .await
            .unwrap();
        // a repeat write to a charged task is free
        retitle(&mut r, &a, "agent:ops", "s-ops").await.unwrap();
        // own tasks and other sessions are unaffected
        retitle(&mut r, &mine, "agent:ops", "s-ops").await.unwrap();
        retitle(&mut r, &c, "agent:lead", "s-lead").await.unwrap();
        // a checkout holder owns the task for the cap even when not the owner agent
        let d = r.task("agent:lead").await;
        r.ledger
            .checkout(&d.id, "s-desk-ops", "agent:lead")
            .await
            .unwrap();
        retitle(&mut r, &d, "agent:ops", "s-desk-ops")
            .await
            .unwrap();
        assert_eq!(used(&r, "s-desk-ops").await, 0);
    }

    #[tokio::test]
    async fn theuth_and_user_sessions_are_uncapped() {
        let mut r = rig().await;
        r.ledger.cfg.cross_task_write_cap = 1;
        reroute(&mut r, &[("s", "s-theuth", "theuth")]);
        let tasks = [
            r.task("agent:lead").await,
            r.task("agent:lead").await,
            r.task("agent:lead").await,
            r.task("user").await,
        ];
        for (session, actor) in [("s-user", "user"), ("s-theuth", "agent:theuth")] {
            for t in &tasks {
                retitle(&mut r, t, actor, session).await.unwrap();
            }
            assert_eq!(r.ledger.write_budget(actor, session).await.unwrap(), None);
        }
    }

    #[tokio::test]
    async fn manager_writes_to_its_line_for_free() {
        let mut r = rig().await;
        r.ledger.cfg.cross_task_write_cap = 1;
        reroute(&mut r, &[("m", "sre", "ops"), ("s", "s-lead-2", "lead")]);
        let line = [
            r.task("agent:ops").await,
            r.task("agent:sre").await,
            r.task("agent:sre").await,
        ];
        for t in &line {
            retitle(&mut r, t, "agent:lead", "s-lead").await.unwrap();
        }
        assert_eq!(used(&r, "s-lead").await, 0);
        retitle(&mut r, &line[1], "agent:lead", "s-lead-2")
            .await
            .unwrap();
        assert_eq!(used(&r, "s-lead-2").await, 0);
        // a report writing upward is not in line
        let up = r.task("agent:lead").await;
        retitle(&mut r, &up, "agent:ops", "s-ops").await.unwrap();
        assert_eq!(used(&r, "s-ops").await, 1);
    }

    #[tokio::test]
    async fn user_owned_task_is_foreign_to_a_hired_agent() {
        let mut r = rig().await;
        r.ledger.cfg.cross_task_write_cap = 1;
        let a = r.task("user").await;
        let b = r.task("user").await;
        retitle(&mut r, &a, "agent:ops", "s-ops").await.unwrap();
        let e = retitle(&mut r, &b, "agent:ops", "s-ops").await.unwrap_err();
        assert!(e.starts_with("tasks.cross_task_write_cap"), "{e}");
    }

    #[tokio::test]
    async fn budget_window_decays() {
        let mut r = rig().await;
        r.ledger.cfg.cross_task_write_cap = 1;
        r.ledger.cfg.cross_task_write_window_secs = 3600;
        let a = r.task("agent:lead").await;
        let b = r.task("agent:lead").await;
        retitle(&mut r, &a, "agent:ops", "s-ops").await.unwrap();
        let e = retitle(&mut r, &b, "agent:ops", "s-ops").await.unwrap_err();
        assert!(e.contains("in the last 1 h"), "{e}");
        r.tick(3_600_001);
        retitle(&mut r, &b, "agent:ops", "s-ops").await.unwrap();
        assert_eq!(used(&r, "s-ops").await, 1);
    }

    #[tokio::test]
    async fn window_zero_is_lifetime() {
        let mut r = rig().await;
        r.ledger.cfg.cross_task_write_cap = 1;
        r.ledger.cfg.cross_task_write_window_secs = 0;
        let a = r.task("agent:lead").await;
        let b = r.task("agent:lead").await;
        retitle(&mut r, &a, "agent:ops", "s-ops").await.unwrap();
        r.tick(10 * 86_400_000);
        let e = retitle(&mut r, &b, "agent:ops", "s-ops").await.unwrap_err();
        assert!(e.contains("for this session's lifetime"), "{e}");
        assert_eq!(used(&r, "s-ops").await, 1);
    }

    #[tokio::test]
    async fn inbox_trailer_reports_budget() {
        let mut r = rig().await;
        let a = r.task("agent:lead").await;
        retitle(&mut r, &a, "agent:ops", "s-ops").await.unwrap();
        assert_eq!(
            r.ledger.write_budget("agent:ops", "s-ops").await.unwrap(),
            Some(crate::WriteBudget {
                used: 1,
                cap: 20,
                window_secs: 86_400
            })
        );
        assert_eq!(window_text(86_400), "24 h");
        assert_eq!(window_text(5_400), "90 min");
        assert_eq!(window_text(45), "45 s");
    }

    #[tokio::test]
    async fn comment_wakes_owner_reviewer_and_mentions() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        // the owner's own comment wakes nobody; an explicit @lead mention does
        r.ledger
            .comment(
                &t.id,
                "asking @lead about this",
                false,
                "agent:ops",
                Some("s-ops"),
            )
            .await
            .unwrap();
        let reasons: Vec<_> = r
            .ledger
            .wakes()
            .await
            .unwrap()
            .into_iter()
            .map(|w| (w.agent, w.reason))
            .collect();
        assert!(reasons.contains(&("lead".into(), WakeReason::Mention)));
        assert!(!reasons.contains(&("ops".into(), WakeReason::Comment)));
        // the user's comment wakes the owner; under review also the reviewer
        r.ledger
            .comment(&t.id, "go", false, "user", None)
            .await
            .unwrap();
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        r.set_state(&t.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        r.ledger
            .comment(&t.id, "looks off", false, "user", None)
            .await
            .unwrap();
        let wakes = r.ledger.wakes().await.unwrap();
        let reasons: Vec<_> = wakes.iter().map(|w| (w.agent.clone(), w.reason)).collect();
        assert!(reasons.contains(&("ops".into(), WakeReason::Comment)));
        // `lead` already had an unclaimed `review` wake, so the comment coalesces into it
        // (`review > comment`) instead of queueing a duplicate row.
        assert!(reasons.contains(&("lead".into(), WakeReason::Review)));
        assert!(!reasons.contains(&("lead".into(), WakeReason::Comment)));
        let lead_wake = wakes.iter().find(|w| w.agent == "lead").unwrap();
        assert!(
            lead_wake.count >= 2,
            "comment coalesced into lead's review wake: {lead_wake:?}"
        );
        let doc = t.thread.unwrap();
        let blocks = r.thread.0.lock().unwrap().get(&doc).cloned().unwrap();
        assert!(
            blocks
                .iter()
                .any(|b| b.starts_with("**user** (") && b.ends_with("): looks off"))
        );
        assert!(
            blocks
                .iter()
                .any(|b| b.contains("**user** woke ops (comment)")),
            "{blocks:?}"
        );
        assert!(
            r.ledger
                .events(&t.id)
                .await
                .unwrap()
                .iter()
                .any(|e| e.field == "wake" && e.after.as_deref() == Some("ops"))
        );
    }

    #[tokio::test]
    async fn raise_requeues_a_claimed_wake() {
        let mut r = rig().await;
        r.router
            .desks
            .lock()
            .unwrap()
            .insert("ops".into(), "d-ops".into());
        let t = r.task("agent:ops").await;
        // the `assigned` wake goes out and is completed by the owner's write
        r.ledger.dispatch().await.unwrap();
        r.ledger
            .update(
                &t.id,
                TaskPatch {
                    title: Some("deploy".into()),
                    ..Default::default()
                },
                "agent:ops",
                None,
            )
            .await
            .unwrap();
        assert!(r.ledger.wakes().await.unwrap().is_empty());
        r.ledger
            .comment(&t.id, "first", false, "user", None)
            .await
            .unwrap();
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(
            d.iter().map(|d| d.wake.reason).collect::<Vec<_>>(),
            vec![WakeReason::Comment]
        );
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "claimed, one in flight"
        );
        // a second comment before the desk acted: the row is re-queued, not absorbed
        r.ledger
            .comment(&t.id, "second", false, "user", None)
            .await
            .unwrap();
        let w = r.ledger.wakes().await.unwrap();
        let w = w.iter().find(|w| w.reason == WakeReason::Comment).unwrap();
        assert_eq!((w.count, w.claimed_by.as_deref()), (2, None));
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(
            (d.len(), d[0].wake.count, d[0].wake.claimed_by.as_deref()),
            (1, 2, Some("d-ops"))
        );
    }

    /// STALE-WAKE-DESKS incident: the reviewer's `review → done` left its
    /// `review` wake claimed; a restart re-armed it and the task was reviewed
    /// twice. Now the terminal transition drops every wake on the task
    /// (whoever moved it), a comment on the done task wakes nobody, and the
    /// reviewer is no longer "busy" — its next wake goes out.
    #[tokio::test]
    async fn terminal_transition_drops_wakes_and_frees_the_reviewer() {
        let mut r = rig().await;
        r.router
            .desks
            .lock()
            .unwrap()
            .insert("ops".into(), "d-ops".into());
        r.router
            .desks
            .lock()
            .unwrap()
            .insert("lead".into(), "d-lead".into());
        let t = r.task("agent:ops").await;
        r.ledger
            .update(
                &t.id,
                TaskPatch {
                    reviewer: Some("agent:lead".parse().unwrap()),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        r.ledger.dispatch().await.unwrap();
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        r.set_state(&t.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(
            d.iter()
                .map(|d| (d.wake.agent.as_str(), d.wake.reason))
                .collect::<Vec<_>>(),
            vec![("lead", WakeReason::Review)]
        );
        // the reviewer closes it (not the owner): its wake is finished with the transition
        r.ledger
            .update(
                &t.id,
                TaskPatch {
                    state: Some(TaskState::Done),
                    done_because: Some(DoneBecause::IntentMet),
                    ..Default::default()
                },
                "agent:lead",
                Some("d-lead"),
            )
            .await
            .unwrap();
        assert!(
            r.ledger.wakes().await.unwrap().is_empty(),
            "no wake outlives a done task"
        );
        // a comment on the done task raises nothing
        r.ledger
            .comment(&t.id, "great work", false, "user", None)
            .await
            .unwrap();
        assert!(r.ledger.wakes().await.unwrap().is_empty());
        // the reviewer is free: a new task for it is dispatched at once
        r.task("agent:lead").await;
        assert_eq!(
            r.ledger.dispatch().await.unwrap().len(),
            1,
            "lead is not held busy by the finished review"
        );
    }

    /// A wake whose reason no longer fits its task (rows left by earlier
    /// builds, or a race) is dropped at dispatch with a thread line; a still
    /// applicable one on the same task goes out.
    #[tokio::test]
    async fn stale_wake_is_dropped_at_dispatch_not_delivered() {
        let mut r = rig().await;
        r.router
            .desks
            .lock()
            .unwrap()
            .insert("lead".into(), "d-lead".into());
        let t = r.task("agent:ops").await;
        r.ledger
            .update(
                &t.id,
                TaskPatch {
                    state: Some(TaskState::Cancelled),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        assert!(
            r.ledger.wakes().await.unwrap().is_empty(),
            "the assigned wake went with the transition"
        );
        // rows written by a pre-fix engine
        let stale = r
            .ledger
            .store
            .raise("lead", Some(&t.id), WakeReason::Review, 0)
            .await
            .unwrap();
        r.ledger
            .store
            .raise("ops", Some(&t.id), WakeReason::Comment, 1)
            .await
            .unwrap();
        let gone = r
            .ledger
            .store
            .raise("ops", Some(&TaskId::new()), WakeReason::Manual, 2)
            .await
            .unwrap();
        let todo = r.task("agent:lead").await;
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(
            d.iter().map(|d| d.wake.task.clone()).collect::<Vec<_>>(),
            vec![Some(todo.id.clone())],
            "only the live wake is delivered"
        );
        let left: Vec<String> = r
            .ledger
            .wakes()
            .await
            .unwrap()
            .into_iter()
            .map(|w| w.id)
            .collect();
        assert!(
            !left.contains(&stale.id) && !left.contains(&gone.id) && left.len() == 1,
            "{left:?}"
        );
        let thread = r.thread.read(t.thread.as_deref().unwrap()).await.unwrap();
        assert!(
            thread.contains("wake `review` for lead dropped: stale (task is cancelled)"),
            "{thread}"
        );
        assert!(
            thread.contains("wake `comment` for ops dropped: stale (task is cancelled)"),
            "{thread}"
        );
    }

    /// The roster's turn-end verdict finishes the row even when the agent
    /// never wrote the task (a comment answered with a comment); a reopened
    /// desk releases what its dead turn had claimed.
    #[tokio::test]
    async fn finish_wake_and_release_claims() {
        let mut r = rig().await;
        r.router
            .desks
            .lock()
            .unwrap()
            .insert("ops".into(), "d-ops".into());
        let t = r.task("agent:ops").await;
        let d = r.ledger.dispatch().await.unwrap();
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "claimed: ops is busy"
        );
        r.ledger.release_claims("d-ops").await.unwrap();
        let again = r.ledger.dispatch().await.unwrap();
        assert_eq!(
            again[0].wake.id, d[0].wake.id,
            "released → dispatched again"
        );
        r.ledger.finish_wake(&again[0].wake).await.unwrap();
        assert!(r.ledger.wakes().await.unwrap().is_empty());
        r.ledger
            .comment(&t.id, "ping", false, "user", None)
            .await
            .unwrap();
        assert_eq!(
            r.ledger.dispatch().await.unwrap().len(),
            1,
            "ops is free again"
        );
    }

    /// WAKE-LIVE-CHILD D2: a wake handed back by a turn that did not yield is
    /// unclaimed and re-dispatched after its floor; without a floor the
    /// delivery back-off applies — the second release of the same wake, so
    /// 10 s (178 W7: a delivery no longer resets the count).
    #[tokio::test]
    async fn release_wake_unclaims_with_a_floor() {
        let mut r = rig().await;
        r.task("agent:ops").await;
        let d = r.ledger.dispatch().await.unwrap();
        let w = &d[0].wake;
        r.ledger.release_wake(w, 300_000).await.unwrap();
        let row = r.ledger.wakes().await.unwrap().remove(0);
        assert_eq!((row.id.as_str(), row.claimed_by), (w.id.as_str(), None));
        r.tick(299_000);
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "under the floor"
        );
        r.tick(2_000);
        let again = r.ledger.dispatch().await.unwrap();
        assert_eq!(again[0].wake.id, w.id, "delivered again after the floor");
        r.ledger.delivered(&again[0].wake, None).await.unwrap();
        r.ledger.release_wake(&again[0].wake, 0).await.unwrap();
        r.tick(9_000);
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "10 s back-off"
        );
        r.tick(2_000);
        assert_eq!(r.ledger.dispatch().await.unwrap().len(), 1);
    }

    /// Usage-limit park: a desk wake held until `resume_at` is not re-delivered
    /// after normal backoff (5 s .. 5 min) and neither is any newly arriving wake
    /// for the same agent, until the clock passes `resume_at`.
    #[tokio::test]
    async fn desk_wake_held_until_usage_limit_resume_at() {
        let mut r = rig().await;
        r.task("agent:ops").await;
        let d = r.ledger.dispatch().await.unwrap();
        let w = &d[0].wake;
        let reset_delay_ms = (3 * 3600 + 12 * 60) * 1000; // 3h 12m
        let resume_at_ms = r.ledger.now() + reset_delay_ms;

        r.ledger.release_wake_until(w, resume_at_ms).await.unwrap();
        // Also queue a second task wake for the same parked agent.
        r.task("agent:ops").await;

        // Past the 5 min max normal backoff: still held.
        r.tick(300_000);
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "parked desk wake must not be re-delivered after 5 min"
        );
        // 1 minute before reset (3h 11m total): still held.
        r.tick(reset_delay_ms - 300_000 - 60_000);
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "parked desk wake must stay held before resume_at"
        );
        // At reset (3h 12m): delivered.
        r.tick(60_000);
        let again = r.ledger.dispatch().await.unwrap();
        assert!(
            !again.is_empty(),
            "desk wake must be delivered once clock reaches resume_at"
        );
        assert_eq!(again[0].wake.agent, "ops");
    }

    /// 178 W7: a desk whose turns keep failing is re-woken 5 s, 10 s, 20 s
    /// … apart — the count survives each delivery; finishing the wake ends it.
    #[tokio::test]
    async fn release_wake_backoff_doubles_across_deliveries() {
        let mut r = rig().await;
        r.task("agent:ops").await;
        let mut wake = r.ledger.dispatch().await.unwrap().remove(0).wake;
        for secs in [5_000, 10_000, 20_000, 40_000] {
            r.ledger.delivered(&wake, None).await.unwrap();
            r.ledger.release_wake(&wake, 0).await.unwrap();
            r.tick(secs - 1_000);
            assert!(
                r.ledger.dispatch().await.unwrap().is_empty(),
                "held {secs} ms"
            );
            r.tick(2_000);
            wake = r.ledger.dispatch().await.unwrap().remove(0).wake;
        }
        r.ledger.finish_wake(&wake).await.unwrap();
        assert!(
            r.ledger.retry.is_empty(),
            "the finished wake's count is gone"
        );
    }

    /// 178 non-goal pinned: the ledger never ages a claim the current desk
    /// holds — releasing a desk's wake is the roster's call (its judge and
    /// `Tick` backstop), never a sweep's or a clock's.
    #[tokio::test]
    async fn current_desks_claim_is_never_aged_by_sweep() {
        let mut r = rig().await;
        r.router
            .desks
            .lock()
            .unwrap()
            .insert("ops".into(), "d-ops".into());
        let t = r.task("agent:ops").await;
        let w = r.ledger.dispatch().await.unwrap().remove(0).wake;
        r.ledger
            .comment(&t.id, "ping", false, "user", None)
            .await
            .unwrap();
        r.tick(48 * 3_600_000);
        r.ledger.sweep(None).await.unwrap();
        assert!(r.ledger.dispatch().await.unwrap().is_empty(), "still held");
        let rows = r.ledger.wakes().await.unwrap();
        let held = rows.iter().find(|x| x.id == w.id).expect("row kept");
        assert_eq!(held.claimed_by.as_deref(), Some("d-ops"));
    }

    /// WAKE-LIVE-CHILD D3: the busy skip is reported once per blocking wake
    /// and forgotten when the agent is free.
    #[tokio::test]
    async fn busy_skip_is_reported_once_per_blocking_wake() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        let a = r.ledger.dispatch().await.unwrap().remove(0).wake;
        assert!(r.ledger.reported_busy.is_empty(), "nothing waits yet");
        r.ledger
            .comment(&t.id, "ping", false, "user", None)
            .await
            .unwrap();
        for _ in 0..2 {
            assert!(r.ledger.dispatch().await.unwrap().is_empty());
            assert_eq!(r.ledger.reported_busy.get("ops"), Some(&a.id));
        }
        r.ledger.finish_wake(&a).await.unwrap();
        let b = r.ledger.dispatch().await.unwrap();
        assert_eq!((b.len(), b[0].wake.reason), (1, WakeReason::Comment));
        assert!(!r.ledger.reported_busy.contains_key("ops"));
    }

    /// 179 D3: a paused agent's wakes are raised but never claimed or
    /// attempted — three passes deliver nothing and leave no back-off.
    #[tokio::test]
    async fn dispatch_leaves_a_paused_agents_wakes_unclaimed() {
        let mut r = rig().await;
        r.router.paused.lock().unwrap().insert("ops".into());
        let t = r.task("agent:ops").await;
        r.ledger
            .comment(&t.id, "ping", false, "user", None)
            .await
            .unwrap();
        for _ in 0..3 {
            assert!(r.ledger.dispatch().await.unwrap().is_empty());
            r.tick(10_000);
        }
        let wakes = r.ledger.wakes().await.unwrap();
        // `Assigned` + `Comment` on the same paused `(agent, task)` coalesce into
        // one unclaimed `Assigned` row with summed count 2 (carrying the comment on unpause).
        assert_eq!(
            wakes.len(),
            1,
            "coalesced into one unclaimed row: {wakes:?}"
        );
        assert_eq!(wakes[0].reason, WakeReason::Assigned);
        assert_eq!(wakes[0].count, 2, "both raises counted, nothing lost");
        assert!(wakes.iter().all(|w| w.claimed_by.is_none()), "{wakes:?}");
        assert!(r.ledger.retry.is_empty(), "no back-off accrued");
        assert!(r.router.delivered.lock().unwrap().is_empty());
        assert_eq!(r.ledger.held_wakes("ops").await.unwrap(), 1);
    }

    /// 179 D3: an un-pause forgets the back-off a wake had from before the
    /// pause — the next pass delivers it at once.
    #[tokio::test]
    async fn unpause_dispatches_held_wakes_at_once() {
        let mut r = rig().await;
        r.task("agent:ops").await;
        let w = r.ledger.dispatch().await.unwrap().remove(0).wake;
        for _ in 0..2 {
            r.ledger.delivery_failed(&w).await.unwrap();
        }
        r.router.paused.lock().unwrap().insert("ops".into());
        r.tick(1_000);
        assert!(r.ledger.dispatch().await.unwrap().is_empty(), "paused");
        r.router.paused.lock().unwrap().remove("ops");
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "without the un-pause the 10 s back-off still runs"
        );
        r.ledger.unpaused("ops").await.unwrap();
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].wake.id, w.id);
    }

    /// 179 D4: a paused owner's checkout is suspended with its turn — the
    /// sweep writes no "presumed lost" and raises no `resume`; un-paused,
    /// the same stale checkout is the sweep's again.
    #[tokio::test]
    async fn sweep_skips_a_paused_owners_checkout() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        r.router.paused.lock().unwrap().insert("ops".into());
        r.tick(48 * 3_600_000);
        assert!(r.ledger.sweep(None).await.unwrap().is_empty());
        let c = r.ledger.get(&t.id).await.unwrap().checkout.unwrap();
        assert!(!c.orphaned && c.epoch == 1 && c.session == "s-ops", "{c:?}");
        assert!(
            !r.ledger
                .wakes()
                .await
                .unwrap()
                .iter()
                .any(|w| w.reason == WakeReason::Resume)
        );
        r.router.paused.lock().unwrap().remove("ops");
        assert_eq!(r.ledger.sweep(None).await.unwrap(), vec![t.id]);
    }

    /// 179 D3: a wake raised for a paused owner says it waits, not that it woke.
    #[tokio::test]
    async fn thread_line_says_queued_for_a_paused_owner() {
        let mut r = rig().await;
        r.router.paused.lock().unwrap().insert("ops".into());
        let t = r.task("agent:ops").await;
        let blocks = r
            .thread
            .0
            .lock()
            .unwrap()
            .get(t.thread.as_ref().unwrap())
            .cloned()
            .unwrap();
        assert!(
            blocks
                .iter()
                .any(|b| b.contains("**user** queued for ops (paused) (assigned)")),
            "{blocks:?}"
        );
        assert!(!blocks.iter().any(|b| b.contains("woke ops")), "{blocks:?}");
    }

    #[tokio::test]
    async fn send_back_wakes_owner_resumed_and_clears_backoff() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        r.set_state(&t.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        let mut backed = r.ledger.get(&t.id).await.unwrap();
        backed.no_progress_count = 3;
        backed.next_wake_after_ms = Some(r.clock.load(Ordering::SeqCst) + 600_000);
        r.ledger.save(&backed).await.unwrap();
        let t = r
            .ledger
            .move_to(&t.id, TaskState::Doing, None, None, None, "user", None)
            .await
            .unwrap();
        assert_eq!(
            (t.state, t.no_progress_count, t.next_wake_after_ms),
            (TaskState::Doing, 0, None)
        );
        let reasons: Vec<_> = r
            .ledger
            .wakes()
            .await
            .unwrap()
            .into_iter()
            .map(|w| (w.agent, w.reason))
            .collect();
        assert!(
            reasons.contains(&("ops".into(), WakeReason::Resumed)),
            "{reasons:?}"
        );
        let doc = t.thread.clone().unwrap();
        let blocks = r.thread.0.lock().unwrap().get(&doc).cloned().unwrap();
        assert!(
            blocks
                .iter()
                .any(|b| b.contains("**user** woke ops (resumed)")),
            "{blocks:?}"
        );
        assert!(
            r.ledger
                .dispatch()
                .await
                .unwrap()
                .iter()
                .any(|d| d.wake.agent == "ops"),
            "no back-off left"
        );
    }

    // ---- orphans, epochs, episodes (commit 3) ---------------------------------------

    #[tokio::test]
    async fn orphan_by_unreachable_engine_then_superseded() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        let others: HashSet<String> = HashSet::from(["build-a".to_owned()]);
        assert!(
            r.ledger.sweep(Some(&others)).await.unwrap().is_empty(),
            "first sight starts the timer"
        );
        r.tick(119_000);
        assert!(r.ledger.sweep(Some(&others)).await.unwrap().is_empty());
        // it came back: the timer restarts
        let with_mac: HashSet<String> = HashSet::from(["mac".to_owned()]);
        r.ledger.sweep(Some(&with_mac)).await.unwrap();
        r.tick(2_000);
        assert!(r.ledger.sweep(Some(&others)).await.unwrap().is_empty());
        r.tick(120_000);
        assert_eq!(
            r.ledger.sweep(Some(&others)).await.unwrap(),
            vec![t.id.clone()]
        );
        let o = r.ledger.get(&t.id).await.unwrap();
        let c = o.checkout.as_ref().unwrap();
        assert!(c.orphaned && c.epoch == 2 && c.session == "s-ops");
        assert_eq!(o.state, TaskState::Doing);
        assert!(
            r.ledger
                .wakes()
                .await
                .unwrap()
                .iter()
                .any(|w| w.agent == "ops" && w.reason == WakeReason::Resume)
        );
        assert!(
            r.ledger
                .events(&t.id)
                .await
                .unwrap()
                .iter()
                .any(|e| e.field == "checkout" && e.after.as_deref().unwrap().contains("orphaned"))
        );
        assert!(
            r.ledger.sweep(Some(&others)).await.unwrap().is_empty(),
            "orphaned once"
        );
        // the owner's new session takes it; the old session is superseded
        let n = r
            .ledger
            .checkout(&t.id, "s-ops-2", "agent:ops")
            .await
            .unwrap();
        assert_eq!(n.checkout.as_ref().unwrap().epoch, 3);
        let e = r
            .ledger
            .comment(&t.id, "done so far", true, "agent:ops", Some("s-ops"))
            .await
            .unwrap_err();
        assert!(e.starts_with("superseded"), "{e}");
        assert!(
            r.ledger
                .update(
                    &t.id,
                    TaskPatch {
                        state: Some(TaskState::Review),
                        ..Default::default()
                    },
                    "agent:ops",
                    Some("s-ops")
                )
                .await
                .unwrap_err()
                .starts_with("superseded")
        );
        r.ledger
            .comment(&t.id, "resumed", true, "agent:ops", Some("s-ops-2"))
            .await
            .unwrap();
        assert_eq!(
            r.ledger
                .get(&t.id)
                .await
                .unwrap()
                .checkout
                .unwrap()
                .progress_at_ms,
            r.clock.load(Ordering::SeqCst)
        );
    }

    /// 68 §4.4: the sweep takes a lost engine's session here before the
    /// `Resume` wake; the checkout then names this engine and is marked
    /// `taken`. A refused take keeps the progress-note fallback; a hung local
    /// session is never taken. 182: a legacy (unhomed) row on the lease holder —
    /// a homed task's checkout on another engine is fenced (M2c), not lost.
    #[tokio::test]
    async fn resume_takes_the_lost_engines_session() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        let mut c = r.ledger.get(&t.id).await.unwrap().checkout.unwrap();
        c.engine = "build-a".into();
        let mut moved = r.ledger.get(&t.id).await.unwrap();
        moved.checkout = Some(c);
        moved.home = None;
        r.ledger.save(&moved).await.unwrap();
        r.lease(true);
        let others: HashSet<String> = HashSet::from(["mac".to_owned()]);
        r.ledger.sweep(Some(&others)).await.unwrap();
        r.tick(120_000);
        assert_eq!(
            r.ledger.sweep(Some(&others)).await.unwrap(),
            vec![t.id.clone()]
        );
        assert_eq!(*r.taker.taken.lock().unwrap(), vec!["s-ops".to_owned()]);
        let c = r.ledger.get(&t.id).await.unwrap().checkout.unwrap();
        assert!(c.orphaned && c.taken && c.epoch == 2, "{c:?}");
        assert_eq!(
            (c.engine.as_str(), c.session.as_str()),
            ("mac", "s-ops"),
            "the checkout followed the session here"
        );
        assert!(
            r.ledger
                .wakes()
                .await
                .unwrap()
                .iter()
                .any(|w| w.agent == "ops" && w.reason == WakeReason::Resume)
        );
        assert!(
            r.thread
                .0
                .lock()
                .unwrap()
                .values()
                .flatten()
                .any(|b| b.contains("taken here (mac)"))
        );
        // the taken session keeps writing its progress notes
        r.ledger
            .comment(&t.id, "going on", true, "agent:ops", Some("s-ops"))
            .await
            .unwrap();

        // refused take: the note falls back, the checkout stays on the lost engine
        let t2 = r.task("agent:ops").await;
        r.ledger
            .checkout(&t2.id, "s-ops-2", "agent:ops")
            .await
            .unwrap();
        let mut moved = r.ledger.get(&t2.id).await.unwrap();
        moved.checkout.as_mut().unwrap().engine = "build-a".into();
        moved.home = None;
        r.ledger.save(&moved).await.unwrap();
        *r.taker.fail.lock().unwrap() = true;
        // build-a has been unreachable since the first sweep: orphaned at once.
        assert_eq!(
            r.ledger.sweep(Some(&others)).await.unwrap(),
            vec![t2.id.clone()]
        );
        let c = r.ledger.get(&t2.id).await.unwrap().checkout.unwrap();
        assert!(c.orphaned && !c.taken && c.engine == "build-a", "{c:?}");
        assert!(
            r.thread
                .0
                .lock()
                .unwrap()
                .values()
                .flatten()
                .any(|b| b.contains("resume from the last progress note"))
        );

        // a hung session on this engine is orphaned by staleness, never taken
        *r.taker.fail.lock().unwrap() = false;
        let t3 = r.task("agent:ops").await;
        r.ledger
            .checkout(&t3.id, "s-ops-3", "agent:ops")
            .await
            .unwrap();
        r.tick(901_000);
        assert_eq!(r.ledger.sweep(None).await.unwrap(), vec![t3.id.clone()]);
        assert_eq!(r.taker.taken.lock().unwrap().len(), 1);
        assert!(!r.ledger.get(&t3.id).await.unwrap().checkout.unwrap().taken);
    }

    #[tokio::test]
    async fn orphan_by_staleness() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        r.tick(899_000);
        assert!(r.ledger.sweep(None).await.unwrap().is_empty());
        r.ledger
            .comment(&t.id, "still going", true, "agent:ops", Some("s-ops"))
            .await
            .unwrap();
        r.tick(899_000);
        assert!(
            r.ledger.sweep(None).await.unwrap().is_empty(),
            "the note refreshed progress_at"
        );
        r.tick(2_000);
        // reachable engine, hung session
        let mac: HashSet<String> = HashSet::from(["mac".to_owned()]);
        assert_eq!(
            r.ledger.sweep(Some(&mac)).await.unwrap(),
            vec![t.id.clone()]
        );
        // stale wake claims of a moved desk are released
        let w = r
            .ledger
            .store
            .raise("ops", Some(&t.id), WakeReason::Manual, 0)
            .await
            .unwrap();
        r.ledger
            .store
            .claim(&w.id, Some("old-desk"), 0)
            .await
            .unwrap();
        r.router
            .desks
            .lock()
            .unwrap()
            .insert("ops".into(), "new-desk".into());
        r.ledger.sweep(None).await.unwrap();
        assert!(
            r.ledger
                .wakes()
                .await
                .unwrap()
                .iter()
                .find(|x| x.id == w.id)
                .unwrap()
                .claimed_by
                .is_none()
        );
    }

    /// WAKE-LIVE-CHILD D4: a checkout whose session (or a child of it) is at
    /// work, or was active recently, is not stale however old its progress
    /// note; an idle one past `stale_secs` is orphaned with a `resume` wake;
    /// an unknown session keeps the progress-note rule.
    #[tokio::test]
    async fn checkout_with_live_work_is_not_stale() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        r.tick(3_600_000);
        let now = r.clock.load(Ordering::SeqCst);
        let set = |r: &Rig, l: Liveness| {
            let p = r.probe.clone();
            async move { p.0.lock().await.insert("s-ops".into(), l) }
        };
        set(
            &r,
            Liveness {
                active_now: true,
                last_active_ms: None,
            },
        )
        .await;
        assert!(
            r.ledger.sweep(None).await.unwrap().is_empty(),
            "a running child is not lost"
        );
        set(
            &r,
            Liveness {
                active_now: false,
                last_active_ms: Some(now - 120_000),
            },
        )
        .await;
        assert!(
            r.ledger.sweep(None).await.unwrap().is_empty(),
            "active 2 min ago is not lost"
        );
        set(
            &r,
            Liveness {
                active_now: false,
                last_active_ms: Some(now - 1_200_000),
            },
        )
        .await;
        assert_eq!(r.ledger.sweep(None).await.unwrap(), vec![t.id.clone()]);
        let w = r.ledger.wakes().await.unwrap();
        assert!(
            w.iter()
                .any(|w| w.agent == "ops" && w.reason == WakeReason::Resume)
        );
        let doc = t.thread.clone().unwrap();
        assert!(
            r.thread.0.lock().unwrap()[&doc]
                .iter()
                .any(|b| b.contains("presumed lost; last activity 20 min ago")),
        );
        // Unknown session (no agent actor): the progress note alone decides.
        let t2 = r.task("agent:ops").await;
        r.ledger
            .checkout(&t2.id, "s-other", "agent:ops")
            .await
            .unwrap();
        r.tick(899_000);
        assert!(r.ledger.sweep(None).await.unwrap().is_empty());
        r.tick(2_000);
        assert_eq!(r.ledger.sweep(None).await.unwrap(), vec![t2.id.clone()]);
    }

    #[tokio::test]
    async fn episode_closing_blocks_leftover_tasks() {
        let mut r = rig().await;
        let left = r.task("agent:ops").await;
        let cont = r.task("agent:ops").await;
        let other = r.task("agent:ops").await;
        r.ledger
            .checkout(&left.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .checkout(&cont.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .checkout(&other.id, "s-elsewhere", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &cont.id,
                "continuing:schedule nightly",
                "agent:ops",
                Some("s-ops"),
            )
            .await
            .unwrap();
        let w = r
            .ledger
            .store
            .raise("ops", Some(&left.id), WakeReason::Manual, 0)
            .await
            .unwrap();
        r.ledger
            .store
            .claim(&w.id, Some("s-desk-ops"), 0)
            .await
            .unwrap();
        let blocked = r
            .ledger
            .episode_closing("ops", &["s-desk-ops".into(), "s-ops".into()])
            .await
            .unwrap();
        assert_eq!(blocked, vec![left.id.clone()]);
        let l = r.ledger.get(&left.id).await.unwrap();
        assert_eq!(
            (l.state, l.blockers.as_slice()),
            (TaskState::Blocked, &[NO_CONTINUATION.to_owned()][..])
        );
        assert_eq!(
            r.ledger.get(&cont.id).await.unwrap().state,
            TaskState::Doing
        );
        assert_eq!(
            r.ledger.get(&other.id).await.unwrap().state,
            TaskState::Doing
        );
        let wakes = r.ledger.wakes().await.unwrap();
        let w = wakes
            .iter()
            .find(|x| x.id == w.id)
            .expect("the desk's unfinished wake survives the episode");
        assert_eq!(
            w.claimed_by, None,
            "released for the next episode (67 §4.6), validated at dispatch"
        );
        assert!(wakes.iter().any(|x| x.agent == "lead"
            && x.reason == WakeReason::Review
            && x.task == Some(left.id.clone())));
    }

    #[tokio::test]
    async fn user_unblock_clears_system_blockers_and_wakes_resumed() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        let mut left = r.ledger.get(&t.id).await.unwrap();
        r.ledger
            .no_continuation(&mut left, "ops", "turn ended without a disposition")
            .await
            .unwrap();
        r.ledger
            .update(
                &t.id,
                TaskPatch {
                    blockers: Some(vec![NO_CONTINUATION.into(), "engine:repo:/x".into()]),
                    ..Default::default()
                },
                "system",
                None,
            )
            .await
            .unwrap();
        // an agent may not talk its way out
        assert!(
            r.ledger
                .move_to(&t.id, TaskState::Todo, None, None, None, "agent:ops", None)
                .await
                .unwrap_err()
                .contains("still blocked")
        );
        // the user's unblock clears both system blockers and lands in todo with a `resumed` wake
        let u = r
            .ledger
            .move_to(
                &t.id,
                TaskState::Todo,
                Some("go again"),
                None,
                None,
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            (u.state, u.blockers.as_slice(), u.no_progress_count),
            (TaskState::Todo, &[][..], 0)
        );
        let w = r.ledger.wakes().await.unwrap();
        assert!(w.iter().any(|x| x.agent == "ops"
            && x.reason == WakeReason::Resumed
            && x.task == Some(t.id.clone())));
        assert!(
            r.ledger
                .events(&t.id)
                .await
                .unwrap()
                .iter()
                .any(|e| e.field == "blockers" && e.after.as_deref() == Some(""))
        );
    }

    #[tokio::test]
    async fn user_unblock_keeps_decision_and_task_blockers() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        let other = r.task("agent:ops").await;
        let (decision, _) = r
            .ledger
            .escalate(&t.id, packet::Ask::new("which region?"), "agent:ops", None)
            .await
            .unwrap();
        let blockers: Vec<String> =
            vec![decision.clone(), NO_CONTINUATION.into(), other.id.0.clone()];
        r.ledger
            .update(
                &t.id,
                TaskPatch {
                    blockers: Some(blockers),
                    ..Default::default()
                },
                "system",
                None,
            )
            .await
            .unwrap();
        let err = r
            .ledger
            .move_to(&t.id, TaskState::Todo, None, None, None, "user", None)
            .await
            .unwrap_err();
        assert!(
            err.contains(&decision) && err.contains("a decision needs its answer"),
            "{err}"
        );
        assert!(
            err.contains(&other.id.0) && !err.contains(NO_CONTINUATION),
            "{err}"
        );
        // a refused unblock changes nothing
        let t2 = r.ledger.get(&t.id).await.unwrap();
        assert_eq!((t2.state, t2.blockers.len()), (TaskState::Blocked, 3));
        assert!(
            !r.ledger
                .wakes()
                .await
                .unwrap()
                .iter()
                .any(|x| x.reason == WakeReason::Resumed)
        );
    }

    // ---- schedules (commit 4) -----------------------------------------------------

    #[tokio::test]
    async fn schedule_fire_creates_coalesces_and_closes() {
        let mut r = rig().await;
        let t = r
            .ledger
            .create_for_schedule(
                "nightly",
                1_000,
                "ops",
                "<schedule>go</schedule>",
                Some("argo".into()),
            )
            .await
            .unwrap();
        assert_eq!(t.schedule, Some(("nightly".into(), 1_000)));
        assert_eq!(
            (t.owner.clone(), t.project.as_deref(), t.created_by.as_str()),
            (Owner::Agent("ops".into()), Some("argo"), "system")
        );
        assert_eq!(t.brief, "<schedule>go</schedule>");
        let w = r.ledger.wakes().await.unwrap();
        assert_eq!(
            (w.len(), w[0].reason, w[0].count),
            (1, WakeReason::Schedule, 1)
        );
        let again = r
            .ledger
            .create_for_schedule("nightly", 1_000, "ops", "<schedule>go</schedule>", None)
            .await
            .unwrap();
        assert_eq!(again.id, t.id);
        let w = r.ledger.wakes().await.unwrap();
        assert_eq!((w.len(), w[0].count), (1, 2));
        let doc = t.thread.clone().unwrap();
        assert!(
            r.thread.0.lock().unwrap()[&doc]
                .iter()
                .any(|b| b.contains("fired again (2×)"))
        );
        let next = r
            .ledger
            .create_for_schedule("nightly", 2_000, "ops", "p", None)
            .await
            .unwrap();
        assert_ne!(next.id, t.id);
        // WAKE-LIVE-CHILD T6: the first fire's wake reaches the desk; the
        // second waits behind it (reported once) and flows once it is finished.
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(d.len(), 1);
        let first = d.into_iter().next().unwrap();
        assert_eq!(
            (
                first.wake.agent.as_str(),
                first.wake.reason,
                first.task.map(|x| x.id)
            ),
            ("ops", WakeReason::Schedule, Some(t.id.clone()))
        );
        assert!(r.ledger.dispatch().await.unwrap().is_empty(), "ops is busy");
        assert_eq!(r.ledger.reported_busy.get("ops"), Some(&first.wake.id));
        r.ledger.finish_wake(&first.wake).await.unwrap();
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(
            (d.len(), d[0].task.as_ref().map(|x| x.id.clone())),
            (1, Some(next.id.clone()))
        );
        r.ledger.finish_wake(&d[0].wake).await.unwrap();
        // `until` passed: every open task of the schedule is done, reviewer system
        r.ledger
            .close_for_schedule("nightly", "done: until passed after 2 runs")
            .await
            .unwrap();
        for id in [&t.id, &next.id] {
            let d = r.ledger.get(id).await.unwrap();
            assert_eq!(
                (d.state, d.reviewer.clone()),
                (TaskState::Done, Some(Owner::System))
            );
            assert!(
                r.ledger
                    .events(id)
                    .await
                    .unwrap()
                    .iter()
                    .any(|e| e.field == "state" && e.after.as_deref() == Some("done"))
            );
        }
        assert_eq!(Owner::System.to_string(), "system");
        assert_eq!("system".parse::<Owner>(), Ok(Owner::System));
    }

    /// 130 E4: a client-stamped user (`user@companion`) is the user to the ledger.
    #[test]
    fn a_client_stamped_user_acts_for_anyone() {
        let ops = Owner::Agent("ops".into());
        assert!(acts_for("user@companion", &ops));
        assert!(acts_for("user", &ops));
        assert!(!acts_for("agent:lead", &ops));
        assert!(!acts_for("userx", &ops));
    }

    // ---- escalate (67 §11) --------------------------------------------------------

    #[tokio::test]
    async fn escalate_agent_manager_path() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        let (decision, manager) = r
            .ledger
            .escalate(
                &t.id,
                packet::Ask {
                    options: vec![packet::PacketOption {
                        label: "yes".into(),
                        description: None,
                    }],
                    ..packet::Ask::new("ship?")
                },
                "agent:ops",
                Some("s-ops"),
            )
            .await
            .unwrap();
        assert_eq!(manager, Owner::Agent("lead".into()));
        let b = r.ledger.get(&t.id).await.unwrap();
        assert_eq!(
            (b.state, b.blockers.clone()),
            (TaskState::Blocked, vec![decision.clone()])
        );
        assert!(
            r.ledger
                .wakes()
                .await
                .unwrap()
                .iter()
                .any(|w| w.agent == "lead" && w.reason == WakeReason::Answer)
        );
        let doc = t.thread.clone().unwrap();
        assert!(
            r.thread.0.lock().unwrap()[&doc]
                .iter()
                .any(|b| b.contains("Manager: answer with `decide"))
        );
        // the manager answers: blocker gone, back to doing (live checkout), owner woken `answer`
        r.ledger
            .answer_decision(&decision, "yes", "agent:lead", Some("s-lead"))
            .await
            .unwrap();
        let a = r.ledger.get(&t.id).await.unwrap();
        assert_eq!((a.state, a.blockers.is_empty()), (TaskState::Doing, true));
        assert!(
            r.ledger
                .wakes()
                .await
                .unwrap()
                .iter()
                .any(|w| w.agent == "ops" && w.reason == WakeReason::Answer)
        );
        assert!(
            r.thread.0.lock().unwrap()[&doc]
                .iter()
                .any(|b| b.contains("**decision** (`decision:") && b.ends_with("yes"))
        );
        // nothing is blocked on it any more
        assert_eq!(
            r.ledger
                .answer_decision(&decision, "again", "user", None)
                .await,
            Err(format!("no task is blocked on {decision}"))
        );
    }

    #[tokio::test]
    async fn escalate_user_path() {
        let mut r = rig().await;
        let t = r.task("agent:lead").await;
        board(&r.thread, "b1", &packet::DECISION_SECTIONS);
        let ask = packet::Ask {
            summary: Some("Spend or save.".into()),
            board: Some("b1".into()),
            if_wrong: Some("low, the budget line moves back".into()),
            ..packet::Ask::new("budget?")
        };
        let (_, manager) = r
            .ledger
            .escalate(&t.id, ask, "agent:lead", None)
            .await
            .unwrap();
        assert_eq!(manager, Owner::User);
        let w = r.ledger.wakes().await.unwrap();
        assert!(
            w.iter().all(|x| x.reason != WakeReason::Answer),
            "no agent wake for the user"
        );
        assert_eq!(r.ledger.get(&t.id).await.unwrap().state, TaskState::Blocked);
        // the user is the top of the line
        assert!(
            r.ledger
                .escalate(&t.id, packet::Ask::new("?"), "user", None)
                .await
                .is_err()
        );
    }

    // ---- packets (101 DECISION-SURFACE) ----------------------------------------

    fn code_pointer() -> packet::Pointer {
        packet::Pointer {
            kind: packet::PointerKind::Code,
            ref_: "src/x.rs#L12-L14".into(),
            title: "the retry".into(),
            note: Some("three attempts".into()),
            text: Some("a\nb\nc".into()),
            root: Some("/repo".into()),
        }
    }

    /// 101 D1 + R1/R2: an escalation to the user without a summary, without a
    /// board, with a board that does not exist, is a note, or lacks the skeleton
    /// writes nothing; the thread, blockers, wakes and packets stay as they were.
    #[tokio::test]
    async fn escalate_to_user_needs_a_summary_and_a_board() {
        let mut r = rig().await;
        let t = r.task("agent:lead").await;
        let doc = t.thread.clone().unwrap();
        let before = r.thread.0.lock().unwrap()[&doc].len();
        let e = r
            .ledger
            .escalate(&t.id, packet::Ask::new("budget?"), "agent:lead", None)
            .await
            .unwrap_err();
        assert!(e.contains("needs a `board`"), "{e}");
        assert!(e.contains("`## What you're deciding`"), "{e}");
        let with = |board: &str| packet::Ask {
            summary: Some("Spend or save.".into()),
            board: Some(board.into()),
            if_wrong: Some("low, the budget line moves back".into()),
            ..packet::Ask::new("budget?")
        };
        let e = r
            .ledger
            .escalate(&t.id, with("nope"), "agent:lead", None)
            .await
            .unwrap_err();
        assert_eq!(e, "board `nope` does not exist");
        r.thread.append("n1", "# Just a note").await;
        let e = r
            .ledger
            .escalate(&t.id, with("n1"), "agent:lead", None)
            .await
            .unwrap_err();
        assert_eq!(
            e,
            "`n1` is a note, not a board (create it with doc_create(kind=\"board\"))"
        );
        board(&r.thread, "b0", &["What you're deciding", "The picture"]);
        let e = r
            .ledger
            .escalate(&t.id, with("b0"), "agent:lead", None)
            .await
            .unwrap_err();
        assert!(
            e.starts_with(
                "board `b0`: section 2 of a decision board must be `## Why it matters to you`"
            ),
            "{e}"
        );
        board(&r.thread, "b1", &packet::DECISION_SECTIONS);
        let e = r
            .ledger
            .escalate(
                &t.id,
                packet::Ask {
                    summary: None,
                    ..with("b1")
                },
                "agent:lead",
                None,
            )
            .await
            .unwrap_err();
        assert!(e.contains("needs a `summary`"), "{e}");
        assert_eq!(
            r.thread.0.lock().unwrap()[&doc].len(),
            before,
            "no thread line"
        );
        let a = r.ledger.get(&t.id).await.unwrap();
        assert_eq!((a.state, a.blockers.is_empty()), (TaskState::Todo, true));
        assert!(
            r.ledger
                .wakes()
                .await
                .unwrap()
                .iter()
                .all(|w| w.reason != WakeReason::Answer)
        );
        assert!(
            r.ledger
                .packets_for(std::slice::from_ref(&t.id))
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// 101 §3: the packet is stored under the decision key and mirrored into the thread.
    #[tokio::test]
    async fn escalate_with_a_packet_stores_and_mirrors_it() {
        let mut r = rig().await;
        let t = r.task("agent:lead").await;
        let ask = packet::Ask {
            summary: Some("## Why\n\nThe retry loop doubles cost.".into()),
            options: vec![
                packet::PacketOption {
                    label: "keep".into(),
                    description: None,
                },
                packet::PacketOption {
                    label: "cap at 3".into(),
                    description: Some("cheaper, rare misses".into()),
                },
            ],
            recommended: Some(1),
            pointers: vec![code_pointer()],
            if_wrong: Some("medium, a week of extra retries".into()),
            ..packet::Ask::new("retry policy?")
        };
        let e = r
            .ledger
            .escalate(&t.id, ask.clone(), "agent:lead", None)
            .await
            .unwrap_err();
        assert!(e.contains("needs a `board`"), "{e}");
        board(&r.thread, "b1", &packet::DECISION_SECTIONS);
        let ask = packet::Ask {
            board: Some("b1".into()),
            ..ask
        };
        let (decision, _) = r
            .ledger
            .escalate(&t.id, ask, "agent:lead", None)
            .await
            .unwrap();
        let p = r.ledger.packet(&decision).await.unwrap().expect("stored");
        assert_eq!(
            (p.kind, p.task.clone()),
            (packet::PacketKind::Decision, t.id.clone())
        );
        assert_eq!(p.question.as_deref(), Some("retry policy?"));
        assert_eq!(p.recommended, Some(1));
        assert_eq!(p.pointers, vec![code_pointer()]);
        assert_eq!(p.by, "agent:lead");
        assert_eq!(p.board.as_deref(), Some("b1"));
        let doc = t.thread.clone().unwrap();
        let blocks = r.thread.0.lock().unwrap()[&doc].clone();
        let block = blocks
            .iter()
            .find(|b| b.contains("**decision requested**"))
            .expect("thread block");
        assert!(block.contains("The retry loop doubles cost."), "{block}");
        assert!(
            block.contains("- keep\n- cap at 3 (recommended) — cheaper, rare misses"),
            "{block}"
        );
        assert!(
            block.contains("Look at:\n- the retry (`src/x.rs#L12-L14`) — three attempts"),
            "{block}"
        );
        assert!(block.contains("Manager: answer with `decide"), "{block}");
        assert!(
            block.contains("\n\nBoard: theuth://notes/b1\n\n"),
            "{block}"
        );
        assert_eq!(
            r.ledger
                .packets_for(std::slice::from_ref(&t.id))
                .await
                .unwrap(),
            vec![p]
        );
        assert_eq!(r.ledger.packet("decision:nope").await.unwrap(), None);
        // the answer path is unchanged
        r.ledger
            .answer_decision(&decision, "cap at 3", "user", None)
            .await
            .unwrap();
        assert!(r.ledger.get(&t.id).await.unwrap().blockers.is_empty());
    }

    /// 207: `lead` (manager: the user) escalates with a packet; `checkout` first when asked.
    async fn escalated_to_user(r: &mut Rig, checkout: bool) -> (Task, String) {
        let t = r.task("agent:lead").await;
        if checkout {
            r.ledger
                .checkout(&t.id, "s-lead", "agent:lead")
                .await
                .unwrap();
        }
        board(&r.thread, "b1", &packet::DECISION_SECTIONS);
        let ask = packet::Ask {
            summary: Some("Spend or save.".into()),
            board: Some("b1".into()),
            if_wrong: Some("low, the budget line moves back".into()),
            ..packet::Ask::new("budget?")
        };
        let (decision, manager) = r
            .ledger
            .escalate(&t.id, ask, "agent:lead", None)
            .await
            .unwrap();
        assert_eq!(manager, Owner::User);
        (t, decision)
    }

    /// 207: the thread line, the packet stamp and the disposition event of a left decision.
    async fn assert_left(r: &Rig, t: &Task, decision: &str) {
        let doc = t.thread.clone().unwrap();
        let line = format!(
            "**decision** (`{decision}`): left to the agent — the user did not decide; choose yourself"
        );
        assert!(
            r.thread.0.lock().unwrap()[&doc]
                .iter()
                .any(|b| b.starts_with("**user** (") && b.ends_with(&line)),
            "thread line missing"
        );
        let p = r.ledger.packet(decision).await.unwrap().unwrap();
        assert_eq!(p.left_to_agent_ms, Some(r.clock.load(Ordering::SeqCst)));
        assert!(
            r.ledger
                .events(&t.id)
                .await
                .unwrap()
                .iter()
                .any(|e| e.field == "disposition"
                    && e.after.as_deref() == Some(&format!("left_to_agent:{decision}")[..]))
        );
    }

    /// 207: a live `escalate` left to the agent: the blocker goes, the task is back under
    /// its checkout, and nobody is woken.
    #[tokio::test]
    async fn leave_decision_live_unblocks_without_a_wake() {
        let mut r = rig().await;
        let (t, decision) = escalated_to_user(&mut r, true).await;
        assert_eq!(r.ledger.get(&t.id).await.unwrap().state, TaskState::Blocked);
        let wakes = r.ledger.wakes().await.unwrap();
        r.tick(1_000);
        r.ledger
            .leave_decision(&decision, "user", true)
            .await
            .unwrap();
        let a = r.ledger.get(&t.id).await.unwrap();
        assert_eq!((a.state, a.blockers.is_empty()), (TaskState::Doing, true));
        assert_eq!(r.ledger.wakes().await.unwrap(), wakes, "no wake raised");
        assert_left(&r, &t, &decision).await;

        // without a checkout the task goes back to `todo`
        let (t, decision) = escalated_to_user(&mut r, false).await;
        let wakes = r.ledger.wakes().await.unwrap();
        r.ledger
            .leave_decision(&decision, "user", true)
            .await
            .unwrap();
        let a = r.ledger.get(&t.id).await.unwrap();
        assert_eq!((a.state, a.blockers.is_empty()), (TaskState::Todo, true));
        assert_eq!(r.ledger.wakes().await.unwrap(), wakes, "no wake raised");
    }

    /// 207: a parked decision left to the agent: the blocker becomes `left:decision:<id>`,
    /// the task stays blocked, nobody is woken; a second leave finds nothing blocked on it.
    #[tokio::test]
    async fn leave_decision_parked_keeps_a_left_blocker() {
        let mut r = rig().await;
        let (t, decision) = escalated_to_user(&mut r, true).await;
        let wakes = r.ledger.wakes().await.unwrap();
        r.tick(1_000);
        r.ledger
            .leave_decision(&decision, "user", false)
            .await
            .unwrap();
        let a = r.ledger.get(&t.id).await.unwrap();
        assert_eq!(
            (a.state, a.blockers),
            (
                TaskState::Blocked,
                vec![format!("{}{decision}", crate::LEFT_PREFIX)]
            )
        );
        assert_eq!(r.ledger.wakes().await.unwrap(), wakes, "no wake raised");
        assert_left(&r, &t, &decision).await;
        assert_eq!(
            r.ledger.leave_decision(&decision, "user", false).await,
            Err(format!("no task is blocked on {decision}"))
        );
    }

    /// 207: leaving a decision to the agent never changes what closing the episode does:
    /// a task whose agent said `continuing` stays `doing`; one whose agent said nothing is
    /// blocked `no continuation`, as without the leave.
    #[tokio::test]
    async fn left_decision_does_not_change_episode_closing() {
        let mut r = rig().await;
        let (cont, d1) = escalated_to_user(&mut r, true).await;
        r.ledger
            .note_disposition(
                &cont.id,
                "continuing:after the budget call",
                "agent:lead",
                Some("s-lead"),
            )
            .await
            .unwrap();
        let (silent, d2) = escalated_to_user(&mut r, true).await;
        for d in [&d1, &d2] {
            r.ledger.leave_decision(d, "user", true).await.unwrap();
        }
        for t in [&cont, &silent] {
            assert_eq!(r.ledger.get(&t.id).await.unwrap().state, TaskState::Doing);
        }
        let blocked = r
            .ledger
            .episode_closing("lead", &["s-lead".into()])
            .await
            .unwrap();
        assert_eq!(blocked, vec![silent.id.clone()]);
        assert_eq!(
            r.ledger.get(&cont.id).await.unwrap().state,
            TaskState::Doing
        );
    }

    /// 101 D1: an agent audience needs no packet; one is stored when given.
    #[tokio::test]
    async fn escalate_to_an_agent_keeps_the_packet_optional() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        let (d1, m) = r
            .ledger
            .escalate(&t.id, packet::Ask::new("ship?"), "agent:ops", None)
            .await
            .unwrap();
        assert_eq!(m, Owner::Agent("lead".into()));
        assert_eq!(r.ledger.packet(&d1).await.unwrap(), None);
        let ask = packet::Ask {
            summary: Some("because".into()),
            ..packet::Ask::new("ship?")
        };
        let (d2, _) = r
            .ledger
            .escalate(&t.id, ask, "agent:ops", None)
            .await
            .unwrap();
        assert!(r.ledger.packet(&d2).await.unwrap().is_some());
    }

    /// 101 §3 caps surface from `escalate`; nothing is written on refusal.
    #[tokio::test]
    async fn escalate_refuses_over_cap_packets_before_writing() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        let ask = packet::Ask {
            summary: Some("x".repeat(packet::SUMMARY_MAX + 1)),
            ..packet::Ask::new("?")
        };
        let e = r
            .ledger
            .escalate(&t.id, ask, "agent:ops", None)
            .await
            .unwrap_err();
        assert!(e.contains("`summary`") && e.contains("16 KiB"), "{e}");
        assert!(r.ledger.get(&t.id).await.unwrap().blockers.is_empty());
    }

    fn desk_ask() -> packet::Ask {
        packet::Ask {
            summary: Some("Approve the autopay PR.".into()),
            board: Some("b1".into()),
            options: vec![
                packet::PacketOption {
                    label: "approve".into(),
                    description: Some("ships today".into()),
                },
                packet::PacketOption {
                    label: "hold".into(),
                    description: None,
                },
            ],
            recommended: Some(1),
            pointers: vec![code_pointer()],
            items: vec![packet::Item {
                id: "a-rec".into(),
                title: "A record".into(),
                description: None,
                options: vec![packet::PacketOption {
                    label: "add".into(),
                    description: None,
                }],
                recommended: Some(0),
            }],
            if_wrong: Some("high, autopay charges real cards".into()),
            ..packet::Ask::new("approve PR 42?")
        }
    }

    fn backs(option: Option<u32>) -> packet::Recommendation {
        packet::Recommendation {
            text: "Low risk; CI is green.".into(),
            option,
        }
    }

    /// 103 F1: the desk escalates with a full packet to its manager (lead); lead
    /// forwards with an empty question and a recommendation. The new packet
    /// inherits question, summary, board, options, recommended, pointers and
    /// items; the inherited board satisfies D1 for the user; the thread block's
    /// second line names the parent; the parent decision is untouched.
    #[tokio::test]
    async fn escalate_forwards_the_parent_packet_with_a_recommendation() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        board(&r.thread, "b1", &packet::DECISION_SECTIONS);
        let (d1, m) = r
            .ledger
            .escalate(&t.id, desk_ask(), "agent:ops", None)
            .await
            .unwrap();
        assert_eq!(m, Owner::Agent("lead".into()));
        r.tick(1000);
        let (d2, m) = r
            .ledger
            .escalate(
                &t.id,
                packet::Ask {
                    recommendation: Some(backs(Some(0))),
                    ..packet::Ask::new("")
                },
                "agent:lead",
                Some("s-lead"),
            )
            .await
            .unwrap();
        assert_eq!(m, Owner::User);
        assert_ne!(d1, d2);
        let parent = r.ledger.packet(&d1).await.unwrap().unwrap();
        let p = r.ledger.packet(&d2).await.unwrap().unwrap();
        assert_eq!(p.by, "agent:lead");
        assert_eq!(p.to.as_deref(), Some("user"), "106: addressed to the user");
        assert_eq!(parent.to.as_deref(), Some("agent:lead"));
        assert_eq!(p.question.as_deref(), Some("approve PR 42?"));
        assert_eq!(p.summary, "Approve the autopay PR.");
        assert_eq!(p.board.as_deref(), Some("b1"));
        assert_eq!(p.options, parent.options);
        assert_eq!(p.recommended, Some(1));
        assert_eq!(p.pointers, vec![code_pointer()]);
        assert_eq!(p.items, parent.items);
        assert_eq!(p.recommendation, Some(backs(Some(0))));
        assert_eq!(parent.recommendation, None, "the parent is untouched");
        let doc = t.thread.clone().unwrap();
        let blocks = r.thread.0.lock().unwrap()[&doc].clone();
        let block = blocks
            .iter()
            .find(|b| b.contains(&format!("**decision requested** (`{d2}`)")))
            .expect("thread block");
        assert!(
            block.contains(&format!(
                "**decision requested** (`{d2}`)\nforwarded from {d1} by agent:lead\n\nRecommendation: approve — Low risk; CI is green.\n\napprove PR 42?\n\nApprove the autopay PR.\n\nBoard: theuth://notes/b1\n\nIf wrong: high, autopay charges real cards\n\nOptions:\n- approve — ships today\n- hold (recommended)\n"
            )),
            "{block}"
        );
        assert!(
            block.contains("Items:\n1. A record: add (recommended)\n"),
            "{block}"
        );
        // the parent's block has no forwarded line
        assert!(
            !blocks
                .iter()
                .find(|b| b.contains(&format!("(`{d1}`)")))
                .unwrap()
                .contains("forwarded from")
        );
        let b = r.ledger.get(&t.id).await.unwrap();
        assert_eq!(b.blockers, vec![d1.clone(), d2.clone()]);
        // 106 F-3: the user answers the forward → lead (the forwarder, not the
        // owner) is woken `answer`; d1 still blocks, so no owner wake.
        for d in r.ledger.dispatch().await.unwrap() {
            r.ledger.finish_wake(&d.wake).await.unwrap();
        }
        assert!(r.ledger.wakes().await.unwrap().is_empty());
        r.ledger
            .answer_decision(&d2, "approve", "user", None)
            .await
            .unwrap();
        assert_eq!(
            r.ledger.get(&t.id).await.unwrap().blockers,
            vec![d1.clone()]
        );
        let w = r.ledger.wakes().await.unwrap();
        assert_eq!(
            w.iter()
                .map(|w| (w.agent.as_str(), w.reason))
                .collect::<Vec<_>>(),
            vec![("lead", WakeReason::Answer)],
            "{w:?}"
        );
        for d in r.ledger.dispatch().await.unwrap() {
            r.ledger.finish_wake(&d.wake).await.unwrap();
        }
        // lead answers the parent with `decide`: the owner is woken as today, lead is not
        r.ledger
            .answer_decision(&d1, "approve", "agent:lead", Some("s-lead"))
            .await
            .unwrap();
        assert!(r.ledger.get(&t.id).await.unwrap().blockers.is_empty());
        let w = r.ledger.wakes().await.unwrap();
        assert!(
            w.iter()
                .any(|w| w.agent == "ops" && w.reason == WakeReason::Answer),
            "{w:?}"
        );
        assert!(w.iter().all(|w| w.agent != "lead"), "{w:?}");
    }

    /// 103 F1: a manager that passes its own fields keeps them; only the empty
    /// ones are inherited (own options drop the parent's `recommended`).
    #[tokio::test]
    async fn escalate_forward_keeps_the_callers_own_fields() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        board(&r.thread, "b1", &packet::DECISION_SECTIONS);
        let (d1, _) = r
            .ledger
            .escalate(&t.id, desk_ask(), "agent:ops", None)
            .await
            .unwrap();
        let (d2, _) = r
            .ledger
            .escalate(
                &t.id,
                packet::Ask {
                    summary: Some("Lead's abstract.".into()),
                    options: vec![packet::PacketOption {
                        label: "ship".into(),
                        description: None,
                    }],
                    recommendation: Some(backs(None)),
                    ..packet::Ask::new("ship it?")
                },
                "agent:lead",
                None,
            )
            .await
            .unwrap();
        let p = r.ledger.packet(&d2).await.unwrap().unwrap();
        assert_eq!(p.question.as_deref(), Some("ship it?"));
        assert_eq!(p.summary, "Lead's abstract.");
        assert_eq!(p.options.len(), 1);
        assert_eq!(p.recommended, None);
        assert_eq!(p.board.as_deref(), Some("b1"), "inherited");
        assert_eq!(p.pointers, vec![code_pointer()], "inherited");
        assert_eq!(p.items.len(), 1, "inherited");
        let doc = t.thread.clone().unwrap();
        let blocks = r.thread.0.lock().unwrap()[&doc].clone();
        let block = blocks
            .iter()
            .find(|b| b.contains(&format!("(`{d2}`)")))
            .unwrap();
        assert!(block.contains(&format!("\nforwarded from {d1} by agent:lead\n\nRecommendation: Low risk; CI is green.\n\nship it?")), "{block}");
    }

    /// 103 F1: no parent (no decision blocker, or only the caller's own) → plain
    /// behaviour: the empty question stays empty, D1 refuses without a board.
    #[tokio::test]
    async fn escalate_without_a_parent_inherits_nothing() {
        let mut r = rig().await;
        let t = r.task("agent:lead").await;
        let e = r
            .ledger
            .escalate(
                &t.id,
                packet::Ask {
                    recommendation: Some(backs(None)),
                    ..packet::Ask::new("")
                },
                "agent:lead",
                None,
            )
            .await
            .unwrap_err();
        assert!(e.contains("needs a `board`"), "{e}");
        assert!(r.ledger.get(&t.id).await.unwrap().blockers.is_empty());
        // ops' own earlier decision is not a parent for ops
        let o = r.task("agent:ops").await;
        let (d1, _) = r
            .ledger
            .escalate(&o.id, desk_ask(), "agent:ops", None)
            .await
            .unwrap();
        let (d2, _) = r
            .ledger
            .escalate(&o.id, packet::Ask::new(""), "agent:ops", None)
            .await
            .unwrap();
        let p = r.ledger.packet(&d2).await.unwrap();
        assert_eq!(p, None, "no packet without a parent or a summary");
        let doc = o.thread.clone().unwrap();
        let blocks = r.thread.0.lock().unwrap()[&doc].clone();
        let block = blocks
            .iter()
            .find(|b| b.contains(&format!("(`{d2}`)")))
            .unwrap();
        assert!(!block.contains("forwarded from"), "{block}");
        assert!(!block.contains(&d1), "{block}");
    }

    /// 103 F3: a bundle round-trips through the store and reads back from `packets_for`.
    #[tokio::test]
    async fn escalate_stores_items_round_trip() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        let items: Vec<packet::Item> = (0..3)
            .map(|i| packet::Item {
                id: format!("rec-{i}"),
                title: format!("Record {i}"),
                description: (i == 0).then(|| "the apex".to_owned()),
                options: vec![
                    packet::PacketOption {
                        label: "add".into(),
                        description: None,
                    },
                    packet::PacketOption {
                        label: "skip".into(),
                        description: Some("later".into()),
                    },
                ],
                recommended: (i < 2).then_some(0),
            })
            .collect();
        let (d, _) = r
            .ledger
            .escalate(
                &t.id,
                packet::Ask {
                    items: items.clone(),
                    ..packet::Ask::new("DNS records?")
                },
                "agent:ops",
                None,
            )
            .await
            .unwrap();
        let p = r
            .ledger
            .packet(&d)
            .await
            .unwrap()
            .expect("stored for items alone");
        assert_eq!(p.items, items);
        assert_eq!(
            r.ledger
                .packets_for(std::slice::from_ref(&t.id))
                .await
                .unwrap()[0]
                .items,
            items
        );
        let doc = t.thread.clone().unwrap();
        let blocks = r.thread.0.lock().unwrap()[&doc].clone();
        let block = blocks.iter().find(|b| b.contains("Items:")).unwrap();
        assert!(
            block.contains("Items:\n1. Record 0 — the apex: add (recommended) | skip\n2. Record 1: add (recommended) | skip\n3. Record 2: add | skip\n"),
            "{block}"
        );
        // the answer is plain text through `answer_decision`
        r.ledger
            .answer_decision(
                &d,
                "1. Record 0: add\n2. Record 1: add\n3. Record 2: skip",
                "agent:lead",
                None,
            )
            .await
            .unwrap();
        assert!(r.ledger.get(&t.id).await.unwrap().blockers.is_empty());
    }

    /// 101 D3: `review_packet` replaces the row and writes `**review requested**`;
    /// `effective_reviewer` follows `update`'s resolution.
    #[tokio::test]
    async fn review_packet_replaces_and_mirrors() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        assert_eq!(
            r.ledger.effective_reviewer(&t, None),
            Owner::Agent("lead".into()),
            "nobody named → the manager"
        );
        assert_eq!(
            r.ledger.effective_reviewer(&t, Some(&Owner::User)),
            Owner::User
        );
        assert_eq!(
            r.ledger.effective_reviewer(&t, Some(&t.owner)),
            Owner::Agent("lead".into()),
            "self without done_when → the manager"
        );
        let lead = r.task("agent:lead").await;
        assert_eq!(r.ledger.effective_reviewer(&lead, None), Owner::User);
        let mine = r.task("user").await;
        assert_eq!(r.ledger.effective_reviewer(&mine, None), Owner::User);

        let review = |summary: &str, board: Option<&str>, pointers, checks| crate::ReviewPacket {
            id: t.id.clone(),
            summary: summary.into(),
            board: board.map(str::to_owned),
            pointers,
            checks,
            options: vec![],
            recommended: None,
            if_wrong: None,
            actor: "agent:ops".into(),
        };
        let p1 = r
            .ledger
            .review_packet(review("first", None, vec![code_pointer()], vec![]))
            .await
            .unwrap();
        assert_eq!(p1.key, format!("review:{}", t.id));
        r.tick(10);
        let checks = vec![packet::Check {
            text: "tests".into(),
            done: true,
            note: None,
        }];
        let p2 = r
            .ledger
            .review_packet(review("second", Some("rb1"), vec![code_pointer()], checks))
            .await
            .unwrap();
        let all = r
            .ledger
            .packets_for(std::slice::from_ref(&t.id))
            .await
            .unwrap();
        assert_eq!(all, vec![p2.clone()], "one row, the latest");
        assert_eq!(p2.board.as_deref(), Some("rb1"));
        assert_eq!(r.ledger.packet(&p1.key).await.unwrap(), Some(p2));
        let doc = t.thread.clone().unwrap();
        let blocks = r.thread.0.lock().unwrap()[&doc].clone();
        assert_eq!(
            blocks
                .iter()
                .filter(|b| b.contains("**review requested**"))
                .count(),
            2
        );
        assert!(blocks.last().unwrap().contains("- [x] tests"));
        let e = r
            .ledger
            .review_packet(review(
                "x",
                None,
                vec![],
                (0..13)
                    .map(|_| packet::Check {
                        text: "c".into(),
                        done: false,
                        note: None,
                    })
                    .collect(),
            ))
            .await;
        assert!(e.is_ok(), "checks are uncapped");
    }

    #[tokio::test]
    async fn mention_comments_and_wakes_owner() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        // While `Assigned` is still unclaimed, `mention` records the comment in the
        // thread and coalesces into the unclaimed `Assigned` wake (carrying the
        // comment text in `<comments>`).
        r.ledger.mention(&t.id, "any news?", "user").await.unwrap();
        let doc = t.thread.clone().unwrap();
        assert!(
            r.thread.0.lock().unwrap()[&doc]
                .iter()
                .any(|b| b.starts_with("**user**") && b.ends_with("any news?"))
        );
        let first = r.ledger.dispatch().await.unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].wake.reason, WakeReason::Assigned);
        assert_eq!(first[0].wake.count, 2);
        assert!(first[0].comments.iter().any(|c| c.text == "any news?"));
        r.ledger.delivered(&first[0].wake, None).await.unwrap();
        r.ledger.finish_wake(&first[0].wake).await.unwrap();
        // Once no higher-priority wake is unclaimed, `mention` raises a `Mention` wake.
        r.ledger.mention(&t.id, "follow up?", "user").await.unwrap();
        assert!(
            r.ledger
                .wakes()
                .await
                .unwrap()
                .iter()
                .any(|w| w.agent == "ops" && w.reason == WakeReason::Mention)
        );
    }

    #[tokio::test]
    async fn mark_answered_dedups() {
        let r = rig().await;
        assert!(
            r.ledger
                .store
                .mark_answered("+15550100", 17, 1)
                .await
                .unwrap()
        );
        assert!(
            !r.ledger
                .store
                .mark_answered("+15550100", 17, 2)
                .await
                .unwrap()
        );
        assert!(
            r.ledger
                .store
                .mark_answered("+15550100", 18, 3)
                .await
                .unwrap()
        );
    }

    // ---- 132 ATTENTION-ROWS-AND-ORDER ---------------------------------------------

    /// D5: the same actor's second escalation to the user on a task already waiting
    /// on one is refused with nothing written; another actor's forward still lands.
    #[tokio::test]
    async fn escalate_refuses_the_same_actors_second_ask_to_the_user() {
        let mut r = rig().await;
        let t = r.task("agent:lead").await; // lead reports to the user
        board(&r.thread, "b1", &packet::DECISION_SECTIONS);
        let ask = || packet::Ask {
            summary: Some("Spend or save.".into()),
            board: Some("b1".into()),
            if_wrong: Some("low".into()),
            ..packet::Ask::new("budget?")
        };
        let (d1, _) = r
            .ledger
            .escalate(&t.id, ask(), "agent:lead", None)
            .await
            .unwrap();
        let doc = t.thread.clone().unwrap();
        let before = r.thread.0.lock().unwrap()[&doc].len();
        let wakes = r.ledger.wakes().await.unwrap().len();
        let e = r
            .ledger
            .escalate(&t.id, ask(), "agent:lead", None)
            .await
            .unwrap_err();
        assert_eq!(e, already_waiting(&d1));
        assert!(
            e.starts_with(&format!("{d1} is already waiting on the user")),
            "{e}"
        );
        assert_eq!(
            r.thread.0.lock().unwrap()[&doc].len(),
            before,
            "no thread line"
        );
        assert_eq!(r.ledger.wakes().await.unwrap().len(), wakes, "no wake");
        assert_eq!(
            r.ledger.get(&t.id).await.unwrap().blockers,
            vec![d1.clone()]
        );
        // answered → a new one is fine again
        r.ledger
            .answer_decision(&d1, "spend", "user", None)
            .await
            .unwrap();
        assert!(
            r.ledger
                .escalate(&t.id, ask(), "agent:lead", None)
                .await
                .is_ok()
        );

        // another actor's forward of ops's own packet is not a duplicate
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        board(&r.thread, "b1", &packet::DECISION_SECTIONS);
        let (d1, m) = r
            .ledger
            .escalate(&t.id, desk_ask(), "agent:ops", None)
            .await
            .unwrap();
        assert_eq!(m, Owner::Agent("lead".into()));
        let (d2, m) = r
            .ledger
            .escalate(&t.id, packet::Ask::new(""), "agent:lead", None)
            .await
            .unwrap();
        assert_eq!(m, Owner::User);
        assert_ne!(d1, d2);
        let p = r.ledger.packet(&d2).await.unwrap().unwrap();
        assert_eq!(
            p.if_wrong.as_deref(),
            Some("high, autopay charges real cards"),
            "if_wrong is inherited on forward"
        );
        // the thread block mirrors it
        let doc = t.thread.clone().unwrap();
        let blocks = r.thread.0.lock().unwrap()[&doc].clone();
        assert!(
            blocks
                .iter()
                .any(|b| b.contains("\n\nIf wrong: high, autopay charges real cards\n\nOptions:")),
            "{blocks:?}"
        );
        // ops's own task is already waiting on the user through lead's forward:
        // ops asking again is still the same actor on a new packet addressed to lead, not the user → allowed
        // but lead asking again is refused.
        let e = r
            .ledger
            .escalate(&t.id, packet::Ask::new(""), "agent:lead", None)
            .await
            .unwrap_err();
        assert_eq!(e, already_waiting(&d2));
        // D5 tool: what waits on the user, per line
        let w = r.ledger.waiting_on_user("agent:lead").await.unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(
            (w[0].key.as_str(), w[0].kind),
            (d2.as_str(), packet::PacketKind::Decision)
        );
        assert_eq!(w[0].head, "approve PR 42?");
        assert_eq!(w[0].title, "fix deploy");
        assert_eq!(
            r.ledger.waiting_on_user("agent:ops").await.unwrap().len(),
            1,
            "ops owns it"
        );
        assert!(
            r.ledger
                .waiting_on_user("agent:other")
                .await
                .unwrap()
                .is_empty(),
            "not their line"
        );
        assert_eq!(r.ledger.waiting_on_user("user").await.unwrap().len(), 1);
    }

    /// D2: an over-cap `if_wrong` is refused before anything is written, for any audience.
    #[tokio::test]
    async fn escalate_refuses_an_over_cap_if_wrong_before_writing() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        let doc = t.thread.clone().unwrap();
        let before = r.thread.0.lock().unwrap()[&doc].len();
        let e = r
            .ledger
            .escalate(
                &t.id,
                packet::Ask {
                    if_wrong: Some("w".repeat(packet::IF_WRONG_MAX + 1)),
                    ..packet::Ask::new("ship?")
                },
                "agent:ops",
                None,
            )
            .await
            .unwrap_err();
        assert!(e.contains("`if_wrong`") && e.contains("200"), "{e}");
        assert_eq!(r.thread.0.lock().unwrap()[&doc].len(), before);
        assert!(r.ledger.get(&t.id).await.unwrap().blockers.is_empty());
    }

    /// D3: a review may offer ≤ 4 next moves; `task_move done next=i` writes
    /// `**next** (i+1) <label>` and wakes the owner `answer`; out of range names the count.
    #[tokio::test]
    async fn review_options_and_task_move_next() {
        let mut r = rig().await;
        let t = r.task("agent:lead").await; // lead → the user reviews
        r.ledger
            .checkout(&t.id, "s-lead", "agent:lead")
            .await
            .unwrap();
        let opts = |n: usize| -> Vec<packet::PacketOption> {
            (0..n)
                .map(|i| packet::PacketOption {
                    label: [
                        "Merge and continue to X",
                        "Revise Y first",
                        "Park it",
                        "Ship",
                        "Five",
                    ][i]
                        .into(),
                    description: None,
                })
                .collect()
        };
        let review = |options: Vec<packet::PacketOption>| crate::ReviewPacket {
            id: t.id.clone(),
            summary: "Done: the cache is gone.".into(),
            board: Some("rb".into()),
            pointers: vec![],
            checks: vec![],
            options,
            recommended: Some(0),
            if_wrong: Some("low, revert is one commit".into()),
            actor: "agent:lead".into(),
        };
        let e = r.ledger.review_packet(review(opts(5))).await.unwrap_err();
        assert!(e.contains("4"), "{e}");
        let p = r.ledger.review_packet(review(opts(3))).await.unwrap();
        assert_eq!(p.options.len(), 3);
        assert_eq!(p.recommended, Some(0));
        assert_eq!(p.if_wrong.as_deref(), Some("low, revert is one commit"));
        r.set_state(&t.id, TaskState::Review, "agent:lead")
            .await
            .unwrap();
        // `next` only with done, and in range
        let e = r
            .ledger
            .move_to(&t.id, TaskState::Todo, None, None, Some(1), "user", None)
            .await
            .unwrap_err();
        assert!(e.contains("`next`"), "{e}");
        let e = r
            .ledger
            .move_to(&t.id, TaskState::Done, None, None, Some(3), "user", None)
            .await
            .unwrap_err();
        assert!(e.contains("3 moves") && e.contains("0..2"), "{e}");
        assert_eq!(
            r.ledger.get(&t.id).await.unwrap().state,
            TaskState::Review,
            "nothing written"
        );
        let t2 = r
            .ledger
            .move_to(&t.id, TaskState::Done, None, None, Some(1), "user", None)
            .await
            .unwrap();
        assert_eq!(t2.state, TaskState::Done);
        let doc = t.thread.clone().unwrap();
        let blocks = r.thread.0.lock().unwrap()[&doc].clone();
        assert!(
            blocks
                .iter()
                .any(|b| b.ends_with("**next** (2) Revise Y first")),
            "{blocks:?}"
        );
        let w = r.ledger.wakes().await.unwrap();
        assert!(
            w.iter().any(|w| w.agent == "lead"
                && w.reason == WakeReason::Answer
                && w.task.as_ref() == Some(&t.id)),
            "{w:?}"
        );
        // no options → `next` is refused
        let u = r.task("agent:lead").await;
        r.ledger
            .checkout(&u.id, "s-lead", "agent:lead")
            .await
            .unwrap();
        r.set_state(&u.id, TaskState::Review, "agent:lead")
            .await
            .unwrap();
        let e = r
            .ledger
            .move_to(&u.id, TaskState::Done, None, None, Some(0), "user", None)
            .await
            .unwrap_err();
        assert!(e.contains("no next moves"), "{e}");
    }

    /// D4: dispatch picks the higher-ranked task's wake first; on equal rank an
    /// `answer`-class wake beats an older `assigned`.
    #[tokio::test]
    async fn dispatch_picks_by_rank_then_answer_class_then_age() {
        use crate::types::Priority;
        let mut r = rig().await;
        r.ledger.cfg.project_order = vec!["sre".into()];
        let low = r.task("agent:ops").await; // medium, no project, oldest
        r.tick(10);
        let mut input = TaskCreate {
            state: TaskState::Todo,
            title: "ranked".into(),
            brief: String::new(),
            owner: Owner::Agent("ops".into()),
            reviewer: None,
            parent: None,
            project: Some("sre".into()),
            where_: None,
            harness: None,
            external: vec![],
            done_when: None,
            attachments: vec![],
            priority: Some(Priority::Low),
            blockers: vec![],
            accent: None,
            why: None,
            item: None,
            graph: None,
            params: BTreeMap::new(),
            assign: BTreeMap::new(),
        };
        let ranked = r
            .ledger
            .create(input.clone(), "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(
            d[0].wake.task.as_ref(),
            Some(&ranked.id),
            "project order beats age and priority"
        );
        r.ledger.finish_wake(&d[0].wake).await.unwrap();
        // equal rank: an `answer` wake on a newer task beats the older `assigned`
        input.project = None;
        input.priority = None;
        input.title = "answered".into();
        let answered = r
            .ledger
            .create(input, "user", None, WakeReason::Answer)
            .await
            .unwrap();
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].wake.task.as_ref(), Some(&answered.id));
        r.ledger.finish_wake(&d[0].wake).await.unwrap();
        // urgent beats medium at equal project rank
        r.ledger
            .update(
                &low.id,
                TaskPatch {
                    priority: Some(Priority::Urgent),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        r.tick(10);
        let plain = r.task("agent:ops").await;
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(d[0].wake.task.as_ref(), Some(&low.id));
        r.ledger.finish_wake(&d[0].wake).await.unwrap();
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(d[0].wake.task.as_ref(), Some(&plain.id));
    }

    // ---- 182 TASK-HOME ------------------------------------------------------------

    impl Rig {
        /// Rewrite `id`'s home as a replicated row would land it.
        pub async fn rehome(&self, id: &TaskId, home: Option<&str>) -> Task {
            let mut t = self.ledger.get(id).await.unwrap();
            t.home = home.map(str::to_owned);
            self.ledger.store.put(&t).await.unwrap();
            t
        }

        /// The lease as the mesh would say it.
        pub fn lease(&mut self, holding: bool) {
            self.ledger.lease = Arc::new(move || holding);
        }

        /// The id of the one wake on `task`.
        pub async fn wake_of(&self, task: &TaskId) -> Wake {
            self.ledger
                .wakes()
                .await
                .unwrap()
                .into_iter()
                .find(|w| w.task.as_ref() == Some(task))
                .expect("a wake on the task")
        }
    }

    fn set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| (*s).to_owned()).collect()
    }

    /// 182 D2: a create stamps this engine; one made before the mesh named
    /// the engine is stamped when it does — never with the placeholder.
    #[tokio::test]
    async fn create_stamps_home_with_the_engine() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        assert_eq!(t.home.as_deref(), Some("mac"));
        assert_eq!(
            r.ledger.get(&t.id).await.unwrap().home.as_deref(),
            Some("mac")
        );
        r.ledger.homed = false;
        let early = r.task("agent:ops").await;
        assert_eq!(early.home, None, "no placeholder home before SetEngine");
        r.ledger.set_engine("eng-a".into()).await.unwrap();
        assert_eq!(
            r.ledger.get(&early.id).await.unwrap().home.as_deref(),
            Some("eng-a")
        );
        assert_eq!(
            r.ledger.get(&t.id).await.unwrap().home.as_deref(),
            Some("mac"),
            "a home is never rewritten"
        );
    }

    /// 182 D6/S7: a schedule fire's task lives on the firing engine when it has
    /// the agent, else on the one engine that has it, else here (never legacy).
    #[tokio::test]
    async fn schedule_task_is_homed_on_the_firing_engine() {
        let r = rig().await;
        let fire = |agent: &'static str, ms: u64| {
            let l = &r.ledger;
            async move {
                l.create_for_schedule("minute", ms, agent, "go", None)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(fire("ops", 1).await.home.as_deref(), Some("mac"));
        assert_eq!(
            fire("theuth", 2).await.home.as_deref(),
            Some("mac"),
            "theuth is everywhere"
        );
        assert_eq!(
            fire("hans", 3).await.home.as_deref(),
            Some("mac"),
            "no engine has hans: here"
        );
        r.router
            .engines
            .lock()
            .unwrap()
            .insert("hans".into(), vec!["eng-b".into()]);
        assert_eq!(fire("hans", 4).await.home.as_deref(), Some("eng-b"));
        r.router
            .engines
            .lock()
            .unwrap()
            .insert("hans".into(), vec!["eng-b".into(), "eng-c".into()]);
        assert_eq!(
            fire("hans", 5).await.home.as_deref(),
            Some("mac"),
            "two engines have hans: ambiguous, here"
        );
    }

    /// 182 D3: a wake on a task another engine works is not delivered here.
    #[tokio::test]
    async fn dispatch_skips_wakes_for_tasks_homed_elsewhere() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.rehome(&t.id, Some("eng-b")).await;
        assert!(r.ledger.dispatch().await.unwrap().is_empty());
        assert_eq!(r.wake_of(&t.id).await.claimed_by, None, "left for its home");
        assert_eq!(
            r.ledger.held_wakes("ops").await.unwrap(),
            0,
            "not held here either"
        );
        r.rehome(&t.id, Some("mac")).await;
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].wake.task.as_ref(), Some(&t.id));
    }

    /// 182 D3: a claim by a peer's desk (its own task) does not make the
    /// same-named agent here busy.
    #[tokio::test]
    async fn peer_claims_do_not_make_a_local_agent_busy() {
        let mut r = rig().await;
        let theirs = r.task("agent:ops").await;
        r.rehome(&theirs.id, Some("eng-b")).await;
        let w = r.wake_of(&theirs.id).await;
        r.ledger
            .store
            .claim(&w.id, Some("b-desk"), 0)
            .await
            .unwrap();
        let ours = r.task("agent:ops").await;
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(d.len(), 1, "ops is not busy here");
        assert_eq!(d[0].wake.task.as_ref(), Some(&ours.id));
    }

    /// 182 D3: the claim sweep releases only claims on tasks this engine
    /// works — a peer's desk keeps its claim.
    #[tokio::test]
    async fn claim_sweep_leaves_peer_homed_claims() {
        let mut r = rig().await;
        let theirs = r.task("agent:ops").await;
        r.rehome(&theirs.id, Some("eng-b")).await;
        let w = r.wake_of(&theirs.id).await;
        r.ledger
            .store
            .claim(&w.id, Some("b-desk"), 0)
            .await
            .unwrap();
        let ours = r.task("agent:ops").await;
        let mine = r.wake_of(&ours.id).await;
        r.ledger
            .store
            .claim(&mine.id, Some("gone-desk"), 0)
            .await
            .unwrap();
        r.ledger.sweep(None).await.unwrap();
        assert_eq!(
            r.wake_of(&theirs.id).await.claimed_by.as_deref(),
            Some("b-desk")
        );
        assert_eq!(
            r.wake_of(&ours.id).await.claimed_by,
            None,
            "our stale claim goes"
        );
    }

    /// 182 D3: a checkout on a task homed elsewhere is its home's to orphan,
    /// however long its engine looks unreachable from here.
    #[tokio::test]
    async fn orphan_sweep_ignores_tasks_homed_elsewhere() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        let mut c = r
            .ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        c.checkout.as_mut().unwrap().engine = "eng-b".into();
        c.home = Some("eng-b".into());
        r.ledger.store.put(&c).await.unwrap();
        let here = set(&["mac"]);
        assert!(r.ledger.sweep(Some(&here)).await.unwrap().is_empty());
        r.tick(3_600_000);
        assert!(r.ledger.sweep(Some(&here)).await.unwrap().is_empty());
        let o = r.ledger.get(&t.id).await.unwrap();
        assert!(!o.checkout.unwrap().orphaned);
        assert!(
            r.taker.taken.lock().unwrap().is_empty(),
            "its session is not taken"
        );
    }

    /// 182 D3: `task_checkout` refuses a task homed elsewhere.
    #[tokio::test]
    async fn checkout_refuses_a_task_homed_elsewhere() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.rehome(&t.id, Some("eng-b")).await;
        r.ledger.names.insert("eng-b".into(), "xeus".into());
        let e = r
            .ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap_err();
        assert_eq!(
            e,
            format!("task {} lives on xeus — move it here first", short(&t.id))
        );
        assert_eq!(r.ledger.get(&t.id).await.unwrap().state, TaskState::Todo);
    }

    /// 182 D3: a legacy (NULL-home) row is worked by the lease holder only;
    /// its checkout homes it there.
    #[tokio::test]
    async fn null_home_is_worked_by_the_lease_holder_only() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.rehome(&t.id, None).await;
        r.lease(false);
        assert!(r.ledger.dispatch().await.unwrap().is_empty());
        let e = r
            .ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap_err();
        assert!(e.contains("has no home yet"), "{e}");
        r.lease(true);
        assert_eq!(r.ledger.dispatch().await.unwrap().len(), 1);
        let c = r
            .ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        assert_eq!(
            c.home.as_deref(),
            Some("mac"),
            "the lease holder's checkout homes it"
        );
        r.lease(false);
        assert!(r.ledger.works(&c), "homed: the lease no longer matters");
    }

    /// 182 D7: once per engine, legacy rows are homed — `doing` on its
    /// checkout's engine when this engine knows it (S3: itself or a paired
    /// peer), created here (a local event) here; a replicated row stays
    /// legacy. Later starts stamp only this process's creates.
    #[tokio::test]
    async fn backfill_homes_doing_by_checkout_and_created_by_self() {
        let mut r = rig().await;
        let doing = r.task("agent:ops").await;
        let mut d = r
            .ledger
            .checkout(&doing.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        d.checkout.as_mut().unwrap().engine = "eng-b".into();
        d.home = None;
        r.ledger.store.put(&d).await.unwrap();
        let local = r.task("agent:ops").await;
        r.rehome(&local.id, None).await;
        let mut foreign = r.task("agent:lead").await;
        foreign.id = TaskId::new();
        foreign.home = None;
        r.ledger.store.put(&foreign).await.unwrap();
        let mut ghost = foreign.clone();
        ghost.id = TaskId::new();
        ghost.state = TaskState::Doing;
        ghost.checkout = d.checkout.clone().map(|mut c| {
            c.engine = "ghost".into();
            c
        });
        r.ledger.store.put(&ghost).await.unwrap();
        r.ledger.names.insert("eng-b".into(), "B".into());
        r.ledger.set_engine("mac".into()).await.unwrap();
        let home = |t: Task| t.home;
        assert_eq!(
            home(r.ledger.get(&doing.id).await.unwrap()).as_deref(),
            Some("eng-b")
        );
        assert_eq!(
            home(r.ledger.get(&local.id).await.unwrap()).as_deref(),
            Some("mac")
        );
        assert_eq!(
            home(r.ledger.get(&foreign.id).await.unwrap()),
            None,
            "no local event: legacy"
        );
        assert_eq!(
            home(r.ledger.get(&ghost.id).await.unwrap()),
            None,
            "never homed on an engine nobody knows"
        );
        // Once: a later start leaves old legacy rows alone.
        r.rehome(&doing.id, None).await;
        r.rehome(&local.id, None).await;
        r.tick(1);
        let mut again = Ledger::new(
            r.ledger.store.clone(),
            TasksConfig::default(),
            r.thread.clone(),
            r.ledger.clock.clone(),
            "host".into(),
        );
        again.router = Some(r.router.clone());
        again.homed = false;
        let fresh = again
            .create(
                TaskCreate {
                    state: TaskState::Backlog,
                    title: "made before SetEngine".into(),
                    brief: "b".into(),
                    owner: "agent:ops".parse().unwrap(),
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
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        again.set_engine("mac".into()).await.unwrap();
        assert_eq!(
            home(again.get(&fresh.id).await.unwrap()).as_deref(),
            Some("mac")
        );
        assert_eq!(home(again.get(&doing.id).await.unwrap()), None);
        assert_eq!(home(again.get(&local.id).await.unwrap()), None);
    }

    /// 182 D10: the target must be online and have the agent (and an agent
    /// reviewer); closed tasks stay; only the user (or the home engine's agents) moves.
    #[tokio::test]
    async fn move_home_refuses_offline_target_and_missing_agent() {
        let mut r = rig().await;
        r.ledger.names.insert("eng-b".into(), "xeus".into());
        let t = r.task("agent:ops").await;
        let here = set(&["mac"]);
        let both = set(&["mac", "eng-b"]);
        let e = r
            .ledger
            .move_home(&t.id, "eng-b", "user", Some(&here), MoveHow::default())
            .await
            .unwrap_err();
        assert_eq!(e, "xeus is offline");
        let e = r
            .ledger
            .move_home(&t.id, "eng-b", "user", None, MoveHow::default())
            .await
            .unwrap_err();
        assert_eq!(e, "xeus is offline", "no mesh: nothing is online but here");
        let e = r
            .ledger
            .move_home(&t.id, "eng-b", "user", Some(&both), MoveHow::default())
            .await
            .unwrap_err();
        assert_eq!(e, "xeus — no ops agent there");
        r.router
            .engines
            .lock()
            .unwrap()
            .insert("ops".into(), vec!["eng-b".into()]);
        let e = r
            .ledger
            .move_home(&t.id, "eng-b", "user", Some(&both), MoveHow::default())
            .await
            .unwrap_err();
        assert_eq!(e, "xeus — no lead agent there, the reviewer");
        r.router
            .engines
            .lock()
            .unwrap()
            .insert("lead".into(), vec!["eng-b".into()]);
        let e = r
            .ledger
            .move_home(&t.id, "mac", "user", Some(&both), MoveHow::default())
            .await
            .unwrap_err();
        assert!(e.contains("already lives on"), "{e}");
        let moved = r
            .ledger
            .move_home(
                &t.id,
                "eng-b",
                "user@desktop",
                Some(&both),
                MoveHow::default(),
            )
            .await
            .unwrap();
        assert_eq!(moved.home.as_deref(), Some("eng-b"));
        assert!(
            r.ledger
                .wakes()
                .await
                .unwrap()
                .iter()
                .any(|w| w.task.as_ref() == Some(&t.id) && w.reason == WakeReason::Reassigned)
        );
        let e = r
            .ledger
            .move_home(&t.id, "mac", "agent:ops", Some(&both), MoveHow::default())
            .await
            .unwrap_err();
        assert!(
            e.starts_with("only the user"),
            "an agent here cannot pull a task homed elsewhere: {e}"
        );
        let theuth = r.task("agent:theuth").await;
        r.ledger
            .move_home(
                &theuth.id,
                "eng-b",
                "agent:theuth",
                Some(&both),
                MoveHow::default(),
            )
            .await
            .expect("theuth is everywhere; the home engine's agent may move");
        let done = r.task("user").await;
        r.ledger
            .update(
                &done.id,
                TaskPatch {
                    state: Some(TaskState::Cancelled),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        let e = r
            .ledger
            .move_home(&done.id, "eng-b", "user", Some(&both), MoveHow::default())
            .await
            .unwrap_err();
        assert_eq!(e, "task is cancelled");
    }

    /// 182 D10: with the home engine offline, a user's move on another engine
    /// lands there at once (checkout fenced, epoch + 1); when the old home
    /// returns it neither dispatches nor checks out nor writes as the owner.
    #[tokio::test]
    async fn move_home_while_old_home_offline_and_old_home_does_not_continue() {
        let mut a = rig().await; // the old home, engine "mac"
        let t = a.task("agent:ops").await;
        let d = a.ledger.dispatch().await.unwrap();
        a.ledger.finish_wake(&d[0].wake).await.unwrap();
        a.ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        // B over the same rows (what replication gives it), A unreachable from there.
        let mut b = Ledger::new(
            a.ledger.store.clone(),
            TasksConfig::default(),
            a.thread.clone(),
            a.ledger.clock.clone(),
            "eng-b".into(),
        );
        b.router = Some(a.router.clone());
        b.names.insert("mac".into(), "A".into());
        a.ledger.names.insert("eng-b".into(), "B".into());
        let only_b = set(&["eng-b"]);
        assert!(
            b.dispatch().await.unwrap().is_empty(),
            "B works nothing of A's"
        );
        // A's desk held a wake on t when A went away.
        let held = a
            .ledger
            .store
            .raise("ops", Some(&t.id), WakeReason::Mention, 0)
            .await
            .unwrap();
        a.ledger
            .store
            .claim(&held.id, Some("a-desk"), 0)
            .await
            .unwrap();
        let moved = b
            .move_home(&t.id, "eng-b", "user", Some(&only_b), MoveHow::default())
            .await
            .unwrap();
        let c = moved.checkout.clone().unwrap();
        assert_eq!(
            (moved.home.as_deref(), c.orphaned, c.epoch),
            (Some("eng-b"), true, 2)
        );
        assert!(
            b.wakes().await.unwrap().iter().all(|w| w.id != held.id),
            "the wake A's desk had taken goes with the move: not delivered twice, B's ops not busy behind it"
        );
        // A comes back: nothing of t runs there.
        assert!(
            a.ledger.dispatch().await.unwrap().is_empty(),
            "A delivers no wake of t"
        );
        let e = a
            .ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap_err();
        assert!(e.contains("lives on B"), "{e}");
        let e = a
            .ledger
            .comment(&t.id, "still on it", true, "agent:ops", Some("s-ops"))
            .await
            .unwrap_err();
        assert!(e.contains("moved to B"), "{e}");
        let e = a
            .ledger
            .update(
                &t.id,
                TaskPatch {
                    state: Some(TaskState::Review),
                    ..Default::default()
                },
                "agent:ops",
                Some("s-ops"),
            )
            .await
            .unwrap_err();
        assert!(e.contains("moved to B"), "{e}");
        a.ledger
            .comment(&t.id, "the user may still write", false, "user", None)
            .await
            .unwrap();
        // B works it.
        let d = b.dispatch().await.unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].wake.task.as_ref(), Some(&t.id));
        assert!(
            b.wakes()
                .await
                .unwrap()
                .iter()
                .any(|w| w.task.as_ref() == Some(&t.id) && w.reason == WakeReason::Reassigned)
        );
        let c = b.checkout(&t.id, "s-desk-ops", "agent:ops").await.unwrap();
        assert_eq!(c.checkout.unwrap().epoch, 3);
    }

    /// 182 M2c: once a task moved, what the old home still holds never wins
    /// it back — a late copy of the old checkout (its fencing write lost to a
    /// replication race) neither lets the old session write, on either
    /// engine, nor conflicts the new home's checkout.
    #[tokio::test]
    async fn stale_owner_write_cannot_revert_a_move() {
        let mut a = rig().await; // the old home, "mac"
        let t = a.task("agent:ops").await;
        let d = a.ledger.dispatch().await.unwrap();
        a.ledger.finish_wake(&d[0].wake).await.unwrap();
        let held = a
            .ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        let old = held.checkout.clone().unwrap();
        let mut b = Ledger::new(
            a.ledger.store.clone(),
            TasksConfig::default(),
            a.thread.clone(),
            a.ledger.clock.clone(),
            "eng-b".into(),
        );
        b.router = Some(a.router.clone());
        b.move_home(
            &t.id,
            "eng-b",
            "user",
            Some(&set(&["eng-b"])),
            MoveHow::default(),
        )
        .await
        .unwrap();
        let mut stale = a.ledger.store.get(&t.id).await.unwrap().unwrap();
        stale.checkout = Some(old);
        a.ledger.store.put(&stale).await.unwrap();
        for (l, at) in [(&a.ledger, "the old home"), (&b, "the new home")] {
            let e = l
                .comment(&t.id, "still mine", true, "agent:ops", Some("s-ops"))
                .await
                .unwrap_err();
            assert!(e.contains("moved to"), "{at}: {e}");
        }
        let c = b
            .checkout(&t.id, "s-desk-ops", "agent:ops")
            .await
            .expect("a stale checkout of the old home does not hold");
        let c = c.checkout.unwrap();
        assert_eq!(
            (c.session.as_str(), c.engine.as_str()),
            ("s-desk-ops", "eng-b")
        );
    }

    /// 182 D9: one entry per offline engine once it has been unreachable for
    /// `home_offline_ask_secs` with tasks waiting on it; gone when it returns
    /// or its tasks moved.
    #[tokio::test]
    async fn home_offline_ask_raised_once_after_threshold_and_cleared_on_return() {
        let mut r = rig().await;
        let one = r.task("agent:ops").await;
        let two = r.task("agent:lead").await;
        let mine = r.task("agent:ops").await;
        r.rehome(&one.id, Some("eng-b")).await;
        r.rehome(&two.id, Some("eng-b")).await;
        let down = [("eng-b".to_owned(), "B".to_owned(), false)];
        let up = [("eng-b".to_owned(), "B".to_owned(), true)];
        assert!(
            r.ledger.homes_offline(&down).await.unwrap().is_empty(),
            "first sight starts the clock"
        );
        r.tick(299_000);
        assert!(r.ledger.homes_offline(&down).await.unwrap().is_empty());
        r.tick(1_000);
        let h = r.ledger.homes_offline(&down).await.unwrap();
        assert_eq!(h.len(), 1, "one item for the engine, not one per task");
        assert_eq!((h[0].engine.as_str(), h[0].name.as_str()), ("eng-b", "B"));
        let ids: Vec<&TaskId> = h[0].tasks.iter().map(|t| &t.id).collect();
        assert_eq!(ids, [&one.id, &two.id]);
        assert!(!ids.contains(&&mine.id));
        assert_eq!(
            r.ledger.homes_offline(&down).await.unwrap().len(),
            1,
            "asked again: still one"
        );
        assert!(
            r.ledger.homes_offline(&up).await.unwrap().is_empty(),
            "back: gone"
        );
        assert!(
            r.ledger.homes_offline(&down).await.unwrap().is_empty(),
            "down again: the clock restarts"
        );
        r.tick(300_000);
        assert_eq!(r.ledger.homes_offline(&down).await.unwrap().len(), 1);
        let moved = r
            .ledger
            .move_waiting("eng-b", "mac", "user", None)
            .await
            .unwrap();
        assert_eq!(moved.moved, [one.id.clone(), two.id.clone()]);
        assert!(moved.refused.is_empty());
        assert!(
            r.ledger.homes_offline(&down).await.unwrap().is_empty(),
            "moved: gone"
        );
    }

    fn planned(title: &str, project: Option<&str>, blockers: &[&str]) -> TaskCreate {
        TaskCreate {
            state: TaskState::Backlog,
            title: title.into(),
            brief: String::new(),
            owner: Owner::User,
            reviewer: None,
            parent: None,
            project: project.map(str::to_owned),
            where_: None,
            harness: None,
            external: vec![],
            done_when: None,
            attachments: vec![],
            priority: None,
            blockers: blockers.iter().map(|b| (*b).to_owned()).collect(),
            accent: None,
            why: None,
            item: None,
            graph: None,
            params: Default::default(),
            assign: Default::default(),
        }
    }

    /// 214 D2: a planning agent creates a dependent task in one call.
    #[tokio::test]
    async fn create_takes_blockers_and_refuses_unknown_ids_and_cycles() {
        let mut r = rig().await;
        let design = r
            .ledger
            .create(
                planned("design", Some("p"), &[]),
                "agent:ops",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        let build = r
            .ledger
            .create(
                planned(
                    "build",
                    Some("p"),
                    &[&design.id.0, "person:sam", &design.id.0],
                ),
                "agent:ops",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        assert_eq!(
            build.blockers,
            [design.id.0.clone(), "person:sam".into()],
            "deduped"
        );
        assert_eq!(
            r.ledger.get(&build.id).await.unwrap().blockers,
            build.blockers
        );
        assert_eq!(
            r.ledger.blocks_of(&design.id).await.unwrap(),
            std::slice::from_ref(&build.id)
        );

        let ghost = TaskId::new().0;
        let e = r
            .ledger
            .create(
                planned("ship", None, &[&ghost]),
                "agent:ops",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap_err();
        assert!(e.contains(&format!("blocker {ghost}: no such task")), "{e}");
        assert_eq!(
            r.ledger.list(&TaskFilter::default()).await.unwrap().len(),
            2,
            "nothing created"
        );

        // task_update: the same check and dedupe; free text (`blocked {on}`) passes.
        let e = r
            .blockers(&design.id, &[&ghost], "agent:ops")
            .await
            .unwrap_err();
        assert!(e.contains(&format!("blocker {ghost}: no such task")), "{e}");
        let t = r
            .blockers(
                &design.id,
                &["waiting for CI", "waiting for CI"],
                "agent:ops",
            )
            .await
            .unwrap();
        assert_eq!(t.blockers, ["waiting for CI"]);

        // A new id has no dependants, so the cycle a create could close is
        // closed by the update that follows — and refused there.
        let e = r
            .blockers(&design.id, &[&build.id.0], "agent:ops")
            .await
            .unwrap_err();
        assert!(e.starts_with("blockers would form a cycle"), "{e}");
    }

    /// 214: `todo` with an open blocker is created `blocked`, nobody woken; the
    /// last blocker closing moves it to `todo` and wakes the owner.
    #[tokio::test]
    async fn todo_with_open_blocker_starts_blocked_until_it_closes() {
        let mut r = rig().await;
        let first = r
            .ledger
            .create(
                planned("first", None, &[]),
                "user",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        let mut input = planned("second", None, &[&first.id.0]);
        input.state = TaskState::Todo;
        input.owner = Owner::Agent("ops".into());
        let second = r
            .ledger
            .create(input, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(second.state, TaskState::Blocked);
        let woken = |w: &[Wake]| w.iter().any(|w| w.task.as_ref() == Some(&second.id));
        assert!(
            !woken(&r.ledger.wakes().await.unwrap()),
            "blocked: nobody woken"
        );

        r.set_state(&first.id, TaskState::Cancelled, "user")
            .await
            .unwrap();
        let t = r.ledger.get(&second.id).await.unwrap();
        assert_eq!(t.state, TaskState::Todo);
        // 214 A1: the finished dependency stays, as resolved.
        assert!(t.blockers.is_empty());
        assert_eq!(t.resolved_blockers, std::slice::from_ref(&first.id));
        assert!(r.ledger.wakes().await.unwrap().iter().any(|w| {
            w.task.as_ref() == Some(&second.id) && w.reason == WakeReason::BlockersResolved
        }));

        // Only closed tasks as blockers: plain `todo`, filed as resolved. A `kind:` blocker: `blocked`.
        let mut input = planned("third", None, &[&first.id.0]);
        input.state = TaskState::Todo;
        let t = r
            .ledger
            .create(input, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(t.state, TaskState::Todo);
        assert!(t.blockers.is_empty());
        assert_eq!(
            r.ledger.get(&t.id).await.unwrap().resolved_blockers,
            std::slice::from_ref(&first.id)
        );
        let mut input = planned("fourth", None, &["person:sam"]);
        input.state = TaskState::Todo;
        let t = r
            .ledger
            .create(input, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(t.state, TaskState::Blocked);

        // A manual removal is not a resolution.
        let open = r
            .ledger
            .create(
                planned("open", None, &[]),
                "user",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        let t = r
            .ledger
            .create(
                planned("waits", None, &[&open.id.0]),
                "user",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        let t = r.blockers(&t.id, &[], "user").await.unwrap();
        assert!(
            t.blockers.is_empty() && t.resolved_blockers.is_empty(),
            "{t:?}"
        );
    }

    /// 214 D3: every committed create / update / move / comment reaches the listener.
    #[tokio::test]
    async fn committed_changes_publish_task_changed() {
        let mut r = rig().await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        r.ledger.changed = Some(tx);
        let mut drain = move || {
            let mut got = vec![];
            while let Ok(c) = rx.try_recv() {
                got.push(c);
            }
            got
        };
        let t = r
            .ledger
            .create(
                planned("plan", Some("p"), &[]),
                "user",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        let change = |kind, project: Option<&str>| TaskChanged {
            id: t.id.clone(),
            project: project.map(str::to_owned),
            kind,
        };
        assert_eq!(drain(), [change(TaskChangeKind::Created, Some("p"))]);

        r.ledger
            .update(
                &t.id,
                TaskPatch {
                    title: Some("plan it".into()),
                    project: Some("q".into()),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        let got = drain();
        assert!(!got.is_empty());
        assert!(
            got.iter()
                .all(|c| *c == change(TaskChangeKind::Updated, Some("q"))),
            "{got:?}"
        );

        r.ledger
            .move_to(&t.id, TaskState::Todo, None, None, None, "user", None)
            .await
            .unwrap();
        assert_eq!(drain(), [change(TaskChangeKind::Moved, Some("q"))]);

        r.ledger
            .comment(&t.id, "looks right", false, "user", None)
            .await
            .unwrap();
        assert_eq!(drain(), [change(TaskChangeKind::Commented, Some("q"))]);

        // A refused change publishes nothing.
        let _ = r
            .ledger
            .move_to(
                &t.id,
                TaskState::Review,
                None,
                None,
                None,
                "agent:ops",
                None,
            )
            .await;
        assert!(drain().is_empty());
    }

    #[tokio::test]
    async fn create_validates_and_applies_accent() {
        let r = rig().await;
        // Valid accent (mixed case + surrounding spaces) is normalized and stored atomically.
        let mut input = planned("coloured", None, &[]);
        input.accent = Some(" Lapis ".into());
        let t = r
            .ledger
            .create(input, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(t.accent.as_deref(), Some("lapis"));
        let reloaded = r.ledger.load(&t.id).await.unwrap();
        assert_eq!(reloaded.accent.as_deref(), Some("lapis"));

        // `"none"` and `""` normalize to `None`.
        let mut clear = planned("cleared", None, &[]);
        clear.accent = Some("none".into());
        let t_none = r
            .ledger
            .create(clear, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(t_none.accent, None);

        // Invalid accent is refused before anything is written.
        let mut bad = planned("bad colour", None, &[]);
        bad.accent = Some("teal".into());
        let err = r
            .ledger
            .create(bad, "user", None, WakeReason::Assigned)
            .await
            .unwrap_err();
        assert!(err.contains("unknown accent"), "{err}");
        let all = r.ledger.store.list(&TaskFilter::default()).await.unwrap();
        assert_eq!(all.len(), 2, "refused create must not persist a task");
    }

    #[tokio::test]
    async fn dispatch_cap_two_delivers_two_distinct_tasks() {
        let mut r = rig().await;
        r.router
            .desks
            .lock()
            .unwrap()
            .insert("ops".into(), "d-ops".into());
        r.router.streams.lock().unwrap().insert("ops".into(), 2);
        let t1 = r.task("agent:ops").await;
        r.tick(10);
        let t2 = r.task("agent:ops").await;
        r.tick(10);
        let t3 = r.task("agent:ops").await;

        let batch = r.ledger.dispatch().await.unwrap();
        assert_eq!(batch.len(), 2, "streams_cap == 2 dispatches two wakes");
        let dispatched_ids: Vec<TaskId> =
            batch.iter().filter_map(|d| d.wake.task.clone()).collect();
        assert_eq!(dispatched_ids, vec![t1.id.clone(), t2.id.clone()]);
        assert_eq!(batch[0].wake.claimed_by.as_deref(), Some("d-ops"));
        assert_eq!(
            batch[1].wake.claimed_by.as_deref(),
            Some(DISPATCHING),
            "second concurrent wake uses DISPATCHING until delivered records the stream id"
        );
        r.ledger
            .delivered(&batch[1].wake, Some("s1-ops"))
            .await
            .unwrap();
        let wakes = r.ledger.wakes().await.unwrap();
        assert_eq!(
            wakes
                .iter()
                .find(|w| w.id == batch[1].wake.id)
                .unwrap()
                .claimed_by
                .as_deref(),
            Some("s1-ops")
        );

        // Third wake waits while both slots are occupied.
        assert!(r.ledger.dispatch().await.unwrap().is_empty());

        // Finishing one wake frees a slot for t3.
        r.ledger.finish_wake(&batch[1].wake).await.unwrap();
        let next = r.ledger.dispatch().await.unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].wake.task.as_ref(), Some(&t3.id));
    }

    #[tokio::test]
    async fn dispatch_cap_one_unchanged() {
        let mut r = rig().await;
        r.router
            .desks
            .lock()
            .unwrap()
            .insert("ops".into(), "d-ops".into());
        assert_eq!(r.router.streams_cap("ops"), 1);
        let t1 = r.task("agent:ops").await;
        r.tick(10);
        let t2 = r.task("agent:ops").await;

        let first = r.ledger.dispatch().await.unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].wake.task.as_ref(), Some(&t1.id));
        assert_eq!(first[0].wake.claimed_by.as_deref(), Some("d-ops"));
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "cap 1 holds second wake while first is claimed"
        );

        r.ledger.finish_wake(&first[0].wake).await.unwrap();
        let second = r.ledger.dispatch().await.unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].wake.task.as_ref(), Some(&t2.id));
    }

    #[tokio::test]
    async fn dispatch_same_task_never_runs_on_two_streams() {
        let mut r = rig().await;
        r.router.streams.lock().unwrap().insert("ops".into(), 3);
        let t1 = r.task("agent:ops").await;
        // Raise a second wake on the same task (distinct reason so it does not coalesce).
        r.ledger
            .comment(&t1.id, "also check staging", false, "user", None)
            .await
            .unwrap();

        let batch = r.ledger.dispatch().await.unwrap();
        assert_eq!(
            batch.len(),
            1,
            "S4: two wakes for the same task must not dispatch in the same pass"
        );
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "S4: second wake for the same task waits while the first is claimed"
        );
    }

    #[tokio::test]
    async fn dispatch_routes_checked_out_task_to_holder() {
        let mut r = rig().await;
        r.router.streams.lock().unwrap().insert("ops".into(), 2);
        let mut sessions = r.router.sessions.clone();
        sessions.insert("s1-ops".into(), "ops".into());
        // Rebuild router with `s1-ops` registered as a live session of `ops`.
        let router = Arc::new(MemRouter {
            managers: r.router.managers.clone(),
            desks: Mutex::new(r.router.desks.lock().unwrap().clone()),
            sessions,
            streams: Mutex::new(HashMap::from([("ops".into(), 2)])),
            ..Default::default()
        });
        r.ledger.router = Some(router.clone());
        r.router = router;

        let _t1 = r.task("agent:ops").await;
        r.tick(10);
        let t2 = r.task("agent:ops").await;
        let first = r.ledger.dispatch().await.unwrap();
        assert_eq!(first.len(), 2);
        // Suppose s1-ops checks out t2 and finishes its initial wake while keeping checkout.
        r.ledger
            .checkout(&t2.id, "s1-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger.finish_wake(&first[1].wake).await.unwrap();

        // Fill the second stream slot with t3 so active_claims["ops"] == 2 == cap.
        r.tick(10);
        let t3 = r.task("agent:ops").await;
        let fill = r.ledger.dispatch().await.unwrap();
        assert_eq!(fill.len(), 1);
        assert_eq!(fill[0].wake.task.as_ref(), Some(&t3.id));

        // Now a user comment arrives on t2 (checked out by s1-ops) while cap is full.
        r.ledger
            .comment(&t2.id, "please include metrics", false, "user", None)
            .await
            .unwrap();
        assert!(
            r.ledger.has_held_wakes("ops", "s1-ops").await.unwrap(),
            "unclaimed wake exists for task checked out by s1-ops"
        );

        let routed = r.ledger.dispatch().await.unwrap();
        assert_eq!(
            routed.len(),
            1,
            "S4: wake for checked-out task dispatches even when stream cap is full"
        );
        assert_eq!(routed[0].wake.task.as_ref(), Some(&t2.id));
        assert_eq!(routed[0].wake.reason, WakeReason::Comment);
        assert_eq!(routed[0].wake.claimed_by.as_deref(), Some(DISPATCHING));
        r.ledger
            .delivered(&routed[0].wake, Some("s1-ops"))
            .await
            .unwrap();
        assert!(
            !r.ledger.has_held_wakes("ops", "s1-ops").await.unwrap(),
            "claimed wake is no longer held"
        );
    }

    #[tokio::test]
    async fn delivered_keyed_by_wake_id_survives_sibling_close() {
        let mut r = rig().await;
        r.router.streams.lock().unwrap().insert("ops".into(), 2);
        let t1 = r.task("agent:ops").await;
        r.tick(10);
        let t2 = r.task("agent:ops").await;

        let batch = r.ledger.dispatch().await.unwrap();
        assert_eq!(batch.len(), 2);
        // batch[0] went to d-ops (s0), batch[1] went to s1-ops.
        r.ledger
            .delivered(&batch[1].wake, Some("s1-ops"))
            .await
            .unwrap();
        assert!(r.ledger.delivered.contains_key(&batch[0].wake.id));
        assert!(r.ledger.delivered.contains_key(&batch[1].wake.id));

        // Closing stream s1-ops removes only s1-ops's delivery tracking, leaving s0's intact.
        r.ledger
            .episode_closing("ops", &["s1-ops".to_owned()])
            .await
            .unwrap();
        assert!(
            r.ledger.delivered.contains_key(&batch[0].wake.id),
            "s0's delivered wake must survive sibling s1 closing"
        );
        assert!(
            !r.ledger.delivered.contains_key(&batch[1].wake.id),
            "s1's delivered wake is cleared when s1 closes"
        );

        // Verify s0's no-progress tracking still works on t1.
        r.ledger
            .update(&t1.id, TaskPatch::default(), "agent:ops", Some("d-ops"))
            .await
            .unwrap();
        assert_eq!(r.ledger.load(&t1.id).await.unwrap().no_progress_count, 1);
        assert!(!r.ledger.delivered.contains_key(&batch[0].wake.id));
        let _ = t2;
    }

    #[tokio::test]
    async fn write_budget_shared_across_desk_streams() {
        let mut r = rig().await;
        let mut sessions = r.router.sessions.clone();
        sessions.insert("s0-ops".into(), "ops".into());
        sessions.insert("s1-ops".into(), "ops".into());
        let router = Arc::new(MemRouter {
            managers: r.router.managers.clone(),
            desks: Mutex::new(r.router.desks.lock().unwrap().clone()),
            sessions,
            stream_desks: Mutex::new(HashMap::from([("s1-ops".into(), "s0-ops".into())])),
            ..Default::default()
        });
        r.ledger.router = Some(router.clone());
        r.router = router;
        r.ledger.cfg.cross_task_write_cap = 2;

        // Three tasks outside ops's reporting line (owned by mkt).
        let a = r.task("agent:mkt").await;
        let b = r.task("agent:mkt").await;
        let c = r.task("agent:mkt").await;

        // s0 writes task a (1/2).
        r.ledger
            .update(
                &a.id,
                TaskPatch {
                    title: Some("a updated".into()),
                    ..Default::default()
                },
                "agent:ops",
                Some("s0-ops"),
            )
            .await
            .unwrap();
        // s1 writes task b (2/2) — charged against s0-ops's shared desk budget.
        r.ledger
            .update(
                &b.id,
                TaskPatch {
                    title: Some("b updated".into()),
                    ..Default::default()
                },
                "agent:ops",
                Some("s1-ops"),
            )
            .await
            .unwrap();

        assert_eq!(
            r.ledger
                .write_budget("agent:ops", "s0-ops")
                .await
                .unwrap()
                .unwrap()
                .used,
            2
        );
        assert_eq!(
            r.ledger
                .write_budget("agent:ops", "s1-ops")
                .await
                .unwrap()
                .unwrap()
                .used,
            2
        );

        // Third cross-task write from either stream hits the shared cap of 2.
        let err = r
            .ledger
            .update(
                &c.id,
                TaskPatch {
                    title: Some("c updated".into()),
                    ..Default::default()
                },
                "agent:ops",
                Some("s1-ops"),
            )
            .await
            .unwrap_err();
        assert!(err.contains("cross_task_write_cap"), "{err}");
    }

    #[tokio::test]
    async fn release_stream_fences_checkout_and_releases_claims() {
        let mut r = rig().await;
        r.router.streams.lock().unwrap().insert("ops".into(), 2);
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
        // s1 checks out t2; s0 checks out t1.
        r.ledger
            .checkout(&t1.id, "d-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .checkout(&t2.id, "s1-ops", "agent:ops")
            .await
            .unwrap();

        // While s1 holds t2, s0 cannot check it out.
        let conflict = r
            .ledger
            .checkout(&t2.id, "d-ops", "agent:ops")
            .await
            .unwrap_err();
        assert!(conflict.contains("conflict"), "{conflict}");

        // Orphan/close s1: its wake claim is released, t2's checkout is fenced,
        // and t1 (owned by d-ops) is untouched.
        let orphaned = r.ledger.release_stream("s1-ops").await.unwrap();
        assert_eq!(orphaned, vec![t2.id.clone()]);

        let t2_after = r.ledger.load(&t2.id).await.unwrap();
        let co = t2_after.checkout.expect("checkout kept as fenced");
        assert!(co.orphaned, "t2 checkout must be fenced");
        assert_eq!(co.epoch, 2);

        let t1_after = r.ledger.load(&t1.id).await.unwrap();
        assert!(!t1_after.checkout.unwrap().orphaned, "t1 untouched");

        // d-ops can now immediately check out t2 with no conflict.
        let rechecked = r
            .ledger
            .checkout(&t2.id, "d-ops", "agent:ops")
            .await
            .unwrap();
        assert_eq!(rechecked.checkout.as_ref().unwrap().session, "d-ops");
        assert!(!rechecked.checkout.as_ref().unwrap().orphaned);

        // And the wake for t2 was unclaimed (ready for dispatch) without duplicating it.
        let wakes = r.ledger.wakes().await.unwrap();
        let t2_wakes: Vec<_> = wakes
            .iter()
            .filter(|w| w.task.as_ref() == Some(&t2.id))
            .collect();
        assert_eq!(t2_wakes.len(), 1, "no duplicate wake: {t2_wakes:?}");
        assert!(t2_wakes[0].claimed_by.is_none());
    }

    #[tokio::test]
    async fn release_stream_with_live_continuing_child_keeps_checkout_and_queues_no_resume() {
        let mut r = rig().await;
        r.router.streams.lock().unwrap().insert("ops".into(), 2);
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
        // s1 recorded continuing:session:child-1 and finished its wake, while child-1 is live.
        r.ledger
            .note_disposition(
                &t2.id,
                "continuing:session:child-1",
                "agent:ops",
                Some("s1-ops"),
            )
            .await
            .unwrap();
        r.ledger.finish_wake(&batch[1].wake).await.unwrap();
        // Another wake claimed by s1-ops (for a different task) must still be released.
        let t3 = r.task("agent:ops").await;
        let extra = r
            .ledger
            .wakes()
            .await
            .unwrap()
            .into_iter()
            .find(|w| w.task.as_ref() == Some(&t3.id))
            .expect("t3 wake");
        r.ledger
            .store
            .claim(&extra.id, Some("s1-ops"), 0)
            .await
            .unwrap();

        let live: HashSet<String> = ["child-1".to_owned()].into_iter().collect();

        let orphaned = r
            .ledger
            .release_stream_with_live("s1-ops", Some(&live))
            .await
            .unwrap();
        assert!(
            orphaned.is_empty(),
            "live continuing child must prevent fencing: {orphaned:?}"
        );

        let t2_after = r.ledger.load(&t2.id).await.unwrap();
        let co = t2_after.checkout.expect("checkout preserved");
        assert!(!co.orphaned, "t2 checkout must stay unfenced");
        assert_eq!(co.epoch, 1, "t2 checkout epoch must stay unchanged");
        assert_eq!(co.session, "s1-ops");

        let wakes = r.ledger.wakes().await.unwrap();
        let resume_wakes: Vec<_> = wakes
            .iter()
            .filter(|w| w.task.as_ref() == Some(&t2.id) && w.reason == WakeReason::Resume)
            .collect();
        assert!(
            resume_wakes.is_empty(),
            "no Resume wake should be queued while continuing child is live: {resume_wakes:?}"
        );
        let extra_after = wakes
            .iter()
            .find(|w| w.id == extra.id)
            .expect("t3 wake kept");
        assert!(
            extra_after.claimed_by.is_none(),
            "other claimed wakes of s1-ops must still be released"
        );

        // N5 / N1 negative case: once child-1 is no longer in the live set (dead),
        // release_stream_with_live fences t2 and queues Resume.
        let dead = HashSet::new();
        let fenced = r
            .ledger
            .release_stream_with_live("s1-ops", Some(&dead))
            .await
            .unwrap();
        assert_eq!(fenced, vec![t2.id.clone()]);
        let t2_fenced = r.ledger.load(&t2.id).await.unwrap();
        let co = t2_fenced.checkout.expect("checkout fenced");
        assert!(co.orphaned, "dead continuing child must fence checkout");
        assert_eq!(co.epoch, 2);
        let wakes_after = r.ledger.wakes().await.unwrap();
        assert!(
            wakes_after
                .iter()
                .any(|w| w.task.as_ref() == Some(&t2.id) && w.reason == WakeReason::Resume),
            "dead continuing child must queue Resume: {wakes_after:?}"
        );
    }

    #[tokio::test]
    async fn continuing_child_finished_wakes_owner_and_fences_closed_stream() {
        let mut r = rig().await;
        r.router.streams.lock().unwrap().insert("ops".into(), 2);
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s1-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t.id,
                "continuing:session:child-1",
                "agent:ops",
                Some("s1-ops"),
            )
            .await
            .unwrap();
        // Clear initial assigned wake.
        for w in r.ledger.wakes().await.unwrap() {
            r.ledger.finish_wake(&w).await.unwrap();
        }
        // s1-ops is closed (not desk_for("ops") which is "d-ops", and desk_of_session("s1-ops") is None).
        let woken = r
            .ledger
            .continuing_child_finished("child-1", Some("all tests pass"))
            .await
            .unwrap();
        assert_eq!(woken, vec![t.id.clone()]);

        let after = r.ledger.load(&t.id).await.unwrap();
        let co = after.checkout.expect("checkout kept as fenced");
        assert!(
            co.orphaned,
            "closed stream checkout fenced so owner can take over"
        );
        assert_eq!(co.epoch, 2);
        let wakes = r.ledger.wakes().await.unwrap();
        assert!(
            wakes.iter().any(
                |w| w.task.as_ref() == Some(&t.id) && w.reason == WakeReason::ChildrenCompleted
            ),
            "owner must be woken with ChildrenCompleted: {wakes:?}"
        );
    }

    #[tokio::test]
    async fn continuing_child_failed_and_reminder_fired_fence_and_queue_resume() {
        let mut r = rig().await;
        let t1 = r.task("agent:ops").await;
        let t2 = r.task("agent:ops").await;
        r.ledger
            .checkout(&t1.id, "s1-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .checkout(&t2.id, "s2-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t1.id,
                "continuing:session:child-dead",
                "agent:ops",
                Some("s1-ops"),
            )
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t2.id,
                "continuing:session:child-slow reminder:r9",
                "agent:ops",
                Some("s2-ops"),
            )
            .await
            .unwrap();
        for w in r.ledger.wakes().await.unwrap() {
            r.ledger.finish_wake(&w).await.unwrap();
        }

        let fenced1 = r
            .ledger
            .continuing_child_failed("child-dead", Some("error"))
            .await
            .unwrap();
        assert_eq!(fenced1, vec![t1.id.clone()]);
        assert!(
            r.ledger
                .load(&t1.id)
                .await
                .unwrap()
                .checkout
                .unwrap()
                .orphaned
        );
        assert!(
            !r.ledger
                .load(&t2.id)
                .await
                .unwrap()
                .checkout
                .unwrap()
                .orphaned
        );

        let fenced2 = r
            .ledger
            .continuing_reminder_fired("s2-ops", "r9")
            .await
            .unwrap();
        assert_eq!(fenced2, vec![t2.id.clone()]);
        assert!(
            r.ledger
                .load(&t2.id)
                .await
                .unwrap()
                .checkout
                .unwrap()
                .orphaned
        );

        let wakes = r.ledger.wakes().await.unwrap();
        for tid in [&t1.id, &t2.id] {
            assert!(
                wakes
                    .iter()
                    .any(|w| w.task.as_ref() == Some(tid) && w.reason == WakeReason::Resume),
                "Resume wake expected for {tid}: {wakes:?}"
            );
        }
    }

    #[tokio::test]
    async fn sweep_respects_live_continuing_child_session() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s1-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t.id,
                "continuing:session:child-active",
                "agent:ops",
                Some("s1-ops"),
            )
            .await
            .unwrap();
        r.tick(1_000_000);
        let now = r.clock.load(Ordering::Relaxed);
        r.probe.0.lock().await.insert(
            "child-active".into(),
            Liveness {
                active_now: true,
                last_active_ms: Some(now),
            },
        );
        assert!(
            r.ledger.sweep(None).await.unwrap().is_empty(),
            "sweep must not orphan task while continuing:session child is active"
        );
        assert!(
            !r.ledger
                .load(&t.id)
                .await
                .unwrap()
                .checkout
                .unwrap()
                .orphaned
        );
    }

    #[tokio::test]
    async fn no_continuation_skips_doing_task_with_live_continuing_child() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "d-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t.id,
                "continuing:session:child-live",
                "agent:ops",
                Some("d-ops"),
            )
            .await
            .unwrap();
        let live: HashSet<String> = ["child-live".to_owned()].into_iter().collect();

        let kept = r
            .ledger
            .no_continuation_by_id_with_live(
                &t.id,
                "ops",
                "nudged once and still doing",
                Some(&live),
            )
            .await
            .unwrap();
        assert_eq!(
            kept.state,
            TaskState::Doing,
            "live continuing child must prevent no_continuation from blocking"
        );
        assert!(kept.blockers.is_empty(), "no blockers: {:?}", kept.blockers);
        let co = kept.checkout.expect("checkout preserved");
        assert_eq!(co.session, "d-ops");
        assert_eq!(co.epoch, 1);
        assert!(!co.orphaned);

        // Negative case: once the continuing child is no longer alive, no_continuation blocks.
        let dead = HashSet::new();
        let blocked = r
            .ledger
            .no_continuation_by_id_with_live(
                &t.id,
                "ops",
                "nudged once and still doing",
                Some(&dead),
            )
            .await
            .unwrap();
        assert_eq!(blocked.state, TaskState::Blocked);
        assert!(blocked.blockers.iter().any(|b| b == NO_CONTINUATION));
        assert!(blocked.checkout.is_none());

        // N5 stale since-checkout case: a continuing disposition from an earlier
        // checkout episode must not exempt a new checkout from no_continuation.
        let t_stale = r.task("agent:ops").await;
        r.ledger
            .checkout(&t_stale.id, "d-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t_stale.id,
                "continuing:session:child-live",
                "agent:ops",
                Some("d-ops"),
            )
            .await
            .unwrap();
        // Fence the old checkout so d-ops2 opens a new checkout episode.
        r.ledger
            .release_stream_with_live("d-ops", Some(&HashSet::new()))
            .await
            .unwrap();
        r.ledger
            .checkout(&t_stale.id, "d-ops2", "agent:ops")
            .await
            .unwrap();
        let stale_blocked = r
            .ledger
            .no_continuation_by_id_with_live(
                &t_stale.id,
                "ops",
                "nudged once on new checkout",
                Some(&live),
            )
            .await
            .unwrap();
        assert_eq!(
            stale_blocked.state,
            TaskState::Blocked,
            "stale continuing from earlier checkout must not exempt new checkout"
        );
        assert!(stale_blocked.blockers.iter().any(|b| b == NO_CONTINUATION));
    }

    /// B1: reminder ids are session-local (`r{n}`). A row whose disposition was
    /// set by session A naming reminder `r9` (qualified or legacy bare form) is
    /// left unfenced when session B fires `r9`, and fenced when session A fires `r9`.
    #[tokio::test]
    async fn continuing_reminder_ignores_other_session_and_fences_recording_session() {
        let mut r = rig().await;
        let t_bare = r.task("agent:ops").await;
        let t_qual = r.task("agent:ops").await;
        r.ledger
            .checkout(&t_bare.id, "sess-A", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .checkout(&t_qual.id, "sess-A", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t_bare.id,
                "continuing:session:child-a reminder:r9",
                "agent:ops",
                Some("sess-A"),
            )
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t_qual.id,
                "continuing:session:child-b reminder:sess-A/r9",
                "agent:ops",
                Some("sess-A"),
            )
            .await
            .unwrap();
        for w in r.ledger.wakes().await.unwrap() {
            r.ledger.finish_wake(&w).await.unwrap();
        }

        // Session B firing r9 must NOT fence either of session A's rows.
        let wrong = r
            .ledger
            .continuing_reminder_fired("sess-B", "r9")
            .await
            .unwrap();
        assert!(
            wrong.is_empty(),
            "r9 fired by session B must leave session A's rows unfenced: {wrong:?}"
        );
        for tid in [&t_bare.id, &t_qual.id] {
            let co = r.ledger.load(tid).await.unwrap().checkout.unwrap();
            assert!(!co.orphaned, "{tid} must stay unfenced after sess-B r9");
            assert_eq!(co.epoch, 1);
        }
        assert!(
            r.ledger.wakes().await.unwrap().is_empty(),
            "no Resume wake after cross-session reminder"
        );

        // Session A firing r9 MUST fence both rows.
        let right = r
            .ledger
            .continuing_reminder_fired("sess-A", "r9")
            .await
            .unwrap();
        assert!(right.contains(&t_bare.id), "bare form fenced: {right:?}");
        assert!(
            right.contains(&t_qual.id),
            "qualified form fenced: {right:?}"
        );
        for tid in [&t_bare.id, &t_qual.id] {
            let co = r.ledger.load(tid).await.unwrap().checkout.unwrap();
            assert!(co.orphaned, "{tid} must be fenced after sess-A r9");
            assert_eq!(co.epoch, 2);
        }
        let wakes = r.ledger.wakes().await.unwrap();
        for tid in [&t_bare.id, &t_qual.id] {
            assert!(
                wakes
                    .iter()
                    .any(|w| w.task.as_ref() == Some(tid) && w.reason == WakeReason::Resume),
                "Resume wake expected for {tid}: {wakes:?}"
            );
        }
    }

    /// B3: after a final report while the holder is alive, the continuing
    /// disposition is retired (`continuing:reported:<child>`): a later backstop
    /// reminder or failure must NOT fence or queue Resume (epoch unchanged),
    /// and a second child turn must NOT queue a second ChildrenCompleted wake.
    #[tokio::test]
    async fn continuing_child_finished_on_live_holder_retires_disposition_against_reminder_and_repeat_turns()
     {
        let mut r = rig().await;
        r.router
            .desks
            .lock()
            .unwrap()
            .insert("ops".into(), "d-ops".into());
        let t = r.task("agent:ops").await;
        // "d-ops" is ops's live desk (`desk_for("ops") == Some("d-ops")`).
        r.ledger
            .checkout(&t.id, "d-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t.id,
                "continuing:session:child-1 reminder:r9",
                "agent:ops",
                Some("d-ops"),
            )
            .await
            .unwrap();
        for w in r.ledger.wakes().await.unwrap() {
            r.ledger.finish_wake(&w).await.unwrap();
        }

        // 1. Final report while holder `d-ops` is alive: wakes once, stays unfenced at epoch 1.
        let woken1 = r
            .ledger
            .continuing_child_finished("child-1", Some("final report"))
            .await
            .unwrap();
        assert_eq!(woken1, vec![t.id.clone()]);
        let co1 = r.ledger.load(&t.id).await.unwrap().checkout.unwrap();
        assert!(!co1.orphaned, "live holder must not be fenced on report");
        assert_eq!(co1.epoch, 1);
        let wakes1 = r.ledger.wakes().await.unwrap();
        assert_eq!(
            wakes1
                .iter()
                .filter(
                    |w| w.task.as_ref() == Some(&t.id) && w.reason == WakeReason::ChildrenCompleted
                )
                .count(),
            1
        );
        // Live holder claims/finishes the ChildrenCompleted wake.
        for w in wakes1 {
            r.ledger.finish_wake(&w).await.unwrap();
        }

        // 2. Backstop reminder fires later: must NOT fence or queue Resume, epoch unchanged.
        let rem_fenced = r
            .ledger
            .continuing_reminder_fired("d-ops", "r9")
            .await
            .unwrap();
        assert!(
            rem_fenced.is_empty(),
            "retired continuing must not fence on later reminder: {rem_fenced:?}"
        );
        let co2 = r.ledger.load(&t.id).await.unwrap().checkout.unwrap();
        assert!(!co2.orphaned, "checkout must stay unfenced after reminder");
        assert_eq!(co2.epoch, 1, "epoch must remain unchanged after reminder");
        assert!(
            !r.ledger
                .wakes()
                .await
                .unwrap()
                .iter()
                .any(|w| w.task.as_ref() == Some(&t.id) && w.reason == WakeReason::Resume),
            "no Resume wake may be queued onto a live holder"
        );

        // 3. Later ContinuingChildFailed must also be ignored.
        let fail_fenced = r
            .ledger
            .continuing_child_failed("child-1", Some("error"))
            .await
            .unwrap();
        assert!(fail_fenced.is_empty());
        assert_eq!(
            r.ledger.load(&t.id).await.unwrap().checkout.unwrap().epoch,
            1
        );

        // 4. Second child turn must NOT queue a second ChildrenCompleted wake.
        let woken2 = r
            .ledger
            .continuing_child_finished("child-1", Some("extra turn"))
            .await
            .unwrap();
        assert!(
            woken2.is_empty(),
            "second child turn must not re-match retired continuing: {woken2:?}"
        );
        assert!(
            r.ledger
                .wakes()
                .await
                .unwrap()
                .iter()
                .all(|w| w.task.as_ref() != Some(&t.id)),
            "no second wake may be queued"
        );
    }

    /// B4 (ledger): a `continuing:` disposition recorded by a session other than
    /// the checkout holder does not keep the checkout alive on release,
    /// no_continuation, or sweep, and does not match child finished/failed.
    #[tokio::test]
    async fn continuing_disposition_from_non_holder_session_does_not_keep_checkout() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s1-ops", "agent:ops")
            .await
            .unwrap();
        // A different session (not the checkout holder `s1-ops`) writes continuing.
        r.ledger
            .note_disposition(
                &t.id,
                "continuing:session:child-live reminder:r9",
                "agent:ops",
                Some("s-intruder"),
            )
            .await
            .unwrap();
        for w in r.ledger.wakes().await.unwrap() {
            r.ledger.finish_wake(&w).await.unwrap();
        }
        let live: HashSet<String> = ["child-live".to_owned()].into_iter().collect();

        // Child finished/failed/reminder must ignore the non-holder disposition.
        assert!(
            r.ledger
                .continuing_child_finished("child-live", Some("done"))
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            r.ledger
                .continuing_child_failed("child-live", Some("error"))
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            r.ledger
                .continuing_reminder_fired("s-intruder", "r9")
                .await
                .unwrap()
                .is_empty()
        );

        // release_stream_with_live MUST still fence `s1-ops` even though `child-live` is live.
        let fenced = r
            .ledger
            .release_stream_with_live("s1-ops", Some(&live))
            .await
            .unwrap();
        assert_eq!(
            fenced,
            vec![t.id.clone()],
            "continuing recorded by non-holder must not keep checkout on release"
        );
        assert!(
            r.ledger
                .load(&t.id)
                .await
                .unwrap()
                .checkout
                .unwrap()
                .orphaned
        );

        // Also check no_continuation_by_id_with_live rejects non-holder continuing.
        let t2 = r.task("agent:ops").await;
        r.ledger
            .checkout(&t2.id, "d-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t2.id,
                "continuing:session:child-live",
                "agent:ops",
                Some("s-intruder"),
            )
            .await
            .unwrap();
        let blocked = r
            .ledger
            .no_continuation_by_id_with_live(&t2.id, "ops", "no cont", Some(&live))
            .await
            .unwrap();
        assert_eq!(
            blocked.state,
            TaskState::Blocked,
            "continuing recorded by non-holder must not exempt no_continuation"
        );
    }

    /// N2 / N5: stale `continuing:session:` from an earlier checkout episode
    /// does not keep a later checkout on release or sweep and does not trigger
    /// a spurious transfer on a subsequent checkout.
    #[tokio::test]
    async fn stale_continuing_disposition_from_prior_checkout_does_not_carry_over() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        // Episode 1: s1 records continuing:session:child-old, then gets fenced.
        r.ledger
            .checkout(&t.id, "s1-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t.id,
                "continuing:session:child-old",
                "agent:ops",
                Some("s1-ops"),
            )
            .await
            .unwrap();
        r.ledger
            .continuing_child_failed("child-old", Some("error"))
            .await
            .unwrap();

        // Episode 2: s2 takes over (transfer fires once for s1 -> s2 with child-old).
        let (_, xfer1) = r
            .ledger
            .checkout_with_transfer(&t.id, "s2-ops", "agent:ops")
            .await
            .unwrap();
        assert_eq!(
            xfer1,
            Some(CheckoutTransfer {
                old_session: "s1-ops".into(),
                new_session: "s2-ops".into(),
                child: "child-old".into(),
            })
        );

        // s2 records NO continuing disposition. Even if child-old is live,
        // sweep and release_stream_with_live must NOT carry over s1's disposition.
        let live: HashSet<String> = ["child-old".to_owned()].into_iter().collect();
        let fenced = r
            .ledger
            .release_stream_with_live("s2-ops", Some(&live))
            .await
            .unwrap();
        assert_eq!(
            fenced,
            vec![t.id.clone()],
            "stale continuing from s1 must not keep s2's checkout"
        );

        // Episode 3: s3 takes over from fenced s2 -> NO transfer of child-old.
        let (_, xfer2) = r
            .ledger
            .checkout_with_transfer(&t.id, "s3-ops", "agent:ops")
            .await
            .unwrap();
        assert_eq!(
            xfer2, None,
            "stale continuing from s1 must not trigger transfer on s2 -> s3"
        );
    }

    #[tokio::test]
    async fn project_normalization_archive_enforcement_move_out_and_dispatch_skip() {
        let _g = crate::rank::tests::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());
        let mut r = rig().await;

        // Normalization trims whitespace at create & update.
        let mut input = planned("alpha task", None, &[]);
        input.state = TaskState::Todo;
        input.owner = Owner::Agent("ops".into());
        input.project = Some("  Alpha  ".into());
        let t = r
            .ledger
            .create(input, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(t.project.as_deref(), Some("Alpha"));

        // Control chars rejected.
        let mut bad = planned("bad proj", None, &[]);
        bad.project = Some("bad\nproj".into());
        assert!(
            r.ledger
                .create(bad, "user", None, WakeReason::Assigned)
                .await
                .is_err()
        );

        // Archive "Alpha": create into it, update staying in it, and comment are refused.
        tools::project_gate::set_archived_projects(["Alpha".to_owned()]);
        let mut blocked = planned("blocked create", None, &[]);
        blocked.project = Some("Alpha".into());
        let err = r
            .ledger
            .create(blocked, "user", None, WakeReason::Assigned)
            .await
            .unwrap_err();
        assert!(err.contains(tools::project_gate::PROJECT_ARCHIVED), "{err}");

        let upd_err = r
            .ledger
            .update(
                &t.id,
                TaskPatch {
                    title: Some("changed".into()),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap_err();
        assert!(
            upd_err.contains(tools::project_gate::PROJECT_ARCHIVED),
            "{upd_err}"
        );

        let cmt_err = r
            .ledger
            .comment(&t.id, "hi", false, "user", None)
            .await
            .unwrap_err();
        assert!(
            cmt_err.contains(tools::project_gate::PROJECT_ARCHIVED),
            "{cmt_err}"
        );

        // Wake dispatch skips tasks in archived projects.
        let deliveries = r.ledger.dispatch().await.unwrap();
        assert!(
            deliveries.is_empty(),
            "wake for archived project must be skipped"
        );

        // Moving the task OUT of the archived project (to an active project) is allowed!
        let moved = r
            .ledger
            .update(
                &t.id,
                TaskPatch {
                    project: Some("  Active  ".into()),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(moved.project.as_deref(), Some("Active"));

        // After moving out, wake dispatch delivers the wake.
        let deliveries = r.ledger.dispatch().await.unwrap();
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].wake.task.as_ref(), Some(&t.id));

        // Moving into an archived project is refused; clearing to Unfiled ("") from archived is allowed.
        let into_err = r
            .ledger
            .update(
                &t.id,
                TaskPatch {
                    project: Some("Alpha".into()),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap_err();
        assert!(
            into_err.contains(tools::project_gate::PROJECT_ARCHIVED),
            "{into_err}"
        );

        tools::project_gate::set_archived_projects(Vec::<String>::new());
    }

    #[tokio::test]
    async fn same_session_recheckout_is_idempotent() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        let first = r
            .ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        assert_eq!(first.state, TaskState::Doing);
        assert_eq!(first.checkout.as_ref().unwrap().epoch, 1);
        let doc = first.thread.clone().unwrap();
        let checkout_lines_before = r.thread.0.lock().unwrap()[&doc]
            .iter()
            .filter(|b| b.contains("checkout:"))
            .count();
        let events_before = r.ledger.events(&t.id).await.unwrap().len();

        r.tick(10_000);
        let second = r
            .ledger
            .checkout(&t.id, "s-ops", "agent:ops")
            .await
            .expect("same-session re-checkout must succeed without conflict");
        assert_eq!(second.state, TaskState::Doing);
        assert_eq!(second.checkout.as_ref().unwrap().epoch, 1);
        assert_eq!(second.updated_ms, first.updated_ms);
        let checkout_lines_after = r.thread.0.lock().unwrap()[&doc]
            .iter()
            .filter(|b| b.contains("checkout:"))
            .count();
        assert_eq!(
            checkout_lines_after, checkout_lines_before,
            "same-session re-checkout must not append a second checkout thread line"
        );
        assert_eq!(
            r.ledger.events(&t.id).await.unwrap().len(),
            events_before,
            "same-session re-checkout must not record a new event"
        );

        let err = r
            .ledger
            .checkout(&t.id, "s-other", "agent:ops")
            .await
            .unwrap_err();
        assert!(
            err.contains("conflict: checked out by s-ops on mac (epoch 1)"),
            "{err}"
        );
    }

    async fn rig_with_frontend() -> Rig {
        let mut r = rig().await;
        let mut router = MemRouter::default();
        router.managers.insert("ops".into(), "lead".into());
        router.managers.insert("frontend".into(), "lead".into());
        router.sessions.insert("s-ops".into(), "ops".into());
        router.sessions.insert("s-lead".into(), "lead".into());
        router
            .sessions
            .insert("s-frontend".into(), "frontend".into());
        router.sessions.insert("s-desk-ops".into(), "ops".into());
        let router = Arc::new(router);
        r.ledger.router = Some(router.clone());
        r.router = router;
        r
    }

    #[tokio::test]
    async fn comment_with_bare_agent_name_does_not_wake_it() {
        let mut r = rig_with_frontend().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .comment(
                &t.id,
                "frontend `anthropic/claude-sonnet-5-5`, backends look fine",
                false,
                "agent:ops",
                Some("s-ops"),
            )
            .await
            .unwrap();
        let wakes: Vec<_> = r
            .ledger
            .wakes()
            .await
            .unwrap()
            .into_iter()
            .map(|w| (w.agent, w.reason))
            .collect();
        assert!(
            !wakes
                .iter()
                .any(|(a, reason)| a == "frontend" && *reason == WakeReason::Mention),
            "bare word 'frontend' must not create a Mention wake: {wakes:?}"
        );
        let doc = t.thread.clone().unwrap();
        let blocks = r.thread.0.lock().unwrap().get(&doc).cloned().unwrap();
        assert!(
            !blocks.iter().any(|b| b.contains("woke frontend")),
            "bare word 'frontend' must not record a wake line: {blocks:?}"
        );

        // User comment with bare agent name still wakes the owner (coalesced into its
        // pending `Assigned` wake since `Assigned > Comment`), never frontend (Mention).
        r.ledger
            .comment(&t.id, "plain note about frontend", false, "user", None)
            .await
            .unwrap();
        let wakes = r.ledger.wakes().await.unwrap();
        let ops_wake = wakes
            .iter()
            .find(|w| w.agent == "ops" && w.task.as_ref() == Some(&t.id))
            .expect("owner ops must have a pending wake");
        assert_eq!(ops_wake.reason, WakeReason::Assigned);
        assert!(
            ops_wake.count >= 2,
            "user comment must coalesce into ops's pending assigned wake: {ops_wake:?}"
        );
        assert!(
            !wakes
                .iter()
                .any(|w| w.agent == "frontend" && w.reason == WakeReason::Mention),
            "user comment with bare 'frontend' must not wake frontend: {wakes:?}"
        );
    }

    #[tokio::test]
    async fn comment_with_at_mention_wakes_agent() {
        let mut r = rig_with_frontend().await;
        let t = r.task("agent:ops").await;

        // Email-like `@` preceded by alphanumeric, Unicode alphanumeric before `@`,
        // and non-matching prefix `@frontend_x` must not wake frontend.
        r.ledger
            .comment(
                &t.id,
                "email user@frontend.example, é@frontend, and @frontend_x",
                false,
                "agent:ops",
                Some("s-ops"),
            )
            .await
            .unwrap();
        let wakes_before: Vec<_> = r
            .ledger
            .wakes()
            .await
            .unwrap()
            .into_iter()
            .map(|w| (w.agent, w.reason))
            .collect();
        assert!(
            !wakes_before
                .iter()
                .any(|(a, reason)| a == "frontend" && *reason == WakeReason::Mention),
            "non-mention @ forms must not wake frontend: {wakes_before:?}"
        );

        // Explicit `@frontend` wakes frontend with WakeReason::Mention; self-mention `@ops` does not wake ops.
        r.ledger
            .comment(
                &t.id,
                "@frontend please look (cc @ops)",
                false,
                "agent:ops",
                Some("s-ops"),
            )
            .await
            .unwrap();
        let wakes_after: Vec<_> = r
            .ledger
            .wakes()
            .await
            .unwrap()
            .into_iter()
            .map(|w| (w.agent, w.reason))
            .collect();
        assert!(
            wakes_after.contains(&("frontend".into(), WakeReason::Mention)),
            "explicit @frontend must wake frontend with Mention: {wakes_after:?}"
        );
        assert!(
            !wakes_after.contains(&("ops".into(), WakeReason::Mention)),
            "actor self-mention must not wake actor: {wakes_after:?}"
        );
    }

    #[test]
    fn mentioned_agents_utf8_and_edge_cases() {
        let agents: Vec<String> = vec!["frontend".into(), "ops".into(), "qa_lead".into()];
        let empty: Vec<String> = Vec::new();
        let with_hyphen: Vec<String> = vec!["frontend".into(), "frontend-x".into()];

        // Bare words never match.
        assert_eq!(mentioned_agents("frontend", &agents), empty);
        assert_eq!(
            mentioned_agents(
                "frontend `anthropic/claude-sonnet-5-5`, backends look good",
                &agents
            ),
            empty
        );

        // Standard explicit `@name` forms and ASCII case-insensitivity.
        assert_eq!(
            mentioned_agents("@frontend please look", &agents),
            vec!["frontend"]
        );
        assert_eq!(mentioned_agents("@Frontend", &agents), vec!["frontend"]);
        assert_eq!(mentioned_agents("(@frontend)", &agents), vec!["frontend"]);
        assert_eq!(mentioned_agents("@frontend,", &agents), vec!["frontend"]);
        assert_eq!(mentioned_agents("@@frontend", &agents), vec!["frontend"]);
        assert_eq!(mentioned_agents("@qa_lead!", &agents), vec!["qa_lead"]);
        assert_eq!(
            mentioned_agents("[@frontend](agent:frontend)", &agents),
            vec!["frontend"]
        );
        assert_eq!(mentioned_agents("<@frontend>", &agents), vec!["frontend"]);

        // Trailing `@` and empty inputs do not match or panic.
        assert_eq!(mentioned_agents("", &agents), empty);
        assert_eq!(mentioned_agents("@", &agents), empty);
        assert_eq!(mentioned_agents("trailing @", &agents), empty);
        assert_eq!(mentioned_agents("@frontend", &empty), empty);

        // Emails and alphanumeric-preceded `@` do not match.
        assert_eq!(mentioned_agents("email a@frontend.dev", &agents), empty);
        assert_eq!(mentioned_agents("user@frontend.example", &agents), empty);
        assert_eq!(mentioned_agents("1@frontend", &agents), empty);

        // Extended `[A-Za-z0-9_-]` tokens must match the whole token, not a prefix.
        assert_eq!(mentioned_agents("@frontend-x", &agents), empty);
        assert_eq!(mentioned_agents("@frontend_x", &agents), empty);
        assert_eq!(
            mentioned_agents("@frontend-x", &with_hyphen),
            vec!["frontend-x"]
        );

        // UTF-8 multi-byte sweep around and directly before/after `@name`.
        assert_eq!(mentioned_agents("é@frontend", &agents), empty);
        assert_eq!(mentioned_agents("→@frontend ü", &agents), vec!["frontend"]);
        assert_eq!(mentioned_agents("@frontendé", &agents), vec!["frontend"]);
        assert_eq!(mentioned_agents("🔥@frontend", &agents), vec!["frontend"]);
        assert_eq!(mentioned_agents("@frontend🔥", &agents), vec!["frontend"]);
        assert_eq!(
            mentioned_agents("🎉 @frontend 🎉", &agents),
            vec!["frontend"]
        );
        assert_eq!(
            mentioned_agents("héllo →@Frontend, 👋 @ops & @frontend!", &agents),
            vec!["frontend", "ops"]
        );
    }

    /// Item B: assign + comment within the pending window coalesce into a single
    /// delivery with reason `assigned` and the comment text carried in `comments`.
    /// Works in both orders (`assigned` then `comment`, and `comment` then `assigned`).
    #[tokio::test]
    async fn assign_and_comment_coalesce_into_single_delivery_with_comments() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.tick(1_000);
        r.ledger
            .comment(&t.id, "start with module X", false, "user", None)
            .await
            .unwrap();

        let first = r.ledger.dispatch().await.unwrap();
        assert_eq!(first.len(), 1, "exactly one wake delivered");
        assert_eq!(first[0].wake.reason, WakeReason::Assigned);
        assert!(
            first[0]
                .comments
                .iter()
                .any(|c| c.text.contains("start with module X")),
            "assigned delivery must carry the pending comment: {:?}",
            first[0].comments
        );
        r.ledger.delivered(&first[0].wake, None).await.unwrap();
        r.ledger.finish_wake(&first[0].wake).await.unwrap();

        let second = r.ledger.dispatch().await.unwrap();
        assert!(
            second.is_empty(),
            "no duplicate comment wake after coalesced assigned wake: {:?}",
            second.iter().map(|d| d.wake.reason).collect::<Vec<_>>()
        );

        // Reverse order: comment on backlog task, then move to todo (`assigned`).
        let mut input = planned("backlog then start", None, &[]);
        input.state = TaskState::Backlog;
        input.owner = Owner::Agent("ops".into());
        let b = r
            .ledger
            .create(input, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        r.tick(1_000);
        r.ledger
            .comment(&b.id, "context before start", false, "user", None)
            .await
            .unwrap();
        r.tick(1_000);
        r.ledger
            .move_to(&b.id, TaskState::Todo, None, None, None, "user", None)
            .await
            .unwrap();

        let rev = r.ledger.dispatch().await.unwrap();
        assert_eq!(rev.len(), 1);
        assert_eq!(rev[0].wake.reason, WakeReason::Assigned);
        assert!(
            rev[0]
                .comments
                .iter()
                .any(|c| c.text.contains("context before start")),
            "upgraded assigned wake must carry prior comment: {:?}",
            rev[0].comments
        );
        r.ledger.delivered(&rev[0].wake, None).await.unwrap();
        r.ledger.finish_wake(&rev[0].wake).await.unwrap();
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "no leftover comment wake after upgrade"
        );
    }

    /// Item B: wakes raised while an agent is paused coalesce the same way,
    /// multiple comments coalesce into one delivery with all comment text,
    /// and priority ordering (`assigned/reassigned/review/blockers_resolved/children_completed > answer > mention > comment`) wins.
    #[tokio::test]
    async fn paused_wakes_and_two_comments_coalesce_by_priority() {
        let mut r = rig().await;
        // 1. Paused agent: assign + two comments -> single `assigned` delivery with both comments.
        r.router.paused.lock().unwrap().insert("ops".into());
        let t = r.task("agent:ops").await;
        r.tick(1_000);
        r.ledger
            .comment(&t.id, "paused detail one", false, "user", None)
            .await
            .unwrap();
        r.tick(1_000);
        r.ledger
            .comment(&t.id, "paused detail two", false, "user", None)
            .await
            .unwrap();
        assert!(r.ledger.dispatch().await.unwrap().is_empty());

        r.router.paused.lock().unwrap().remove("ops");
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].wake.reason, WakeReason::Assigned);
        assert!(
            d[0].comments.iter().any(|c| c.text == "paused detail one")
                && d[0].comments.iter().any(|c| c.text == "paused detail two"),
            "coalesced paused wake must carry both comments: {:?}",
            d[0].comments
        );
        r.ledger.delivered(&d[0].wake, None).await.unwrap();
        r.ledger.finish_wake(&d[0].wake).await.unwrap();
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "no second wake after unpausing"
        );

        // 2. Two comments on an active task -> single `comment` delivery carrying both.
        r.tick(1_000);
        r.ledger
            .comment(&t.id, "follow-up one", false, "user", None)
            .await
            .unwrap();
        r.tick(1_000);
        r.ledger
            .comment(&t.id, "follow-up two", false, "user", None)
            .await
            .unwrap();
        let c = r.ledger.dispatch().await.unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].wake.reason, WakeReason::Comment);
        assert_eq!(
            c[0].comments
                .iter()
                .map(|x| x.text.as_str())
                .collect::<Vec<_>>(),
            vec!["follow-up one", "follow-up two"]
        );
        r.ledger.delivered(&c[0].wake, None).await.unwrap();
        r.ledger.finish_wake(&c[0].wake).await.unwrap();
        assert!(r.ledger.dispatch().await.unwrap().is_empty());

        // 3. Priority ladder: comment < mention < answer < reassigned.
        let now = r.clock.load(Ordering::SeqCst);
        r.ledger
            .store
            .raise("ops", Some(&t.id), WakeReason::Comment, now + 1)
            .await
            .unwrap();
        r.ledger
            .store
            .raise("ops", Some(&t.id), WakeReason::Mention, now + 2)
            .await
            .unwrap();
        r.ledger
            .store
            .raise("ops", Some(&t.id), WakeReason::Answer, now + 3)
            .await
            .unwrap();
        let p = r.ledger.dispatch().await.unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].wake.reason, WakeReason::Answer);
        r.ledger.delivered(&p[0].wake, None).await.unwrap();
        r.ledger.finish_wake(&p[0].wake).await.unwrap();
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "lower-priority comment/mention wakes must not deliver separately"
        );
    }

    /// N2 (Mb5c): a non-holder session's `continuing:session:<child>`
    /// disposition makes neither `is_continuing_child_claimed` nor
    /// `checkout_with_transfer` fire.
    #[tokio::test]
    async fn non_holder_continuing_does_not_claim_child_or_trigger_transfer() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s1-ops", "agent:ops")
            .await
            .unwrap();
        // A different session (not checkout holder `s1-ops`) writes continuing.
        r.ledger
            .note_disposition(
                &t.id,
                "continuing:session:child-spoof",
                "agent:ops",
                Some("s-intruder"),
            )
            .await
            .unwrap();

        assert!(
            !r.ledger
                .is_continuing_child_claimed("child-spoof")
                .await
                .unwrap(),
            "non-holder continuing must not claim child while unfenced"
        );

        // Fence `s1-ops` and verify neither claimed nor transfer fires.
        r.ledger.release_stream("s1-ops").await.unwrap();
        assert!(
            !r.ledger
                .is_continuing_child_claimed("child-spoof")
                .await
                .unwrap(),
            "non-holder continuing must not claim child while fenced"
        );

        let (_resumed, transfer) = r
            .ledger
            .checkout_with_transfer(&t.id, "s2-ops", "agent:ops")
            .await
            .unwrap();
        assert_eq!(
            transfer, None,
            "non-holder continuing must not trigger checkout transfer"
        );
    }

    /// N4: `episode_closing` scopes `continuing` dispositions to the current
    /// unfenced checkout episode and holder session — neither a prior checkout
    /// epoch's disposition nor a non-holder session's disposition keeps a
    /// closing episode's task in `Doing`.
    #[tokio::test]
    async fn episode_closing_scopes_continuing_to_checkout_session_and_epoch() {
        let mut r = rig().await;

        // 1. Prior checkout epoch's continuing must not carry over to s2's checkout.
        let t_old = r.task("agent:ops").await;
        r.ledger
            .checkout(&t_old.id, "s1-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t_old.id,
                "continuing:schedule nightly",
                "agent:ops",
                Some("s1-ops"),
            )
            .await
            .unwrap();
        r.ledger.release_stream("s1-ops").await.unwrap();
        r.ledger
            .checkout(&t_old.id, "s2-ops", "agent:ops")
            .await
            .unwrap();

        // 2. Non-holder session's continuing in the current epoch must not match.
        let t_other = r.task("agent:ops").await;
        r.ledger
            .checkout(&t_other.id, "s2-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t_other.id,
                "continuing:schedule nightly",
                "agent:ops",
                Some("s-intruder"),
            )
            .await
            .unwrap();

        // 3. Holder session's continuing in the current epoch DOES keep the task in Doing.
        let t_ok = r.task("agent:ops").await;
        r.ledger
            .checkout(&t_ok.id, "s2-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t_ok.id,
                "continuing:schedule nightly",
                "agent:ops",
                Some("s2-ops"),
            )
            .await
            .unwrap();

        let blocked = r
            .ledger
            .episode_closing("ops", &["s2-ops".into()])
            .await
            .unwrap();
        assert!(
            blocked.contains(&t_old.id),
            "prior epoch continuing must not save s2 on episode_closing: {blocked:?}"
        );
        assert!(
            blocked.contains(&t_other.id),
            "non-holder continuing must not save s2 on episode_closing: {blocked:?}"
        );
        assert!(
            !blocked.contains(&t_ok.id),
            "holder's current-epoch continuing must keep task in Doing: {blocked:?}"
        );
        assert_eq!(
            r.ledger.get(&t_old.id).await.unwrap().state,
            TaskState::Blocked
        );
        assert_eq!(
            r.ledger.get(&t_other.id).await.unwrap().state,
            TaskState::Blocked
        );
        assert_eq!(
            r.ledger.get(&t_ok.id).await.unwrap().state,
            TaskState::Doing
        );
    }

    /// N5 (probe L1): after `continuing_child_finished` retires the continuing
    /// disposition on a live holder (`continuing:reported:<child>`), if the
    /// holder stream later closes and is resumed by `s2`, `child` is still
    /// claimed and reparented on `checkout_with_transfer` so later child turns
    /// reach `s2` instead of the archived stream.
    #[tokio::test]
    async fn continuing_child_reported_still_reparents_on_resume_checkout() {
        let mut r = rig().await;
        r.router
            .desks
            .lock()
            .unwrap()
            .insert("ops".into(), "d-ops".into());
        // `s1-ops` is registered as a live stream of ops's desk so
        // `continuing_child_finished` treats it as alive and writes
        // `continuing:reported:child-1`.
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "d-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t.id,
                "continuing:session:child-1",
                "agent:ops",
                Some("d-ops"),
            )
            .await
            .unwrap();
        let woken = r
            .ledger
            .continuing_child_finished("child-1", Some("initial report"))
            .await
            .unwrap();
        assert_eq!(woken, vec![t.id.clone()]);
        assert!(
            !r.ledger
                .load(&t.id)
                .await
                .unwrap()
                .checkout
                .unwrap()
                .orphaned,
            "live holder must stay unfenced after report"
        );

        // Later the holder closes (fenced) while child-1 may still keep running.
        let fenced = r.ledger.release_stream("d-ops").await.unwrap();
        assert_eq!(fenced, vec![t.id.clone()]);

        // Child must still be claimed for the fenced episode and transferred to s2 on resume.
        assert!(
            r.ledger
                .is_continuing_child_claimed("child-1")
                .await
                .unwrap(),
            "reported child of fenced episode must remain claimed until resume or close"
        );
        let (_resumed, transfer) = r
            .ledger
            .checkout_with_transfer(&t.id, "s2-ops", "agent:ops")
            .await
            .unwrap();
        assert_eq!(
            transfer,
            Some(CheckoutTransfer {
                old_session: "d-ops".into(),
                new_session: "s2-ops".into(),
                child: "child-1".into(),
            }),
            "resume checkout must reparent child even after continuing:reported"
        );

        // If the holder subsequently writes a non-child disposition after reporting,
        // transfer must NOT carry the old child.
        let t2 = r.task("agent:ops").await;
        r.ledger
            .checkout(&t2.id, "d-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t2.id,
                "continuing:session:child-2",
                "agent:ops",
                Some("d-ops"),
            )
            .await
            .unwrap();
        r.ledger
            .continuing_child_finished("child-2", Some("done"))
            .await
            .unwrap();
        r.ledger
            .note_disposition(&t2.id, "delegated", "agent:ops", Some("d-ops"))
            .await
            .unwrap();
        r.ledger.release_stream("d-ops").await.unwrap();
        assert!(
            !r.ledger
                .is_continuing_child_claimed("child-2")
                .await
                .unwrap()
        );
        let (_, transfer2) = r
            .ledger
            .checkout_with_transfer(&t2.id, "s2-ops", "agent:ops")
            .await
            .unwrap();
        assert_eq!(transfer2, None);
    }

    /// N1 (ledger leave-Doing): closing or moving a claiming `Doing` task out
    /// of `Doing` (done, review, blocked, cancelled, reassign) without a new
    /// checkout records its continuing child for owner-desk flush.
    #[tokio::test]
    async fn leaving_doing_releases_continuing_child_for_parked_flush() {
        let mut r = rig().await;

        // 1. Done (user closes Doing task directly).
        let t_done = r.task("agent:ops").await;
        r.ledger
            .checkout(&t_done.id, "s1-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t_done.id,
                "continuing:session:child-done",
                "agent:ops",
                Some("s1-ops"),
            )
            .await
            .unwrap();
        r.ledger
            .move_to(&t_done.id, TaskState::Done, None, None, None, "user", None)
            .await
            .unwrap();
        assert_eq!(
            r.ledger.take_released_continuing_children(),
            vec![("child-done".into(), Owner::Agent("ops".into()))]
        );
        assert!(
            !r.ledger
                .is_continuing_child_claimed("child-done")
                .await
                .unwrap()
        );

        // 2. Review.
        let t_rev = r.task("agent:ops").await;
        r.ledger
            .checkout(&t_rev.id, "s1-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t_rev.id,
                "continuing:session:child-rev",
                "agent:ops",
                Some("s1-ops"),
            )
            .await
            .unwrap();
        r.ledger
            .move_to(
                &t_rev.id,
                TaskState::Review,
                None,
                None,
                None,
                "agent:ops",
                Some("s1-ops"),
            )
            .await
            .unwrap();
        assert_eq!(
            r.ledger.take_released_continuing_children(),
            vec![("child-rev".into(), Owner::Agent("ops".into()))]
        );

        // 3. Cancelled.
        let t_cancel = r.task("agent:ops").await;
        r.ledger
            .checkout(&t_cancel.id, "s1-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t_cancel.id,
                "continuing:session:child-cancel",
                "agent:ops",
                Some("s1-ops"),
            )
            .await
            .unwrap();
        r.ledger
            .move_to(
                &t_cancel.id,
                TaskState::Cancelled,
                None,
                None,
                None,
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            r.ledger.take_released_continuing_children(),
            vec![("child-cancel".into(), Owner::Agent("ops".into()))]
        );

        // 4. Reassign (retains previous owner `ops` for desk flush).
        let t_reas = r.task("agent:ops").await;
        r.ledger
            .checkout(&t_reas.id, "s1-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t_reas.id,
                "continuing:session:child-reas",
                "agent:ops",
                Some("s1-ops"),
            )
            .await
            .unwrap();
        r.ledger
            .reassign(
                &t_reas.id,
                Owner::Agent("lead".into()),
                "better fit",
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            r.ledger.take_released_continuing_children(),
            vec![("child-reas".into(), Owner::Agent("ops".into()))]
        );

        // 5. Blocked via no_continuation.
        let t_blk = r.task("agent:ops").await;
        r.ledger
            .checkout(&t_blk.id, "s1-ops", "agent:ops")
            .await
            .unwrap();
        r.ledger
            .note_disposition(
                &t_blk.id,
                "continuing:session:child-blk",
                "agent:ops",
                Some("s1-ops"),
            )
            .await
            .unwrap();
        r.ledger
            .no_continuation_by_id(&t_blk.id, "ops", "child died")
            .await
            .unwrap();
        assert_eq!(
            r.ledger.take_released_continuing_children(),
            vec![("child-blk".into(), Owner::Agent("ops".into()))]
        );
    }

    /// Item 4: a held desk wake while `pause_all` is ON is not dispatched until
    /// resume, and is delivered exactly once after resume (coalescing duplicates).
    #[tokio::test]
    async fn pause_all_holds_desk_wake_and_delivers_once_after_resume() {
        let mut r = rig().await;
        let dir = tempfile::tempdir().unwrap();
        let gate = runtime::PauseAllGate::load(dir.path());
        r.ledger.pause_all = Some(gate.clone());

        // Engage pause_all before raising desk wakes.
        gate.set(runtime::PauseAll::active(1_000, "test-engine"))
            .unwrap();

        let t = r.task("agent:ops").await;
        r.tick(1_000);
        r.ledger
            .comment(&t.id, "extra comment while paused", false, "user", None)
            .await
            .unwrap();

        // While paused: ZERO wakes are dispatched.
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "no wake may be dispatched while pause_all is ON"
        );

        // Resume: held wake is delivered ONCE (with comments coalesced).
        gate.set(runtime::PauseAll::inactive()).unwrap();
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(d.len(), 1, "expected exactly 1 wake delivery after resume");
        assert_eq!(d[0].wake.agent, "ops");
        assert_eq!(d[0].wake.reason, WakeReason::Assigned);
        assert!(
            d[0].comments
                .iter()
                .any(|c| c.text == "extra comment while paused"),
            "coalesced wake should carry comment added while paused"
        );
        r.ledger.delivered(&d[0].wake, None).await.unwrap();
        r.ledger.finish_wake(&d[0].wake).await.unwrap();
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "held wake must not deliver a second time"
        );
    }

    #[tokio::test]
    async fn unknown_caller_is_subject_to_cross_task_write_cap() {
        let mut r = rig().await;
        r.ledger.cfg.cross_task_write_cap = 1;
        let a = r.task("agent:lead").await;
        let b = r.task("agent:lead").await;
        retitle(&mut r, &a, "unknown:s-ghost", "s-ghost")
            .await
            .unwrap();
        let e = retitle(&mut r, &b, "unknown:s-ghost", "s-ghost")
            .await
            .unwrap_err();
        assert!(e.starts_with("tasks.cross_task_write_cap"), "{e}");
        assert!(e.contains("as non-owner caller `unknown:s-ghost`"), "{e}");
        // write_budget agrees with charge: the capped non-agent caller sees
        // where it stands.
        assert_eq!(
            r.ledger
                .write_budget("unknown:s-ghost", "s-ghost")
                .await
                .unwrap(),
            Some(crate::WriteBudget {
                used: 1,
                cap: 1,
                window_secs: r.ledger.cfg.cross_task_write_window_secs
            })
        );
        // owner (`user`) remains uncapped across the same tasks
        retitle(&mut r, &a, "user", "s-user").await.unwrap();
        retitle(&mut r, &b, "user", "s-user").await.unwrap();
        assert_eq!(r.ledger.write_budget("user", "s-user").await.unwrap(), None);
    }

    #[tokio::test]
    async fn unknown_caller_does_not_see_all_waiting_on_user_items() {
        let mut r = rig().await;
        let (_t, decision) = escalated_to_user(&mut r, false).await;
        let user_waiting = r.ledger.waiting_on_user("user").await.unwrap();
        assert_eq!(user_waiting.len(), 1);
        assert_eq!(user_waiting[0].key, decision);
        assert!(
            r.ledger
                .waiting_on_user("unknown:s-ghost")
                .await
                .unwrap()
                .is_empty(),
            "unresolved caller must not see waiting_on_user items"
        );
        assert!(
            r.ledger
                .waiting_on_user("schedule:nightly")
                .await
                .unwrap()
                .is_empty(),
            "schedule caller must not see waiting_on_user items"
        );
    }

    #[tokio::test]
    async fn answer_decision_is_refused_unless_caller_is_the_target() {
        let mut r = rig().await;
        let (t, decision) = escalated_to_user(&mut r, false).await;
        for actor in [
            "agent:lead",
            "agent:ops",
            "unknown:s-ghost",
            "schedule:nightly",
        ] {
            let e = r
                .ledger
                .answer_decision(&decision, "spend", actor, None)
                .await
                .unwrap_err();
            assert_eq!(
                e,
                format!(
                    "{decision} was escalated to user; only they (or the user) can decide it (caller: {actor})"
                )
            );
            assert_eq!(
                r.ledger.get(&t.id).await.unwrap().blockers,
                vec![decision.clone()]
            );
        }
        r.ledger
            .answer_decision(&decision, "spend", "user", None)
            .await
            .unwrap();
        assert!(r.ledger.get(&t.id).await.unwrap().blockers.is_empty());
    }

    #[tokio::test]
    async fn unknown_caller_escalate_is_rejected_as_non_agent() {
        let mut r = rig().await;
        let t = r.task("agent:lead").await;
        let user_err = r
            .ledger
            .escalate(&t.id, packet::Ask::new("?"), "user", None)
            .await
            .unwrap_err();
        assert_eq!(user_err, "you are the top of the line; decide it");
        let unk_err = r
            .ledger
            .escalate(&t.id, packet::Ask::new("?"), "unknown:s-ghost", None)
            .await
            .unwrap_err();
        assert_eq!(
            unk_err,
            "only an agent can escalate a decision (caller: unknown:s-ghost)"
        );
        let sched_err = r
            .ledger
            .escalate(&t.id, packet::Ask::new("?"), "schedule:nightly", None)
            .await
            .unwrap_err();
        assert_eq!(
            sched_err,
            "only an agent can escalate a decision (caller: schedule:nightly)"
        );
    }

    #[tokio::test]
    async fn schedule_caller_can_see_agent_and_user_tasks() {
        let mut r = rig().await;
        let agent_task = r.task("agent:ops").await;
        let user_task = r.task("user").await;
        assert!(
            r.ledger.can_see("schedule:x", &agent_task),
            "schedule caller must see agent-owned task"
        );
        assert!(
            r.ledger.can_see("schedule:x", &user_task),
            "schedule caller must see user-owned task"
        );
        // Unresolved callers remain fail-closed.
        assert!(
            !r.ledger.can_see("unknown:s-ghost", &agent_task),
            "unknown caller must not see agent-owned task"
        );
        assert!(
            !r.ledger.can_see("unknown:s-ghost", &user_task),
            "unknown caller must not see user-owned task"
        );
    }

    #[tokio::test]
    async fn schedule_caller_list_visible_returns_all_owners() {
        let mut r = rig().await;
        let t_ops = r.task("agent:ops").await;
        let t_lead = r.task("agent:lead").await;
        let t_user = r.task("user").await;
        r.ledger
            .checkout(&t_ops.id, "s-ops", "agent:ops")
            .await
            .unwrap();

        let page = r
            .ledger
            .list_visible(
                &TaskListQuery {
                    limit: 50,
                    ..Default::default()
                },
                "schedule:x",
            )
            .await
            .unwrap();
        let ids: HashSet<String> = page.tasks.iter().map(|t| t.id.0.clone()).collect();
        assert_eq!(
            ids,
            set(&[&t_ops.id.0, &t_lead.id.0, &t_user.id.0]),
            "schedule caller must see every task across owners"
        );

        // Matches the owner's agent-watchdog query: `task_list(state="doing")`.
        let doing = r
            .ledger
            .list_visible(
                &TaskListQuery {
                    state: Some(vec![TaskState::Doing]),
                    limit: 50,
                    ..Default::default()
                },
                "schedule:agent-watchdog",
            )
            .await
            .unwrap();
        assert_eq!(doing.tasks.len(), 1);
        assert_eq!(doing.tasks[0].id, t_ops.id);

        // Unresolved callers still see zero rows.
        let unknown = r
            .ledger
            .list_visible(
                &TaskListQuery {
                    limit: 50,
                    ..Default::default()
                },
                "unknown:s-ghost",
            )
            .await
            .unwrap();
        assert!(unknown.tasks.is_empty());
    }

    #[tokio::test]
    async fn schedule_caller_events_visible_reads_task_and_project() {
        let r = rig().await;
        let t_ops = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "ops work".into(),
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
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        let t_user = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "user work".into(),
                    brief: "b".into(),
                    owner: Owner::User,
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
                WakeReason::Assigned,
            )
            .await
            .unwrap();

        // Per-task `events_visible` goes through `can_see`.
        let by_task = r
            .ledger
            .events_visible(
                &TaskEventsQuery {
                    task: Some(t_ops.id.clone()),
                    limit: 50,
                    ..Default::default()
                },
                "schedule:x",
            )
            .await
            .unwrap();
        assert!(
            !by_task.events.is_empty(),
            "schedule caller must read task events for agent-owned task"
        );
        assert!(by_task.events.iter().all(|e| e.task_id == t_ops.id.0));

        // Per-project `events_visible` filters tasks through `can_see`.
        let by_project = r
            .ledger
            .events_visible(
                &TaskEventsQuery {
                    project: Some("alpha".into()),
                    limit: 50,
                    ..Default::default()
                },
                "schedule:x",
            )
            .await
            .unwrap();
        let seen_tasks: HashSet<String> = by_project
            .events
            .iter()
            .map(|e| e.task_id.clone())
            .collect();
        assert_eq!(
            seen_tasks,
            set(&[&t_ops.id.0, &t_user.id.0]),
            "schedule caller must read project events across all owners"
        );
    }

    #[tokio::test]
    async fn schedule_caller_writes_stay_fail_closed() {
        let mut r = rig().await;
        r.ledger.cfg.cross_task_write_cap = 1;

        // 1. create: priority is refused for `schedule:x`.
        let create_err = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Backlog,
                    title: "urgent by schedule".into(),
                    brief: "b".into(),
                    owner: Owner::Agent("ops".into()),
                    reviewer: None,
                    parent: None,
                    project: None,
                    where_: None,
                    harness: None,
                    external: vec![],
                    done_when: None,
                    attachments: vec![],
                    priority: Some(Priority::Urgent),
                    blockers: vec![],
                    accent: None,
                    why: None,
                    item: None,
                    graph: None,
                    params: Default::default(),
                    assign: Default::default(),
                },
                "schedule:x",
                Some("s-sched"),
                WakeReason::Assigned,
            )
            .await
            .unwrap_err();
        assert_eq!(create_err, "only the user or a desk may set priority");

        // 2. move_to: user-only shortcut (backlog -> done) and owner/reviewer moves are refused.
        let backlog = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Backlog,
                    title: "queued".into(),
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
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        let move_backlog_err = r
            .ledger
            .move_to(
                &backlog.id,
                TaskState::Done,
                None,
                None,
                None,
                "schedule:x",
                Some("s-sched"),
            )
            .await
            .unwrap_err();
        assert!(
            move_backlog_err.contains("is not allowed"),
            "unexpected move error: {move_backlog_err}"
        );

        let doing = r.task("agent:ops").await;
        r.ledger
            .checkout(&doing.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        let move_review_err = r
            .ledger
            .move_to(
                &doing.id,
                TaskState::Review,
                None,
                None,
                None,
                "schedule:x",
                Some("s-sched"),
            )
            .await
            .unwrap_err();
        assert!(
            move_review_err.contains("review is the owner's"),
            "unexpected move_to(Review) error: {move_review_err}"
        );

        // 3. update: priority is refused, and cross-task write cap still binds.
        let upd_prio_err = r
            .ledger
            .update(
                &backlog.id,
                TaskPatch {
                    priority: Some(Priority::High),
                    ..Default::default()
                },
                "schedule:x",
                Some("s-sched"),
            )
            .await
            .unwrap_err();
        assert_eq!(upd_prio_err, "only the user or a desk may set priority");

        let extra = r.task("agent:lead").await;
        retitle(&mut r, &backlog, "schedule:x", "s-sched")
            .await
            .unwrap();
        let cap_err = retitle(&mut r, &extra, "schedule:x", "s-sched")
            .await
            .unwrap_err();
        assert!(
            cap_err.starts_with("tasks.cross_task_write_cap"),
            "{cap_err}"
        );
        assert!(
            cap_err.contains("as non-owner caller `schedule:x`"),
            "{cap_err}"
        );

        // 4. checkout: unconditionally refused for non-owner `schedule:x`.
        let checkout_err = r
            .ledger
            .checkout(&extra.id, "s-sched", "schedule:x")
            .await
            .unwrap_err();
        assert!(
            checkout_err.contains("not the owner"),
            "unexpected checkout error: {checkout_err}"
        );
    }

    #[tokio::test]
    async fn deck_caller_can_see_and_read_board_while_writes_stay_fail_closed() {
        let mut r = rig().await;
        r.ledger.cfg.cross_task_write_cap = 1;

        let t_ops = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: "ops task".into(),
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
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        let t_user = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Backlog,
                    title: "user task".into(),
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
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        let t_lead = r.task("agent:lead").await;

        assert!(r.ledger.can_see("deck:dk1", &t_ops));
        assert!(r.ledger.can_see("deck:dk1", &t_user));
        assert!(r.ledger.can_see("deck:dk1", &t_lead));
        assert!(!r.ledger.can_see("unknown:s-ghost", &t_ops));

        let page = r
            .ledger
            .list_visible(
                &TaskListQuery {
                    limit: 1000,
                    ..Default::default()
                },
                "deck:dk1",
            )
            .await
            .unwrap();
        assert_eq!(page.total, 3);
        let ids: HashSet<String> = page.tasks.iter().map(|t| t.id.0.clone()).collect();
        assert_eq!(ids, set(&[&t_ops.id.0, &t_user.id.0, &t_lead.id.0]));

        let by_project = r
            .ledger
            .events_visible(
                &TaskEventsQuery {
                    project: Some("alpha".into()),
                    limit: 50,
                    ..Default::default()
                },
                "deck:dk1",
            )
            .await
            .unwrap();
        let ev_tasks: HashSet<String> = by_project
            .events
            .iter()
            .map(|e| e.task_id.clone())
            .collect();
        assert_eq!(ev_tasks, set(&[&t_ops.id.0, &t_user.id.0]));

        // Writes stay fail-closed for `deck:dk1`.
        let prio_err = r
            .ledger
            .create(
                TaskCreate {
                    state: TaskState::Backlog,
                    title: "urgent by deck".into(),
                    brief: "b".into(),
                    owner: Owner::Agent("ops".into()),
                    reviewer: None,
                    parent: None,
                    project: None,
                    where_: None,
                    harness: None,
                    external: vec![],
                    done_when: None,
                    attachments: vec![],
                    priority: Some(Priority::Urgent),
                    blockers: vec![],
                    accent: None,
                    why: None,
                    item: None,
                    graph: None,
                    params: Default::default(),
                    assign: Default::default(),
                },
                "deck:dk1",
                Some("s-deck"),
                WakeReason::Assigned,
            )
            .await
            .unwrap_err();
        assert_eq!(prio_err, "only the user or a desk may set priority");

        let move_err = r
            .ledger
            .move_to(
                &t_user.id,
                TaskState::Done,
                None,
                None,
                None,
                "deck:dk1",
                Some("s-deck"),
            )
            .await
            .unwrap_err();
        assert!(move_err.contains("is not allowed"), "{move_err}");

        let checkout_err = r
            .ledger
            .checkout(&t_ops.id, "s-deck", "deck:dk1")
            .await
            .unwrap_err();
        assert!(checkout_err.contains("not the owner"), "{checkout_err}");

        retitle(&mut r, &t_user, "deck:dk1", "s-deck")
            .await
            .unwrap();
        let cap_err = retitle(&mut r, &t_lead, "deck:dk1", "s-deck")
            .await
            .unwrap_err();
        assert!(
            cap_err.starts_with("tasks.cross_task_write_cap"),
            "{cap_err}"
        );
        assert!(
            cap_err.contains("as non-owner caller `deck:dk1`"),
            "{cap_err}"
        );
    }

    #[tokio::test]
    async fn capped_wake_retries_parks_blocked_with_history_and_stops_rewaking() {
        let mut r = rig().await;
        // Default cap is 5.
        assert_eq!(r.ledger.cfg.max_wake_retries, 5);
        let t = r.task("agent:ops").await;
        let id = t.id.clone();

        let reasons = [
            "turn error",
            "turn timed_out",
            "turn error",
            "turn cancelled",
            "turn error",
        ];
        let backoffs = [5_000u64, 10_000, 20_000, 40_000];

        let mut wake = r.ledger.dispatch().await.unwrap().remove(0).wake;
        for (i, reason) in reasons.iter().enumerate() {
            r.ledger.delivered(&wake, None).await.unwrap();
            let parked = r
                .ledger
                .release_wake_with_reason(&wake, 0, Some(reason))
                .await
                .unwrap();
            if i < 4 {
                assert!(!parked, "attempt {} is below cap 5", i + 1);
                let cur = r.ledger.get(&id).await.unwrap();
                assert_eq!(cur.state, TaskState::Todo);
                assert_eq!(cur.no_progress_count, (i + 1) as u32);
                assert!(cur.next_wake_after_ms.is_some());
                // Exponential backoff holds the wake until the delay elapses.
                r.tick(backoffs[i] - 1_000);
                assert!(
                    r.ledger.dispatch().await.unwrap().is_empty(),
                    "attempt {} held for {} ms",
                    i + 1,
                    backoffs[i]
                );
                r.tick(2_000);
                wake = r.ledger.dispatch().await.unwrap().remove(0).wake;
            } else {
                assert!(parked, "attempt 5 hits cap 5 and parks blocked");
            }
        }

        // Parked blocked with WAKE_RETRY_CAP, no remaining wakes, no more dispatches.
        let parked = r.ledger.get(&id).await.unwrap();
        assert_eq!(parked.state, TaskState::Blocked);
        assert_eq!(parked.blockers, vec![WAKE_RETRY_CAP.to_owned()]);
        assert_eq!(parked.no_progress_count, 5);
        assert_eq!(parked.next_wake_after_ms, None);
        assert!(parked.checkout.is_none());
        assert!(
            r.ledger.wakes().await.unwrap().is_empty(),
            "all wakes cleared on retry cap"
        );
        r.tick(600_000);
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "no further wakes dispatched after cap"
        );
        // Automatic wakes are ignored while parked on WAKE_RETRY_CAP.
        r.ledger
            .wake(
                &parked,
                &Owner::Agent("ops".into()),
                WakeReason::Resume,
                "system",
            )
            .await;
        r.ledger
            .wake(
                &parked,
                &Owner::Agent("lead".into()),
                WakeReason::Review,
                "system",
            )
            .await;
        assert!(
            r.ledger.wakes().await.unwrap().is_empty(),
            "automatic wakes must not re-wake a retry-capped task"
        );

        // Thread holds the structured failure-history note with timestamp + reason per attempt.
        let doc = parked.thread.clone().expect("thread doc");
        let thread = r.thread.0.lock().unwrap()[&doc].join("\n");
        assert!(
            thread.contains("Stopped re-waking after 5 consecutive failed wakes (cap: 5)"),
            "missing cap headline in thread:\n{thread}"
        );
        for n in 1..=5 {
            assert!(
                thread.contains(&format!("- attempt {n} (")),
                "missing attempt {n} in failure history:\n{thread}"
            );
        }
        assert!(thread.contains("turn error"), "{thread}");
        assert!(thread.contains("turn timed_out"), "{thread}");
        assert!(thread.contains("turn cancelled"), "{thread}");

        // User unblock clears WAKE_RETRY_CAP, resets counter, and resumes waking.
        let unblocked = r
            .ledger
            .move_to(
                &id,
                TaskState::Todo,
                Some("try again"),
                None,
                None,
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(unblocked.state, TaskState::Todo);
        assert!(unblocked.blockers.is_empty());
        assert_eq!(unblocked.no_progress_count, 0);
        assert_eq!(unblocked.next_wake_after_ms, None);
        assert!(!r.ledger.dispatch().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn capped_retries_on_no_progress_and_no_continuation() {
        let mut r = rig().await;
        r.ledger.cfg.max_wake_retries = 3;
        let t = r.task("agent:ops").await;
        let id = t.id.clone();

        // Attempt 1: wake completed with no field change (`no_progress`).
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(d.len(), 1);
        r.ledger
            .update(&id, TaskPatch::default(), "agent:ops", Some("s-desk-ops"))
            .await
            .unwrap();
        assert_eq!(r.ledger.get(&id).await.unwrap().no_progress_count, 1);

        // Attempt 2: turn errored (`release_wake_with_reason`).
        r.ledger
            .store
            .raise("ops", Some(&id), WakeReason::Manual, r.ledger.now())
            .await
            .unwrap();
        let w2 = r.ledger.dispatch().await.unwrap().remove(0).wake;
        r.ledger.delivered(&w2, None).await.unwrap();
        assert!(
            !r.ledger
                .release_wake_with_reason(&w2, 0, Some("turn error"))
                .await
                .unwrap()
        );
        assert_eq!(r.ledger.get(&id).await.unwrap().no_progress_count, 2);
        r.tick(11_000);
        let _w3 = r.ledger.dispatch().await.unwrap().remove(0).wake;

        // Attempt 3: turn ended without disposition (`no_continuation`) -> hits cap 3!
        let parked = r
            .ledger
            .no_continuation_by_id(&id, "ops", "nudged once and still todo")
            .await
            .unwrap();
        assert_eq!(parked.state, TaskState::Blocked);
        assert!(
            parked.blockers.iter().any(|b| b == WAKE_RETRY_CAP),
            "expected WAKE_RETRY_CAP blocker: {:?}",
            parked.blockers
        );
        assert_eq!(parked.no_progress_count, 3);
        assert!(
            r.ledger.wakes().await.unwrap().is_empty(),
            "must stop waking (no manager Review wake) once cap is reached"
        );

        let doc = parked.thread.clone().unwrap();
        let thread = r.thread.0.lock().unwrap()[&doc].join("\n");
        assert!(
            thread.contains("wake ended without moving task"),
            "{thread}"
        );
        assert!(thread.contains("turn error"), "{thread}");
        assert!(thread.contains("nudged once and still todo"), "{thread}");
    }

    #[tokio::test]
    async fn capped_retries_on_repeated_turn_restarts() {
        let mut r = rig().await;
        r.ledger.cfg.max_wake_retries = 3;
        let t = r.task("agent:ops").await;
        let id = t.id.clone();

        // Dispatch & finish the initial Assigned wake, then check out (`Todo -> Doing`).
        let init_wake = r.ledger.dispatch().await.unwrap().remove(0).wake;
        r.ledger.checkout(&id, "s-1", "agent:ops").await.unwrap();
        r.ledger.finish_wake(&init_wake).await.unwrap();

        // Restart 1: stream closed -> fenced, immediate Resume wake (count 1).
        r.ledger.release_stream("s-1").await.unwrap();
        let cur = r.ledger.get(&id).await.unwrap();
        assert_eq!(cur.state, TaskState::Doing);
        assert_eq!(cur.no_progress_count, 1);
        assert_eq!(cur.next_wake_after_ms, None);
        let d = r.ledger.dispatch().await.unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].wake.reason, WakeReason::Resume);
        r.ledger.delivered(&d[0].wake, Some("s-2")).await.unwrap();

        // Re-checkout of an orphaned Doing task must NOT reset no_progress_count.
        r.ledger.checkout(&id, "s-2", "agent:ops").await.unwrap();
        assert_eq!(r.ledger.get(&id).await.unwrap().no_progress_count, 1);

        // Restart 2: stream closed again -> count 2 with 5s backoff.
        r.ledger.release_stream("s-2").await.unwrap();
        let cur = r.ledger.get(&id).await.unwrap();
        assert_eq!(cur.state, TaskState::Doing);
        assert_eq!(cur.no_progress_count, 2);
        assert!(cur.next_wake_after_ms.is_some());
        r.tick(4_000);
        assert!(
            r.ledger.dispatch().await.unwrap().is_empty(),
            "backed off 5s"
        );
        r.tick(2_000);
        let d2 = r.ledger.dispatch().await.unwrap();
        assert_eq!(d2.len(), 1);
        assert_eq!(d2[0].wake.reason, WakeReason::Resume);
        r.ledger.delivered(&d2[0].wake, Some("s-3")).await.unwrap();

        r.ledger.checkout(&id, "s-3", "agent:ops").await.unwrap();
        assert_eq!(r.ledger.get(&id).await.unwrap().no_progress_count, 2);

        // Restart 3: hits cap 3 -> parked blocked with history, no Resume wake.
        r.ledger.release_stream("s-3").await.unwrap();
        let parked = r.ledger.get(&id).await.unwrap();
        assert_eq!(parked.state, TaskState::Blocked);
        assert_eq!(parked.blockers, vec![WAKE_RETRY_CAP.to_owned()]);
        assert_eq!(parked.no_progress_count, 3);
        assert!(parked.checkout.is_none());
        assert!(r.ledger.wakes().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn successful_wake_or_task_move_resets_retry_counter_and_holds_do_not_count() {
        let mut r = rig().await;
        r.ledger.cfg.max_wake_retries = 3;
        let t = r.task("agent:ops").await;
        let id = t.id.clone();

        // 2 failing wakes, then a successful wake (`finish_wake`) resets the counter.
        let mut w = r.ledger.dispatch().await.unwrap().remove(0).wake;
        for delay in [5_000u64, 10_000] {
            r.ledger.delivered(&w, None).await.unwrap();
            r.ledger
                .release_wake_with_reason(&w, 0, Some("turn error"))
                .await
                .unwrap();
            r.tick(delay + 1_000);
            w = r.ledger.dispatch().await.unwrap().remove(0).wake;
        }
        assert_eq!(r.ledger.get(&id).await.unwrap().no_progress_count, 2);
        r.ledger.delivered(&w, None).await.unwrap();
        r.ledger.finish_wake(&w).await.unwrap();
        let after_ok = r.ledger.get(&id).await.unwrap();
        assert_eq!(
            (after_ok.no_progress_count, after_ok.next_wake_after_ms),
            (0, None)
        );

        // Transient holds (`held = true` and `release_wake_until`) never count against the cap.
        r.ledger
            .store
            .raise("ops", Some(&id), WakeReason::Manual, r.ledger.now())
            .await
            .unwrap();
        let mut w = r.ledger.dispatch().await.unwrap().remove(0).wake;
        for _ in 0..5 {
            r.ledger
                .delivery_failed_with_reason(&w, Some("held: desk busy"), true)
                .await
                .unwrap();
            r.tick(301_000);
            w = r.ledger.dispatch().await.unwrap().remove(0).wake;
        }
        let after_holds = r.ledger.get(&id).await.unwrap();
        assert_eq!(after_holds.state, TaskState::Todo);
        assert_eq!(after_holds.no_progress_count, 0);

        // 2 real failures, then a task move (`Todo -> Doing` via checkout) resets the counter.
        for delay in [5_000u64, 10_000] {
            r.ledger
                .release_wake_with_reason(&w, 0, Some("turn error"))
                .await
                .unwrap();
            r.tick(delay + 1_000);
            w = r.ledger.dispatch().await.unwrap().remove(0).wake;
        }
        assert_eq!(r.ledger.get(&id).await.unwrap().no_progress_count, 2);
        let moved = r.ledger.checkout(&id, "s-ops", "agent:ops").await.unwrap();
        assert_eq!(
            (moved.no_progress_count, moved.next_wake_after_ms),
            (0, None)
        );
    }
}
