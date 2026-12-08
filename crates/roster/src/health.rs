//! Engine-built team health counters and anomaly wake detection for manager desks.
//!
//! Tracks trailing 60-minute per-agent counters (spawns, model calls, tokens,
//! tool errors, consecutive identical tool calls per session) alongside live
//! children and stale `doing` tasks (no progress note or event for >= 3 hours).
//! Threshold breaches raise a single `anomaly` wake on the agent's manager's
//! desk and dedupe per `(agent, rule)` until the counter stays below threshold
//! for a full 60-minute window (`WINDOW_MS`).

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use agent::LiveChildInfo;
use runtime::SessionId;
use serde::{Deserialize, Serialize};
use tasks::StaleDoingTask;

use crate::config::TeamHealthConfig;
use crate::desk::Shared;
use crate::limits::{WINDOW_MS, child_belongs_to_agent};
use crate::types::AgentName;

/// Deterministic anomaly rule checked per managed agent.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum AnomalyRule {
    /// Trailing-hour subagent spawns `>= threshold`.
    Spawns,
    /// Current live subagent children `>= threshold`.
    LiveChildren,
    /// Trailing-hour provider model calls `>= threshold`.
    ModelCalls,
    /// Trailing-hour total tokens (input + output) `>= threshold`.
    Tokens,
    /// Trailing-hour tool error results `>= threshold`.
    ToolErrors,
    /// `doing` tasks with no progress note or event for >= `stale_doing_secs` `>= threshold`.
    StaleDoing,
    /// Consecutive identical `(tool_name, args_hash)` calls in one session `>= threshold`.
    RepeatedCalls,
}

impl AnomalyRule {
    /// Canonical wire name for the rule.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Spawns => "spawns",
            Self::LiveChildren => "live_children",
            Self::ModelCalls => "model_calls",
            Self::Tokens => "tokens",
            Self::ToolErrors => "tool_errors",
            Self::StaleDoing => "stale_doing",
            Self::RepeatedCalls => "repeated_calls",
        }
    }
}

/// One active anomaly reported in [`AgentHealth::anomalies`] and carried by manager wakes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct HealthAnomaly {
    /// Which rule breached.
    pub rule: AnomalyRule,
    /// Observed counter value.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub value: u64,
    /// Configured threshold that was reached or exceeded.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub threshold: u64,
    /// Contributing session ids (deduplicated, sorted).
    pub sessions: Vec<String>,
    /// Epoch ms when this breach episode began.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub since_ms: u64,
}

/// Trailing-hour counters and active anomalies for one agent that reports to a manager.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AgentHealth {
    /// Agent name.
    pub agent: String,
    /// Manager name (`reports_to`).
    pub manager: String,
    /// Trailing-hour `spawn_subagent` count.
    pub spawns: u32,
    /// Current live subagent children across this agent's sessions.
    pub live_children: u32,
    /// Trailing-hour provider model call count.
    pub model_calls: u32,
    /// Trailing-hour total tokens (input + output).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub tokens: u64,
    /// Trailing-hour tool error count.
    pub tool_errors: u32,
    /// Task ids in `doing` owned by this agent with no progress note or event for >= 3 hours.
    pub stale_doing: Vec<String>,
    /// Maximum consecutive identical `(tool_name, args_hash)` streak in any session of this agent within the trailing hour.
    pub repeated_calls: u32,
    /// All contributing session ids (deduplicated, sorted).
    pub sessions: Vec<String>,
    /// Active rule breaches for this agent.
    pub anomalies: Vec<HealthAnomaly>,
}

/// Wire payload returned by RPC `team_health` and runtime tool `team_health(manager=None)`.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TeamHealthReport {
    /// Rolling counter window length in milliseconds (`3_600_000`).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub window_ms: u64,
    /// Timestamp (ms since epoch) when this snapshot was generated.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub generated_ms: u64,
    /// Per-agent health rows, sorted by agent name.
    pub agents: Vec<AgentHealth>,
}

