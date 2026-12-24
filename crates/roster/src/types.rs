//! Public types of the roster (67 §6). Everything that crosses the RPC
//! surface (`agents_list`, `agent_*`) is exported to TypeScript.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// An agent name: `[a-z0-9-]{1,32}`. `theuth` is reserved for the built-in
/// default agent and is never a roster entry (67 §6.1).
#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
    kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, type = "string"))]
#[serde(try_from = "String", into = "String")]
pub struct AgentName(String);

impl AgentName {
    /// The reserved name of the built-in default agent.
    pub const DEFAULT: &'static str = "theuth";

    /// The built-in default agent's name.
    pub fn theuth() -> Self {
        Self(Self::DEFAULT.to_owned())
    }

    /// `true` for the built-in default agent.
    pub fn is_default(&self) -> bool {
        self.0 == Self::DEFAULT
    }

    /// Validate `[a-z0-9-]{1,32}`.
    pub fn new(s: &str) -> Result<Self, String> {
        let ok = (1..=32).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if ok {
            Ok(Self(s.to_owned()))
        } else {
            Err(format!("agent name {s:?}: expected [a-z0-9-]{{1,32}}"))
        }
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `agent:<name>`, the peer/owner form.
    pub fn peer(&self) -> String {
        format!("agent:{}", self.0)
    }
}

impl fmt::Display for AgentName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for AgentName {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl TryFrom<String> for AgentName {
    type Error = String;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(&s)
    }
}

impl From<AgentName> for String {
    fn from(n: AgentName) -> Self {
        n.0
    }
}

/// `budget:` in the file: `none` (default, infinite) or `<amount> <CUR>/month` (67 §6.4).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Budget {
    /// Never checked.
    #[default]
    None,
    /// Warn at 80 %, pause at 100 % of `amount` per calendar month.
    Monthly {
        /// Cap.
        amount: f64,
        /// ISO code as written (`USD`).
        currency: String,
    },
}

impl fmt::Display for Budget {
    /// The file form: `none` | `40 USD/month`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::Monthly { amount, currency } => write!(f, "{amount} {currency}/month"),
        }
    }
}

impl FromStr for Budget {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("none") || s.is_empty() {
            return Ok(Self::None);
        }
        let bad = || format!("budget: expected `none` or `<amount> <CUR>[/month]`, got {s:?}");
        let (amount, rest) = s.split_once(char::is_whitespace).ok_or_else(bad)?;
        let amount: f64 = amount.parse().map_err(|_| bad())?;
        let rest = rest.trim();
        let currency = rest.strip_suffix("/month").map_or(rest, str::trim);
        if currency.is_empty() || !currency.chars().all(|ch| ch.is_ascii_alphabetic()) {
            return Err(bad());
        }
        if !(amount.is_finite() && amount >= 0.0) {
            return Err(bad());
        }
        Ok(Self::Monthly {
            amount,
            currency: currency.to_ascii_uppercase(),
        })
    }
}

/// `runs_in:` front matter (79 §2.8): `any` (default) | `vm` (the agent's own
/// VM, `vm-<agent>`) | `vm:<name>` (a named, shared VM). Wire form is the same
/// string.
#[derive(
    Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(into = "String", try_from = "String")]
pub enum RunsIn {
    /// No constraint; placement policy decides.
    #[default]
    Any,
    /// The agent's own VM, created from `sandbox.vm.defaults` on first need.
    OwnVm,
    /// A named VM record.
    Vm(String),
}

impl RunsIn {
    /// `true` for the default (omitted when rendering).
    pub fn is_any(&self) -> bool {
        *self == Self::Any
    }
}

impl fmt::Display for RunsIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Any => f.write_str("any"),
            Self::OwnVm => f.write_str("vm"),
            Self::Vm(n) => write!(f, "vm:{n}"),
        }
    }
}

