//! Per-task model-call cost rollup and outlier flagging.
//!
//! Attribution rule:
//! - (a) Every session that held a checkout of the task (from `task_events`
//!   `checkout` rows plus the current `task.checkout`), windowed to the
//!   inclusive `[start_ms, end_ms]` spans during which that session held the
//!   task's checkout.
//! - (b) Every child session spawned by an attributed checkout session while
//!   that session held the checkout (inclusive `[start_ms, end_ms]`), plus all
//!   transitive descendants of such children (whole-session totals). Note: if a
//!   single session holds two checkouts simultaneously, a child spawned during
//!   the overlap is attributed to both tasks. A session appearing as both a
//!   checkout session and a descendant of another checkout session of the same
//!   task counts once (via its checkout windows).
//!
//! All queries against `tasks.sqlite` and `agent::store::Store` are batched
//! per read call (no N+1 per task or per session), and `AgentCostProvider`
//! reads directly from `agent::store::Store`'s read pool without messaging the
//! `Agents` actor (avoiding mailbox deadlocks).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use crate::store::{CheckoutLifecycleEvent, Store};
use crate::types::{Checkout, Owner, Task, TaskCost, TaskCostFlag, TaskId};

/// Minimum number of same-owner `done` peers with non-null cost required to emit `cost_flag`.
const MIN_DONE_PEERS: usize = 3;

/// Ratio threshold (`metric > FLAG_MULTIPLIER * median`) above which `cost_flag` is set.
const FLAG_MULTIPLIER: f64 = 5.0;

/// Metric basis name reported in [`TaskCostFlag::basis`].
pub const COST_FLAG_BASIS: &str = "tokens";

/// TTL (ms) for cached per-owner `done` peer token totals; done-state transitions
/// also invalidate immediately.
const DONE_PEER_CACHE_TTL_MS: u64 = 60_000;

/// Minimum interval (ms) between cost-rollup failure warnings for the same owner.
const ERROR_LOG_INTERVAL_MS: u64 = 60_000;

/// Aggregated model-call usage for a single session or checkout window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionUsage {
    /// Non-`not_dispatched` model calls (counts settled, failed, pending, and unresolved rows).
    pub calls: u64,
    /// Sum of `input_tokens` across those calls (excluding cache tokens).
    pub input_tokens: u64,
    /// Sum of `output_tokens` across those calls (excluding cache tokens).
    pub output_tokens: u64,
}

/// One descendant link in the session tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildSession {
    /// Child session id.
    pub id: String,
    /// Direct parent session id.
    pub parent_id: String,
    /// Spawn timestamp (epoch ms), from `sessions.created_at` (or earliest `model_calls.created_at`
    /// fallback if tombstoned). `None` if unknown.
    pub created_at_ms: Option<u64>,
}

/// Batched session-tree and model-call snapshot returned by [`CostProvider`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionCostSnapshot {
    /// Direct and transitive descendants of the queried checkout sessions.
    pub descendants: Vec<ChildSession>,
    /// Whole-session model-call usage for descendant sessions.
    pub usage: HashMap<String, SessionUsage>,
    /// Window-scoped model-call usage for each queried checkout window.
    pub window_usage: HashMap<CheckoutWindow, SessionUsage>,
}

/// Read-only seam for task cost rollups: resolves session descendants,
/// whole-session descendant totals, and window-scoped checkout-session totals
/// in one batch.
#[async_trait::async_trait]
pub trait CostProvider: Send + Sync {
    /// Fetch descendants, descendant whole-session totals, and windowed totals
    /// for all checkout `windows` in one batch.
    async fn snapshot(&self, windows: &[CheckoutWindow]) -> anyhow::Result<SessionCostSnapshot>;
}

/// Production [`CostProvider`] backed directly by `agent::store::Store`'s read pool.
#[derive(Clone)]
pub struct AgentCostProvider {
    store: agent::store::Store,
}

impl AgentCostProvider {
    /// Wrap a cloneable handle to `sessions.sqlite`.
    pub fn new(store: agent::store::Store) -> Self {
        Self { store }
    }
}

#[async_trait::async_trait]
impl CostProvider for AgentCostProvider {
    async fn snapshot(&self, windows: &[CheckoutWindow]) -> anyhow::Result<SessionCostSnapshot> {
        let req: Vec<agent::store::accounting::SessionCostWindow> = windows
            .iter()
            .map(|w| agent::store::accounting::SessionCostWindow {
                session: w.session.clone(),
                start_ms: w.start_ms,
                end_ms: w.end_ms,
            })
            .collect();
        let snap = self.store.session_cost_rollup_snapshot(&req).await?;
        let descendants = snap
            .descendants
            .into_iter()
            .map(|d| ChildSession {
                id: d.id,
                parent_id: d.parent_id,
                created_at_ms: d.created_at_ms,
            })
            .collect();
        let usage = snap
            .usage
            .into_iter()
            .map(|(k, v)| {
                (
                    k,
                    SessionUsage {
                        calls: v.calls,
                        input_tokens: v.input_tokens,
                        output_tokens: v.output_tokens,
                    },
                )
            })
            .collect();
        let window_usage = snap
            .window_usage
            .into_iter()
            .map(|(w, v)| {
                (
                    CheckoutWindow {
                        session: w.session,
                        start_ms: w.start_ms,
                        end_ms: w.end_ms,
                    },
                    SessionUsage {
                        calls: v.calls,
                        input_tokens: v.input_tokens,
                        output_tokens: v.output_tokens,
                    },
                )
            })
            .collect();
        Ok(SessionCostSnapshot {
            descendants,
            usage,
            window_usage,
        })
    }
}

/// Per-`Ledger` cache of same-owner `done` peer token totals (bounded to the
/// latest [`crate::store::DONE_PEER_CAP`] peers per owner, invalidated on done
/// transitions and refreshed after [`DONE_PEER_CACHE_TTL_MS`]) plus per-owner
/// error-log rate-limiting timestamps.
#[derive(Default)]
pub struct CostCache {
    done_peers: HashMap<Owner, (u64, Vec<(TaskId, u64)>)>,
    last_error_log_ms: HashMap<Owner, u64>,
}

impl CostCache {
    /// Return cached done-peer `(task_id, total_tokens)` for `owner` if still fresh.
    pub fn get_done_peers(&self, owner: &Owner, now_ms: u64) -> Option<Vec<(TaskId, u64)>> {
        let (at_ms, peers) = self.done_peers.get(owner)?;
        if now_ms.saturating_sub(*at_ms) < DONE_PEER_CACHE_TTL_MS {
            Some(peers.clone())
        } else {
            None
        }
    }

    /// Store computed done-peer `(task_id, total_tokens)` for `owner`.
    pub fn put_done_peers(&mut self, owner: Owner, now_ms: u64, peers: Vec<(TaskId, u64)>) {
        self.done_peers.insert(owner, (now_ms, peers));
    }

    /// Drop cached done-peer totals for `owner`.
    pub fn invalidate_owner(&mut self, owner: &Owner) {
        self.done_peers.remove(owner);
    }

    /// Drop all cached done-peer totals.
    pub fn clear_peers(&mut self) {
        self.done_peers.clear();
    }

    /// Return `true` at most once per owner per minute (`ERROR_LOG_INTERVAL_MS`).
    pub fn should_log_error(&mut self, owner: &Owner, now_ms: u64) -> bool {
        if let Some(&prev_ms) = self.last_error_log_ms.get(owner)
            && now_ms.saturating_sub(prev_ms) < ERROR_LOG_INTERVAL_MS
        {
            return false;
        }
        self.last_error_log_ms.insert(owner.clone(), now_ms);
        true
    }
}

/// One interval `[start_ms, end_ms]` during which `session` held a checkout of a task.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CheckoutWindow {
    /// Session id that held the checkout.
    pub session: String,
    /// Inclusive start timestamp (ms since epoch).
    pub start_ms: u64,
    /// Inclusive end timestamp (ms since epoch); `None` if still actively held.
    pub end_ms: Option<u64>,
}

impl CheckoutWindow {
    fn contains_optional(&self, ts_ms: Option<u64>) -> bool {
        match ts_ms {
            Some(ts) => ts >= self.start_ms && self.end_ms.is_none_or(|end| ts <= end),
            None => true,
        }
    }
}

