//! Permanent in-process webhook receiver share (design 231 §1).
//!
//! A receiver share mounts `https://events.<name>.<domain>/` with `Source::Receiver`,
//! `Access::Public`, `interstitial: false`, and `expires_ms: None`. Incoming visitor requests
//! skip the interstitial/password gate and dispatch directly to the process-wide
//! [`ReceiverHandler`] registered via [`install_handler`].

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

pub use http::{Request, Response};
pub use jsonrpsee::Extensions;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use share_proto::names;

use crate::engine::{Consent, Engine};
use crate::model::{Share, ShareState, Source, StoppedBy};

/// Reserved sub-label for the permanent webhook receiver host (`events.<name>.<domain>`).
pub const RECEIVER_LABEL: &str = "events";

/// Request body handed to [`ReceiverHandler::handle`].
///
/// Uses the share crate's [`crate::proxy::Body`] (`UnsyncBoxBody<Bytes, BoxError>`) so
/// [`crate::proxy::Proxy::handle`] stays generic over both `hyper::body::Incoming` (live visitor
/// connections) and in-memory test bodies.
pub type ReqBody = crate::proxy::Body;

/// Response body returned by [`ReceiverHandler::handle`], matching [`crate::proxy::Body`].
pub type RespBody = crate::proxy::Body;

/// In-process HTTP handler for `Source::Receiver` mounts.
#[async_trait::async_trait]
pub trait ReceiverHandler: Send + Sync + 'static {
    /// Handle one request routed to a receiver share.
    ///
    /// `rest` is the path on the events host (e.g. `"/k7Qx2mPa9rTe4vWb"`), with the
    /// URI query string included when present.
    async fn handle(
        &self,
        req: Request<ReqBody>,
        rest: &str,
        visitor: SocketAddr,
    ) -> Response<RespBody>;
}

static HANDLER: OnceLock<Arc<dyn ReceiverHandler>> = OnceLock::new();

/// Install the process-wide receiver handler. The first call wins; later calls return `false`.
pub fn install_handler(h: Arc<dyn ReceiverHandler>) -> bool {
    HANDLER.set(h).is_ok()
}

/// The installed process-wide receiver handler, if any.
pub(crate) fn handler() -> Option<Arc<dyn ReceiverHandler>> {
    HANDLER.get().cloned()
}

/// Proof of an owner human press, minted only by owner-RPC code.
///
/// Carries a [`Consent`] equivalent to [`Consent::of_press`] so publishing the receiver share
/// records a local `share_approvals` row and passes `may_mount` across restarts.
#[derive(Clone, Debug)]
pub struct OwnerPress {
    pub(crate) consent: Consent,
    pub(crate) via: String,
}

impl OwnerPress {
    /// Mint proof of an owner human press from an owner-RPC call's extensions.
    ///
    /// Applies the same owner check as the share RPC (`rpc_core::owner` + `Consent::of_press`):
    /// unauthenticated, guest, closed, and internal (agent/MCP/ACP/forwarded) peers are refused.
    /// `via` is a short label such as `"settings"`.
    pub fn from_rpc(ext: &Extensions, via: &str) -> Result<Self, String> {
        let peer = rpc_core::owner(ext).map_err(|e| e.message().to_owned())?;
        if peer.is_internal() {
            return Err("owner human press required".into());
        }
        if peer.is_closed() {
            return Err("connection closed".into());
        }
        let consent =
            Consent::of_press(ext).ok_or_else(|| "owner human press required".to_owned())?;
        let via = via.trim();
        let via = if via.is_empty() {
            "settings".to_owned()
        } else {
            via.to_owned()
        };
        Ok(Self { consent, via })
    }

    #[cfg(test)]
    pub(crate) fn test(via: &str) -> Self {
        Self {
            consent: Consent::test(),
            via: via.to_owned(),
        }
    }
}

/// Public status of the mesh's webhook receiver share.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ReceiverInfo {
    /// Receiver host (`events.<name>.<domain>`), empty when `state == "none"`.
    pub host: String,
    /// Base URL without trailing slash (`https://events.<name>.<domain>`), empty when `state == "none"`.
    pub url_base: String,
    /// Hosting engine id, empty when `state == "none"`.
    pub engine: String,
    /// `"live" | "pending" | "offline" | "stopped" | "none"`.
    pub state: String,
    /// Underlying share id, if a receiver share exists.
    pub share_id: Option<String>,
}

