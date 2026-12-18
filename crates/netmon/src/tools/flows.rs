//! `net_flows` (lane `live`): grouped flows and time series of a live or saved capture.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use super::NetmonCtx;

/// `net_flows` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetFlowsArgs {
    /// `live`, a capture id, or an artifact id / absolute path of a pcap or pcapng file.
    pub source: String,
    /// Display filter (the file_query filter language), e.g. `dns || tls.sni ~ "example"`.
    #[serde(default)]
    pub filter: Option<String>,
    /// Fields to group by, in order.
    #[serde(default)]
    pub group_by: Option<Vec<String>>,
    /// Metrics per group.
    #[serde(default)]
    pub metrics: Option<Vec<String>>,
    /// Time bucket for series (`1s`, `1m`, …).
    #[serde(default)]
    pub bucket: Option<String>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// The `net_flows` tool.
pub struct NetFlowsTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetFlowsTool {
    const NAME: &'static str = "net_flows";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetFlowsArgs;

    fn description(&self) -> String {
        format!(
            "Flows of a capture, grouped and bucketed: `source` is `live`, a capture id from net_capture, or a \
             pcap/pcapng artifact id or path; `filter` uses the file_query display-filter language; `group_by` \
             fields (process, host, domain, country, asn, service, proto, port) and `metrics` (bytes, packets, \
             flows, duration, retrans) shape the rows; grouping by process→host→country gives a Sankey card.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetFlowsArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || {
            Ok(super::not_implemented(Self::NAME))
        })
        .await
    }
}
