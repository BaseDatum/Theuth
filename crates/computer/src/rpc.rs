use std::sync::Arc;

use crate as computer;
use crate::window_hub::{
    EngineTarget, check_mutate_policy, check_read_policy, resolve_engine_peer,
};
use agent::rpc_forward::{self, Forwarded};
use agent::rpc_support::RpcServerExt;
use browser::{BROWSER_ACTOR, Browsers, Screenshot};
use computer::{
    COMPUTER_ACTOR, CallerKind, Computer, GetWindowHub, Permissions, ScreenContext, WindowHub,
};
use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::types::ErrorObjectOwned;
use rpc_core::{NOT_RUNNING, Server, ask, failed, lookup, owner, peer, send};
use runtime::SessionId;
use winstream::{
    ControlMode, ControlModeReply, HostError, WindowId, WindowInputEvent, WindowInputReply,
    WindowOpenReply, WindowOpenReq, WindowResizeReply, WindowSummary, split_engine_prefix,
};

#[rpc_core_macros::rpc_descriptors(owner = "computer", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait ScreensApi {
    /// Current page of `session`'s embedded browser as a base64 PNG for a live
    /// view (23 §3.2); `None` when the session has no live isolate or no open
    /// page. Polling never spawns an isolate.
    #[method(name = "browser_screenshot", with_extensions)]
    async fn browser_screenshot(&self, session: SessionId) -> RpcResult<Option<String>>;
    /// Computer-control permissions and attached displays (design doc 27 §6);
    /// errors with "actor not running" when `computer.enabled` is false.
    #[method(name = "computer_permissions")]
    async fn computer_permissions(&self) -> RpcResult<computer::PermissionStatus>;
    /// Capture the displays a pointer path visited, draw the path, read the
    /// accessibility tree under it, write the images under
    /// `<data_dir>/attachments/`, answer the `[screen …]` lines (design doc
    /// 96 §6.3). Local peers only; "disabled" when `computer.enabled` is
    /// false; a Screen Recording denial names the process.
    #[method(name = "screen_context", with_extensions)]
    async fn screen_context(
        &self,
        req: computer::ScreenContextReq,
    ) -> RpcResult<computer::ScreenContextReply>;

    /// List non-self discoverable native windows on this host or a paired mesh `engine` (240 §3.2).
    #[method(name = "window_list", with_extensions)]
    async fn window_list(
        &self,
        app: Option<String>,
        engine: Option<String>,
    ) -> RpcResult<Vec<WindowSummary>>;

    /// Open a live native window stream, returning loopback `ws_url` for local clients,
    /// initial geometry, negotiated codec, and unified capabilities (240 §3.2).
    #[method(name = "window_open", with_extensions)]
    async fn window_open(&self, req: WindowOpenReq) -> RpcResult<WindowOpenReply>;

    /// Explicitly tear down an active window stream by `stream_id` (240 §3.2).
    #[method(name = "window_close", with_extensions)]
    async fn window_close(&self, stream_id: String, engine: Option<String>) -> RpcResult<()>;

    /// Deliver one pointer, scroll, or keyboard event to `window_id` (240 §3.2).
    #[method(name = "window_input", with_extensions)]
    async fn window_input(
        &self,
        window_id: String,
        event: WindowInputEvent,
        engine: Option<String>,
    ) -> RpcResult<WindowInputReply>;

    /// Best-effort programmatic resize of `window_id` returning clamped actual dimensions (240 §3.2).
    #[method(name = "window_resize", with_extensions)]
    async fn window_resize(
        &self,
        window_id: String,
        width: f64,
        height: f64,
        engine: Option<String>,
    ) -> RpcResult<WindowResizeReply>;

    /// Raise/focus `window_id`; when `pop_out` is `Some(true)`, restore it back to the main display (240 §3.2).
    #[method(name = "window_focus", with_extensions)]
    async fn window_focus(
        &self,
        window_id: String,
        pop_out: Option<bool>,
        engine: Option<String>,
    ) -> RpcResult<()>;

    /// Switch pane control mode between `"pid"` (background) and `"hid"` ("Take control") (240 §3.2).
    #[method(name = "window_control_mode", with_extensions)]
    async fn window_control_mode(
        &self,
        window_id: String,
        mode: ControlMode,
        engine: Option<String>,
    ) -> RpcResult<ControlModeReply>;

    /// Force an immediate IDR keyframe on the active video encoder for `window_id` (240 §3.2).
    #[method(name = "window_request_idr", with_extensions)]
    async fn window_request_idr(&self, window_id: String, engine: Option<String>) -> RpcResult<()>;

    /// Inspect whether whole-desktop viewing is available on this host or a paired mesh `engine`,
    /// its attached displays, OS capture/input permissions, and live viewer count.
    /// Pass `prompt_permission = Some(true)` to surface the OS capture permission prompt on the
    /// target node if permission is missing. Owner-only.
    #[method(name = "desktop_status", with_extensions)]
    async fn desktop_status(
        &self,
        engine: Option<String>,
        prompt_permission: Option<bool>,
    ) -> RpcResult<computer::DesktopStatus>;

    /// Immediately disconnect all active local whole-desktop viewer streams on this host node
    /// (invoked from the node's viewing indicator pill or tray menu). Returns the number of
    /// streams stopped. Owner-only.
    #[method(name = "desktop_stop_viewing", with_extensions)]
    async fn desktop_stop_viewing(&self) -> RpcResult<u32>;
}