impl ReceiverInfo {
    fn none() -> Self {
        Self {
            host: String::new(),
            url_base: String::new(),
            engine: String::new(),
            state: "none".into(),
            share_id: None,
        }
    }
}

fn info_from_share(s: &Share) -> ReceiverInfo {
    let path = s.path.trim_end_matches('/');
    ReceiverInfo {
        host: s.host.clone(),
        url_base: format!("https://{}{path}", s.host),
        engine: s.engine.clone(),
        state: s.state.as_str().to_owned(),
        share_id: Some(s.id.clone()),
    }
}

/// Create (or return) the permanent receiver share on this engine when it has not been turned
/// off. Idempotent.
///
/// Respects the persistent "receiver off" intent recorded by [`disable`]: when off, returns the
/// current status without creating or mounting a share. Only [`enable`] clears the off intent.
pub async fn ensure(
    _rt: &runtime::Runtime,
    press: OwnerPress,
    name: Option<String>,
) -> Result<ReceiverInfo, String> {
    let engine = crate::ENGINE
        .get()
        .cloned()
        .ok_or_else(|| "sharing is not running".to_owned())?;
    ensure_on(&engine, press, name).await
}

/// Explicitly enable the permanent receiver share on this engine (owner press). Idempotent.
///
/// Clears any persistent "receiver off" intent recorded by [`disable`], then ensures the
/// receiver share exists using `name` (when given) or the mesh's primary held name.
pub async fn enable(
    _rt: &runtime::Runtime,
    press: OwnerPress,
    name: Option<String>,
) -> Result<ReceiverInfo, String> {
    let engine = crate::ENGINE
        .get()
        .cloned()
        .ok_or_else(|| "sharing is not running".to_owned())?;
    enable_on(&engine, press, name).await
}

/// Stop the mesh's receiver share(s) (by id, [`StoppedBy::User`]) and persist a "receiver off"
/// intent so automatic paths do not turn it back on until [`enable`] is called. Idempotent.
pub async fn disable(_rt: &runtime::Runtime) -> Result<ReceiverInfo, String> {
    let engine = crate::ENGINE
        .get()
        .cloned()
        .ok_or_else(|| "sharing is not running".to_owned())?;
    disable_on(&engine).await
}

/// Current receiver status without changing anything.
pub async fn status(_rt: &runtime::Runtime) -> ReceiverInfo {
    let Some(engine) = crate::ENGINE.get().cloned() else {
        return ReceiverInfo::none();
    };
    status_on(&engine).await
}

/// [`ensure`] against an explicit [`Engine`] (used by [`ensure`] and unit tests).
///
/// Respects `receiver_disabled`: if off, returns current status without enabling.
pub(crate) async fn ensure_on(
    engine: &Engine,
    press: OwnerPress,
    name: Option<String>,
) -> Result<ReceiverInfo, String> {
    let _guard = engine.receiver_lock.lock().await;
    if engine
        .store
        .receiver_disabled()
        .await
        .map_err(|e| format!("{e:#}"))?
    {
        return Ok(status_on(engine).await);
    }
    ensure_unlocked(engine, press, name).await
}

/// [`enable`] against an explicit [`Engine`] (used by [`enable`] and unit tests).
///
/// Clears `receiver_disabled` after verifying owner consent and name validity, restoring it if
/// publishing fails.
pub(crate) async fn enable_on(
    engine: &Engine,
    press: OwnerPress,
    name: Option<String>,
) -> Result<ReceiverInfo, String> {
    let _guard = engine.receiver_lock.lock().await;
    engine
        .still_approved(&press.consent)
        .await
        .map_err(|e| format!("{e:#}"))?;
    if let Some(ref n) = name {
        names::check_label(n).map_err(|e| format!("name: {}", e.reason()))?;
    }
    let was_disabled = engine
        .store
        .receiver_disabled()
        .await
        .map_err(|e| format!("{e:#}"))?;
    if was_disabled {
        engine
            .store
            .set_receiver_disabled(false)
            .await
            .map_err(|e| format!("{e:#}"))?;
    }
    match ensure_unlocked(engine, press, name).await {
        Ok(info) => Ok(info),
        Err(e) => {
            if was_disabled {
                let _ = engine.store.set_receiver_disabled(true).await;
            }
            Err(e)
        }
    }
}

