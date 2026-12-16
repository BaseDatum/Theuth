//! 176 E1: roster and activity reads off the mailbox. A [`View`] is the
//! actor state those replies read, cloned synchronously in the handler; the
//! store reads and the `JobCounts` ask then run in a spawned task, so a
//! trivial ask never queues behind a session-list or transcript scan. The
//! reply is the state as of the handler plus the store as of the read.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use kameo::actor::ActorRef;
use runtime::SessionId;
use tools::{Retention, Risk, SessionWaitingDetails};
use uuid::Uuid;

use super::{Agents, first_line};
use crate::communication::PeerAddress;
use crate::store::Store;
use crate::{
    AgentInfo, AgentState, ObservedMeta, ObservedState, SessionActivity, SessionActivityState,
    SessionKind, SessionSummary, WaitingItem, WaitingKind,
};

/// In-memory display-only wake tracker owned by [`Agents`].
///
/// Display state only — never alters continuation, wake, or quiet-children delivery rules.
#[derive(Debug, Default)]
pub(super) struct DisplayActivityTracker {
    /// Sessions explicitly stopped via `stop_subagent` / `StopChild` / `OwnerStopSubagent`;
    /// forced [`SessionActivityState::Idle`] with empty `waiting_on` until a new turn begins.
    pub(super) stopped: HashSet<SessionId>,
    /// Cached `(parent, name)` for every child seen in this process (survives idle unload).
    pub(super) known_parents: HashMap<SessionId, (SessionId, String)>,
    /// Pending reminders by session → reminder id → [`WaitingItem`].
    pub(super) reminders: HashMap<SessionId, BTreeMap<String, WaitingItem>>,
    /// Running non-PTY jobs and live PTYs by session → job id → [`WaitingItem`].
    pub(super) jobs: HashMap<SessionId, BTreeMap<String, WaitingItem>>,
    /// Admitted operation id → `(session, kind, item_id)` so `Settle` retires tracked items
    /// even when no bus `JobEvent` / `ReminderEvent` arrived (e.g. unit tests).
    pub(super) op_index: HashMap<tools::OperationId, (SessionId, WaitingKind, String)>,
    /// Pending schedule wakes by session (pushed via [`crate::SetSessionSchedules`]).
    pub(super) schedules: HashMap<SessionId, Vec<WaitingItem>>,
    /// Watch-only observed children whose latest reported state is live (`Running`/`RequiresAction`).
    pub(super) observed_active: HashMap<SessionId, (SessionId, String, ObservedState)>,
    /// Last emitted `(activity, waiting_on)` per session for change deduplication.
    pub(super) last_emitted: HashMap<SessionId, (SessionActivityState, Vec<WaitingItem>)>,
}

impl DisplayActivityTracker {
    /// Remember a child's `(parent, name)` so propagation works even if the child is unloaded.
    pub(super) fn record_parent(&mut self, child: SessionId, parent: SessionId, name: String) {
        self.known_parents.insert(child, (parent, name));
    }

    /// Mark `session` explicitly stopped: forces immediate `Idle` / empty `waiting_on`,
    /// and clears tracked reminders/jobs when `kill_jobs` is set.
    pub(super) fn mark_stopped(&mut self, session: SessionId, kill_jobs: bool) {
        self.stopped.insert(session);
        if kill_jobs {
            self.reminders.remove(&session);
            self.jobs.remove(&session);
            self.op_index.retain(|_, (s, _, _)| *s != session);
        }
    }

    /// Clear explicit-stop override when a new turn starts or the child is respawned.
    pub(super) fn clear_stopped(&mut self, session: SessionId) {
        self.stopped.remove(&session);
    }

    /// Record a pending reminder for `session`.
    pub(super) fn set_reminder(
        &mut self,
        session: SessionId,
        id: String,
        message: &str,
        fires_at_secs: i64,
    ) {
        let label = first_line(message);
        let due_ms = u64::try_from(fires_at_secs)
            .ok()
            .map(|s| s.saturating_mul(1000));
        self.reminders.entry(session).or_default().insert(
            id.clone(),
            WaitingItem {
                kind: WaitingKind::Reminder,
                id,
                label,
                due_ms,
            },
        );
    }

    /// Remove a pending reminder from `session` (fired or cancelled).
    pub(super) fn remove_reminder(&mut self, session: SessionId, id: &str) {
        if let Some(map) = self.reminders.get_mut(&session) {
            map.remove(id);
            if map.is_empty() {
                self.reminders.remove(&session);
            }
        }
    }

    /// Record a running non-PTY job or live PTY for `session`.
    pub(super) fn job_started(
        &mut self,
        session: SessionId,
        id: String,
        label: &str,
        on_pty: bool,
    ) {
        let kind = if on_pty {
            WaitingKind::Terminal
        } else {
            WaitingKind::Job
        };
        self.jobs.entry(session).or_default().insert(
            id.clone(),
            WaitingItem {
                kind,
                id,
                label: first_line(label),
                due_ms: None,
            },
        );
    }

