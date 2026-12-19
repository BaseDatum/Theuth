//! Sidebar session list, live counts, attention cache, and `subscribe_events` reducer.
//!
//! Ports `store/sessions.ts` and the sidebar activity / pending / unread slices of `store/reduce.ts`.
//! Owned by the `sidebar-store` lane.

use std::collections::{BTreeMap, BTreeSet};

use rune::Tx;

use crate::app::{Route, State};
use crate::sidebar::linger::{self, LINGER_MS};
use crate::sidebar::session_tree::{self, Row};
use crate::wire::Event;
use crate::wire::methods::{AttentionList, ListLiveCounts, ListSessions};
use crate::wire::types::{
    AgentEvent, AttentionItem, ReminderEvent, SessionActivityState, SessionSummary, StreamControl,
    ToolsJobEvent,
};

/// Cadence for periodic relative-time (`ago` chip) refreshes in `poll`.
const RELATIVE_TIME_TICK_MS: u64 = 30_000;

/// Live per-session streaming/thinking activity displayed as the leading sidebar glyph.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LiveActivity {
    #[default]
    Idle,
    Thinking,
    Reasoning,
    Streaming,
    Tool,
    Harvesting,
    Waiting,
}

/// Live pending counts attached to a session (jobs, PTYs, reminders, approvals, asks).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingCounts {
    pub jobs: usize,
    pub ptys: usize,
    pub reminders: usize,
    pub approvals: usize,
    pub asks: usize,
}

/// State owned by the `sidebar-store` lane (`State::sidebar.store`).
#[derive(Default)]
pub struct StoreState {
    pub sessions: Vec<SessionSummary>,
    pub loading: bool,
    pub error: Option<String>,
    pub activities: BTreeMap<String, LiveActivity>,
    pub pending: BTreeMap<String, PendingCounts>,
    pub unread: BTreeSet<String>,
    /// Root session id -> Unix epoch ms when its lingering highlight in `Active` expires.
    pub lingering: BTreeMap<String, u64>,
    pub attention: Vec<AttentionItem>,
    /// Flattened virtualized row model rendered by `session_list.rs` (`El::virtual_rows`).
    pub rows: Vec<Row>,
    /// Monotonic version counter passed to `El::virtual_rows_version`.
    pub rows_version: u64,
    /// Running chats outside the active Space lens ("N running elsewhere").
    pub running_elsewhere: usize,
    pub now_ms: u64,

    // Private bookkeeping (request fencing, periodic ticks, configurable linger, and idempotent pending-id sets).
    has_loaded: bool,
    last_tick_ms: u64,
    linger_hours_override: Option<f64>,
    sessions_req_seq: u64,
    live_counts_req_seq: u64,
    attention_req_seq: u64,
    harvesting: BTreeSet<String>,
    job_ids: BTreeMap<String, BTreeSet<String>>,
    pty_ids: BTreeMap<String, BTreeSet<String>>,
    reminder_ids: BTreeMap<String, BTreeSet<String>>,
    approval_ids: BTreeMap<String, BTreeSet<String>>,
    approval_to_session: BTreeMap<String, String>,
    ask_ids: BTreeMap<String, BTreeSet<String>>,
    ask_to_session: BTreeMap<String, String>,
}

impl StoreState {
    /// Configured linger duration in hours (`0.0` = disabled; defaults to `4.0` matching React).
    pub fn linger_hours(&self) -> f64 {
        self.linger_hours_override
            .unwrap_or(linger::LINGER_DEFAULT_HOURS)
    }

    /// Update the configured linger duration in hours.
    pub fn set_linger_hours(&mut self, hours: f64) {
        self.linger_hours_override = Some(linger::clamp_linger_hours(hours));
    }

    /// Effective linger window in milliseconds (`0` when disabled).
    pub fn linger_window_ms(&self) -> u64 {
        linger::linger_window_ms(self.linger_hours())
    }
}

