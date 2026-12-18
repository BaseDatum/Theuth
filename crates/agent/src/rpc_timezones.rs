//! Owner-wide preferred time zones RPC (`timezones_get` / `timezones_set`), backed by the
//! mesh-replicated `ui_settings` record table (`store::ui_settings`).

use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use kameo::actor::ActorRef;
use rpc_core::{Server, ask, stub_err};
use serde::{Deserialize, Serialize};

use crate::store::ui_settings::default_timezones;
use crate::{AGENT_ACTOR, Agents, DurableStore};

/// Wire response for `timezones_get` and `timezones_set`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TimezonesResponse {
    /// Ordered list of preferred IANA time zone names (1..=6, default `["UTC"]`).
    pub zones: Vec<String>,
}

async fn store() -> RpcResult<crate::store::Store> {
    ask::<Agents, _>(AGENT_ACTOR, DurableStore).await
}

/// Read the current owner-wide preferred time zones from the durable agent store, falling back to
/// `["UTC"]` when the agent actor is not running or unreadable.
pub async fn current_timezones() -> Vec<String> {
    let Ok(Some(agents)) = ActorRef::<Agents>::lookup(AGENT_ACTOR) else {
        return default_timezones();
    };
    let Ok(store) = agents.ask(DurableStore).await else {
        return default_timezones();
    };
    store
        .timezones()
        .await
        .unwrap_or_else(|_| default_timezones())
}

/// Preferred time zones RPC methods owned by the agent plugin.
#[rpc_core_macros::rpc_descriptors(owner = "agent", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait TimezonesApi {
    /// Read the owner-wide preferred IANA time zones (mesh-replicated; default `["UTC"]`).
    #[method(name = "timezones_get")]
    async fn timezones_get(&self) -> RpcResult<TimezonesResponse>;
    /// Clean and store the owner-wide preferred IANA time zones (mesh-replicated). Drops names
    /// `chrono-tz` cannot parse, dedupes keeping the first, caps at 6; an all-invalid list stores
    /// `["UTC"]`. Returns the stored cleaned list.
    #[method(name = "timezones_set")]
    async fn timezones_set(&self, zones: Vec<String>) -> RpcResult<TimezonesResponse>;
}

#[async_trait]
impl TimezonesApiServer for Server {
    async fn timezones_get(&self) -> RpcResult<TimezonesResponse> {
        let zones = store().await?.timezones().await.map_err(stub_err)?;
        Ok(TimezonesResponse { zones })
    }

    async fn timezones_set(&self, zones: Vec<String>) -> RpcResult<TimezonesResponse> {
        let zones = store()
            .await?
            .set_timezones(&zones)
            .await
            .map_err(stub_err)?;
        Ok(TimezonesResponse { zones })
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(TimezonesApiServer::into_rpc(server), rpc_descriptors())
        .expect("agent RPC descriptors")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timezones_rpc_descriptors_match_promised_contract() {
        let descs = rpc_descriptors();
        let get = descs
            .methods
            .iter()
            .find(|m| m.name == "timezones_get")
            .expect("timezones_get descriptor");
        assert!(get.params.is_empty());

        let set = descs
            .methods
            .iter()
            .find(|m| m.name == "timezones_set")
            .expect("timezones_set descriptor");
        assert_eq!(set.params.len(), 1);
        assert_eq!(set.params[0].name, "zones");
        assert!(!set.params[0].optional);
    }
}
