//! The engine ↔ desktop token round trip (crates/m365/CONTRACT.md §4), served by the shell itself: its own
//! owner WebSocket to the local engine (`launch::Launch::peek`, the token in the URL authorises as owner),
//! `subscribe_topics([TOPICS])`, and `m365_token_answer` on the same socket. Tokens never pass through the
//! UI's JavaScript, and requests are served with the main window hidden. Local engine only: an engine the
//! UI is linked to elsewhere gets no answer from here.
//!
//! `m365.token-cancel` (fix plan F8, additive): the engine dropped a request (the tool call was cancelled);
//! its wait ends without an answer and, when nothing else of its site waits and no sign-in is on screen, the
//! page is unloaded. An explicit sign-in calls the owner RPC `m365_signin_reset` (F5) on the same socket
//! so the engine lifts its sign-in latch; an older engine without it is logged at debug.
//!
//! A request with a usable cached token is answered `token` at once; otherwise `claimed` first (the engine
//! waits [`CLAIM_WAIT`]), then OWA is (re)loaded and the answer is `token` or `failed` when the wait ends.
//! While a claimed request waits, each time the sign-in window comes on screen it is told
//! `signin_required` (the engine's Inbox item); `m365.signin-show` shows the window.
//! The engine restarting drops the socket: reconnect with backoff ([`MIN_BACKOFF`]..[`MAX_BACKOFF`]) and
//! subscribe again. The log has every request, claim, answer and failure with resource and expiry, never
//! a token (nor the socket URL, which carries the owner token).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, Runtime};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

use super::broker::{Captured, Failure};
use super::{Begin, Resource};

const TOPICS: [&str; 4] = [
    "m365.token-request",
    "m365.token-invalidate",
    SIGNIN_SHOW,
    TOKEN_CANCEL,
];
/// The Inbox item's "Show sign-in window" action: raise and focus the window.
const SIGNIN_SHOW: &str = "m365.signin-show";
/// The engine dropped a token request (`{ "type": "M365TokenCancel", "id": "<uuid>" }`).
const TOKEN_CANCEL: &str = "m365.token-cancel";
/// The engine's claim window (`m365::host::CLAIM_WAIT` is 3 s): the claim must be sent well inside it.
const CLAIM_WAIT: Duration = Duration::from_secs(3);
/// How long an RPC answer may take before we stop waiting for its reply.
const RPC_REPLY: Duration = Duration::from_secs(10);
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Who answers, in the engine's log.
const CLIENT: &str = "theuth-desktop";

/// Serve token requests of the local engine for the life of the app.
pub(crate) fn start<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move { run(app).await });
}

/// Ask the engine to lift its sign-in latch (`m365_signin_reset`, fix plan F5): the user asked to sign in.
/// Without a connection there is no latch to lift here; an engine that predates the RPC answers an error,
/// logged at debug.
pub(crate) fn signin_reset<R: Runtime>(app: &AppHandle<R>) {
    let rpc = app
        .state::<super::M365>()
        .engine
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(rpc) = rpc else {
        tracing::debug!("m365: no engine connection; no sign-in latch to reset");
        return;
    };
    tauri::async_runtime::spawn(async move {
        let (_, rx) = rpc.call("m365_signin_reset", json!([]));
        match tokio::time::timeout(RPC_REPLY, rx).await {
            Ok(Ok(reply)) => match reply.get("error") {
                None => tracing::info!("m365: the engine's sign-in latch is reset"),
                Some(err) => {
                    tracing::debug!(error = %err, "m365: the engine did not reset its sign-in latch")
                }
            },
            Ok(Err(_)) => tracing::debug!("m365: engine connection closed before the latch reset"),
            Err(_) => tracing::debug!("m365: no reply to the latch reset in time"),
        }
    });
}

fn set_link<R: Runtime>(app: &AppHandle<R>, rpc: Option<Rpc>) {
    *app.state::<super::M365>()
        .engine
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = rpc;
}

