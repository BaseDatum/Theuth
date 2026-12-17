//! Agent-made declarative iOS/Home Screen widgets (T-820).
//!
//! Engine lane:
//! - Mesh-synced `WidgetSpec` store (`<data_dir>/widgets.sqlite` via `replica::attach`)
//! - Strict validation against the closed `Node` set (App Store Guideline 2.5.2)
//! - Deck-bound snapshot builder (`{{path}}` resolution, `min_interval_secs` + 60/day push budget)
//! - Encrypted relay mailbox client (`ChaCha20-Poly1305` + X25519/HKDF-SHA256)
//! - Agent tools (`widget_create`, `widget_update`, `widget_list`, `widget_delete`, `widget_preview`)
//! - Offscreen PNG preview rendering (`widgets.render-requested` / `answer_widget_render`)
//! - `deck_action` intent dispatch via `decks::owner::InteractMsg`

#![allow(missing_docs)]

pub mod actor;
pub mod model;
pub mod relay_client;
pub mod render;
pub mod rpc;
pub mod snapshot;
pub mod store;
pub mod tools;
pub mod validate;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use ::tools::ToolRegistry;
use kameo::actor::Spawn;
use runtime::Runtime;

pub use actor::{
    CreateWidgetMsg, DeckFrameUpdatedMsg, DeleteWidgetMsg, FrameProcessReport, GetWidgetMsg,
    InvokeDeckActionMsg, LinkStoreTargetProvider, ListWidgetSpecsMsg, ListWidgetsMsg,
    PreviewWidgetMsg, RegisterPushTokenMsg, StaticTargetProvider, SyncWatchersMsg, UpdateWidgetMsg,
    WIDGETS_ACTOR, WidgetTargetProvider, WidgetsActor,
};
pub use model::{
    ButtonIntent, DAILY_PUSH_BUDGET, DEFAULT_MIN_INTERVAL_SECS, DateStyle, ItemsOrBind, ListItem,
    MAX_ALLOWED_INTERVAL_SECS, MIN_ALLOWED_INTERVAL_SECS, Node, NumberOrBind, StackAlign, StackDir,
    TextStyle, Tone, Trend, ValuesOrBind, WidgetChanged, WidgetDataSource, WidgetFamily,
    WidgetRefresh, WidgetSnapshot, WidgetSpec, WidgetSummary, WidgetTap, generate_widget_id,
};
pub use relay_client::{
    DerivedMailboxKeys, ENVELOPE_ALG, ENVELOPE_VERSION, HKDF_SALT, HttpWidgetRelayClient,
    NoopRelayClient, PushDeliveryReport, SealedSnapshotEnvelope, WIDGET_AUTH_DOMAIN,
    WIDGET_KEY_DOMAIN, WidgetMailboxPayload, WidgetPushTarget, WidgetRelayClient,
    derive_mailbox_keys, derive_mailbox_keys_x25519, derive_widget_key, open_snapshot,
    relay_http_origin, seal_snapshot, x25519_shared_secret,
};
pub use render::{
    Appearance, Client, WidgetPreviewResult, WidgetRenderAnswer, WidgetRenderId,
    WidgetRenderRequested, WidgetRenderResolved,
};
pub use rpc::rpc_module;
pub use snapshot::{
    PushGateDecision, PushRateState, build_snapshot, evaluate_push_gate, interpolate_template,
    resolve_data, resolve_dot_path, resolve_node, snapshot_content_hash,
};
pub use store::{LocalPushState, REPLICATED_TABLES, WidgetPushTokenRow, WidgetStore};
pub use validate::{
    ALLOWED_NODE_TYPES, ValidationError, parse_and_validate_layout, validate_families,
    validate_spec,
};

/// Declare wire events emitted by the widgets plugin.
pub async fn declare_wire(rt: &Runtime) -> anyhow::Result<()> {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<WidgetChanged>().await?;
    rt.register_wire_event::<WidgetRenderRequested>().await?;
    rt.register_wire_event::<WidgetRenderResolved>().await
}

/// First-class native Widgets plugin.
pub struct WidgetsPlugin;

#[async_trait::async_trait]
impl ::runtime::Plugin for WidgetsPlugin {
    fn name(&self) -> &'static str {
        "widgets"
    }

    async fn declare_wire(&mut self, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;
        let enabled = rt
            .config
            .extract_inner::<bool>("widgets.enabled")
            .unwrap_or(true);
        if !enabled {
            tracing::info!("widgets disabled via widgets.enabled = false");
            return Ok(());
        }

        let store = match WidgetStore::open(&rt.data_dir).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("widgets store unavailable: {e:#}");
                return Ok(());
            }
        };

        let link_cfg: link::LinkConfig = rt.section("link").unwrap_or_default();
        let relay: Arc<dyn WidgetRelayClient> = if link_cfg.enabled {
            Arc::new(HttpWidgetRelayClient::new(&link_cfg.relay))
        } else {
            Arc::new(NoopRelayClient)
        };
        let targets: Arc<dyn WidgetTargetProvider> = Arc::new(LinkStoreTargetProvider::new(
            rt.data_dir.clone(),
            store.clone(),
        ));

        let decks_actor =
            kameo::actor::ActorRef::<decks::DeckSupervisor>::lookup(decks::DECKS_ACTOR)
                .ok()
                .flatten();

        let actor = WidgetsActor::spawn(WidgetsActor::new(
            store.clone(),
            rt.clone(),
            decks_actor,
            relay,
            targets,
        ));
        if let Err(e) = actor.register(WIDGETS_ACTOR) {
            tracing::warn!("widgets: failed to register actor: {e:#}");
            return Ok(());
        }

        // Start watching any decks bound by existing widgets.
        let _ = actor.ask(SyncWatchersMsg).send().await;

        // Attach replicated tables (`widgets`, `widget_push_tokens`) to the mesh replica engine.
        let replica_store = store.clone();
        let replica_actor = actor.clone();
        let replica_rt = rt.clone();
        tokio::spawn(async move {
            let Some(_replica) = replica_rt
                .lookup_when::<replica::Replica>(replica::REPLICA_ACTOR)
                .await
            else {
                return;
            };
            match replica::attach(replica_store.pool(), REPLICATED_TABLES).await {
                Ok(handle) => {
                    tracing::info!("widgets: attached replicated tables to mesh replica");
                    let mut rx = handle.subscribe();
                    let shutdown = replica_rt.shutdown.clone();
                    loop {
                        tokio::select! {
                            _ = shutdown.cancelled() => break,
                            ev = rx.recv() => {
                                match ev {
                                    Ok(_) => {
                                        let _ = replica_actor.ask(SyncWatchersMsg).send().await;
                                        replica_rt.publish(WidgetChanged {
                                            widget_id: String::new(),
                                            action: "synced".into(),
                                            rev: 0,
                                        }).await;
                                    }
                                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                        let _ = replica_actor.ask(SyncWatchersMsg).send().await;
                                    }
                                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("widgets: replica attach failed: {e:#}");
                }
            }
        });

        // Register agent tools on ToolRegistry.
        if let Some(registry) = rt
            .lookup_when::<ToolRegistry>(::tools::REGISTRY_ACTOR)
            .await
        {
            tools::register(&registry, actor).await;
        } else {
            tracing::warn!("widgets: tool registry unavailable; agent tools not registered");
        }

        tracing::info!("widgets plugin started");
        Ok(())
    }
}
