//! Unified terminal mesh bridge ([`AgentTerminalMesh`]) and the `node_shell`
//! tool (thin alias over [`tools::Jobs`]'s unified terminal actions).
//!
//! Every terminal — opened by the owner in the app or started by an agent via
//! `start` / `show_pty`, on this engine or any connected mesh node — lives in
//! [`tools::Jobs`] and supports the exact same actions (`jobs`, `screen`,
//! `wait`, `send`, `cancel_job`, `show_pty`, and `<job_idle>`/`<job_result>`
//! wake-ups). `node_shell` stays available as a thin compatibility alias:
//! `list` delegates to [`ListAllTerminals`] + [`tools::format_terminal_rows`],
//! and `input` delegates to [`tools::pty::SendInput`].

use std::sync::Arc;

use jsonrpsee::Extensions;
use kameo::actor::ActorRef;
use kameo::error::SendError;
use replica::{PeerId, Transport};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::pty::SendInput;
use tools::{
    JOBS_ACTOR, Jobs, Key, ListAllTerminals, Risk, SendArgs, TerminalInfo, TerminalMesh,
    TerminalWake, Tool, ToolCx, ToolOutput, WaitArgs, format_terminal_rows, parse_terminal_target,
};

use crate::rpc_forward as forward;

/// 232-MIRROR(L4): expose `terminal_mesh` via `shells` until integrator adds
/// `pub mod terminal_mesh;` to `crates/agent/src/lib.rs`.
#[path = "terminal_mesh.rs"]
pub mod terminal_mesh;

/// Outcome of an internal `ALPN_RPC` peer call distinguishing transport/offline
/// failures from application-level errors returned by a reachable peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PeerRpcError {
    /// Transport unavailable, peer not connected, or timed out (`OWNER_UNREACHABLE`).
    Offline(String),
    /// Peer answered with an application/RPC error (e.g. `"terminal not found"`).
    Remote(String),
}

impl PeerRpcError {
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Offline(m) | Self::Remote(m) => m,
        }
    }
}

/// Forward one JSON-RPC call over `ALPN_RPC` (`theuth/rpc/1`) using the exact
/// same transport path as [`AgentTerminalMesh`], classifying offline vs remote
/// errors so callers (e.g. [`terminal_mesh::MeshTerminalFetcher`]) can trigger
/// offline graceful degradation without masking peer-enforced errors.
pub(crate) async fn call_peer_rpc<T: serde::de::DeserializeOwned>(
    transport: Option<Arc<dyn Transport>>,
    peer: &PeerId,
    method: &str,
    params: impl serde::Serialize + Send + Sync,
    wait: std::time::Duration,
) -> Result<T, PeerRpcError> {
    match forward::to_peer_via_translated(
        &Extensions::new(),
        transport,
        peer,
        method,
        params,
        wait,
    )
    .await
    {
        Ok(Some(v)) => Ok(v),
        Ok(None) => Err(PeerRpcError::Offline(
            forward::unreachable(peer.0.clone(), "not connected")
                .await
                .message()
                .to_owned(),
        )),
        Err(e) if e.code() == forward::OWNER_UNREACHABLE => {
            Err(PeerRpcError::Offline(e.message().to_owned()))
        }
        Err(e) => Err(PeerRpcError::Remote(e.message().to_owned())),
    }
}

/// Registered tool name.
pub const NAME: &str = "node_shell";

/// Action performed by [`NodeShellTool`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NodeShellAction {
    /// List all terminals (owner and agent, local and remote) via `Jobs`.
    List,
    /// Type `text` and/or `keys` into any terminal via `Jobs` (`SendInput`).
    Input,
}

/// Arguments for [`NodeShellTool`].
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct NodeShellArgs {
    /// `list` to list all terminals (alias for `jobs` terminal listing), or
    /// `input` to type into a terminal (alias for `send`).
    pub action: NodeShellAction,
    /// Mesh engine id or node name; omit (or leave empty) for all engines on
    /// `list`, or for this engine on `input`.
    #[serde(default)]
    pub engine: Option<String>,
    /// Terminal id (required for `input`, e.g. `"main"`, `"j1"`, or
    /// `"<engine>:<id>"` from an `[attached terminal <engine>:<id> …]` marker).
    #[serde(default)]
    pub shell: Option<String>,
    /// Text to type verbatim into the terminal (for `input`). Include `\r`/`\n`,
    /// set `enter: true`, or pass `keys: ["enter"]` to submit a command.
    #[serde(default)]
    pub text: Option<String>,
    /// Keys encoded for the terminal's current modes, sent after `text` (for `input`).
    #[serde(default)]
    pub keys: Option<Vec<Key>>,
    /// When `true`, append `enter` after `text` (default `false`; `text` is sent
    /// verbatim).
    #[serde(default)]
    pub enter: Option<bool>,
}