/// [`disable`] against an explicit [`Engine`] (used by [`disable`] and unit tests).
pub(crate) async fn disable_on(engine: &Engine) -> Result<ReceiverInfo, String> {
    let _guard = engine.receiver_lock.lock().await;
    engine
        .store
        .set_receiver_disabled(true)
        .await
        .map_err(|e| format!("{e:#}"))?;
    let all = engine
        .store
        .list(platform::time::now_ms())
        .await
        .map_err(|e| format!("{e:#}"))?;
    let mut local_err: Option<anyhow::Error> = None;
    for s in all
        .into_iter()
        .filter(|s| s.source == Source::Receiver && s.state != ShareState::Stopped)
    {
        if s.engine == engine.engine_id() {
            if let Err(e) = engine.stop(&s.id, StoppedBy::User).await {
                tracing::warn!("share: disable receiver {}: {e:#}", s.id);
                local_err.get_or_insert(e);
            }
        } else if let Err(e) = engine.stop(&s.id, StoppedBy::User).await {
            tracing::warn!(
                "share: disable remote receiver {} on {}: {e:#}",
                s.id,
                s.engine
            );
        }
    }
    if let Some(e) = local_err {
        return Err(format!("{e:#}"));
    }
    Ok(status_on(engine).await)
}

async fn ensure_unlocked(
    engine: &Engine,
    press: OwnerPress,
    name: Option<String>,
) -> Result<ReceiverInfo, String> {
    engine
        .still_approved(&press.consent)
        .await
        .map_err(|e| format!("{e:#}"))?;
    if let Some(ref n) = name {
        names::check_label(n).map_err(|e| format!("name: {}", e.reason()))?;
    }
    let mine = engine.mine().await.map_err(|e| format!("{e:#}"))?;
    if let Some(existing) = mine.iter().find(|s| {
        s.source == Source::Receiver
            && s.path == "/"
            && match &name {
                None => {
                    names::parse_host(&s.host, &s.domain)
                        .ok()
                        .and_then(|p| p.label)
                        .as_deref()
                        == Some(RECEIVER_LABEL)
                }
                Some(want) => s.host == names::host(want, Some(RECEIVER_LABEL), &s.domain),
            }
    }) {
        if existing.state == ShareState::Live
            && !engine.table.routes(&existing.id)
            && engine.may_mount(existing).await
            && let Some(m) = engine.mount(existing).await
        {
            engine.table.insert(m);
            engine.push_routes().await;
            engine.refresh_need().await;
        }
        return Ok(info_from_share(existing));
    }
    let published = engine
        .publish_receiver(name, press.via, press.consent)
        .await
        .map_err(|e| format!("{e:#}"))?;
    Ok(info_from_share(&published.share))
}

