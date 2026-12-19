use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use crate as agent;
use agent::rpc_forward as forward;
use agent::rpc_support::RpcServerExt;
use agent::{Agents, ShowPrompt};
use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::types::ErrorObjectOwned;
use rpc_core::{Server, ask};
use runtime::{SessionId, TurnId};
use tools::{
    AlwaysAskError, AlwaysAskState, ApprovalsState, BuiltinCategory, BuiltinsSwitchError,
    ComputeEffectiveTools, DeleteToolCategory, DraftToolsInput, GetAlwaysAsk, GroupState,
    ListBuiltins, ListPrompts, ListServers, ListToolCategories, Mcp, ResetSessionToolOverrides,
    SessionEffectiveTools, SetAlwaysAsk, SetApprovals, SetBuiltinsDisabled,
    SetDefaultToolCategories, SetHidden, SetMcpCategory, SetSessionToolOverride, SetToolCategory,
    ToolCategoryInfo, ToolOverrideKind, ToolRegistry, UpsertToolCategory,
};
use uuid::Uuid;

/// 193 §7: the original six text tools kept for back-compat in `t mcp --session`.
pub const SESSION_TOOLS: [&str; 6] = [
    "read_file",
    "edit",
    "move_text",
    "copy_text",
    "indent",
    "clip",
];

/// P2: tool name exposed by `t mcp --session` and routed through `session_call_tool`
/// to run Python in the calling session's persistent Monty runtime.
pub const SESSION_PYTHON_TOOL: &str = "theuth_python";

/// Harness-provided tools excluded from `t mcp --session` (the six [`SESSION_TOOLS`]
/// text tools are intentionally kept).
const SESSION_EXCLUDED_HARNESS: &[&str] = &[
    "write_file",
    "shell",
    "start",
    "send",
    "screen",
    "wait",
    "cancel_job",
    "jobs",
    "glob",
    "grep",
    "list_dir",
];

/// Owner-only tools excluded from `t mcp --session`.
const SESSION_EXCLUDED_OWNER: &[&str] = &[
    "agent_put",
    "secret_delete",
    "secret_external_delete",
    "plugin_approve_request",
    "plugin_enable",
    "plugin_disable",
    "plugin_install",
    "plugin_uninstall",
    "autoresearch_start",
    "autoresearch_launch",
    "autoresearch_launch_card",
    "autoresearch_launch_now",
    "sandbox_takeover",
    "decide",
];

/// Dreaming-only tools excluded from `t mcp --session`.
const SESSION_EXCLUDED_DREAMING: &[&str] = &[
    "case_put",
    "case_list",
    "knowledge_merge",
    "knowledge_retitle",
    "knowledge_supersede",
    "knowledge_verify",
    "knowledge_archive",
    "preferences_set",
    "skill_learned_edit",
    "replay_case",
];

/// Case-insensitive word/segment check splitting on non-ASCII-alphanumeric separators.
fn has_token(s: &str, token: &str) -> bool {
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part.eq_ignore_ascii_case(token))
}

