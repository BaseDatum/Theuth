use crate as mcp_server;
use agent::rpc_forward as forward;
use agent::rpc_support::RpcServerExt;
use agent::{AGENT_ACTOR, Agents, DurableStore};
use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::types::ErrorObjectOwned;
use rpc_core::{Server, ask, stub_err};
use runtime::SessionId;
use serde::{Deserialize, Serialize};
use tools::git::SyncResult;
use tools::{
    AddRepo, AddServer, CheckMcpServerAdmitted, Gate, InvokeMcpApp, ListServers, Mcp, McpAppCsp,
    McpAppRateLimiter, McpAppReadResourceResult, McpHomeAction, McpLogin, McpLogout, McpProgress,
    McpServer, McpTestResult, Progress, REGISTRY_ACTOR, ReadAppResource, RemoveServer, RepoInfo,
    ResolveAppTool, SetGate, SetMcpHome, StartServer, SyncMcp, TestServer, ToolRegistry,
};

/// Design 246: full MCP App view snapshot returned by `mcp_app_get_view`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpAppView {
    /// Connected MCP server that produced this view.
    pub server: String,
    /// Remote MCP tool name.
    pub remote_tool: String,
    /// Validated `ui://` resource URI.
    pub resource_uri: String,
    /// Decoded UTF-8 HTML5 document for the sandboxed iframe.
    pub html: String,
    /// Lowercase hex SHA-256 of `html`.
    pub html_sha256: String,
    /// Effective validated CSP allowlists (empty when `strict_offline` is enabled).
    pub csp: McpAppCsp,
    /// All unique validated external domains declared by the view (for the hover domain indicator).
    pub declared_domains: Vec<String>,
    /// True when Settings › MCP "strict offline" stripped external CSP domains.
    pub strict_offline: bool,
    /// Optional `_meta.ui.prefersBorder` hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefers_border: Option<bool>,
    /// Serialized `CallToolResult.content` array (vault-redacted).
    pub content: serde_json::Value,
    /// Optional `CallToolResult.structuredContent` (vault-redacted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<serde_json::Value>,
    /// Optional `CallToolResult._meta` (vault-redacted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<serde_json::Value>,
    /// `CallToolResult.isError` flag.
    pub is_error: bool,
}

/// Design 246: SEP-1865 `CallToolResult` returned by `mcp_app_call_tool` (vault-redacted).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpAppToolCallResult {
    /// Serialized `CallToolResult.content` array.
    pub content: serde_json::Value,
    /// Optional `CallToolResult.structuredContent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<serde_json::Value>,
    /// Optional `CallToolResult._meta`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "_meta")]
    pub meta: Option<serde_json::Value>,
    /// `CallToolResult.isError` flag.
    pub is_error: bool,
}

/// Design 246 Q1: wire response for `mcp_apps_strict_offline_get` / `mcp_apps_strict_offline_set`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct McpAppsStrictOfflineResponse {
    /// When `true`, declared external `_meta.ui.csp` domains are stripped from MCP App views.
    pub strict_offline: bool,
}

fn app_err(msg: impl Into<String>) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(-32000, msg.into(), None::<()>)
}

fn collect_declared_domains(csp: &McpAppCsp) -> Vec<String> {
    let mut out = Vec::new();
    for d in csp
        .connect_domains
        .iter()
        .chain(&csp.resource_domains)
        .chain(&csp.frame_domains)
        .chain(&csp.base_uri_domains)
    {
        if !out.contains(d) {
            out.push(d.clone());
        }
    }
    out
}

