use crate as meeting;
use jsonrpsee::{Extensions, core::RpcResult, types::ErrorObjectOwned};
use kameo::actor::ActorRef;
use rpc_core::{NOT_RUNNING, lookup};

/// The meeting actor; absent when `meeting.enabled: false`, off macOS, or the plugin is not loaded.
pub fn meeting() -> RpcResult<ActorRef<meeting::Meeting>> {
    lookup::<meeting::Meeting>(meeting::MEETING_ACTOR).map_err(|e| match e.code() {
        NOT_RUNNING => ErrorObjectOwned::owned(NOT_RUNNING, "meetings are disabled", None::<()>),
        _ => e,
    })
}

/// 158 §7.2: the connection's `x-theuth-client` value for companion-only methods; `None` when
/// the call did not come over the socket (the in-process TUI).
pub fn client_of(ext: &Extensions) -> Option<&'static str> {
    ext.get::<rpc_core::Client>().map(|c| c.0)
}

/// 158 §7.2: a calendar call from the local companion marks it running for `calendar_sources`.
pub async fn seen(rt: &runtime::Runtime, ext: &Extensions) {
    meeting::calendar::companion_seen(rt, client_of(ext), ext.get::<rpc_core::RpcPeer>()).await;
}