/// Merge overlapping or touching checkout windows belonging to the same session
/// so per-window call sums never double-count calls at shared boundaries.
pub fn merge_checkout_windows(mut windows: Vec<CheckoutWindow>) -> Vec<CheckoutWindow> {
    if windows.len() <= 1 {
        return windows;
    }
    windows.sort_by(|a, b| {
        a.session
            .cmp(&b.session)
            .then_with(|| a.start_ms.cmp(&b.start_ms))
    });
    let mut merged: Vec<CheckoutWindow> = Vec::with_capacity(windows.len());
    for w in windows {
        if let Some(prev) = merged.last_mut()
            && prev.session == w.session
            && prev.end_ms.is_none_or(|end| w.start_ms <= end)
        {
            prev.end_ms = match (prev.end_ms, w.end_ms) {
                (None, _) | (_, None) => None,
                (Some(a), Some(b)) => Some(a.max(b)),
            };
        } else {
            merged.push(w);
        }
    }
    merged
}

fn extract_checkout_session(event_session: Option<&str>, after: Option<&str>) -> Option<String> {
    if let Some(s) = event_session.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_owned());
    }
    let after = after?;
    let head = after.split('@').next().map(str::trim)?;
    if head.is_empty() {
        None
    } else {
        Some(head.to_owned())
    }
}

/// Reconstruct every checkout interval for one task from its checkout-lifecycle events
/// plus its current `checkout` field.
///
/// Fallback windows (an orphan event with no preceding open checkout, or a
/// `current_checkout` with no matching lifecycle window) start at the earliest
/// positive timestamp actually observed for that checkout (an event carrying
/// that session or `Checkout::progress_at_ms`), never the task's `created_ms`.
/// If no positive timestamp is visible, the fallback window is excluded.
pub fn extract_checkout_windows(
    events: &[CheckoutLifecycleEvent],
    current_checkout: Option<&Checkout>,
    updated_ms: u64,
) -> Vec<CheckoutWindow> {
    let mut windows = Vec::new();
    let mut active: Option<(String, u64)> = None;

    for e in events {
        match e.field.as_str() {
            "checkout" => {
                let orphaned = e
                    .after
                    .as_deref()
                    .is_some_and(|a| a.ends_with("(orphaned)"));
                if orphaned {
                    if let Some((session, start_ms)) = active.take() {
                        windows.push(CheckoutWindow {
                            session,
                            start_ms,
                            end_ms: Some(e.at_ms),
                        });
                    } else if let Some(session) =
                        extract_checkout_session(e.session.as_deref(), e.after.as_deref())
                        && e.at_ms > 0
                    {
                        windows.push(CheckoutWindow {
                            session,
                            start_ms: e.at_ms,
                            end_ms: Some(e.at_ms),
                        });
                    }
                } else {
                    if let Some((session, start_ms)) = active.take() {
                        windows.push(CheckoutWindow {
                            session,
                            start_ms,
                            end_ms: Some(e.at_ms),
                        });
                    }
                    if let Some(session) =
                        extract_checkout_session(e.session.as_deref(), e.after.as_deref())
                    {
                        active = Some((session, e.at_ms));
                    }
                }
            }
            "state" => {
                if e.before.as_deref() == Some("doing")
                    && e.after.as_deref() != Some("doing")
                    && let Some((session, start_ms)) = active.take()
                {
                    windows.push(CheckoutWindow {
                        session,
                        start_ms,
                        end_ms: Some(e.at_ms),
                    });
                }
            }
            "owner" => {
                if let Some((session, start_ms)) = active.take() {
                    windows.push(CheckoutWindow {
                        session,
                        start_ms,
                        end_ms: Some(e.at_ms),
                    });
                }
            }
            _ => {}
        }
    }

    if let Some((session, start_ms)) = active.take() {
        let still_held = current_checkout.is_some_and(|c| c.session == session && !c.orphaned);
        windows.push(CheckoutWindow {
            session,
            start_ms,
            end_ms: if still_held {
                None
            } else {
                Some(updated_ms.max(start_ms))
            },
        });
    }

    if let Some(c) = current_checkout
        && !c.session.trim().is_empty()
        && !windows.iter().any(|w| w.session == c.session)
    {
        let earliest_event_ms = events
            .iter()
            .filter(|e| e.session.as_deref() == Some(c.session.as_str()) && e.at_ms > 0)
            .map(|e| e.at_ms)
            .min();
        let checkout_ms = (c.progress_at_ms > 0).then_some(c.progress_at_ms);
        let start_ms = match (earliest_event_ms, checkout_ms) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        if let Some(start_ms) = start_ms {
            windows.push(CheckoutWindow {
                session: c.session.clone(),
                start_ms,
                end_ms: if c.orphaned {
                    Some(c.progress_at_ms.max(start_ms))
                } else {
                    None
                },
            });
        }
    }

    merge_checkout_windows(windows)
}

/// Compute [`TaskCost`] for one task given its checkout windows and the batched session snapshot.
///
/// Checkout sessions are summed over their merged checkout windows (`window_usage`);
/// child sessions spawned in-window and their transitive descendants are summed
/// whole-session (`descendant_usage`). A session that appears in both roles counts
/// once (as a checkout session).
pub fn compute_task_cost(
    windows: &[CheckoutWindow],
    children_by_parent: &HashMap<&str, Vec<&ChildSession>>,
    descendant_usage: &HashMap<String, SessionUsage>,
    window_usage: &HashMap<CheckoutWindow, SessionUsage>,
) -> Option<TaskCost> {
    if windows.is_empty() {
        return None;
    }

    let merged = merge_checkout_windows(windows.to_vec());
    let mut windows_by_session: HashMap<&str, Vec<&CheckoutWindow>> = HashMap::new();
    for w in &merged {
        windows_by_session
            .entry(w.session.as_str())
            .or_default()
            .push(w);
    }

    let checkout_sessions: HashSet<&str> = windows_by_session.keys().copied().collect();
    let mut child_sessions: HashSet<&str> = HashSet::new();
    let mut queue: VecDeque<&str> = VecDeque::new();

    for (session, s_windows) in &windows_by_session {
        if let Some(kids) = children_by_parent.get(session) {
            for kid in kids {
                if s_windows
                    .iter()
                    .any(|w| w.contains_optional(kid.created_at_ms))
                {
                    queue.push_back(kid.id.as_str());
                }
            }
        }
    }

    while let Some(cid) = queue.pop_front() {
        if !checkout_sessions.contains(cid)
            && child_sessions.insert(cid)
            && let Some(grandkids) = children_by_parent.get(cid)
        {
            for gk in grandkids {
                queue.push_back(gk.id.as_str());
            }
        }
    }

    let mut calls: u64 = 0;
    let mut input_tokens: u64 = 0;
    let mut output_tokens: u64 = 0;

    for w in &merged {
        if let Some(u) = window_usage.get(w) {
            calls = calls.saturating_add(u.calls);
            input_tokens = input_tokens.saturating_add(u.input_tokens);
            output_tokens = output_tokens.saturating_add(u.output_tokens);
        }
    }
    for sid in &child_sessions {
        if let Some(u) = descendant_usage.get(*sid) {
            calls = calls.saturating_add(u.calls);
            input_tokens = input_tokens.saturating_add(u.input_tokens);
            output_tokens = output_tokens.saturating_add(u.output_tokens);
        }
    }

    Some(TaskCost {
        calls,
        input_tokens,
        output_tokens,
        children: child_sessions.len() as u64,
        sessions: (checkout_sessions.len() + child_sessions.len()) as u64,
    })
}

/// Compute [`TaskCostFlag`] for `task_id` against same-owner `done` peers `(peer_id, total_tokens)`.
/// Excludes `task_id` from its own median; requires at least [`MIN_DONE_PEERS`] peers.
pub fn compute_cost_flag(
    task_id: &TaskId,
    cost: Option<&TaskCost>,
    owner_done_peers: Option<&[(TaskId, u64)]>,
) -> Option<TaskCostFlag> {
    let cost = cost?;
    let peers = owner_done_peers?;

    let mut peer_tokens: Vec<u64> = peers
        .iter()
        .filter(|(pid, _)| pid != task_id)
        .map(|(_, tok)| *tok)
        .collect();
    if peer_tokens.len() < MIN_DONE_PEERS {
        return None;
    }

    peer_tokens.sort_unstable();
    let n = peer_tokens.len();
    let median = if n % 2 == 1 {
        peer_tokens[n / 2] as f64
    } else {
        (peer_tokens[n / 2 - 1] as f64 + peer_tokens[n / 2] as f64) / 2.0
    };
    if median <= 0.0 {
        return None;
    }

    let metric = cost.input_tokens.saturating_add(cost.output_tokens) as f64;
    if metric <= FLAG_MULTIPLIER * median {
        return None;
    }

    let ratio = (((metric * 10.0) / median).ceil() / 10.0).max(FLAG_MULTIPLIER + 0.1);
    Some(TaskCostFlag {
        ratio,
        median,
        basis: COST_FLAG_BASIS.to_owned(),
    })
}