#[rpc_core_macros::rpc_descriptors(owner = "mcp-server", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait McpApi {
    /// MCP servers, their tools, and their `mcp/config.yaml` risk lines; with
    /// a session, which tools it hid (`set_mcp_hidden`), answered by its owner.
    #[method(name = "list_mcp", with_extensions)]
    async fn list_mcp(&self, session: Option<SessionId>) -> RpcResult<Vec<McpServer>>;
    /// MCP connection progress snapshot (`McpProgress`), for a UI attaching after startup.
    #[method(name = "mcp_status")]
    async fn mcp_status(&self) -> RpcResult<McpProgress>;
    /// Start one server this engine runs and wait for it to connect and
    /// register its tools (a failed one is retried now). Err with the connect
    /// error, or why it does not run here (`off`: turn it on with
    /// `set_mcp_gate(server, null, null)` first). Writes nothing.
    #[method(name = "mcp_start")]
    async fn mcp_start(&self, server: String) -> RpcResult<()>;
    /// Set (or clear with `None`) a server or tool risk line
    /// (`read_only | mutating | destructive | off`); persists to `mcp/config.yaml`.
    #[method(name = "set_mcp_gate")]
    async fn set_mcp_gate(
        &self,
        server: String,
        tool: Option<String>,
        gate: Option<Gate>,
    ) -> RpcResult<()>;
    /// 187: where a server runs — `run_everywhere`, `only_home`, `move_here`,
    /// `off_here`, `on_here` (this engine); persists to `mcp/homes.yaml`, which replicates.
    #[method(name = "set_mcp_home")]
    async fn set_mcp_home(&self, server: String, action: McpHomeAction) -> RpcResult<()>;
    /// Write `mcp/<name>.json` and connect; returns the server with its tools.
    #[method(name = "add_mcp_server")]
    async fn add_mcp_server(&self, name: String, entry: serde_json::Value) -> RpcResult<McpServer>;
    /// Probe a candidate MCP server entry without writing any file or registering tools.
    #[method(name = "test_mcp_server")]
    async fn test_mcp_server(
        &self,
        name: String,
        entry: serde_json::Value,
    ) -> RpcResult<McpTestResult>;
    /// Remove (or disable) an MCP server entry.
    #[method(name = "remove_mcp_server")]
    async fn remove_mcp_server(&self, name: String) -> RpcResult<()>;
    /// Clone a repo into `mcp/repos/<name>`.
    #[method(name = "add_mcp_repo")]
    async fn add_mcp_repo(&self, url: String, name: Option<String>) -> RpcResult<RepoInfo>;
    /// `git pull` every MCP repo, restarting servers whose repo changed.
    #[method(name = "sync_mcp")]
    async fn sync_mcp(&self) -> RpcResult<Vec<SyncResult>>;
    /// Start an MCP server login; returns the URL to open. The server reconnects on success (`McpProgress`).
    #[method(name = "mcp_login")]
    async fn mcp_login(&self, server: String) -> RpcResult<String>;
    /// Forget an MCP server login and restart it.
    #[method(name = "mcp_logout")]
    async fn mcp_logout(&self, server: String) -> RpcResult<()>;
    /// 158 §12.6 (W5): the MCP server's config, whether it is listening, URL and token.
    #[method(name = "mcp_server_get")]
    async fn mcp_server_get(&self) -> RpcResult<mcp_server::McpServerStatus>;
    /// 158 §12.2 (W5): persist `mcp_server` and bind or drop the listener live.
    #[method(name = "mcp_server_set")]
    async fn mcp_server_set(
        &self,
        config: mcp_server::McpServerConfig,
    ) -> RpcResult<mcp_server::McpServerStatus>;
    /// 158 §12.2 (W5): a fresh token into the vault; every open MCP session ends.
    #[method(name = "mcp_server_rotate_token")]
    async fn mcp_server_rotate_token(&self) -> RpcResult<()>;
    /// 158 §12.5 (W5): the last `limit` audit lines, newest first.
    #[method(name = "mcp_server_audit")]
    async fn mcp_server_audit(&self, limit: u32) -> RpcResult<Vec<mcp_server::AuditLine>>;
    /// 158 §12.3 (W5): one catalogue tool call for the `t mcp` stdio bridge, run in the engine
    /// with the vault's redaction and an audit line `transport: stdio`; `client` is the MCP
    /// `clientInfo.name`. Unknown tool / bad arguments → invalid params.
    #[method(name = "mcp_server_call")]
    async fn mcp_server_call(
        &self,
        tool: String,
        args: serde_json::Value,
        client: String,
    ) -> RpcResult<mcp_server::McpCallResult>;
    /// 237: status of this engine's public edge MCP exposure.
    #[method(name = "mcp_edge_status")]
    async fn mcp_edge_status(&self) -> RpcResult<mcp_server::McpEdgeStatus>;
    /// 237: expose theuth's MCP server over the public share edge (`expiry` defaults to `8h`);
    /// owner human press only. Returns the status and the newly minted bearer token once.
    #[method(name = "mcp_edge_enable", with_extensions)]
    async fn mcp_edge_enable(
        &self,
        expiry: Option<share::Expiry>,
        name: Option<String>,
    ) -> RpcResult<mcp_server::McpEdgeEnabled>;
    /// 237: stop this engine's edge MCP share and delete its bearer token. Never gated.
    #[method(name = "mcp_edge_disable")]
    async fn mcp_edge_disable(&self) -> RpcResult<mcp_server::McpEdgeStatus>;
    /// 237: mint a new edge MCP bearer token and drop all open remote sessions; owner human press
    /// only. Errors if edge MCP is not enabled.
    #[method(name = "mcp_edge_rotate_token", with_extensions)]
    async fn mcp_edge_rotate_token(&self) -> RpcResult<mcp_server::McpEdgeToken>;
    /// 237: reveal the active edge MCP bearer token; owner human press only. Errors if edge MCP
    /// is not enabled.
    #[method(name = "mcp_edge_reveal_token", with_extensions)]
    async fn mcp_edge_reveal_token(&self) -> RpcResult<mcp_server::McpEdgeToken>;
    /// Design 246: load the cached HTML, CSP, and tool result snapshot for one MCP App call.
    #[method(name = "mcp_app_get_view", with_extensions)]
    async fn mcp_app_get_view(
        &self,
        session: SessionId,
        call_id: String,
    ) -> RpcResult<McpAppView>;
    /// Design 246: proxy an MCP App view's `tools/call` to the bound MCP server through
    /// `ToolRegistry`'s full risk/policy/approval pipeline with same-server binding,
    /// secret rejection, and rate limiting.
    #[method(name = "mcp_app_call_tool", with_extensions)]
    async fn mcp_app_call_tool(
        &self,
        session: SessionId,
        call_id: String,
        name: String,
        arguments: serde_json::Value,
    ) -> RpcResult<McpAppToolCallResult>;
    /// Design 246: proxy an MCP App view's `resources/read` to the bound MCP server
    /// under `Risk::ReadOnly` policy, 5 MiB cap, and vault redaction.
    #[method(name = "mcp_app_read_resource", with_extensions)]
    async fn mcp_app_read_resource(
        &self,
        session: SessionId,
        call_id: String,
        uri: String,
    ) -> RpcResult<McpAppReadResourceResult>;
    /// Design 246 Q1: read the owner-wide MCP Apps "strict offline" toggle (default `false`).
    #[method(name = "mcp_apps_strict_offline_get")]
    async fn mcp_apps_strict_offline_get(&self) -> RpcResult<McpAppsStrictOfflineResponse>;
    /// Design 246 Q1: update the owner-wide MCP Apps "strict offline" toggle.
    #[method(name = "mcp_apps_strict_offline_set")]
    async fn mcp_apps_strict_offline_set(
        &self,
        strict_offline: bool,
    ) -> RpcResult<McpAppsStrictOfflineResponse>;
}

