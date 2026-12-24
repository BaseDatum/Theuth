//! The `agent_propose`, `agent_put` and `agents_list` tools (67 §6.5, §8),
//! registered by `RosterPlugin::start` once the tool registry is up.

use std::sync::Arc;

use kameo::actor::ActorRef;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{RegisterTool, Risk, Tool, ToolCx, ToolOutput, ToolRegistry};

use crate::desk::Shared;
use crate::types::{AgentFile, AgentLimits, AgentName, AgentStatus, Budget};
use crate::{
    CheckPauseAgent, GetAgent, ListAgents, PauseAgentAs, ProposeAgent, PutAgent, TeamHealthQuery,
};

/// The roster's system-prompt paragraph (`RegisterPrompt { plugin: "roster" }`,
/// 70 AGENTS-CHAT): hires are proposed in chat as cards; the user approves.
pub const PROMPT: &str = "## Hiring\n\
Agents are files (`agents/<name>.md`), but the user never writes one: hiring happens in chat. When the user \
describes a standing role, asks to hire or add an agent, or a role is plainly missing, call `agents_list()`, then \
`agent_draft()` with the proposed agents (name `[a-z0-9-]{1,32}`, title, `reports_to` = `theuth` or an existing \
agent, charter a fresh model can act on alone, plus org / model / effort / tools / mcp / budget / capabilities as \
needed) and wait: the user's press arrives as their next message (`[app agent-drafts …]` naming a draft id and \
`hire | hire paused | replace | discard`). Then `agent_put()` with that draft's fields — `paused: false` for hire \
or replace, `paused: true` for hire paused — and nothing for discard. Never tell the user to write or edit a \
file. Desks (agent sessions) do not `agent_put()` new agents: they `agent_propose()`, which lands the agent paused \
and files a `hire_agent` approval up their line; the user decides in the Agents view. On the owner's request, the \
root `theuth` desk may edit existing approved agents directly with `agent_put()` (not `theuth`'s own settings, not \
budgets or over-cap un-pauses, and not pending hire proposals); other desks may not call `agent_put()`.";

/// Register the roster tools on `reg`.
pub async fn register(reg: &ActorRef<ToolRegistry>, shared: Arc<Shared>) {
    let _ = reg
        .ask(RegisterTool(Arc::new(AgentProposeTool(shared.clone()))))
        .await;
    let _ = reg.ask(RegisterTool(Arc::new(AgentPutTool(shared)))).await;
    let _ = reg.ask(RegisterTool(Arc::new(AgentsListTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(TeamHealthTool))).await;
}

/// Arguments for [`AgentProposeTool`]; also the agent part of [`AgentPutArgs`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct AgentProposeArgs {
    /// `[a-z0-9-]{1,32}`; becomes `agents/<name>.md`.
    pub name: AgentName,
    /// Display title.
    pub title: String,
    /// Manager: an agent name, or `theuth`. Default: the proposing agent.
    #[serde(default)]
    pub reports_to: Option<String>,
    /// Optional organisation tag for grouping in the Agents view (free text, up to 64 chars). On edit: omit to keep stored, pass `""` to clear.
    #[serde(default)]
    pub org: Option<String>,
    /// The charter (markdown): standing instructions, what it owns, what it never does.
    pub charter: String,
    /// Model for every session it opens; default: the harness default. On edit: omit to keep stored, pass `""` to clear to default.
    #[serde(default)]
    pub model: Option<String>,
    /// Effort for every session it opens. On edit: omit to keep stored, pass `""` to clear to default.
    #[serde(default)]
    pub effort: Option<String>,
    /// `none` (default) or `<amount> <CUR>/month`. On edit: omit to keep stored, pass `""` or `"none"` to clear to default (owner only; desks cannot change budget).
    #[serde(default)]
    pub budget: Option<String>,
    /// Risk ceiling for every session it opens: `read_only` | `mutating` | `destructive`. On edit: omit to keep stored, pass `""` to clear to default.
    #[serde(default)]
    pub tools: Option<String>,
    /// MCP servers (or `server.tool`) it may see; `[]` = none, `["*"]` = clear to default (every server). On create: omit = every server. On edit: omit to keep stored.
    #[serde(default)]
    pub mcp: Option<Vec<String>>,
    /// One paragraph on when this agent is the right one to hand off to. On edit: omit to keep stored, pass `""` to clear.
    #[serde(default)]
    pub capabilities: Option<String>,
    /// Compactor model of its endless desk sessions (137G); default: the engine's chain. On edit: omit to keep stored, pass `""` to clear to default.
    #[serde(default)]
    pub memory_model: Option<String>,
    /// The effort of `memory_model` (194); default: none (thinking off). On edit: omit to keep stored, pass `""` to clear to default.
    #[serde(default)]
    pub memory_effort: Option<String>,
    /// Separate local knowledge bundle. On edit: omit to keep stored, pass `false` or `true` to set.
    #[serde(default)]
    pub isolated_memory: Option<bool>,
    /// Whether person-typed turns in this agent's desk publish "What's next?" reply suggestions. On edit: omit to keep stored, pass `false` or `true` to set.
    #[serde(default)]
    pub suggestions: Option<bool>,
    /// Optional per-agent concurrency and hourly rate limits (`max_live_children`, `max_live_children_agent`, `max_spawns_per_hour`, `max_model_calls_per_hour`). On edit: omit to keep stored, pass `{}` to clear to defaults (owner only).
    #[serde(default)]
    pub limits: Option<AgentLimits>,
    /// Approved environment names auto-activated on every session this agent starts. On edit: omit to keep stored, pass `[]` to clear. Setting or widening requires owner authority.
    #[serde(default)]
    pub environments: Option<Vec<String>>,
    /// Graph roles held by this agent (`[a-z][a-z0-9-]{0,31}`, e.g. `["builder", "reviewer"]`; `user` is reserved). On edit: omit to keep stored, pass `[]` to clear.
    #[serde(default)]
    pub roles: Option<Vec<String>>,
}