/// A newly-triggered anomaly that must raise one `anomaly` wake on `manager`'s desk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnomalyWake {
    /// Manager desk to wake (`reports_to`).
    pub manager: String,
    /// Subordinate agent that breached.
    pub agent: String,
    /// Breach details.
    pub anomaly: HealthAnomaly,
    /// Stale `doing` task ids when `anomaly.rule == AnomalyRule::StaleDoing`.
    pub stale_doing: Vec<String>,
}

impl AnomalyWake {
    /// Stable wake coalescing key scoped to `(manager, agent, rule)`.
    #[must_use]
    pub fn wake_key(&self) -> String {
        format!(
            "{}||anomaly|{}|{}",
            self.manager,
            self.agent,
            self.anomaly.rule.as_str()
        )
    }

    /// Formatted wake body carrying rule, value, threshold, agent, and session ids.
    #[must_use]
    pub fn wake_body(&self) -> String {
        format_anomaly_wake_body(&self.agent, &self.anomaly, &self.stale_doing)
    }
}

/// Format an `anomaly` wake body carrying rule, value, threshold, agent, and session ids.
#[must_use]
pub fn format_anomaly_wake_body(
    agent: &str,
    anomaly: &HealthAnomaly,
    stale_doing: &[String],
) -> String {
    let sessions = if anomaly.sessions.is_empty() {
        "(none)".to_owned()
    } else {
        anomaly.sessions.join(", ")
    };
    let mut body = format!(
        "Team health anomaly for agent `{agent}`:\n\
         - rule: {}\n\
         - value: {} (threshold: {})\n\
         - window_ms: {WINDOW_MS}\n\
         - sessions: {sessions}",
        anomaly.rule.as_str(),
        anomaly.value,
        anomaly.threshold,
    );
    if anomaly.rule == AnomalyRule::StaleDoing && !stale_doing.is_empty() {
        body.push_str(&format!("\n- stale_doing: {}", stale_doing.join(", ")));
    }
    body
}

#[derive(Clone, Debug)]
struct ToolStreak {
    tool_name: String,
    args_hash: u64,
    timestamps: VecDeque<u64>,
}

#[derive(Default)]
struct AgentCounters {
    /// `(ts_ms, parent_session, optional_child_session)`.
    spawns: VecDeque<(u64, SessionId, Option<SessionId>)>,
    /// `(ts_ms, session)`.
    model_calls: VecDeque<(u64, SessionId)>,
    /// `(ts_ms, session, tokens)`.
    tokens: VecDeque<(u64, SessionId, u64)>,
    /// `(ts_ms, session)`.
    tool_errors: VecDeque<(u64, SessionId)>,
    /// Per-session consecutive identical `(tool_name, args_hash)` streak within the trailing hour.
    tool_streaks: HashMap<SessionId, ToolStreak>,
}

impl AgentCounters {
    fn prune(&mut self, now_ms: u64) {
        while self
            .spawns
            .front()
            .is_some_and(|(ts, _, _)| now_ms.saturating_sub(*ts) >= WINDOW_MS)
        {
            self.spawns.pop_front();
        }
        while self
            .model_calls
            .front()
            .is_some_and(|(ts, _)| now_ms.saturating_sub(*ts) >= WINDOW_MS)
        {
            self.model_calls.pop_front();
        }
        while self
            .tokens
            .front()
            .is_some_and(|(ts, _, _)| now_ms.saturating_sub(*ts) >= WINDOW_MS)
        {
            self.tokens.pop_front();
        }
        while self
            .tool_errors
            .front()
            .is_some_and(|(ts, _)| now_ms.saturating_sub(*ts) >= WINDOW_MS)
        {
            self.tool_errors.pop_front();
        }
        self.tool_streaks.retain(|_, streak| {
            while streak
                .timestamps
                .front()
                .is_some_and(|ts| now_ms.saturating_sub(*ts) >= WINDOW_MS)
            {
                streak.timestamps.pop_front();
            }
            !streak.timestamps.is_empty()
        });
    }
}