/// Simple glob matcher supporting `*` (zero or more chars) and `?` (one char).
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Hard-excluded tools that `t mcp --session` and `session_call_tool` never offer:
/// harness-owned file/shell/PTY/search tools (keeping [`SESSION_TOOLS`]), owner-only
/// tools, dreaming-only tools, and `experiment_*` tools.
pub fn session_tool_excluded(name: &str) -> bool {
    if SESSION_EXCLUDED_HARNESS.contains(&name)
        || SESSION_EXCLUDED_OWNER.contains(&name)
        || SESSION_EXCLUDED_DREAMING.contains(&name)
    {
        return true;
    }
    if name.starts_with("dreaming_")
        || name.starts_with("experiment_")
        || name.starts_with("autoresearch_launch")
    {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.contains("approve") || has_token(&lower, "hire")
}

/// Whether `name` (optionally coming from external MCP server `mcp_server`) is opt-in
/// only: excluded by default from `t mcp --session` unless matched by `--allow <glob>`.
pub fn session_tool_opt_in(name: &str, mcp_server: Option<&str>) -> bool {
    if name.starts_with("computer_")
        || matches!(name, "applescript" | "shortcuts" | "powershell")
        || name.starts_with("Hass")
        || matches!(name, "GetLiveContext" | "todo_get_items")
    {
        return true;
    }

    if let Some(server) = mcp_server {
        let s = server.to_ascii_lowercase();
        if s.contains("mikrotik")
            || s.contains("routeros")
            || s.contains("kubernetes")
            || s.contains("kubectl")
            || s.contains("argocd")
            || s.contains("homeassistant")
            || s.contains("home-assistant")
            || s.contains("home_assistant")
            || has_token(&s, "k8s")
            || has_token(&s, "kube")
            || has_token(&s, "argo")
            || has_token(&s, "hass")
        {
            return true;
        }
    }

    let lower = name.to_ascii_lowercase();
    lower.contains("mikrotik")
        || lower.contains("routeros")
        || lower.contains("kubernetes")
        || lower.contains("kubectl")
        || lower.contains("argocd")
        || has_token(&lower, "k8s")
        || lower.starts_with("kube_")
        || lower.starts_with("kube-")
        || lower.starts_with("argo_")
        || lower.starts_with("argo-")
}

/// Whether `t mcp --session` should offer `name` (optionally from `mcp_server`) given
/// the configured `--allow <glob>` opt-in patterns.
pub fn session_tool_allowed(name: &str, mcp_server: Option<&str>, allow_globs: &[String]) -> bool {
    if session_tool_excluded(name) {
        return false;
    }
    if !session_tool_opt_in(name, mcp_server) {
        return true;
    }
    allow_globs.iter().any(|pattern| {
        glob_matches(pattern, name)
            || mcp_server.is_some_and(|server| {
                glob_matches(pattern, server)
                    || glob_matches(pattern, &format!("mcp:{server}"))
                    || glob_matches(pattern, &format!("{server}.{name}"))
                    || glob_matches(pattern, &format!("{server}/{name}"))
            })
    })
}

static PYTHON_POOL: LazyLock<tokio::sync::Mutex<Option<Arc<agent::repl::MontyPool>>>> =
    LazyLock::new(|| tokio::sync::Mutex::new(None));

static SESSION_PYTHON_LOCKS: LazyLock<
    parking_lot::Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>,
> = LazyLock::new(Default::default);

async fn python_pool() -> Option<Arc<agent::repl::MontyPool>> {
    let mut guard = PYTHON_POOL.lock().await;
    if let Some(pool) = guard.as_ref() {
        return Some(Arc::clone(pool));
    }
    let pool = agent::repl::open_default_pool(agent::repl::REPL_POOL_MAX).await?;
    *guard = Some(Arc::clone(&pool));
    Some(pool)
}

fn session_python_lock(session: SessionId) -> Arc<tokio::sync::Mutex<()>> {
    SESSION_PYTHON_LOCKS
        .lock()
        .entry(session)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Run Python in `session`'s persistent Monty runtime (the same on-disk dump and
/// approval/cwd/registry context the native `python` tool uses).
async fn run_session_python(
    rt: &runtime::Runtime,
    session: SessionId,
    code: String,
) -> RpcResult<tools::ToolOutput> {
    let registry = rpc_core::lookup::<ToolRegistry>(tools::REGISTRY_ACTOR)?;
    let Some(pool) = python_pool().await else {
        return Ok(tools::ToolOutput::err(
            "python runtime is off (worker pool failed to start)",
        ));
    };
    let lock = session_python_lock(session);
    let _guard = lock.lock().await;
    let cwd = tools::seat::seat_of(session)
        .cwd
        .unwrap_or_else(|| rt.data_dir.clone());
    let spawn_limit = match rpc_core::lookup::<Agents>(agent::AGENT_ACTOR) {
        Ok(agents) => agents
            .ask(agent::supervisor::SpawnLimit(session))
            .await
            .ok()
            .flatten(),
        Err(_) => None,
    };
    let cx = agent::repl::RunCx {
        session,
        turn: TurnId::new(),
        rt: rt.clone(),
        registry,
        spill_dir: rt.data_dir.join("spill"),
        cwd,
        permit: None,
        local: Vec::new(),
        endless: None,
        spawn_limit,
    };
    let mut repl = agent::repl::Repl::open(&pool, session, &rt.data_dir, cx).await;
    let call_id = format!("mcp-py-{}", Uuid::now_v7());
    let out = repl.run(&call_id, &code).await;
    repl.close().await;
    Ok(out)
}

/// Tooling RPC methods owned by this plugin.
#[rpc_core_macros::rpc_descriptors(owner = "agent", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait AgentToolingApi {
    /// 193 §7: run one registry tool ([`SESSION_TOOLS`] only) in `session` — its cwd, approval
    /// policy and secret handling, through the registry's `Invoke` — for the `t mcp --session`
    /// shim. A name outside the allowlist (invalid params) or an authorize refusal is an RPC
    /// `Err`; the tool's own failure is the returned output with `is_error`.
    #[method(name = "session_call_tool", with_extensions)]
    async fn session_call_tool(
        &self,
        session: SessionId,
        name: String,
        args: serde_json::Value,
    ) -> RpcResult<tools::ToolOutput>;
    /// Hide (or show again) registered tools for one session and its
    /// subagents, in memory: absent from the model's tool list, `unknown tool`
    /// when called. An `mcp:<server>` entry hides every tool of that MCP server,
    /// including tools it registers after a reconnect or restart; a `cat:<id>`
    /// entry (206) hides every builtin of that category the same way (a call
    /// then says the tool is turned off). A running turn picks the change up
    /// before its next model call (prompt index, python runtime functions,
    /// direct tools). The persistent form is `set_mcp_gate(.., Some(Off))` for
    /// MCP tools and `set_builtins_disabled` for builtins.
    #[method(name = "set_mcp_hidden", with_extensions)]
    async fn set_mcp_hidden(
        &self,
        session: SessionId,
        tools: Vec<String>,
        hidden: bool,
    ) -> RpcResult<()>;
    /// 206: the harness's builtin tools by category (display order, tools sorted by
    /// name; empty categories left out), each with `disabled` (harness-wide,
    /// `tools.builtins.disabled`) and, with a session, `hidden` (its or an ancestor's
    /// `set_mcp_hidden` set, by name or `cat:<id>`), answered by the session's owner.
    #[method(name = "list_builtins", with_extensions)]
    async fn list_builtins(&self, session: Option<SessionId>) -> RpcResult<Vec<BuiltinCategory>>;
    /// List high-level tool categories. With `session`, visibility and the list itself are
    /// answered by that session's owner, as for `list_builtins`.
    #[method(name = "list_tool_categories", with_extensions)]
    async fn list_tool_categories(
        &self,
        session: Option<SessionId>,
    ) -> RpcResult<Vec<ToolCategoryInfo>>;
    /// Effective tool state and provenance reason for every category, builtin group, and MCP
    /// server for a live `session` (or a new-chat `draft` when `session` is `None`), resolved by
    /// the engine's exact precedence (profile stack → session overrides → harness-wide off /
    /// `never:`) and measured for request token size.
    #[method(name = "session_effective_tools", with_extensions)]
    async fn session_effective_tools(
        &self,
        session: Option<SessionId>,
        draft: Option<DraftToolsInput>,
    ) -> RpcResult<SessionEffectiveTools>;
    /// Atomically set a per-session effective state override for one builtin group
    /// (`target_kind = "group"`), MCP server (`"mcp"`), or high-level category (`"category"`).
    /// Harness-wide disabled / `never:` entries and base-floor `always_on` groups cannot be
    /// overridden here.
    #[method(name = "set_session_tool_override", with_extensions)]
    async fn set_session_tool_override(
        &self,
        session: SessionId,
        target_kind: ToolOverrideKind,
        target_id: String,
        state: GroupState,
    ) -> RpcResult<()>;
    /// Clear all per-session tool overrides on `session`, returning every group and MCP server
    /// to its profile baseline and harness-wide settings.
    #[method(name = "reset_session_tool_overrides", with_extensions)]
    async fn reset_session_tool_overrides(&self, session: SessionId) -> RpcResult<()>;
    /// The owner overrides that let `session`'s subagents get a broader profile and risk
    /// ceiling than `session` itself: harness-wide, the session's own switch, and the roster
    /// agent it works for. Readable by anyone who may read the session.
    #[method(name = "session_subagent_exceed", with_extensions)]
    async fn session_subagent_exceed(
        &self,
        session: SessionId,
    ) -> RpcResult<agent::SubagentExceedState>;
    /// Set the owner's per-session switch "subagents may exceed this session's tools". Only
    /// the owner's own press on the engine that runs the session; an agent's call (the
    /// internal peer), a guest or a forwarded call is refused.
    #[method(name = "set_session_subagent_exceed", with_extensions)]
    async fn set_session_subagent_exceed(
        &self,
        session: SessionId,
        on: bool,
    ) -> RpcResult<agent::SubagentExceedState>;
    /// Create or update a custom tool category in this engine's `config.yaml`.
    #[method(name = "upsert_tool_category", with_extensions)]
    async fn upsert_tool_category(
        &self,
        id: Option<String>,
        label: String,
        description: Option<String>,
    ) -> RpcResult<ToolCategoryInfo>;
    /// Delete a custom tool category and its assignments and new-chat default.
    #[method(name = "delete_tool_category", with_extensions)]
    async fn delete_tool_category(&self, id: String) -> RpcResult<()>;
    /// Assign an MCP server to a tool category, or clear the assignment with `None`.
    #[method(name = "set_mcp_category", with_extensions)]
    async fn set_mcp_category(&self, server: String, category: Option<String>) -> RpcResult<()>;
    /// Override a native tool's category, or restore its default with `None`.
    #[method(name = "set_tool_category", with_extensions)]
    async fn set_tool_category(&self, tool: String, category: Option<String>) -> RpcResult<()>;
    /// Set the category hides persisted into brand-new root interactive sessions.
    #[method(name = "set_default_tool_categories", with_extensions)]
    async fn set_default_tool_categories(&self, disabled: Vec<String>) -> RpcResult<()>;
    /// 206: switch builtin tools off (`disabled: true`) or on again for every session
    /// on an engine; `names` are registered builtin names and `cat:<id>` keys (when
    /// switching on, also any name in the set, so a stale entry can go). With
    /// `session`, the engine that owns that session changes its set (forwarded as
    /// `list_builtins`); without, this engine. Persists to `tools.builtins.disabled` in
    /// that engine's `config.yaml` before applying; running turns pick it up before
    /// their next model call. A name that is neither is invalid params; a file that
    /// cannot be written is an internal error saying why. Either way nothing changes.
    #[method(name = "set_builtins_disabled", with_extensions)]
    async fn set_builtins_disabled(
        &self,
        names: Vec<String>,
        disabled: bool,
        session: Option<SessionId>,
    ) -> RpcResult<()>;
    /// Turn approval prompts on/off for `session`, or globally (persisted) with `None`.
    /// 183 §4.5 (W-4): on a session `enabled` pins `sessions.approvals` to
    /// `'on'`/`'off'`; `clear: true` drops the pin (inherit `tools.approvals`).
    #[method(name = "set_approvals", with_extensions)]
    async fn set_approvals(
        &self,
        session: Option<SessionId>,
        enabled: bool,
        clear: Option<bool>,
    ) -> RpcResult<ApprovalsState>;
    /// 219 §5: the always-ask entries in force for `session` (its own, its ancestors' as
    /// `inherited`) and harness-wide (`global`), answered by the session's owner; without
    /// `session`, this engine's global list.
    #[method(name = "get_always_ask", with_extensions)]
    async fn get_always_ask(&self, session: Option<SessionId>) -> RpcResult<AlwaysAskState>;
    /// 219 §5: mark (`on`) or unmark a tool name or `mcp:<server>` key as always ask, for
    /// `session` (and its subagents) on its owner, or harness-wide (`tools.always_ask`,
    /// persisted) with `None`. Adding is never gated; removing a present entry needs the
    /// owner's own press (desktop/app socket), else a human-only card `always_ask.remove`.
    /// A loop-local or empty name is invalid params; a config that cannot be written or a
    /// removal not approved is an internal error.
    #[method(name = "set_always_ask", with_extensions)]
    async fn set_always_ask(
        &self,
        session: Option<SessionId>,
        tool: String,
        on: bool,
    ) -> RpcResult<AlwaysAskState>;
    /// The assembled system prompt; without `session` the peers section is omitted.
    #[method(name = "get_prompt", with_extensions)]
    async fn get_prompt(&self, session: Option<SessionId>) -> RpcResult<String>;
    /// 232 §13.4 / §23.2: active, inherited, pending_off, running_jobs, and available
    /// environments on `session`, answered by the session's owner.
    #[method(name = "get_session_environments", with_extensions)]
    async fn get_session_environments(
        &self,
        session: SessionId,
    ) -> RpcResult<agent::env_hooks::SessionEnvironmentsResponse>;
    /// 232 §13.4 / §17.4 L5 / §23.2: activate (`on: true`) or deactivate (`on: false`) an
    /// approved environment on `session` on its owner. `when` is `"now"` (default) or
    /// `"after_jobs"` (defers off-toggle until running session jobs/PTYs finish).
    #[method(name = "set_session_environments", with_extensions)]
    async fn set_session_environments(
        &self,
        session: SessionId,
        name: String,
        on: bool,
        when: Option<String>,
    ) -> RpcResult<agent::env_hooks::SessionEnvironmentsResponse>;
    /// 232 §21.2 / §22 / §23.2: list project default environments (`[{ env, mode }]`).
    #[method(name = "get_project_environments", with_extensions)]
    async fn get_project_environments(
        &self,
        project: String,
    ) -> RpcResult<agent::store::project_envs::ProjectEnvironmentsResponse>;
    /// 232 §21.2 / §22 / §23.2: add/update (`on: true`, `mode: "on"|"available"`) or remove
    /// (`on: false`) a project default environment. Owner press required for `on: true`.
    #[method(name = "set_project_environments", with_extensions)]
    async fn set_project_environments(
        &self,
        project: String,
        env: String,
        on: bool,
        mode: Option<String>,
    ) -> RpcResult<agent::store::project_envs::ProjectEnvironmentsResponse>;
}

#[async_trait]
impl AgentToolingApiServer for Server {
    async fn session_call_tool(
        &self,
        ext: &Extensions,
        session: SessionId,
        name: String,
        args: serde_json::Value,
    ) -> RpcResult<tools::ToolOutput> {
        if session_tool_excluded(&name) {
            return Err(ErrorObjectOwned::owned(
                jsonrpsee::types::error::INVALID_PARAMS_CODE,
                format!("`{name}` is not offered to a session's MCP shim"),
                None::<()>,
            ));
        }
        self.authorize(ext, session).await?;
        if name == SESSION_PYTHON_TOOL {
            let py: agent::repl::PythonArgs = serde_json::from_value(args).map_err(|e| {
                ErrorObjectOwned::owned(
                    jsonrpsee::types::error::INVALID_PARAMS_CODE,
                    format!("invalid `{SESSION_PYTHON_TOOL}` arguments: {e}"),
                    None::<()>,
                )
            })?;
            return run_session_python(&self.rt, session, py.code).await;
        }
        ask::<ToolRegistry, _>(
            tools::REGISTRY_ACTOR,
            tools::Invoke(tools::ToolCall {
                id: format!("mcp-{}", Uuid::now_v7()),
                name,
                args,
                session,
                quiet: false,
            }),
        )
        .await
    }

    async fn set_mcp_hidden(
        &self,
        ext: &Extensions,
        session: SessionId,
        tools: Vec<String>,
        hidden: bool,
    ) -> RpcResult<()> {
        self.authorize_fwd(ext, session).await?;
        if let Some(r) =
            forward::route(ext, session, "set_mcp_hidden", (session, &tools, hidden)).await?
        {
            return Ok(r);
        }
        ask::<ToolRegistry, _>(
            tools::REGISTRY_ACTOR,
            SetHidden {
                session,
                tools,
                hidden,
            },
        )
        .await
    }

    async fn list_builtins(
        &self,
        ext: &Extensions,
        session: Option<SessionId>,
    ) -> RpcResult<Vec<BuiltinCategory>> {
        self.authorize_opt_fwd(ext, session).await?;
        // The hides live in the owner's registry (`set_mcp_hidden` runs there), as
        // for `list_mcp`: owner offline → `-32010`, never this engine's state.
        if let Some(s) = session
            && let Some(r) = forward::route(ext, s, "list_builtins", (session,)).await?
        {
            return Ok(r);
        }
        ask::<ToolRegistry, _>(tools::REGISTRY_ACTOR, ListBuiltins(session)).await
    }

    async fn list_tool_categories(
        &self,
        ext: &Extensions,
        session: Option<SessionId>,
    ) -> RpcResult<Vec<ToolCategoryInfo>> {
        self.authorize_opt_fwd(ext, session).await?;
        if let Some(s) = session
            && let Some(r) = forward::route(ext, s, "list_tool_categories", (session,)).await?
        {
            return Ok(r);
        }
        ask::<ToolRegistry, _>(tools::REGISTRY_ACTOR, ListToolCategories(session)).await
    }

    async fn session_effective_tools(
        &self,
        ext: &Extensions,
        session: Option<SessionId>,
        draft: Option<DraftToolsInput>,
    ) -> RpcResult<SessionEffectiveTools> {
        self.authorize_opt_fwd(ext, session).await?;
        if let Some(s) = session
            && let Some(r) =
                forward::route(ext, s, "session_effective_tools", (session, &draft)).await?
        {
            return Ok(r);
        }
        let mcp_servers = match rpc_core::lookup::<Mcp>(tools::MCP_ACTOR) {
            Ok(mcp) => mcp.ask(ListServers { session }).await.unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        let plugin_prompts = ask::<ToolRegistry, _>(tools::REGISTRY_ACTOR, ListPrompts).await?;
        if let Some(sid) = session {
            let ctx = ask::<Agents, _>(
                agent::AGENT_ACTOR,
                agent::GetSessionEffectiveContext { session: sid },
            )
            .await?;
            let computed = ask::<ToolRegistry, _>(
                tools::REGISTRY_ACTOR,
                ComputeEffectiveTools {
                    session: Some(sid),
                    loadout: Some(ctx.loadout),
                    fallback_overrides: Some(ctx.persisted_hidden),
                    draft_unhidden: Vec::new(),
                    apply_default_disabled: false,
                    mcp_servers,
                },
            )
            .await?;
            return Ok(agent::profiles::finalize_effective_tools(
                &self.rt.data_dir,
                computed,
                plugin_prompts,
                ctx.has_messages,
                ctx.measure_cfg.runtime_only,
                ctx.measure_cfg.status_tool,
                ctx.measure_cfg.has_pool,
                &ctx.measure_cfg.model,
            ));
        }

        // New-chat draft preview (`session == None`).
        let draft = draft.unwrap_or_default();
        let has_narrowing =
            draft.profiles.is_some() || !draft.tools_extra.is_empty() || !draft.never.is_empty();
        let loadout = if has_narrowing {
            tools::profiles::resolve_for_subject(
                &self.rt.data_dir,
                tools::SessionSubject::Scoped,
                draft.profiles.as_deref(),
                &draft.tools_extra,
                &draft.never,
                0,
            )
            .map_err(|e| {
                ErrorObjectOwned::owned(jsonrpsee::types::error::INVALID_PARAMS_CODE, e, None::<()>)
            })?
        } else {
            tools::SessionLoadout::everything(0)
        };
        let cfg = ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetProfileMeasureConfig).await?;
        let computed = ask::<ToolRegistry, _>(
            tools::REGISTRY_ACTOR,
            ComputeEffectiveTools {
                session: None,
                loadout: Some(loadout),
                fallback_overrides: Some(draft.overrides),
                draft_unhidden: draft.unhidden,
                apply_default_disabled: draft.profiles.is_none(),
                mcp_servers,
            },
        )
        .await?;
        Ok(agent::profiles::finalize_effective_tools(
            &self.rt.data_dir,
            computed,
            plugin_prompts,
            false,
            cfg.runtime_only,
            cfg.status_tool,
            cfg.has_pool,
            &cfg.model,
        ))
    }

    async fn session_subagent_exceed(
        &self,
        ext: &Extensions,
        session: SessionId,
    ) -> RpcResult<agent::SubagentExceedState> {
        self.authorize_fwd(ext, session).await?;
        if let Some(r) = forward::route(ext, session, "session_subagent_exceed", (session,)).await?
        {
            return Ok(r);
        }
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            agent::GetSubagentExceed {
                session: Some(session),
            },
        )
        .await
    }

    async fn set_session_subagent_exceed(
        &self,
        ext: &Extensions,
        session: SessionId,
        on: bool,
    ) -> RpcResult<agent::SubagentExceedState> {
        if !secrets::rpc::human_press(ext) || ext.get::<forward::Forwarded>().is_some() {
            return Err(ErrorObjectOwned::owned(
                rpc_core::UNAUTHORIZED,
                "letting subagents exceed this session's tools is the owner's own setting: switch it in the session menu on the engine that runs the session",
                None::<()>,
            ));
        }
        self.authorize(ext, session).await?;
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            agent::SetSessionSubagentsExceed { session, on },
        )
        .await?;
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            agent::GetSubagentExceed {
                session: Some(session),
            },
        )
        .await
    }

    async fn set_session_tool_override(
        &self,
        ext: &Extensions,
        session: SessionId,
        target_kind: ToolOverrideKind,
        target_id: String,
        state: GroupState,
    ) -> RpcResult<()> {
        self.authorize_fwd(ext, session).await?;
        if let Some(r) = forward::route(
            ext,
            session,
            "set_session_tool_override",
            (session, target_kind, &target_id, state),
        )
        .await?
        {
            return Ok(r);
        }
        let ctx = ask::<Agents, _>(
            agent::AGENT_ACTOR,
            agent::GetSessionEffectiveContext { session },
        )
        .await
        .ok();
        // Unknown context: a subagent stays bounded (fail closed; a root has no parent).
        let bound_to_parent = ctx.as_ref().is_none_or(|c| c.bound_to_parent);
        let registry = rpc_core::lookup::<ToolRegistry>(tools::REGISTRY_ACTOR)?;
        match registry
            .ask(SetSessionToolOverride {
                session,
                target_kind,
                target_id,
                state,
                fallback_loadout: ctx.as_ref().map(|c| c.loadout.clone()),
                fallback_overrides: ctx.map(|c| c.persisted_hidden),
                bound_to_parent,
            })
            .await
        {
            Ok(()) => Ok(()),
            Err(kameo::error::SendError::HandlerError(msg)) => Err(ErrorObjectOwned::owned(
                jsonrpsee::types::error::INVALID_PARAMS_CODE,
                msg,
                None::<()>,
            )),
            Err(e) => Err(ErrorObjectOwned::owned(
                rpc_core::ASK_FAILED,
                e.to_string(),
                None::<()>,
            )),
        }
    }

    async fn reset_session_tool_overrides(
        &self,
        ext: &Extensions,
        session: SessionId,
    ) -> RpcResult<()> {
        self.authorize_fwd(ext, session).await?;
        if let Some(r) =
            forward::route(ext, session, "reset_session_tool_overrides", (session,)).await?
        {
            return Ok(r);
        }
        ask::<ToolRegistry, _>(tools::REGISTRY_ACTOR, ResetSessionToolOverrides { session }).await
    }

    async fn upsert_tool_category(
        &self,
        ext: &Extensions,
        id: Option<String>,
        label: String,
        description: Option<String>,
    ) -> RpcResult<ToolCategoryInfo> {
        self.authorize_opt_fwd(ext, None).await?;
        ask::<ToolRegistry, _>(
            tools::REGISTRY_ACTOR,
            UpsertToolCategory {
                id,
                label,
                description,
            },
        )
        .await
    }

    async fn delete_tool_category(&self, ext: &Extensions, id: String) -> RpcResult<()> {
        self.authorize_opt_fwd(ext, None).await?;
        ask::<ToolRegistry, _>(tools::REGISTRY_ACTOR, DeleteToolCategory { id }).await
    }

    async fn set_mcp_category(
        &self,
        ext: &Extensions,
        server: String,
        category: Option<String>,
    ) -> RpcResult<()> {
        self.authorize_opt_fwd(ext, None).await?;
        ask::<ToolRegistry, _>(tools::REGISTRY_ACTOR, SetMcpCategory { server, category }).await
    }

    async fn set_tool_category(
        &self,
        ext: &Extensions,
        tool: String,
        category: Option<String>,
    ) -> RpcResult<()> {
        self.authorize_opt_fwd(ext, None).await?;
        ask::<ToolRegistry, _>(tools::REGISTRY_ACTOR, SetToolCategory { tool, category }).await
    }

    async fn set_default_tool_categories(
        &self,
        ext: &Extensions,
        disabled: Vec<String>,
    ) -> RpcResult<()> {
        self.authorize_opt_fwd(ext, None).await?;
        ask::<ToolRegistry, _>(tools::REGISTRY_ACTOR, SetDefaultToolCategories { disabled }).await
    }

    async fn set_builtins_disabled(
        &self,
        ext: &Extensions,
        names: Vec<String>,
        disabled: bool,
        session: Option<SessionId>,
    ) -> RpcResult<()> {
        self.authorize_opt_fwd(ext, session).await?;
        // The set the owner lists is the owner's: change it there, as `set_mcp_hidden`.
        if let Some(s) = session
            && let Some(r) =
                forward::route(ext, s, "set_builtins_disabled", (&names, disabled, session)).await?
        {
            return Ok(r);
        }
        let registry = rpc_core::lookup::<ToolRegistry>(tools::REGISTRY_ACTOR)?;
        match registry.ask(SetBuiltinsDisabled { names, disabled }).await {
            Ok(()) => Ok(()),
            Err(kameo::error::SendError::HandlerError(e)) => {
                let code = match e {
                    BuiltinsSwitchError::Unknown(_) => jsonrpsee::types::error::INVALID_PARAMS_CODE,
                    BuiltinsSwitchError::NotWritten(_) => {
                        jsonrpsee::types::error::INTERNAL_ERROR_CODE
                    }
                };
                Err(ErrorObjectOwned::owned(code, e.to_string(), None::<()>))
            }
            Err(e) => Err(ErrorObjectOwned::owned(
                rpc_core::ASK_FAILED,
                e.to_string(),
                None::<()>,
            )),
        }
    }

    async fn set_approvals(
        &self,
        ext: &Extensions,
        session: Option<SessionId>,
        enabled: bool,
        clear: Option<bool>,
    ) -> RpcResult<ApprovalsState> {
        self.authorize_opt_fwd(ext, session).await?;
        // 183 §4.5: run on the owner, which persists the pin on the row. `clear`
        // travels only when set, so a pre-183 owner still answers the plain call.
        if let Some(s) = session {
            let forwarded = match clear {
                Some(c) => forward::route(ext, s, "set_approvals", (session, enabled, c)).await?,
                None => forward::route(ext, s, "set_approvals", (session, enabled)).await?,
            };
            if let Some(r) = forwarded {
                return Ok(r);
            }
        }
        ask::<ToolRegistry, _>(
            tools::REGISTRY_ACTOR,
            SetApprovals {
                session,
                enabled,
                clear: clear.unwrap_or(false),
            },
        )
        .await
    }

    async fn get_prompt(&self, ext: &Extensions, session: Option<SessionId>) -> RpcResult<String> {
        self.authorize_opt(ext, session).await?;
        ask::<Agents, _>(agent::AGENT_ACTOR, ShowPrompt { session }).await
    }

    async fn get_always_ask(
        &self,
        ext: &Extensions,
        session: Option<SessionId>,
    ) -> RpcResult<AlwaysAskState> {
        self.authorize_opt_fwd(ext, session).await?;
        if let Some(s) = session
            && let Some(r) = forward::route(ext, s, "get_always_ask", (session,)).await?
        {
            return Ok(r);
        }
        ask::<ToolRegistry, _>(tools::REGISTRY_ACTOR, GetAlwaysAsk { session }).await
    }

    async fn set_always_ask(
        &self,
        ext: &Extensions,
        session: Option<SessionId>,
        tool: String,
        on: bool,
    ) -> RpcResult<AlwaysAskState> {
        self.authorize_opt_fwd(ext, session).await?;
        // One normalised name for the forward, the human check and the registry (which trims
        // too), so `" shell"` cannot pass the check as absent and then remove `shell`.
        let tool = tool.trim().to_owned();
        if let Some(s) = session
            && let Some(r) = forward::route(ext, s, "set_always_ask", (session, &tool, on)).await?
        {
            return Ok(r);
        }
        // §2.4: removing an entry this scope holds needs the human; adding never does.
        if !on && !secrets::rpc::human_press(ext) {
            let state =
                ask::<ToolRegistry, _>(tools::REGISTRY_ACTOR, GetAlwaysAsk { session }).await?;
            let own = if session.is_some() {
                &state.session
            } else {
                &state.global
            };
            if own.contains(&tool) {
                let here = match ext.get::<forward::Forwarded>() {
                    Some(_) => Some(
                        ask::<agent::Agents, _>(agent::AGENT_ACTOR, agent::DurableStore)
                            .await?
                            .engine()
                            .to_owned(),
                    ),
                    None => None,
                };
                confirm_removal(session, &tool, here.as_deref()).await?;
            }
        }
        let registry = rpc_core::lookup::<ToolRegistry>(tools::REGISTRY_ACTOR)?;
        match registry.ask(SetAlwaysAsk { session, tool, on }).await {
            Ok(state) => Ok(state),
            Err(kameo::error::SendError::HandlerError(e)) => {
                let code = match e {
                    AlwaysAskError::LoopLocal(_) | AlwaysAskError::Empty => {
                        jsonrpsee::types::error::INVALID_PARAMS_CODE
                    }
                    AlwaysAskError::NotWritten(_) => jsonrpsee::types::error::INTERNAL_ERROR_CODE,
                };
                Err(ErrorObjectOwned::owned(code, e.to_string(), None::<()>))
            }
            Err(e) => Err(ErrorObjectOwned::owned(
                rpc_core::ASK_FAILED,
                e.to_string(),
                None::<()>,
            )),
        }
    }

    async fn get_session_environments(
        &self,
        ext: &Extensions,
        session: SessionId,
    ) -> RpcResult<agent::env_hooks::SessionEnvironmentsResponse> {
        self.authorize_fwd(ext, session).await?;
        if let Some(r) =
            forward::route(ext, session, "get_session_environments", (session,)).await?
        {
            return Ok(r);
        }
        let store = ask::<agent::Agents, _>(agent::AGENT_ACTOR, agent::StoreFor(session)).await?;
        let durable = ask::<agent::Agents, _>(agent::AGENT_ACTOR, agent::DurableStore).await?;
        let active = store.session_environments(session).await.map_err(|e| {
            ErrorObjectOwned::owned(
                jsonrpsee::types::error::INTERNAL_ERROR_CODE,
                format!("session environments: {e:#}"),
                None::<()>,
            )
        })?;
        session_environments_state(&store, &durable, session, &active).await
    }

    async fn set_session_environments(
        &self,
        ext: &Extensions,
        session: SessionId,
        name: String,
        on: bool,
        when: Option<String>,
    ) -> RpcResult<agent::env_hooks::SessionEnvironmentsResponse> {
        self.authorize_fwd(ext, session).await?;
        let name = name.trim().to_owned();
        let when_norm = match when.as_deref().map(str::trim) {
            None | Some("") | Some("now") => "now",
            Some("after_jobs") => "after_jobs",
            Some(other) => {
                return Err(ErrorObjectOwned::owned(
                    jsonrpsee::types::error::INVALID_PARAMS_CODE,
                    format!("invalid `when` value `{other}` (expected `now` or `after_jobs`)"),
                    None::<()>,
                ));
            }
        };
        if let Some(r) = forward::route(
            ext,
            session,
            "set_session_environments",
            (session, &name, on, when.as_deref()),
        )
        .await?
        {
            return Ok(r);
        }
        if name.is_empty() {
            return Err(ErrorObjectOwned::owned(
                jsonrpsee::types::error::INVALID_PARAMS_CODE,
                "environment name must not be empty",
                None::<()>,
            ));
        }
        let store = ask::<agent::Agents, _>(agent::AGENT_ACTOR, agent::StoreFor(session)).await?;
        let durable = ask::<agent::Agents, _>(agent::AGENT_ACTOR, agent::DurableStore).await?;
        let current = store.session_environments(session).await.map_err(|e| {
            ErrorObjectOwned::owned(
                jsonrpsee::types::error::INTERNAL_ERROR_CODE,
                format!("session environments: {e:#}"),
                None::<()>,
            )
        })?;
        let overlay = tools::spawn_wrap::env_overlay();
        if on {
            agent::env_hooks::clear_pending_off(session, &name);
            if let Some(ov) = &overlay {
                ov.validate_activate(session, &name).await.map_err(|e| {
                    ErrorObjectOwned::owned(
                        jsonrpsee::types::error::INVALID_PARAMS_CODE,
                        format!("{e:#}"),
                        None::<()>,
                    )
                })?;
            }
            // 232 §9 / 219 §2.4 / B8: activating an environment needs the owner's press
            // (desktop/app socket) or an already-approved `env_request` call naming the
            // same environment and session, else a human-only card `env.activate`.
            if !current.contains(&name) && !has_env_activate_press(ext, session, &name) {
                let here = ext
                    .get::<forward::Forwarded>()
                    .map(|_| store.engine().to_owned());
                confirm_env_activate(session, &name, here.as_deref()).await?;
            }
        } else {
            // B8: turning an environment off can widen access to Machine — never allow an
            // agent or non-press caller to toggle off silently (including `after_jobs`).
            if current.contains(&name) && !secrets::rpc::human_press(ext) {
                let here = ext
                    .get::<forward::Forwarded>()
                    .map(|_| store.engine().to_owned());
                confirm_env_deactivate(session, &name, here.as_deref()).await?;
            }
            if when_norm == "after_jobs" && current.contains(&name) {
                let running = agent::env_hooks::count_running_session_jobs(session).await;
                if running > 0 {
                    agent::env_hooks::mark_pending_off(session, &name);
                    spawn_deferred_env_off(store.clone(), session, name.clone());
                    return session_environments_state(&store, &durable, session, &current).await;
                }
            } else {
                agent::env_hooks::clear_pending_off(session, &name);
            }
        }

        let mut next = current.clone();
        let turned_off = if on {
            if !next.contains(&name) {
                next.push(name);
            }
            false
        } else {
            let before = next.len();
            next.retain(|n| n != &name);
            next.len() != before
        };
        apply_session_env_change(&store, session, &current, &next, !on && turned_off).await?;
        session_environments_state(&store, &durable, session, &next).await
    }

    async fn get_project_environments(
        &self,
        ext: &Extensions,
        project: String,
    ) -> RpcResult<agent::store::project_envs::ProjectEnvironmentsResponse> {
        rpc_core::owner(ext)?;
        let store = ask::<agent::Agents, _>(agent::AGENT_ACTOR, agent::DurableStore).await?;
        let environments = store.project_environments(&project).await.map_err(|e| {
            ErrorObjectOwned::owned(
                jsonrpsee::types::error::INTERNAL_ERROR_CODE,
                format!("project environments: {e:#}"),
                None::<()>,
            )
        })?;
        Ok(agent::store::project_envs::ProjectEnvironmentsResponse { environments })
    }

    async fn set_project_environments(
        &self,
        ext: &Extensions,
        project: String,
        env: String,
        on: bool,
        mode: Option<String>,
    ) -> RpcResult<agent::store::project_envs::ProjectEnvironmentsResponse> {
        rpc_core::owner(ext)?;
        let project = project.trim().to_owned();
        let env = env.trim().to_owned();
        if project.is_empty() || env.is_empty() {
            return Err(ErrorObjectOwned::owned(
                jsonrpsee::types::error::INVALID_PARAMS_CODE,
                "project and env must not be empty",
                None::<()>,
            ));
        }
        let validated_mode =
            agent::store::project_envs::validate_mode(mode.as_deref()).map_err(|e| {
                ErrorObjectOwned::owned(jsonrpsee::types::error::INVALID_PARAMS_CODE, e, None::<()>)
            })?;
        if on {
            if let Some(ov) = tools::spawn_wrap::env_overlay() {
                ov.validate_activate(SessionId(Uuid::nil()), &env)
                    .await
                    .map_err(|e| {
                        ErrorObjectOwned::owned(
                            jsonrpsee::types::error::INVALID_PARAMS_CODE,
                            format!("{e:#}"),
                            None::<()>,
                        )
                    })?;
            }
            if !secrets::rpc::human_press(ext) {
                let store =
                    ask::<agent::Agents, _>(agent::AGENT_ACTOR, agent::DurableStore).await?;
                let here = ext
                    .get::<forward::Forwarded>()
                    .map(|_| store.engine().to_owned());
                confirm_env_activate(SessionId(Uuid::nil()), &env, here.as_deref()).await?;
            }
        } else if !secrets::rpc::human_press(ext) {
            // B8: turning off a project default environment can widen future sessions to Machine.
            let store = ask::<agent::Agents, _>(agent::AGENT_ACTOR, agent::DurableStore).await?;
            let here = ext
                .get::<forward::Forwarded>()
                .map(|_| store.engine().to_owned());
            confirm_env_deactivate(SessionId(Uuid::nil()), &env, here.as_deref()).await?;
        }
        let store = ask::<agent::Agents, _>(agent::AGENT_ACTOR, agent::DurableStore).await?;
        let environments = store
            .set_project_environment(&project, &env, on, Some(validated_mode))
            .await
            .map_err(|e| {
                ErrorObjectOwned::owned(
                    jsonrpsee::types::error::INTERNAL_ERROR_CODE,
                    format!("set project environments: {e:#}"),
                    None::<()>,
                )
            })?;
        Ok(agent::store::project_envs::ProjectEnvironmentsResponse { environments })
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(AgentToolingApiServer::into_rpc(server), rpc_descriptors())
        .expect("agent RPC descriptors")
}

