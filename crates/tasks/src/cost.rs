//! Per-task model-call cost rollup and outlier flagging.
//!
//! Attribution rule:
//! - (a) Every session that held a checkout of the task (from `task_events`
//!   `checkout` rows plus the current `task.checkout`).
//! - (b) Every child session spawned by an attributed checkout session while
//!   that session held the checkout (inclusive `[start_ms, end_ms]`), plus all
//!   transitive descendants of such children.
//!
//! All queries against `tasks.sqlite` and `agent::store::Store` are batched
//! per read call (no N+1 per task or per session), and `AgentCostProvider`
//! reads directly from `agent::store::Store`'s read pool without messaging the
//! `Agents` actor (avoiding mailbox deadlocks).

use std::collections::{HashMap, HashSet, VecDeque};

use crate::store::{CheckoutLifecycleEvent, Store};
use crate::types::{Checkout, Owner, Task, TaskCost, TaskCostFlag, TaskId};

/// Minimum number of same-owner `done` peers with non-null cost required to emit `cost_flag`.
const MIN_DONE_PEERS: usize = 3;

/// Ratio threshold (`metric > FLAG_MULTIPLIER * median`) above which `cost_flag` is set.
const FLAG_MULTIPLIER: f64 = 5.0;

/// Metric basis name reported in [`TaskCostFlag::basis`].
pub const COST_FLAG_BASIS: &str = "tokens";

/// Aggregated model-call usage for a single session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionUsage {
    /// Non-`not_dispatched` model calls owned by this session.
    pub calls: u64,
    /// Sum of `input_tokens` across those calls.
    pub input_tokens: u64,
    /// Sum of `output_tokens` across those calls.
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
    /// Per-session model-call usage for queried checkout sessions and their descendants.
    pub usage: HashMap<String, SessionUsage>,
}

/// Read-only seam for task cost rollups: resolves session descendants and
/// per-session `model_calls` totals in one batch.
#[async_trait::async_trait]
pub trait CostProvider: Send + Sync {
    /// Fetch descendants and per-session token/call totals for all `sessions` in one batch.
    async fn snapshot(&self, sessions: &[String]) -> anyhow::Result<SessionCostSnapshot>;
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
    async fn snapshot(&self, sessions: &[String]) -> anyhow::Result<SessionCostSnapshot> {
        let snap = self.store.session_cost_rollup_snapshot(sessions).await?;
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
        Ok(SessionCostSnapshot { descendants, usage })
    }
}

/// One interval `[start_ms, end_ms]` during which `session` held a checkout of a task.
#[derive(Clone, Debug, PartialEq, Eq)]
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
pub fn extract_checkout_windows(
    events: &[CheckoutLifecycleEvent],
    current_checkout: Option<&Checkout>,
    created_ms: u64,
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
                    {
                        windows.push(CheckoutWindow {
                            session,
                            start_ms: created_ms.min(e.at_ms),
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
        windows.push(CheckoutWindow {
            session: c.session.clone(),
            start_ms: created_ms,
            end_ms: if c.orphaned {
                Some(c.progress_at_ms.max(created_ms))
            } else {
                None
            },
        });
    }

    windows
}

/// Compute [`TaskCost`] for one task given its checkout windows and the batched session snapshot.
pub fn compute_task_cost(
    windows: &[CheckoutWindow],
    children_by_parent: &HashMap<&str, Vec<&ChildSession>>,
    usage: &HashMap<String, SessionUsage>,
) -> Option<TaskCost> {
    if windows.is_empty() {
        return None;
    }

    let mut windows_by_session: HashMap<&str, Vec<&CheckoutWindow>> = HashMap::new();
    for w in windows {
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

    for sid in checkout_sessions.iter().chain(child_sessions.iter()) {
        if let Some(u) = usage.get(*sid) {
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

    let ratio = ((metric / median) * 10.0).round() / 10.0;
    Some(TaskCostFlag {
        ratio,
        median,
        basis: COST_FLAG_BASIS.to_owned(),
    })
}

/// Populate `cost` and `cost_flag` on every task in `tasks` using batched queries against
/// `store` (`tasks.sqlite`) and `provider` (`sessions.sqlite`).
pub async fn enrich_tasks(
    store: &Store,
    provider: &dyn CostProvider,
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

    let done_peers = store.done_tasks_for_owners(&owners).await?;

    struct TaskMeta<'a> {
        checkout: Option<&'a Checkout>,
        created_ms: u64,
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
                    created_ms: t.created_ms,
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
                    created_ms: p.created_ms,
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
    let mut all_sessions: Vec<String> = Vec::new();
    let mut seen_sessions: HashSet<String> = HashSet::new();

    for id in &all_ids {
        let Some(meta) = meta_by_id.get(id) else {
            continue;
        };
        let events = events_by_task.get(id).map(Vec::as_slice).unwrap_or(&[]);
        let windows =
            extract_checkout_windows(events, meta.checkout, meta.created_ms, meta.updated_ms);
        for w in &windows {
            if seen_sessions.insert(w.session.clone()) {
                all_sessions.push(w.session.clone());
            }
        }
        windows_by_task.insert(id, windows);
    }

    if all_sessions.is_empty() {
        for t in tasks.iter_mut() {
            t.cost = None;
            t.cost_flag = None;
        }
        return Ok(());
    }

    let snapshot = provider.snapshot(&all_sessions).await?;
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
        let cost = compute_task_cost(windows, &children_by_parent, &snapshot.usage);
        costs_by_task.insert(id, cost);
    }

    let mut done_tokens_by_owner: HashMap<&Owner, Vec<(TaskId, u64)>> = HashMap::new();
    for p in &done_peers {
        if let Some(Some(cost)) = costs_by_task.get(&p.id) {
            let total = cost.input_tokens.saturating_add(cost.output_tokens);
            done_tokens_by_owner
                .entry(&p.owner)
                .or_default()
                .push((p.id.clone(), total));
        }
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

    use crate::cost::{
        AgentCostProvider, ChildSession, CostProvider, SessionCostSnapshot, SessionUsage,
    };
    use crate::ledger::TaskListQuery;
    use crate::ledger::tests::rig;
    use crate::types::{TaskCost, TaskCostFlag, TaskFilter, TaskState};

    #[derive(Default)]
    struct MemCostProvider {
        descendants: Vec<ChildSession>,
        usage: HashMap<String, SessionUsage>,
    }

    #[async_trait::async_trait]
    impl CostProvider for MemCostProvider {
        async fn snapshot(&self, sessions: &[String]) -> anyhow::Result<SessionCostSnapshot> {
            let mut wanted: std::collections::HashSet<&str> =
                sessions.iter().map(String::as_str).collect();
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
            let usage = self
                .usage
                .iter()
                .filter(|(k, _)| wanted.contains(k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            Ok(SessionCostSnapshot { descendants, usage })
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

        // End checkout right now, then wait briefly so `late_child_sid` is created strictly after.
        let close_ms = platform::time::now_ms();
        r.clock.store(close_ms, std::sync::atomic::Ordering::SeqCst);
        r.set_state(&t.id, TaskState::Review, "agent:ops")
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;

        // Late child created after checkout closed: must NOT be attributed.
        agent_store
            .create_session(late_child_sid, "m", Some(parent_sid), Some("late"), None)
            .await
            .unwrap();

        // Record settled calls on parent, child, grandchild, late_child, plus a not_dispatched call.
        for (sid, inp, out) in [
            (parent_sid, 100u32, 50u32),
            (child_sid, 200, 75),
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
        // A not_dispatched call on parent must be ignored.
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
}