/// Kick off initial `list_sessions`, `list_live_counts`, and `attention_list` RPC fetches.
pub fn start(s: &mut State) {
    if !s.sidebar.store.has_loaded && s.sidebar.store.sessions.is_empty() {
        s.sidebar.store.loading = true;
    }
    refresh_sessions(s);
    refresh_live_counts(s);
    refresh_attention(s);
}

/// Fetch `list_sessions` and rebuild the flattened sidebar row list.
pub fn refresh_sessions(s: &mut State) {
    let seq = s.sidebar.store.sessions_req_seq.wrapping_add(1);
    s.sidebar.store.sessions_req_seq = seq;
    if !s.sidebar.store.has_loaded && s.sidebar.store.sessions.is_empty() {
        s.sidebar.store.loading = true;
    }
    s.sidebar.store.error = None;

    s.rpc.call::<ListSessions>((), move |s, res, _tx| {
        if s.sidebar.store.sessions_req_seq != seq {
            return;
        }
        match res {
            Ok(list) => {
                let present: BTreeSet<&str> = list.iter().map(|x| x.id.as_str()).collect();
                s.sidebar
                    .store
                    .activities
                    .retain(|id, _| present.contains(id.as_str()));
                s.sidebar
                    .store
                    .unread
                    .retain(|id| present.contains(id.as_str()));
                s.sidebar
                    .store
                    .lingering
                    .retain(|id, _| present.contains(id.as_str()));
                s.sidebar
                    .store
                    .harvesting
                    .retain(|id| present.contains(id.as_str()));
                s.sidebar
                    .list
                    .selected_ids
                    .retain(|id| present.contains(id.as_str()));
                if let Some(anchor) = s.sidebar.list.anchor_id.as_deref() {
                    if !present.contains(anchor) {
                        s.sidebar.list.anchor_id = None;
                    }
                }
                drop(present);

                s.sidebar.store.sessions = list;
                s.sidebar.store.has_loaded = true;
                s.sidebar.store.loading = false;
                s.sidebar.store.error = None;
                rebuild_rows(s);
            }
            Err(err) => {
                s.sidebar.store.loading = false;
                s.sidebar.store.error = Some(err.to_string());
            }
        }
    });
}

/// Fetch `list_live_counts` (jobs, PTYs, reminders per session).
pub fn refresh_live_counts(s: &mut State) {
    let seq = s.sidebar.store.live_counts_req_seq.wrapping_add(1);
    s.sidebar.store.live_counts_req_seq = seq;

    s.rpc.call::<ListLiveCounts>((), move |s, res, _tx| {
        if s.sidebar.store.live_counts_req_seq != seq {
            return;
        }
        if let Ok(rows) = res {
            s.sidebar.store.job_ids.clear();
            s.sidebar.store.pty_ids.clear();
            s.sidebar.store.reminder_ids.clear();

            for row in rows {
                if !row.jobs.is_empty() {
                    s.sidebar
                        .store
                        .job_ids
                        .insert(row.session.clone(), row.jobs.into_iter().collect());
                }
                if !row.ptys.is_empty() {
                    s.sidebar
                        .store
                        .pty_ids
                        .insert(row.session.clone(), row.ptys.into_iter().collect());
                }
                if !row.reminders.is_empty() {
                    s.sidebar
                        .store
                        .reminder_ids
                        .insert(row.session, row.reminders.into_iter().collect());
                }
            }

            recompute_all_pending(&mut s.sidebar.store);
            rebuild_rows(s);
        }
    });
}

/// Fetch `attention_list` for `AttentionBadge` and pending approval/ask indicators.
pub fn refresh_attention(s: &mut State) {
    let seq = s.sidebar.store.attention_req_seq.wrapping_add(1);
    s.sidebar.store.attention_req_seq = seq;

    s.rpc.call::<AttentionList>((), move |s, res, _tx| {
        if s.sidebar.store.attention_req_seq != seq {
            return;
        }
        if let Ok(items) = res {
            s.sidebar.store.attention = items;
        }
    });
}

