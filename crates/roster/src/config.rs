//! `roster:` config section (67 §6, §11).

use serde::{Deserialize, Serialize};

/// `roster:` config section. Every key has a default; an absent section is the
/// defaults.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct RosterConfig {
    /// `escalate` waits this long for a live answer before parking the task (67 §11).
    pub decision_wait_secs: u64,
    /// A desk idle this long closes its episode (67 §6.2).
    pub episode_idle_secs: u64,
    /// A desk at this percent of its context window closes its episode (67 §6.2).
    pub episode_context_pct: u8,
    /// Ceiling on `roster/journal/<name>.md` (67 §6.2).
    pub journal_max_bytes: u64,
    /// A primed idle `log`/`endless` desk whose journal is older than this, and which has been
    /// active since, gets a journal turn on the roster's tick without closing its episode
    /// (default one day; `0` = off).
    pub journal_refresh_secs: u64,
    /// Follow-up rounds (child sessions) a desk may spend on one task per
    /// episode before it must write the deliverable and dispose (70 DESK-PROTOCOL 2).
    pub max_rounds: u32,
    /// 148 E3: the model the built-in `theuth` agent's desk and its work run
    /// on; `None` = the default for new sessions. Written back by
    /// [`crate::SetTheuthModel`]; the roster keeps the live value.
    pub theuth_model: Option<String>,
    /// 194 rows 4–5: the effort theuth's desk and its work run on; `None` = the
    /// default for new sessions. Written back by [`crate::SetTheuthEffort`] (and
    /// cleared or dropped by [`crate::SetTheuthModel`]); the roster keeps the live value.
    pub theuth_effort: Option<String>,
    /// Usage-limit model fallback default (`roster.fallback`): an agent whose
    /// file has no `fallback:` list uses this one. Entries are `{harness?, model}`.
    pub fallback: Vec<agent::FallbackModel>,
    /// Runtime overrides for the built-in `theuth` root agent (`roster.theuth`),
    /// matching agent front matter keys (`tools`, `mcp`, `budget`, `memory`,
    /// `memory_model`, `memory_effort`, `streams`, `suggestions`, `view_bytes`,
    /// `tail_*`, `profile`, `runs_in`). Merged over `file::default_agent`.
    pub theuth: TheuthOverrides,
    /// 155 §7.4: an attention item's `alert` becomes visible only after this
    /// many ms, if the item is still there (herdr's re-checking delay).
    pub alert_delay_ms: u64,
    /// 207: `roster.attention` — the flat list's score weights and timers.
    pub attention: AttentionConfig,
    /// `roster.team_health` — engine-built per-agent health anomaly thresholds.
    pub team_health: TeamHealthConfig,
}

/// `roster.team_health:` — deterministic anomaly thresholds for manager desk wakes.
/// Every key has a default; setting a threshold to `0` disables that rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TeamHealthConfig {
    /// Trailing-hour `spawn_subagent` count threshold (default `10`).
    pub spawns: u32,
    /// Current live subagent children threshold (default `6`).
    pub live_children: u32,
    /// Trailing-hour model call count threshold (default `300`).
    pub model_calls: u32,
    /// Trailing-hour total token threshold (default `3_000_000`).
    pub tokens: u64,
    /// Trailing-hour tool error count threshold (default `30`).
    pub tool_errors: u32,
    /// Count of stale `doing` tasks threshold (default `1`).
    pub stale_doing: u32,
    /// Consecutive identical `(tool_name, args_hash)` calls in one session threshold (default `8`).
    pub repeated_calls: u32,
    /// Seconds without a progress note or event before a `doing` task counts as stale (default `10_800` = 3 hours).
    pub stale_doing_secs: u64,
}

impl Default for TeamHealthConfig {
    fn default() -> Self {
        Self {
            spawns: 10,
            live_children: 6,
            model_calls: 300,
            tokens: 3_000_000,
            tool_errors: 30,
            stale_doing: 1,
            repeated_calls: 8,
            stale_doing_secs: 3 * 60 * 60,
        }
    }
}