/// Classify the authenticated RPC caller (`Local` vs `RemoteOwner`), rejecting guests and
/// unauthenticated requests with `UNAUTHORIZED` (240 §3.2, §3.3).
pub(crate) fn classify_caller(ext: &Extensions) -> RpcResult<CallerKind> {
    let p = owner(ext)?;
    if p.remote() || ext.get::<Forwarded>().is_some() {
        Ok(CallerKind::RemoteOwner)
    } else {
        Ok(CallerKind::Local)
    }
}

async fn lookup_hub() -> RpcResult<Arc<WindowHub>> {
    let actor = lookup::<Computer>(COMPUTER_ACTOR).map_err(|e| match e.code() {
        NOT_RUNNING => ErrorObjectOwned::owned(NOT_RUNNING, "disabled", None::<()>),
        _ => e,
    })?;
    send(&actor, GetWindowHub).await.map(|h| h.0)
}

fn map_host_err(err: HostError) -> ErrorObjectOwned {
    match err {
        HostError::PermissionDenied(msg) => failed(msg),
        other => failed(other.to_string()),
    }
}

fn resolve_engine_and_wid(window_id: &str, engine: Option<String>) -> (Option<String>, String) {
    let (prefix_engine, bare) = split_engine_prefix(window_id.trim());
    let explicit = engine
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(str::to_owned);
    let effective = explicit.or_else(|| prefix_engine.map(str::to_owned));
    (effective, bare.to_owned())
}

fn enforce_front_door_policy(
    caller: CallerKind,
    policy: computer::RemoteWindowPolicy,
    mutating: bool,
) -> RpcResult<()> {
    if mutating {
        check_mutate_policy(caller, policy).map_err(map_host_err)
    } else {
        check_read_policy(caller, policy)
            .map(|_| ())
            .map_err(map_host_err)
    }
}

/// Resolve an optional `engine` RPC parameter: returns `Ok(None)` when running locally
/// (omitted, `"local"`, forwarded request, or case-insensitive match to this engine's own
/// ID/name), `Ok(Some(peer))` for a paired remote peer, or an error if unknown.
async fn resolve_rpc_target(
    ext: &Extensions,
    engine: Option<&str>,
) -> RpcResult<Option<replica::PeerId>> {
    if ext.get::<Forwarded>().is_some() {
        return Ok(None);
    }
    let Some(raw) = engine.map(str::trim).filter(|e| !e.is_empty()) else {
        return Ok(None);
    };
    match resolve_engine_peer(raw).await {
        EngineTarget::Local => Ok(None),
        EngineTarget::Peer(peer) => Ok(Some(peer)),
        EngineTarget::NotFound => Err(failed(format!("remote engine `{raw}` not found"))),
    }
}

fn parse_window_id(raw: &str) -> RpcResult<WindowId> {
    raw.parse()
        .map_err(|e: winstream::WindowIdError| failed(e.to_string()))
}

