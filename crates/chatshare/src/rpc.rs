//! `ChatShareApi` (251 §2): the owner's chat-share RPC. Params are positional JSON-RPC.

#![allow(clippy::too_many_arguments)] // `chat_share_create` takes the six positional params of §2.

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::types::ErrorObjectOwned;
use rpc_core::{NOT_RUNNING, Server};
use runtime::SessionId;
use share::Expiry;

use crate::model::{ChatShare, ChatShareCreated, ChatShareLink, ChatShareMode, ChatSharePresence};

fn not_running() -> ErrorObjectOwned {
    ErrorObjectOwned::owned(NOT_RUNNING, "chat sharing is not running", None::<()>)
}

/// Chat-share RPC methods owned by this plugin.
#[rpc_core_macros::rpc_descriptors(owner = "chatshare", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait ChatShareApi {
    /// Share a chat by link. Only the owner's own press: internal, agent, MCP, ACP and forwarded
    /// peers are refused. Answers the link and the key once.
    #[method(name = "chat_share_create", with_extensions)]
    async fn chat_share_create(
        &self,
        session: SessionId,
        mode: ChatShareMode,
        expiry: Option<Expiry>,
        key: Option<bool>,
        ceiling: Option<tools::Risk>,
        label: Option<String>,
    ) -> RpcResult<ChatShareCreated>;

    /// Chat shares, of one chat or all; ended ones only with `include_ended`.
    #[method(name = "chat_share_list")]
    async fn chat_share_list(
        &self,
        session: Option<SessionId>,
        include_ended: Option<bool>,
    ) -> RpcResult<Vec<ChatShare>>;

    /// End a share now, or every share of one chat with `session:<SessionId>`. Never gated.
    #[method(name = "chat_share_revoke")]
    async fn chat_share_revoke(&self, id: String) -> RpcResult<Vec<ChatShare>>;

    /// The guest link again (never the key). Owner's press only.
    #[method(name = "chat_share_link", with_extensions)]
    async fn chat_share_link(&self, id: String) -> RpcResult<ChatShareLink>;

    /// Mint a new key (or turn it off); drops every guest's grant and unlocks the share.
    #[method(name = "chat_share_rotate_key", with_extensions)]
    async fn chat_share_rotate_key(&self, id: String, key: bool) -> RpcResult<ChatShareCreated>;

    /// Who is viewing, per live share (of one chat or all).
    #[method(name = "chat_share_presence")]
    async fn chat_share_presence(
        &self,
        session: Option<SessionId>,
    ) -> RpcResult<Vec<ChatSharePresence>>;
}

#[async_trait]
impl ChatShareApiServer for Server {
    async fn chat_share_create(
        &self,
        _ext: &Extensions,
        _session: SessionId,
        _mode: ChatShareMode,
        _expiry: Option<Expiry>,
        _key: Option<bool>,
        _ceiling: Option<tools::Risk>,
        _label: Option<String>,
    ) -> RpcResult<ChatShareCreated> {
        Err(not_running())
    }

    async fn chat_share_list(
        &self,
        _session: Option<SessionId>,
        _include_ended: Option<bool>,
    ) -> RpcResult<Vec<ChatShare>> {
        Err(not_running())
    }

    async fn chat_share_revoke(&self, _id: String) -> RpcResult<Vec<ChatShare>> {
        Err(not_running())
    }

    async fn chat_share_link(&self, _ext: &Extensions, _id: String) -> RpcResult<ChatShareLink> {
        Err(not_running())
    }

    async fn chat_share_rotate_key(
        &self,
        _ext: &Extensions,
        _id: String,
        _key: bool,
    ) -> RpcResult<ChatShareCreated> {
        Err(not_running())
    }

    async fn chat_share_presence(
        &self,
        _session: Option<SessionId>,
    ) -> RpcResult<Vec<ChatSharePresence>> {
        Err(not_running())
    }
}

pub(crate) fn rpc_module(server: Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(ChatShareApiServer::into_rpc(server), rpc_descriptors())
        .expect("chatshare RPC descriptors")
}
