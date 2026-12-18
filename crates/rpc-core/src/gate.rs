//! 254 P2, "listen first": the RPC port opens before the plugins finish starting, so a call can arrive before the
//! area that answers it exists. Such a call must not fail as "not running" or come back empty: [`gate`] wraps every
//! method so that, while the engine is still starting, a reply that says the area is not running yet waits for the
//! next plugin to finish and runs the call again; if the area is still not up after [`EARLY_WAIT`], the reply is
//! [`STARTING`] with the phase in progress (`starting: <phase>`), which clients retry. A call that reached an actor
//! is never repeated: only the not-running replies (the actor was not found, nothing ran) are. Once every plugin has
//! started, the wrapper is a flag check and the call itself.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use jsonrpsee::core::server::{MethodCallback, MethodResponse, Methods};
use jsonrpsee::types::ErrorObjectOwned;
use runtime::Runtime;

use crate::helpers::{ASK_FAILED, NOT_RUNNING};

/// The engine is still starting the area this call needs: retry. `data` is `{"phase": "<label>"}`.
pub const STARTING: i32 = -32003;

/// How long one early call waits for its area before it answers [`STARTING`]. A client retries after it, so this is
/// the longest a single request stays open, not a deadline for the start.
pub const EARLY_WAIT: Duration = Duration::from_secs(30);

/// Whether `resp` says the area is not running (nothing ran): `NOT_RUNNING`, or an `ASK_FAILED` whose message ends in
/// "not running" (the `<x> is not running` replies of lookups that do not use [`crate::lookup`]).
pub fn not_running(resp: &MethodResponse) -> bool {
    if !resp.is_error() {
        return false;
    }
    match resp.as_error_code() {
        Some(NOT_RUNNING) => true,
        Some(ASK_FAILED) => serde_json::from_str::<serde_json::Value>(resp.as_json().get())
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(|m| m.as_str())
                    .map(str::to_owned)
            })
            .is_some_and(|m| m.trim_end().ends_with("not running")),
        _ => false,
    }
}

/// Where the phase in progress comes from (`platform::startup::starting_label` in the engine). rpc-core is the wire
/// layer and must not depend on `platform` (its dependency ratchet), so the composer installs it with
/// [`set_starting_label`].
static STARTING_LABEL: OnceLock<fn() -> Option<String>> = OnceLock::new();

/// Install the source of the phase label a [`STARTING`] reply names; the first call wins.
pub fn set_starting_label(label: fn() -> Option<String>) {
    let _ = STARTING_LABEL.set(label);
}

/// The [`STARTING`] error for the phase in progress.
pub fn starting_error() -> ErrorObjectOwned {
    let phase = STARTING_LABEL
        .get()
        .and_then(|label| label())
        .unwrap_or_else(|| "engine start".to_owned());
    ErrorObjectOwned::owned(
        STARTING,
        format!("starting: {phase}"),
        Some(serde_json::json!({ "phase": phase })),
    )
}

/// Run `call` until it answers something other than not-running, every plugin has started, or [`EARLY_WAIT`] passed.
async fn early<F, Fut>(rt: &Runtime, wait: Duration, call: F) -> MethodResponse
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = MethodResponse>,
{
    let since = Instant::now();
    loop {
        let resp = call().await;
        if rt.all_plugins_started() || !not_running(&resp) {
            return resp;
        }
        let Some(left) = wait.checked_sub(since.elapsed()) else {
            return starting(resp);
        };
        tokio::select! {
            more = rt.plugin_progress() => {
                if !more {
                    // Every plugin is up now (or the engine is stopping): one last try, answered as it is.
                    return call().await;
                }
            }
            _ = tokio::time::sleep(left) => return starting(resp),
        }
    }
}

/// `resp`'s id with the [`STARTING`] error.
fn starting(resp: MethodResponse) -> MethodResponse {
    let id = serde_json::from_str::<serde_json::Value>(resp.as_json().get())
        .ok()
        .and_then(|v| v.get("id").cloned())
        .and_then(|id| match id {
            serde_json::Value::Number(n) => n.as_u64().map(jsonrpsee::types::Id::Number),
            serde_json::Value::String(s) => Some(jsonrpsee::types::Id::Str(s.into())),
            _ => None,
        })
        .unwrap_or(jsonrpsee::types::Id::Null);
    MethodResponse::error(id, starting_error())
}

/// Wrap every method and subscription-free call of `methods` with the early-call wait (see the module doc).
/// Subscriptions and unsubscriptions are passed through: their streams are served by the RPC layer itself.
pub fn gate(rt: &Runtime, methods: Methods) -> Methods {
    gate_with(rt, methods, EARLY_WAIT)
}

