//! Owner-wide "open links in theuth's browser" setting RPC (`open_links_in_tile_get` /
//! `open_links_in_tile_set`), backed by the mesh-replicated `ui_settings` record table
//! (`store::ui_settings`, row key `ui.open_links_in_tile`). Same mechanism as `rpc_timezones`.

use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, ask, stub_err};
use serde::{Deserialize, Serialize};

use crate::{AGENT_ACTOR, Agents, DurableStore};

/// Wire response for `open_links_in_tile_get` and `open_links_in_tile_set`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct OpenLinksInTileResponse {
    /// Clicked http(s) links open in theuth's web tile instead of the system browser
    /// (default `false`).
    pub open_links_in_tile: bool,
}

async fn store() -> RpcResult<crate::store::Store> {
    ask::<Agents, _>(AGENT_ACTOR, DurableStore).await
}

/// Link-opening setting RPC methods owned by the agent plugin.
#[rpc_core_macros::rpc_descriptors(owner = "agent", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait LinkSettingsApi {
    /// Read the owner-wide `open_links_in_tile` setting (mesh-replicated; default `false`).
    #[method(name = "open_links_in_tile_get")]
    async fn open_links_in_tile_get(&self) -> RpcResult<OpenLinksInTileResponse>;
    /// Store the owner-wide `open_links_in_tile` setting (mesh-replicated). Returns the stored
    /// value.
    #[method(name = "open_links_in_tile_set")]
    async fn open_links_in_tile_set(&self, on: bool) -> RpcResult<OpenLinksInTileResponse>;
}

#[async_trait]
impl LinkSettingsApiServer for Server {
    async fn open_links_in_tile_get(&self) -> RpcResult<OpenLinksInTileResponse> {
        let open_links_in_tile = store()
            .await?
            .open_links_in_tile()
            .await
            .map_err(stub_err)?;
        Ok(OpenLinksInTileResponse { open_links_in_tile })
    }

    async fn open_links_in_tile_set(&self, on: bool) -> RpcResult<OpenLinksInTileResponse> {
        let open_links_in_tile = store()
            .await?
            .set_open_links_in_tile(on)
            .await
            .map_err(stub_err)?;
        Ok(OpenLinksInTileResponse { open_links_in_tile })
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(LinkSettingsApiServer::into_rpc(server), rpc_descriptors())
        .expect("agent RPC descriptors")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_settings_rpc_descriptors_match_promised_contract() {
        let descs = rpc_descriptors();
        let get = descs
            .methods
            .iter()
            .find(|m| m.name == "open_links_in_tile_get")
            .expect("open_links_in_tile_get descriptor");
        assert!(get.params.is_empty());

        let set = descs
            .methods
            .iter()
            .find(|m| m.name == "open_links_in_tile_set")
            .expect("open_links_in_tile_set descriptor");
        assert_eq!(set.params.len(), 1);
        assert_eq!(set.params[0].name, "on");
        assert!(!set.params[0].optional);
    }
}
