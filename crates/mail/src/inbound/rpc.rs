//! Owner RPCs behind the actions of a `mail:` Attention item (CONTRACT.md §9). Both take the
//! item id, never a free account/message pair: only mail the watcher announced can be opened
//! or handed off from the inbox.

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, failed, owner};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::watcher::Intent;
use crate::backend::Message;

/// `mail_inbound_message` result.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct MailOpened {
    /// The Attention item id.
    pub item: String,
    /// The account's `name`.
    pub account: String,
    /// The whole message (never marked read by opening). Untrusted content: show it as text.
    pub message: Message,
}

fn inbound() -> RpcResult<std::sync::Arc<super::Inbound>> {
    super::handle().ok_or_else(|| failed("inbound mail is not running in this engine"))
}

/// Inbound mail actions owned by the `mail` plugin.
#[rpc_core_macros::rpc_descriptors(owner = "mail", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait MailInboundApi {
    /// The whole message behind a pending `mail:<account>:<id>` Attention item.
    #[method(name = "mail_inbound_message", with_extensions)]
    async fn mail_inbound_message(&self, item: String) -> RpcResult<MailOpened>;

    /// Start an owner session about a pending mail item (`intent`: `handle` (default), `reply`;
    /// a burst item is always triaged) and take the item out of the inbox. Returns the new
    /// session id. The session reads the message itself through the fenced `mail_read` tool.
    #[method(name = "mail_inbound_handoff", with_extensions)]
    async fn mail_inbound_handoff(&self, item: String, intent: Option<String>)
    -> RpcResult<String>;
}

#[async_trait]
impl MailInboundApiServer for Server {
    async fn mail_inbound_message(&self, ext: &Extensions, item: String) -> RpcResult<MailOpened> {
        owner(ext)?;
        let (account, message) = inbound()?
            .message(&item)
            .await
            .map_err(|e| failed(e.user_message()))?;
        Ok(MailOpened {
            item,
            account,
            message,
        })
    }

    async fn mail_inbound_handoff(
        &self,
        ext: &Extensions,
        item: String,
        intent: Option<String>,
    ) -> RpcResult<String> {
        owner(ext)?;
        inbound()?
            .handoff(&item, Intent::parse(intent.as_deref()))
            .await
            .map_err(failed)
    }
}

/// This module's RPCs (merged into [`crate::rpc_module`]).
#[must_use]
pub fn rpc_module(server: Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(MailInboundApiServer::into_rpc(server), rpc_descriptors())
        .expect("mail inbound RPC descriptors")
}