/// 219 §2.4: the human-only card `always_ask.remove` for a removal that is not a press; a
/// deny, dismissal, timeout or a missing approval service refuses the removal. `forwarded_to`
/// is this engine's id when the call was forwarded here by the chat's front door: the card is
/// raised here, so the refusal names where it waited.
async fn confirm_removal(
    session: Option<SessionId>,
    tool: &str,
    forwarded_to: Option<&str>,
) -> RpcResult<()> {
    let scope = if session.is_some() { "chat" } else { "harness" };
    let req = tools::approval::RequestApproval {
        session: session.unwrap_or(SessionId(Uuid::nil())),
        tool: "always_ask.remove".to_owned(),
        args: serde_json::json!({ "tool": tool, "scope": scope }),
        risk: tools::Risk::Destructive,
        call_id: None,
        always_ask: None,
        secret_reads: Vec::new(),
        root_session: None,
    };
    match tools::ask_human_only(req).await {
        Ok(_) => Ok(()),
        Err(e) => {
            tracing::info!(tool, scope, "always_ask removal refused: {e:#}");
            let message = match forwarded_to {
                Some(engine) => {
                    let short = engine.get(..8).unwrap_or(engine);
                    format!("always_ask: removing {tool} needs approval on {short}")
                }
                None => format!("always_ask: removing {tool} was not approved"),
            };
            Err(ErrorObjectOwned::owned(
                jsonrpsee::types::error::INTERNAL_ERROR_CODE,
                message,
                None::<()>,
            ))
        }
    }
}

