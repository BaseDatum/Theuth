//! Microsoft 365 tools for agents (CONTRACT.md): read-only calendar, people, mail, files and
//! Teams tools over Microsoft Graph and Outlook REST, on bearer tokens the theuth desktop app
//! captures from Outlook on the web (no app registration). Tokens live in memory only.
//!
//! - [`token`]: the [`TokenSource`] trait and [`Resource`].
//! - [`client`]: [`GraphClient`] (401 retry, throttling, paging, origin pinning).
//! - [`host`]: [`EngineTokenSource`], tokens from the desktop over [`wire`] events + [`rpc`].
//! - [`tools`]: one module per family; [`tools::all`] is what the plugin registers.

pub mod client;
pub mod host;
pub mod rpc;
pub mod token;
pub mod tools;
pub mod wire;

use std::sync::{Arc, OnceLock};

use runtime::Runtime;
use serde::Deserialize;

pub use client::{GraphClient, GraphError, Paged};
pub use host::EngineTokenSource;
pub use rpc::rpc_module;
pub use token::{Resource, TokenError, TokenSource};

static CLIENT: OnceLock<Arc<GraphClient>> = OnceLock::new();

/// Install the engine's client (the plugin does, once per process); `false` if one was already set.
pub fn install(client: Arc<GraphClient>) -> bool {
    CLIENT.set(client).is_ok()
}

/// The installed client, if the plugin started.
#[must_use]
pub fn client_handle() -> Option<Arc<GraphClient>> {
    CLIENT.get().cloned()
}

/// `m365:` config section. Every field is optional; the defaults work on a clean install.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct M365Config {
    /// `false` registers no tools. Default `true`.
    pub enabled: Option<bool>,
    /// Microsoft Graph API root. Default [`client::GRAPH_BASE`].
    pub graph_base: Option<String>,
    /// Outlook REST API root. Default [`client::OUTLOOK_BASE`].
    pub outlook_base: Option<String>,
}

/// What the agent reads about these tools (the plugin's prompt block).
pub const PROMPT: &str = "The m365_* tools read the user's Microsoft 365 (Outlook calendar, people, \
mail, OneDrive/SharePoint files, Teams) through the sign-in of the theuth desktop app; they are \
read-only. Times are in the user's local zone with offset. When a result says `truncated`, narrow \
the time range or query instead of paging blindly. If a tool says Microsoft 365 is not connected \
or not signed in, tell the user exactly what it says to do; do not retry in a loop.";

/// Declare the token round-trip events.
pub async fn declare_wire(rt: &Runtime) -> anyhow::Result<()> {
    use ::wire::RuntimeWire as _;
    rt.register_wire_event::<wire::M365TokenRequest>().await?;
    rt.register_wire_event::<wire::M365TokenInvalidate>().await
}

/// Engine plugin: builds the [`GraphClient`] on an [`EngineTokenSource`] and registers every
/// family's tools.
pub struct M365Plugin;

#[async_trait::async_trait]
impl runtime::Plugin for M365Plugin {
    fn name(&self) -> &'static str {
        "m365"
    }

    async fn declare_wire(&mut self, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        let cfg: M365Config = rt.section("m365").unwrap_or_default();
        if cfg.enabled == Some(false) {
            tracing::info!(target: "m365", "Microsoft 365 tools disabled by config (m365.enabled = false)");
            return Ok(());
        }
        let graph = cfg.graph_base.as_deref().unwrap_or(client::GRAPH_BASE);
        let outlook = cfg.outlook_base.as_deref().unwrap_or(client::OUTLOOK_BASE);
        for (name, base) in [("graph_base", graph), ("outlook_base", outlook)] {
            if url::Url::parse(base).is_err() {
                anyhow::bail!("m365.{name} is not a URL: {base}");
            }
        }
        let tokens: Arc<dyn TokenSource> = Arc::new(EngineTokenSource::new(rt.clone()));
        install(Arc::new(GraphClient::with_base(tokens, graph, outlook)));
        let tools = tools::all();
        tracing::info!(target: "m365", graph, outlook, tools = tools.len(), "Microsoft 365 tools starting");
        let rt = rt.clone();
        tokio::spawn(async move {
            let Some(reg) = rt
                .lookup_when::<::tools::ToolRegistry>(::tools::REGISTRY_ACTOR)
                .await
            else {
                tracing::warn!(target: "m365", "tool registry never started; m365 tools not registered");
                return;
            };
            for t in tools {
                let _ = reg.ask(::tools::RegisterTool(t)).await;
            }
            let _ = reg
                .ask(::tools::RegisterPrompt {
                    plugin: "m365",
                    text: PROMPT.to_owned(),
                })
                .await;
        });
        Ok(())
    }
}
