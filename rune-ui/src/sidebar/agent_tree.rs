//! Nested subagent tree rendered beneath expanded root chats (`AgentTree.tsx`).
//!
//! Fetches `methods::ListAgents` + `methods::SessionCost` per expanded root, falls back to
//! `s.sidebar.store.sessions` children while loading, folds mirrored remote roots under their
//! proxy row, ranks live/most-recent subagents first, caps visible rows per parent at
//! `TREE_CAP = 5` (keeping the open session and its ancestors visible) with `Show more (N)` /
//! `Show less`, and refreshes relative age labels in `poll`.
//!
//! Owned by the `sidebar-tree` lane.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use rune::{Color, Cursor, El, Tx, col, row, text};

use crate::app::{Route, State};
use crate::sidebar::session_tree;
use crate::sidebar::store;
use crate::sidebar::subagent_row::subagent_row;
use crate::theme::{Tok, text_px, weight};
use crate::wire::types::{
    AgentEvent, AgentInfo, AgentState, CostBucket, CostRule, ObservedState, SessionActivity,
    SessionActivityState, SessionCost, SessionKind, SessionSummary, StreamControl,
};
use crate::wire::{Event, methods};

/// Default visible subagent row cap before "Show more (N)".
pub const TREE_CAP: usize = 5;

/// Cadence (ms) for refreshing relative `ago` labels when all visible rows are >= 1 min old.
const AGO_STEP_SLOW_MS: u64 = 15_000;
/// Cadence (ms) for refreshing relative `ago` labels while any visible row reads in seconds.
const AGO_STEP_FAST_MS: u64 = 1_000;

/// State owned by the `sidebar-tree` lane (`State::sidebar.tree`).
#[derive(Default)]
pub struct TreeState {
    pub expanded_roots: BTreeSet<String>,
    pub show_all_roots: BTreeSet<String>,
    pub agents_by_root: BTreeMap<String, Vec<AgentInfo>>,
    pub costs_by_root: BTreeMap<String, SessionCost>,
    pub loading_roots: BTreeSet<String>,

    /// Monotonic request counter per root so out-of-order `list_agents` / `session_cost` replies
    /// cannot overwrite newer fetches.
    fetch_seq: BTreeMap<String, u64>,
    /// Per-child metered `session_cost` cache for watch-only (`observed`) rows with
    /// `CostRule::Counted` (`WatchCostCell` in `ObservedBar.tsx`).
    observed_costs: BTreeMap<String, SessionCost>,
    /// Last wall-clock `now_ms` recorded by `poll` for relative-age label refreshes.
    last_ago_tick_ms: u64,
    /// Current wall-clock `now_ms` updated when `poll` advances the age tick.
    now_ms: u64,
}

/// Toggle expansion of `root_id`'s subagent tree, triggering `fetch_tree` on open and rebuilding rows.
pub fn toggle_tree(s: &mut State, root_id: &str) {
    if s.sidebar.tree.expanded_roots.contains(root_id) {
        s.sidebar.tree.expanded_roots.remove(root_id);
        if s.sidebar.tree.expanded_roots.is_empty() {
            s.sidebar.tree.last_ago_tick_ms = 0;
        }
    } else {
        s.sidebar.tree.expanded_roots.insert(root_id.to_owned());
        fetch_tree(s, root_id.to_owned());
    }
    store::rebuild_rows(s);
}