/// Resolve `(agent_caller, is_subagent)` for `session` over its full ancestry lineage:
/// - Queries `agent::Agents` (`SessionLineage`) when running, plus `shared.stream_meta(session)`.
/// - `agent_caller` is the first ancestor associated with a roster agent in `shared`.
/// - `is_subagent` is `true` when `session` has a parent (`lineage.len() > 1`) and is not a desk stream.
async fn resolve_caller(shared: &Shared, session: runtime::SessionId) -> (Option<String>, bool) {
    let mut lineage =
        if let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) {
            agents
                .ask(agent::SessionLineage(session))
                .await
                .unwrap_or_else(|_| vec![session])
        } else {
            vec![session]
        };
    let is_stream = shared.stream_meta(session).is_some();
    if let Some(meta) = shared.stream_meta(session)
        && !lineage.contains(&meta.desk)
    {
        lineage.push(meta.desk);
    }
    let caller = lineage.iter().find_map(|s| shared.agent_of(*s));
    let is_subagent = !is_stream && lineage.len() > 1;
    (caller, is_subagent)
}

/// Whether `session` (already verified to be the root `theuth` desk, not a subagent) is currently
/// executing a turn opened by the owner's own typed UI message and is not marked as owner-absent
/// (`non_owner_thread` or contact-scoped). Fails closed whenever any signal is unavailable.
async fn is_root_desk_direct_owner_turn(shared: &Shared, session: runtime::SessionId) -> bool {
    if shared.stream_meta(session).is_some() {
        return false;
    }
    let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) else {
        return false;
    };
    if !agents
        .ask(agent::IsDirectOwnerTurn(session))
        .await
        .unwrap_or(false)
    {
        return false;
    }
    let Ok(Some(reg)) = ActorRef::<ToolRegistry>::lookup(::tools::REGISTRY_ACTOR) else {
        return false;
    };
    !reg.ask(::tools::IsOwnerAbsent(session))
        .await
        .unwrap_or(true)
}

/// Normalize a clearable optional string arg:
/// - `None` (omitted) keeps `prev`.
/// - `Some(s)` where `s.trim().is_empty()` (`""`) clears to `None` (default).
/// - `Some(s)` sets `Some(s.trim().to_owned())`.
fn merge_clearable_str(arg: Option<String>, prev: Option<String>) -> Option<String> {
    match arg {
        None => prev,
        Some(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
    }
}

/// Normalize a clearable `mcp` list arg:
/// - `None` (omitted) keeps `prev`.
/// - `Some(["*"])` clears back to `None` (default: every MCP server).
/// - `Some([])` sets `Some(vec![])` (no MCP servers).
/// - `Some(list)` sets `Some(trimmed_non_empty)` (specific servers/tools); `"*"`
///   combined with specific entries is rejected.
fn merge_clearable_mcp(
    arg: Option<Vec<String>>,
    prev: Option<Vec<String>>,
) -> Result<Option<Vec<String>>, String> {
    let Some(list) = arg else {
        return Ok(prev);
    };
    let cleaned: Vec<String> = list
        .into_iter()
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty())
        .collect();
    if cleaned.len() == 1 && cleaned[0] == "*" {
        return Ok(None);
    }
    if cleaned.iter().any(|m| m == "*") {
        return Err(
            "mcp: `[\"*\"]` clears the allowlist to every server and cannot be combined with specific entries"
                .into(),
        );
    }
    Ok(Some(cleaned))
}

/// The file `a` describes, active and unproposed (the caller sets `paused` /
/// `proposed_by`). `Err`: a bad budget, bad `mcp`, or a `reports_to` that is
/// neither `theuth` nor an agent on the roster.
fn file_of(
    a: AgentProposeArgs,
    default_reports_to: &str,
    shared: &Shared,
) -> Result<AgentFile, String> {
    let budget: Budget = match a.budget.as_deref().map(str::parse) {
        Some(Ok(b)) => b,
        Some(Err(e)) => return Err(e),
        None => Budget::None,
    };
    let mcp = merge_clearable_mcp(a.mcp, None)?;
    let reports_to = a
        .reports_to
        .map(|r| r.trim().to_owned())
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| default_reports_to.to_owned());
    let stored = shared.file(a.name.as_str());
    let reports_to = shared.validate_reports_to(
        a.name.as_str(),
        &reports_to,
        stored.as_ref().map(|o| o.reports_to.as_str()),
    )?;
    let suggestions = a.suggestions.unwrap_or_else(|| a.name.is_default());
    let limits = match a.limits {
        Some(l) => {
            l.validate()?;
            (!l.is_empty()).then_some(l)
        }
        None => None,
    };
    let org = crate::org::normalize_org(merge_clearable_str(a.org, None))?;
    let roles = crate::file::validate_roles(a.roles.unwrap_or_default())?;
    Ok(AgentFile {
        name: a.name,
        title: a.title.trim().to_owned(),
        reports_to,
        org,
        model: merge_clearable_str(a.model, None),
        effort: merge_clearable_str(a.effort, None),
        tools: merge_clearable_str(a.tools, None),
        mcp,
        budget,
        capabilities: merge_clearable_str(a.capabilities, None),
        paused: false,
        proposed_by: None,
        runs_in: Default::default(),
        memory: None,
        isolated_memory: a.isolated_memory.unwrap_or(false),
        view_bytes: None,
        tail_mode: None,
        tail_low_bytes: None,
        tail_high_bytes: None,
        tail_low_share: None,
        tail_high_share: None,
        profile: None,
        memory_model: merge_clearable_str(a.memory_model, None),
        memory_effort: merge_clearable_str(a.memory_effort, None),
        streams: 1,
        suggestions,
        fallback: Vec::new(),
        limits,
        profiles: None,
        tools_extra: Vec::new(),
        never: Vec::new(),
        environments: crate::file::normalize_environments(a.environments.unwrap_or_default()),
        roles,
        body: a.charter,
        subagents_exceed_parent: false,
    })
}