impl FromStr for RunsIn {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "any" => Ok(Self::Any),
            "vm" => Ok(Self::OwnVm),
            v => match v.strip_prefix("vm:").map(str::trim) {
                Some(n) if !n.is_empty() => Ok(Self::Vm(n.to_owned())),
                _ => Err(format!("runs_in: expected any|vm|vm:<name>, got {s:?}")),
            },
        }
    }
}

impl From<RunsIn> for String {
    fn from(r: RunsIn) -> Self {
        r.to_string()
    }
}

impl TryFrom<String> for RunsIn {
    type Error = String;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

fn default_streams() -> u8 {
    1
}

/// Default maximum live (unfinished) subagent sessions per session of a roster agent.
pub const DEFAULT_MAX_LIVE_CHILDREN: u32 = 6;

/// Default maximum live (unfinished) subagent sessions across all sessions of a roster agent.
pub const DEFAULT_MAX_LIVE_CHILDREN_AGENT: u32 = 12;

/// Default maximum `spawn_subagent` calls per roster agent in a rolling 60-minute window.
pub const DEFAULT_MAX_SPAWNS_PER_HOUR: u32 = 30;

/// Default maximum model calls per roster agent in a rolling 60-minute window.
pub const DEFAULT_MAX_MODEL_CALLS_PER_HOUR: u32 = 1500;

fn default_max_live_children_agent() -> u32 {
    DEFAULT_MAX_LIVE_CHILDREN_AGENT
}

/// Default rolling 60-minute model call cap for an agent (flat runaway guard: `1500` calls/hour,
/// independent of monthly `budget`, since spend is already enforced by the budget cap).
#[must_use]
pub fn default_max_model_calls_per_hour(_budget: &Budget) -> u32 {
    DEFAULT_MAX_MODEL_CALLS_PER_HOUR
}

/// Optional per-agent concurrency and rolling-hour rate limits (`limits:` in `agents/<name>.md`).
/// Missing fields fall back to engine defaults (`6` live children per session, `12` live children
/// across all sessions of the agent, `30` spawns/hour, `1500` model calls/hour).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(default)]
pub struct AgentLimits {
    /// Maximum live (unfinished) subagent sessions per session of this agent (default `6`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub max_live_children: Option<u32>,
    /// Maximum live (unfinished) subagent sessions across all sessions of this agent (default `12`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub max_live_children_agent: Option<u32>,
    /// Maximum `spawn_subagent` calls across this agent's sessions in a rolling 60-minute window (default `30`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub max_spawns_per_hour: Option<u32>,
    /// Maximum model calls across this agent's streams/desk sessions and descendants in a rolling 60-minute window (default `1500`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub max_model_calls_per_hour: Option<u32>,
}

impl AgentLimits {
    /// `true` when no override is set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.max_live_children.is_none()
            && self.max_live_children_agent.is_none()
            && self.max_spawns_per_hour.is_none()
            && self.max_model_calls_per_hour.is_none()
    }

    /// Validate that every configured limit is at least `1`.
    pub fn validate(&self) -> Result<(), String> {
        for (name, val) in [
            ("max_live_children", self.max_live_children),
            ("max_live_children_agent", self.max_live_children_agent),
            ("max_spawns_per_hour", self.max_spawns_per_hour),
            ("max_model_calls_per_hour", self.max_model_calls_per_hour),
        ] {
            if let Some(0) = val {
                return Err(format!("limits.{name}: expected >= 1, got 0"));
            }
        }
        Ok(())
    }

    /// Resolve effective limits using defaults.
    #[must_use]
    pub fn effective(&self, budget: &Budget) -> EffectiveAgentLimits {
        EffectiveAgentLimits {
            max_live_children: self.max_live_children.unwrap_or(DEFAULT_MAX_LIVE_CHILDREN),
            max_live_children_agent: self
                .max_live_children_agent
                .unwrap_or(DEFAULT_MAX_LIVE_CHILDREN_AGENT),
            max_spawns_per_hour: self
                .max_spawns_per_hour
                .unwrap_or(DEFAULT_MAX_SPAWNS_PER_HOUR),
            max_model_calls_per_hour: self
                .max_model_calls_per_hour
                .unwrap_or_else(|| default_max_model_calls_per_hour(budget)),
        }
    }
}

