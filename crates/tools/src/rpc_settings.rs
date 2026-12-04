use crate as tools;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, ask};
use tools::{
    ApprovalUxSettings, GetApprovalUxSettings, SetApprovalUxSettings, SetPtyIdle, ToolRegistry,
};

/// Settings RPC methods owned by this plugin.
#[rpc_core_macros::rpc_descriptors(owner = "tools", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait ToolsSettingsApi {
    /// Persist `tools.pty_idle_secs` (61 §1.6); `start` calls without `idle_secs` use it from then on. `0` = never.
    #[method(name = "set_pty_idle")]
    async fn set_pty_idle(&self, seconds: u64) -> RpcResult<()>;

    /// Live `tools.approval_ux` settings for explained and grouped approvals (design doc 239).
    #[method(name = "get_approval_ux_settings")]
    async fn get_approval_ux_settings(&self) -> RpcResult<ApprovalUxSettings>;

    /// Validate, persist `tools.approval_ux`, and apply live (design doc 239).
    #[method(name = "set_approval_ux_settings")]
    async fn set_approval_ux_settings(
        &self,
        settings: ApprovalUxSettings,
    ) -> RpcResult<ApprovalUxSettings>;
}

#[async_trait]
impl ToolsSettingsApiServer for Server {
    async fn set_pty_idle(&self, seconds: u64) -> RpcResult<()> {
        ask::<ToolRegistry, _>(tools::REGISTRY_ACTOR, SetPtyIdle { seconds }).await
    }

    async fn get_approval_ux_settings(&self) -> RpcResult<ApprovalUxSettings> {
        ask::<ToolRegistry, _>(tools::REGISTRY_ACTOR, GetApprovalUxSettings).await
    }

    async fn set_approval_ux_settings(
        &self,
        settings: ApprovalUxSettings,
    ) -> RpcResult<ApprovalUxSettings> {
        ask::<ToolRegistry, _>(
            tools::REGISTRY_ACTOR,
            SetApprovalUxSettings { settings },
        )
        .await
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(ToolsSettingsApiServer::into_rpc(server), rpc_descriptors())
        .expect("tools RPC descriptors")
}
