//! In-process MCP server share over the public edge (design 237).
//!
//! An edge MCP share mounts `https://mcp.<name>.<domain>/mcp` with `Source::Mcp`,
//! `Access::Public` (authenticated by bearer token inside [`McpHandler`]), `interstitial: false`,
//! and a finite expiry (`1h | 8h | 24h | 7d`, default `8h`). Unlike [`crate::receiver`], it is a
//! temporary interactive data-access exposure: `share_stop("all")`, switching sharing off, expiry,
//! and engine restart (`stop_at_start`) all stop it.

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

pub use http::{Request, Response};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use share_proto::names;

use crate::config::Expiry;
use crate::engine::Engine;
use crate::model::{Share, ShareState, Source, StoppedBy};
use crate::receiver::OwnerPress;

/// Reserved sub-label for the edge MCP server host (`mcp.<name>.<domain>`).
pub const MCP_LABEL: &str = "mcp";

/// Request body handed to [`McpHandler::handle`].
pub type ReqBody = crate::proxy::Body;

/// Response body returned by [`McpHandler::handle`], matching [`crate::proxy::Body`].
pub type RespBody = crate::proxy::Body;

/// In-process HTTP handler for `Source::Mcp` mounts.
#[async_trait::async_trait]
pub trait McpHandler: Send + Sync + 'static {
    /// Handle one visitor request routed to this engine's edge MCP share.
    ///
    /// `rest` is the path on the `mcp.<name>.<domain>` host (e.g. `"/mcp"`), with the
    /// URI query string included when present.
    async fn handle(
        &self,
        req: Request<ReqBody>,
        rest: &str,
        visitor: SocketAddr,
    ) -> Response<RespBody>;

    /// Called when this engine stops a `Source::Mcp` share (via `mcp_edge_disable`,
    /// `share_stop`, `share_stop("all")`, switch-off, expiry, or edge kill) so the handler
    /// can cancel active remote sessions and clear in-memory credentials.
    fn on_stopped(&self) {}
}

static HANDLER: OnceLock<Arc<dyn McpHandler>> = OnceLock::new();

/// Install the process-wide edge MCP handler. The first call wins; later calls return `false`.
pub fn install_handler(h: Arc<dyn McpHandler>) -> bool {
    HANDLER.set(h).is_ok()
}

/// The installed process-wide edge MCP handler, if any.
pub(crate) fn handler() -> Option<Arc<dyn McpHandler>> {
    HANDLER.get().cloned()
}

/// Share-layer status of this engine's edge MCP exposure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpShareInfo {
    /// `"off" | "pending" | "live" | "offline"`.
    pub state: String,
    /// Public host (`mcp.<name>.<domain>`), or `None` when off.
    pub host: Option<String>,
    /// Public MCP URL (`https://mcp.<name>.<domain>/mcp`), or `None` when off.
    pub url: Option<String>,
    /// Hosting engine id, or `None` when off.
    pub engine: Option<String>,
    /// Underlying share id, or `None` when off.
    pub share_id: Option<String>,
    /// Expiry timestamp in Unix ms; `None` when off or not live yet.
    pub expires_ms: Option<u64>,
    /// First-live timestamp in Unix ms; `None` when off or not live yet.
    pub live_ms: Option<u64>,
    /// Whether public sharing is enabled in Settings › Sharing.
    pub sharing_enabled: bool,
    /// Whether a sharing edge is configured.
    pub edge_configured: bool,
}

impl McpShareInfo {
    fn off(sharing_enabled: bool, edge_configured: bool) -> Self {
        Self {
            state: "off".into(),
            host: None,
            url: None,
            engine: None,
            share_id: None,
            expires_ms: None,
            live_ms: None,
            sharing_enabled,
            edge_configured,
        }
    }
}

fn info_from_share(s: &Share, sharing_enabled: bool, edge_configured: bool) -> McpShareInfo {
    McpShareInfo {
        state: s.state.as_str().to_owned(),
        host: Some(s.host.clone()),
        url: Some(format!("https://{}/mcp", s.host)),
        engine: Some(s.engine.clone()),
        share_id: Some(s.id.clone()),
        expires_ms: s.expires_ms,
        live_ms: s.live_ms,
        sharing_enabled,
        edge_configured,
    }
}

/// Run [`Engine::publish_precheck`] (sharing on, edge configured and attached, terms accepted)
/// before consent or token minting.
pub async fn precheck(name: Option<&str>) -> anyhow::Result<()> {
    let engine = crate::ENGINE
        .get()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("sharing is not running"))?;
    precheck_on(&engine, name).await
}

/// [`precheck`] against an explicit [`Engine`] (used by [`precheck`] and unit tests).
pub(crate) async fn precheck_on(engine: &Engine, name: Option<&str>) -> anyhow::Result<()> {
    if let Some(n) = name {
        names::check_label(n).map_err(|e| anyhow::anyhow!("name: {}", e.reason()))?;
    }
    engine.publish_precheck(name).await
}

