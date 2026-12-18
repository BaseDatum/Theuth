//! `net_watch` (lane `watch`): watch rules for the net_watch.py routine sensor.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use super::NetmonCtx;

/// `net_watch` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetWatchArgs {
    /// What to do.
    pub action: WatchAction,
    /// The rule to arm.
    #[serde(default)]
    pub rule: Option<crate::types::WatchRule>,
    /// Rule name (disarm, events of one rule).
    #[serde(default)]
    pub name: Option<String>,
    /// Draft a routine for the armed rule (default true).
    #[serde(default)]
    pub draft_routine: Option<bool>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// `net_watch.action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WatchAction {
    /// Add or replace a rule.
    Arm,
    /// Show every rule.
    #[default]
    List,
    /// Remove a rule.
    Disarm,
    /// Recent events.
    Events,
}

/// The `net_watch` tool.
pub struct NetWatchTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetWatchTool {
    const NAME: &'static str = "net_watch";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetWatchArgs;

    fn description(&self) -> String {
        format!(
            "Watch the network for you: `arm` a rule (new destination, new process online, threshold, list hit, DNS \
             finding, favourite, country, ASN), `list` rules, `disarm` one by name, or read recent `events`. \
             Arming drafts a routine (`when: net_watch.py rule=<name>`) unless `draft_routine` is false; \
             alerts reach the user only through that routine's delivery.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetWatchArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || {
            Ok(super::not_implemented(Self::NAME))
        })
        .await
    }
}