/// Whether `set_session_environments(on: true)` already carries owner authorization:
/// a direct human press on the local RPC socket, or an in-process call inside an
/// already-approved owner-only `env_request` call naming the exact same `session` and `env_name`.
fn has_env_activate_press(ext: &Extensions, session: SessionId, env_name: &str) -> bool {
    if secrets::rpc::human_press(ext) {
        return true;
    }
    if ext.get::<forward::Forwarded>().is_some() {
        return false;
    }
    if !tools::approval::approved().is_some_and(|a| a.surface == "owner") {
        return false;
    }
    tools::approval::approved_call().is_some_and(|call| {
        call.tool == "env_request"
            && call.session == session
            && call
                .args
                .get("names")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|names| {
                    names
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .any(|n| n.trim() == env_name)
                })
    })
}

/// 232 §9: the human-only card `env.activate` when a non-press caller activates
/// an environment on a session or project.
async fn confirm_env_activate(
    session: SessionId,
    name: &str,
    forwarded_to: Option<&str>,
) -> RpcResult<()> {
    let req = tools::approval::RequestApproval {
        session,
        tool: "env.activate".to_owned(),
        args: serde_json::json!({ "environment": name }),
        risk: tools::Risk::Mutating,
        call_id: None,
        always_ask: None,
        secret_reads: Vec::new(),
        root_session: None,
    };
    match tools::ask_human_only(req).await {
        Ok(_) => Ok(()),
        Err(e) => {
            tracing::info!(environment = name, %session, "env activation refused: {e:#}");
            let message = match forwarded_to {
                Some(engine) => {
                    let short = engine.get(..8).unwrap_or(engine);
                    format!("environment: activating {name} needs approval on {short}")
                }
                None => format!("environment: activating {name} was not approved"),
            };
            Err(ErrorObjectOwned::owned(
                jsonrpsee::types::error::INTERNAL_ERROR_CODE,
                message,
                None::<()>,
            ))
        }
    }
}