async fn run<R: Runtime>(app: AppHandle<R>) {
    let mut backoff = MIN_BACKOFF;
    let mut said_no_engine = false;
    loop {
        let peek = {
            let app = app.clone();
            tokio::task::spawn_blocking(move || app.state::<crate::launch::Launch>().peek())
                .await
                .ok()
                .flatten()
        };
        match peek {
            None => {
                if !said_no_engine {
                    tracing::info!(
                        "m365: no local engine yet; token requests are served once it runs"
                    );
                    said_no_engine = true;
                }
            }
            Some(conn) => {
                said_no_engine = false;
                let ended = session(&app, &conn.url).await;
                set_link(&app, None);
                match ended {
                    Ok(true) => {
                        tracing::info!("m365: engine connection closed; reconnecting");
                        backoff = MIN_BACKOFF;
                    }
                    Ok(false) => {
                        tracing::info!("m365: engine connection closed before subscribing")
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, retry_s = backoff.as_secs(), "m365: engine connection failed")
                    }
                }
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

/// JSON-RPC calls on one socket: outgoing frames and the replies they wait for, and the token requests
/// being served on it (by request id), to cancel.
#[derive(Clone)]
pub(super) struct Rpc {
    out: mpsc::UnboundedSender<String>,
    replies: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next: Arc<AtomicU64>,
    cancels: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

impl Rpc {
    /// Send `method(params)`; the receiver gets the whole reply frame.
    fn call(&self, method: &str, params: Value) -> (u64, oneshot::Receiver<Value>) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.replies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let frame =
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string();
        if self.out.send(frame).is_err() {
            self.replies
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
        }
        (id, rx)
    }

    /// `m365_token_answer(id, answer)`: the engine's `bool`, or why there is none.
    async fn answer(&self, request: &Value, answer: Value) -> Result<bool, String> {
        let (_, rx) = self.call("m365_token_answer", json!([request, answer]));
        let reply = tokio::time::timeout(RPC_REPLY, rx)
            .await
            .map_err(|_| "no reply from the engine".to_owned())?
            .map_err(|_| "engine connection closed".to_owned())?;
        if let Some(err) = reply.get("error") {
            return Err(err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("error")
                .to_owned());
        }
        Ok(reply
            .get("result")
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }
}

/// One connection: subscribe, then dispatch events until the socket closes. `Ok(true)` once subscribed.
async fn session<R: Runtime>(app: &AppHandle<R>, url: &str) -> Result<bool, String> {
    // The URL carries the owner token: never in a message.
    let (ws, _) = tokio_tungstenite::connect_async(url)
        .await
        .map_err(|e| format!("connect: {e}"))?;
    let (mut sink, mut stream) = ws.split();
    let (out, mut outgoing) = mpsc::unbounded_channel::<String>();
    let rpc = Rpc {
        out,
        replies: Arc::default(),
        next: Arc::new(AtomicU64::new(1)),
        cancels: Arc::default(),
    };
    let (sub_id, mut sub_reply) = rpc.call("subscribe_topics", json!([TOPICS, null, false]));
    let mut subscribed = false;
    loop {
        tokio::select! {
            Some(frame) = outgoing.recv() => {
                sink.send(Message::Text(frame.into())).await.map_err(|e| format!("send: {e}"))?;
            }
            reply = &mut sub_reply, if !subscribed => {
                let reply = reply.map_err(|_| "subscribe: no reply".to_owned())?;
                if let Some(err) = reply.get("error") {
                    return Err(format!("subscribe_topics: {}", err.get("message").and_then(Value::as_str).unwrap_or("error")));
                }
                subscribed = true;
                set_link(app, Some(rpc.clone()));
                tracing::info!("m365: listening for Microsoft 365 token requests from the local engine");
            }
            msg = stream.next() => match msg {
                None | Some(Ok(Message::Close(_))) => return Ok(subscribed),
                Some(Err(e)) => return if subscribed { Ok(true) } else { Err(format!("read: {e}")) },
                Some(Ok(Message::Text(text))) => on_frame(app, &rpc, sub_id, text.as_str()),
                Some(Ok(_)) => {}
            },
        }
    }
}

fn on_frame<R: Runtime>(app: &AppHandle<R>, rpc: &Rpc, sub_id: u64, text: &str) {
    let Ok(frame) = serde_json::from_str::<Value>(text) else {
        return;
    };
    if let Some(id) = frame.get("id").and_then(Value::as_u64)
        && frame.get("method").is_none()
    {
        if let Some(tx) = rpc
            .replies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id)
        {
            let _ = tx.send(frame);
        } else if id != sub_id {
            tracing::debug!(id, "m365: reply to nothing pending");
        }
        return;
    }
    let Some(item) = frame.pointer("/params/result") else {
        return;
    };
    let event = item.get("event").unwrap_or(item);
    let topic = item.get("topic").and_then(Value::as_str);
    if topic == Some(SIGNIN_SHOW) {
        tracing::info!("m365: the engine asks to show the sign-in window (Inbox)");
        super::show_waiting(app, "Inbox › Show sign-in window");
        return;
    }
    if topic == Some(TOKEN_CANCEL)
        || event.get("type").and_then(Value::as_str) == Some("M365TokenCancel")
    {
        let Some(rid) = event.get("id").and_then(Value::as_str) else {
            return;
        };
        let cancel = rpc
            .cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(rid);
        match cancel {
            Some(tx) => {
                tracing::info!(id = %rid, "m365: the engine cancelled the token request");
                let _ = tx.send(());
            }
            None => tracing::debug!(id = %rid, "m365: cancel for a token request not served here"),
        }
        return;
    }
    match event.get("type").and_then(Value::as_str) {
        Some("M365TokenRequest") => {
            let Some(id) = event.get("id").cloned() else {
                return;
            };
            let Some(resource) = event
                .get("resource")
                .and_then(|r| serde_json::from_value::<Resource>(r.clone()).ok())
            else {
                tracing::warn!(resource = ?event.get("resource"), "m365: token request for an unknown resource");
                return;
            };
            let timeout = Duration::from_millis(
                event
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(180_000),
            );
            // `claims_challenge` (a CAE revocation, additive): handled like a rejection.
            let after_rejection = ["after_rejection", "claims_challenge"]
                .iter()
                .any(|k| event.get(*k).and_then(Value::as_bool).unwrap_or(false));
            // Registered before the task runs, so a cancel that follows at once is not missed.
            let rid = id.as_str().unwrap_or_default().to_owned();
            let (cancel_tx, cancel) = oneshot::channel();
            rpc.cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(rid.clone(), cancel_tx);
            let (app, rpc) = (app.clone(), rpc.clone());
            tauri::async_runtime::spawn(async move {
                serve(&app, &rpc, id, resource, timeout, after_rejection, cancel).await;
                rpc.cancels
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&rid);
            });
        }
        Some("M365TokenInvalidate") => {
            if let Some(resource) = event
                .get("resource")
                .and_then(|r| serde_json::from_value::<Resource>(r.clone()).ok())
            {
                super::invalidate(app, resource);
            }
        }
        _ => {}
    }
}

/// The sign-in window is on screen for claimed request `id`: tell the engine (its Inbox item), keeping
/// the claim alive.
fn signin_required(rpc: &Rpc, id: &Value, rid: &str, resource: Resource) {
    let (rpc, id, rid) = (rpc.clone(), id.clone(), rid.to_owned());
    tauri::async_runtime::spawn(async move {
        let body = json!({ "kind": "signin_required", "machine": platform::process::hostname() });
        match rpc.answer(&id, body).await {
            Ok(taken) => {
                tracing::info!(id = %rid, resource = resource.name(), taken, "m365: told the engine sign-in is required")
            }
            Err(e) => {
                tracing::warn!(id = %rid, error = %e, "m365: could not tell the engine sign-in is required")
            }
        }
    });
}

/// The `token` answer; the log line has origin and expiry, never the token.
fn token_answer(c: &Captured) -> Value {
    json!({
        "kind": "token",
        "token": c.token,
        "expires_at_ms": c.expires.max(0) as u64 * 1000,
        "origin": c.origin,
        "account": c.account,
    })
}

fn failed_answer(f: &Failure) -> Value {
    let error = match f {
        Failure::NotSignedIn(_) => "not_signed_in",
        Failure::Unavailable(_) => "unavailable",
        Failure::Other(_) => "other",
    };
    json!({ "kind": "failed", "error": error, "message": f.message() })
}

async fn serve<R: Runtime>(
    app: &AppHandle<R>,
    rpc: &Rpc,
    id: Value,
    resource: Resource,
    timeout: Duration,
    after_rejection: bool,
    mut cancel: oneshot::Receiver<()>,
) {
    let rid = id.as_str().unwrap_or_default().to_owned();
    tracing::info!(id = %rid, resource = resource.name(), after_rejection, "m365: token request");
    if after_rejection {
        super::invalidate(app, resource);
    }
    let answer = match super::begin(app, resource) {
        Ok(Begin::Ready(c)) => Ok(c),
        Err(f) => Err(f),
        Ok(Begin::Wait { rx, load }) => {
            match tokio::time::timeout(
                CLAIM_WAIT,
                rpc.answer(&id, json!({ "kind": "claimed", "client": CLIENT })),
            )
            .await
            {
                Ok(Ok(true)) => {
                    tracing::info!(id = %rid, resource = resource.name(), "m365: claimed the token request")
                }
                Ok(Ok(false)) => {
                    tracing::info!(id = %rid, resource = resource.name(), "m365: token request already claimed or gone");
                    return;
                }
                Ok(Err(e)) => tracing::warn!(id = %rid, error = %e, "m365: claim failed"),
                Err(_) => tracing::warn!(id = %rid, "m365: no reply to the claim in time"),
            }
            // Watch the window from before the load, so its first showing is not missed.
            let site = resource.site();
            let mut shown = super::shown(app, site);
            if load && let Err(e) = super::load(app, site) {
                tracing::warn!(?site, error = %e, "m365: could not load the page");
            }
            // The wait (and its broker receiver) is dropped at the end of this block, so a cancelled
            // request no longer counts as pending when the page is unloaded below.
            let outcome = {
                let wait = super::finish(app, resource, rx, timeout);
                tokio::pin!(wait);
                let mut watching = true;
                if *shown.borrow_and_update() {
                    signin_required(rpc, &id, &rid, resource);
                }
                loop {
                    tokio::select! {
                        r = &mut wait => break Some(r),
                        Ok(()) = &mut cancel => break None,
                        changed = shown.changed(), if watching => match changed {
                            Ok(()) => {
                                if *shown.borrow_and_update() {
                                    signin_required(rpc, &id, &rid, resource);
                                }
                            }
                            Err(_) => watching = false,
                        },
                    }
                }
            };
            let Some(outcome) = outcome else {
                // F8: nobody waits for this answer. Stop the load when nothing else of the site waits and
                // the window is not on screen (the user may be mid-sign-in there).
                super::unload(app, site, "the engine cancelled the token request");
                return;
            };
            outcome
        }
    };
    let (body, what) = match &answer {
        Ok(c) => {
            tracing::info!(
                id = %rid,
                resource = resource.name(),
                origin = %c.origin,
                account = c.account.as_deref().unwrap_or("unknown"),
                expires = %super::expiry_text(c.expires, super::now_secs()),
                "m365: answering with a token"
            );
            (token_answer(c), "token")
        }
        Err(f) => {
            tracing::warn!(id = %rid, resource = resource.name(), failure = ?f, "m365: answering failed");
            (failed_answer(f), "failed")
        }
    };
    match rpc.answer(&id, body).await {
        Ok(true) => {}
        Ok(false) => {
            tracing::info!(id = %rid, what, "m365: the engine no longer waited for this answer")
        }
        Err(e) => tracing::warn!(id = %rid, what, error = %e, "m365: could not deliver the answer"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_have_the_contract_shape() {
        let c = Captured {
            token: "jwt".into(),
            expires: 1_800_000_000,
            origin: "https://graph.microsoft.com".into(),
            account: Some("t:o".into()),
            preferred: false,
            epoch: 1,
            seq: 1,
        };
        assert_eq!(
            token_answer(&c),
            json!({ "kind": "token", "token": "jwt", "expires_at_ms": 1_800_000_000_000u64, "origin": "https://graph.microsoft.com", "account": "t:o" })
        );
        assert_eq!(
            failed_answer(&Failure::NotSignedIn("sign in".into())),
            json!({ "kind": "failed", "error": "not_signed_in", "message": "sign in" })
        );
        assert_eq!(
            failed_answer(&Failure::Unavailable(Resource::Presence))["error"],
            "unavailable"
        );
        assert_eq!(failed_answer(&Failure::Other("x".into()))["error"], "other");
        assert!(
            failed_answer(&Failure::Unavailable(Resource::Teams))["message"]
                .as_str()
                .unwrap()
                .starts_with(
                    "Signed in to Microsoft 365, but Teams on the web never called Substrate"
                )
        );
    }

    #[test]
    fn resources_use_the_engines_names() {
        for (r, name) in [
            (Resource::Graph, "graph"),
            (Resource::Outlook, "outlook"),
            (Resource::Presence, "presence"),
            (Resource::Teams, "teams"),
        ] {
            assert_eq!(serde_json::to_value(r).unwrap(), json!(name));
            assert_eq!(r.name(), name);
        }
    }
}