/// RPC timeout for a forwarded `terminal_wait`: covers the remote wait duration
/// (`WAIT_DEFAULT` = 30 s, `WAIT_MAX` = 120 s) plus 15 s network/settling slack.
pub(crate) fn wait_rpc_timeout(timeout_secs: Option<u64>) -> std::time::Duration {
    std::time::Duration::from_secs(timeout_secs.unwrap_or(30).min(120) + 15)
}

/// Production [`TerminalMesh`] implementation installed on [`JOBS_ACTOR`] at
/// engine startup so every terminal tool (`jobs`, `screen`, `wait`, `send`,
/// `cancel_job`, `show_pty`, `node_shell`) and remote wake-up routes over
/// `theuth/rpc/1` to any paired mesh node.
pub struct AgentTerminalMesh {
    transport_override: Option<Arc<dyn Transport>>,
    local_name_override: Option<String>,
    local_store_engine: Option<String>,
}

impl AgentTerminalMesh {
    /// Production mesh router backed by [`forward::transport`] and the local
    /// canonical engine id (`store.engine()` / `mesh::self_id()`).
    pub fn production(local_store_engine: impl Into<Option<String>>) -> Arc<Self> {
        let local_store_engine = local_store_engine.into().filter(|s| !s.is_empty());
        Arc::new(Self {
            transport_override: None,
            local_name_override: None,
            local_store_engine,
        })
    }

    /// Test mesh router pinned to an explicit loopback transport and engine name.
    #[cfg(test)]
    pub(crate) fn for_test(
        local_name: impl Into<String>,
        transport: Arc<dyn Transport>,
    ) -> Arc<Self> {
        Arc::new(Self {
            transport_override: Some(transport),
            local_name_override: Some(local_name.into()),
            local_store_engine: None,
        })
    }

    async fn transport(&self) -> Option<Arc<dyn Transport>> {
        match &self.transport_override {
            Some(t) => Some(Arc::clone(t)),
            None => forward::transport().await,
        }
    }

    async fn resolve_peer(&self, engine: &str) -> Option<PeerId> {
        let engine = engine.trim();
        if engine.is_empty() || engine == "local" {
            return None;
        }
        if self.local_name_override.as_deref() == Some(engine) {
            return None;
        }
        if self.transport_override.is_some() {
            return Some(PeerId(engine.to_owned()));
        }
        resolve_target(Some(engine)).await
    }

    async fn call_peer<T: serde::de::DeserializeOwned>(
        &self,
        peer: &PeerId,
        method: &str,
        params: impl serde::Serialize + Send + Sync,
    ) -> Result<T, String> {
        self.call_peer_within(peer, method, params, forward::TIMEOUT)
            .await
    }

    async fn call_peer_within<T: serde::de::DeserializeOwned>(
        &self,
        peer: &PeerId,
        method: &str,
        params: impl serde::Serialize + Send + Sync,
        wait: std::time::Duration,
    ) -> Result<T, String> {
        let transport = self.transport().await;
        call_peer_rpc(transport, peer, method, params, wait)
            .await
            .map_err(|e| e.message().to_owned())
    }
}

#[async_trait::async_trait]
impl TerminalMesh for AgentTerminalMesh {
    fn local_engine(&self) -> String {
        if let Some(ref name) = self.local_name_override {
            return name.clone();
        }
        if let Some(id) = mesh::self_id().filter(|id| !id.is_empty()) {
            return id;
        }
        self.local_store_engine
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or_default()
            .to_owned()
    }

    fn resolve_engine(&self, engine: &str) -> Result<Option<String>, String> {
        let engine = engine.trim();
        if engine.is_empty() || engine == "local" {
            return Ok(None);
        }
        if self.local_name_override.as_deref() == Some(engine) {
            return Ok(None);
        }
        if self.transport_override.is_none()
            && (self.local_store_engine.as_deref() == Some(engine)
                || mesh::self_id().is_some_and(|id| id == engine)
                || (!mesh::self_name().is_empty() && mesh::self_name() == engine))
        {
            return Ok(None);
        }
        Ok(Some(engine.to_owned()))
    }