/// 232 B8: the human-only card `env.deactivate` when a non-press caller turns off
/// an environment on a session or project (turning an env off can widen access to Machine).
async fn confirm_env_deactivate(
    session: SessionId,
    name: &str,
    forwarded_to: Option<&str>,
) -> RpcResult<()> {
    let req = tools::approval::RequestApproval {
        session,
        tool: "env.deactivate".to_owned(),
        args: serde_json::json!({ "environment": name }),
        risk: tools::Risk::Destructive,
        call_id: None,
        always_ask: None,
        secret_reads: Vec::new(),
        root_session: None,
    };
    match tools::ask_human_only(req).await {
        Ok(_) => Ok(()),
        Err(e) => {
            tracing::info!(environment = name, %session, "env deactivation refused: {e:#}");
            let message = match forwarded_to {
                Some(engine) => {
                    let short = engine.get(..8).unwrap_or(engine);
                    format!("environment: turning off {name} needs approval on {short}")
                }
                None => format!("environment: turning off {name} was not approved"),
            };
            Err(ErrorObjectOwned::owned(
                jsonrpsee::types::error::INTERNAL_ERROR_CODE,
                message,
                None::<()>,
            ))
        }
    }
}

/// Dedicated internal `auto_off` deactivation path (232 R6 #6): invoked directly by the
/// `environments` crate's expiry timer instead of routing through the human-press-gated
/// `set_session_environments(on: false)` RPC.
///
/// Verifies `expires_at_ms <= now_ms`, reconciles overlay/guard state, persists the removal to
/// `DurableStore`, and tears down session processes/proxy — with NO approval card.
pub async fn auto_off_session_environment(
    session: SessionId,
    name: &str,
    expires_at_ms: i64,
    now_ms: i64,
) -> anyhow::Result<bool> {
    if expires_at_ms > now_ms {
        anyhow::bail!(
            "auto_off refused for `{name}` on session {session}: not expired yet ({expires_at_ms} > {now_ms})"
        );
    }
    let store = ask::<agent::Agents, _>(agent::AGENT_ACTOR, agent::DurableStore)
        .await
        .map_err(|e| anyhow::anyhow!("durable store unavailable: {e}"))?;
    auto_off_session_environment_with_store(&store, session, name, expires_at_ms, now_ms).await
}