    /// Remove a finished non-PTY job or closed PTY from `session`.
    pub(super) fn job_finished(&mut self, session: SessionId, id: &str) {
        if let Some(map) = self.jobs.get_mut(&session) {
            map.remove(id);
            if map.is_empty() {
                self.jobs.remove(&session);
            }
        }
    }

    /// Mirror an admitted `tools::Operation` (fallback when `JobEvent` / `ReminderEvent` has not
    /// landed or is not wired in unit tests). Never overwrites a richer label already recorded.
    pub(super) fn admit_op(&mut self, op: &tools::Operation) -> bool {
        match &op.kind {
            tools::Kind::Job(id) => {
                self.op_index
                    .insert(op.id, (op.owner, WaitingKind::Job, id.0.clone()));
                self.jobs
                    .entry(op.owner)
                    .or_default()
                    .entry(id.0.clone())
                    .or_insert_with(|| WaitingItem {
                        kind: WaitingKind::Job,
                        id: id.0.clone(),
                        label: id.0.clone(),
                        due_ms: None,
                    });
                true
            }
            tools::Kind::Pty(id) => {
                self.op_index
                    .insert(op.id, (op.owner, WaitingKind::Terminal, id.0.clone()));
                self.jobs
                    .entry(op.owner)
                    .or_default()
                    .entry(id.0.clone())
                    .or_insert_with(|| WaitingItem {
                        kind: WaitingKind::Terminal,
                        id: id.0.clone(),
                        label: id.0.clone(),
                        due_ms: None,
                    });
                true
            }
            tools::Kind::Reminder(id) => {
                self.op_index
                    .insert(op.id, (op.owner, WaitingKind::Reminder, id.clone()));
                self.reminders
                    .entry(op.owner)
                    .or_default()
                    .entry(id.clone())
                    .or_insert_with(|| WaitingItem {
                        kind: WaitingKind::Reminder,
                        id: id.clone(),
                        label: id.clone(),
                        due_ms: None,
                    });
                true
            }
            tools::Kind::Invoke { .. } | tools::Kind::Command(_) => false,
        }
    }

    /// Retire a previously admitted operation; returns the affected session if display state changed.
    pub(super) fn retire_op(&mut self, op: tools::OperationId) -> Option<SessionId> {
        let (session, kind, id) = self.op_index.remove(&op)?;
        match kind {
            WaitingKind::Reminder => self.remove_reminder(session, &id),
            WaitingKind::Job | WaitingKind::Terminal => self.job_finished(session, &id),
            WaitingKind::Schedule | WaitingKind::Child | WaitingKind::Reply => {}
        }
        Some(session)
    }

    /// Replace pending schedule wakes for `session`.
    pub(super) fn set_schedules(&mut self, session: SessionId, mut schedules: Vec<WaitingItem>) {
        schedules.retain(|i| i.kind == WaitingKind::Schedule);
        if schedules.is_empty() {
            self.schedules.remove(&session);
        } else {
            self.schedules.insert(session, schedules);
        }
    }

    /// Track a watch-only observed child's live state.
    pub(super) fn observed_changed(
        &mut self,
        parent: SessionId,
        child: SessionId,
        name: String,
        state: ObservedState,
    ) {
        self.known_parents.insert(child, (parent, name.clone()));
        if matches!(
            state,
            ObservedState::Running | ObservedState::RequiresAction
        ) {
            self.observed_active.insert(child, (parent, name, state));
        } else {
            self.observed_active.remove(&child);
        }
    }

    /// Drop all state for a deleted session.
    pub(super) fn forget_session(&mut self, session: SessionId) {
        self.stopped.remove(&session);
        self.known_parents.remove(&session);
        self.reminders.remove(&session);
        self.jobs.remove(&session);
        self.op_index.retain(|_, (s, _, _)| *s != session);
        self.schedules.remove(&session);
        self.observed_active.remove(&session);
        self.last_emitted.remove(&session);
    }
}

/// What roster and activity replies read from [`Agents`].
pub(super) struct View {
    store: Store,
    /// Open private roots in `Agents::private` order: `(root, store, closing)`.
    private: Vec<(SessionId, Arc<Store>, bool)>,
    /// Private member → its root (51 §4.5).
    private_member: HashMap<SessionId, SessionId>,
    /// `(parent, name)` of every live entry that has a parent.
    parents: HashMap<SessionId, (SessionId, String)>,
    /// Cached `(parent, name)` for children seen in this process (survives idle unload).
    known_parents: HashMap<SessionId, (SessionId, String)>,
    /// Hidden advisor sessions (never counted as active children).
    advisors: HashSet<SessionId>,
    /// Live entries whose actor is alive.
    alive: HashSet<SessionId>,
    /// Unanswered approval per session: `(tool, arrived ms)`.
    approvals: HashMap<SessionId, (String, u64)>,
    /// Pending reply waits in `Agents::waits` order: `(exchange id, session, awaited endpoint, since ms)`.
    waits: Vec<(Uuid, SessionId, String, u64)>,
    running: HashSet<SessionId>,
    last_stop: HashMap<SessionId, (String, DateTime<Utc>)>,
    last_input: HashMap<SessionId, DateTime<Utc>>,
    /// `child_turns[id].started_at`.
    turn_started: HashMap<SessionId, DateTime<Utc>>,
    caps: HashMap<SessionId, Risk>,
    requested_models: HashMap<SessionId, String>,
    stopped_display: HashSet<SessionId>,
    tracked_reminders: HashMap<SessionId, BTreeMap<String, WaitingItem>>,
    tracked_jobs: HashMap<SessionId, BTreeMap<String, WaitingItem>>,
    tracked_schedules: HashMap<SessionId, Vec<WaitingItem>>,
    observed_active: HashMap<SessionId, (SessionId, String, ObservedState)>,
}

