//! `t mcp --session <id>`: the stdio MCP server an ACP harness session gets in
//! `session/new.mcpServers` (design doc 75 §9, P2 expansion).
//!
//! Exposes `list_skills`, `load_skill(name)`, `send_message(to?, text)`,
//! `theuth_python(code)` (persistent Monty runtime), and the majority of the
//! session's registry tools (including external MCP servers) routed through
//! `session_call_tool` so every call runs AS the calling session (its cwd,
//! approvals, risk ceiling, cost ledger, and secret placeholder policy).
//!
//! Harness-owned tools (`write_file`, `shell`, PTY, `glob`, `grep`, `list_dir`),
//! owner-only tools, dreaming-only tools, and `experiment_*` tools are always
//! excluded (the six original text tools `read_file`/`edit`/`move_text`/
//! `copy_text`/`indent`/`clip` stay included for back-compat). Opt-in tool
//! families (`computer_*`, `applescript`, `shortcuts`, `powershell`, Home
//! Assistant, MikroTik/RouterOS, Kubernetes, ArgoCD) are excluded by default
//! unless enabled with repeatable `--allow <glob>`.
//!
//! Nothing outlives either side (176 A3): it exits when stdin closes (the
//! harness is gone), within [`PARENT_POLL`] of its parent process going away,
//! when the engine says the session does not exist, or after the engine was
//! unreachable for [`ENGINE_DOWN`] — it redials with backoff until then.
//!
//! `t mcp` without `--session` (158 §12.3, W-h) bridges stdio to the same
//! catalogue the engine's HTTP MCP server exposes (`mcp_server::Catalog`),
//! over the same engine connection; audit lines go to the same file. It
//! exits on stdin EOF, parent death, or the engine connection dropping.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use agent::rpc_tooling::{SESSION_PYTHON_TOOL, session_tool_allowed, session_tool_excluded};
use jsonrpsee::core::client::ClientT;
use jsonrpsee::rpc_params;
use jsonrpsee::ws_client::WsClient;
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData, ServerHandler, ServiceExt};
use rpc_compose::api::clients::{
    AgentSessionsApiClient, AgentToolingApiClient, McpApiClient, ToolsToolingApiClient,
};
use serde::Deserialize;
use tokio::sync::watch;

/// 176 A3 (b): how often the parent pid is checked.
const PARENT_POLL: Duration = Duration::from_secs(2);
/// 176 A3 (d): the engine unreachable this long, continuously → exit.
const ENGINE_DOWN: Duration = Duration::from_secs(60);
/// 193 B2: the shim's request timeout: above the 300 s default `tools.approval_timeout_secs` a
/// `session_call_tool` can wait on a human, +30 s (the shim cannot cheaply read the config).
const SESSION_REQUEST_TIMEOUT: Duration = Duration::from_secs(330);
/// 193 #9: `list_tools` gets its own, shorter timeout so a hung engine cannot stall `tools/list`.
const LIST_TOOLS_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest pause between redials.
const REDIAL_MAX: Duration = Duration::from_secs(10);
/// P2: maximum character length of a forwarded registry tool's description.
const MAX_DESCRIPTION_CHARS: usize = 600;
/// P2: `tools/list` page size when more than 100 tools are offered.
const TOOLS_PAGE_SIZE: usize = 100;
/// Tools defined and handled directly by [`Shim`] (deduplicated against the registry).
const OWN_TOOLS: [&str; 4] = [
    "list_skills",
    "load_skill",
    "send_message",
    SESSION_PYTHON_TOOL,
];

/// The proxy: one engine connection (replaced on redial), one session.
#[derive(Clone)]
pub struct Shim {
    session: String,
    parent: Option<String>,
    allow: Vec<String>,
    client: watch::Receiver<Arc<WsClient>>,
    /// Registered tool name → external MCP server name, populated from `list_mcp`.
    mcp_servers: Arc<RwLock<HashMap<String, String>>>,
}