#[async_trait]
impl ScreensApiServer for Server {
    async fn browser_screenshot(
        &self,
        ext: &Extensions,
        session: SessionId,
    ) -> RpcResult<Option<String>> {
        self.authorize(ext, session).await?;
        ask::<Browsers, _>(BROWSER_ACTOR, Screenshot { session }).await
    }

    async fn computer_permissions(&self) -> RpcResult<computer::PermissionStatus> {
        ask::<Computer, _>(COMPUTER_ACTOR, Permissions).await
    }

    async fn screen_context(
        &self,
        ext: &Extensions,
        req: computer::ScreenContextReq,
    ) -> RpcResult<computer::ScreenContextReply> {
        if peer(ext)?.remote() {
            return Err(failed("the screen is on the harness host"));
        }
        let actor = lookup::<Computer>(COMPUTER_ACTOR).map_err(|e| match e.code() {
            NOT_RUNNING => ErrorObjectOwned::owned(NOT_RUNNING, "disabled", None::<()>),
            _ => e,
        })?;
        send(&actor, ScreenContext(req)).await
    }

    async fn window_list(
        &self,
        ext: &Extensions,
        app: Option<String>,
        engine: Option<String>,
    ) -> RpcResult<Vec<WindowSummary>> {
        let caller = classify_caller(ext)?;
        let hub = lookup_hub().await?;
        enforce_front_door_policy(caller, hub.config().remote_windows, false)?;
        if let Some(peer) = resolve_rpc_target(ext, engine.as_deref()).await? {
            return rpc_forward::call_peer(
                ext,
                &peer,
                "window_list",
                (app, Option::<String>::None),
            )
            .await;
        }
        hub.list_windows(app.as_deref(), caller)
            .await
            .map_err(map_host_err)
    }

    async fn window_open(
        &self,
        ext: &Extensions,
        mut req: WindowOpenReq,
    ) -> RpcResult<WindowOpenReply> {
        let caller = classify_caller(ext)?;
        let hub = lookup_hub().await?;
        enforce_front_door_policy(caller, hub.config().remote_windows, false)?;
        let (effective_engine, bare_wid) =
            resolve_engine_and_wid(&req.window_id, req.engine.take());
        req.window_id = bare_wid;
        req.engine = effective_engine.clone();

        let remote_peer = resolve_rpc_target(ext, effective_engine.as_deref()).await?;
        hub.open_window_rpc(req, caller, remote_peer)
            .await
            .map_err(map_host_err)
    }

    async fn window_close(
        &self,
        ext: &Extensions,
        stream_id: String,
        engine: Option<String>,
    ) -> RpcResult<()> {
        let caller = classify_caller(ext)?;
        let hub = lookup_hub().await?;
        enforce_front_door_policy(caller, hub.config().remote_windows, false)?;
        // Local loopback WS bridges to remote peers live in this hub's active stream table.
        if hub
            .close_local_stream_if_present(&stream_id, caller)
            .await
            .map_err(map_host_err)?
        {
            return Ok(());
        }
        if let Some(peer) = resolve_rpc_target(ext, engine.as_deref()).await? {
            return rpc_forward::call_peer(
                ext,
                &peer,
                "window_close",
                (stream_id, Option::<String>::None),
            )
            .await;
        }
        hub.close_stream(&stream_id, caller)
            .await
            .map_err(map_host_err)
    }

    async fn window_input(
        &self,
        ext: &Extensions,
        window_id: String,
        event: WindowInputEvent,
        engine: Option<String>,
    ) -> RpcResult<WindowInputReply> {
        let caller = classify_caller(ext)?;
        let hub = lookup_hub().await?;
        enforce_front_door_policy(caller, hub.config().remote_windows, true)?;
        let (effective_engine, bare_wid) = resolve_engine_and_wid(&window_id, engine);
        if let Some(peer) = resolve_rpc_target(ext, effective_engine.as_deref()).await? {
            return rpc_forward::call_peer(
                ext,
                &peer,
                "window_input",
                (bare_wid, event, Option::<String>::None),
            )
            .await;
        }
        let wid = parse_window_id(&bare_wid)?;
        hub.send_input(&wid, event, caller)
            .await
            .map_err(map_host_err)
    }

