use crate as update;
use agent::rpc_machines::owner_app;
use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, failed, owner, send};
use update::rpc_support::update_actor;

/// Settings RPC methods owned by this plugin.
#[rpc_core_macros::rpc_descriptors(owner = "update", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait UpdateSettingsApi {
    /// The self-updater's latest state: `null`, or the version that is on disk
    /// (`applied`) / available but not writable (39 §4.3).
    #[method(name = "update_status", with_extensions)]
    async fn update_status(&self) -> RpcResult<Option<update::UpdateReady>>;

    /// Check for a newer same-major release, verify and install it on disk, and
    /// restart a managed daemon (drain + exit 75) without waiting for the tick interval.
    #[method(name = "update_apply", with_extensions)]
    async fn update_apply(&self) -> RpcResult<update::UpdateApplyResult>;

    /// Current self-update settings (`channel` and `enabled`).
    #[method(name = "update_settings_get", with_extensions)]
    async fn update_settings_get(&self) -> RpcResult<update::UpdateSettings>;

    /// Persist `update.channel` to `config.yaml`, update the live actor's config,
    /// and trigger an immediate update check.
    #[method(name = "update_settings_set", with_extensions)]
    async fn update_settings_set(
        &self,
        channel: update::UpdateChannel,
    ) -> RpcResult<update::UpdateSettings>;

    /// Full remote-update status for this engine (`peer: null`) or a named mesh
    /// peer (forwarded over the mesh with a bounded ~5 s timeout). Unreachable or
    /// timed-out peers return `state: "unreachable"` with `can_update: false` and
    /// a `reason`, never an RPC error.
    #[method(name = "node_update_status", with_extensions)]
    async fn node_update_status(&self, peer: Option<String>)
    -> RpcResult<update::NodeUpdateStatus>;

    /// Remote-update status for this engine and every known mesh peer
    /// (unreachable peers included with `state: "unreachable"`).
    #[method(name = "node_update_status_all", with_extensions)]
    async fn node_update_status_all(&self) -> RpcResult<Vec<update::NodeUpdateStatus>>;
}

#[async_trait]
impl UpdateSettingsApiServer for Server {
    async fn update_status(&self, ext: &Extensions) -> RpcResult<Option<update::UpdateReady>> {
        owner(ext)?;
        send(&update_actor()?, update::Status).await
    }

    async fn update_apply(&self, ext: &Extensions) -> RpcResult<update::UpdateApplyResult> {
        // Refuse local internal MCP/ACP agents while still admitting direct
        // owner apps and mesh-forwarded owner calls (`RpcPeer::internal()` +
        // `Forwarded`, which `engine_call` already gated with `owner_app(ext, false)`).
        owner_app(ext, true)?;
        update::apply_now(&update_actor()?).await.map_err(failed)
    }

    async fn update_settings_get(&self, ext: &Extensions) -> RpcResult<update::UpdateSettings> {
        owner(ext)?;
        update::settings_get(&self.rt).await.map_err(failed)
    }

    async fn update_settings_set(
        &self,
        ext: &Extensions,
        channel: update::UpdateChannel,
    ) -> RpcResult<update::UpdateSettings> {
        owner(ext)?;
        update::settings_set(&self.rt, channel)
            .await
            .map_err(failed)
    }

    async fn node_update_status(
        &self,
        ext: &Extensions,
        peer: Option<String>,
    ) -> RpcResult<update::NodeUpdateStatus> {
        owner(ext)?;
        update::node_status::node_update_status(&update_actor()?, ext, peer)
            .await
            .map_err(failed)
    }

    async fn node_update_status_all(
        &self,
        ext: &Extensions,
    ) -> RpcResult<Vec<update::NodeUpdateStatus>> {
        owner(ext)?;
        update::node_status::node_update_status_all(&update_actor()?, ext)
            .await
            .map_err(failed)
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(UpdateSettingsApiServer::into_rpc(server), rpc_descriptors())
        .expect("update RPC descriptors")
}