/// Populate `cost` and `cost_flag` on every task in `tasks` using batched queries against
/// `store` (`tasks.sqlite`) and `provider` (`sessions.sqlite`), without caching.
pub async fn enrich_tasks(
    store: &Store,
    provider: &dyn CostProvider,
    tasks: &mut [Task],
) -> anyhow::Result<()> {
    enrich_tasks_inner(store, provider, None, tasks).await
}

/// Populate `cost` and `cost_flag` on every task in `tasks`, reusing cached per-owner
/// done-peer token totals from `cache` when fresh (`now_ms`).
pub async fn enrich_tasks_cached(
    store: &Store,
    provider: &dyn CostProvider,
    cache: &Mutex<CostCache>,
    now_ms: u64,
    tasks: &mut [Task],
) -> anyhow::Result<()> {
    enrich_tasks_inner(store, provider, Some((cache, now_ms)), tasks).await
}

async fn enrich_tasks_inner(
    store: &Store,
    provider: &dyn CostProvider,
    cache: Option<(&Mutex<CostCache>, u64)>,
    tasks: &mut [Task],
) -> anyhow::Result<()> {
    if tasks.is_empty() {
        return Ok(());
    }

    let mut owners: Vec<Owner> = Vec::new();
    let mut seen_owners: HashSet<Owner> = HashSet::new();
    for t in tasks.iter() {
        if seen_owners.insert(t.owner.clone()) {
            owners.push(t.owner.clone());
        }
    }

    let mut cached_peers: HashMap<Owner, Vec<(TaskId, u64)>> = HashMap::new();
    let mut uncached_owners: Vec<Owner> = Vec::new();
    if let Some((cache_mu, now_ms)) = cache {
        let guard = cache_mu.lock().unwrap_or_else(|e| e.into_inner());
        for owner in &owners {
            if let Some(peers) = guard.get_done_peers(owner, now_ms) {
                cached_peers.insert(owner.clone(), peers);
            } else {
                uncached_owners.push(owner.clone());
            }
        }
    } else {
        uncached_owners = owners.clone();
    }

    let done_peers = if uncached_owners.is_empty() {
        Vec::new()
    } else {
        store.done_tasks_for_owners(&uncached_owners).await?
    };

    struct TaskMeta<'a> {
        checkout: Option<&'a Checkout>,
        updated_ms: u64,
    }
    let mut meta_by_id: HashMap<&TaskId, TaskMeta<'_>> =
        HashMap::with_capacity(tasks.len() + done_peers.len());
    let mut all_ids: Vec<TaskId> = Vec::with_capacity(tasks.len() + done_peers.len());

    for t in tasks.iter() {
        if meta_by_id
            .insert(
                &t.id,
                TaskMeta {
                    checkout: t.checkout.as_ref(),
                    updated_ms: t.updated_ms,
                },
            )
            .is_none()
        {
            all_ids.push(t.id.clone());
        }
    }
    for p in &done_peers {
        if meta_by_id
            .insert(
                &p.id,
                TaskMeta {
                    checkout: p.checkout.as_ref(),
                    updated_ms: p.updated_ms,
                },
            )
            .is_none()
        {
            all_ids.push(p.id.clone());
        }
    }

    let events_by_task = store.checkout_lifecycle_events(&all_ids).await?;

    let mut windows_by_task: HashMap<&TaskId, Vec<CheckoutWindow>> =
        HashMap::with_capacity(all_ids.len());
    let mut all_windows: Vec<CheckoutWindow> = Vec::new();
    let mut seen_windows: HashSet<CheckoutWindow> = HashSet::new();

    for id in &all_ids {
        let Some(meta) = meta_by_id.get(id) else {
            continue;
        };
        let events = events_by_task.get(id).map(Vec::as_slice).unwrap_or(&[]);
        let windows = extract_checkout_windows(events, meta.checkout, meta.updated_ms);
        for w in &windows {
            if seen_windows.insert(w.clone()) {
                all_windows.push(w.clone());
            }
        }
        windows_by_task.insert(id, windows);
    }

    let snapshot = if all_windows.is_empty() {
        SessionCostSnapshot::default()
    } else {
        provider.snapshot(&all_windows).await?
    };

    let mut children_by_parent: HashMap<&str, Vec<&ChildSession>> = HashMap::new();
    for child in &snapshot.descendants {
        children_by_parent
            .entry(child.parent_id.as_str())
            .or_default()
            .push(child);
    }

    let mut costs_by_task: HashMap<&TaskId, Option<TaskCost>> =
        HashMap::with_capacity(all_ids.len());
    for id in &all_ids {
        let windows = windows_by_task.get(id).map(Vec::as_slice).unwrap_or(&[]);
        let cost = compute_task_cost(
            windows,
            &children_by_parent,
            &snapshot.usage,
            &snapshot.window_usage,
        );
        costs_by_task.insert(id, cost);
    }

    let mut done_tokens_by_owner: HashMap<Owner, Vec<(TaskId, u64)>> = cached_peers;
    if !uncached_owners.is_empty() {
        let mut computed: HashMap<Owner, Vec<(TaskId, u64)>> = uncached_owners
            .iter()
            .map(|o| (o.clone(), Vec::new()))
            .collect();
        for p in &done_peers {
            if let Some(Some(cost)) = costs_by_task.get(&p.id) {
                let total = cost.input_tokens.saturating_add(cost.output_tokens);
                computed
                    .entry(p.owner.clone())
                    .or_default()
                    .push((p.id.clone(), total));
            }
        }
        if let Some((cache_mu, now_ms)) = cache {
            let mut guard = cache_mu.lock().unwrap_or_else(|e| e.into_inner());
            for (owner, peers) in &computed {
                guard.put_done_peers(owner.clone(), now_ms, peers.clone());
            }
        }
        done_tokens_by_owner.extend(computed);
    }

    for t in tasks.iter_mut() {
        let cost = costs_by_task.get(&t.id).cloned().flatten();
        let flag = compute_cost_flag(
            &t.id,
            cost.as_ref(),
            done_tokens_by_owner.get(&t.owner).map(Vec::as_slice),
        );
        t.cost = cost;
        t.cost_flag = flag;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::cost::{
        AgentCostProvider, CheckoutWindow, ChildSession, CostCache, CostProvider,
        SessionCostSnapshot, SessionUsage, compute_task_cost, extract_checkout_windows,
    };
    use crate::ledger::TaskListQuery;
    use crate::ledger::tests::rig;
    use crate::store::CheckoutLifecycleEvent;
    use crate::types::{
        Checkout, Owner, TaskCost, TaskCostFlag, TaskCreate, TaskEvent, TaskFilter, TaskPatch,
        TaskState, WakeReason,
    };

    #[derive(Default)]
    struct MemCostProvider {
        descendants: Vec<ChildSession>,
        usage: HashMap<String, SessionUsage>,
        window_usage: HashMap<CheckoutWindow, SessionUsage>,
        fail: Option<String>,
        snapshot_calls: AtomicUsize,
        last_window_count: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl CostProvider for MemCostProvider {
        async fn snapshot(
            &self,
            windows: &[CheckoutWindow],
        ) -> anyhow::Result<SessionCostSnapshot> {
            self.snapshot_calls.fetch_add(1, Ordering::SeqCst);
            self.last_window_count
                .store(windows.len(), Ordering::SeqCst);
            if let Some(err) = &self.fail {
                anyhow::bail!("{err}");
            }
            let mut wanted: std::collections::HashSet<&str> =
                windows.iter().map(|w| w.session.as_str()).collect();
            let mut descendants = Vec::new();
            loop {
                let before = wanted.len();
                for c in &self.descendants {
                    if wanted.contains(c.parent_id.as_str()) && wanted.insert(c.id.as_str()) {
                        descendants.push(c.clone());
                    }
                }
                if wanted.len() == before {
                    break;
                }
            }
            let desc_ids: std::collections::HashSet<&str> =
                descendants.iter().map(|d| d.id.as_str()).collect();
            let usage = self
                .usage
                .iter()
                .filter(|(k, _)| desc_ids.contains(k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let mut window_usage = HashMap::new();
            for w in windows {
                if let Some(u) = self
                    .window_usage
                    .get(w)
                    .or_else(|| self.usage.get(&w.session))
                {
                    window_usage.insert(w.clone(), u.clone());
                }
            }
            Ok(SessionCostSnapshot {
                descendants,
                usage,
                window_usage,
            })
        }
    }

    async fn finish_task_with_tokens(
        r: &mut crate::ledger::tests::Rig,
        owner: &str,
        session: &str,
        calls: u64,
        input_tokens: u64,
        output_tokens: u64,
        provider: &mut MemCostProvider,
    ) -> crate::Task {
        let t = r.task(owner).await;
        r.tick(100);
        r.ledger.checkout(&t.id, session, owner).await.unwrap();
        r.tick(100);
        r.set_state(&t.id, TaskState::Review, owner).await.unwrap();
        r.tick(100);
        r.set_state(&t.id, TaskState::Done, "user").await.unwrap();
        provider.usage.insert(
            session.to_owned(),
            SessionUsage {
                calls,
                input_tokens,
                output_tokens,
            },
        );
        t
    }

    #[tokio::test]
    async fn cost_rollup_sums_checkout_and_two_children_on_get_and_list() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        let start_ms = r.clock.load(std::sync::atomic::Ordering::SeqCst);
        r.ledger
            .checkout(&t.id, "s-checkout", "agent:ops")
            .await
            .unwrap();
        r.tick(500);
        r.set_state(&t.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        let end_ms = r.clock.load(std::sync::atomic::Ordering::SeqCst);

        let mut provider = MemCostProvider::default();
        provider.descendants.push(ChildSession {
            id: "s-child-1".into(),
            parent_id: "s-checkout".into(),
            created_at_ms: Some(start_ms + 100),
        });
        provider.descendants.push(ChildSession {
            id: "s-child-2".into(),
            parent_id: "s-checkout".into(),
            created_at_ms: Some(start_ms + 300),
        });
        // Spawned after checkout ended: must NOT be attributed to this task.
        provider.descendants.push(ChildSession {
            id: "s-child-after".into(),
            parent_id: "s-checkout".into(),
            created_at_ms: Some(end_ms + 100),
        });
        provider.usage.insert(
            "s-checkout".into(),
            SessionUsage {
                calls: 2,
                input_tokens: 100,
                output_tokens: 50,
            },
        );
        provider.usage.insert(
            "s-child-1".into(),
            SessionUsage {
                calls: 3,
                input_tokens: 200,
                output_tokens: 80,
            },
        );
        provider.usage.insert(
            "s-child-2".into(),
            SessionUsage {
                calls: 1,
                input_tokens: 40,
                output_tokens: 20,
            },
        );
        provider.usage.insert(
            "s-child-after".into(),
            SessionUsage {
                calls: 9,
                input_tokens: 9000,
                output_tokens: 9000,
            },
        );
        r.ledger.cost = Some(Arc::new(provider));

        let expected = Some(TaskCost {
            calls: 6,
            input_tokens: 340,
            output_tokens: 150,
            children: 2,
            sessions: 3,
        });

        let got = r.ledger.get(&t.id).await.unwrap();
        assert_eq!(got.cost, expected);
        assert_eq!(got.cost_flag, None);

        let listed = r.ledger.list(&TaskFilter::default()).await.unwrap();
        let row = listed.iter().find(|x| x.id == t.id).unwrap();
        assert_eq!(row.cost, expected);
        assert_eq!(row.cost_flag, None);

        let page = r
            .ledger
            .list_visible(
                &TaskListQuery {
                    limit: 50,
                    ..Default::default()
                },
                "user",
            )
            .await
            .unwrap();
        let vis = page.tasks.iter().find(|x| x.id == t.id).unwrap();
        assert_eq!(vis.cost, expected);
        assert_eq!(vis.cost_flag, None);
    }

    #[tokio::test]
    async fn cost_rollup_sums_three_checkout_sessions_across_episodes() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;

        r.ledger
            .checkout(&t.id, "s-ep1", "agent:ops")
            .await
            .unwrap();
        r.tick(100);
        r.set_state(&t.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        r.tick(100);
        r.set_state(&t.id, TaskState::Todo, "user").await.unwrap();
        r.tick(100);
        r.ledger
            .checkout(&t.id, "s-ep2", "agent:ops")
            .await
            .unwrap();
        r.tick(100);
        r.set_state(&t.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        r.tick(100);
        r.set_state(&t.id, TaskState::Todo, "user").await.unwrap();
        r.tick(100);
        r.ledger
            .checkout(&t.id, "s-ep3", "agent:ops")
            .await
            .unwrap();

        let mut provider = MemCostProvider::default();
        provider.usage.insert(
            "s-ep1".into(),
            SessionUsage {
                calls: 1,
                input_tokens: 10,
                output_tokens: 5,
            },
        );
        provider.usage.insert(
            "s-ep2".into(),
            SessionUsage {
                calls: 2,
                input_tokens: 20,
                output_tokens: 15,
            },
        );
        provider.usage.insert(
            "s-ep3".into(),
            SessionUsage {
                calls: 4,
                input_tokens: 70,
                output_tokens: 30,
            },
        );
        r.ledger.cost = Some(Arc::new(provider));

        let expected = Some(TaskCost {
            calls: 7,
            input_tokens: 100,
            output_tokens: 50,
            children: 0,
            sessions: 3,
        });

        assert_eq!(r.ledger.get(&t.id).await.unwrap().cost, expected);
        let listed = r.ledger.list(&TaskFilter::default()).await.unwrap();
        assert_eq!(listed[0].cost, expected);
    }

    #[tokio::test]
    async fn cost_flag_set_above_five_times_done_peer_median() {
        let mut r = rig().await;
        let mut provider = MemCostProvider::default();

        // 3 done peers for agent:ops with 100 tokens each (60 in + 40 out).
        finish_task_with_tokens(&mut r, "agent:ops", "s-p1", 1, 60, 40, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-p2", 1, 50, 50, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-p3", 1, 70, 30, &mut provider).await;

        // Task at 6x (600 tokens) -> flagged: ratio 6.0, median 100.0, basis "tokens".
        let high =
            finish_task_with_tokens(&mut r, "agent:ops", "s-high", 5, 400, 200, &mut provider)
                .await;

        // Task at 5.1x (510 tokens) -> flagged: ratio 5.1, median 100.0, basis "tokens".
        let barely_over = r.task("agent:ops").await;
        r.tick(100);
        r.ledger
            .checkout(&barely_over.id, "s-510", "agent:ops")
            .await
            .unwrap();
        provider.usage.insert(
            "s-510".into(),
            SessionUsage {
                calls: 3,
                input_tokens: 310,
                output_tokens: 200,
            },
        );

        // Task at exact 5.0x (500 tokens) -> NOT flagged (must be strictly > 5x).
        let exact_five = r.task("agent:ops").await;
        r.tick(100);
        r.ledger
            .checkout(&exact_five.id, "s-500", "agent:ops")
            .await
            .unwrap();
        provider.usage.insert(
            "s-500".into(),
            SessionUsage {
                calls: 2,
                input_tokens: 300,
                output_tokens: 200,
            },
        );

        r.ledger.cost = Some(Arc::new(provider));

        // Done task `high` excludes itself from its own median -> peers are [100, 100, 100].
        let got_high = r.ledger.get(&high.id).await.unwrap();
        assert_eq!(
            got_high.cost_flag,
            Some(TaskCostFlag {
                ratio: 6.0,
                median: 100.0,
                basis: "tokens".into(),
            })
        );

        // Open task `barely_over`: done peers are [100, 100, 100, 600] -> median = (100+100)/2 = 100.0.
        let got_510 = r.ledger.get(&barely_over.id).await.unwrap();
        assert_eq!(
            got_510.cost_flag,
            Some(TaskCostFlag {
                ratio: 5.1,
                median: 100.0,
                basis: "tokens".into(),
            })
        );

        let got_500 = r.ledger.get(&exact_five.id).await.unwrap();
        assert_eq!(got_500.cost_flag, None);

        // Same flags appear via list path.
        let listed = r.ledger.list(&TaskFilter::default()).await.unwrap();
        assert_eq!(
            listed.iter().find(|x| x.id == high.id).unwrap().cost_flag,
            Some(TaskCostFlag {
                ratio: 6.0,
                median: 100.0,
                basis: "tokens".into(),
            })
        );
        assert_eq!(
            listed
                .iter()
                .find(|x| x.id == exact_five.id)
                .unwrap()
                .cost_flag,
            None
        );
    }

    #[tokio::test]
    async fn cost_flag_absent_at_two_times_median() {
        let mut r = rig().await;
        let mut provider = MemCostProvider::default();

        finish_task_with_tokens(&mut r, "agent:ops", "s-p1", 1, 60, 40, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-p2", 1, 60, 40, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-p3", 1, 60, 40, &mut provider).await;

        let target = r.task("agent:ops").await;
        r.tick(100);
        r.ledger
            .checkout(&target.id, "s-2x", "agent:ops")
            .await
            .unwrap();
        provider.usage.insert(
            "s-2x".into(),
            SessionUsage {
                calls: 2,
                input_tokens: 120,
                output_tokens: 80,
            },
        );
        r.ledger.cost = Some(Arc::new(provider));

        let got = r.ledger.get(&target.id).await.unwrap();
        assert_eq!(
            got.cost,
            Some(TaskCost {
                calls: 2,
                input_tokens: 120,
                output_tokens: 80,
                children: 0,
                sessions: 1,
            })
        );
        assert_eq!(got.cost_flag, None);
    }

    #[tokio::test]
    async fn cost_flag_absent_with_fewer_than_three_done_peers() {
        let mut r = rig().await;
        let mut provider = MemCostProvider::default();

        // Only 2 done peers with non-null cost for agent:ops.
        finish_task_with_tokens(&mut r, "agent:ops", "s-p1", 1, 60, 40, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-p2", 1, 60, 40, &mut provider).await;

        // A 3rd done peer for agent:ops with NO attributed session (cost == null) must NOT count.
        let unattributed_done = r.task("agent:ops").await;
        r.set_state(&unattributed_done.id, TaskState::Done, "user")
            .await
            .unwrap();

        // A done peer owned by a DIFFERENT owner must NOT count.
        finish_task_with_tokens(&mut r, "agent:lead", "s-lead-1", 1, 60, 40, &mut provider).await;

        // Expensive done task for agent:ops (600 tokens) — excluding itself leaves only 2 peers.
        let expensive =
            finish_task_with_tokens(&mut r, "agent:ops", "s-exp", 6, 400, 200, &mut provider).await;

        r.ledger.cost = Some(Arc::new(provider));

        let got = r.ledger.get(&expensive.id).await.unwrap();
        assert!(got.cost.is_some());
        assert_eq!(got.cost_flag, None);
    }

    #[tokio::test]
    async fn unattributed_task_has_null_cost_and_cost_flag() {
        let mut r = rig().await;
        let mut provider = MemCostProvider::default();

        finish_task_with_tokens(&mut r, "agent:ops", "s-p1", 1, 60, 40, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-p2", 1, 60, 40, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-p3", 1, 60, 40, &mut provider).await;

        let fresh = r.task("agent:ops").await;
        r.ledger.cost = Some(Arc::new(provider));

        let got = r.ledger.get(&fresh.id).await.unwrap();
        assert_eq!(got.cost, None);
        assert_eq!(got.cost_flag, None);

        let json = serde_json::to_value(&got).unwrap();
        assert_eq!(json.get("cost"), Some(&serde_json::Value::Null));
        assert_eq!(json.get("cost_flag"), Some(&serde_json::Value::Null));
    }

    #[tokio::test]
    async fn agent_cost_provider_rolls_up_real_agent_store_sessions_and_descendants() {
        let agent_store = agent::store::Store::open_memory().await.unwrap();
        let parent_sid = runtime::SessionId::new();
        let child_sid = runtime::SessionId::new();
        let grandchild_sid = runtime::SessionId::new();
        let late_child_sid = runtime::SessionId::new();

        // Create parent session before checkout.
        agent_store
            .create_session(parent_sid, "m", None, None, None)
            .await
            .unwrap();

        let now_ms = platform::time::now_ms();
        let mut r = rig().await;
        r.clock.store(
            now_ms.saturating_sub(1_000),
            std::sync::atomic::Ordering::SeqCst,
        );
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, &parent_sid.to_string(), "agent:ops")
            .await
            .unwrap();

        // Spawn child + grandchild while checkout is held.
        agent_store
            .create_session(child_sid, "m", Some(parent_sid), Some("child"), None)
            .await
            .unwrap();
        agent_store
            .create_session(
                grandchild_sid,
                "m",
                Some(child_sid),
                Some("grandchild"),
                None,
            )
            .await
            .unwrap();

        // Record settled call on parent WHILE checkout is open, plus a not_dispatched call.
        let parent_call = agent_store
            .reserve_call(
                parent_sid,
                &format!("req-{parent_sid}"),
                1,
                None,
                agent::cost::CallKind::Round,
                Some("anthropic"),
                Some("claude"),
            )
            .await
            .unwrap();
        agent_store
            .settle_call(
                &parent_call,
                agent::cost::CallStatus::Settled,
                agent::cost::CostObservation {
                    input_tokens: Some(100),
                    output_tokens: Some(50),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let skipped = agent_store
            .reserve_call(
                parent_sid,
                "req-skipped",
                1,
                None,
                agent::cost::CallKind::Round,
                Some("anthropic"),
                Some("claude"),
            )
            .await
            .unwrap();
        agent_store
            .mark_not_dispatched(&skipped, "local cancel")
            .await
            .unwrap();

        // End checkout after parent's in-window call, then wait briefly so late child and
        // post-checkout parent calls land strictly after the window.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let close_ms = platform::time::now_ms();
        r.clock.store(close_ms, std::sync::atomic::Ordering::SeqCst);
        r.set_state(&t.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;

        // Post-checkout call on parent: must NOT be attributed to this task's closed window.
        let late_parent = agent_store
            .reserve_call(
                parent_sid,
                "req-parent-after",
                1,
                None,
                agent::cost::CallKind::Round,
                Some("anthropic"),
                Some("claude"),
            )
            .await
            .unwrap();
        agent_store
            .settle_call(
                &late_parent,
                agent::cost::CallStatus::Settled,
                agent::cost::CostObservation {
                    input_tokens: Some(8888),
                    output_tokens: Some(7777),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        // Late child created after checkout closed: must NOT be attributed.
        agent_store
            .create_session(late_child_sid, "m", Some(parent_sid), Some("late"), None)
            .await
            .unwrap();

        // Record settled calls on child, grandchild, and late_child (descendants stay whole-session).
        for (sid, inp, out) in [
            (child_sid, 200u32, 75u32),
            (grandchild_sid, 50, 25),
            (late_child_sid, 9999, 9999),
        ] {
            let call = agent_store
                .reserve_call(
                    sid,
                    &format!("req-{sid}"),
                    1,
                    None,
                    agent::cost::CallKind::Round,
                    Some("anthropic"),
                    Some("claude"),
                )
                .await
                .unwrap();
            agent_store
                .settle_call(
                    &call,
                    agent::cost::CallStatus::Settled,
                    agent::cost::CostObservation {
                        input_tokens: Some(inp),
                        output_tokens: Some(out),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }

        r.ledger.cost = Some(Arc::new(AgentCostProvider::new(agent_store)));

        let got = r.ledger.get(&t.id).await.unwrap();
        assert_eq!(
            got.cost,
            Some(TaskCost {
                calls: 3,
                input_tokens: 350,
                output_tokens: 150,
                children: 2,
                sessions: 3,
            })
        );
    }

    async fn record_settled_call(
        store: &agent::store::Store,
        sid: runtime::SessionId,
        req: &str,
        inp: u32,
        out: u32,
    ) {
        let call = store
            .reserve_call(
                sid,
                req,
                1,
                None,
                agent::cost::CallKind::Round,
                Some("anthropic"),
                Some("claude"),
            )
            .await
            .unwrap();
        store
            .settle_call(
                &call,
                agent::cost::CallStatus::Settled,
                agent::cost::CostObservation {
                    input_tokens: Some(inp),
                    output_tokens: Some(out),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn one_session_windows_two_tasks_and_enables_cost_flag() {
        let agent_store = agent::store::Store::open_memory().await.unwrap();
        let desk_sid = runtime::SessionId::new();
        agent_store
            .create_session(desk_sid, "m", None, None, None)
            .await
            .unwrap();
        let desk_str = desk_sid.to_string();

        let mut r = rig().await;

        // Same desk session completes 3 done peers (100 tokens each in its own window).
        for i in 0..3 {
            let start = platform::time::now_ms();
            r.clock.store(start, Ordering::SeqCst);
            let peer = r.task("agent:ops").await;
            r.ledger
                .checkout(&peer.id, &desk_str, "agent:ops")
                .await
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(3)).await;
            record_settled_call(&agent_store, desk_sid, &format!("peer-{i}"), 60, 40).await;
            tokio::time::sleep(std::time::Duration::from_millis(3)).await;
            r.clock.store(platform::time::now_ms(), Ordering::SeqCst);
            r.set_state(&peer.id, TaskState::Review, "agent:ops")
                .await
                .unwrap();
            r.set_state(&peer.id, TaskState::Done, "user")
                .await
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        // Desk session checks out task A: 1 call of 120 in + 80 out = 200 tokens (2x median -> no flag).
        r.clock.store(platform::time::now_ms(), Ordering::SeqCst);
        let task_a = r.task("agent:ops").await;
        r.ledger
            .checkout(&task_a.id, &desk_str, "agent:ops")
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        record_settled_call(&agent_store, desk_sid, "a-call", 120, 80).await;
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        r.clock.store(platform::time::now_ms(), Ordering::SeqCst);
        r.set_state(&task_a.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;

        // Call strictly outside both A and B's checkout windows: must not count for either.
        record_settled_call(&agent_store, desk_sid, "outside-between", 9000, 900).await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;

        // Desk session checks out task B: 2 calls totalling 500 in + 100 out = 600 tokens (6x median -> flagged).
        r.clock.store(platform::time::now_ms(), Ordering::SeqCst);
        let task_b = r.task("agent:ops").await;
        r.ledger
            .checkout(&task_b.id, &desk_str, "agent:ops")
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        record_settled_call(&agent_store, desk_sid, "b-call-1", 350, 50).await;
        record_settled_call(&agent_store, desk_sid, "b-call-2", 150, 50).await;
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        r.clock.store(platform::time::now_ms(), Ordering::SeqCst);
        r.set_state(&task_b.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;

        // Another outside call after B closed.
        record_settled_call(&agent_store, desk_sid, "outside-after", 7000, 700).await;

        r.ledger.cost = Some(Arc::new(AgentCostProvider::new(agent_store)));

        let expected_a = Some(TaskCost {
            calls: 1,
            input_tokens: 120,
            output_tokens: 80,
            children: 0,
            sessions: 1,
        });
        let expected_b = Some(TaskCost {
            calls: 2,
            input_tokens: 500,
            output_tokens: 100,
            children: 0,
            sessions: 1,
        });
        let expected_b_flag = Some(TaskCostFlag {
            ratio: 6.0,
            median: 100.0,
            basis: "tokens".into(),
        });

        // Assert on get().
        let got_a = r.ledger.get(&task_a.id).await.unwrap();
        assert_eq!(got_a.cost, expected_a);
        assert_eq!(got_a.cost_flag, None);

        let got_b = r.ledger.get(&task_b.id).await.unwrap();
        assert_eq!(got_b.cost, expected_b);
        assert_eq!(got_b.cost_flag, expected_b_flag);

        // Assert on list().
        let listed = r.ledger.list(&TaskFilter::default()).await.unwrap();
        let row_a = listed.iter().find(|x| x.id == task_a.id).unwrap();
        assert_eq!(row_a.cost, expected_a);
        assert_eq!(row_a.cost_flag, None);
        let row_b = listed.iter().find(|x| x.id == task_b.id).unwrap();
        assert_eq!(row_b.cost, expected_b);
        assert_eq!(row_b.cost_flag, expected_b_flag);

        // A session that is both a checkout session and a descendant of another checkout
        // session of the same task counts once (via its checkout window, not double-counted).
        let w_parent = CheckoutWindow {
            session: "s-parent".into(),
            start_ms: 100,
            end_ms: Some(300),
        };
        let w_dual = CheckoutWindow {
            session: "s-dual".into(),
            start_ms: 200,
            end_ms: Some(400),
        };
        let dual_child = ChildSession {
            id: "s-dual".into(),
            parent_id: "s-parent".into(),
            created_at_ms: Some(150),
        };
        let mut children_by_parent: HashMap<&str, Vec<&ChildSession>> = HashMap::new();
        children_by_parent.insert("s-parent", vec![&dual_child]);
        let mut desc_usage = HashMap::new();
        desc_usage.insert(
            "s-dual".into(),
            SessionUsage {
                calls: 99,
                input_tokens: 9999,
                output_tokens: 9999,
            },
        );
        let mut win_usage = HashMap::new();
        win_usage.insert(
            w_parent.clone(),
            SessionUsage {
                calls: 1,
                input_tokens: 10,
                output_tokens: 5,
            },
        );
        win_usage.insert(
            w_dual.clone(),
            SessionUsage {
                calls: 2,
                input_tokens: 20,
                output_tokens: 10,
            },
        );
        let dual_cost = compute_task_cost(
            &[w_parent, w_dual],
            &children_by_parent,
            &desc_usage,
            &win_usage,
        );
        assert_eq!(
            dual_cost,
            Some(TaskCost {
                calls: 3,
                input_tokens: 30,
                output_tokens: 15,
                children: 0,
                sessions: 2,
            })
        );
    }

    #[tokio::test]
    async fn done_peer_cache_hits_and_invalidates_on_done_transition() {
        let mut r = rig().await;
        let mut provider = MemCostProvider::default();

        finish_task_with_tokens(&mut r, "agent:ops", "s-p1", 1, 60, 40, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-p2", 1, 60, 40, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-p3", 1, 60, 40, &mut provider).await;

        let target = r.task("agent:ops").await;
        r.tick(100);
        r.ledger
            .checkout(&target.id, "s-target", "agent:ops")
            .await
            .unwrap();
        provider.usage.insert(
            "s-target".into(),
            SessionUsage {
                calls: 5,
                input_tokens: 400,
                output_tokens: 200,
            },
        );
        provider.usage.insert(
            "s-p4".into(),
            SessionUsage {
                calls: 5,
                input_tokens: 800,
                output_tokens: 200,
            },
        );
        provider.usage.insert(
            "s-p5".into(),
            SessionUsage {
                calls: 5,
                input_tokens: 800,
                output_tokens: 200,
            },
        );
        provider.usage.insert(
            "s-p6".into(),
            SessionUsage {
                calls: 5,
                input_tokens: 800,
                output_tokens: 200,
            },
        );

        let provider = Arc::new(provider);
        r.ledger.cost = Some(provider.clone());

        // First get: cache miss -> queries target + 3 done peers = 4 windows.
        let got1 = r.ledger.get(&target.id).await.unwrap();
        assert_eq!(
            got1.cost_flag,
            Some(TaskCostFlag {
                ratio: 6.0,
                median: 100.0,
                basis: "tokens".into(),
            })
        );
        assert_eq!(provider.last_window_count.load(Ordering::SeqCst), 4);

        // Second get within TTL: cache hit -> queries ONLY target (1 window), flag still computed.
        let got2 = r.ledger.get(&target.id).await.unwrap();
        assert_eq!(got2.cost_flag, got1.cost_flag);
        assert_eq!(provider.last_window_count.load(Ordering::SeqCst), 1);

        // Finishing three high-cost peer tasks invalidates the cache on each done transition;
        // the mutation reply itself recomputes the new peer set (6 done peers on the 3rd),
        // moving the median from 100 to 550.
        let mut last_done_id = None;
        for sid in ["s-p4", "s-p5", "s-p6"] {
            let p = r.task("agent:ops").await;
            r.tick(100);
            r.ledger.checkout(&p.id, sid, "agent:ops").await.unwrap();
            r.tick(100);
            r.set_state(&p.id, TaskState::Review, "agent:ops")
                .await
                .unwrap();
            r.tick(100);
            r.set_state(&p.id, TaskState::Done, "user").await.unwrap();
            last_done_id = Some(p.id);
        }
        // The 3rd done transition invalidated and refreshed all 6 done peers.
        assert_eq!(provider.last_window_count.load(Ordering::SeqCst), 6);

        // Next get hits the freshly populated cache (only target = 1 window) and clears the flag.
        let got3 = r.ledger.get(&target.id).await.unwrap();
        assert_eq!(got3.cost_flag, None);
        assert_eq!(provider.last_window_count.load(Ordering::SeqCst), 1);

        // Reopening one done peer invalidates the cache again (5 remaining done peers + reopened target = 6).
        r.tick(100);
        r.set_state(last_done_id.as_ref().unwrap(), TaskState::Todo, "user")
            .await
            .unwrap();
        assert_eq!(provider.last_window_count.load(Ordering::SeqCst), 6);
        let got4 = r.ledger.get(&target.id).await.unwrap();
        assert_eq!(
            got4.cost_flag,
            Some(TaskCostFlag {
                ratio: 6.0,
                median: 100.0,
                basis: "tokens".into(),
            })
        );
        assert_eq!(provider.last_window_count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn done_peer_cap_limits_peers_to_latest_fifty() {
        let mut r = rig().await;
        let mut provider = MemCostProvider::default();

        // 5 old done tasks with 10_000 tokens each (pushed out by the 50-peer cap).
        for i in 0..5 {
            finish_task_with_tokens(
                &mut r,
                "agent:ops",
                &format!("s-old-{i}"),
                5,
                6000,
                4000,
                &mut provider,
            )
            .await;
        }
        // 50 newer done tasks with 100 tokens each -> capped peer set is all 50 at 100.
        for i in 0..50 {
            finish_task_with_tokens(
                &mut r,
                "agent:ops",
                &format!("s-new-{i}"),
                1,
                60,
                40,
                &mut provider,
            )
            .await;
        }

        let target = r.task("agent:ops").await;
        r.tick(100);
        r.ledger
            .checkout(&target.id, "s-cap-target", "agent:ops")
            .await
            .unwrap();
        provider.usage.insert(
            "s-cap-target".into(),
            SessionUsage {
                calls: 6,
                input_tokens: 400,
                output_tokens: 200,
            },
        );
        let provider = Arc::new(provider);
        r.ledger.cost = Some(provider.clone());

        let got = r.ledger.get(&target.id).await.unwrap();
        assert_eq!(
            got.cost_flag,
            Some(TaskCostFlag {
                ratio: 6.0,
                median: 100.0,
                basis: "tokens".into(),
            })
        );
        // 1 target + at most 50 capped done peers = 51 windows (not 56).
        assert_eq!(provider.last_window_count.load(Ordering::SeqCst), 51);
    }

    #[tokio::test]
    async fn cost_rollup_populated_on_children_and_mutation_reply() {
        let mut r = rig().await;
        let mut provider = MemCostProvider::default();

        finish_task_with_tokens(&mut r, "agent:ops", "s-p1", 1, 60, 40, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-p2", 1, 60, 40, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-p3", 1, 60, 40, &mut provider).await;

        let parent = r.task("agent:ops").await;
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
        r.tick(100);
        r.ledger
            .checkout(&child.id, "s-child-work", "agent:ops")
            .await
            .unwrap();
        provider.usage.insert(
            "s-child-work".into(),
            SessionUsage {
                calls: 4,
                input_tokens: 450,
                output_tokens: 150,
            },
        );
        r.ledger.cost = Some(Arc::new(provider));

        let expected_cost = Some(TaskCost {
            calls: 4,
            input_tokens: 450,
            output_tokens: 150,
            children: 0,
            sessions: 1,
        });
        let expected_flag = Some(TaskCostFlag {
            ratio: 6.0,
            median: 100.0,
            basis: "tokens".into(),
        });

        // children() returns populated cost and cost_flag.
        let kids = r.ledger.children(&parent.id).await.unwrap();
        assert_eq!(kids.len(), 1);
        assert_eq!(kids[0].cost, expected_cost);
        assert_eq!(kids[0].cost_flag, expected_flag);

        // Mutation reply (task_update) returns populated cost and cost_flag.
        let updated = r
            .ledger
            .update(
                &child.id,
                TaskPatch {
                    title: Some("child renamed".into()),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(updated.cost, expected_cost);
        assert_eq!(updated.cost_flag, expected_flag);
    }

    #[tokio::test]
    async fn cost_flag_even_n_median_and_self_exclusion_discriminating() {
        // Part 1: even-n median [100, 200, 300, 400] -> 250.0.
        // At 1500 tokens: median 250 -> 6.0x (flagged); lower middle 200 -> 7.5x;
        // upper middle 300 -> 5.0x (not flagged).
        let mut r = rig().await;
        let mut provider = MemCostProvider::default();

        finish_task_with_tokens(&mut r, "agent:ops", "s-100", 1, 60, 40, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-200", 1, 120, 80, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-300", 1, 180, 120, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-400", 1, 240, 160, &mut provider).await;

        let target = r.task("agent:ops").await;
        r.tick(100);
        r.ledger
            .checkout(&target.id, "s-1500", "agent:ops")
            .await
            .unwrap();
        provider.usage.insert(
            "s-1500".into(),
            SessionUsage {
                calls: 5,
                input_tokens: 1000,
                output_tokens: 500,
            },
        );
        r.ledger.cost = Some(Arc::new(provider));

        let got = r.ledger.get(&target.id).await.unwrap();
        assert_eq!(
            got.cost_flag,
            Some(TaskCostFlag {
                ratio: 6.0,
                median: 250.0,
                basis: "tokens".into(),
            })
        );

        // Part 2: self-exclusion discriminating case.
        // Peers [100, 100, 500] + done self at 1000:
        // - Excluding self: median([100, 100, 500]) = 100.0 -> 1000 > 500 -> flagged 10.0x.
        // - Including self: median([100, 100, 500, 1000]) = 300.0 -> 1000 <= 1500 -> None.
        let mut r2 = rig().await;
        let mut p2 = MemCostProvider::default();
        finish_task_with_tokens(&mut r2, "agent:ops", "s-a", 1, 60, 40, &mut p2).await;
        finish_task_with_tokens(&mut r2, "agent:ops", "s-b", 1, 60, 40, &mut p2).await;
        finish_task_with_tokens(&mut r2, "agent:ops", "s-c", 2, 300, 200, &mut p2).await;
        let done_self =
            finish_task_with_tokens(&mut r2, "agent:ops", "s-self", 4, 700, 300, &mut p2).await;
        r2.ledger.cost = Some(Arc::new(p2));

        let got_self = r2.ledger.get(&done_self.id).await.unwrap();
        assert_eq!(
            got_self.cost_flag,
            Some(TaskCostFlag {
                ratio: 10.0,
                median: 100.0,
                basis: "tokens".into(),
            })
        );
    }

    #[tokio::test]
    async fn cost_flag_ratio_ceils_above_five_point_zero() {
        let mut r = rig().await;
        let mut provider = MemCostProvider::default();

        finish_task_with_tokens(&mut r, "agent:ops", "s-p1", 1, 60, 40, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-p2", 1, 60, 40, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-p3", 1, 60, 40, &mut provider).await;

        let t504 = r.task("agent:ops").await;
        r.tick(100);
        r.ledger
            .checkout(&t504.id, "s-504", "agent:ops")
            .await
            .unwrap();
        provider.usage.insert(
            "s-504".into(),
            SessionUsage {
                calls: 2,
                input_tokens: 304,
                output_tokens: 200,
            },
        );

        let t501 = r.task("agent:ops").await;
        r.tick(100);
        r.ledger
            .checkout(&t501.id, "s-501", "agent:ops")
            .await
            .unwrap();
        provider.usage.insert(
            "s-501".into(),
            SessionUsage {
                calls: 2,
                input_tokens: 301,
                output_tokens: 200,
            },
        );

        let t570 = r.task("agent:ops").await;
        r.tick(100);
        r.ledger
            .checkout(&t570.id, "s-570", "agent:ops")
            .await
            .unwrap();
        provider.usage.insert(
            "s-570".into(),
            SessionUsage {
                calls: 2,
                input_tokens: 370,
                output_tokens: 200,
            },
        );

        r.ledger.cost = Some(Arc::new(provider));

        assert_eq!(
            r.ledger.get(&t504.id).await.unwrap().cost_flag,
            Some(TaskCostFlag {
                ratio: 5.1,
                median: 100.0,
                basis: "tokens".into(),
            })
        );
        assert_eq!(
            r.ledger.get(&t501.id).await.unwrap().cost_flag,
            Some(TaskCostFlag {
                ratio: 5.1,
                median: 100.0,
                basis: "tokens".into(),
            })
        );
        assert_eq!(
            r.ledger.get(&t570.id).await.unwrap().cost_flag,
            Some(TaskCostFlag {
                ratio: 5.7,
                median: 100.0,
                basis: "tokens".into(),
            })
        );
    }

    #[tokio::test]
    async fn cost_provider_error_keeps_null_and_rate_limits_logs_per_owner() {
        let mut r = rig().await;
        let t = r.task("agent:ops").await;
        r.ledger
            .checkout(&t.id, "s-err", "agent:ops")
            .await
            .unwrap();

        let provider = MemCostProvider {
            fail: Some("simulated sqlite busy".into()),
            ..Default::default()
        };
        r.ledger.cost = Some(Arc::new(provider));

        let got = r.ledger.get(&t.id).await.unwrap();
        assert_eq!(got.cost, None);
        assert_eq!(got.cost_flag, None);

        // Rate-limiter logs at most once per owner per minute.
        let mut cache = CostCache::default();
        let ops = Owner::Agent("ops".into());
        let lead = Owner::Agent("lead".into());
        assert!(cache.should_log_error(&ops, 10_000));
        assert!(!cache.should_log_error(&ops, 10_000 + 30_000));
        assert!(!cache.should_log_error(&ops, 10_000 + 59_999));
        assert!(cache.should_log_error(&lead, 10_000 + 30_000));
        assert!(cache.should_log_error(&ops, 10_000 + 60_000));
    }

    #[tokio::test]
    async fn cost_overlapping_checkouts_double_count_pinned() {
        let agent_store = agent::store::Store::open_memory().await.unwrap();
        let desk_sid = runtime::SessionId::new();
        agent_store
            .create_session(desk_sid, "m", None, None, None)
            .await
            .unwrap();
        let desk_str = desk_sid.to_string();

        let mut r = rig().await;

        r.clock.store(platform::time::now_ms(), Ordering::SeqCst);
        let task_a = r.task("agent:ops").await;
        r.ledger
            .checkout(&task_a.id, &desk_str, "agent:ops")
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        r.clock.store(platform::time::now_ms(), Ordering::SeqCst);
        let task_b = r.task("agent:ops").await;
        r.ledger
            .checkout(&task_b.id, &desk_str, "agent:ops")
            .await
            .unwrap();

        // One call while `desk_sid` holds both `doing` checkouts simultaneously.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        record_settled_call(&agent_store, desk_sid, "overlap-call", 120, 80).await;

        r.ledger.cost = Some(Arc::new(AgentCostProvider::new(agent_store)));

        let expected = Some(TaskCost {
            calls: 1,
            input_tokens: 120,
            output_tokens: 80,
            children: 0,
            sessions: 1,
        });

        // Pinned contract: the call inside both overlapping windows lands on both tasks.
        assert_eq!(r.ledger.get(&task_a.id).await.unwrap().cost, expected);
        assert_eq!(r.ledger.get(&task_b.id).await.unwrap().cost, expected);

        let listed = r.ledger.list(&TaskFilter::default()).await.unwrap();
        assert_eq!(
            listed.iter().find(|x| x.id == task_a.id).unwrap().cost,
            expected
        );
        assert_eq!(
            listed.iter().find(|x| x.id == task_b.id).unwrap().cost,
            expected
        );
    }

    #[tokio::test]
    async fn done_peer_cache_invalidates_on_close_for_schedule() {
        let mut r = rig().await;
        let mut provider = MemCostProvider::default();

        // Start with 2 done peers (< 3, so cost_flag is None).
        finish_task_with_tokens(&mut r, "agent:ops", "s-p1", 1, 60, 40, &mut provider).await;
        finish_task_with_tokens(&mut r, "agent:ops", "s-p2", 1, 60, 40, &mut provider).await;

        // Open schedule task checked out by s-sched (100 tokens); closing it via
        // `close_for_schedule` brings done peers to 3 and relies solely on `save_inner`
        // to invalidate the cost cache.
        let sched = r
            .ledger
            .create_for_schedule("nightly", 1_000, "ops", "check", None)
            .await
            .unwrap();
        r.tick(100);
        r.ledger
            .checkout(&sched.id, "s-sched", "agent:ops")
            .await
            .unwrap();
        provider.usage.insert(
            "s-sched".into(),
            SessionUsage {
                calls: 1,
                input_tokens: 60,
                output_tokens: 40,
            },
        );

        let target = r.task("agent:ops").await;
        r.tick(100);
        r.ledger
            .checkout(&target.id, "s-target", "agent:ops")
            .await
            .unwrap();
        provider.usage.insert(
            "s-target".into(),
            SessionUsage {
                calls: 5,
                input_tokens: 400,
                output_tokens: 200,
            },
        );

        let provider = Arc::new(provider);
        r.ledger.cost = Some(provider.clone());

        // Populate cache: target + 2 done peers = 3 windows, flag still None.
        let got1 = r.ledger.get(&target.id).await.unwrap();
        assert_eq!(got1.cost_flag, None);
        assert_eq!(provider.last_window_count.load(Ordering::SeqCst), 3);

        // Second read within TTL hits cache: only target = 1 window.
        let got2 = r.ledger.get(&target.id).await.unwrap();
        assert_eq!(got2.cost_flag, None);
        assert_eq!(provider.last_window_count.load(Ordering::SeqCst), 1);

        // Close the schedule task via the schedule close path (still well within TTL).
        r.tick(100);
        r.ledger
            .close_for_schedule("nightly", "until passed")
            .await
            .unwrap();

        // Next read must miss the cache (target + 3 done peers = 4 windows) and flag target.
        let got3 = r.ledger.get(&target.id).await.unwrap();
        assert_eq!(provider.last_window_count.load(Ordering::SeqCst), 4);
        assert_eq!(
            got3.cost_flag,
            Some(TaskCostFlag {
                ratio: 6.0,
                median: 100.0,
                basis: "tokens".into(),
            })
        );
    }

    #[tokio::test]
    async fn cost_fallback_window_excludes_calls_before_checkout() {
        let agent_store = agent::store::Store::open_memory().await.unwrap();
        let desk_sid = runtime::SessionId::new();
        agent_store
            .create_session(desk_sid, "m", None, None, None)
            .await
            .unwrap();
        let desk_str = desk_sid.to_string();

        let mut r = rig().await;
        let created_ms = platform::time::now_ms();
        r.clock.store(created_ms, Ordering::SeqCst);

        // Task 1: checkout present on row, no `checkout` event in `task_events`.
        let t_no_events = r.task("agent:ops").await;
        // Task 2: lone orphan `checkout` event with no preceding open window.
        let t_orphan = r.task("agent:ops").await;

        // Desk call AFTER created_ms, BEFORE checkout / orphan event: must NOT count on either.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        record_settled_call(&agent_store, desk_sid, "pre-checkout", 900, 100).await;

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let checkout_ms = platform::time::now_ms();
        r.clock.store(checkout_ms, Ordering::SeqCst);

        let mut row = r.ledger.store.get(&t_no_events.id).await.unwrap().unwrap();
        row.state = TaskState::Doing;
        row.checkout = Some(Checkout {
            session: desk_str.clone(),
            engine: "e1".into(),
            epoch: 1,
            progress_at_ms: checkout_ms,
            orphaned: false,
            taken: false,
        });
        row.updated_ms = checkout_ms;
        r.ledger.store.put(&row).await.unwrap();

        r.ledger
            .store
            .add_event(
                &t_orphan.id,
                &TaskEvent {
                    at_ms: checkout_ms,
                    actor: "system".into(),
                    session: None,
                    field: "checkout".into(),
                    before: None,
                    after: Some(format!("{desk_str}@e1#1 (orphaned)")),
                },
            )
            .await
            .unwrap();

        // Desk call AFTER checkout_ms: counted for `t_no_events` (still open), not `t_orphan` (ended at checkout_ms).
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        record_settled_call(&agent_store, desk_sid, "post-checkout", 120, 80).await;

        r.ledger.cost = Some(Arc::new(AgentCostProvider::new(agent_store)));

        let got_no_events = r.ledger.get(&t_no_events.id).await.unwrap();
        assert_eq!(
            got_no_events.cost,
            Some(TaskCost {
                calls: 1,
                input_tokens: 120,
                output_tokens: 80,
                children: 0,
                sessions: 1,
            })
        );

        let got_orphan = r.ledger.get(&t_orphan.id).await.unwrap();
        assert_eq!(
            got_orphan.cost,
            Some(TaskCost {
                calls: 0,
                input_tokens: 0,
                output_tokens: 0,
                children: 0,
                sessions: 1,
            })
        );

        // Direct unit checks on `extract_checkout_windows` fallback boundaries:
        // 1. Orphan event with no open window starts at the orphan event's own `at_ms`.
        let orphan_only = vec![CheckoutLifecycleEvent {
            at_ms: 5_000,
            session: None,
            field: "checkout".into(),
            before: None,
            after: Some("s1@e1#1 (orphaned)".into()),
        }];
        assert_eq!(
            extract_checkout_windows(&orphan_only, None, 6_000),
            vec![CheckoutWindow {
                session: "s1".into(),
                start_ms: 5_000,
                end_ms: Some(5_000),
            }]
        );

        // 2. Checkout with no visible timestamp (progress_at_ms == 0, no events) is excluded.
        let zero_checkout = Checkout {
            session: "s1".into(),
            engine: "e1".into(),
            epoch: 1,
            progress_at_ms: 0,
            orphaned: false,
            taken: false,
        };
        assert_eq!(
            extract_checkout_windows(&[], Some(&zero_checkout), 6_000),
            vec![]
        );

        // 3. Orphan event with at_ms == 0 is excluded.
        let zero_orphan = vec![CheckoutLifecycleEvent {
            at_ms: 0,
            session: None,
            field: "checkout".into(),
            before: None,
            after: Some("s1@e1#1 (orphaned)".into()),
        }];
        assert_eq!(extract_checkout_windows(&zero_orphan, None, 6_000), vec![]);

        // 4. Fallback checkout uses the earliest visible event timestamp for that session if earlier than progress_at_ms.
        let state_event = vec![CheckoutLifecycleEvent {
            at_ms: 4_000,
            session: Some("s1".into()),
            field: "state".into(),
            before: Some("todo".into()),
            after: Some("doing".into()),
        }];
        let later_progress = Checkout {
            session: "s1".into(),
            engine: "e1".into(),
            epoch: 1,
            progress_at_ms: 6_000,
            orphaned: false,
            taken: false,
        };
        assert_eq!(
            extract_checkout_windows(&state_event, Some(&later_progress), 7_000),
            vec![CheckoutWindow {
                session: "s1".into(),
                start_ms: 4_000,
                end_ms: None,
            }]
        );
    }
}