    async fn list_remote(&self, only_peer: Option<&str>) -> Result<Vec<TerminalInfo>, String> {
        if let Some(target) = only_peer {
            let Some(peer) = self.resolve_peer(target).await else {
                return Ok(Vec::new());
            };
            let mut list: Vec<TerminalInfo> = self
                .call_peer(&peer, "terminals_list", (None::<String>,))
                .await?;
            for t in &mut list {
                if t.engine.is_empty() {
                    t.engine = peer.0.clone();
                }
            }
            return Ok(list);
        }

        let Some(transport) = self.transport().await else {
            return Ok(Vec::new());
        };
        let peers = transport.peers();
        if peers.is_empty() {
            return Ok(Vec::new());
        }
        let mut all = Vec::new();
        for peer in peers {
            match self
                .call_peer::<Vec<TerminalInfo>>(&peer, "terminals_list", (None::<String>,))
                .await
            {
                Ok(mut list) => {
                    for t in &mut list {
                        if t.engine.is_empty() {
                            t.engine = peer.0.clone();
                        }
                    }
                    all.extend(list);
                }
                Err(e) => {
                    tracing::debug!(peer = %peer.0, error = %e, "remote terminals_list skipped");
                }
            }
        }
        Ok(all)
    }

    async fn screen(
        &self,
        peer: &str,
        session: runtime::SessionId,
        id: &str,
    ) -> Result<ToolOutput, String> {
        let Some(peer_id) = self.resolve_peer(peer).await else {
            return Err(format!("engine `{peer}` resolved to local engine"));
        };
        self.call_peer(&peer_id, "terminal_screen", (session, id, None::<String>))
            .await
    }

    async fn send(
        &self,
        peer: &str,
        session: runtime::SessionId,
        session_engine: &str,
        mut args: SendArgs,
    ) -> Result<ToolOutput, String> {
        let Some(peer_id) = self.resolve_peer(peer).await else {
            return Err(format!("engine `{peer}` resolved to local engine"));
        };
        args.engine = None;
        let se = (!session_engine.is_empty()).then(|| session_engine.to_owned());
        self.call_peer(
            &peer_id,
            "terminal_send",
            (session, se, &args, None::<String>),
        )
        .await
    }

    async fn wait(
        &self,
        peer: &str,
        session: runtime::SessionId,
        session_engine: &str,
        mut args: WaitArgs,
    ) -> Result<ToolOutput, String> {
        let Some(peer_id) = self.resolve_peer(peer).await else {
            return Err(format!("engine `{peer}` resolved to local engine"));
        };
        let wait_timeout = wait_rpc_timeout(args.timeout);
        args.engine = None;
        let se = (!session_engine.is_empty()).then(|| session_engine.to_owned());
        self.call_peer_within(
            &peer_id,
            "terminal_wait",
            (session, se, &args, None::<String>),
            wait_timeout,
        )
        .await
    }

    async fn cancel(
        &self,
        peer: &str,
        session: runtime::SessionId,
        id: &str,
    ) -> Result<(), String> {
        let Some(peer_id) = self.resolve_peer(peer).await else {
            return Err(format!("engine `{peer}` resolved to local engine"));
        };
        self.call_peer(&peer_id, "terminal_cancel", (session, id, None::<String>))
            .await
    }

    async fn watch(
        &self,
        peer: &str,
        id: &str,
        session: runtime::SessionId,
        session_engine: &str,
        arm_idle: bool,
    ) -> Result<(), String> {
        let Some(peer_id) = self.resolve_peer(peer).await else {
            return Err(format!("engine `{peer}` resolved to local engine"));
        };
        self.call_peer(
            &peer_id,
            "terminal_watch",
            (id, session, session_engine, arm_idle, None::<String>),
        )
        .await
    }

    async fn deliver_wake(&self, target_engine: &str, wake: TerminalWake) -> Result<(), String> {
        let Some(peer_id) = self.resolve_peer(target_engine).await else {
            return Ok(());
        };
        self.call_peer(&peer_id, "terminal_wake", (&wake,)).await
    }
}

/// Thin compatibility alias over the unified terminal actions in [`tools::Jobs`].
pub struct NodeShellTool;

#[async_trait::async_trait]
impl Tool for NodeShellTool {
    const NAME: &'static str = NAME;
    const RISK: Risk = Risk::ReadOnly;
    const RISK_PER_CALL: bool = true;
    type Args = NodeShellArgs;

    fn risk_for(&self, _session: runtime::SessionId, args: &NodeShellArgs) -> Risk {
        match args.action {
            NodeShellAction::List => Risk::ReadOnly,
            NodeShellAction::Input => Risk::Mutating,
        }
    }

    fn promotable(&self) -> bool {
        false
    }

    fn description(&self) -> String {
        "Thin alias for the unified terminal tools (`jobs` / `send`). Every terminal — whether \
         opened by the owner in the app or started by an agent via `start`/`show_pty`, on this \
         engine or any connected mesh node — is one kind of object addressed by `<id>` or \
         `<engine>:<id>` and supports `jobs`, `screen`, `wait`, `send` (text/keys/enter/signal), \
         `cancel_job`, and `show_pty`. `node_shell(action=\"list\")` returns the exact same \
         terminal list as `jobs`; `node_shell(action=\"input\")` forwards to `send`. Never \
         creates a session or a job; do not call `engine_terminal`."
            .into()
    }