impl Agents {
    /// The [`View`] as of now; no I/O.
    pub(super) fn view(&self) -> View {
        View {
            store: self.store.clone(),
            private: self
                .private
                .iter()
                .map(|(root, p)| (*root, p.store.clone(), p.closing))
                .collect(),
            private_member: self.private_member.clone(),
            parents: self
                .sessions
                .iter()
                .filter_map(|(id, l)| Some((*id, l.parent.clone()?)))
                .collect(),
            known_parents: self.display_activity.known_parents.clone(),
            advisors: self.advisors.clone(),
            alive: self
                .sessions
                .iter()
                .filter(|(_, l)| l.actor.is_alive())
                .map(|(id, _)| *id)
                .collect(),
            approvals: self
                .approvals
                .iter()
                .map(|(id, (_, tool, at))| (*id, (tool.clone(), *at)))
                .collect(),
            waits: self
                .waits
                .iter()
                .map(|(msg_id, w)| (*msg_id, w.session, w.to.clone(), w.since_ms))
                .collect(),
            running: self.running.clone(),
            last_stop: self.last_stop.clone(),
            last_input: self.last_input.clone(),
            turn_started: self
                .child_turns
                .iter()
                .map(|(id, ct)| (*id, ct.started_at))
                .collect(),
            caps: self.caps.clone(),
            requested_models: self.requested_models.clone(),
            stopped_display: self.display_activity.stopped.clone(),
            tracked_reminders: self.display_activity.reminders.clone(),
            tracked_jobs: self.display_activity.jobs.clone(),
            tracked_schedules: self.display_activity.schedules.clone(),
            observed_active: self.display_activity.observed_active.clone(),
        }
    }
}

/// One `JobCounts` ask for `ids`; empty when no `Jobs` actor runs.
pub(super) async fn job_counts(ids: &[SessionId]) -> HashMap<SessionId, (u16, u16)> {
    match ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR) {
        Ok(Some(jobs)) => jobs
            .ask(tools::JobCounts(ids.to_vec()))
            .await
            .unwrap_or_default(),
        _ => HashMap::new(),
    }
}

/// One `JobWaitingDetails` ask for `ids`; empty when no `Jobs` actor runs.
pub(super) async fn job_waiting_details(
    ids: &[SessionId],
) -> HashMap<SessionId, SessionWaitingDetails> {
    match ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR) {
        Ok(Some(jobs)) => jobs
            .ask(tools::JobWaitingDetails(ids.to_vec()))
            .await
            .unwrap_or_default(),
        _ => HashMap::new(),
    }
}

/// Derive `(jobs, ptys)` counts from a [`SessionWaitingDetails`] map.
pub(super) fn counts_from_details(
    details: &HashMap<SessionId, SessionWaitingDetails>,
) -> HashMap<SessionId, (u16, u16)> {
    details
        .iter()
        .filter_map(|(&id, d)| {
            let jobs = u16::try_from(d.jobs.len()).unwrap_or(u16::MAX);
            let ptys = u16::try_from(d.ptys.len()).unwrap_or(u16::MAX);
            (jobs + ptys > 0).then_some((id, (jobs, ptys)))
        })
        .collect()
}

/// [`AgentInfo::model`] for `row`: a native child's session model; a harness
/// child's `harness_model`, else `requested` (its spawn's `model`), else `""`
/// (its `model` column is the harness name); a watch-only child's own model,
/// else the stored fallback.
pub(super) fn effective_model(row: &SessionSummary, requested: Option<&String>) -> String {
    match &row.agent {
        Some(_) => row
            .harness_model
            .clone()
            .or_else(|| requested.cloned())
            .unwrap_or_default(),
        None if row.observed.is_some() => row
            .harness_model
            .clone()
            .unwrap_or_else(|| row.model.clone()),
        None => row.model.clone(),
    }
}

/// 141 §5.2: a watch-only child's state from the harness, unless an
/// unanswered permission ask keyed to it makes it `Approval` (`live`).
pub(crate) fn observed_state(o: &ObservedMeta, live: &AgentState) -> AgentState {
    if matches!(live, AgentState::Approval { .. }) {
        return live.clone();
    }
    match o.state {
        ObservedState::Running => AgentState::Running,
        ObservedState::RequiresAction => AgentState::Approval {
            tool: o.description.clone().unwrap_or_default(),
        },
        ObservedState::Failed => AgentState::Error,
        ObservedState::Cancelled => AgentState::Cancelled,
        ObservedState::Pending
        | ObservedState::Idle
        | ObservedState::Completed
        | ObservedState::Unknown => AgentState::Idle,
    }
}

