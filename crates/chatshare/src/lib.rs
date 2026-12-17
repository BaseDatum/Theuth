//! Share a chat by link (design doc 251): an owner shares one chat in observe or interact mode;
//! guests open `https://chat.<name>.<domain>/c/#<token>` with no account, enter the key if one is
//! set, and see the chat live through a five-frame socket. Transport is the share edge's
//! `Source::Chat` mount (`share::chat`).
//!
//! Public surface:
//! - [`ChatSharePlugin`] (registration), [`rpc_module`] (`ChatShareApi`), [`declare_wire`]
//! - events [`model::ChatShareChanged`] (`chatshare.changed`), [`model::ChatSharePresence`]
//!   (`chatshare.presence`)
//! - for the HTTP router (`http.rs`): [`engine()`], [`engine::Engine::api_open`],
//!   [`engine::Engine::api_join`], [`socket::run`], [`engine::Engine::file`]
//! - tools `chat_share` (destructive, human-only), `chat_share_list`, `chat_share_revoke`

pub mod auth;
pub mod backend;
pub mod engine;
pub mod files;
pub mod http;
pub mod model;
pub mod presence;
pub mod project;
pub mod rpc;
pub mod socket;
pub mod store;
pub mod sweeper;
pub mod tools;
pub mod turns;

use std::sync::{Arc, OnceLock};

use kameo::actor::{ActorRef, Spawn as _};
use kameo::message::{Context, Message};
use runtime::Runtime;

pub use model::{
    ChatShare, ChatShareChanged, ChatShareCreated, ChatShareCreatedBy, ChatShareEndedBy,
    ChatShareMode, ChatSharePresence, ChatShareState, ChatShareViewer,
};

static ENGINE: OnceLock<Arc<engine::Engine>> = OnceLock::new();

/// The running engine; `None` until the plugin started.
pub fn engine() -> Option<Arc<engine::Engine>> {
    ENGINE.get().cloned()
}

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

/// Bus tap: `agent.events` and tool approvals into the live shares.
#[derive(kameo::Actor)]
struct Hub(Arc<engine::Engine>);

impl Message<agent::AgentEvent> for Hub {
    type Reply = ();
    async fn handle(&mut self, ev: agent::AgentEvent, _: &mut Context<Self, Self::Reply>) {
        if matches!(ev, agent::AgentEvent::SessionDeleted { .. }) {
            let e = self.0.clone();
            tokio::spawn(async move { e.on_agent(ev).await });
        } else {
            self.0.on_agent(ev).await;
        }
    }
}

impl Message<::tools::approval::ApprovalRequested> for Hub {
    type Reply = ();
    async fn handle(
        &mut self,
        ev: ::tools::approval::ApprovalRequested,
        _: &mut Context<Self, Self::Reply>,
    ) {
        self.0.on_approval_requested(ev);
    }
}

impl Message<::tools::approval::ApprovalResolved> for Hub {
    type Reply = ();
    async fn handle(
        &mut self,
        ev: ::tools::approval::ApprovalResolved,
        _: &mut Context<Self, Self::Reply>,
    ) {
        self.0.on_approval_resolved(ev);
    }
}

/// The plugin: opens `<data_dir>/chatshare.sqlite`, starts the engine, the sweeper, the presence
/// publisher and the bus tap, and registers the three tools.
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
        declare_wire(rt).await?;
        let store = store::Store::open(&rt.data_dir.join("chatshare.sqlite")).await?;
        let engine = engine::Engine::new(
            Some(rt.clone()),
            store,
            Arc::new(backend::EdgeMount),
            Arc::new(turns::AgentSessions),
        );
        engine.start().await?;
        let _ = ENGINE.set(engine.clone());
        if !share::chat::install_handler(Arc::new(backend::Handler::new(engine.clone()))) {
            tracing::warn!("chatshare: a chat handler was already installed");
        }
        let hub: ActorRef<Hub> =
            Hub::spawn_with_mailbox(Hub(engine.clone()), runtime::subscriber_mailbox());
        rt.subscribe::<Hub, agent::AgentEvent>(&hub).await;
        rt.subscribe::<Hub, ::tools::approval::ApprovalRequested>(&hub)
            .await;
        rt.subscribe::<Hub, ::tools::approval::ApprovalResolved>(&hub)
            .await;
        tokio::spawn(sweeper::run(engine.clone(), rt.shutdown.clone()));
        tokio::spawn(sweeper::presence(engine.clone(), rt.shutdown.clone()));
        let rt = rt.clone();
        tokio::spawn(async move {
            if let Some(reg) = rt
                .lookup_when::<::tools::ToolRegistry>(::tools::REGISTRY_ACTOR)
                .await
            {
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(tools::ChatShareTool {
                        engine: engine.clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(tools::ChatShareListTool {
                        engine: engine.clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(
                        tools::ChatShareRevokeTool { engine },
                    )))
                    .await;
            }
        });
        Ok(())
    }
}