/// [`status`] against an explicit [`Engine`] (used by [`status`] and unit tests).
///
/// Reports only this engine's own receiver share (`state == "none"` if only another engine in the
/// mesh has one), so approving an endpoint on a second engine still ensures a local receiver.
pub(crate) async fn status_on(engine: &Engine) -> ReceiverInfo {
    let Ok(all) = engine.store.list(platform::time::now_ms()).await else {
        return ReceiverInfo::none();
    };
    let mine: Vec<&Share> = all
        .iter()
        .filter(|s| s.source == Source::Receiver && s.engine == engine.engine_id())
        .collect();
    let pick = mine
        .iter()
        .find(|s| s.state != ShareState::Stopped)
        .or_else(|| mine.first());
    match pick {
        Some(s) => info_from_share(s),
        None => ReceiverInfo::none(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use http::{Method, StatusCode};
    use http_body_util::{BodyExt as _, Full};

    struct TaggedHandler(&'static str);

    #[async_trait::async_trait]
    impl ReceiverHandler for TaggedHandler {
        async fn handle(
            &self,
            _req: Request<ReqBody>,
            rest: &str,
            visitor: SocketAddr,
        ) -> Response<RespBody> {
            crate::proxy::text(
                StatusCode::ACCEPTED,
                &format!("{}|{rest}|{visitor}", self.0),
            )
        }
    }

    #[test]
    fn owner_press_matches_owner_rpc_and_human_press_rules() {
        let ext = |p: Option<rpc_core::RpcPeer>| {
            let mut x = Extensions::new();
            if let Some(p) = p {
                x.insert(p);
            }
            x
        };
        let (ui, _g1) = rpc_core::RpcPeer::open();
        let (device, _g2) = rpc_core::RpcPeer::open_remote();
        let (guest, _g3) = rpc_core::RpcPeer::open_guest([1; 32], [2; 32]);
        let (closed, g_closed) = rpc_core::RpcPeer::open();
        drop(g_closed);

        let p = OwnerPress::from_rpc(&ext(Some(ui)), "settings").expect("owner desktop socket");
        assert_eq!(p.via, "settings");
        assert_eq!(p.consent.approved_by().surface, crate::engine::PRESS);
        assert!(!p.consent.approved_by().approval_id.is_empty());

        let p2 = OwnerPress::from_rpc(&ext(Some(device)), "  ").expect("paired owner device");
        assert_eq!(p2.via, "settings");

        assert!(OwnerPress::from_rpc(&ext(None), "settings").is_err());
        assert!(OwnerPress::from_rpc(&ext(Some(guest)), "settings").is_err());
        assert!(
            OwnerPress::from_rpc(&ext(Some(rpc_core::RpcPeer::internal())), "settings").is_err()
        );
        assert!(OwnerPress::from_rpc(&ext(Some(closed)), "settings").is_err());
    }

    #[tokio::test]
    async fn install_handler_first_wins_and_proxy_dispatches_through_global_slot() {
        assert!(install_handler(Arc::new(TaggedHandler("first"))));
        assert!(!install_handler(Arc::new(TaggedHandler("second"))));

        let table = Arc::new(crate::routes::Table::default());
        table.insert(crate::routes::Mount {
            share: "rx-global".into(),
            host: "events.sky.tun.zip".into(),
            prefix: String::new(),
            source: Source::Receiver,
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
            .uri("/ep123?k=v")
            .header("host", "events.sky.tun.zip")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let visitor: SocketAddr = "203.0.113.9:12345".parse().unwrap();
        let resp = proxy.handle(req, visitor, "events.sky.tun.zip").await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        assert_eq!(
            resp.into_body().collect().await.unwrap().to_bytes(),
            "first|/ep123?k=v|203.0.113.9:12345"
        );
    }

    #[tokio::test]
    async fn status_on_reports_only_this_engines_receiver() {
        let dir = tempfile::Builder::new()
            .prefix("rx-status")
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

        let peer_rx = Share {
            id: "rx-peer".into(),
            engine: "engine-a".into(),
            edge: "edge-1".into(),
            host: "events.peer.tun.zip".into(),
            domain: "tun.zip".into(),
            path: "/".into(),
            url: "https://events.peer.tun.zip/".into(),
            source: Source::Receiver,
            access: crate::model::Access::Public,
            interstitial: false,
            state: ShareState::Live,
            created_ms: 1,
            live_ms: Some(1),
            expires_ms: None,
            created_by: crate::model::CreatedBy::Settings("settings".into()),
            approved_by: crate::model::ApprovedBy {
                approval_id: "ap-1".into(),
                surface: crate::engine::PRESS.into(),
            },
            stopped_ms: None,
            stopped_by: None,
        };
        engine.store.put(&peer_rx).await.unwrap();

        // Only another engine has a receiver -> this engine reports "none".
        let st = status_on(&engine).await;
        assert_eq!(st, ReceiverInfo::none());

        // Once this engine has its own receiver, status_on reports it.
        let own_rx = Share {
            id: "rx-local".into(),
            engine: "engine-b".into(),
            host: "events.local.tun.zip".into(),
            url: "https://events.local.tun.zip/".into(),
            ..peer_rx
        };
        engine.store.put(&own_rx).await.unwrap();
        let st2 = status_on(&engine).await;
        assert_eq!(st2.state, "live");
        assert_eq!(st2.host, "events.local.tun.zip");
        assert_eq!(st2.url_base, "https://events.local.tun.zip");
        assert_eq!(st2.engine, "engine-b");
        assert_eq!(st2.share_id.as_deref(), Some("rx-local"));
    }
}