    async fn call(&self, args: NodeShellArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let Some(jobs) = ActorRef::<Jobs>::lookup(JOBS_ACTOR).ok().flatten() else {
            return Ok(ToolOutput::err("jobs actor is not running on this engine"));
        };
        Ok(Self::execute_on(&jobs, args, cx).await)
    }
}

impl NodeShellTool {
    /// Execute against an explicit `Jobs` actor (production uses [`JOBS_ACTOR`];
    /// tests inject an isolated `Jobs` actor).
    pub(crate) async fn execute_on(
        jobs: &ActorRef<Jobs>,
        args: NodeShellArgs,
        cx: ToolCx,
    ) -> ToolOutput {
        match args.action {
            NodeShellAction::List => {
                let engine = args
                    .engine
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                match jobs
                    .ask(ListAllTerminals {
                        engine: engine.clone(),
                        include_remote: true,
                    })
                    .await
                {
                    Ok(terminals) => {
                        let content = if terminals.is_empty() {
                            match engine.as_deref() {
                                Some(e) => format!("no terminals on engine `{e}`"),
                                None => "no terminals".into(),
                            }
                        } else {
                            format_terminal_rows(&terminals, Some(cx.session)).join("\n")
                        };
                        let shells: Vec<&str> = terminals.iter().map(|t| t.id.as_str()).collect();
                        let mut out = ToolOutput::ok(content);
                        out.structured = Some(serde_json::json!({
                            "engine": engine,
                            "shells": shells,
                            "terminals": terminals,
                        }));
                        out
                    }
                    Err(SendError::HandlerError(msg)) => ToolOutput::err(msg),
                    Err(e) => ToolOutput::err(e.to_string()),
                }
            }
            NodeShellAction::Input => {
                let raw_id = args.shell.as_deref().unwrap_or("");
                let (engine, id) = match parse_terminal_target(args.engine.as_deref(), raw_id) {
                    Ok(t) => t,
                    Err(msg) => return ToolOutput::err(msg),
                };
                let text = args.text.filter(|t| !t.is_empty());
                let keys = args.keys.filter(|k| !k.is_empty());
                let enter = args.enter.unwrap_or(false);
                if text.is_none() && keys.is_none() && !enter {
                    return ToolOutput::err("input requires `text` or `keys`");
                }
                match jobs
                    .ask(SendInput {
                        session: cx.session,
                        session_engine: None,
                        args: SendArgs {
                            id,
                            text,
                            enter: Some(enter),
                            keys,
                            signal: None,
                            engine,
                        },
                        activity: tools::activity::current(),
                    })
                    .await
                {
                    Ok(out) => out,
                    Err(SendError::HandlerError(msg)) => ToolOutput::err(msg),
                    Err(e) => ToolOutput::err(e.to_string()),
                }
            }
        }
    }
}

/// Resolve an optional engine id or mesh display name to a remote [`PeerId`],
/// or `None` when it refers to this engine.
pub(crate) async fn resolve_target(engine: Option<&str>) -> Option<PeerId> {
    let engine = engine
        .map(str::trim)
        .filter(|e| !e.is_empty() && *e != "local")?;
    if mesh::self_id().is_some_and(|id| id == engine)
        || (!mesh::self_name().is_empty() && engine == mesh::self_name())
    {
        return None;
    }
    if let Ok(Some(agents)) = kameo::actor::ActorRef::<crate::Agents>::lookup(crate::AGENT_ACTOR)
        && let Ok(store) = agents.ask(crate::DurableStore).await
        && store.engine() == engine
    {
        return None;
    }
    let (self_name, peers) = crate::communication::mesh::engine_names().await;
    if !self_name.is_empty() && self_name == engine {
        return None;
    }
    if peers.contains_key(engine) {
        return Some(PeerId(engine.to_owned()));
    }
    let mut by_name = peers
        .iter()
        .filter(|(_, name)| name.as_str() == engine)
        .map(|(id, _)| id.clone());
    if let (Some(id), None) = (by_name.next(), by_name.next()) {
        return Some(PeerId(id));
    }
    let mut by_prefix = peers.keys().filter(|id| id.starts_with(engine)).cloned();
    if let (Some(id), None) = (by_prefix.next(), by_prefix.next()) {
        return Some(PeerId(id));
    }
    Some(PeerId(engine.to_owned()))
}

#[cfg(all(test, not(target_os = "ios")))]
mod tests {
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;
    use std::time::Duration;