fn edge_owner_press(ext: &Extensions) -> RpcResult<share::receiver::OwnerPress> {
    rpc_core::owner(ext)?;
    if ext.get::<forward::Forwarded>().is_some() {
        return Err(rpc_core::failed("owner human press required"));
    }
    let via = ext
        .get::<rpc_core::Client>()
        .map(|c| c.0)
        .unwrap_or("settings");
    share::receiver::OwnerPress::from_rpc(ext, via).map_err(rpc_core::failed)
}

#[async_trait]
impl McpApiServer for Server {
    async fn list_mcp(
        &self,
        ext: &Extensions,
        session: Option<SessionId>,
    ) -> RpcResult<Vec<McpServer>> {
        self.authorize_opt_fwd(ext, session).await?;
        // The hides live in the owner's registry (`set_mcp_hidden` runs there):
        // read them there too, or a chat owned elsewhere reads back this
        // engine's (empty) set. Owner offline → `-32010`, never local state.
        if let Some(s) = session
            && let Some(r) = forward::route(ext, s, "list_mcp", (session,)).await?
        {
            return Ok(r);
        }
        ask::<Mcp, _>(tools::MCP_ACTOR, ListServers { session }).await
    }

    async fn mcp_status(&self) -> RpcResult<McpProgress> {
        ask::<Mcp, _>(tools::MCP_ACTOR, Progress).await
    }

