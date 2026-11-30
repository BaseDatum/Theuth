use crate as update;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{failed, send, Server};
use update::rpc_support::update_actor;

/// Settings RPC methods owned by this plugin.
#[rpc_core_macros::rpc_descriptors(owner = "update", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait UpdateSettingsApi {
    /// The self-updater's latest state: `null`, or the version that is on disk
    /// (`applied`) / available but not writable (39 §4.3).
    #[method(name = "update_status")]
    async fn update_status(&self) -> RpcResult<Option<update::UpdateReady>>;

    /// Check for a newer same-major release, verify and install it on disk, and
    /// restart a managed daemon (drain + exit 75) without waiting for the tick interval.
    #[method(name = "update_apply")]
    async fn update_apply(&self) -> RpcResult<update::UpdateApplyResult>;

    /// Current self-update settings (`channel` and `enabled`).
    #[method(name = "update_settings_get")]
    async fn update_settings_get(&self) -> RpcResult<update::UpdateSettings>;

    /// Persist `update.channel` to `config.yaml`, update the live actor's config,
    /// and trigger an immediate update check.
    #[method(name = "update_settings_set")]
    async fn update_settings_set(
        &self,
        channel: update::UpdateChannel,
    ) -> RpcResult<update::UpdateSettings>;
}

#[async_trait]
impl UpdateSettingsApiServer for Server {
    async fn update_status(&self) -> RpcResult<Option<update::UpdateReady>> {
        send(&update_actor()?, update::Status).await
    }

    async fn update_apply(&self) -> RpcResult<update::UpdateApplyResult> {
        update::apply_now(&update_actor()?).await.map_err(failed)
    }

    async fn update_settings_get(&self) -> RpcResult<update::UpdateSettings> {
        update::settings_get(&self.rt).await.map_err(failed)
    }

    async fn update_settings_set(
        &self,
        channel: update::UpdateChannel,
    ) -> RpcResult<update::UpdateSettings> {
        update::settings_set(&self.rt, channel)
            .await
            .map_err(failed)
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(UpdateSettingsApiServer::into_rpc(server), rpc_descriptors())
        .expect("update RPC descriptors")
}
