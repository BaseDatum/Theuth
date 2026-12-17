//! Share a chat by link (design doc 251): an owner shares one chat in observe or interact mode;
//! guests open `https://chat.<name>.<domain>/c/#<token>` with no account, enter the key if one is
//! set, and see the chat live through a five-frame socket. Transport is the share edge's
//! `Source::Chat` mount (`share::chat`).
//!
//! Public surface:
//! - [`ChatSharePlugin`] (registration), [`rpc_module`] (`ChatShareApi`), [`declare_wire`]
//! - events [`model::ChatShareChanged`] (`chatshare.changed`), [`model::ChatSharePresence`]
//!   (`chatshare.presence`)

pub mod http;
pub mod model;
pub mod rpc;

use runtime::Runtime;

pub use model::{
    ChatShare, ChatShareChanged, ChatShareCreated, ChatShareCreatedBy, ChatShareEndedBy,
    ChatShareMode, ChatSharePresence, ChatShareState, ChatShareViewer,
};

/// Assemble this plugin's RPC methods.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc::rpc_module(server)
}

/// Declare the chat-share wire contracts.
pub async fn declare_wire(rt: &Runtime) -> anyhow::Result<()> {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<ChatShareChanged>().await?;
    rt.register_wire_event::<ChatSharePresence>().await?;
    Ok(())
}

/// The plugin.
pub struct ChatSharePlugin;

#[async_trait::async_trait]
impl runtime::Plugin for ChatSharePlugin {
    fn name(&self) -> &'static str {
        "chatshare"
    }

    async fn declare_wire(&mut self, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }
}
