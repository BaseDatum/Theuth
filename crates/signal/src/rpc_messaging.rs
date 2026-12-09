use crate as signal;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, ask, failed};
use signal::{
    Allow, Link, LinkWatch, RemoveAllowed, SIGNAL_ACTOR, Signal, SignalOwner, SignalStatus, Status,
    Unlink,
};

/// Messaging RPC methods owned by this plugin.
#[rpc_core_macros::rpc_descriptors(owner = "signal", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait SignalMessagingApi {
    /// Start Signal linking (if not registered); returns the provisioning URL
    /// to render as a QR. `SignalEvent::LinkUrl`/`Linked` follow on the stream.
    #[method(name = "signal_link")]
    async fn signal_link(&self) -> RpcResult<String>;
    /// Renew (`watching: true`) or release (`watching: false`) the provisioning QR
    /// watcher lease (TTL 45 s). While held, expired provisioning sessions renew automatically.
    #[method(name = "signal_link_watch")]
    async fn signal_link_watch(&self, watching: bool) -> RpcResult<()>;
    /// Signal link/connection state, trust lists and phone threads.
    #[method(name = "signal_status")]
    async fn signal_status(&self) -> RpcResult<SignalStatus>;
    /// Add an E.164 to `signal.allowed` (live and in the config file).
    #[method(name = "signal_allow")]
    async fn signal_allow(&self, number: String) -> RpcResult<()>;
    /// Remove an E.164 from `signal.allowed`.
    #[method(name = "signal_remove_allowed")]
    async fn signal_remove_allowed(&self, number: String) -> RpcResult<()>;
    /// Set or change `signal.owner` live (and in the config file) without linking or unlinking.
    #[method(name = "signal_owner_set")]
    async fn signal_owner_set(&self, owner: String) -> RpcResult<SignalOwner>;
    /// Drop the Signal registration (`presage.db`) and return to linking; threads are kept.
    #[method(name = "signal_unlink")]
    async fn signal_unlink(&self) -> RpcResult<()>;
}

#[async_trait]
impl SignalMessagingApiServer for Server {
    async fn signal_link(&self) -> RpcResult<String> {
        ask::<Signal, _>(SIGNAL_ACTOR, Link).await
    }

    async fn signal_link_watch(&self, watching: bool) -> RpcResult<()> {
        ask::<Signal, _>(SIGNAL_ACTOR, LinkWatch { watching }).await
    }

    async fn signal_status(&self) -> RpcResult<SignalStatus> {
        ask::<Signal, _>(SIGNAL_ACTOR, Status).await
    }

    async fn signal_allow(&self, number: String) -> RpcResult<()> {
        ask::<Signal, _>(SIGNAL_ACTOR, Allow(number)).await
    }

    async fn signal_remove_allowed(&self, number: String) -> RpcResult<()> {
        ask::<Signal, _>(SIGNAL_ACTOR, RemoveAllowed(number)).await
    }

    async fn signal_owner_set(&self, owner: String) -> RpcResult<SignalOwner> {
        signal::set_owner(&self.rt, owner).await.map_err(failed)
    }

    async fn signal_unlink(&self) -> RpcResult<()> {
        ask::<Signal, _>(SIGNAL_ACTOR, Unlink).await
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(
        SignalMessagingApiServer::into_rpc(server),
        rpc_descriptors(),
    )
    .expect("signal RPC descriptors")
}
