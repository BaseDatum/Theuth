//! Signed webhook receivers, endpoint approvals, event store, agent tools, and owner RPC
//! (design doc 231 §2, §4).

mod attention;
/// Endpoint YAML schema, parsing, validation, and file hashing.
pub mod endpoint;
/// HMAC-authenticated approval grants under engine-local `events/grants-key`.
pub mod grants;
/// Inbound HTTP webhook request pipeline.
pub mod handler;
/// Owner human-press proof for approval, secret reveal, and receiver enable.
pub mod press;
/// Owner JSON-RPC methods (`events_*`).
pub mod rpc;
/// Core webhook service state, catalog, rate limiters, and operations.
pub mod service;
/// SQLite store for events, grants, counters, and rotation timestamps.
pub mod store;
/// Agent-facing `event_*` tools.
pub mod tools;
/// Signature and timestamp verification for all six presets.
pub mod verify;
/// Debounced filesystem watcher on `<data_dir>/events/`.
pub mod watch;
/// Stand-alone boundary trait (`Host`) and mirror types for `share` and `schedule`.
pub mod wire;

use std::sync::Arc;

use kameo::actor::Spawn as _;
use kameo::message::{Context, Message};

pub use attention::{ApprovalCard, SharedInbox};
pub use endpoint::{Endpoint, EndpointFile, FieldSource, HmacAlgo, HmacConfig, HmacEncoding, Scheme};
pub use grants::{GRANTS_KEY_NAME, Grant};
pub use handler::{RateLimitConfig, RespBody, WebhookHandler};
pub use press::HumanPress;
pub use rpc::{WebhooksApiClient, rpc_module};
pub use service::{
    ApprovalStatus, CreateEndpointRequest, CreateEndpointResult, EndpointView, ReceiverView,
    SecretReveal, WebhookService, WebhooksError,
};
pub use store::{EndpointCounters, EventRecord, InsertOutcome, NewEvent, Store, StoredEvent};
pub use verify::{Verified, VerifyError};
pub use wire::{EngineHost, Host, Inbound, Match, MatchTarget, NoopHost, ReceiverStatus};

/// Kameo registry name of [`WebhooksActor`].
pub const WEBHOOKS_ACTOR: &str = "webhooks";

/// Subdirectory under `<data_dir>` holding `<name>.yaml` endpoint files.
pub const EVENTS_DIR: &str = "events";

/// SQLite database file under `<data_dir>`.
pub const STORE_DB: &str = "webhooks.sqlite";

/// Reply wrapper carrying the shared [`WebhookService`].
#[derive(Clone, kameo::Reply)]
pub struct ServiceHandle(pub Arc<WebhookService>);

/// Ask [`WebhooksActor`] for its shared [`WebhookService`].
#[derive(Clone, Copy, Debug, Default)]
pub struct GetService;

/// Kameo actor registered under [`WEBHOOKS_ACTOR`].
#[derive(kameo::Actor)]
pub struct WebhooksActor {
    service: Arc<WebhookService>,
}

impl WebhooksActor {
    /// Create a new actor wrapping `service`.
    pub fn new(service: Arc<WebhookService>) -> Self {
        Self { service }
    }
}

impl Message<GetService> for WebhooksActor {
    type Reply = ServiceHandle;

    async fn handle(
        &mut self,
        _: GetService,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        ServiceHandle(self.service.clone())
    }
}

/// Engine plugin for signed webhook receivers (design doc 231).
pub struct WebhooksPlugin {
    host: Option<Arc<dyn Host>>,
}

impl Default for WebhooksPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl WebhooksPlugin {
    /// Build a plugin wired to [`EngineHost`] (`share` + `schedule`) on start.
    pub fn new() -> Self {
        Self { host: None }
    }

    /// Build a plugin wired to a custom [`Host`] implementation (primarily for tests).
    pub fn with_host(host: Arc<dyn Host>) -> Self {
        Self { host: Some(host) }
    }
}

#[async_trait::async_trait]
impl runtime::Plugin for WebhooksPlugin {
    fn name(&self) -> &'static str {
        "webhooks"
    }

    async fn start(self: Box<Self>, rt: &runtime::Runtime) -> anyhow::Result<()> {
        let events_dir = rt.data_dir.join(EVENTS_DIR);
        std::fs::create_dir_all(&events_dir)?;
        let store = Store::open(&rt.data_dir.join(STORE_DB)).await?;
        let host = self
            .host
            .unwrap_or_else(|| Arc::new(EngineHost::new(rt.clone())));
        let service = Arc::new(WebhookService::new(events_dir.clone(), store, host));
        service.reload_all().await?;

        let handler = Arc::new(WebhookHandler::new(service.clone()));
        if !share::receiver::install_handler(handler) {
            tracing::warn!("webhooks: share receiver handler was already installed");
        }

        let actor = WebhooksActor::spawn(WebhooksActor::new(service.clone()));
        actor.register(WEBHOOKS_ACTOR)?;

        tokio::spawn(tools::register(rt.clone(), service.clone()));
        tokio::spawn(boot(rt.clone(), events_dir, service));
        Ok(())
    }
}

async fn boot(rt: runtime::Runtime, events_dir: std::path::PathBuf, service: Arc<WebhookService>) {
    tokio::spawn(attention::register(rt.clone(), service.inbox()));
    tokio::spawn(watch::run(rt.clone(), events_dir, service.clone()));
    tokio::spawn(attach_vault_when_open(rt, service));
}

async fn attach_vault_when_open(rt: runtime::Runtime, service: Arc<WebhookService>) {
    let vault = tokio::select! {
        _ = rt.shutdown.cancelled() => return,
        v = secrets::handle_when_open(&rt) => v,
    };
    if let Some(vault) = vault {
        if let Err(e) = service.attach_vault(vault).await {
            tracing::warn!(error = %e, "webhooks: vault attach failed; endpoints stay inactive");
        }
    } else {
        tracing::warn!("webhooks: no secrets vault; endpoints cannot verify or approve");
    }
}

#[cfg(test)]
mod tests;