/// Testable core of [`auto_off_session_environment`] operating on an explicit [`agent::store::Store`].
pub async fn auto_off_session_environment_with_store(
    store: &agent::store::Store,
    session: SessionId,
    name: &str,
    expires_at_ms: i64,
    now_ms: i64,
) -> anyhow::Result<bool> {
    if expires_at_ms > now_ms {
        anyhow::bail!(
            "auto_off refused for `{name}` on session {session}: not expired yet ({expires_at_ms} > {now_ms})"
        );
    }
    let name = name.trim();
    if name.is_empty() {
        anyhow::bail!("environment name must not be empty");
    }
    agent::env_hooks::clear_pending_off(session, name);
    let current = store
        .session_environments(session)
        .await
        .map_err(|e| anyhow::anyhow!("session environments: {e:#}"))?;
    if !current.iter().any(|n| n == name) {
        return Ok(false);
    }
    let mut next = current.clone();
    next.retain(|n| n != name);
    apply_session_env_change(store, session, &current, &next, true)
        .await
        .map_err(|e| anyhow::anyhow!("auto_off {name}: {}", e.message()))?;
    Ok(true)
}

/// Reconcile overlay/guard FIRST, then persist `next` active environments (rolling back
/// runtime state on error, M4), and tear down if `teardown`.
async fn apply_session_env_change(
    store: &agent::store::Store,
    session: SessionId,
    previous: &[String],
    next: &[String],
    teardown: bool,
) -> RpcResult<()> {
    let overlay = tools::spawn_wrap::env_overlay();
    if overlay.is_none() && !next.is_empty() {
        return Err(ErrorObjectOwned::owned(
            jsonrpsee::types::error::INTERNAL_ERROR_CODE,
            "apply session environments: environment runtime is not installed",
            None::<()>,
        ));
    }
    let materialized = if let Some(ov) = &overlay {
        ov.session_changed(session, next.to_vec())
            .await
            .map_err(|e| {
                ErrorObjectOwned::owned(
                    jsonrpsee::types::error::INVALID_PARAMS_CODE,
                    format!("apply session environments: {e:#}"),
                    None::<()>,
                )
            })?;
        match ov.overlay(session).await {
            Ok(mat) => mat,
            Err(e) => {
                // Roll back the runtime reconciliation so DB and runtime stay in sync.
                let _ = ov.session_changed(session, previous.to_vec()).await;
                if let Ok(prev_mat) = ov.overlay(session).await {
                    tools::spawn_wrap::sync_overlay_cache(session, prev_mat.as_ref());
                }
                return Err(ErrorObjectOwned::owned(
                    jsonrpsee::types::error::INTERNAL_ERROR_CODE,
                    format!("refresh session overlay: {e:#}"),
                    None::<()>,
                ));
            }
        }
    } else {
        None
    };

    if let Err(e) = store.set_session_environments(session, next).await {
        // Persistence failed after reconcile succeeded: roll back runtime state.
        if let Some(ov) = &overlay {
            let _ = ov.session_changed(session, previous.to_vec()).await;
            if let Ok(prev_mat) = ov.overlay(session).await {
                tools::spawn_wrap::sync_overlay_cache(session, prev_mat.as_ref());
            }
        }
        return Err(ErrorObjectOwned::owned(
            jsonrpsee::types::error::INTERNAL_ERROR_CODE,
            format!("persist session environments: {e:#}"),
            None::<()>,
        ));
    }

    tools::spawn_wrap::sync_overlay_cache(session, materialized.as_ref());
    if let Ok(reg) = rpc_core::lookup::<ToolRegistry>(tools::REGISTRY_ACTOR) {
        let _ = reg.tell(tools::BumpHiddenEpoch).await;
    }
    if teardown {
        let _ = ask::<agent::Agents, _>(agent::AGENT_ACTOR, agent::TeardownEnvSession { session })
            .await;
        if next.is_empty()
            && let Some(wrap) = tools::spawn_wrap::spawn_wrap()
        {
            let _ = wrap.clear_session(session).await;
        }
    }
    Ok(())
}

/// 232 §17.4 L5: wait until running jobs/PTYs in `session` finish, then complete a deferred
/// off-toggle for `env_name` (if it is still in `pending_off`).
fn spawn_deferred_env_off(store: agent::store::Store, session: SessionId, env_name: String) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            if !agent::env_hooks::pending_off_for(session).contains(&env_name) {
                return;
            }
            if agent::env_hooks::count_running_session_jobs(session).await == 0 {
                agent::env_hooks::clear_pending_off(session, &env_name);
                if let Ok(previous) = store.session_environments(session).await {
                    let mut next = previous.clone();
                    let before = next.len();
                    next.retain(|n| n != &env_name);
                    if next.len() != before
                        && let Err(e) =
                            apply_session_env_change(&store, session, &previous, &next, true).await
                    {
                        tracing::warn!(
                            %session,
                            env = %env_name,
                            "deferred env off failed: {e}"
                        );
                    }
                }
                return;
            }
        }
    });
}