/// Fetch `list_agents(root_id)` and `session_cost(root_id)` for an expanded root.
pub fn fetch_tree(s: &mut State, root_id: String) {
    let seq = {
        let entry = s.sidebar.tree.fetch_seq.entry(root_id.clone()).or_insert(0);
        *entry = entry.wrapping_add(1);
        *entry
    };
    s.sidebar.tree.loading_roots.insert(root_id.clone());

    let root_for_agents = root_id.clone();
    s.rpc
        .call::<methods::ListAgents>((root_id.clone(),), move |s, res, tx| {
            if s.sidebar.tree.fetch_seq.get(&root_for_agents).copied() != Some(seq) {
                return;
            }
            s.sidebar.tree.loading_roots.remove(&root_for_agents);
            if let Ok(snapshot) = res {
                let counted_observed: Vec<String> = snapshot
                    .iter()
                    .filter(|a| {
                        a.observed
                            .as_ref()
                            .is_some_and(|o| o.cost_rule == CostRule::Counted)
                    })
                    .map(|a| a.id.clone())
                    .collect();
                s.sidebar
                    .tree
                    .agents_by_root
                    .insert(root_for_agents, snapshot);
                for child_id in counted_observed {
                    fetch_observed_cost(s, child_id);
                }
                if !rune::is_headless() && s.sidebar.tree.last_ago_tick_ms == 0 {
                    let now = crate::composer_meta::money::now_ms();
                    s.sidebar.tree.last_ago_tick_ms = now;
                    s.sidebar.tree.now_ms = now;
                }
                bump_rows_version(s);
            } else {
                bump_rows_version(s);
            }
            let now = effective_now_ms(s);
            if let Some(delay) = next_wake_ms(s, now) {
                tx.wake_after_key(
                    crate::bg::wake_keys::SIDEBAR_AGENT_AGO,
                    std::time::Duration::from_millis(delay),
                );
            } else {
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_AGENT_AGO);
            }
        });

    let root_for_cost = root_id.clone();
    s.rpc
        .call::<methods::SessionCost>((root_id,), move |s, res, _tx| {
            if s.sidebar.tree.fetch_seq.get(&root_for_cost).copied() != Some(seq) {
                return;
            }
            if let Ok(cost) = res {
                s.sidebar.tree.costs_by_root.insert(root_for_cost, cost);
                bump_rows_version(s);
            }
        });
}

/// Fetch a watch-only child's own metered `session_cost` (`WatchCostCell` for `CostRule::Counted`).
fn fetch_observed_cost(s: &mut State, child_id: String) {
    let key = child_id.clone();
    s.rpc
        .call::<methods::SessionCost>((child_id,), move |s, res, _tx| {
            if let Ok(cost) = res {
                s.sidebar.tree.observed_costs.insert(key, cost);
                bump_rows_version(s);
            }
        });
}

/// Refresh expanded subagent trees on relevant `AgentEvent` updates.
pub fn on_event(s: &mut State, ev: &Event, _tx: &mut Tx) {
    match ev {
        Event::AgentEvents(agent_ev) => match agent_ev {
            AgentEvent::SubagentSpawned { parent, .. } => {
                if let Some(root) = find_expanded_root(s, parent) {
                    fetch_tree(s, root);
                }
            }
            AgentEvent::ObservedChildChanged {
                child,
                model,
                name,
                observed,
                parent,
            } => {
                if let Some(root) = find_expanded_root(s, parent) {
                    // Patch in-place immediately so live watch-only state transitions paint
                    // without waiting for the `list_agents` round-trip.
                    if let Some(list) = s.sidebar.tree.agents_by_root.get_mut(&root)
                        && let Some(row) = list.iter_mut().find(|a| a.id == *child)
                    {
                        row.name.clone_from(name);
                        if let Some(m) = model {
                            row.model.clone_from(m);
                        }
                        row.state = observed_to_agent_state(observed.state);
                        row.observed = Some(observed.clone());
                        bump_rows_version(s);
                    }
                    fetch_tree(s, root);
                }
            }
            AgentEvent::TurnStarted { session, .. }
            | AgentEvent::TurnFinished { session, .. }
            | AgentEvent::TurnResumed { session, .. }
            | AgentEvent::TurnSuspended { session, .. }
            | AgentEvent::SessionActivityChanged { session, .. }
            | AgentEvent::Error { session, .. } => {
                if let Some(root) = find_expanded_root(s, session) {
                    fetch_tree(s, root);
                }
            }
            AgentEvent::SessionDeleted { session } => {
                // If a root itself was deleted, drop its cached tree state.
                s.sidebar.tree.expanded_roots.remove(session);
                s.sidebar.tree.show_all_roots.remove(session);
                s.sidebar.tree.agents_by_root.remove(session);
                s.sidebar.tree.costs_by_root.remove(session);
                s.sidebar.tree.loading_roots.remove(session);
                s.sidebar.tree.fetch_seq.remove(session);
                s.sidebar.tree.observed_costs.remove(session);

                // `store::on_event` runs before `agent_tree::on_event` and may already have
                // removed `session` from `store.sessions`, so resolve against both `root_of`
                // and cached `agents_by_root`.
                let mut affected_roots: Vec<String> = Vec::new();
                if let Some(root) = find_expanded_root(s, session) {
                    affected_roots.push(root);
                }
                for (root, list) in &mut s.sidebar.tree.agents_by_root {
                    let before = list.len();
                    list.retain(|a| a.id != *session);
                    if list.len() != before
                        && s.sidebar.tree.expanded_roots.contains(root)
                        && !affected_roots.contains(root)
                    {
                        affected_roots.push(root.clone());
                    }
                }
                if !affected_roots.is_empty() {
                    bump_rows_version(s);
                    for root in affected_roots {
                        fetch_tree(s, root);
                    }
                }
            }
            AgentEvent::StreamForked { desk, .. } => {
                if let Some(root) = find_expanded_root(s, desk) {
                    fetch_tree(s, root);
                }
            }
            _ => {}
        },
        Event::RpcStream(StreamControl::Lagged(_)) => {
            let roots: Vec<String> = s.sidebar.tree.expanded_roots.iter().cloned().collect();
            for root in roots {
                fetch_tree(s, root);
            }
        }
        _ => {}
    }
}