#[derive(Clone, Copy, Debug)]
struct DedupeEpisode {
    since_ms: u64,
    /// Timestamp when the counter was first observed below threshold after a breach;
    /// cleared if it breaches again before staying below for a full [`WINDOW_MS`].
    below_since_ms: Option<u64>,
}

#[derive(Default)]
struct State {
    agents: HashMap<String, AgentCounters>,
    episodes: HashMap<(String, AnomalyRule), DedupeEpisode>,
}

/// Shared in-memory team health tracker fed by engine hooks (`RosterLimitGate`)
/// and evaluated deterministically on `Roster` ticks and counter threshold crossings.
#[derive(Default)]
pub struct TeamHealth {
    state: Mutex<State>,
}

impl TeamHealth {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn resolve_agent(shared: &Shared, lineage: &[SessionId]) -> Option<String> {
        lineage
            .iter()
            .find_map(|s| shared.agent_of(*s))
            .filter(|name| name != AgentName::DEFAULT)
    }

    fn managed_agents(shared: &Shared, manager_filter: Option<&str>) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = shared
            .files()
            .into_values()
            .filter_map(Result::ok)
            .filter(|f| {
                !f.name.is_default()
                    && f.proposed_by.is_none()
                    && !f.reports_to.trim().is_empty()
                    && f.reports_to != "user"
            })
            .filter(|f| manager_filter.is_none_or(|m| f.reports_to == m))
            .map(|f| (f.name.as_str().to_owned(), f.reports_to))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Record a spawn for the agent resolved from `lineage` at `now_ms`.
    /// Returns `true` if `spawns` now meets or exceeds `cfg.spawns` and no active
    /// dedupe episode suppresses waking.
    pub fn record_spawn_at(
        &self,
        shared: &Shared,
        cfg: &TeamHealthConfig,
        parent: SessionId,
        lineage: &[SessionId],
        child: Option<SessionId>,
        now_ms: u64,
    ) -> bool {
        let Some(agent) = Self::resolve_agent(shared, lineage) else {
            return false;
        };
        let mut st = self.lock();
        let c = st.agents.entry(agent.clone()).or_default();
        c.prune(now_ms);
        c.spawns.push_back((now_ms, parent, child));
        let count = c.spawns.len() as u32;
        Self::should_trigger_check(
            &st,
            &agent,
            AnomalyRule::Spawns,
            u64::from(count),
            u64::from(cfg.spawns),
            now_ms,
        )
    }

    /// Attach the newly allocated child session id to the latest spawn entry for evidence.
    /// Returns `true` if `spawns` now meets or exceeds `cfg.spawns` and no active dedupe
    /// episode suppresses waking.
    pub fn record_spawned_child(
        &self,
        shared: &Shared,
        cfg: &TeamHealthConfig,
        lineage: &[SessionId],
        child: SessionId,
        now_ms: u64,
    ) -> bool {
        let Some(agent) = Self::resolve_agent(shared, lineage) else {
            return false;
        };
        let mut st = self.lock();
        let count = if let Some(c) = st.agents.get_mut(&agent) {
            c.prune(now_ms);
            if let Some((_, _, slot)) = c.spawns.iter_mut().rev().find(|(_, _, id)| id.is_none()) {
                *slot = Some(child);
            }
            c.spawns.len() as u32
        } else {
            0
        };
        Self::should_trigger_check(
            &st,
            &agent,
            AnomalyRule::Spawns,
            u64::from(count),
            u64::from(cfg.spawns),
            now_ms,
        )
    }