    async fn mcp_start(&self, server: String) -> RpcResult<()> {
        ask::<Mcp, _>(tools::MCP_ACTOR, StartServer { name: server }).await
    }

    async fn set_mcp_gate(
        &self,
        server: String,
        tool: Option<String>,
        gate: Option<Gate>,
    ) -> RpcResult<()> {
        ask::<Mcp, _>(tools::MCP_ACTOR, SetGate { server, tool, gate }).await
    }

    async fn set_mcp_home(&self, server: String, action: McpHomeAction) -> RpcResult<()> {
        ask::<Mcp, _>(tools::MCP_ACTOR, SetMcpHome { server, action }).await
    }

    async fn add_mcp_server(&self, name: String, entry: serde_json::Value) -> RpcResult<McpServer> {
        ask::<Mcp, _>(tools::MCP_ACTOR, AddServer { name, entry }).await
    }

    async fn test_mcp_server(
        &self,
        name: String,
        entry: serde_json::Value,
    ) -> RpcResult<McpTestResult> {
        ask::<Mcp, _>(tools::MCP_ACTOR, TestServer { name, entry }).await
    }

    async fn remove_mcp_server(&self, name: String) -> RpcResult<()> {
        ask::<Mcp, _>(tools::MCP_ACTOR, RemoveServer { name }).await
    }

    async fn add_mcp_repo(&self, url: String, name: Option<String>) -> RpcResult<RepoInfo> {
        ask::<Mcp, _>(tools::MCP_ACTOR, AddRepo { url, name }).await
    }

    async fn sync_mcp(&self) -> RpcResult<Vec<SyncResult>> {
        ask::<Mcp, _>(tools::MCP_ACTOR, SyncMcp).await
    }

    async fn mcp_login(&self, server: String) -> RpcResult<String> {
        ask::<Mcp, _>(tools::MCP_ACTOR, McpLogin { server }).await
    }

    async fn mcp_logout(&self, server: String) -> RpcResult<()> {
        ask::<Mcp, _>(tools::MCP_ACTOR, McpLogout { server }).await
    }

    async fn mcp_server_get(&self) -> RpcResult<mcp_server::McpServerStatus> {
        mcp_server::status(&self.rt).await.map_err(stub_err)
    }

    async fn mcp_server_set(
        &self,
        config: mcp_server::McpServerConfig,
    ) -> RpcResult<mcp_server::McpServerStatus> {
        mcp_server::set(&self.rt, config).await.map_err(stub_err)
    }

    async fn mcp_server_rotate_token(&self) -> RpcResult<()> {
        mcp_server::rotate_token(&self.rt).await.map_err(stub_err)
    }

    async fn mcp_server_audit(&self, limit: u32) -> RpcResult<Vec<mcp_server::AuditLine>> {
        mcp_server::audit_tail(&self.rt, limit)
            .await
            .map_err(stub_err)
    }

    async fn mcp_server_call(
        &self,
        tool: String,
        args: serde_json::Value,
        client: String,
    ) -> RpcResult<mcp_server::McpCallResult> {
        mcp_server::call(&self.rt, tool, args, client)
            .await
            .map_err(|e| {
                ErrorObjectOwned::owned(
                    jsonrpsee::types::error::INVALID_PARAMS_CODE,
                    format!("{e:#}"),
                    None::<()>,
                )
            })
    }

    async fn mcp_edge_status(&self) -> RpcResult<mcp_server::McpEdgeStatus> {
        Ok(mcp_server::edge::status(&self.rt).await)
    }