/// Merge `a` onto an existing [`AgentFile`]: required args (`name`, `title`,
/// `charter`) are always taken from `a`; every optional arg takes `Some(...)`
/// from `a` (with `""` clearing string fields to `None`, `["*"]` clearing `mcp`
/// to `None`, and `""` / `"none"` clearing `budget` to `Budget::None`) and
/// otherwise keeps `prev`'s stored value; every non-arg field keeps `prev`'s
/// stored value (`paused` is handled by the caller's existing pause flow).
///
/// Both `AgentFile` and `AgentProposeArgs` are exhaustively destructured
/// without `..` so adding any new field to either struct forces an explicit
/// merge decision here.
fn merge_onto(prev: &AgentFile, a: AgentProposeArgs, shared: &Shared) -> Result<AgentFile, String> {
    let AgentFile {
        name: _,
        title: _,
        reports_to: prev_reports_to,
        org: prev_org,
        model: prev_model,
        effort: prev_effort,
        tools: prev_tools,
        mcp: prev_mcp,
        budget: prev_budget,
        capabilities: prev_capabilities,
        paused: prev_paused,
        proposed_by: prev_proposed_by,
        runs_in,
        memory,
        isolated_memory: prev_isolated_memory,
        view_bytes,
        tail_mode,
        tail_low_bytes,
        tail_high_bytes,
        tail_low_share,
        tail_high_share,
        profile,
        memory_model: prev_memory_model,
        memory_effort: prev_memory_effort,
        streams,
        suggestions: prev_suggestions,
        fallback: prev_fallback,
        limits: prev_limits,
        profiles,
        tools_extra,
        never,
        environments: prev_environments,
        roles: prev_roles,
        body: _,
        subagents_exceed_parent: prev_subagents_exceed_parent,
    } = prev.clone();
    let AgentProposeArgs {
        name,
        title,
        reports_to,
        org,
        charter,
        model,
        effort,
        budget,
        tools,
        mcp,
        capabilities,
        memory_model,
        memory_effort,
        isolated_memory,
        suggestions,
        limits,
        environments,
        roles,
    } = a;
    let budget: Budget = match budget.as_deref().map(str::parse) {
        Some(Ok(b)) => b,
        Some(Err(e)) => return Err(e),
        None => prev_budget,
    };
    let mcp = merge_clearable_mcp(mcp, prev_mcp)?;
    let limits = match limits {
        Some(l) => {
            l.validate()?;
            (!l.is_empty()).then_some(l)
        }
        None => prev_limits,
    };
    let raw_reports_to = reports_to
        .map(|r| r.trim().to_owned())
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| prev_reports_to.clone());
    let reports_to = shared.validate_reports_to(
        name.as_str(),
        &raw_reports_to,
        Some(prev_reports_to.as_str()),
    )?;
    let org = crate::org::normalize_org(merge_clearable_str(org, prev_org))?;
    let roles = match roles {
        Some(list) => crate::file::validate_roles(list)?,
        None => prev_roles,
    };
    Ok(AgentFile {
        name,
        title: title.trim().to_owned(),
        reports_to,
        org,
        model: merge_clearable_str(model, prev_model),
        effort: merge_clearable_str(effort, prev_effort),
        tools: merge_clearable_str(tools, prev_tools),
        mcp,
        budget,
        capabilities: merge_clearable_str(capabilities, prev_capabilities),
        paused: prev_paused,
        proposed_by: prev_proposed_by,
        runs_in,
        memory,
        isolated_memory: isolated_memory.unwrap_or(prev_isolated_memory),
        view_bytes,
        tail_mode,
        tail_low_bytes,
        tail_high_bytes,
        tail_low_share,
        tail_high_share,
        profile,
        memory_model: merge_clearable_str(memory_model, prev_memory_model),
        memory_effort: merge_clearable_str(memory_effort, prev_memory_effort),
        streams,
        suggestions: suggestions.unwrap_or(prev_suggestions),
        fallback: prev_fallback,
        limits,
        profiles,
        tools_extra,
        never,
        environments: match environments {
            Some(list) => crate::file::normalize_environments(list),
            None => prev_environments,
        },
        roles,
        body: charter,
        // Never from the propose/put args: only `AgentPutArgs::subagents_exceed_parent`
        // (the owner's chat) or the owner's Agents view changes it.
        subagents_exceed_parent: prev_subagents_exceed_parent,
    })
}

/// `agent_propose`: write a paused agent file and file a `hire_agent` approval (67 §6.5).
pub struct AgentProposeTool(pub Arc<Shared>);

#[async_trait::async_trait]
impl Tool for AgentProposeTool {
    const NAME: &'static str = "agent_propose";
    const RISK: Risk = Risk::Mutating;
    type Args = AgentProposeArgs;

    fn description(&self) -> String {
        "Propose a new agent. Writes `agents/<name>.md` with `paused: true` and `proposed_by: agent:<you>`, \
         then files a `hire_agent` approval up your reporting line, ending at the user; the agent receives \
         no tasks until someone approves it, which flips `paused`. Use it when a standing role is missing \
         from the roster (call `agents_list` first) — not for one piece of work, which is a task. Give a \
         charter that a fresh model can act on alone: purpose, what it owns, what it never does, how it \
         reports. Returns the file path and the approval id."
            .into()
    }

