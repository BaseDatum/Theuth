//! Engine-enforced per-agent limits: rolling 60-minute in-memory windows for
//! spawns and model calls, live-children concurrency checks, single-item breach
//! episode tracking, pause integration, and owner lift.
//!
//! Counting is purely in-memory (`VecDeque` timestamps per agent or exempt owner
//! root session): O(1) amortized per check, zero database queries on the hot path.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent::{AgentLimitGate, LimitDecision, LiveChildInfo};
use kameo::actor::ActorRef;
use platform::time::now_ms;
use runtime::SessionId;
use serde::{Deserialize, Serialize};

use crate::desk::Shared;
use crate::types::{AgentName, EffectiveAgentLimits};

/// Rolling window duration (60 minutes).
pub const WINDOW_MS: u64 = 60 * 60 * 1000;

/// Rolling window length in minutes (for messages / evidence).
pub const WINDOW_MINS: u32 = 60;

/// Maximum recent child session ids included in spawn-rate breach evidence.
const MAX_EVIDENCE_CHILDREN: usize = 5;

/// Timeout for asking the `Roster` actor to pause an agent on breach; on timeout
/// (e.g. concurrent `Roster -> Agents` ask) falls back to `tell` so no deadlock occurs.
const PAUSE_ASK_TIMEOUT: Duration = Duration::from_secs(2);

/// Which rolling-window rate limit was breached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    /// Rolling 60-minute `spawn_subagent` cap across an agent's sessions.
    MaxSpawnsPerHour,
    /// Rolling 60-minute model call cap across an agent's desk/streams and descendants.
    MaxModelCallsPerHour,
}

impl LimitKind {
    /// Canonical snake_case identifier used in Attention item ids and messages.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MaxSpawnsPerHour => "max_spawns_per_hour",
            Self::MaxModelCallsPerHour => "max_model_calls_per_hour",
        }
    }
}

/// Key identifying the owner of a rolling limit window.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum SubjectKey {
    /// A roster agent (including the built-in root `theuth`).
    Agent(String),
    /// An owner's own chat (no roster agent), keyed by its root session id.
    Session(SessionId),
}

/// Active breach episode for one `(subject, limit)` pair.
/// Kept stable across repeated refusals so exactly one owner Attention item exists
/// per breach episode until lifted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LimitBreach {
    /// Roster agent name (`"ops"`, `"theuth"`, …), or `None` for an exempt owner chat.
    pub agent: Option<String>,
    /// Triggering session (or root session for an exempt owner chat).
    pub session: Option<SessionId>,
    /// Which limit was breached.
    pub kind: LimitKind,
    /// Count observed in the rolling window when the breach occurred.
    pub count: u32,
    /// Configured/effective cap that was exceeded.
    pub limit: u32,
    /// Rolling window in minutes (`60`).
    pub window_mins: u32,
    /// Last few spawned child session ids (up to 5, newest first) for `MaxSpawnsPerHour`.
    pub recent_children: Vec<SessionId>,
    /// Whether the agent was paused (`false` for exempt `theuth` desk and owner chats).
    pub paused: bool,
    /// ms since epoch when this breach episode began (stable across repeated refusals).
    pub at_ms: u64,
}

impl LimitBreach {
    /// Stable Attention item id (`limit:<agent>:<kind>` or `limit:session:<root>:<kind>`).
    #[must_use]
    pub fn attention_id(&self) -> String {
        match (&self.agent, self.session) {
            (Some(agent), _) => format!("limit:{agent}:{}", self.kind.as_str()),
            (None, Some(root)) => format!("limit:session:{root}:{}", self.kind.as_str()),
            (None, None) => format!("limit:unknown:{}", self.kind.as_str()),
        }
    }

    /// Subject display label (`<agent>` or `owner chat`).
    #[must_use]
    pub fn subject_label(&self) -> String {
        self.agent
            .clone()
            .unwrap_or_else(|| "owner chat".to_owned())
    }
}

/// Outcome of evaluating a spawn attempt against per-agent limits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpawnOutcome {
    /// Allowed cleanly (under all limits).
    Allow,
    /// Exempt session (`theuth` desk or owner chat) exceeded the rolling spawn cap:
    /// not refused and not paused, but raises a single Attention item when `new_breach` is `Some`.
    AllowExemptBreach {
        /// `Some` on the first breach of this episode, `None` if already breached.
        new_breach: Option<LimitBreach>,
    },
    /// Refused with a clear error message.
    Refuse {
        /// Tool error text returned to the model.
        reason: String,
        /// `Some` on the first breach of this episode (`None` for `max_live_children` or repeated refusals).
        new_breach: Option<LimitBreach>,
        /// Agent to pause on first rate-limit breach (`None` for `max_live_children` or repeated refusals).
        pause_agent: Option<String>,
    },
}

