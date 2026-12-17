//! `net_lookup` (lane `enrich`): everything known locally about IPs, domains, CIDRs and ASNs.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use super::NetmonCtx;

/// `net_lookup` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetLookupArgs {
    /// What to look up: IPs, domains, CIDRs or ASNs (`AS123`).
    pub targets: Vec<String>,
    /// Reverse-resolve IPs through the OS resolver (default true).
    #[serde(default)]
    pub rdns: Option<bool>,
    /// Also query RDAP (sends the targets out of this machine; default false).
    #[serde(default)]
    pub whois: Option<bool>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// The `net_lookup` tool.
pub struct NetLookupTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetLookupTool {
    const NAME: &'static str = "net_lookup";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetLookupArgs;

    fn description(&self) -> String {
        format!(
            "Look up IPs, domains, CIDRs or ASNs (`AS13335`): reverse DNS, forward answers, country, ASN and AS \
             name, private/bogon scope, service guesses, threat list hits with each list's licence, first/last \
             seen here and the processes that contacted it. Local data only, unless `whois` is true: then the \
             target is sent to RDAP and the result says so.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetLookupArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || Ok(super::not_implemented(Self::NAME))).await
    }
}
