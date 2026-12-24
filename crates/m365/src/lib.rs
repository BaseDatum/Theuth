//! Microsoft 365 tools for agents (CONTRACT.md): calendar, people, mail, files and Teams tools
//! over Microsoft Graph and Outlook REST, through one of two sign-ins (`m365.backend`): bearer
//! tokens the theuth desktop app captures from Outlook on the web (no app registration), or
//! theuth's own direct sign-in as "Microsoft Graph Command Line Tools" (Graph only).
//!
//! - [`token`]: the [`TokenSource`] trait and [`Resource`].
//! - [`backend`]: the [`M365Backend`] seam, [`BackendKind`], per-family routes, [`DirectBackend`].
//! - [`client`]: [`GraphClient`] (401 retry, throttling, paging, origin pinning).
//! - [`host`]: [`EngineTokenSource`], tokens from the desktop over [`wire`] events + [`rpc`].
//! - [`latch`]: the engine-wide sign-in failure latch (no automatic retry of a failed sign-in).
//! - [`tools`]: one module per family; [`tools::all`] is what the plugin registers.

pub mod alert;
pub mod backend;
pub mod client;
pub mod host;
pub mod latch;
pub mod rpc;
pub mod token;
pub mod tools;
pub mod wire;

use std::sync::{Arc, OnceLock};

use parking_lot::{Mutex, RwLock};
use runtime::Runtime;
use serde::{Deserialize, Serialize};

pub use backend::{
    BackendKind, BackendStatus, DirectBackend, DirectConfig, Family, M365Backend, Route,
    TokenBackend,
};
pub use client::{GraphClient, GraphError, Paged};
pub use host::EngineTokenSource;
pub use latch::LatchInfo;
pub use rpc::rpc_module;
pub use token::{Resource, TokenError, TokenSource};

/// The client tools use; swapped live when the backend changes (calls in flight finish on the
/// client they started with).
static CLIENT: RwLock<Option<Arc<GraphClient>>> = RwLock::new(None);

/// What the running plugin built: both clients, so a backend switch is a pointer swap.
struct Engine {
    rt: Runtime,
    browser: Arc<GraphClient>,
    direct: Arc<GraphClient>,
    direct_backend: Arc<DirectBackend>,
    config: Mutex<M365Config>,
}

static ENGINE: OnceLock<Engine> = OnceLock::new();

/// Install the engine's client (the plugin does, once per process); `false` if one was already set.
pub fn install(client: Arc<GraphClient>) -> bool {
    let mut c = CLIENT.write();
    if c.is_some() {
        return false;
    }
    *c = Some(client);
    true
}

/// Replace the installed client; the previous one, if any.
pub fn swap_client(client: Arc<GraphClient>) -> Option<Arc<GraphClient>> {
    CLIENT.write().replace(client)
}

/// The installed client, if the plugin started.
#[must_use]
pub fn client_handle() -> Option<Arc<GraphClient>> {
    CLIENT.read().clone()
}

/// The running plugin's `m365:` settings (as read at start, then as the setters changed them);
/// `None` when the plugin did not start (or `m365.enabled` is false).
#[must_use]
pub fn config() -> Option<M365Config> {
    ENGINE.get().map(|e| e.config.lock().clone())
}

/// Change the running plugin's settings copy (the caller writes config.yaml); `false` when the
/// plugin is not running.
pub fn update_config(f: impl FnOnce(&mut M365Config)) -> bool {
    let Some(e) = ENGINE.get() else { return false };
    f(&mut e.config.lock());
    true
}

/// The direct backend, when the plugin is running.
#[must_use]
pub fn direct() -> Option<Arc<DirectBackend>> {
    ENGINE.get().map(|e| e.direct_backend.clone())
}

/// Status of the installed backend (never starts a sign-in).
pub async fn status() -> Option<BackendStatus> {
    let c = client_handle()?;
    Some(c.backend().status().await)
}

/// Switch the live client to backend `kind` and clear the sign-in latch; its status. `None` when
/// the plugin is not running (the caller's saved config applies at the next start).
pub async fn set_backend(kind: BackendKind) -> Option<BackendStatus> {
    let e = ENGINE.get()?;
    let c = match kind {
        BackendKind::Browser => e.browser.clone(),
        BackendKind::Direct => e.direct.clone(),
    };
    swap_client(c.clone());
    e.config.lock().backend = kind;
    latch::shared(&e.rt).clear("backend switched");
    tracing::info!(target: "m365", backend = kind.as_str(), "Microsoft 365 backend switched");
    Some(c.backend().status().await)
}

/// `m365.writes` changed: the next direct sign-in asks for the write scopes too (or no longer).
/// Registering the write tools is [`tools::apply_writes`].
pub fn set_writes(on: bool) {
    if let Some(e) = ENGINE.get() {
        e.direct_backend.set_writes(on);
        e.config.lock().writes = on;
    }
}

fn not_running() -> GraphError {
    GraphError::Other(
        "the Microsoft 365 tools are not running in this engine (m365.enabled is false)".into(),
    )
}

/// The user pressed "Sign in" for the direct backend: [`DirectBackend::direct_sign_in`], then the
/// explicit-sign-in reset (latch, timed-out Attention item, `m365.signed-in`).
pub async fn direct_sign_in() -> Result<BackendStatus, GraphError> {
    let e = ENGINE.get().ok_or_else(not_running)?;
    let st = e.direct_backend.direct_sign_in().await?;
    host::signin_reset(&e.rt).await;
    Ok(st)
}

