//! Owner JSON-RPC methods for webhook receivers (design doc 231 §4; follows `crates/plugins/src/rpc.rs`).

use std::sync::Arc;

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::types::ErrorObjectOwned;
use rpc_core::Server;

use crate::press::HumanPress;
use crate::service::{EndpointView, ReceiverView, SecretReveal, WebhookService, WebhooksError};
use crate::store::EventRecord;
use crate::wire::Match;
use crate::{GetService, WEBHOOKS_ACTOR, WebhooksActor};

fn rpc_err(e: WebhooksError) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(e.code(), e.to_string(), None::<()>)
}

async fn service() -> RpcResult<Arc<WebhookService>> {
    let actor = rpc_core::lookup::<WebhooksActor>(WEBHOOKS_ACTOR)?;
    let handle = rpc_core::send(&actor, GetService).await?;
    Ok(handle.0)
}

/// Owner-audience RPC methods for webhook endpoints and event history (design 231 §4).
#[rpc_core_macros::rpc_descriptors(owner = "webhooks", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait WebhooksApi {
    /// List all webhook endpoints with approval status, URL, and counters.
    #[method(name = "events_list", with_extensions)]
    async fn events_list(&self) -> RpcResult<Vec<EndpointView>>;

    /// List recent received webhook events, optionally filtered to one endpoint.
    #[method(name = "events_log", with_extensions)]
    async fn events_log(
        &self,
        endpoint: Option<String>,
        limit: Option<u32>,
    ) -> RpcResult<Vec<EventRecord>>;

    /// Dry-run a stored webhook event against `on: event` routines (nothing fires).
    #[method(name = "events_dry_run", with_extensions)]
    async fn events_dry_run(
        &self,
        event_id: String,
        routine: Option<String>,
    ) -> RpcResult<Vec<Match>>;

    /// Replay a stored webhook event against one named routine.
    #[method(name = "events_replay", with_extensions)]
    async fn events_replay(&self, event_id: String, routine: String) -> RpcResult<Vec<Match>>;

    /// Approve a pending or changed webhook endpoint file. Human press only (231 §2).
    #[method(name = "events_endpoint_approve", with_extensions)]
    async fn events_endpoint_approve(
        &self,
        name: String,
        sha256: Option<String>,
    ) -> RpcResult<EndpointView>;

    /// Enable or disable a webhook endpoint.
    #[method(name = "events_endpoint_set_enabled", with_extensions)]
    async fn events_endpoint_set_enabled(
        &self,
        name: String,
        enabled: bool,
    ) -> RpcResult<EndpointView>;

    /// Reveal the current signing secret for an endpoint. Human press only (231 §2).
    #[method(name = "events_secret_reveal", with_extensions)]
    async fn events_secret_reveal(&self, name: String) -> RpcResult<SecretReveal>;

    /// Current receiver share status (host, url, engine, state, bytes).
    #[method(name = "events_receiver_status", with_extensions)]
    async fn events_receiver_status(&self) -> RpcResult<ReceiverView>;

    /// Ensure the permanent receiver share is live on this engine. Human press only (231 §4).
    #[method(name = "events_receiver_enable", with_extensions)]
    async fn events_receiver_enable(&self, name: Option<String>) -> RpcResult<ReceiverView>;

    /// Stop the permanent receiver share(s) and persist an off intent until re-enabled.
    #[method(name = "events_receiver_disable", with_extensions)]
    async fn events_receiver_disable(&self) -> RpcResult<ReceiverView>;
}

#[async_trait]
impl WebhooksApiServer for Server {
    async fn events_list(&self, ext: &Extensions) -> RpcResult<Vec<EndpointView>> {
        rpc_core::owner(ext)?;
        service().await?.list_endpoints().await.map_err(rpc_err)
    }

    async fn events_log(
        &self,
        ext: &Extensions,
        endpoint: Option<String>,
        limit: Option<u32>,
    ) -> RpcResult<Vec<EventRecord>> {
        rpc_core::owner(ext)?;
        service()
            .await?
            .list_events(endpoint.as_deref(), limit)
            .await
            .map_err(rpc_err)
    }

    async fn events_dry_run(
        &self,
        ext: &Extensions,
        event_id: String,
        routine: Option<String>,
    ) -> RpcResult<Vec<Match>> {
        rpc_core::owner(ext)?;
        service()
            .await?
            .dry_run(&event_id, routine)
            .await
            .map_err(rpc_err)
    }

    async fn events_replay(
        &self,
        ext: &Extensions,
        event_id: String,
        routine: String,
    ) -> RpcResult<Vec<Match>> {
        rpc_core::owner(ext)?;
        service()
            .await?
            .replay(&event_id, routine)
            .await
            .map_err(rpc_err)
    }

    async fn events_endpoint_approve(
        &self,
        ext: &Extensions,
        name: String,
        sha256: Option<String>,
    ) -> RpcResult<EndpointView> {
        let press = HumanPress::from_rpc(ext).map_err(rpc_err)?;
        service()
            .await?
            .approve_endpoint(&name, sha256.as_deref(), &press)
            .await
            .map_err(rpc_err)
    }

    async fn events_endpoint_set_enabled(
        &self,
        ext: &Extensions,
        name: String,
        enabled: bool,
    ) -> RpcResult<EndpointView> {
        rpc_core::owner(ext)?;
        service()
            .await?
            .set_enabled(&name, enabled)
            .await
            .map_err(rpc_err)
    }

    async fn events_secret_reveal(
        &self,
        ext: &Extensions,
        name: String,
    ) -> RpcResult<SecretReveal> {
        let press = HumanPress::from_rpc(ext).map_err(rpc_err)?;
        service()
            .await?
            .reveal_secret(&name, &press)
            .await
            .map_err(rpc_err)
    }

    async fn events_receiver_status(&self, ext: &Extensions) -> RpcResult<ReceiverView> {
        rpc_core::owner(ext)?;
        Ok(service().await?.receiver_status().await)
    }

    async fn events_receiver_enable(
        &self,
        ext: &Extensions,
        name: Option<String>,
    ) -> RpcResult<ReceiverView> {
        let press = HumanPress::from_rpc(ext).map_err(rpc_err)?;
        service()
            .await?
            .receiver_enable(&press, name)
            .await
            .map_err(rpc_err)
    }

    async fn events_receiver_disable(&self, ext: &Extensions) -> RpcResult<ReceiverView> {
        rpc_core::owner(ext)?;
        service().await?.receiver_disable().await.map_err(rpc_err)
    }
}

/// Registerable JSON-RPC module for this plugin.
pub fn rpc_module(server: Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(WebhooksApiServer::into_rpc(server), rpc_descriptors())
        .expect("webhooks RPC descriptors")
}