    use jsonrpsee::Methods;
    use kameo::actor::Spawn as _;
    use runtime::{Runtime, SessionId};
    use tools::jobs::{CancelJobArgs, CancelJobTool, JobsArgs, JobsTool};
    use tools::pty::{Screen, ScreenTool, SendTool, StartArgs, StartTool, Wait, WaitTool};
    use tools::{
        AttachWatcher, CancelJob, CancelOrigin, CloseOwnerTerminal, InstallTerminalMesh, JobId,
        OpenOwnerTerminal, OwnerTerminalAttach, PtyOut, ScreenArgs, SessionResources, Signal,
    };

    use super::*;

    fn test_cx(dir: &std::path::Path, session: SessionId) -> ToolCx {
        ToolCx {
            session,
            call_id: String::new(),
            quiet: false,
            resources: SessionResources::durable_arc(dir),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        }
    }

    #[test]
    fn shells_parse_target_splits_attached_terminal_id() {
        assert_eq!(
            parse_terminal_target(None, "xeus:main").unwrap(),
            (Some("xeus".into()), "main".into())
        );
        assert_eq!(
            parse_terminal_target(Some("xeus"), "main").unwrap(),
            (Some("xeus".into()), "main".into())
        );
        assert_eq!(
            parse_terminal_target(None, "main").unwrap(),
            (None, "main".into())
        );
        assert!(parse_terminal_target(None, "").is_err());
    }