/// [`gate`] with an explicit wait (tests).
pub fn gate_with(rt: &Runtime, methods: Methods, wait: Duration) -> Methods {
    let mut out = Methods::new();
    let names: Vec<&'static str> = methods.method_names().collect();
    for name in names {
        let Some((name, cb)) = methods.method_with_name(name) else {
            continue;
        };
        let wrapped = match cb.clone() {
            MethodCallback::Sync(f) => {
                let rt = rt.clone();
                MethodCallback::Async(std::sync::Arc::new(move |id, params, _conn, max, ext| {
                    let (f, rt) = (f.clone(), rt.clone());
                    Box::pin(async move {
                        if rt.all_plugins_started() {
                            return f(id, params, max, ext);
                        }
                        early(&rt, wait, || {
                            let r = f(id.clone(), params.clone(), max, ext.clone());
                            async move { r }
                        })
                        .await
                    })
                }))
            }
            MethodCallback::Async(f) => {
                let rt = rt.clone();
                MethodCallback::Async(std::sync::Arc::new(move |id, params, conn, max, ext| {
                    let (f, rt) = (f.clone(), rt.clone());
                    Box::pin(async move {
                        if rt.all_plugins_started() {
                            return f(id, params, conn, max, ext).await;
                        }
                        early(&rt, wait, || {
                            f(id.clone(), params.clone(), conn, max, ext.clone())
                        })
                        .await
                    })
                }))
            }
            other => other,
        };
        if let Err(e) = out.verify_and_insert(name, wrapped) {
            tracing::warn!(method = name, error = %e, "rpc gate: method not wrapped");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonrpsee::RpcModule;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn module(calls: Arc<AtomicU32>, ready: Arc<std::sync::atomic::AtomicBool>) -> RpcModule<()> {
        let mut m = RpcModule::new(());
        let c = calls.clone();
        let r = ready.clone();
        m.register_async_method("list_sessions", move |_, _, _| {
            let (c, r) = (c.clone(), r.clone());
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                if r.load(Ordering::SeqCst) {
                    Ok::<_, ErrorObjectOwned>(vec!["s1".to_owned()])
                } else {
                    Err(ErrorObjectOwned::owned(
                        NOT_RUNNING,
                        "agent not running",
                        None::<()>,
                    ))
                }
            }
        })
        .unwrap();
        m.register_method("echo", |_, _, _| Ok::<_, ErrorObjectOwned>("hi"))
            .unwrap();
        m.register_method("broken", |_, _, _| {
            Err::<(), _>(ErrorObjectOwned::owned(ASK_FAILED, "bad input", None::<()>))
        })
        .unwrap();
        m
    }

    async fn call(methods: &Methods, method: &str) -> serde_json::Value {
        let req = format!(r#"{{"jsonrpc":"2.0","id":7,"method":"{method}","params":[]}}"#);
        let (resp, _) = methods.raw_json_request(&req, 1).await.unwrap();
        serde_json::from_str(resp.get()).unwrap()
    }

    /// An early call into an area that is not up yet waits for the plugin and then answers, never "not running".
    #[tokio::test]
    async fn an_early_call_waits_for_its_area_and_then_answers() {
        let rt = Runtime::new(Default::default(), std::env::temp_dir());
        let (calls, ready) = (
            Arc::new(AtomicU32::new(0)),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let methods = gate_with(
            &rt,
            module(calls.clone(), ready.clone()).into(),
            Duration::from_secs(30),
        );
        let pending = tokio::spawn({
            let methods = methods.clone();
            async move { call(&methods, "list_sessions").await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !pending.is_finished(),
            "the call waits while its area starts"
        );
        // Another plugin finishes: the call retries, still not up, and keeps waiting.
        rt.mark_plugin_started();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!pending.is_finished());
        // The agent plugin finishes.
        ready.store(true, Ordering::SeqCst);
        rt.mark_plugin_started();
        let v = pending.await.unwrap();
        assert_eq!(v["result"], serde_json::json!(["s1"]), "{v}");
        assert!(calls.load(Ordering::SeqCst) >= 2);
        // Calls that do not depend on the start answer at once, errors included (never repeated).
        assert_eq!(call(&methods, "echo").await["result"], "hi");
        let before = calls.load(Ordering::SeqCst);
        assert_eq!(
            call(&methods, "broken").await["error"]["message"],
            "bad input"
        );
        assert_eq!(calls.load(Ordering::SeqCst), before);
    }

    /// An area still not up after the wait answers `starting: <phase>` (code -32003), which clients retry.
    #[tokio::test]
    async fn a_call_still_early_after_the_wait_says_starting() {
        let rt = Runtime::new(Default::default(), std::env::temp_dir());
        let (calls, ready) = (
            Arc::new(AtomicU32::new(0)),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let methods = gate_with(&rt, module(calls, ready).into(), Duration::from_millis(80));
        let v = call(&methods, "list_sessions").await;
        assert_eq!(v["error"]["code"], STARTING, "{v}");
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("starting: "),
            "{v}"
        );
        assert_eq!(v["id"], 7);
    }

    /// Once every plugin has started, a not-running reply is the answer: nothing waits.
    #[tokio::test]
    async fn after_startup_not_running_is_final() {
        let rt = Runtime::new(Default::default(), std::env::temp_dir());
        rt.mark_plugins_started();
        let (calls, ready) = (
            Arc::new(AtomicU32::new(0)),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let methods = gate_with(
            &rt,
            module(calls.clone(), ready).into(),
            Duration::from_secs(30),
        );
        let v = call(&methods, "list_sessions").await;
        assert_eq!(v["error"]["code"], NOT_RUNNING);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