    async fn mcp_edge_enable(
        &self,
        ext: &Extensions,
        expiry: Option<share::Expiry>,
        name: Option<String>,
    ) -> RpcResult<mcp_server::McpEdgeEnabled> {
        let press = edge_owner_press(ext)?;
        mcp_server::edge::enable(&self.rt, press, expiry, name)
            .await
            .map_err(stub_err)
    }

    async fn mcp_edge_disable(&self) -> RpcResult<mcp_server::McpEdgeStatus> {
        mcp_server::edge::disable(&self.rt).await.map_err(stub_err)
    }

    async fn mcp_edge_rotate_token(&self, ext: &Extensions) -> RpcResult<mcp_server::McpEdgeToken> {
        let press = edge_owner_press(ext)?;
        mcp_server::edge::rotate_token(&self.rt, press)
            .await
            .map_err(stub_err)
    }

    async fn mcp_edge_reveal_token(&self, ext: &Extensions) -> RpcResult<mcp_server::McpEdgeToken> {
        let press = edge_owner_press(ext)?;
        mcp_server::edge::reveal_token(&self.rt, press)
            .await
            .map_err(stub_err)
    }

    async fn mcp_app_get_view(
        &self,
        ext: &Extensions,
        session: SessionId,
        call_id: String,
    ) -> RpcResult<McpAppView> {
        self.authorize_opt_fwd(ext, Some(session)).await?;
        if let Some(r) =
            forward::route(ext, session, "mcp_app_get_view", (session, call_id.clone())).await?
        {
            return Ok(r);
        }
        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        let Some(row) = store
            .get_mcp_app_view(session, &call_id)
            .await
            .map_err(stub_err)?
        else {
            return Err(app_err(format!(
                "MCP App view not found for call {call_id}"
            )));
        };
        let html = agent::store::mcp_apps::read_app_html(&self.rt.data_dir, &row.html_sha256)
            .map_err(|e| app_err(format!("MCP App HTML unavailable: {e}")))?;
        let parsed_csp = row.csp();
        let declared_domains = collect_declared_domains(&parsed_csp);
        let strict_offline = store.mcp_apps_strict_offline().await.unwrap_or(false);
        let csp = if strict_offline {
            McpAppCsp::default()
        } else {
            parsed_csp
        };
        let content =
            serde_json::from_str(&row.content_json).unwrap_or_else(|_| serde_json::json!([]));
        let structured_content = row
            .structured_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        let meta = row
            .meta_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        Ok(McpAppView {
            server: row.server,
            remote_tool: row.remote_tool,
            resource_uri: row.resource_uri,
            html,
            html_sha256: row.html_sha256,
            csp,
            declared_domains,
            strict_offline,
            prefers_border: row.prefers_border.map(|v| v != 0),
            content,
            structured_content,
            meta,
            is_error: row.is_error != 0,
        })
    }

    async fn mcp_app_call_tool(
        &self,
        ext: &Extensions,
        session: SessionId,
        call_id: String,
        name: String,
        arguments: serde_json::Value,
    ) -> RpcResult<McpAppToolCallResult> {
        self.authorize_opt_fwd(ext, Some(session)).await?;
        if let Some(r) = forward::route(
            ext,
            session,
            "mcp_app_call_tool",
            (session, call_id.clone(), name.clone(), arguments.clone()),
        )
        .await?
        {
            return Ok(r);
        }
        // Strictly bind `server` from `mcp_app_views(session, call_id)` — never from the caller.
        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        let Some(row) = store
            .get_mcp_app_view(session, &call_id)
            .await
            .map_err(stub_err)?
        else {
            return Err(app_err(format!(
                "MCP App view not found for call {call_id}"
            )));
        };
        let server = row.server;

        if tools::mcp_app_contains_secret_placeholder(&arguments) {
            return Err(app_err(
                "denied: MCP App arguments may not contain secret or env_file placeholders",
            ));
        }

        let _permit = McpAppRateLimiter::global()
            .try_acquire_call(session, &call_id)
            .map_err(app_err)?;

        let registered = ask::<Mcp, _>(
            tools::MCP_ACTOR,
            ResolveAppTool {
                server: server.clone(),
                remote_tool: name,
            },
        )
        .await?;

        let invoke_call_id = format!("mcp-app:{}", uuid::Uuid::new_v4());
        let out = ask::<ToolRegistry, _>(
            REGISTRY_ACTOR,
            InvokeMcpApp {
                session,
                call_id: invoke_call_id.clone(),
                view_call_id: call_id,
                server,
                name: registered,
                args: arguments,
            },
        )
        .await?;

        if let Some(mut cap) = tools::take_mcp_app_capture(session, &invoke_call_id) {
            tools::secrets::redact_value(&mut cap.content);
            if let Some(s) = cap.structured_content.as_mut() {
                tools::secrets::redact_value(s);
            }
            if let Some(m) = cap.meta.as_mut() {
                tools::secrets::redact_value(m);
            }
            return Ok(McpAppToolCallResult {
                content: cap.content,
                structured_content: cap.structured_content,
                meta: cap.meta,
                is_error: cap.is_error,
            });
        }

        // No capture means ToolRegistry refused before remote execution (denied/rate-limited/etc.).
        Err(app_err(out.content))
    }