/// Resolved per-agent limits after applying file overrides and engine defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EffectiveAgentLimits {
    /// Maximum live (unfinished) subagent sessions per session of this agent.
    pub max_live_children: u32,
    /// Maximum live (unfinished) subagent sessions across all sessions of this agent.
    #[serde(default = "default_max_live_children_agent")]
    pub max_live_children_agent: u32,
    /// Maximum `spawn_subagent` calls across this agent's sessions in a rolling 60-minute window.
    pub max_spawns_per_hour: u32,
    /// Maximum model calls across this agent's streams/desk sessions and descendants in a rolling 60-minute window.
    pub max_model_calls_per_hour: u32,
}

impl Default for EffectiveAgentLimits {
    fn default() -> Self {
        Self {
            max_live_children: DEFAULT_MAX_LIVE_CHILDREN,
            max_live_children_agent: DEFAULT_MAX_LIVE_CHILDREN_AGENT,
            max_spawns_per_hour: DEFAULT_MAX_SPAWNS_PER_HOUR,
            max_model_calls_per_hour: DEFAULT_MAX_MODEL_CALLS_PER_HOUR,
        }
    }
}

/// `agents/<name>.md` parsed (67 §6.1): the front matter plus the charter body.
#[derive(Clone, Debug, PartialEq, Serialize, schemars::JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AgentFile {
    /// File stem.
    pub name: AgentName,
    /// Display title; defaults to the name.
    pub title: String,
    /// Manager: an agent name, or `theuth` (the default).
    pub reports_to: String,
    /// Optional organisation tag (`org:` in `agents/<name>.md`, design 255);
    /// presentation-only grouping in the Agents view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub org: Option<String>,
    /// Model for every session it opens.
    pub model: Option<String>,
    /// Effort for every session it opens.
    pub effort: Option<String>,
    /// Risk ceiling: `read_only` | `mutating` | `destructive` (67 §6.3).
    pub tools: Option<String>,
    /// MCP servers (or `server.tool`) it may see (67 §6.3): `None` = every
    /// server, `Some([])` = none, `Some(list)` = only those.
    pub mcp: Option<Vec<String>>,
    /// Monthly cap.
    pub budget: Budget,
    /// "When I am relevant", read by other agents when handing off.
    pub capabilities: Option<String>,
    /// Receives no wakes while true.
    pub paused: bool,
    /// `agent:<name>` when this file came from `agent_propose` and is not yet approved (67 §6.5).
    pub proposed_by: Option<String>,
    /// Placement pin (79 decision 14): where every work session of this agent runs.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "\"any\" | \"vm\" | `vm:${string}`"))]
    pub runs_in: RunsIn,
    /// 137 D12 / §10: the memory mode of every desk session it opens;
    /// `None` = `agent.memory_default.desk` (default `log`).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub memory: Option<agent::MemoryMode>,
    /// Local, separate knowledge bundle (196); independent of context memory mode.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub isolated_memory: bool,
    /// 137 R1-D2: per-agent view budget in bytes (16_000..=256_000); `None` =
    /// `agent.endless.view_bytes`.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub view_bytes: Option<u32>,
    /// 201 §4.2: per-agent tail sizing; `None` = `agent.endless.tail_mode`.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tail_mode: Option<agent::TailMode>,
    /// 201 §4.2: per-agent fixed low mark in bytes (8_000..=256_000).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tail_low_bytes: Option<u32>,
    /// 201 §4.2: per-agent fixed high mark in bytes (16_000..=512_000), above the low one.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tail_high_bytes: Option<u32>,
    /// 201 §4.2: per-agent scaled low share (0.02..=0.40).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tail_low_share: Option<f64>,
    /// 201 §4.2: per-agent scaled high share (0.05..=0.60), above the low one.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tail_high_share: Option<f64>,
    /// 201 §7.1: per-agent compactor profile; `None` = `agent.endless.profile`.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub profile: Option<agent::Profile>,
    /// 137G: the compactor model of its desk sessions (the chain's agent link,
    /// below a chat's own pick); `None` = `agent.endless.model` → title → session.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub memory_model: Option<String>,
    /// 194: the effort of `memory_model` (`None` = thinking off); dropped
    /// with `memory_model` and when a new one does not take it.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub memory_effort: Option<String>,
    /// 238 S8: maximum concurrent streams (`1..=8`, default `1`). Log mode only (S7).
    #[serde(default = "default_streams")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub streams: u8,
    /// Whether person-typed turns in this agent's desk publish "What's next?"
    /// reply suggestions (`true` by default for `theuth`, `false` for hired agents).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub suggestions: bool,
    /// Usage-limit model fallback (`fallback:` in `agents/<name>.md`): in order, the
    /// `{harness?, model}` entries a desk — and its native children that name no
    /// model — continue on when the current model answers with a provider usage
    /// limit. Empty = `roster.fallback`; a spent list falls through to the park.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub fallback: Vec<agent::FallbackModel>,
    /// Optional per-agent concurrency and hourly rate limits (`limits:` in `agents/<name>.md`).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub limits: Option<AgentLimits>,
    /// 245: Tool profiles stacked for this agent (`profiles: [a, b]` in `agents/<name>.md`).
    /// `None` = unprofiled (Everything); `Some([])` = base-floor only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub profiles: Option<Vec<String>>,
    /// 245: Extra groups or single tools added on top of stacked `profiles:`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tools_extra: Vec<String>,
    /// 245: Groups, MCP servers, or non-base tools unconditionally turned off (`never:` always wins).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub never: Vec<String>,
    /// Approved environment names auto-activated on every session this agent starts
    /// (`environments:` in `agents/<name>.md`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ts", ts(as = "Option<Vec<String>>", optional))]
    pub environments: Vec<String>,
    /// Graph roles held by this agent (`roles:` in `agents/<name>.md`, 243 D6).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ts", ts(as = "Option<Vec<String>>", optional))]
    pub roles: Vec<String>,
    /// The owner's per-agent switch (`subagents_exceed_parent: true` in `agents/<name>.md`):
    /// subagents of this agent's sessions may get a broader profile and risk ceiling than
    /// their parent. Written only by the owner — the Agents view or the owner's chat, never a
    /// desk's `agent_put` or a proposal.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub subagents_exceed_parent: bool,
    /// The charter (markdown body).
    pub body: String,
}

