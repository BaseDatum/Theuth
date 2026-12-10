//! Owner-wide browser-handling settings RPC (`browser_settings_get` / `browser_settings_set`),
//! backed by the mesh-replicated `ui_settings` record table (`store::ui_settings`, rows
//! `ui.browser.*`). The group other "open in theuth's browser" settings join.

use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, ask, stub_err};
use serde::{Deserialize, Serialize};

use crate::{AGENT_ACTOR, Agents, DurableStore};

/// Wire response for `browser_settings_get` and `browser_settings_set`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BrowserSettings {
    /// OAuth sign-ins the harness starts (MCP server logins, provider sign-ins) open in theuth's
    /// own browser tile instead of the system browser. Default `false`; synced per user. Falls
    /// back to the system browser when no client is connected, or the IdP refuses the tile.
    pub oauth_in_tile: bool,
}

async fn store() -> RpcResult<crate::store::Store> {
    ask::<Agents, _>(AGENT_ACTOR, DurableStore).await
}

/// Browser-handling settings RPC methods owned by the agent plugin.
#[rpc_core_macros::rpc_descriptors(owner = "agent", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait BrowserSettingsApi {
    /// Read the owner-wide browser-handling settings (mesh-replicated; every flag defaults off).
    #[method(name = "browser_settings_get")]
    async fn browser_settings_get(&self) -> RpcResult<BrowserSettings>;
    /// Change the owner-wide browser-handling settings (mesh-replicated); a flag left out is kept.
    /// Returns the stored settings.
    #[method(name = "browser_settings_set")]
    async fn browser_settings_set(&self, oauth_in_tile: Option<bool>)
    -> RpcResult<BrowserSettings>;
}

#[async_trait]
impl BrowserSettingsApiServer for Server {
    async fn browser_settings_get(&self) -> RpcResult<BrowserSettings> {
        let oauth_in_tile = store().await?.oauth_in_tile().await.map_err(stub_err)?;
        Ok(BrowserSettings { oauth_in_tile })
    }

    async fn browser_settings_set(
        &self,
        oauth_in_tile: Option<bool>,
    ) -> RpcResult<BrowserSettings> {
        let store = store().await?;
        if let Some(on) = oauth_in_tile {
            store.set_oauth_in_tile(on).await.map_err(stub_err)?;
        }
        let oauth_in_tile = store.oauth_in_tile().await.map_err(stub_err)?;
        Ok(BrowserSettings { oauth_in_tile })
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(
        BrowserSettingsApiServer::into_rpc(server),
        rpc_descriptors(),
    )
    .expect("agent RPC descriptors")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_settings_rpc_descriptors_name_both_methods() {
        let descs = rpc_descriptors();
        let names: Vec<&str> = descs.methods.iter().map(|m| m.name).collect();
        assert!(names.contains(&"browser_settings_get"), "{names:?}");
        assert!(names.contains(&"browser_settings_set"), "{names:?}");
    }

    #[test]
    fn oauth_in_tile_is_off_by_default() {
        assert!(!BrowserSettings::default().oauth_in_tile);
    }
}