/// Reduce incoming `subscribe_events` notifications into `StoreState`.
pub fn on_event(s: &mut State, ev: &Event, _tx: &mut Tx) {
    match ev {
        Event::AgentEvents(ae) => handle_agent_event(s, ae),
        Event::ToolsJobs(je) => handle_job_event(s, je),
        Event::ToolsReminders(re) => handle_reminder_event(s, re),
        Event::ToolsApprovalRequested(req) => {
            s.sidebar
                .store
                .approval_ids
                .entry(req.session.clone())
                .or_default()
                .insert(req.id.clone());
            s.sidebar
                .store
                .approval_to_session
                .insert(req.id.clone(), req.session.clone());
            recompute_session_pending(&mut s.sidebar.store, &req.session);
            rebuild_rows(s);
            refresh_attention(s);
        }
        Event::ToolsApprovalResolved(res) => {
            if let Some(session) = s.sidebar.store.approval_to_session.remove(&res.id) {
                remove_id_from_map(&mut s.sidebar.store.approval_ids, &session, &res.id);
                recompute_session_pending(&mut s.sidebar.store, &session);
                rebuild_rows(s);
            }
            refresh_attention(s);
        }
        Event::ToolsAskRequested(req) => {
            s.sidebar
                .store
                .ask_ids
                .entry(req.session.clone())
                .or_default()
                .insert(req.id.clone());
            s.sidebar
                .store
                .ask_to_session
                .insert(req.id.clone(), req.session.clone());
            recompute_session_pending(&mut s.sidebar.store, &req.session);
            rebuild_rows(s);
            refresh_attention(s);
        }
        Event::ToolsAskResolved(res) => {
            if let Some(session) = s.sidebar.store.ask_to_session.remove(&res.id) {
                remove_id_from_map(&mut s.sidebar.store.ask_ids, &session, &res.id);
                recompute_session_pending(&mut s.sidebar.store, &session);
                rebuild_rows(s);
            }
            refresh_attention(s);
        }
        Event::RosterAttention(_) => {
            refresh_attention(s);
        }
        Event::AgentProjects(_) | Event::AgentWorkspaces(_) => {
            rebuild_rows(s);
        }
        Event::RpcStream(ctrl) => match ctrl {
            StreamControl::PendingPrompts(pp) => {
                s.sidebar.store.approval_ids.clear();
                s.sidebar.store.approval_to_session.clear();
                for req in &pp.approvals {
                    s.sidebar
                        .store
                        .approval_ids
                        .entry(req.session.clone())
                        .or_default()
                        .insert(req.id.clone());
                    s.sidebar
                        .store
                        .approval_to_session
                        .insert(req.id.clone(), req.session.clone());
                }
                s.sidebar.store.ask_ids.clear();
                s.sidebar.store.ask_to_session.clear();
                for req in &pp.asks {
                    s.sidebar
                        .store
                        .ask_ids
                        .entry(req.session.clone())
                        .or_default()
                        .insert(req.id.clone());
                    s.sidebar
                        .store
                        .ask_to_session
                        .insert(req.id.clone(), req.session.clone());
                }
                recompute_all_pending(&mut s.sidebar.store);
                rebuild_rows(s);
                refresh_attention(s);
            }
            StreamControl::Lagged(_) => {
                refresh_sessions(s);
                refresh_live_counts(s);
                refresh_attention(s);
            }
        },
        _ => {}
    }
}

/// Prune expired lingering rows and tick relative-time labels; returns `true` when `rows` changed.
pub fn poll(s: &mut State, now_ms: u64) -> bool {
    if rune::is_headless() && s.sidebar.store.now_ms > 0 {
        return false;
    }
    s.sidebar.store.now_ms = now_ms;
    let pruned = linger::prune_lingering(&mut s.sidebar.store.lingering, now_ms);
    let ticked = if s.sidebar.store.last_tick_ms == 0 {
        s.sidebar.store.last_tick_ms = now_ms;
        false
    } else if now_ms.saturating_sub(s.sidebar.store.last_tick_ms) >= RELATIVE_TIME_TICK_MS {
        s.sidebar.store.last_tick_ms = now_ms;
        true
    } else {
        false
    };
    if pruned || ticked {
        rebuild_rows(s);
        true
    } else {
        false
    }
}