/// Outcome of evaluating a model call against per-agent limits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelCallOutcome {
    /// Allowed cleanly (under cap).
    Allow,
    /// Exempt session (`theuth` desk or owner chat) exceeded the rolling call cap:
    /// not refused and not paused, raises a single Attention item when `new_breach` is `Some`.
    AllowExemptBreach {
        /// `Some` on the first breach of this episode, `None` if already breached.
        new_breach: Option<LimitBreach>,
    },
    /// Refused with a clear error message (the turn ends with it).
    Refuse {
        /// Error text returned to the turn.
        reason: String,
        /// `Some` on the first breach of this episode, `None` on repeated refusals.
        new_breach: Option<LimitBreach>,
        /// Agent to pause on first breach (`None` on repeated refusals).
        pause_agent: Option<String>,
    },
}

#[derive(Default)]
struct State {
    /// Rolling 60m spawn timestamps + optional spawned child id.
    spawns: HashMap<SubjectKey, VecDeque<(u64, Option<SessionId>)>>,
    /// Rolling 60m model call timestamps.
    model_calls: HashMap<SubjectKey, VecDeque<u64>>,
    /// Active breach episodes: at most one per `(subject, limit kind)`.
    breaches: HashMap<(SubjectKey, LimitKind), LimitBreach>,
}

/// Shared in-memory tracker of rolling 60-minute spawn and model call windows, active breaches,
/// and flag-only behavioral guardrails (pacer / spawn loop).
#[derive(Default)]
pub struct LimitTracker {
    state: Mutex<State>,
    guardrails: crate::guardrail::GuardrailTracker,
}