    /// Record a model call for the agent resolved from `lineage` at `now_ms`.
    /// Returns `true` if `model_calls` now meets or exceeds `cfg.model_calls` and
    /// no active dedupe episode suppresses waking.
    pub fn record_model_call_at(
        &self,
        shared: &Shared,
        cfg: &TeamHealthConfig,
        session: SessionId,
        lineage: &[SessionId],
        now_ms: u64,
    ) -> bool {
        let Some(agent) = Self::resolve_agent(shared, lineage) else {
            return false;
        };
        let mut st = self.lock();
        let c = st.agents.entry(agent.clone()).or_default();
        c.prune(now_ms);
        c.model_calls.push_back((now_ms, session));
        let count = c.model_calls.len() as u32;
        Self::should_trigger_check(
            &st,
            &agent,
            AnomalyRule::ModelCalls,
            u64::from(count),
            u64::from(cfg.model_calls),
            now_ms,
        )
    }

    /// Record settled token usage for a model call in `session` at `now_ms`.
    /// Returns `true` if trailing-hour tokens now meet or exceed `cfg.tokens` and
    /// no active dedupe episode suppresses waking.
    pub fn record_tokens_at(
        &self,
        shared: &Shared,
        cfg: &TeamHealthConfig,
        session: SessionId,
        lineage: &[SessionId],
        tokens: u64,
        now_ms: u64,
    ) -> bool {
        if tokens == 0 {
            return false;
        }
        let Some(agent) = Self::resolve_agent(shared, lineage) else {
            return false;
        };
        let mut st = self.lock();
        let c = st.agents.entry(agent.clone()).or_default();
        c.prune(now_ms);
        c.tokens.push_back((now_ms, session, tokens));
        let total: u64 = c
            .tokens
            .iter()
            .map(|(_, _, t)| *t)
            .fold(0u64, u64::saturating_add);
        Self::should_trigger_check(&st, &agent, AnomalyRule::Tokens, total, cfg.tokens, now_ms)
    }

    /// Record a completed tool result in `session` at `now_ms`.
    /// Updates both `tool_errors` (when `is_error`) and the per-session consecutive
    /// identical `(tool_name, args_hash)` streak (`repeated_calls`).
    /// Returns `true` if either rule now breaches without an active suppressing episode.
    #[allow(clippy::too_many_arguments)]
    pub fn record_tool_result_at(
        &self,
        shared: &Shared,
        cfg: &TeamHealthConfig,
        session: SessionId,
        lineage: &[SessionId],
        tool_name: &str,
        args_hash: u64,
        is_error: bool,
        now_ms: u64,
    ) -> bool {
        let Some(agent) = Self::resolve_agent(shared, lineage) else {
            return false;
        };
        let mut st = self.lock();
        let c = st.agents.entry(agent.clone()).or_default();
        c.prune(now_ms);
        if is_error {
            c.tool_errors.push_back((now_ms, session));
        }
        let streak_len = match c.tool_streaks.get_mut(&session) {
            Some(s) if s.tool_name == tool_name && s.args_hash == args_hash => {
                s.timestamps.push_back(now_ms);
                s.timestamps.len() as u32
            }
            _ => {
                c.tool_streaks.insert(
                    session,
                    ToolStreak {
                        tool_name: tool_name.to_owned(),
                        args_hash,
                        timestamps: VecDeque::from([now_ms]),
                    },
                );
                1
            }
        };
        let errors_len = c.tool_errors.len() as u32;
        let trigger_err = is_error
            && Self::should_trigger_check(
                &st,
                &agent,
                AnomalyRule::ToolErrors,
                u64::from(errors_len),
                u64::from(cfg.tool_errors),
                now_ms,
            );
        let trigger_rep = Self::should_trigger_check(
            &st,
            &agent,
            AnomalyRule::RepeatedCalls,
            u64::from(streak_len),
            u64::from(cfg.repeated_calls),
            now_ms,
        );
        trigger_err || trigger_rep
    }