/// Recompute `s.sidebar.store.rows`, `running_elsewhere`, and bump `rows_version`.
pub fn rebuild_rows(s: &mut State) {
    let active_lens = crate::sidebar::workspaces::active_lens(s);
    let now_ms = current_now_ms(s);
    let active_ids = session_tree::active_roots(
        &s.sidebar.store.sessions,
        &s.sidebar.store.activities,
        &s.sidebar.store.pending,
    );
    let effective_lingering = effective_lingering_map(
        &s.sidebar.store.sessions,
        &active_ids,
        &s.sidebar.store.lingering,
        now_ms,
        s.sidebar.store.linger_window_ms(),
    );
    let (rows, running_elsewhere) = session_tree::build_rows(
        &s.sidebar.store.sessions,
        &s.pickers.projects,
        &active_lens,
        &s.sidebar.list.collapsed_projects,
        s.sidebar.list.archived_open,
        &s.sidebar.tree.expanded_roots,
        &active_ids,
        &effective_lingering,
        now_ms,
    );
    s.sidebar.store.rows = rows;
    s.sidebar.store.running_elsewhere = running_elsewhere;
    s.sidebar.store.rows_version = s.sidebar.store.rows_version.wrapping_add(1);
}

/// Merge client-watched `lingering` expiries with persisted `SessionSummary.finished_at`
/// timestamps (across each root and its subagent descendants) within `window_ms`
/// (`lingeringRoots` in `SessionList.tsx`).
fn effective_lingering_map(
    sessions: &[SessionSummary],
    active_ids: &BTreeSet<String>,
    watched: &BTreeMap<String, u64>,
    now_ms: u64,
    window_ms: u64,
) -> BTreeMap<String, u64> {
    if window_ms == 0 {
        return BTreeMap::new();
    }
    let mut out = watched.clone();
    out.retain(|id, expires| !active_ids.contains(id) && *expires > now_ms);

    // Map each session's `finished_at` up to its root chat, keeping the latest expiry.
    for sess in sessions {
        let Some(iso) = sess.finished_at.as_deref() else {
            continue;
        };
        let Some(fin_ms) = session_tree::parse_iso_ms(iso) else {
            continue;
        };
        if fin_ms <= 0 {
            continue;
        }
        let fin_u64 = fin_ms as u64;
        if now_ms < fin_u64 || now_ms.saturating_sub(fin_u64) >= window_ms {
            continue;
        }
        let root = session_tree::root_of(&sess.id, sessions);
        if active_ids.contains(root) {
            continue;
        }
        let expires = fin_u64.saturating_add(window_ms);
        out.entry(root.to_owned())
            .and_modify(|cur| {
                if expires > *cur {
                    *cur = expires;
                }
            })
            .or_insert(expires);
    }
    out
}