    #[tokio::test]
    async fn shells_tool_lists_and_types_via_unified_jobs_and_matches_jobs_tool() {
        // Verify tool description reflects the unified model and per-call risk matches jobs/send.
        let desc = NodeShellTool.description();
        assert!(desc.contains("screen"), "{desc}");
        assert!(desc.contains("wait"), "{desc}");
        assert!(desc.contains("send"), "{desc}");
        assert!(desc.contains("cancel_job"), "{desc}");
        assert!(desc.contains("engine_terminal"), "{desc}");
        assert!(!NodeShellTool.promotable());
        let s = SessionId::new();
        assert_eq!(
            NodeShellTool.risk_for(
                s,
                &NodeShellArgs {
                    action: NodeShellAction::List,
                    engine: None,
                    shell: None,
                    text: None,
                    keys: None,
                    enter: None,
                },
            ),
            Risk::ReadOnly
        );
        assert_eq!(
            NodeShellTool.risk_for(
                s,
                &NodeShellArgs {
                    action: NodeShellAction::Input,
                    engine: None,
                    shell: Some("main".into()),
                    text: None,
                    keys: None,
                    enter: None,
                },
            ),
            Risk::Mutating
        );

        // Standalone Jobs actor, no Agents actor, no Store: proves neither a session nor a job row is created.
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
        let jobs = Jobs::spawn(Jobs::new(
            rt,
            Duration::from_millis(100),
            Duration::from_secs(60),
        ));
        let id = jobs
            .ask(OpenOwnerTerminal {
                id: Some("main".into()),
                program: Some(PathBuf::from("/bin/sh")),
                argv: Some(Vec::new()),
                cwd: Some(dir.path().to_path_buf()),
                cols: 80,
                rows: 24,
                name: None,
            })
            .await
            .expect("open owner terminal");
        let mut at = jobs
            .ask(OwnerTerminalAttach {
                id: id.clone(),
                size: None,
            })
            .await
            .expect("attach");

        // Also start an agent PTY so we prove BOTH `jobs` and `node_shell(action="list")` return the SAME set!
        let start = StartTool::new(
            jobs.clone(),
            Arc::default(),
            Duration::from_secs(30),
            Arc::new(AtomicU64::new(0)),
            None,
        );
        let started = Tool::call(
            &start,
            StartArgs {
                command: "sleep 30".into(),
                name: Some("bg".into()),
                cwd: Some(dir.path().to_path_buf()),
                env: None,
                ready: None,
                idle_secs: Some(0),
            },
            test_cx(dir.path(), s),
        )
        .await
        .unwrap();
        assert!(!started.is_error, "{}", started.content);

        let listed = NodeShellTool::execute_on(
            &jobs,
            NodeShellArgs {
                action: NodeShellAction::List,
                engine: None,
                shell: None,
                text: None,
                keys: None,
                enter: None,
            },
            test_cx(dir.path(), s),
        )
        .await;
        assert!(!listed.is_error, "{}", listed.content);

        let jobs_listed = Tool::call(
            &JobsTool(jobs.clone()),
            JobsArgs { engine: None },
            test_cx(dir.path(), s),
        )
        .await
        .unwrap();
        assert!(!jobs_listed.is_error, "{}", jobs_listed.content);

        let ns_terms: Vec<TerminalInfo> =
            serde_json::from_value(listed.structured.as_ref().unwrap()["terminals"].clone())
                .unwrap();
        let j_terms: Vec<TerminalInfo> =
            serde_json::from_value(jobs_listed.structured.as_ref().unwrap()["terminals"].clone())
                .unwrap();
        let ids_of =
            |v: &[TerminalInfo]| -> HashSet<String> { v.iter().map(|t| t.id.clone()).collect() };
        assert_eq!(ids_of(&ns_terms), ids_of(&j_terms));
        assert!(ids_of(&ns_terms).contains("main"));
        assert!(ids_of(&ns_terms).contains("j1"));

        let typed = NodeShellTool::execute_on(
            &jobs,
            NodeShellArgs {
                action: NodeShellAction::Input,
                engine: None,
                shell: Some("main".into()),
                text: Some("printf 'SHELL_INPUT_TOOL_OK\\n'".into()),
                keys: None,
                enter: Some(true),
            },
            test_cx(dir.path(), s),
        )
        .await;
        assert!(!typed.is_error, "{}", typed.content);
        assert!(
            typed.content.contains("SHELL_INPUT_TOOL_OK"),
            "{}",
            typed.content
        );

        let mut buf = String::from_utf8_lossy(&at.replay).into_owned();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !buf.contains("SHELL_INPUT_TOOL_OK") {
            let chunk = tokio::time::timeout_at(deadline, at.rx.recv())
                .await
                .expect("timed out waiting for shell output")
                .expect("broadcast open");
            if let PtyOut::Data(bytes) = chunk {
                buf.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
        assert!(buf.contains("SHELL_INPUT_TOOL_OK"), "output was: {buf}");
        let _ = jobs
            .ask(CloseOwnerTerminal {
                id,
                origin: CancelOrigin::Ui,
                by_session: None,
            })
            .await;
    }

    #[tokio::test]
    async fn shells_tool_forwards_all_unified_actions_to_named_remote_engine() {
        let dir = tempfile::tempdir().unwrap();
        let local_rt = Runtime::new(Default::default(), dir.path().to_path_buf());
        let remote_rt = Runtime::new(Default::default(), dir.path().to_path_buf());
        let local_jobs = Jobs::spawn(Jobs::new(
            local_rt,
            Duration::from_millis(100),
            Duration::from_secs(60),
        ));
        let remote_jobs = Jobs::spawn(Jobs::new(
            remote_rt.clone(),
            Duration::from_millis(100),
            Duration::from_secs(60),
        ));

        remote_jobs
            .ask(OpenOwnerTerminal {
                id: Some("build".into()),
                program: Some(PathBuf::from("/bin/sh")),
                argv: Some(Vec::new()),
                cwd: Some(dir.path().to_path_buf()),
                cols: 88,
                rows: 22,
                name: None,
            })
            .await
            .expect("open remote owner terminal");

        // Serve unified terminal RPCs on the remote engine over `theuth/rpc/1`.
        let mut module = jsonrpsee::RpcModule::new(remote_jobs.clone());
        module
            .register_async_method("terminals_list", |_, ctx, _| async move {
                ctx.ask(ListAllTerminals {
                    engine: None,
                    include_remote: false,
                })
                .await
                .map_err(|e| rpc_core::failed(e.to_string()))
            })
            .unwrap();
        module
            .register_async_method("terminal_screen", |params, ctx, _| async move {
                let (session, id, _engine): (SessionId, String, Option<String>) = params.parse()?;
                ctx.ask(Screen {
                    session,
                    id,
                    engine: None,
                })
                .await
                .map_err(|e| rpc_core::failed(e.to_string()))
            })
            .unwrap();
        module
            .register_async_method("terminal_send", |params, ctx, _| async move {
                let (session, session_engine, mut args, _engine): (
                    SessionId,
                    Option<String>,
                    SendArgs,
                    Option<String>,
                ) = params.parse()?;
                args.engine = None;
                ctx.ask(SendInput {
                    session,
                    session_engine,
                    args,
                    activity: None,
                })
                .await
                .map_err(|e| rpc_core::failed(e.to_string()))
            })
            .unwrap();
        module
            .register_async_method("terminal_wait", |params, ctx, _| async move {
                let (session, session_engine, mut args, _engine): (
                    SessionId,
                    Option<String>,
                    WaitArgs,
                    Option<String>,
                ) = params.parse()?;
                args.engine = None;
                ctx.ask(Wait {
                    session,
                    session_engine,
                    call_id: String::new(),
                    args,
                    activity: None,
                })
                .await
                .map_err(|e| rpc_core::failed(e.to_string()))
            })
            .unwrap();
        module
            .register_async_method("terminal_cancel", |params, ctx, _| async move {
                let (session, id, _engine): (SessionId, String, Option<String>) = params.parse()?;
                ctx.ask(CancelJob {
                    session,
                    id: JobId(id),
                    origin: CancelOrigin::Tool,
                })
                .await
                .map_err(|e| rpc_core::failed(e.to_string()))
            })
            .unwrap();
        module
            .register_async_method("terminal_watch", |params, ctx, _| async move {
                let (id, session, session_engine, arm_idle, _engine): (
                    String,
                    SessionId,
                    String,
                    bool,
                    Option<String>,
                ) = params.parse()?;
                ctx.ask(AttachWatcher {
                    id,
                    engine: None,
                    session,
                    session_engine: Some(session_engine),
                    arm_idle,
                })
                .await
                .map_err(|e| rpc_core::failed(e.to_string()))
            })
            .unwrap();
        let methods: Methods = module.into();

        let nodes = crate::communication::mesh::loopback::nodes(&["local", "remote"]);
        let local_t: Arc<dyn Transport> = nodes[0].clone();
        let remote_t: Arc<dyn Transport> = nodes[1].clone();
        let serve_task = tokio::spawn(forward::serve(remote_rt.clone(), remote_t, methods));

        local_jobs
            .tell(InstallTerminalMesh(AgentTerminalMesh::for_test(
                "local", local_t,
            )))
            .await
            .unwrap();

        let s = SessionId::new();

        // 1) node_shell(action="list") and jobs return the exact same remote terminal.
        let listed = NodeShellTool::execute_on(
            &local_jobs,
            NodeShellArgs {
                action: NodeShellAction::List,
                engine: Some("remote".into()),
                shell: None,
                text: None,
                keys: None,
                enter: None,
            },
            test_cx(dir.path(), s),
        )
        .await;
        assert!(!listed.is_error, "{}", listed.content);
        assert_eq!(
            listed.structured.as_ref().and_then(|v| v.get("shells")),
            Some(&serde_json::json!(["build"]))
        );

        let jobs_listed = Tool::call(
            &JobsTool(local_jobs.clone()),
            JobsArgs {
                engine: Some("remote".into()),
            },
            test_cx(dir.path(), s),
        )
        .await
        .unwrap();
        assert!(!jobs_listed.is_error, "{}", jobs_listed.content);
        assert!(
            jobs_listed.content.contains("build"),
            "{}",
            jobs_listed.content
        );

        // 2) node_shell(action="input") with `<engine>:<id>` runs a command remotely.
        let typed = NodeShellTool::execute_on(
            &local_jobs,
            NodeShellArgs {
                action: NodeShellAction::Input,
                engine: None,
                shell: Some("remote:build".into()),
                text: Some("printf 'REMOTE_SHELL_OK\\n'".into()),
                keys: None,
                enter: Some(true),
            },
            test_cx(dir.path(), s),
        )
        .await;
        assert!(!typed.is_error, "{}", typed.content);

        // 3) wait matches the remote output.
        let waited = Tool::call(
            &WaitTool(local_jobs.clone()),
            WaitArgs {
                id: "remote:build".into(),
                pattern: Some("REMOTE_SHELL_OK".into()),
                timeout: Some(5),
                engine: None,
            },
            test_cx(dir.path(), s),
        )
        .await
        .unwrap();
        assert!(!waited.is_error, "{}", waited.content);

        // 4) screen reads remote real size 88×22 and content.
        let scr = Tool::call(
            &ScreenTool(local_jobs.clone()),
            ScreenArgs {
                id: "remote:build".into(),
                engine: None,
            },
            test_cx(dir.path(), s),
        )
        .await
        .unwrap();
        assert!(!scr.is_error, "{}", scr.content);
        assert!(scr.content.contains("88×22"), "{}", scr.content);
        assert!(scr.content.contains("REMOTE_SHELL_OK"), "{}", scr.content);

        // 5) send signal INT works remotely.
        let sig = Tool::call(
            &SendTool(local_jobs.clone()),
            SendArgs {
                id: "remote:build".into(),
                text: None,
                enter: None,
                keys: None,
                signal: Some(Signal::Int),
                engine: None,
            },
            test_cx(dir.path(), s),
        )
        .await
        .unwrap();
        assert!(!sig.is_error, "{}", sig.content);

        // 6) cancel_job closes the remote terminal.
        let cancelled = Tool::call(
            &CancelJobTool(local_jobs.clone()),
            CancelJobArgs {
                id: "remote:build".into(),
                engine: None,
            },
            test_cx(dir.path(), s),
        )
        .await
        .unwrap();
        assert!(!cancelled.is_error, "{}", cancelled.content);

        remote_rt.shutdown.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), serve_task).await;
    }