/// Build the §13.4 / §23.2 wire response for `get_session_environments` / `set_session_environments`.
async fn session_environments_state(
    store: &agent::store::Store,
    config_store: &agent::store::Store,
    session: SessionId,
    active_names: &[String],
) -> RpcResult<agent::env_hooks::SessionEnvironmentsResponse> {
    let active = if let Some(hook) = agent::env_hooks::env_runtime_hook() {
        hook.describe_active(session, active_names)
            .await
            .map_err(|e| {
                ErrorObjectOwned::owned(
                    jsonrpsee::types::error::INTERNAL_ERROR_CODE,
                    format!("describe session environments: {e:#}"),
                    None::<()>,
                )
            })?
    } else if let Some(ov) = tools::spawn_wrap::env_overlay() {
        let paused_env = tools::registry::session_env_paused(session);
        ov.describe_active(session, active_names)
            .await
            .map_err(|e| {
                ErrorObjectOwned::owned(
                    jsonrpsee::types::error::INTERNAL_ERROR_CODE,
                    format!("describe session environments: {e:#}"),
                    None::<()>,
                )
            })?
            .into_iter()
            .map(|s| agent::env_hooks::SessionActiveEnv {
                paused: paused_env.as_deref() == Some(s.name.as_str()),
                name: s.name,
                title: s.title,
                color: s.color,
                rules: s.rules,
                guard: s.guard,
                expires_at_ms: s.expires_at_ms,
                needs_login: false,
                login_expires_at_ms: None,
                parent: "machine".to_owned(),
                fence: "open".to_owned(),
                archived: false,
            })
            .collect()
    } else {
        let paused_env = tools::registry::session_env_paused(session);
        active_names
            .iter()
            .map(|name| agent::env_hooks::SessionActiveEnv {
                paused: paused_env.as_deref() == Some(name.as_str()),
                name: name.clone(),
                title: name.clone(),
                color: "neutral".to_owned(),
                rules: "normal".to_owned(),
                guard: "off".to_owned(),
                expires_at_ms: None,
                needs_login: false,
                login_expires_at_ms: None,
                parent: "machine".to_owned(),
                fence: "open".to_owned(),
                archived: false,
            })
            .collect()
    };
    let mut inherited = Vec::new();
    let row = store.session(session).await.ok().flatten();
    if let Some(row) = &row
        && let Some(parent) = row.parent
        && let Ok(parent_envs) = store.session_environments(parent).await
        && !parent_envs.is_empty()
    {
        for name in parent_envs {
            if active_names.contains(&name) {
                inherited.push(name);
            }
        }
    }
    let project = row.as_ref().and_then(|r| r.project.as_deref());
    let lens = agent::env_hooks::session_created_lens(session);
    let available = config_store
        .resolve_new_session_environments(Some(active_names), project, lens.as_deref())
        .await
        .map(|r| r.available)
        .unwrap_or_default();
    let pending_off = agent::env_hooks::pending_off_for(session);
    let running_jobs = agent::env_hooks::running_jobs_map(session, active_names).await;

    Ok(agent::env_hooks::SessionEnvironmentsResponse {
        active,
        inherited,
        pending_off,
        running_jobs,
        available,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext(p: rpc_core::RpcPeer) -> Extensions {
        let mut x = Extensions::new();
        x.insert(p);
        x
    }

    /// 219 §2.4: adding is never gated; removing a present entry from the internal peer
    /// (agent halves, MCP console, TUI) raises the human-only `always_ask.remove` card and a
    /// deny keeps it, however the name is padded (`" shell"`, `"shell\n"`: the registry trims,
    /// so the check must too); the owner's own press removes it with no card; removing an
    /// absent entry asks nothing.
    #[test]
    fn removing_always_ask_needs_the_owners_press_or_the_human_only_card() {
        crate::with_test_registry(async {
            let d = crate::test_dir("alwaysask");
            let rt = runtime::Runtime::new(figment::Figment::new(), d.path().to_path_buf());
            tools::registry::start(&rt).await.unwrap();
            let server = Server::new(rt);
            let internal = ext(rpc_core::RpcPeer::internal());
            let s = server
                .set_always_ask(&internal, None, "shell".into(), true)
                .await
                .unwrap();
            assert_eq!(s.global, ["shell"]);

            let approval =
                rpc_core::lookup::<tools::approval::Approval>(tools::APPROVAL_ACTOR).unwrap();
            for name in ["shell", " shell", "shell\n"] {
                let removing = tokio::spawn({
                    let server = server.clone();
                    async move {
                        let internal = ext(rpc_core::RpcPeer::internal());
                        server
                            .set_always_ask(&internal, None, name.into(), false)
                            .await
                    }
                });
                let card = loop {
                    let pending = approval.ask(tools::PendingApprovals).await.unwrap();
                    if let Some(c) = pending.into_iter().next() {
                        break c;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                };
                assert!(card.human_only, "{name:?}");
                assert_eq!(card.tool, "always_ask.remove");
                assert_eq!(
                    card.args,
                    serde_json::json!({ "tool": "shell", "scope": "harness" })
                );
                approval
                    .ask(tools::Resolve {
                        id: card.id,
                        decision: tools::Decision::Deny,
                    })
                    .await
                    .unwrap();
                let err = removing.await.unwrap().unwrap_err();
                assert_eq!(err.message(), "always_ask: removing shell was not approved");
                let s = server.get_always_ask(&internal, None).await.unwrap();
                assert_eq!(s.global, ["shell"], "{name:?}");
            }

            let (ui, _guard) = rpc_core::RpcPeer::open();
            let s = server
                .set_always_ask(&ext(ui), None, "shell".into(), false)
                .await
                .unwrap();
            assert!(s.global.is_empty());
            let s = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                server.set_always_ask(&internal, None, "shell".into(), false),
            )
            .await
            .expect("an absent entry raises no card")
            .unwrap();
            assert!(s.global.is_empty());
            assert!(
                approval
                    .ask(tools::PendingApprovals)
                    .await
                    .unwrap()
                    .is_empty()
            );
        });
    }

    #[test]
    fn glob_matcher_handles_wildcards_and_literals() {
        assert!(glob_matches("computer_*", "computer_click"));
        assert!(glob_matches("computer_*", "computer_"));
        assert!(!glob_matches("computer_*", "compute_click"));
        assert!(glob_matches("Hass*", "HassTurnOn"));
        assert!(glob_matches("?oo", "foo"));
        assert!(!glob_matches("?oo", "fooo"));
        assert!(glob_matches("a*b*c", "axxxbyyyc"));
        assert!(glob_matches("*", "anything"));
        assert!(glob_matches("applescript", "applescript"));
        assert!(!glob_matches("applescript", "applescript2"));
    }

    #[test]
    fn session_tool_filter_excludes_harness_owner_dreaming_and_experiments() {
        let excluded = [
            // Harness-owned
            "write_file",
            "shell",
            "start",
            "send",
            "screen",
            "wait",
            "cancel_job",
            "jobs",
            "glob",
            "grep",
            "list_dir",
            // Owner-only
            "agent_put",
            "secret_delete",
            "secret_external_delete",
            "plugin_approve_request",
            "plugin_enable",
            "plugin_disable",
            "plugin_install",
            "plugin_uninstall",
            "autoresearch_start",
            "autoresearch_launch",
            "autoresearch_launch_card",
            "autoresearch_launch_now",
            "sandbox_takeover",
            "decide",
            "hire_agent",
            "custom_approve_step",
            // Dreaming-only
            "case_put",
            "case_list",
            "knowledge_merge",
            "knowledge_retitle",
            "knowledge_supersede",
            "knowledge_verify",
            "knowledge_archive",
            "dreaming_run",
            "dreaming_state",
            "dreaming_ledger",
            "preferences_set",
            "skill_learned_edit",
            "replay_case",
            // Experiments
            "experiment_begin",
            "experiment_run",
            "experiment_log",
            "experiment_notes",
        ];
        for name in excluded {
            assert!(session_tool_excluded(name), "{name} should be excluded");
            // Hard-excluded tools stay excluded even with `--allow '*'`.
            assert!(
                !session_tool_allowed(name, None, &["*".to_owned()]),
                "{name} must not be unlocked by --allow"
            );
        }
    }

    #[test]
    fn session_tool_filter_includes_core_theuth_and_external_mcp_tools() {
        let included = [
            // Existing six text tools
            "read_file",
            "edit",
            "move_text",
            "copy_text",
            "indent",
            "clip",
            // Peers & subagents
            "discover_peers",
            "spawn_subagent",
            "stop_subagent",
            "archive_finished_subagents",
            "wait_peer",
            // Tasks
            "task_draft",
            "task_create",
            "task_move",
            "task_update",
            "task_note",
            "task_inbox",
            "task_checkout",
            // Knowledge & search
            "knowledge_search",
            "knowledge_get",
            "knowledge_put",
            "knowledge_list",
            "knowledge_history",
            "search",
            "peek_memory",
            // Docs & notebooks
            "doc_create",
            "doc_list",
            "doc_read",
            "doc_insert",
            "doc_replace",
            "doc_delete",
            "doc_move",
            "doc_export",
            "doc_attach",
            "doc_read_attachment",
            "doc_snapshots",
            "doc_snapshot_read",
            "doc_snapshot_create",
            "doc_restore",
            "doc_undo",
            "notebook_create",
            "notebook_list",
            "notebook_get",
            "nb_search",
            "source_add",
            "source_list",
            // UI / output / user comms
            "show",
            "app",
            "show_web",
            "show_note",
            "show_file",
            "show_diff",
            "show_pty",
            "show_view",
            "render_visual",
            "svg_build",
            "svg_verify",
            "svg_export",
            "svg_trace",
            "svg_animate",
            "svg_frames",
            "image_edit",
            "message_user",
            "ask_user",
            // Secrets (safe)
            "secret_request",
            "secret_list",
            // Web / scrape
            "search_web",
            "read_url",
            "scrape_url",
            "crawl",
            "map_site",
            "search_x",
            // Schedules
            "schedule",
            "schedule_status",
            "routine_draft",
            "remind_me_in",
            // Code index
            "code_find",
            "code_outline",
            "code_refs",
            "code_symbol",
            "code_map",
            "code_impact",
            "code_overview",
            "project_profile",
            // Meetings, briefs, decks, artifacts, sessions, decide_many
            "meeting_list",
            "meeting_read",
            "meeting_search",
            "brief_search",
            "deck_read",
            "deck_list",
            "artifact_read",
            "session_read",
            "decide_many",
            // Non-false-positive names
            "share_list",
            "cargo_check",
            "theuth_python",
        ];
        for name in included {
            assert!(
                session_tool_allowed(name, None, &[]),
                "{name} should be allowed by default"
            );
        }
        // Regular external MCP server tools are allowed by default.
        assert!(session_tool_allowed("qartez_find", Some("qartez"), &[]));
        assert!(session_tool_allowed("list_issues", Some("linear"), &[]));
        assert!(session_tool_allowed(
            "get_pull_request",
            Some("github"),
            &[]
        ));
    }

    #[test]
    fn session_tool_filter_gates_opt_in_tools_until_allowed() {
        let opt_in_cases: &[(&str, Option<&str>, &str)] = &[
            ("computer_click", None, "computer_*"),
            ("computer_screenshot", None, "computer_*"),
            ("applescript", None, "applescript"),
            ("shortcuts", None, "shortcuts"),
            ("powershell", None, "powershell"),
            ("HassTurnOn", Some("home-assistant"), "Hass*"),
            ("GetLiveContext", Some("home-assistant"), "GetLiveContext"),
            ("todo_get_items", Some("hass"), "todo_*"),
            ("list_routes", Some("mikrotik"), "mikrotik"),
            ("routeros_interfaces", Some("router"), "routeros_*"),
            ("list_pods", Some("k8s-prod"), "mcp:k8s*"),
            ("kubectl_get", None, "kubectl_*"),
            ("list_applications", Some("argocd_prod"), "argocd*"),
            ("argo_sync", None, "argo_*"),
        ];
        for (name, server, pattern) in opt_in_cases {
            assert!(
                !session_tool_allowed(name, *server, &[]),
                "{name} (server={server:?}) must be excluded by default"
            );
            assert!(
                session_tool_allowed(name, *server, &[(*pattern).to_owned()]),
                "{name} (server={server:?}) should be allowed by --allow {pattern}"
            );
        }
    }

    #[tokio::test]
    async fn env_request_owner_approval_scope_satisfies_activate_press() {
        let session = SessionId::new();
        let other_session = SessionId::new();
        let bare = Extensions::new();
        assert!(
            !has_env_activate_press(&bare, session, "acme-prod"),
            "unapproved internal call must still require env.activate confirmation"
        );

        let human_approved = tools::approval::Approved {
            id: tools::ApprovalId(Uuid::now_v7()),
            surface: "human",
        };
        let matching_call = tools::approval::ApprovedCall {
            session,
            tool: "env_request".to_owned(),
            args: serde_json::json!({ "names": ["acme-prod"], "reason": "deploy" }),
        };
        let in_human_scope = tools::approval::approved_call_scope(
            Some(human_approved),
            Some(matching_call.clone()),
            async { has_env_activate_press(&bare, session, "acme-prod") },
        )
        .await;
        assert!(
            !in_human_scope,
            "ordinary non-human-only tool approval must not bypass env.activate"
        );

        let owner_approved = tools::approval::Approved {
            id: tools::ApprovalId(Uuid::now_v7()),
            surface: "owner",
        };
        // B8: owner-approved scope WITHOUT ApprovedCall metadata is refused.
        let bare_owner_scope =
            tools::approval::approved_scope(Some(owner_approved.clone()), async {
                has_env_activate_press(&bare, session, "acme-prod")
            })
            .await;
        assert!(
            !bare_owner_scope,
            "owner approval without env_request call metadata must not bypass env.activate"
        );

        // B8: owner-approved scope for a DIFFERENT tool (e.g. share_publish) is refused.
        let other_tool_call = tools::approval::ApprovedCall {
            session,
            tool: "share_publish".to_owned(),
            args: serde_json::json!({ "names": ["acme-prod"] }),
        };
        let wrong_tool = tools::approval::approved_call_scope(
            Some(owner_approved.clone()),
            Some(other_tool_call),
            async { has_env_activate_press(&bare, session, "acme-prod") },
        )
        .await;
        assert!(
            !wrong_tool,
            "owner approval for another tool must not authorize env activation"
        );

        // B8: owner-approved env_request naming a DIFFERENT env is refused.
        let other_env_call = tools::approval::ApprovedCall {
            session,
            tool: "env_request".to_owned(),
            args: serde_json::json!({ "names": ["acme-staging"], "reason": "test" }),
        };
        let wrong_env = tools::approval::approved_call_scope(
            Some(owner_approved.clone()),
            Some(other_env_call),
            async { has_env_activate_press(&bare, session, "acme-prod") },
        )
        .await;
        assert!(
            !wrong_env,
            "env_request naming another env must not authorize acme-prod"
        );

        // B8: owner-approved env_request for a DIFFERENT session is refused.
        let wrong_session = tools::approval::approved_call_scope(
            Some(owner_approved.clone()),
            Some(matching_call.clone()),
            async { has_env_activate_press(&bare, other_session, "acme-prod") },
        )
        .await;
        assert!(
            !wrong_session,
            "env_request for another session must not authorize this session"
        );

        // B8: owner-approved env_request naming the exact same session and env succeeds.
        let in_owner_scope = tools::approval::approved_call_scope(
            Some(owner_approved.clone()),
            Some(matching_call.clone()),
            async { has_env_activate_press(&bare, session, "acme-prod") },
        )
        .await;
        assert!(
            in_owner_scope,
            "owner-approved env_request naming the same session and env satisfies activate press"
        );

        let mut forwarded = Extensions::new();
        forwarded.insert(forward::Forwarded(replica::PeerId("peer-1".to_owned())));
        let forwarded_in_owner_scope = tools::approval::approved_call_scope(
            Some(owner_approved),
            Some(matching_call),
            async { has_env_activate_press(&forwarded, session, "acme-prod") },
        )
        .await;
        assert!(
            !forwarded_in_owner_scope,
            "forwarded calls must never reuse a local tool approval scope"
        );

        // B8: turning off an env without human press fails closed when no approval service runs.
        let deact_err = confirm_env_deactivate(session, "acme-prod", None)
            .await
            .expect_err("deactivating without approval must fail closed");
        assert!(
            deact_err.message().contains("turning off acme-prod"),
            "{}",
            deact_err.message()
        );

        // B8: remote forwarding requires a human press for BOTH on:true and on:false.
        assert!(crate::rpc_machines::needs_press(
            "set_session_environments",
            &serde_json::json!({ "on": false })
        ));
        assert!(crate::rpc_machines::needs_press(
            "set_project_environments",
            &serde_json::json!({ "on": false })
        ));
    }

    #[tokio::test]
    async fn m4_apply_session_env_change_does_not_persist_when_reconcile_fails() {
        use std::sync::Arc;

        struct FailingOverlay;

        #[async_trait::async_trait]
        impl tools::spawn_wrap::EnvOverlay for FailingOverlay {
            async fn overlay(
                &self,
                _session: SessionId,
            ) -> anyhow::Result<Option<tools::spawn_wrap::SessionOverlay>> {
                Ok(None)
            }

            async fn session_changed(
                &self,
                _session: SessionId,
                active: Vec<String>,
            ) -> anyhow::Result<()> {
                if active.iter().any(|n| n == "bad-env") {
                    anyhow::bail!("var clash in bad-env");
                }
                Ok(())
            }
        }

        let store = agent::store::Store::open_memory().await.unwrap();
        let session = SessionId::new();
        store
            .create_session(session, "m4-test", None, None, None)
            .await
            .unwrap();
        store
            .set_session_environments(session, &["good-env".to_owned()])
            .await
            .unwrap();

        tools::spawn_wrap::install_env_overlay(Arc::new(FailingOverlay));

        let err = apply_session_env_change(
            &store,
            session,
            &["good-env".to_owned()],
            &["good-env".to_owned(), "bad-env".to_owned()],
            false,
        )
        .await
        .expect_err("reconcile failure must fail apply_session_env_change");
        assert!(
            err.message().contains("var clash in bad-env"),
            "{}",
            err.message()
        );

        // Persisted environments must remain unchanged at ["good-env"].
        assert_eq!(
            store.session_environments(session).await.unwrap(),
            vec!["good-env".to_owned()]
        );
    }

    #[tokio::test]
    async fn r6_auto_off_verifies_expiry_persists_without_human_card() {
        let store = agent::store::Store::open_memory().await.unwrap();
        let session = SessionId::new();
        store
            .create_session(session, "auto-off-test", None, None, None)
            .await
            .unwrap();
        store
            .set_session_environments(session, &["prod-temp".to_owned()])
            .await
            .unwrap();

        // 1. Not expired yet (expires_at_ms > now_ms) -> refused, store untouched.
        let err =
            auto_off_session_environment_with_store(&store, session, "prod-temp", 2_000, 1_000)
                .await
                .expect_err("unexpired auto_off must be refused");
        assert!(err.to_string().contains("not expired yet"), "{err}");
        assert_eq!(
            store.session_environments(session).await.unwrap(),
            vec!["prod-temp".to_owned()]
        );

        // 2. Expired (expires_at_ms <= now_ms) -> removes prod-temp from DurableStore with NO card.
        let removed =
            auto_off_session_environment_with_store(&store, session, "prod-temp", 1_000, 1_000)
                .await
                .expect("expired auto_off must succeed without approval card");
        assert!(removed);
        assert!(
            store
                .session_environments(session)
                .await
                .unwrap()
                .is_empty(),
            "expired env must be persisted as removed"
        );

        // 3. Re-running auto_off for an already-removed env is a no-op returning Ok(false).
        let again =
            auto_off_session_environment_with_store(&store, session, "prod-temp", 1_000, 2_000)
                .await
                .unwrap();
        assert!(!again);
    }
}