impl View {
    /// The store `id`'s tree lives in (as [`Agents::store_for`]).
    fn store_for(&self, id: SessionId) -> &Store {
        self.private_member
            .get(&id)
            .and_then(|root| self.private.iter().find(|(r, ..)| r == root))
            .map_or(&self.store, |(_, s, _)| s.as_ref())
    }

    fn retention_of(&self, id: SessionId) -> Retention {
        if self.private_member.contains_key(&id) {
            Retention::Private
        } else {
            Retention::Durable
        }
    }

    /// Every stored session row, durable store first then each open private
    /// tree's, in each store's `list_sessions` order.
    pub(super) async fn all_rows(&self) -> Vec<SessionSummary> {
        let mut rows = self.store.list_sessions().await.unwrap_or_else(|e| {
            tracing::error!("list sessions: {e:#}");
            Vec::new()
        });
        for (_, store, _) in self.private.iter().filter(|(.., closing)| !closing) {
            rows.extend(store.list_sessions().await.unwrap_or_default());
        }
        rows
    }

    /// Live state of `id` as the roster shows it (design doc 19 §2.1).
    /// `names` maps sibling ids to their peer names for `Awaiting { from }`.
    /// Resolve the display label for an awaited peer endpoint (`"parent"`, child name, or `to`).
    fn resolve_wait_label(
        &self,
        to: &str,
        parent: Option<SessionId>,
        names: &HashMap<SessionId, &str>,
    ) -> String {
        match PeerAddress::local(to) {
            Some(p) if Some(p) == parent => "parent".to_owned(),
            Some(p) => names
                .get(&p)
                .map(|n| (*n).to_owned())
                .or_else(|| self.parents.get(&p).map(|(_, n)| n.clone()))
                .or_else(|| self.known_parents.get(&p).map(|(_, n)| n.clone()))
                .unwrap_or_else(|| to.to_owned()),
            None => to.to_owned(),
        }
    }

    fn state_of(
        &self,
        id: SessionId,
        parent: Option<SessionId>,
        names: &HashMap<SessionId, &str>,
    ) -> AgentState {
        if let Some((tool, _)) = self.approvals.get(&id) {
            AgentState::Approval { tool: tool.clone() }
        } else if let Some((_, _, to, _)) = self.waits.iter().find(|(_, s, ..)| *s == id) {
            // The awaited peer by its convenience name when it has one.
            let from = self.resolve_wait_label(to, parent, names);
            AgentState::Awaiting { from }
        } else if self.running.contains(&id) {
            AgentState::Running
        } else {
            match self.last_stop.get(&id).map(|(reason, _)| reason.as_str()) {
                Some("error") => AgentState::Error,
                Some("cancelled") => AgentState::Cancelled,
                _ => AgentState::Idle,
            }
        }
    }

    /// [`Self::state_of`] for a store row: a watch-only child's state comes
    /// from the harness (141 §5.2 table) — except an unanswered permission
    /// ask keyed to it, which is `Approval` like anyone's.
    fn state_of_row(
        &self,
        row: &SessionSummary,
        parent: Option<SessionId>,
        names: &HashMap<SessionId, &str>,
    ) -> AgentState {
        let live = self.state_of(row.id, parent, names);
        match &row.observed {
            Some(o) => observed_state(o, &live),
            None => live,
        }
    }

    /// The latest of `id`'s last input, last stop and turn start.
    fn last_active(&self, id: SessionId) -> Option<DateTime<Utc>> {
        [
            self.last_input.get(&id).copied(),
            self.last_stop.get(&id).map(|(_, at)| *at),
            self.turn_started.get(&id).copied(),
        ]
        .into_iter()
        .flatten()
        .max()
    }

    /// Collect the union of `ids` and all known live/tracked sessions so a single
    /// `JobWaitingDetails` ask covers descendants for recursive `waiting_on`.
    fn query_ids_for(&self, ids: &[SessionId]) -> Vec<SessionId> {
        let mut seen: HashSet<SessionId> = HashSet::with_capacity(ids.len() + self.alive.len());
        let mut out = Vec::with_capacity(ids.len() + self.alive.len());
        for &id in ids
            .iter()
            .chain(self.alive.iter())
            .chain(self.known_parents.keys())
        {
            if seen.insert(id) {
                out.push(id);
            }
        }
        out
    }

