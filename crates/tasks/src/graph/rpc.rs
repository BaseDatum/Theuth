//! D15 JSON-RPC API for task execution graphs (`GraphsApi`):
//! - `graphs.list(for?)`
//! - `graphs.get(name, version?)`
//! - `graphs.approve(name)` (owner-only, human press)
//! - `graphs.discard(name)` (owner-only, human press)

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::types::ErrorObjectOwned;
use kameo::actor::ActorRef;
use rpc_core::{Server, UNAUTHORIZED, lookup, send};
use runtime::SessionId;
use uuid::Uuid;

use crate::graph::{
    ApproveGraph, DiscardGraph, GRAPHS_ACTOR, GetGraph, GraphDetail, GraphDiscardResult,
    GraphSummary, Graphs, ListGraphs,
};

fn graphs_actor() -> RpcResult<ActorRef<Graphs>> {
    lookup::<Graphs>(GRAPHS_ACTOR)
}

/// 219 §2.4: direct authenticated owner press (not guest, not internal, not closed,
/// not forwarded from another engine).
fn is_human_press(ext: &Extensions) -> bool {
    secrets::rpc::human_press(ext) && ext.get::<agent::rpc_forward::Forwarded>().is_none()
}

/// Raise a human-only approval card when `graphs.approve` / `graphs.discard` is called
/// from an internal or forwarded connection rather than a direct UI owner press.
async fn confirm_owner_press(action: &str, name: &str) -> RpcResult<()> {
    let req = tools::approval::RequestApproval {
        session: SessionId(Uuid::nil()),
        tool: action.to_owned(),
        args: serde_json::json!({ "name": name }),
        risk: tools::Risk::Destructive,
        call_id: None,
        always_ask: None,
        secret_reads: Vec::new(),
        root_session: None,
    };
    tools::ask_human_only(req).await.map_err(|e| {
        ErrorObjectOwned::owned(
            UNAUTHORIZED,
            format!("{action} for graph '{name}' requires human owner confirmation: {e:#}"),
            None::<()>,
        )
    })?;
    Ok(())
}

/// Owner JSON-RPC API for task execution graphs (243 D15).
#[rpc_core_macros::rpc_descriptors(
    owner = "tasks",
    descriptors = rpc_descriptors,
    audience = "owner"
)]
#[rpc(server, client)]
pub trait GraphsApi {
    /// List all execution graphs (built-ins, approved files, drafts, pending edits, broken files),
    /// optionally filtered by one `for` tag.
    #[method(name = "graphs.list")]
    async fn graphs_list(
        &self,
        #[argument(rename = "for")] for_tag: Option<String>,
    ) -> RpcResult<Vec<GraphSummary>>;

    /// Read one execution graph by name (current file/built-in view, or a specific approved `version`).
    #[method(name = "graphs.get")]
    async fn graphs_get(&self, name: String, version: Option<u32>) -> RpcResult<GraphDetail>;

    /// Approve the current file on disk for `name` (owner-only): writes `status: approved`,
    /// clears `proposed_by`, records a new replicated row in `graph_versions`, and closes
    /// any linked `Approve graph <name>` task.
    #[method(name = "graphs.approve", with_extensions)]
    async fn graphs_approve(&self, name: String) -> RpcResult<GraphDetail>;

    /// Discard a draft file or revert a pending edit on disk for `name` (owner-only),
    /// cancelling any linked `Approve graph <name>` task.
    #[method(name = "graphs.discard", with_extensions)]
    async fn graphs_discard(&self, name: String) -> RpcResult<GraphDiscardResult>;
}

#[async_trait]
impl GraphsApiServer for Server {
    async fn graphs_list(&self, for_tag: Option<String>) -> RpcResult<Vec<GraphSummary>> {
        send(&graphs_actor()?, ListGraphs { for_tag }).await
    }

    async fn graphs_get(&self, name: String, version: Option<u32>) -> RpcResult<GraphDetail> {
        send(&graphs_actor()?, GetGraph { name, version }).await
    }

    async fn graphs_approve(&self, ext: &Extensions, name: String) -> RpcResult<GraphDetail> {
        rpc_core::owner(ext)?;
        if !is_human_press(ext) {
            confirm_owner_press("graphs.approve", &name).await?;
        }
        let approved_by = rpc_core::Client::actor(ext);
        send(&graphs_actor()?, ApproveGraph { name, approved_by }).await
    }

    async fn graphs_discard(
        &self,
        ext: &Extensions,
        name: String,
    ) -> RpcResult<GraphDiscardResult> {
        rpc_core::owner(ext)?;
        if !is_human_press(ext) {
            confirm_owner_press("graphs.discard", &name).await?;
        }
        send(&graphs_actor()?, DiscardGraph { name }).await
    }
}

/// Assemble the `GraphsApi` RPC module with its descriptors.
pub fn rpc_module(server: Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(GraphsApiServer::into_rpc(server), rpc_descriptors())
        .expect("graphs RPC descriptors")
}