/// Publish (or return the active) edge MCP share on this engine under an owner human press.
///
/// Runs [`Engine::publish_precheck`] before consent/publishing and serializes on `engine.mcp_lock`
/// so at most one active `Source::Mcp` share exists on this engine.
pub async fn enable(
    press: OwnerPress,
    expiry: Option<Expiry>,
    name: Option<String>,
) -> anyhow::Result<McpShareInfo> {
    let engine = crate::ENGINE
        .get()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("sharing is not running"))?;
    enable_on(&engine, press, expiry, name).await
}

/// Stop any active edge MCP share on this engine (`StoppedBy::User`). Idempotent and never gated.
pub async fn disable() -> anyhow::Result<McpShareInfo> {
    let engine = crate::ENGINE
        .get()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("sharing is not running"))?;
    disable_on(&engine).await
}

/// Current edge MCP share status on this engine without modifying state.
pub async fn status() -> McpShareInfo {
    let Some(engine) = crate::ENGINE.get().cloned() else {
        return McpShareInfo::off(false, false);
    };
    status_on(&engine).await
}

async fn settings_flags(engine: &Engine) -> (bool, bool) {
    let sharing_enabled = engine.store.enabled().await.unwrap_or(false);
    let edge_configured = engine
        .store
        .edge()
        .await
        .map(|e| !e.tickets().is_empty())
        .unwrap_or(false);
    (sharing_enabled, edge_configured)
}

/// [`enable`] against an explicit [`Engine`] (used by [`enable`] and unit tests).
pub(crate) async fn enable_on(
    engine: &Engine,
    press: OwnerPress,
    expiry: Option<Expiry>,
    name: Option<String>,
) -> anyhow::Result<McpShareInfo> {
    let _guard = engine.mcp_lock.lock().await;
    precheck_on(engine, name.as_deref()).await?;
    engine.still_approved(&press.consent).await?;

    let mine = engine.mine().await?;
    if let Some(existing) = mine.iter().find(|s| s.source == Source::Mcp) {
        if existing.state == ShareState::Live
            && !engine.table.routes(&existing.id)
            && engine.may_mount(existing).await
            && let Some(m) = engine.mount(existing).await
        {
            engine.table.insert(m);
            engine.push_routes().await;
            engine.refresh_need().await;
        }
        let (sharing_enabled, edge_configured) = settings_flags(engine).await;
        return Ok(info_from_share(existing, sharing_enabled, edge_configured));
    }

    let expiry = expiry.unwrap_or(Expiry::H8);
    let published = engine
        .publish_mcp(expiry, name, press.via, press.consent)
        .await?;
    let (sharing_enabled, edge_configured) = settings_flags(engine).await;
    Ok(info_from_share(
        &published.share,
        sharing_enabled,
        edge_configured,
    ))
}

/// [`disable`] against an explicit [`Engine`] (used by [`disable`] and unit tests).
pub(crate) async fn disable_on(engine: &Engine) -> anyhow::Result<McpShareInfo> {
    let _guard = engine.mcp_lock.lock().await;
    let mine = engine.mine().await?;
    let mut first_err: Option<anyhow::Error> = None;
    for s in mine.into_iter().filter(|s| s.source == Source::Mcp) {
        if let Err(e) = engine.stop(&s.id, StoppedBy::User).await {
            tracing::warn!("share: disable mcp {}: {e:#}", s.id);
            first_err.get_or_insert(e);
        }
    }
    if let Some(e) = first_err {
        return Err(e);
    }
    Ok(status_on(engine).await)
}