    /// Quick check for whether live children of `lineage`'s agent have reached `cfg.live_children`
    /// without an active suppressing episode.
    #[must_use]
    pub fn should_check_live_children(
        &self,
        shared: &Shared,
        cfg: &TeamHealthConfig,
        lineage: &[SessionId],
        live_children: &[LiveChildInfo],
        extra_one: bool,
        now_ms: u64,
    ) -> bool {
        let Some(agent) = Self::resolve_agent(shared, lineage) else {
            return false;
        };
        let count = live_children
            .iter()
            .filter(|c| child_belongs_to_agent(shared, c, &agent))
            .count() as u64
            + u64::from(extra_one);
        let st = self.lock();
        Self::should_trigger_check(
            &st,
            &agent,
            AnomalyRule::LiveChildren,
            count,
            u64::from(cfg.live_children),
            now_ms,
        )
    }

    fn should_trigger_check(
        st: &State,
        agent: &str,
        rule: AnomalyRule,
        value: u64,
        threshold: u64,
        now_ms: u64,
    ) -> bool {
        if threshold == 0 || value < threshold {
            return false;
        }
        match st.episodes.get(&(agent.to_owned(), rule)) {
            None => true,
            Some(ep) => ep
                .below_since_ms
                .is_some_and(|below| now_ms.saturating_sub(below) >= WINDOW_MS),
        }
    }

    /// Build a read-only [`TeamHealthReport`] at `now_ms` without mutating dedupe episodes
    /// or raising wakes.
    #[must_use]
    pub fn snapshot_at(
        &self,
        shared: &Shared,
        cfg: &TeamHealthConfig,
        manager_filter: Option<&str>,
        live_children: &[LiveChildInfo],
        stale_doing: &HashMap<String, Vec<StaleDoingTask>>,
        now_ms: u64,
    ) -> TeamHealthReport {
        let managed = Self::managed_agents(shared, manager_filter);
        let mut st = self.lock();
        let mut agents = Vec::with_capacity(managed.len());
        for (agent, manager) in managed {
            let computed = compute_agent_metrics(
                &mut st,
                shared,
                cfg,
                &agent,
                &manager,
                live_children,
                stale_doing,
                now_ms,
            );
            let mut anomalies = Vec::new();
            for check in computed.checks {
                if check.threshold > 0 && check.value >= check.threshold {
                    let since_ms = st
                        .episodes
                        .get(&(agent.clone(), check.rule))
                        .filter(|ep| {
                            !ep.below_since_ms
                                .is_some_and(|b| now_ms.saturating_sub(b) >= WINDOW_MS)
                        })
                        .map_or(now_ms, |ep| ep.since_ms);
                    anomalies.push(HealthAnomaly {
                        rule: check.rule,
                        value: check.value,
                        threshold: check.threshold,
                        sessions: check.sessions,
                        since_ms,
                    });
                }
            }
            agents.push(AgentHealth {
                agent,
                manager,
                spawns: computed.spawns,
                live_children: computed.live_children,
                model_calls: computed.model_calls,
                tokens: computed.tokens,
                tool_errors: computed.tool_errors,
                stale_doing: computed.stale_doing,
                repeated_calls: computed.repeated_calls,
                sessions: computed.sessions,
                anomalies,
            });
        }
        TeamHealthReport {
            window_ms: WINDOW_MS,
            generated_ms: now_ms,
            agents,
        }
    }

