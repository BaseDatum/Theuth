//! Sidebar session list, live counts, attention cache, and `subscribe_events` reducer.
//!
//! Ports `store/sessions.ts` and the sidebar activity / pending / unread slices of `store/reduce.ts`.
//! Owned by the `sidebar-store` lane.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use rune::Tx;

use crate::app::{Route, State};
use crate::sidebar::linger;
use crate::sidebar::session_tree::{self, Row, SessionIndex};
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
    /// Precomputed `O(N)` session index (built off-thread on `ListSessions`; `CONTRACT.md § P.3.3`).
    pub index: SessionIndex,
    /// Cached active root chat ids (updated in `rebuild_rows`; read in `O(1)` by `rail.rs` & `sidebar/mod.rs`).
    pub active_roots: BTreeSet<String>,
    /// Uncollapsed `build_rows` snapshot for `rail.rs` (zero `session_tree` work in `view`).
    pub rail_rows: Vec<Row>,
    pub rail_elsewhere: usize,
    /// Monotonic counter bumped whenever `activities` changes (even without a full `rebuild_rows`).
    pub(crate) activities_version: u64,

    // Private bookkeeping (request fencing, index staleness, periodic ticks, configurable linger, and idempotent pending-id sets).
    has_loaded: bool,
    last_tick_ms: u64,
    sessions_gen: u64,
    indexed_gen: u64,
    indexed_archived_count: usize,
    next_linger_expiry_ms: Option<u64>,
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

/// Fetch `list_sessions`, build [`SessionIndex`] on the `theuth-rpc` worker thread, and rebuild
/// the flattened sidebar row list on the UI thread.
pub fn refresh_sessions(s: &mut State) {
    let seq = s.sidebar.store.sessions_req_seq.wrapping_add(1);
    s.sidebar.store.sessions_req_seq = seq;
    if !s.sidebar.store.has_loaded && s.sidebar.store.sessions.is_empty() {
        s.sidebar.store.loading = true;
    }
    s.sidebar.store.error = None;

    s.rpc.call_map::<ListSessions, _>(
        (),
        |list| {
            let index = SessionIndex::build(&list);
            let archived_count = list.iter().filter(|x| x.archived).count();
            (list, index, archived_count)
        },
        move |s, res, tx| {
            if s.sidebar.store.sessions_req_seq != seq {
                return;
            }
            match res {
                Ok((list, index, archived_count)) => {
                    s.sidebar
                        .store
                        .activities
                        .retain(|id, _| index.contains_id(id));
                    s.sidebar.store.unread.retain(|id| index.contains_id(id));
                    s.sidebar
                        .store
                        .lingering
                        .retain(|id, _| index.contains_id(id));
                    s.sidebar
                        .store
                        .harvesting
                        .retain(|id| index.contains_id(id));
                    s.sidebar
                        .list
                        .selected_ids
                        .retain(|id| index.contains_id(id));
                    if let Some(anchor) = s.sidebar.list.anchor_id.as_deref()
                        && !index.contains_id(anchor)
                    {
                        s.sidebar.list.anchor_id = None;
                    }

                    s.sidebar.store.sessions = list;
                    s.sidebar.store.index = index;
                    s.sidebar.store.sessions_gen = s.sidebar.store.sessions_gen.wrapping_add(1);
                    s.sidebar.store.indexed_gen = s.sidebar.store.sessions_gen;
                    s.sidebar.store.indexed_archived_count = archived_count;
                    s.sidebar.store.has_loaded = true;
                    s.sidebar.store.loading = false;
                    s.sidebar.store.error = None;
                    rebuild_rows(s);
                    let now_ms = current_now_ms(s);
                    if let Some(delay_ms) = next_wake_ms(s, now_ms) {
                        tx.wake_after_key(
                            crate::bg::wake_keys::SIDEBAR_LINGER,
                            Duration::from_millis(delay_ms),
                        );
                    } else {
                        tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LINGER);
                    }
                }
                Err(err) => {
                    s.sidebar.store.loading = false;
                    s.sidebar.store.error = Some(err.to_string());
                }
            }
        },
    );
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
    let effective_expired = s
        .sidebar
        .store
        .next_linger_expiry_ms
        .is_some_and(|exp| exp <= now_ms);
    let ticked = if s.sidebar.store.last_tick_ms == 0 {
        s.sidebar.store.last_tick_ms = now_ms;
        false
    } else if now_ms.saturating_sub(s.sidebar.store.last_tick_ms) >= RELATIVE_TIME_TICK_MS {
        s.sidebar.store.last_tick_ms = now_ms;
        !s.sidebar.store.rows.is_empty()
            && (s.sidebar.shell.open || s.sidebar.shell.rail_enabled)
    } else {
        false
    };
    if pruned || effective_expired || ticked {
        rebuild_rows(s);
        true
    } else {
        false
    }
}