/// Forget the direct sign-in ([`DirectBackend::sign_out`]).
pub async fn direct_sign_out() -> Result<(), GraphError> {
    let e = ENGINE.get().ok_or_else(not_running)?;
    e.direct_backend.sign_out().await
}

/// `m365:` config section. Every field is optional; the defaults work on a clean install.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct M365Config {
    /// `false` registers no tools. Default `true`.
    pub enabled: Option<bool>,
    /// Microsoft Graph API root. Default [`client::GRAPH_BASE`].
    pub graph_base: Option<String>,
    /// Outlook REST API root. Default [`client::OUTLOOK_BASE`].
    pub outlook_base: Option<String>,
    /// How long a tool waits, after the desktop claims a token request, for the user to sign in.
    /// Default 600.
    pub signin_wait_secs: Option<u64>,
    /// Which sign-in the tools use: `browser` (default) or `direct`.
    pub backend: BackendKind,
    /// Register the write tools (and ask for the write scopes on the direct sign-in). Default off.
    pub writes: bool,
    /// Put the send-type write tools into `tools.always_ask`. Default on.
    pub always_ask_sends: bool,
    /// `m365.direct`: tenant and scopes of the direct sign-in.
    pub direct: DirectConfig,
}

impl Default for M365Config {
    fn default() -> Self {
        Self {
            enabled: None,
            graph_base: None,
            outlook_base: None,
            signin_wait_secs: None,
            backend: BackendKind::Browser,
            writes: false,
            always_ask_sends: true,
            direct: DirectConfig::default(),
        }
    }
}

impl M365Config {
    /// [`Self::signin_wait_secs`] as a duration (at least 1 s).
    #[must_use]
    pub fn signin_wait(&self) -> std::time::Duration {
        self.signin_wait_secs.map_or(host::CLAIMED_WAIT, |s| {
            std::time::Duration::from_secs(s.max(1))
        })
    }
}

/// What the agent reads about these tools (the plugin's prompt block).
pub const PROMPT: &str = "The m365_* tools reach the user's Microsoft 365 (Outlook mail and \
calendar, people, OneDrive/SharePoint files, Teams) through the sign-in the user chose in Settings: \
the theuth desktop app's browser sign-in, or theuth's direct sign-in. Times are in the user's local \
zone with offset. When a result says `truncated`, narrow the time range or query instead of paging \
blindly. Ids come from the tool that listed them; do not mix ids from results with a different \
`backend`. When write tools are present, draft first: use m365_mail_draft (or `draft: true`) unless \
the user clearly asked to send; sends, replies, forwards, invitations, responses and chat messages \
may ask the user first. If a tool says the Microsoft 365 sign-in failed or is not signed in, tell \
the user exactly what it says and stop: do not call Microsoft 365 tools again until they have \
signed in.";

/// Declare the token round-trip events.
pub async fn declare_wire(rt: &Runtime) -> anyhow::Result<()> {
    use ::wire::RuntimeWire as _;
    rt.register_wire_event::<wire::M365TokenRequest>().await?;
    rt.register_wire_event::<wire::M365TokenInvalidate>()
        .await?;
    rt.register_wire_event::<wire::M365SigninShow>().await?;
    rt.register_wire_event::<wire::M365TokenCancel>().await?;
    rt.register_wire_event::<wire::M365SignedIn>().await
}

/// Engine plugin: builds a [`GraphClient`] per backend (the browser one on an
/// [`EngineTokenSource`], the direct one on a [`DirectBackend`]), installs the one `m365.backend`
/// names, and registers every family's tools (the write tools when `m365.writes` is on).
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
        let latch = latch::shared(rt);
        let source = EngineTokenSource::new(rt.clone());
        let signin_wait_s = source.signin_wait().as_secs();
        tokio::spawn(alert::register(rt.clone(), source.alert()));
        let tokens: Arc<dyn TokenSource> = Arc::new(source);
        let browser_backend: Arc<dyn M365Backend> =
            Arc::new(TokenBackend::new(tokens.clone()).with_latch(latch.clone()));
        let browser = Arc::new(GraphClient::with_parts(
            browser_backend,
            tokens,
            graph,
            outlook,
        ));
        let direct_backend = Arc::new(DirectBackend::new(cfg.direct.clone(), cfg.writes, latch));
        let direct = Arc::new(GraphClient::with_backend(
            direct_backend.clone(),
            graph,
            outlook,
        ));
        let active = match cfg.backend {
            BackendKind::Browser => browser.clone(),
            BackendKind::Direct => direct.clone(),
        };
        let (backend, writes, always_ask_sends) = (cfg.backend, cfg.writes, cfg.always_ask_sends);
        if ENGINE
            .set(Engine {
                rt: rt.clone(),
                browser,
                direct,
                direct_backend,
                config: Mutex::new(cfg.clone()),
            })
            .is_err()
        {
            tracing::warn!(target: "m365", "Microsoft 365 plugin started twice; keeping the first");
        }
        swap_client(active);
        let tools = tools::all();
        tracing::info!(target: "m365", graph, outlook, signin_wait_s, backend = backend.as_str(), writes, tools = tools.len(), "Microsoft 365 tools starting");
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
            if let Err(e) = tools::apply_writes(&reg, writes, always_ask_sends).await {
                tracing::warn!(target: "m365", error = %e, "m365 write tools not registered");
            }
        });
        Ok(())
    }
}