impl LimitTracker {
    /// Access the flag-only behavioral guardrail detector state.
    #[must_use]
    pub fn guardrails(&self) -> &crate::guardrail::GuardrailTracker {
        &self.guardrails
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn resolve_subject(
        shared: &Shared,
        session: SessionId,
        lineage: &[SessionId],
    ) -> (Option<String>, SubjectKey, bool, EffectiveAgentLimits) {
        let agent = lineage.iter().find_map(|s| shared.agent_of(*s));
        let exempt = agent
            .as_deref()
            .is_none_or(|name| name == AgentName::DEFAULT);
        let effective = agent
            .as_deref()
            .and_then(|name| shared.file(name))
            .map_or_else(EffectiveAgentLimits::default, |f| f.effective_limits());
        let key = match &agent {
            Some(name) => SubjectKey::Agent(name.clone()),
            None => SubjectKey::Session(lineage.last().copied().unwrap_or(session)),
        };
        (agent, key, exempt, effective)
    }

    fn format_live_listing(live: &[&LiveChildInfo]) -> (String, String) {
        let listing: Vec<String> = live
            .iter()
            .take(6)
            .map(|c| match &c.name {
                Some(n) => format!("{n} (session:{})", c.session),
                None => format!("session:{}", c.session),
            })
            .collect();
        let extra = if live.len() > 6 {
            format!(" +{} more", live.len() - 6)
        } else {
            String::new()
        };
        (listing.join(", "), extra)
    }

    pub(crate) fn child_belongs_to_agent(
        shared: &Shared,
        child: &LiveChildInfo,
        agent: &str,
    ) -> bool {
        if !child.lineage.is_empty() {
            child
                .lineage
                .iter()
                .find_map(|s| shared.agent_of(*s))
                .as_deref()
                == Some(agent)
        } else {
            shared.agent_of(child.parent).as_deref() == Some(agent)
        }
    }

    /// Evaluate and record a `spawn_subagent` attempt at `now_ms`.
    pub fn check_spawn_at(
        &self,
        shared: &Shared,
        parent: SessionId,
        lineage: &[SessionId],
        live_children: &[LiveChildInfo],
        now_ms: u64,
    ) -> SpawnOutcome {
        let (agent, key, exempt, effective) = Self::resolve_subject(shared, parent, lineage);

        // 1. Live-children caps apply to non-exempt roster agents only (refused without pause):
        //    both per-session (`max_live_children`) and agent-wide (`max_live_children_agent`).
        if !exempt && let Some(name) = agent.as_deref() {
            let session_live: Vec<&LiveChildInfo> = live_children
                .iter()
                .filter(|c| c.parent == parent)
                .collect();
            if session_live.len() as u32 >= effective.max_live_children {
                let (listing, extra) = Self::format_live_listing(&session_live);
                let reason = format!(
                    "limit: max_live_children {} reached for agent `{name}` ({} live in this session: {listing}{extra}); \
                     finish or stop one first, or raise the cap under `limits:` in agents/{name}.md",
                    effective.max_live_children,
                    session_live.len(),
                );
                return SpawnOutcome::Refuse {
                    reason,
                    new_breach: None,
                    pause_agent: None,
                };
            }

            let agent_live: Vec<&LiveChildInfo> = live_children
                .iter()
                .filter(|c| Self::child_belongs_to_agent(shared, c, name))
                .collect();
            if agent_live.len() as u32 >= effective.max_live_children_agent {
                let (listing, extra) = Self::format_live_listing(&agent_live);
                let reason = format!(
                    "limit: max_live_children_agent {} reached for agent `{name}` ({} live across agent sessions: {listing}{extra}); \
                     finish or stop one first, or raise the cap under `limits:` in agents/{name}.md",
                    effective.max_live_children_agent,
                    agent_live.len(),
                );
                return SpawnOutcome::Refuse {
                    reason,
                    new_breach: None,
                    pause_agent: None,
                };
            }
        }

        // 2. Rolling 60-minute spawn-rate cap (refuses without pausing; only call-rate pauses).
        let mut st = self.lock();
        let window = st.spawns.entry(key.clone()).or_default();
        while window
            .front()
            .is_some_and(|(ts, _)| now_ms.saturating_sub(*ts) >= WINDOW_MS)
        {
            window.pop_front();
        }
        let count = window.len() as u32;
        if count >= effective.max_spawns_per_hour {
            let recent_children: Vec<SessionId> = window
                .iter()
                .rev()
                .filter_map(|(_, id)| *id)
                .take(MAX_EVIDENCE_CHILDREN)
                .collect();
            let trigger_session = match &key {
                SubjectKey::Session(root) => Some(*root),
                SubjectKey::Agent(_) => Some(parent),
            };
            let breach_key = (key.clone(), LimitKind::MaxSpawnsPerHour);
            let is_new = !st.breaches.contains_key(&breach_key);
            let breach = st
                .breaches
                .entry(breach_key)
                .or_insert_with(|| LimitBreach {
                    agent: agent.clone(),
                    session: trigger_session,
                    kind: LimitKind::MaxSpawnsPerHour,
                    count,
                    limit: effective.max_spawns_per_hour,
                    window_mins: WINDOW_MINS,
                    recent_children,
                    paused: false,
                    at_ms: now_ms,
                })
                .clone();
            if exempt {
                st.spawns.entry(key).or_default().push_back((now_ms, None));
                return SpawnOutcome::AllowExemptBreach {
                    new_breach: is_new.then_some(breach),
                };
            }
            let name = agent.unwrap_or_default();
            let reason = format!(
                "limit: max_spawns_per_hour {} reached for agent `{name}` ({count}/{} in last {WINDOW_MINS}m); \
                 new spawns refused — lift via Attention › Lift or `agent_limit_lift`, or raise the cap under `limits:` in agents/{name}.md",
                effective.max_spawns_per_hour, effective.max_spawns_per_hour,
            );
            return SpawnOutcome::Refuse {
                reason,
                new_breach: is_new.then_some(breach),
                pause_agent: None,
            };
        }

        window.push_back((now_ms, None));
        SpawnOutcome::Allow
    }

    /// Test helper alias for [`Self::check_spawn_at`].
    #[cfg(test)]
    pub fn check_spawn_for_test(
        &self,
        shared: &Shared,
        parent: SessionId,
        lineage: &[SessionId],
        live_children: &[LiveChildInfo],
        now_ms: u64,
    ) -> SpawnOutcome {
        self.check_spawn_at(shared, parent, lineage, live_children, now_ms)
    }

    /// Attach the allocated child session id to the most recent spawn entry for evidence.
    pub fn record_spawned_child(&self, shared: &Shared, lineage: &[SessionId], child: SessionId) {
        let Some(first) = lineage.first().copied() else {
            return;
        };
        let (_, key, _, _) = Self::resolve_subject(shared, first, lineage);
        let mut st = self.lock();
        if let Some(window) = st.spawns.get_mut(&key)
            && let Some((_, slot)) = window.iter_mut().rev().find(|(_, id)| id.is_none())
        {
            *slot = Some(child);
        }
    }

    /// Evaluate and record a provider model call at `now_ms`.
    pub fn check_model_call_at(
        &self,
        shared: &Shared,
        session: SessionId,
        lineage: &[SessionId],
        now_ms: u64,
    ) -> ModelCallOutcome {
        let (agent, key, exempt, effective) = Self::resolve_subject(shared, session, lineage);
        let mut st = self.lock();
        let window = st.model_calls.entry(key.clone()).or_default();
        while window
            .front()
            .is_some_and(|ts| now_ms.saturating_sub(*ts) >= WINDOW_MS)
        {
            window.pop_front();
        }
        let count = window.len() as u32;
        if count >= effective.max_model_calls_per_hour {
            let trigger_session = match &key {
                SubjectKey::Session(root) => Some(*root),
                SubjectKey::Agent(_) => Some(session),
            };
            let breach_key = (key.clone(), LimitKind::MaxModelCallsPerHour);
            let is_new = !st.breaches.contains_key(&breach_key);
            let breach = st
                .breaches
                .entry(breach_key)
                .or_insert_with(|| LimitBreach {
                    agent: agent.clone(),
                    session: trigger_session,
                    kind: LimitKind::MaxModelCallsPerHour,
                    count,
                    limit: effective.max_model_calls_per_hour,
                    window_mins: WINDOW_MINS,
                    recent_children: Vec::new(),
                    paused: !exempt,
                    at_ms: now_ms,
                })
                .clone();
            if exempt {
                st.model_calls.entry(key).or_default().push_back(now_ms);
                return ModelCallOutcome::AllowExemptBreach {
                    new_breach: is_new.then_some(breach),
                };
            }
            let name = agent.unwrap_or_default();
            let reason = format!(
                "limit: max_model_calls_per_hour {} reached for agent `{name}` ({count}/{} in last {WINDOW_MINS}m); \
                 agent paused — lift via Attention › Lift or `agent_limit_lift`, or raise the cap under `limits:` in agents/{name}.md",
                effective.max_model_calls_per_hour, effective.max_model_calls_per_hour,
            );
            return ModelCallOutcome::Refuse {
                reason,
                new_breach: is_new.then_some(breach),
                pause_agent: is_new.then_some(name),
            };
        }

        window.push_back(now_ms);
        ModelCallOutcome::Allow
    }

    /// Snapshot of all active breach episodes, sorted deterministically.
    #[must_use]
    pub fn breaches(&self) -> Vec<LimitBreach> {
        let mut out: Vec<LimitBreach> = self.lock().breaches.values().cloned().collect();
        out.sort_by_key(LimitBreach::attention_id);
        out
    }

    /// Whether `agent` currently has any active rate-limit breach.
    #[must_use]
    pub fn has_active_breach(&self, agent: &str) -> bool {
        let key = SubjectKey::Agent(agent.to_owned());
        self.lock().breaches.keys().any(|(k, _)| *k == key)
    }

    /// Whether `agent` currently has an active rate-limit breach that paused it.
    #[must_use]
    pub fn has_active_pausing_breach(&self, agent: &str) -> bool {
        let key = SubjectKey::Agent(agent.to_owned());
        self.lock()
            .breaches
            .iter()
            .any(|((k, _), b)| *k == key && b.paused)
    }

    /// Clear active breach(es) and reset the corresponding rolling window(s) for `agent`.
    /// Returns `true` if at least one active breach was cleared.
    pub fn lift_agent(&self, agent: &str, kind: Option<LimitKind>) -> bool {
        self.lift_subject(&SubjectKey::Agent(agent.to_owned()), kind)
            .0
    }

    /// Clear active breach(es) for `agent` and report `(any_cleared, cleared_pausing_breach)`.
    pub fn lift_agent_detailed(&self, agent: &str, kind: Option<LimitKind>) -> (bool, bool) {
        self.lift_subject(&SubjectKey::Agent(agent.to_owned()), kind)
    }

    /// Clear active breach(es) and reset the corresponding rolling window(s) for an exempt owner chat.
    pub fn lift_session(&self, root: SessionId, kind: Option<LimitKind>) -> bool {
        self.lift_subject(&SubjectKey::Session(root), kind).0
    }

    fn lift_subject(&self, key: &SubjectKey, kind: Option<LimitKind>) -> (bool, bool) {
        let mut st = self.lock();
        let mut cleared = false;
        let mut cleared_paused = false;
        match kind {
            Some(k) => {
                if let Some(removed) = st.breaches.remove(&(key.clone(), k)) {
                    cleared = true;
                    cleared_paused |= removed.paused;
                }
                match k {
                    LimitKind::MaxSpawnsPerHour => {
                        st.spawns.remove(key);
                    }
                    LimitKind::MaxModelCallsPerHour => {
                        st.model_calls.remove(key);
                    }
                }
            }
            None => {
                let mut reset_spawns = false;
                let mut reset_calls = false;
                for k in [LimitKind::MaxSpawnsPerHour, LimitKind::MaxModelCallsPerHour] {
                    if let Some(removed) = st.breaches.remove(&(key.clone(), k)) {
                        cleared = true;
                        cleared_paused |= removed.paused;
                        match k {
                            LimitKind::MaxSpawnsPerHour => reset_spawns = true,
                            LimitKind::MaxModelCallsPerHour => reset_calls = true,
                        }
                    }
                }
                if !cleared || reset_spawns {
                    st.spawns.remove(key);
                }
                if !cleared || reset_calls {
                    st.model_calls.remove(key);
                }
            }
        }
        (cleared, cleared_paused)
    }
}

/// Check whether a live child belongs to `agent` via its lineage or direct parent.
pub(crate) fn child_belongs_to_agent(shared: &Shared, child: &LiveChildInfo, agent: &str) -> bool {
    LimitTracker::child_belongs_to_agent(shared, child, agent)
}

/// [`AgentLimitGate`] implementation wired by `RosterPlugin::start` into `agent::Agents`.
pub struct RosterLimitGate {
    shared: Arc<Shared>,
    tracker: Arc<LimitTracker>,
    health: Option<(
        Arc<crate::health::TeamHealth>,
        crate::config::TeamHealthConfig,
    )>,
}

impl RosterLimitGate {
    /// Construct a limit gate backed by the roster's shared read model and tracker.
    pub fn new(shared: Arc<Shared>, tracker: Arc<LimitTracker>) -> Self {
        Self {
            shared,
            tracker,
            health: None,
        }
    }