    /// Evaluate every managed agent against `cfg` at `now_ms`, advancing dedupe state
    /// and returning any newly-triggered [`AnomalyWake`]s for manager desks.
    pub fn evaluate_at(
        &self,
        shared: &Shared,
        cfg: &TeamHealthConfig,
        live_children: &[LiveChildInfo],
        stale_doing: &HashMap<String, Vec<StaleDoingTask>>,
        now_ms: u64,
    ) -> Vec<AnomalyWake> {
        let managed = Self::managed_agents(shared, None);
        let managed_set: HashSet<&str> = managed.iter().map(|(a, _)| a.as_str()).collect();
        let mut st = self.lock();
        st.episodes
            .retain(|(agent, _), _| managed_set.contains(agent.as_str()));

        let mut wakes = Vec::new();
        for (agent, manager) in managed {
            let computed = compute_agent_metrics(
                &mut st,
                shared,
                cfg,
                &agent,
                &manager,
                live_children,
                stale_doing,
                now_ms,
            );
            for check in computed.checks {
                let key = (agent.clone(), check.rule);
                if check.threshold > 0 && check.value >= check.threshold {
                    let should_wake = match st.episodes.get_mut(&key) {
                        None => {
                            st.episodes.insert(
                                key,
                                DedupeEpisode {
                                    since_ms: now_ms,
                                    below_since_ms: None,
                                },
                            );
                            true
                        }
                        Some(ep) => {
                            if ep
                                .below_since_ms
                                .is_some_and(|below| now_ms.saturating_sub(below) >= WINDOW_MS)
                            {
                                ep.since_ms = now_ms;
                                ep.below_since_ms = None;
                                true
                            } else {
                                ep.below_since_ms = None;
                                false
                            }
                        }
                    };
                    if should_wake {
                        let stale_ids = if check.rule == AnomalyRule::StaleDoing {
                            computed.stale_doing.clone()
                        } else {
                            Vec::new()
                        };
                        wakes.push(AnomalyWake {
                            manager: manager.clone(),
                            agent: agent.clone(),
                            anomaly: HealthAnomaly {
                                rule: check.rule,
                                value: check.value,
                                threshold: check.threshold,
                                sessions: check.sessions,
                                since_ms: now_ms,
                            },
                            stale_doing: stale_ids,
                        });
                    }
                } else if let Some(ep) = st.episodes.get_mut(&key) {
                    match ep.below_since_ms {
                        None => ep.below_since_ms = Some(now_ms),
                        Some(below) if now_ms.saturating_sub(below) >= WINDOW_MS => {
                            st.episodes.remove(&key);
                        }
                        Some(_) => {}
                    }
                }
            }
        }
        wakes
    }

    /// Roll back a newly created dedupe episode when raising its manager wake failed,
    /// so the next evaluation retries cleanly.
    pub fn rollback_episode(&self, agent: &str, rule: AnomalyRule) {
        self.lock().episodes.remove(&(agent.to_owned(), rule));
    }
}

struct RuleCheck {
    rule: AnomalyRule,
    value: u64,
    threshold: u64,
    sessions: Vec<String>,
}

struct ComputedMetrics {
    spawns: u32,
    live_children: u32,
    model_calls: u32,
    tokens: u64,
    tool_errors: u32,
    stale_doing: Vec<String>,
    repeated_calls: u32,
    sessions: Vec<String>,
    checks: [RuleCheck; 7],
}