fn handle_agent_event(s: &mut State, ev: &AgentEvent) {
    match ev {
        AgentEvent::TurnStarted { session, .. } | AgentEvent::TurnResumed { session, .. } => {
            let root = session_tree::root_of(session, &s.sidebar.store.sessions).to_owned();
            s.sidebar
                .store
                .activities
                .insert(session.clone(), LiveActivity::Thinking);
            s.sidebar.store.lingering.remove(session);
            s.sidebar.store.lingering.remove(&root);
            set_running(&mut s.sidebar.store.sessions, session, true);
            rebuild_rows(s);
        }
        AgentEvent::ReasoningDelta { session, .. } => {
            if transition_live_activity(s, session, LiveActivity::Reasoning) {
                rebuild_rows(s);
            }
        }
        AgentEvent::TextDelta { session, .. } => {
            if transition_live_activity(s, session, LiveActivity::Streaming) {
                rebuild_rows(s);
            }
        }
        AgentEvent::ToolCallPending { session, .. }
        | AgentEvent::ToolCallStarted { session, .. } => {
            if transition_live_activity(s, session, LiveActivity::Tool) {
                rebuild_rows(s);
            }
        }
        AgentEvent::ToolCallFinished { session, .. } => {
            if s.sidebar.store.activities.get(session) == Some(&LiveActivity::Tool) {
                s.sidebar
                    .store
                    .activities
                    .insert(session.clone(), LiveActivity::Thinking);
                rebuild_rows(s);
            }
        }
        AgentEvent::Compacting { session, .. } => {
            let prev = s.sidebar.store.activities.get(session).copied();
            if matches!(prev, None | Some(LiveActivity::Idle)) {
                s.sidebar
                    .store
                    .activities
                    .insert(session.clone(), LiveActivity::Thinking);
                rebuild_rows(s);
            }
        }
        AgentEvent::Harvesting { session } => {
            s.sidebar.store.harvesting.insert(session.clone());
            let prev = s.sidebar.store.activities.get(session).copied();
            if matches!(prev, None | Some(LiveActivity::Idle)) {
                s.sidebar
                    .store
                    .activities
                    .insert(session.clone(), LiveActivity::Harvesting);
                rebuild_rows(s);
            }
        }
        AgentEvent::Harvested { session, .. } => {
            s.sidebar.store.harvesting.remove(session);
            if s.sidebar.store.activities.get(session) == Some(&LiveActivity::Harvesting) {
                s.sidebar
                    .store
                    .activities
                    .insert(session.clone(), LiveActivity::Idle);
                rebuild_rows(s);
            }
        }
        AgentEvent::TurnFinished { session, .. }
        | AgentEvent::TurnSuspended { session, .. }
        | AgentEvent::Error { session, .. } => {
            set_running(&mut s.sidebar.store.sessions, session, false);
            let next_act = if s.sidebar.store.harvesting.contains(session) {
                LiveActivity::Harvesting
            } else {
                LiveActivity::Idle
            };
            s.sidebar
                .store
                .activities
                .insert(session.clone(), next_act);

            let root = session_tree::root_of(session, &s.sidebar.store.sessions).to_owned();
            let now = current_now_ms(s);
            let window = s.sidebar.store.linger_window_ms();
            if window > 0 {
                s.sidebar
                    .store
                    .lingering
                    .insert(root, now.saturating_add(window));
            }

            let is_open = matches!(&s.route, Route::Session(cur) if cur == session);
            if !is_open {
                s.sidebar.store.unread.insert(session.clone());
            }
            rebuild_rows(s);
        }
        AgentEvent::TitleChanged {
            session,
            title,
            tags,
        } => {
            if let Some(sess) = s
                .sidebar
                .store
                .sessions
                .iter_mut()
                .find(|x| x.id == *session)
            {
                sess.title = title.clone();
                sess.tags = tags.clone();
                rebuild_rows(s);
            }
        }
        AgentEvent::SessionMetadataChanged { session, project } => {
            let affected: BTreeSet<String> = s
                .sidebar
                .store
                .sessions
                .iter()
                .filter(|x| {
                    x.id == *session
                        || session_tree::root_of(&x.id, &s.sidebar.store.sessions)
                            == session.as_str()
                })
                .map(|x| x.id.clone())
                .collect();
            if !affected.is_empty() {
                for sess in &mut s.sidebar.store.sessions {
                    if affected.contains(&sess.id) {
                        sess.project = project.clone();
                    }
                }
                rebuild_rows(s);
            }
        }
        AgentEvent::SessionOwnerChanged {
            session,
            owner,
            here,
            epoch,
            ..
        } => {
            if let Some(sess) = s
                .sidebar
                .store
                .sessions
                .iter_mut()
                .find(|x| x.id == *session)
            {
                sess.owner = owner.clone();
                sess.here = *here;
                sess.epoch = *epoch;
                rebuild_rows(s);
            }
        }
        AgentEvent::SessionActivityChanged {
            session, activity, ..
        } => {
            let root = session_tree::root_of(session, &s.sidebar.store.sessions).to_owned();
            match activity {
                SessionActivityState::Running => {
                    set_running(&mut s.sidebar.store.sessions, session, true);
                    let cur = s.sidebar.store.activities.get(session).copied();
                    if matches!(cur, None | Some(LiveActivity::Idle | LiveActivity::Waiting)) {
                        s.sidebar
                            .store
                            .activities
                            .insert(session.clone(), LiveActivity::Thinking);
                    }
                    s.sidebar.store.lingering.remove(session);
                    s.sidebar.store.lingering.remove(&root);
                }
                SessionActivityState::Waiting => {
                    set_running(&mut s.sidebar.store.sessions, session, false);
                    s.sidebar
                        .store
                        .activities
                        .insert(session.clone(), LiveActivity::Waiting);
                    s.sidebar.store.lingering.remove(session);
                    s.sidebar.store.lingering.remove(&root);
                }
                SessionActivityState::Idle => {
                    set_running(&mut s.sidebar.store.sessions, session, false);
                    let next_act = if s.sidebar.store.harvesting.contains(session) {
                        LiveActivity::Harvesting
                    } else {
                        LiveActivity::Idle
                    };
                    s.sidebar
                        .store
                        .activities
                        .insert(session.clone(), next_act);
                }
            }
            rebuild_rows(s);
        }
        AgentEvent::SessionDeleted { session } => {
            s.sidebar.store.sessions.retain(|x| x.id != *session);
            s.sidebar.list.selected_ids.remove(session);
            if s.sidebar.list.anchor_id.as_deref() == Some(session.as_str()) {
                s.sidebar.list.anchor_id = None;
            }
            s.sidebar.store.lingering.remove(session);
            s.sidebar.store.unread.remove(session);
            s.sidebar.store.activities.remove(session);
            s.sidebar.store.harvesting.remove(session);
            s.sidebar.store.pending.remove(session);
            s.sidebar.store.job_ids.remove(session);
            s.sidebar.store.pty_ids.remove(session);
            s.sidebar.store.reminder_ids.remove(session);
            if let Some(ids) = s.sidebar.store.approval_ids.remove(session) {
                for id in ids {
                    s.sidebar.store.approval_to_session.remove(&id);
                }
            }
            if let Some(ids) = s.sidebar.store.ask_ids.remove(session) {
                for id in ids {
                    s.sidebar.store.ask_to_session.remove(&id);
                }
            }
            s.sidebar.tree.expanded_roots.remove(session);
            rebuild_rows(s);
        }
        AgentEvent::ObservedChildChanged {
            child,
            model,
            name,
            observed,
            ..
        } => {
            if let Some(sess) = s
                .sidebar
                .store
                .sessions
                .iter_mut()
                .find(|x| x.id == *child)
            {
                sess.observed = Some(observed.clone());
                if let Some(m) = model {
                    sess.model = m.clone();
                }
                if !name.is_empty() {
                    sess.name = Some(name.clone());
                }
                rebuild_rows(s);
            }
            refresh_sessions(s);
        }
        AgentEvent::SubagentSpawned { .. } | AgentEvent::StreamForked { .. } => {
            refresh_sessions(s);
        }
        _ => {}
    }
}