impl AgentFile {
    /// Effective per-agent limits (file overrides over fixed defaults: 1500 calls/h, 30 spawns/h, 6 live children/session, 12 live children/agent).
    #[must_use]
    pub fn effective_limits(&self) -> EffectiveAgentLimits {
        self.limits.as_ref().map_or_else(
            || AgentLimits::default().effective(&self.budget),
            |l| l.effective(&self.budget),
        )
    }
}

#[derive(Deserialize)]
struct AgentFileDe {
    name: AgentName,
    title: String,
    reports_to: String,
    #[serde(default)]
    org: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    tools: Option<String>,
    mcp: Option<Vec<String>>,
    budget: Budget,
    capabilities: Option<String>,
    paused: bool,
    proposed_by: Option<String>,
    #[serde(default)]
    runs_in: RunsIn,
    #[serde(default)]
    memory: Option<agent::MemoryMode>,
    #[serde(default)]
    isolated_memory: bool,
    #[serde(default)]
    view_bytes: Option<u32>,
    #[serde(default)]
    tail_mode: Option<agent::TailMode>,
    #[serde(default)]
    tail_low_bytes: Option<u32>,
    #[serde(default)]
    tail_high_bytes: Option<u32>,
    #[serde(default)]
    tail_low_share: Option<f64>,
    #[serde(default)]
    tail_high_share: Option<f64>,
    #[serde(default)]
    profile: Option<agent::Profile>,
    #[serde(default)]
    memory_model: Option<String>,
    #[serde(default)]
    memory_effort: Option<String>,
    #[serde(default = "default_streams")]
    streams: u8,
    #[serde(default)]
    suggestions: Option<bool>,
    #[serde(default)]
    fallback: Vec<agent::FallbackModel>,
    #[serde(default)]
    limits: Option<AgentLimits>,
    #[serde(default)]
    profiles: Option<Vec<String>>,
    #[serde(default)]
    tools_extra: Vec<String>,
    #[serde(default)]
    never: Vec<String>,
    #[serde(default)]
    environments: Vec<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    subagents_exceed_parent: bool,
    body: String,
}