    /// Regression (review #11): `NodeShellTool::RISK` must be `Risk::ReadOnly` so
    /// `ErasedTool::risk_for` (`base.max(...)`) keeps `node_shell(action="list")`
    /// read-only while escalating `action="input"` to `Risk::Mutating`.
    #[test]
    fn node_shell_list_erased_risk_is_read_only() {
        use tools::ErasedTool;
        assert_eq!(NodeShellTool::RISK, Risk::ReadOnly);
        let s = SessionId::new();
        assert_eq!(
            ErasedTool::risk_for(
                &NodeShellTool,
                s,
                NodeShellTool::RISK,
                &serde_json::json!({ "action": "list" }),
            ),
            Risk::ReadOnly
        );
        assert_eq!(
            ErasedTool::risk_for(
                &NodeShellTool,
                s,
                NodeShellTool::RISK,
                &serde_json::json!({ "action": "input", "shell": "main", "text": "ls" }),
            ),
            Risk::Mutating
        );
    }

    /// Regression (review #10): remote `wait` RPC timeout scales with the
    /// requested wait duration (`WAIT_DEFAULT` = 30 s .. `WAIT_MAX` = 120 s)
    /// plus slack, never clipping at `forward::TIMEOUT` (30 s).
    #[test]
    fn remote_wait_timeout_exceeds_default_forward_timeout() {
        assert_eq!(wait_rpc_timeout(None), Duration::from_secs(45));
        assert!(wait_rpc_timeout(None) > forward::TIMEOUT);
        assert_eq!(wait_rpc_timeout(Some(45)), Duration::from_secs(60));
        assert_eq!(wait_rpc_timeout(Some(120)), Duration::from_secs(135));
        assert_eq!(wait_rpc_timeout(Some(999)), Duration::from_secs(135));
    }

