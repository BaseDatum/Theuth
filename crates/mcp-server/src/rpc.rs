use crate as mcp_server;
use agent::rpc_forward as forward;
use agent::rpc_support::RpcServerExt;
use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::types::ErrorObjectOwned;
use rpc_core::{Server, ask, stub_err};
use runtime::SessionId;
use tools::git::SyncResult;
use tools::{
    AddRepo, AddServer, Gate, ListServers, Mcp, McpHomeAction, McpLogin, McpLogout, McpProgress,
    McpServer, McpTestResult, Progress, RemoveServer, RepoInfo, SetGate, SetMcpHome, StartServer,
    SyncMcp, TestServer,
};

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
