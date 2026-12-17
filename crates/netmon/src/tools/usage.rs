//! `net_usage` (lane `core`): top talkers over a window, from the actor's rollups.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use super::NetmonCtx;

/// `net_usage` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetUsageArgs {
    /// Window ending now: `1m`, `5m` (default), `1h`, `24h`, `7d`, `30d`, or any `<n><s|m|h|d>`.
    #[serde(default)]
    pub window: Option<String>,
    /// How to group (default `process`).
    #[serde(default)]
    pub group_by: Option<UsageGroup>,
    /// How many groups to list (default 10).
    #[serde(default)]
    pub top: Option<u32>,
    /// Count received, sent or both (default both).
    #[serde(default)]
    pub direction: Option<Direction>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// `net_usage.group_by`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageGroup {
    /// By process.
    Process,
    /// By remote host.
    Host,
    /// By registrable domain.
    Domain,
    /// By remote country.
    Country,
    /// By remote autonomous system.
    Asn,
    /// By service (port).
    Service,
    /// By network interface.
    Interface,
}

/// `net_usage.direction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Received.
    In,
    /// Sent.
    Out,
    /// Both.
    Both,
}

/// The `net_usage` tool.
pub struct NetUsageTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetUsageTool {
    const NAME: &'static str = "net_usage";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetUsageArgs;

    fn description(&self) -> String {
        format!(
            "What is using the network: top talkers over a window (default 5m, up to 30d) with bytes in/out, rates \
             and share, grouped by process (default), host, domain, country, ASN, service or interface, plus a \
             per-bucket series for charts. Answers 'what is using my bandwidth?'. History starts when the engine \
             started monitoring.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetUsageArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || Ok(super::not_implemented(Self::NAME))).await
    }
}