    /// Pure display-activity projection shared between snapshot reads and live event emission.
    ///
    /// Returns `(activity, waiting_on)` for every requested id in `target_ids`.
    /// Display state only — never alters liveness, wake, or quiet-children delivery rules.
    pub(super) fn compute_display_activity(
        &self,
        target_ids: &[SessionId],
        details: &HashMap<SessionId, SessionWaitingDetails>,
        rows: &HashMap<SessionId, &SessionSummary>,
        names: &HashMap<SessionId, &str>,
    ) -> HashMap<SessionId, (SessionActivityState, Vec<WaitingItem>)> {
        let mut candidates: HashSet<SessionId> = HashSet::new();
        candidates.extend(target_ids.iter().copied());
        candidates.extend(self.alive.iter().copied());
        candidates.extend(self.parents.keys().copied());
        candidates.extend(self.known_parents.keys().copied());
        candidates.extend(rows.keys().copied());
        candidates.extend(self.running.iter().copied());
        candidates.extend(self.approvals.keys().copied());
        candidates.extend(self.waits.iter().map(|(_, s, ..)| *s));
        candidates.extend(self.tracked_reminders.keys().copied());
        candidates.extend(self.tracked_jobs.keys().copied());
        candidates.extend(self.tracked_schedules.keys().copied());
        candidates.extend(self.observed_active.keys().copied());
        candidates.extend(details.keys().copied());

        let parent_and_name = |cur: SessionId| -> Option<(SessionId, String)> {
            if let Some((p, n)) = self.parents.get(&cur) {
                return Some((*p, n.clone()));
            }
            if let Some((p, n)) = self.known_parents.get(&cur) {
                return Some((*p, n.clone()));
            }
            if let Some((p, n, _)) = self.observed_active.get(&cur) {
                return Some((*p, n.clone()));
            }
            rows.get(&cur).and_then(|r| {
                let p = r.parent?;
                let n = r
                    .name
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| cur.to_string());
                Some((p, n))
            })
        };
        let is_advisor = |cur: SessionId| {
            self.advisors.contains(&cur)
                || rows
                    .get(&cur)
                    .is_some_and(|r| matches!(r.kind, SessionKind::Advisor))
        };

        let mut own_running: HashMap<SessionId, bool> = HashMap::with_capacity(candidates.len());
        let mut own_awaiting: HashMap<SessionId, bool> = HashMap::with_capacity(candidates.len());
        let mut items: HashMap<SessionId, Vec<WaitingItem>> =
            HashMap::with_capacity(candidates.len());
        let mut active_set: HashSet<SessionId> = HashSet::new();

        for &s in &candidates {
            if self.stopped_display.contains(&s) {
                own_running.insert(s, false);
                own_awaiting.insert(s, false);
                items.insert(s, Vec::new());
                continue;
            }
            let parent = parent_and_name(s).map(|(p, _)| p);
            let mut state = match rows.get(&s) {
                Some(row) => self.state_of_row(row, parent, names),
                None => self.state_of(s, parent, names),
            };
            if matches!(state, AgentState::Idle)
                && let Some((_, _, obs)) = self.observed_active.get(&s)
            {
                match obs {
                    ObservedState::Running => state = AgentState::Running,
                    ObservedState::RequiresAction => {
                        state = AgentState::Approval {
                            tool: String::new(),
                        };
                    }
                    _ => {}
                }
            }
            let running = matches!(state, AgentState::Running | AgentState::Approval { .. });
            let awaiting = matches!(state, AgentState::Awaiting { .. });
            let mut list: Vec<WaitingItem> = Vec::new();
            let mut seen_keys: HashSet<(WaitingKind, String)> = HashSet::new();

            // 1. Reminders: live Jobs details first, then Agents' tracked reminders.
            if let Some(d) = details.get(&s) {
                for (id, msg, fires_at) in &d.reminders {
                    if seen_keys.insert((WaitingKind::Reminder, id.clone())) {
                        list.push(WaitingItem {
                            kind: WaitingKind::Reminder,
                            id: id.clone(),
                            label: first_line(msg),
                            due_ms: u64::try_from(*fires_at)
                                .ok()
                                .map(|sec| sec.saturating_mul(1000)),
                        });
                    }
                }
            }
            if let Some(tracked) = self.tracked_reminders.get(&s) {
                for item in tracked.values() {
                    if seen_keys.insert((WaitingKind::Reminder, item.id.clone())) {
                        list.push(item.clone());
                    }
                }
            }

            // 2. Schedules.
            if let Some(scheds) = self.tracked_schedules.get(&s) {
                for item in scheds {
                    if seen_keys.insert((WaitingKind::Schedule, item.id.clone())) {
                        list.push(item.clone());
                    }
                }
            }

            // 3. Background shell jobs and 4. Live PTYs / terminals.
            if let Some(d) = details.get(&s) {
                for (id, label) in &d.jobs {
                    if seen_keys.insert((WaitingKind::Job, id.clone())) {
                        list.push(WaitingItem {
                            kind: WaitingKind::Job,
                            id: id.clone(),
                            label: first_line(label),
                            due_ms: None,
                        });
                    }
                }
                for (id, label) in &d.ptys {
                    if seen_keys.insert((WaitingKind::Terminal, id.clone())) {
                        list.push(WaitingItem {
                            kind: WaitingKind::Terminal,
                            id: id.clone(),
                            label: first_line(label),
                            due_ms: None,
                        });
                    }
                }
            }
            if let Some(tracked) = self.tracked_jobs.get(&s) {
                for item in tracked.values() {
                    if seen_keys.insert((item.kind, item.id.clone())) {
                        list.push(item.clone());
                    }
                }
            }

            // 5. Outstanding send_message{await_reply: true}.
            for (msg_id, ws, to, _) in &self.waits {
                if *ws != s {
                    continue;
                }
                let id_str = msg_id.to_string();
                if seen_keys.insert((WaitingKind::Reply, id_str.clone())) {
                    list.push(WaitingItem {
                        kind: WaitingKind::Reply,
                        id: id_str,
                        label: self.resolve_wait_label(to, parent, names),
                        due_ms: None,
                    });
                }
            }

            if running || awaiting || !list.is_empty() {
                active_set.insert(s);
            }
            own_running.insert(s, running);
            own_awaiting.insert(s, awaiting);
            items.insert(s, list);
        }