/// [`status`] against an explicit [`Engine`] (used by [`status`] and unit tests).
///
/// Reports only this engine's own active (non-stopped) `Source::Mcp` share.
pub(crate) async fn status_on(engine: &Engine) -> McpShareInfo {
    let (sharing_enabled, edge_configured) = settings_flags(engine).await;
    let Ok(mine) = engine.mine().await else {
        return McpShareInfo::off(sharing_enabled, edge_configured);
    };
    match mine.iter().find(|s| s.source == Source::Mcp) {
        Some(s) => info_from_share(s, sharing_enabled, edge_configured),
        None => McpShareInfo::off(sharing_enabled, edge_configured),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use http::{Method, StatusCode};
    use http_body_util::{BodyExt as _, Full};

    struct TaggedMcpHandler(&'static str);

    #[async_trait::async_trait]
    impl McpHandler for TaggedMcpHandler {
        async fn handle(
            &self,
            _req: Request<ReqBody>,
            rest: &str,
            visitor: SocketAddr,
        ) -> Response<RespBody> {
            crate::proxy::text(StatusCode::OK, &format!("{}|{rest}|{visitor}", self.0))
        }
    }

    #[tokio::test]
    async fn install_handler_first_wins_and_proxy_dispatches_through_global_slot() {
        assert!(install_handler(Arc::new(TaggedMcpHandler("first"))));
        assert!(!install_handler(Arc::new(TaggedMcpHandler("second"))));

        let table = Arc::new(crate::routes::Table::default());
        table.insert(crate::routes::Mount {
            share: "mcp-global".into(),
            host: "mcp.sky.tun.zip".into(),
            prefix: String::new(),
            source: Source::Mcp,
            access: crate::model::Access::Public,
            interstitial: false,
            domain: "tun.zip".into(),
            dir: None,
        });
        let proxy = crate::proxy::Proxy {
            table,
            ports: crate::sources::PortGuard {
                own: Arc::new(crate::sources::NoOwnPorts),
                process: Arc::new(crate::sources::NotTheuth),
            },
            gate: Arc::new(crate::gate::Gate::new(cookie::Key::generate())),
        };
        let req = Request::builder()
            .method(Method::POST)
            .uri("/mcp?k=v")
            .header("host", "mcp.sky.tun.zip")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let visitor: SocketAddr = "203.0.113.9:12345".parse().unwrap();
        let resp = proxy.handle(req, visitor, "mcp.sky.tun.zip").await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.into_body().collect().await.unwrap().to_bytes(),
            "first|/mcp?k=v|203.0.113.9:12345"
        );
    }

    #[tokio::test]
    async fn status_on_reports_only_this_engines_active_mcp_share() {
        let dir = tempfile::Builder::new()
            .prefix("mcp-status")
            .tempdir()
            .unwrap();
        let store = crate::store::Store::open(&dir.path().join("share.sqlite"))
            .await
            .unwrap();
        let hooks = crate::engine::Hooks {
            dialer: None,
            delegation: None,
            name_keys: None,
            own_ports: Arc::new(crate::sources::NoOwnPorts),
            process: Arc::new(crate::sources::NotTheuth),
        };
        let engine = Engine::new(
            crate::config::ShareConfig::default(),
            store,
            dir.path().to_path_buf(),
            "engine-b".into(),
            hooks,
            None,
        )
        .unwrap();

        let peer_mcp = Share {
            id: "mcp-peer".into(),
            engine: "engine-a".into(),
            edge: "edge-1".into(),
            host: "mcp.peer.tun.zip".into(),
            domain: "tun.zip".into(),
            path: "/".into(),
            url: "https://mcp.peer.tun.zip/mcp".into(),
            source: Source::Mcp,
            access: crate::model::Access::Public,
            interstitial: false,
            state: ShareState::Live,
            created_ms: 1,
            live_ms: Some(10),
            expires_ms: Some(1000),
            created_by: crate::model::CreatedBy::Settings("settings".into()),
            approved_by: crate::model::ApprovedBy {
                approval_id: "ap-1".into(),
                surface: crate::engine::PRESS.into(),
            },
            stopped_ms: None,
            stopped_by: None,
        };
        engine.store.put(&peer_mcp).await.unwrap();

        // Only another engine has an MCP share -> this engine reports "off".
        let st = status_on(&engine).await;
        assert_eq!(st.state, "off");
        assert!(st.host.is_none());
        assert!(st.url.is_none());
        assert!(st.share_id.is_none());
        assert!(!st.sharing_enabled);
        assert!(st.edge_configured);

        // Once this engine has its own live MCP share, status_on reports it.
        let own_mcp = Share {
            id: "mcp-local".into(),
            engine: "engine-b".into(),
            host: "mcp.local.tun.zip".into(),
            url: "https://mcp.local.tun.zip/mcp".into(),
            ..peer_mcp.clone()
        };
        engine.store.put(&own_mcp).await.unwrap();
        let st2 = status_on(&engine).await;
        assert_eq!(st2.state, "live");
        assert_eq!(st2.host.as_deref(), Some("mcp.local.tun.zip"));
        assert_eq!(st2.url.as_deref(), Some("https://mcp.local.tun.zip/mcp"));
        assert_eq!(st2.engine.as_deref(), Some("engine-b"));
        assert_eq!(st2.share_id.as_deref(), Some("mcp-local"));
        assert_eq!(st2.live_ms, Some(10));
        assert_eq!(st2.expires_ms, Some(1000));

        // Stopped MCP share -> reports "off".
        let stopped_mcp = Share {
            state: ShareState::Stopped,
            stopped_ms: Some(200),
            stopped_by: Some(StoppedBy::User),
            ..own_mcp
        };
        engine.store.put(&stopped_mcp).await.unwrap();
        let st3 = status_on(&engine).await;
        assert_eq!(st3.state, "off");
        assert!(st3.share_id.is_none());
    }
}