/// Runtime overrides for the built-in `theuth` root agent under `roster.theuth`
/// in `config.yaml`. Keys match agent front matter; absent/`None` entries fall
/// back to [`crate::file::default_agent`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TheuthOverrides {
    /// Risk ceiling: `read_only` | `mutating` | `destructive`.
    pub tools: Option<String>,
    /// MCP allowlist: `None` = all servers, `Some([])` = none, `Some(list)` = only those.
    pub mcp: Option<Vec<String>>,
    /// Monthly cap: `none` or `<amount> <CUR>/month`.
    pub budget: Option<String>,
    /// Placement pin: `any` | `vm` | `vm:<name>`.
    pub runs_in: Option<String>,
    /// Context memory mode: `epochs` | `fractal` | `endless` | `log`.
    pub memory: Option<String>,
    /// Compactor model for the desk session.
    pub memory_model: Option<String>,
    /// Compactor effort for `memory_model`.
    pub memory_effort: Option<String>,
    /// Maximum concurrent streams (`1..=8`).
    pub streams: Option<u8>,
    /// Per-agent view budget in bytes (`16_000..=256_000`).
    pub view_bytes: Option<u32>,
    /// Tail sizing mode: `fixed` | `scaled`.
    pub tail_mode: Option<String>,
    /// Fixed tail low mark in bytes (`8_000..=256_000`).
    pub tail_low_bytes: Option<u32>,
    /// Fixed tail high mark in bytes (`16_000..=512_000`).
    pub tail_high_bytes: Option<u32>,
    /// Scaled tail low share (`0.02..=0.40`).
    pub tail_low_share: Option<f64>,
    /// Scaled tail high share (`0.05..=0.60`).
    pub tail_high_share: Option<f64>,
    /// Compactor profile: `auto` | `standard` | `small`.
    pub profile: Option<String>,
    /// Whether person-typed turns in `theuth`'s desk publish "What's next?" reply suggestions.
    pub suggestions: Option<bool>,
    /// Optional per-agent concurrency and hourly rate limits for `theuth`.
    pub limits: Option<crate::types::AgentLimits>,
    /// Approved environment names auto-activated on `theuth`'s desk sessions.
    #[serde(default)]
    pub environments: Vec<String>,
    /// Graph roles held by `theuth` (`roster.theuth.roles`, 243 D6).
    #[serde(default)]
    pub roles: Vec<String>,
}

impl Default for RosterConfig {
    fn default() -> Self {
        Self {
            decision_wait_secs: 120,
            episode_idle_secs: 21_600,
            episode_context_pct: 60,
            journal_max_bytes: 8192,
            journal_refresh_secs: 86_400,
            max_rounds: 3,
            theuth_model: None,
            theuth_effort: None,
            fallback: Vec::new(),
            theuth: TheuthOverrides::default(),
            alert_delay_ms: 2000,
            attention: AttentionConfig::default(),
            team_health: TeamHealthConfig::default(),
        }
    }
}

/// 207: `roster.attention:` — read on every recheck (boot snapshot: a change needs an engine restart).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AttentionConfig {
    /// A `finished` item leaves the list this long after the stop.
    pub stopped_ttl_mins: u64,
    /// The coarse re-score / expiry tick.
    pub rescore_secs: u64,
    /// Deprecated (design 248 §7): kept one release so existing configs parse cleanly;
    /// ordering now follows the deterministic lane + effort rule (§3.4).
    pub weights: ScoreWeights,
}

impl Default for AttentionConfig {
    fn default() -> Self {
        Self {
            stopped_ttl_mins: 45,
            rescore_secs: 60,
            weights: ScoreWeights::default(),
        }
    }
}

/// 207 §3: the score weights (`roster.attention.weights`); every key has a default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScoreWeights {
    /// Base: the item stops an agent (approval, ask, secret, hand-off, decision, resume, first contact, a study launch).
    pub stops_agent: u32,
    /// Base: mesh notices (node, home).
    pub mesh: u32,
    /// Base: yours to do (review, hire, blocked, a paused budget).
    pub yours: u32,
    /// Base: an artifact shown to you.
    pub shown: u32,
    /// Base: notices (a budget at 80 %, the restart notice).
    pub notice: u32,
    /// Base: a session stopped failed or timed out.
    pub stopped_failed: u32,
    /// Base: a session stopped otherwise.
    pub stopped: u32,
    /// Base: answered by your double.
    pub double: u32,
    /// The item's session is live.
    pub live: u32,
    /// Per session stopped behind the item.
    pub blocks_each: u32,
    /// Cap of the blocks points.
    pub blocks_max: u32,
    /// Deadline points when due (0 above half the span left).
    pub deadline_max: u32,
    /// A destructive approval.
    pub destructive: u32,
    /// A mutating approval.
    pub mutating: u32,
    /// Per task priority weight.
    pub task_per_weight: u32,
    /// The task's active (non-archived) project is in `tasks.project_order`.
    pub task_ranked_project: u32,
    /// Cap of the task points.
    pub task_max: u32,
    /// Per minute waited.
    pub age_per_min: u32,
    /// Cap of the age points.
    pub age_max: u32,
}

impl Default for ScoreWeights {
    fn default() -> Self {
        Self {
            stops_agent: 600,
            mesh: 450,
            yours: 300,
            shown: 120,
            notice: 120,
            stopped_failed: 150,
            stopped: 80,
            double: 20,
            live: 300,
            blocks_each: 40,
            blocks_max: 200,
            deadline_max: 250,
            destructive: 100,
            mutating: 30,
            task_per_weight: 10,
            task_ranked_project: 10,
            task_max: 100,
            age_per_min: 1,
            age_max: 60,
        }
    }
}