    /// Attach the shared [`crate::health::TeamHealth`] tracker so every spawn, model call,
    /// token usage settlement, and tool result feeds per-agent health counters.
    #[must_use]
    pub fn with_health(
        mut self,
        health: Arc<crate::health::TeamHealth>,
        cfg: crate::config::TeamHealthConfig,
    ) -> Self {
        self.health = Some((health, cfg));
        self
    }

    fn notify_health() {
        if let Some(roster) = crate::actor() {
            tokio::spawn(async move {
                let _ = roster.tell(crate::CheckTeamHealth).await;
            });
        }
    }

    async fn trigger_pause(name: String, reason: String) {
        let Some(roster) = crate::actor() else {
            tracing::warn!(agent = %name, "limit breach: roster actor not running; cannot pause");
            return;
        };
        let msg = crate::PauseForLimit {
            name: name.clone(),
            reason: reason.clone(),
        };
        match tokio::time::timeout(PAUSE_ASK_TIMEOUT, roster.ask(msg)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!(agent = %name, "limit pause failed: {e}"),
            Err(_) => {
                tracing::warn!(
                    agent = %name,
                    "limit pause ask timed out after {PAUSE_ASK_TIMEOUT:?}; falling back to tell"
                );
                let _ = roster.tell(crate::PauseForLimit { name, reason }).await;
            }
        }
    }

