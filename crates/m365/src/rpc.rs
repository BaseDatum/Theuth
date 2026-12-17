//! The m365 RPC methods (CONTRACT.md §4): the desktop's answer to an `m365.token-request`, and
//! the sign-in item's "Show sign-in window" action.
//! Owner connections only. The answer's token goes to the waiting [`crate::host`] request and
//! nowhere else; it is never logged.

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, owner};

use crate::wire::{M365TokenAnswer, M365TokenRequestId};

/// Microsoft 365 RPC methods owned by the `m365` plugin.
#[rpc_core_macros::rpc_descriptors(owner = "m365", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait M365Api {
    /// The desktop's answer to an `m365.token-request` event: `{kind: "claimed", client}` binds
    /// the request to this connection (the first claim wins, later ones answer `false`);
    /// `{kind: "token", token, expires_at_ms, origin}` or `{kind: "failed", error, message}`
    /// resolves it (from the claimer, or from anyone while unclaimed). `true` while the request
    /// was pending and the answer was taken. Owner connections only.
    #[method(name = "m365_token_answer", with_extensions)]
    async fn m365_token_answer(
        &self,
        id: M365TokenRequestId,
        answer: M365TokenAnswer,
    ) -> RpcResult<bool>;
    /// The "Show sign-in window" action of the "Sign in to Microsoft 365" Attention item:
    /// publishes `m365.signin-show` for `machine` (the desktop raises and focuses its sign-in
    /// window). Always `true`. Owner connections only.
    #[method(name = "m365_signin_show", with_extensions)]
    async fn m365_signin_show(&self, machine: Option<String>) -> RpcResult<bool>;
}

#[async_trait]
impl M365ApiServer for Server {
    async fn m365_token_answer(
        &self,
        ext: &Extensions,
        id: M365TokenRequestId,
        answer: M365TokenAnswer,
    ) -> RpcResult<bool> {
        let peer = owner(ext)?;
        let by = format!("conn:{}", peer.id());
        Ok(crate::host::answer(&self.rt, id, answer, &by))
    }

    async fn m365_signin_show(&self, ext: &Extensions, machine: Option<String>) -> RpcResult<bool> {
        owner(ext)?;
        tracing::info!(target: "m365", machine = machine.as_deref().unwrap_or("any"), "owner asked to show the sign-in window");
        self.rt
            .publish(crate::wire::M365SigninShow { machine })
            .await;
        Ok(true)
    }
}

/// Build this plugin's RPC module.
#[must_use]
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(M365ApiServer::into_rpc(server), rpc_descriptors())
        .expect("m365 RPC descriptors")
}
