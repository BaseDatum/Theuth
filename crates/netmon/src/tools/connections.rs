//! `net_connections` (lane `observe`): the OS connection table with processes and enrichment.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use super::NetmonCtx;

/// `net_connections` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetConnectionsArgs {
    /// Only this process: a name, a pid, or a glob (`*chrome*`).
    #[serde(default)]
    pub process: Option<String>,
    /// Only these TCP states (`established`, `listen`, `time_wait`, …).
    #[serde(default)]
    pub state: Option<Vec<String>>,
    /// Only this protocol.
    #[serde(default)]
    pub proto: Option<NetProto>,
    /// Leave out listening and loopback-only sockets (default true).
    #[serde(default)]
    pub remote_only: Option<bool>,
    /// Name remote addresses from DNS answers and reverse DNS (default true).
    #[serde(default)]
    pub resolve: Option<bool>,
    /// Group rows and count instead of listing sockets.
    #[serde(default)]
    pub group_by: Option<ConnGroup>,
    /// First row to return (from a previous `next_offset`).
    #[serde(default)]
    pub offset: Option<u32>,
    /// Rows to return (default and max 200).
    #[serde(default)]
    pub limit: Option<u32>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// `net_connections.proto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NetProto {
    /// TCP only.
    Tcp,
    /// UDP only.
    Udp,
}

/// `net_connections.group_by`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnGroup {
    /// By owning process.
    Process,
    /// By remote host.
    Host,
    /// By remote country.
    Country,
    /// By remote autonomous system.
    Asn,
}

/// The `net_connections` tool.
pub struct NetConnectionsTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetConnectionsTool {
    const NAME: &'static str = "net_connections";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetConnectionsArgs;

    fn description(&self) -> String {
        format!(
            "What is connected right now: one row per socket with process (pid, name, path), protocol, local and \
             remote address, state, remote host (last DNS answer or reverse DNS), country, ASN, service and threat \
             list hits; or counts grouped by process, host, country or ASN. Answers 'what is this app connecting \
             to?'. Needs no permissions; on macOS and Linux other users' sockets may be invisible (listed in \
             blind_spots). Pages of 200 rows with next_offset.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetConnectionsArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || Ok(super::not_implemented(Self::NAME))).await
    }
}
