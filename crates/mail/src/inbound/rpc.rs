//! Deprecated owner RPCs from when inbound mail raised `mail:` Attention items (CONTRACT.md §10).
//! Kept in the wire schema so older clients still decode; both methods return an error because
//! inbound mail no longer raises Inbox items.

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, failed, owner};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::backend::Message;

const NO_INBOX_ITEMS: &str = "mail no longer raises Inbox items";

/// Deprecated: `mail_inbound_message` result (retained for wire compatibility).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct MailOpened {
    /// The Attention item id.
    pub item: String,
    /// The account's `name`.
    pub account: String,
    /// The whole message (never marked read by opening). Untrusted content: show it as text.
    pub message: Message,
}

/// Deprecated inbound mail item actions owned by the `mail` plugin (retained for wire compatibility).
#[rpc_core_macros::rpc_descriptors(owner = "mail", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait MailInboundApi {
    /// Deprecated: mail no longer raises Inbox items. Previously returned the full message behind
    /// a `mail:<account>:<id>` Attention item.
    #[method(name = "mail_inbound_message", with_extensions)]
    async fn mail_inbound_message(&self, item: String) -> RpcResult<MailOpened>;

    /// Deprecated: mail no longer raises Inbox items. Previously started an owner session about a
    /// pending mail Attention item.
    #[method(name = "mail_inbound_handoff", with_extensions)]
    async fn mail_inbound_handoff(&self, item: String, intent: Option<String>)
    -> RpcResult<String>;
}

#[async_trait]
impl MailInboundApiServer for Server {
    async fn mail_inbound_message(&self, ext: &Extensions, _item: String) -> RpcResult<MailOpened> {
        owner(ext)?;
        Err(failed(NO_INBOX_ITEMS))
    }

    async fn mail_inbound_handoff(
        &self,
        ext: &Extensions,
        _item: String,
        _intent: Option<String>,
    ) -> RpcResult<String> {
        owner(ext)?;
        Err(failed(NO_INBOX_ITEMS))
    }
}

/// This module's RPCs (merged into [`crate::rpc_module`]).
#[must_use]
pub fn rpc_module(server: Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(MailInboundApiServer::into_rpc(server), rpc_descriptors())
        .expect("mail inbound RPC descriptors")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn deprecated_inbound_rpcs_return_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(Default::default(), dir.path().to_path_buf());
        let server = rpc_core::Server::new(rt);
        let mut ext = Extensions::new();
        ext.insert(rpc_core::RpcPeer::internal());

        let err = server
            .mail_inbound_message(&ext, "mail:me:m1".into())
            .await
            .unwrap_err();
        assert!(err.message().contains(NO_INBOX_ITEMS), "{err:?}");

        let err = server
            .mail_inbound_handoff(&ext, "mail:me:m1".into(), Some("handle".into()))
            .await
            .unwrap_err();
        assert!(err.message().contains(NO_INBOX_ITEMS), "{err:?}");
    }
}
