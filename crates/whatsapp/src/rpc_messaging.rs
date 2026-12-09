//! Messaging RPC methods and typed clients for WhatsApp.

use crate as whatsapp;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, ask, failed};
use whatsapp::{
    Allow, Link, LinkWatch, RemoveAllowed, Status, Unlink, WHATSAPP_ACTOR, WhatsApp, WhatsAppOwner,
    WhatsAppStatus,
};

/// Messaging RPC methods owned by this plugin.
#[rpc_core_macros::rpc_descriptors(
    owner = "whatsapp",
    descriptors = rpc_descriptors,
    audience = "owner"
)]
#[rpc(server, client)]
pub trait WhatsAppMessagingApi {
    /// Start WhatsApp linking (if not registered); returns the QR payload
    /// to render as a QR. `WhatsAppEvent::LinkUrl`/`Linked` follow on the stream.
    #[method(name = "whatsapp_link")]
    async fn whatsapp_link(&self) -> RpcResult<String>;
    /// Renew (`watching: true`) or release (`watching: false`) the pairing QR
    /// watcher lease (TTL 45 s). While held, expired QR sessions renew automatically.
    #[method(name = "whatsapp_link_watch")]
    async fn whatsapp_link_watch(&self, watching: bool) -> RpcResult<()>;
    /// WhatsApp link/connection state, trust lists and phone threads.
    #[method(name = "whatsapp_status")]
    async fn whatsapp_status(&self) -> RpcResult<WhatsAppStatus>;
    /// Add an E.164 to `whatsapp.allowed` (live and in the config file).
    #[method(name = "whatsapp_allow")]
    async fn whatsapp_allow(&self, number: String) -> RpcResult<()>;
    /// Remove an E.164 from `whatsapp.allowed`.
    #[method(name = "whatsapp_remove_allowed")]
    async fn whatsapp_remove_allowed(&self, number: String) -> RpcResult<()>;
    /// Set or change `whatsapp.owner` live (and in the config file) without linking or unlinking.
    #[method(name = "whatsapp_owner_set")]
    async fn whatsapp_owner_set(&self, owner: String) -> RpcResult<WhatsAppOwner>;
    /// Drop the WhatsApp registration (`wa.db`) and return to linking; threads are kept.
    #[method(name = "whatsapp_unlink")]
    async fn whatsapp_unlink(&self) -> RpcResult<()>;
}

#[async_trait]
impl WhatsAppMessagingApiServer for Server {
    async fn whatsapp_link(&self) -> RpcResult<String> {
        ask::<WhatsApp, _>(WHATSAPP_ACTOR, Link).await
    }

    async fn whatsapp_link_watch(&self, watching: bool) -> RpcResult<()> {
        ask::<WhatsApp, _>(WHATSAPP_ACTOR, LinkWatch { watching }).await
    }

    async fn whatsapp_status(&self) -> RpcResult<WhatsAppStatus> {
        ask::<WhatsApp, _>(WHATSAPP_ACTOR, Status).await
    }

    async fn whatsapp_allow(&self, number: String) -> RpcResult<()> {
        ask::<WhatsApp, _>(WHATSAPP_ACTOR, Allow(number)).await
    }

    async fn whatsapp_remove_allowed(&self, number: String) -> RpcResult<()> {
        ask::<WhatsApp, _>(WHATSAPP_ACTOR, RemoveAllowed(number)).await
    }

    async fn whatsapp_owner_set(&self, owner: String) -> RpcResult<WhatsAppOwner> {
        whatsapp::set_owner(&self.rt, owner).await.map_err(failed)
    }

    async fn whatsapp_unlink(&self) -> RpcResult<()> {
        ask::<WhatsApp, _>(WHATSAPP_ACTOR, Unlink).await
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(
        WhatsAppMessagingApiServer::into_rpc(server),
        rpc_descriptors(),
    )
    .expect("whatsapp RPC descriptors")
}