    pub(crate) fn notify_attention() {
        if let Ok(Some(att)) =
            ActorRef::<crate::attention::Attention>::lookup(crate::attention::ATTENTION_ACTOR)
        {
            tokio::spawn(async move {
                let _ = att.ask(crate::attention::ForceRecheck).await;
            });
        }
    }
}

#[async_trait::async_trait]
impl AgentLimitGate for RosterLimitGate {
    async fn check_spawn(
        &self,
        parent: SessionId,
        lineage: &[SessionId],
        live_children: &[LiveChildInfo],
    ) -> LimitDecision {
        let now = now_ms();
        let outcome =
            self.tracker
                .check_spawn_at(&self.shared, parent, lineage, live_children, now);
        if let Some((health, cfg)) = &self.health {
            let allowed = matches!(
                outcome,
                SpawnOutcome::Allow | SpawnOutcome::AllowExemptBreach { .. }
            );
            if allowed {
                // Record the spawn now; `record_spawned_child` attaches the allocated child id
                // and triggers `CheckTeamHealth` so the wake carries the child session id too.
                let _ = health.record_spawn_at(&self.shared, cfg, parent, lineage, None, now);
            }
            if health.should_check_live_children(
                &self.shared,
                cfg,
                lineage,
                live_children,
                allowed,
                now,
            ) {
                Self::notify_health();
            }
        }
        match outcome {
            SpawnOutcome::Allow => LimitDecision::Allow,
            SpawnOutcome::AllowExemptBreach { new_breach } => {
                if new_breach.is_some() {
                    Self::notify_attention();
                }
                LimitDecision::Allow
            }
            SpawnOutcome::Refuse {
                reason,
                new_breach,
                pause_agent,
            } => {
                if let Some(name) = pause_agent {
                    Self::trigger_pause(name, reason.clone()).await;
                }
                if new_breach.is_some() {
                    Self::notify_attention();
                }
                LimitDecision::Refuse(reason)
            }
        }
    }