#[allow(clippy::too_many_arguments)]
fn compute_agent_metrics(
    st: &mut State,
    shared: &Shared,
    cfg: &TeamHealthConfig,
    agent: &str,
    _manager: &str,
    live_children: &[LiveChildInfo],
    stale_doing: &HashMap<String, Vec<StaleDoingTask>>,
    now_ms: u64,
) -> ComputedMetrics {
    let mut all_sessions: BTreeSet<String> = BTreeSet::new();
    let mut spawn_sessions: BTreeSet<String> = BTreeSet::new();
    let mut call_sessions: BTreeSet<String> = BTreeSet::new();
    let mut token_sessions: BTreeSet<String> = BTreeSet::new();
    let mut error_sessions: BTreeSet<String> = BTreeSet::new();
    let mut repeated_sessions: BTreeSet<String> = BTreeSet::new();

    let (spawns, model_calls, tokens, tool_errors, repeated_calls) =
        if let Some(c) = st.agents.get_mut(agent) {
            c.prune(now_ms);
            for &(_, parent, child) in &c.spawns {
                let p = parent.to_string();
                spawn_sessions.insert(p.clone());
                all_sessions.insert(p);
                if let Some(ch) = child {
                    let s = ch.to_string();
                    spawn_sessions.insert(s.clone());
                    all_sessions.insert(s);
                }
            }
            for &(_, sid) in &c.model_calls {
                let s = sid.to_string();
                call_sessions.insert(s.clone());
                all_sessions.insert(s);
            }
            let mut token_sum = 0u64;
            for &(_, sid, t) in &c.tokens {
                token_sum = token_sum.saturating_add(t);
                let s = sid.to_string();
                token_sessions.insert(s.clone());
                all_sessions.insert(s);
            }
            for &(_, sid) in &c.tool_errors {
                let s = sid.to_string();
                error_sessions.insert(s.clone());
                all_sessions.insert(s);
            }
            let mut max_streak = 0u32;
            for (&sid, streak) in &c.tool_streaks {
                let len = streak.timestamps.len() as u32;
                if len > max_streak {
                    max_streak = len;
                }
                if len > 0 {
                    let s = sid.to_string();
                    all_sessions.insert(s.clone());
                    if cfg.repeated_calls > 0 && len >= cfg.repeated_calls {
                        repeated_sessions.insert(s);
                    }
                }
            }
            (
                c.spawns.len() as u32,
                c.model_calls.len() as u32,
                token_sum,
                c.tool_errors.len() as u32,
                max_streak,
            )
        } else {
            (0, 0, 0, 0, 0)
        };

    let mut live_sessions: BTreeSet<String> = BTreeSet::new();
    for child in live_children {
        if child_belongs_to_agent(shared, child, agent) {
            let s = child.session.to_string();
            live_sessions.insert(s.clone());
            all_sessions.insert(s);
        }
    }
    let live_count = live_sessions.len() as u32;

    let mut stale_ids = Vec::new();
    let mut stale_sessions: BTreeSet<String> = BTreeSet::new();
    if let Some(tasks) = stale_doing.get(agent) {
        for t in tasks {
            stale_ids.push(t.id.0.clone());
            if let Some(s) = &t.session {
                stale_sessions.insert(s.clone());
                all_sessions.insert(s.clone());
            }
        }
    }
    if !stale_ids.is_empty()
        && stale_sessions.is_empty()
        && let Some(desk) = shared.desk(agent)
    {
        let s = desk.to_string();
        stale_sessions.insert(s.clone());
        all_sessions.insert(s);
    }

    let checks = [
        RuleCheck {
            rule: AnomalyRule::Spawns,
            value: u64::from(spawns),
            threshold: u64::from(cfg.spawns),
            sessions: spawn_sessions.into_iter().collect(),
        },
        RuleCheck {
            rule: AnomalyRule::LiveChildren,
            value: u64::from(live_count),
            threshold: u64::from(cfg.live_children),
            sessions: live_sessions.into_iter().collect(),
        },
        RuleCheck {
            rule: AnomalyRule::ModelCalls,
            value: u64::from(model_calls),
            threshold: u64::from(cfg.model_calls),
            sessions: call_sessions.into_iter().collect(),
        },
        RuleCheck {
            rule: AnomalyRule::Tokens,
            value: tokens,
            threshold: cfg.tokens,
            sessions: token_sessions.into_iter().collect(),
        },
        RuleCheck {
            rule: AnomalyRule::ToolErrors,
            value: u64::from(tool_errors),
            threshold: u64::from(cfg.tool_errors),
            sessions: error_sessions.into_iter().collect(),
        },
        RuleCheck {
            rule: AnomalyRule::StaleDoing,
            value: stale_ids.len() as u64,
            threshold: u64::from(cfg.stale_doing),
            sessions: stale_sessions.into_iter().collect(),
        },
        RuleCheck {
            rule: AnomalyRule::RepeatedCalls,
            value: u64::from(repeated_calls),
            threshold: u64::from(cfg.repeated_calls),
            sessions: repeated_sessions.into_iter().collect(),
        },
    ];

    ComputedMetrics {
        spawns,
        live_children: live_count,
        model_calls,
        tokens,
        tool_errors,
        stale_doing: stale_ids,
        repeated_calls,
        sessions: all_sessions.into_iter().collect(),
        checks,
    }
}
