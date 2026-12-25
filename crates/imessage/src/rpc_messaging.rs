//! Messaging RPC methods and typed clients for the built-in iMessage channel.

use crate as imessage;
use imessage::{
    Allow, IMESSAGE_ACTOR, IMessage, IMessageOwner, IMessageStatus, Register, RemoveAllowed,
    SetBaaSigner, SignIn, SignOut, Status, SubmitTwoFa, Verify,
};
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, ask, failed};

/// Messaging RPC methods owned by the built-in `imessage` plugin.
#[rpc_core_macros::rpc_descriptors(
    owner = "imessage",
    descriptors = rpc_descriptors,
    audience = "owner"
)]
#[rpc(server, client)]
pub trait IMessageMessagingApi {
    /// iMessage connection state, masked Apple ID, doctor report, trust lists, and threads.
    #[method(name = "imessage_status")]
    async fn imessage_status(&self) -> RpcResult<IMessageStatus>;
    /// Trigger Apple ID sign-in via a native masked `SecretRequestCard`.
    #[method(name = "imessage_sign_in")]
    async fn imessage_sign_in(&self) -> RpcResult<()>;
    /// Trigger 6-digit trusted-device 2FA submission via a native masked `SecretRequestCard`.
    #[method(name = "imessage_submit_twofa")]
    async fn imessage_submit_twofa(&self) -> RpcResult<()>;
    /// Complete one-time SEP BAA device registration and connect to Apple APNs.
    #[method(name = "imessage_register")]
    async fn imessage_register(&self, handle: Option<String>) -> RpcResult<()>;
    /// Verify live IDS registration without loopback.
    #[method(name = "imessage_verify")]
    async fn imessage_verify(&self) -> RpcResult<String>;
    /// Sign out, wipe local runtime state, and delete all `imessage.*` secrets from the vault.
    #[method(name = "imessage_sign_out")]
    async fn imessage_sign_out(&self) -> RpcResult<()>;
    /// Set or change `imessage.owner` live (and in `config.yaml`) without signing out.
    #[method(name = "imessage_owner_set")]
    async fn imessage_owner_set(&self, owner: String) -> RpcResult<IMessageOwner>;
    /// Add an email or phone handle to `imessage.allowed` (live and in `config.yaml`).
    #[method(name = "imessage_allow")]
    async fn imessage_allow(&self, handle: String) -> RpcResult<()>;
    /// Remove an email or phone handle from `imessage.allowed`.
    #[method(name = "imessage_remove_allowed")]
    async fn imessage_remove_allowed(&self, handle: String) -> RpcResult<()>;
    /// Configure (or clear when empty) the SEP BAA signer URL or local command.
    #[method(name = "imessage_baa_signer_set")]
    async fn imessage_baa_signer_set(&self, signer: String) -> RpcResult<()>;
}

#[async_trait]
impl IMessageMessagingApiServer for Server {
    async fn imessage_status(&self) -> RpcResult<IMessageStatus> {
        ask::<IMessage, _>(IMESSAGE_ACTOR, Status).await
    }

    async fn imessage_sign_in(&self) -> RpcResult<()> {
        ask::<IMessage, _>(IMESSAGE_ACTOR, SignIn).await
    }

    async fn imessage_submit_twofa(&self) -> RpcResult<()> {
        ask::<IMessage, _>(IMESSAGE_ACTOR, SubmitTwoFa).await
    }

    async fn imessage_register(&self, handle: Option<String>) -> RpcResult<()> {
        ask::<IMessage, _>(IMESSAGE_ACTOR, Register(handle)).await
    }

    async fn imessage_verify(&self) -> RpcResult<String> {
        ask::<IMessage, _>(IMESSAGE_ACTOR, Verify).await
    }

    async fn imessage_sign_out(&self) -> RpcResult<()> {
        ask::<IMessage, _>(IMESSAGE_ACTOR, SignOut).await
    }

    async fn imessage_owner_set(&self, owner: String) -> RpcResult<IMessageOwner> {
        imessage::set_owner(&self.rt, owner).await.map_err(failed)
    }

    async fn imessage_allow(&self, handle: String) -> RpcResult<()> {
        ask::<IMessage, _>(IMESSAGE_ACTOR, Allow(handle)).await
    }

    async fn imessage_remove_allowed(&self, handle: String) -> RpcResult<()> {
        ask::<IMessage, _>(IMESSAGE_ACTOR, RemoveAllowed(handle)).await
    }

    async fn imessage_baa_signer_set(&self, signer: String) -> RpcResult<()> {
        ask::<IMessage, _>(IMESSAGE_ACTOR, SetBaaSigner(signer)).await
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(
        IMessageMessagingApiServer::into_rpc(server),
        rpc_descriptors(),
    )
    .expect("imessage RPC descriptors")
}