    fn subagents_may_exceed(&self, lineage: &[SessionId]) -> Option<String> {
        let name = lineage.iter().find_map(|s| self.shared.agent_of(*s))?;
        if name == AgentName::DEFAULT {
            return None;
        }
        self.shared
            .file(&name)
            .filter(|f| f.subagents_exceed_parent)
            .map(|_| name)
    }

    fn record_spawned_child(&self, lineage: &[SessionId], child: SessionId) {
        self.tracker
            .record_spawned_child(&self.shared, lineage, child);
        if let Some((health, cfg)) = &self.health
            && health.record_spawned_child(&self.shared, cfg, lineage, child, now_ms())
        {
            Self::notify_health();
        }
    }

    fn record_spawn_brief(&self, parent: SessionId, lineage: &[SessionId], brief: &str) {
        if self
            .tracker
            .guardrails()
            .record_spawn_brief_at(&self.shared, parent, lineage, brief, now_ms())
            .is_some()
        {
            Self::notify_attention();
        }
    }

    fn record_completed_turn(
        &self,
        session: SessionId,
        lineage: &[SessionId],
        is_subagent: bool,
        tools: &[agent::TurnToolCall],
        reply: &str,
    ) {
        if self
            .tracker
            .guardrails()
            .record_completed_turn_at(
                &self.shared,
                session,
                lineage,
                is_subagent,
                tools,
                reply,
                now_ms(),
            )
            .is_some()
        {
            Self::notify_attention();
        }
    }

    async fn check_model_call(&self, session: SessionId, lineage: &[SessionId]) -> LimitDecision {
        let now = now_ms();
        let outcome = self
            .tracker
            .check_model_call_at(&self.shared, session, lineage, now);
        if let Some((health, cfg)) = &self.health
            && health.record_model_call_at(&self.shared, cfg, session, lineage, now)
        {
            Self::notify_health();
        }
        match outcome {
            ModelCallOutcome::Allow => LimitDecision::Allow,
            ModelCallOutcome::AllowExemptBreach { new_breach } => {
                if new_breach.is_some() {
                    Self::notify_attention();
                }
                LimitDecision::Allow
            }
            ModelCallOutcome::Refuse {
                reason,
                new_breach,
                pause_agent,
            } => {
                if let Some(name) = pause_agent {
                    Self::trigger_pause(name, reason.clone()).await;
                }
                if new_breach.is_some() {
                    Self::notify_attention();
                }
                LimitDecision::Refuse(reason)
            }
        }
    }

    fn record_model_usage(&self, session: SessionId, lineage: &[SessionId], tokens: u64) {
        if let Some((health, cfg)) = &self.health
            && health.record_tokens_at(&self.shared, cfg, session, lineage, tokens, now_ms())
        {
            Self::notify_health();
        }
    }

    fn record_tool_result(
        &self,
        session: SessionId,
        lineage: &[SessionId],
        tool_name: &str,
        args_hash: u64,
        is_error: bool,
    ) {
        if let Some((health, cfg)) = &self.health
            && health.record_tool_result_at(
                &self.shared,
                cfg,
                session,
                lineage,
                tool_name,
                args_hash,
                is_error,
                now_ms(),
            )
        {
            Self::notify_health();
        }
    }
}