impl Shim {
    fn new(
        session: String,
        parent: Option<String>,
        allow: Vec<String>,
        client: watch::Receiver<Arc<WsClient>>,
    ) -> Self {
        Self {
            session,
            parent,
            allow,
            client,
            mcp_servers: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

/// `load_skill` arguments.
#[derive(Deserialize, schemars::JsonSchema)]
struct LoadSkill {
    /// Skill name as listed by `list_skills`.
    name: String,
}

/// `send_message` arguments for a child session (`to` defaults to `parent`).
#[derive(Deserialize, schemars::JsonSchema)]
struct SendMessage {
    /// Target address (`parent`, `session:<uuid>`, `peer:<name>`, or a child name).
    /// Defaults to `parent` only when this session has a parent.
    #[serde(default)]
    to: Option<String>,
    /// What the recipient reads; it arrives as a `<message from=…>` input.
    text: String,
}

/// `send_message` schema for a top-level session (`to` is required).
#[allow(dead_code)]
#[derive(schemars::JsonSchema)]
struct SendMessageTopLevel {
    /// Target address (`session:<uuid>`, `peer:<name>`, or a child name). Required for top-level sessions.
    to: String,
    /// What the recipient reads; it arrives as a `<message from=…>` input.
    text: String,
}

/// No arguments.
#[derive(Deserialize, schemars::JsonSchema)]
struct NoArgs {}

/// Build the MCP server instructions depending on whether this session has a parent.
pub(crate) fn instructions(parent: Option<&str>) -> String {
    match parent {
        Some(parent_id) => format!(
            "You are a child subagent session in theuth (parent session {parent_id}). \
             Every tool here runs inside your theuth session with its working directory, \
             approvals, risk ceiling, and secret placeholders. `send_message` reaches your \
             parent by default (or pass `to` for `session:<uuid>`, `peer:<name>`, or a child \
             name); `list_skills`/`load_skill` access theuth skills; `theuth_python` runs \
             Python in this session's persistent Monty runtime."
        ),
        None => "You are a top-level theuth session (no parent session). \
             Every tool here runs inside your theuth session with its working directory, \
             approvals, risk ceiling, and secret placeholders. `send_message` requires an \
             explicit `to` address (`session:<uuid>`, `peer:<name>`, or a child name); \
             `spawn_subagent`/`discover_peers`/`wait_peer` coordinate subagents and peers; \
             `list_skills`/`load_skill` access theuth skills; `theuth_python` runs Python \
             in this session's persistent Monty runtime."
            .to_owned(),
    }
}

/// Truncate a tool description to at most `max_chars` Unicode scalar values,
/// appending `…` when truncated.
pub(crate) fn truncate_description(desc: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if desc.chars().count() <= max_chars {
        return desc.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let cut = desc
        .char_indices()
        .nth(keep)
        .map_or(desc.len(), |(idx, _)| idx);
    let head = desc[..cut].trim_end();
    format!("{head}…")
}

/// Look up `session`'s parent session id on the engine via existing RPCs,
/// falling back to `THEUTH_PARENT` when the session cannot be queried.
async fn lookup_session_parent(client: &WsClient, session: &str) -> Option<String> {
    if let Ok(Ok(sessions)) = tokio::time::timeout(
        LIST_TOOLS_TIMEOUT,
        AgentSessionsApiClient::list_sessions(client),
    )
    .await
        && let Some(summary) = sessions.into_iter().find(|s| s.id.to_string() == session)
    {
        return summary.parent.map(|p| p.to_string());
    }
    if let Ok(sid) = session.parse()
        && let Ok(Ok(loaded)) = tokio::time::timeout(
            LIST_TOOLS_TIMEOUT,
            AgentSessionsApiClient::load_session(client, sid, None, Some(1), None),
        )
        .await
    {
        return loaded.parent.map(|p| p.to_string());
    }
    std::env::var("THEUTH_PARENT")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

impl Shim {
    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        params: jsonrpsee::core::params::ArrayParams,
    ) -> Result<T, String> {
        let client = self.client.borrow().clone();
        client.request(method, params).await.map_err(|e| match e {
            jsonrpsee::core::ClientError::Call(e) => e.message().to_owned(),
            e => format!("engine unreachable: {e}"),
        })
    }

    /// Map a typed-client result as [`Shim::call`] does.
    fn mapped<T>(r: Result<T, jsonrpsee::core::ClientError>) -> Result<T, String> {
        r.map_err(|e| match e {
            jsonrpsee::core::ClientError::Call(e) => e.message().to_owned(),
            e => format!("engine unreachable: {e}"),
        })
    }

    async fn list_skills(&self) -> Result<String, String> {
        let skills: Vec<agent::SkillMeta> = self.call("list_skills", rpc_params![]).await?;
        if skills.is_empty() {
            return Ok("no skills".to_owned());
        }
        Ok(skills
            .iter()
            .map(|s| format!("{}: {}", s.name, s.description))
            .collect::<Vec<_>>()
            .join("\n"))
    }

    async fn load_skill(&self, p: LoadSkill) -> Result<String, String> {
        let b: agent::SkillBody = self.call("load_skill", rpc_params![p.name]).await?;
        let mut s = b.body;
        if !b.files.is_empty() {
            s.push_str("\n\nfiles:\n");
            for f in &b.files {
                s.push_str("- ");
                s.push_str(f);
                s.push('\n');
            }
        }
        Ok(s)
    }

    async fn send_message(&self, p: SendMessage) -> Result<String, String> {
        let to = match p.to.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(addr) => addr.to_owned(),
            None if self.parent.is_some() => "parent".to_owned(),
            None => {
                return Err(
                    "`to` is required for a top-level session (no parent); pass `session:<uuid>`, `peer:<name>`, or a child name"
                        .to_owned(),
                );
            }
        };
        let r: serde_json::Value = self
            .call(
                "send_message",
                rpc_params![self.session.as_str(), to, p.text],
            )
            .await?;
        Ok(format!(
            "sent (id {})",
            r.get("id").and_then(|v| v.as_str()).unwrap_or("?")
        ))
    }

    /// Run one tool in the calling theuth session (cwd, approvals, risk policy, secrets);
    /// a refusal or failure is returned as tool error text.
    async fn session_tool(
        &self,
        name: &str,
        args: serde_json::Map<String, serde_json::Value>,
    ) -> Result<String, String> {
        let client = self.client.borrow().clone();
        let session = self
            .session
            .parse()
            .map_err(|e| format!("bad session id: {e}"))?;
        let out = Self::mapped(
            client
                .session_call_tool(session, name.to_owned(), serde_json::Value::Object(args))
                .await,
        )?;
        if out.is_error {
            Err(out.content)
        } else {
            Ok(out.content)
        }
    }

    /// Query `list_mcp(Some(session))` to learn hidden MCP tools and the owning
    /// server name for every registered MCP tool; refreshes [`Self::mcp_servers`].
    async fn fetch_mcp_state(
        &self,
        client: &WsClient,
    ) -> (HashSet<String>, HashMap<String, String>) {
        let mut hidden = HashSet::new();
        let mut by_tool = HashMap::new();
        let Ok(session) = self.session.parse() else {
            return (hidden, by_tool);
        };
        let servers = tokio::time::timeout(
            LIST_TOOLS_TIMEOUT,
            McpApiClient::list_mcp(client, Some(session)),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
        for server in servers {
            for tool in server.tools {
                let reg_name = tool.registered.unwrap_or(tool.name);
                if tool.hidden {
                    hidden.insert(reg_name.clone());
                }
                by_tool.insert(reg_name, server.name.clone());
            }
        }
        if let Ok(mut guard) = self.mcp_servers.write() {
            *guard = by_tool.clone();
        }
        (hidden, by_tool)
    }

    fn own_tools(&self) -> Vec<Tool> {
        let send_tool = if self.parent.is_some() {
            Tool::new(
                "send_message",
                "Send a message to another session (`parent`, `session:<uuid>`, `peer:<name>`, or a child name; defaults to `parent`). It arrives as `<message from=…>`.",
                schema_for_type::<SendMessage>(),
            )
        } else {
            Tool::new(
                "send_message",
                "Send a message to another session (`session:<uuid>`, `peer:<name>`, or a child name; `to` is required for top-level sessions). It arrives as `<message from=…>`.",
                schema_for_type::<SendMessageTopLevel>(),
            )
        };
        vec![
            Tool::new(
                "list_skills",
                "Available theuth skills: one `name: description` line each.",
                schema_for_type::<NoArgs>(),
            ),
            Tool::new(
                "load_skill",
                "The body of one theuth skill, plus its supporting file names.",
                schema_for_type::<LoadSkill>(),
            ),
            send_tool,
            Tool::new(
                SESSION_PYTHON_TOOL,
                "Run Python in this session's persistent Monty runtime (same runtime as theuth's native python tool). Globals, functions, and imports persist across calls; returns stdout and the last expression. Inherits this session's approvals and working directory.",
                schema_for_type::<agent::repl::PythonArgs>(),
            ),
        ]
    }
}

fn args<T: serde::de::DeserializeOwned>(req: &CallToolRequestParams) -> Result<T, ErrorData> {
    serde_json::from_value(serde_json::Value::Object(
        req.arguments.clone().unwrap_or_default(),
    ))
    .map_err(|e| ErrorData::invalid_params(e.to_string(), None))
}

impl ServerHandler for Shim {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions(instructions(self.parent.as_deref()))
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let offset = match request.and_then(|r| r.cursor) {
            None => 0usize,
            Some(c) => c
                .parse::<usize>()
                .map_err(|_| ErrorData::invalid_params(format!("invalid cursor: {c}"), None))?,
        };
        let client = self.client.borrow().clone();
        // A failed or timed-out `list_tools` still lists the shim's own tools, never an error.
        let listed = tokio::time::timeout(
            LIST_TOOLS_TIMEOUT,
            ToolsToolingApiClient::list_tools(&*client),
        )
        .await
        .map_err(|_| format!("no answer in {}s", LIST_TOOLS_TIMEOUT.as_secs()))
        .and_then(Self::mapped);
        let specs = listed.unwrap_or_else(|e| {
            eprintln!("t mcp: list_tools failed: {e}");
            Vec::new()
        });
        // 206: a builtin switched off for this session (either scope) is not offered; a failed
        // `list_builtins` leaves the listing as it was (a call then says it is turned off).
        let mut off: HashSet<String> = match self.session.parse() {
            Ok(session) => tokio::time::timeout(
                LIST_TOOLS_TIMEOUT,
                AgentToolingApiClient::list_builtins(&*client, Some(session)),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .into_iter()
            .flatten()
            .flat_map(|c| c.tools)
            .filter(|t| t.disabled || t.hidden)
            .map(|t| t.name)
            .collect(),
            Err(_) => Default::default(),
        };
        let (hidden_mcp, mcp_servers) = self.fetch_mcp_state(&client).await;
        off.extend(hidden_mcp);

        let mut registry: Vec<Tool> = specs
            .into_iter()
            .filter(|s| {
                !OWN_TOOLS.contains(&s.name.as_str())
                    && !off.contains(&s.name)
                    && session_tool_allowed(
                        &s.name,
                        mcp_servers.get(&s.name).map(String::as_str),
                        &self.allow,
                    )
            })
            .filter_map(|s| match s.schema {
                serde_json::Value::Object(o) => Some(Tool::new(
                    s.name,
                    truncate_description(&s.description, MAX_DESCRIPTION_CHARS),
                    Arc::new(o),
                )),
                _ => None,
            })
            .collect();
        registry.sort_by(|a, b| a.name.cmp(&b.name));

        let all: Vec<Tool> = self.own_tools().into_iter().chain(registry).collect();
        let (page, next_cursor) = if offset >= all.len() {
            (Vec::new(), None)
        } else {
            let end = (offset + TOOLS_PAGE_SIZE).min(all.len());
            let next = (end < all.len()).then(|| end.to_string());
            (all[offset..end].to_vec(), next)
        };
        let mut result = ListToolsResult::with_all_items(page);
        result.next_cursor = next_cursor;
        Ok(result)
    }

    async fn call_tool(
        &self,
        req: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let r = match req.name.as_ref() {
            "list_skills" => self.list_skills().await,
            "load_skill" => self.load_skill(args(&req)?).await,
            "send_message" => self.send_message(args(&req)?).await,
            name if name == SESSION_PYTHON_TOOL => {
                let _parsed: agent::repl::PythonArgs = args(&req)?;
                self.session_tool(name, req.arguments.clone().unwrap_or_default())
                    .await
            }
            name => {
                if session_tool_excluded(name) {
                    return Err(ErrorData::invalid_params(
                        format!("unknown or excluded tool {name}"),
                        None,
                    ));
                }
                let cached = self
                    .mcp_servers
                    .read()
                    .ok()
                    .map(|g| (g.is_empty(), g.get(name).cloned()));
                let mcp_server = match cached {
                    Some((false, server)) => server,
                    _ => {
                        let client = self.client.borrow().clone();
                        let (_, map) = self.fetch_mcp_state(&client).await;
                        map.get(name).cloned()
                    }
                };
                if !session_tool_allowed(name, mcp_server.as_deref(), &self.allow) {
                    return Err(ErrorData::invalid_params(
                        format!("tool `{name}` requires --allow opt-in"),
                        None,
                    ));
                }
                self.session_tool(name, req.arguments.clone().unwrap_or_default())
                    .await
            }
        };
        Ok(match r {
            Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
            Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
        }
        .into())
    }
}

/// Serve on stdio until the harness closes stdin, the parent goes or the
/// engine is gone for good: the session shim with `session`; without, the
/// catalogue bridge — every tool call is `mcp_server_call` on the engine,
/// which redacts and audits (158 §12.5).
pub async fn run(
    data_dir: &Path,
    listen: &str,
    session: Option<String>,
    allow: Vec<String>,
) -> anyhow::Result<()> {
    let timeout = session.is_some().then_some(SESSION_REQUEST_TIMEOUT);
    let client = Arc::new(dial_with(data_dir, listen, timeout).await?);
    let parent = parent_gone(ppid, PARENT_POLL);
    let stdio = rmcp::transport::stdio();
    match session {
        Some(session) => {
            if no_such_session(&client, &session).await {
                anyhow::bail!("session {session} does not exist");
            }
            let parent_session = lookup_session_parent(&client, &session).await;
            let (tx, rx) = watch::channel(client);
            let engine = keep_engine(data_dir, listen, session.clone(), tx, ENGINE_DOWN);
            let gone = async move {
                tokio::select! {
                    why = parent => why,
                    why = engine => why,
                }
            };
            serve_until_gone(Shim::new(session, parent_session, allow, rx), stdio, gone).await
        }
        None => {
            let watch = client.clone();
            let gone = async move {
                tokio::select! {
                    why = parent => why,
                    _ = watch.on_disconnect() => "engine connection dropped".to_owned(),
                }
            };
            serve_until_gone(mcp_server::Bridge::new(client), stdio, gone).await
        }
    }
}

/// The engine connection, tagged `client=mcp-bridge` (176 C3); `listen` is
/// re-read from the engine record so a restarted engine is found.
/// `Some(timeout)` is the `--session` shim's request timeout (193 B2).
async fn dial_with(
    data_dir: &Path,
    listen: &str,
    timeout: Option<Duration>,
) -> anyhow::Result<WsClient> {
    let listen = rpc::engine::discover(data_dir)
        .and_then(|r| r.record.listen)
        .unwrap_or_else(|| listen.to_owned());
    let url = format!("{listen}/?client=mcp-bridge");
    match timeout {
        Some(t) => crate::link_cli::connect_with_timeout(data_dir, &url, t).await,
        None => crate::link_cli::connect(data_dir, &url).await,
    }
    .map_err(|e| anyhow::anyhow!("no engine on {listen}: {e}"))
}

/// 176 A3 (c): the engine answers that `session` has no row. Any other
/// failure (an old engine, a refusal) is not proof and keeps the bridge.
async fn no_such_session(client: &WsClient, session: &str) -> bool {
    match client
        .request::<serde_json::Value, _>("session_owner", rpc_params![session])
        .await
    {
        Err(jsonrpsee::core::ClientError::Call(e)) => e.message().ends_with("no such session"),
        _ => false,
    }
}

/// 176 A3 (d): redial with backoff whenever the connection drops, handing
/// each new client to the shim; resolves with why once the engine stayed
/// unreachable for `limit` or says the session is gone.
async fn keep_engine(
    data_dir: &Path,
    listen: &str,
    session: String,
    tx: watch::Sender<Arc<WsClient>>,
    limit: Duration,
) -> String {
    loop {
        let client = tx.borrow().clone();
        client.on_disconnect().await;
        let down = Instant::now();
        let mut pause = Duration::from_millis(500);
        loop {
            let left = limit.saturating_sub(down.elapsed());
            if left.is_zero() {
                return format!("engine unreachable for {}s", limit.as_secs());
            }
            tokio::time::sleep(pause.min(left)).await;
            pause = (pause * 2).min(REDIAL_MAX);
            if let Ok(c) = dial_with(data_dir, listen, Some(SESSION_REQUEST_TIMEOUT)).await {
                if no_such_session(&c, &session).await {
                    return format!("session {session} does not exist");
                }
                tx.send_replace(Arc::new(c));
                break;
            }
        }
    }
}

#[cfg(unix)]
fn ppid() -> u32 {
    std::os::unix::process::parent_id()
}

#[cfg(not(unix))]
fn ppid() -> u32 {
    0
}

/// 176 A3 (b): resolves once `ppid` differs from its first value or is 1
/// (re-parented to init/launchd: the harness died without closing stdin).
async fn parent_gone(ppid: impl Fn() -> u32, every: Duration) -> String {
    let first = ppid();
    loop {
        let now = ppid();
        if now == 1 || now != first {
            return format!("parent process {first} gone");
        }
        tokio::time::sleep(every).await;
    }
}

/// Serve `handler` on `transport` until the peer closes it (stdin EOF) or
/// `gone` resolves — during the handshake too; the reason goes to stderr,
/// which the harness logs.
async fn serve_until_gone<H, T, E, A>(
    handler: H,
    transport: T,
    gone: impl Future<Output = String>,
) -> anyhow::Result<()>
where
    H: ServerHandler,
    T: rmcp::transport::IntoTransport<RoleServer, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    tokio::pin!(gone);
    let running = tokio::select! {
        r = handler.serve(transport) => r?,
        why = &mut gone => {
            eprintln!("t mcp: {why}; exiting");
            return Ok(());
        }
    };
    let ct = running.cancellation_token();
    let waiting = running.waiting();
    tokio::pin!(waiting);
    tokio::select! {
        r = &mut waiting => {
            r?;
        }
        why = gone => {
            eprintln!("t mcp: {why}; exiting");
            ct.cancel();
            (&mut waiting).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonrpsee::server::{RpcModule, Server};
    use jsonrpsee::ws_client::WsClientBuilder;
    use serde_json::json;

    /// A well-formed session id (the typed client parses it).
    const SID: &str = "0190d7b0-0000-7000-8000-000000000001";
    const PARENT_SID: &str = "0190d7b0-0000-7000-8000-000000000000";

    /// A real `edit` call: `path` plus `edits` of both `range` and `old` entries.
    fn edit_args() -> serde_json::Value {
        json!({"path": "a.rs", "edits": [
            {"range": "L1@1a2b3c4d", "new": "x\n"},
            {"old": "y", "new": "z"},
        ]})
    }

    fn tool_spec(name: &str, desc: &str) -> serde_json::Value {
        json!({
            "name": name,
            "description": desc,
            "risk": "mutating",
            "direct": false,
            "returns": "str",
            "schema": {"type": "object", "required": ["path", "range"], "properties": {}},
        })
    }

    #[test]
    fn instructions_reflect_parent_vs_top_level() {
        let child = instructions(Some(PARENT_SID));
        assert!(child.contains("child"));
        assert!(child.contains(PARENT_SID));
        assert!(child.contains("parent by default"));
        assert!(child.contains("theuth_python"));

        let root = instructions(None);
        assert!(root.contains("top-level"));
        assert!(root.contains("no parent"));
        assert!(root.contains("requires an explicit `to`"));
        assert!(root.contains("theuth_python"));
    }

    #[test]
    fn truncate_description_caps_chars_on_utf8_boundary() {
        assert_eq!(truncate_description("short", 600), "short");
        let exact = "a".repeat(600);
        assert_eq!(truncate_description(&exact, 600), exact);

        let long = "é".repeat(650);
        let cut = truncate_description(&long, 600);
        assert_eq!(cut.chars().count(), 600);
        assert!(cut.ends_with('…'));
    }

    /// Expanded tool set over a real MCP connection against a fake engine:
    /// own tools + registry tools + external MCP tools proxy through `session_call_tool`,
    /// while harness/owner/dreaming/experiment/opt-in tools are filtered out.
    #[tokio::test]
    async fn tools_proxy_to_the_engine() {
        let server = Server::builder().build("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let mut m = RpcModule::new(());
        m.register_method("list_skills", |_, _, _| {
            json!([{"name": "ponytail", "description": "lazy", "path": "/p", "always": false, "repo": null}])
        })
        .unwrap();
        m.register_method("load_skill", |p, _, _| {
            let (name,): (String,) = p.parse().unwrap();
            json!({"name": name, "body": format!("# {name}"), "files": ["a.md"]})
        })
        .unwrap();
        m.register_method("send_message", |p, _, _| {
            let (session, to, text): (String, String, String) = p.parse().unwrap();
            assert_eq!(session.as_str(), SID);
            assert!(matches!(to.as_str(), "parent" | "peer:bob"));
            json!({"id": format!("m-{to}-{text}"), "to": to, "state": "accepted"})
        })
        .unwrap();
        m.register_method("list_mcp", |_, _, _| {
            json!([
                {
                    "name": "qartez",
                    "connected": true,
                    "gate": null,
                    "tools": [{
                        "name": "qartez_find",
                        "description": "find symbols",
                        "gate": null,
                        "risk": "read_only",
                        "action": "allow",
                        "registered": "qartez_find",
                        "hidden": false
                    }],
                    "repo": null,
                    "auth": "none",
                    "home": null,
                    "home_name": null,
                    "home_here": true,
                    "everywhere": true,
                    "state": "running",
                    "reason": null
                },
                {
                    "name": "mikrotik",
                    "connected": true,
                    "gate": null,
                    "tools": [{
                        "name": "list_routes",
                        "description": "mikrotik routes",
                        "gate": null,
                        "risk": "read_only",
                        "action": "allow",
                        "registered": "list_routes",
                        "hidden": false
                    }],
                    "repo": null,
                    "auth": "none",
                    "home": null,
                    "home_name": null,
                    "home_here": true,
                    "everywhere": true,
                    "state": "running",
                    "reason": null
                }
            ])
        })
        .unwrap();
        // Registry returns kept tools, duplicates of own tools, excluded tools, and opt-in tools.
        m.register_method("list_tools", |_, _, _| {
            let mut specs = vec![
                tool_spec("read_file", "x"),
                tool_spec("edit", "x"),
                tool_spec("move_text", "x"),
                tool_spec("copy_text", "x"),
                tool_spec("clip", "x"),
                tool_spec("indent", "Re-indent lines."),
                tool_spec("knowledge_search", "Search KB."),
                tool_spec("task_create", "Create task."),
                tool_spec("decide_many", "Batch decide."),
                tool_spec("qartez_find", "Find symbols."),
                // Duplicates of Shim's own tools (must appear only once)
                tool_spec("load_skill", "duplicate"),
                tool_spec("send_message", "duplicate"),
                // Hard-excluded tools
                tool_spec("shell", "must not be offered"),
                tool_spec("write_file", "must not be offered"),
                tool_spec("agent_put", "owner only"),
                tool_spec("secret_delete", "owner only"),
                tool_spec("decide", "owner only"),
                tool_spec("dreaming_run", "dreaming only"),
                tool_spec("experiment_run", "experiment only"),
                // Opt-in tools (excluded when allow is empty)
                tool_spec("computer_click", "opt-in"),
                tool_spec("HassTurnOn", "opt-in"),
                tool_spec("list_routes", "mikrotik opt-in"),
            ];
            specs.push(tool_spec("long_desc_tool", &"z".repeat(800)));
            json!(specs)
        })
        .unwrap();
        m.register_method("session_call_tool", |p, _, _| {
            let (session, name, args): (String, String, serde_json::Value) = p.parse().unwrap();
            assert_eq!(session, SID);
            assert_ne!(name, "shell");
            let out = |content: &str, is_error: bool| {
                json!({"content": content, "is_error": is_error, "structured": null, "files": []})
            };
            match name.as_str() {
                "indent" => {
                    assert_eq!(args["range"], "L1-L2@1a2b3c4d");
                    out("indented a.rs:1-2 by +1", false)
                }
                "edit" => {
                    assert_eq!(args, edit_args());
                    out("edited", false)
                }
                "knowledge_search" => out("hit: rust", false),
                "theuth_python" => {
                    assert_eq!(args["code"], "1 + 1");
                    out("2", false)
                }
                _ => out("clip: no such ref", true),
            }
        })
        .unwrap();
        let handle = server.start(m);

        let client = WsClientBuilder::default()
            .build(format!("ws://{addr}"))
            .await
            .unwrap();
        let (a, b) = tokio::io::duplex(1 << 16);
        let (server, mcp) = tokio::join!(
            Shim::new(
                SID.into(),
                Some(PARENT_SID.into()),
                Vec::new(),
                watch::channel(Arc::new(client)).1
            )
            .serve(tokio::io::split(a)),
            ().serve(tokio::io::split(b)),
        );
        let (server, mcp) = (server.unwrap(), mcp.unwrap());

        let listed = mcp.list_all_tools().await.unwrap();
        let mut names: Vec<_> = listed.iter().map(|t| t.name.as_ref()).collect();
        names.sort();
        assert_eq!(
            names,
            [
                "clip",
                "copy_text",
                "decide_many",
                "edit",
                "indent",
                "knowledge_search",
                "list_skills",
                "load_skill",
                "long_desc_tool",
                "move_text",
                "qartez_find",
                "read_file",
                "send_message",
                "task_create",
                "theuth_python",
            ]
        );
        let indent = listed.iter().find(|t| t.name == "indent").unwrap();
        assert_eq!(indent.description.as_deref(), Some("Re-indent lines."));
        assert_eq!(indent.input_schema["required"], json!(["path", "range"]));

        let long_tool = listed.iter().find(|t| t.name == "long_desc_tool").unwrap();
        assert_eq!(
            long_tool.description.as_deref().unwrap().chars().count(),
            MAX_DESCRIPTION_CHARS
        );
        assert!(long_tool.description.as_deref().unwrap().ends_with('…'));

        let text = |r: CallToolResult| {
            assert_ne!(r.is_error, Some(true), "{r:?}");
            r.content[0].as_text().unwrap().text.clone()
        };
        let call = |name: &'static str, a: serde_json::Value| {
            let mut p = CallToolRequestParams::new(name);
            if let serde_json::Value::Object(o) = a {
                p = p.with_arguments(o);
            }
            mcp.call_tool(p)
        };
        assert_eq!(
            text(call("list_skills", json!(null)).await.unwrap()),
            "ponytail: lazy"
        );
        assert_eq!(
            text(
                call("load_skill", json!({"name": "ponytail"}))
                    .await
                    .unwrap()
            ),
            "# ponytail\n\nfiles:\n- a.md\n"
        );
        // Child defaults `to` to "parent" and also supports explicit `to`.
        assert_eq!(
            text(call("send_message", json!({"text": "hi"})).await.unwrap()),
            "sent (id m-parent-hi)"
        );
        assert_eq!(
            text(
                call("send_message", json!({"to": "peer:bob", "text": "yo"}))
                    .await
                    .unwrap()
            ),
            "sent (id m-peer:bob-yo)"
        );
        assert_eq!(
            text(
                call("theuth_python", json!({"code": "1 + 1"}))
                    .await
                    .unwrap()
            ),
            "2"
        );
        assert_eq!(
            text(
                call("knowledge_search", json!({"query": "rust"}))
                    .await
                    .unwrap()
            ),
            "hit: rust"
        );
        assert_eq!(
            text(
                call(
                    "indent",
                    json!({"path": "a.rs", "range": "L1-L2@1a2b3c4d", "by": 1})
                )
                .await
                .unwrap()
            ),
            "indented a.rs:1-2 by +1"
        );
        assert_eq!(text(call("edit", edit_args()).await.unwrap()), "edited");
        let r = call("clip", json!({"name": "x", "src": "nope"}))
            .await
            .unwrap();
        assert_eq!(r.is_error, Some(true));
        assert_eq!(r.content[0].as_text().unwrap().text, "clip: no such ref");
        // Excluded and opt-in tools are refused.
        assert!(call("shell", json!({"command": "ls"})).await.is_err());
        assert!(call("decide", json!({})).await.is_err());
        assert!(call("computer_click", json!({})).await.is_err());
        assert!(call("list_routes", json!({})).await.is_err());
        // Bad arguments are a protocol error, not a call on the engine.
        assert!(call("load_skill", json!({})).await.is_err());
        assert!(call("theuth_python", json!({})).await.is_err());

        // An engine error is the tool's error text, not a protocol failure.
        handle.stop().unwrap();
        handle.stopped().await;
        let r = call("list_skills", json!(null)).await.unwrap();
        assert_eq!(r.is_error, Some(true));
        assert!(
            r.content[0]
                .as_text()
                .unwrap()
                .text
                .starts_with("engine unreachable"),
            "{r:?}"
        );
        mcp.cancel().await.unwrap();
        server.waiting().await.unwrap();
    }

    #[tokio::test]
    async fn allow_globs_unlock_opt_in_tools_but_not_excluded() {
        let server = Server::builder().build("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let mut m = RpcModule::new(());
        m.register_method("list_mcp", |_, _, _| {
            json!([{
                "name": "mikrotik",
                "connected": true,
                "gate": null,
                "tools": [{
                    "name": "list_routes",
                    "description": "routes",
                    "gate": null,
                    "risk": "read_only",
                    "action": "allow",
                    "registered": "list_routes",
                    "hidden": false
                }],
                "repo": null,
                "auth": "none",
                "home": null,
                "home_name": null,
                "home_here": true,
                "everywhere": true,
                "state": "running",
                "reason": null
            }])
        })
        .unwrap();
        m.register_method("list_tools", |_, _, _| {
            json!([
                tool_spec("computer_click", "click"),
                tool_spec("HassTurnOn", "ha"),
                tool_spec("list_routes", "routes"),
                tool_spec("shell", "excluded"),
            ])
        })
        .unwrap();
        m.register_method("session_call_tool", |p, _, _| {
            let (_session, name, _args): (String, String, serde_json::Value) = p.parse().unwrap();
            json!({"content": format!("ok:{name}"), "is_error": false, "structured": null, "files": []})
        })
        .unwrap();
        let _handle = server.start(m);

        let client = WsClientBuilder::default()
            .build(format!("ws://{addr}"))
            .await
            .unwrap();
        let (a, b) = tokio::io::duplex(1 << 16);
        let (server, mcp) = tokio::join!(
            Shim::new(
                SID.into(),
                None,
                vec!["computer_*".into(), "mikrotik".into()],
                watch::channel(Arc::new(client)).1
            )
            .serve(tokio::io::split(a)),
            ().serve(tokio::io::split(b)),
        );
        let (server, mcp) = (server.unwrap(), mcp.unwrap());

        let mut names: Vec<_> = mcp
            .list_all_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.name.into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "computer_click",
                "list_routes",
                "list_skills",
                "load_skill",
                "send_message",
                "theuth_python",
            ]
        );
        let res = mcp
            .call_tool(CallToolRequestParams::new("list_routes"))
            .await
            .unwrap();
        assert_eq!(res.content[0].as_text().unwrap().text, "ok:list_routes");
        assert!(
            mcp.call_tool(CallToolRequestParams::new("HassTurnOn"))
                .await
                .is_err()
        );
        assert!(
            mcp.call_tool(CallToolRequestParams::new("shell"))
                .await
                .is_err()
        );

        // Top-level session requires `to` on `send_message`.
        let mut p = CallToolRequestParams::new("send_message");
        p = p.with_arguments(json!({"text": "hi"}).as_object().unwrap().clone());
        let r = mcp.call_tool(p).await.unwrap();
        assert_eq!(r.is_error, Some(true));
        assert!(
            r.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("`to` is required")
        );

        mcp.cancel().await.unwrap();
        server.waiting().await.unwrap();
    }

    #[tokio::test]
    async fn list_tools_paginates_over_100_tools() {
        let server = Server::builder().build("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let mut m = RpcModule::new(());
        m.register_method("list_tools", |_, _, _| {
            let specs: Vec<_> = (0..135)
                .map(|i| tool_spec(&format!("tool_{i:03}"), "desc"))
                .collect();
            json!(specs)
        })
        .unwrap();
        let _handle = server.start(m);

        let client = WsClientBuilder::default()
            .build(format!("ws://{addr}"))
            .await
            .unwrap();
        let (a, b) = tokio::io::duplex(1 << 16);
        let (server, mcp) = tokio::join!(
            Shim::new(
                SID.into(),
                None,
                Vec::new(),
                watch::channel(Arc::new(client)).1
            )
            .serve(tokio::io::split(a)),
            ().serve(tokio::io::split(b)),
        );
        let (server, mcp) = (server.unwrap(), mcp.unwrap());

        let page1 = mcp.list_tools(None).await.unwrap();
        assert_eq!(page1.tools.len(), 100);
        assert_eq!(page1.next_cursor.as_deref(), Some("100"));

        let page2 = mcp
            .list_tools(Some(
                PaginatedRequestParams::default().with_cursor(page1.next_cursor),
            ))
            .await
            .unwrap();
        assert_eq!(page2.tools.len(), 39); // 4 own + 135 registry - 100
        assert_eq!(page2.next_cursor, None);

        let all = mcp.list_all_tools().await.unwrap();
        assert_eq!(all.len(), 139);

        // Invalid cursor fails with protocol error.
        assert!(
            mcp.list_tools(Some(
                PaginatedRequestParams::default().with_cursor(Some("not-a-number".into())),
            ))
            .await
            .is_err()
        );

        mcp.cancel().await.unwrap();
        server.waiting().await.unwrap();
    }

    #[tokio::test]
    async fn lookup_session_parent_reads_session_summary() {
        let server = Server::builder().build("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let mut m = RpcModule::new(());
        m.register_method("list_sessions", |_, _, _| {
            json!([
                {
                    "id": SID,
                    "created_at": "2026-11-29T00:00:00Z",
                    "updated_at": "2026-11-29T00:00:00Z",
                    "title": "child",
                    "model": "m",
                    "parent": PARENT_SID,
                    "name": "worker",
                    "effort": null,
                    "agent": "claude-acp",
                    "cwd": "/tmp"
                },
                {
                    "id": PARENT_SID,
                    "created_at": "2026-11-29T00:00:00Z",
                    "updated_at": "2026-11-29T00:00:00Z",
                    "title": "root",
                    "model": "m",
                    "parent": null,
                    "name": null,
                    "effort": null,
                    "agent": "claude-acp",
                    "cwd": "/tmp"
                }
            ])
        })
        .unwrap();
        let _handle = server.start(m);
        let client = WsClientBuilder::default()
            .build(format!("ws://{addr}"))
            .await
            .unwrap();
        assert_eq!(
            lookup_session_parent(&client, SID).await.as_deref(),
            Some(PARENT_SID)
        );
        assert_eq!(lookup_session_parent(&client, PARENT_SID).await, None);
    }

    /// A shim on an engine with no methods (the lifecycle tests call none).
    async fn idle_shim() -> (Shim, jsonrpsee::server::ServerHandle) {
        let server = Server::builder().build("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let handle = server.start(RpcModule::new(()));
        let client = WsClientBuilder::default()
            .build(format!("ws://{addr}"))
            .await
            .unwrap();
        let shim = Shim::new(
            SID.into(),
            Some(PARENT_SID.into()),
            Vec::new(),
            watch::channel(Arc::new(client)).1,
        );
        (shim, handle)
    }

    /// 193 §7: a failed `list_tools` still lists the shim's own tools.
    #[tokio::test]
    async fn failed_list_tools_lists_only_the_own_tools() {
        let (shim, _engine) = idle_shim().await;
        let (a, b) = tokio::io::duplex(1 << 16);
        let (server, mcp) = tokio::join!(
            shim.serve(tokio::io::split(a)),
            ().serve(tokio::io::split(b)),
        );
        let (server, mcp) = (server.unwrap(), mcp.unwrap());
        let mut names: Vec<_> = mcp
            .list_all_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.name.into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["list_skills", "load_skill", "send_message", "theuth_python"]
        );
        mcp.cancel().await.unwrap();
        server.waiting().await.unwrap();
    }

    /// 176 A3 (a): the harness closing its end (stdin EOF) ends the bridge.
    #[tokio::test]
    async fn bridge_exits_on_stdin_eof() {
        let (shim, _engine) = idle_shim().await;
        let (a, b) = tokio::io::duplex(1 << 16);
        let (served, ()) = tokio::join!(
            serve_until_gone(shim, tokio::io::split(a), std::future::pending()),
            async {
                let mcp = ().serve(tokio::io::split(b)).await.unwrap();
                mcp.cancel().await.unwrap();
            },
        );
        served.unwrap();
    }

    /// 176 A3 (b): the parent re-parenting the bridge to init ends it, and
    /// the harness side sees its server close.
    #[tokio::test]
    async fn bridge_exits_when_its_parent_dies() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let (shim, _engine) = idle_shim().await;
        let parent = Arc::new(AtomicU32::new(4242));
        let p = parent.clone();
        let gone = parent_gone(move || p.load(Ordering::SeqCst), Duration::from_millis(10));
        let (a, b) = tokio::io::duplex(1 << 16);
        let (served, ()) = tokio::join!(serve_until_gone(shim, tokio::io::split(a), gone), async {
            let mcp = ().serve(tokio::io::split(b)).await.unwrap();
            parent.store(1, Ordering::SeqCst);
            tokio::time::timeout(Duration::from_secs(5), mcp.waiting())
                .await
                .expect("the bridge closed its end")
                .unwrap();
        },);
        served.unwrap();
    }

    /// 176 A3 (b): a changed parent pid counts as gone, not only pid 1.
    #[tokio::test]
    async fn parent_gone_on_any_change() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let calls = AtomicU32::new(0);
        let ppid = || {
            if calls.fetch_add(1, Ordering::SeqCst) < 2 {
                7
            } else {
                8
            }
        };
        let why = tokio::time::timeout(
            Duration::from_secs(1),
            parent_gone(ppid, Duration::from_millis(1)),
        )
        .await
        .unwrap();
        assert_eq!(why, "parent process 7 gone");
    }

    /// A scratch data dir with the bearer token `connect` reads.
    fn scratch(tag: &str) -> tempfile::TempDir {
        let dir = tempfile::Builder::new()
            .prefix(&format!("176-{tag}-"))
            .tempdir()
            .unwrap();
        std::fs::write(dir.path().join("token"), "t").unwrap();
        dir
    }

    /// A fake engine on `addr` whose `session_owner` knows `s1` or not.
    async fn engine(addr: &str, known: bool) -> (String, jsonrpsee::server::ServerHandle) {
        let server = Server::builder().build(addr).await.unwrap();
        let addr = server.local_addr().unwrap().to_string();
        let mut m = RpcModule::new(());
        m.register_method("session_owner", move |_, _, _| {
            if known {
                Ok(json!({"owner": "me", "here": true}))
            } else {
                Err(jsonrpsee::types::ErrorObjectOwned::owned(
                    -32000,
                    "s1: no such session",
                    None::<()>,
                ))
            }
        })
        .unwrap();
        (addr, server.start(m))
    }

    /// 176 A3 (c)/(d): a dropped engine is redialed and the new connection
    /// handed to the shim; an engine that comes back without the session
    /// ends the bridge.
    #[tokio::test]
    async fn bridge_redials_then_exits_on_unknown_session() {
        let scratch = scratch("redial");
        let (listen, first) = engine("127.0.0.1:0", true).await;
        let client = dial_with(scratch.path(), &listen, None).await.unwrap();
        assert!(!no_such_session(&client, "s1").await);
        let (tx, mut rx) = watch::channel(Arc::new(client));
        let (dir, at) = (scratch.path().to_path_buf(), listen.clone());
        let keep = tokio::spawn(async move {
            keep_engine(&dir, &at, "s1".into(), tx, Duration::from_secs(30)).await
        });
        first.stop().unwrap();
        first.stopped().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let (_, second) = engine(&listen, true).await;
        tokio::time::timeout(Duration::from_secs(10), rx.changed())
            .await
            .expect("redialed")
            .unwrap();
        second.stop().unwrap();
        second.stopped().await;
        let (_, _third) = engine(&listen, false).await;
        let why = tokio::time::timeout(Duration::from_secs(15), keep)
            .await
            .expect("the bridge gave up")
            .unwrap();
        assert_eq!(why, "session s1 does not exist");
    }

    /// 176 A3 (d): an engine that stays away past the limit ends the bridge.
    #[tokio::test]
    async fn bridge_exits_after_engine_down_limit() {
        let scratch = scratch("down");
        let (listen, engine) = engine("127.0.0.1:0", true).await;
        let client = dial_with(scratch.path(), &listen, None).await.unwrap();
        let (tx, _rx) = watch::channel(Arc::new(client));
        engine.stop().unwrap();
        engine.stopped().await;
        let why = tokio::time::timeout(
            Duration::from_secs(10),
            keep_engine(
                scratch.path(),
                &listen,
                "s1".into(),
                tx,
                Duration::from_secs(1),
            ),
        )
        .await
        .expect("the bridge gave up");
        assert_eq!(why, "engine unreachable for 1s");
    }
}