        let is_archived_child = |cur: SessionId| {
            rows.get(&cur)
                .is_some_and(|r| r.parent.is_some() && r.kind != SessionKind::Stream && r.archived)
        };
        // 6. Recursive child propagation: any active non-advisor session keeps its parent active
        // (and so on up the tree, capped at 64 hops against cycles).
        let mut queue: Vec<(SessionId, u8)> = active_set.iter().copied().map(|s| (s, 0)).collect();
        while let Some((child, hops)) = queue.pop() {
            if hops >= 64 || is_advisor(child) || is_archived_child(child) {
                continue;
            }
            if let Some((parent, _)) = parent_and_name(child)
                && !self.stopped_display.contains(&parent)
                && active_set.insert(parent)
            {
                queue.push((parent, hops + 1));
            }
        }
        let active_snapshot: Vec<SessionId> = active_set.iter().copied().collect();
        for child in active_snapshot {
            if is_advisor(child) || is_archived_child(child) {
                continue;
            }
            if let Some((parent, name)) = parent_and_name(child)
                && !self.stopped_display.contains(&parent)
            {
                items.entry(parent).or_default().push(WaitingItem {
                    kind: WaitingKind::Child,
                    id: child.to_string(),
                    label: name,
                    due_ms: None,
                });
            }
        }