/// Delay (ms) until the next `store::poll` linger expiry or relative-time tick, or `None` when
/// idle (consumed by `sidebar::poll` to arm/cancel `bg::wake_keys::SIDEBAR_LINGER`).
pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64> {
    if rune::is_headless() {
        return None;
    }
    let earliest_watched = s.sidebar.store.lingering.values().copied().min();
    let earliest_linger = match (earliest_watched, s.sidebar.store.next_linger_expiry_ms) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let linger_delay = earliest_linger.map(|exp| exp.saturating_sub(now_ms).max(1));

    let tick_delay = if !s.sidebar.store.rows.is_empty()
        && (s.sidebar.shell.open || s.sidebar.shell.rail_enabled)
    {
        if s.sidebar.store.last_tick_ms == 0 {
            Some(RELATIVE_TIME_TICK_MS)
        } else {
            let elapsed = now_ms.saturating_sub(s.sidebar.store.last_tick_ms);
            Some(RELATIVE_TIME_TICK_MS.saturating_sub(elapsed).max(1))
        }
    } else {
        None
    };

    match (linger_delay, tick_delay) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// `O(1)` fast-path index freshness check for event handlers.
fn ensure_index_fast(store: &mut StoreState) {
    if store.sessions_gen != store.indexed_gen || store.index.len() != store.sessions.len() {
        store.index = SessionIndex::build(&store.sessions);
        store.indexed_gen = store.sessions_gen;
        store.indexed_archived_count = store.sessions.iter().filter(|x| x.archived).count();
    }
}

/// Full staleness check in `rebuild_rows` that also catches direct external `sessions` mutations
/// (e.g. headless scene fixtures, `select_bar` bulk deletes, or `session_menu` archive toggles).
fn ensure_index_full(store: &mut StoreState) {
    let n = store.sessions.len();
    let boundary_mismatch = n > 0
        && (!store.index.contains_id(&store.sessions[0].id)
            || !store.index.contains_id(&store.sessions[n - 1].id));
    let archived_count = store.sessions.iter().filter(|x| x.archived).count();
    if store.sessions_gen != store.indexed_gen
        || store.index.len() != n
        || store.indexed_archived_count != archived_count
        || boundary_mismatch
    {
        store.index = SessionIndex::build(&store.sessions);
        store.indexed_gen = store.sessions_gen;
        store.indexed_archived_count = archived_count;
    }
}

/// Recompute `s.sidebar.store.rows`, `running_elsewhere`, `active_roots`, `rail_rows`,
/// `rail_elsewhere`, and bump `rows_version`.
pub fn rebuild_rows(s: &mut State) {
    ensure_index_full(&mut s.sidebar.store);

    let active_lens = crate::sidebar::workspaces::active_lens(s);
    let now_ms = current_now_ms(s);
    let active_ids = session_tree::active_roots_with_index(
        &s.sidebar.store.sessions,
        &s.sidebar.store.index,
        &s.sidebar.store.activities,
        &s.sidebar.store.pending,
    );
    let effective_lingering = effective_lingering_map(
        &s.sidebar.store.sessions,
        &s.sidebar.store.index,
        &active_ids,
        &s.sidebar.store.lingering,
        now_ms,
        s.sidebar.store.linger_window_ms(),
    );
    let next_linger_expiry_ms = effective_lingering.values().copied().min();
    let (rows, running_elsewhere) = session_tree::build_rows_with_index(
        &s.sidebar.store.sessions,
        &s.sidebar.store.index,
        &s.pickers.projects,
        &active_ids,
        &effective_lingering,
        &active_lens,
        &s.sidebar.list.collapsed_projects,
        &s.sidebar.tree.expanded_roots,
        s.sidebar.list.archived_open,
        now_ms,
    );
    let (rail_rows, rail_elsewhere) = if s.sidebar.list.collapsed_projects.is_empty()
        && s.sidebar.tree.expanded_roots.is_empty()
        && !s.sidebar.list.archived_open
        && effective_lingering == s.sidebar.store.lingering
    {
        (rows.clone(), running_elsewhere)
    } else {
        let empty_set = BTreeSet::new();
        session_tree::build_rows_with_index(
            &s.sidebar.store.sessions,
            &s.sidebar.store.index,
            &s.pickers.projects,
            &active_ids,
            &s.sidebar.store.lingering,
            &active_lens,
            &empty_set,
            &empty_set,
            false,
            now_ms,
        )
    };
    s.sidebar.store.active_roots = active_ids;
    s.sidebar.store.rows = rows;
    s.sidebar.store.running_elsewhere = running_elsewhere;
    s.sidebar.store.rail_rows = rail_rows;
    s.sidebar.store.rail_elsewhere = rail_elsewhere;
    s.sidebar.store.next_linger_expiry_ms = next_linger_expiry_ms;
    s.sidebar.store.rows_version = s.sidebar.store.rows_version.wrapping_add(1);
}

/// Merge client-watched `lingering` expiries with persisted `SessionSummary.finished_at`
/// timestamps (across each root and its subagent descendants) within `window_ms`
/// (`lingeringRoots` in `SessionList.tsx`), using `O(1)` [`SessionIndex::root_of`] lookups.
fn effective_lingering_map(
    sessions: &[SessionSummary],
    index: &SessionIndex,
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

    // Map each session's `finished_at` up to its root chat in O(1), keeping the latest expiry.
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
        let root = index.root_of(&sess.id);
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
            if transition_live_activity(s, session, LiveActivity::Thinking) {
                rebuild_rows(s);
            }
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
                s.sidebar.store.activities_version =
                    s.sidebar.store.activities_version.wrapping_add(1);
                // Switching Tool -> Thinking keeps the session active in the exact same row slot;
                // only rebuild if it somehow wasn't in `active_roots` yet.
                ensure_index_fast(&mut s.sidebar.store);
                let root = s.sidebar.store.index.root_of(session);
                if !s.sidebar.store.active_roots.contains(root) {
                    rebuild_rows(s);
                }
            }
        }
        AgentEvent::Compacting { session, .. } => {
            let prev = s.sidebar.store.activities.get(session).copied();
            if matches!(prev, None | Some(LiveActivity::Idle)) {
                s.sidebar
                    .store
                    .activities
                    .insert(session.clone(), LiveActivity::Thinking);
                s.sidebar.store.activities_version =
                    s.sidebar.store.activities_version.wrapping_add(1);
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
                s.sidebar.store.activities_version =
                    s.sidebar.store.activities_version.wrapping_add(1);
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
                s.sidebar.store.activities_version =
                    s.sidebar.store.activities_version.wrapping_add(1);
                rebuild_rows(s);
            }
        }
        AgentEvent::TurnFinished { session, .. }
        | AgentEvent::TurnSuspended { session, .. }
        | AgentEvent::Error { session, .. } => {
            set_running(&mut s.sidebar.store, session, false);
            let next_act = if s.sidebar.store.harvesting.contains(session) {
                LiveActivity::Harvesting
            } else {
                LiveActivity::Idle
            };
            s.sidebar
                .store
                .activities
                .insert(session.clone(), next_act);

            ensure_index_fast(&mut s.sidebar.store);
            let root = s.sidebar.store.index.root_of(session).to_owned();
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
            if let Some(sess) = find_session_mut(&mut s.sidebar.store, session) {
                let study_changed = sess.title.starts_with("autoresearch-")
                    != title.starts_with("autoresearch-");
                sess.title = title.clone();
                sess.tags = tags.clone();
                if study_changed {
                    s.sidebar.store.sessions_gen = s.sidebar.store.sessions_gen.wrapping_add(1);
                }
                rebuild_rows(s);
            }
        }
        AgentEvent::SessionMetadataChanged { session, project } => {
            ensure_index_fast(&mut s.sidebar.store);
            let affected: Vec<usize> = s
                .sidebar
                .store
                .sessions
                .iter()
                .enumerate()
                .filter(|(_, x)| {
                    x.id == *session
                        || s.sidebar.store.index.root_of(&x.id) == session.as_str()
                })
                .map(|(idx, _)| idx)
                .collect();
            if !affected.is_empty() {
                for idx in affected {
                    s.sidebar.store.sessions[idx].project = project.clone();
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
            if let Some(sess) = find_session_mut(&mut s.sidebar.store, session) {
                sess.owner = owner.clone();
                sess.here = *here;
                sess.epoch = *epoch;
                rebuild_rows(s);
            }
        }
        AgentEvent::SessionActivityChanged {
            session, activity, ..
        } => {
            ensure_index_fast(&mut s.sidebar.store);
            let root = s.sidebar.store.index.root_of(session).to_owned();
            let prev_act = s.sidebar.store.activities.get(session).copied();
            let was_running = s
                .sidebar
                .store
                .index
                .get(session, &s.sidebar.store.sessions)
                .is_some_and(|x| x.running);
            let was_lingering = s.sidebar.store.lingering.contains_key(session)
                || s.sidebar.store.lingering.contains_key(&root);
            let was_active_root = s.sidebar.store.active_roots.contains(&root);
            let next_running;
            let mut next_act = prev_act;
            match activity {
                SessionActivityState::Running => {
                    next_running = true;
                    set_running(&mut s.sidebar.store, session, true);
                    if matches!(prev_act, None | Some(LiveActivity::Idle | LiveActivity::Waiting)) {
                        next_act = Some(LiveActivity::Thinking);
                        s.sidebar
                            .store
                            .activities
                            .insert(session.clone(), LiveActivity::Thinking);
                    }
                    s.sidebar.store.lingering.remove(session);
                    s.sidebar.store.lingering.remove(&root);
                }
                SessionActivityState::Waiting => {
                    next_running = false;
                    set_running(&mut s.sidebar.store, session, false);
                    next_act = Some(LiveActivity::Waiting);
                    s.sidebar
                        .store
                        .activities
                        .insert(session.clone(), LiveActivity::Waiting);
                    s.sidebar.store.lingering.remove(session);
                    s.sidebar.store.lingering.remove(&root);
                }
                SessionActivityState::Idle => {
                    next_running = false;
                    set_running(&mut s.sidebar.store, session, false);
                    let act = if s.sidebar.store.harvesting.contains(session) {
                        LiveActivity::Harvesting
                    } else {
                        LiveActivity::Idle
                    };
                    next_act = Some(act);
                    s.sidebar.store.activities.insert(session.clone(), act);
                }
            }
            if next_act != prev_act {
                s.sidebar.store.activities_version =
                    s.sidebar.store.activities_version.wrapping_add(1);
            }
            let now_is_active = next_running
                || next_act.is_some_and(|a| a != LiveActivity::Idle);
            let structural = was_running != next_running
                || was_lingering
                || (now_is_active != was_active_root)
                || (prev_act == Some(LiveActivity::Idle)) != (next_act == Some(LiveActivity::Idle));
            if structural {
                rebuild_rows(s);
            }
        }
        AgentEvent::SessionDeleted { session } => {
            let before = s.sidebar.store.sessions.len();
            s.sidebar.store.sessions.retain(|x| x.id != *session);
            if s.sidebar.store.sessions.len() != before {
                s.sidebar.store.sessions_gen = s.sidebar.store.sessions_gen.wrapping_add(1);
            }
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
            if let Some(sess) = find_session_mut(&mut s.sidebar.store, child) {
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
    ensure_index_fast(&mut s.sidebar.store);
    let prev_act = s.sidebar.store.activities.get(session).copied();
    let was_running = s
        .sidebar
        .store
        .index
        .get(session, &s.sidebar.store.sessions)
        .is_some_and(|x| x.running);
    let root = s.sidebar.store.index.root_of(session).to_owned();
    let was_lingering = s.sidebar.store.lingering.contains_key(session)
        || s.sidebar.store.lingering.contains_key(&root);
    let already_active_root = s.sidebar.store.active_roots.contains(&root);

    if prev_act == Some(next) && was_running && !was_lingering && already_active_root {
        return false;
    }

    if prev_act != Some(next) {
        s.sidebar
            .store
            .activities
            .insert(session.to_owned(), next);
        s.sidebar.store.activities_version =
            s.sidebar.store.activities_version.wrapping_add(1);
    }

    // If the session was already active and non-lingering, swapping between non-idle sub-states
    // (Thinking <-> Reasoning <-> Streaming <-> Tool) does not change `rows` or `active_roots`.
    if was_running
        && !was_lingering
        && already_active_root
        && prev_act.is_some_and(|a| a != LiveActivity::Idle)
    {
        return false;
    }

    s.sidebar.store.lingering.remove(session);
    s.sidebar.store.lingering.remove(&root);
    set_running(&mut s.sidebar.store, session, true);
    true
}

fn find_session_mut<'a>(store: &'a mut StoreState, id: &str) -> Option<&'a mut SessionSummary> {
    ensure_index_fast(store);
    let idx = store.index.index_of(id)?;
    store.sessions.get_mut(idx).filter(|s| s.id.as_str() == id)
}

fn set_running(store: &mut StoreState, session: &str, running: bool) {
    if let Some(sess) = find_session_mut(store, session) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::types::{MemoryMode, Retention, SessionKind};
    use std::time::Instant;

    fn synth_sessions(n: usize) -> Vec<SessionSummary> {
        (0..n)
            .map(|i| {
                let is_child = i % 5 == 4 && i > 0;
                let parent = if is_child {
                    Some(format!("sess-{:05}", i - 1))
                } else {
                    None
                };
                let project = match i % 6 {
                    0 => Some("theuth".to_owned()),
                    1 => Some("rune".to_owned()),
                    2 => Some("work".to_owned()),
                    3 => Some("infra".to_owned()),
                    _ => None,
                };
                SessionSummary {
                    agent: None,
                    archived: i >= n - 200,
                    context_size: Some(200_000),
                    created_at: "2026-04-01T12:00:00Z".to_owned(),
                    cwd: None,
                    desk: None,
                    effort: Some("medium".to_owned()),
                    environments: Vec::new(),
                    epoch: 1,
                    finished_at: None,
                    harness_model: None,
                    here: true,
                    id: format!("sess-{i:05}"),
                    kind: SessionKind::Chat,
                    memory: MemoryMode::Epochs,
                    mesh_id: None,
                    model: "anthropic/claude-sonnet-4-6".to_owned(),
                    name: None,
                    notebook: None,
                    observed: None,
                    owner: String::new(),
                    parent,
                    pinned: i < 3,
                    project,
                    remote_engine: None,
                    remote_parent: None,
                    remote_parent_engine: None,
                    remote_session: None,
                    retention: Retention::Durable,
                    running: i < 2,
                    stream_fork_seq: None,
                    stream_of: None,
                    tags: Vec::new(),
                    title: format!("Session #{i}"),
                    updated_at: "2026-04-10T12:00:00Z".to_owned(),
                }
            })
            .collect()
    }

    #[test]
    fn list_sessions_4874_ui_apply_and_activity_transition_fast() {
        let list = synth_sessions(4_874);
        // Built off-thread inside `Rpc::call_map` worker.
        let index = SessionIndex::build(&list);
        let archived_count = list.iter().filter(|x| x.archived).count();

        let mut s = State::default();
        s.sidebar.store.now_ms = 1_775_822_400_000;

        // Time the UI-thread apply path (retain + assign prebuilt index + rebuild_rows).
        let t0 = Instant::now();
        s.sidebar.store.sessions = list;
        s.sidebar.store.index = index;
        s.sidebar.store.sessions_gen = s.sidebar.store.sessions_gen.wrapping_add(1);
        s.sidebar.store.indexed_gen = s.sidebar.store.sessions_gen;
        s.sidebar.store.indexed_archived_count = archived_count;
        rebuild_rows(&mut s);
        let apply_ms = t0.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "list_sessions_4874_ui_apply: apply_ms={apply_ms:.2} rows={} rail_rows={}",
            s.sidebar.store.rows.len(),
            s.sidebar.store.rail_rows.len()
        );
        assert!(
            !s.sidebar.store.rows.is_empty(),
            "expected non-empty sidebar rows"
        );
        // Debug build on a busy machine is still well below the old 2,283 ms regression.
        assert!(
            apply_ms < 250.0,
            "4,874-session UI apply took {apply_ms:.2} ms (expected well below 250 ms in debug)"
        );

        // Verify non-structural live activity swaps (Thinking -> Tool -> Reasoning -> Streaming)
        // on an already-running session update `activities` & `activities_version` without
        // rebuilding rows (`rows_version` stays constant).
        let rows_v0 = s.sidebar.store.rows_version;
        let act_v0 = s.sidebar.store.activities_version;
        s.sidebar
            .store
            .activities
            .insert("sess-00000".to_owned(), LiveActivity::Thinking);
        handle_agent_event(
            &mut s,
            &AgentEvent::ToolCallStarted {
                session: "sess-00000".to_owned(),
                turn: "t1".to_owned(),
                call_id: "c1".to_owned(),
                name: "read_file".to_owned(),
                args: serde_json::Value::Null,
            },
        );
        assert_eq!(s.sidebar.store.rows_version, rows_v0);
        assert!(s.sidebar.store.activities_version > act_v0);
        assert_eq!(
            s.sidebar.store.activities.get("sess-00000"),
            Some(&LiveActivity::Tool)
        );
    }
}