    async fn mcp_app_read_resource(
        &self,
        ext: &Extensions,
        session: SessionId,
        call_id: String,
        uri: String,
    ) -> RpcResult<McpAppReadResourceResult> {
        self.authorize_opt_fwd(ext, Some(session)).await?;
        if let Some(r) = forward::route(
            ext,
            session,
            "mcp_app_read_resource",
            (session, call_id.clone(), uri.clone()),
        )
        .await?
        {
            return Ok(r);
        }
        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        let Some(row) = store
            .get_mcp_app_view(session, &call_id)
            .await
            .map_err(stub_err)?
        else {
            return Err(app_err(format!(
                "MCP App view not found for call {call_id}"
            )));
        };
        let server = row.server;

        ask::<ToolRegistry, _>(
            REGISTRY_ACTOR,
            CheckMcpServerAdmitted {
                session,
                server: server.clone(),
            },
        )
        .await?;

        ask::<Mcp, _>(
            tools::MCP_ACTOR,
            ReadAppResource {
                server,
                session,
                uri,
            },
        )
        .await
    }

    async fn mcp_apps_strict_offline_get(&self) -> RpcResult<McpAppsStrictOfflineResponse> {
        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        let strict_offline = store.mcp_apps_strict_offline().await.map_err(stub_err)?;
        Ok(McpAppsStrictOfflineResponse { strict_offline })
    }

    async fn mcp_apps_strict_offline_set(
        &self,
        strict_offline: bool,
    ) -> RpcResult<McpAppsStrictOfflineResponse> {
        let store = ask::<Agents, _>(AGENT_ACTOR, DurableStore).await?;
        let strict_offline = store
            .set_mcp_apps_strict_offline(strict_offline)
            .await
            .map_err(stub_err)?;
        Ok(McpAppsStrictOfflineResponse { strict_offline })
    }
}

/// Build this domain's RPC module.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(McpApiServer::into_rpc(server), rpc_descriptors())
        .expect("mcp-server RPC descriptors")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_owner_press_admits_owner_and_refuses_agent_guest_and_forwarded() {
        let (owner, _g1) = rpc_core::RpcPeer::open();
        let mut ext = Extensions::new();
        ext.insert(owner);
        assert!(edge_owner_press(&ext).is_ok());

        // Forwarded peer is refused even if paired with an owner peer.
        let mut fwd = Extensions::new();
        let (owner2, _g2) = rpc_core::RpcPeer::open();
        fwd.insert(owner2);
        fwd.insert(forward::Forwarded(replica::PeerId("peer-a".into())));
        assert!(edge_owner_press(&fwd).is_err());

        // Internal (agent/MCP/ACP) peer is refused.
        let mut agent = Extensions::new();
        agent.insert(rpc_core::RpcPeer::internal());
        assert!(edge_owner_press(&agent).is_err());

        // Share guest is refused.
        let (guest, _g3) = rpc_core::RpcPeer::open_guest([1; 32], [2; 32]);
        let mut g_ext = Extensions::new();
        g_ext.insert(guest);
        assert!(edge_owner_press(&g_ext).is_err());

        // Unauthenticated is refused.
        assert!(edge_owner_press(&Extensions::new()).is_err());
    }
}