fn handle_job_event(s: &mut State, ev: &ToolsJobEvent) {
    match ev {
        ToolsJobEvent::JobStarted {
            id, pty, session, ..
        } => {
            let map = if *pty {
                &mut s.sidebar.store.pty_ids
            } else {
                &mut s.sidebar.store.job_ids
            };
            if map.entry(session.clone()).or_default().insert(id.clone()) {
                recompute_session_pending(&mut s.sidebar.store, session);
                rebuild_rows(s);
            }
        }
        ToolsJobEvent::JobScreen { id, session, .. }
        | ToolsJobEvent::JobIdle { id, session, .. } => {
            if s.sidebar
                .store
                .pty_ids
                .entry(session.clone())
                .or_default()
                .insert(id.clone())
            {
                recompute_session_pending(&mut s.sidebar.store, session);
                rebuild_rows(s);
            }
        }
        ToolsJobEvent::JobFinished { id, session, .. } => {
            let removed_pty = remove_id_from_map(&mut s.sidebar.store.pty_ids, session, id);
            let removed_job = remove_id_from_map(&mut s.sidebar.store.job_ids, session, id);
            if removed_pty || removed_job {
                recompute_session_pending(&mut s.sidebar.store, session);
                rebuild_rows(s);
            }
        }
        ToolsJobEvent::JobOutput { .. } => {}
    }
}