    /// Regression (review #10, end-to-end): a remote `wait` with `timeout > 30 s`
    /// forwards cleanly over `theuth/rpc/1` with the extended per-call deadline.
    #[cfg(unix)]
    #[tokio::test]
    async fn remote_wait_longer_than_30s_forwards_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let remote_rt = Runtime::new(Default::default(), dir.path().join("remote"));
        let remote_jobs = Jobs::spawn(Jobs::new(
            remote_rt.clone(),
            Duration::from_millis(100),
            Duration::from_secs(60),
        ));
        let local_rt = Runtime::new(Default::default(), dir.path().join("local"));
        let local_jobs = Jobs::spawn(Jobs::new(
            local_rt.clone(),
            Duration::from_millis(100),
            Duration::from_secs(60),
        ));
        remote_jobs
            .ask(OpenOwnerTerminal {
                id: Some("slow".into()),
                program: Some(PathBuf::from("/bin/sh")),
                argv: Some(vec![
                    "-c".into(),
                    "sleep 1; echo SLOW_READY; sleep 20".into(),
                ]),
                cwd: Some(dir.path().to_path_buf()),
                cols: 80,
                rows: 24,
                name: None,
            })
            .await
            .unwrap();

        let mut module = jsonrpsee::RpcModule::new(remote_jobs.clone());
        module
            .register_async_method("terminal_wait", |params, ctx, _| async move {
                let (session, session_engine, mut args, _engine): (
                    SessionId,
                    Option<String>,
                    WaitArgs,
                    Option<String>,
                ) = params.parse()?;
                args.engine = None;
                ctx.ask(Wait {
                    session,
                    session_engine,
                    call_id: String::new(),
                    args,
                    activity: None,
                })
                .await
                .map_err(|e| rpc_core::failed(e.to_string()))
            })
            .unwrap();
        let methods: Methods = module.into();

        let nodes = crate::communication::mesh::loopback::nodes(&["local", "remote"]);
        let local_tp: Arc<dyn Transport> = nodes[0].clone();
        let remote_tp: Arc<dyn Transport> = nodes[1].clone();
        let serve_task = tokio::spawn(forward::serve(remote_rt.clone(), remote_tp, methods));
        local_jobs
            .tell(InstallTerminalMesh(AgentTerminalMesh::for_test(
                "local", local_tp,
            )))
            .await
            .unwrap();

        let s = SessionId::new();
        let waited = Tool::call(
            &WaitTool(local_jobs.clone()),
            WaitArgs {
                id: "remote:slow".into(),
                pattern: Some("SLOW_READY".into()),
                timeout: Some(60),
                engine: None,
            },
            test_cx(dir.path(), s),
        )
        .await
        .unwrap();
        assert!(!waited.is_error, "{}", waited.content);
        assert!(waited.content.contains("SLOW_READY"), "{}", waited.content);

        let _ = remote_jobs
            .ask(CloseOwnerTerminal {
                id: "slow".into(),
                origin: CancelOrigin::Shutdown,
                by_session: None,
            })
            .await;
        remote_rt.shutdown.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), serve_task).await;
    }
}
