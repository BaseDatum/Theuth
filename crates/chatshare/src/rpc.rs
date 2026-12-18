//! `ChatShareApi` (251 §2): the owner's chat-share RPC. Params are positional JSON-RPC.

#![allow(clippy::too_many_arguments)] // `chat_share_create` takes the six positional params of §2.

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::types::ErrorObjectOwned;
use rpc_core::{NOT_RUNNING, Server, failed};
use runtime::SessionId;
use share::Expiry;
use share::engine::Consent;

use crate::engine::CreateReq;

use crate::model::{
    ChatShare, ChatShareCreated, ChatShareCreatedBy, ChatShareLink, ChatShareMode,
    ChatSharePresence,
};

/// The running engine; `NOT_RUNNING` before the plugin started.
fn engine() -> RpcResult<std::sync::Arc<crate::engine::Engine>> {
    crate::engine().ok_or_else(|| {
        ErrorObjectOwned::owned(NOT_RUNNING, "chat sharing is not running", None::<()>)
    })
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

/// The caller is the owner pressing a button in their own client: not internal (agent, MCP,
/// ACP, TUI, forwarded), not a guest, not closed. Answers the consent and its approval id.
fn press(ext: &Extensions) -> RpcResult<(Consent, String)> {
    let peer = rpc_core::owner(ext)?;
    if peer.is_internal() || peer.is_closed() {
        return Err(failed("owner human press required"));
    }
    let consent = Consent::of_press(ext).ok_or_else(|| failed("owner human press required"))?;
    let id = consent.approved_by().approval_id.clone();
    Ok((consent, id))
}

fn err(e: anyhow::Error) -> ErrorObjectOwned {
    failed(format!("{e:#}"))
}

#[async_trait]
impl ChatShareApiServer for Server {
    async fn chat_share_create(
        &self,
        ext: &Extensions,
        session: SessionId,
        mode: ChatShareMode,
        expiry: Option<Expiry>,
        key: Option<bool>,
        ceiling: Option<tools::Risk>,
        label: Option<String>,
    ) -> RpcResult<ChatShareCreated> {
        let (consent, approval_id) = press(ext)?;
        let req = CreateReq {
            session,
            mode,
            expiry,
            key,
            ceiling,
            label,
            created_by: ChatShareCreatedBy::Ui,
            call_id: None,
        };
        engine()?
            .create(req, Some(consent), approval_id)
            .await
            .map_err(err)
    }

    async fn chat_share_list(
        &self,
        session: Option<SessionId>,
        include_ended: Option<bool>,
    ) -> RpcResult<Vec<ChatShare>> {
        engine()?
            .list(session, include_ended.unwrap_or(false))
            .await
            .map_err(err)
    }

    async fn chat_share_revoke(&self, id: String) -> RpcResult<Vec<ChatShare>> {
        engine()?.revoke(&id).await.map_err(err)
    }

    async fn chat_share_link(&self, ext: &Extensions, id: String) -> RpcResult<ChatShareLink> {
        press(ext)?;
        let url = engine()?.link(&id).await.map_err(err)?;
        Ok(ChatShareLink { url })
    }

    async fn chat_share_rotate_key(
        &self,
        ext: &Extensions,
        id: String,
        key: bool,
    ) -> RpcResult<ChatShareCreated> {
        press(ext)?;
        engine()?.rotate_key(&id, key).await.map_err(err)
    }

    async fn chat_share_presence(
        &self,
        session: Option<SessionId>,
    ) -> RpcResult<Vec<ChatSharePresence>> {
        Ok(engine()?.presence_of(session))
    }
}

pub(crate) fn rpc_module(server: Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(ChatShareApiServer::into_rpc(server), rpc_descriptors())
        .expect("chatshare RPC descriptors")
}
