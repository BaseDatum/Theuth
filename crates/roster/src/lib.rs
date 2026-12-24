//! Roster plugin (design doc 67 §6): agents as files in `<data_dir>/agents/`,
//! each with one pinned desk session on the hub, episodes with a journal,
//! budgets, proposals. It implements [`tasks::DeskRouter`] (wakes reach a
//! desk through it) and, later, the knowledge owner/visibility and the MCP
//! allowlist consulted by other plugins.
//!
//! Public surface consumed by other plugins:
//! - commands on the [`ROSTER_ACTOR`] actor ([`Roster`]): [`ListAgents`],
//!   [`GetAgent`], [`PutAgent`], [`PauseAgent`], [`ApproveAgent`], [`ProposeAgent`],
//!   [`RoutableAgents`], [`TheuthModel`], [`SetTheuthModel`], [`TheuthEffort`],
//!   [`SetTheuthEffort`]
//! - [`file::parse`]: `agents/<name>.md` → [`AgentFile`]
//! - [`Desks`]: the shared read model handed to the tasks plugin

/// Documents RPC methods and typed clients.
pub mod rpc_documents;

/// Assemble this plugin's RPC methods.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::merge_described([
        rpc::rpc_module(server.clone()),
        rpc_documents::rpc_module(server),
    ])
    .expect("roster RPC composition")
}

/// Boards RPC methods and typed client.
pub mod rpc;
/// Provider-owned helpers used by RPC method owners.
pub mod rpc_support;
pub use rpc::BoardsApiClient;
pub mod alert;
pub mod attention;
pub mod budget;
pub mod config;
pub mod desk;
pub mod file;
pub mod guardrail;
pub mod handoff;
pub mod health;
pub mod lease;
pub mod limits;
pub mod org;
pub mod pin;
pub mod profile_draft;
pub mod proposals;
pub mod routing;
pub mod score;
pub mod store;
pub mod tools;
pub mod types;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use platform::time::now_ms;

use kameo::actor::{ActorRef, Spawn};
use kameo::message::{Context, Message};
use notify::Watcher;
use runtime::Runtime;
use serde::{Deserialize, Serialize};

pub use attention::{AttentionAction, LIMIT_LIFT_ACTION_ID};
pub use config::{RosterConfig, TeamHealthConfig, TheuthOverrides};
pub use desk::Shared;
pub use health::{AgentHealth, AnomalyRule, HealthAnomaly, TeamHealthReport};
pub use limits::{LimitBreach, LimitKind};
pub use org::{
    ERR_ORG_CONTROL_CHARS, ERR_ORG_TOO_LONG, ERR_THEUTH_ORG_IMMUTABLE, ORG_MAX_CHARS, normalize_org,
};
pub use profile_draft::{
    ProfileDraftArgs, ProfileDraftCard, ProfileDraftChoice, ProfileDraftDecideResult,
    ProfileDraftStore, ProfileDraftTool,
};
pub use types::{
    AgentFile, AgentLimits, AgentName, AgentStatus, AgentSummary, Budget,
    DEFAULT_MAX_LIVE_CHILDREN, DEFAULT_MAX_LIVE_CHILDREN_AGENT, DEFAULT_MAX_MODEL_CALLS_PER_HOUR,
    DEFAULT_MAX_SPAWNS_PER_HOUR, EffectiveAgentLimits, EngineAgent, Episode, RunsIn,
    default_max_model_calls_per_hour,
};

/// Registry name of the [`Roster`] actor.
pub const ROSTER_ACTOR: &str = "roster";

/// Sqlite file under `data_dir` (67 §6).
pub const DB: &str = "roster.sqlite";

/// `ask` → `Result<Vec<AgentSummary>, String>`: `theuth` first, then every
/// file in the directory (invalid ones as [`AgentStatus::Invalid`]) with its
/// live status.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct ListAgents;

/// `ask` → `Result<Vec<EngineAgent>, String>`: 182 D8 — every engine's
/// agents from the replicated per-engine list (this engine's rows included),
/// by name then engine.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct ListEngineAgents;

/// `ask` → `u32`: desks with a turn running now (178 F4: a desk only
/// serving a wake — waiting on a child — does not count; the dreaming gate).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct DesksRunning;

/// `ask` → `Result<AgentFile, String>`. `theuth` is synthesised. `Err("no such agent")`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetAgent(pub String);

/// `ask` → `Result<(), String>`: write `agents/<name>.md` from the file
/// (create or replace); the watcher reconciles and the record replicates. A
/// changed `model:` re-points the open desk (and its children) at once.
/// For `theuth`, accepts runtime fields only (persisted under `roster.theuth`
/// in `config.yaml`) and refuses changes to identity fields (`body`, `paused`,
/// `reports_to`, `title`, `capabilities`, `proposed_by`, `isolated_memory`,
/// `model`, `effort`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PutAgent(pub AgentFile);

/// 245: Set an agent's `profiles`, `tools_extra`, and `never` lists in `agents/<name>.md`.
/// Refused for `theuth` when any narrowing is requested (Ruling 5). Changes apply to the
/// agent's NEXT session, leaving any running session's frozen loadout unchanged (Ruling 4).
#[derive(Clone, Debug)]
pub struct SetAgentProfiles {
    /// Agent name.
    pub name: String,
    /// Stacked profile names (`None` = unprofiled Everything; `Some([])` = base-only).
    pub profiles: Option<Vec<String>>,
    /// Extra groups or single tools.
    pub tools_extra: Vec<String>,
    /// Groups, MCP servers, or non-base tools unconditionally turned off.
    pub never: Vec<String>,
}

/// An approved server add grants only the caller's agent, through its file.
struct GrantMcp {
    agent: String,
    server: String,
}

/// `ask` → `Result<(), String>`: rewrite the file's `paused:` line; a paused
/// agent's queued wakes are held. `Err("no such agent")`; `theuth` is refused.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PauseAgent {
    /// Agent name.
    pub name: String,
    /// New value.
    pub paused: bool,
}

/// `ask` → `Result<(), String>`: lift an agent's active rate-limit breach(es),
/// reset the corresponding rolling 60-minute window(s), and resume the agent if
/// paused (`theuth` and `session:<uuid>` clear the breach and reset the window
/// without pausing/unpausing).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LiftAgentLimits {
    /// Roster agent name (`"ops"`, `"theuth"`, …), or `"session:<uuid>"` for an exempt owner chat.
    pub name: String,
    /// Specific limit to lift/reset; `None` lifts every active breach for `name`.
    pub limit: Option<LimitKind>,
}

/// `ask` → `Vec<LimitBreach>`: active per-agent rate-limit breach episodes for the Attention inbox.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListLimitBreaches;

/// `ask` → `Vec<guardrail::GuardrailAlert>`: active flag-only behavioral guardrail alerts
/// (pacer / spawn loop) for the Attention inbox.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListGuardrailAlerts;

/// `ask` → `Result<TeamHealthReport, String>`: engine-built per-agent trailing-hour health
/// counters and active anomalies (filtered by `manager` when set, else every agent with `reports_to`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TeamHealthQuery {
    /// Optional manager agent name to filter direct reports.
    pub manager: Option<String>,
}

/// Crate-internal `tell`: evaluate team health rules now and raise any newly-breached
/// `anomaly` wakes on manager desks.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CheckTeamHealth;

/// Test-only `ask` → `()` evaluating team health at an explicit `now_ms`.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct CheckTeamHealthAt(pub u64);

/// Test-only `ask` → `Result<TeamHealthReport, String>` querying team health at an explicit `now_ms`.
#[cfg(test)]
#[derive(Clone, Debug)]
pub(crate) struct TeamHealthQueryAt {
    pub manager: Option<String>,
    pub now_ms: u64,
}

/// Crate-internal `ask` → `Result<(), String>`: pause a non-exempt agent on a
/// rolling-hour rate-limit breach, recording the reason in the activity log and
/// scheduling desk suspension asynchronously so no actor cycle can deadlock.
pub(crate) struct PauseForLimit {
    pub name: String,
    pub reason: String,
}

/// Crate-internal `PauseAgent` with explicit actor attribution and budget-override
/// policy: used by `agent_put` so desk callers log `agent:<desk>` and cannot lift
/// a monthly budget cap, without altering the public `PauseAgent` / RPC wire.
pub(crate) struct PauseAgentAs {
    pub name: String,
    pub paused: bool,
    pub actor: String,
    pub allow_budget_override: bool,
}

/// Crate-internal read-only preflight for [`PauseAgentAs`]: runs the pause
/// validation (including the over-budget-cap refusal for desk callers) before
/// `PutAgent` rewrites the file on disk.
pub(crate) struct CheckPauseAgent {
    pub name: String,
    pub paused: bool,
    pub allow_budget_override: bool,
}

/// `ask` → `Result<(), String>`: approve a proposal (67 §6.5): clears
/// `proposed_by`, sets `paused: false`, drops the `proposals` row.
/// `Err("no such agent" | "not a proposal")`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApproveAgent {
    /// The proposal.
    pub name: String,
    /// 130 E4: who approved — `user` | `user@<client>`; the activity row's actor.
    pub actor: String,
}

/// `ask` → `Result<(), String>`: delete `agents/<name>.md` (67 §6.5 refusal,
/// the Agents view's remove). A pending proposal's row goes too and its hire
/// task is cancelled with `note` (or "rejected"). `Err("no such agent")`;
/// `theuth` is refused.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoveAgent {
    /// Agent name.
    pub name: String,
    /// Why, for a proposal's hire task; `None` for a plain removal.
    pub note: Option<String>,
}

/// `ask` → `Result<String, String>`: `agent_propose` (67 §6.5). Writes the
/// file with `paused: true` and `proposed_by`, records the proposal, answers
/// the approval id. `Err` when the name is taken or reserved.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProposeAgent {
    /// The file to write; `paused`/`proposed_by` are set here.
    pub file: AgentFile,
    /// `agent:<name>` of the proposer.
    pub proposed_by: String,
}

/// `ask` → `Option<String>`: the agent whose desk (or a child of it)
/// `session` is; `None` for the user's own sessions.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct AgentOf(pub runtime::SessionId);

/// `ask` → `Result<runtime::SessionId, String>`: the agent's desk session,
/// opened now when it is not (the Desks row's click, UI-FIXES-3). `Err` when
/// the agent is unknown, paused, a proposal, or this engine does not hold the
/// hub lease.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OpenDesk(pub String);

/// `ask` → `Option<agent::ModelInfo>`: the live `roster.theuth_model` (148
/// E3) resolved through the catalog — what the built-in `theuth` agent's
/// desk and its work run on. `None` when unset (the default for new sessions);
/// an id the catalog no longer resolves answers as a bare `ModelInfo` naming
/// itself (F7), so the row shows the stale value.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct TheuthModel;

/// `ask` → `Result<Option<agent::ModelInfo>, String>`: set or clear (`None`)
/// `roster.theuth_model` (148 E3). Validated through the catalog (an unknown
/// or un-keyed id is refused like `agent::SetSubagentModel`), written to
/// `config.yaml`, kept live, mirrored into the synthesised `theuth` file;
/// an open theuth desk switches now and its native children follow. 194
/// D4c/d: `None` clears `roster.theuth_effort`; a model that does not take
/// it drops it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetTheuthModel {
    /// `provider/model`, bare id, or `None` for the default.
    pub model: Option<String>,
}

/// `ask` → `Option<String>`: the live `roster.theuth_effort` (194 rows 4–5);
/// `None` when unset (the default for new sessions).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct TheuthEffort;

/// `ask` → `Result<Option<String>, String>`: set or clear (`None`)
/// `roster.theuth_effort` (194 rows 4–5). Validated against theuth's
/// effective model (`roster.theuth_model`, else the default for new sessions)
/// with `agent::ValidateEffort`, written to `config.yaml`, kept live, carried
/// by the synthesised `theuth` file; its open desk switches now and the
/// desk's native children start on it. The reply is the stored value.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetTheuthEffort {
    /// Effort keyword or token budget, or `None` for the default.
    pub effort: Option<String>,
}

/// `ask` → `Result<(), String>`: close the agent's current episode (67 §6.2):
/// one journal turn, the journal file, then a fresh desk. Sent by the mesh
/// lease handler on a hub move (`reason: "lease"`) or by an operator.
/// `Err("no such agent" | "no desk")`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EpisodeClose {
    /// Agent name.
    pub agent: String,
    /// `idle | context | thread_end | lease | shutdown | …`, recorded on the episode.
    pub reason: String,
}

/// `ask` → `Result<(), String>`: [`tasks::DeskRouter::deliver`] lands here —
/// the scoped wake (67 §7.3), headed by the opening block when the episode
/// has had no input yet. `Err("no desk for <agent>")` while the desk is
/// paused, closing or not yet open; the tasks plugin re-dispatches.
#[derive(Clone, Debug)]
pub struct DeliverWake {
    /// Bare agent name.
    pub agent: String,
    /// The wake.
    pub wake: tasks::Wake,
    /// Its task, when the tasks plugin has it.
    pub task: Option<tasks::Task>,
    /// For `WakeReason::Comment`: new comments since the desk's last wake on this task.
    pub comments: Vec<tasks::WakeComment>,
}

/// `ask` → `Result<Vec<Routable>, String>`: the agents a chat message can
/// name (67 §10): every valid, unpaused, approved file — not `theuth`.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct RoutableAgents;

/// One row of [`RoutableAgents`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, kameo::Reply)]
pub struct Routable {
    /// File stem.
    pub name: String,
    /// Display title.
    pub title: String,
    /// The desk session id, when a desk is open.
    pub desk: Option<String>,
}

/// Internal `tell`: the mesh answered `Status` — this engine's id.
#[derive(Clone, Debug)]
struct SetSelf(String);

/// Internal `tell`: the tasks actor is up — its claims of desks reopened before it.
#[derive(Clone, Copy, Debug)]
struct TasksUp;

/// Internal `tell` (182 M2a): the first sync with the mesh is done — lift the
/// boot holds and open the desks.
#[derive(Clone, Copy, Debug)]
struct Synced;

/// Internal `tell`: the directory changed (watcher) — re-read it.
#[derive(Clone, Copy, Debug)]
struct Reconcile;

/// Internal `tell` (254 P5): the replicated tables settled after a deferred attach. What
/// peers wrote while this engine was down landed after [`Roster::load`] read the `agents`
/// mirror: read it again and reconcile the directory against it, as `load` would have.
#[derive(Clone, Copy, Debug)]
struct ReplicaSettled;

/// Internal `tell`, every [`TICK`]: idle episodes, closing deadlines, desks
/// that could not open yet (the agent actor was not up).
#[derive(Clone, Copy, Debug)]
struct Tick;

/// Episode housekeeping cadence.
const TICK: Duration = Duration::from_secs(60);

/// 178 W5: how long a serving desk's session tree must be inactive before
/// the `Tick` backstop judges its wake (2 × [`TICK`]).
const SERVING_GRACE_MS: u64 = 2 * TICK.as_millis() as u64;

/// A closing turn that never finishes is given up after this.
const CLOSING_GRACE_MS: u64 = 10 * 60 * 1000;

/// 179: the episode-close reason of a pause, and the tree suspension's.
const PAUSED: &str = agent::supervisor::pause::PAUSED;

/// 179: a paused agent's desk tree, on hold in the agent actor until the
/// un-pause resumes it.
struct PausedDesk {
    /// The desk session (the tree's root).
    session: runtime::SessionId,
    /// The wake the desk served when the pause closed it (D2: its claim
    /// stands and the resumed work continues it).
    serving: Option<desk::Serving>,
    /// The desk turn's stop reason when it finished inside the pause's
    /// drain window instead of being suspended: judged at the un-pause.
    finished: Option<String>,
    /// 238 D11: active parallel streams stashed while paused, restored on resume.
    streams: HashMap<runtime::SessionId, desk::StreamServing>,
    /// 238 D11: stream turns that finished inside the pause drain window: judged on resume.
    finished_streams: HashMap<runtime::SessionId, String>,
}

/// A desk whose closing turn is in flight (67 §6.2).
struct Closing {
    agent: String,
    episode: String,
    reason: String,
    /// The reply so far (`TextDelta`s): the journal.
    text: String,
    deadline_ms: u64,
}

/// A desk whose mid-episode journal refresh turn is in flight: the closing turn's capture without
/// the close — the desk stays open, its session is not retired.
struct Refresh {
    agent: String,
    /// The reply so far (`TextDelta`s): the journal.
    text: String,
    deadline_ms: u64,
}

/// The [`ROSTER_ACTOR`] actor.
#[derive(kameo::Actor)]
pub struct Roster {
    rt: Runtime,
    cfg: RosterConfig,
    dir: PathBuf,
    store: store::Store,
    shared: Arc<Shared>,
    /// Engine-enforced per-agent rolling-hour limits and active breach episodes.
    limits: Arc<limits::LimitTracker>,
    /// Engine-built per-agent team health counters and anomaly dedupe state.
    health: Arc<health::TeamHealth>,
    /// Agents whose most recent pause in this process came from [`PauseForLimit`].
    limit_paused: HashSet<String>,
    /// Agent → its live desk.
    desks: HashMap<String, desk::Desk>,
    /// Desk session → its closing turn.
    closing: HashMap<runtime::SessionId, Closing>,
    /// Desk session → its journal refresh turn (at most one per desk).
    refreshing: HashMap<runtime::SessionId, Refresh>,
    /// Agent → when its journal refresh was last tried (a failed one waits for new activity).
    refresh_attempted: HashMap<String, u64>,
    /// The journal refresh's clock (ms since the epoch); a fixed one in tests.
    clock: fn() -> u64,
    /// Model id → context window (from `agent::ListModels`), 0 = unknown.
    windows: HashMap<String, u32>,
    /// 67 §4.4: desks and dispatch follow the hub lease.
    lease: lease::Follower,
    /// 67 §6.4: per-session cost totals last seen.
    costs: budget::Tracker,
    /// 70 DESK-PROTOCOL (f): wake keys whose hold was already written to the thread.
    diagnosed: HashSet<String>,
    /// 137 D12 / R1-D7: `agent.endless` as booted (kept live by `EndlessConfigChanged`).
    endless: agent::EndlessConfig,
    /// Resolved per-kind context mode defaults (`agent.memory_default.*` over
    /// `agent.endless.default_*`), kept live by `MemoryDefaultsChanged`.
    memory_defaults: agent::MemoryDefaults,
    /// Live `agent.log.index` flag; a default `Log` desk degrades to `Epochs` when off.
    log_index: bool,
    /// The `Tick`'s liveness probe (the tasks sweep's); a fake in tests.
    probe: Arc<dyn tasks::ledger::LivenessProbe>,
    /// 178: desks reopened before the tasks plugin was up; their dead turns'
    /// claims are released at [`TasksUp`].
    unreleased: Vec<runtime::SessionId>,
    /// 238: orphan or closed parallel streams whose claims/checkouts wait for [`TasksUp`].
    unreleased_streams: Vec<runtime::SessionId>,
    /// 238: desks rehydrated with an open turn before [`TasksUp`] whose `serving` needs backfill.
    pending_serving_rehydrate: Vec<String>,
    /// 178 F4: `AgentSummary::waiting_on` per desk ([`Self::refresh_waiting`]).
    waiting: HashMap<String, Vec<String>>,
    /// 179: agents whose desk tree this process holds paused.
    held: HashMap<String, PausedDesk>,
    /// 179: paused agents found without a desk session (not asked again).
    deskless: HashSet<String>,
    /// 238 tests: delivered sibling / stream-end notes observed alongside `DeliverNote`.
    #[cfg(test)]
    test_notes: Vec<(runtime::SessionId, String)>,
    /// 238 tests: desk ledger appends observed alongside `AppendDeskLedger`.
    #[cfg(test)]
    test_ledger_appends: Vec<agent::AppendDeskLedger>,
}

/// The `agent` config section keys the roster reads (the roster reads
/// another crate's section by name, as `handoff.rs` does for `sandbox`).
#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct AgentSection {
    endless: agent::EndlessConfig,
    memory_default: agent::MemoryDefaultConfig,
    log: agent::LogConfig,
}

/// 148 E3/F7: the agent's configured model as the canonical catalog id, or
/// `None` when it has none — or when the id does not resolve or its provider
/// has no credentials (`agent::ResolveModel`, 148 R4): warned, and the desk
/// follows the default instead of opening on a model that cannot answer.
async fn resolve_configured(
    agents: &ActorRef<agent::Agents>,
    name: &str,
    configured: Option<String>,
) -> Option<String> {
    let m = configured?;
    match agents.ask(agent::ResolveModel { model: m.clone() }).await {
        Ok(info) => Some(info.id),
        Err(e) => {
            tracing::warn!(
                agent = %name, model = %m,
                "configured model not usable, the default stands in: {e}"
            );
            None
        }
    }
}

/// Validate that every environment name in `names` exists and is `approved`
/// (refuses drafts, archived/disabled environments, and unknown names).
pub async fn validate_approved_environments(names: &[String]) -> Result<(), String> {
    let cleaned = file::normalize_environments(names.to_vec());
    if cleaned.is_empty() {
        return Ok(());
    }
    let Some(ov) = ::tools::spawn_wrap::env_overlay() else {
        return Err(
            "environments: environment runtime is not available to validate approved environments"
                .into(),
        );
    };
    let probe = runtime::SessionId::new();
    for name in &cleaned {
        ov.validate_activate(probe, name)
            .await
            .map_err(|e| format!("environments: {e:#}"))?;
    }
    Ok(())
}

/// Outcome of activating an agent's configured `environments:` on a newly started session.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct AgentEnvActivation {
    /// Environments activated and persisted via `store.set_session_environments`.
    pub activated: Vec<String>,
    /// `(env_name, reason)` for any environment that was disabled/archived, unapproved,
    /// deleted, or failed to materialize (skipped rather than crashing session start).
    pub skipped: Vec<(String, String)>,
}

/// Format the one-line notice recorded in the session and desk ledger when one or more
/// configured agent environments were skipped at session start.
pub(crate) fn skipped_envs_line(agent: &str, skipped: &[(String, String)]) -> String {
    let items: Vec<String> = skipped
        .iter()
        .map(|(env, reason)| format!("{env} ({reason})"))
        .collect();
    format!(
        "Skipped unavailable agent environment(s) for `{agent}`: {}",
        items.join("; ")
    )
}

/// Activate `agent_envs` on `session` through `store.set_session_environments` and
/// `EnvOverlay`, skipping any disabled, unapproved, deleted, or failing environment
/// without ever crashing.
pub(crate) async fn activate_agent_environments_with(
    agent_name: &str,
    session: runtime::SessionId,
    agent_envs: &[String],
    store: &agent::store::Store,
    overlay: Option<&dyn ::tools::spawn_wrap::EnvOverlay>,
    reg: Option<&ActorRef<::tools::ToolRegistry>>,
    replace: bool,
) -> AgentEnvActivation {
    let envs = file::normalize_environments(agent_envs.to_vec());
    if envs.is_empty() {
        return AgentEnvActivation::default();
    }
    let Some(ov) = overlay else {
        let skipped = envs
            .into_iter()
            .map(|name| (name, "environment runtime is unavailable".to_owned()))
            .collect();
        if replace
            && store
                .session_environments(session)
                .await
                .is_ok_and(|v| !v.is_empty())
        {
            let _ = store.set_session_environments(session, &[]).await;
            ::tools::spawn_wrap::sync_overlay_cache(session, None);
        }
        return AgentEnvActivation {
            activated: Vec::new(),
            skipped,
        };
    };

    let mut valid = Vec::with_capacity(envs.len());
    let mut skipped = Vec::new();
    for name in &envs {
        match ov.validate_activate(session, name).await {
            Ok(()) => valid.push(name.clone()),
            Err(e) => {
                tracing::warn!(
                    agent = %agent_name,
                    %session,
                    env = %name,
                    "skipping unavailable agent environment at session start: {e:#}"
                );
                skipped.push((name.clone(), format!("{e:#}")));
            }
        }
    }

    let base = if replace {
        Vec::new()
    } else {
        store
            .session_environments(session)
            .await
            .unwrap_or_default()
    };
    let mut target = base.clone();
    for name in &valid {
        if !target.iter().any(|existing| existing == name) {
            target.push(name.clone());
        }
    }

    let mut final_valid = Vec::new();
    let final_target = if target.is_empty() {
        if replace
            && store
                .session_environments(session)
                .await
                .is_ok_and(|v| !v.is_empty())
        {
            let _ = ov.session_changed(session, Vec::new()).await;
            let _ = store.set_session_environments(session, &[]).await;
            ::tools::spawn_wrap::sync_overlay_cache(session, None);
        }
        Vec::new()
    } else if ov.session_changed(session, target.clone()).await.is_ok() {
        final_valid = valid;
        target
    } else {
        // One or more environments failed materialization/guard setup: probe one-by-one so
        // healthy environments still activate and failing ones are skipped with a note.
        let mut accepted = base;
        for name in valid {
            let mut candidate = accepted.clone();
            if !candidate.iter().any(|existing| existing == &name) {
                candidate.push(name.clone());
            }
            match ov.session_changed(session, candidate.clone()).await {
                Ok(()) => {
                    accepted = candidate;
                    final_valid.push(name);
                }
                Err(e) => {
                    tracing::warn!(
                        agent = %agent_name,
                        %session,
                        env = %name,
                        "skipping agent environment that failed activation: {e:#}"
                    );
                    skipped.push((name, format!("{e:#}")));
                }
            }
        }
        let _ = ov.session_changed(session, accepted.clone()).await;
        accepted
    };

    if !final_target.is_empty() {
        let mat = ov.overlay(session).await.ok().flatten();
        if let Err(e) = store.set_session_environments(session, &final_target).await {
            tracing::warn!(
                agent = %agent_name,
                %session,
                "failed to persist agent environments: {e:#}"
            );
            let _ = ov.session_changed(session, Vec::new()).await;
            ::tools::spawn_wrap::sync_overlay_cache(session, None);
            return AgentEnvActivation {
                activated: Vec::new(),
                skipped,
            };
        }
        ::tools::spawn_wrap::sync_overlay_cache(session, mat.as_ref());
        if let Some(reg) = reg {
            let _ = reg.tell(::tools::BumpHiddenEpoch).await;
        }
    }

    AgentEnvActivation {
        activated: final_valid,
        skipped,
    }
}

/// Remove `removed` environments from a live session without gating and tear down their runtime state.
async fn deactivate_session_environments(
    agents: &ActorRef<agent::Agents>,
    store: &agent::store::Store,
    session: runtime::SessionId,
    removed: &[String],
    overlay: Option<&dyn ::tools::spawn_wrap::EnvOverlay>,
    reg: Option<&ActorRef<::tools::ToolRegistry>>,
) {
    let Ok(current) = store.session_environments(session).await else {
        return;
    };
    let next: Vec<String> = current
        .iter()
        .filter(|env| !removed.iter().any(|r| r == *env))
        .cloned()
        .collect();
    if next.len() == current.len() {
        return;
    }
    let mat = if let Some(ov) = overlay {
        if let Err(e) = ov.session_changed(session, next.clone()).await {
            tracing::warn!(%session, "failed to reconcile removed agent environments: {e:#}");
        }
        ov.overlay(session).await.ok().flatten()
    } else {
        None
    };
    if let Err(e) = store.set_session_environments(session, &next).await {
        tracing::warn!(%session, "failed to persist removed agent environments: {e:#}");
        return;
    }
    ::tools::spawn_wrap::sync_overlay_cache(session, mat.as_ref());
    if let Some(reg) = reg {
        let _ = reg.tell(::tools::BumpHiddenEpoch).await;
    }
    let _ = agents.ask(agent::TeardownEnvSession { session }).await;
    if next.is_empty()
        && let Some(wrap) = ::tools::spawn_wrap::spawn_wrap()
    {
        let _ = wrap.clear_session(session).await;
    }
}

/// 194 D4b–d: `memory_effort` follows `memory_model` — cleared with it,
/// dropped when a changed `memory_model` does not take it, refused with
/// `agent::ValidateEffort`'s words otherwise (a new file, the same model).
/// R1: with the agent actor unreachable the word alone is checked
/// (`agent::effort_of`), never stored unchecked.
async fn settle_memory_effort(f: &mut AgentFile, old: Option<&AgentFile>) -> Result<(), String> {
    f.memory_effort = f
        .memory_effort
        .take()
        .map(|e| e.trim().to_owned())
        .filter(|e| !e.is_empty());
    if f.memory_model.is_none() {
        f.memory_effort = None;
    }
    let Some(effort) = f.memory_effort.clone() else {
        return Ok(());
    };
    let word = |e: &str| {
        agent::effort_of(e)
            .map(|_| ())
            .ok_or_else(|| format!("unknown effort {e}"))
    };
    let checked = match ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) {
        Ok(Some(agents)) => {
            let check = agent::ValidateEffort {
                model: f.memory_model.clone(),
                effort: effort.clone(),
            };
            match agents.ask(check).await {
                Ok(()) => Ok(()),
                Err(kameo::error::SendError::HandlerError(why)) => Err(why),
                Err(e) => {
                    tracing::warn!("roster: effort check unavailable ({e}): the word alone");
                    word(&effort)
                }
            }
        }
        _ => word(&effort),
    };
    match checked {
        Err(_) if old.is_some_and(|o| o.memory_model != f.memory_model) => {
            f.memory_effort = None;
            Ok(())
        }
        Err(why) => Err(format!("memory_effort: {why}")),
        Ok(()) => Ok(()),
    }
}

/// 148 E3: the model a desk runs on — its (resolved) configured one, else
/// the live default for new sessions; `None` when the agent actor cannot say.
async fn effective_model(
    agents: &ActorRef<agent::Agents>,
    configured: Option<String>,
) -> Option<String> {
    match configured {
        Some(m) => Some(m),
        None => agents.ask(agent::GetDefaultModel).await.ok(),
    }
}

/// 148 F7: a stored model id the catalog no longer resolves, shown as itself
/// (name = id, provider = the part before `/`) so a Settings row names the
/// stale value instead of "Same as new sessions".
fn stale_info(id: String) -> agent::ModelInfo {
    agent::ModelInfo {
        provider: id.split_once('/').map_or("", |(p, _)| p).to_owned(),
        name: id.clone(),
        id,
        context: 0,
        reasoning: false,
        image: false,
        efforts: Vec::new(),
        budget_min: None,
        budget_max: None,
        local: false,
    }
}

/// Put a desk session on `model` — that session only (148 R1: `SetModel`
/// with a session never touches the default). 148 F4: a session whose row
/// already stores `model` is left alone (no session actor spawned, no
/// `ModelChanged`, a stored effort kept). The canonical id, or `None` when
/// the switch failed (logged).
async fn switch_session(
    agents: &ActorRef<agent::Agents>,
    name: &str,
    session: runtime::SessionId,
    model: String,
) -> Option<String> {
    if agents
        .ask(agent::SessionModel(session))
        .await
        .ok()
        .flatten()
        .as_deref()
        == Some(model.as_str())
    {
        return Some(model);
    }
    match agents
        .ask(agent::SetModel {
            session: Some(session),
            model,
            manual: false,
        })
        .await
    {
        Ok(info) => Some(info.id),
        Err(e) => {
            tracing::warn!(agent = %name, "desk model not switched: {e}");
            None
        }
    }
}

/// 148 E3: validate a model id for [`SetTheuthModel`] the way
/// `agent::SetSubagentModel` does — `agent::ResolveModel` resolves it through
/// the catalog and refuses a provider without credentials; no side effects.
async fn resolve_keyed(
    agents: &ActorRef<agent::Agents>,
    id: &str,
) -> Result<agent::ModelInfo, String> {
    agents
        .ask(agent::ResolveModel {
            model: id.to_owned(),
        })
        .await
        .map_err(|e| e.to_string())
}

impl Roster {
    async fn load(
        rt: Runtime,
        cfg: RosterConfig,
        dir: PathBuf,
        store: store::Store,
        shared: Arc<Shared>,
    ) -> Self {
        let agent_section = rt.section::<AgentSection>("agent").unwrap_or_default();
        let memory_defaults = agent_section.memory_default.resolve(&agent_section.endless);
        let log_index = agent_section.log.index;
        let endless = agent_section.endless;
        let mut me = Self {
            rt,
            cfg,
            dir,
            store,
            shared,
            limits: Arc::new(limits::LimitTracker::default()),
            health: Arc::new(health::TeamHealth::default()),
            limit_paused: HashSet::new(),
            desks: HashMap::new(),
            closing: HashMap::new(),
            refreshing: HashMap::new(),
            refresh_attempted: HashMap::new(),
            clock: now_ms,
            windows: HashMap::new(),
            lease: lease::Follower::default(),
            costs: budget::Tracker::default(),
            diagnosed: HashSet::new(),
            endless,
            memory_defaults,
            log_index,
            probe: Arc::new(tasks::AgentProbe),
            unreleased: Vec::new(),
            unreleased_streams: Vec::new(),
            pending_serving_rehydrate: Vec::new(),
            waiting: HashMap::new(),
            held: HashMap::new(),
            deskless: HashSet::new(),
            #[cfg(test)]
            test_notes: Vec::new(),
            #[cfg(test)]
            test_ledger_appends: Vec::new(),
        };
        // ponytail: the previous run's open episodes are closed without a
        // journal turn (their sessions may be gone); their journals are the
        // ones written at their last close. Fresh desks open below.
        match me.store.open_episodes().await {
            Ok(eps) => {
                let now = now_ms();
                for ep in eps {
                    if let Err(e) = me.store.close_episode(&ep.id, now, "restart").await {
                        tracing::warn!(agent = %ep.agent, "episode not closed: {e:#}");
                    }
                }
            }
            Err(e) => tracing::warn!("open episodes not read: {e:#}"),
        }
        me.seed_from_mirror().await;
        me.reconcile().await;
        me
    }

    /// Seed `before` from the SQLite mirror so unchanged `agents/*.md` files
    /// do not trigger replicated UPSERTs on every boot.
    async fn seed_from_mirror(&mut self) {
        if let Ok(existing) = self.store.list_agents().await
            && !existing.is_empty()
        {
            let seeded: BTreeMap<String, desk::Parsed> = existing
                .into_iter()
                .map(|f| (f.name.as_str().to_owned(), Ok(f)))
                .collect();
            self.shared.set_files(seeded, self.theuth_file());
        }
    }

    /// Read the directory, update the read model and the `agents` mirror.
    async fn reconcile(&mut self) {
        let before = self.shared.files();
        let mut files = BTreeMap::new();
        // 148 E2: open desks whose file `model:` changed on disk (an edit
        // the watcher saw). `PutAgent` updates the read model before this
        // runs, so it applies its own change (F1).
        let mut remodelled = Vec::new();
        // 137G: the same for `memory_model:` (the desk's compactor default)
        // and (194) its `memory_effort:`.
        let mut rememory = Vec::new();
        let mut resuggest = Vec::new();
        let mut refallback = Vec::new();
        let mut reroute = Vec::new();
        let mut removed_envs: Vec<(String, Vec<String>)> = Vec::new();
        for (stem, parsed) in file::load_dir(&self.dir) {
            if let Err(e) = AgentName::new(&stem) {
                tracing::warn!("{}/{stem}.md ignored: {e}", self.dir.display());
                continue;
            }
            if stem == AgentName::DEFAULT {
                tracing::warn!(
                    "{}/{stem}.md ignored: theuth is reserved",
                    self.dir.display()
                );
                continue;
            }
            if before.get(&stem) != Some(&parsed) {
                match &parsed {
                    Ok(f) => {
                        let mtime = std::fs::metadata(self.dir.join(format!("{stem}.md")))
                            .and_then(|m| m.modified())
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map_or_else(now_ms, |d| d.as_millis() as u64);
                        if let Err(e) = self.store.upsert_agent(f, mtime).await {
                            tracing::warn!(agent = %stem, "agents row not written: {e:#}");
                        }
                        let old = before.get(&stem).and_then(|p| p.as_ref().ok());
                        if old.is_some_and(|o| o.isolated_memory != f.isolated_memory) {
                            reroute.push(stem.clone());
                        }
                        // 194 R1: an `effort:`-only edit applies too (the pair travels together).
                        if old.is_some_and(|o| o.model != f.model || o.effort != f.effort) {
                            remodelled.push((stem.clone(), f.model.clone()));
                        }
                        if old.is_some_and(|o| {
                            (&o.memory_model, &o.memory_effort)
                                != (&f.memory_model, &f.memory_effort)
                        }) {
                            rememory.push((
                                stem.clone(),
                                f.memory_model.clone(),
                                f.memory_effort.clone(),
                            ));
                        }
                        if old.is_some_and(|o| o.suggestions != f.suggestions) {
                            resuggest.push((stem.clone(), f.suggestions));
                        }
                        if old.is_some_and(|o| o.fallback != f.fallback) {
                            refallback.push((stem.clone(), f.fallback.clone()));
                        }
                        if let Some(o) = old {
                            let gone = file::removed_environments(&o.environments, &f.environments);
                            if !gone.is_empty() {
                                removed_envs.push((stem.clone(), gone));
                            }
                        }
                        push_charter(old.map(|f| f.body.as_str()), f);
                    }
                    Err(e) => tracing::warn!("{}/{stem}.md: {e}", self.dir.display()),
                }
            }
            files.insert(stem, parsed);
        }
        for gone in before.keys().filter(|n| !files.contains_key(*n)) {
            if let Err(e) = self.store.delete_agent(gone).await {
                tracing::warn!(agent = %gone, "agents row not removed: {e:#}");
            }
        }
        for name in reroute {
            if let Err(e) = self.retire_memory_context(&name).await {
                tracing::warn!(agent = %name, "memory context not retired: {e}");
            }
        }
        self.shared.set_files(files, self.theuth_file());
        self.publish_agents().await;
        // 186 review 2: a contact's inbox shared in full follows its agent's `tools:` now.
        if let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) {
            let _ = agents
                .tell(agent::communication::network::InboxPersonasChanged)
                .await;
        }
        self.sync_desks().await;
        for (name, model) in remodelled {
            self.apply_desk_model(&name, model).await;
        }
        for (name, model, effort) in rememory {
            self.apply_desk_memory_model(&name, model, effort).await;
        }
        for (name, enabled) in resuggest {
            self.apply_desk_suggestions(&name, enabled).await;
        }
        for (name, own) in refallback {
            self.apply_desk_fallback(&name, &own).await;
        }
        for (name, gone) in removed_envs {
            self.deactivate_removed_environments(&name, &gone).await;
        }
    }

    /// 182 D8: this engine's row set in the replicated per-engine agent list
    /// — every valid file plus theuth — once the mesh named the engine.
    async fn publish_agents(&self) {
        let Some(engine) = self.lease.self_id.clone() else {
            return;
        };
        let mut files: Vec<AgentFile> = self
            .shared
            .files()
            .into_values()
            .filter_map(Result::ok)
            .collect();
        files.extend(self.shared.theuth());
        if let Err(e) = self.store.put_engine_agents(&engine, &files).await {
            tracing::warn!("engine_agents not written: {e:#}");
        }
    }

    /// Agents whose desk opens eagerly: every valid, unpaused, approved file
    /// (67 §6.2, §6.5). 182 D4: every engine runs its own roster's desks —
    /// for the tasks homed on it — whoever holds the lease.
    /// `theuth`'s desk is not here: it opens on the first wake addressed to
    /// it ([`DeliverWake`]), so an engine with no `agents/*.md` creates no
    /// session at all (67 decision 5: a one-laptop user never sees any of this).
    fn wanted(&self) -> Vec<AgentFile> {
        self.shared
            .files()
            .into_values()
            .filter_map(Result::ok)
            .filter(|f| !f.paused && f.proposed_by.is_none())
            .collect()
    }

    /// Whether a desk for `name` may stay open: wanted, or `theuth`'s.
    fn allowed(&self, name: &str) -> bool {
        name == AgentName::DEFAULT || self.wanted().iter().any(|f| f.name.as_str() == name)
    }

    /// Open the desks that are missing, close the ones no longer wanted;
    /// 179: first suspend or resume the trees of agents paused or un-paused.
    /// 182 M2a: no desk opens before the first sync with the mesh (its tasks'
    /// homes may have moved while this engine was away); [`Synced`] runs this again.
    async fn sync_desks(&mut self) {
        self.sync_pauses().await;
        let wanted = if mesh::synced() {
            self.wanted()
        } else {
            Vec::new()
        };
        for f in &wanted {
            if !self.desks.contains_key(f.name.as_str()) && !self.is_closing(f.name.as_str()) {
                self.open_desk(f).await;
            }
        }
        let stale: Vec<String> = self
            .desks
            .keys()
            .filter(|n| !self.allowed(n))
            .cloned()
            .collect();
        // A paused agent's desk was closed by `sync_pauses`: these are
        // removed files and proposals.
        for name in stale {
            self.close_desk(&name, "closed").await;
        }
    }

    /// 179 D1/D2: an agent whose file says `paused` gets its desk closed and
    /// its session tree suspended and held (once per pause, at boot too); one
    /// whose file no longer says so is resumed, then its desk reopens. Holds
    /// the agent actor has that this roster did not place (the boot hold, an
    /// invalid file) are reconciled too; a removed agent's is released.
    async fn sync_pauses(&mut self) {
        let files = self.shared.files();
        for (name, parsed) in &files {
            let Ok(f) = parsed else { continue };
            match (f.paused, self.held.contains_key(name)) {
                (true, false) if !self.deskless.contains(name) => self.pause_tree(name).await,
                (false, true) => self.resume_tree(f).await,
                (false, false) => {
                    self.deskless.remove(name);
                }
                _ => {}
            }
        }
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        // A removed agent: its hold goes without a resume (no charter would
        // run them); the agent actor closes its open turns.
        let gone: Vec<String> = self
            .held
            .keys()
            .filter(|n| !files.contains_key(*n))
            .cloned()
            .collect();
        for name in gone {
            if let Some(p) = self.held.remove(&name) {
                tracing::info!(agent = %name, desk = %p.session, "179: paused agent removed; its hold released");
                let _ = agents
                    .ask(agent::supervisor::ReleaseTree { desk: p.session })
                    .await;
            }
        }
        // 182 M2a: the desk trees the agent actor held at boot wait for the first
        // sync with the mesh — their turns may serve a task that moved meanwhile.
        if !mesh::synced() {
            return;
        }
        let held = agents
            .ask(agent::supervisor::HeldDesks)
            .await
            .unwrap_or_default();
        for (desk, agent) in held {
            let Some(name) = agent.filter(|n| !self.held.contains_key(n)) else {
                continue;
            };
            let file = if name == AgentName::DEFAULT {
                self.shared.theuth().map(Ok)
            } else {
                files.get(&name).cloned()
            };
            match file {
                None => {
                    tracing::info!(agent = %name, %desk, "179: held desk of a removed agent released");
                    let _ = agents.ask(agent::supervisor::ReleaseTree { desk }).await;
                }
                Some(Ok(f)) => {
                    self.shared.set_desk(&name, desk);
                    if !f.paused && self.serves_moved_task(desk).await {
                        tracing::info!(agent = %name, %desk, "182: the held turn served a task now worked on another engine; closed, not resumed");
                        let _ = agents.ask(agent::supervisor::ReleaseTree { desk }).await;
                        continue;
                    }
                    self.held.insert(
                        name.clone(),
                        PausedDesk {
                            session: desk,
                            serving: None,
                            finished: None,
                            streams: HashMap::new(),
                            finished_streams: HashMap::new(),
                        },
                    );
                    if !f.paused {
                        self.resume_tree(&f).await;
                    }
                }
                // An invalid file: its text still decides; a lifted hold
                // resumes the tree, the desk stays shut until the file parses.
                Some(Err(_)) => {
                    let paused = self
                        .read_text(&name)
                        .is_ok_and(|t| agent::supervisor::pause::agent_file_paused(&t));
                    if !paused {
                        tracing::info!(agent = %name, %desk, "179: invalid file no longer paused; hold lifted");
                        let _ = agents.ask(agent::supervisor::ResumeTree { desk }).await;
                    }
                }
            }
        }
    }

    /// 179 D1: close the desk without its journal turn or the episode's
    /// "no continuation" rule (D4: checkouts survive), keep the agent ↔ desk
    /// mapping (D8), and have the agent actor suspend the tree.
    async fn pause_tree(&mut self, name: &str) {
        if self.desks.contains_key(name) {
            self.close_desk(name, PAUSED).await;
        }
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        let session = match self.shared.desk(name) {
            Some(s) => Some(s),
            None => agents
                .ask(agent::DeskSession(name.to_owned()))
                .await
                .ok()
                .flatten(),
        };
        // Never had a desk: nothing runs, nothing to hold — and a paused
        // agent gets none, so it is not asked again until un-paused.
        let Some(session) = session else {
            self.deskless.insert(name.to_owned());
            return;
        };
        self.shared.set_desk(name, session);
        self.held.entry(name.to_owned()).or_insert(PausedDesk {
            session,
            serving: None,
            finished: None,
            streams: HashMap::new(),
            finished_streams: HashMap::new(),
        });
        tracing::info!(agent = %name, desk = %session, "179: paused: desk closed, its session tree suspending");
        if let Err(e) = agents
            .tell(agent::supervisor::PauseTree { desk: session })
            .await
        {
            tracing::warn!(agent = %name, "179: tree not suspended: {e}");
        }
    }

    /// 179 D2: resume the tree (the suspended turns continue with their
    /// remaining caps; an un-pause inside the pause's drain waits for it),
    /// then reopen the desk through the [`Self::wanted`] gates. The served
    /// wake's claim stands when work resumed or the desk's turn ended inside
    /// the drain window (judged here) — so it is not delivered again; a
    /// resumed desk turn holds the agent's other wakes until it ends
    /// ([`desk::Shared::set_resuming`]).
    async fn resume_tree(&mut self, f: &AgentFile) {
        let name = f.name.as_str();
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        let Some(p) = self.held.remove(name) else {
            return;
        };
        let report = match agents
            .ask(agent::supervisor::ResumeTree { desk: p.session })
            .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(agent = %name, "179: tree not resumed: {e}");
                Default::default()
            }
        };
        let desk_turn = report.resumed.iter().any(|(s, _)| *s == p.session);
        let resumed_ids: HashSet<runtime::SessionId> =
            report.resumed.iter().map(|(s, _)| *s).collect();
        let keep = !report.resumed.is_empty()
            || p.finished.is_some()
            || !p.streams.is_empty()
            || !p.finished_streams.is_empty();
        tracing::info!(agent = %name, desk = %p.session, turns = report.resumed.len(), replayed = report.replayed, desk_turn, streams = p.streams.len(), "179: un-paused: tree resumed, desk reopening");
        if self.wanted().iter().any(|w| w.name == f.name) {
            self.open_desk_with(f, !keep).await;
        }
        let serving = match (keep, p.serving) {
            (false, _) => None,
            (true, Some(s)) => Some(s),
            (true, None) => Self::claimed_serving(p.session).await,
        };
        let mut restored_streams = p.streams;
        let mut max_n = 0u32;
        for (sid, st) in &mut restored_streams {
            st.working = resumed_ids.contains(sid);
            if let Some(n) = Self::parse_stream_num(&st.label) {
                max_n = max_n.max(n);
            }
            self.shared
                .register_stream(*sid, p.session, &st.label, name);
        }
        // 238: a boot hold (`HeldDesks`) starts with `p.streams` empty; rehydrate any
        // unarchived stream that `ResumeTree` resumed and close/archive any orphan stream.
        if let Ok(store) = agents.ask(agent::DurableStore).await
            && let Ok(live) = store.live_streams_of_desk(p.session).await
        {
            for (sid, label) in live {
                if let Some(n) = Self::parse_stream_num(&label) {
                    max_n = max_n.max(n);
                }
                if restored_streams.contains_key(&sid) || p.finished_streams.contains_key(&sid) {
                    continue;
                }
                if resumed_ids.contains(&sid) {
                    self.shared.register_stream(sid, p.session, &label, name);
                    let start_cost_usd = Self::session_cost_usd(&agents, sid).await;
                    let serving = Self::rehydrate_serving(name, sid, Some(&store))
                        .await
                        .unwrap_or_else(|| Self::synthetic_serving(name, sid, None));
                    tracing::info!(
                        agent = %name,
                        desk = %p.session,
                        stream = %sid,
                        label = %label,
                        "238: boot resume_tree rehydrated live stream"
                    );
                    restored_streams.insert(
                        sid,
                        desk::StreamServing {
                            label,
                            serving,
                            working: true,
                            turns: 0,
                            start_cost_usd,
                            pending_notes: Vec::new(),
                            waiting_next_ms: None,
                            last_outcome: None,
                        },
                    );
                } else {
                    self.close_orphan_stream(&agents, name, p.session, sid, &label)
                        .await;
                }
            }
        }
        if let Some(d) = self.desks.get_mut(name) {
            d.primed |= serving.is_some() || desk_turn || !restored_streams.is_empty();
            d.serving = serving;
            d.working |= desk_turn;
            d.streams = restored_streams;
            if max_n >= d.next_stream_n {
                d.next_stream_n = max_n + 1;
            }
        }
        if desk_turn {
            self.shared.set_resuming(name, true);
        } else if let Some(t) = tasks::actor() {
            let _ = t.tell(tasks::Unpaused(name.to_owned())).await;
        }
        if let Some(stop) = p.finished {
            self.judge_turn(name, &stop).await;
        }
        for (sid, stop) in p.finished_streams {
            self.judge_stream_turn(name, sid, &stop).await;
        }
    }

    /// 182 M2a: the open turn of `desk`'s tree (held since boot) served a task
    /// that another engine works now — the last input to the desk names it
    /// (`Wake: task <id>` / a nudge `Task <id>`).
    async fn serves_moved_task(&self, desk: runtime::SessionId) -> bool {
        let (Some(t), Ok(Some(agents))) = (
            tasks::actor(),
            ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR),
        ) else {
            return false;
        };
        let Ok(store) = agents.ask(agent::DurableStore).await else {
            return false;
        };
        let Ok((Some(request), _)) = store.last_exchange(desk).await else {
            return false;
        };
        let Some(id) = task_id_in(&request) else {
            return false;
        };
        t.ask(tasks::GetTask(tasks::TaskId(id.to_owned())))
            .await
            .is_ok_and(|task| !self.works_here(&task))
    }

    /// 182 D3: this engine works `task` — homed here, or legacy while it holds the lease.
    fn works_here(&self, task: &tasks::Task) -> bool {
        match &task.home {
            // Before the mesh named this engine: nothing is known to have moved.
            Some(h) => self.lease.self_id.as_deref().is_none_or(|me| me == h),
            None => self.lease.holding,
        }
    }

    /// 179 D2 after a restart: the wake a desk's claim still names, as the
    /// `serving` it was (its delivery-time task event count unknown: 0).
    async fn claimed_serving(session: runtime::SessionId) -> Option<desk::Serving> {
        let t = tasks::actor()?;
        let wake = t
            .ask(tasks::ClaimedWake(session.to_string()))
            .await
            .ok()??;
        let task = match &wake.task {
            Some(id) => t.ask(tasks::GetTask(id.clone())).await.ok(),
            None => None,
        };
        Some(desk::Serving {
            state: task.as_ref().map(|t| t.state),
            owner: task.as_ref().map(|t| t.owner.clone()),
            wake,
            events: 0,
            nudged: false,
            rounds: 0,
            children: HashSet::new(),
            logged_live_child: false,
            turn_seen: false,
        })
    }

    /// 238: whether durability auto-resume is enabled in config (`durability.resume == auto`).
    fn auto_resume(&self) -> bool {
        self.rt
            .section::<agent::durability::DurabilityConfig>("durability")
            .unwrap_or_default()
            .resume
            == agent::durability::ResumeMode::Auto
    }

    fn parse_stream_num(label: &str) -> Option<u32> {
        agent::streams::parse_stream_num(label)
    }

    /// 238: synthetic `Serving` for a boot-rehydrated stream/desk whose wake row
    /// is not yet loaded (or was already completed before the kill). Empty `wake.id`
    /// signals `TasksUp` to backfill and prevents calling `FinishWake`/`ReleaseWake`
    /// on a non-existent row.
    fn synthetic_serving(
        agent: &str,
        session: runtime::SessionId,
        task: Option<&tasks::Task>,
    ) -> desk::Serving {
        let tid = task.map(|t| t.id.clone());
        desk::Serving {
            wake: tasks::Wake {
                id: String::new(),
                agent: agent.to_owned(),
                task: tid.clone(),
                reason: tasks::WakeReason::Resume,
                key: match &tid {
                    Some(id) => format!("{agent}:{id}:resume"),
                    None => format!("{agent}:{session}:resume"),
                },
                count: 1,
                claimed_by: Some(session.to_string()),
                created_ms: 0,
                body: None,
            },
            state: task.map(|t| t.state),
            owner: task.map(|t| t.owner.clone()),
            events: 0,
            nudged: false,
            rounds: 0,
            children: HashSet::new(),
            logged_live_child: false,
            turn_seen: true,
        }
    }

    /// 238: find a `Doing` task checked out by `session` and build a synthetic `Serving` for it.
    async fn checkout_serving(agent: &str, session: runtime::SessionId) -> Option<desk::Serving> {
        let t = tasks::actor()?;
        let sid = session.to_string();
        let list = t
            .ask(tasks::ListTasks(tasks::TaskFilter {
                owner: Some(format!("agent:{agent}")),
                state: Some(vec![tasks::TaskState::Doing]),
                ..Default::default()
            }))
            .await
            .ok()?;
        let task = list
            .into_iter()
            .find(|task| task.checkout.as_ref().is_some_and(|c| c.session == sid))?;
        Some(Self::synthetic_serving(agent, session, Some(&task)))
    }

    /// 238: recover `Serving` for a boot-rehydrated session (`s0` or `sN`) from:
    /// 1) its claimed wake row in `tasks`,
    /// 2) any `Doing` task checked out by `session`, or
    /// 3) the task id named in its last exchange (for streams whose task already moved to review).
    async fn rehydrate_serving(
        agent: &str,
        session: runtime::SessionId,
        store: Option<&agent::store::Store>,
    ) -> Option<desk::Serving> {
        if let Some(mut s) = Self::claimed_serving(session).await {
            s.turn_seen = true;
            return Some(s);
        }
        if let Some(s) = Self::checkout_serving(agent, session).await {
            return Some(s);
        }
        if let (Some(st), Some(t)) = (store, tasks::actor())
            && let Ok((Some(req), _)) = st.last_exchange(session).await
            && let Some(id) = task_id_in(&req)
            && let Ok(task) = t.ask(tasks::GetTask(tasks::TaskId(id.to_owned()))).await
        {
            return Some(Self::synthetic_serving(agent, session, Some(&task)));
        }
        None
    }

    /// 238: archive an orphaned stream found unarchived on boot without a resuming turn,
    /// and release its wake claims + fence any `Doing` task checkout it still held.
    async fn close_orphan_stream(
        &mut self,
        agents: &ActorRef<agent::Agents>,
        agent: &str,
        desk: runtime::SessionId,
        sid: runtime::SessionId,
        label: &str,
    ) {
        tracing::info!(
            agent = %agent,
            %desk,
            stream = %sid,
            label = %label,
            "238: boot closing orphan stream (archiving and releasing claims/checkouts)"
        );
        let _ = agents
            .ask(agent::ArchiveSession {
                session: sid,
                archived: true,
            })
            .await;
        self.release_stream_in_tasks(sid, &HashSet::new()).await;
    }

    /// Collect currently live session ids from `Agents` (for `ReleaseStreamLive`)
    /// so `Tasks` never calls back into `Agents` on its own mailbox.
    async fn collect_live_sessions(
        &self,
        extra_children: &HashSet<runtime::SessionId>,
    ) -> Option<HashSet<String>> {
        let agents = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            .ok()
            .flatten()?;
        let rows = agents.ask(agent::ListActivity).await.ok()?;
        let parent_of: HashMap<runtime::SessionId, runtime::SessionId> = rows
            .iter()
            .filter(|info| info.depth > 0)
            .map(|info| (info.id, info.parent))
            .collect();
        let mut live = HashSet::new();
        for info in &rows {
            let active = info.activity.turn_started_at.is_some()
                || matches!(
                    info.state,
                    agent::AgentState::Running
                        | agent::AgentState::Awaiting { .. }
                        | agent::AgentState::Approval { .. }
                )
                || info.activity.jobs + info.activity.ptys > 0
                || ((info.depth > 0 || extra_children.contains(&info.id))
                    && info.finished_at.is_none()
                    && info.activity.live);
            if active {
                live.insert(info.id.to_string());
                // If a descendant of `X` is active, `X` itself is still continuing.
                let mut cur = info.id;
                let mut hops = 0;
                while let Some(&p) = parent_of.get(&cur)
                    && p != cur
                    && hops < 16
                {
                    live.insert(p.to_string());
                    cur = p;
                    hops += 1;
                }
            }
        }
        Some(live)
    }

    /// Whether `child` is currently alive, reusing the same liveness seam as
    /// `release_stream_in_tasks` (`Agents::ListActivity` via `collect_live_sessions`,
    /// falling back to `self.probe.liveness` when `Agents` is absent).
    async fn is_continuing_session_alive(
        &self,
        child: &str,
        extra_children: &HashSet<runtime::SessionId>,
    ) -> (bool, Option<HashSet<String>>) {
        match self.collect_live_sessions(extra_children).await {
            Some(live) => {
                let alive = live.contains(child);
                (alive, Some(live))
            }
            None => (
                self.probe
                    .liveness(child)
                    .await
                    .is_some_and(|l| l.active_now),
                None,
            ),
        }
    }

    /// Apply the ledger's `no_continuation` rule using the same live-session
    /// seam as `release_stream_in_tasks`.
    async fn apply_no_continuation(
        &self,
        tasks: &ActorRef<tasks::Tasks>,
        id: tasks::TaskId,
        agent: String,
        why: String,
        cached_live: Option<HashSet<String>>,
        extra_children: &HashSet<runtime::SessionId>,
    ) -> Result<tasks::Task, String> {
        let live = match cached_live {
            Some(set) => Some(set),
            None => self.collect_live_sessions(extra_children).await,
        };
        match live {
            Some(live_sessions) => tasks
                .ask(tasks::NoContinuationLive {
                    id,
                    agent,
                    why,
                    live_sessions,
                })
                .await
                .map_err(|e| e.to_string()),
            None => tasks
                .ask(tasks::NoContinuation { id, agent, why })
                .await
                .map_err(|e| e.to_string()),
        }
    }

    /// Notify `Tasks` that a parallel stream closed/deleted, passing live session
    /// ids so checkouts held by a live `continuing:session:<X>` child are kept.
    async fn release_stream_in_tasks(
        &mut self,
        session: runtime::SessionId,
        extra_children: &HashSet<runtime::SessionId>,
    ) {
        let Some(t) = tasks::actor() else {
            self.unreleased_streams.push(session);
            return;
        };
        match self.collect_live_sessions(extra_children).await {
            Some(live_sessions) => {
                let _ = t
                    .tell(tasks::ReleaseStreamLive {
                        session: session.to_string(),
                        live_sessions,
                    })
                    .await;
            }
            None => {
                let _ = t.tell(tasks::ReleaseStream(session.to_string())).await;
            }
        }
    }

    /// Notify `Tasks` when a non-desk/non-stream child session ends a turn:
    /// a yielded turn with a report wakes the checkout holder (`ChildrenCompleted`);
    /// a failed/cancelled/timed-out or empty-report end runs the deferred fence.
    /// Runs only for sessions that have a parent (never parentless root chats).
    async fn continuing_child_turn_finished(&self, session: runtime::SessionId, stop_reason: &str) {
        let Some(t) = tasks::actor() else {
            return;
        };
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        let Ok(store) = agents.ask(agent::DurableStore).await else {
            return;
        };
        let Ok(Some(row)) = store.session(session).await else {
            return;
        };
        if row.parent.is_none() {
            return;
        }
        if !desk::nudges::yielded(stop_reason) {
            let _ = t
                .tell(tasks::ContinuingChildFailed {
                    child: session.to_string(),
                    reason: Some(format!("stop_reason={stop_reason}")),
                })
                .await;
            return;
        }
        let mut summary: Option<String> = None;
        if let Ok((req, reply)) = store.last_exchange(session).await {
            if req.is_some() && reply.trim().is_empty() {
                let _ = t
                    .tell(tasks::ContinuingChildFailed {
                        child: session.to_string(),
                        reason: Some("ended without final report".into()),
                    })
                    .await;
                return;
            }
            let first = reply
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("");
            if !first.is_empty() {
                let clipped: String = first.chars().take(200).collect();
                summary = Some(clipped);
            }
        }
        let _ = t
            .tell(tasks::ContinuingChildFinished {
                child: session.to_string(),
                summary,
            })
            .await;
    }

    /// One pinned session titled `<name> · desk`, marked as the agent's desk on
    /// its row, with the file's model and tools ceiling; the episode row; the
    /// read model. One desk per agent (STALE-WAKE-DESKS): the session already
    /// marked `desk = name` here is reopened — a new one is created only when
    /// there is none (or the last was retired for context, [`Self::put_away`]).
    /// Silently skipped when the agent actor is not up yet (`Tick` retries).
    async fn open_desk(&mut self, f: &AgentFile) {
        self.open_desk_with(f, true).await;
    }

    /// [`Self::open_desk`]; `release: false` (179 D2, an un-pause whose
    /// suspended work resumed) keeps the reopened desk's claims — they are
    /// the resumed turns' wake, not a dead turn's.
    async fn open_desk_with(&mut self, f: &AgentFile, release: bool) {
        let name = f.name.as_str();
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        let mut existing = agents
            .ask(agent::DeskSession(name.to_owned()))
            .await
            .ok()
            .flatten();
        if let Some(session) = existing {
            let identity = agents.ask(agent::DurableStore).await.ok();
            let mismatch = match identity {
                Some(store) => match store.memory_identity(session).await {
                    Ok((Some((_, isolated, _)), _)) => isolated != f.isolated_memory,
                    Ok((None, _)) => f.isolated_memory,
                    Err(_) => true,
                },
                None => true,
            };
            if mismatch {
                if let Err(e) = self.retire_memory_context(name).await {
                    tracing::warn!(agent = %name, "memory context not retired: {e}");
                    return;
                }
                existing = None;
            }
        }
        // 137 D12 / per-kind defaults: the file's `memory:`, else `memory_defaults.desk` (default Log).
        let wanted = self.desk_mode(f);
        // 148 F7: a `model:` the catalog no longer resolves does not keep
        // the desk shut — the default stands in (warned).
        let configured = resolve_configured(&agents, name, f.model.clone()).await;
        let session = match existing {
            Some(s) => s,
            None => {
                let open = agents
                    .ask(agent::CreateSession {
                        options: agent::CreateSessionOptions {
                            model: configured.clone(),
                            memory: Some(wanted),
                            ..Default::default()
                        },
                        peer: None,
                    })
                    .await;
                let session = match open {
                    Ok(o) => o.session,
                    Err(e) => {
                        tracing::warn!(agent = %name, "desk not opened: {e}");
                        return;
                    }
                };
                if let Err(e) = agents
                    .ask(agent::RenameSession {
                        session,
                        title: format!("{name} · desk"),
                    })
                    .await
                {
                    tracing::warn!(agent = %name, "desk not named: {e}");
                }
                if let Err(e) = agents
                    .ask(agent::MarkDesk {
                        session,
                        agent: Some(name.to_owned()),
                    })
                    .await
                {
                    tracing::warn!(agent = %name, "desk not marked: {e}");
                }
                session
            }
        };
        // Backfill legacy desk provenance before any turn, too.
        if let Err(e) = agents
            .ask(agent::MarkDesk {
                session,
                agent: Some(name.to_owned()),
            })
            .await
        {
            tracing::warn!(agent = %name, "desk identity unavailable: {e}");
            return;
        }
        // 183 §6.6: the desk answers to `<agent>@<engine>` from any machine of the mesh. A new
        // desk is an owner-scope root; an older desk keeps its scope and gains the alias.
        let alias = format!("{name}@{}", mesh::self_name());
        let scope = match existing {
            None => Some(agent::PeerScope::Owner),
            Some(_) => agents
                .ask(agent::GetCommunication {
                    session: Some(session),
                })
                .await
                .ok()
                .filter(|s| s.alias.as_deref() != Some(alias.as_str()))
                .map(|s| s.scope),
        };
        if let Some(scope) = scope
            && let Err(e) = agents
                .ask(agent::SetPeerScope {
                    root: session,
                    scope,
                    alias: Some(alias),
                })
                .await
        {
            tracing::warn!(agent = %name, "desk alias not set: {e}");
        }
        // 148 E2: the agent's configured model — a native child of the desk
        // that names none starts on it (a hired agent's `model:`, theuth's
        // live `roster.theuth_model`). Re-sent on every (re)open: Agents
        // drops the entry when a desk is put away.
        if let Err(e) = agents
            .ask(agent::SetDeskModel {
                session,
                model: configured.clone(),
                effort: f.effort.clone(),
            })
            .await
        {
            tracing::warn!(agent = %name, "desk model not recorded: {e}");
        }
        if let Err(e) = agents
            .ask(agent::SetDeskFallback {
                session,
                fallback: self.effective_fallback(&f.fallback),
            })
            .await
        {
            tracing::warn!(agent = %name, "desk fallback list not recorded: {e}");
        }
        if let Err(e) = agents
            .ask(agent::SetDeskSuggestions {
                session,
                enabled: f.suggestions,
            })
            .await
        {
            tracing::warn!(agent = %name, "desk suggestions not recorded: {e}");
        }
        if existing.is_none() && !f.environments.is_empty() {
            self.activate_agent_environments(name, session, &f.environments, session, None, true)
                .await;
        }
        let mut model = configured.clone();
        let mut desk_working = false;
        let mut desk_primed = false;
        let mut desk_serving: Option<desk::Serving> = None;
        let mut restored_streams: HashMap<runtime::SessionId, desk::StreamServing> = HashMap::new();
        let mut max_stream_n = 0u32;
        if existing.is_some() {
            // A desk put away by an earlier build was archived; it is the desk again.
            let _ = agents
                .ask(agent::ArchiveSession {
                    session,
                    archived: false,
                })
                .await;
            let store = if release {
                agents.ask(agent::DurableStore).await.ok()
            } else {
                None
            };
            let auto_resume = self.auto_resume();
            let desk_open_turn = if release && auto_resume {
                match store.as_ref() {
                    Some(st) => st.open_turn(session).await.ok().flatten().is_some(),
                    None => false,
                }
            } else {
                false
            };
            if desk_open_turn {
                tracing::info!(
                    agent = %name,
                    %session,
                    "238: boot desk has open turn; keeping wake claims and rehydrating serving"
                );
                desk_working = true;
                desk_primed = true;
                if tasks::actor().is_some() {
                    desk_serving = Self::rehydrate_serving(name, session, store.as_ref()).await;
                } else {
                    self.pending_serving_rehydrate.push(name.to_owned());
                }
            } else {
                // Whatever turn claimed wakes on it died with the last process.
                // 178: at boot the roster opens desks before the tasks plugin
                // starts; the release then waits for `TasksUp` — without it the
                // dead turn's claim held the agent's queue for good.
                match tasks::actor() {
                    _ if !release => {}
                    Some(t) => {
                        let _ = t.tell(tasks::ReleaseClaims(session.to_string())).await;
                    }
                    None => self.unreleased.push(session),
                }
            }
            // 238: on normal boot/reopen, rehydrate any unarchived parallel streams of
            // this desk that have an auto-resuming open turn, and archive+release any
            // orphaned streams so they neither leak the stream cap nor hold checkouts.
            if release
                && let Some(st) = store.as_ref()
                && let Ok(live) = st.live_streams_of_desk(session).await
            {
                for (sid, label) in live {
                    if let Some(n) = Self::parse_stream_num(&label) {
                        max_stream_n = max_stream_n.max(n);
                    }
                    let has_open_turn = st.open_turn(sid).await.ok().flatten().is_some();
                    if auto_resume && has_open_turn {
                        let start_cost_usd = Self::session_cost_usd(&agents, sid).await;
                        let serving = if tasks::actor().is_some() {
                            Self::rehydrate_serving(name, sid, Some(st))
                                .await
                                .unwrap_or_else(|| Self::synthetic_serving(name, sid, None))
                        } else {
                            Self::synthetic_serving(name, sid, None)
                        };
                        tracing::info!(
                            agent = %name,
                            desk = %session,
                            stream = %sid,
                            label = %label,
                            task = ?serving.wake.task,
                            "238: boot rehydrated live stream with open turn"
                        );
                        desk_primed = true;
                        restored_streams.insert(
                            sid,
                            desk::StreamServing {
                                label,
                                serving,
                                working: true,
                                turns: 0,
                                start_cost_usd,
                                pending_notes: Vec::new(),
                                waiting_next_ms: None,
                                last_outcome: None,
                            },
                        );
                    } else {
                        self.close_orphan_stream(&agents, name, session, sid, &label)
                            .await;
                    }
                }
            }
            // 148 E3/F4: a reopened desk runs on its effective model — the
            // configured one, else the live default; `switch_session` leaves
            // a row already storing it alone. A fresh session was created
            // with it above.
            if let Some(m) = effective_model(&agents, configured).await {
                model = switch_session(&agents, name, session, m).await.or(model);
            }
        }
        if let Err(e) = agents
            .ask(agent::PinSession {
                session,
                pinned: true,
            })
            .await
        {
            tracing::warn!(agent = %name, "desk not pinned: {e}");
        }
        // 67 §6.3: the file's `tools:` is the registry ceiling on the desk root;
        // children inherit it by the min-over-ancestors rule.
        if let Some(cap) = f
            .tools
            .as_deref()
            .and_then(|t| t.parse::<::tools::Risk>().ok())
            && let Ok(Some(reg)) =
                ActorRef::<::tools::ToolRegistry>::lookup(::tools::REGISTRY_ACTOR)
        {
            let _ = reg
                .tell(::tools::SetCap {
                    session,
                    cap: Some(cap),
                })
                .await;
        }
        // 245 Ruling 4 & 5: resolve the agent's profile loadout once at desk session start and
        // freeze it; reopened desks keep their already-frozen loadout (`only_if_absent`).
        // On resolve failure for a scoped desk, fail CLOSED to base floor + `never:` and record
        // an owner-visible session error rather than running on Everything.
        {
            let subject = if name == AgentName::DEFAULT {
                ::tools::SessionSubject::RootTheuth
            } else {
                ::tools::SessionSubject::Scoped
            };
            let frozen_at_ms = i64::try_from(now_ms()).unwrap_or(i64::MAX);
            match ::tools::profiles::resolve_for_subject(
                &self.rt.data_dir,
                subject,
                f.profiles.as_deref(),
                &f.tools_extra,
                &f.never,
                frozen_at_ms,
            ) {
                Ok(loadout) => {
                    if let Err(e) = agents
                        .ask(agent::InstallSessionLoadout {
                            session,
                            loadout,
                            only_if_absent: existing.is_some(),
                        })
                        .await
                    {
                        tracing::error!(agent = %name, "desk loadout not installed: {e}");
                    }
                }
                Err(e) => {
                    let message = if subject == ::tools::SessionSubject::Scoped {
                        tracing::error!(
                            agent = %name,
                            "desk loadout resolution failed, failing closed to base floor: {e}"
                        );
                        let closed = ::tools::SessionLoadout::fail_closed(&f.never, frozen_at_ms);
                        if let Err(install_err) = agents
                            .ask(agent::InstallSessionLoadout {
                                session,
                                loadout: closed,
                                only_if_absent: existing.is_some(),
                            })
                            .await
                        {
                            tracing::error!(
                                agent = %name,
                                "desk fail-closed loadout not installed: {install_err}"
                            );
                        }
                        format!(
                            "desk `{name}` profile resolution failed ({e}); failed closed to base tools only"
                        )
                    } else {
                        tracing::error!(
                            agent = %name,
                            "root desk `{name}` profile resolution failed (kept Everything): {e}"
                        );
                        format!(
                            "root desk `{name}` profile resolution failed ({e}); kept Everything"
                        )
                    };
                    let _ = agents
                        .ask(agent::RecordSessionError { session, message })
                        .await;
                }
            }
        }
        let now = now_ms();
        let episode = match self
            .store
            .open_episode(name, &session.to_string(), now)
            .await
        {
            Ok(ep) => ep.id,
            Err(e) => {
                tracing::warn!(agent = %name, "episode not recorded: {e:#}");
                String::new()
            }
        };
        // 137 R1-D7 / D14: a reopened desk whose session is in the other
        // mode switches at its next idle moment (backfill, then flip); a
        // per-agent `view_bytes:` is applied the same way.
        // 201 §4.2: the per-agent `tail_*:` keys go to the desk session
        // every open (a cleared key clears), below the session's own
        // override. 201 §7.1 seam: `profile:` is phase P3's.
        let memory = agents
            .ask(agent::SessionMemoryQuery { session })
            .await
            .map(|m| m.mode)
            .unwrap_or_default();
        if let Some(bytes) = f.view_bytes
            && let Err(e) = agents
                .ask(agent::SetSessionViewBytes { session, bytes })
                .await
        {
            tracing::warn!(agent = %name, bytes, "desk view_bytes not applied: {e}");
        }
        let tail = agent::AgentTail {
            mode: f.tail_mode,
            low_bytes: f.tail_low_bytes,
            high_bytes: f.tail_high_bytes,
            low_share: f.tail_low_share,
            high_share: f.tail_high_share,
            profile: f.profile,
        };
        if let Err(e) = agents
            .ask(agent::SetSessionAgentTail { session, tail })
            .await
        {
            tracing::warn!(agent = %name, "desk tail keys not applied: {e}");
        }
        // 137G: the agent's `memory_model:` is its desk's compactor default
        // (below a chat's own pick), with its `memory_effort:` (194); written
        // every open, so a cleared key clears.
        if let Err(e) = agents
            .ask(agent::SetAgentCompactorModel {
                session,
                model: f.memory_model.clone(),
                effort: f.memory_effort.clone(),
            })
            .await
        {
            tracing::warn!(agent = %name, model = ?f.memory_model, effort = ?f.memory_effort, "desk memory_model not applied: {e}");
        }
        self.shared.set_desk(name, session);
        self.shared.set_desk_memory(name, memory);
        for (&sid, st) in &restored_streams {
            self.shared.register_stream(sid, session, &st.label, name);
        }
        self.desks.insert(
            name.to_owned(),
            desk::Desk {
                session,
                episode,
                last_active_ms: now,
                working: desk_working,
                primed: desk_primed,
                model,
                serving: desk_serving,
                memory,
                pending_memory: (memory != wanted).then_some(wanted),
                streams: restored_streams,
                next_stream_n: max_stream_n + 1,
                pending_notes: Vec::new(),
                file_touches: HashMap::new(),
                active_calls: HashMap::new(),
            },
        );
        tracing::info!(agent = %name, %session, %memory, "desk opened");
        self.apply_pending_memory(name).await;
    }

    /// 137 D12 / per-kind defaults: the mode a desk of `f` runs in.
    /// The agent file's `memory:` wins; otherwise `memory_defaults.desk`
    /// (falling back from `Log` to `Epochs` when `agent.log.index` is off).
    fn desk_mode(&self, f: &AgentFile) -> agent::MemoryMode {
        match f.memory {
            Some(mode) => mode,
            None => {
                let mode = self.memory_defaults.desk;
                if mode == agent::MemoryMode::Log && !self.log_index {
                    agent::MemoryMode::Epochs
                } else {
                    mode
                }
            }
        }
    }

    /// 148 E3: `roster.theuth_model` := `model` (a canonical id, or `None`
    /// for the default): written to `config.yaml` (best-effort, like
    /// `agent::SetSubagentModel`: a failure is logged and the live value
    /// still changes; an empty value reads back as `None`), kept live,
    /// mirrored into the synthesised `theuth` file, applied to its open desk.
    async fn set_theuth_model(&mut self, model: Option<String>) {
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) = runtime::write_config_value(
            &path,
            "roster",
            "theuth_model",
            model.as_deref().unwrap_or_default(),
        ) {
            tracing::warn!("config.yaml: {e}");
        }
        self.cfg.theuth_model = model;
        self.refresh_theuth().await;
    }

    /// 194 rows 4–5: `roster.theuth_effort` := `effort`, written to
    /// `config.yaml` (quoted so a bare budget stays a string; `~` clears),
    /// then kept live. R1: a failed write is the caller's `Err` and leaves
    /// the live value alone. The caller refreshes theuth.
    fn store_theuth_effort(&mut self, effort: Option<String>) -> Result<(), String> {
        let value = effort
            .as_deref()
            .map_or_else(|| "~".to_owned(), |e| format!("\"{e}\""));
        let path = self.rt.data_dir.join("config.yaml");
        runtime::write_config_value(&path, "roster", "theuth_effort", &value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        self.cfg.theuth_effort = effort;
        Ok(())
    }

    /// 194 [`SetTheuthEffort`]: validate against theuth's effective model,
    /// store, then refresh theuth (its file and desk, open or not).
    async fn put_theuth_effort(
        &mut self,
        effort: Option<String>,
    ) -> Result<Option<String>, String> {
        if let Some(e) = &effort {
            let agents = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
                .ok()
                .flatten()
                .ok_or_else(|| "agent actor not running".to_owned())?;
            let model = effective_model(&agents, self.cfg.theuth_model.clone()).await;
            agents
                .ask(agent::ValidateEffort {
                    model,
                    effort: e.clone(),
                })
                .await
                .map_err(|e| e.to_string())?;
        }
        self.store_theuth_effort(effort.clone())?;
        self.refresh_theuth().await;
        self.put_unopened_desk_effort().await;
        Ok(effort)
    }

    /// 194 R1: theuth's effort setting changed while its (lazily opened) desk
    /// is not open: put the persisted desk row on it, so the next open starts
    /// on the setting, not on the row's stale value. An open desk got it from
    /// [`Self::refresh_theuth`]. A desk-local `/effort` survives every open
    /// that follows no change.
    async fn put_unopened_desk_effort(&self) {
        let name = AgentName::DEFAULT;
        if self.desks.contains_key(name) {
            return;
        }
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        let Some(session) = agents
            .ask(agent::DeskSession(name.to_owned()))
            .await
            .ok()
            .flatten()
        else {
            return;
        };
        let model = resolve_configured(&agents, name, self.cfg.theuth_model.clone()).await;
        if let Err(e) = agents
            .ask(agent::SetDeskEffort {
                session,
                model,
                effort: self.cfg.theuth_effort.clone(),
            })
            .await
        {
            tracing::warn!(agent = %name, "desk effort not recorded: {e}");
        }
    }

    /// The synthesised `theuth` file: `file::default_agent` merged with the live
    /// `roster.theuth_model`, (194) `roster.theuth_effort`, and `roster.theuth`
    /// runtime overrides.
    fn theuth_file(&self) -> AgentFile {
        let mut f = AgentFile {
            effort: self.cfg.theuth_effort.clone(),
            ..file::default_agent(&self.rt.data_dir, self.cfg.theuth_model.clone())
        };
        file::apply_theuth_overrides(&mut f, &self.cfg.theuth);
        f
    }

    /// Persist `roster.theuth` runtime overrides to `config.yaml` (using the
    /// same config writer as `theuth_model`/`theuth_effort`), then update
    /// `self.cfg.theuth`. Only keys that are set in `next` or were set in the
    /// previous overrides (now cleared with `~`) are written. A write failure
    /// returns `Err` and leaves `self.cfg.theuth` unchanged.
    fn store_theuth_overrides(&mut self, next: &TheuthOverrides) -> Result<(), String> {
        let path = self.rt.data_dir.join("config.yaml");
        let old = &self.cfg.theuth;
        let write = |key: &str, val: Option<String>, had: bool| -> Result<(), String> {
            match val {
                Some(v) => runtime::write_nested_config_value(&path, "roster", "theuth", key, &v)
                    .map_err(|e| format!("config.yaml: {e}")),
                None if had => {
                    runtime::write_nested_config_value(&path, "roster", "theuth", key, "~")
                        .map_err(|e| format!("config.yaml: {e}"))
                }
                None => Ok(()),
            }
        };
        write("tools", next.tools.clone(), old.tools.is_some())?;
        write(
            "mcp",
            next.mcp
                .as_ref()
                .map(|l| serde_json::to_string(l).expect("Vec<String> serialises to JSON")),
            old.mcp.is_some(),
        )?;
        write("budget", next.budget.clone(), old.budget.is_some())?;
        write("runs_in", next.runs_in.clone(), old.runs_in.is_some())?;
        write("memory", next.memory.clone(), old.memory.is_some())?;
        write(
            "memory_model",
            next.memory_model.clone(),
            old.memory_model.is_some(),
        )?;
        write(
            "memory_effort",
            next.memory_effort
                .as_ref()
                .map(|e| serde_json::to_string(e).expect("str serialises to JSON")),
            old.memory_effort.is_some(),
        )?;
        write(
            "streams",
            next.streams.map(|n| n.to_string()),
            old.streams.is_some(),
        )?;
        write(
            "view_bytes",
            next.view_bytes.map(|b| b.to_string()),
            old.view_bytes.is_some(),
        )?;
        write("tail_mode", next.tail_mode.clone(), old.tail_mode.is_some())?;
        write(
            "tail_low_bytes",
            next.tail_low_bytes.map(|b| b.to_string()),
            old.tail_low_bytes.is_some(),
        )?;
        write(
            "tail_high_bytes",
            next.tail_high_bytes.map(|b| b.to_string()),
            old.tail_high_bytes.is_some(),
        )?;
        write(
            "tail_low_share",
            next.tail_low_share.map(|v| v.to_string()),
            old.tail_low_share.is_some(),
        )?;
        write(
            "tail_high_share",
            next.tail_high_share.map(|v| v.to_string()),
            old.tail_high_share.is_some(),
        )?;
        write("profile", next.profile.clone(), old.profile.is_some())?;
        write(
            "suggestions",
            next.suggestions.map(|b| b.to_string()),
            old.suggestions.is_some(),
        )?;
        write(
            "limits",
            next.limits
                .as_ref()
                .filter(|l| !l.is_empty())
                .map(|l| serde_json::to_string(l).expect("AgentLimits serialises to JSON")),
            old.limits.is_some(),
        )?;
        write(
            "environments",
            (!next.environments.is_empty()).then(|| {
                serde_json::to_string(&next.environments).expect("Vec<String> serialises to JSON")
            }),
            !old.environments.is_empty(),
        )?;
        write(
            "roles",
            (!next.roles.is_empty()).then(|| {
                serde_json::to_string(&next.roles).expect("Vec<String> serialises to JSON")
            }),
            !old.roles.is_empty(),
        )?;
        self.cfg.theuth = next.clone();
        Ok(())
    }

    /// Update the built-in `theuth` root agent's runtime fields via `PutAgent`.
    /// Refuses any change to identity/non-runtime fields (`body`, `paused`,
    /// `reports_to`, `org`, `title`, `capabilities`, `proposed_by`, `isolated_memory`,
    /// `model`, `effort`) before writing anything to `config.yaml`.
    ///
    /// An empty or whitespace-only `body` means "charter not part of this save"
    /// and skips the `body` comparison so runtime saves are not rejected when
    /// `prompt.md` changed after the caller loaded the file. Any non-empty
    /// `body` that differs from the current charter is still refused.
    async fn put_theuth(&mut self, mut f: AgentFile) -> Result<(), String> {
        let current = self.theuth_file();
        let norm = |s: &Option<String>| {
            s.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let body = f.body.trim();
        if !body.is_empty() && body != current.body.trim() {
            return Err(
                "theuth is the built-in default agent: edit prompt.md to change its charter".into(),
            );
        }
        if f.paused != current.paused {
            return Err("theuth is the built-in default agent and cannot be paused".into());
        }
        if f.reports_to.trim() != current.reports_to {
            return Err(
                "theuth is the built-in default agent: reports_to cannot be changed".into(),
            );
        }
        if norm(&f.org) != current.org {
            return Err(ERR_THEUTH_ORG_IMMUTABLE.into());
        }
        if f.title.trim() != current.title {
            return Err("theuth is the built-in default agent: title cannot be changed".into());
        }
        if norm(&f.capabilities) != current.capabilities {
            return Err(
                "theuth is the built-in default agent: capabilities cannot be changed".into(),
            );
        }
        if norm(&f.proposed_by) != current.proposed_by {
            return Err(
                "theuth is the built-in default agent: proposed_by cannot be changed".into(),
            );
        }
        if f.isolated_memory != current.isolated_memory {
            return Err(
                "theuth is the built-in default agent: isolated_memory cannot be changed".into(),
            );
        }
        if norm(&f.model) != current.model {
            return Err(
                "theuth is the built-in default agent: its model is set in Settings".into(),
            );
        }
        if norm(&f.effort) != current.effort {
            return Err(
                "theuth is the built-in default agent: its effort is set in Settings".into(),
            );
        }
        if f.profiles.is_some()
            || f.tools_extra.iter().any(|s| !s.trim().is_empty())
            || f.never.iter().any(|s| !s.trim().is_empty())
        {
            return Err(
                "root theuth desk always resolves to Everything; narrower profiles are refused"
                    .into(),
            );
        }
        f.environments = file::normalize_environments(f.environments);
        f.roles = file::validate_roles(f.roles)?;
        let added_envs: Vec<String> = f
            .environments
            .iter()
            .filter(|e| !current.environments.iter().any(|old| old == *e))
            .cloned()
            .collect();
        validate_approved_environments(&added_envs).await?;
        let removed_envs = file::removed_environments(&current.environments, &f.environments);
        settle_memory_effort(&mut f, Some(&current)).await?;
        let next = file::validate_theuth_runtime(&f)?;
        self.store_theuth_overrides(&next)?;
        self.refresh_theuth().await;
        self.publish_agents().await;
        let updated = self.theuth_file();
        if updated.tools != current.tools {
            if let Some(session) = self.desks.get(AgentName::DEFAULT).map(|d| d.session)
                && let Some(cap) = updated
                    .tools
                    .as_deref()
                    .and_then(|t| t.parse::<::tools::Risk>().ok())
                && let Ok(Some(reg)) =
                    ActorRef::<::tools::ToolRegistry>::lookup(::tools::REGISTRY_ACTOR)
            {
                let _ = reg
                    .tell(::tools::SetCap {
                        session,
                        cap: Some(cap),
                    })
                    .await;
            }
            if let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) {
                let _ = agents
                    .tell(agent::communication::network::InboxPersonasChanged)
                    .await;
            }
        }
        if (
            updated.memory_model.as_deref(),
            updated.memory_effort.as_deref(),
        ) != (
            current.memory_model.as_deref(),
            current.memory_effort.as_deref(),
        ) {
            self.apply_desk_memory_model(
                AgentName::DEFAULT,
                updated.memory_model.clone(),
                updated.memory_effort.clone(),
            )
            .await;
        }
        if let Some(session) = self.desks.get(AgentName::DEFAULT).map(|d| d.session)
            && let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        {
            if updated.view_bytes != current.view_bytes
                && let Some(bytes) = updated.view_bytes
                && let Err(e) = agents
                    .ask(agent::SetSessionViewBytes { session, bytes })
                    .await
            {
                tracing::warn!(
                    agent = AgentName::DEFAULT,
                    bytes,
                    "desk view_bytes not applied: {e}"
                );
            }
            if (
                updated.tail_mode,
                updated.tail_low_bytes,
                updated.tail_high_bytes,
                updated.tail_low_share,
                updated.tail_high_share,
                updated.profile,
            ) != (
                current.tail_mode,
                current.tail_low_bytes,
                current.tail_high_bytes,
                current.tail_low_share,
                current.tail_high_share,
                current.profile,
            ) {
                let tail = agent::AgentTail {
                    mode: updated.tail_mode,
                    low_bytes: updated.tail_low_bytes,
                    high_bytes: updated.tail_high_bytes,
                    low_share: updated.tail_low_share,
                    high_share: updated.tail_high_share,
                    profile: updated.profile,
                };
                if let Err(e) = agents
                    .ask(agent::SetSessionAgentTail { session, tail })
                    .await
                {
                    tracing::warn!(
                        agent = AgentName::DEFAULT,
                        "desk tail keys not applied: {e}"
                    );
                }
            }
        }
        if updated.memory != current.memory {
            let wanted = self.desk_mode(&updated);
            if let Some(d) = self.desks.get_mut(AgentName::DEFAULT) {
                d.pending_memory = (d.memory != wanted).then_some(wanted);
            }
            self.apply_pending_memory(AgentName::DEFAULT).await;
        }
        if updated.suggestions != current.suggestions {
            self.apply_desk_suggestions(AgentName::DEFAULT, updated.suggestions)
                .await;
        }
        if !removed_envs.is_empty() {
            self.deactivate_removed_environments(AgentName::DEFAULT, &removed_envs)
                .await;
        }
        Ok(())
    }

    /// theuth's live model or effort changed: mirror both into its file and
    /// apply them to its open desk.
    async fn refresh_theuth(&mut self) {
        self.shared.set_theuth(self.theuth_file());
        self.apply_desk_model(AgentName::DEFAULT, self.cfg.theuth_model.clone())
            .await;
    }

    /// 148 E2/E3: the agent's configured model changed (theuth's live value,
    /// a hired agent's `model:` through [`PutAgent`] or an on-disk edit):
    /// tell Agents (its native children start on it) and put the open desk
    /// on its effective model — the configured one, else the live default
    /// (`switch_session` skips a row already storing it). 194: the file's
    /// `effort:` travels with it. No-op without an open desk.
    async fn apply_desk_model(&mut self, name: &str, configured: Option<String>) {
        let Some(session) = self.desks.get(name).map(|d| d.session) else {
            return;
        };
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        let configured = resolve_configured(&agents, name, configured).await;
        if let Err(e) = agents
            .ask(agent::SetDeskModel {
                session,
                model: configured.clone(),
                effort: self.shared.file(name).and_then(|f| f.effort),
            })
            .await
        {
            tracing::warn!(agent = %name, "desk model not recorded: {e}");
        }
        if let Some(m) = effective_model(&agents, configured).await
            && let Some(id) = switch_session(&agents, name, session, m).await
            && let Some(d) = self.desks.get_mut(name)
        {
            d.model = Some(id);
        }
    }

    /// 137G: the agent's `memory_model` (194: or `memory_effort`) changed (a
    /// [`PutAgent`] or an on-disk edit): its open desk's compactor default
    /// follows, live.
    async fn apply_desk_memory_model(
        &self,
        name: &str,
        model: Option<String>,
        effort: Option<String>,
    ) {
        let Some(session) = self.desks.get(name).map(|d| d.session) else {
            return;
        };
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        if let Err(e) = agents
            .ask(agent::SetAgentCompactorModel {
                session,
                model,
                effort,
            })
            .await
        {
            tracing::warn!(agent = %name, "desk memory_model not applied: {e}");
        }
    }

    /// The usage-limit fallback list an agent runs with: its own `fallback:`, else
    /// the `roster.fallback` default (empty = no fallback).
    fn effective_fallback(&self, own: &[agent::FallbackModel]) -> Vec<agent::FallbackModel> {
        if own.is_empty() {
            self.cfg.fallback.clone()
        } else {
            own.to_vec()
        }
    }

    /// Push the agent's `fallback:` list to its open desk session, live.
    async fn apply_desk_fallback(&self, name: &str, own: &[agent::FallbackModel]) {
        let Some(session) = self.desks.get(name).map(|d| d.session) else {
            return;
        };
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        if let Err(e) = agents
            .ask(agent::SetDeskFallback {
                session,
                fallback: self.effective_fallback(own),
            })
            .await
        {
            tracing::warn!(agent = %name, "desk fallback list not applied: {e}");
        }
    }

    /// Push the agent's `suggestions` setting to its open desk session, live.
    async fn apply_desk_suggestions(&self, name: &str, enabled: bool) {
        let Some(session) = self.desks.get(name).map(|d| d.session) else {
            return;
        };
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        if let Err(e) = agents
            .ask(agent::SetDeskSuggestions { session, enabled })
            .await
        {
            tracing::warn!(agent = %name, "desk suggestions not applied: {e}");
        }
    }

    /// Activate `agent_envs` on a newly started agent session (`session`), skipping any
    /// environment that is later disabled, unapproved, or deleted and recording one line
    /// in the session plus a desk note on `desk_session` (never crashing).
    async fn activate_agent_environments(
        &mut self,
        agent_name: &str,
        session: runtime::SessionId,
        agent_envs: &[String],
        desk_session: runtime::SessionId,
        stream_label: Option<&str>,
        replace: bool,
    ) {
        if agent_envs.is_empty() {
            return;
        }
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        let Ok(store) = agents.ask(agent::DurableStore).await else {
            tracing::warn!(agent = %agent_name, %session, "durable store unavailable for agent environments");
            return;
        };
        let overlay = ::tools::spawn_wrap::env_overlay();
        let reg = ActorRef::<::tools::ToolRegistry>::lookup(::tools::REGISTRY_ACTOR)
            .ok()
            .flatten();
        let activation = activate_agent_environments_with(
            agent_name,
            session,
            agent_envs,
            &store,
            overlay.as_deref(),
            reg.as_ref(),
            replace,
        )
        .await;
        if activation.skipped.is_empty() {
            return;
        }
        let line = skipped_envs_line(agent_name, &activation.skipped);
        let note = desk::notice("environment", &line);
        #[cfg(test)]
        self.test_notes.push((session, note.clone()));
        if let Err(e) = agents
            .ask(agent::DeliverNote {
                session,
                text: note.clone(),
            })
            .await
        {
            tracing::warn!(agent = %agent_name, %session, "skipped-env session note dropped: {e}");
        }
        if session != desk_session {
            #[cfg(test)]
            self.test_notes.push((desk_session, note.clone()));
            if let Err(e) = agents
                .ask(agent::DeliverNote {
                    session: desk_session,
                    text: note,
                })
                .await
            {
                tracing::warn!(agent = %agent_name, desk = %desk_session, "skipped-env desk note dropped: {e}");
            }
        }
        let ledger_msg = agent::AppendDeskLedger {
            desk: desk_session,
            section: agent::endless::ledger::Section::Constraints,
            text: line,
            stream: stream_label.map(str::to_owned),
            closed: false,
        };
        #[cfg(test)]
        self.test_ledger_appends.push(ledger_msg.clone());
        if let Err(e) = agents.ask(ledger_msg).await {
            tracing::debug!(agent = %agent_name, desk = %desk_session, "skipped-env desk ledger note not appended: {e}");
        }
    }

    /// Turn off `removed` environments in every live session (desk, parallel streams,
    /// and live child sessions) of `name`. Making a session less privileged is never gated.
    async fn deactivate_removed_environments(&self, name: &str, removed: &[String]) {
        if removed.is_empty() {
            return;
        }
        let Some(d) = self.desks.get(name) else {
            return;
        };
        let mut live_sessions = vec![d.session];
        for &sid in d.streams.keys() {
            if !live_sessions.contains(&sid) {
                live_sessions.push(sid);
            }
        }
        let roots = live_sessions.clone();
        for root in roots {
            for child in Self::children_of(root).await {
                if !live_sessions.contains(&child.id) {
                    live_sessions.push(child.id);
                }
            }
        }
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        let Ok(store) = agents.ask(agent::DurableStore).await else {
            return;
        };
        let overlay = ::tools::spawn_wrap::env_overlay();
        let reg = ActorRef::<::tools::ToolRegistry>::lookup(::tools::REGISTRY_ACTOR)
            .ok()
            .flatten();
        for sid in live_sessions {
            deactivate_session_environments(
                &agents,
                &store,
                sid,
                removed,
                overlay.as_deref(),
                reg.as_ref(),
            )
            .await;
        }
    }

    /// 137 R1-D7 / D14: switch the desk session to its pending mode if it is
    /// idle now; `busy` keeps it pending for the next turn end or tick. One
    /// `info!` with the backfill ETA (and model) when the switch lands.
    /// Idempotent across restarts: the mode is a column, so a switched desk
    /// has nothing pending the next time it opens.
    async fn apply_pending_memory(&mut self, name: &str) {
        let Some((session, mode)) = self
            .desks
            .get(name)
            .filter(|d| !d.working && d.streams.is_empty())
            .and_then(|d| d.pending_memory.map(|m| (d.session, m)))
        else {
            return;
        };
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        match agents
            .ask(agent::SetSessionMemory {
                session,
                mode,
                filter: agent::UnitFilter::All,
                restore_previous: false,
            })
            .await
        {
            Ok(r) => {
                let m = r.memory;
                if let Some(d) = self.desks.get_mut(name) {
                    d.memory = m.mode;
                    d.pending_memory = None;
                }
                self.shared.set_desk_memory(name, m.mode);
                let est = agent::endless_ext::backfill_estimate(&m);
                tracing::info!(agent = %name, %session, %mode, units = est.units, eta_secs = est.eta_secs, model = %est.model, usd = est.usd, "desk memory switched");
            }
            Err(e) if e.to_string().contains("busy") => {
                tracing::debug!(agent = %name, "desk memory switch deferred: busy");
            }
            Err(e) => {
                tracing::warn!(agent = %name, %mode, "desk memory not switched: {e}");
                if let Some(d) = self.desks.get_mut(name) {
                    d.pending_memory = None;
                }
            }
        }
    }

    /// [`OpenDesk`]: the open desk's session, else open one now (theuth's
    /// lazily like [`DeliverWake`] does). The refusals name their gate.
    async fn desk_or_open(&mut self, name: &str) -> Result<runtime::SessionId, String> {
        if let Some(d) = self.desks.get(name) {
            return Ok(d.session);
        }
        let file = if name == AgentName::DEFAULT {
            self.shared.theuth()
        } else {
            self.shared.file(name)
        }
        .ok_or_else(|| "no such agent".to_owned())?;
        if file.paused {
            return Err("agent is paused".into());
        }
        if file.proposed_by.is_some() {
            return Err("agent is a proposal awaiting approval".into());
        }
        if self.is_closing(name) {
            return Err("desk is closing; try again in a moment".into());
        }
        self.open_desk(&file).await;
        self.desks
            .get(name)
            .map(|d| d.session)
            .ok_or_else(|| "desk not opened (agent actor not running)".to_owned())
    }

    /// Close the agent's episode (67 §6.2): the desk stops taking wakes now;
    /// a primed desk gets the journal turn and finishes in `finish_closing`,
    /// an empty one is put away at once. The agent → session mapping is kept
    /// (STALE-WAKE-DESKS): the desk is closed in memory, not severed.
    /// 179: a pause (`reason` [`PAUSED`]) is a clean quit for the desk — no
    /// journal turn, no "no continuation" rule; the claim and the served
    /// wake are kept for the un-pause ([`PausedDesk`]).
    async fn close_desk(&mut self, name: &str, reason: &str) {
        let Some(d) = self.desks.remove(name) else {
            return;
        };
        self.refreshing.remove(&d.session);
        if reason == PAUSED {
            for sid in d.streams.keys() {
                self.shared.unregister_stream(*sid);
            }
            self.held.insert(
                name.to_owned(),
                PausedDesk {
                    session: d.session,
                    serving: d.serving,
                    finished: None,
                    streams: d.streams,
                    finished_streams: HashMap::new(),
                },
            );
            self.put_away(name, d.session, &d.episode, reason, None)
                .await;
            return;
        }
        for sid in d.streams.keys() {
            self.shared.unregister_stream(*sid);
        }
        // 67 §7.3 last rule (70 DESK-PROTOCOL 3): a task the episode leaves in
        // `doing` with no continuation is blocked and the manager woken.
        if d.primed
            && let Some(t) = tasks::actor()
        {
            match t
                .ask(tasks::EpisodeClosing {
                    agent: name.to_owned(),
                    session: d.session.to_string(),
                })
                .await
            {
                Ok(blocked) if !blocked.is_empty() => {
                    tracing::warn!(agent = %name, ?blocked, "episode closed with tasks left in doing: blocked, manager woken")
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(agent = %name, "episode closing not applied to tasks: {e}")
                }
            }
        }
        if !d.primed {
            self.put_away(name, d.session, &d.episode, reason, None)
                .await;
            return;
        }
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            self.put_away(name, d.session, &d.episode, reason, None)
                .await;
            return;
        };
        if let Err(e) = agents
            .ask(agent::SendInput {
                session: Some(d.session),
                text: desk::notice(
                    "journal",
                    if self.shared.file(name).is_some_and(|f| f.isolated_memory) {
                        desk::ISOLATED_CLOSING
                    } else {
                        desk::CLOSING
                    },
                ),
                files: vec![],
                delivery: agent::Delivery::default(),
                id: None,
                channel: None,
                origin: Some(agent::InputOrigin::Harness),
            })
            .await
        {
            tracing::warn!(agent = %name, "closing turn not started: {e}");
            self.put_away(name, d.session, &d.episode, reason, None)
                .await;
            return;
        }
        self.closing.insert(
            d.session,
            Closing {
                agent: name.to_owned(),
                episode: d.episode,
                reason: reason.to_owned(),
                text: String::new(),
                deadline_ms: now_ms() + CLOSING_GRACE_MS,
            },
        );
    }

    /// Write `text` (a closing or refresh turn's reply) to the agent's journal file; empty is skipped.
    fn store_journal(&self, name: &str, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        match desk::write_journal(
            &self.rt.data_dir,
            name,
            text,
            self.cfg.journal_max_bytes as usize,
        ) {
            Ok(p) => tracing::info!(agent = %name, "journal written to {}", p.display()),
            Err(e) => tracing::warn!(agent = %name, "journal not written: {e}"),
        }
    }

    /// On the `Tick`: refresh the journal of every desk that [`desk::Desk::journal_refresh_due`]
    /// names, and give up on refresh turns that never finished. Sends the journal turn and returns;
    /// [`Self::finish_refresh`] writes the file when the turn ends. The desk is not closed or
    /// retired: it is marked `working` for the turn, so a wake arriving meanwhile is held or
    /// forked into a stream exactly as for any busy desk, never lost.
    async fn refresh_journals(&mut self) {
        let now = (self.clock)();
        let overdue: Vec<runtime::SessionId> = self
            .refreshing
            .iter()
            .filter(|(_, r)| now > r.deadline_ms)
            .map(|(s, _)| *s)
            .collect();
        for s in overdue {
            tracing::warn!(%s, "journal refresh turn gave no journal in time");
            self.finish_refresh(s, None).await;
        }
        let secs = self.cfg.journal_refresh_secs;
        let mut due = Vec::new();
        for (name, d) in &self.desks {
            if self.refreshing.values().any(|r| r.agent == *name) {
                continue;
            }
            let journal = desk::journal_modified_ms(&self.rt.data_dir, name);
            let attempted = self.refresh_attempted.get(name).copied().unwrap_or(0);
            if !d.journal_refresh_due(now, journal, attempted, secs, false) {
                continue;
            }
            let live_work = self
                .probe
                .liveness(&d.session.to_string())
                .await
                .is_some_and(|l| l.active_now);
            if !d.journal_refresh_due(now, journal, attempted, secs, live_work) {
                continue;
            }
            // Never under a task the desk is working (`doing`) or input waiting for its turn:
            // the journal turn would run ahead of that work.
            if Self::owns_doing_task(name).await || Self::has_queued_input(d.session).await {
                continue;
            }
            due.push(name.clone());
        }
        for name in due {
            self.start_journal_refresh(&name, now).await;
        }
    }

    /// `name` owns a task in `doing` (unknown without a tasks actor: `false`).
    async fn owns_doing_task(name: &str) -> bool {
        let Some(t) = tasks::actor() else {
            return false;
        };
        t.ask(tasks::ListTasks(tasks::TaskFilter {
            owner: Some(format!("agent:{name}")),
            state: Some(vec![tasks::TaskState::Doing]),
            ..Default::default()
        }))
        .await
        .is_ok_and(|l| !l.is_empty())
    }

    /// `session` holds input queued for its next turn (a user message, a held steer).
    async fn has_queued_input(session: runtime::SessionId) -> bool {
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return false;
        };
        agents
            .ask(agent::ListQueued { session })
            .await
            .is_ok_and(|q| !q.is_empty())
    }

    /// Send the journal-refresh turn to `name`'s idle desk (see [`Self::refresh_journals`]).
    async fn start_journal_refresh(&mut self, name: &str, now: u64) {
        let Some(session) = self.desks.get(name).map(|d| d.session) else {
            return;
        };
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        self.refresh_attempted.insert(name.to_owned(), now);
        let isolated = self.shared.file(name).is_some_and(|f| f.isolated_memory);
        if let Err(e) = agents
            .ask(agent::SendInput {
                session: Some(session),
                text: desk::notice("journal", &desk::refresh_prompt(isolated)),
                files: vec![],
                delivery: agent::Delivery::default(),
                id: None,
                channel: None,
                origin: Some(agent::InputOrigin::Harness),
            })
            .await
        {
            tracing::warn!(agent = %name, "journal refresh turn not started: {e}");
            return;
        }
        if let Some(d) = self.desks.get_mut(name) {
            d.working = true;
        }
        self.refreshing.insert(
            session,
            Refresh {
                agent: name.to_owned(),
                text: String::new(),
                deadline_ms: now + CLOSING_GRACE_MS,
            },
        );
        tracing::info!(agent = %name, %session, "journal refresh turn sent");
    }

    /// The refresh turn ended (`stop_reason` `Some`) or was given up (`None`): write the journal
    /// from a clean end and hand the desk back. Never retires, archives or reopens the session,
    /// and does not count as desk activity (the idle clock and the "active since" test see only
    /// real work).
    async fn finish_refresh(&mut self, session: runtime::SessionId, stop_reason: Option<&str>) {
        let Some(r) = self.refreshing.remove(&session) else {
            return;
        };
        if let Some(d) = self.desks.get_mut(&r.agent)
            && d.session == session
        {
            d.working = false;
        }
        if stop_reason.is_some_and(|s| !matches!(s, "cancelled" | "timed_out" | "error")) {
            self.store_journal(&r.agent, &r.text);
        } else {
            tracing::warn!(agent = %r.agent, ?stop_reason, "journal refresh produced no journal");
        }
    }

    /// The closing turn ended (or was given up): journal, episode row, archive
    /// the session, and open the next episode if the agent still wants one.
    async fn finish_closing(&mut self, session: runtime::SessionId) {
        let Some(c) = self.closing.remove(&session) else {
            return;
        };
        self.put_away(&c.agent, session, &c.episode, &c.reason, Some(&c.text))
            .await;
    }

    /// The episode is over. The session stays the agent's desk — pinned,
    /// marked, mapped — for the next episode (STALE-WAKE-DESKS: one desk per
    /// agent, across idle closes, lease moves and restarts). Only a `context`
    /// close retires it: the mark moves off the row, which is archived under
    /// `<name> · desk (superseded <date>)` so its transcript stays readable,
    /// and the next episode opens a fresh session.
    async fn put_away(
        &mut self,
        name: &str,
        session: runtime::SessionId,
        episode: &str,
        reason: &str,
        journal: Option<&str>,
    ) {
        if let Some(j) = journal {
            self.store_journal(name, j);
        }
        if !episode.is_empty()
            && let Err(e) = self.store.close_episode(episode, now_ms(), reason).await
        {
            tracing::warn!(agent = %name, "episode not closed: {e:#}");
        }
        if reason == "context" {
            if let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) {
                let _ = agents
                    .ask(agent::MarkDesk {
                        session,
                        agent: None,
                    })
                    .await;
                let date = chrono::Local::now().format("%Y-%m-%d");
                let _ = agents
                    .ask(agent::RenameSession {
                        session,
                        title: format!("{name} · desk (superseded {date})"),
                    })
                    .await;
                let _ = agents
                    .ask(agent::PinSession {
                        session,
                        pinned: false,
                    })
                    .await;
                let _ = agents
                    .ask(agent::ArchiveSession {
                        session,
                        archived: true,
                    })
                    .await;
            }
            self.shared.clear_desk(name);
            self.shared.forget(session);
        }
        tracing::info!(agent = %name, %session, %reason, "episode closed");
        if !self.desks.contains_key(name)
            && let Some(f) = self.wanted().into_iter().find(|f| f.name.as_str() == name)
        {
            self.open_desk(&f).await;
        }
    }

    /// The window of `model`, fetched once from the agent's catalog.
    async fn window(&mut self, model: &str) -> u32 {
        if let Some(w) = self.windows.get(model) {
            return *w;
        }
        if let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            && let Ok(models) = agents.ask(agent::ListModels).await
        {
            for m in models {
                self.windows.insert(m.id, m.context);
            }
        }
        *self.windows.entry(model.to_owned()).or_insert(0)
    }

    fn is_closing(&self, agent: &str) -> bool {
        self.closing.values().any(|c| c.agent == agent)
    }

    fn desk_name(&self, session: runtime::SessionId) -> Option<String> {
        self.desks
            .iter()
            .find(|(_, d)| d.session == session)
            .map(|(n, _)| n.clone())
    }

    /// 238: agent name whose live desk owns parallel stream `session`.
    fn stream_owner(&self, session: runtime::SessionId) -> Option<String> {
        self.desks
            .iter()
            .find(|(_, d)| d.streams.contains_key(&session))
            .map(|(n, _)| n.clone())
    }

    /// 238: agent name if `session` is either stream 0 or a live parallel stream.
    fn desk_for_live_stream(&self, session: runtime::SessionId) -> Option<String> {
        self.desks
            .iter()
            .find(|(_, d)| d.session == session || d.streams.contains_key(&session))
            .map(|(n, _)| n.clone())
    }

    /// 238 D11: direct session USD spend for computing stream-end cost deltas.
    async fn session_cost_usd(
        agents: &ActorRef<agent::Agents>,
        session: runtime::SessionId,
    ) -> f64 {
        let Ok(Some(cost)) = agents.ask(agent::SessionCostQuery(session)).await else {
            return 0.0;
        };
        let usd = |v: &[agent::cost::Money]| -> u64 {
            v.iter()
                .filter(|m| m.currency.eq_ignore_ascii_case("USD"))
                .map(|m| m.nanos)
                .sum()
        };
        (usd(&cost.direct.returned) + usd(&cost.direct.estimated_for_unavailable)) as f64
            / agent::cost::NANOS_PER_UNIT as f64
    }

    /// A turn started (`model` from `TurnStarted`) or resumed on a session.
    fn desk_turn_began(&mut self, session: runtime::SessionId, model: Option<String>) {
        // A journal refresh turn is not desk activity: the desk is already marked working.
        if self.refreshing.contains_key(&session) {
            return;
        }
        if let Some(name) = self.desk_name(session)
            && let Some(d) = self.desks.get_mut(&name)
        {
            d.working = true;
            d.last_active_ms = now_ms();
            if model.is_some() {
                d.model = model;
            }
            if let Some(s) = d.serving.as_mut() {
                s.turn_seen = true;
            }
        } else if let Some(name) = self.stream_owner(session)
            && let Some(d) = self.desks.get_mut(&name)
            && let Some(st) = d.streams.get_mut(&session)
        {
            st.working = true;
            st.serving.turn_seen = true;
            st.waiting_next_ms = None;
            d.last_active_ms = now_ms();
        }
    }

    /// 178 F4: a turn event of `session`; when it is a child spawned for a
    /// desk's current wake, that desk's `waiting_on` is refreshed.
    async fn child_turn_event(&mut self, session: runtime::SessionId) {
        let name = self
            .desks
            .iter()
            .find(|(_, d)| {
                d.serving
                    .as_ref()
                    .is_some_and(|s| s.children.contains(&session))
            })
            .map(|(n, _)| n.clone());
        if let Some(name) = name {
            self.refresh_waiting(&name).await;
        }
    }

    /// 178 F4: the cached `AgentSummary::waiting_on` of a desk that serves a
    /// wake with no turn running — refreshed on Tick, at the desk's turn end
    /// and on its children's turn events, never per `ListAgents` (each
    /// refresh is one `ListAgents` ask to the agent actor).
    async fn refresh_waiting(&mut self, name: &str) {
        let target = self.desks.get(name).and_then(|d| {
            d.serving
                .clone()
                .filter(|_| !d.working)
                .map(|s| (d.session, s))
        });
        match target {
            Some((session, s)) => {
                let kids = Self::children_of(session).await;
                self.waiting
                    .insert(name.to_owned(), desk::nudges::waiting_on(&s, &kids));
            }
            None => {
                self.waiting.remove(name);
            }
        }
    }

    /// The wake the desk served is handled (or the task was blocked): the
    /// row is deleted durably (STALE-WAKE-DESKS), so it can neither hold the
    /// agent busy nor be re-armed by a later restart.
    async fn clear_serving(&mut self, name: &str) {
        let Some(s) = self.desks.get_mut(name).and_then(|d| d.serving.take()) else {
            return;
        };
        if !s.wake.id.is_empty()
            && let Some(t) = tasks::actor()
        {
            let _ = t.tell(tasks::FinishWake(s.wake)).await;
        }
    }

    /// A system line in the task's thread that wakes nobody (a progress note).
    async fn thread_note(&self, t: &tasks::Task, text: &str) {
        if let Some(tasks) = tasks::actor() {
            let _ = tasks
                .ask(tasks::CommentTask {
                    id: t.id.clone(),
                    text: text.to_owned(),
                    progress: true,
                    actor: "system".into(),
                    session: None,
                })
                .await;
        }
    }

    /// The desk session's descendants as the agent actor sees them; empty
    /// without the actor.
    async fn children_of(session: runtime::SessionId) -> Vec<agent::AgentInfo> {
        match ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            .ok()
            .flatten()
        {
            Some(a) => a
                .ask(agent::ListAgents { session })
                .await
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }

    /// 70 DESK-PROTOCOL 3: a desk turn ended. If it was woken for a task and
    /// the row in [`desk::nudges::TABLE`] for its wake reason says the task is
    /// still unhandled: the first time, log `nudged: …` in the thread and re-run
    /// the turn with the nudge as input; the second time, apply the 67 §7.3
    /// rule (`blocked: no continuation`, manager woken). A handled wake clears
    /// `serving`; a turn that leaves a live child keeps it for the child's
    /// return, which lands in this same session (70 DESK-PROTOCOL 4). A live
    /// child is one running now or spawned for this wake and not finished
    /// ([`desk::nudges::live_child`], WAKE-LIVE-CHILD D1) — a cold descendant
    /// of an earlier turn or process is not one.
    ///
    /// Only a turn the model ended on its own is judged ([`desk::nudges::yielded`]):
    /// a user cancel, the engine shutting down, a provider error or a timeout
    /// leaves the task as it is and hands the wake back to the ledger
    /// ([`tasks::ReleaseWake`], WAKE-LIVE-CHILD D2) — 5 min after a cancel,
    /// the delivery back-off otherwise — so it is delivered again instead of
    /// holding the agent busy for ever.
    async fn judge_turn(&mut self, name: &str, stop_reason: &str) {
        use desk::nudges::Verdict;
        let Some(d) = self.desks.get(name) else {
            return;
        };
        let Some(s) = d.serving.clone() else { return };
        let session = d.session;
        // What a yield on a task wake is judged against; a release needs nothing.
        let mut judged = None;
        let mut kids = Vec::new();
        let mut continuing_child = None;
        if desk::nudges::yielded(stop_reason)
            && let Some(id) = s.wake.task.clone()
            && desk::nudges::for_reason(s.wake.reason).is_some()
        {
            let Some(tasks) = tasks::actor() else { return };
            let (Ok(task), Ok(events)) = (
                tasks.ask(tasks::GetTask(id.clone())).await,
                tasks.ask(tasks::TaskEvents(id)).await,
            ) else {
                return;
            };
            continuing_child = desk::nudges::continuing_session_since_checkout(
                &s,
                &task,
                &session.to_string(),
                &events,
            );
            let me = format!("agent:{name}");
            let mine: Vec<tasks::TaskEvent> = events
                .into_iter()
                .skip(s.events)
                .filter(|e| e.actor == me)
                .collect();
            kids = Self::children_of(session).await;
            judged = Some((task, mine));
        }
        // 182 S5: the task moved to another engine meanwhile — its work and its
        // nudges are that engine's; this desk is done with the wake.
        if let Some((task, _)) = &judged
            && !self.works_here(task)
        {
            tracing::info!(agent = %name, task = %task.id, "182: turn not judged: the task moved to another engine");
            self.clear_serving(name).await;
            return;
        }
        let (live_continuing, cached_live) = match continuing_child.as_deref() {
            Some(child) => self.is_continuing_session_alive(child, &s.children).await,
            None => (false, None),
        };
        let live_child = desk::nudges::live_child(&s, &kids);
        let verdict = desk::nudges::verdict_with_continuing(
            stop_reason,
            &s,
            judged.as_ref().map(|(t, m)| (t, m.as_slice())),
            live_child,
            live_continuing,
        );
        match verdict {
            Verdict::Release { min_backoff_ms } => {
                if let Some(d) = self.desks.get_mut(name) {
                    d.serving = None;
                }
                tracing::info!(
                    agent = %name,
                    task = ?s.wake.task,
                    wake = %s.wake.id,
                    stop_reason,
                    "wake released: turn did not yield"
                );
                if let Some(t) = tasks::actor() {
                    let _ = t
                        .tell(tasks::ReleaseWake {
                            wake: s.wake,
                            min_backoff_ms,
                            reason: Some(format!("turn {stop_reason}")),
                        })
                        .await;
                }
            }
            Verdict::Handled => self.clear_serving(name).await,
            // The child's result continues this episode; judged again then.
            Verdict::Defer => {
                if !s.logged_live_child {
                    tracing::info!(
                        agent = %name,
                        task = ?s.wake.task,
                        wake = s.wake.reason.as_str(),
                        children = kids.len(),
                        "turn not judged: a child of the desk is still running"
                    );
                    if let Some(s) = self.desks.get_mut(name).and_then(|d| d.serving.as_mut()) {
                        s.logged_live_child = true;
                    }
                }
            }
            Verdict::Nudge => {
                let (
                    Some((task, _)),
                    Some(desk::nudges::Nudge::TurnEnd {
                        name: rule, text, ..
                    }),
                ) = (&judged, desk::nudges::for_reason(s.wake.reason))
                else {
                    return;
                };
                let mut nudge = text(task);
                if s.rounds >= self.cfg.max_rounds {
                    nudge.push_str(&format!(
                        " You have used {} of {} follow-up rounds on this task this episode: no more children — write the deliverable and dispose.",
                        s.rounds, self.cfg.max_rounds
                    ));
                }
                self.thread_note(
                    task,
                    &format!(
                        "nudged: {rule} — task {} still {} after the turn woken `{}`",
                        task.id,
                        task.state.as_str(),
                        s.wake.reason.as_str()
                    ),
                )
                .await;
                if let Some(a) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
                    .ok()
                    .flatten()
                    && a.ask(agent::SendInput {
                        session: Some(session),
                        text: desk::notice("nudge", &nudge),
                        files: vec![],
                        delivery: agent::Delivery::default(),
                        id: None,
                        channel: None,
                        origin: Some(agent::InputOrigin::Harness),
                    })
                    .await
                    .is_ok()
                    && let Some(d) = self.desks.get_mut(name)
                    && let Some(s) = d.serving.as_mut()
                {
                    s.nudged = true;
                }
            }
            Verdict::Block => {
                let (Some((task, _)), Some(tasks)) = (&judged, tasks::actor()) else {
                    return;
                };
                let why = format!(
                    "nudged once and still {} after the turn woken `{}`: blocked, manager woken",
                    task.state.as_str(),
                    s.wake.reason.as_str()
                );
                if let Err(e) = self
                    .apply_no_continuation(
                        &tasks,
                        task.id.clone(),
                        name.to_owned(),
                        why,
                        cached_live,
                        &s.children,
                    )
                    .await
                {
                    tracing::warn!(agent = %name, task = %task.id, "no-continuation not applied: {e}");
                }
                self.clear_serving(name).await;
            }
        }
    }

    /// 238 D5: flush buffered sibling-note clauses from `src` (either `s0` or a
    /// live `sN`) to every other live stream of `name`, emitting at most one
    /// passive `<sibling …>` note per target stream.
    async fn flush_sibling_notes(&mut self, name: &str, src: runtime::SessionId) {
        let (src_label, notes_to_send) = {
            let Some(d) = self.desks.get_mut(name) else {
                return;
            };
            d.active_calls.retain(|_, (s, _, _)| *s != src);
            let clauses = if d.session == src {
                std::mem::take(&mut d.pending_notes)
            } else if let Some(st) = d.streams.get_mut(&src) {
                std::mem::take(&mut st.pending_notes)
            } else {
                return;
            };
            if clauses.is_empty() || d.streams.is_empty() {
                return;
            }
            let src_label = if d.session == src {
                "s0".to_owned()
            } else {
                d.streams
                    .get(&src)
                    .map(|st| st.label.clone())
                    .unwrap_or_else(|| "s?".to_owned())
            };
            let mut targets: Vec<runtime::SessionId> = Vec::with_capacity(d.streams.len());
            if d.session != src {
                targets.push(d.session);
            }
            for &sid in d.streams.keys() {
                if sid != src {
                    targets.push(sid);
                }
            }
            let out = agent::streams::build_sibling_notes(
                &src_label,
                &clauses,
                &targets,
                &d.file_touches,
            );
            (src_label, out)
        };
        if notes_to_send.is_empty() {
            return;
        }
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            #[cfg(test)]
            self.test_notes.extend(notes_to_send);
            return;
        };
        for (target, text) in notes_to_send {
            #[cfg(test)]
            self.test_notes.push((target, text.clone()));
            if let Err(e) = agents
                .tell(agent::DeliverNote {
                    session: target,
                    text,
                })
                .await
            {
                tracing::debug!(agent = %name, from = %src_label, %target, "238: sibling note dropped: {e}");
            }
        }
    }

    /// 238 D11: judge a completed turn of parallel stream `session`, reusing
    /// [`desk::nudges::verdict`]. Streams never trigger `close_desk` or
    /// `write_journal` (D10).
    async fn judge_stream_turn(
        &mut self,
        name: &str,
        session: runtime::SessionId,
        stop_reason: &str,
    ) {
        use desk::nudges::Verdict;
        let Some(s) = self
            .desks
            .get(name)
            .and_then(|d| d.streams.get(&session))
            .map(|st| st.serving.clone())
        else {
            return;
        };
        let mut judged = None;
        let mut kids = Vec::new();
        let mut continuing_child = None;
        if desk::nudges::yielded(stop_reason)
            && let Some(id) = s.wake.task.clone()
            && desk::nudges::for_reason(s.wake.reason).is_some()
        {
            if let Some(tasks) = tasks::actor() {
                if let (Ok(task), Ok(events)) = (
                    tasks.ask(tasks::GetTask(id.clone())).await,
                    tasks.ask(tasks::TaskEvents(id)).await,
                ) {
                    continuing_child = desk::nudges::continuing_session_since_checkout(
                        &s,
                        &task,
                        &session.to_string(),
                        &events,
                    );
                    let me = format!("agent:{name}");
                    let mine: Vec<tasks::TaskEvent> = events
                        .into_iter()
                        .skip(s.events)
                        .filter(|e| e.actor == me)
                        .collect();
                    kids = Self::children_of(session).await;
                    judged = Some((task, mine));
                } else {
                    return;
                }
            }
        } else if desk::nudges::yielded(stop_reason) {
            kids = Self::children_of(session).await;
        }
        if let Some((task, _)) = &judged
            && !self.works_here(task)
        {
            tracing::info!(agent = %name, %session, task = %task.id, "238: stream turn not judged: task moved");
            if let Some(t) = tasks::actor() {
                let _ = t.tell(tasks::FinishWake(s.wake)).await;
            }
            let summary = self
                .stream_close_summary(name, session, Some(task), None, None, Some("moved"))
                .await;
            self.close_stream(name, session, &summary).await;
            return;
        }
        let (live_continuing, cached_live) = match continuing_child.as_deref() {
            Some(child) => self.is_continuing_session_alive(child, &s.children).await,
            None => (false, None),
        };
        let live_child = desk::nudges::live_child(&s, &kids);
        let verdict = desk::nudges::verdict_with_continuing(
            stop_reason,
            &s,
            judged.as_ref().map(|(t, m)| (t, m.as_slice())),
            live_child,
            live_continuing,
        );
        match verdict {
            Verdict::Defer => {
                if !s.logged_live_child {
                    tracing::info!(
                        agent = %name,
                        %session,
                        task = ?s.wake.task,
                        children = kids.len(),
                        "238: stream turn deferred: a child of the stream is still running"
                    );
                    if let Some(st) = self
                        .desks
                        .get_mut(name)
                        .and_then(|d| d.streams.get_mut(&session))
                    {
                        st.serving.logged_live_child = true;
                    }
                }
            }
            Verdict::Nudge => {
                let (
                    Some((task, _)),
                    Some(desk::nudges::Nudge::TurnEnd {
                        name: rule, text, ..
                    }),
                ) = (&judged, desk::nudges::for_reason(s.wake.reason))
                else {
                    return;
                };
                let mut nudge = text(task);
                if s.rounds >= self.cfg.max_rounds {
                    nudge.push_str(&format!(
                        " You have used {} of {} follow-up rounds on this task this episode: no more children — write the deliverable and dispose.",
                        s.rounds, self.cfg.max_rounds
                    ));
                }
                self.thread_note(
                    task,
                    &format!(
                        "nudged: {rule} — task {} still {} after the stream turn woken `{}`",
                        task.id,
                        task.state.as_str(),
                        s.wake.reason.as_str()
                    ),
                )
                .await;
                if let Some(a) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
                    .ok()
                    .flatten()
                    && a.ask(agent::SendInput {
                        session: Some(session),
                        text: desk::notice("nudge", &nudge),
                        files: vec![],
                        delivery: agent::Delivery::default(),
                        id: None,
                        channel: None,
                        origin: Some(agent::InputOrigin::Harness),
                    })
                    .await
                    .is_ok()
                    && let Some(st) = self
                        .desks
                        .get_mut(name)
                        .and_then(|d| d.streams.get_mut(&session))
                {
                    st.serving.nudged = true;
                    st.working = true;
                }
            }
            Verdict::Release { min_backoff_ms } => {
                let wake_task = s.wake.task.clone();
                if !s.wake.id.is_empty()
                    && let Some(t) = tasks::actor()
                {
                    let _ = t
                        .tell(tasks::ReleaseWake {
                            wake: s.wake,
                            min_backoff_ms,
                            reason: Some(format!("turn {stop_reason}")),
                        })
                        .await;
                }
                let state = format!("released ({stop_reason})");
                let summary = self
                    .stream_close_summary(
                        name,
                        session,
                        judged.as_ref().map(|(t, _)| t),
                        judged.as_ref().map(|(_, m)| m.as_slice()),
                        wake_task.as_ref(),
                        Some(&state),
                    )
                    .await;
                self.close_stream(name, session, &summary).await;
            }
            Verdict::Block => {
                let wake_task = s.wake.task.clone();
                let summary = if let Some((task, mine)) = &judged {
                    if let Some(tasks) = tasks::actor() {
                        let why = format!(
                            "nudged once and still {} after the stream turn woken `{}`: blocked, manager woken",
                            task.state.as_str(),
                            s.wake.reason.as_str()
                        );
                        if let Err(e) = self
                            .apply_no_continuation(
                                &tasks,
                                task.id.clone(),
                                name.to_owned(),
                                why,
                                cached_live,
                                &s.children,
                            )
                            .await
                        {
                            tracing::warn!(agent = %name, task = %task.id, "238: no-continuation not applied: {e}");
                        }
                        if !s.wake.id.is_empty() {
                            let _ = tasks.tell(tasks::FinishWake(s.wake)).await;
                        }
                    }
                    self.stream_close_summary(
                        name,
                        session,
                        Some(task),
                        Some(mine.as_slice()),
                        wake_task.as_ref(),
                        Some("blocked"),
                    )
                    .await
                } else {
                    if !s.wake.id.is_empty()
                        && let Some(t) = tasks::actor()
                    {
                        let _ = t.tell(tasks::FinishWake(s.wake)).await;
                    }
                    self.stream_close_summary(
                        name,
                        session,
                        None,
                        None,
                        wake_task.as_ref(),
                        Some("blocked"),
                    )
                    .await
                };
                self.close_stream(name, session, &summary).await;
            }
            Verdict::Handled => {
                // 238 §3.5: a stream only ends when `Handled` with NO live children
                // and no held wakes. For `Doing`, `nudges::verdict` treats a live
                // child as a continuation (`Handled`), so defer closing here until
                // the child finishes and reports back to the stream.
                if live_child {
                    if !s.logged_live_child {
                        tracing::info!(
                            agent = %name,
                            %session,
                            task = ?s.wake.task,
                            children = kids.len(),
                            "238: stream stays open: a child of the stream is still running"
                        );
                        if let Some(st) = self
                            .desks
                            .get_mut(name)
                            .and_then(|d| d.streams.get_mut(&session))
                        {
                            st.serving.logged_live_child = true;
                        }
                    }
                    return;
                }
                let held = if let Some(t) = tasks::actor() {
                    if !s.wake.id.is_empty() {
                        let _ = t.tell(tasks::FinishWake(s.wake.clone())).await;
                    }
                    t.ask(tasks::HasHeldWakes {
                        agent: name.to_owned(),
                        session: session.to_string(),
                    })
                    .await
                    .unwrap_or(false)
                } else {
                    false
                };
                if held {
                    if let Some(st) = self
                        .desks
                        .get_mut(name)
                        .and_then(|d| d.streams.get_mut(&session))
                    {
                        st.waiting_next_ms = Some(now_ms());
                    }
                    return;
                }
                let summary = self
                    .stream_close_summary(
                        name,
                        session,
                        judged.as_ref().map(|(t, _)| t),
                        judged.as_ref().map(|(_, m)| m.as_slice()),
                        s.wake.task.as_ref(),
                        None,
                    )
                    .await;
                self.close_stream(name, session, &summary).await;
            }
        }
    }

    /// 238 Round-3 fix B: build `<task title> → <final state>` with an optional
    /// one-line outcome (from `task_move` `summary`/`note`, the task's review
    /// packet summary, or the latest comment event written during this stream).
    async fn stream_close_summary(
        &self,
        name: &str,
        session: runtime::SessionId,
        task: Option<&tasks::Task>,
        mine: Option<&[tasks::TaskEvent]>,
        wake_task: Option<&tasks::TaskId>,
        override_state: Option<&str>,
    ) -> String {
        let fetched = match (task, wake_task, tasks::actor()) {
            (None, Some(tid), Some(t)) => t.ask(tasks::GetTask(tid.clone())).await.ok(),
            _ => None,
        };
        let resolved_task = task.or(fetched.as_ref());
        let Some(task) = resolved_task else {
            return match wake_task {
                Some(tid) => format_stream_close_summary(
                    tid.0.as_str(),
                    override_state.unwrap_or("done"),
                    None,
                ),
                None => override_state.unwrap_or("done").to_owned(),
            };
        };

        let mut outcome = self
            .desks
            .get(name)
            .and_then(|d| d.streams.get(&session))
            .and_then(|st| st.last_outcome.clone());

        if outcome.is_none()
            && let Some(t) = tasks::actor()
            && let Ok(Some(pkt)) = t.ask(tasks::GetPacket(format!("review:{}", task.id))).await
        {
            let trimmed = pkt.summary.trim();
            if !trimmed.is_empty() {
                outcome = Some(trimmed.to_owned());
            }
        }

        if outcome.is_none() {
            let sid_str = session.to_string();
            let actor = format!("agent:{name}");
            let pick_comment = |evts: &[tasks::TaskEvent]| -> Option<String> {
                evts.iter()
                    .rev()
                    .find(|e| {
                        e.field == "comment"
                            && (e.session.as_deref() == Some(sid_str.as_str()) || e.actor == actor)
                            && e.after.as_deref().is_some_and(|a| !a.trim().is_empty())
                    })
                    .and_then(|e| e.after.clone())
            };
            if let Some(evts) = mine {
                outcome = pick_comment(evts);
            } else if let Some(t) = tasks::actor()
                && let Ok(evts) = t.ask(tasks::TaskEvents(task.id.clone())).await
            {
                outcome = pick_comment(&evts);
            }
        }

        let label = if task.title.trim().is_empty() {
            task.id.0.as_str()
        } else {
            task.title.trim()
        };
        let state = override_state.unwrap_or_else(|| task.state.as_str());
        format_stream_close_summary(label, state, outcome.as_deref())
    }

    /// 238 D10 / D11: end a parallel stream — remove it from `Desk.streams`,
    /// unregister it from live stream metadata (keeping agent attribution),
    /// archive its session, append one closed summary to the desk-level ledger
    /// (never writing `journal/<name>.md`), and deliver `<stream sN done>` to `s0`.
    async fn close_stream(&mut self, name: &str, session: runtime::SessionId, summary: &str) {
        let (desk_session, stream) = {
            let Some(d) = self.desks.get_mut(name) else {
                return;
            };
            if d.session == session {
                // Stream 0 never closes through `close_stream`.
                return;
            }
            let Some(stream) = d.streams.remove(&session) else {
                return;
            };
            d.file_touches.retain(|_, set| {
                set.remove(&session);
                !set.is_empty()
            });
            d.active_calls.retain(|_, (s, _, _)| *s != session);
            if d.streams.is_empty() {
                d.pending_notes.clear();
                d.file_touches.clear();
                d.active_calls.clear();
            }
            (d.session, stream)
        };
        // Keep `self.shared.associate(session, name)` so cost and reads remain attributed.
        self.shared.unregister_stream(session);
        // 238: ensure no closed/archived stream ever leaves a wake claimed or a
        // `Doing` task stuck holding its checkout (unless a `continuing:session:<X>`
        // child is still alive).
        self.release_stream_in_tasks(session, &stream.serving.children)
            .await;
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        match agents
            .ask(agent::EndStream {
                stream: session,
                root: desk_session,
                label: stream.label.clone(),
                summary: summary.to_owned(),
                turns: stream.turns,
                start_cost_usd: stream.start_cost_usd,
            })
            .await
        {
            Ok(report) => {
                #[cfg(test)]
                {
                    self.test_ledger_appends.push(report.ledger_entry);
                    self.test_notes.push((desk_session, report.done_note));
                }
                #[cfg(not(test))]
                let _ = report;
            }
            Err(e) => {
                tracing::debug!(agent = %name, stream = %stream.label, "238: end_stream failed: {e}");
            }
        }
    }

    /// A memory-mode transition cannot keep a model frame or journal from the other partition.
    async fn retire_memory_context(&mut self, name: &str) -> Result<(), String> {
        let agents = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            .ok()
            .flatten();
        if let Some(agents) = agents
            && let Some(session) = agents
                .ask(agent::DeskSession(name.to_owned()))
                .await
                .map_err(|e| e.to_string())?
        {
            agents
                .ask(agent::supervisor::PauseTree { desk: session })
                .await
                .map_err(|e| e.to_string())?;
            agents
                .ask(agent::supervisor::ReleaseTree { desk: session })
                .await
                .map_err(|e| e.to_string())?;
            agents
                .ask(agent::MarkDesk {
                    session,
                    agent: None,
                })
                .await
                .map_err(|e| e.to_string())?;
            agents
                .ask(agent::ArchiveSession {
                    session,
                    archived: true,
                })
                .await
                .map_err(|e| e.to_string())?;
            self.closing.remove(&session);
        }
        document::memory::remove(&self.rt.data_dir.join("agent-memory").join(name)).await;
        self.desks.remove(name);
        self.held.remove(name);
        self.shared.clear_desk(name);
        self.shared.set_resuming(name, false);
        let journal = self
            .rt
            .data_dir
            .join(desk::JOURNAL_DIR)
            .join(format!("{name}.md"));
        if journal.exists() {
            let parked = journal.parent().unwrap().join(".parked");
            std::fs::create_dir_all(&parked).map_err(|e| e.to_string())?;
            std::fs::rename(&journal, parked.join(format!("{name}-{}.md", now_ms())))
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Write the file, update the read model in place (so a `GetAgent` right
    /// after sees it) and mirror the row; the watcher's reconcile then finds
    /// it unchanged and does nothing. A changed body follows into the charter
    /// document; the document's own export lands through `write_text`.
    async fn write_file(&self, f: &AgentFile) -> Result<(), String> {
        let old = self.shared.file(f.name.as_str());
        self.write_text(f.name.as_str(), &file::render(f)).await?;
        push_charter(old.as_ref().map(|o| o.body.as_str()), f);
        Ok(())
    }

    async fn write_text(&self, name: &str, text: &str) -> Result<(), String> {
        file::write_atomic(&self.dir, name, text).map_err(|e| e.to_string())?;
        let parsed = file::parse(name, text);
        if let Ok(f) = &parsed
            && let Err(e) = self.store.upsert_agent(f, now_ms()).await
        {
            tracing::warn!(agent = %name, "agents row not written: {e:#}");
        }
        self.shared.set_file(name, parsed);
        Ok(())
    }

    fn read_text(&self, name: &str) -> Result<String, String> {
        std::fs::read_to_string(self.dir.join(format!("{name}.md")))
            .map_err(|_| "no such agent".to_owned())
    }

    /// Tasks the agent owns in `todo | doing | blocked | review`, and whether
    /// every one of them is blocked. `(0, false)` while the tasks plugin is not up.
    #[cfg(test)]
    async fn open_tasks(&self, name: &str) -> (u32, bool) {
        let Some(t) = tasks::actor() else {
            return (0, false);
        };
        let filter = tasks::TaskFilter {
            owner: Some(format!("agent:{name}")),
            state: Some(vec![
                tasks::TaskState::Todo,
                tasks::TaskState::Doing,
                tasks::TaskState::Blocked,
                tasks::TaskState::Review,
            ]),
            ..Default::default()
        };
        match t.ask(tasks::ListTasks(filter)).await {
            Ok(list) => (
                list.len() as u32,
                !list.is_empty() && list.iter().all(|t| t.state == tasks::TaskState::Blocked),
            ),
            Err(_) => (0, false),
        }
    }

    #[cfg(test)]
    async fn summary(&self, f: AgentFile) -> AgentSummary {
        let name = f.name.as_str().to_owned();
        let desk = self.shared.desk(&name);
        let (open_tasks, all_blocked) = self.open_tasks(&name).await;
        let status = if f.proposed_by.is_some() {
            AgentStatus::Proposed
        } else if f.paused {
            AgentStatus::Paused
        } else if desk.is_some_and(|d| self.working(d)) {
            AgentStatus::Working
        } else if all_blocked {
            AgentStatus::Blocked
        } else {
            AgentStatus::Idle
        };
        // 178 W4/F4: what the desk's current wake waits on — the cache, and
        // only while no turn of the desk runs.
        let waiting_on = self
            .desks
            .get(&name)
            .filter(|d| d.serving.is_some() && !d.working)
            .and_then(|_| self.waiting.get(&name).cloned())
            .unwrap_or_default();
        // 179 D9: what a paused agent holds.
        let (held_wakes, suspended) = if status == AgentStatus::Paused {
            self.paused_state(&name, desk).await
        } else {
            (0, false)
        };
        let effective_limits = Some(f.effective_limits());
        AgentSummary {
            isolated_memory: f.isolated_memory,
            file: f,
            status,
            desk: desk.map(|d| d.to_string()),
            effective_limits,
            open_tasks,
            spent_month: self
                .store
                .spent_month(&name, &budget::month(now_ms()))
                .await
                .unwrap_or(0.0),
            error: None,
            waiting_on,
            held_wakes,
            suspended,
        }
    }

    /// 179 D9: a paused agent's unclaimed wakes, and whether a turn of its
    /// desk tree is suspended; `(0, false)` without the actors.
    #[cfg(test)]
    async fn paused_state(&self, name: &str, desk: Option<runtime::SessionId>) -> (u32, bool) {
        let held = match tasks::actor() {
            Some(t) => t.ask(tasks::HeldWakes(name.to_owned())).await.unwrap_or(0),
            None => 0,
        };
        let suspended = match (
            desk,
            ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
                .ok()
                .flatten(),
        ) {
            (Some(d), Some(a)) => a
                .ask(agent::supervisor::TreeSuspended(d))
                .await
                .unwrap_or(false),
            _ => false,
        };
        (held, suspended)
    }

    /// A wake is being handled on the desk (178 W4: a turn runs on it, or it
    /// still serves a wake — e.g. one waiting on a child's result — or 238: a
    /// parallel stream is active).
    fn working(&self, desk: runtime::SessionId) -> bool {
        self.desks.values().any(|d| {
            d.session == desk && (d.working || d.serving.is_some() || !d.streams.is_empty())
        })
    }

    /// 182 D4: the lease no longer moves desks — every engine keeps its own
    /// open for the tasks homed on it. Only legacy (NULL-home) rows follow
    /// the lease, and that gate is the ledger's (`Ledger::works`); a legacy
    /// task this engine checked out is homed here by that checkout, so a
    /// loss leaves nothing of ours to block.
    fn lease_changed(&self, change: Option<bool>) {
        match change {
            Some(true) => tracing::info!("hub lease held: legacy (unhomed) tasks dispatch here"),
            Some(false) => {
                tracing::info!("hub lease elsewhere: desks stay open for the tasks homed here")
            }
            None => {}
        }
    }

    /// `agent`'s `reports_to` as a task owner; `user` is the user.
    fn manager_owner(&self, agent: &str) -> tasks::Owner {
        match self.shared.file(agent).map(|f| f.reports_to) {
            Some(m) if m != "user" => tasks::Owner::Agent(m),
            _ => tasks::Owner::User,
        }
    }

    /// Rewrite the file's `paused:` line (`PauseAgent`, the budget cap).
    async fn set_paused(&self, name: &str, paused: bool) -> Result<(), String> {
        let text = self.read_text(name)?;
        self.write_text(
            name,
            &file::set_key(&text, "paused", paused.then_some("true")),
        )
        .await
    }

    /// 67 §6.4 at 100 %: the file says `paused`, and — 179 D1 — the pause is
    /// applied at once, as the switch's is: the desk closes, its tree suspends.
    async fn budget_pause(&mut self, name: &str) {
        if let Err(e) = self.set_paused(name, true).await {
            tracing::warn!(agent = %name, "not paused at the budget cap: {e}");
        }
        self.sync_desks().await;
    }

    /// File a task; `None` (logged) when the tasks plugin is down or refuses.
    async fn file_task(&self, input: tasks::TaskCreate, created_by: &str) -> Option<tasks::TaskId> {
        let title = input.title.clone();
        let Some(t) = tasks::actor() else {
            tracing::warn!(%title, "task not filed: tasks plugin is not running");
            return None;
        };
        match t
            .ask(tasks::CreateTask {
                input,
                created_by: created_by.to_owned(),
                session: None,
            })
            .await
        {
            Ok(task) => Some(task.id),
            Err(e) => {
                tracing::warn!(%title, "task not filed: {e}");
                None
            }
        }
    }

    /// 67 §6.4: a session's cost moved. Charge what is new to its agent's
    /// month on this engine; at 80 % the manager gets a task, at 100 % a hired
    /// agent is paused (unless the month is overridden) and the manager gets
    /// the override task; the built-in `theuth` root is never paused — new
    /// wakes to it are held and one attention item / notice is posted.
    async fn charge(&mut self, session: runtime::SessionId) {
        let Some(name) = self.shared.agent_of(session) else {
            return;
        };
        let Some(f) = self.shared.file(&name) else {
            return;
        };
        let Budget::Monthly { amount, currency } = f.budget.clone() else {
            return;
        };
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return;
        };
        let Ok(Some(cost)) = agents.ask(agent::SessionCostQuery(session)).await else {
            return;
        };
        // The session's own rows in the budget's currency; children report
        // their own `ModelUsageChanged` and are charged through `agent_of`.
        let money = |v: &[agent::cost::Money]| -> u64 {
            v.iter()
                .filter(|m| m.currency == currency)
                .map(|m| m.nanos)
                .sum()
        };
        let total = (money(&cost.direct.returned) + money(&cost.direct.estimated_for_unavailable))
            as f64
            / agent::cost::NANOS_PER_UNIT as f64;
        let delta = self.costs.delta(session, total);
        if delta <= 0.0 {
            return;
        }
        self.apply_charge(&name, &f, amount, &currency, delta).await;
    }

    /// Record `delta` spend for `name` and apply 80 % / 100 % budget threshold
    /// actions. Hired agents pause at 100 %; the `theuth` root agent is never
    /// paused — new wakes to it are held ([`Self::root_budget_held`]) and one
    /// budget attention item / notice is posted.
    async fn apply_charge(
        &mut self,
        name: &str,
        f: &AgentFile,
        amount: f64,
        currency: &str,
        delta: f64,
    ) {
        let now = now_ms();
        let month = budget::month(now);
        let engine = self
            .lease
            .self_id
            .clone()
            .unwrap_or_else(|| platform::process::hostname().to_owned());
        if let Err(e) = self
            .store
            .add_spent(name, &month, &engine, delta, currency, now)
            .await
        {
            tracing::warn!(agent = %name, "spend not recorded: {e:#}");
            return;
        }
        let after = match self.store.spent_month(name, &month).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(agent = %name, "spend not read: {e:#}");
                return;
            }
        };
        let before = after - delta;
        let is_root = name == AgentName::DEFAULT;
        let owner = self.manager_owner(name);
        let task = move |title: String, brief: String| tasks::TaskCreate {
            state: tasks::TaskState::Todo,
            title,
            brief,
            owner: owner.clone(),
            reviewer: None,
            parent: None,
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
        };
        let crossed = budget::crossed(&f.budget, before, after);
        if let Some(t) = crossed {
            let pct = match (t, is_root) {
                (budget::Threshold::Warn, _) => "80 %",
                (budget::Threshold::Cap, true) => "100 %, wakes held",
                (budget::Threshold::Cap, false) => "100 %, paused",
            };
            tasks::activity::record(
                &self.rt,
                tasks::activity::ActivityKind::BudgetThreshold,
                "system",
                name,
                format!("{name} at {pct} of budget ({after:.2} of {amount:.2} {currency})"),
            )
            .await;
        }
        match crossed {
            None => {}
            Some(budget::Threshold::Warn) => {
                let brief = if is_root {
                    format!(
                        "{} (`{name}`) has spent {after:.2} of its {amount:.2} {currency} for {month}. \
                         At {amount:.2} new wakes to `{name}` are held (the root agent is never paused) \
                         until its budget is raised or cleared.",
                        f.title
                    )
                } else {
                    format!(
                        "{} (`{name}`) has spent {after:.2} of its {amount:.2} {currency} for {month}. \
                         At {amount:.2} it is paused until you un-pause it (`agent_pause`, Agents view / RPC), \
                         which lifts the cap for the month.",
                        f.title
                    )
                };
                self.file_task(
                    task(
                        format!("Budget: {name} at 80 % ({after:.2} of {amount:.2} {currency})"),
                        brief,
                    ),
                    "system",
                )
                .await;
            }
            Some(budget::Threshold::Cap) => {
                if self.store.has_override(name, &month).await.unwrap_or(false) {
                    return;
                }
                if is_root {
                    // Root hard stop (option a): never pause `theuth`; new wakes
                    // to it are held by `root_budget_held` in `DeliverWake` and
                    // one `budget:theuth` attention item (plus this notice task)
                    // is posted.
                    self.file_task(
                        task(
                            format!(
                                "Budget override: {name} spent {after:.2} of {amount:.2} {currency} in {month}"
                            ),
                            format!(
                                "{} (`{name}`) reached its {amount:.2} {currency} budget for {month}. \
                                 The root agent is never paused, but new wakes to `{name}` are held until \
                                 its budget is raised or cleared.",
                                f.title
                            ),
                        ),
                        "system",
                    )
                    .await;
                } else {
                    self.budget_pause(name).await;
                    self.file_task(
                        task(
                            format!(
                                "Budget override: {name} spent {after:.2} of {amount:.2} {currency} in {month}"
                            ),
                            format!(
                                "{} (`{name}`) reached its {amount:.2} {currency} budget for {month} and is paused. \
                                 Un-pausing it (`agent_pause`, Agents view / RPC) lifts the cap for the rest of the month.",
                                f.title
                            ),
                        ),
                        "system",
                    )
                    .await;
                }
            }
        }
    }

    /// Whether `name` has reached or exceeded its monthly budget cap for `month`.
    /// Single source of truth for over-cap checks (`PauseAgent`, desk un-pause
    /// refusal, and `root_budget_held`).
    async fn over_budget_cap(&self, name: &str, month: &str) -> Option<(f64, f64, String)> {
        let Budget::Monthly { amount, currency } = self.shared.file(name)?.budget else {
            return None;
        };
        let spent = self.store.spent_month(name, month).await.unwrap_or(0.0);
        (spent >= amount).then_some((spent, amount, currency))
    }

    /// Check whether un-pausing `name` hits the monthly budget cap override path.
    /// Returns `Ok(Some(month))` when over cap and allowed (or already overridden),
    /// `Ok(None)` when not over cap, or `Err` when a non-owner caller would need
    /// to write a budget override.
    async fn check_unpause_budget_override(
        &self,
        name: &str,
        allow_budget_override: bool,
    ) -> Result<Option<String>, String> {
        let month = budget::month(now_ms());
        let Some((spent, amount, currency)) = self.over_budget_cap(name, &month).await else {
            return Ok(None);
        };
        if !allow_budget_override && !self.store.has_override(name, &month).await.unwrap_or(false) {
            return Err(format!(
                "cannot un-pause `{name}`: it is over its budget cap ({spent:.2} of {amount:.2} {currency} for {month}); the owner lifts it in the Agents view"
            ));
        }
        Ok(Some(month))
    }

    /// Shared `PauseAgent` implementation with caller-supplied activity actor
    /// and budget-override permission.
    async fn pause_agent(
        &mut self,
        name: &str,
        paused: bool,
        actor: &str,
        allow_budget_override: bool,
    ) -> Result<(), String> {
        if name == AgentName::DEFAULT {
            return Err("theuth cannot be paused: it is the built-in default agent".into());
        }
        // 67 §6.4: un-pausing an agent past its cap is the manager's override
        // for the month; the cap does not pause it again.
        if !paused
            && !allow_budget_override
            && (self.limits.has_active_breach(name) || self.last_pause_was_limit(name).await)
        {
            return Err(format!(
                "cannot un-pause `{name}`: it is paused for a rate limit breach; the owner lifts it in the Agents view"
            ));
        }
        if !paused
            && let Some(month) = self
                .check_unpause_budget_override(name, allow_budget_override)
                .await?
            && allow_budget_override
            && let Err(e) = self.store.set_override(name, &month, now_ms()).await
        {
            tracing::warn!(agent = %name, "budget override not recorded: {e:#}");
        }
        if !paused {
            self.limits.lift_agent(name, None);
        }
        self.limit_paused.remove(name);
        self.set_paused(name, paused).await?;
        tasks::activity::record(
            &self.rt,
            tasks::activity::ActivityKind::AgentPaused,
            actor,
            name,
            format!("{} {}", if paused { "paused" } else { "un-paused" }, name),
        )
        .await;
        // 179: applied before the reply — a queued `Reconcile` left the desk
        // open (judged, nudged, woken) until it ran.
        self.sync_desks().await;
        Ok(())
    }

    /// Un-pause `name` after an owner limit lift: enforces any active monthly budget cap
    /// without writing a budget override, and leaves unrelated non-pausing limit breaches intact.
    async fn resume_after_limit_lift(&mut self, name: &str) -> Result<(), String> {
        let _ = self.check_unpause_budget_override(name, false).await?;
        self.limit_paused.remove(name);
        self.set_paused(name, false).await?;
        tasks::activity::record(
            &self.rt,
            tasks::activity::ActivityKind::AgentPaused,
            "user",
            name,
            format!("un-paused {name}"),
        )
        .await;
        self.sync_desks().await;
        Ok(())
    }

    /// Whether new wakes to the built-in `theuth` root agent are held because
    /// it reached its monthly budget cap without an override.
    async fn root_budget_held(&self) -> bool {
        let month = budget::month(now_ms());
        if self
            .store
            .has_override(AgentName::DEFAULT, &month)
            .await
            .unwrap_or(false)
        {
            return false;
        }
        self.over_budget_cap(AgentName::DEFAULT, &month)
            .await
            .is_some()
    }
}

impl Message<agent::EndlessConfigChanged> for Roster {
    type Reply = ();

    /// 137 §11.3: Settings › Context changed `agent.endless`; keep our copy in
    /// sync (per-kind mode defaults arrive via [`agent::MemoryDefaultsChanged`]).
    async fn handle(&mut self, m: agent::EndlessConfigChanged, _: &mut Context<Self, Self::Reply>) {
        self.endless = m.0;
    }
}

impl Message<agent::DeskSessionRestarted> for Roster {
    type Reply = ();

    /// 245: `RestartWithProfiles` archived the old desk session and started a fresh one;
    /// repoint `self.desks[desk].session` (or `self.held[desk].session`) and `self.shared`.
    async fn handle(
        &mut self,
        ev: agent::DeskSessionRestarted,
        _: &mut Context<Self, Self::Reply>,
    ) {
        self.refreshing.remove(&ev.old_session);
        let mut repointed = false;
        if let Some(d) = self.desks.get_mut(&ev.desk)
            && d.session == ev.old_session
        {
            d.session = ev.new_session;
            d.working = false;
            d.serving = None;
            d.primed = false;
            repointed = true;
        }
        if let Some(h) = self.held.get_mut(&ev.desk)
            && h.session == ev.old_session
        {
            h.session = ev.new_session;
            repointed = true;
        }
        if repointed {
            self.shared.set_desk(&ev.desk, ev.new_session);
            tracing::info!(
                agent = %ev.desk,
                old_session = %ev.old_session,
                new_session = %ev.new_session,
                "desk session repointed after RestartWithProfiles"
            );
        }
    }
}

impl Message<agent::MemoryDefaultsChanged> for Roster {
    type Reply = ();

    /// Settings › Context changed per-kind defaults; desks opened from now on
    /// follow the new `desk` default.
    async fn handle(
        &mut self,
        m: agent::MemoryDefaultsChanged,
        _: &mut Context<Self, Self::Reply>,
    ) {
        self.memory_defaults = m.0;
    }
}

impl Message<agent::LogConfigChanged> for Roster {
    type Reply = ();

    /// Settings › Context changed `agent.log`; track whether the log index is on.
    async fn handle(&mut self, m: agent::LogConfigChanged, _: &mut Context<Self, Self::Reply>) {
        self.log_index = m.0.index;
    }
}

impl Message<Tick> for Roster {
    type Reply = ();

    async fn handle(&mut self, _: Tick, _: &mut Context<Self, Self::Reply>) {
        let now = now_ms();
        // WAKE-LIVE-CHILD D5: a desk the clock alone would close stays open
        // while a child, job or PTY of its session works (same probe as the
        // tasks sweep). Probed only for the clock's candidates.
        let mut idle = Vec::new();
        for (name, d) in &self.desks {
            if !d.idle_due(now, self.cfg.episode_idle_secs, false) {
                continue;
            }
            let live_work = self
                .probe
                .liveness(&d.session.to_string())
                .await
                .is_some_and(|l| l.active_now);
            if d.idle_due(now, self.cfg.episode_idle_secs, live_work) {
                idle.push(name.clone());
            }
        }
        for name in idle {
            self.close_desk(&name, "idle").await;
        }
        // The daily journal for the desks the idle close never reaches (`log`/`endless`).
        self.refresh_journals().await;
        // 178 W5: the backstop for a served wake no turn end will judge (a
        // lost `TurnFinished`, a refused or lost child result): a desk that
        // serves one while nothing of its session tree has been alive for
        // `SERVING_GRACE_MS` is judged as for a yielded turn end. Liveness,
        // never age: a running child keeps it deferring; unknown → skipped.
        let mut stale = Vec::new();
        let mut stale_streams = Vec::new();
        let mut expired_waiting_streams = Vec::new();
        for (name, d) in &self.desks {
            // 178 F3: only once the desk was seen to run a turn for the wake —
            // a resumed turn waiting for its resume slot publishes nothing yet.
            if d.serving.as_ref().is_some_and(|s| s.turn_seen)
                && let Some(l) = self.probe.liveness(&d.session.to_string()).await
            {
                let last = l.last_active_ms.unwrap_or(0).max(d.last_active_ms);
                if !l.active_now && now.saturating_sub(last) > SERVING_GRACE_MS {
                    stale.push(name.clone());
                }
            }
            // 238 D11: same stale-serving backstop + waiting-next timeout for each live stream.
            for (&sid, st) in &d.streams {
                if let Some(since) = st.waiting_next_ms {
                    if now.saturating_sub(since) > SERVING_GRACE_MS {
                        expired_waiting_streams.push((name.clone(), sid));
                    }
                    continue;
                }
                if !st.serving.turn_seen {
                    continue;
                }
                let Some(l) = self.probe.liveness(&sid.to_string()).await else {
                    continue;
                };
                let last = l.last_active_ms.unwrap_or(0).max(d.last_active_ms);
                if !l.active_now && now.saturating_sub(last) > SERVING_GRACE_MS {
                    stale_streams.push((name.clone(), sid));
                }
            }
        }
        for name in stale {
            if let Some(d) = self.desks.get_mut(&name) {
                d.working = false;
            }
            tracing::info!(agent = %name, "178: desk serves a wake with nothing alive; judged as a turn end");
            self.judge_turn(&name, "end_turn").await;
        }
        for (name, sid) in expired_waiting_streams {
            tracing::info!(agent = %name, stream = %sid, "238: stream waited for held wake past grace window; closing");
            let wake_task = self
                .desks
                .get(&name)
                .and_then(|d| d.streams.get(&sid))
                .and_then(|st| st.serving.wake.task.clone());
            let summary = self
                .stream_close_summary(&name, sid, None, None, wake_task.as_ref(), None)
                .await;
            self.close_stream(&name, sid, &summary).await;
        }
        for (name, sid) in stale_streams {
            if let Some(st) = self
                .desks
                .get_mut(&name)
                .and_then(|d| d.streams.get_mut(&sid))
            {
                st.working = false;
            }
            tracing::info!(agent = %name, stream = %sid, "238: stream serves a wake with nothing alive; judged as a turn end");
            self.judge_stream_turn(&name, sid, "end_turn").await;
        }
        // 178 F4: the `waiting_on` cache catches children no event names.
        let serving: Vec<String> = self
            .desks
            .iter()
            .filter(|(_, d)| d.serving.is_some())
            .map(|(n, _)| n.clone())
            .collect();
        for name in serving {
            self.refresh_waiting(&name).await;
        }
        let overdue: Vec<runtime::SessionId> = self
            .closing
            .iter()
            .filter(|(_, c)| now > c.deadline_ms)
            .map(|(s, _)| *s)
            .collect();
        for s in overdue {
            tracing::warn!(%s, "closing turn gave no journal in time");
            self.finish_closing(s).await;
        }
        // 179 D2 backstop: a resumed desk turn whose end was never seen (the
        // 178 W5 rule above cleared `working`) no longer holds the wakes.
        let idle: Vec<String> = self
            .desks
            .iter()
            .filter(|(_, d)| !d.working)
            .map(|(n, _)| n.clone())
            .collect();
        for name in idle {
            if self.shared.set_resuming(&name, false)
                && let Some(t) = tasks::actor()
            {
                let _ = t.tell(tasks::Unpaused(name)).await;
            }
        }
        // Desks that could not open earlier (the agent actor was not up).
        self.sync_desks().await;
        // 137 R1-D7: idle desks with a memory switch still pending.
        let pending: Vec<String> = self
            .desks
            .iter()
            .filter(|(_, d)| d.pending_memory.is_some() && !d.working && d.streams.is_empty())
            .map(|(n, _)| n.clone())
            .collect();
        for name in pending {
            self.apply_pending_memory(&name).await;
        }
        // Engine-built team health anomaly check: raises one `anomaly` wake per newly-breached (agent, rule).
        self.check_team_health_at(now).await;
    }
}

impl Message<EpisodeClose> for Roster {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: EpisodeClose, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if self.shared.file(&m.agent).is_none() {
            return Err("no such agent".into());
        }
        if !self.desks.contains_key(&m.agent) {
            return Err("no desk".into());
        }
        self.close_desk(&m.agent, &m.reason).await;
        Ok(())
    }
}

impl Message<DeliverWake> for Roster {
    type Reply = Result<Option<String>, String>;

    async fn handle(&mut self, m: DeliverWake, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        // 182 D3 backstop: a task another engine works is never delivered here.
        if let Some(t) = &m.task {
            let here = match &t.home {
                Some(h) => self.lease.self_id.as_deref() == Some(h.as_str()),
                None => self.lease.holding,
            };
            if !here {
                return Err(format!(
                    "task {} lives on {}, not here",
                    t.id,
                    t.home.as_deref().unwrap_or("the hub lease holder")
                ));
            }
        }
        let root_budget_held = m.agent == AgentName::DEFAULT && self.root_budget_held().await;
        if m.agent == AgentName::DEFAULT
            && !root_budget_held
            && !self.desks.contains_key(&m.agent)
            && !self.is_closing(&m.agent)
            && let Some(t) = self.shared.theuth()
        {
            self.open_desk(&t).await;
        }
        // 70 DESK-PROTOCOL (f): gates re-checked on every wake; a held wake
        // records one diagnostic instead of starting a run.
        let file = self
            .shared
            .file(&m.agent)
            .ok_or_else(|| "no such agent".to_owned())?;
        let gate = if self.rt.is_paused_all() {
            Some(runtime::PAUSED_ERROR.to_owned())
        } else if file.paused {
            Some("agent is paused".to_owned())
        } else if root_budget_held {
            Some("theuth reached its monthly budget cap".to_owned())
        } else if let Some(t) = &m.task
            && t.state == tasks::TaskState::Blocked
            && !t.blockers.is_empty()
            && !matches!(
                m.wake.reason,
                tasks::WakeReason::Comment
                    | tasks::WakeReason::Mention
                    | tasks::WakeReason::Answer
                    | tasks::WakeReason::Manual
            )
            && !(m.wake.reason == tasks::WakeReason::Review
                && t.blockers
                    .iter()
                    .any(|b| b == tasks::ledger::NO_CONTINUATION)
                && !tasks::ledger::Ledger::is_retry_capped(t))
        {
            Some(format!("task is blocked on {}", t.blockers.join(", ")))
        } else {
            None
        };
        if let Some(why) = gate {
            if self.diagnosed.insert(m.wake.key.clone())
                && let Some(t) = &m.task
            {
                let task_id = t.id.clone();
                let text = format!(
                    "wake `{}` for {} held: {why}",
                    m.wake.reason.as_str(),
                    m.agent
                );
                // Off Roster's mailbox so a slow or dead remote thread peer can never stall Roster.
                tokio::spawn(async move {
                    if let Some(tasks) = tasks::actor() {
                        let _ = tasks
                            .ask(tasks::CommentTask {
                                id: task_id,
                                text,
                                progress: true,
                                actor: "system".into(),
                                session: None,
                            })
                            .await;
                    }
                });
            }
            // `Err` leaves the wake unclaimed and retried by the ledger (5 s → 5 min):
            // it is delivered once the gate opens; the diagnostic is written once.
            return Err(format!("held: {why}"));
        }
        self.diagnosed.remove(&m.wake.key);
        let (desk_session, desk_memory, desk_busy, streams_len, next_stream_n, holder_stream) = {
            let Some(d) = self.desks.get(&m.agent) else {
                return Err(format!("no desk for {}", m.agent));
            };
            // 238 S4: check if the task is already checked out by stream 0 or a live stream.
            let checkout_session = m
                .task
                .as_ref()
                .filter(|t| t.state == tasks::TaskState::Doing)
                .and_then(|t| t.checkout.as_ref())
                .filter(|c| !c.orphaned)
                .and_then(|c| c.session.parse::<runtime::SessionId>().ok());
            let holder = checkout_session.and_then(|s| {
                if d.streams.contains_key(&s) {
                    Some((s, true))
                } else if s == d.session {
                    Some((s, false))
                } else {
                    None
                }
            });
            (
                d.session,
                d.memory,
                d.serving.is_some() || d.working,
                d.streams.len(),
                d.next_stream_n,
                holder,
            )
        };
        let agents = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            .ok()
            .flatten()
            .ok_or_else(|| "agent actor is not running".to_owned())?;
        // The charter, journal and manual lead the desk's system prompt
        // (`Identities`, 70 DESK-PROTOCOL); the input is the wake, plus the
        // fit-check roster on an assignment (70 (e)).
        let mut text = desk::wake_text_with_comments(
            &m.wake,
            m.task.as_ref(),
            Some(&self.rt.data_dir),
            &m.comments,
        );
        if matches!(
            m.wake.reason,
            tasks::WakeReason::Assigned | tasks::WakeReason::Reassigned
        ) {
            let files: Vec<AgentFile> = self
                .shared
                .files()
                .into_values()
                .filter_map(Result::ok)
                .collect();
            text.push_str("\n\n");
            text.push_str(&desk::roster_block(
                &m.agent,
                files.iter(),
                &self.shared.desks(),
            ));
        }
        // 68 §4.4: a `Resume` whose checkout session was taken here (the
        // sweep re-pointed its engine at us) continues that session.
        let resumed = m
            .task
            .as_ref()
            .and_then(|t| t.checkout.as_ref())
            .filter(|c| m.wake.reason == tasks::WakeReason::Resume && c.taken)
            .and_then(|c| c.session.parse::<runtime::SessionId>().ok());
        // 70 DESK-PROTOCOL 3: what this turn is for, judged at its end.
        let events = match (&m.task, tasks::actor()) {
            (Some(t), Some(tasks)) => tasks
                .ask(tasks::TaskEvents(t.id.clone()))
                .await
                .map(|e| e.len())
                .unwrap_or(0),
            _ => 0,
        };
        let new_serving = desk::Serving {
            wake: m.wake.clone(),
            state: m.task.as_ref().map(|t| t.state),
            owner: m.task.as_ref().map(|t| t.owner.clone()),
            events,
            nudged: false,
            rounds: 0,
            children: HashSet::new(),
            logged_live_child: false,
            turn_seen: false,
        };
        // 178 W5: a taken session's turn is not the desk's — no desk turn
        // will end to judge it, so serving it here would hold the agent's
        // queue for ever. The wake is done once the session has its input.
        if let Some(taken) = resumed {
            agents
                .ask(agent::SendInput {
                    session: Some(taken),
                    text,
                    files: vec![],
                    delivery: agent::Delivery::default(),
                    id: None,
                    channel: None,
                    origin: Some(agent::InputOrigin::Wake),
                })
                .await
                .map_err(|e| e.to_string())?;
            if let Some(d) = self.desks.get_mut(&m.agent) {
                d.primed = true;
                d.last_active_ms = now_ms();
            }
            tracing::info!(agent = %m.agent, wake = %m.wake.id, "resume wake handed to the taken session; not served on the desk");
            if let Some(t) = tasks::actor() {
                let _ = t.tell(tasks::FinishWake(m.wake)).await;
            }
            return Ok(Some(taken.to_string()));
        }

        // 238 S4: route wake for a checked-out task directly to its holding stream (never forks).
        if let Some((holder, is_stream)) = holder_stream {
            agents
                .ask(agent::SendInput {
                    session: Some(holder),
                    text,
                    files: vec![],
                    delivery: agent::Delivery::default(),
                    id: None,
                    channel: None,
                    origin: Some(agent::InputOrigin::Wake),
                })
                .await
                .map_err(|e| e.to_string())?;
            if let Some(d) = self.desks.get_mut(&m.agent) {
                d.primed = true;
                d.last_active_ms = now_ms();
                if is_stream {
                    if let Some(st) = d.streams.get_mut(&holder) {
                        st.serving = new_serving;
                        st.working = true;
                        st.waiting_next_ms = None;
                        st.last_outcome = None;
                    }
                } else {
                    d.serving = Some(new_serving);
                    self.waiting.remove(&m.agent);
                }
            }
            return Ok(Some(holder.to_string()));
        }

        // 243 D16: if the graph stage specifies `tools_profile`, open a desk stream with
        // `holder_default_profile ∩ stage_profile` instead of delivering to stream 0.
        let mut stage_tools_profile = m
            .wake
            .body
            .as_deref()
            .and_then(tasks::graph::engine::extract_stage_tools_profile);
        if stage_tools_profile.is_none()
            && let Some(t) = &m.task
            && let (Some(pin), Some(stage_id)) = (t.graph.as_deref(), t.stage.as_deref())
            && let Some(graphs) = tasks::graph::actor()
            && let Ok(resolved) = graphs
                .ask(tasks::ResolvePinnedGraph {
                    pin: pin.to_owned(),
                })
                .await
        {
            stage_tools_profile = resolved
                .spec
                .stage(stage_id)
                .and_then(|s| s.tools_profile.clone());
        }

        // 238 D8 & 243 D16: fork a desk stream when stream 0 is busy (log mode + cap) OR when
        // the graph stage specifies a `tools_profile` (fixed per session, narrowed via meet).
        if desk_busy || stage_tools_profile.is_some() {
            let cap = if desk_memory == agent::MemoryMode::Log {
                usize::from(file.streams).max(1)
            } else {
                1
            };
            if desk_busy && (desk_memory != agent::MemoryMode::Log || 1 + streams_len >= cap) {
                return Err(format!(
                    "held: desk {} busy (memory={}, streams={}/{})",
                    m.agent,
                    desk_memory,
                    1 + streams_len,
                    cap
                ));
            }
            let label = format!("s{next_stream_n}");
            let stream_id = agents
                .ask(agent::ForkStream {
                    desk: desk_session,
                    label: label.clone(),
                })
                .await
                .map_err(|e| e.to_string())?;
            self.shared
                .register_stream(stream_id, desk_session, &label, &m.agent);
            if let Some(ref stage_profile) = stage_tools_profile {
                let subject = if m.agent == AgentName::DEFAULT {
                    ::tools::SessionSubject::RootTheuth
                } else {
                    ::tools::SessionSubject::Scoped
                };
                let frozen_at_ms = i64::try_from(now_ms()).unwrap_or(i64::MAX);
                let holder_loadout = match ::tools::profiles::resolve_for_subject(
                    &self.rt.data_dir,
                    subject,
                    file.profiles.as_deref(),
                    &file.tools_extra,
                    &file.never,
                    frozen_at_ms,
                ) {
                    Ok(l) => l,
                    Err(_) if subject == ::tools::SessionSubject::Scoped => {
                        ::tools::SessionLoadout::fail_closed(&file.never, frozen_at_ms)
                    }
                    Err(_) => ::tools::SessionLoadout::everything(frozen_at_ms),
                };
                let met = match tasks::graph::engine::meet_stage_profile(
                    &self.rt.data_dir,
                    &holder_loadout,
                    stage_profile,
                    frozen_at_ms,
                ) {
                    Ok(l) => l,
                    Err(e) => {
                        tracing::warn!(
                            agent = %m.agent,
                            stage_profile = %stage_profile,
                            "243 D16: stage tools_profile meet failed ({e}); keeping holder loadout"
                        );
                        holder_loadout
                    }
                };
                if let Err(e) = agents
                    .ask(agent::InstallSessionLoadout {
                        session: stream_id,
                        loadout: met,
                        only_if_absent: false,
                    })
                    .await
                {
                    tracing::error!(
                        agent = %m.agent,
                        stream = %stream_id,
                        "243 D16: stage stream loadout not installed: {e}"
                    );
                }
            }
            if !file.environments.is_empty() {
                self.activate_agent_environments(
                    &m.agent,
                    stream_id,
                    &file.environments,
                    desk_session,
                    Some(&label),
                    true,
                )
                .await;
            }
            let start_cost_usd = Self::session_cost_usd(&agents, stream_id).await;
            // 238 D9: place the `<stream>` notice in the stream's first input (volatile
            // suffix after the tail) rather than the system prompt, so the stream's
            // system/tools prefix stays byte-identical to stream 0 for prompt caching.
            let mut live_siblings = vec![("s0".to_owned(), desk_session)];
            live_siblings.extend(
                self.shared
                    .live_streams_of(desk_session)
                    .into_iter()
                    .filter(|(_, id)| *id != stream_id),
            );
            let notice = desk::stream_notice(&m.agent, &label, desk_session, &live_siblings);
            let stream_text = format!("{notice}\n\n{text}");
            if let Err(e) = agents
                .ask(agent::SendInput {
                    session: Some(stream_id),
                    text: stream_text,
                    files: vec![],
                    delivery: agent::Delivery::default(),
                    id: None,
                    channel: None,
                    origin: Some(agent::InputOrigin::Wake),
                })
                .await
            {
                self.shared.unregister_stream(stream_id);
                return Err(e.to_string());
            }
            if let Some(d) = self.desks.get_mut(&m.agent) {
                d.primed = true;
                d.last_active_ms = now_ms();
                d.next_stream_n = d.next_stream_n.max(next_stream_n) + 1;
                d.streams.insert(
                    stream_id,
                    desk::StreamServing {
                        label,
                        serving: new_serving,
                        working: true,
                        turns: 0,
                        start_cost_usd,
                        pending_notes: Vec::new(),
                        waiting_next_ms: None,
                        last_outcome: None,
                    },
                );
            }
            return Ok(Some(stream_id.to_string()));
        }

        // Stream 0 idle: deliver directly to the desk session.
        agents
            .ask(agent::SendInput {
                session: Some(desk_session),
                text,
                files: vec![],
                delivery: agent::Delivery::default(),
                id: None,
                channel: None,
                origin: Some(agent::InputOrigin::Wake),
            })
            .await
            .map_err(|e| e.to_string())?;
        if let Some(d) = self.desks.get_mut(&m.agent) {
            d.primed = true;
            d.last_active_ms = now_ms();
            // Every wake is tracked, task or not, so its row is finished when the turn ends.
            d.serving = Some(new_serving);
        }
        // A new wake: the previous one's `waiting_on` is not this one's.
        self.waiting.remove(&m.agent);
        Ok(Some(desk_session.to_string()))
    }
}

impl Message<agent::AgentEvent> for Roster {
    type Reply = ();

    async fn handle(&mut self, ev: agent::AgentEvent, _: &mut Context<Self, Self::Reply>) {
        use agent::AgentEvent as E;
        match ev {
            E::TurnStarted { session, model, .. } => {
                self.desk_turn_began(session, Some(model));
                self.child_turn_event(session).await;
            }
            // 178 W4: a resumed desk turn is a turn all the same (no model field).
            E::TurnResumed { session, .. } => {
                if let Some(name) = self
                    .desk_name(session)
                    .or_else(|| self.stream_owner(session))
                    && let Some(t) = tasks::actor()
                {
                    let _ = t.tell(tasks::ClearDeskHold(name)).await;
                }
                self.desk_turn_began(session, None);
                self.child_turn_event(session).await;
            }
            E::TurnSuspended {
                session,
                reason,
                resume_at,
                ..
            } if reason == "usage_limit" => {
                if let Some(at) = resume_at
                    && let Some(name) = self
                        .desk_name(session)
                        .or_else(|| self.stream_owner(session))
                {
                    if let Some(d) = self.desks.get_mut(&name) {
                        if d.session == session {
                            d.working = false;
                        } else if let Some(st) = d.streams.get_mut(&session) {
                            st.working = false;
                        }
                    }
                    if let Some(t) = tasks::actor() {
                        let resume_at_ms = u64::try_from(at.timestamp_millis()).unwrap_or(0);
                        let _ = t
                            .tell(tasks::HoldDeskUntil {
                                agent: name,
                                resume_at_ms,
                            })
                            .await;
                    }
                }
            }
            E::TextDelta { session, text, .. } => {
                if let Some(c) = self.closing.get_mut(&session) {
                    c.text.push_str(&text);
                } else if let Some(r) = self.refreshing.get_mut(&session) {
                    r.text.push_str(&text);
                }
            }
            // 238 D5: record in-flight tool calls on live streams (skipped when no parallel streams).
            E::ToolCallStarted {
                session,
                call_id,
                name,
                args,
                ..
            } => {
                if let Some(agent_name) = self.desk_for_live_stream(session)
                    && let Some(d) = self.desks.get_mut(&agent_name)
                    && !d.streams.is_empty()
                {
                    d.active_calls.insert(call_id, (session, name, args));
                }
            }
            // 238 D5: classify finished tool calls into sibling-note clauses and record file touches.
            E::ToolCallFinished {
                session,
                call_id,
                is_error,
                ..
            } => {
                if let Some(agent_name) = self.desk_for_live_stream(session)
                    && let Some(d) = self.desks.get_mut(&agent_name)
                    && let Some((_, tool_name, args)) = d.active_calls.remove(&call_id)
                    && !is_error
                    && !d.streams.is_empty()
                {
                    // 238 Round-3 fix B: capture one-line outcome from `task_move` / `task_update`
                    // (`summary` preferred, then `note`) for the stream close summary.
                    if matches!(tool_name.as_str(), "task_move" | "task_update")
                        && let Some(st) = d.streams.get_mut(&session)
                        && let Some(outcome) = ["summary", "note"].into_iter().find_map(|k| {
                            args.get(k)
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        })
                    {
                        st.last_outcome = Some(outcome.to_owned());
                    }
                    if let Some(clause) = agent::streams::classify_note_clause(&tool_name, &args) {
                        if let desk::NoteClause::FileTouch(ref path) = clause {
                            d.file_touches
                                .entry(path.clone())
                                .or_default()
                                .insert(session);
                        }
                        if d.session == session {
                            d.pending_notes.push(clause);
                        } else if let Some(st) = d.streams.get_mut(&session) {
                            st.pending_notes.push(clause);
                        }
                    }
                }
            }
            E::TurnFinished {
                session,
                context,
                stop_reason,
                ..
            } => {
                if self.closing.contains_key(&session) {
                    self.finish_closing(session).await;
                    return;
                }
                if self.refreshing.contains_key(&session) {
                    self.finish_refresh(session, Some(&stop_reason)).await;
                    return;
                }
                // 238 D10/D11: parallel stream turn finished (never closes desk or writes journal).
                if let Some(name) = self.stream_owner(session) {
                    if let Some(d) = self.desks.get_mut(&name)
                        && let Some(st) = d.streams.get_mut(&session)
                    {
                        st.working = false;
                        st.turns += 1;
                        st.serving.turn_seen = true;
                        d.last_active_ms = now_ms();
                    }
                    self.flush_sibling_notes(&name, session).await;
                    self.judge_stream_turn(&name, session, &stop_reason).await;
                    return;
                }
                let Some(name) = self.desk_name(session) else {
                    // 179 / 238 D11: a paused desk's (or paused stream's) turn finished inside the
                    // pause's drain window instead of being suspended — judged at the un-pause.
                    if let Some(p) = self.held.values_mut().find(|p| p.session == session) {
                        p.finished = Some(stop_reason);
                        return;
                    }
                    if let Some(p) = self
                        .held
                        .values_mut()
                        .find(|p| p.streams.contains_key(&session))
                    {
                        p.finished_streams.insert(session, stop_reason);
                        return;
                    }
                    self.child_turn_event(session).await;
                    self.continuing_child_turn_finished(session, &stop_reason)
                        .await;
                    return;
                };
                let (model, endless) = {
                    let Some(d) = self.desks.get_mut(&name) else {
                        return;
                    };
                    d.working = false;
                    d.last_active_ms = now_ms();
                    if let Some(s) = d.serving.as_mut() {
                        s.turn_seen = true;
                    }
                    (
                        d.model.clone(),
                        matches!(
                            d.memory,
                            agent::MemoryMode::Endless | agent::MemoryMode::Log
                        ),
                    )
                };
                // 238 D5: flush stream 0's turn clauses to any live sibling streams.
                self.flush_sibling_notes(&name, session).await;
                // 70 DESK-PROTOCOL 3: the nudge point.
                self.judge_turn(&name, &stop_reason).await;
                // 179 D2: the turn an un-pause resumed is over; the agent's
                // held wakes go now, in rank order.
                if self.shared.set_resuming(&name, false)
                    && let Some(t) = tasks::actor()
                {
                    let _ = t.tell(tasks::Unpaused(name.clone())).await;
                }
                self.refresh_waiting(&name).await;
                // 137 R1-D7: the idle moment a pending memory switch waits for.
                self.apply_pending_memory(&name).await;
                // 137 D12: an endless desk's frame is bounded by its view; the
                // context trigger is off for it (idle/lease/thread-end stay).
                if let Some(model) = model
                    && !endless
                    && self.desks.contains_key(&name)
                {
                    let window = self.window(&model).await;
                    if desk::context_due(context, window, self.cfg.episode_context_pct) {
                        self.close_desk(&name, "context").await;
                    }
                }
            }
            // 67 §6.3: a child works for its parent's agent; 70 DESK-PROTOCOL 2:
            // a desk's child is one follow-up round on the task it serves.
            // 238 D9: streams are forked via ForkStream (never hit this); a stream's
            // own ordinary subagent counts against that stream's Serving.
            E::SubagentSpawned { parent, child, .. } => {
                self.shared.inherit(parent, child);
                if let Some(name) = self.desk_name(parent)
                    && let Some(d) = self.desks.get_mut(&name)
                    && let Some(s) = d.serving.as_mut()
                {
                    s.rounds += 1;
                    s.children.insert(child);
                } else if let Some(name) = self.stream_owner(parent)
                    && let Some(d) = self.desks.get_mut(&name)
                    && let Some(st) = d.streams.get_mut(&parent)
                {
                    st.serving.rounds += 1;
                    st.serving.children.insert(child);
                }
            }
            // 148 E3: desks without a configured model (theuth with
            // `roster.theuth_model` unset, hired agents without `model:`)
            // follow the default for new sessions — each switched
            // session-only.
            E::DefaultModelChanged { model } => {
                let following: Vec<(String, runtime::SessionId)> = self
                    .desks
                    .iter()
                    .filter(|(n, _)| self.shared.file(n).is_some_and(|f| f.model.is_none()))
                    .map(|(n, d)| (n.clone(), d.session))
                    .collect();
                let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
                    return;
                };
                for (name, session) in following {
                    if let Some(id) = switch_session(&agents, &name, session, model.clone()).await
                        && let Some(d) = self.desks.get_mut(&name)
                    {
                        d.model = Some(id);
                    }
                }
            }
            // 67 §6.4: the session's spend moved.
            E::ModelUsageChanged { session, .. } => self.charge(session).await,
            // The thread ended under the desk: the episode is over, no journal possible.
            E::SessionDeleted { session } => {
                self.shared.forget(session);
                self.refreshing.remove(&session);
                self.costs.forget(session);
                if let Some(name) = self.stream_owner(session) {
                    if let Some(d) = self.desks.get_mut(&name) {
                        d.streams.remove(&session);
                        d.file_touches.retain(|_, set| {
                            set.remove(&session);
                            !set.is_empty()
                        });
                        d.active_calls.retain(|_, (s, _, _)| *s != session);
                    }
                    self.release_stream_in_tasks(session, &HashSet::new()).await;
                } else if let Some(c) = self.closing.remove(&session) {
                    self.put_away(&c.agent, session, &c.episode, &c.reason, Some(&c.text))
                        .await;
                } else if let Some(name) = self.desk_name(session)
                    && let Some(d) = self.desks.remove(&name)
                {
                    self.shared.clear_desk(&name);
                    if !d.episode.is_empty()
                        && let Err(e) = self
                            .store
                            .close_episode(&d.episode, now_ms(), "thread_end")
                            .await
                    {
                        tracing::warn!(agent = %name, "episode not closed: {e:#}");
                    }
                    if let Some(f) = self.wanted().into_iter().find(|f| f.name.as_str() == name) {
                        self.open_desk(&f).await;
                    }
                } else if let Some(t) = tasks::actor() {
                    let _ = t
                        .tell(tasks::ContinuingChildFailed {
                            child: session.to_string(),
                            reason: Some("session deleted".into()),
                        })
                        .await;
                }
            }
            _ => {}
        }
    }
}

async fn main_knowledge() -> Result<Arc<knowledge::Knowledge>, String> {
    let actor = ActorRef::<knowledge::KnowledgeActor>::lookup(knowledge::KNOWLEDGE_ACTOR)
        .ok()
        .flatten()
        .ok_or("knowledge is not running")?;
    actor
        .ask(knowledge::Handle)
        .await
        .map_err(|e| e.to_string())
}

/// 67 §4.4: the lease is followed for the legacy (NULL-home) rows and the
/// DeliverWake backstop only (182 D4); `Peer` events are not ours.
impl Message<mesh::MeshEvent> for Roster {
    type Reply = ();

    async fn handle(&mut self, ev: mesh::MeshEvent, _: &mut Context<Self, Self::Reply>) {
        if let mesh::MeshEvent::Lease(l) = ev {
            let change = self.lease.observe(&l);
            self.lease_changed(change);
        }
    }
}

/// Deferred fence when a backstop reminder named in a `Doing` task's
/// `continuing:` disposition fires.
impl Message<::tools::ReminderEvent> for Roster {
    type Reply = ();

    async fn handle(&mut self, ev: ::tools::ReminderEvent, _: &mut Context<Self, Self::Reply>) {
        if let ::tools::ReminderEvent::Fired { session, id } = ev
            && let Some(t) = tasks::actor()
        {
            let _ = t
                .tell(tasks::ContinuingReminderFired {
                    session: session.to_string(),
                    reminder_id: id,
                })
                .await;
        }
    }
}

/// 79 §4.9: a pinned task waits `blocked` on `sandbox:<name>`; when that VM
/// takes work again the blocker is cleared, the ledger's unblock wakes the
/// owner, and its desk runs `task_place` again — now with the engine present.
impl Message<sandbox::SandboxEvent> for Roster {
    type Reply = ();

    async fn handle(&mut self, ev: sandbox::SandboxEvent, _: &mut Context<Self, Self::Reply>) {
        let sandbox::SandboxEvent::Changed { sandbox: info } = ev else {
            return;
        };
        // 182 M3: the sandbox event is local to the engine hosting it — not a lease duty.
        if !pin::takes_work(&info.state) {
            return;
        }
        let Some(tasks) = tasks::actor() else {
            return;
        };
        let blocked = tasks
            .ask(tasks::ListTasks(tasks::TaskFilter {
                state: Some(vec![tasks::TaskState::Blocked]),
                // 182: a same-named sandbox elsewhere is that engine's to report.
                here: true,
                ..Default::default()
            }))
            .await
            .ok()
            .unwrap_or_default();
        for t in blocked {
            if !t
                .blockers
                .iter()
                .any(|b| pin::blocked_on(b) == Some(info.name.as_str()))
            {
                continue;
            }
            let rest: Vec<String> = t
                .blockers
                .iter()
                .filter(|b| pin::blocked_on(b) != Some(info.name.as_str()))
                .cloned()
                .collect();
            let r = tasks
                .ask(tasks::UpdateTask {
                    id: t.id.clone(),
                    patch: tasks::TaskPatch {
                        blockers: Some(rest),
                        ..Default::default()
                    },
                    actor: "system".into(),
                    session: None,
                })
                .await;
            if let Err(e) = r {
                tracing::warn!(task = %t.id, sandbox = %info.name, error = %e, "sandbox ready: could not unblock");
            }
        }
    }
}

impl Message<SetSelf> for Roster {
    type Reply = ();

    async fn handle(&mut self, m: SetSelf, _: &mut Context<Self, Self::Reply>) {
        let change = self.lease.set_self(m.0);
        self.lease_changed(change);
        self.publish_agents().await;
    }
}

impl Message<Synced> for Roster {
    type Reply = ();

    async fn handle(&mut self, _: Synced, _: &mut Context<Self, Self::Reply>) {
        tracing::info!("182: first sync done — boot holds lifted, desks open");
        self.sync_desks().await;
    }
}

/// 182 M2a: the task id a desk input names — `task <uuid>` (a wake, a nudge).
fn task_id_in(text: &str) -> Option<&str> {
    let lower = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find("task ") {
        let start = from + i + 5;
        let id = text.get(start..start + 36);
        if let Some(id) = id
            && id.bytes().enumerate().all(|(k, b)| match k {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_hexdigit(),
            })
        {
            return Some(id);
        }
        from = start;
    }
    None
}

impl Message<TasksUp> for Roster {
    type Reply = ();

    async fn handle(&mut self, _: TasksUp, _: &mut Context<Self, Self::Reply>) {
        let Some(t) = tasks::actor() else {
            return;
        };
        for session in std::mem::take(&mut self.unreleased) {
            tracing::info!(%session, "178: claims of a desk reopened before tasks started released");
            let _ = t.tell(tasks::ReleaseClaims(session.to_string())).await;
        }
        for session in std::mem::take(&mut self.unreleased_streams) {
            tracing::info!(%session, "238: claims/checkouts of an orphan/closed stream released on TasksUp");
            self.release_stream_in_tasks(session, &HashSet::new()).await;
        }
        let store = match ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            .ok()
            .flatten()
        {
            Some(agents) => agents.ask(agent::DurableStore).await.ok(),
            None => None,
        };
        for name in std::mem::take(&mut self.pending_serving_rehydrate) {
            let Some((session, working, has_serving)) = self
                .desks
                .get(&name)
                .map(|d| (d.session, d.working, d.serving.is_some()))
            else {
                continue;
            };
            if has_serving {
                continue;
            }
            if working {
                if let Some(s) = Self::rehydrate_serving(&name, session, store.as_ref()).await
                    && let Some(d) = self.desks.get_mut(&name)
                {
                    tracing::info!(agent = %name, desk = %session, task = ?s.wake.task, "238: backfilled serving for rehydrated desk turn on TasksUp");
                    d.serving = Some(s);
                }
            } else {
                // Desk's resumed turn already finished before TasksUp arrived.
                let _ = t.tell(tasks::ReleaseClaims(session.to_string())).await;
            }
        }
        let pending_streams: Vec<(String, runtime::SessionId)> = self
            .desks
            .iter()
            .flat_map(|(name, d)| {
                d.streams
                    .iter()
                    .filter(|(_, st)| st.serving.wake.id.is_empty())
                    .map(|(&sid, _)| (name.clone(), sid))
            })
            .collect();
        for (name, sid) in pending_streams {
            if let Some(s) = Self::rehydrate_serving(&name, sid, store.as_ref()).await
                && let Some(st) = self
                    .desks
                    .get_mut(&name)
                    .and_then(|d| d.streams.get_mut(&sid))
            {
                tracing::info!(
                    agent = %name,
                    stream = %sid,
                    label = %st.label,
                    task = ?s.wake.task,
                    "238: backfilled serving for rehydrated stream on TasksUp"
                );
                st.serving = s;
            }
        }
    }
}

impl Message<RoutableAgents> for Roster {
    type Reply = Result<Vec<Routable>, String>;

    async fn handle(
        &mut self,
        _: RoutableAgents,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(self
            .shared
            .files()
            .into_values()
            .filter_map(Result::ok)
            .filter(|f| !f.paused && f.proposed_by.is_none())
            .map(|f| Routable {
                desk: self.shared.desk(f.name.as_str()).map(|s| s.to_string()),
                name: f.name.as_str().to_owned(),
                title: f.title,
            })
            .collect())
    }
}

impl Message<Reconcile> for Roster {
    type Reply = ();

    async fn handle(&mut self, _: Reconcile, _: &mut Context<Self, Self::Reply>) {
        self.reconcile().await;
    }
}

impl Message<ReplicaSettled> for Roster {
    type Reply = ();

    async fn handle(&mut self, _: ReplicaSettled, _: &mut Context<Self, Self::Reply>) {
        self.seed_from_mirror().await;
        self.reconcile().await;
    }
}

impl Message<DesksRunning> for Roster {
    type Reply = u32;

    async fn handle(&mut self, _: DesksRunning, _: &mut Context<Self, Self::Reply>) -> u32 {
        self.desks.values().filter(|d| d.working).count() as u32
    }
}

impl Message<ListEngineAgents> for Roster {
    type Reply = Result<Vec<EngineAgent>, String>;

    async fn handle(
        &mut self,
        _: ListEngineAgents,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(self
            .store
            .engine_agents()
            .await
            .map_err(|e| format!("{e:#}"))?
            .into_iter()
            .filter(|(engine, _)| known_engine(engine))
            .map(|(engine, file)| EngineAgent { engine, file })
            .collect())
    }
}

/// 182 S3: `engine` is this one or a paired peer — the replicated rosters of
/// engines unpaired since are left in the table (deleting them would replicate
/// to peers still paired with them) but never read. Everything without a mesh
/// or before the mesh bound its endpoint (pairing unknown).
pub(crate) fn known_engine(engine: &str) -> bool {
    mesh::self_id().is_none_or(|me| me == engine) || mesh::is_paired(engine) != Some(false)
}

impl Message<ListAgents> for Roster {
    type Reply = Result<Vec<AgentSummary>, String>;

    async fn handle(&mut self, _: ListAgents, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        // Fetch all open tasks across all agents in a single cross-actor ask instead of N serial asks.
        let mut task_counts: HashMap<String, (u32, bool)> = HashMap::new();
        if let Some(t) = tasks::actor() {
            let filter = tasks::TaskFilter {
                state: Some(vec![
                    tasks::TaskState::Todo,
                    tasks::TaskState::Doing,
                    tasks::TaskState::Blocked,
                    tasks::TaskState::Review,
                ]),
                ..Default::default()
            };
            if let Ok(list) = t.ask(tasks::ListTasks(filter)).await {
                for task in list {
                    if let tasks::Owner::Agent(agent) = task.owner {
                        let entry = task_counts.entry(agent).or_insert((0, true));
                        entry.0 += 1;
                        entry.1 &= task.state == tasks::TaskState::Blocked;
                    }
                }
            }
        }

        let month = budget::month(now_ms());
        let tasks_ref = tasks::actor();
        let agents_ref = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            .ok()
            .flatten();

        let mut slots: Vec<Option<AgentSummary>> = Vec::new();
        let mut join_set = tokio::task::JoinSet::new();

        let push_valid =
            |f: AgentFile,
             slots: &mut Vec<Option<AgentSummary>>,
             join_set: &mut tokio::task::JoinSet<(usize, AgentSummary)>| {
                let idx = slots.len();
                slots.push(None);
                let name = f.name.as_str().to_owned();
                let desk = self.shared.desk(&name);
                let (open_tasks, all_blocked) = task_counts
                    .get(&name)
                    .copied()
                    .map(|(n, blk)| (n, n > 0 && blk))
                    .unwrap_or((0, false));
                let status = if f.proposed_by.is_some() {
                    AgentStatus::Proposed
                } else if f.paused {
                    AgentStatus::Paused
                } else if desk.is_some_and(|d| self.working(d)) {
                    AgentStatus::Working
                } else if all_blocked {
                    AgentStatus::Blocked
                } else {
                    AgentStatus::Idle
                };
                let waiting_on = self
                    .desks
                    .get(&name)
                    .filter(|d| d.serving.is_some() && !d.working)
                    .and_then(|_| self.waiting.get(&name).cloned())
                    .unwrap_or_default();
                let store = self.store.clone();
                let month = month.clone();
                let tasks_ref = tasks_ref.clone();
                let agents_ref = agents_ref.clone();
                join_set.spawn(async move {
                    let spend_fut = async { store.spent_month(&name, &month).await.unwrap_or(0.0) };
                    let paused_fut = async {
                        if status != AgentStatus::Paused {
                            return (0u32, false);
                        }
                        let held_fut = async {
                            match tasks_ref {
                                Some(t) => t.ask(tasks::HeldWakes(name.clone())).await.unwrap_or(0),
                                None => 0,
                            }
                        };
                        let suspended_fut = async {
                            match (desk, agents_ref) {
                                (Some(d), Some(a)) => a
                                    .ask(agent::supervisor::TreeSuspended(d))
                                    .await
                                    .unwrap_or(false),
                                _ => false,
                            }
                        };
                        tokio::join!(held_fut, suspended_fut)
                    };
                    let (spent_month, (held_wakes, suspended)) =
                        tokio::join!(spend_fut, paused_fut);
                    let effective_limits = Some(f.effective_limits());
                    let summary = AgentSummary {
                        isolated_memory: f.isolated_memory,
                        file: f,
                        status,
                        desk: desk.map(|d| d.to_string()),
                        effective_limits,
                        open_tasks,
                        spent_month,
                        error: None,
                        waiting_on,
                        held_wakes,
                        suspended,
                    };
                    (idx, summary)
                });
            };

        if let Some(t) = self.shared.theuth() {
            push_valid(t, &mut slots, &mut join_set);
        }
        for (name, parsed) in self.shared.files() {
            match parsed {
                Ok(f) => push_valid(f, &mut slots, &mut join_set),
                Err(e) => {
                    let Ok(agent) = AgentName::new(&name) else {
                        continue;
                    };
                    slots.push(Some(AgentSummary {
                        isolated_memory: false,
                        file: AgentFile {
                            title: name.clone(),
                            name: agent,
                            reports_to: AgentName::DEFAULT.to_owned(),
                            org: None,
                            model: None,
                            effort: None,
                            tools: None,
                            mcp: None,
                            budget: Budget::None,
                            capabilities: None,
                            paused: true,
                            proposed_by: None,
                            runs_in: Default::default(),
                            memory: None,
                            isolated_memory: false,
                            view_bytes: None,
                            tail_mode: None,
                            tail_low_bytes: None,
                            tail_high_bytes: None,
                            tail_low_share: None,
                            tail_high_share: None,
                            profile: None,
                            memory_model: None,
                            memory_effort: None,
                            streams: 1,
                            suggestions: false,
                            fallback: Vec::new(),
                            limits: None,
                            profiles: None,
                            tools_extra: Vec::new(),
                            never: Vec::new(),
                            environments: Vec::new(),
                            roles: Vec::new(),
                            body: String::new(),
                            subagents_exceed_parent: false,
                        },
                        status: AgentStatus::Invalid,
                        desk: None,
                        effective_limits: None,
                        open_tasks: 0,
                        spent_month: 0.0,
                        error: Some(e),
                        waiting_on: Vec::new(),
                        held_wakes: 0,
                        suspended: false,
                    }));
                }
            }
        }
        while let Some(res) = join_set.join_next().await {
            if let Ok((idx, summary)) = res {
                slots[idx] = Some(summary);
            }
        }
        Ok(slots.into_iter().flatten().collect())
    }
}

impl Message<GetAgent> for Roster {
    type Reply = Result<AgentFile, String>;

    async fn handle(&mut self, m: GetAgent, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.shared
            .file(&m.0)
            .ok_or_else(|| "no such agent".to_owned())
    }
}

impl Message<AgentOf> for Roster {
    type Reply = Option<String>;

    async fn handle(&mut self, m: AgentOf, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.shared.agent_of(m.0)
    }
}

impl Message<OpenDesk> for Roster {
    type Reply = Result<runtime::SessionId, String>;

    async fn handle(&mut self, m: OpenDesk, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.desk_or_open(&m.0).await
    }
}

impl Message<TheuthModel> for Roster {
    type Reply = Option<agent::ModelInfo>;

    /// The stored id resolved through the catalog (no session, not manual:
    /// 148 E1). 148 F7: an id that no longer resolves — or no agent actor to
    /// ask — answers as itself ([`stale_info`]) so the row shows the stale
    /// value rather than "Same as new sessions".
    async fn handle(&mut self, _: TheuthModel, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let id = self.cfg.theuth_model.clone()?;
        let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
            return Some(stale_info(id));
        };
        let resolved = agents
            .ask(agent::SetModel {
                session: None,
                model: id.clone(),
                manual: false,
            })
            .await;
        Some(resolved.unwrap_or_else(|_| stale_info(id)))
    }
}

impl Message<SetTheuthModel> for Roster {
    type Reply = Result<Option<agent::ModelInfo>, String>;

    /// 148 E3: validate (a set needs the agent actor), then [`Roster::set_theuth_model`].
    async fn handle(
        &mut self,
        m: SetTheuthModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (info, effort) = match m.model {
            Some(id) => {
                let agents = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
                    .ok()
                    .flatten()
                    .ok_or_else(|| "agent actor not running".to_owned())?;
                let info = resolve_keyed(&agents, &id).await?;
                // 194 D4c: an effort the new model does not take is dropped.
                let effort = match self.cfg.theuth_effort.clone() {
                    Some(e) => agents
                        .ask(agent::ValidateEffort {
                            model: Some(info.id.clone()),
                            effort: e.clone(),
                        })
                        .await
                        .ok()
                        .map(|()| e),
                    None => None,
                };
                (Some(info), effort)
            }
            // 194 D4d: "Same as new sessions" clears the effort too.
            None => (None, None),
        };
        let effort_changed = effort != self.cfg.theuth_effort;
        if effort_changed {
            self.store_theuth_effort(effort)?;
        }
        self.set_theuth_model(info.as_ref().map(|i| i.id.clone()))
            .await;
        if effort_changed {
            self.put_unopened_desk_effort().await;
        }
        Ok(info)
    }
}

impl Message<TheuthEffort> for Roster {
    type Reply = Option<String>;

    async fn handle(&mut self, _: TheuthEffort, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.cfg.theuth_effort.clone()
    }
}

impl Message<SetTheuthEffort> for Roster {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: SetTheuthEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.put_theuth_effort(m.effort).await
    }
}

impl Message<PutAgent> for Roster {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        mut m: PutAgent,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if m.0.name.is_default() {
            return self.put_theuth(m.0).await;
        }
        // 179 D7: `paused` and `proposed_by` of an existing file are the
        // switch's and the approval's — a stale copy (the budget card, a
        // second window) never flips them. A new file ("Hire paused") sets them.
        let old = self.shared.file(m.0.name.as_str());
        m.0.reports_to = self.shared.validate_reports_to(
            m.0.name.as_str(),
            &m.0.reports_to,
            old.as_ref().map(|o| o.reports_to.as_str()),
        )?;
        m.0.org = crate::org::normalize_org(m.0.org)?;
        if let Some(o) = &old {
            m.0.paused = o.paused;
            m.0.proposed_by.clone_from(&o.proposed_by);
        }
        m.0.environments = file::normalize_environments(m.0.environments);
        m.0.roles = file::validate_roles(m.0.roles)?;
        let old_envs = old
            .as_ref()
            .map(|f| f.environments.as_slice())
            .unwrap_or(&[]);
        let added_envs: Vec<String> =
            m.0.environments
                .iter()
                .filter(|e| !old_envs.iter().any(|prev| prev == *e))
                .cloned()
                .collect();
        validate_approved_environments(&added_envs).await?;
        let removed_envs = file::removed_environments(old_envs, &m.0.environments);
        settle_memory_effort(&mut m.0, old.as_ref()).await?;
        // Validate through the parser so the file on disk is always readable.
        file::parse(m.0.name.as_str(), &file::render(&m.0))?;
        // 148 F1: `write_file` updates the read model, so the reconcile below
        // cannot see the `model:` change — apply it here. 194 R1: an
        // `effort:`-only change too (the pair travels together).
        let old_model = old.as_ref().map(|f| (f.model.clone(), f.effort.clone()));
        let isolation_changed = old
            .as_ref()
            .is_some_and(|f| f.isolated_memory != m.0.isolated_memory);
        if m.0.isolated_memory && old.as_ref().is_none_or(|f| !f.isolated_memory) {
            let k = main_knowledge().await?;
            let owner = format!("agent:{}", m.0.name);
            let count = k
                .list(None, None, None, u32::MAX)
                .await
                .map_err(|e| format!("{e:#}"))?
                .iter()
                .filter(|m| m.owner == owner)
                .count();
            if count > 0 {
                return Err(format!(
                    "isolated_memory: {} already has {count} notes in the main memory; hire a new agent with isolated memory instead (moving existing notes is not supported yet)",
                    m.0.name
                ));
            }
        }
        if isolation_changed {
            self.retire_memory_context(m.0.name.as_str()).await?;
        }
        let old_suggestions = old.as_ref().map(|f| f.suggestions);
        let old_memory = old.map(|f| (f.memory_model, f.memory_effort));
        self.write_file(&m.0).await?;
        if old_model != Some((m.0.model.clone(), m.0.effort.clone())) {
            self.apply_desk_model(m.0.name.as_str(), m.0.model.clone())
                .await;
        }
        let memory = (m.0.memory_model.clone(), m.0.memory_effort.clone());
        if old_memory.unwrap_or_default() != memory {
            self.apply_desk_memory_model(m.0.name.as_str(), memory.0, memory.1)
                .await;
        }
        if old_suggestions != Some(m.0.suggestions) {
            self.apply_desk_suggestions(m.0.name.as_str(), m.0.suggestions)
                .await;
        }
        if !removed_envs.is_empty() {
            self.deactivate_removed_environments(m.0.name.as_str(), &removed_envs)
                .await;
        }
        let _ = ctx.actor_ref().tell(Reconcile).await;
        Ok(())
    }
}

impl Message<SetAgentProfiles> for Roster {
    type Reply = Result<AgentFile, String>;

    async fn handle(
        &mut self,
        m: SetAgentProfiles,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let trimmed = m.name.trim();
        let subject = if trimmed == AgentName::DEFAULT {
            ::tools::SessionSubject::RootTheuth
        } else {
            ::tools::SessionSubject::Scoped
        };
        let profiles = m.profiles.map(|list| {
            list.into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        });
        let tools_extra: Vec<String> = m
            .tools_extra
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let never: Vec<String> = m
            .never
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();

        let _ = ::tools::profiles::resolve_for_subject(
            &self.rt.data_dir,
            subject,
            profiles.as_deref(),
            &tools_extra,
            &never,
            i64::try_from(now_ms()).unwrap_or(i64::MAX),
        )?;

        if trimmed == AgentName::DEFAULT {
            return Ok(self.theuth_file());
        }
        let mut current = self
            .shared
            .file(trimmed)
            .ok_or_else(|| format!("unknown agent `{trimmed}`"))?;
        current.profiles = profiles;
        current.tools_extra = tools_extra;
        current.never = never;
        file::parse(current.name.as_str(), &file::render(&current))?;
        self.write_file(&current).await?;
        self.publish_agents().await;
        Ok(current)
    }
}

impl Message<GrantMcp> for Roster {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: GrantMcp, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        // Read disk, not a possibly stale watcher snapshot: preserve an edit
        // that arrived while the server was connecting.
        let path = self.dir.join(format!("{}.md", m.agent));
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let mut f = file::parse(&m.agent, &text)?;
        if let Some(list) = &mut f.mcp
            && !list.contains(&m.server)
        {
            list.push(m.server);
            self.write_file(&f).await?;
        }
        Ok(())
    }
}

impl Message<PauseAgent> for Roster {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: PauseAgent, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.pause_agent(&m.name, m.paused, "user", true).await
    }
}

impl Message<ListLimitBreaches> for Roster {
    type Reply = Vec<LimitBreach>;

    async fn handle(
        &mut self,
        _: ListLimitBreaches,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.limits.breaches()
    }
}

impl Message<ListGuardrailAlerts> for Roster {
    type Reply = Vec<guardrail::GuardrailAlert>;

    async fn handle(
        &mut self,
        _: ListGuardrailAlerts,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.limits.guardrails().alerts()
    }
}

impl Roster {
    async fn live_children_snapshot() -> Vec<agent::LiveChildInfo> {
        match ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) {
            Ok(Some(agents)) => agents
                .ask(agent::ListLiveChildren)
                .await
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    async fn stale_doing_snapshot(
        now_ms: u64,
        stale_secs: u64,
    ) -> HashMap<String, Vec<tasks::StaleDoingTask>> {
        match tasks::actor() {
            Some(tasks) => tasks
                .ask(tasks::StaleDoing {
                    now_ms,
                    stale_ms: stale_secs.saturating_mul(1000),
                })
                .await
                .unwrap_or_default(),
            None => HashMap::new(),
        }
    }

    async fn team_health_at(&self, manager: Option<String>, now_ms: u64) -> TeamHealthReport {
        let filter = manager
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.strip_prefix("agent:").unwrap_or(s));
        let live = Self::live_children_snapshot().await;
        let stale = Self::stale_doing_snapshot(now_ms, self.cfg.team_health.stale_doing_secs).await;
        self.health.snapshot_at(
            &self.shared,
            &self.cfg.team_health,
            filter,
            &live,
            &stale,
            now_ms,
        )
    }

    async fn check_team_health_at(&self, now_ms: u64) {
        let Some(tasks) = tasks::actor() else {
            return;
        };
        let live = Self::live_children_snapshot().await;
        let stale = Self::stale_doing_snapshot(now_ms, self.cfg.team_health.stale_doing_secs).await;
        let wakes =
            self.health
                .evaluate_at(&self.shared, &self.cfg.team_health, &live, &stale, now_ms);
        for w in wakes {
            let req = tasks::RaiseWake {
                agent: w.manager.clone(),
                task: None,
                reason: tasks::WakeReason::Anomaly,
                key: Some(w.wake_key()),
                body: Some(w.wake_body()),
                now_ms: Some(now_ms),
            };
            match tasks.ask(req).await {
                Ok(_) => {
                    tracing::info!(
                        manager = %w.manager,
                        agent = %w.agent,
                        rule = w.anomaly.rule.as_str(),
                        value = w.anomaly.value,
                        threshold = w.anomaly.threshold,
                        "team health anomaly wake raised"
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        manager = %w.manager,
                        agent = %w.agent,
                        rule = w.anomaly.rule.as_str(),
                        "team health anomaly wake failed: {e}"
                    );
                    self.health.rollback_episode(&w.agent, w.anomaly.rule);
                }
            }
        }
    }
}

impl Message<TeamHealthQuery> for Roster {
    type Reply = Result<TeamHealthReport, String>;

    async fn handle(
        &mut self,
        m: TeamHealthQuery,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(self.team_health_at(m.manager, now_ms()).await)
    }
}

impl Message<CheckTeamHealth> for Roster {
    type Reply = ();

    async fn handle(&mut self, _: CheckTeamHealth, _: &mut Context<Self, Self::Reply>) {
        self.check_team_health_at(now_ms()).await;
    }
}

#[cfg(test)]
impl Message<CheckTeamHealthAt> for Roster {
    type Reply = ();

    async fn handle(&mut self, m: CheckTeamHealthAt, _: &mut Context<Self, Self::Reply>) {
        self.check_team_health_at(m.0).await;
    }
}

#[cfg(test)]
impl Message<TeamHealthQueryAt> for Roster {
    type Reply = Result<TeamHealthReport, String>;

    async fn handle(
        &mut self,
        m: TeamHealthQueryAt,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(self.team_health_at(m.manager, m.now_ms).await)
    }
}

impl Roster {
    /// Whether `name`'s last pause came from an engine rate limit (in-memory or via activity log).
    async fn last_pause_was_limit(&self, name: &str) -> bool {
        if self.limit_paused.contains(name) {
            return true;
        }
        let Ok(Some(activity)) =
            ActorRef::<tasks::activity::Activity>::lookup(tasks::activity::ACTIVITY_ACTOR)
        else {
            return false;
        };
        let Ok(entries) = activity
            .ask(tasks::activity::ListActivity(
                tasks::activity::ActivityFilter {
                    kinds: Some(vec![tasks::activity::ActivityKind::AgentPaused]),
                    limit: Some(50),
                    ..Default::default()
                },
            ))
            .await
        else {
            return false;
        };
        let prefix = format!("paused {name}: limit:");
        entries
            .into_iter()
            .find(|e| e.subject == name)
            .is_some_and(|e| e.actor == "system" && e.summary.starts_with(&prefix))
    }
}

impl Message<PauseForLimit> for Roster {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: PauseForLimit,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if m.name == AgentName::DEFAULT {
            return Ok(());
        }
        self.set_paused(&m.name, true).await?;
        self.limit_paused.insert(m.name.clone());
        tasks::activity::record(
            &self.rt,
            tasks::activity::ActivityKind::AgentPaused,
            "system",
            &m.name,
            format!("paused {}: {}", m.name, m.reason),
        )
        .await;
        // Defer desk-tree suspension off this reply so a caller inside `Agents` or `Session`
        // cannot deadlock waiting on `sync_desks` -> `PauseTree`.
        let me = ctx.actor_ref().clone();
        tokio::spawn(async move {
            let _ = me.tell(Reconcile).await;
        });
        Ok(())
    }
}

impl Message<LiftAgentLimits> for Roster {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: LiftAgentLimits,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if let Some(raw_sid) = m.name.strip_prefix("session:") {
            let sid: runtime::SessionId = raw_sid
                .parse()
                .map_err(|_| format!("invalid session id `{raw_sid}`"))?;
            self.limits.lift_session(sid, m.limit);
            limits::RosterLimitGate::notify_attention();
            return Ok(());
        }
        if m.name == AgentName::DEFAULT {
            self.limits.lift_agent(AgentName::DEFAULT, m.limit);
            limits::RosterLimitGate::notify_attention();
            return Ok(());
        }
        let Some(file) = self.shared.file(&m.name) else {
            return Err("no such agent".into());
        };
        let (_cleared, cleared_paused) = self.limits.lift_agent_detailed(&m.name, m.limit);
        let still_paused_by_limit = self.limits.has_active_pausing_breach(&m.name);
        let from_limit = self.last_pause_was_limit(&m.name).await;
        let should_resume =
            cleared_paused || (from_limit && m.limit != Some(limits::LimitKind::MaxSpawnsPerHour));
        let resume_res = if file.paused && !still_paused_by_limit && should_resume {
            self.resume_after_limit_lift(&m.name).await
        } else {
            Ok(())
        };
        limits::RosterLimitGate::notify_attention();
        resume_res
    }
}

impl Message<PauseAgentAs> for Roster {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: PauseAgentAs, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.pause_agent(&m.name, m.paused, &m.actor, m.allow_budget_override)
            .await
    }
}

impl Message<CheckPauseAgent> for Roster {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: CheckPauseAgent,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if m.name == AgentName::DEFAULT {
            return Err("theuth cannot be paused: it is the built-in default agent".into());
        }
        if self.shared.file(&m.name).is_none() {
            return Err("no such agent".into());
        }
        if !m.paused {
            if !m.allow_budget_override
                && (self.limits.has_active_breach(&m.name)
                    || self.last_pause_was_limit(&m.name).await)
            {
                return Err(format!(
                    "cannot un-pause `{}`: it is paused for a rate limit breach; the owner lifts it in the Agents view",
                    m.name
                ));
            }
            let _ = self
                .check_unpause_budget_override(&m.name, m.allow_budget_override)
                .await?;
        }
        Ok(())
    }
}

impl Message<ApproveAgent> for Roster {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: ApproveAgent,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if m.name == AgentName::DEFAULT {
            return Err("not a proposal".into());
        }
        let text = self.read_text(&m.name)?;
        let f = self.shared.file(&m.name);
        let approval = self
            .store
            .delete_proposal(&m.name)
            .await
            .map_err(|e| e.to_string())?;
        if approval.is_none() && f.is_none_or(|f| f.proposed_by.is_none()) {
            return Err("not a proposal".into());
        }
        let text = file::set_key(&text, "paused", None);
        let text = file::set_key(&text, "proposed_by", None);
        self.write_text(&m.name, &text).await?;
        let _ = ctx.actor_ref().tell(Reconcile).await;
        tasks::activity::record(
            &self.rt,
            tasks::activity::ActivityKind::AgentHired,
            &m.actor,
            &m.name,
            format!("hired {}", m.name),
        )
        .await;
        // 67 §6.5: the hire task was the approval; close it.
        if let Some(id) = approval {
            close_hire_task(&m.name, id, "approved").await;
        }
        Ok(())
    }
}

impl Message<RemoveAgent> for Roster {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: RemoveAgent,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        AgentName::new(&m.name)?;
        if m.name == AgentName::DEFAULT {
            return Err("theuth is the built-in default agent and cannot be removed".into());
        }
        if !self.dir.join(format!("{}.md", m.name)).is_file() {
            return Err("no such agent".into());
        }
        self.retire_memory_context(&m.name).await?;
        if let Ok(k) = main_knowledge().await {
            k.remove_bundle(&m.name)
                .await
                .map_err(|e| format!("{e:#}"))?;
        } else {
            knowledge::store::move_removed_bundle(&self.rt.data_dir, &m.name)
                .map_err(|e| format!("{e:#}"))?;
        }
        let approval = self.remove_agent(&m.name).await?;
        self.shared.remove_file(&m.name);
        self.store
            .delete_agent(&m.name)
            .await
            .map_err(|e| format!("{e:#}"))?;
        // Reconcile drops the read model, the `agents` row and the desk; the charter document goes to `.trash`.
        let _ = ctx.actor_ref().tell(Reconcile).await;
        if let Some(docs) = document::Handle::lookup() {
            let binding = document::Binding::AgentCharter(m.name.clone());
            tokio::spawn(async move {
                if let Ok(Some(doc)) = docs.actor().ask(document::Lookup { binding }).await {
                    let _ = docs.delete(doc).await;
                }
            });
        }
        tasks::activity::record(
            &self.rt,
            tasks::activity::ActivityKind::AgentRemoved,
            "user",
            &m.name,
            format!("removed {}", m.name),
        )
        .await;
        if let Some(id) = approval {
            let note = m.note.as_deref().map(str::trim).filter(|s| !s.is_empty());
            close_hire_task(
                &m.name,
                id,
                &note.map_or_else(|| "rejected".to_owned(), |n| format!("rejected: {n}")),
            )
            .await;
        }
        Ok(())
    }
}

/// 67 §6.1: the file is the charter's source of truth and its document follows it — a new or
/// changed body is imported into `agent-charter:<name>` (59 §4.4, one diff transaction) when
/// that document exists. Fire-and-forget: the roster never waits on the documents actor.
fn push_charter(old_body: Option<&str>, f: &AgentFile) {
    if old_body == Some(f.body.as_str()) {
        return;
    }
    let Some(docs) = document::Handle::lookup() else {
        return;
    };
    let (name, body) = (f.name.as_str().to_owned(), f.body.clone());
    tokio::spawn(async move {
        let binding = document::Binding::AgentCharter(name.clone());
        let Ok(Some(doc)) = docs.actor().ask(document::Lookup { binding }).await else {
            return;
        };
        if let Err(e) = docs
            .import_markdown(doc, body, document::Principal::File)
            .await
        {
            tracing::warn!(agent = %name, "charter document not updated from the file: {e}");
        }
    });
}

impl Message<document::Exported> for Roster {
    type Reply = ();

    async fn handle(&mut self, m: document::Exported, _: &mut Context<Self, Self::Reply>) {
        if let document::Binding::AgentCharter(name) = m.binding {
            self.charter_exported(&name, &m.path).await;
        }
    }
}

impl Roster {
    /// The other direction: the charter document's export (`documents.export_quiet_secs` after the
    /// last edit) becomes the file's body under its front matter. A name without a file (the Hire
    /// wizard's draft, `theuth`) has nothing to write yet; an empty export would make the file
    /// invalid (`empty charter`) and is ignored. Answers whether the file was rewritten.
    async fn charter_exported(&self, name: &str, path: &std::path::Path) -> bool {
        let Some(mut f) = self.shared.file(name).filter(|f| !f.name.is_default()) else {
            return false;
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return false;
        };
        let body = text.trim();
        if body.is_empty() || body == f.body {
            return false;
        }
        f.body = body.to_owned();
        match self.write_text(f.name.as_str(), &file::render(&f)).await {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(agent = %name, "charter export not written to the file: {e}");
                false
            }
        }
    }
}

impl Roster {
    /// Delete the file and any proposal row; answers the proposal's approval id.
    async fn remove_agent(&self, name: &str) -> Result<Option<String>, String> {
        if name == AgentName::DEFAULT {
            return Err("theuth is the built-in default agent and cannot be removed".into());
        }
        std::fs::remove_file(self.dir.join(format!("{name}.md")))
            .map_err(|_| "no such agent".to_owned())?;
        self.store
            .delete_proposal(name)
            .await
            .map_err(|e| e.to_string())
    }
}

/// Comment `text` on a hire task and cancel it, as the user. Best effort — a
/// pre-task uuid or a down tasks plugin just logs.
async fn close_hire_task(agent: &str, id: String, text: &str) {
    let Some(t) = tasks::actor() else { return };
    let id = tasks::TaskId(id);
    let r = match t
        .ask(tasks::CommentTask {
            id: id.clone(),
            text: text.into(),
            progress: false,
            actor: "user".into(),
            session: None,
        })
        .await
    {
        Ok(()) => t
            .ask(tasks::UpdateTask {
                id,
                patch: tasks::TaskPatch {
                    state: Some(tasks::TaskState::Cancelled),
                    ..Default::default()
                },
                actor: "user".into(),
                session: None,
            })
            .await
            .map(|_| ())
            .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    if let Err(e) = r {
        tracing::debug!(agent, "hire task not closed: {e}");
    }
}

impl Message<ProposeAgent> for Roster {
    type Reply = Result<String, String>;

    async fn handle(
        &mut self,
        m: ProposeAgent,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let mut f = m.file;
        if f.name.is_default() {
            return Err("theuth is reserved".into());
        }
        if self.shared.files().contains_key(f.name.as_str()) {
            return Err(format!(
                "agent {} exists; pick another name or create a task for it",
                f.name
            ));
        }
        let old = self.shared.file(f.name.as_str());
        f.reports_to = self.shared.validate_reports_to(
            f.name.as_str(),
            &f.reports_to,
            old.as_ref().map(|o| o.reports_to.as_str()),
        )?;
        f.paused = true;
        f.proposed_by = Some(m.proposed_by.clone());
        f.environments = file::normalize_environments(f.environments);
        f.roles = file::validate_roles(f.roles)?;
        validate_approved_environments(&f.environments).await?;
        // 194 R1: the same `memory_effort` rules as `PutAgent` (a new file).
        settle_memory_effort(&mut f, None).await?;
        file::parse(f.name.as_str(), &file::render(&f))?;
        self.write_file(&f).await?;
        // 67 §6.5: the hire task, owned by the proposer's manager, is the
        // approval; without the tasks plugin a bare uuid stands in.
        let proposer = m
            .proposed_by
            .strip_prefix("agent:")
            .unwrap_or(&m.proposed_by);
        let manager = if proposer == "user" {
            tasks::Owner::User
        } else {
            self.manager_owner(proposer)
        };
        let approval_id = match self
            .file_task(
                proposals::hire_task(&f, &m.proposed_by, manager),
                &m.proposed_by,
            )
            .await
        {
            Some(id) => id.0,
            None => {
                tracing::warn!(agent = %f.name, "hire task not filed; approval id is a bare uuid");
                uuid::Uuid::now_v7().to_string()
            }
        };
        self.store
            .insert_proposal(f.name.as_str(), &m.proposed_by, &approval_id, now_ms())
            .await
            .map_err(|e| e.to_string())?;
        let _ = ctx.actor_ref().tell(Reconcile).await;
        tasks::activity::record(
            &self.rt,
            tasks::activity::ActivityKind::AgentProposed,
            &m.proposed_by,
            f.name.as_str(),
            format!("proposed hiring {} ({})", f.name, f.title),
        )
        .await;
        Ok(approval_id)
    }
}

/// The roster's read model as other plugins see it: [`tasks::DeskRouter`]
/// (67 §6.2, §7.3) and [`::tools::McpAccess`] (67 §6.3). Registered with the
/// tasks actor and the tool registry by the plugin.
pub struct Desks(pub Arc<Shared>);

#[async_trait::async_trait]
impl tasks::DeskRouter for Desks {
    fn desk_for(&self, agent: &str) -> Option<String> {
        self.0.desk(agent).map(|s| s.to_string())
    }

    fn tools_of(&self, agent: &str) -> Option<String> {
        self.0.file(agent)?.tools
    }

    /// 243 D6: graph roles declared by `agent` (or `roster.theuth.roles` for `theuth`).
    fn roles_of(&self, agent: &str) -> Vec<String> {
        self.0.file(agent).map(|f| f.roles).unwrap_or_default()
    }

    async fn pin_of(&self, agent: &str) -> Result<Option<tasks::place::Pin>, String> {
        let runs_in = self.0.file(agent).map(|f| f.runs_in).unwrap_or_default();
        pin::resolve(agent, &runs_in).await
    }

    async fn deliver(
        &self,
        agent: &str,
        wake: &tasks::Wake,
        task: Option<&tasks::Task>,
    ) -> anyhow::Result<()> {
        self.deliver_routed(agent, wake, task).await.map(|_| ())
    }

    /// 238 D8: deliver `wake` and return the concrete session id that accepted it
    /// (forked stream, checked-out holder, or desk session).
    async fn deliver_routed(
        &self,
        agent: &str,
        wake: &tasks::Wake,
        task: Option<&tasks::Task>,
    ) -> anyhow::Result<Option<String>> {
        self.deliver_with_comments(agent, wake, task, &[]).await
    }

    async fn deliver_with_comments(
        &self,
        agent: &str,
        wake: &tasks::Wake,
        task: Option<&tasks::Task>,
        comments: &[tasks::WakeComment],
    ) -> anyhow::Result<Option<String>> {
        let roster = actor().ok_or_else(|| anyhow::anyhow!("roster is not running"))?;
        roster
            .ask(DeliverWake {
                agent: agent.to_owned(),
                wake: wake.clone(),
                task: task.cloned(),
                comments: comments.to_vec(),
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    /// 238 D7/S7: maximum concurrent streams for `agent` (`1` unless the desk
    /// runs in `MemoryMode::Log` and `streams > 1`).
    fn streams_cap(&self, agent: &str) -> usize {
        let Some(f) = self.0.file(agent) else {
            return 1;
        };
        if f.streams <= 1 {
            return 1;
        }
        let mode = self.0.desk_memory(agent).or(f.memory);
        if mode == Some(agent::MemoryMode::Log) {
            usize::from(f.streams)
        } else {
            1
        }
    }

    /// 238 D8: canonical desk session id for a live stream session (used to
    /// attribute cross-task `write_budget` to the desk).
    fn desk_of_session(&self, session: &str) -> Option<String> {
        let id: runtime::SessionId = session.parse().ok()?;
        self.0.stream_meta(id).map(|m| m.desk.to_string())
    }

    /// The file's `reports_to`; `user` (the top of the line) is `None`.
    fn manager_of(&self, agent: &str) -> Option<String> {
        self.0
            .file(agent)
            .map(|f| f.reports_to)
            .filter(|m| m != "user")
    }

    fn agent_for(&self, session: &str) -> Option<String> {
        session.parse().ok().and_then(|s| self.0.agent_of(s))
    }

    async fn is_owner_chat(&self, session: &str) -> Option<bool> {
        // Any session the roster knows as an agent desk/stream/subagent is never an owner chat;
        // otherwise defer to the live `agent::Agents` actor (`agent::IsOwnerChat`).
        session
            .parse()
            .ok()
            .and_then(|s| self.0.agent_of(s))
            .map(|_| false)
    }

    /// Every valid file's name, then `theuth`.
    fn agents(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .0
            .files()
            .into_iter()
            .filter_map(|(n, p)| p.ok().map(|_| n))
            .collect();
        v.push(AgentName::DEFAULT.to_owned());
        v
    }

    fn has_agent(&self, agent: &str) -> Option<bool> {
        if agent == AgentName::DEFAULT {
            return Some(true);
        }
        match self.0.files().get(agent) {
            Some(Ok(_)) => Some(true),
            Some(Err(_)) => None,
            None => Some(false),
        }
    }

    /// 179 D3: the file's `paused:`, or an un-paused desk still finishing
    /// the turn its pause suspended.
    fn is_paused(&self, agent: &str) -> bool {
        self.0.is_paused(agent)
    }

    /// 182 D8: the replicated per-engine agent list (no actor: tasks asks
    /// this inside its handlers, and the roster asks tasks in its own).
    async fn engines_with(&self, agent: &str) -> Vec<String> {
        let Some(store) = self.0.store.get() else {
            return Vec::new();
        };
        match store.engines_with(agent).await {
            Ok(mut v) => {
                v.retain(|e| known_engine(e));
                v
            }
            Err(e) => {
                tracing::warn!(agent, "engine_agents not read: {e:#}");
                Vec::new()
            }
        }
    }
}

/// 67 §6.3: an MCP tool is offered to a session only when the agent it works
/// for lists the server (or `server.tool`); `theuth` and sessions of no agent
/// see everything. Descendants are the agent's too ([`Shared::inherit`]).
#[async_trait::async_trait]
impl ::tools::McpAccess for Desks {
    fn allows(&self, session: runtime::SessionId, server: &str, tool: &str) -> bool {
        self.0
            .agent_of(session)
            .and_then(|a| self.0.file(&a))
            .is_none_or(|f| desk::mcp_visible(&f, server, tool))
    }

    async fn grant(&self, session: runtime::SessionId, server: &str) -> Result<(), String> {
        let Some(agent) = self.0.agent_of(session).filter(|a| a != AgentName::DEFAULT) else {
            return Ok(());
        };
        if self
            .0
            .file(&agent)
            .is_none_or(|f| f.mcp.is_none_or(|list| list.iter().any(|s| s == server)))
        {
            return Ok(());
        }
        actor()
            .ok_or("roster is not running")?
            .ask(GrantMcp {
                agent,
                server: server.to_owned(),
            })
            .await
            .map_err(|e| e.to_string())
    }
}

/// 70 DESK-PROTOCOL: who a session speaks as. A desk session leads its system
/// prompt with the agent's identity ([`desk::identity`]: charter, capabilities,
/// journal, manual) in place of theuth's persona and `prompt.md`; a session a
/// desk spawned works *for* the agent ([`desk::child_identity`], naming the
/// task the desk has checked out). The user's own sessions get `None`. The
/// desk is found through the lineage (a child's root), so no spawn event has
/// to arrive first. `theuth`'s charter is `prompt.md` with its root-only spans cut.
pub struct Identities {
    shared: Arc<Shared>,
    data_dir: PathBuf,
    max_rounds: u32,
}

/// How long [`Identities::identity`] waits on the tasks actor. The agent
/// actor asks this from its `Identity` handler; the tasks actor's own asks
/// into the agent actor run off its mailbox, so an answer is normally
/// immediate — the bound keeps a regression from freezing every turn start.
const IDENTITY_TASKS_TIMEOUT: Duration = Duration::from_secs(2);

impl Identities {
    /// [`desk::identity`] plus the who's-who of the other active agents with their addresses
    /// ([`desk::directory`]) — on every desk turn, streams included, not only assigned wakes.
    fn desk_identity(
        &self,
        f: &AgentFile,
        journal: Option<&str>,
        stamp: Option<desk::JournalStamp>,
    ) -> String {
        let files: Vec<AgentFile> = self
            .shared
            .files()
            .into_values()
            .filter_map(Result::ok)
            .collect();
        desk::identity_with_directory(
            f,
            journal,
            stamp,
            self.max_rounds,
            files.iter(),
            &self.shared.desks(),
        )
    }
}

#[async_trait::async_trait]
impl agent::IdentitySource for Identities {
    async fn identity(&self, lineage: &[runtime::SessionId]) -> Option<String> {
        let first = *lineage.first()?;
        // 238 D9: a parallel stream keeps the desk's exact identity unchanged so the
        // system prompt prefix stays byte-identical to stream 0 (prompt-cache hit); the
        // `<stream>` notice is prepended to the stream's first input instead.
        if let Some(meta) = self.shared.stream_meta(first) {
            let mut f = self.shared.file(&meta.agent)?;
            if f.name.is_default() {
                f.body = agent::frame::root_only(&f.body, false);
            }
            let journal = desk::read_journal(&self.data_dir, &meta.agent);
            let stamp = desk::journal_stamp(&self.data_dir, &meta.agent);
            return Some(self.desk_identity(&f, journal.as_deref(), stamp));
        }
        let agent = lineage.iter().find_map(|s| self.shared.agent_of(*s))?;
        let mut f = self.shared.file(&agent)?;
        if f.name.is_default() {
            f.body = agent::frame::root_only(&f.body, false);
        }
        if lineage.len() == 1 {
            let journal = desk::read_journal(&self.data_dir, &agent);
            let stamp = desk::journal_stamp(&self.data_dir, &agent);
            return Some(self.desk_identity(&f, journal.as_deref(), stamp));
        }
        // 238 D9: an ordinary subagent spawned by either `s0` or `sN` looks up
        // the `Doing` task checked out by its immediate parent first, falling back to root.
        let parent = lineage.get(1).map(|s| s.to_string());
        let desk = lineage.last().map(|s| s.to_string());
        let task = match tasks::actor() {
            Some(t) => {
                let asked = t.ask(tasks::ListTasks(tasks::TaskFilter {
                    owner: Some(f.name.peer()),
                    state: Some(vec![tasks::TaskState::Doing]),
                    ..Default::default()
                }));
                match tokio::time::timeout(IDENTITY_TASKS_TIMEOUT, asked).await {
                    Ok(r) => r.ok(),
                    Err(_) => {
                        static WARNED: std::sync::Once = std::sync::Once::new();
                        WARNED.call_once(|| {
                            tracing::warn!(
                                agent = %agent,
                                "tasks did not answer ListTasks in {IDENTITY_TASKS_TIMEOUT:?}; \
                                 child identity without its task"
                            )
                        });
                        None
                    }
                }
                .and_then(|v| {
                    v.iter()
                        .find(|t| {
                            t.checkout
                                .as_ref()
                                .is_some_and(|c| Some(&c.session) == parent.as_ref())
                        })
                        .or_else(|| {
                            v.iter().find(|t| {
                                t.checkout
                                    .as_ref()
                                    .is_some_and(|c| Some(&c.session) == desk.as_ref())
                            })
                        })
                        .cloned()
                })
            }
            None => None,
        };
        Some(desk::child_identity(&f, task.as_ref()))
    }

    async fn inbox(&self, agent: &str) -> Option<agent::InboxPersona> {
        let f = self.shared.file(agent)?;
        Some(agent::InboxPersona {
            // theuth's inbox keeps theuth's default persona.
            identity: (!f.name.is_default()).then(|| desk::inbox_identity(&f)),
            model: f.model.clone(),
            tools: f
                .tools
                .as_deref()
                .and_then(|t| t.parse::<::tools::Risk>().ok()),
        })
    }

    fn desk_suggestions(&self, agent: &str) -> bool {
        self.shared.file(agent).is_some_and(|f| f.suggestions)
    }

    fn rostered(&self, agent: &str) -> bool {
        self.shared.file(agent).is_some()
    }
}

/// 238 Round-3 fix B: format a stream close summary as
/// `<task title> → <final state>` plus a one-line outcome when available.
fn format_stream_close_summary(title_or_id: &str, state: &str, outcome: Option<&str>) -> String {
    let single = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = agent::streams::cap_chars(&single(title_or_id), 100);
    let base = format!("{title} → {state}");
    match outcome.map(single).filter(|o| !o.is_empty()) {
        Some(o) => format!("{base}: {}", agent::streams::cap_chars(&o, 160)),
        None => base,
    }
}

/// 67 §9: a session of agent X reads and writes knowledge as `agent:X`, with
/// X's reporting line (up and down) for `team` items. The user's sessions
/// and `theuth`'s carry no scope and see everything.
#[async_trait::async_trait]
impl knowledge::Scoper for Desks {
    async fn bundle_for(&self, session: runtime::SessionId) -> Result<Option<String>, String> {
        let store = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let agents = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
                    .ok()
                    .flatten();
                if let Some(agents) = agents
                    && let Ok(store) = agents.ask(agent::DurableStore).await
                {
                    break store;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .map_err(|_| "session identity service unavailable")?;
        let (identity, desk) = store
            .memory_identity(session)
            .await
            .map_err(|e| format!("{e:#}"))?;
        if let Some((name, isolated, home)) = identity {
            self.0.associate(session, &name);
            if isolated {
                if self.0.file(&name).is_none_or(|f| !f.isolated_memory) {
                    return Err(format!("bundle for {name} is parked or removed"));
                }
                if !home.is_empty() && mesh::self_id().is_none_or(|me| me != home) {
                    return Err("bundle belongs to another engine".into());
                }
                return Ok(Some(name));
            }
            if self.0.file(&name).is_some_and(|f| f.isolated_memory) {
                return Err(format!(
                    "memory mode changed for {name}; a fresh desk is required"
                ));
            }
            return Ok(None);
        }
        if let Some(name) = desk.or_else(|| self.0.agent_of(session)) {
            self.0.associate(session, &name);
            if self.0.file(&name).is_none_or(|f| f.isolated_memory) {
                return Err(format!("identity not ready for agent {name}"));
            }
        }
        Ok(None)
    }

    fn scope_for(&self, session: runtime::SessionId) -> Option<knowledge::AgentScope> {
        let agent = self.0.agent_of(session)?;
        if agent == AgentName::DEFAULT {
            return None;
        }
        Some(knowledge::AgentScope {
            owner: format!("agent:{agent}"),
            line: self
                .0
                .line(&agent)
                .into_iter()
                .map(|n| if n == "user" { n } else { format!("agent:{n}") })
                .collect(),
        })
    }
}

/// Declare wire contracts before starting producers.
pub async fn declare_wire(rt: &runtime::Runtime) -> anyhow::Result<()> {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<attention::AttentionChanged>()
        .await
}

/// The plugin: reads `roster`, creates `agents/`, opens the store, spawns
/// [`Roster`] as [`ROSTER_ACTOR`], watches the directory, registers
/// [`Desks`] with the tasks actor and the two tools with the registry once
/// each is up.
pub struct RosterPlugin;

#[async_trait::async_trait]
impl runtime::Plugin for RosterPlugin {
    fn name(&self) -> &'static str {
        "roster"
    }

    async fn declare_wire(&mut self, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;
        let cfg: RosterConfig = rt.section("roster").unwrap_or_else(|e| {
            tracing::debug!("no [roster] config section, using defaults: {e}");
            RosterConfig::default()
        });
        let dir = rt.data_dir.join(file::DIR);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!("roster unavailable: {}: {e}", dir.display());
            return Ok(());
        }
        let store = match store::Store::open(&rt.data_dir.join(DB)).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("roster unavailable: {e:#}");
                return Ok(());
            }
        };
        // 67 §5.1: `agents` and `budget` replicate, 79 §6.6: `handoffs` too,
        // 182 D8: `engine_agents` (every engine's roster); local only without the plugin.
        // 254 P5: the start does not wait for the reconciliation; remote changes park until it is done.
        let replica_handle = match replica::attach_deferred(
            store.pool(),
            &["agents", "budget", "handoffs", "engine_agents"],
        )
        .await
        {
            Ok(h) => {
                tracing::info!("roster: agents, budget, handoffs and engine_agents replicate");
                Some(h)
            }
            Err(e) => {
                tracing::debug!("roster: local only ({e})");
                None
            }
        };
        let attention_store = store.clone();
        let shared = Arc::new(Shared::default());
        let _ = shared.store.set(store.clone());
        let max_rounds = cfg.max_rounds;
        let health_cfg = cfg.team_health.clone();
        let roster_loaded = Roster::load(rt.clone(), cfg, dir.clone(), store, shared.clone()).await;
        let limits_tracker = roster_loaded.limits.clone();
        let health_tracker = roster_loaded.health.clone();
        let actor = Roster::spawn_with_mailbox(roster_loaded, runtime::subscriber_mailbox());
        actor.register(ROSTER_ACTOR)?;
        // 254 P5: `load` read the mirror before the replicated tables settled.
        if let Some(h) = replica_handle.clone() {
            let me = actor.clone();
            tokio::spawn(async move {
                h.settled().await;
                let _ = me.tell(ReplicaSettled).await;
            });
        }
        match attention::Attention::start(rt, &attention_store).await {
            Ok(attn) => {
                let sink = Arc::new(attention::UnpinnedRoutineSink::new(attn.downgrade()));
                let _ = attn.tell(attention::RegisterSource(sink.clone())).await;
                let rt2 = rt.clone();
                tokio::spawn(async move {
                    if let Some(sched) = rt2
                        .lookup_when::<schedule::Schedule>(schedule::SCHEDULE_ACTOR)
                        .await
                    {
                        let _ = sched.ask(schedule::RegisterAttentionSink(sink)).await;
                    }
                });
            }
            Err(e) => tracing::warn!("attention inbox not started: {e:#}"),
        }
        rt.subscribe::<Roster, agent::AgentEvent>(&actor).await;
        rt.subscribe::<Roster, ::tools::ReminderEvent>(&actor).await;
        // The charter document's exports become the file's body.
        rt.subscribe::<Roster, document::Exported>(&actor).await;
        // 67 §4.4: desks and dispatch follow the lease; self id once the mesh is up.
        rt.subscribe::<Roster, mesh::MeshEvent>(&actor).await;
        // 79 §4.9: a VM that takes work again unblocks the tasks pinned to it.
        rt.subscribe::<Roster, sandbox::SandboxEvent>(&actor).await;
        // 137 §11.3: `default_desk` and per-kind defaults follow Settings › Context live.
        rt.subscribe::<Roster, agent::EndlessConfigChanged>(&actor)
            .await;
        rt.subscribe::<Roster, agent::MemoryDefaultsChanged>(&actor)
            .await;
        rt.subscribe::<Roster, agent::LogConfigChanged>(&actor)
            .await;
        // 245: repoint `desks[name].session` when `RestartWithProfiles` replaces a desk session.
        rt.subscribe::<Roster, agent::DeskSessionRestarted>(&actor)
            .await;
        let me = actor.clone();
        let rt2 = rt.clone();
        tokio::spawn(async move {
            if let Some(mesh) = rt2.lookup_when::<mesh::Mesh>(mesh::MESH_ACTOR).await
                && let Ok(lease) = mesh.ask(mesh::Lease).await
            {
                let _ = me.tell(SetSelf(lease.self_id.0)).await;
            }
        });
        // 182 M2a: lift the boot holds and open the desks once the first sync is
        // done and the tasks actor is up (it answers whether a held turn's task
        // moved; up to 10 s — without the tasks plugin nothing moved).
        let me = actor.clone();
        let stop = rt.shutdown.clone();
        tokio::spawn(async move {
            let mut tasks_wait = 10;
            while !mesh::synced() || (tasks::actor().is_none() && tasks_wait > 0) {
                if mesh::synced() {
                    tasks_wait -= 1;
                }
                tokio::select! {
                    () = stop.cancelled() => return,
                    () = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
            }
            let _ = me.tell(Synced).await;
        });
        // 182 M1: every engine's roster rows reach a peer that attached
        // `engine_agents` late (a staggered upgrade).
        if let Some(handle) = replica_handle {
            mesh::reannounce_on_connect(rt, handle, "engine_agents", "id <> ?", None);
        }
        let me = actor.clone();
        let rt2 = rt.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = rt2.shutdown.cancelled() => break,
                    () = tokio::time::sleep(TICK) => {}
                }
                if me.tell(Tick).await.is_err() {
                    break;
                }
            }
        });

        // Watcher: the schedule crate's idiom (34 §2.3).
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if res.is_ok() {
                let _ = tx.send(());
            }
        })
        .and_then(|mut w| {
            w.watch(&dir, notify::RecursiveMode::NonRecursive)
                .map(|()| w)
        });
        match watcher {
            Ok(watcher) => {
                let me = actor.clone();
                tokio::spawn(async move {
                    let _watcher = watcher;
                    while rx.recv().await.is_some() {
                        // ponytail: fixed 300ms debounce; editors save in bursts.
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        while rx.try_recv().is_ok() {}
                        if me.tell(Reconcile).await.is_err() {
                            break;
                        }
                    }
                });
            }
            Err(e) => tracing::warn!("agents directory not watched: {e}; edits need a restart"),
        }

        let rt2 = rt.clone();
        let desks = shared.clone();
        let me = actor.clone();
        tokio::spawn(async move {
            if let Some(t) = rt2.lookup_when::<tasks::Tasks>(tasks::TASKS_ACTOR).await {
                let _ = t
                    .ask(tasks::RegisterDeskRouter(Arc::new(Desks(desks))))
                    .await;
                let _ = me.tell(TasksUp).await;
            }
        });
        let rt2 = rt.clone();
        let identities = Identities {
            shared: shared.clone(),
            data_dir: rt.data_dir.clone(),
            max_rounds,
        };
        let limit_gate = limits::RosterLimitGate::new(shared.clone(), limits_tracker)
            .with_health(health_tracker, health_cfg);
        tokio::spawn(async move {
            if let Some(a) = rt2.lookup_when::<agent::Agents>(agent::AGENT_ACTOR).await {
                let _ = a
                    .ask(agent::InstallIdentitySource(Arc::new(identities)))
                    .await;
                let _ = a.ask(agent::InstallLimitGate(Arc::new(limit_gate))).await;
            }
        });
        let rt2 = rt.clone();
        let scoper = shared.clone();
        tokio::spawn(async move {
            if let Some(k) = rt2
                .lookup_when::<knowledge::KnowledgeActor>(knowledge::KNOWLEDGE_ACTOR)
                .await
            {
                let _ = k
                    .ask(knowledge::RegisterScoper(Arc::new(Desks(scoper))))
                    .await;
            }
        });
        let rt2 = rt.clone();
        let handoff_tool = handoff::DesktopHandoffTool {
            pool: attention_store.pool().clone(),
            shared: shared.clone(),
            timeout: handoff::timeout(rt),
        };
        tokio::spawn(async move {
            if let Some(reg) = rt2
                .lookup_when::<::tools::ToolRegistry>(::tools::REGISTRY_ACTOR)
                .await
            {
                // 67 §6.3: the allowlist consult, then the tools and the hiring prompt block.
                let _ = reg
                    .ask(::tools::InstallMcpAccess(Arc::new(Desks(shared.clone()))))
                    .await;
                tools::register(&reg, shared).await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(
                        profile_draft::ProfileDraftTool::new(rt2.clone()),
                    )))
                    .await;
                // 79 §6.6: on every engine, VM or not.
                let _ = reg.ask(::tools::RegisterTool(Arc::new(handoff_tool))).await;
                let _ = reg
                    .ask(::tools::RegisterPrompt {
                        plugin: "roster",
                        text: tools::PROMPT.into(),
                    })
                    .await;
            }
        });
        Ok(())
    }
}

/// The roster actor; `None` before the plugin started or when its store failed.
pub fn actor() -> Option<ActorRef<Roster>> {
    ActorRef::<Roster>::lookup(ROSTER_ACTOR).ok().flatten()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    mod agent_environments;
    mod agent_limits;
    mod desk_roster_edits;
    mod guardrails;
    mod mcp_live;
    mod profile_draft;
    mod team_health;

    #[test]
    fn isolated_memory_refuses_legacy_parks_resumes_and_removes_without_main_fallback() {
        with_engine_lock(async {
            use runtime::Plugin;
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR, knowledge::KNOWLEDGE_ACTOR]);
            let data = tmp("isolated-lifecycle");
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            Box::new(knowledge::KnowledgePlugin)
                .start(&rt)
                .await
                .unwrap();
            let knowledge = main_knowledge().await.unwrap();
            let r = roster_on(rt.clone(), &data).await;
            knowledge.set_scoper(Arc::new(Desks(r.shared.clone())));
            let actor = Roster::spawn(r);
            let legacy = file::parse("legacy", "Legacy.").unwrap();
            actor.ask(PutAgent(legacy.clone())).await.unwrap();
            let desk = actor.ask(OpenDesk("legacy".into())).await.unwrap();
            knowledge
                .for_session(desk)
                .await
                .unwrap()
                .put_for(
                    knowledge::Put {
                        id: "facts/legacy".into(),
                        type_: "fact".into(),
                        title: "Legacy".into(),
                        body: "legacy body".into(),
                        ..Default::default()
                    },
                    knowledge::Source::Model,
                    Some(desk),
                )
                .await
                .unwrap();
            let mut enabled = legacy;
            enabled.isolated_memory = true;
            let e = actor.ask(PutAgent(enabled)).await.unwrap_err();
            let kameo::error::SendError::HandlerError(e) = e else {
                panic!("unexpected error")
            };
            assert_eq!(
                e,
                "isolated_memory: legacy already has 1 notes in the main memory; hire a new agent with isolated memory instead (moving existing notes is not supported yet)"
            );
            let mut f = file::parse("ops", "---\nisolated_memory: true\n---\nOps.").unwrap();
            actor.ask(PutAgent(f.clone())).await.unwrap();
            let isolated = actor.ask(OpenDesk("ops".into())).await.unwrap();
            let own = knowledge.for_session(isolated).await.unwrap();
            own.put(
                knowledge::Put {
                    id: "facts/secret".into(),
                    type_: "fact".into(),
                    title: "Secret".into(),
                    body: "isolated body".into(),
                    ..Default::default()
                },
                knowledge::Source::Model,
            )
            .await
            .unwrap();
            assert!(
                actor
                    .ask(ListAgents)
                    .await
                    .unwrap()
                    .iter()
                    .find(|a| a.file.name.as_str() == "ops")
                    .unwrap()
                    .isolated_memory
            );
            f.isolated_memory = false;
            actor.ask(PutAgent(f.clone())).await.unwrap();
            assert!(knowledge.for_session(isolated).await.is_err());
            let plain = actor.ask(OpenDesk("ops".into())).await.unwrap();
            assert_ne!(plain, isolated);
            assert!(!knowledge.for_session(plain).await.unwrap().is_isolated());
            assert!(
                data.join("agent-memory/ops/knowledge/facts/secret.md")
                    .is_file()
            );
            f.isolated_memory = true;
            actor.ask(PutAgent(f)).await.unwrap();
            let resumed = actor.ask(OpenDesk("ops".into())).await.unwrap();
            assert_eq!(
                knowledge
                    .for_session(resumed)
                    .await
                    .unwrap()
                    .get("facts/secret")
                    .await
                    .unwrap()
                    .meta
                    .owner,
                "agent:ops"
            );
            actor
                .ask(RemoveAgent {
                    name: "ops".into(),
                    note: None,
                })
                .await
                .unwrap();
            assert!(!data.join("agent-memory/ops").exists());
            assert!(
                std::fs::read_dir(data.join("agent-memory/.removed"))
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path()
                    .join("knowledge/facts/secret.md")
                    .is_file()
            );
            rt.shutdown.cancel();
            actor.kill();
            agents.kill();
            if let Ok(Some(k)) =
                ActorRef::<knowledge::KnowledgeActor>::lookup(knowledge::KNOWLEDGE_ACTOR)
            {
                k.kill();
            }
            let _ = std::fs::remove_dir_all(data);
        });
    }

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "roster-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::now_v7()
        ));
        std::fs::create_dir_all(dir.join(file::DIR)).unwrap();
        dir
    }

    async fn roster(data_dir: &std::path::Path) -> Roster {
        let rt = Runtime::new(figment::Figment::new(), data_dir.to_path_buf());
        roster_on(rt, data_dir).await
    }

    /// A `Roster` over `data_dir` on a caller's runtime (shared with a test
    /// engine, so events route between them).
    async fn roster_on(rt: Runtime, data_dir: &std::path::Path) -> Roster {
        let store = store::Store::open(&data_dir.join(DB)).await.unwrap();
        Roster::load(
            rt,
            RosterConfig::default(),
            data_dir.join(file::DIR),
            store,
            Arc::new(Shared::default()),
        )
        .await
    }

    /// Held by tests that register process-global kameo actors (`AGENT_ACTOR`,
    /// `ATTENTION_ACTOR`, `TASKS_ACTOR`, `ROSTER_ACTOR`, etc.) and by every
    /// test whose assertions depend on there being none (the agent crate's
    /// `REGISTRY_TEST_LOCK` pattern).
    static AGENT_RIG: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Run `body` under [`AGENT_RIG`]: the lock is taken before the runtime
    /// is built and released after it is dropped, so a registered engine is
    /// dead before the next gated test looks the name up.
    pub(crate) fn with_engine_lock<F: Future>(body: F) -> F::Output {
        let _lock = AGENT_RIG.lock().unwrap_or_else(|p| p.into_inner());
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(body)
    }

    /// Drop guard that unregisters process-global kameo actor names on both
    /// normal exit and unwind/panic, preventing leaked registrations from
    /// poisoning subsequent tests in the same test binary.
    pub(crate) struct RegistryGuard(&'static [&'static str]);

    impl RegistryGuard {
        pub(crate) fn new(names: &'static [&'static str]) -> Self {
            Self(names)
        }
    }

    impl Drop for RegistryGuard {
        fn drop(&mut self) {
            unregister(self.0);
        }
    }

    /// Poll `ok` (every 50 ms, up to 10 s) until it holds; events ride the
    /// runtime bus asynchronously.
    async fn eventually(what: &str, mut ok: impl AsyncFnMut() -> bool) {
        for _ in 0..200 {
            if ok().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{what}: not within 10s");
    }

    /// The who's-who rides the identity every desk turn starts from (not only assigned
    /// wakes), a parallel stream's included: other active agents with their addresses.
    #[tokio::test]
    async fn desk_identity_carries_address_list_on_every_turn() {
        use agent::IdentitySource as _;
        let data = tmp("identity-addresses");
        let shared = Arc::new(desk::Shared::default());
        for (name, text) in [
            ("ops", "---\ntitle: Operations\n---\nO."),
            (
                "karol",
                "---\ntitle: Infrastructure\ncapabilities: k8s\n---\nK.",
            ),
            ("idle", "I."),
            ("mkt", "---\npaused: true\n---\nM."),
        ] {
            shared.set_file(name, file::parse(name, text));
        }
        let (ops, karol, stream) = (
            runtime::SessionId::new(),
            runtime::SessionId::new(),
            runtime::SessionId::new(),
        );
        shared.set_desk("ops", ops);
        shared.set_desk("karol", karol);
        shared.register_stream(stream, ops, "s1", "ops");
        let identities = Identities {
            shared,
            data_dir: data.clone(),
            max_rounds: 3,
        };
        desk::write_journal(&data, "ops", "## Done\n- shipped", 8192).expect("journal");
        let text = identities.identity(&[ops]).await.expect("desk identity");
        // The merged identity carries the dated journal AND the address list together.
        let (journal_at, agents_at) = (text.find("<journal updated=\""), text.find("<agents>"));
        assert!(
            journal_at.is_some() && agents_at.is_some() && journal_at < agents_at,
            "stamped journal precedes the agents block: {text}"
        );
        assert!(
            !text.contains("stale="),
            "a fresh journal is not stale: {text}"
        );
        assert!(
            text.contains(&format!(
                "- karol (Infrastructure): agent:karol · session:{karol}"
            )),
            "{text}"
        );
        assert!(text.contains("- idle (idle): agent:idle\n"), "{text}");
        assert!(
            !text.contains("- ops") && !text.contains("mkt"),
            "never me, never paused: {text}"
        );
        assert!(!text.contains("k8s, "), "no capabilities paragraph: {text}");
        let streamed = identities.identity(&[stream, ops]).await.expect("stream");
        assert_eq!(text, streamed, "a stream keeps the desk's exact identity");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn scan_valid_invalid_and_theuth() {
        let data = tmp("scan");
        let dir = data.join(file::DIR);
        std::fs::write(
            dir.join("ops.md"),
            "---\ntitle: Ops\ntools: mutating\n---\nYou are Ops.\n",
        )
        .unwrap();
        std::fs::write(dir.join("bad.md"), "---\ncomputer: build-A\n---\nNope.\n").unwrap();
        std::fs::write(dir.join("Bad Name.md"), "charter\n").unwrap();
        std::fs::write(data.join("prompt.md"), "Standing instructions.\n").unwrap();
        let r = roster(&data).await;

        let files = r.shared.files();
        assert_eq!(files.len(), 2);
        assert_eq!(files["ops"].as_ref().unwrap().title, "Ops");
        assert!(
            files["bad"]
                .as_ref()
                .unwrap_err()
                .starts_with("front matter")
        );
        assert_eq!(
            r.store.agent_names().await.unwrap(),
            ["ops"],
            "only valid files are mirrored"
        );

        let t = r.shared.file("theuth").unwrap();
        assert_eq!(t.body, "Standing instructions.");
        assert_eq!(t.reports_to, "user");
        assert_eq!(t.tools.as_deref(), Some("destructive"));
        assert!(r.shared.file("nobody").is_none());
        let _ = std::fs::remove_dir_all(&data);
    }

    /// 148 E3: `roster.theuth_model` is set and cleared live, persisted to
    /// config.yaml (an empty value reads back as `None`), and reaches the
    /// synthesised file that `ListAgents` / `GetAgent` answer with. PutAgent
    /// still refuses theuth: the model has one setter.
    #[tokio::test]
    async fn theuth_model_is_live_persisted_and_listed() {
        let data = tmp("theuth-model");
        let read = |data: &std::path::Path| -> RosterConfig {
            use figment::providers::Format;
            figment::Figment::new()
                .merge(figment::providers::Yaml::file(data.join("config.yaml")))
                .extract_inner("roster")
                .unwrap()
        };
        let mut r = roster(&data).await;
        assert!(r.shared.theuth().unwrap().model.is_none());
        r.set_theuth_model(Some("testvis/eyes".into())).await;
        assert_eq!(r.cfg.theuth_model.as_deref(), Some("testvis/eyes"));
        assert_eq!(read(&data).theuth_model.as_deref(), Some("testvis/eyes"));
        let actor = Roster::spawn(r);
        let listed = actor.ask(ListAgents).await.unwrap();
        assert!(listed[0].file.name.is_default());
        assert_eq!(listed[0].file.model.as_deref(), Some("testvis/eyes"));
        assert_eq!(
            actor
                .ask(GetAgent("theuth".into()))
                .await
                .unwrap()
                .model
                .as_deref(),
            Some("testvis/eyes")
        );
        // Clearing needs no catalog; the empty value reads back as None.
        assert!(
            actor
                .ask(SetTheuthModel { model: None })
                .await
                .unwrap()
                .is_none()
        );
        let yaml = std::fs::read_to_string(data.join("config.yaml")).unwrap();
        assert!(yaml.contains("theuth_model:"), "{yaml}");
        assert!(read(&data).theuth_model.is_none(), "{yaml}");
        assert!(actor.ask(TheuthModel).await.unwrap().is_none());
        assert!(actor.ask(ListAgents).await.unwrap()[0].file.model.is_none());
        let err = actor
            .ask(PutAgent(file::default_agent(&data, Some("x/y".into()))))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("built-in default agent"), "{err}");
        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    }

    /// 148 F7a: a stored `roster.theuth_model` that no longer resolves (here:
    /// no agent actor to resolve it) still answers [`TheuthModel`] as itself,
    /// so the Settings row shows the stale id, not "Same as new sessions".
    #[test]
    fn theuth_model_unresolved_shows_as_itself() {
        with_engine_lock(async {
            let data = tmp("theuth-stale");
            let mut r = roster(&data).await;
            r.set_theuth_model(Some("gone/old-model".into())).await;
            let actor = Roster::spawn(r);
            let info = actor.ask(TheuthModel).await.unwrap().unwrap();
            assert_eq!(info.id, "gone/old-model");
            assert_eq!(info.name, "gone/old-model");
            assert_eq!(info.provider, "gone");
            assert!(info.efforts.is_empty() && info.context == 0);
            assert_eq!(stale_info("bare".into()).provider, "");
            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 148 F1: `PutAgent` updates the read model as it writes, so the
    /// reconcile it queues sees no `model:` change — the handler applies the
    /// change itself (`old_model != new`). The premise, provable without an
    /// agent actor: right after the write the read model already holds the
    /// new model and a reconcile finds nothing to diff.
    #[tokio::test]
    async fn put_agent_model_change_is_in_the_read_model_before_reconcile() {
        let data = tmp("put-model");
        let mut r = roster(&data).await;
        let qa = |model: &str| {
            file::parse(
                "qa",
                &format!("---\ntitle: QA\nmodel: {model}\n---\nTest everything.\n"),
            )
            .unwrap()
        };
        r.write_file(&qa("testvis/eyes")).await.unwrap();
        r.reconcile().await;
        let old_model = r.shared.file("qa").and_then(|f| f.model);
        assert_eq!(old_model.as_deref(), Some("testvis/eyes"));
        r.write_file(&qa("testvis/blind")).await.unwrap();
        let before = r.shared.files();
        assert_eq!(
            before["qa"].as_ref().unwrap().model.as_deref(),
            Some("testvis/blind"),
            "the read model moved with the write: reconcile's diff is empty"
        );
        r.reconcile().await;
        assert_eq!(r.shared.files(), before);
        assert_ne!(old_model, r.shared.file("qa").and_then(|f| f.model));
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Collects every `AgentEvent` the bus delivers.
    #[derive(kameo::Actor)]
    struct Sink {
        tx: tokio::sync::mpsc::UnboundedSender<agent::AgentEvent>,
    }

    impl Message<agent::AgentEvent> for Sink {
        type Reply = ();

        async fn handle(&mut self, ev: agent::AgentEvent, _: &mut Context<Self, Self::Reply>) {
            let _ = self.tx.send(ev);
        }
    }

    /// `agent.model` := `model` through the Settings path.
    async fn set_default(agents: &ActorRef<agent::Agents>, model: &str) {
        agents
            .ask(agent::SetModel {
                session: None,
                model: model.to_owned(),
                manual: true,
            })
            .await
            .unwrap();
    }

    /// The model id stored on the session's row.
    async fn stored(agents: &ActorRef<agent::Agents>, session: runtime::SessionId) -> String {
        agents
            .ask(agent::SessionModel(session))
            .await
            .unwrap()
            .expect("known session")
    }

    /// The session marked as `name`'s desk.
    async fn desk_of(agents: &ActorRef<agent::Agents>, name: &str) -> Option<runtime::SessionId> {
        agents
            .ask(agent::DeskSession(name.to_owned()))
            .await
            .unwrap()
    }

    /// Publish a marker and count the `ModelChanged` events delivered before
    /// it: the bus is FIFO per subscriber, so everything published earlier
    /// has landed once the marker has. Only while no `Roster` actor is
    /// subscribed (it would follow the marker as a default).
    async fn model_changes_before_marker(
        rt: &Runtime,
        events: &mut tokio::sync::mpsc::UnboundedReceiver<agent::AgentEvent>,
    ) -> usize {
        rt.publish(agent::AgentEvent::DefaultModelChanged {
            model: "marker".into(),
        })
        .await;
        let mut n = 0;
        loop {
            match events.recv().await.unwrap() {
                agent::AgentEvent::DefaultModelChanged { model } if model == "marker" => return n,
                agent::AgentEvent::ModelChanged { .. } => n += 1,
                _ => {}
            }
        }
    }

    /// 148 F8, against a live model-less engine (`agent::spawn_test_agents`):
    /// (iii) a reopened desk is switched only when its row's model differs
    /// from the effective one (no `ModelChanged` otherwise); (i)
    /// `SetTheuthModel` re-points theuth's open desk and leaves the default
    /// alone; (v) an unresolvable configured id shows as itself and the desk
    /// follows the default; (ii) `DefaultModelChanged` follows for desks
    /// without a model and leaves a configured one alone; (iv) a `PutAgent`
    /// model change re-points the open desk at once; (v) a hired agent whose
    /// `model:` does not resolve still gets a desk, on the default.
    #[test]
    fn desks_follow_configured_and_default_models_on_a_live_engine() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let data = tmp("rig");
            // `eyes` under two providers: the bare id is ambiguous — the one
            // way a catalog resolve fails (unknown `provider/model` passes through).
            std::fs::write(
                data.join("models.json"),
                r#"{"testvis":{"id":"testvis","name":"Test Vision","models":{
                    "eyes":{"id":"eyes","name":"eyes","limit":{"context":100000,"output":4096}},
                    "blind":{"id":"blind","name":"blind","limit":{"context":100000,"output":4096}}}},
                   "othervis":{"id":"othervis","name":"Other","models":{
                    "eyes":{"id":"eyes","name":"eyes","limit":{"context":100000,"output":4096}}}}}"#,
            )
            .unwrap();
            let dir = data.join(file::DIR);
            std::fs::write(
                dir.join("fixed.md"),
                "---\nmodel: testvis/eyes\n---\nFixed.\n",
            )
            .unwrap();
            std::fs::write(dir.join("free.md"), "Free.\n").unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            // `nope` is not a keyed provider (148 R4 Z2-C); everything else is.
            let agents = agent::spawn_test_agents(rt.clone(), |ns: &str| ns != "nope")
                .await
                .unwrap();
            set_default(&agents, "testvis/blind").await;
            let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
            let sink = Sink::spawn(Sink { tx });
            rt.subscribe::<Sink, agent::AgentEvent>(&sink).await;

            // Boot 1: fresh desks, created on their effective models.
            let r1 = roster_on(rt.clone(), &data).await;
            let fixed = desk_of(&agents, "fixed").await.expect("fixed desk opened");
            let free = desk_of(&agents, "free").await.expect("free desk opened");
            assert_eq!(stored(&agents, fixed).await, "testvis/eyes");
            assert_eq!(stored(&agents, free).await, "testvis/blind");
            drop(r1);
            let _ = model_changes_before_marker(&rt, &mut events).await;

            // (iii) Boot 2: both rows already store their effective model — no switch.
            let r2 = roster_on(rt.clone(), &data).await;
            assert_eq!(
                desk_of(&agents, "fixed").await,
                Some(fixed),
                "the desk is reopened, not recreated"
            );
            assert_eq!(
                model_changes_before_marker(&rt, &mut events).await,
                0,
                "equal stored/effective: no ModelChanged"
            );
            drop(r2);

            // (iii) Boot 3 after the default moved: only the desk without a model is switched.
            set_default(&agents, "othervis/eyes").await;
            let mut r = roster_on(rt.clone(), &data).await;
            assert_eq!(stored(&agents, free).await, "othervis/eyes");
            assert_eq!(stored(&agents, fixed).await, "testvis/eyes");
            assert_eq!(r.desks["free"].model.as_deref(), Some("othervis/eyes"));
            assert_eq!(model_changes_before_marker(&rt, &mut events).await, 1);

            // (i) theuth's desk opens on the default; SetTheuthModel re-points it, default untouched.
            let theuth = r.desk_or_open("theuth").await.unwrap();
            assert_eq!(stored(&agents, theuth).await, "othervis/eyes");
            r.set_theuth_model(Some("testvis/eyes".into())).await;
            assert_eq!(stored(&agents, theuth).await, "testvis/eyes");
            assert_eq!(
                agents.ask(agent::GetDefaultModel).await.unwrap(),
                "othervis/eyes"
            );
            r.set_theuth_model(None).await;
            assert_eq!(
                stored(&agents, theuth).await,
                "othervis/eyes",
                "cleared: back on the default"
            );

            // (v) A stored theuth model that no longer resolves (set directly:
            // SetTheuthModel would refuse it) leaves the desk on the default;
            // so does one whose provider has no credentials (148 R4 Z2-C),
            // and TheuthModel still answers the raw id.
            r.set_theuth_model(Some("eyes".into())).await;
            assert_eq!(stored(&agents, theuth).await, "othervis/eyes");
            r.set_theuth_model(Some("nope/none".into())).await;
            assert_eq!(stored(&agents, theuth).await, "othervis/eyes");
            let actor = Roster::spawn(r);
            let info = actor.ask(TheuthModel).await.unwrap().unwrap();
            assert_eq!(
                (info.id.as_str(), info.provider.as_str()),
                ("nope/none", "nope")
            );
            actor.ask(SetTheuthModel { model: None }).await.unwrap();

            // (ii) DefaultModelChanged: desks without a model follow; `fixed` keeps its own.
            rt.subscribe::<Roster, agent::AgentEvent>(&actor).await;
            set_default(&agents, "testvis/blind").await;
            eventually("free follows the default", async || {
                stored(&agents, free).await == "testvis/blind"
            })
            .await;
            eventually("theuth follows the default", async || {
                stored(&agents, theuth).await == "testvis/blind"
            })
            .await;
            assert_eq!(stored(&agents, fixed).await, "testvis/eyes");

            // (iv) PutAgent with a new `model:` re-points the open desk before replying…
            let free_file = file::parse("free", "---\nmodel: othervis/eyes\n---\nFree.\n").unwrap();
            actor.ask(PutAgent(free_file)).await.unwrap();
            assert_eq!(stored(&agents, free).await, "othervis/eyes");
            // …and the desk no longer follows the default.
            set_default(&agents, "testvis/eyes").await;
            eventually("theuth follows the default", async || {
                stored(&agents, theuth).await == "testvis/eyes"
            })
            .await;
            // A reply from the actor proves the event handler has finished.
            let _ = actor.ask(ListAgents).await.unwrap();
            assert_eq!(
                stored(&agents, free).await,
                "othervis/eyes",
                "configured: left alone"
            );

            // (v) A hired agent whose `model:` does not resolve still gets a desk, on the default.
            let stale = file::parse("stale", "---\nmodel: eyes\n---\nStale.\n").unwrap();
            actor.ask(PutAgent(stale)).await.unwrap();
            eventually("stale desk opens", async || {
                desk_of(&agents, "stale").await.is_some()
            })
            .await;
            let stale = desk_of(&agents, "stale").await.unwrap();
            assert_eq!(stored(&agents, stale).await, "testvis/eyes");

            // (vi) 148 R4 Z2-C: a provider without credentials resolves in the
            // catalog but cannot answer — the desk opens on the default (the
            // warn path), SetTheuthModel refuses the id, and a stored theuth
            // id still reads back as itself.
            let unkeyed = file::parse("unkeyed", "---\nmodel: nope/none\n---\nUnkeyed.\n").unwrap();
            actor.ask(PutAgent(unkeyed)).await.unwrap();
            eventually("unkeyed desk opens", async || {
                desk_of(&agents, "unkeyed").await.is_some()
            })
            .await;
            let unkeyed = desk_of(&agents, "unkeyed").await.unwrap();
            assert_eq!(stored(&agents, unkeyed).await, "testvis/eyes");
            // SetTheuthModel refuses it with the engine's words.
            let refused = actor
                .ask(SetTheuthModel {
                    model: Some("nope/none".into()),
                })
                .await
                .unwrap_err()
                .to_string();
            assert!(
                refused.contains("provider `nope` has no credentials"),
                "{refused}"
            );

            actor.kill();
            sink.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 194 rows 4–5, on a live engine: `SetTheuthEffort` is checked against theuth's
    /// effective model (D4b), persisted to `roster.theuth_effort` (D4g), carried by
    /// the synthesised file and put on its open desk at once (D4e/f; the desk's
    /// children follow through `SetDeskModel`, agent tests); `SetTheuthModel` drops
    /// an effort the new model does not take (D4c) and `None` clears it (D4d).
    #[test]
    fn theuth_effort_is_validated_persisted_and_reaches_its_desk() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let data = tmp("theuth-effort");
            std::fs::write(
                data.join("models.json"),
                r#"{"testvis":{"id":"testvis","name":"Test","models":{
                    "think":{"id":"think","name":"think","limit":{"context":100000,"output":4096},
                             "reasoning_options":[{"type":"effort","values":["low","high"]}]},
                    "blind":{"id":"blind","name":"blind","limit":{"context":100000,"output":4096}}}}}"#,
            )
            .unwrap();
            let read = |data: &std::path::Path| -> RosterConfig {
                use figment::providers::Format;
                figment::Figment::new()
                    .merge(figment::providers::Yaml::file(data.join("config.yaml")))
                    .extract_inner("roster")
                    .unwrap()
            };
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            set_default(&agents, "testvis/think").await;
            let mut r = roster_on(rt.clone(), &data).await;
            let theuth = r.desk_or_open("theuth").await.unwrap();
            let actor = Roster::spawn(r);
            let effort = |e: Option<&str>| SetTheuthEffort {
                effort: e.map(Into::into),
            };
            let model = |m: Option<&str>| SetTheuthModel {
                model: m.map(Into::into),
            };
            let desk_effort = async || {
                agents
                    .ask(agent::ListSessions)
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|s| s.id == theuth)
                    .and_then(|s| s.effort)
            };

            // D4b against the default model (theuth has none of its own).
            let err = actor
                .ask(effort(Some("bogus")))
                .await
                .unwrap_err()
                .to_string();
            assert_eq!(err, "think accepts off|low|high");
            let yaml = std::fs::read_to_string(data.join("config.yaml")).unwrap_or_default();
            assert!(
                !yaml.contains("theuth_effort"),
                "a refused effort writes nothing: {yaml}"
            );
            assert_eq!(
                actor.ask(effort(Some("high"))).await.unwrap().as_deref(),
                Some("high")
            );
            assert_eq!(
                actor.ask(TheuthEffort).await.unwrap().as_deref(),
                Some("high")
            );
            assert_eq!(read(&data).theuth_effort.as_deref(), Some("high"));
            let listed = actor.ask(ListAgents).await.unwrap();
            assert!(listed[0].file.name.is_default());
            assert_eq!(listed[0].file.effort.as_deref(), Some("high"));
            assert_eq!(desk_effort().await.as_deref(), Some("high"));

            // D4c: a model without efforts drops it; that model then refuses one.
            actor.ask(model(Some("testvis/blind"))).await.unwrap();
            assert_eq!(actor.ask(TheuthEffort).await.unwrap(), None);
            assert_eq!(read(&data).theuth_effort, None);
            assert_eq!(desk_effort().await, None);
            assert!(actor.ask(effort(Some("low"))).await.is_err());

            // D4d: "Same as new sessions" clears it, and the desk goes back on agent.effort.
            actor.ask(model(Some("testvis/think"))).await.unwrap();
            actor.ask(effort(Some("low"))).await.unwrap();
            assert_eq!(desk_effort().await.as_deref(), Some("low"));
            actor.ask(model(None)).await.unwrap();
            assert_eq!(actor.ask(TheuthEffort).await.unwrap(), None);
            assert_eq!(read(&data).theuth_effort, None);
            assert_eq!(desk_effort().await, None);

            actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 194: a `roster:` section written before `theuth_effort` existed still loads;
    /// the absent key is the default (same as new sessions).
    #[test]
    fn a_roster_section_without_theuth_effort_still_loads() {
        use figment::providers::Format;
        let c: RosterConfig = figment::Figment::new()
            .merge(figment::providers::Yaml::string(
                "roster:\n  theuth_model: testvis/think\n  max_rounds: 2\n",
            ))
            .extract_inner("roster")
            .unwrap();
        assert_eq!(c.theuth_model.as_deref(), Some("testvis/think"));
        assert_eq!((c.max_rounds, c.theuth_effort), (2, None));
    }

    /// `testvis/think` takes `off|low|high`, `testvis/blind` no effort.
    const EFFORT_MODELS: &str = r#"{"testvis":{"id":"testvis","name":"Test","models":{
        "think":{"id":"think","name":"think","limit":{"context":100000,"output":4096},
                 "reasoning_options":[{"type":"effort","values":["low","high"]}]},
        "blind":{"id":"blind","name":"blind","limit":{"context":100000,"output":4096}}}}}"#;

    /// The effort stored on `id`'s row, as the next request of the session sends it.
    async fn session_effort(
        agents: &ActorRef<agent::Agents>,
        id: runtime::SessionId,
    ) -> Option<String> {
        agents
            .ask(agent::ListSessions)
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.id == id)
            .expect("listed session")
            .effort
    }

    /// 194 R1: `roster.theuth_effort` reaches theuth's desk when it is not open
    /// (it opens lazily). After a restart, a clear made before the desk reopens
    /// puts the persisted row back on the default, so the reopen starts on
    /// Default; a desk-local `/effort` survives a reopen that follows no change.
    /// Persist-first: a failed config write is `Err` and changes nothing.
    #[test]
    fn theuth_effort_reaches_a_desk_that_is_not_open() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let data = tmp("theuth-effort-closed");
            std::fs::write(data.join("models.json"), EFFORT_MODELS).unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            // A fresh engine and roster, `roster.theuth_effort` as the last run left it.
            let boot = async |effort: Option<&str>| {
                let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                    .await
                    .unwrap();
                set_default(&agents, "testvis/think").await;
                let mut r = roster_on(rt.clone(), &data).await;
                r.cfg.theuth_effort = effort.map(Into::into);
                r.shared.set_theuth(r.theuth_file());
                (agents, r)
            };
            let stop = |agents: ActorRef<agent::Agents>| {
                agents.kill();
                unregister(&[agent::AGENT_ACTOR]);
            };

            // Run 1: theuth on `high`, its open desk follows.
            let (agents, mut r) = boot(None).await;
            let desk = r.desk_or_open("theuth").await.unwrap();
            r.put_theuth_effort(Some("high".into())).await.unwrap();
            assert_eq!(session_effort(&agents, desk).await.as_deref(), Some("high"));
            drop(r);
            stop(agents);

            // Run 2: the desk is not open yet. A failed write is refused, nothing moves.
            let (agents, mut r) = boot(Some("high")).await;
            assert!(!r.desks.contains_key("theuth"), "theuth opens lazily");
            #[cfg(unix)]
            {
                let yaml = data.join("config.yaml");
                let before = std::fs::read_to_string(&yaml).unwrap();
                let mode = |m| {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&yaml, std::fs::Permissions::from_mode(m)).unwrap();
                };
                mode(0o444);
                let err = r.put_theuth_effort(None).await.unwrap_err();
                assert!(err.contains("config.yaml"), "{err}");
                assert!(
                    r.put_theuth_effort(Some("low".into())).await.is_err(),
                    "a set too"
                );
                mode(0o644);
                assert_eq!(r.cfg.theuth_effort.as_deref(), Some("high"));
                assert_eq!(std::fs::read_to_string(&yaml).unwrap(), before);
            }
            assert_eq!(session_effort(&agents, desk).await.as_deref(), Some("high"));
            // The clear reaches the closed desk's row, and the reopen starts on Default.
            r.put_theuth_effort(None).await.unwrap();
            assert_eq!(session_effort(&agents, desk).await, None);
            assert_eq!(r.desk_or_open("theuth").await.unwrap(), desk);
            assert_eq!(session_effort(&agents, desk).await, None);
            // A desk-local pick, made in the desk chat.
            agents
                .ask(agent::SetEffort {
                    session: Some(desk),
                    effort: Some("low".into()),
                    manual: true,
                })
                .await
                .unwrap();
            drop(r);
            stop(agents);

            // Run 3: the setting is unchanged; the reopen keeps the desk's own pick.
            let (agents, mut r) = boot(None).await;
            assert_eq!(r.desk_or_open("theuth").await.unwrap(), desk);
            assert_eq!(session_effort(&agents, desk).await.as_deref(), Some("low"));
            drop(r);
            stop(agents);
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 194 R1 (D4f): an `effort:`-only edit of a hired agent — through `PutAgent`
    /// and through an on-disk edit the reconcile sees — reaches its open desk (its
    /// next request) and the desk's next native child at once, with no reopen.
    #[test]
    fn a_hired_agents_effort_only_edit_is_live() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let data = tmp("hired-effort");
            std::fs::write(data.join("models.json"), EFFORT_MODELS).unwrap();
            let dir = data.join(file::DIR);
            let ops = |effort: &str| format!("---\nmodel: testvis/think\n{effort}---\nOps.\n");
            std::fs::write(dir.join("ops.md"), ops("")).unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            set_default(&agents, "testvis/think").await;
            let r = roster_on(rt.clone(), &data).await;
            let desk = desk_of(&agents, "ops").await.expect("ops desk opened");
            let actor = Roster::spawn(r);
            let kid = async || {
                let (_, child, _) = agents
                    .ask(agent::supervisor::SpawnChild {
                        parent: desk,
                        name: None,
                        role: None,
                        task: "check".into(),
                        agent: None,
                        cwd: None,
                        model: None,
                        effort: None,
                        cap: None,
                        skills: Vec::new(),
                        call_id: String::new(),
                        progress: true,
                        profiles: None,
                    })
                    .await
                    .unwrap();
                session_effort(&agents, child).await
            };
            assert_eq!(session_effort(&agents, desk).await, None);

            // PutAgent: only `effort:` changes.
            let put = file::parse("ops", &ops("effort: high\n")).unwrap();
            actor.ask(PutAgent(put)).await.unwrap();
            assert_eq!(session_effort(&agents, desk).await.as_deref(), Some("high"));
            assert_eq!(kid().await.as_deref(), Some("high"));

            // On disk: the reconcile sees an `effort:`-only edit.
            std::fs::write(dir.join("ops.md"), ops("effort: low\n")).unwrap();
            actor.ask(Reconcile).await.unwrap();
            assert_eq!(session_effort(&agents, desk).await.as_deref(), Some("low"));
            assert_eq!(kid().await.as_deref(), Some("low"));

            actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 67 decision 5: with no `agents/*.md` nothing wants a desk — theuth's is
    /// allowed to stay open once a wake opened it, never opened eagerly.
    #[tokio::test]
    async fn no_files_means_no_eager_desk_and_theuth_on_demand_only() {
        let data = tmp("lazy");
        let r = roster(&data).await;
        assert!(
            r.lease.holding,
            "a lone engine holds the lease from the start"
        );
        assert!(r.wanted().is_empty());
        assert!(r.allowed("theuth"));
        assert!(!r.allowed("ops"));

        std::fs::write(data.join(file::DIR).join("ops.md"), "Ops.\n").unwrap();
        let mut r = r;
        r.reconcile().await;
        assert_eq!(
            r.wanted()
                .iter()
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>(),
            ["ops"]
        );
        assert!(r.allowed("ops") && r.allowed("theuth"));
        let _ = std::fs::remove_dir_all(&data);
    }

    /// 182 D4: desks do not depend on the lease — an engine that does not
    /// hold it still wants its own agents' desks, keeps theuth's, and opens
    /// one on demand.
    #[test]
    fn desks_open_without_the_lease() {
        with_engine_lock(async {
            let data = tmp("no-lease");
            std::fs::write(data.join(file::DIR).join("ops.md"), "Ops.\n").unwrap();
            let mut r = roster(&data).await;
            r.lease.set_self("me".into());
            r.lease.observe(&mesh::LeaseState {
                holder: Some(mesh::EngineId("other".into())),
                since_ms: 0,
                reason: "test".into(),
            });
            assert!(!r.lease.holding);
            r.reconcile().await;
            let wanted: Vec<String> = r
                .wanted()
                .iter()
                .map(|f| f.name.as_str().to_owned())
                .collect();
            assert_eq!(wanted, ["ops"]);
            assert!(r.allowed("ops") && r.allowed("theuth"));
            // No agent actor here: the open is attempted, not refused for the lease.
            let e = r.desk_or_open("theuth").await.unwrap_err();
            assert!(e.contains("not opened"), "{e}");
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn desk_or_open_returns_the_open_desk_and_names_its_refusals() {
        with_engine_lock(async {
            let data = tmp("open-desk");
            std::fs::write(data.join(file::DIR).join("ops.md"), "Ops.\n").unwrap();
            std::fs::write(
                data.join(file::DIR).join("nap.md"),
                "---\npaused: true\n---\nNap.\n",
            )
            .unwrap();
            let mut r = roster(&data).await;
            r.reconcile().await;
            assert_eq!(r.desk_or_open("nobody").await, Err("no such agent".into()));
            assert_eq!(r.desk_or_open("nap").await, Err("agent is paused".into()));
            // no agent actor in this test: the open is attempted and reported, not silently swallowed
            assert!(
                r.desk_or_open("theuth")
                    .await
                    .unwrap_err()
                    .contains("not opened")
            );
            let session = runtime::SessionId::new();
            r.desks.insert(
                "ops".into(),
                desk::Desk {
                    session,
                    episode: String::new(),
                    last_active_ms: 0,
                    working: false,
                    primed: false,
                    model: None,
                    serving: None,
                    memory: agent::MemoryMode::Epochs,
                    pending_memory: None,
                    streams: HashMap::new(),
                    next_stream_n: 1,
                    pending_notes: Vec::new(),
                    file_touches: HashMap::new(),
                    active_calls: HashMap::new(),
                },
            );
            assert_eq!(r.desk_or_open("ops").await, Ok(session));
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// An open desk for tests: no turn, no wake.
    fn idle_desk(session: runtime::SessionId) -> desk::Desk {
        desk::Desk {
            session,
            episode: String::new(),
            last_active_ms: 0,
            working: false,
            primed: false,
            model: None,
            serving: None,
            memory: agent::MemoryMode::Epochs,
            pending_memory: None,
            streams: HashMap::new(),
            next_stream_n: 1,
            pending_notes: Vec::new(),
            file_touches: HashMap::new(),
            active_calls: HashMap::new(),
        }
    }

    /// 182 D4: losing the lease closes no desk — they serve the tasks homed
    /// here; before 182 every desk closed and its doing tasks were blocked.
    #[test]
    fn losing_the_lease_keeps_homed_desks_open() {
        with_engine_lock(async {
            let data = tmp("lease-loss");
            std::fs::write(data.join(file::DIR).join("ops.md"), "Ops.\n").unwrap();
            let mut r = roster(&data).await;
            r.reconcile().await;
            r.lease.set_self("me".into());
            assert!(r.lease.holding);
            let session = runtime::SessionId::new();
            r.desks.insert("ops".into(), idle_desk(session));
            let actor = Roster::spawn(r);
            for holder in [Some("other"), None] {
                actor
                    .tell(mesh::MeshEvent::Lease(mesh::LeaseState {
                        holder: holder.map(|h| mesh::EngineId(h.into())),
                        since_ms: 0,
                        reason: "test".into(),
                    }))
                    .await
                    .unwrap();
                assert_eq!(
                    actor.ask(OpenDesk("ops".into())).await.unwrap(),
                    session,
                    "lease → {holder:?}: the desk stays open"
                );
            }
            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 182 D3 backstop: the roster refuses a wake whose task another engine
    /// works — homed elsewhere, or a legacy row while the lease is elsewhere.
    #[test]
    fn deliver_wake_refuses_a_task_homed_elsewhere() {
        with_engine_lock(async {
            let data = tmp("backstop");
            let mut r = roster(&data).await;
            r.lease.set_self("me".into());
            let wake = tasks::Wake {
                id: "w1".into(),
                agent: "theuth".into(),
                task: None,
                reason: tasks::WakeReason::Assigned,
                key: "k".into(),
                count: 1,
                claimed_by: None,
                created_ms: 0,
                body: None,
            };
            let actor = Roster::spawn(r);
            let ask = |home: Option<&'static str>| {
                let mut t = desk::tests::task_in(tasks::TaskState::Todo);
                t.home = home.map(str::to_owned);
                actor.ask(DeliverWake {
                    agent: "theuth".into(),
                    wake: wake.clone(),
                    task: Some(t),
                    comments: vec![],
                })
            };
            let e = ask(Some("other")).await.unwrap_err().to_string();
            assert!(e.contains("lives on other"), "{e}");
            // Homed here: past the backstop (no agent actor: theuth's desk is not opened).
            let e = ask(Some("me")).await.unwrap_err().to_string();
            assert!(!e.contains("lives on"), "{e}");
            // A legacy row follows the lease.
            let e = ask(None).await.unwrap_err().to_string();
            assert!(!e.contains("lives on"), "lease held here: {e}");
            actor
                .tell(mesh::MeshEvent::Lease(mesh::LeaseState {
                    holder: Some(mesh::EngineId("other".into())),
                    since_ms: 0,
                    reason: "test".into(),
                }))
                .await
                .unwrap();
            let e = ask(None).await.unwrap_err().to_string();
            assert!(e.contains("lives on the hub lease holder"), "{e}");
            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 182 D8: each engine publishes its roster (files + theuth) under its id;
    /// a peer's replicated rows list beside them; a removed file's row goes.
    #[test]
    fn agents_are_listed_per_engine() {
        with_engine_lock(async {
            let data = tmp("per-engine");
            std::fs::write(data.join(file::DIR).join("hans.md"), "Notes.\n").unwrap();
            let mut r = roster(&data).await;
            r.lease.set_self("A".into());
            r.reconcile().await;
            // A peer's rows, as the replica lands them.
            let theuth = r.shared.theuth().unwrap();
            r.store.put_engine_agents("B", &[theuth]).await.unwrap();
            let rows: Vec<(String, String)> = r
                .store
                .engine_agents()
                .await
                .unwrap()
                .into_iter()
                .map(|(e, f)| (f.name.as_str().to_owned(), e))
                .collect();
            assert_eq!(
                rows,
                [
                    ("hans".into(), "A".into()),
                    ("theuth".into(), "A".into()),
                    ("theuth".into(), "B".into())
                ]
            );
            let desks = Desks(r.shared.clone());
            let _ = r.shared.store.set(r.store.clone());
            assert_eq!(tasks::DeskRouter::engines_with(&desks, "hans").await, ["A"]);
            assert_eq!(
                tasks::DeskRouter::engines_with(&desks, "theuth").await,
                ["A", "B"]
            );
            std::fs::remove_file(data.join(file::DIR).join("hans.md")).unwrap();
            r.reconcile().await;
            assert!(
                tasks::DeskRouter::engines_with(&desks, "hans")
                    .await
                    .is_empty()
            );
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn knowledge_scope_is_the_agent_and_its_line() {
        use knowledge::Scoper as _;
        let s = Arc::new(Shared::default());
        let mut files = BTreeMap::new();
        files.insert("cto".into(), file::parse("cto", "Boss."));
        files.insert(
            "ops".into(),
            file::parse("ops", "---\nreports_to: cto\n---\nOps."),
        );
        files.insert("mkt".into(), file::parse("mkt", "Marketing."));
        s.set_files(
            files,
            file::default_agent(std::path::Path::new("/nonexistent"), None),
        );
        let (ops, theuth, user) = (
            runtime::SessionId::new(),
            runtime::SessionId::new(),
            runtime::SessionId::new(),
        );
        s.set_desk("ops", ops);
        s.set_desk("theuth", theuth);
        let desks = Desks(s);
        let scope = desks.scope_for(ops).unwrap();
        assert_eq!(scope.owner, "agent:ops");
        assert_eq!(
            scope.line.iter().map(String::as_str).collect::<Vec<_>>(),
            ["agent:cto", "agent:ops", "agent:theuth", "user"]
        );
        assert_eq!(desks.scope_for(theuth), None, "theuth sees everything");
        assert_eq!(desks.scope_for(user), None);
    }

    #[tokio::test]
    async fn put_round_trip_and_theuth_refused() {
        let data = tmp("put");
        let mut r = roster(&data).await;
        let f = file::parse(
            "qa",
            "---\ntitle: QA\nmcp: [grafana]\nbudget: 10 EUR/month\n---\nTest everything.\n",
        )
        .unwrap();
        r.write_file(&f).await.unwrap();
        r.reconcile().await;
        assert_eq!(r.shared.file("qa"), Some(f.clone()));
        assert_eq!(
            file::parse(
                "qa",
                &std::fs::read_to_string(data.join("agents/qa.md")).unwrap()
            )
            .unwrap(),
            f
        );
        assert_eq!(r.store.agent_names().await.unwrap(), ["qa"]);

        // Pause rewrites one line; the rest of the file is byte-for-byte.
        let text = r.read_text("qa").unwrap();
        r.write_text("qa", &file::set_key(&text, "paused", Some("true")))
            .await
            .unwrap();
        assert!(r.shared.file("qa").unwrap().paused);
        assert!(
            std::fs::read_to_string(data.join("agents/qa.md"))
                .unwrap()
                .contains("budget: 10 EUR/month\n")
        );

        // Removing the file drops the row.
        std::fs::remove_file(data.join("agents/qa.md")).unwrap();
        r.reconcile().await;
        assert!(r.shared.file("qa").is_none());
        assert!(r.store.agent_names().await.unwrap().is_empty());

        assert!(file::parse("theuth", "x").is_err());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn charter_export_replaces_the_body_and_keeps_the_front_matter() {
        let data = tmp("charter");
        let r = roster(&data).await;
        let f = file::parse(
            "qa",
            "---\ntitle: QA\nmcp: [grafana]\nbudget: 10 EUR/month\n---\nTest everything.\n",
        )
        .unwrap();
        r.write_file(&f).await.unwrap();
        let export = data.join("charter.md");

        std::fs::write(&export, "# QA\n\nTest everything, twice.\n").unwrap();
        assert!(r.charter_exported("qa", &export).await);
        let on_disk = std::fs::read_to_string(data.join("agents/qa.md")).unwrap();
        assert!(on_disk.contains("budget: 10 EUR/month\n"), "{on_disk}");
        assert!(on_disk.contains("grafana"), "{on_disk}");
        assert_eq!(
            r.shared.file("qa").unwrap().body,
            "# QA\n\nTest everything, twice."
        );
        assert_eq!(
            file::parse("qa", &on_disk).unwrap(),
            r.shared.file("qa").unwrap()
        );

        // The same text again, an empty export, an unknown name and theuth change nothing.
        assert!(!r.charter_exported("qa", &export).await);
        std::fs::write(&export, "\n\n").unwrap();
        assert!(!r.charter_exported("qa", &export).await);
        std::fs::write(&export, "# Draft\n").unwrap();
        assert!(!r.charter_exported("not-hired-yet", &export).await);
        assert!(!r.charter_exported("theuth", &export).await);
        assert_eq!(
            r.shared.file("qa").unwrap().body,
            "# QA\n\nTest everything, twice."
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn remove_deletes_file_and_proposal_and_refuses_theuth() {
        let data = tmp("remove");
        let mut r = roster(&data).await;
        let f = file::parse(
            "qa",
            "---\ntitle: QA\nproposed_by: agent:ops\npaused: true\n---\nTest.\n",
        )
        .unwrap();
        r.write_file(&f).await.unwrap();
        r.store
            .insert_proposal("qa", "agent:ops", "approval-1", 0)
            .await
            .unwrap();

        assert_eq!(
            r.remove_agent("qa").await,
            Ok(Some("approval-1".to_owned()))
        );
        assert!(!data.join("agents/qa.md").exists());
        r.reconcile().await;
        assert!(r.shared.file("qa").is_none());
        assert_eq!(
            r.store.delete_proposal("qa").await.unwrap(),
            None,
            "proposal row is gone"
        );

        assert_eq!(r.remove_agent("qa").await, Err("no such agent".to_owned()));
        assert!(
            r.remove_agent("theuth")
                .await
                .unwrap_err()
                .contains("built-in")
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn desk_router_reads_the_line() {
        use tasks::DeskRouter as _;
        let s = Arc::new(Shared::default());
        let mut files = BTreeMap::new();
        files.insert("cto".into(), file::parse("cto", "Boss."));
        files.insert(
            "ops".into(),
            file::parse("ops", "---\nreports_to: cto\n---\nOps."),
        );
        files.insert(
            "bad".into(),
            file::parse("bad", "---\ncomputer: x\n---\nNope."),
        );
        s.set_files(
            files,
            file::default_agent(std::path::Path::new("/nonexistent"), None),
        );
        let ops = runtime::SessionId::new();
        s.set_desk("ops", ops);
        let desks = Desks(s);
        assert_eq!(desks.manager_of("ops").as_deref(), Some("cto"));
        assert_eq!(desks.manager_of("cto").as_deref(), Some("theuth"));
        assert_eq!(
            desks.manager_of("theuth"),
            None,
            "theuth reports to the user"
        );
        assert_eq!(desks.manager_of("nobody"), None);
        assert_eq!(desks.agent_for(&ops.to_string()).as_deref(), Some("ops"));
        assert_eq!(desks.agent_for("not-a-session"), None);
        assert_eq!(
            desks.agents(),
            ["cto", "ops", "theuth"],
            "valid files, then theuth"
        );
    }

    #[tokio::test]
    async fn budget_rows_sum_and_proposals_answer_once() {
        let data = tmp("lease");
        std::fs::write(
            data.join("agents/ops.md"),
            "---\nbudget: 10 USD/month\n---\nOps.\n",
        )
        .unwrap();
        let mut r = roster(&data).await;
        r.reconcile().await;

        // Budget rows: one per engine, the month sums them; the override is per month.
        let month = budget::month(now_ms());
        r.store
            .add_spent("ops", &month, "a", 3.0, "USD", 1)
            .await
            .unwrap();
        r.store
            .add_spent("ops", &month, "a", 2.0, "USD", 2)
            .await
            .unwrap();
        r.store
            .add_spent("ops", &month, "b", 4.0, "USD", 3)
            .await
            .unwrap();
        r.store
            .add_spent("ops", "1999-01", "a", 40.0, "USD", 4)
            .await
            .unwrap();
        assert_eq!(r.store.spent_month("ops", &month).await.unwrap(), 9.0);
        assert_eq!(
            r.summary(r.shared.file("ops").unwrap()).await.spent_month,
            9.0
        );
        assert!(!r.store.has_override("ops", &month).await.unwrap());
        r.store.set_override("ops", &month, 5).await.unwrap();
        assert!(r.store.has_override("ops", &month).await.unwrap());
        assert!(!r.store.has_override("ops", "1999-01").await.unwrap());

        // The proposal row answers its approval id once.
        r.store
            .insert_proposal("qa", "agent:ops", "task-1", 6)
            .await
            .unwrap();
        assert_eq!(
            r.store.delete_proposal("qa").await.unwrap().as_deref(),
            Some("task-1")
        );
        assert_eq!(r.store.delete_proposal("qa").await.unwrap(), None);
        let _ = std::fs::remove_dir_all(&data);
    }

    // ----- 178: desk status and the Tick backstop -----

    /// The Tick's probe, answering what the test sets.
    #[derive(Default)]
    struct FakeProbe(std::sync::Mutex<Option<tasks::ledger::Liveness>>);

    #[async_trait::async_trait]
    impl tasks::ledger::LivenessProbe for FakeProbe {
        async fn liveness(&self, _: &str) -> Option<tasks::ledger::Liveness> {
            *self.0.lock().unwrap()
        }
    }

    impl FakeProbe {
        fn set(&self, active_now: bool, last_active_ms: Option<u64>) {
            *self.0.lock().unwrap() = Some(tasks::ledger::Liveness {
                active_now,
                last_active_ms,
            });
        }
    }

    /// A wake without a task (judged handled at a yield) for `ops`.
    fn plain_serving() -> desk::Serving {
        desk::Serving {
            wake: tasks::Wake {
                id: "w1".into(),
                agent: "ops".into(),
                task: None,
                reason: tasks::WakeReason::Manual,
                key: String::new(),
                count: 1,
                claimed_by: Some("d".into()),
                created_ms: 0,
                body: None,
            },
            state: None,
            owner: None,
            events: 0,
            nudged: false,
            rounds: 0,
            children: HashSet::new(),
            logged_live_child: false,
            // A turn of the desk ran for it (the backstop's precondition).
            turn_seen: true,
        }
    }

    /// `ops` hired with its desk at a fresh session last active `idle_ms`
    /// ago, serving `serving`; the Tick probes through the returned fake.
    async fn desk_rig(
        tag: &str,
        serving: Option<desk::Serving>,
        idle_ms: u64,
    ) -> (PathBuf, Roster, runtime::SessionId, Arc<FakeProbe>) {
        let data = tmp(tag);
        std::fs::write(data.join(file::DIR).join("ops.md"), "Ops.\n").unwrap();
        let mut r = roster(&data).await;
        r.reconcile().await;
        let session = runtime::SessionId::new();
        r.desks.insert(
            "ops".into(),
            desk::Desk {
                session,
                episode: String::new(),
                last_active_ms: now_ms() - idle_ms,
                working: false,
                primed: false,
                model: None,
                serving,
                memory: agent::MemoryMode::Epochs,
                pending_memory: None,
                streams: HashMap::new(),
                next_stream_n: 1,
                pending_notes: Vec::new(),
                file_touches: HashMap::new(),
                active_calls: HashMap::new(),
            },
        );
        r.shared.set_desk("ops", session);
        let probe = Arc::new(FakeProbe::default());
        r.probe = probe.clone();
        (data, r, session, probe)
    }

    async fn status_of(actor: &ActorRef<Roster>) -> AgentStatus {
        let rows = actor.ask(ListAgents).await.unwrap();
        rows.into_iter()
            .find(|a| a.file.name.as_str() == "ops")
            .expect("ops listed")
            .status
    }

    /// 178 W4: a desk turn resumed after a restart (`TurnResumed`, never
    /// `TurnStarted`) shows the desk working until its `TurnFinished`.
    #[test]
    fn turn_resumed_marks_desk_working_until_finished() {
        with_engine_lock(async {
            let (data, r, session, _) = desk_rig("resumed-working", None, 0).await;
            let actor = Roster::spawn(r);
            assert_eq!(status_of(&actor).await, AgentStatus::Idle);
            let turn = runtime::TurnId::new();
            actor
                .tell(agent::AgentEvent::TurnResumed {
                    session,
                    turn,
                    kind: agent::durability::ResumeKind::Interrupted,
                    interrupted_at: chrono::Utc::now(),
                    resumed_at: chrono::Utc::now(),
                    partial_dropped: false,
                    cause: agent::durability::ResumeCause::Crash,
                    from: None,
                })
                .await
                .unwrap();
            assert_eq!(status_of(&actor).await, AgentStatus::Working);
            actor
                .tell(agent::AgentEvent::TurnFinished {
                    session,
                    turn,
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            assert_eq!(status_of(&actor).await, AgentStatus::Idle);
            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 178 W4: "Working = a wake is being handled" — a desk that serves a wake
    /// between turns (waiting on a child's result) is working, not idle.
    #[test]
    fn summary_is_working_while_a_wake_is_served() {
        with_engine_lock(async {
            let (data, mut r, _, _) = desk_rig("served-working", None, 0).await;
            let f = r.shared.file("ops").unwrap();
            assert_eq!(r.summary(f.clone()).await.status, AgentStatus::Idle);
            r.desks.get_mut("ops").unwrap().serving = Some(plain_serving());
            assert_eq!(r.summary(f).await.status, AgentStatus::Working);
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 178 W4: the children a served wake waits on, by the judge's rule —
    /// spawned for it and unfinished, or running now — named, and the chip
    /// text the views show for them.
    #[test]
    fn summary_lists_children_the_desk_waits_on() {
        use agent::AgentState as A;
        let kid = |name: &str, state, finished: bool| agent::AgentInfo {
            id: runtime::SessionId::new(),
            name: name.into(),
            parent: runtime::SessionId::new(),
            depth: 1,
            agent: None,
            model: String::new(),
            state,
            started_at: None,
            finished_at: finished.then(chrono::Utc::now),
            last: String::new(),
            project: None,
            retention: Default::default(),
            activity: Default::default(),
            cap: None,
            kind: Default::default(),
            observed: None,
            stream_fork_seq: None,
        };
        let (scout, done, cold, runner) = (
            kid("scout", A::Idle, false),
            kid("done", A::Idle, true),
            kid("cold", A::Idle, false),
            kid("", A::Running, false),
        );
        let mut s = plain_serving();
        s.children = HashSet::from([scout.id, done.id]);
        let kids = [scout, done, cold, runner.clone()];
        let names = desk::nudges::waiting_on(&s, &kids);
        assert_eq!(
            names,
            [
                "scout".to_owned(),
                format!("session:{}", &runner.id.to_string()[..8])
            ]
        );
        let row = |waiting_on: Vec<String>| AgentSummary {
            isolated_memory: false,
            file: file::parse("ops", "Ops.").unwrap(),
            status: AgentStatus::Working,
            desk: None,
            effective_limits: None,
            open_tasks: 0,
            spent_month: 0.0,
            error: None,
            waiting_on,
            held_wakes: 0,
            suspended: false,
        };
        assert_eq!(
            row(names).waiting_label().as_deref(),
            Some("waiting on scout +1")
        );
        assert_eq!(
            row(vec!["scout".into()]).waiting_label().as_deref(),
            Some("waiting on scout")
        );
        assert_eq!(row(Vec::new()).waiting_label(), None);
    }

    /// 178 W5: a desk serving a wake while nothing of its session tree has
    /// been alive past the grace (a lost `TurnFinished` left it `working`)
    /// is judged as for a yielded end — this task-less wake: handled.
    #[test]
    fn tick_rejudges_a_serving_desk_when_nothing_is_alive() {
        with_engine_lock(async {
            let (data, mut r, _, probe) =
                desk_rig("tick-rejudge", Some(plain_serving()), 3 * 60_000).await;
            r.desks.get_mut("ops").unwrap().working = true;
            probe.set(false, None);
            let actor = Roster::spawn(r);
            assert_eq!(status_of(&actor).await, AgentStatus::Working);
            actor.tell(Tick).await.unwrap();
            assert_eq!(status_of(&actor).await, AgentStatus::Idle);
            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 178 W5 is liveness-based: while the session tree works (a child
    /// runs) the wake keeps waiting however old it is, and an unknown
    /// liveness judges nothing.
    #[test]
    fn tick_keeps_deferring_while_a_child_runs() {
        with_engine_lock(async {
            let (data, r, _, probe) =
                desk_rig("tick-defer", Some(plain_serving()), 24 * 3_600_000).await;
            let actor = Roster::spawn(r);
            probe.set(true, None);
            actor.tell(Tick).await.unwrap();
            assert_eq!(status_of(&actor).await, AgentStatus::Working);
            *probe.0.lock().unwrap() = None;
            actor.tell(Tick).await.unwrap();
            assert_eq!(status_of(&actor).await, AgentStatus::Working, "unknown");
            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 178 W5: the grace (2 × TICK) runs from the newest activity of the
    /// desk or any descendant — a wake just delivered, or a child that just
    /// finished, is not judged yet.
    #[test]
    fn tick_waits_out_the_delivery_grace() {
        with_engine_lock(async {
            let (data, r, _, probe) = desk_rig("tick-grace", Some(plain_serving()), 0).await;
            let actor = Roster::spawn(r);
            probe.set(false, None);
            actor.tell(Tick).await.unwrap();
            assert_eq!(
                status_of(&actor).await,
                AgentStatus::Working,
                "just delivered"
            );
            let (data2, r, _, probe2) =
                desk_rig("tick-grace2", Some(plain_serving()), 10 * 60_000).await;
            let actor2 = Roster::spawn(r);
            probe2.set(false, Some(now_ms() - 60_000));
            actor2.tell(Tick).await.unwrap();
            assert_eq!(
                status_of(&actor2).await,
                AgentStatus::Working,
                "a child finished a minute ago"
            );
            probe2.set(false, Some(now_ms() - 3 * 60_000));
            actor2.tell(Tick).await.unwrap();
            assert_eq!(status_of(&actor2).await, AgentStatus::Idle);
            actor.kill();
            actor2.kill();
            let _ = std::fs::remove_dir_all(&data);
            let _ = std::fs::remove_dir_all(&data2);
        });
    }

    /// 178 F3: a re-delivered wake whose desk turn is a resumed one still
    /// waiting for its resume slot (no `TurnResumed` yet, nothing active) is
    /// not judged by the backstop however long it waits.
    #[test]
    fn tick_leaves_a_desk_whose_resumed_turn_waits_for_a_slot() {
        with_engine_lock(async {
            let mut waiting = plain_serving();
            waiting.turn_seen = false;
            let (data, r, _, probe) = desk_rig("tick-slot", Some(waiting), 30 * 60_000).await;
            probe.set(false, None);
            let actor = Roster::spawn(r);
            for _ in 0..2 {
                actor.tell(Tick).await.unwrap();
            }
            assert_eq!(
                status_of(&actor).await,
                AgentStatus::Working,
                "no turn seen yet"
            );
            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    // ----- daily journal refresh of long-lived Log/Endless desks -----

    const HOUR_MS: u64 = 3_600_000;

    /// Set the journal file's mtime `ago_ms` before now.
    fn age_journal(data: &std::path::Path, ago_ms: u64) {
        let f = std::fs::File::options()
            .write(true)
            .open(data.join(desk::JOURNAL_DIR).join("ops.md"))
            .unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_millis(ago_ms))
            .unwrap();
    }

    /// `ops` open on a live test engine: a primed `memory` desk quiet for 31 minutes, a journal
    /// written `journal_age_ms` ago. The caller adjusts the roster, then spawns it.
    async fn refresh_rig(
        tag: &str,
        memory: agent::MemoryMode,
        journal_age_ms: u64,
    ) -> (PathBuf, ActorRef<agent::Agents>, Roster, Arc<FakeProbe>) {
        let data = tmp(tag);
        std::fs::write(data.join(file::DIR).join("ops.md"), "Ops.\n").unwrap();
        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
            .await
            .unwrap();
        let mut r = roster_on(rt, &data).await;
        let d = r.desks.get_mut("ops").expect("ops desk open");
        d.primed = true;
        d.memory = memory;
        d.working = false;
        d.serving = None;
        d.last_active_ms = now_ms() - 31 * 60_000;
        desk::write_journal(&data, "ops", "## Done\n- old\n", 8192).unwrap();
        age_journal(&data, journal_age_ms);
        let probe = Arc::new(FakeProbe::default());
        probe.set(false, None);
        r.probe = probe.clone();
        (data, agents, r, probe)
    }

    /// How many `<journal>` turns the desk session has been sent.
    async fn journal_turns(agents: &ActorRef<agent::Agents>, session: runtime::SessionId) -> usize {
        let store = agents.ask(agent::DurableStore).await.unwrap();
        let (_, _, hist) = store.frame(session).await.unwrap();
        hist.iter()
            .filter(|(_, m)| format!("{:?}", m.content).contains("<journal>"))
            .count()
    }

    /// Tick, and give the engine a moment to persist what the roster sent.
    async fn tick_and_settle(actor: &ActorRef<Roster>) {
        actor.tell(Tick).await.unwrap();
        actor.ask(Peek(|_: &mut Roster| ())).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    /// The refresh turn is the closing turn's prompt naming the ledger and the board rows, and the
    /// desk keeps its session: still open, same id, the journal not yet touched, one turn in flight.
    #[test]
    fn stale_journal_triggers_refresh_when_desk_idle_on_log_mode() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let (data, agents, r, _) =
                refresh_rig("refresh-log", agent::MemoryMode::Log, 25 * HOUR_MS).await;
            let session = r.desks["ops"].session;
            let actor = Roster::spawn(r);
            tick_and_settle(&actor).await;
            assert_eq!(
                journal_turns(&agents, session).await,
                1,
                "journal turn sent"
            );
            let (open, same, working, in_flight) = actor
                .ask(Peek(move |r: &mut Roster| {
                    let d = r.desks.get("ops");
                    (
                        d.is_some(),
                        d.is_some_and(|d| d.session == session),
                        d.is_some_and(|d| d.working),
                        r.refreshing.len(),
                    )
                }))
                .await
                .unwrap();
            assert!(open && same, "the desk keeps its session (not put away)");
            assert!(working, "wakes are held or forked meanwhile");
            assert_eq!(in_flight, 1);
            // Only one refresh in flight per desk.
            tick_and_settle(&actor).await;
            assert_eq!(journal_turns(&agents, session).await, 1, "still one");
            let prompt = desk::refresh_prompt(false);
            assert!(
                prompt.starts_with(desk::CLOSING),
                "the closing prompt, extended"
            );
            assert!(prompt.contains("desk ledger") && prompt.contains("board rows"));
            actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// Endless desks are refreshed like Log ones; Epochs desks close on context and are left alone.
    #[test]
    fn journal_refresh_covers_endless_not_epochs() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let (data, agents, r, _) =
                refresh_rig("refresh-endless", agent::MemoryMode::Endless, 25 * HOUR_MS).await;
            let session = r.desks["ops"].session;
            let actor = Roster::spawn(r);
            tick_and_settle(&actor).await;
            assert_eq!(journal_turns(&agents, session).await, 1);
            actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
            let (data, agents, r, _) =
                refresh_rig("refresh-epochs", agent::MemoryMode::Epochs, 25 * HOUR_MS).await;
            let session = r.desks["ops"].session;
            let actor = Roster::spawn(r);
            tick_and_settle(&actor).await;
            assert_eq!(journal_turns(&agents, session).await, 0);
            actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// Why each of these desks is left alone: busy, a child at work, fresh journal, no activity.
    #[test]
    fn no_journal_turn_for_a_working_desk_a_live_child_a_fresh_journal_or_no_activity() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            for case in ["working", "child", "fresh", "inactive"] {
                let age = if case == "fresh" {
                    23 * HOUR_MS
                } else {
                    25 * HOUR_MS
                };
                let (data, agents, mut r, probe) =
                    refresh_rig(&format!("refresh-{case}"), agent::MemoryMode::Log, age).await;
                let d = r.desks.get_mut("ops").unwrap();
                match case {
                    "working" => d.working = true,
                    "child" => probe.set(true, None),
                    // The desk's last activity predates the journal.
                    "inactive" => d.last_active_ms = now_ms() - 26 * HOUR_MS,
                    _ => {}
                }
                if case == "inactive" {
                    // Keep the 6 h idle close (which sends its own closing journal turn) out of it.
                    r.cfg.episode_idle_secs = 100_000_000;
                }
                let session = d.session;
                let actor = Roster::spawn(r);
                tick_and_settle(&actor).await;
                assert_eq!(journal_turns(&agents, session).await, 0, "{case}");
                let tried = actor
                    .ask(Peek(|r: &mut Roster| {
                        r.refreshing.len() + r.refresh_attempted.len()
                    }))
                    .await
                    .unwrap();
                assert_eq!(tried, 0, "{case}");
                actor.kill();
                agents.kill();
                let _ = std::fs::remove_dir_all(&data);
            }
        });
    }

    /// A desk that owns a task in `doing` gets no journal turn even when idle, quiet and due.
    #[test]
    fn no_journal_turn_for_a_desk_with_a_doing_task() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            let _guard = RegistryGuard::new(&[
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);
            let (data, agents, r, _) =
                refresh_rig("refresh-doing", agent::MemoryMode::Log, 25 * HOUR_MS).await;
            Box::new(tasks::TasksPlugin).start(&r.rt).await.unwrap();
            let t = tasks::actor().expect("tasks up");
            let task = ops_task(&t).await;
            let session = r.desks["ops"].session;
            t.ask(tasks::CheckoutTask {
                id: task.id.clone(),
                session: session.to_string(),
                actor: "agent:ops".into(),
            })
            .await
            .unwrap();
            assert_eq!(
                t.ask(tasks::GetTask(task.id.clone())).await.unwrap().state,
                tasks::TaskState::Doing
            );
            let actor = Roster::spawn(r);
            tick_and_settle(&actor).await;
            let tried = actor
                .ask(Peek(|r: &mut Roster| {
                    r.refreshing.len() + r.refresh_attempted.len()
                }))
                .await
                .unwrap();
            assert_eq!(tried, 0, "a doing task holds the refresh");
            assert_eq!(journal_turns(&agents, session).await, 0);
            actor.kill();
            agents.kill();
            t.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// The closing turn's capture without the close: `TextDelta`s → turn end → the journal file;
    /// the desk is handed back (not working), open, same session, and the refresh does not move
    /// its activity clock. A turn that errors writes nothing.
    #[test]
    fn refresh_turn_end_writes_the_journal_and_keeps_the_desk() {
        with_engine_lock(async {
            let (data, mut r, session, _) = desk_rig("refresh-capture", None, 40 * 60_000).await;
            let before = r.desks["ops"].last_active_ms;
            let finish = |session, stop_reason: &str| agent::AgentEvent::TurnFinished {
                session,
                turn: runtime::TurnId::new(),
                stop_reason: stop_reason.into(),
                usage: agent::Usage::default(),
                context: 0,
            };
            r.desks.get_mut("ops").unwrap().working = true;
            r.refreshing.insert(
                session,
                Refresh {
                    agent: "ops".into(),
                    text: String::new(),
                    deadline_ms: u64::MAX,
                },
            );
            let actor = Roster::spawn(r);
            actor
                .tell(agent::AgentEvent::TextDelta {
                    session,
                    turn: runtime::TurnId::new(),
                    text: Arc::from("## Done\n- shipped\n"),
                })
                .await
                .unwrap();
            actor.tell(finish(session, "end_turn")).await.unwrap();
            let (open, same, working, active, left) = actor
                .ask(Peek(move |r: &mut Roster| {
                    let d = &r.desks["ops"];
                    (
                        true,
                        d.session == session,
                        d.working,
                        d.last_active_ms,
                        r.refreshing.len(),
                    )
                }))
                .await
                .unwrap();
            assert!(open && same && !working && left == 0);
            assert_eq!(active, before, "a refresh is not desk activity");
            assert_eq!(
                desk::read_journal(&data, "ops").as_deref(),
                Some("## Done\n- shipped\n")
            );
            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 178 W5: a `Resume` wake whose checkout session was taken here
    /// continues that session; no desk turn will end to judge it, so the
    /// desk is not left serving it (that held the agent's queue for ever).
    #[test]
    fn resume_wake_to_a_taken_session_does_not_set_serving() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let data = tmp("resume-taken");
            std::fs::write(data.join(file::DIR).join("ops.md"), "Ops.\n").unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let taken = agents.ask(agent::NewSession::default()).await.unwrap();
            let r = roster_on(rt.clone(), &data).await;
            assert!(r.desks.contains_key("ops"), "desk opened");
            let actor = Roster::spawn(r);
            let mut task = crate::desk::tests::task_in(tasks::TaskState::Doing);
            task.checkout = Some(tasks::Checkout {
                session: taken.to_string(),
                engine: "here".into(),
                epoch: 2,
                progress_at_ms: 0,
                orphaned: true,
                taken: true,
            });
            let mut wake = plain_serving().wake;
            wake.reason = tasks::WakeReason::Resume;
            wake.task = Some(task.id.clone());
            actor
                .ask(DeliverWake {
                    agent: "ops".into(),
                    wake,
                    task: Some(task),
                    comments: vec![],
                })
                .await
                .unwrap();
            assert_eq!(status_of(&actor).await, AgentStatus::Idle);
            actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// Forget actors a test registered under global names (their runtime dies with the test).
    pub(crate) fn unregister(names: &[&str]) {
        let mut reg = kameo::registry::ACTOR_REGISTRY
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        for n in names {
            reg.remove(*n);
        }
    }

    /// A todo task owned by `agent:ops`, through the tasks actor.
    async fn ops_task(t: &ActorRef<tasks::Tasks>) -> tasks::Task {
        t.ask(tasks::CreateTask {
            input: tasks::TaskCreate {
                state: tasks::TaskState::Todo,
                title: "fix deploy".into(),
                brief: "the flaky one".into(),
                owner: tasks::Owner::Agent("ops".into()),
                reviewer: None,
                parent: None,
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
            created_by: "user".into(),
            session: None,
        })
        .await
        .unwrap()
    }

    /// 179 D3 backstop: a wake reaching a paused agent whose desk is still
    /// open (the dispatch pass raced the pause) is refused `held:` and the
    /// desk does not start serving it.
    #[test]
    fn deliver_wake_to_a_paused_agent_is_held_with_an_open_desk() {
        with_engine_lock(async {
            let (data, r, _, _) = desk_rig("paused-held", None, 0).await;
            r.set_paused("ops", true).await.unwrap();
            assert!(r.desks.contains_key("ops"), "not synced: the desk is open");
            let actor = Roster::spawn(r);
            let refused = actor
                .ask(DeliverWake {
                    agent: "ops".into(),
                    wake: plain_serving().wake,
                    task: None,
                    comments: vec![],
                })
                .await
                .unwrap_err()
                .to_string();
            assert!(refused.contains("held: agent is paused"), "{refused}");
            let rows = actor.ask(ListAgents).await.unwrap();
            let ops = rows.iter().find(|a| a.file.name.as_str() == "ops").unwrap();
            assert_eq!(ops.status, AgentStatus::Paused);
            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// A `blocked: no continuation` task's manager `Review` wake is NOT blocked
    /// by the blocked-task gate (fixing the infinite `held:` loop), whereas a
    /// task parked with `WAKE_RETRY_CAP` IS held/blocked from `Review`.
    #[test]
    fn deliver_wake_allows_review_on_no_continuation_but_holds_retry_capped() {
        with_engine_lock(async {
            let (data, r, _, _) = desk_rig("blocked-review-gate", None, 0).await;
            let actor = Roster::spawn(r);
            let now = now_ms();

            let mut no_cont_task = tasks::Task {
                id: tasks::TaskId::new(),
                key: None,
                title: "Stalled task".into(),
                brief: "b".into(),
                owner: tasks::Owner::Agent("ops".into()),
                state: tasks::TaskState::Blocked,
                reviewer: None,
                blockers: vec![tasks::ledger::NO_CONTINUATION.to_owned()],
                blocks: vec![],
                resolved_blockers: vec![],
                parent: None,
                project: None,
                where_: None,
                harness: None,
                external: vec![],
                thread: None,
                checkout: None,
                schedule: None,
                created_by: "user".into(),
                created_ms: now,
                updated_ms: now,
                no_progress_count: 1,
                next_wake_after_ms: None,
                done_when: None,
                attachments: vec![],
                priority: tasks::Priority::Medium,
                home: None,
                cost: None,
                cost_flag: None,
                item: None,
                accent: None,
                graph: None,
                stage: None,
                params: Default::default(),
                assign: Default::default(),
                rounds: Default::default(),
                tree: None,
            };
            let review_wake = tasks::Wake {
                id: "w-rev".into(),
                agent: "ops".into(),
                task: Some(no_cont_task.id.clone()),
                reason: tasks::WakeReason::Review,
                key: tasks::Wake::key_of("ops", Some(&no_cont_task.id), tasks::WakeReason::Review),
                count: 1,
                created_ms: now,
                claimed_by: None,
                body: None,
            };

            // For `no continuation` (below retry cap), `DeliverWake` passes the blocked gate
            // (failing only because no agent actor runs in this minimal rig).
            let err_nc = actor
                .ask(DeliverWake {
                    agent: "ops".into(),
                    wake: review_wake.clone(),
                    task: Some(no_cont_task.clone()),
                    comments: vec![],
                })
                .await
                .unwrap_err()
                .to_string();
            assert!(
                !err_nc.contains("held: task is blocked"),
                "no_continuation Review wake must not be held by blocked gate: {err_nc}"
            );

            // For `WAKE_RETRY_CAP`, `DeliverWake` MUST hold/refuse `Review`.
            no_cont_task.blockers = vec![tasks::ledger::WAKE_RETRY_CAP.to_owned()];
            let err_cap = actor
                .ask(DeliverWake {
                    agent: "ops".into(),
                    wake: review_wake,
                    task: Some(no_cont_task),
                    comments: vec![],
                })
                .await
                .unwrap_err()
                .to_string();
            assert!(
                err_cap.contains("held: task is blocked"),
                "retry-capped Review wake must be held by blocked gate: {err_cap}"
            );

            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 179 D4: a pause closes the desk without the episode's "no
    /// continuation" rule — the checked-out `doing` task keeps its state and
    /// checkout, no manager is woken — and keeps what the desk served.
    #[test]
    fn pause_closes_the_desk_and_keeps_checkouts() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            let _guard = RegistryGuard::new(&[tasks::TASKS_ACTOR, tasks::activity::ACTIVITY_ACTOR]);
            let (data, mut r, session, _) = desk_rig("pause-keeps", Some(plain_serving()), 0).await;
            Box::new(tasks::TasksPlugin).start(&r.rt).await.unwrap();
            let t = tasks::actor().expect("tasks up");
            let task = ops_task(&t).await;
            t.ask(tasks::CheckoutTask {
                id: task.id.clone(),
                session: session.to_string(),
                actor: "agent:ops".into(),
            })
            .await
            .unwrap();
            r.desks.get_mut("ops").unwrap().primed = true;
            let manager = r.shared.file("ops").unwrap().reports_to;
            let before = t.ask(tasks::HeldWakes(manager.clone())).await.unwrap();

            r.set_paused("ops", true).await.unwrap();
            r.sync_desks().await;
            assert!(!r.desks.contains_key("ops"), "desk closed");
            assert_eq!(r.shared.desk("ops"), Some(session), "mapping kept");
            assert_eq!(
                r.held["ops"].serving.as_ref().map(|s| s.wake.id.as_str()),
                Some("w1"),
                "the served wake is kept for the un-pause"
            );
            let after = t.ask(tasks::GetTask(task.id.clone())).await.unwrap();
            assert_eq!(after.state, tasks::TaskState::Doing);
            assert!(after.blockers.is_empty(), "{:?}", after.blockers);
            assert_eq!(after.checkout.map(|c| c.session), Some(session.to_string()));
            assert_eq!(
                t.ask(tasks::HeldWakes(manager)).await.unwrap(),
                before,
                "no manager wake"
            );
            t.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 179 D2: un-pausing an agent whose tree had nothing suspended reopens
    /// the same desk session and releases its claims (here queued for
    /// `TasksUp`: no tasks actor in this rig) — they are a dead turn's.
    #[test]
    fn unpause_reopens_desk_and_releases_claims() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let data = tmp("unpause");
            std::fs::write(data.join(file::DIR).join("ops.md"), "Ops.\n").unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let mut r = roster_on(rt.clone(), &data).await;
            let desk = r.desks["ops"].session;
            r.set_paused("ops", true).await.unwrap();
            r.sync_desks().await;
            assert!(!r.desks.contains_key("ops") && r.held.contains_key("ops"));
            r.unreleased.clear();

            r.set_paused("ops", false).await.unwrap();
            r.sync_desks().await;
            assert_eq!(
                r.desks.get("ops").map(|d| d.session),
                Some(desk),
                "same desk"
            );
            assert!(r.held.is_empty());
            assert_eq!(r.unreleased, vec![desk], "claims released");
            assert!(!r.shared.is_paused("ops"), "wakes flow at once");
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 179 D7: a stale copy of an existing file (the budget card's spread)
    /// cannot flip `paused` or `proposed_by`; the rest of it is written.
    #[tokio::test]
    async fn put_agent_keeps_stored_paused() {
        let data = tmp("put-paused");
        std::fs::write(
            data.join(file::DIR).join("ops.md"),
            "---\ntitle: Ops\npaused: true\n---\nOps.\n",
        )
        .unwrap();
        let mut r = roster(&data).await;
        r.reconcile().await;
        let actor = Roster::spawn(r);
        let mut stale = actor.ask(GetAgent("ops".into())).await.unwrap();
        stale.paused = false;
        stale.proposed_by = Some("agent:lead".into());
        stale.title = "Ops renamed".into();
        actor.ask(PutAgent(stale)).await.unwrap();
        let now = actor.ask(GetAgent("ops".into())).await.unwrap();
        assert!(now.paused, "still paused");
        assert_eq!(now.proposed_by, None);
        assert_eq!(now.title, "Ops renamed");
        let text = std::fs::read_to_string(data.join(file::DIR).join("ops.md")).unwrap();
        assert!(text.contains("paused: true"), "{text}");
        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    }

    /// 179 D7: a new file ("Hire paused") is written with the `paused` it carries.
    #[tokio::test]
    async fn put_agent_new_file_honours_paused() {
        let data = tmp("put-new");
        let actor = Roster::spawn(roster(&data).await);
        let mut f = file::parse("nap", "Nap.\n").unwrap();
        f.paused = true;
        actor.ask(PutAgent(f)).await.unwrap();
        assert!(actor.ask(GetAgent("nap".into())).await.unwrap().paused);
        actor.kill();
        let _ = std::fs::remove_dir_all(&data);
    }

    /// 179 D1: the budget cap's pause is the switch's — the desk closes on
    /// the pause path (its served wake kept) and the agent actor holds the
    /// tree: a person's text to the desk is refused until the un-pause.
    #[test]
    fn budget_cap_pause_suspends() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let data = tmp("budget-pause");
            std::fs::write(data.join(file::DIR).join("ops.md"), "Ops.\n").unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let mut r = roster_on(rt.clone(), &data).await;
            let desk = r.desks["ops"].session;
            r.desks.get_mut("ops").unwrap().serving = Some(plain_serving());
            r.budget_pause("ops").await;
            assert!(r.shared.file("ops").unwrap().paused);
            assert!(!r.desks.contains_key("ops"), "desk closed");
            assert!(r.held["ops"].serving.is_some(), "served wake kept");
            let refused = agents
                .ask(agent::SendInput {
                    session: Some(desk),
                    text: "late".into(),
                    files: vec![],
                    delivery: agent::Delivery::default(),
                    id: None,
                    channel: None,
                    origin: Some(agent::InputOrigin::User),
                })
                .await
                .unwrap_err()
                .to_string();
            assert!(
                refused.contains("ops is paused — un-pause it to send"),
                "{refused}"
            );
            agents
                .ask(agent::supervisor::ResumeTree { desk })
                .await
                .unwrap();
            assert!(
                agents
                    .ask(agent::SendInput {
                        session: Some(desk),
                        text: "now".into(),
                        files: vec![],
                        delivery: agent::Delivery::default(),
                        id: None,
                        channel: None,
                        origin: Some(agent::InputOrigin::User),
                    })
                    .await
                    .is_ok(),
                "accepted after the un-pause"
            );
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// A closure over the live roster (assertions on state no message reads).
    struct Peek<F>(F);

    impl<F, R> Message<Peek<F>> for Roster
    where
        F: FnOnce(&mut Roster) -> R + Send + 'static,
        R: kameo::reply::Reply + Send + 'static,
    {
        type Reply = R;

        async fn handle(&mut self, m: Peek<F>, _: &mut Context<Self, Self::Reply>) -> R {
            (m.0)(self)
        }
    }

    /// 179 SHOULD-FIX 5: the agent crate's boot reading of `paused` is the
    /// roster's own parse — `True`, a trailing comment and CRLF included.
    #[test]
    fn pause_parse_matches_the_roster() {
        let cases = [
            ("---\npaused: true\n---\nOps.\n", true),
            ("---\npaused: True\n---\nOps.\n", true),
            ("---\npaused: true # held for the audit\n---\nOps.\n", true),
            ("---\r\ntitle: Ops\r\npaused: true\r\n---\r\nOps.\r\n", true),
            ("---\npaused: false\n---\nOps.\n", false),
            ("---\ntitle: Ops\n---\npaused: true\n", false),
            ("Ops.\n", false),
        ];
        for (text, want) in cases {
            let roster = file::parse("ops", text).unwrap_or_else(|e| panic!("{text:?}: {e}"));
            assert_eq!(roster.paused, want, "roster: {text:?}");
            assert_eq!(
                agent::supervisor::pause::agent_file_paused(text),
                want,
                "agent: {text:?}"
            );
        }
    }

    /// 179 SHOULD-FIX 6: a desk turn that ended inside the pause's drain
    /// window (nothing left to resume) is judged at the un-pause — its wake
    /// finished, its claim kept — not handed back for a second delivery.
    #[test]
    fn turn_that_ends_inside_the_drain_window_is_judged_not_redelivered() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let data = tmp("drain-window");
            std::fs::write(data.join(file::DIR).join("ops.md"), "Ops.\n").unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let mut r = roster_on(rt.clone(), &data).await;
            let desk = r.desks["ops"].session;
            let d = r.desks.get_mut("ops").unwrap();
            d.serving = Some(plain_serving());
            d.primed = true;
            r.set_paused("ops", true).await.unwrap();
            r.sync_desks().await;
            let actor = Roster::spawn(r);
            actor
                .tell(agent::AgentEvent::TurnFinished {
                    session: desk,
                    turn: runtime::TurnId::new(),
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            let recorded = actor
                .ask(Peek(|r: &mut Roster| {
                    r.unreleased.clear();
                    r.held["ops"].finished.as_deref() == Some("end_turn")
                }))
                .await
                .unwrap();
            assert!(recorded, "the turn's end is kept for the un-pause");
            actor
                .ask(PauseAgent {
                    name: "ops".into(),
                    paused: false,
                })
                .await
                .unwrap();
            let (kept, judged) = actor
                .ask(Peek(|r: &mut Roster| {
                    (
                        r.unreleased.is_empty(),
                        r.desks.get("ops").is_some_and(|d| d.serving.is_none()),
                    )
                }))
                .await
                .unwrap();
            assert!(kept, "the claim is not released for a second delivery");
            assert!(judged, "the wake was judged handled");
            actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 194 R1: `ProposeAgent` (the `agent_propose` tool's handler) runs
    /// `PutAgent`'s `memory_effort` rules: a level the memory model does not
    /// take and an unknown word are refused, an effort without a
    /// `memory_model` is cleared; with no agent actor the word alone is checked.
    #[test]
    fn propose_checks_the_memory_effort() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let data = tmp("propose-effort");
            std::fs::write(
                data.join("models.json"),
                r#"{"testvis":{"id":"testvis","name":"Test Vision","models":{
                    "eyes":{"id":"eyes","name":"eyes","reasoning":true,
                    "reasoning_options":[{"type":"effort","values":["low","high"]}],
                    "limit":{"context":100000,"output":4096}}}}}"#,
            )
            .unwrap();
            let propose = |name: &str, front: &str| ProposeAgent {
                file: file::parse(name, &format!("---\n{front}---\nBody.\n")).unwrap(),
                proposed_by: "user".into(),
            };
            let refused = |r: Result<String, kameo::error::SendError<ProposeAgent, String>>| match r
            {
                Err(kameo::error::SendError::HandlerError(e)) => e,
                other => panic!("{other:?}"),
            };
            let eyes = "memory_model: testvis/eyes\n";

            let actor = Roster::spawn(roster(&data).await);
            let e = refused(
                actor
                    .ask(propose("alpha", &format!("{eyes}memory_effort: warp\n")))
                    .await,
            );
            assert_eq!(e, "memory_effort: unknown effort warp");
            actor.kill();

            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let actor = Roster::spawn(roster_on(rt.clone(), &data).await);
            for (name, effort) in [("bravo", "max"), ("charlie", "warp")] {
                let e = refused(
                    actor
                        .ask(propose(name, &format!("{eyes}memory_effort: {effort}\n")))
                        .await,
                );
                assert!(e.starts_with("memory_effort: "), "{e}");
                assert!(!data.join(file::DIR).join(format!("{name}.md")).exists());
            }
            actor
                .ask(propose("delta", "memory_effort: high\n"))
                .await
                .unwrap();
            let delta = actor.ask(GetAgent("delta".into())).await.unwrap();
            assert_eq!(delta.memory_effort, None, "no memory_model, no effort");
            actor
                .ask(propose("echo", &format!("{eyes}memory_effort: low\n")))
                .await
                .unwrap();
            let echo = actor.ask(GetAgent("echo".into())).await.unwrap();
            assert_eq!(echo.memory_effort.as_deref(), Some("low"));
            actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 207 §4 through the live `Attention` actor: a root session's `TurnFinished` raises one
    /// `finished:` item with `stop` and `expires_ms`; a later `TurnStarted` removes it; the
    /// tick prunes a row past `stopped_ttl_mins` (the row is gone, not only filtered).
    #[test]
    fn stopped_card_through_the_attention_actor() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR, attention::ATTENTION_ACTOR]);
            let data = tmp("stopped-card");
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let store = crate::store::Store::open(&data.join("attention.sqlite"))
                .await
                .unwrap();
            let att = attention::Attention::start(&rt, &store).await.unwrap();
            async fn stopped(
                att: &ActorRef<attention::Attention>,
            ) -> Vec<attention::AttentionItem> {
                // Wait for any in-flight/pending background gather to finish and
                // commit into `cached`. Compare only `Finished` ids against
                // `ListAttention` so a concurrent `AlertDue` gather populating
                // `alert` after `alert_delay_ms` cannot spuriously fail the check.
                let items =
                    tokio::time::timeout(Duration::from_secs(5), att.ask(attention::ForceRecheck))
                        .await
                        .expect("ForceRecheck timed out")
                        .unwrap();
                let listed = att.ask(attention::ListAttention).await.unwrap();
                let finished_ids = |xs: &[attention::AttentionItem]| -> Vec<String> {
                    xs.iter()
                        .filter(|i| i.kind == attention::AttentionKind::Finished)
                        .map(|i| i.id.clone())
                        .collect()
                };
                assert_eq!(
                    finished_ids(&listed),
                    finished_ids(&items),
                    "cached ListAttention finished ids match settled gather"
                );
                items
                    .into_iter()
                    .filter(|i| i.kind == attention::AttentionKind::Finished)
                    .collect()
            }
            let session = runtime::SessionId::new();
            let finished = |turn| agent::AgentEvent::TurnFinished {
                session,
                turn,
                stop_reason: "end_turn".into(),
                usage: agent::Usage::default(),
                context: 0,
            };
            att.ask(finished(runtime::TurnId::new())).await.unwrap();
            let items = stopped(&att).await;
            assert_eq!(items.len(), 1, "{items:?}");
            let i = &items[0];
            assert!(i.id.starts_with("finished:"), "{}", i.id);
            assert_eq!(i.session.as_deref(), Some(&session.to_string()[..]));
            let stop = i.stop.as_ref().expect("stop");
            assert_eq!(
                (stop.outcome, stop.reason.as_str()),
                (attention::StopOutcome::Finished, "end_turn")
            );
            let ttl = RosterConfig::default().attention.stopped_ttl_mins * 60_000;
            assert_eq!(i.expires_ms, Some(i.at_ms + ttl));

            att.ask(agent::AgentEvent::TurnStarted {
                session,
                turn: runtime::TurnId::new(),
                text: "go on".into(),
                model: "m".into(),
                turn_seq: 1,
                channel: None,
            })
            .await
            .unwrap();
            assert!(stopped(&att).await.is_empty(), "a new turn clears the card");

            att.ask(finished(runtime::TurnId::new())).await.unwrap();
            assert_eq!(stopped(&att).await.len(), 1);
            let rows = || async {
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM attention_finished")
                    .fetch_one(store.pool())
                    .await
                    .unwrap()
            };
            att.ask(attention::RescoreTick).await.unwrap();
            assert_eq!(rows().await, 1, "a fresh card survives the tick");
            sqlx::query("UPDATE attention_finished SET at_ms = at_ms - ?")
                .bind((ttl + 1) as i64)
                .execute(store.pool())
                .await
                .unwrap();
            att.ask(attention::RescoreTick).await.unwrap();
            assert_eq!(rows().await, 0, "the tick pruned the expired row");
            assert!(stopped(&att).await.is_empty());
            att.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 207 §5.2 through the live `Attention`, `Approval` and `AskUser` actors: `DismissMany`
    /// over an approval, an ask and a hidden-only kind (a stopped card) publishes exactly one
    /// `AttentionChanged`; the approval's call is not run (dismissed, not denied), the ask's
    /// call goes on left to the agent (not cancelled, no answers), and no agent event (no turn
    /// started, none cancelled) is published.
    #[test]
    fn dismiss_many_mixed_batch_publishes_once_and_wakes_nobody() {
        use figment::providers::{Format, Yaml};
        use runtime::kameo_actors::message_bus::Publish;

        #[derive(Clone, Copy)]
        struct ReadSeen;

        #[derive(kameo::Actor)]
        struct Seen {
            changed: usize,
            agent_events: usize,
            requests: tokio::sync::watch::Sender<(bool, bool)>,
        }
        impl Message<attention::AttentionChanged> for Seen {
            type Reply = ();
            async fn handle(&mut self, _: attention::AttentionChanged, _: &mut Context<Self, ()>) {
                self.changed += 1;
            }
        }
        impl Message<agent::AgentEvent> for Seen {
            type Reply = ();
            async fn handle(&mut self, _: agent::AgentEvent, _: &mut Context<Self, ()>) {
                self.agent_events += 1;
            }
        }
        impl Message<::tools::ApprovalRequested> for Seen {
            type Reply = ();
            async fn handle(&mut self, _: ::tools::ApprovalRequested, _: &mut Context<Self, ()>) {
                self.requests.send_modify(|s| s.0 = true);
            }
        }
        impl Message<::tools::AskRequested> for Seen {
            type Reply = ();
            async fn handle(&mut self, _: ::tools::AskRequested, _: &mut Context<Self, ()>) {
                self.requests.send_modify(|s| s.1 = true);
            }
        }
        impl Message<ReadSeen> for Seen {
            type Reply = (usize, usize);
            async fn handle(
                &mut self,
                _: ReadSeen,
                _: &mut Context<Self, (usize, usize)>,
            ) -> (usize, usize) {
                (self.changed, self.agent_events)
            }
        }
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[
                agent::AGENT_ACTOR,
                attention::ATTENTION_ACTOR,
                ::tools::APPROVAL_ACTOR,
                ::tools::ASK_ACTOR,
            ]);
            let data = tmp("dismiss-many");
            // Keep alert and rescore timers well outside the test so neither can
            // publish an unrelated `AttentionChanged` mid-batch.
            let cfg = figment::Figment::new().merge(Yaml::string(
                "roster:\n  alert_delay_ms: 600000\n  attention:\n    rescore_secs: 600\n",
            ));
            let rt = Runtime::new(cfg, data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let approval = ::tools::Approval::spawn(::tools::Approval::new(
                rt.clone(),
                Duration::from_secs(60),
            ));
            approval.register(::tools::APPROVAL_ACTOR).unwrap();
            let asks =
                ::tools::AskUser::spawn(::tools::AskUser::new(rt.clone(), Duration::from_secs(60)));
            asks.register(::tools::ASK_ACTOR).unwrap();
            let store = crate::store::Store::open(&data.join("attention.sqlite"))
                .await
                .unwrap();
            let att = attention::Attention::start(&rt, &store).await.unwrap();
            let (req_tx, mut req_rx) = tokio::sync::watch::channel((false, false));
            let sub = Seen::spawn(Seen {
                changed: 0,
                agent_events: 0,
                requests: req_tx,
            });
            rt.subscribe::<Seen, attention::AttentionChanged>(&sub)
                .await;
            rt.subscribe::<Seen, agent::AgentEvent>(&sub).await;
            rt.subscribe::<Seen, ::tools::ApprovalRequested>(&sub).await;
            rt.subscribe::<Seen, ::tools::AskRequested>(&sub).await;

            let approved = tokio::spawn({
                let approval = approval.clone();
                async move {
                    approval
                        .ask(::tools::approval::RequestApproval {
                            session: runtime::SessionId::new(),
                            tool: "shell".into(),
                            args: serde_json::json!({"command": "rm -rf build"}),
                            risk: ::tools::Risk::Mutating,
                            call_id: Some("c1".into()),
                            always_ask: None,
                            secret_reads: Vec::new(),
                            root_session: None,
                        })
                        .await
                        .unwrap()
                }
            });
            let asked = tokio::spawn({
                let asks = asks.clone();
                async move {
                    asks.ask(::tools::ask::Request {
                        session: runtime::SessionId::new(),
                        questions: vec![::tools::Question {
                            id: "q".into(),
                            question: "Ship?".into(),
                            options: vec![::tools::Choice {
                                label: "Yes".into(),
                                description: None,
                            }],
                            recommended: None,
                            if_yes: None,
                            if_no: None,
                        }],
                        call_id: Some("c2".into()),
                    })
                    .await
                    .unwrap()
                }
            });
            att.ask(agent::AgentEvent::TurnFinished {
                session: runtime::SessionId::new(),
                turn: runtime::TurnId::new(),
                stop_reason: "end_turn".into(),
                usage: agent::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
            // Wait until both spawned request tasks have published on the bus, flush the
            // bus so `Attention` has both events queued, then settle with `ForceRecheck`.
            tokio::time::timeout(Duration::from_secs(5), req_rx.wait_for(|&(a, q)| a && q))
                .await
                .expect("approval and ask requests were not published")
                .unwrap();
            rt.bus.ask(Publish(())).await.unwrap();
            let initial =
                tokio::time::timeout(Duration::from_secs(5), att.ask(attention::ForceRecheck))
                    .await
                    .expect("initial ForceRecheck timed out")
                    .unwrap();
            let mut kinds: Vec<_> = initial
                .into_iter()
                .map(|i| (i.id.split(':').next().unwrap().to_owned(), i.id))
                .collect();
            kinds.sort();
            assert_eq!(
                kinds.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
                ["approval", "ask", "finished"]
            );
            let ids: Vec<String> = kinds.into_iter().map(|(_, id)| id).collect();
            // Drain the bus and `Seen` mailbox before snapshotting `before`.
            rt.bus.ask(Publish(())).await.unwrap();
            let before = sub.ask(ReadSeen).await.unwrap();

            let out = att
                .ask(attention::DismissMany {
                    target: attention::AttentionTarget {
                        ids: ids.clone(),
                        filter: None,
                    },
                    actor: "user".into(),
                })
                .await
                .unwrap();
            let mut got: Vec<_> = out.iter().map(|o| (o.id.as_str(), o.resolution)).collect();
            got.sort_by(|a, b| a.0.cmp(b.0));
            assert_eq!(
                got,
                [
                    (ids[0].as_str(), attention::AttentionResolution::NotRun),
                    (ids[1].as_str(), attention::AttentionResolution::LeftToAgent),
                    (ids[2].as_str(), attention::AttentionResolution::Hidden),
                ]
            );
            let r = tokio::time::timeout(Duration::from_secs(5), approved)
                .await
                .unwrap()
                .unwrap();
            assert!(r.dismissed && !r.timed_out, "left, not denied: {r:?}");
            let a = tokio::time::timeout(Duration::from_secs(5), asked)
                .await
                .unwrap()
                .unwrap();
            assert!(
                a.left_to_agent && !a.timed_out && a.answers.is_none(),
                "the ask's call goes on, left to the agent"
            );
            // `DismissMany` removes the approval from `pending`, the ask from `ask_since`,
            // hides the finished row in SQLite, empties `cached`/`last`, and publishes its
            // single `AttentionChanged` synchronously before replying. Trailing gathers from
            // `ApprovalResolved`/`AskResolved` derive the same empty list and emit no further
            // `AttentionChanged`, so a post-dismiss `ForceRecheck` is not load-bearing here
            // (replacing it with `sleep(0)` or `sleep(300)` passes identically). Flush the
            // bus into `Seen` and assert the empty cache and event counters directly.
            assert!(att.ask(attention::ListAttention).await.unwrap().is_empty());
            rt.bus.ask(Publish(())).await.unwrap();
            let after = sub.ask(ReadSeen).await.unwrap();
            assert_eq!(after.0, before.0 + 1, "exactly one AttentionChanged");
            assert_eq!(
                after.1, before.1,
                "no agent event: no turn started or cancelled"
            );
            sub.kill();
            att.kill();
            approval.kill();
            asks.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[tokio::test]
    async fn desk_mode_uses_memory_defaults_file_override_and_log_fallback() {
        use figment::Figment;
        use figment::providers::{Format, Yaml};

        let data = tmp("desk-memory-defaults");
        let rt_yaml =
            |yaml: &str| Runtime::new(Figment::new().merge(Yaml::string(yaml)), data.clone());

        let plain = file::parse("ops", "Ops.\n").unwrap();
        let pinned = file::parse("ops", "---\nmemory: epochs\n---\nOps.\n").unwrap();
        let pinned_endless = file::parse("ops", "---\nmemory: endless\n---\nOps.\n").unwrap();

        // Default config: desk resolves to Log (NOT Endless); explicit `memory:` in agent file wins.
        let r_default = roster(&data).await;
        assert_eq!(r_default.desk_mode(&plain), agent::MemoryMode::Log);
        assert_eq!(r_default.desk_mode(&pinned), agent::MemoryMode::Epochs);
        assert_eq!(
            r_default.desk_mode(&pinned_endless),
            agent::MemoryMode::Endless
        );

        // Explicit `agent.memory_default.desk: endless` and `epochs` override the Log default,
        // while an explicit `memory:` in the agent file still wins.
        let r_endless = roster_on(
            rt_yaml("agent:\n  memory_default:\n    desk: endless\n"),
            &data,
        )
        .await;
        assert_eq!(r_endless.desk_mode(&plain), agent::MemoryMode::Endless);
        assert_eq!(r_endless.desk_mode(&pinned), agent::MemoryMode::Epochs);

        let r_log = roster_on(rt_yaml("agent:\n  memory_default:\n    desk: log\n"), &data).await;
        assert_eq!(r_log.desk_mode(&plain), agent::MemoryMode::Log);
        assert_eq!(r_log.desk_mode(&pinned), agent::MemoryMode::Epochs);

        // When `agent.log.index` is false, the default `Log` desk degrades to `Epochs`.
        let r_index_off = roster_on(rt_yaml("agent:\n  log:\n    index: false\n"), &data).await;
        assert_eq!(r_index_off.desk_mode(&plain), agent::MemoryMode::Epochs);

        // Live `MemoryDefaultsChanged`, `EndlessConfigChanged`, and `LogConfigChanged`
        // update `desk_mode` via the actor handlers without clobbering `Log`.
        struct CheckDeskMode(AgentFile);
        impl Message<CheckDeskMode> for Roster {
            type Reply = Result<agent::MemoryMode, String>;
            async fn handle(
                &mut self,
                m: CheckDeskMode,
                _: &mut Context<Self, Self::Reply>,
            ) -> Self::Reply {
                Ok(self.desk_mode(&m.0))
            }
        }

        let actor = Roster::spawn(r_log);
        assert_eq!(
            actor.ask(CheckDeskMode(plain.clone())).await.unwrap(),
            agent::MemoryMode::Log
        );

        let endless_cfg = agent::EndlessConfig {
            default_desk: false,
            ..Default::default()
        };
        actor
            .ask(agent::EndlessConfigChanged(endless_cfg))
            .await
            .unwrap();
        assert_eq!(
            actor.ask(CheckDeskMode(plain.clone())).await.unwrap(),
            agent::MemoryMode::Log,
            "EndlessConfigChanged does not clobber Log desk default"
        );

        let mut log_cfg = agent::LogConfig {
            index: false,
            ..Default::default()
        };
        actor
            .ask(agent::LogConfigChanged(log_cfg.clone()))
            .await
            .unwrap();
        assert_eq!(
            actor.ask(CheckDeskMode(plain.clone())).await.unwrap(),
            agent::MemoryMode::Epochs
        );

        log_cfg.index = true;
        actor.ask(agent::LogConfigChanged(log_cfg)).await.unwrap();
        assert_eq!(
            actor.ask(CheckDeskMode(plain.clone())).await.unwrap(),
            agent::MemoryMode::Log
        );

        actor
            .ask(agent::MemoryDefaultsChanged(agent::MemoryDefaults {
                chat: agent::MemoryMode::Epochs,
                desk: agent::MemoryMode::Epochs,
                meeting: agent::MemoryMode::Epochs,
                subagent: None,
            }))
            .await
            .unwrap();
        assert_eq!(
            actor.ask(CheckDeskMode(plain.clone())).await.unwrap(),
            agent::MemoryMode::Epochs
        );

        let _ = std::fs::remove_dir_all(&data);
    }

    // ---- 238 desk streams tests ---------------------------------------------------------

    /// 238 D7/D8/S7: busy log-mode desk with `streams: 2` forks `s1` on a second
    /// distinct wake; non-log desks (`epochs`/`endless`) refuse/hold instead of forking.
    #[test]
    fn deliver_wake_forks_stream_when_busy_and_log_mode() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let data = tmp("streams-fork");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 2\n---\nOps.\n",
            )
            .unwrap();
            std::fs::write(
                data.join(file::DIR).join("legacy.md"),
                "---\nmemory: epochs\nstreams: 2\n---\nLegacy.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let r = roster_on(rt.clone(), &data).await;
            let shared = r.shared.clone();
            let desks_router = Desks(shared.clone());
            assert_eq!(
                tasks::DeskRouter::streams_cap(&desks_router, "ops"),
                2,
                "log-mode desk with streams: 2 reports cap 2"
            );
            assert_eq!(
                tasks::DeskRouter::streams_cap(&desks_router, "legacy"),
                1,
                "S7: non-log desk always reports cap 1"
            );
            let s0_ops = r.desks["ops"].session;
            let s0_legacy = r.desks["legacy"].session;
            let actor = Roster::spawn(r);

            let make_wake = |id: &str, agent: &str, task_id: &str| tasks::Wake {
                id: id.into(),
                agent: agent.into(),
                task: Some(tasks::TaskId(task_id.into())),
                reason: tasks::WakeReason::Assigned,
                key: format!("{agent}:{task_id}:assigned"),
                count: 1,
                claimed_by: None,
                created_ms: 0,
                body: None,
            };

            // First wake on log-mode `ops` goes to stream 0 (`s0`).
            let first = actor
                .ask(DeliverWake {
                    agent: "ops".into(),
                    wake: make_wake("w1", "ops", "T-1"),
                    task: None,
                    comments: vec![],
                })
                .await
                .unwrap();
            assert_eq!(first, Some(s0_ops.to_string()));

            // Second wake while `s0` is serving forks stream `s1`.
            let second = actor
                .ask(DeliverWake {
                    agent: "ops".into(),
                    wake: make_wake("w2", "ops", "T-2"),
                    task: None,
                    comments: vec![],
                })
                .await
                .unwrap()
                .expect("forked stream session id");
            let s1: runtime::SessionId = second.parse().unwrap();
            assert_ne!(s1, s0_ops, "must fork a distinct stream session");
            let meta = shared.stream_meta(s1).expect("s1 registered in Shared");
            assert_eq!(meta.desk, s0_ops);
            assert_eq!(meta.label, "s1");
            assert_eq!(meta.agent, "ops");
            assert_eq!(
                tasks::DeskRouter::desk_of_session(&desks_router, &s1.to_string()),
                Some(s0_ops.to_string())
            );

            // Third wake exceeds `streams: 2` cap and is held.
            let over = actor
                .ask(DeliverWake {
                    agent: "ops".into(),
                    wake: make_wake("w3", "ops", "T-3"),
                    task: None,
                    comments: vec![],
                })
                .await
                .unwrap_err()
                .to_string();
            assert!(over.contains("held:"), "over cap should hold: {over}");

            // Non-log `legacy` desk takes wake 1 on `s0`, then holds wake 2 instead of forking (S7).
            let leg1 = actor
                .ask(DeliverWake {
                    agent: "legacy".into(),
                    wake: make_wake("lw1", "legacy", "LT-1"),
                    task: None,
                    comments: vec![],
                })
                .await
                .unwrap();
            assert_eq!(leg1, Some(s0_legacy.to_string()));
            let leg2 = actor
                .ask(DeliverWake {
                    agent: "legacy".into(),
                    wake: make_wake("lw2", "legacy", "LT-2"),
                    task: None,
                    comments: vec![],
                })
                .await
                .unwrap_err()
                .to_string();
            assert!(
                leg2.contains("held:"),
                "S7: epochs desk must not fork: {leg2}"
            );
            assert!(shared.live_streams_of(s0_legacy).is_empty());

            actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 238 S4: wake for a task checked out by `s1` delivers directly to `s1`,
    /// never to `s0` or a newly forked `s2`.
    #[test]
    fn deliver_wake_routes_checked_out_task_to_holding_stream() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let data = tmp("streams-route-holder");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 2\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let mut r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let s1 = agents.ask(agent::NewSession::default()).await.unwrap();
            r.shared.register_stream(s1, s0, "s1", "ops");
            {
                let d = r.desks.get_mut("ops").unwrap();
                d.serving = Some(plain_serving());
                d.streams.insert(
                    s1,
                    desk::StreamServing {
                        label: "s1".into(),
                        serving: plain_serving(),
                        working: false,
                        turns: 1,
                        start_cost_usd: 0.0,
                        pending_notes: Vec::new(),
                        waiting_next_ms: Some(now_ms()),
                        last_outcome: None,
                    },
                );
                d.next_stream_n = 2;
            }
            let shared = r.shared.clone();
            let actor = Roster::spawn(r);

            let mut task = crate::desk::tests::task_in(tasks::TaskState::Doing);
            task.checkout = Some(tasks::Checkout {
                session: s1.to_string(),
                engine: "here".into(),
                epoch: 1,
                progress_at_ms: now_ms(),
                orphaned: false,
                taken: false,
            });
            let wake = tasks::Wake {
                id: "w-comment".into(),
                agent: "ops".into(),
                task: Some(task.id.clone()),
                reason: tasks::WakeReason::Comment,
                key: format!("ops:{}:comment", task.id),
                count: 1,
                claimed_by: None,
                created_ms: 0,
                body: None,
            };
            let target = actor
                .ask(DeliverWake {
                    agent: "ops".into(),
                    wake,
                    task: Some(task),
                    comments: vec![],
                })
                .await
                .unwrap();
            assert_eq!(
                target,
                Some(s1.to_string()),
                "S4: wake must route to holding stream s1"
            );
            assert_eq!(
                shared.live_streams_of(s0).len(),
                1,
                "must not fork s2 when routing to holder s1"
            );

            actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 238 D5: multiple qualifying tool calls in one `s1` turn produce at most
    /// one `<sibling s1> …` note to `s0`, and file edits notify `s0` ONLY when
    /// `s0` also touched that same normalized path.
    #[test]
    fn sibling_notes_batched_once_per_turn_and_file_overlap_gated() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let data = tmp("streams-notes");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 2\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let mut r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let s1 = agents.ask(agent::NewSession::default()).await.unwrap();
            r.shared.register_stream(s1, s0, "s1", "ops");
            let mut s1_serving = plain_serving();
            // Keep s1 open across the test turn by giving it a task wake + live child later?
            // Simpler: use a taskless wake on s1? Wait — a taskless wake closes s1 on TurnFinished.
            // We want to inspect the sibling note emitted BEFORE judge_stream_turn, AND we also
            // test a second turn where s0 touches the same file — so keep s1 alive on turn 1 via
            // a live child, or inspect both turns by keeping s1 open with `waiting_next_ms`?
            // Even cleaner: drive `flush_sibling_notes` via `AgentEvent` on `Roster` actor while
            // s1's `TurnFinished` has `stop_reason: "end_turn"` with a live child OR verify on
            // s0 and s1 directly!
            let live_child = agents.ask(agent::NewSession::default()).await.unwrap();
            s1_serving.children.insert(live_child);
            {
                let d = r.desks.get_mut("ops").unwrap();
                d.serving = Some(plain_serving());
                d.streams.insert(
                    s1,
                    desk::StreamServing {
                        label: "s1".into(),
                        serving: s1_serving,
                        working: true,
                        turns: 0,
                        start_cost_usd: 0.0,
                        pending_notes: Vec::new(),
                        waiting_next_ms: None,
                        last_outcome: None,
                    },
                );
                d.next_stream_n = 2;
            }

            // Capture message helper on `Roster` to read `test_notes`.
            struct TakeNotes;
            impl Message<TakeNotes> for Roster {
                type Reply = Vec<(runtime::SessionId, String)>;
                async fn handle(
                    &mut self,
                    _: TakeNotes,
                    _: &mut Context<Self, Self::Reply>,
                ) -> Self::Reply {
                    std::mem::take(&mut self.test_notes)
                }
            }

            let actor = Roster::spawn(r);
            let turn = runtime::TurnId::new();

            // Helper to simulate a successful tool call start + finish.
            let emit_tool = |actor: ActorRef<Roster>,
                             session: runtime::SessionId,
                             call_id: &'static str,
                             name: &'static str,
                             args: serde_json::Value| async move {
                actor
                    .tell(agent::AgentEvent::ToolCallStarted {
                        session,
                        turn,
                        call_id: call_id.into(),
                        name: name.into(),
                        args,
                    })
                    .await
                    .unwrap();
                actor
                    .tell(agent::AgentEvent::ToolCallFinished {
                        session,
                        turn,
                        call_id: call_id.into(),
                        output: "ok".into(),
                        is_error: false,
                        files: vec![],
                        mcp_app: None,
                    })
                    .await
                    .unwrap();
            };

            // 1. s0 touches `deploy/certs.yaml` (so overlap will fire for this path).
            emit_tool(
                actor.clone(),
                s0,
                "c0",
                "edit",
                serde_json::json!({"path": "./deploy/certs.yaml"}),
            )
            .await;

            // 2. In ONE turn, s1 performs: checkout, edit of overlapping path, edit of
            //    non-overlapping path, failed tool call (must be ignored), and task_move.
            emit_tool(
                actor.clone(),
                s1,
                "c1",
                "task_checkout",
                serde_json::json!({"task": "T-412"}),
            )
            .await;
            emit_tool(
                actor.clone(),
                s1,
                "c2",
                "edit",
                serde_json::json!({"file_path": "deploy/certs.yaml"}),
            )
            .await;
            emit_tool(
                actor.clone(),
                s1,
                "c3",
                "write_file",
                serde_json::json!({"path": "private/s1-only.txt"}),
            )
            .await;
            // Failed tool call must be ignored.
            actor
                .tell(agent::AgentEvent::ToolCallStarted {
                    session: s1,
                    turn,
                    call_id: "c-err".into(),
                    name: "knowledge_put".into(),
                    args: serde_json::json!({"id": "facts/bad"}),
                })
                .await
                .unwrap();
            actor
                .tell(agent::AgentEvent::ToolCallFinished {
                    session: s1,
                    turn,
                    call_id: "c-err".into(),
                    output: "failed".into(),
                    is_error: true,
                    files: vec![],
                    mcp_app: None,
                })
                .await
                .unwrap();
            emit_tool(
                actor.clone(),
                s1,
                "c4",
                "task_move",
                serde_json::json!({"task": "T-412", "state": "review"}),
            )
            .await;

            // End s1's turn → flushes at most ONE batched `<sibling s1> …` note to s0.
            actor
                .tell(agent::AgentEvent::TurnFinished {
                    session: s1,
                    turn,
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            let notes = actor.ask(TakeNotes).await.unwrap();
            let sibling_notes: Vec<&String> = notes
                .iter()
                .filter(|(target, text)| *target == s0 && text.starts_with("<sibling s1>"))
                .map(|(_, text)| text)
                .collect();
            assert_eq!(
                sibling_notes.len(),
                1,
                "strictly at most 1 sibling note per turn: {notes:?}"
            );
            let note = sibling_notes[0];
            assert!(note.contains("checked out T-412"), "{note}");
            assert!(
                note.contains("touched deploy/certs.yaml"),
                "overlapping file touch must appear: {note}"
            );
            assert!(
                !note.contains("s1-only.txt"),
                "non-overlapping file touch must be suppressed: {note}"
            );
            assert!(
                !note.contains("facts/bad"),
                "failed tool call must be ignored: {note}"
            );
            assert!(note.contains("T-412 → review"), "{note}");

            actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 238 D10/D11: when `s1` ends `Handled` with no live children and no held
    /// wakes, `journal/<name>.md` is NOT written, `s1` is removed from
    /// `Desk.streams` and archived, `AppendDeskLedger` is called, and `s0`
    /// receives `<stream s1 done> …`.
    #[test]
    fn stream_end_archives_updates_ledger_not_journal_and_notifies_s0() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            let _guard = RegistryGuard::new(&[
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);
            let data = tmp("stream-end");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 2\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let mut r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let s1 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s1".into(),
                })
                .await
                .unwrap();
            r.shared.register_stream(s1, s0, "s1", "ops");

            let task = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: task.id.clone(),
                    session: s1.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            tasks_actor
                .ask(tasks::MoveTask {
                    id: task.id.clone(),
                    state: tasks::TaskState::Review,
                    note: Some("rolled back bad ingress rule".into()),
                    done_because: None,
                    next: None,
                    actor: "agent:ops".into(),
                    session: Some(s1.to_string()),
                })
                .await
                .unwrap();

            let serving = desk::Serving {
                wake: tasks::Wake {
                    id: "w-s1".into(),
                    agent: "ops".into(),
                    task: Some(task.id.clone()),
                    reason: tasks::WakeReason::Assigned,
                    key: format!("ops:{}:assigned", task.id),
                    count: 1,
                    claimed_by: Some(s1.to_string()),
                    created_ms: 0,
                    body: None,
                },
                state: Some(tasks::TaskState::Todo),
                owner: Some(tasks::Owner::Agent("ops".into())),
                events: 0,
                nudged: false,
                rounds: 0,
                children: HashSet::new(),
                logged_live_child: false,
                turn_seen: true,
            };
            {
                let d = r.desks.get_mut("ops").unwrap();
                d.serving = Some(plain_serving());
                d.streams.insert(
                    s1,
                    desk::StreamServing {
                        label: "s1".into(),
                        serving,
                        working: true,
                        turns: 0,
                        start_cost_usd: 0.0,
                        pending_notes: Vec::new(),
                        waiting_next_ms: None,
                        last_outcome: None,
                    },
                );
            }

            struct InspectEnd;
            impl Message<InspectEnd> for Roster {
                type Reply = (
                    bool,
                    Vec<(runtime::SessionId, String)>,
                    Vec<agent::AppendDeskLedger>,
                );
                async fn handle(
                    &mut self,
                    _: InspectEnd,
                    _: &mut Context<Self, Self::Reply>,
                ) -> Self::Reply {
                    let has_s1 = self
                        .desks
                        .get("ops")
                        .is_some_and(|d| d.streams.contains_key(&runtime::SessionId::default()));
                    let _ = has_s1;
                    let empty_streams = self.desks.get("ops").is_some_and(|d| d.streams.is_empty());
                    (
                        empty_streams,
                        self.test_notes.clone(),
                        self.test_ledger_appends.clone(),
                    )
                }
            }

            let shared = r.shared.clone();
            let actor = Roster::spawn(r);
            actor
                .tell(agent::AgentEvent::TurnFinished {
                    session: s1,
                    turn: runtime::TurnId::new(),
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            let (streams_empty, notes, ledger_appends) = actor.ask(InspectEnd).await.unwrap();
            assert!(streams_empty, "s1 must be removed from Desk.streams");
            assert!(
                shared.stream_meta(s1).is_none(),
                "s1 removed from live stream registry"
            );
            assert_eq!(
                shared.agent_of(s1).as_deref(),
                Some("ops"),
                "agent attribution preserved after close_stream"
            );
            assert_eq!(
                desk::read_journal(&data, "ops"),
                None,
                "D10: stream must never write journal/ops.md"
            );
            // Verify `s1` row is marked archived in `sessions.sqlite` (note: `ListSessions`
            // projects `COALESCE(r.archived, sessions.archived)` from root `s0`, so check the
            // row's own `archived` column directly via `sessions.sqlite`).
            let pool = sqlx::SqlitePool::connect(&format!(
                "sqlite://{}",
                data.join("sessions.sqlite").display()
            ))
            .await
            .unwrap();
            let archived: i64 = sqlx::query_scalar("SELECT archived FROM sessions WHERE id = ?")
                .bind(s1.to_string())
                .fetch_one(&pool)
                .await
                .unwrap();
            pool.close().await;
            assert_eq!(archived, 1, "s1 session row must be archived on stream end");

            // Verify AppendDeskLedger was called with closed summary:
            // `[s1] <task title> → <final state>: <one-line outcome>`.
            assert_eq!(ledger_appends.len(), 1, "{ledger_appends:?}");
            assert_eq!(ledger_appends[0].desk, s0);
            assert_eq!(ledger_appends[0].stream.as_deref(), Some("s1"));
            assert!(ledger_appends[0].closed);
            assert!(
                ledger_appends[0]
                    .text
                    .starts_with("[s1] fix deploy → review: rolled back bad ingress rule,"),
                "expected `[s1] <task title> → <state>: <outcome>`, got: {}",
                ledger_appends[0].text
            );
            assert!(
                !ledger_appends[0].text.contains(task.id.0.as_str()),
                "close ledger entry should use task title, not raw UUID: {}",
                ledger_appends[0].text
            );

            // Verify `<stream s1 done> …` delivered to s0 with task title, final state, and outcome.
            let done_notes: Vec<&String> = notes
                .iter()
                .filter(|(target, text)| *target == s0 && text.starts_with("<stream s1 done>"))
                .map(|(_, text)| text)
                .collect();
            assert_eq!(done_notes.len(), 1, "{notes:?}");
            assert!(
                done_notes[0].starts_with(
                    "<stream s1 done> fix deploy → review: rolled back bad ingress rule,"
                ),
                "expected `<stream s1 done> <task title> → <state>: <outcome>`, got: {}",
                done_notes[0]
            );
            assert!(
                !done_notes[0].contains(task.id.0.as_str()),
                "done note should use task title, not raw UUID: {}",
                done_notes[0]
            );

            actor.kill();
            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 238 Round-3 fix B: `task_move` `summary` captured on ToolCallFinished takes
    /// precedence as the one-line outcome in both the close ledger entry and
    /// `<stream s1 done>` note.
    #[test]
    fn stream_end_prefers_task_move_summary_outcome() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            let _guard = RegistryGuard::new(&[
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);
            let data = tmp("stream-end-summary");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 2\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let mut r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let s1 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s1".into(),
                })
                .await
                .unwrap();
            r.shared.register_stream(s1, s0, "s1", "ops");

            let task = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: task.id.clone(),
                    session: s1.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            tasks_actor
                .ask(tasks::MoveTask {
                    id: task.id.clone(),
                    state: tasks::TaskState::Review,
                    note: None,
                    done_because: None,
                    next: None,
                    actor: "agent:ops".into(),
                    session: Some(s1.to_string()),
                })
                .await
                .unwrap();

            let serving = desk::Serving {
                wake: tasks::Wake {
                    id: "w-s1-sum".into(),
                    agent: "ops".into(),
                    task: Some(task.id.clone()),
                    reason: tasks::WakeReason::Assigned,
                    key: format!("ops:{}:assigned", task.id),
                    count: 1,
                    claimed_by: Some(s1.to_string()),
                    created_ms: 0,
                    body: None,
                },
                state: Some(tasks::TaskState::Todo),
                owner: Some(tasks::Owner::Agent("ops".into())),
                events: 0,
                nudged: false,
                rounds: 0,
                children: HashSet::new(),
                logged_live_child: false,
                turn_seen: true,
            };
            {
                let d = r.desks.get_mut("ops").unwrap();
                d.serving = Some(plain_serving());
                d.streams.insert(
                    s1,
                    desk::StreamServing {
                        label: "s1".into(),
                        serving,
                        working: true,
                        turns: 0,
                        start_cost_usd: 0.0,
                        pending_notes: Vec::new(),
                        waiting_next_ms: None,
                        last_outcome: None,
                    },
                );
            }

            struct InspectEnd;
            impl Message<InspectEnd> for Roster {
                type Reply = (
                    Vec<(runtime::SessionId, String)>,
                    Vec<agent::AppendDeskLedger>,
                );
                async fn handle(
                    &mut self,
                    _: InspectEnd,
                    _: &mut Context<Self, Self::Reply>,
                ) -> Self::Reply {
                    (self.test_notes.clone(), self.test_ledger_appends.clone())
                }
            }

            let actor = Roster::spawn(r);
            let turn = runtime::TurnId::new();
            actor
                .tell(agent::AgentEvent::ToolCallStarted {
                    session: s1,
                    turn,
                    call_id: "c-mv".into(),
                    name: "task_move".into(),
                    args: serde_json::json!({
                        "task": task.id.0,
                        "state": "review",
                        "summary": "wrote beta.txt\nand queried s0"
                    }),
                })
                .await
                .unwrap();
            actor
                .tell(agent::AgentEvent::ToolCallFinished {
                    session: s1,
                    turn,
                    call_id: "c-mv".into(),
                    output: "moved".into(),
                    is_error: false,
                    files: vec![],
                    mcp_app: None,
                })
                .await
                .unwrap();
            actor
                .tell(agent::AgentEvent::TurnFinished {
                    session: s1,
                    turn,
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            let (notes, ledger_appends) = actor.ask(InspectEnd).await.unwrap();
            assert_eq!(ledger_appends.len(), 1, "{ledger_appends:?}");
            assert!(
                ledger_appends[0]
                    .text
                    .starts_with("[s1] fix deploy → review: wrote beta.txt and queried s0,"),
                "unexpected ledger close entry: {}",
                ledger_appends[0].text
            );
            let done_note = notes
                .iter()
                .find_map(|(t, txt)| {
                    (*t == s0 && txt.starts_with("<stream s1 done>")).then_some(txt)
                })
                .expect("done note must be delivered to s0");
            assert!(
                done_note.starts_with(
                    "<stream s1 done> fix deploy → review: wrote beta.txt and queried s0,"
                ),
                "unexpected done note: {done_note}"
            );

            actor.kill();
            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 238 D9/D11: a stream with a running subagent returns `Verdict::Defer`
    /// and stays open until its child finishes.
    #[test]
    fn stream_end_defers_while_child_running() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            let _guard = RegistryGuard::new(&[
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);
            let data = tmp("stream-defer");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 2\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let mut r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let s1 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s1".into(),
                })
                .await
                .unwrap();
            r.shared.register_stream(s1, s0, "s1", "ops");

            let task = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: task.id.clone(),
                    session: s1.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();

            // Spawn an unfinished child under s1 so `ListAgents { session: s1 }` returns it.
            let (_, child, _) = agents
                .ask(agent::supervisor::SpawnChild {
                    parent: s1,
                    name: Some("helper".into()),
                    role: None,
                    task: "check logs".into(),
                    agent: None,
                    cwd: None,
                    model: None,
                    effort: None,
                    cap: None,
                    skills: Vec::new(),
                    call_id: String::new(),
                    progress: true,
                    profiles: None,
                })
                .await
                .unwrap();

            let serving = desk::Serving {
                wake: tasks::Wake {
                    id: "w-defer".into(),
                    agent: "ops".into(),
                    task: Some(task.id.clone()),
                    reason: tasks::WakeReason::Assigned,
                    key: format!("ops:{}:assigned", task.id),
                    count: 1,
                    claimed_by: Some(s1.to_string()),
                    created_ms: 0,
                    body: None,
                },
                state: Some(tasks::TaskState::Todo),
                owner: Some(tasks::Owner::Agent("ops".into())),
                events: 0,
                nudged: false,
                rounds: 0,
                children: HashSet::new(),
                logged_live_child: false,
                turn_seen: true,
            };
            {
                let d = r.desks.get_mut("ops").unwrap();
                d.serving = Some(plain_serving());
                d.streams.insert(
                    s1,
                    desk::StreamServing {
                        label: "s1".into(),
                        serving,
                        working: true,
                        turns: 0,
                        start_cost_usd: 0.0,
                        pending_notes: Vec::new(),
                        waiting_next_ms: None,
                        last_outcome: None,
                    },
                );
            }

            struct StreamState(runtime::SessionId);
            impl Message<StreamState> for Roster {
                type Reply = Option<(u32, bool)>;
                async fn handle(
                    &mut self,
                    m: StreamState,
                    _: &mut Context<Self, Self::Reply>,
                ) -> Self::Reply {
                    self.desks
                        .get("ops")
                        .and_then(|d| d.streams.get(&m.0))
                        .map(|st| (st.serving.rounds, st.serving.logged_live_child))
                }
            }

            let actor = Roster::spawn(r);
            // Notify Roster that s1 spawned `child`.
            actor
                .tell(agent::AgentEvent::SubagentSpawned {
                    parent: s1,
                    child,
                    name: "helper".into(),
                    cap: None,
                    agent: None,
                    model: None,
                })
                .await
                .unwrap();

            // End s1's turn while `child` is still unfinished → must defer, not close!
            actor
                .tell(agent::AgentEvent::TurnFinished {
                    session: s1,
                    turn: runtime::TurnId::new(),
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            let state = actor.ask(StreamState(s1)).await.unwrap();
            assert_eq!(
                state,
                Some((1, true)),
                "stream must defer while child is running and track its round"
            );

            // Once the child finishes and the task moves to review, s1's next turn closes it.
            let _ = agents.ask(agent::DeleteSession { session: child }).await;
            tasks_actor
                .ask(tasks::MoveTask {
                    id: task.id.clone(),
                    state: tasks::TaskState::Review,
                    note: Some("verified".into()),
                    done_because: None,
                    next: None,
                    actor: "agent:ops".into(),
                    session: Some(s1.to_string()),
                })
                .await
                .unwrap();
            // Clear the unclaimed Assigned wake created by `ops_task` so no held wake keeps s1 open.
            for w in tasks_actor
                .ask(tasks::ClaimedWake(s1.to_string()))
                .await
                .unwrap()
                .into_iter()
            {
                let _ = tasks_actor.tell(tasks::FinishWake(w)).await;
            }
            actor
                .tell(agent::AgentEvent::TurnFinished {
                    session: s1,
                    turn: runtime::TurnId::new(),
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            assert_eq!(
                actor.ask(StreamState(s1)).await.unwrap(),
                None,
                "stream closes once child is gone and task is handled"
            );

            actor.kill();
            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 238 D11: `pause_tree` stashes active `streams` in `PausedDesk`, and
    /// `resume_tree` restores them into `Desk.streams` and `Shared`.
    #[test]
    fn paused_desk_preserves_streams_across_pause_resume() {
        with_engine_lock(async {
            let _guard = RegistryGuard::new(&[agent::AGENT_ACTOR]);
            let data = tmp("streams-pause-resume");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 2\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let mut r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let s1 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s1".into(),
                })
                .await
                .unwrap();
            r.shared.register_stream(s1, s0, "s1", "ops");
            {
                let d = r.desks.get_mut("ops").unwrap();
                d.serving = Some(plain_serving());
                d.streams.insert(
                    s1,
                    desk::StreamServing {
                        label: "s1".into(),
                        serving: plain_serving(),
                        working: true,
                        turns: 2,
                        start_cost_usd: 0.01,
                        pending_notes: Vec::new(),
                        waiting_next_ms: None,
                        last_outcome: None,
                    },
                );
                d.next_stream_n = 2;
            }

            // Pause: desk closes, `s1` is stashed in `PausedDesk.streams`.
            r.set_paused("ops", true).await.unwrap();
            r.sync_desks().await;
            assert!(!r.desks.contains_key("ops"));
            assert!(r.held.contains_key("ops"));
            assert!(
                r.held["ops"].streams.contains_key(&s1),
                "PausedDesk must preserve active streams"
            );
            assert_eq!(r.held["ops"].streams[&s1].label, "s1");
            assert!(
                r.shared.stream_meta(s1).is_none(),
                "unregistered from live stream metadata while paused"
            );

            // Resume: desk reopens and restores `s1` into `Desk.streams` and `Shared`.
            r.set_paused("ops", false).await.unwrap();
            r.sync_desks().await;
            assert!(!r.held.contains_key("ops"));
            let d = r.desks.get("ops").expect("desk reopened");
            assert!(
                d.streams.contains_key(&s1),
                "resume_tree must restore stashed streams"
            );
            assert_eq!(d.streams[&s1].label, "s1");
            assert_eq!(d.streams[&s1].turns, 2);
            assert!(
                d.next_stream_n >= 2,
                "next_stream_n must stay above restored labels"
            );
            let meta = r
                .shared
                .stream_meta(s1)
                .expect("s1 re-registered in Shared on resume");
            assert_eq!(meta.desk, s0);
            assert_eq!(meta.label, "s1");

            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 238 fix 2: a stream's system/tools prefix must be byte-identical to its desk's
    /// (for prompt-cache hits on the stream's first call), while the `<stream>` notice
    /// lands in the stream's first input (volatile suffix after the tail).
    #[test]
    fn stream_system_prompt_matches_desk() {
        with_engine_lock(async {
            use agent::IdentitySource as _;
            use runtime::Plugin as _;
            let _guard = RegistryGuard::new(&[
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);

            let data = tmp("stream-prompt-matches-desk");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\ntitle: Ops Desk\nmemory: log\nstreams: 2\n---\nHandle ops tasks.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let mut r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;

            // Mark s0 busy so DeliverWake forks stream `s1`.
            let t2 = ops_task(&tasks_actor).await;
            {
                let d = r.desks.get_mut("ops").unwrap();
                d.serving = Some(plain_serving());
            }

            let router = Roster::spawn(r);
            let wake = tasks::Wake {
                id: "w-prompt-check".into(),
                agent: "ops".into(),
                task: Some(t2.id.clone()),
                reason: tasks::WakeReason::Assigned,
                key: format!("ops:{}:assigned", t2.id),
                count: 1,
                claimed_by: Some("dispatching".into()),
                created_ms: 0,
                body: None,
            };
            let target = router
                .ask(DeliverWake {
                    agent: "ops".into(),
                    wake,
                    task: Some(t2.clone()),
                    comments: vec![],
                })
                .await
                .unwrap()
                .expect("stream id returned");
            let s1: runtime::SessionId = target.parse().expect("valid stream uuid");
            assert_ne!(s1, s0, "busy log desk with streams=2 must fork s1");

            // Retrieve `shared` and `max_rounds` via an inspect message on Roster.
            struct InspectShared;
            impl Message<InspectShared> for Roster {
                type Reply = (std::sync::Arc<desk::Shared>, u32);
                async fn handle(
                    &mut self,
                    _: InspectShared,
                    _: &mut Context<Self, Self::Reply>,
                ) -> Self::Reply {
                    (self.shared.clone(), self.cfg.max_rounds)
                }
            }
            let (shared, max_rounds) = router.ask(InspectShared).await.unwrap();
            let identities = Identities {
                shared,
                data_dir: data.clone(),
                max_rounds,
            };

            let id_s0 = identities
                .identity(&[s0])
                .await
                .expect("desk identity present");
            let id_s1 = identities
                .identity(&[s1, s0])
                .await
                .expect("stream identity present");
            assert_eq!(
                id_s0, id_s1,
                "Identities::identity must return byte-identical desk identity for stream"
            );
            assert!(
                !id_s1.contains("<stream>"),
                "stream notice must not be in Identities::identity"
            );

            // PeerContext must also match (empty for both s0 and s1, never subagent `## Peers`).
            let peer_s0 = agents
                .ask(agent::supervisor::PeerContext { session: s0 })
                .await
                .unwrap();
            let peer_s1 = agents
                .ask(agent::supervisor::PeerContext { session: s1 })
                .await
                .unwrap();
            assert_eq!(peer_s0, "");
            assert_eq!(peer_s1, "");

            // Rendered system prompt prefix matches byte-for-byte.
            let sys_s0 = agent::frame::baseline_dated(
                &data,
                Some(&id_s0),
                &peer_s0,
                "",
                None,
                None,
                true,
                false,
                false,
                false,
                &data,
            );
            let sys_s1 = agent::frame::baseline_dated(
                &data,
                Some(&id_s1),
                &peer_s1,
                "",
                None,
                None,
                true,
                false,
                false,
                false,
                &data,
            );
            assert_eq!(
                sys_s0, sys_s1,
                "rendered system prompt for desk and stream must be byte-identical"
            );

            // The `<stream>` notice must be present in s1's first input message.
            let store = agents.ask(agent::DurableStore).await.unwrap();
            // Poll briefly for SendInput to persist the first user row on s1.
            let mut first_input = String::new();
            for _ in 0..40 {
                let (_, _, hist) = store.frame(s1).await.unwrap();
                if let Some((_, msg)) = hist.first() {
                    first_input = format!("{:?}", msg.content);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(
                first_input.contains("<stream>") && first_input.contains("</stream>"),
                "expected <stream> notice in s1's first input, got: {first_input}"
            );
            assert!(
                first_input.contains("`s1`"),
                "expected stream label s1 in notice, got: {first_input}"
            );
            assert!(
                first_input.contains(&format!("session:{s0}")),
                "expected desk s0 address in notice, got: {first_input}"
            );
            assert!(
                first_input.contains("finish your assigned request and stop"),
                "expected stop rule in notice, got: {first_input}"
            );

            router.kill();
            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 238 restart: an unarchived stream with an open turn in `sessions.sqlite`
    /// rehydrates into `Desk.streams` and `Shared` on boot (keeping desk identity,
    /// cap accounting, and `TurnFinished` -> `close_stream` archiving + done note).
    #[test]
    fn streams_rehydrate_after_restart() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            let _guard = RegistryGuard::new(&[
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);
            let data = tmp("streams-rehydrate-restart");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 2\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let r1 = roster_on(rt.clone(), &data).await;
            let s0 = r1.desks["ops"].session;
            let s1 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s1".into(),
                })
                .await
                .unwrap();
            let t1 = ops_task(&tasks_actor).await;
            let t2 = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t1.id.clone(),
                    session: s0.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t2.id.clone(),
                    session: s1.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            // Simulate kill -9 mid-turn: open turns persisted in `turn_steps` for s0 and s1.
            let store = agents.ask(agent::DurableStore).await.unwrap();
            store
                .step(
                    s0,
                    runtime::TurnId::new(),
                    agent::durability::StepKind::InputAccepted,
                    None,
                    &serde_json::json!({}),
                )
                .await
                .unwrap();
            store
                .step(
                    s1,
                    runtime::TurnId::new(),
                    agent::durability::StepKind::InputAccepted,
                    None,
                    &serde_json::json!({}),
                )
                .await
                .unwrap();
            drop(r1);

            // Boot a fresh Roster against the same store (simulating restart).
            let r2 = roster_on(rt.clone(), &data).await;
            let d = r2.desks.get("ops").expect("desk reopened");
            assert_eq!(d.session, s0);
            assert!(d.working, "s0 open turn must rehydrate as working");
            assert!(
                d.streams.contains_key(&s1),
                "s1 open turn must rehydrate into Desk.streams"
            );
            assert_eq!(d.streams[&s1].label, "s1");
            assert_eq!(
                d.streams[&s1].serving.wake.task.as_ref(),
                Some(&t2.id),
                "s1 rehydrated serving must recover task T2"
            );
            assert!(
                d.next_stream_n >= 2,
                "next_stream_n must stay above rehydrated s1"
            );
            let meta = r2
                .shared
                .stream_meta(s1)
                .expect("s1 re-registered in Shared on boot");
            assert_eq!(meta.desk, s0);
            assert_eq!(meta.label, "s1");
            assert!(
                !store.session(s1).await.unwrap().unwrap().archived,
                "resuming stream must stay unarchived until its turn ends"
            );

            // When s1's resumed turn completes T2 and emits TurnFinished, Roster closes & archives s1.
            tasks_actor
                .ask(tasks::MoveTask {
                    id: t2.id.clone(),
                    state: tasks::TaskState::Review,
                    note: Some("completed after restart".into()),
                    done_because: None,
                    next: None,
                    actor: "agent:ops".into(),
                    session: Some(s1.to_string()),
                })
                .await
                .unwrap();
            let actor = Roster::spawn(r2);
            actor
                .tell(agent::AgentEvent::TurnFinished {
                    session: s1,
                    turn: runtime::TurnId::new(),
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            let (streams_empty, has_done_note) = actor
                .ask(Peek(move |r: &mut Roster| {
                    (
                        r.desks["ops"].streams.is_empty(),
                        r.test_notes
                            .iter()
                            .any(|(t, txt)| *t == s0 && txt.starts_with("<stream s1 done>")),
                    )
                }))
                .await
                .unwrap();
            assert!(streams_empty, "s1 must be removed from Desk.streams");
            assert!(has_done_note, "s0 must receive <stream s1 done>");
            assert!(
                store.session(s1).await.unwrap().unwrap().archived,
                "s1 must be archived after resumed turn ends"
            );

            actor.kill();
            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// 238 restart: an unarchived stream on boot with NO open turn is an orphan —
    /// Roster archives it, keeps `Desk.streams` clean, and fences any `Doing` checkout
    /// it still held so another session can take over the task immediately.
    #[test]
    fn orphan_stream_closed_on_boot() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            let _guard = RegistryGuard::new(&[
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);
            let data = tmp("orphan-stream-boot");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 2\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let r1 = roster_on(rt.clone(), &data).await;
            let s0 = r1.desks["ops"].session;
            let s1 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s1".into(),
                })
                .await
                .unwrap();
            let t2 = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t2.id.clone(),
                    session: s1.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            // No open turn on s1 -> orphan stream on restart.
            drop(r1);

            let r2 = roster_on(rt.clone(), &data).await;
            let d = r2.desks.get("ops").expect("desk reopened");
            assert!(
                d.streams.is_empty(),
                "orphan stream must not remain in Desk.streams"
            );
            assert!(
                r2.shared.stream_meta(s1).is_none(),
                "orphan stream must not be registered in Shared"
            );
            let store = agents.ask(agent::DurableStore).await.unwrap();
            assert!(
                store.session(s1).await.unwrap().unwrap().archived,
                "orphan stream must be archived on boot"
            );

            // Allow async `ReleaseStream` tell on Tasks to settle, then verify T2's checkout
            // is fenced and s0 can immediately check out T2 with zero conflict.
            let mut fenced = false;
            for _ in 0..40 {
                let task_now = tasks_actor
                    .ask(tasks::GetTask(t2.id.clone()))
                    .await
                    .unwrap();
                if task_now.checkout.as_ref().is_some_and(|c| c.orphaned) {
                    fenced = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(
                fenced,
                "orphan stream's Doing checkout must be fenced on boot"
            );

            let taken = tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t2.id.clone(),
                    session: s0.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .expect("s0 must be able to check out T2 after orphan stream fenced");
            assert_eq!(taken.checkout.unwrap().session, s0.to_string());

            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[tokio::test]
    async fn theuth_config_overrides_apply_to_file_desk_and_mcp() {
        use figment::providers::Format;
        let data = tmp("theuth-overrides");
        std::fs::write(
            data.join("config.yaml"),
            "roster:\n  theuth_model: testvis/eyes\n  theuth_effort: high\n  theuth:\n    tools: mutating\n    mcp: [grafana]\n",
        )
        .unwrap();
        let fig =
            figment::Figment::new().merge(figment::providers::Yaml::file(data.join("config.yaml")));
        let cfg: RosterConfig = fig.extract_inner("roster").unwrap();
        let rt = Runtime::new(fig, data.clone());
        let store = store::Store::open(&data.join(DB)).await.unwrap();
        let r = Roster::load(
            rt,
            cfg,
            data.join(file::DIR),
            store,
            Arc::new(Shared::default()),
        )
        .await;

        let t = r.shared.file("theuth").expect("theuth file present");
        assert_eq!(t.tools.as_deref(), Some("mutating"));
        assert_eq!(t.mcp.as_deref(), Some(&["grafana".to_owned()][..]));
        // Back-compat: theuth_model and theuth_effort still apply alongside roster.theuth.
        assert_eq!(t.model.as_deref(), Some("testvis/eyes"));
        assert_eq!(t.effort.as_deref(), Some("high"));

        let brief = desk::identity(&t, None, r.cfg.max_rounds);
        assert!(
            brief.contains("tools mutating"),
            "desk brief must carry theuth's tool ceiling: {brief}"
        );
        assert!(desk::mcp_visible(&t, "grafana", "query"));
        assert!(!desk::mcp_visible(&t, "linear", "list_issues"));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn theuth_put_agent_persists_runtime_and_refuses_identity_changes() {
        with_engine_lock(async {
            use figment::providers::Format;
            let data = tmp("theuth-put");
            std::fs::write(data.join("prompt.md"), "Root charter.\n").unwrap();
            let r = roster(&data).await;
            let actor = Roster::spawn(r);

            let mut f = actor.ask(GetAgent("theuth".into())).await.unwrap();
            assert_eq!(f.body, "Root charter.");
            assert_eq!(f.budget, Budget::None);

            f.budget = "5 USD".parse().unwrap();
            assert_eq!(
                f.budget,
                Budget::Monthly {
                    amount: 5.0,
                    currency: "USD".into(),
                }
            );
            f.tools = Some("mutating".into());
            f.mcp = Some(vec!["grafana".into()]);
            f.memory = Some(agent::MemoryMode::Log);
            f.memory_model = Some("test/compactor".into());
            f.streams = 3;
            f.view_bytes = Some(64_000);
            f.tail_mode = Some(agent::TailMode::Scaled);
            f.tail_low_share = Some(0.10);
            f.tail_high_share = Some(0.30);

            actor.ask(PutAgent(f.clone())).await.unwrap();

            let yaml = std::fs::read_to_string(data.join("config.yaml")).unwrap();
            assert!(yaml.contains("theuth:"), "{yaml}");
            assert!(yaml.contains("budget: 5 USD/month"), "{yaml}");
            assert!(yaml.contains("tools: mutating"), "{yaml}");
            assert!(yaml.contains("grafana"), "{yaml}");

            // Reads back live through the roster.
            let got = actor.ask(GetAgent("theuth".into())).await.unwrap();
            assert_eq!(
                got.budget,
                Budget::Monthly {
                    amount: 5.0,
                    currency: "USD".into(),
                }
            );
            assert_eq!(got.tools.as_deref(), Some("mutating"));
            assert_eq!(got.mcp.as_deref(), Some(&["grafana".to_owned()][..]));
            assert_eq!(got.memory, Some(agent::MemoryMode::Log));
            assert_eq!(got.memory_model.as_deref(), Some("test/compactor"));
            assert_eq!(got.streams, 3);
            assert_eq!(got.view_bytes, Some(64_000));
            assert_eq!(got.tail_mode, Some(agent::TailMode::Scaled));
            assert_eq!(got.tail_low_share, Some(0.10));
            assert_eq!(got.tail_high_share, Some(0.30));

            // Reads back from config.yaml on a fresh Roster reload.
            let fig = figment::Figment::new()
                .merge(figment::providers::Yaml::file(data.join("config.yaml")));
            let cfg: RosterConfig = fig.extract_inner("roster").unwrap();
            let store2 = store::Store::open(&data.join(DB)).await.unwrap();
            let reloaded = Roster::load(
                Runtime::new(fig, data.clone()),
                cfg,
                data.join(file::DIR),
                store2,
                Arc::new(Shared::default()),
            )
            .await;
            let reloaded_theuth = reloaded.shared.file("theuth").unwrap();
            assert_eq!(reloaded_theuth.budget, got.budget);
            assert_eq!(reloaded_theuth.tools, got.tools);
            assert_eq!(reloaded_theuth.mcp, got.mcp);
            assert_eq!(reloaded_theuth.streams, 3);

            // Plain `budget: 5 USD` in config.yaml also reads back as monthly.
            let plain_yaml = std::fs::read_to_string(data.join("config.yaml"))
                .unwrap()
                .replace("budget: 5 USD/month", "budget: 5 USD");
            assert!(plain_yaml.contains("budget: 5 USD"), "{plain_yaml}");
            let plain_cfg: RosterConfig = figment::Figment::new()
                .merge(figment::providers::Yaml::string(&plain_yaml))
                .extract_inner("roster")
                .unwrap();
            let mut plain_theuth = file::default_agent(&data, None);
            file::apply_theuth_overrides(&mut plain_theuth, &plain_cfg.theuth);
            assert_eq!(plain_theuth.budget, got.budget);

            // Refusals: changing body, paused, or reports_to must error and write nothing.
            let yaml_before = std::fs::read_to_string(data.join("config.yaml")).unwrap();

            let mut bad_body = got.clone();
            bad_body.body = "Modified charter.".into();
            bad_body.tools = Some("read_only".into());
            let err = actor.ask(PutAgent(bad_body)).await.unwrap_err().to_string();
            assert!(
                err.contains("prompt.md") || err.contains("charter"),
                "{err}"
            );

            let mut bad_paused = got.clone();
            bad_paused.paused = true;
            bad_paused.streams = 7;
            let err = actor
                .ask(PutAgent(bad_paused))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("paused"), "{err}");

            let mut bad_reports_to = got.clone();
            bad_reports_to.reports_to = "ops".into();
            let err = actor
                .ask(PutAgent(bad_reports_to))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("reports_to"), "{err}");

            assert_eq!(
                std::fs::read_to_string(data.join("config.yaml")).unwrap(),
                yaml_before,
                "refused puts must not modify config.yaml"
            );
            assert!(!actor.ask(GetAgent("theuth".into())).await.unwrap().paused);

            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn suggestions_setting_defaults_overrides_and_put_agent() {
        with_engine_lock(async {
            use figment::providers::Format;
            let data = tmp("suggestions-setting");
            std::fs::write(data.join("prompt.md"), "Root charter.\n").unwrap();
            std::fs::create_dir_all(data.join(file::DIR)).unwrap();
            std::fs::write(data.join(file::DIR).join("ops.md"), "You are Ops.\n").unwrap();

            let r = roster(&data).await;
            let actor = Roster::spawn(r);

            // Root `theuth` with no config key reads `suggestions == true`.
            let root = actor.ask(GetAgent("theuth".into())).await.unwrap();
            assert!(root.suggestions, "theuth defaults to suggestions: true");

            // Hired agent with no key reads `suggestions == false`.
            let ops = actor.ask(GetAgent("ops".into())).await.unwrap();
            assert!(
                !ops.suggestions,
                "hired agent defaults to suggestions: false"
            );

            // `ListAgents` reflects both.
            let list = actor.ask(ListAgents).await.unwrap();
            assert!(
                list.iter()
                    .find(|a| a.file.name.as_str() == "theuth")
                    .unwrap()
                    .file
                    .suggestions
            );
            assert!(
                !list
                    .iter()
                    .find(|a| a.file.name.as_str() == "ops")
                    .unwrap()
                    .file
                    .suggestions
            );

            // `PutAgent` for `theuth` with `suggestions: false` persists to config.yaml and reads back.
            let mut root_off = root.clone();
            root_off.suggestions = false;
            actor.ask(PutAgent(root_off)).await.unwrap();
            let yaml = std::fs::read_to_string(data.join("config.yaml")).unwrap();
            assert!(yaml.contains("suggestions: false"), "{yaml}");
            assert!(
                !actor
                    .ask(GetAgent("theuth".into()))
                    .await
                    .unwrap()
                    .suggestions
            );

            // Reloading from `config.yaml` with `roster.theuth: {suggestions: false}` keeps `theuth` false.
            let fig = figment::Figment::new()
                .merge(figment::providers::Yaml::file(data.join("config.yaml")));
            let cfg: RosterConfig = fig.extract_inner("roster").unwrap();
            assert_eq!(cfg.theuth.suggestions, Some(false));
            let store2 = store::Store::open(&data.join(DB)).await.unwrap();
            let reloaded = Roster::load(
                Runtime::new(fig, data.clone()),
                cfg,
                data.join(file::DIR),
                store2,
                Arc::new(Shared::default()),
            )
            .await;
            assert!(
                !reloaded.shared.file("theuth").unwrap().suggestions,
                "roster.theuth.suggestions: false persists across reload"
            );

            // Turning `theuth` back on clears the override and reads back true.
            let mut root_on = actor.ask(GetAgent("theuth".into())).await.unwrap();
            root_on.suggestions = true;
            actor.ask(PutAgent(root_on)).await.unwrap();
            assert!(
                actor
                    .ask(GetAgent("theuth".into()))
                    .await
                    .unwrap()
                    .suggestions
            );

            // `PutAgent` for a hired agent with `suggestions: true` persists in front matter and reads back.
            let mut ops_on = ops.clone();
            ops_on.suggestions = true;
            actor.ask(PutAgent(ops_on)).await.unwrap();
            let on_disk = std::fs::read_to_string(data.join(file::DIR).join("ops.md")).unwrap();
            assert!(on_disk.contains("suggestions: true\n"), "{on_disk}");
            assert!(actor.ask(GetAgent("ops".into())).await.unwrap().suggestions);

            // Turning hired agent back off omits `suggestions:` from front matter.
            let mut ops_off = actor.ask(GetAgent("ops".into())).await.unwrap();
            ops_off.suggestions = false;
            actor.ask(PutAgent(ops_off)).await.unwrap();
            let on_disk_off = std::fs::read_to_string(data.join(file::DIR).join("ops.md")).unwrap();
            assert!(!on_disk_off.contains("suggestions:"), "{on_disk_off}");
            assert!(!actor.ask(GetAgent("ops".into())).await.unwrap().suggestions);

            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn theuth_put_agent_with_empty_body_after_prompt_change_persists_runtime() {
        with_engine_lock(async {
            use figment::providers::Format;
            let data = tmp("theuth-put-empty-body");
            std::fs::write(data.join("prompt.md"), "Initial root charter.\n").unwrap();
            let r = roster(&data).await;
            let actor = Roster::spawn(r);

            let loaded = actor.ask(GetAgent("theuth".into())).await.unwrap();
            assert_eq!(loaded.body, "Initial root charter.");
            assert_eq!(loaded.streams, 1);

            // Simulate theuth rewriting prompt.md after the UI tab loaded.
            std::fs::write(data.join("prompt.md"), "Rewritten root charter.\n").unwrap();

            // PutAgent with empty body skips the charter check and persists runtime edits.
            let mut partial = loaded.clone();
            partial.body = String::new();
            partial.streams = 2;
            actor.ask(PutAgent(partial)).await.unwrap();

            let yaml = std::fs::read_to_string(data.join("config.yaml")).unwrap();
            assert!(yaml.contains("theuth:"), "{yaml}");
            assert!(yaml.contains("streams: 2"), "{yaml}");

            let got = actor.ask(GetAgent("theuth".into())).await.unwrap();
            assert_eq!(got.streams, 2);
            assert_eq!(got.body, "Rewritten root charter.");

            // Reads back from config.yaml on a fresh Roster reload.
            let fig = figment::Figment::new()
                .merge(figment::providers::Yaml::file(data.join("config.yaml")));
            let cfg: RosterConfig = fig.extract_inner("roster").unwrap();
            let store2 = store::Store::open(&data.join(DB)).await.unwrap();
            let reloaded = Roster::load(
                Runtime::new(fig, data.clone()),
                cfg,
                data.join(file::DIR),
                store2,
                Arc::new(Shared::default()),
            )
            .await;
            let reloaded_theuth = reloaded.shared.file("theuth").unwrap();
            assert_eq!(reloaded_theuth.streams, 2);
            assert_eq!(reloaded_theuth.body, "Rewritten root charter.");

            // Whitespace-only body is also treated as omitted.
            let mut ws = loaded.clone();
            ws.body = "  \n\t ".into();
            ws.streams = 3;
            actor.ask(PutAgent(ws)).await.unwrap();
            assert_eq!(
                actor.ask(GetAgent("theuth".into())).await.unwrap().streams,
                3
            );

            // Sending the stale non-empty body is still refused with the charter message.
            let yaml_before = std::fs::read_to_string(data.join("config.yaml")).unwrap();
            let mut stale = loaded;
            stale.streams = 4;
            let err = actor.ask(PutAgent(stale)).await.unwrap_err().to_string();
            assert!(
                err.contains(
                    "theuth is the built-in default agent: edit prompt.md to change its charter"
                ),
                "{err}"
            );
            assert_eq!(
                std::fs::read_to_string(data.join("config.yaml")).unwrap(),
                yaml_before,
                "refused stale-body put must not modify config.yaml"
            );
            assert_eq!(
                actor.ask(GetAgent("theuth".into())).await.unwrap().streams,
                3
            );

            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn theuth_budget_hard_stop_never_pauses_holds_wakes_and_posts_attention() {
        with_engine_lock(async {
            let data = tmp("theuth-budget-stop");
            let mut r = roster(&data).await;
            let mut f = r.theuth_file();
            f.budget = Budget::Monthly {
                amount: 5.0,
                currency: "USD".into(),
            };
            r.put_theuth(f.clone()).await.unwrap();

            let f = r.shared.theuth().unwrap();
            assert!(!r.root_budget_held().await);

            // Cross 100% of the root's monthly budget.
            r.apply_charge(AgentName::DEFAULT, &f, 5.0, "USD", 5.0)
                .await;

            // Root is NEVER paused.
            let after = r.shared.theuth().unwrap();
            assert!(!after.paused, "root must never be paused on budget cap");
            assert!(!r.shared.is_paused(AgentName::DEFAULT));
            assert!(
                r.root_budget_held().await,
                "new wakes to root must be held at budget cap"
            );

            // Attention inbox posts one budget:theuth item (scored as Yours, not paused).
            let summary = r.summary(after).await;
            assert_ne!(summary.status, AgentStatus::Paused);
            assert!((summary.spent_month - 5.0).abs() < 1e-6);
            let items = attention::derive(
                &attention::Inputs {
                    agents: vec![summary],
                    ..Default::default()
                },
                &HashMap::new(),
                now_ms(),
            );
            let budget_items: Vec<_> = items
                .iter()
                .filter(|i| i.kind == attention::AttentionKind::Budget)
                .collect();
            assert_eq!(budget_items.len(), 1, "expected one budget attention item");
            assert_eq!(budget_items[0].id, "budget:theuth");
            assert_eq!(budget_items[0].agent.as_deref(), Some("theuth"));
            assert!(
                budget_items[0]
                    .detail
                    .as_deref()
                    .is_some_and(|d| d.starts_with("wakes held")),
                "detail: {:?}",
                budget_items[0].detail
            );
            assert_eq!(score::base_class(budget_items[0]), score::BaseClass::Yours);

            // DeliverWake to theuth is held while at the cap.
            let actor = Roster::spawn(r);
            let err = actor
                .ask(DeliverWake {
                    agent: AgentName::DEFAULT.to_owned(),
                    wake: tasks::Wake {
                        id: "w-root-cap".into(),
                        agent: AgentName::DEFAULT.to_owned(),
                        task: None,
                        reason: tasks::WakeReason::Assigned,
                        key: "k-root-cap".into(),
                        count: 1,
                        claimed_by: None,
                        created_ms: now_ms(),
                        body: None,
                    },
                    task: None,
                    comments: vec![],
                })
                .await
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("held") && err.contains("budget"),
                "expected wake held for budget cap, got: {err}"
            );

            // Raising the budget lifts the hold.
            let mut raised = actor.ask(GetAgent("theuth".into())).await.unwrap();
            raised.budget = Budget::Monthly {
                amount: 20.0,
                currency: "USD".into(),
            };
            actor.ask(PutAgent(raised)).await.unwrap();
            // Now DeliverWake is no longer held by budget (fails only because no agent actor runs).
            let err_after = actor
                .ask(DeliverWake {
                    agent: AgentName::DEFAULT.to_owned(),
                    wake: tasks::Wake {
                        id: "w-root-after".into(),
                        agent: AgentName::DEFAULT.to_owned(),
                        task: None,
                        reason: tasks::WakeReason::Assigned,
                        key: "k-root-after".into(),
                        count: 1,
                        claimed_by: None,
                        created_ms: now_ms(),
                        body: None,
                    },
                    task: None,
                    comments: vec![],
                })
                .await
                .unwrap_err()
                .to_string();
            assert!(
                !err_after.contains("budget"),
                "raising budget should lift wake hold, got: {err_after}"
            );

            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn comment_wake_carries_new_comments_and_truncates_utf8_safely() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            let _guard = RegistryGuard::new(&[
                ROSTER_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
                agent::AGENT_ACTOR,
            ]);
            let data = tmp("comment-wake-text");
            std::fs::write(data.join(file::DIR).join("ops.md"), "Ops.\n").unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
            let sink = Sink::spawn(Sink { tx });
            rt.subscribe::<Sink, agent::AgentEvent>(&sink).await;

            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let shared = r.shared.clone();
            let roster_actor = Roster::spawn(r);
            roster_actor.register(ROSTER_ACTOR).unwrap();
            tasks_actor
                .ask(tasks::RegisterDeskRouter(Arc::new(Desks(shared))))
                .await
                .unwrap();

            let next_wake_text =
                async |rx: &mut tokio::sync::mpsc::UnboundedReceiver<agent::AgentEvent>| {
                    tokio::time::timeout(Duration::from_secs(5), async {
                        while let Some(ev) = rx.recv().await {
                            if let agent::AgentEvent::TurnStarted { session, text, .. } = ev
                                && session == s0
                                && text.starts_with("Wake:")
                            {
                                return text;
                            }
                        }
                        panic!("event channel closed before Wake TurnStarted");
                    })
                    .await
                    .expect("timed out waiting for Wake TurnStarted on desk")
                };

            let finish_active_wake = async |tasks_actor: &ActorRef<tasks::Tasks>,
                                            roster_actor: &ActorRef<Roster>,
                                            task_id: &tasks::TaskId,
                                            reply: bool| {
                if reply {
                    tasks_actor
                        .ask(tasks::CommentTask {
                            id: task_id.clone(),
                            text: "acknowledged".into(),
                            progress: false,
                            actor: "agent:ops".into(),
                            session: Some(s0.to_string()),
                        })
                        .await
                        .unwrap();
                } else {
                    tasks_actor
                        .ask(tasks::NoteDisposition {
                            id: task_id.clone(),
                            text: "continuing:child".into(),
                            actor: "agent:ops".into(),
                            session: Some(s0.to_string()),
                        })
                        .await
                        .unwrap();
                }
                roster_actor
                    .tell(agent::AgentEvent::TurnFinished {
                        session: s0,
                        turn: runtime::TurnId::new(),
                        stop_reason: "end_turn".into(),
                        usage: agent::Usage::default(),
                        context: 0,
                    })
                    .await
                    .unwrap();
                // Wait for Roster's TurnFinished handler to finish the wake on Tasks.
                for _ in 0..50 {
                    if tasks_actor
                        .ask(tasks::ClaimedWake(s0.to_string()))
                        .await
                        .unwrap()
                        .is_none()
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };

            // 1. Create task in todo and drain the initial `assigned` wake.
            let task = ops_task(&tasks_actor).await;
            tasks_actor
                .tell(tasks::Unpaused("ops".into()))
                .await
                .unwrap();
            let assigned_text = next_wake_text(&mut events).await;
            assert!(
                assigned_text.contains("Reason: assigned."),
                "{assigned_text}"
            );
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: task.id.clone(),
                    session: s0.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            finish_active_wake(&tasks_actor, &roster_actor, &task.id, false).await;
            // 2. Single comment from another actor produces a comment wake carrying the text.
            tasks_actor
                .ask(tasks::CommentTask {
                    id: task.id.clone(),
                    text: "Please check staging cert expiry.".into(),
                    progress: false,
                    actor: "user".into(),
                    session: None,
                })
                .await
                .unwrap();
            tasks_actor
                .tell(tasks::Unpaused("ops".into()))
                .await
                .unwrap();
            let one_text = next_wake_text(&mut events).await;
            assert!(one_text.contains("Reason: comment."), "{one_text}");
            assert!(
                one_text.contains("Please check staging cert expiry."),
                "comment wake must include the comment text: {one_text}"
            );
            assert!(
                one_text.contains("user"),
                "comment wake must include author: {one_text}"
            );
            finish_active_wake(&tasks_actor, &roster_actor, &task.id, true).await;

            // 3. Two comments before dispatch → both included, and prior already-woken comment is not repeated.
            tasks_actor
                .ask(tasks::CommentTask {
                    id: task.id.clone(),
                    text: "Second note: keep replicas at 3.".into(),
                    progress: false,
                    actor: "user".into(),
                    session: None,
                })
                .await
                .unwrap();
            tasks_actor
                .ask(tasks::CommentTask {
                    id: task.id.clone(),
                    text: "Third note: ping lead when done.".into(),
                    progress: false,
                    actor: "agent:lead".into(),
                    session: None,
                })
                .await
                .unwrap();
            tasks_actor
                .tell(tasks::Unpaused("ops".into()))
                .await
                .unwrap();
            let two_text = next_wake_text(&mut events).await;
            assert!(two_text.contains("Reason: comment."), "{two_text}");
            assert!(
                two_text.contains("Second note: keep replicas at 3."),
                "{two_text}"
            );
            assert!(
                two_text.contains("Third note: ping lead when done."),
                "{two_text}"
            );
            assert!(
                !two_text.contains("Please check staging cert expiry."),
                "older already-delivered comment should not repeat: {two_text}"
            );
            finish_active_wake(&tasks_actor, &roster_actor, &task.id, true).await;

            // 4. Multi-byte UTF-8 cap/truncation: earlier comment omitted, newest truncated safely on char boundary.
            tasks_actor
                .ask(tasks::CommentTask {
                    id: task.id.clone(),
                    text: "Earlier short comment that must be omitted.".into(),
                    progress: false,
                    actor: "user".into(),
                    session: None,
                })
                .await
                .unwrap();
            let big = "é→ü".repeat(2000);
            tasks_actor
                .ask(tasks::CommentTask {
                    id: task.id.clone(),
                    text: big,
                    progress: false,
                    actor: "user".into(),
                    session: None,
                })
                .await
                .unwrap();
            tasks_actor
                .tell(tasks::Unpaused("ops".into()))
                .await
                .unwrap();
            let cap_text = next_wake_text(&mut events).await;
            assert!(cap_text.contains("<comments>"), "{cap_text}");
            assert!(
                cap_text.contains("omitted"),
                "must report omitted count: {cap_text}"
            );
            assert!(
                !cap_text.contains("Earlier short comment that must be omitted."),
                "older comment should be omitted under cap: {cap_text}"
            );
            assert!(
                cap_text.contains("é→ü"),
                "newest multi-byte comment must appear: {cap_text}"
            );
            let start = cap_text.find("<comments>").unwrap();
            let end = cap_text.find("</comments>").unwrap();
            let body = &cap_text[start + "<comments>".len()..end];
            assert!(
                body.chars().count() <= 4200,
                "comments block must be capped: {} chars",
                body.chars().count()
            );

            roster_actor.kill();
            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn continuing_child_final_report_wakes_checkout_holder_for_task() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            struct Cleanup(&'static [&'static str]);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    unregister(self.0);
                }
            }
            let _cleanup = Cleanup(&[
                ROSTER_ACTOR,
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);
            let data = tmp("continuing-child-report");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 2\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let shared = r.shared.clone();
            let roster_actor = Roster::spawn(r);
            roster_actor.register(ROSTER_ACTOR).unwrap();
            rt.subscribe::<Roster, agent::AgentEvent>(&roster_actor)
                .await;
            tasks_actor
                .ask(tasks::RegisterDeskRouter(Arc::new(Desks(shared))))
                .await
                .unwrap();

            let s1 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s1".into(),
                })
                .await
                .unwrap();
            let child = runtime::SessionId::new();
            let store = agents.ask(agent::DurableStore).await.unwrap();
            store
                .create_session(child, "test/m", Some(s1), Some("worker"), None)
                .await
                .unwrap();

            let t = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t.id.clone(),
                    session: s1.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            tasks_actor
                .ask(tasks::NoteDisposition {
                    id: t.id.clone(),
                    text: format!("continuing:session:{child}"),
                    actor: "agent:ops".into(),
                    session: Some(s1.to_string()),
                })
                .await
                .unwrap();
            // Clear the initial assigned wake so we observe only the wake caused by child's final report.
            let tstore = tasks::store::Store::open(&data.join(tasks::DB))
                .await
                .unwrap();
            for w in tstore.wakes().await.unwrap() {
                let _ = tasks_actor.tell(tasks::FinishWake(w)).await;
            }
            // Subscribe to AgentEvent to observe the wake delivered to ops desk.
            let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
            let sink = Sink::spawn(Sink { tx });
            rt.subscribe::<Sink, agent::AgentEvent>(&sink).await;

            // Child finishes with a final report (`end_turn`).
            roster_actor
                .tell(agent::AgentEvent::TurnFinished {
                    session: child,
                    turn: runtime::TurnId::new(),
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            let woke_text = tokio::time::timeout(Duration::from_secs(3), async {
                while let Some(ev) = events.recv().await {
                    if let agent::AgentEvent::TurnStarted { session, text, .. } = ev
                        && session == s0
                        && text.starts_with("Wake:")
                        && text.contains(&t.id.0)
                    {
                        return text;
                    }
                }
                panic!("event channel closed before wake arrived");
            })
            .await
            .expect("owner desk must be woken for the task when continuing child finishes");

            assert!(
                woke_text.contains("children_completed") || woke_text.contains("resumed"),
                "wake should carry completion reason for task: {woke_text}"
            );
            let streams_count = roster_actor
                .ask(Peek(|r: &mut Roster| r.desks["ops"].streams.len()))
                .await
                .unwrap();
            assert_eq!(
                streams_count, 0,
                "no second stream should already be running on the task"
            );

            roster_actor.kill();
            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn continuing_child_dying_fences_checkout_and_queues_resume() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            struct Cleanup(&'static [&'static str]);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    unregister(self.0);
                }
            }
            let _cleanup = Cleanup(&[
                ROSTER_ACTOR,
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);
            let data = tmp("continuing-child-died");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 2\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let roster_actor = Roster::spawn(r);
            roster_actor.register(ROSTER_ACTOR).unwrap();
            rt.subscribe::<Roster, ::tools::ReminderEvent>(&roster_actor)
                .await;
            rt.subscribe::<Roster, agent::AgentEvent>(&roster_actor)
                .await;

            let s1 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s1".into(),
                })
                .await
                .unwrap();
            let child = runtime::SessionId::new();
            let store = agents.ask(agent::DurableStore).await.unwrap();
            store
                .create_session(child, "test/m", Some(s1), Some("worker"), None)
                .await
                .unwrap();
            let t = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t.id.clone(),
                    session: s1.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            tasks_actor
                .ask(tasks::NoteDisposition {
                    id: t.id.clone(),
                    text: format!("continuing:session:{child}"),
                    actor: "agent:ops".into(),
                    session: Some(s1.to_string()),
                })
                .await
                .unwrap();
            let tstore = tasks::store::Store::open(&data.join(tasks::DB))
                .await
                .unwrap();
            for w in tstore.wakes().await.unwrap() {
                let _ = tasks_actor.tell(tasks::FinishWake(w)).await;
            }

            // Child dies (ends with stop_reason="error", no final report).
            roster_actor
                .tell(agent::AgentEvent::TurnFinished {
                    session: child,
                    turn: runtime::TurnId::new(),
                    stop_reason: "error".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            let mut fenced = false;
            for _ in 0..40 {
                let now = tasks_actor.ask(tasks::GetTask(t.id.clone())).await.unwrap();
                if now
                    .checkout
                    .as_ref()
                    .is_some_and(|c| c.orphaned && c.epoch == 2)
                {
                    fenced = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(fenced, "dying continuing child must fence the checkout");

            let wakes = tstore.wakes().await.unwrap();
            assert!(
                wakes.iter().any(|w| {
                    w.task.as_ref() == Some(&t.id) && w.reason == tasks::WakeReason::Resume
                }),
                "dying continuing child must queue a Resume wake: {wakes:?}"
            );

            roster_actor.kill();
            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn continuing_backstop_reminder_firing_fences_checkout_and_queues_resume() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            struct Cleanup(&'static [&'static str]);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    unregister(self.0);
                }
            }
            let _cleanup = Cleanup(&[
                ROSTER_ACTOR,
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);
            let data = tmp("continuing-reminder-fired");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 2\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let roster_actor = Roster::spawn(r);
            roster_actor.register(ROSTER_ACTOR).unwrap();
            rt.subscribe::<Roster, ::tools::ReminderEvent>(&roster_actor)
                .await;

            let s1 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s1".into(),
                })
                .await
                .unwrap();
            let child = runtime::SessionId::new();
            let store = agents.ask(agent::DurableStore).await.unwrap();
            store
                .create_session(child, "test/m", Some(s1), Some("worker"), None)
                .await
                .unwrap();
            let t = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t.id.clone(),
                    session: s1.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            tasks_actor
                .ask(tasks::NoteDisposition {
                    id: t.id.clone(),
                    text: format!("continuing:session:{child} reminder:r-backstop"),
                    actor: "agent:ops".into(),
                    session: Some(s1.to_string()),
                })
                .await
                .unwrap();
            let tstore = tasks::store::Store::open(&data.join(tasks::DB))
                .await
                .unwrap();
            for w in tstore.wakes().await.unwrap() {
                let _ = tasks_actor.tell(tasks::FinishWake(w)).await;
            }

            // Fire the backstop reminder event on the runtime bus.
            rt.publish(::tools::ReminderEvent::Fired {
                session: s1,
                id: "r-backstop".into(),
            })
            .await;

            let mut fenced = false;
            for _ in 0..40 {
                let now = tasks_actor.ask(tasks::GetTask(t.id.clone())).await.unwrap();
                if now
                    .checkout
                    .as_ref()
                    .is_some_and(|c| c.orphaned && c.epoch == 2)
                {
                    fenced = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(
                fenced,
                "firing backstop reminder named in continuing disposition must fence checkout"
            );

            let wakes = tstore.wakes().await.unwrap();
            assert!(
                wakes.iter().any(|w| {
                    w.task.as_ref() == Some(&t.id) && w.reason == tasks::WakeReason::Resume
                }),
                "firing backstop reminder must queue a Resume wake: {wakes:?}"
            );

            roster_actor.kill();
            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn after_resume_checkout_child_reply_reaches_new_session() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            struct Cleanup(&'static [&'static str]);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    unregister(self.0);
                }
            }
            let _cleanup = Cleanup(&[
                ROSTER_ACTOR,
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);
            let data = tmp("resume-reparent-child");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 3\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            agents
                .ask(agent::SetCommunication {
                    session: None,
                    enabled: true,
                })
                .await
                .unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let s1 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s1".into(),
                })
                .await
                .unwrap();
            let s2 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s2".into(),
                })
                .await
                .unwrap();
            // Spawn a child under s1.
            let (_, child, _) = agents
                .ask(agent::supervisor::SpawnChild {
                    parent: s1,
                    name: Some("worker".into()),
                    role: None,
                    task: "do work".into(),
                    agent: None,
                    cwd: None,
                    model: None,
                    effort: None,
                    cap: None,
                    skills: Vec::new(),
                    call_id: String::new(),
                    progress: true,
                    profiles: None,
                })
                .await
                .unwrap();

            let t = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t.id.clone(),
                    session: s1.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            tasks_actor
                .ask(tasks::NoteDisposition {
                    id: t.id.clone(),
                    text: format!("continuing:session:{child}"),
                    actor: "agent:ops".into(),
                    session: Some(s1.to_string()),
                })
                .await
                .unwrap();

            // Fence s1 (as when the deferred fence triggers), then resume stream s2 checks out t.
            tasks_actor
                .tell(tasks::ContinuingChildFailed {
                    child: child.to_string(),
                    reason: Some("backstop fence for resume".into()),
                })
                .await
                .unwrap();
            for _ in 0..40 {
                let cur = tasks_actor.ask(tasks::GetTask(t.id.clone())).await.unwrap();
                if cur.checkout.as_ref().is_some_and(|c| c.orphaned) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t.id.clone(),
                    session: s2.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();

            // Child resolving "parent" must resolve to s2 (the new checkout holder), not s1.
            let resolved = agents
                .ask(agent::supervisor::Resolve {
                    from: child,
                    to: vec!["parent".into()],
                })
                .await
                .unwrap();
            assert_eq!(
                resolved,
                vec![Ok(format!("session:{s2}"))],
                "after resume checkout, child's parent must re-point to new session s2"
            );

            // And a message sent by child to "parent" must reach s2 (and s2 owns child in ListAgents).
            let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
            let sink = Sink::spawn(Sink { tx });
            rt.subscribe::<Sink, agent::AgentEvent>(&sink).await;

            let delivered = agents
                .ask(agent::supervisor::Deliver {
                    from: child,
                    to: "parent".into(),
                    text: "child report for resumed parent".into(),
                    await_reply: false,
                    reply_to: None,
                    request_id: None,
                    admitted: rt.shutdown.child_token(),
                })
                .await
                .unwrap();
            assert_eq!(delivered.receipt.to, format!("session:{s2}"));

            let got_on_s2 = tokio::time::timeout(Duration::from_secs(3), async {
                while let Some(ev) = events.recv().await {
                    match ev {
                        agent::AgentEvent::TurnStarted { session, text, .. }
                        | agent::AgentEvent::MessageDelivered { session, text, .. }
                            if session == s2
                                && text.contains("child report for resumed parent") =>
                        {
                            return true;
                        }
                        _ => {}
                    }
                }
                false
            })
            .await
            .unwrap_or(false);
            assert!(got_on_s2, "child reply must be delivered to new session s2");

            let s2_kids = agents.ask(agent::ListAgents { session: s2 }).await.unwrap();
            assert!(
                s2_kids.iter().any(|k| k.id == child),
                "new session s2 must have parent authority over child: {s2_kids:?}"
            );

            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// Follow-up (01a24e0b-b380): same session creates, checks out, and records
    /// `continuing:session:<live child>` before an `assigned` wake is delivered;
    /// when the turn ends without restating the disposition, there is no nudge,
    /// the row stays `doing`, and checkout epoch is unchanged.
    /// Negative case: when the child has already ended, the same flow nudges
    /// then blocks with `no continuation`.
    #[test]
    fn assigned_wake_for_same_session_with_live_continuing_child_does_not_nudge_or_block() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            struct Cleanup(&'static [&'static str]);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    unregister(self.0);
                }
            }
            let _cleanup = Cleanup(&[
                ROSTER_ACTOR,
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);
            let data = tmp("assigned-wake-live-continuing");
            std::fs::write(data.join(file::DIR).join("ops.md"), "Ops.\n").unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let shared = r.shared.clone();
            let roster_actor = Roster::spawn(r);
            roster_actor.register(ROSTER_ACTOR).unwrap();
            tasks_actor
                .ask(tasks::RegisterDeskRouter(Arc::new(Desks(shared))))
                .await
                .unwrap();

            // Create a separate live session to act as the continuing child (not a direct
            // descendant of s0, so `live_child(&s, &kids)` cannot mask a broken disposition check).
            let live_child = agents
                .ask(agent::CreateSession {
                    options: agent::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            // Mark `live_child` as actively running a turn in Agents.
            agents
                .tell(agent::AgentEvent::TurnStarted {
                    session: live_child,
                    turn: runtime::TurnId::new(),
                    text: "working".into(),
                    model: "test/m".into(),
                    turn_seq: 1,
                    channel: None,
                })
                .await
                .unwrap();

            // 1. Positive case: s0 creates, checks out, and records continuing:session:<live_child>,
            //    all BEFORE the `assigned` wake is delivered to s0.
            let t_live = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t_live.id.clone(),
                    session: s0.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            tasks_actor
                .ask(tasks::NoteDisposition {
                    id: t_live.id.clone(),
                    text: format!("continuing:session:{live_child}"),
                    actor: "agent:ops".into(),
                    session: Some(s0.to_string()),
                })
                .await
                .unwrap();

            let t_live_now = tasks_actor
                .ask(tasks::GetTask(t_live.id.clone()))
                .await
                .unwrap();
            let wake_live = tasks::Wake {
                id: "w-assigned-live".into(),
                agent: "ops".into(),
                task: Some(t_live.id.clone()),
                reason: tasks::WakeReason::Assigned,
                key: tasks::Wake::key_of("ops", Some(&t_live.id), tasks::WakeReason::Assigned),
                count: 1,
                claimed_by: Some(s0.to_string()),
                created_ms: 0,
                body: None,
            };
            roster_actor
                .ask(DeliverWake {
                    agent: "ops".into(),
                    wake: wake_live,
                    task: Some(t_live_now),
                    comments: vec![],
                })
                .await
                .unwrap();

            // Turn ends without restating the disposition.
            roster_actor
                .tell(agent::AgentEvent::TurnFinished {
                    session: s0,
                    turn: runtime::TurnId::new(),
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            // Let TurnFinished settle.
            let serving_after = roster_actor
                .ask(Peek(|r: &mut Roster| r.desks["ops"].serving.clone()))
                .await
                .unwrap();
            assert!(
                serving_after.is_none(),
                "assigned wake with live continuing child must be handled (no nudge): {serving_after:?}"
            );

            let t_live_after = tasks_actor
                .ask(tasks::GetTask(t_live.id.clone()))
                .await
                .unwrap();
            assert_eq!(
                t_live_after.state,
                tasks::TaskState::Doing,
                "row must stay doing"
            );
            let co = t_live_after
                .checkout
                .as_ref()
                .expect("checkout must remain held");
            assert_eq!(co.session, s0.to_string());
            assert_eq!(co.epoch, 1, "checkout epoch must be unchanged");
            assert!(!co.orphaned, "checkout must stay unfenced");
            let evts = tasks_actor
                .ask(tasks::TaskEvents(t_live.id.clone()))
                .await
                .unwrap();
            assert!(
                !evts
                    .iter()
                    .any(|e| { e.after.as_deref().is_some_and(|a| a.contains("nudged:")) }),
                "must not nudge when continuing child is alive: {evts:?}"
            );

            // 2. Negative case: same flow, but the continuing child has already ended.
            let ended_child = agents
                .ask(agent::CreateSession {
                    options: agent::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            agents
                .tell(agent::AgentEvent::TurnFinished {
                    session: ended_child,
                    turn: runtime::TurnId::new(),
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            let t_dead = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t_dead.id.clone(),
                    session: s0.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            tasks_actor
                .ask(tasks::NoteDisposition {
                    id: t_dead.id.clone(),
                    text: format!("continuing:session:{ended_child}"),
                    actor: "agent:ops".into(),
                    session: Some(s0.to_string()),
                })
                .await
                .unwrap();

            let t_dead_now = tasks_actor
                .ask(tasks::GetTask(t_dead.id.clone()))
                .await
                .unwrap();
            let wake_dead = tasks::Wake {
                id: "w-assigned-dead".into(),
                agent: "ops".into(),
                task: Some(t_dead.id.clone()),
                reason: tasks::WakeReason::Assigned,
                key: tasks::Wake::key_of("ops", Some(&t_dead.id), tasks::WakeReason::Assigned),
                count: 1,
                claimed_by: Some(s0.to_string()),
                created_ms: 0,
                body: None,
            };
            roster_actor
                .ask(DeliverWake {
                    agent: "ops".into(),
                    wake: wake_dead,
                    task: Some(t_dead_now),
                    comments: vec![],
                })
                .await
                .unwrap();

            // First turn end -> nudged.
            roster_actor
                .tell(agent::AgentEvent::TurnFinished {
                    session: s0,
                    turn: runtime::TurnId::new(),
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            let nudged = roster_actor
                .ask(Peek(|r: &mut Roster| {
                    r.desks["ops"].serving.as_ref().is_some_and(|s| s.nudged)
                }))
                .await
                .unwrap();
            assert!(
                nudged,
                "ended continuing child must still trigger a nudge on first turn end"
            );

            // Second turn end with still no new disposition -> blocked: no continuation.
            roster_actor
                .tell(agent::AgentEvent::TurnFinished {
                    session: s0,
                    turn: runtime::TurnId::new(),
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            let mut last = None;
            for _ in 0..40 {
                let now = tasks_actor
                    .ask(tasks::GetTask(t_dead.id.clone()))
                    .await
                    .unwrap();
                let is_blocked = now.state == tasks::TaskState::Blocked
                    && now.blockers.iter().any(|b| b == "no continuation")
                    && now.checkout.is_none();
                last = Some(now);
                if is_blocked {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            let last = last.unwrap();
            assert_eq!(
                last.state,
                tasks::TaskState::Blocked,
                "ended continuing child must still block with 'no continuation' after nudge: {last:?}"
            );
            assert!(
                last.blockers.iter().any(|b| b == "no continuation"),
                "expected 'no continuation' blocker: {last:?}"
            );
            assert!(last.checkout.is_none(), "blocked task must drop checkout");

            roster_actor.kill();
            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// B4 (tool validation): `task_update` with `continuing:session:<id>` refuses
    /// non-descendants (root chat, unrelated session, self) and refuses when the
    /// caller does not hold the task's checkout; accepts a direct child or
    /// grandchild of the checkout holder and qualifies bare `reminder:<rid>`.
    #[test]
    fn task_update_continuing_session_validates_descendant_and_checkout_and_qualifies_reminder() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            struct Cleanup(&'static [&'static str]);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    unregister(self.0);
                }
            }
            let _cleanup = Cleanup(&[
                ROSTER_ACTOR,
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
                ::tools::REGISTRY_ACTOR,
                ::tools::APPROVAL_ACTOR,
                ::tools::ASK_ACTOR,
                ::tools::JOBS_ACTOR,
            ]);
            let data = tmp("b4-continuing-validate");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 2\n---\nOps.\n",
            )
            .unwrap();
            let cfg = figment::Figment::new()
                .merge(("tools.approvals", false))
                .merge(("tools.login_path", false));
            let rt = Runtime::new(cfg, data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let reg = ::tools::registry::start(&rt).await.unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let shared = r.shared.clone();
            let roster_actor = Roster::spawn(r);
            roster_actor.register(ROSTER_ACTOR).unwrap();
            tasks_actor
                .ask(tasks::RegisterDeskRouter(Arc::new(Desks(shared))))
                .await
                .unwrap();

            let store = agents.ask(agent::DurableStore).await.unwrap();
            let root_chat = runtime::SessionId::new();
            store
                .create_session(root_chat, "test/m", None, Some("root"), None)
                .await
                .unwrap();
            let other_root = runtime::SessionId::new();
            store
                .create_session(other_root, "test/m", None, Some("other"), None)
                .await
                .unwrap();
            let s1 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s1".into(),
                })
                .await
                .unwrap();
            let child = runtime::SessionId::new();
            store
                .create_session(child, "test/m", Some(s1), Some("worker"), None)
                .await
                .unwrap();
            let grandchild = runtime::SessionId::new();
            store
                .create_session(grandchild, "test/m", Some(child), Some("sub"), None)
                .await
                .unwrap();

            let t = ops_task(&tasks_actor).await;
            let call_update = |id: &str, session: runtime::SessionId, by: String| {
                let reg = reg.clone();
                let tid = t.id.clone();
                let cid = id.to_owned();
                async move {
                    reg.ask(::tools::Invoke(::tools::ToolCall {
                        id: cid,
                        name: "task_update".into(),
                        args: serde_json::json!({
                            "id": tid,
                            "disposition": { "type": "continuing", "by": by }
                        }),
                        session,
                        quiet: true,
                    }))
                    .await
                    .unwrap()
                }
            };

            // Before checkout: naming even a valid child is refused.
            let pre_co = call_update("c0", s1, format!("session:{child}")).await;
            assert!(
                pre_co.is_error,
                "continuing:session without checkout must be refused: {}",
                pre_co.content
            );

            // Check out `t` on `s1`.
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t.id.clone(),
                    session: s1.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();

            // Naming owner's root chat (non-descendant) is refused.
            let bad_root = call_update("c1", s1, format!("session:{root_chat}")).await;
            assert!(
                bad_root.is_error,
                "naming root chat as continuing:session must be refused: {}",
                bad_root.content
            );

            // Naming an unrelated session is refused.
            let bad_other = call_update("c2", s1, format!("session:{other_root}")).await;
            assert!(
                bad_other.is_error,
                "naming unrelated session must be refused: {}",
                bad_other.content
            );

            // Naming self (`s1`) or parent (`s0`) is refused.
            let bad_self = call_update("c3", s1, format!("session:{s1}")).await;
            assert!(
                bad_self.is_error,
                "naming self must be refused: {}",
                bad_self.content
            );
            let bad_parent = call_update("c4", s1, format!("session:{s0}")).await;
            assert!(
                bad_parent.is_error,
                "naming parent desk must be refused: {}",
                bad_parent.content
            );

            // Naming a direct child with bare reminder succeeds and qualifies reminder.
            let ok_child = call_update("c5", s1, format!("session:{child} reminder:r9")).await;
            assert!(
                !ok_child.is_error,
                "descendant child must succeed: {}",
                ok_child.content
            );
            let evts = tasks_actor
                .ask(tasks::TaskEvents(t.id.clone()))
                .await
                .unwrap();
            let last_disp = evts
                .iter()
                .rev()
                .find(|e| e.field == "disposition")
                .and_then(|e| e.after.as_deref());
            assert_eq!(
                last_disp,
                Some(format!("continuing:session:{child} reminder:{s1}/r9").as_str()),
                "bare reminder must be qualified with recording session"
            );

            // Naming a grandchild (transitive descendant) also succeeds.
            let ok_grand = call_update("c6", s1, format!("session:{grandchild}")).await;
            assert!(
                !ok_grand.is_error,
                "grandchild descendant must succeed: {}",
                ok_grand.content
            );

            roster_actor.kill();
            tasks_actor.kill();
            reg.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// B4 (roster): a parentless session's `TurnFinished` (whether `end_turn`
    /// or `error`) is never treated as a continuing child report — it never
    /// wakes a task, never writes into a task thread, and never fences a task.
    #[test]
    fn parentless_session_turn_end_is_not_treated_as_child_report() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            struct Cleanup(&'static [&'static str]);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    unregister(self.0);
                }
            }
            let _cleanup = Cleanup(&[
                ROSTER_ACTOR,
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);
            let data = tmp("b4-parentless-turn-end");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 2\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let shared = r.shared.clone();
            let roster_actor = Roster::spawn(r);
            roster_actor.register(ROSTER_ACTOR).unwrap();
            rt.subscribe::<Roster, agent::AgentEvent>(&roster_actor)
                .await;
            tasks_actor
                .ask(tasks::RegisterDeskRouter(Arc::new(Desks(shared))))
                .await
                .unwrap();

            let s1 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s1".into(),
                })
                .await
                .unwrap();
            // Create a parentless root chat session (parent = None).
            let root_chat = runtime::SessionId::new();
            let store = agents.ask(agent::DurableStore).await.unwrap();
            store
                .create_session(root_chat, "test/m", None, Some("owner-root"), None)
                .await
                .unwrap();

            let t = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t.id.clone(),
                    session: s1.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            // Even if a raw disposition named `root_chat`, its TurnFinished must be ignored.
            tasks_actor
                .ask(tasks::NoteDisposition {
                    id: t.id.clone(),
                    text: format!("continuing:session:{root_chat}"),
                    actor: "agent:ops".into(),
                    session: Some(s1.to_string()),
                })
                .await
                .unwrap();
            let tstore = tasks::store::Store::open(&data.join(tasks::DB))
                .await
                .unwrap();
            for w in tstore.wakes().await.unwrap() {
                let _ = tasks_actor.tell(tasks::FinishWake(w)).await;
            }
            let events_before = tasks_actor
                .ask(tasks::TaskEvents(t.id.clone()))
                .await
                .unwrap()
                .len();

            // Parentless root session ends with `end_turn` and then `error`.
            roster_actor
                .tell(agent::AgentEvent::TurnFinished {
                    session: root_chat,
                    turn: runtime::TurnId::new(),
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            roster_actor
                .tell(agent::AgentEvent::TurnFinished {
                    session: root_chat,
                    turn: runtime::TurnId::new(),
                    stop_reason: "error".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            // Flush both Roster and Tasks mailboxes.
            let _ = roster_actor.ask(Peek(|_: &mut Roster| ())).await;
            let after = tasks_actor.ask(tasks::GetTask(t.id.clone())).await.unwrap();
            let co = after.checkout.expect("checkout kept");
            assert!(
                !co.orphaned && co.epoch == 1,
                "parentless session turn end must not fence checkout: {co:?}"
            );
            let wakes = tstore.wakes().await.unwrap();
            assert!(
                wakes.is_empty(),
                "parentless session turn end must not queue any wake: {wakes:?}"
            );
            let events_after = tasks_actor
                .ask(tasks::TaskEvents(t.id.clone()))
                .await
                .unwrap();
            assert_eq!(
                events_after.len(),
                events_before,
                "parentless session turn end must not write a note into the task thread: {events_after:?}"
            );

            roster_actor.kill();
            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    /// N5 (M1 + M2 in roster): driving a real `close_stream` sends
    /// `ReleaseStreamLive { live_sessions }` to Tasks — keeping the checkout
    /// unfenced when the continuing child is alive and fencing it (with Resume)
    /// when the continuing child is dead.
    #[test]
    fn close_stream_release_stream_live_keeps_checkout_with_live_child_and_fences_with_dead_child()
    {
        with_engine_lock(async {
            use runtime::Plugin as _;
            struct Cleanup(&'static [&'static str]);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    unregister(self.0);
                }
            }
            let _cleanup = Cleanup(&[
                ROSTER_ACTOR,
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);
            let data = tmp("n5-close-stream-release-live");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 3\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let shared = r.shared.clone();
            let roster_actor = Roster::spawn(r);
            roster_actor.register(ROSTER_ACTOR).unwrap();
            tasks_actor
                .ask(tasks::RegisterDeskRouter(Arc::new(Desks(shared))))
                .await
                .unwrap();

            let tstore = tasks::store::Store::open(&data.join(tasks::DB))
                .await
                .unwrap();

            // 1. Live child case: fork stream s1, register it on the desk, mark child active.
            let s1 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s1".into(),
                })
                .await
                .unwrap();
            let live_child = agents
                .ask(agent::CreateSession {
                    options: agent::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            agents
                .tell(agent::AgentEvent::TurnStarted {
                    session: live_child,
                    turn: runtime::TurnId::new(),
                    text: "working".into(),
                    model: "test/m".into(),
                    turn_seq: 1,
                    channel: None,
                })
                .await
                .unwrap();
            let t_live = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t_live.id.clone(),
                    session: s1.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            tasks_actor
                .ask(tasks::NoteDisposition {
                    id: t_live.id.clone(),
                    text: format!("continuing:session:{live_child}"),
                    actor: "agent:ops".into(),
                    session: Some(s1.to_string()),
                })
                .await
                .unwrap();
            for w in tstore.wakes().await.unwrap() {
                let _ = tasks_actor.tell(tasks::FinishWake(w)).await;
            }
            let wake_live = tasks::Wake {
                id: "w-s1".into(),
                agent: "ops".into(),
                task: Some(t_live.id.clone()),
                reason: tasks::WakeReason::Assigned,
                key: tasks::Wake::key_of("ops", Some(&t_live.id), tasks::WakeReason::Assigned),
                count: 1,
                claimed_by: Some(s1.to_string()),
                created_ms: 0,
                body: None,
            };
            roster_actor
                .ask(Peek(move |r: &mut Roster| {
                    let mut children = HashSet::new();
                    children.insert(live_child);
                    let serving = desk::Serving {
                        wake: wake_live,
                        state: Some(tasks::TaskState::Doing),
                        owner: Some(tasks::Owner::Agent("ops".into())),
                        events: 0,
                        nudged: false,
                        rounds: 0,
                        children,
                        logged_live_child: false,
                        turn_seen: true,
                    };
                    r.desks.get_mut("ops").unwrap().streams.insert(
                        s1,
                        desk::StreamServing {
                            label: "s1".into(),
                            serving,
                            working: false,
                            turns: 1,
                            start_cost_usd: 0.0,
                            pending_notes: Vec::new(),
                            waiting_next_ms: None,
                            last_outcome: None,
                        },
                    );
                }))
                .await
                .unwrap();

            // Drive a real `close_stream` for s1.
            roster_actor
                .ask(CloseStreamForTest {
                    name: "ops".into(),
                    session: s1,
                    summary: "continuing child running".into(),
                })
                .await
                .unwrap();
            let t_live_after = tasks_actor
                .ask(tasks::GetTask(t_live.id.clone()))
                .await
                .unwrap();
            let co_live = t_live_after.checkout.expect("live child keeps checkout");
            assert!(
                !co_live.orphaned && co_live.epoch == 1,
                "real close_stream with live continuing child must keep checkout unfenced: {co_live:?}"
            );
            assert!(
                !tstore.wakes().await.unwrap().iter().any(|w| {
                    w.task.as_ref() == Some(&t_live.id) && w.reason == tasks::WakeReason::Resume
                }),
                "no Resume wake while continuing child is live"
            );

            // 2. Dead child case: stream s2 with an ended child -> real close_stream fences & queues Resume.
            let s2 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s2".into(),
                })
                .await
                .unwrap();
            let dead_child = agents
                .ask(agent::CreateSession {
                    options: agent::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            agents
                .tell(agent::AgentEvent::TurnFinished {
                    session: dead_child,
                    turn: runtime::TurnId::new(),
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            let t_dead = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: t_dead.id.clone(),
                    session: s2.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            tasks_actor
                .ask(tasks::NoteDisposition {
                    id: t_dead.id.clone(),
                    text: format!("continuing:session:{dead_child}"),
                    actor: "agent:ops".into(),
                    session: Some(s2.to_string()),
                })
                .await
                .unwrap();
            for w in tstore.wakes().await.unwrap() {
                let _ = tasks_actor.tell(tasks::FinishWake(w)).await;
            }
            let wake_dead = tasks::Wake {
                id: "w-s2".into(),
                agent: "ops".into(),
                task: Some(t_dead.id.clone()),
                reason: tasks::WakeReason::Assigned,
                key: tasks::Wake::key_of("ops", Some(&t_dead.id), tasks::WakeReason::Assigned),
                count: 1,
                claimed_by: Some(s2.to_string()),
                created_ms: 0,
                body: None,
            };
            roster_actor
                .ask(Peek(move |r: &mut Roster| {
                    let serving = desk::Serving {
                        wake: wake_dead,
                        state: Some(tasks::TaskState::Doing),
                        owner: Some(tasks::Owner::Agent("ops".into())),
                        events: 0,
                        nudged: false,
                        rounds: 0,
                        children: HashSet::new(),
                        logged_live_child: false,
                        turn_seen: true,
                    };
                    r.desks.get_mut("ops").unwrap().streams.insert(
                        s2,
                        desk::StreamServing {
                            label: "s2".into(),
                            serving,
                            working: false,
                            turns: 1,
                            start_cost_usd: 0.0,
                            pending_notes: Vec::new(),
                            waiting_next_ms: None,
                            last_outcome: None,
                        },
                    );
                }))
                .await
                .unwrap();

            roster_actor
                .ask(CloseStreamForTest {
                    name: "ops".into(),
                    session: s2,
                    summary: "done".into(),
                })
                .await
                .unwrap();
            let mut fenced = false;
            for _ in 0..40 {
                let cur = tasks_actor
                    .ask(tasks::GetTask(t_dead.id.clone()))
                    .await
                    .unwrap();
                if cur
                    .checkout
                    .as_ref()
                    .is_some_and(|c| c.orphaned && c.epoch == 2)
                {
                    fenced = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(
                fenced,
                "real close_stream with dead continuing child must fence checkout"
            );
            assert!(
                tstore.wakes().await.unwrap().iter().any(|w| {
                    w.task.as_ref() == Some(&t_dead.id) && w.reason == tasks::WakeReason::Resume
                }),
                "real close_stream with dead continuing child must queue Resume"
            );

            roster_actor.kill();
            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    struct CloseStreamForTest {
        name: String,
        session: runtime::SessionId,
        summary: String,
    }

    impl Message<CloseStreamForTest> for Roster {
        type Reply = ();
        async fn handle(&mut self, m: CloseStreamForTest, _: &mut Context<Self, Self::Reply>) {
            self.close_stream(&m.name, m.session, &m.summary).await;
        }
    }

    /// N1 (close): when a continuing child of an archived parallel stream
    /// parks its result while the claiming task is `Doing` (so the unclaimed
    /// check suppresses immediate flush), closing the task with no new
    /// checkout flushes the parked result once to the owner desk (`s0`) and
    /// never to the archived stream (`s1`).
    #[test]
    fn parked_child_result_flushes_once_to_owner_desk_when_claiming_task_closes() {
        with_engine_lock(async {
            use runtime::Plugin as _;
            struct Cleanup(&'static [&'static str]);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    unregister(self.0);
                }
            }
            let _cleanup = Cleanup(&[
                ROSTER_ACTOR,
                agent::AGENT_ACTOR,
                tasks::TASKS_ACTOR,
                tasks::activity::ACTIVITY_ACTOR,
            ]);
            let data = tmp("n1-close-flushes-parked-to-owner-desk");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\nmemory: log\nstreams: 3\n---\nOps.\n",
            )
            .unwrap();
            let rt = Runtime::new(figment::Figment::new(), data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            agents
                .ask(agent::SetCommunication {
                    session: None,
                    enabled: true,
                })
                .await
                .unwrap();
            Box::new(tasks::TasksPlugin).start(&rt).await.unwrap();
            let tasks_actor = tasks::actor().expect("tasks up");
            let r = roster_on(rt.clone(), &data).await;
            let s0 = r.desks["ops"].session;
            let shared = r.shared.clone();
            let roster_actor = Roster::spawn(r);
            roster_actor.register(ROSTER_ACTOR).unwrap();
            tasks_actor
                .ask(tasks::RegisterDeskRouter(Arc::new(Desks(shared))))
                .await
                .unwrap();

            let astore = agents.ask(agent::DurableStore).await.unwrap();
            let s1 = agents
                .ask(agent::ForkStream {
                    desk: s0,
                    label: "s1".into(),
                })
                .await
                .unwrap();
            let (_, child, _) = agents
                .ask(agent::supervisor::SpawnChild {
                    parent: s1,
                    name: Some("worker".into()),
                    role: None,
                    task: "run".into(),
                    agent: None,
                    cwd: None,
                    model: None,
                    effort: None,
                    cap: None,
                    skills: Vec::new(),
                    call_id: String::new(),
                    progress: true,
                    profiles: None,
                })
                .await
                .unwrap();

            // Claim `child` on a Doing task checked out by `s1`.
            let task = ops_task(&tasks_actor).await;
            tasks_actor
                .ask(tasks::CheckoutTask {
                    id: task.id.clone(),
                    session: s1.to_string(),
                    actor: "agent:ops".into(),
                })
                .await
                .unwrap();
            tasks_actor
                .ask(tasks::NoteDisposition {
                    id: task.id.clone(),
                    text: format!("continuing:session:{child}"),
                    actor: "agent:ops".into(),
                    session: Some(s1.to_string()),
                })
                .await
                .unwrap();

            // Archive stream `s1` (and fence its checkout as closed stream does).
            agents
                .ask(agent::ArchiveSession {
                    session: s1,
                    archived: true,
                })
                .await
                .unwrap();
            tasks_actor
                .tell(tasks::ReleaseStream(s1.to_string()))
                .await
                .unwrap();
            // Synchronize behind ReleaseStream.
            let fenced = tasks_actor
                .ask(tasks::GetTask(task.id.clone()))
                .await
                .unwrap();
            assert!(
                fenced.checkout.as_ref().is_some_and(|c| c.orphaned),
                "s1 checkout must be fenced"
            );

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            struct Tap(tokio::sync::mpsc::UnboundedSender<agent::AgentEvent>);
            impl kameo::Actor for Tap {
                type Args = Self;
                type Error = std::convert::Infallible;
                async fn on_start(
                    args: Self,
                    _: kameo::actor::ActorRef<Self>,
                ) -> Result<Self, Self::Error> {
                    Ok(args)
                }
            }
            impl Message<agent::AgentEvent> for Tap {
                type Reply = ();
                async fn handle(
                    &mut self,
                    ev: agent::AgentEvent,
                    _: &mut Context<Self, Self::Reply>,
                ) {
                    let _ = self.0.send(ev);
                }
            }
            let tap_actor = Tap::spawn(Tap(tx));
            rt.subscribe::<Tap, agent::AgentEvent>(&tap_actor).await;

            // Child finishes while `s1` is archived and task still claims `child`.
            let report_body = "N1 close-task full parked child report payload";
            let ct = runtime::TurnId::new();
            agents
                .ask(agent::PeerTurnFinished {
                    session: child,
                    turn: ct,
                    scope: None,
                    text: report_body.into(),
                    stop_reason: "end_turn".into(),
                    tools: Vec::new(),
                })
                .await
                .unwrap();
            agents
                .tell(agent::AgentEvent::TurnFinished {
                    session: child,
                    turn: ct,
                    stop_reason: "end_turn".into(),
                    usage: agent::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            let _ = agents.ask(agent::ListActivity).await.unwrap();
            // Tasks hears ContinuingChildFinished, sees task still claims `child`, so does NOT flush yet.
            tasks_actor
                .ask(tasks::ContinuingChildFinished {
                    child: child.to_string(),
                    summary: Some("summary".into()),
                })
                .await
                .unwrap();
            let _ = agents.ask(agent::ListActivity).await.unwrap();
            assert_eq!(
                astore.parked_exchanges().await.unwrap().len(),
                1,
                "parked result must stay parked while claiming task is still Doing"
            );
            while let Ok(ev) = rx.try_recv() {
                if let agent::AgentEvent::TurnStarted { session, text, .. }
                | agent::AgentEvent::MessageDelivered { session, text, .. } = ev
                    && text.contains(report_body)
                {
                    panic!(
                        "parked result must not deliver before task closes or reparents (got {session})"
                    );
                }
            }

            // Close the claiming task with NO new checkout: must flush once to owner desk `s0`,
            // never to archived stream `s1`.
            tasks_actor
                .ask(tasks::MoveTask {
                    id: task.id.clone(),
                    state: tasks::TaskState::Done,
                    note: None,
                    done_because: None,
                    next: None,
                    actor: "user".into(),
                    session: None,
                })
                .await
                .unwrap();

            let mut delivered_to_desk = false;
            let mut s1_touched = false;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            while tokio::time::Instant::now() < deadline {
                match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                    Ok(Some(
                        agent::AgentEvent::TurnStarted { session, text, .. }
                        | agent::AgentEvent::MessageDelivered { session, text, .. },
                    )) if text.contains(report_body) => {
                        if session == s0 {
                            delivered_to_desk = true;
                            break;
                        }
                        if session == s1 {
                            s1_touched = true;
                        }
                    }
                    Ok(Some(_)) => {}
                    _ => break,
                }
            }
            assert!(
                !s1_touched,
                "archived stream s1 must never receive parked result on task close"
            );
            assert!(
                delivered_to_desk,
                "closing claiming task with no new checkout must flush parked result to owner desk s0"
            );
            assert!(
                astore.parked_exchanges().await.unwrap().is_empty(),
                "parked exchange must be cleared after flush"
            );

            // Verify no second delivery arrives.
            let _ = agents.ask(agent::ListActivity).await.unwrap();
            while let Ok(ev) = rx.try_recv() {
                if let agent::AgentEvent::MessageDelivered { session, text, .. } = ev
                    && text.contains(report_body)
                {
                    panic!("parked result delivered more than once on task close (to {session})");
                }
            }

            tap_actor.kill();
            roster_actor.kill();
            tasks_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn restart_with_profiles_preserves_risk_cap_state_and_repoints_roster_desk() {
        with_engine_lock(async {
            struct Cleanup(&'static [&'static str]);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    unregister(self.0);
                }
            }
            let _cleanup = Cleanup(&[
                ROSTER_ACTOR,
                agent::AGENT_ACTOR,
                ::tools::REGISTRY_ACTOR,
                ::tools::APPROVAL_ACTOR,
                ::tools::ASK_ACTOR,
                ::tools::JOBS_ACTOR,
            ]);

            #[derive(serde::Deserialize, schemars::JsonSchema)]
            struct EmptyArgs {}
            struct ReadFileStub;
            #[async_trait::async_trait]
            impl ::tools::Tool for ReadFileStub {
                const NAME: &'static str = "read_file";
                const RISK: ::tools::Risk = ::tools::Risk::ReadOnly;
                type Args = EmptyArgs;
                fn description(&self) -> String {
                    "stub read_file".into()
                }
                async fn call(
                    &self,
                    _: Self::Args,
                    _: ::tools::ToolCx,
                ) -> anyhow::Result<::tools::ToolOutput> {
                    Ok(::tools::ToolOutput::ok("read ok"))
                }
            }
            struct WriteFileStub;
            #[async_trait::async_trait]
            impl ::tools::Tool for WriteFileStub {
                const NAME: &'static str = "write_file";
                const RISK: ::tools::Risk = ::tools::Risk::Mutating;
                type Args = EmptyArgs;
                fn description(&self) -> String {
                    "stub write_file".into()
                }
                async fn call(
                    &self,
                    _: Self::Args,
                    _: ::tools::ToolCx,
                ) -> anyhow::Result<::tools::ToolOutput> {
                    Ok(::tools::ToolOutput::ok("write ok"))
                }
            }

            let data = tmp("restart-preserves-cap");
            std::fs::write(
                data.join(file::DIR).join("ro-ops.md"),
                "---\ntools: read_only\n---\nRead-only ops desk.\n",
            )
            .unwrap();
            ::tools::profiles::put_profile(
                &data,
                ::tools::Profile {
                    name: "files-only".into(),
                    description: Some("Files group included".into()),
                    groups: std::collections::BTreeMap::from([(
                        "files".into(),
                        ::tools::GroupState::Included,
                    )]),
                    skills: vec![],
                    mcp: vec![],
                    tools: vec![],
                },
            )
            .unwrap();

            let cfg = figment::Figment::new()
                .merge(("tools.approvals", false))
                .merge(("tools.login_path", false));
            let rt = Runtime::new(cfg, data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let reg = ::tools::registry::start(&rt).await.unwrap();
            reg.ask(::tools::RegisterTool(Arc::new(ReadFileStub)))
                .await
                .unwrap();
            reg.ask(::tools::RegisterTool(Arc::new(WriteFileStub)))
                .await
                .unwrap();

            let r = roster_on(rt.clone(), &data).await;
            let old_session = r.desks["ro-ops"].session;
            let shared = r.shared.clone();
            let roster_actor = Roster::spawn(r);
            roster_actor.register(ROSTER_ACTOR).unwrap();
            rt.subscribe::<Roster, agent::DeskSessionRestarted>(&roster_actor)
                .await;

            // Verify initial desk cap is ReadOnly.
            assert_eq!(
                reg.ask(::tools::EffectiveCap(old_session)).await.unwrap(),
                Some(::tools::Risk::ReadOnly),
                "desk with tools: read_only must start capped at ReadOnly"
            );

            // Seed hidden_tools, always_ask, and approvals pin on old_session.
            // (We test `environments` carry-over on a second restart below so an unregistered
            // test environment doesn't pause the session before we assert cap refusal.)
            let store = agents.ask(agent::DurableStore).await.unwrap();
            store
                .set_session_hidden(old_session, &["grep".to_owned()])
                .await
                .unwrap();
            store
                .set_session_always_ask(old_session, &["read_file".to_owned()])
                .await
                .unwrap();
            store
                .set_session_approvals(old_session, Some(true))
                .await
                .unwrap();

            // Restart desk with `files-only` profile (which includes `files`, i.e. `write_file`).
            let restarted = agents
                .ask(agent::RestartWithProfiles {
                    session: old_session,
                    profiles: vec!["files-only".into()],
                    tools_extra: vec![],
                    never: vec![],
                })
                .await
                .unwrap();
            let new_session = restarted.new_session;
            assert_ne!(new_session, old_session);

            // 1. Risk cap MUST still be ReadOnly on the restarted session.
            assert_eq!(
                reg.ask(::tools::EffectiveCap(new_session)).await.unwrap(),
                Some(::tools::Risk::ReadOnly),
                "RestartWithProfiles must preserve EffectiveCap(ReadOnly)"
            );

            // 2. Write tool MUST be refused at dispatch because of the cap despite `files: included`.
            let write_out = reg
                .ask(::tools::Invoke(::tools::ToolCall {
                    id: "c-write".into(),
                    name: "write_file".into(),
                    args: serde_json::json!({}),
                    session: new_session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(
                write_out.is_error && write_out.content.contains("capped"),
                "write_file must be refused as capped on read_only desk after RestartWithProfiles, got: {}",
                write_out.content
            );

            // 3. hidden_tools, always_ask, and approvals pin carried over.
            assert_eq!(
                store.session_hidden(new_session).await.unwrap(),
                vec!["grep".to_owned()]
            );
            assert_eq!(
                store.session_always_ask(new_session).await.unwrap(),
                vec!["read_file".to_owned()]
            );
            assert_eq!(
                store
                    .session_settings(new_session)
                    .await
                    .unwrap()
                    .and_then(|(pin, _)| pin),
                Some(true)
            );

            // 4. Roster::desks["ro-ops"].session repointed to new_session.
            // Ask Roster a message so the queued DeskSessionRestarted event is processed first.
            let listed = roster_actor.ask(ListAgents).await.unwrap();
            let ro_entry = listed
                .iter()
                .find(|a| a.file.name.as_str() == "ro-ops")
                .expect("ro-ops listed");
            assert_eq!(
                ro_entry.desk.as_deref(),
                Some(new_session.to_string()).as_deref(),
                "Roster::desks[\"ro-ops\"].session must repoint to new_session"
            );
            assert_eq!(shared.desk("ro-ops"), Some(new_session));

            // 5. Environments also carry over across RestartWithProfiles.
            store
                .set_session_environments(new_session, &["staging".to_owned()])
                .await
                .unwrap();
            let restarted2 = agents
                .ask(agent::RestartWithProfiles {
                    session: new_session,
                    profiles: vec!["files-only".into()],
                    tools_extra: vec![],
                    never: vec![],
                })
                .await
                .unwrap();
            assert_eq!(
                store
                    .session_environments(restarted2.new_session)
                    .await
                    .unwrap(),
                vec!["staging".to_owned()]
            );
            ::tools::registry::set_session_env_paused(restarted2.new_session, None);

            roster_actor.kill();
            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn desk_startup_fails_closed_on_bad_profile_and_records_error() {
        with_engine_lock(async {
            struct Cleanup(&'static [&'static str]);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    unregister(self.0);
                }
            }
            let _cleanup = Cleanup(&[
                ROSTER_ACTOR,
                agent::AGENT_ACTOR,
                ::tools::REGISTRY_ACTOR,
                ::tools::APPROVAL_ACTOR,
                ::tools::ASK_ACTOR,
                ::tools::JOBS_ACTOR,
            ]);

            #[derive(serde::Deserialize, schemars::JsonSchema)]
            struct EmptyArgs {}
            struct ReadFileStub;
            #[async_trait::async_trait]
            impl ::tools::Tool for ReadFileStub {
                const NAME: &'static str = "read_file";
                const RISK: ::tools::Risk = ::tools::Risk::ReadOnly;
                type Args = EmptyArgs;
                fn description(&self) -> String {
                    "stub read_file".into()
                }
                async fn call(
                    &self,
                    _: Self::Args,
                    _: ::tools::ToolCx,
                ) -> anyhow::Result<::tools::ToolOutput> {
                    Ok(::tools::ToolOutput::ok("read ok"))
                }
            }
            struct SearchWebStub;
            #[async_trait::async_trait]
            impl ::tools::Tool for SearchWebStub {
                const NAME: &'static str = "search_web";
                const RISK: ::tools::Risk = ::tools::Risk::ReadOnly;
                type Args = EmptyArgs;
                fn description(&self) -> String {
                    "stub search_web".into()
                }
                async fn call(
                    &self,
                    _: Self::Args,
                    _: ::tools::ToolCx,
                ) -> anyhow::Result<::tools::ToolOutput> {
                    Ok(::tools::ToolOutput::ok("search ok"))
                }
            }

            let data = tmp("desk-bad-profile-fail-closed");
            // Malformed profile YAML on disk referenced by `bad-prof.md` which also has `never:`.
            let prof_dir = data.join(::tools::profiles::PROFILES_DIR);
            std::fs::create_dir_all(&prof_dir).unwrap();
            std::fs::write(
                prof_dir.join("broken.yaml"),
                "groups: [not: a: valid: map\n",
            )
            .unwrap();
            std::fs::write(
                data.join(file::DIR).join("bad-prof.md"),
                "---\nprofiles:\n  - broken\nnever:\n  - shell\n  - mcp:github\n---\nBroken profile desk.\n",
            )
            .unwrap();

            let cfg = figment::Figment::new()
                .merge(("tools.approvals", false))
                .merge(("tools.login_path", false));
            let rt = Runtime::new(cfg, data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let reg = ::tools::registry::start(&rt).await.unwrap();
            reg.ask(::tools::RegisterTool(Arc::new(ReadFileStub)))
                .await
                .unwrap();
            reg.ask(::tools::RegisterTool(Arc::new(SearchWebStub)))
                .await
                .unwrap();

            let r = roster_on(rt.clone(), &data).await;
            let session = r.desks["bad-prof"].session;

            // 1. Loadout MUST be fail-closed (base floor + `never:`), NOT Everything.
            let info = agents
                .ask(agent::GetSessionLoadout { session })
                .await
                .unwrap();
            assert!(
                !info.loadout.is_everything,
                "desk with bad profile must NOT fail open to Everything"
            );
            assert_eq!(
                info.loadout.effective_group_state("files"),
                ::tools::GroupState::Off
            );
            assert!(info.loadout.never_groups.contains("shell"));
            assert!(info.loadout.never_mcp.contains("github"));
            assert!(!info.loadout.is_mcp_server_callable("github"));

            // 2. Non-base tool refused at dispatch; base floor tool still callable.
            let read_out = reg
                .ask(::tools::Invoke(::tools::ToolCall {
                    id: "c-read".into(),
                    name: "read_file".into(),
                    args: serde_json::json!({}),
                    session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(
                read_out.is_error
                    && read_out
                        .content
                        .contains("disabled by this session's profile"),
                "non-base tool must be refused on fail-closed desk, got: {}",
                read_out.content
            );
            let base_out = reg
                .ask(::tools::Invoke(::tools::ToolCall {
                    id: "c-base".into(),
                    name: "search_web".into(),
                    args: serde_json::json!({}),
                    session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(
                !base_out.is_error,
                "base floor tool must remain callable on fail-closed desk: {}",
                base_out.content
            );

            // 3. Owner-visible error recorded on the desk session.
            let store = agents.ask(agent::DurableStore).await.unwrap();
            let errs = store.errors(session).await.unwrap();
            assert!(
                errs.iter()
                    .any(|(_, msg)| msg.contains("profile resolution failed")
                        && msg.contains("failed closed")),
                "expected owner-visible profile resolution error on desk session, got: {errs:?}"
            );

            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn desk_without_profiles_field_resolves_to_everything() {
        with_engine_lock(async {
            struct Cleanup(&'static [&'static str]);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    unregister(self.0);
                }
            }
            let _cleanup = Cleanup(&[
                ROSTER_ACTOR,
                agent::AGENT_ACTOR,
                ::tools::REGISTRY_ACTOR,
                ::tools::APPROVAL_ACTOR,
                ::tools::ASK_ACTOR,
                ::tools::JOBS_ACTOR,
            ]);

            let data = tmp("desk-upgrade-no-profiles");
            std::fs::write(
                data.join(file::DIR).join("legacy.md"),
                "---\nmodel: test/m\n---\nLegacy agent with no profiles field.\n",
            )
            .unwrap();

            let cfg = figment::Figment::new()
                .merge(("tools.approvals", false))
                .merge(("tools.login_path", false));
            let rt = Runtime::new(cfg, data.clone());
            let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
                .await
                .unwrap();
            let _reg = ::tools::registry::start(&rt).await.unwrap();

            let r = roster_on(rt.clone(), &data).await;
            let session = r.desks["legacy"].session;

            let info = agents
                .ask(agent::GetSessionLoadout { session })
                .await
                .unwrap();
            assert!(
                info.loadout.is_everything,
                "upgrade behavior: desk with no `profiles:` field must still resolve to Everything"
            );

            agents.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn desk_reopen_with_corrupt_loadout_keeps_fail_closed() {
        with_engine_lock(async {
            struct Cleanup(&'static [&'static str]);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    unregister(self.0);
                }
            }
            const ACTORS: &[&str] = &[
                ROSTER_ACTOR,
                agent::AGENT_ACTOR,
                ::tools::REGISTRY_ACTOR,
                ::tools::APPROVAL_ACTOR,
                ::tools::ASK_ACTOR,
                ::tools::JOBS_ACTOR,
            ];
            let _cleanup = Cleanup(ACTORS);

            #[derive(serde::Deserialize, schemars::JsonSchema)]
            struct EmptyArgs {}
            struct ReadFileStub;
            #[async_trait::async_trait]
            impl ::tools::Tool for ReadFileStub {
                const NAME: &'static str = "read_file";
                const RISK: ::tools::Risk = ::tools::Risk::ReadOnly;
                type Args = EmptyArgs;
                fn description(&self) -> String {
                    "stub read_file".into()
                }
                async fn call(
                    &self,
                    _: Self::Args,
                    _: ::tools::ToolCx,
                ) -> anyhow::Result<::tools::ToolOutput> {
                    Ok(::tools::ToolOutput::ok("read ok"))
                }
            }
            struct SearchWebStub;
            #[async_trait::async_trait]
            impl ::tools::Tool for SearchWebStub {
                const NAME: &'static str = "search_web";
                const RISK: ::tools::Risk = ::tools::Risk::ReadOnly;
                type Args = EmptyArgs;
                fn description(&self) -> String {
                    "stub search_web".into()
                }
                async fn call(
                    &self,
                    _: Self::Args,
                    _: ::tools::ToolCx,
                ) -> anyhow::Result<::tools::ToolOutput> {
                    Ok(::tools::ToolOutput::ok("search ok"))
                }
            }

            let data = tmp("desk-reopen-corrupt-loadout");
            // Desk without `profiles:` — resolves to Everything on every open.
            std::fs::write(
                data.join(file::DIR).join("legacy.md"),
                "---\nmodel: test/m\n---\nLegacy agent with no profiles field.\n",
            )
            .unwrap();

            let cfg = figment::Figment::new()
                .merge(("tools.approvals", false))
                .merge(("tools.login_path", false));

            // 1. First boot creates the desk and persists its Everything loadout.
            let rt1 = Runtime::new(cfg.clone(), data.clone());
            let agents1 = agent::spawn_test_agents(rt1.clone(), |_: &str| true)
                .await
                .unwrap();
            let _reg1 = ::tools::registry::start(&rt1).await.unwrap();
            let r1 = roster_on(rt1.clone(), &data).await;
            let session = r1.desks["legacy"].session;
            drop(r1);
            agents1.kill();
            unregister(ACTORS);

            // 2. Corrupt the persisted `loadout_json` row directly in SQLite.
            {
                let opts = sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(data.join("sessions.sqlite"));
                let pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
                let res = sqlx::query(
                    "UPDATE session_loadouts SET loadout_json = ? WHERE session_id = ?",
                )
                .bind("{corrupt-roster-reopen-json")
                .bind(session.to_string())
                .execute(&pool)
                .await
                .unwrap();
                assert_eq!(res.rows_affected(), 1);
                pool.close().await;
            }

            // 3. Reopen the desk (simulating daemon restart): Roster opens the existing
            //    session and calls `InstallSessionLoadout { only_if_absent: true, loadout: Everything }`.
            let rt2 = Runtime::new(cfg, data.clone());
            let agents2 = agent::spawn_test_agents(rt2.clone(), |_: &str| true)
                .await
                .unwrap();
            let reg2 = ::tools::registry::start(&rt2).await.unwrap();
            reg2.ask(::tools::RegisterTool(Arc::new(ReadFileStub)))
                .await
                .unwrap();
            reg2.ask(::tools::RegisterTool(Arc::new(SearchWebStub)))
                .await
                .unwrap();
            let r2 = roster_on(rt2.clone(), &data).await;
            assert_eq!(
                r2.desks["legacy"].session, session,
                "roster must reopen the existing desk session"
            );

            // 4. Reopened desk MUST stay fail-closed (NOT overwritten with Everything).
            let info = agents2
                .ask(agent::GetSessionLoadout { session })
                .await
                .unwrap();
            assert!(
                !info.loadout.is_everything,
                "reopened desk with corrupt loadout_json must NOT fail open to Everything"
            );
            assert_eq!(
                info.loadout.effective_group_state("files"),
                ::tools::GroupState::Off
            );
            // 5. Off-group tool refused at dispatch; base floor tool still callable.
            let read_out = reg2
                .ask(::tools::Invoke(::tools::ToolCall {
                    id: "c-reopen-read".into(),
                    name: "read_file".into(),
                    args: serde_json::json!({}),
                    session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(
                read_out.is_error
                    && read_out
                        .content
                        .contains("disabled by this session's profile"),
                "off-group tool must be refused on reopened corrupt desk, got: {}",
                read_out.content
            );
            let base_out = reg2
                .ask(::tools::Invoke(::tools::ToolCall {
                    id: "c-reopen-base".into(),
                    name: "search_web".into(),
                    args: serde_json::json!({}),
                    session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(
                !base_out.is_error,
                "base floor tool must remain callable on fail-closed desk: {}",
                base_out.content
            );

            // 6. SQLite row still corrupt (not overwritten with Everything) & error recorded.
            let store = agents2.ask(agent::DurableStore).await.unwrap();
            assert!(
                store.session_loadout(session).await.is_err(),
                "roster reopen must NOT overwrite corrupt session_loadouts row with Everything"
            );
            let errs = store.errors(session).await.unwrap();
            assert!(
                errs.iter()
                    .any(|(_, msg)| msg.contains("corrupt") && msg.contains("failed closed")),
                "expected owner-visible corrupt loadout error on reopened desk, got: {errs:?}"
            );

            agents2.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }

    #[test]
    fn org_tag_loads_lists_puts_clears_and_refuses_theuth() {
        with_engine_lock(async {
            let data = tmp("org-tag");
            std::fs::write(
                data.join(file::DIR).join("ops.md"),
                "---\ntitle: Ops\norg: gsc\n---\nYou are Ops.\n",
            )
            .unwrap();
            let too_long = "x".repeat(ORG_MAX_CHARS + 1);
            std::fs::write(
                data.join(file::DIR).join("badorg.md"),
                format!("---\norg: \"{too_long}\"\n---\nInvalid org.\n"),
            )
            .unwrap();

            let r = roster(&data).await;
            let actor = Roster::spawn(r);
            actor.ask(SetSelf("engine-a".into())).await.unwrap();

            // Valid `org: gsc` loads cleanly (not Invalid) and surfaces via ListAgents,
            // GetAgent, and ListEngineAgents.
            let listed = actor.ask(ListAgents).await.unwrap();
            let ops_summary = listed
                .iter()
                .find(|a| a.file.name.as_str() == "ops")
                .expect("ops listed");
            assert_ne!(ops_summary.status, AgentStatus::Invalid);
            assert_eq!(ops_summary.error, None);
            assert_eq!(ops_summary.file.org.as_deref(), Some("gsc"));

            // Invalid `org:` on disk surfaces as Invalid with `file.org == None`.
            let bad_summary = listed
                .iter()
                .find(|a| a.file.name.as_str() == "badorg")
                .expect("badorg listed");
            assert_eq!(bad_summary.status, AgentStatus::Invalid);
            assert_eq!(bad_summary.file.org, None);
            assert_eq!(bad_summary.error.as_deref(), Some(ERR_ORG_TOO_LONG));

            let got = actor.ask(GetAgent("ops".into())).await.unwrap();
            assert_eq!(got.org.as_deref(), Some("gsc"));

            let engine_rows = actor.ask(ListEngineAgents).await.unwrap();
            let ops_engine = engine_rows
                .iter()
                .find(|a| a.engine == "engine-a" && a.file.name.as_str() == "ops")
                .expect("ops in engine_agents");
            assert_eq!(ops_engine.file.org.as_deref(), Some("gsc"));

            // PutAgent trims and persists `org`.
            let mut updated = got.clone();
            updated.org = Some("  4aDay  ".into());
            actor.ask(PutAgent(updated)).await.unwrap();
            actor.ask(Reconcile).await.unwrap();
            assert_eq!(
                actor
                    .ask(GetAgent("ops".into()))
                    .await
                    .unwrap()
                    .org
                    .as_deref(),
                Some("4aDay")
            );
            let disk = std::fs::read_to_string(data.join(file::DIR).join("ops.md")).unwrap();
            assert!(disk.contains("org: \"4aDay\"\n"), "{disk}");
            let engine_rows = actor.ask(ListEngineAgents).await.unwrap();
            assert_eq!(
                engine_rows
                    .iter()
                    .find(|a| a.engine == "engine-a" && a.file.name.as_str() == "ops")
                    .unwrap()
                    .file
                    .org
                    .as_deref(),
                Some("4aDay")
            );

            // PutAgent clears `org` when given whitespace-only `Some("  ")`.
            let mut blank = actor.ask(GetAgent("ops".into())).await.unwrap();
            blank.org = Some("  ".into());
            actor.ask(PutAgent(blank)).await.unwrap();
            assert_eq!(actor.ask(GetAgent("ops".into())).await.unwrap().org, None);
            let disk = std::fs::read_to_string(data.join(file::DIR).join("ops.md")).unwrap();
            assert!(!disk.contains("org:"), "{disk}");

            // Set again, then clear with `None`.
            let mut reset = actor.ask(GetAgent("ops".into())).await.unwrap();
            reset.org = Some("GSC".into());
            actor.ask(PutAgent(reset)).await.unwrap();
            assert_eq!(
                actor
                    .ask(GetAgent("ops".into()))
                    .await
                    .unwrap()
                    .org
                    .as_deref(),
                Some("GSC")
            );
            let mut cleared = actor.ask(GetAgent("ops".into())).await.unwrap();
            cleared.org = None;
            actor.ask(PutAgent(cleared)).await.unwrap();
            assert_eq!(actor.ask(GetAgent("ops".into())).await.unwrap().org, None);

            // PutAgent rejects >64 chars and control characters.
            let mut too_long_file = actor.ask(GetAgent("ops".into())).await.unwrap();
            too_long_file.org = Some("a".repeat(ORG_MAX_CHARS + 1));
            let kameo::error::SendError::HandlerError(err) =
                actor.ask(PutAgent(too_long_file)).await.unwrap_err()
            else {
                panic!("expected HandlerError for too-long org");
            };
            assert_eq!(err, ERR_ORG_TOO_LONG);

            let mut ctrl_file = actor.ask(GetAgent("ops".into())).await.unwrap();
            ctrl_file.org = Some("bad\norg".into());
            let kameo::error::SendError::HandlerError(err) =
                actor.ask(PutAgent(ctrl_file)).await.unwrap_err()
            else {
                panic!("expected HandlerError for control-char org");
            };
            assert_eq!(err, ERR_ORG_CONTROL_CHARS);

            // PutAgent on built-in `theuth` refuses setting `org`.
            let mut root = actor.ask(GetAgent("theuth".into())).await.unwrap();
            assert_eq!(root.org, None);
            root.org = Some("GSC".into());
            let kameo::error::SendError::HandlerError(err) =
                actor.ask(PutAgent(root)).await.unwrap_err()
            else {
                panic!("expected HandlerError for theuth org");
            };
            assert_eq!(err, ERR_THEUTH_ORG_IMMUTABLE);
            assert_eq!(
                actor.ask(GetAgent("theuth".into())).await.unwrap().org,
                None
            );

            actor.kill();
            let _ = std::fs::remove_dir_all(&data);
        });
    }
}