fn handle_reminder_event(s: &mut State, ev: &ReminderEvent) {
    match ev {
        ReminderEvent::ReminderSet { id, session, .. } => {
            if s.sidebar
                .store
                .reminder_ids
                .entry(session.clone())
                .or_default()
                .insert(id.clone())
            {
                recompute_session_pending(&mut s.sidebar.store, session);
                rebuild_rows(s);
            }
        }
        ReminderEvent::ReminderCancelled { id, session }
        | ReminderEvent::ReminderFired { id, session } => {
            if remove_id_from_map(&mut s.sidebar.store.reminder_ids, session, id) {
                recompute_session_pending(&mut s.sidebar.store, session);
                rebuild_rows(s);
            }
        }
    }
}

fn transition_live_activity(s: &mut State, session: &str, next: LiveActivity) -> bool {
    let prev_act = s.sidebar.store.activities.get(session).copied();
    let was_running = s
        .sidebar
        .store
        .sessions
        .iter()
        .find(|x| x.id.as_str() == session)
        .is_some_and(|x| x.running);
    let root = if s.sidebar.store.lingering.is_empty() {
        None
    } else {
        Some(session_tree::root_of(session, &s.sidebar.store.sessions).to_owned())
    };
    let was_lingering = s.sidebar.store.lingering.contains_key(session)
        || root
            .as_deref()
            .is_some_and(|r| s.sidebar.store.lingering.contains_key(r));

    if prev_act == Some(next) && was_running && !was_lingering {
        return false;
    }

    s.sidebar
        .store
        .activities
        .insert(session.to_owned(), next);
    s.sidebar.store.lingering.remove(session);
    if let Some(r) = root {
        s.sidebar.store.lingering.remove(&r);
    }
    set_running(&mut s.sidebar.store.sessions, session, true);
    true
}

fn set_running(sessions: &mut [SessionSummary], session: &str, running: bool) {
    if let Some(sess) = sessions.iter_mut().find(|x| x.id.as_str() == session) {
        sess.running = running;
    }
}

fn remove_id_from_map(
    map: &mut BTreeMap<String, BTreeSet<String>>,
    session: &str,
    id: &str,
) -> bool {
    let Some(set) = map.get_mut(session) else {
        return false;
    };
    let removed = set.remove(id);
    if set.is_empty() {
        map.remove(session);
    }
    removed
}

fn recompute_session_pending(store: &mut StoreState, session: &str) {
    let counts = PendingCounts {
        jobs: store.job_ids.get(session).map_or(0, BTreeSet::len),
        ptys: store.pty_ids.get(session).map_or(0, BTreeSet::len),
        reminders: store.reminder_ids.get(session).map_or(0, BTreeSet::len),
        approvals: store.approval_ids.get(session).map_or(0, BTreeSet::len),
        asks: store.ask_ids.get(session).map_or(0, BTreeSet::len),
    };
    if counts.jobs == 0
        && counts.ptys == 0
        && counts.reminders == 0
        && counts.approvals == 0
        && counts.asks == 0
    {
        store.pending.remove(session);
    } else {
        store.pending.insert(session.to_owned(), counts);
    }
}

fn recompute_all_pending(store: &mut StoreState) {
    let mut sessions: BTreeSet<String> = BTreeSet::new();
    sessions.extend(store.job_ids.keys().cloned());
    sessions.extend(store.pty_ids.keys().cloned());
    sessions.extend(store.reminder_ids.keys().cloned());
    sessions.extend(store.approval_ids.keys().cloned());
    sessions.extend(store.ask_ids.keys().cloned());

    store.pending.clear();
    for session in sessions {
        recompute_session_pending(store, &session);
    }
}

fn current_now_ms(s: &State) -> u64 {
    if s.sidebar.store.now_ms != 0 {
        s.sidebar.store.now_ms
    } else {
        crate::composer_meta::money::now_ms()
    }
}
