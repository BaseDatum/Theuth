//! JSON-RPC API for agent-made widgets (T-820).
//!
//! Exposed methods:
//! - `widget_list`: list all widgets with push telemetry and latest resolved snapshot (desktop UI).
//! - `widget_get`: fetch one widget summary.
//! - `widget_specs_sync`: list raw `WidgetSpec`s for iOS App Group sync & WidgetKit picker.
//! - `widget_snapshot`: build and return a fresh materialized `WidgetSnapshot` (iOS foreground sync).
//! - `widget_delete`: delete a widget by id.
//! - `widget_action`: execute a widget's `deck_action` intent via `deck_interact`.
//! - `widget_register_push_token`: register an iOS `WidgetPushHandler` APNs token.
//! - `answer_widget_render`: desktop/web client reply to `WidgetRenderRequested`.

#![allow(clippy::too_many_arguments)]

use decks::InteractResponse;
use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::types::ErrorObjectOwned;
use kameo::actor::ActorRef;
use rpc_core::{NOT_RUNNING, Server, UNAUTHORIZED, failed, lookup, owner};
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Payload sent by the iOS app (`ios-widgets.ts`) when registering a WidgetKit push token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WidgetPushRegisterParams {
    /// 64 lowercase hex APNs WidgetKit push token.
    pub token: String,
    /// iOS app bundle identifier (e.g. `"io.theuth.ios"`).
    pub app: String,
    /// APNs topic (e.g. `"io.theuth.ios.push-type.widgets"`).
    #[serde(default)]
    pub topic: String,
    /// True when the token was minted against APNs sandbox.
    #[serde(default)]
    pub sandbox: bool,
    /// Widget IDs currently configured on the device (empty registers wildcard `"*"`).
    #[serde(default)]
    pub widget_ids: Vec<String>,
}

use crate::actor::{
    BuildSnapshotMsg, DeleteWidgetMsg, GetWidgetMsg, InvokeDeckActionMsg, ListWidgetSpecsMsg,
    ListWidgetsMsg, RegisterPushTokenMsg, WIDGETS_ACTOR, WidgetsActor,
};
use crate::model::{WidgetSnapshot, WidgetSpec, WidgetSummary};
use crate::render::{WidgetRenderAnswer, WidgetRenderId};

fn widgets_actor() -> RpcResult<ActorRef<WidgetsActor>> {
    lookup::<WidgetsActor>(WIDGETS_ACTOR).map_err(|e| match e.code() {
        NOT_RUNNING => ErrorObjectOwned::owned(NOT_RUNNING, "widgets are disabled", None::<()>),
        _ => e,
    })
}

fn owner_only(ext: &Extensions) -> RpcResult<String> {
    let p = owner(ext)?;
    if p.is_closed() {
        return Err(ErrorObjectOwned::owned(
            UNAUTHORIZED,
            "owner connection is closed",
            None::<()>,
        ));
    }
    Ok(format!("owner:{}", p.id()))
}

/// Widgets RPC methods owned by the `widgets` plugin.
#[rpc_core_macros::rpc_descriptors(owner = "widgets", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait WidgetsApi {
    /// List all agent-made widgets with push telemetry and their latest materialized snapshot.
    #[method(name = "widget_list", with_extensions)]
    async fn widget_list(&self) -> RpcResult<Vec<WidgetSummary>>;

    /// Load one widget summary by id.
    #[method(name = "widget_get", with_extensions)]
    async fn widget_get(&self, id: String) -> RpcResult<Option<WidgetSummary>>;

    /// Return the synced list of `WidgetSpec`s for iOS App Group storage and the WidgetKit picker.
    #[method(name = "widget_specs_sync", with_extensions)]
    async fn widget_specs_sync(&self) -> RpcResult<Vec<WidgetSpec>>;

    /// Materialize and return a fresh `WidgetSnapshot` for one widget.
    #[method(name = "widget_snapshot", with_extensions)]
    async fn widget_snapshot(&self, id: String) -> RpcResult<WidgetSnapshot>;

    /// Delete an agent-made widget by id.
    #[method(name = "widget_delete", with_extensions)]
    async fn widget_delete(&self, id: String) -> RpcResult<bool>;

    /// Execute a widget's `deck_action` button intent via `deck_interact`.
    #[method(name = "widget_action", with_extensions)]
    async fn widget_action(
        &self,
        widget_id: String,
        deck_id: String,
        action: String,
        args: Option<Value>,
    ) -> RpcResult<InteractResponse>;

    /// Register an iOS `WidgetPushHandler` APNs token for a device and widget (`"*"` for all).
    #[method(name = "widget_register_push_token", with_extensions)]
    async fn widget_register_push_token(
        &self,
        device_id: String,
        widget_id: String,
        push_token: String,
        app_id: Option<String>,
        sandbox: Option<bool>,
    ) -> RpcResult<bool>;

    /// Register an iOS `WidgetPushHandler` APNs token from the connected paired device (`ios-widgets.ts`).
    #[method(name = "widget_push_register", with_extensions)]
    async fn widget_push_register(&self, params: WidgetPushRegisterParams) -> RpcResult<bool>;

    /// Deliver an offscreen widget PNG render answer from a connected desktop/web client.
    #[method(name = "answer_widget_render", with_extensions)]
    async fn answer_widget_render(
        &self,
        id: WidgetRenderId,
        answer: WidgetRenderAnswer,
        session: Option<SessionId>,
    ) -> RpcResult<bool>;
}

