//! `net_status` (lane `core`): what network monitoring can do on this machine.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use super::NetmonCtx;

/// `net_status` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetStatusArgs {

    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// The `net_status` tool.
pub struct NetStatusTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetStatusTool {
    const NAME: &'static str = "net_status";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetStatusArgs;

    fn description(&self) -> String {
        format!(
            "What network monitoring can do on this machine: the observation tiers available on this OS (connections, \
             per-process bandwidth, DNS, capture), the capture helper state (not_installed, requires_approval, \
             enabled, running, outdated), missing permissions each with the one-line fix, geo database and threat \
             list versions and ages, and disk used. Call it first when another net_* tool says something is \
             unavailable.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetStatusArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || Ok(super::not_implemented(Self::NAME))).await
    }
}