        let mut out = HashMap::with_capacity(target_ids.len());
        for &id in target_ids {
            if self.stopped_display.contains(&id) {
                out.insert(id, (SessionActivityState::Idle, Vec::new()));
                continue;
            }
            let mut list = items.remove(&id).unwrap_or_default();
            list.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.id.cmp(&b.id)));
            list.dedup_by(|a, b| a.kind == b.kind && a.id == b.id);
            let running = own_running.get(&id).copied().unwrap_or(false);
            let awaiting = own_awaiting.get(&id).copied().unwrap_or(false);
            let state = if awaiting {
                SessionActivityState::Waiting
            } else if running {
                SessionActivityState::Running
            } else if !list.is_empty() {
                SessionActivityState::Waiting
            } else {
                SessionActivityState::Idle
            };
            out.insert(id, (state, list));
        }
        out
    }

    /// [`SessionActivity`] for `ids` (62 §0.5): one `JobWaitingDetails` ask for all
    /// of them (plus live/known descendants), the rest from the view; the store is read only
    /// for a cold session's `updated_at`.
    pub(super) async fn activity_for(
        &self,
        ids: &[SessionId],
    ) -> HashMap<SessionId, SessionActivity> {
        let q = self.query_ids_for(ids);
        let details = job_waiting_details(&q).await;
        let counts = counts_from_details(&details);
        self.assemble_activity_with_details(ids, &counts, &details)
            .await
    }

    /// [`Self::activity_for`] given the `JobCounts` reply.
    #[cfg(test)]
    pub(super) async fn assemble_activity(
        &self,
        ids: &[SessionId],
        counts: &HashMap<SessionId, (u16, u16)>,
    ) -> HashMap<SessionId, SessionActivity> {
        self.assemble_activity_with_details(ids, counts, &HashMap::new())
            .await
    }

    /// [`Self::activity_for`] given pre-fetched `JobCounts` and `JobWaitingDetails`.
    pub(super) async fn assemble_activity_with_details(
        &self,
        ids: &[SessionId],
        counts: &HashMap<SessionId, (u16, u16)>,
        details: &HashMap<SessionId, SessionWaitingDetails>,
    ) -> HashMap<SessionId, SessionActivity> {
        let mut stored = HashMap::new();
        for &id in ids {
            if self.last_active(id).is_none()
                && let Ok(Some(s)) = self.store_for(id).session(id).await
            {
                stored.insert(id, s);
            }
        }
        let rows: HashMap<SessionId, &SessionSummary> =
            stored.iter().map(|(&id, s)| (id, s)).collect();
        self.activity_with(ids, counts, details, &rows)
    }

    /// [`Self::activity_for`] over rows already read: a cold row's
    /// `last_active` is its own `updated_at`, with no further read.
    pub(super) fn activity_of_rows<'a>(
        &self,
        rows: impl IntoIterator<Item = &'a SessionSummary>,
        counts: &HashMap<SessionId, (u16, u16)>,
    ) -> HashMap<SessionId, SessionActivity> {
        self.activity_of_rows_with_details(rows, counts, &HashMap::new())
    }

    /// [`Self::activity_of_rows`] with pre-fetched [`SessionWaitingDetails`].
    pub(super) fn activity_of_rows_with_details<'a>(
        &self,
        rows: impl IntoIterator<Item = &'a SessionSummary>,
        counts: &HashMap<SessionId, (u16, u16)>,
        details: &HashMap<SessionId, SessionWaitingDetails>,
    ) -> HashMap<SessionId, SessionActivity> {
        let mut ids = Vec::new();
        let mut by_id = HashMap::new();
        for r in rows {
            ids.push(r.id);
            by_id.insert(r.id, r);
        }
        self.activity_with(&ids, counts, details, &by_id)
    }

    /// The activity rows; `rows` supplies observed state, parent fallback and
    /// cold `updated_at` when available.
    fn activity_with(
        &self,
        ids: &[SessionId],
        counts: &HashMap<SessionId, (u16, u16)>,
        details: &HashMap<SessionId, SessionWaitingDetails>,
        rows: &HashMap<SessionId, &SessionSummary>,
    ) -> HashMap<SessionId, SessionActivity> {
        let names: HashMap<SessionId, &str> = rows
            .iter()
            .filter_map(|(&id, r)| Some((id, r.name.as_deref()?)))
            .collect();
        let is_working = |state: &AgentState, jobs: u16, ptys: u16| {
            matches!(
                state,
                AgentState::Running | AgentState::Approval { .. } | AgentState::Awaiting { .. }
            ) || jobs + ptys > 0
        };
        let parent_of = |cur: SessionId| {
            self.parents
                .get(&cur)
                .map(|(p, _)| *p)
                .or_else(|| rows.get(&cur).and_then(|r| r.parent))
        };
        // Live descendants (and working live descendants) per ancestor: walk
        // each live session's parent chain.
        let mut children: HashMap<SessionId, u16> = HashMap::new();
        let mut working_children: HashMap<SessionId, u16> = HashMap::new();
        for &id in &self.alive {
            let parent = parent_of(id);
            let state = match rows.get(&id) {
                Some(row) => self.state_of_row(row, parent, &names),
                None => self.state_of(id, parent, &names),
            };
            let (jobs, ptys) = counts.get(&id).copied().unwrap_or_default();
            let working = is_working(&state, jobs, ptys);
            let mut cur = id;
            let mut hops = 0;
            while let Some((p, _)) = self.parents.get(&cur) {
                *children.entry(*p).or_default() += 1;
                if working {
                    *working_children.entry(*p).or_default() += 1;
                }
                cur = *p;
                hops += 1;
                if hops >= 64 {
                    break;
                }
            }
            // If a working live child's intermediate parent is cold, keep walking
            // via `rows` so its root still sees `working_children`.
            if working && hops < 64 {
                while let Some(p) = rows.get(&cur).and_then(|r| r.parent) {
                    if self.parents.contains_key(&cur) {
                        break;
                    }
                    *working_children.entry(p).or_default() += 1;
                    cur = p;
                    hops += 1;
                    if hops >= 64 {
                        break;
                    }
                }
            }
        }
        // Observed children have no live actor of their own; count any running
        // or approval-blocked observed descendant toward its ancestors too.
        for (&id, row) in rows {
            if self.alive.contains(&id) || row.observed.is_none() {
                continue;
            }
            let state = self.state_of_row(row, row.parent, &names);
            if is_working(&state, 0, 0) {
                let mut cur = id;
                let mut hops = 0;
                while let Some(p) = parent_of(cur) {
                    *working_children.entry(p).or_default() += 1;
                    cur = p;
                    hops += 1;
                    if hops >= 64 {
                        break;
                    }
                }
            }
        }
        let mut display = self.compute_display_activity(ids, details, rows, &names);
        let mut out = HashMap::with_capacity(ids.len());
        for &id in ids {
            let parent = parent_of(id);
            let last_active = self
                .last_active(id)
                .or_else(|| rows.get(&id).map(|r| r.updated_at));
            let (jobs, ptys) = counts.get(&id).copied().unwrap_or_default();
            let state = match rows.get(&id) {
                Some(row) => self.state_of_row(row, parent, &names),
                None => self.state_of(id, parent, &names),
            };
            // 130 E2: how long the user (or a peer) has been waited on.
            let waiting_since_ms = match &state {
                AgentState::Approval { .. } => self.approvals.get(&id).map(|(_, at)| *at),
                AgentState::Awaiting { .. } => self
                    .waits
                    .iter()
                    .find(|(_, s, ..)| *s == id)
                    .map(|(.., since)| *since),
                _ => None,
            };
            let (activity, waiting_on) = display
                .remove(&id)
                .unwrap_or((SessionActivityState::Idle, Vec::new()));
            out.insert(
                id,
                SessionActivity {
                    state,
                    last_active,
                    turn_started_at: self.turn_started.get(&id).copied(),
                    jobs,
                    ptys,
                    children: children.get(&id).copied().unwrap_or_default(),
                    working_children: working_children.get(&id).copied().unwrap_or_default(),
                    asks: None,
                    live: self.alive.contains(&id),
                    waiting_since_ms,
                    activity,
                    waiting_on,
                },
            );
        }
        out
    }

    /// One roster row from its store row plus live state.
    async fn info_row(
        &self,
        store: &Store,
        row: &SessionSummary,
        depth: u8,
        parent: SessionId,
        state: AgentState,
        activity: SessionActivity,
    ) -> AgentInfo {
        let id = row.id;
        let last = store.last_turn_text(id).await.unwrap_or_else(|e| {
            tracing::error!(session = %id, "last_turn_text: {e:#}");
            String::new()
        });
        AgentInfo {
            id,
            name: row.name.clone().unwrap_or_default(),
            parent,
            depth,
            agent: row.agent.clone(),
            model: effective_model(row, self.requested_models.get(&id)),
            state,
            started_at: self.turn_started.get(&id).copied(),
            finished_at: self.last_stop.get(&id).map(|(_, at)| *at),
            last: first_line(&last),
            project: row.project.clone(),
            retention: self.retention_of(id),
            activity,
            cap: self.caps.get(&id).copied(),
            kind: row.kind,
            observed: row.observed.clone(),
            stream_fork_seq: row.stream_fork_seq,
        }
    }

    /// [`AgentInfo`] for every non-archived descendant of `session`, store rows
    /// in pre-order plus live state (design doc 19 §2.1). Archived subagent
    /// children (and their subtrees) are excluded when `session` itself is active.
    pub(super) async fn agents(&self, session: SessionId) -> Vec<AgentInfo> {
        let store = self.store_for(session);
        let parent_archived = store
            .session(session)
            .await
            .ok()
            .flatten()
            .is_some_and(|r| r.archived);
        let raw_rows = match store.descendants(session).await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::error!(session = %session, "descendants: {e:#}");
                return Vec::new();
            }
        };
        let mut hidden_subtrees: HashSet<SessionId> = HashSet::new();
        let rows: Vec<(u8, SessionSummary)> = if parent_archived {
            raw_rows
        } else {
            raw_rows
                .into_iter()
                .filter(|(_, row)| {
                    if row
                        .parent
                        .is_some_and(|p| hidden_subtrees.contains(&p))
                    {
                        hidden_subtrees.insert(row.id);
                        return false;
                    }
                    if row.kind != SessionKind::Stream && row.archived {
                        hidden_subtrees.insert(row.id);
                        return false;
                    }
                    true
                })
                .collect()
        };
        let names: HashMap<SessionId, &str> = rows
            .iter()
            .filter_map(|(_, s)| Some((s.id, s.name.as_deref()?)))
            .collect();
        let ids: Vec<SessionId> = rows.iter().map(|(_, r)| r.id).collect();
        let q = self.query_ids_for(&ids);
        let details = job_waiting_details(&q).await;
        let counts = counts_from_details(&details);
        let mut activity =
            self.activity_of_rows_with_details(rows.iter().map(|(_, r)| r), &counts, &details);
        let mut out = Vec::with_capacity(rows.len());
        for (depth, row) in &rows {
            let parent = row.parent.unwrap_or(session);
            // Names of cold siblings are known here; keep the two states equal.
            let state = self.state_of_row(row, Some(parent), &names);
            let mut activity = activity.remove(&row.id).unwrap_or_default();
            activity.state = state.clone();
            out.push(
                self.info_row(store, row, *depth, parent, state, activity)
                    .await,
            );
        }
        out
    }

    /// `ListActivity`'s rows (62 §3.2): every root, plus every non-archived child
    /// session with a live actor, a running job, or display-active pending wakes;
    /// `depth` from its own root.
    pub(super) async fn activity_rows(&self) -> Vec<AgentInfo> {
        let rows = self.all_rows().await;
        let ids: Vec<SessionId> = rows.iter().map(|r| r.id).collect();
        let q = self.query_ids_for(&ids);
        let details = job_waiting_details(&q).await;
        let counts = counts_from_details(&details);
        let mut activity = self.activity_of_rows_with_details(&rows, &counts, &details);
        // Pre-order like `agents()`: roots in roster order, then each one's
        // children oldest first. A cold child is skipped but its live
        // descendants are still walked (their depth counts it).
        let mut kids: HashMap<SessionId, Vec<&SessionSummary>> = HashMap::new();
        for r in &rows {
            if let Some(p) = r.parent {
                kids.entry(p).or_default().push(r);
            }
        }
        for v in kids.values_mut() {
            v.sort_by_key(|r| r.created_at);
        }
        let mut stack: Vec<(&SessionSummary, u8)> = rows
            .iter()
            .filter(|r| r.parent.is_none())
            .rev()
            .map(|r| (r, 0))
            .collect();
        let mut out = Vec::new();
        while let Some((row, depth)) = stack.pop() {
            if depth > 0 && row.kind != SessionKind::Stream && row.archived {
                continue;
            }
            if let Some(children) = kids.get(&row.id) {
                stack.extend(children.iter().rev().map(|c| (*c, depth.saturating_add(1))));
            }
            let Some(a) = activity.remove(&row.id) else {
                continue;
            };
            if depth > 0 && !a.live && a.jobs + a.ptys == 0 && !a.activity.is_active() {
                continue;
            }
            let parent = row.parent.unwrap_or(row.id);
            let state = if row.observed.is_some() {
                self.state_of_row(row, row.parent, &HashMap::new())
            } else {
                a.state.clone()
            };
            out.push(
                self.info_row(self.store_for(row.id), row, depth, parent, state, a)
                    .await,
            );
        }
        out
    }
}