impl<'de> Deserialize<'de> for AgentFile {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = AgentFileDe::deserialize(deserializer)?;
        let suggestions = raw.suggestions.unwrap_or_else(|| raw.name.is_default());
        let limits = raw.limits.filter(|l| !l.is_empty());
        Ok(Self {
            name: raw.name,
            title: raw.title,
            reports_to: raw.reports_to,
            org: raw
                .org
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            model: raw.model,
            effort: raw.effort,
            tools: raw.tools,
            mcp: raw.mcp,
            budget: raw.budget,
            capabilities: raw.capabilities,
            paused: raw.paused,
            proposed_by: raw.proposed_by,
            runs_in: raw.runs_in,
            memory: raw.memory,
            isolated_memory: raw.isolated_memory,
            view_bytes: raw.view_bytes,
            tail_mode: raw.tail_mode,
            tail_low_bytes: raw.tail_low_bytes,
            tail_high_bytes: raw.tail_high_bytes,
            tail_low_share: raw.tail_low_share,
            tail_high_share: raw.tail_high_share,
            profile: raw.profile,
            memory_model: raw.memory_model,
            memory_effort: raw.memory_effort,
            streams: raw.streams,
            suggestions,
            fallback: raw.fallback,
            limits,
            profiles: raw.profiles,
            tools_extra: raw.tools_extra,
            never: raw.never,
            environments: raw.environments,
            roles: raw.roles,
            subagents_exceed_parent: raw.subagents_exceed_parent,
            body: raw.body,
        })
    }
}

/// What the Agents view shows per agent (67 §12).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    /// Desk open or closed, no wake in flight.
    Idle,
    /// A wake is being handled.
    Working,
    /// Every open task is blocked.
    Blocked,
    /// `paused: true` (by hand or by budget).
    Paused,
    /// Proposed, awaiting approval.
    Proposed,
    /// Its desk's engine is unreachable.
    Unreachable,
    /// The file does not parse; `AgentSummary::error` says why. Takes no wakes.
    Invalid,
}

/// 182 D8: one agent on one engine — a row of `engine_agents_list` (the
/// replicated per-engine roster; theuth is on every engine).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EngineAgent {
    /// The engine's mesh id.
    pub engine: String,
    /// Its file there, without the charter body.
    pub file: AgentFile,
}

/// One row of `agents_list`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AgentSummary {
    /// Uses its own local knowledge bundle.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub isolated_memory: bool,
    /// The file.
    pub file: AgentFile,
    /// Status.
    pub status: AgentStatus,
    /// Desk session id when one is open.
    pub desk: Option<String>,
    /// Resolved effective per-agent limits (file overrides over fixed defaults).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub effective_limits: Option<EffectiveAgentLimits>,
    /// Tasks it owns in `todo` / `doing` / `blocked` / `review`.
    pub open_tasks: u32,
    /// Spent this calendar month, in the budget's currency (0 when `budget: none`).
    pub spent_month: f64,
    /// Why the file is `Invalid`; `None` otherwise.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub error: Option<String>,
    /// 178 W4: the children holding the desk's current wake (peer name, else
    /// a short title); empty when the desk waits on none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ts", ts(as = "Option<Vec<String>>", optional))]
    pub waiting_on: Vec<String>,
    /// 179 D9: while paused, its wakes waiting for the un-pause.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(as = "Option<u32>", optional))]
    pub held_wakes: u32,
    /// 179 D9: while paused, a turn of its desk tree is suspended mid-way
    /// (it resumes on the un-pause).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub suspended: bool,
}

