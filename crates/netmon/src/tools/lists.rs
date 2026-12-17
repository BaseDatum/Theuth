//! `net_lists` (lane `enrich`): the threat and user lists used for list hits.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use super::NetmonCtx;

/// `net_lists` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetListsArgs {
    /// What to do.
    pub action: ListsAction,
    /// List name (for enable, disable, update one).
    #[serde(default)]
    pub list: Option<String>,
    /// Absolute path of a text file (for add_file).
    #[serde(default)]
    pub path: Option<String>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// `net_lists.action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ListsAction {
    /// Show every list.
    #[default]
    List,
    /// Turn a list on (downloads it).
    Enable,
    /// Turn a list off.
    Disable,
    /// Download enabled lists (or `list`) again.
    Update,
    /// Add a local file as a user list.
    AddFile,
}

/// The `net_lists` tool.
pub struct NetListsTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetListsTool {
    const NAME: &'static str = "net_lists";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetListsArgs;

    fn description(&self) -> String {
        format!(
            "Threat and user lists behind list hits: `list` shows each with source, licence, size, age and whether it \
             is enabled; `enable`/`disable` one by name; `update` downloads enabled lists again; `add_file` adds \
             a local text file of IPs, CIDRs and domains as a user list. Lists that need a key (URLhaus, \
             ThreatFox) use the user's own key from the vault.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetListsArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || Ok(super::not_implemented(Self::NAME))).await
    }
}