    async fn window_resize(
        &self,
        ext: &Extensions,
        window_id: String,
        width: f64,
        height: f64,
        engine: Option<String>,
    ) -> RpcResult<WindowResizeReply> {
        let caller = classify_caller(ext)?;
        let hub = lookup_hub().await?;
        enforce_front_door_policy(caller, hub.config().remote_windows, true)?;
        let (effective_engine, bare_wid) = resolve_engine_and_wid(&window_id, engine);
        if let Some(peer) = resolve_rpc_target(ext, effective_engine.as_deref()).await? {
            return rpc_forward::call_peer(
                ext,
                &peer,
                "window_resize",
                (bare_wid, width, height, Option::<String>::None),
            )
            .await;
        }
        let wid = parse_window_id(&bare_wid)?;
        hub.resize_window(&wid, width, height, caller)
            .await
            .map_err(map_host_err)
    }

    async fn window_focus(
        &self,
        ext: &Extensions,
        window_id: String,
        pop_out: Option<bool>,
        engine: Option<String>,
    ) -> RpcResult<()> {
        let caller = classify_caller(ext)?;
        let hub = lookup_hub().await?;
        enforce_front_door_policy(caller, hub.config().remote_windows, true)?;
        let (effective_engine, bare_wid) = resolve_engine_and_wid(&window_id, engine);
        if let Some(peer) = resolve_rpc_target(ext, effective_engine.as_deref()).await? {
            return rpc_forward::call_peer(
                ext,
                &peer,
                "window_focus",
                (bare_wid, pop_out, Option::<String>::None),
            )
            .await;
        }
        let wid = parse_window_id(&bare_wid)?;
        hub.focus_window(&wid, pop_out.unwrap_or(false), None, caller)
            .await
            .map_err(map_host_err)
    }

    async fn window_control_mode(
        &self,
        ext: &Extensions,
        window_id: String,
        mode: ControlMode,
        engine: Option<String>,
    ) -> RpcResult<ControlModeReply> {
        let caller = classify_caller(ext)?;
        let hub = lookup_hub().await?;
        enforce_front_door_policy(caller, hub.config().remote_windows, true)?;
        let (effective_engine, bare_wid) = resolve_engine_and_wid(&window_id, engine);
        if let Some(peer) = resolve_rpc_target(ext, effective_engine.as_deref()).await? {
            return rpc_forward::call_peer(
                ext,
                &peer,
                "window_control_mode",
                (bare_wid, mode, Option::<String>::None),
            )
            .await;
        }
        let wid = parse_window_id(&bare_wid)?;
        hub.set_control_mode(&wid, mode, caller)
            .await
            .map_err(map_host_err)
    }

    async fn window_request_idr(
        &self,
        ext: &Extensions,
        window_id: String,
        engine: Option<String>,
    ) -> RpcResult<()> {
        let caller = classify_caller(ext)?;
        let hub = lookup_hub().await?;
        enforce_front_door_policy(caller, hub.config().remote_windows, false)?;
        let (effective_engine, bare_wid) = resolve_engine_and_wid(&window_id, engine);
        if let Some(peer) = resolve_rpc_target(ext, effective_engine.as_deref()).await? {
            return rpc_forward::call_peer(
                ext,
                &peer,
                "window_request_idr",
                (bare_wid, Option::<String>::None),
            )
            .await;
        }
        let wid = parse_window_id(&bare_wid)?;
        hub.request_idr(&wid, caller).await.map_err(map_host_err)
    }

    async fn desktop_status(
        &self,
        ext: &Extensions,
        engine: Option<String>,
        prompt_permission: Option<bool>,
    ) -> RpcResult<computer::DesktopStatus> {
        let caller = classify_caller(ext)?;
        let hub = lookup_hub().await?;
        let prompt = prompt_permission.unwrap_or(false);
        if let Some(peer) = resolve_rpc_target(ext, engine.as_deref()).await? {
            return rpc_forward::call_peer(
                ext,
                &peer,
                "desktop_status",
                (Option::<String>::None, Some(prompt)),
            )
            .await;
        }
        hub.desktop_status(caller, prompt)
            .await
            .map_err(map_host_err)
    }

