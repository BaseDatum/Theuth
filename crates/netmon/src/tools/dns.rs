//! `net_dns` (lane `dns`): resolver events per process and the DNS findings.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use super::NetmonCtx;

/// `net_dns` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetDnsArgs {
    /// Window ending now (default `1h`): `<n><s|m|h|d>`.
    #[serde(default)]
    pub window: Option<String>,
    /// Only queries of this process (name, pid or glob).
    #[serde(default)]
    pub process: Option<String>,
    /// Only names equal to or under this domain.
    #[serde(default)]
    pub domain: Option<String>,
    /// Only findings, no query rows (default false).
    #[serde(default)]
    pub only_findings: Option<bool>,
    /// Include answer records (default true).
    #[serde(default)]
    pub include_answers: Option<bool>,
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

/// The `net_dns` tool.
pub struct NetDnsTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetDnsTool {
    const NAME: &'static str = "net_dns";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetDnsArgs;

    fn description(&self) -> String {
        format!(
            "DNS queries on this machine and anything fishy about them: per query time, process, name (or a stable \
             hash where the OS redacts names), type, response code, answers, resolver and transport, plus findings \
             (DGA-looking names, NXDOMAIN bursts, tunnelling, resolver bypass, known-bad domains, rebinding, fast \
             flux, newly seen domains) each with a reason and evidence. Answers 'anything fishy with my DNS \
             queries?'. Pages of 200 rows with next_offset.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetDnsArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || Ok(super::not_implemented(Self::NAME))).await
    }
}