/// Periodic tick (1 s while any expanded row reads in seconds, else ~15 s while any tree is
/// expanded) to refresh relative `ago` labels. Returns `true` only when visible labels change.
pub fn poll(s: &mut State, now_ms: u64) -> bool {
    if s.sidebar.tree.expanded_roots.is_empty() {
        s.sidebar.tree.last_ago_tick_ms = 0;
        return false;
    }
    if rune::is_headless() && s.sidebar.store.now_ms > 0 {
        s.sidebar.tree.now_ms = s.sidebar.store.now_ms;
        return false;
    }
    if !s.sidebar.shell.open && !s.sidebar.shell.rail_enabled {
        return false;
    }

    let Some(step_ms) = ago_step_ms(s, now_ms) else {
        return false;
    };

    if s.sidebar.tree.last_ago_tick_ms == 0 {
        s.sidebar.tree.last_ago_tick_ms = now_ms;
        s.sidebar.tree.now_ms = now_ms;
        return false;
    }

    if now_ms.saturating_sub(s.sidebar.tree.last_ago_tick_ms) >= step_ms {
        s.sidebar.tree.last_ago_tick_ms = now_ms;
        s.sidebar.tree.now_ms = now_ms;
        bump_rows_version(s);
        return true;
    }

    false
}

/// Relative delay (ms) until the next `ago` label refresh for `bg::wake_keys::SIDEBAR_AGENT_AGO`.
///
/// Returns `None` when headless, no trees are expanded, sidebar is hidden, or no visible rows exist.
pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64> {
    if rune::is_headless()
        || s.sidebar.tree.expanded_roots.is_empty()
        || (!s.sidebar.shell.open && !s.sidebar.shell.rail_enabled)
    {
        return None;
    }
    let step_ms = ago_step_ms(s, now_ms)?;
    let last = s.sidebar.tree.last_ago_tick_ms;
    if last == 0 {
        Some(step_ms)
    } else {
        let elapsed = now_ms.saturating_sub(last);
        Some(step_ms.saturating_sub(elapsed).max(1))
    }
}

#[inline]
fn index_matches(sessions: &[SessionSummary], index: &session_tree::SessionIndex) -> bool {
    index.len() == sessions.len()
}

#[inline]
fn lookup_session<'a>(
    id: &str,
    sessions: &'a [SessionSummary],
    index: &session_tree::SessionIndex,
) -> Option<&'a SessionSummary> {
    if index_matches(sessions, index) {
        index.get(id, sessions)
    } else {
        sessions.iter().find(|sess| sess.id == id)
    }
}