impl AgentSummary {
    /// 178 W4: `waiting on <first>` (`+N` more), or `None` when the desk waits
    /// on no child; the UI chip says the same.
    pub fn waiting_label(&self) -> Option<String> {
        let first = self.waiting_on.first()?;
        Some(match self.waiting_on.len() - 1 {
            0 => format!("waiting on {first}"),
            n => format!("waiting on {first} +{n}"),
        })
    }

    /// 179 D9: `Paused · N wakes held` (`· suspended mid-turn`), or `None`
    /// when not paused; the UI chip says the same.
    pub fn paused_label(&self) -> Option<String> {
        if self.status != AgentStatus::Paused {
            return None;
        }
        let n = self.held_wakes;
        let mut s = format!("Paused · {n} wake{} held", if n == 1 { "" } else { "s" });
        if self.suspended {
            s.push_str(" · suspended mid-turn");
        }
        Some(s)
    }
}

/// One desk episode (67 §6.2).
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Episode {
    /// uuidv7.
    pub id: String,
    /// Agent name.
    pub agent: String,
    /// The desk session.
    pub session: String,
    /// ms since epoch.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub opened_ms: u64,
    /// ms since epoch; `None` while open.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub closed_ms: Option<u64>,
    /// `idle` | `context` | `thread_end` | `lease` | `shutdown`.
    pub reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_forms() {
        assert_eq!("none".parse::<Budget>(), Ok(Budget::None));
        assert_eq!(
            "40 USD/month".parse::<Budget>(),
            Ok(Budget::Monthly {
                amount: 40.0,
                currency: "USD".into()
            })
        );
        assert_eq!(
            "5 USD".parse::<Budget>(),
            Ok(Budget::Monthly {
                amount: 5.0,
                currency: "USD".into()
            })
        );
        assert!(
            "12.5 eur / month".parse::<Budget>().is_err(),
            "space before the slash is not the documented form"
        );
        assert!("40/month".parse::<Budget>().is_err());
        assert!("-1 USD/month".parse::<Budget>().is_err());
        assert!("-1 USD".parse::<Budget>().is_err());
        assert!("5 USD/week".parse::<Budget>().is_err());
        assert_eq!(
            Budget::Monthly {
                amount: 40.0,
                currency: "USD".into()
            }
            .to_string(),
            "40 USD/month"
        );
    }

    #[test]
    fn agent_file_json_round_trip_every_field() {
        let full = AgentFile {
            name: AgentName::new("ops").unwrap(),
            title: "Operations".into(),
            reports_to: "eng-lead".into(),
            org: Some("4aDay".into()),
            model: Some("anthropic/claude-sonnet-4-6".into()),
            effort: Some("high".into()),
            tools: Some("mutating".into()),
            mcp: Some(vec!["github".into(), "slack.post".into()]),
            budget: Budget::Monthly {
                amount: 42.5,
                currency: "USD".into(),
            },
            capabilities: Some("Owns deploys and incident triage.".into()),
            paused: true,
            proposed_by: Some("agent:eng-lead".into()),
            runs_in: RunsIn::Vm("build-box".into()),
            memory: Some(agent::MemoryMode::Endless),
            isolated_memory: true,
            view_bytes: Some(64_000),
            tail_mode: Some(agent::TailMode::Scaled),
            tail_low_bytes: Some(16_000),
            tail_high_bytes: Some(48_000),
            tail_low_share: Some(0.12),
            tail_high_share: Some(0.35),
            profile: Some(agent::Profile::Small),
            memory_model: Some("openai/gpt-5-mini".into()),
            memory_effort: Some("medium".into()),
            streams: 4,
            suggestions: true,
            fallback: vec![agent::FallbackModel {
                harness: Some("agy".into()),
                model: "claude-sonnet-5-5".into(),
            }],
            limits: Some(AgentLimits {
                max_live_children: Some(4),
                max_live_children_agent: Some(8),
                max_spawns_per_hour: Some(20),
                max_model_calls_per_hour: Some(500),
            }),
            profiles: Some(vec!["coding".into(), "ops".into()]),
            tools_extra: vec!["shell".into()],
            never: vec!["browser".into()],
            environments: vec!["acme-dev".into(), "acme-prod".into()],
            roles: vec!["builder".into(), "reviewer".into()],
            body: "# Charter\n\nKeep production green.\n".into(),
            subagents_exceed_parent: true,
        };

        // Exhaustive destructure (no `..`): adding a field to `AgentFile` forces
        // this test to populate it so `AgentFileDe` cannot silently drop it.
        let AgentFile {
            name: _,
            title: _,
            reports_to: _,
            org: _,
            model: _,
            effort: _,
            tools: _,
            mcp: _,
            budget: _,
            capabilities: _,
            paused: _,
            proposed_by: _,
            runs_in: _,
            memory: _,
            isolated_memory: _,
            view_bytes: _,
            tail_mode: _,
            tail_low_bytes: _,
            tail_high_bytes: _,
            tail_low_share: _,
            tail_high_share: _,
            profile: _,
            memory_model: _,
            memory_effort: _,
            streams: _,
            suggestions: _,
            fallback: _,
            limits: _,
            profiles: _,
            tools_extra: _,
            never: _,
            environments: _,
            roles: _,
            body: _,
            subagents_exceed_parent: _,
        } = &full;

        let json = serde_json::to_string(&full).unwrap();
        assert!(json.contains("\"org\":\"4aDay\""), "{json}");
        let back: AgentFile = serde_json::from_str(&json).unwrap();
        assert_eq!(back, full);

        // `org: None` is omitted from serialized JSON; blank or omitted JSON `"org"`
        // deserializes to `None`.
        let mut without_org = full.clone();
        without_org.org = None;
        let without_org_val = serde_json::to_value(&without_org).unwrap();
        assert!(!without_org_val.as_object().unwrap().contains_key("org"));
        let without_org_back: AgentFile = serde_json::from_value(without_org_val).unwrap();
        assert_eq!(without_org_back.org, None);

        let mut blank_org_val = serde_json::to_value(&full).unwrap();
        blank_org_val["org"] = serde_json::json!("  ");
        let blank_org: AgentFile = serde_json::from_value(blank_org_val).unwrap();
        assert_eq!(blank_org.org, None);

        let mut omitted_org_val = serde_json::to_value(&full).unwrap();
        omitted_org_val.as_object_mut().unwrap().remove("org");
        let omitted_org: AgentFile = serde_json::from_value(omitted_org_val).unwrap();
        assert_eq!(omitted_org.org, None);

        // When `suggestions` is omitted from JSON, `theuth` defaults to `true`
        // and hired agents default to `false`; explicit `false` on `theuth` stays `false`.
        let mut theuth_val = serde_json::to_value(&full).unwrap();
        theuth_val["name"] = serde_json::json!(AgentName::DEFAULT);
        theuth_val.as_object_mut().unwrap().remove("suggestions");
        let theuth_omitted: AgentFile = serde_json::from_value(theuth_val.clone()).unwrap();
        assert!(theuth_omitted.suggestions);

        theuth_val["suggestions"] = serde_json::json!(false);
        let theuth_explicit_false: AgentFile = serde_json::from_value(theuth_val).unwrap();
        assert!(!theuth_explicit_false.suggestions);

        let mut hired_val = serde_json::to_value(&full).unwrap();
        hired_val.as_object_mut().unwrap().remove("suggestions");
        let hired_omitted: AgentFile = serde_json::from_value(hired_val).unwrap();
        assert!(!hired_omitted.suggestions);
    }
}