    async fn desktop_stop_viewing(&self, ext: &Extensions) -> RpcResult<u32> {
        let _caller = classify_caller(ext)?;
        let hub = lookup_hub().await?;
        Ok(hub.stop_all_desktop_streams().await)
    }
}

/// Build this domain's RPC module.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(ScreensApiServer::into_rpc(server), rpc_descriptors())
        .expect("computer RPC descriptors")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpc_core::{RpcPeer, UNAUTHORIZED};

    #[test]
    fn classify_caller_rejects_unauthenticated_and_guests_and_marks_forwarded_remote() {
        // Missing peer -> UNAUTHORIZED.
        let empty = Extensions::new();
        assert_eq!(classify_caller(&empty).unwrap_err().code(), UNAUTHORIZED);

        // Share-link guest -> UNAUTHORIZED.
        let mut guest_ext = Extensions::new();
        let (guest_peer, _g1) = RpcPeer::open_guest([1u8; 32], [2u8; 32]);
        guest_ext.insert(guest_peer);
        assert_eq!(
            classify_caller(&guest_ext).unwrap_err().code(),
            UNAUTHORIZED
        );

        // Local peer -> Local.
        let mut local_ext = Extensions::new();
        let (local_peer, _g2) = RpcPeer::open();
        local_ext.insert(local_peer);
        assert_eq!(classify_caller(&local_ext).unwrap(), CallerKind::Local);

        // Remote owner device (Link) -> RemoteOwner.
        let mut remote_ext = Extensions::new();
        let (remote_peer, _g3) = RpcPeer::open_remote_device([9u8; 32]);
        remote_ext.insert(remote_peer);
        assert_eq!(
            classify_caller(&remote_ext).unwrap(),
            CallerKind::RemoteOwner
        );

        // Mesh Forwarded internal peer -> RemoteOwner.
        let mut fwd_ext = Extensions::new();
        fwd_ext.insert(RpcPeer::internal());
        fwd_ext.insert(Forwarded(replica::PeerId("peer-1".to_owned())));
        assert_eq!(classify_caller(&fwd_ext).unwrap(), CallerKind::RemoteOwner);
    }

    #[test]
    fn screens_api_descriptors_include_all_eight_window_methods() {
        let descs = rpc_descriptors();
        let names: Vec<&str> = descs.methods.iter().map(|m| m.name).collect();
        for expected in [
            "window_list",
            "window_open",
            "window_close",
            "window_input",
            "window_resize",
            "window_focus",
            "window_control_mode",
            "window_request_idr",
            "desktop_status",
            "desktop_stop_viewing",
        ] {
            assert!(
                names.contains(&expected),
                "missing RPC descriptor {expected}; found {names:?}"
            );
        }
    }

    #[test]
    fn front_door_policy_blocks_forwarded_reads_when_off_and_mutates_when_view_only() {
        use computer::RemoteWindowPolicy;
        // RemoteOwner + Off refuses both read and mutate before any peer forwarding.
        assert!(
            enforce_front_door_policy(CallerKind::RemoteOwner, RemoteWindowPolicy::Off, false)
                .is_err()
        );
        assert!(
            enforce_front_door_policy(CallerKind::RemoteOwner, RemoteWindowPolicy::Off, true)
                .is_err()
        );
        // RemoteOwner + ViewOnly allows read but refuses mutating RPCs before forwarding.
        assert!(
            enforce_front_door_policy(CallerKind::RemoteOwner, RemoteWindowPolicy::ViewOnly, false)
                .is_ok()
        );
        let err =
            enforce_front_door_policy(CallerKind::RemoteOwner, RemoteWindowPolicy::ViewOnly, true)
                .unwrap_err();
        assert!(
            err.message()
                .contains(crate::window_hub::REMOTE_INPUT_DISABLED),
            "{err:?}"
        );
        // Local owner always passes front-door check regardless of remote_windows policy.
        assert!(
            enforce_front_door_policy(CallerKind::Local, RemoteWindowPolicy::Off, true).is_ok()
        );
    }
}