    async fn call(&self, a: AgentProposeArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let Some(roster) = crate::actor() else {
            return Ok(ToolOutput::err("roster is not running"));
        };
        let (proposer_opt, _) = resolve_caller(&self.0, cx.session).await;
        let proposer = proposer_opt.unwrap_or_else(|| AgentName::DEFAULT.to_owned());
        let name = a.name.clone();
        let mut file = match file_of(a, &proposer, &self.0) {
            Ok(f) => f,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        file.paused = true;
        match roster
            .ask(ProposeAgent {
                file,
                proposed_by: format!("agent:{proposer}"),
            })
            .await
        {
            Ok(approval) => Ok(ToolOutput::ok(format!(
                "proposed agents/{name}.md (paused until approved); approval {approval}"
            ))),
            Err(kameo::error::SendError::HandlerError(e)) => Ok(ToolOutput::err(e)),
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

/// Arguments for [`AgentPutTool`]: the agent, plus `paused`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct AgentPutArgs {
    /// The agent.
    #[serde(flatten)]
    pub agent: AgentProposeArgs,
    /// `true`: hired on hold — takes no wakes until un-paused (Agents view / `agent_pause`).
    /// Omit when editing an existing agent to keep its current paused state.
    #[serde(default)]
    pub paused: Option<bool>,
    /// The owner's switch letting this agent's subagents get broader tools (profile and risk
    /// ceiling) than their parent session. Only from the owner's own chat when the user asks
    /// for it; refused from any desk. Omit to keep the stored value.
    #[serde(default)]
    pub subagents_exceed_parent: Option<bool>,
}

/// Resolved caller identity for [`AgentPutTool`].
#[derive(Debug, PartialEq, Eq)]
enum AgentPutCaller {
    /// Subagent session (has a parent in `SessionLineage` and is not a desk stream);
    /// carries the optional ancestor agent desk name for the refusal message.
    Subagent(Option<String>),
    /// Session mapped by the roster (directly or via desk stream lineage) to an agent desk (`agent:<name>`).
    Desk(String),
    /// Session positively verified as an owner's own interactive root chat (`agent::IsOwnerChat`).
    Owner,
    /// Non-owner session (`schedule:<name>` or fail-closed `unknown:<session>`).
    Refused(String),
}

/// Fail-closed caller resolution for `agent_put`, combining ancestry lineage
/// (`resolve_caller`) with the task tools' non-agent ladder (`tasks::tools::resolve_non_agent_caller`):
/// 1. Any subagent session (parent in `SessionLineage`, not a desk stream) → refused;
/// 2. `agent:<name>` when the roster maps `session` (or its stream's desk) to an agent;
/// 3. `schedule:<name>` for a schedule run → refused;
/// 4. `"user"` only on a positive `agent::IsOwnerChat` answer → owner;
/// 5. anything else (including failed lookups) → `unknown:<session>` → refused.
async fn resolve_agent_put_caller(shared: &Shared, session: runtime::SessionId) -> AgentPutCaller {
    let (desk, is_subagent) = resolve_caller(shared, session).await;
    if is_subagent {
        return AgentPutCaller::Subagent(desk);
    }
    if let Some(desk) = desk {
        return AgentPutCaller::Desk(desk);
    }
    let session_str = session.to_string();
    let who = tasks::tools::resolve_non_agent_caller(None, &session_str).await;
    if who == "user" {
        AgentPutCaller::Owner
    } else {
        AgentPutCaller::Refused(who)
    }
}

/// `agent_put`: write `agents/<name>.md` on the user's approval (create or
/// replace). The owner's own chat may create or edit any agent; the root
/// `theuth` desk may edit existing agents directly (new hires still go through
/// `agent_propose`); other desks are refused and must use `agent_propose`.
pub struct AgentPutTool(pub Arc<Shared>);

#[async_trait::async_trait]
impl Tool for AgentPutTool {
    const NAME: &'static str = "agent_put";
    const RISK: Risk = Risk::Mutating;
    type Args = AgentPutArgs;

    fn description(&self) -> String {
        "Hire (or replace) an agent the user approved, or edit an existing agent on the owner's request from the \
         root `theuth` desk: writes `agents/<name>.md` with the given fields and `paused: false | true`, active at \
         once (the press on an `agent_draft` card is the approval, so no `proposed_by`). From the owner's chat, call \
         it after the user chose Hire / Hire paused / Replace on a draft card, or to update an existing agent \
         (including `theuth`'s own settings). From the root `theuth` desk, it may edit existing approved agents \
         directly with no approval, while new agent names are refused (use `agent_propose`); `theuth`'s own \
         settings, budget or limits changes, un-pausing an agent over its monthly budget cap or rate limit, and \
         pending hire proposals belong to the owner and are refused for desk callers; setting or widening \
         `environments` from the root `theuth` desk is allowed only during a turn opened by the owner's own typed \
         message (narrowing or clearing `environments` is always allowed). Other desks and subagent \
         sessions may not call it: desks `agent_propose` and the user decides. When editing an existing agent, \
         omitted optional fields keep their stored values; pass `\"\"` to clear `org`, `model`, `effort`, `tools`, \
         `capabilities`, `memory_model`, or `memory_effort` to default, `[\"*\"]` to clear `mcp` to default (every \
         server; `[]` = none), `[]` to clear `environments` or `roles`, and `\"\"` or `\"none\"` to clear `budget` (owner only). `reports_to` must be \
         `theuth` or an existing agent on the roster and cannot form a cycle."
            .into()
    }

    async fn call(&self, a: AgentPutArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let Some(roster) = crate::actor() else {
            return Ok(ToolOutput::err("roster is not running"));
        };
        let caller = match resolve_agent_put_caller(&self.0, cx.session).await {
            AgentPutCaller::Subagent(Some(desk)) => {
                return Ok(ToolOutput::err(format!(
                    "agent_put cannot be called from a subagent session (under agent `{desk}`): \
                     only the owner's chat or the root `theuth` desk may edit roster agents — desks use agent_propose"
                )));
            }
            AgentPutCaller::Subagent(None) => {
                return Ok(ToolOutput::err(format!(
                    "agent_put needs the owner's own chat; this session is not one (subagent:{}) — desks use agent_propose",
                    cx.session
                )));
            }
            AgentPutCaller::Desk(desk) => Some(desk),
            AgentPutCaller::Owner => None,
            AgentPutCaller::Refused(who) => {
                return Ok(ToolOutput::err(format!(
                    "agent_put needs the owner's own chat; this session is not one ({who}) — desks use agent_propose"
                )));
            }
        };
        if let Some(desk) = caller.as_deref()
            && desk != AgentName::DEFAULT
        {
            return Ok(ToolOutput::err(format!(
                "agent_put is the user's approval; as agent {desk}'s desk, propose with agent_propose"
            )));
        }
        let name = a.agent.name.clone();
        if caller.is_some() && name.is_default() {
            return Ok(ToolOutput::err(
                "theuth's own settings belong to the owner (the Agents view or the owner's chat)",
            ));
        }
        let old = roster.ask(GetAgent(name.to_string())).await.ok();
        let existed = old.is_some();
        if caller.as_deref() == Some(AgentName::DEFAULT) && !existed {
            return Ok(ToolOutput::err(format!(
                "agent_put from theuth's desk can only edit existing agents; to hire new agent `{name}`, propose with agent_propose"
            )));
        }
        if caller.is_some()
            && let Some(prev) = &old
            && prev.proposed_by.is_some()
        {
            return Ok(ToolOutput::err(format!(
                "cannot edit pending proposal `{name}` from a desk: it awaits the owner's approval (Agents view)"
            )));
        }
        let target_paused = match &old {
            Some(prev) => a.paused.unwrap_or(prev.paused),
            None => a.paused.unwrap_or(false),
        };
        let exceed_arg = a.subagents_exceed_parent;
        let mut file = match &old {
            Some(prev) => match merge_onto(prev, a.agent, &self.0) {
                Ok(f) => f,
                Err(e) => return Ok(ToolOutput::err(e)),
            },
            None => match file_of(a.agent, AgentName::DEFAULT, &self.0) {
                Ok(f) => f,
                Err(e) => return Ok(ToolOutput::err(e)),
            },
        };
        if caller.is_some()
            && let Some(prev) = &old
            && file.budget != prev.budget
        {
            return Ok(ToolOutput::err(format!(
                "cannot change budget for `{name}` from a desk: budget belongs to the owner (the Agents view or the owner's chat)"
            )));
        }
        if caller.is_some()
            && let Some(prev) = &old
            && file.limits != prev.limits
        {
            return Ok(ToolOutput::err(format!(
                "cannot change limits for `{name}` from a desk: limits belong to the owner (the Agents view or the owner's chat)"
            )));
        }
        if caller.is_some()
            && let Some(prev) = &old
            && crate::file::widens_environments(&prev.environments, &file.environments)
        {
            let root_owner_turn = caller.as_deref() == Some(AgentName::DEFAULT)
                && is_root_desk_direct_owner_turn(&self.0, cx.session).await;
            if !root_owner_turn {
                return Ok(ToolOutput::err(format!(
                    "cannot set or widen environments for `{name}` from a desk: environments belong to the owner (the Agents view or the root `theuth` desk on a direct owner turn)"
                )));
            }
        }
        if let Some(on) = exceed_arg
            && on != file.subagents_exceed_parent
        {
            if caller.is_some() {
                return Ok(ToolOutput::err(format!(
                    "cannot change subagents_exceed_parent for `{name}` from a desk: letting subagents exceed their parent's tools belongs to the owner (the Agents view or the owner's chat)"
                )));
            }
            if name.is_default() {
                return Ok(ToolOutput::err(
                    "subagents_exceed_parent is not a theuth setting: the root theuth desk runs on Everything; use the harness-wide switch in Settings › Agent › Profiles",
                ));
            }
            file.subagents_exceed_parent = on;
        }
        file.paused = target_paused;
        let will_change_pause = matches!(
            &old,
            Some(prev)
                if !name.is_default()
                    && prev.proposed_by.is_none()
                    && prev.paused != target_paused
        );
        let allow_budget_override = caller.is_none();
        if will_change_pause {
            match roster
                .ask(CheckPauseAgent {
                    name: name.to_string(),
                    paused: target_paused,
                    allow_budget_override,
                })
                .await
            {
                Ok(()) => {}
                Err(kameo::error::SendError::HandlerError(e)) => {
                    return Ok(ToolOutput::err(e));
                }
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            }
        }
        match roster.ask(PutAgent(file)).await {
            Ok(()) => {
                let final_paused = match &old {
                    Some(prev) if prev.proposed_by.is_some() => prev.paused,
                    _ => target_paused,
                };
                if will_change_pause {
                    let actor = caller
                        .as_deref()
                        .map_or_else(|| "user".to_owned(), |d| format!("agent:{d}"));
                    match roster
                        .ask(PauseAgentAs {
                            name: name.to_string(),
                            paused: target_paused,
                            actor,
                            allow_budget_override,
                        })
                        .await
                    {
                        Ok(()) => {}
                        Err(kameo::error::SendError::HandlerError(e)) => {
                            return Ok(ToolOutput::err(e));
                        }
                        Err(e) => return Ok(ToolOutput::err(e.to_string())),
                    }
                }
                if name.is_default() {
                    return Ok(ToolOutput::ok("updated config.yaml roster.theuth"));
                }
                Ok(ToolOutput::ok(format!(
                    "{} agents/{name}.md ({})",
                    if existed { "replaced" } else { "hired" },
                    if final_paused {
                        "paused: un-pause from the Agents view when ready"
                    } else {
                        "active"
                    }
                )))
            }
            Err(kameo::error::SendError::HandlerError(e)) => Ok(ToolOutput::err(e)),
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

/// Arguments for [`AgentsListTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct AgentsListArgs {
    /// `true`: include paused, proposed and invalid agents (default: only ones that take work).
    #[serde(default)]
    pub all: bool,
}

/// `agents_list`: the roster, for hand-offs and delegation.
pub struct AgentsListTool;

#[async_trait::async_trait]
impl Tool for AgentsListTool {
    const NAME: &'static str = "agents_list";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "list[dict]";
    type Args = AgentsListArgs;

    fn description(&self) -> String {
        "List the agents on the roster: one line per agent with name, title, who it reports to, optional org, its \
         graph `roles`, its `capabilities` paragraph (when it is the right one to hand work to), status (idle / working / \
         blocked / paused / proposed / unreachable), open task count and budget use. `theuth` is the \
         built-in default agent and is not listed: anything unaddressed is theirs. Read it before \
         `task_create` with another owner, or before `agent_propose`, so you do not duplicate a role."
            .into()
    }

    async fn call(&self, a: AgentsListArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        let Some(roster) = crate::actor() else {
            return Ok(ToolOutput::err("roster is not running"));
        };
        let list = match roster.ask(ListAgents).await {
            Ok(l) => l,
            Err(e) => return Ok(ToolOutput::err(e.to_string())),
        };
        let mut s = String::new();
        let mut rows = Vec::new();
        for a in list
            .into_iter()
            .filter(|s| !s.file.name.is_default())
            .filter(|s| {
                a.all
                    || matches!(
                        s.status,
                        AgentStatus::Idle
                            | AgentStatus::Working
                            | AgentStatus::Blocked
                            | AgentStatus::Unreachable
                    )
            })
        {
            let f = &a.file;
            s.push_str(&format!(
                "{} — {} (reports to {}) [{}] open tasks: {}",
                f.name,
                f.title,
                f.reports_to,
                serde_json::to_value(a.status)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                a.open_tasks
            ));
            if let Budget::Monthly { amount, currency } = &f.budget {
                s.push_str(&format!(
                    " budget: {:.2}/{amount} {currency}",
                    a.spent_month
                ));
            }
            if let Some(org) = &f.org {
                s.push_str(&format!(" org: {org}"));
            }
            if !f.roles.is_empty() {
                s.push_str(&format!(" roles: {}", f.roles.join(", ")));
            }
            if let Some(c) = &f.capabilities {
                s.push_str(&format!("\n  {c}"));
            }
            if let Some(e) = &a.error {
                s.push_str(&format!("\n  invalid: {e}"));
            }
            s.push('\n');
            rows.push(serde_json::json!({
                "name": f.name,
                "title": f.title,
                "reports_to": f.reports_to,
                "org": f.org,
                "roles": f.roles,
                "capabilities": f.capabilities,
                "status": a.status,
                "open_tasks": a.open_tasks,
                "error": a.error,
            }));
        }
        if s.is_empty() {
            s.push_str("no agents on the roster; theuth handles everything");
        }
        Ok(ToolOutput {
            structured: Some(serde_json::Value::Array(rows)),
            ..ToolOutput::ok(s)
        })
    }
}

/// Arguments for [`TeamHealthTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct TeamHealthArgs {
    /// Optional manager agent name to filter direct reports (omit for every agent with `reports_to`).
    #[serde(default)]
    pub manager: Option<String>,
}

/// `team_health`: engine-computed per-agent trailing-hour health counters and anomalies.
pub struct TeamHealthTool;

#[async_trait::async_trait]
impl Tool for TeamHealthTool {
    const NAME: &'static str = "team_health";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    type Args = TeamHealthArgs;

    fn description(&self) -> String {
        "Return engine-tracked trailing-hour health counters (spawns, live_children, model_calls, \
         tokens, tool_errors, stale_doing, repeated_calls) and active anomalies for every agent \
         that reports to a manager (or filter to one `manager`)."
            .into()
    }

    async fn call(&self, a: TeamHealthArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        let Some(roster) = crate::actor() else {
            return Ok(ToolOutput::err("roster is not running"));
        };
        let report = match roster.ask(TeamHealthQuery { manager: a.manager }).await {
            Ok(r) => r,
            Err(e) => return Ok(ToolOutput::err(e.to_string())),
        };
        let mut s = String::new();
        for row in &report.agents {
            s.push_str(&format!(
                "{} (manager: {}) — spawns: {} live_children: {} model_calls: {} tokens: {} tool_errors: {} stale_doing: {} repeated_calls: {}",
                row.agent,
                row.manager,
                row.spawns,
                row.live_children,
                row.model_calls,
                row.tokens,
                row.tool_errors,
                row.stale_doing.len(),
                row.repeated_calls,
            ));
            if !row.anomalies.is_empty() {
                let rules: Vec<String> = row
                    .anomalies
                    .iter()
                    .map(|an| format!("{}={}/{}", an.rule.as_str(), an.value, an.threshold))
                    .collect();
                s.push_str(&format!(" [ANOMALIES: {}]", rules.join(", ")));
            }
            s.push('\n');
        }
        if s.is_empty() {
            s.push_str("no managed agents on the roster");
        }
        Ok(ToolOutput {
            structured: Some(serde_json::to_value(&report)?),
            ..ToolOutput::ok(s)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::file;

    fn args(name: &str, reports_to: Option<&str>) -> AgentProposeArgs {
        AgentProposeArgs {
            name: AgentName::new(name).unwrap(),
            title: " Ops ".into(),
            reports_to: reports_to.map(str::to_owned),
            org: None,
            charter: "You are Ops.".into(),
            model: Some("gpt-5".into()),
            effort: None,
            budget: Some("40 USD/month".into()),
            tools: Some("mutating".into()),
            mcp: None,
            capabilities: None,
            memory_model: Some("anthropic/claude-haiku-5-5".into()),
            memory_effort: Some("low".into()),
            isolated_memory: Some(true),
            suggestions: None,
            limits: None,
            environments: None,
            roles: None,
        }
    }

    #[test]
    fn file_of_checks_reports_to_and_keeps_the_fields() {
        let shared = Shared::default();
        let cto = file_of(args("cto", None), AgentName::DEFAULT, &shared).unwrap();
        assert_eq!(
            (
                cto.reports_to.as_str(),
                cto.title.as_str(),
                cto.model.as_deref()
            ),
            ("theuth", "Ops", Some("gpt-5"))
        );
        assert_eq!(
            (cto.memory_model.as_deref(), cto.memory_effort.as_deref()),
            (Some("anthropic/claude-haiku-5-5"), Some("low"))
        );
        assert_eq!(
            cto.budget,
            Budget::Monthly {
                amount: 40.0,
                currency: "USD".into()
            }
        );
        assert!(!cto.paused && cto.proposed_by.is_none());
        assert!(cto.isolated_memory);
        let retained = file::parse("cto", &file::render(&cto)).unwrap();
        assert!(retained.isolated_memory);
        // an unknown manager is refused; a roster agent or theuth is fine; blank falls back to the default
        assert!(
            file_of(args("ops", Some("cto")), AgentName::DEFAULT, &shared)
                .unwrap_err()
                .contains("no such agent")
        );
        shared.set_files(
            BTreeMap::from([("cto".to_owned(), Ok(cto))]),
            file::default_agent(std::path::Path::new("/nonexistent"), None),
        );
        assert_eq!(
            file_of(args("ops", Some(" cto ")), AgentName::DEFAULT, &shared)
                .unwrap()
                .reports_to,
            "cto"
        );
        assert_eq!(
            file_of(args("ops", Some("")), "cto", &shared)
                .unwrap()
                .reports_to,
            "cto"
        );
        assert!(file_of(args("ops", Some("theuth")), "cto", &shared).is_ok());
        assert!(
            file_of(
                AgentProposeArgs {
                    budget: Some("lots".into()),
                    ..args("ops", None)
                },
                "cto",
                &shared
            )
            .is_err()
        );
    }

    #[test]
    fn mcp_arg_omitted_is_all_and_empty_is_none() {
        let base = r#""name":"ops","title":"Ops","charter":"You are Ops.""#;
        let parse = |extra: &str| {
            serde_json::from_str::<AgentProposeArgs>(&format!("{{{base}{extra}}}"))
                .unwrap()
                .mcp
        };
        assert_eq!(parse(""), None);
        assert_eq!(parse(r#","mcp":[]"#), Some(vec![]));
        assert_eq!(
            parse(r#","mcp":["grafana"]"#),
            Some(vec!["grafana".to_owned()])
        );
    }

    #[test]
    fn omitted_bool_args_deserialize_as_none() {
        let base = r#""name":"ops","title":"Ops","charter":"You are Ops.""#;
        let omitted: AgentPutArgs = serde_json::from_str(&format!("{{{base}}}")).unwrap();
        assert_eq!(omitted.agent.isolated_memory, None);
        assert_eq!(omitted.agent.suggestions, None);
        assert_eq!(omitted.paused, None);
        let explicit_false: AgentPutArgs = serde_json::from_str(&format!(
            "{{{base},\"isolated_memory\":false,\"suggestions\":false,\"paused\":false}}"
        ))
        .unwrap();
        assert_eq!(explicit_false.agent.isolated_memory, Some(false));
        assert_eq!(explicit_false.agent.suggestions, Some(false));
        assert_eq!(explicit_false.paused, Some(false));
        let explicit_true: AgentPutArgs = serde_json::from_str(&format!(
            "{{{base},\"isolated_memory\":true,\"suggestions\":true,\"paused\":true}}"
        ))
        .unwrap();
        assert_eq!(explicit_true.agent.isolated_memory, Some(true));
        assert_eq!(explicit_true.agent.suggestions, Some(true));
        assert_eq!(explicit_true.paused, Some(true));
    }

    #[test]
    fn hiring_block_reaches_theuth_and_the_desk_manual_points_at_propose() {
        let dir = std::env::temp_dir();
        let attended =
            agent::frame::baseline(&dir, None, "", PROMPT, None, None, true, false, false);
        let unattended =
            agent::frame::baseline(&dir, None, "", PROMPT, None, None, false, false, false);
        for p in [&attended, &unattended] {
            assert!(p.contains("## Hiring\n"), "{p}");
            assert!(
                p.contains("`agent_draft()`")
                    && p.contains("`agent_put()`")
                    && p.contains("Never tell the user to write or edit a file")
            );
        }
        let theuth_manual = crate::desk::manual(&file::default_agent(&dir, None), 3);
        assert!(
            theuth_manual.contains("`agent_propose()`")
                && theuth_manual.contains("edit existing agents directly with `agent_put()`"),
            "{theuth_manual}"
        );
        let ops_manual = crate::desk::manual(&file::parse("ops", "Ops.").unwrap(), 3);
        assert!(
            ops_manual.contains("`agent_propose()`")
                && ops_manual.contains("You may not call `agent_put()`"),
            "{ops_manual}"
        );
    }

    #[test]
    fn agent_put_schema_documents_clear_values() {
        let schema = serde_json::to_value(schemars::schema_for!(AgentPutArgs)).unwrap();
        let props = schema["properties"].as_object().unwrap();
        for field in [
            "org",
            "model",
            "effort",
            "tools",
            "capabilities",
            "memory_model",
            "memory_effort",
        ] {
            let desc = props[field]["description"].as_str().unwrap_or_default();
            assert!(
                desc.contains("\"\""),
                "schema description for {field} must state clear value `\"\"`: {desc}"
            );
        }
        let mcp_desc = props["mcp"]["description"].as_str().unwrap_or_default();
        assert!(
            mcp_desc.contains("[\"*\"]") && mcp_desc.contains("[]"),
            "schema description for mcp must state clear value `[\"*\"]` and `[]`: {mcp_desc}"
        );
        let budget_desc = props["budget"]["description"].as_str().unwrap_or_default();
        assert!(
            budget_desc.contains("\"\"") && budget_desc.contains("none"),
            "schema description for budget must state clear values: {budget_desc}"
        );
        let roles_desc = props["roles"]["description"].as_str().unwrap_or_default();
        assert!(
            roles_desc.contains("[]"),
            "schema description for roles must state clear value `[]`: {roles_desc}"
        );
    }

    #[test]
    fn roles_round_trip_through_file_of_and_merge_onto() {
        let shared = Shared::default();
        let created = file_of(
            AgentProposeArgs {
                roles: Some(vec!["builder".into(), "reviewer".into(), "builder".into()]),
                ..args("eng", None)
            },
            AgentName::DEFAULT,
            &shared,
        )
        .unwrap();
        assert_eq!(created.roles, vec!["builder", "reviewer"]);
        // Omitted `roles` on edit keeps stored roles.
        let kept = merge_onto(&created, args("eng", None), &shared).unwrap();
        assert_eq!(kept.roles, vec!["builder", "reviewer"]);
        // Explicit `roles` replaces stored roles.
        let updated = merge_onto(
            &created,
            AgentProposeArgs {
                roles: Some(vec!["merger".into()]),
                ..args("eng", None)
            },
            &shared,
        )
        .unwrap();
        assert_eq!(updated.roles, vec!["merger"]);
        // Empty `roles: []` clears stored roles.
        let cleared = merge_onto(
            &created,
            AgentProposeArgs {
                roles: Some(vec![]),
                ..args("eng", None)
            },
            &shared,
        )
        .unwrap();
        assert!(cleared.roles.is_empty());
        // Invalid or reserved role is rejected.
        assert!(
            file_of(
                AgentProposeArgs {
                    roles: Some(vec!["BadRole".into()]),
                    ..args("eng", None)
                },
                AgentName::DEFAULT,
                &shared,
            )
            .is_err()
        );
        assert!(
            merge_onto(
                &created,
                AgentProposeArgs {
                    roles: Some(vec!["user".into()]),
                    ..args("eng", None)
                },
                &shared,
            )
            .is_err()
        );
    }

    #[test]
    fn org_round_trip_through_file_of_and_merge_onto() {
        let shared = Shared::default();
        // `file_of` trims `org` and preserves original casing.
        let created = file_of(
            AgentProposeArgs {
                org: Some("  4aDay  ".into()),
                ..args("eng", None)
            },
            AgentName::DEFAULT,
            &shared,
        )
        .unwrap();
        assert_eq!(created.org.as_deref(), Some("4aDay"));

        // `None`, empty `""`, and whitespace-only `"   "` normalize to `None`.
        assert_eq!(
            file_of(args("eng", None), AgentName::DEFAULT, &shared)
                .unwrap()
                .org,
            None
        );
        assert_eq!(
            file_of(
                AgentProposeArgs {
                    org: Some(String::new()),
                    ..args("eng", None)
                },
                AgentName::DEFAULT,
                &shared,
            )
            .unwrap()
            .org,
            None
        );
        assert_eq!(
            file_of(
                AgentProposeArgs {
                    org: Some("   ".into()),
                    ..args("eng", None)
                },
                AgentName::DEFAULT,
                &shared,
            )
            .unwrap()
            .org,
            None
        );

        // Exact 64-char boundary is accepted.
        let max_org = "x".repeat(crate::org::ORG_MAX_CHARS);
        assert_eq!(
            file_of(
                AgentProposeArgs {
                    org: Some(max_org.clone()),
                    ..args("eng", None)
                },
                AgentName::DEFAULT,
                &shared,
            )
            .unwrap()
            .org
            .as_deref(),
            Some(max_org.as_str())
        );

        // `file_of` rejects control characters and >64 chars.
        assert_eq!(
            file_of(
                AgentProposeArgs {
                    org: Some("a\nb".into()),
                    ..args("eng", None)
                },
                AgentName::DEFAULT,
                &shared,
            )
            .unwrap_err(),
            crate::org::ERR_ORG_CONTROL_CHARS
        );
        assert_eq!(
            file_of(
                AgentProposeArgs {
                    org: Some("x".repeat(crate::org::ORG_MAX_CHARS + 1)),
                    ..args("eng", None)
                },
                AgentName::DEFAULT,
                &shared,
            )
            .unwrap_err(),
            crate::org::ERR_ORG_TOO_LONG
        );

        // `merge_onto` with omitted `org: None` preserves stored `"4aDay"`.
        let kept = merge_onto(&created, args("eng", None), &shared).unwrap();
        assert_eq!(kept.org.as_deref(), Some("4aDay"));

        // `merge_onto` with non-empty `org` replaces `"4aDay"` with `"GSC"`.
        let updated = merge_onto(
            &created,
            AgentProposeArgs {
                org: Some("GSC".into()),
                ..args("eng", None)
            },
            &shared,
        )
        .unwrap();
        assert_eq!(updated.org.as_deref(), Some("GSC"));

        // `merge_onto` with `""` or whitespace clears `org` back to `None`.
        let cleared_empty = merge_onto(
            &created,
            AgentProposeArgs {
                org: Some(String::new()),
                ..args("eng", None)
            },
            &shared,
        )
        .unwrap();
        assert_eq!(cleared_empty.org, None);

        let cleared_blank = merge_onto(
            &created,
            AgentProposeArgs {
                org: Some("   ".into()),
                ..args("eng", None)
            },
            &shared,
        )
        .unwrap();
        assert_eq!(cleared_blank.org, None);

        // `merge_onto` rejects invalid `org` (control chars / >64 chars).
        assert_eq!(
            merge_onto(
                &created,
                AgentProposeArgs {
                    org: Some("a\nb".into()),
                    ..args("eng", None)
                },
                &shared,
            )
            .unwrap_err(),
            crate::org::ERR_ORG_CONTROL_CHARS
        );
        assert_eq!(
            merge_onto(
                &created,
                AgentProposeArgs {
                    org: Some("x".repeat(crate::org::ORG_MAX_CHARS + 1)),
                    ..args("eng", None)
                },
                &shared,
            )
            .unwrap_err(),
            crate::org::ERR_ORG_TOO_LONG
        );
    }
}