#[async_trait]
impl WidgetsApiServer for Server {
    async fn widget_list(&self, ext: &Extensions) -> RpcResult<Vec<WidgetSummary>> {
        let _ = owner_only(ext)?;
        let actor = widgets_actor()?;
        actor
            .ask(ListWidgetsMsg)
            .send()
            .await
            .map_err(|e| failed(e.to_string()))
    }

    async fn widget_get(&self, ext: &Extensions, id: String) -> RpcResult<Option<WidgetSummary>> {
        let _ = owner_only(ext)?;
        let actor = widgets_actor()?;
        actor
            .ask(GetWidgetMsg { id })
            .send()
            .await
            .map_err(|e| failed(e.to_string()))
    }

    async fn widget_specs_sync(&self, ext: &Extensions) -> RpcResult<Vec<WidgetSpec>> {
        let _ = owner_only(ext)?;
        let actor = widgets_actor()?;
        actor
            .ask(ListWidgetSpecsMsg)
            .send()
            .await
            .map_err(|e| failed(e.to_string()))
    }

    async fn widget_snapshot(&self, ext: &Extensions, id: String) -> RpcResult<WidgetSnapshot> {
        let _ = owner_only(ext)?;
        let actor = widgets_actor()?;
        actor
            .ask(BuildSnapshotMsg { id })
            .send()
            .await
            .map_err(|e| failed(e.to_string()))
    }

    async fn widget_delete(&self, ext: &Extensions, id: String) -> RpcResult<bool> {
        let _ = owner_only(ext)?;
        let actor = widgets_actor()?;
        actor
            .ask(DeleteWidgetMsg { id })
            .send()
            .await
            .map_err(|e| failed(e.to_string()))
    }

    async fn widget_action(
        &self,
        ext: &Extensions,
        widget_id: String,
        deck_id: String,
        action: String,
        args: Option<Value>,
    ) -> RpcResult<InteractResponse> {
        let caller_id = owner_only(ext)?;
        let p = owner(ext)?;
        let allow_mutating = !p.is_internal();
        let actor = widgets_actor()?;
        actor
            .ask(InvokeDeckActionMsg {
                widget_id,
                deck_id,
                action,
                args,
                caller_id,
                allow_mutating,
            })
            .send()
            .await
            .map_err(|e| failed(e.to_string()))
    }

    async fn widget_register_push_token(
        &self,
        ext: &Extensions,
        device_id: String,
        widget_id: String,
        push_token: String,
        app_id: Option<String>,
        sandbox: Option<bool>,
    ) -> RpcResult<bool> {
        let _ = owner_only(ext)?;
        let actor = widgets_actor()?;
        actor
            .ask(RegisterPushTokenMsg {
                device_id,
                widget_id,
                push_token,
                app_id,
                sandbox: sandbox.unwrap_or(false),
            })
            .send()
            .await
            .map_err(|e| failed(e.to_string()))?;
        Ok(true)
    }

    async fn widget_push_register(
        &self,
        ext: &Extensions,
        params: WidgetPushRegisterParams,
    ) -> RpcResult<bool> {
        let _ = owner_only(ext)?;
        let p = owner(ext)?;
        let device_id = match p.device() {
            Some(pub_key) => {
                use base64::Engine as _;
                let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pub_key);
                b64[..8.min(b64.len())].to_owned()
            }
            None => format!("local-{}", p.id()),
        };
        let actor = widgets_actor()?;
        let ids: Vec<String> = if params.widget_ids.is_empty() {
            vec!["*".into()]
        } else {
            params.widget_ids
        };
        let app_id = (!params.app.trim().is_empty()).then_some(params.app);
        for widget_id in ids {
            actor
                .ask(RegisterPushTokenMsg {
                    device_id: device_id.clone(),
                    widget_id,
                    push_token: params.token.clone(),
                    app_id: app_id.clone(),
                    sandbox: params.sandbox,
                })
                .send()
                .await
                .map_err(|e| failed(e.to_string()))?;
        }
        Ok(true)
    }

    async fn answer_widget_render(
        &self,
        ext: &Extensions,
        id: WidgetRenderId,
        answer: WidgetRenderAnswer,
        session: Option<SessionId>,
    ) -> RpcResult<bool> {
        let _ = owner_only(ext)?;
        if !crate::render::pending_here(id)
            && let Some(session) = session
            && let Some(r) = agent::rpc_forward::route(
                ext,
                session,
                "answer_widget_render",
                (id, &answer, Some(session)),
            )
            .await?
        {
            return Ok(r);
        }
        Ok(crate::render::answer(id, answer))
    }
}

/// Assemble the `widgets` plugin RPC module.
pub fn rpc_module(server: Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(WidgetsApiServer::into_rpc(server), rpc_descriptors())
        .expect("widgets RPC descriptors")
}
