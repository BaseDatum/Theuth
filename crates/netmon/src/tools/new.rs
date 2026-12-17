//! `net_new` (lane `core`): what was seen for the first time since a point in time.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use super::NetmonCtx;

/// `net_new` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetNewArgs {
    /// `today` (default), or an ISO date/time.
    #[serde(default)]
    pub since: Option<String>,
    /// What to list (default `destinations`).
    #[serde(default)]
    pub kind: Option<NewKind>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// `net_new.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NewKind {
    /// Remote hosts/IPs.
    Destinations,
    /// Registrable domains.
    Domains,
    /// Processes that went online.
    Processes,
    /// Countries.
    Countries,
    /// Autonomous systems.
    Asns,
}

/// The `net_new` tool.
pub struct NetNewTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetNewTool {
    const NAME: &'static str = "net_new";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetNewArgs;

    fn description(&self) -> String {
        format!(
            "What started talking to the network for the first time: destinations, domains, processes, countries or \
             ASNs first seen since `since` (default today), each with the first process, bytes and list hits. \
             Answers 'did anything new start talking to the internet today?'. Knows only what happened while the \
             engine was monitoring.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetNewArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || Ok(super::not_implemented(Self::NAME))).await
    }
}