/// Fallback mirror lookup used only when `SessionIndex` was not built (e.g. synthetic tests).
fn proxy_for_remote_root_scan<'a>(id: &str, sessions: &'a [SessionSummary]) -> Option<&'a str> {
    let is_root = sessions.iter().any(|r| r.id == id && r.parent.is_none());
    if !is_root {
        return None;
    }
    sessions
        .iter()
        .find(|p| p.parent.is_some() && p.id != id && p.remote_session.as_deref() == Some(id))
        .map(|p| p.id.as_str())
}

#[inline]
fn fold_parent_id<'a>(
    id: &'a str,
    sessions: &'a [SessionSummary],
    index: &'a session_tree::SessionIndex,
    use_index: bool,
) -> &'a str {
    if use_index {
        index.proxy_for_remote_root(id).unwrap_or(id)
    } else {
        proxy_for_remote_root_scan(id, sessions).unwrap_or(id)
    }
}

/// Render the nested `AgentTree` block inside `El::virtual_rows` (receives `Tok` + `dark`, no `Cx`).
pub fn agent_tree_row(s: &State, t: Tok, dark: bool, root_id: &str) -> El {
    let sessions = &s.sidebar.store.sessions;
    let index = &s.sidebar.store.index;
    let use_index = index_matches(sessions, index);
    let is_loading = s.sidebar.tree.loading_roots.contains(root_id);

    let parent_archived = lookup_session(root_id, sessions, index).is_some_and(|sess| sess.archived);

    // Resolve source rows: cached `list_agents` snapshot, falling back to `store.sessions`
    // descendants while loading or before the first snapshot lands.
    let owned_fallback: Vec<AgentInfo>;
    let raw_agents: &[AgentInfo] = match s.sidebar.tree.agents_by_root.get(root_id) {
        Some(cached) => cached.as_slice(),
        None => {
            owned_fallback =
                fallback_agents_from_sessions(root_id, sessions, index, parent_archived);
            owned_fallback.as_slice()
        }
    };

    let filtered: Vec<&AgentInfo> = raw_agents
        .iter()
        .filter(|a| {
            not_advisor(a.kind)
                && (parent_archived
                    || is_stream(a.kind)
                    || !lookup_session(a.id.as_str(), sessions, index)
                        .is_some_and(|sess| sess.archived))
        })
        .collect();

    let container = col()
        .key(format!("sidebar/tree/{root_id}"))
        .w_full()
        .min_w(0.0)
        .px(4.0)
        .pb(4.0);

    if filtered.is_empty() {
        let (msg_key, msg) = if is_loading {
            (format!("sidebar/tree/{root_id}/loading"), "Loading agents…")
        } else {
            (format!("sidebar/tree/{root_id}/empty"), "No subagents")
        };
        return container.child(
            row()
                .key(msg_key)
                .w_full()
                .min_w(0.0)
                .h(28.0)
                .pl(20.0)
                .pr(8.0)
                .items_center()
                .child(
                    text(msg)
                        .font(text_px(12.0, 16.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }

    // Group children by parent id, folding mirrored remote roots' children under their proxy row
    // in O(1) per agent via `SessionIndex`.
    let mut by_parent: HashMap<&str, Vec<&AgentInfo>> = HashMap::new();
    let mut by_agent_id: HashMap<&str, &AgentInfo> = HashMap::with_capacity(filtered.len());
    for &agent in &filtered {
        by_agent_id.insert(agent.id.as_str(), agent);
        let parent_key = fold_parent_id(agent.parent.as_str(), sessions, index, use_index);
        by_parent.entry(parent_key).or_default().push(agent);
    }

    // Keep the open chat and all its ancestors visible even when a branch is capped at `TREE_CAP`.
    let active_session = match &s.route {
        Route::Session(id) => Some(id.as_str()),
        Route::NewChat | Route::View(_) => None,
    };
    let active_tree_row =
        active_session.map(|id| fold_parent_id(id, sessions, index, use_index));
    let keep = with_ancestors(&by_agent_id, active_tree_row);

    let mut emitted: BTreeSet<&str> = BTreeSet::new();
    emitted.insert(root_id);

    render_branch(
        container,
        s,
        t,
        dark,
        root_id,
        root_id,
        1,
        &by_parent,
        &keep,
        &mut emitted,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_branch<'a>(
    mut out: El,
    s: &State,
    t: Tok,
    dark: bool,
    root_id: &str,
    parent_id: &str,
    depth: usize,
    by_parent: &HashMap<&'a str, Vec<&'a AgentInfo>>,
    keep: &BTreeSet<&str>,
    emitted: &mut BTreeSet<&'a str>,
) -> El {
    let Some(rows) = by_parent.get(parent_id) else {
        return out;
    };
    if rows.is_empty() {
        return out;
    }

    let sessions = &s.sidebar.store.sessions;
    let index = &s.sidebar.store.index;
    let expanded = s.sidebar.tree.show_all_roots.contains(parent_id);
    let (shown, hidden) = capped_tree(rows, sessions, index, expanded, keep, TREE_CAP);
    let can_collapse = expanded
        && shown
            .iter()
            .enumerate()
            .any(|(idx, agent)| idx >= TREE_CAP && !keep.contains(agent.id.as_str()));

    let branch_depth = rows
        .first()
        .map(|a| (a.depth as usize).max(depth))
        .unwrap_or(depth);

    for agent in shown {
        if !emitted.insert(agent.id.as_str()) {
            continue;
        }
        let row_depth = (agent.depth as usize).max(depth);
        let cost = s
            .sidebar
            .tree
            .costs_by_root
            .get(root_id)
            .and_then(|sc| sc.children.iter().find(|c| c.session == agent.id))
            .map(|c| &c.total);
        out = out.child(subagent_row(s, t, dark, agent, cost, row_depth));
        out = render_branch(
            out,
            s,
            t,
            dark,
            root_id,
            agent.id.as_str(),
            row_depth + 1,
            by_parent,
            keep,
            emitted,
        );
    }

    if hidden > 0 || can_collapse {
        let label = if can_collapse {
            "Show less".to_owned()
        } else {
            format!("Show more ({hidden})")
        };
        let parent_owned = parent_id.to_owned();
        let pad_left = 8.0 + (branch_depth as f32) * 12.0;

        let more_btn = row()
            .key(format!("sidebar/sub-more/{root_id}/{parent_id}"))
            .role("button")
            .label(label.clone())
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .w_full()
            .min_w(0.0)
            .h(28.0)
            .pl(pad_left)
            .pr(8.0)
            .gap(6.0)
            .items_center()
            .radius(8.0)
            .clip_x()
            .fill(Color::TRANSPARENT)
            .hover_fill(t.sidebar_accent)
            .press_fill(t.sidebar_accent)
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                if s.sidebar.tree.show_all_roots.contains(&parent_owned) {
                    s.sidebar.tree.show_all_roots.remove(&parent_owned);
                } else {
                    s.sidebar.tree.show_all_roots.insert(parent_owned.clone());
                }
                bump_rows_version(s);
            })
            .child(
                text(label)
                    .font(text_px(12.0, 16.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            );

        out = out.child(more_btn);
    }

    out
}

/// Rank and cap one parent's children (`cappedTree` in `lib/session-tree.ts`):
/// live rows first, then most recently active, then newest created.
fn capped_tree<'a>(
    rows: &[&'a AgentInfo],
    sessions: &[SessionSummary],
    index: &session_tree::SessionIndex,
    expanded: bool,
    keep: &BTreeSet<&str>,
    limit: usize,
) -> (Vec<&'a AgentInfo>, usize) {
    let mut ranked: Vec<(&'a AgentInfo, (bool, u64, u64))> = rows
        .iter()
        .map(|&a| (a, rank_agent(a, sessions, index)))
        .collect();
    ranked.sort_by(|(a, ra), (b, rb)| {
        rb.0.cmp(&ra.0)
            .then_with(|| rb.1.cmp(&ra.1))
            .then_with(|| rb.2.cmp(&ra.2))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    let total = ranked.len();
    if expanded || total <= limit {
        return (ranked.into_iter().map(|(a, _)| a).collect(), 0);
    }
    let mut shown: Vec<&'a AgentInfo> = Vec::with_capacity(limit + keep.len());
    for (idx, (agent, _)) in ranked.into_iter().enumerate() {
        if idx < limit || keep.contains(agent.id.as_str()) {
            shown.push(agent);
        }
    }
    let hidden = total.saturating_sub(shown.len());
    (shown, hidden)
}

/// Rank key: `(live, latest_activity_ms, created_ms)` (`rank` in `lib/session-tree.ts`).
fn rank_agent(
    agent: &AgentInfo,
    sessions: &[SessionSummary],
    index: &session_tree::SessionIndex,
) -> (bool, u64, u64) {
    let sess = lookup_session(agent.id.as_str(), sessions, index);
    let at = latest_ms(&[
        agent.activity.last_active.as_deref(),
        sess.map(|x| x.updated_at.as_str()),
        agent.started_at.as_deref(),
        agent.finished_at.as_deref(),
    ]);
    let created = sess
        .and_then(|x| parse_iso_ms(&x.created_at))
        .unwrap_or(0);
    (is_live(&agent.state), at, created)
}

fn latest_ms(isos: &[Option<&str>]) -> u64 {
    isos.iter()
        .filter_map(|opt| opt.and_then(parse_iso_ms))
        .max()
        .unwrap_or(0)
}

/// Walk ancestor links inside `by_agent_id` starting at `start` (`withAncestors`).
fn with_ancestors<'a>(
    by_agent_id: &HashMap<&'a str, &'a AgentInfo>,
    start: Option<&str>,
) -> BTreeSet<&'a str> {
    let mut out: BTreeSet<&'a str> = BTreeSet::new();
    let Some(mut cur) = start else {
        return out;
    };
    while let Some(info) = by_agent_id.get(cur) {
        if !out.insert(info.id.as_str()) {
            break;
        }
        cur = info.parent.as_str();
    }
    out
}

/// Synthesize temporary `AgentInfo` rows from `s.sidebar.store.sessions` descending from
/// `root_id` while `list_agents(root_id)` is still in flight.
///
/// Uses `index.subtree(root_id)` (`O(|subtree|)`) for active roots and falls back to scanning
/// `sessions` only for archived roots or unindexed synthetic fixtures.
fn fallback_agents_from_sessions<'a>(
    root_id: &str,
    sessions: &'a [SessionSummary],
    index: &'a session_tree::SessionIndex,
    parent_archived: bool,
) -> Vec<AgentInfo> {
    let use_index = index_matches(sessions, index);
    let mut by_parent: HashMap<&str, Vec<&SessionSummary>> = HashMap::new();

    if use_index && !parent_archived {
        for desc_id in index.subtree(root_id) {
            let Some(sess) = index.get(desc_id, sessions) else {
                continue;
            };
            let Some(raw_parent) = sess.parent.as_deref() else {
                continue;
            };
            let parent = index.proxy_for_remote_root(raw_parent).unwrap_or(raw_parent);
            by_parent.entry(parent).or_default().push(sess);
        }
    } else {
        for sess in sessions {
            let Some(raw_parent) = sess.parent.as_deref() else {
                continue;
            };
            if !not_advisor(sess.kind) {
                continue;
            }
            let parent = fold_parent_id(raw_parent, sessions, index, use_index);
            by_parent.entry(parent).or_default().push(sess);
        }
    }

    let mut out = Vec::new();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut queue: VecDeque<(&str, u8)> = VecDeque::new();
    seen.insert(root_id);
    queue.push_back((root_id, 1));

    while let Some((parent, depth)) = queue.pop_front() {
        let Some(kids) = by_parent.get(parent) else {
            continue;
        };
        for &sess in kids {
            if !seen.insert(sess.id.as_str()) {
                continue;
            }
            let state = match &sess.observed {
                Some(obs) => observed_to_agent_state(obs.state),
                None if sess.running => AgentState::Running,
                None => AgentState::Idle,
            };
            let activity_state = if is_live(&state) {
                SessionActivityState::Running
            } else {
                SessionActivityState::Idle
            };
            let name = sess
                .name
                .as_deref()
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| {
                    if sess.title.is_empty() {
                        "Subagent"
                    } else {
                        sess.title.as_str()
                    }
                })
                .to_owned();
            let model = sess
                .harness_model
                .clone()
                .unwrap_or_else(|| sess.model.clone());

            out.push(AgentInfo {
                activity: SessionActivity {
                    activity: activity_state,
                    asks: None,
                    children: 0,
                    jobs: 0,
                    last_active: Some(sess.updated_at.clone()),
                    live: sess.running,
                    ptys: 0,
                    state: state.clone(),
                    turn_started_at: None,
                    waiting_on: Vec::new(),
                    waiting_since_ms: None,
                    working_children: 0,
                },
                agent: sess.agent.clone(),
                cap: None,
                depth,
                finished_at: sess.finished_at.clone(),
                id: sess.id.clone(),
                kind: sess.kind,
                last: String::new(),
                model,
                name,
                observed: sess.observed.clone(),
                parent: parent.to_owned(),
                project: sess.project.clone(),
                retention: sess.retention,
                started_at: None,
                state,
                stream_fork_seq: sess.stream_fork_seq,
            });

            queue.push_back((sess.id.as_str(), depth.saturating_add(1)));
        }
    }

    out
}

/// Resolve the expanded root owning `id`, checking `expanded_roots`, `SessionIndex::root_of`
/// (`O(1)`), and cached `agents_by_root` (handles races and `SessionDeleted` after `store::on_event`).
fn find_expanded_root(s: &State, id: &str) -> Option<String> {
    if s.sidebar.tree.expanded_roots.is_empty() {
        return None;
    }
    if s.sidebar.tree.expanded_roots.contains(id) {
        return Some(id.to_owned());
    }
    let resolved = if index_matches(&s.sidebar.store.sessions, &s.sidebar.store.index) {
        s.sidebar.store.index.root_of(id)
    } else {
        session_tree::root_of(id, &s.sidebar.store.sessions)
    };
    if s.sidebar.tree.expanded_roots.contains(resolved) {
        return Some(resolved.to_owned());
    }
    for root in &s.sidebar.tree.expanded_roots {
        if let Some(agents) = s.sidebar.tree.agents_by_root.get(root)
            && agents.iter().any(|a| a.id == id || a.parent == id)
        {
            return Some(root.clone());
        }
    }
    None
}

/// Compute the refresh step (ms) across all currently expanded trees (`agoStep` in `AgentTree.tsx`).
fn ago_step_ms(s: &State, now_ms: u64) -> Option<u64> {
    let mut has_any_row = false;
    let mut has_sub_minute = false;
    for root in &s.sidebar.tree.expanded_roots {
        if let Some(agents) = s.sidebar.tree.agents_by_root.get(root) {
            for agent in agents {
                if !not_advisor(agent.kind) {
                    continue;
                }
                has_any_row = true;
                if let Some(ts_ms) = ago_from(agent).and_then(parse_iso_ms)
                    && now_ms.saturating_sub(ts_ms) < 60_000
                {
                    has_sub_minute = true;
                    break;
                }
            }
        }
        if has_sub_minute {
            break;
        }
    }
    if !has_any_row {
        return None;
    }
    Some(if has_sub_minute {
        AGO_STEP_FAST_MS
    } else {
        AGO_STEP_SLOW_MS
    })
}

fn bump_rows_version(s: &mut State) {
    s.sidebar.store.rows_version = s.sidebar.store.rows_version.wrapping_add(1);
}

fn observed_to_agent_state(state: ObservedState) -> AgentState {
    match state {
        ObservedState::Running => AgentState::Running,
        ObservedState::RequiresAction => AgentState::Approval {
            tool: "permission".to_owned(),
        },
        ObservedState::Failed => AgentState::Error,
        ObservedState::Cancelled => AgentState::Cancelled,
        ObservedState::Pending
        | ObservedState::Idle
        | ObservedState::Completed
        | ObservedState::Unknown => AgentState::Idle,
    }
}

/// Subagent state that still wants eyes (`live` in `lib/session-tree.ts`).
pub(crate) fn is_live(state: &AgentState) -> bool {
    matches!(
        state,
        AgentState::Running | AgentState::Awaiting { .. } | AgentState::Approval { .. }
    )
}

/// Parallel desk stream (`sessions.kind == "stream"`).
pub(crate) fn is_stream(kind: SessionKind) -> bool {
    kind == SessionKind::Stream
}

/// Filter out hidden advisor and system sessions (`notAdvisor` in `lib/session-tree.ts`).
pub(crate) fn not_advisor(kind: SessionKind) -> bool {
    !matches!(kind, SessionKind::Advisor | SessionKind::System)
}

/// Timestamp a `SubagentRow` counts its `ago` label from (`agoFrom` in `AgentTree.tsx`).
pub(crate) fn ago_from(agent: &AgentInfo) -> Option<&str> {
    agent
        .activity
        .last_active
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| agent.started_at.as_deref().filter(|s| !s.is_empty()))
        .or_else(|| agent.finished_at.as_deref().filter(|s| !s.is_empty()))
}

/// Current clock in Unix ms for rendering relative ages (deterministic in headless scenes when
/// `store.now_ms` is seeded).
pub(crate) fn effective_now_ms(s: &State) -> u64 {
    if s.sidebar.tree.now_ms > 0 {
        s.sidebar.tree.now_ms
    } else if s.sidebar.store.now_ms > 0 {
        s.sidebar.store.now_ms
    } else {
        crate::composer_meta::money::now_ms()
    }
}

/// Cached metered `session_cost` total for an observed child (`WatchCostCell`).
pub(crate) fn observed_cost<'a>(s: &'a State, child_id: &str) -> Option<&'a CostBucket> {
    s.sidebar
        .tree
        .observed_costs
        .get(child_id)
        .map(|sc| &sc.total)
}

/// Compact age string (`12s`, `3m`, `2h`, `5d`) matching `ago` in `AgentTree.tsx`.
pub(crate) fn age_short(ms: u64, now_ms: u64) -> String {
    let secs = now_ms.saturating_sub(ms) / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

/// Parse an RFC 3339 / ISO-8601 timestamp (e.g. `2026-11-16T12:00:00.123Z` or `+02:00`) into
/// Unix epoch milliseconds without external date/time crates.
pub(crate) fn parse_iso_ms(iso: &str) -> Option<u64> {
    let s = iso.trim();
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    if !matches!(b[10], b'T' | b't' | b' ') {
        return None;
    }

    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let second: i64 = s.get(17..19)?.parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }

    let mut idx = 19;
    let mut millis: i64 = 0;
    if idx < b.len() && b[idx] == b'.' {
        idx += 1;
        let frac_start = idx;
        while idx < b.len() && b[idx].is_ascii_digit() {
            idx += 1;
        }
        let frac = &b[frac_start..idx];
        let mut mul = 100i64;
        for &ch in frac.iter().take(3) {
            millis += i64::from(ch - b'0') * mul;
            mul /= 10;
        }
    }

    let mut tz_offset_secs: i64 = 0;
    if idx < b.len() {
        match b[idx] {
            b'Z' | b'z' => {}
            b'+' | b'-' => {
                let sign = if b[idx] == b'+' { 1i64 } else { -1i64 };
                let rest = s.get(idx + 1..)?;
                let (oh, om) = if let Some((h, m)) = rest.split_once(':') {
                    (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?)
                } else if rest.len() == 4 {
                    (
                        rest.get(0..2)?.parse::<i64>().ok()?,
                        rest.get(2..4)?.parse::<i64>().ok()?,
                    )
                } else if rest.len() == 2 {
                    (rest.parse::<i64>().ok()?, 0)
                } else {
                    return None;
                };
                tz_offset_secs = sign * (oh * 3600 + om * 60);
            }
            _ => {}
        }
    }

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second - tz_offset_secs;
    let total_ms = secs.checked_mul(1000)?.checked_add(millis)?;
    u64::try_from(total_ms).ok()
}

/// Howard Hinnant's civil date to Unix day count (inverse of `money::civil_from_days`).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}
