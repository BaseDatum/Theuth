//! The one place a harness-started OAuth flow opens its authorize URL (MCP server logins, provider
//! sign-ins). [`begin`] decides where: the system browser (the setting `oauth_in_tile` off, no
//! client connected, or nobody installed a [`TileHost`]) or theuth's own browser tile, through the
//! host the engine installs with [`set_host`] (it publishes the `show_web` tile event).
//!
//! The loopback listener stays the caller's: [`begin`] wraps it. The returned [`Pending`] resolves
//! with the listener's outcome, and in the tile path also
//! - ends it (dropping the listener, so the port is free) when the flow is [`cancel`]led or the
//!   client reports the tile [`closed`] (the pitfall `oauth-cancel-must-abort-the-loopback-callback-listener`),
//! - re-opens the same URL in the system browser on the same listener when the client reports the
//!   embedded browser was refused ([`refused`], or a [`page`] report matching [`REFUSALS`]),
//! - tells the client the flow ended ([`Phase::SignedIn`], [`Phase::Failed`], [`Phase::Cancelled`]).
//!
//! With the system browser, [`Pending`] is the caller's listener future untouched.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::sync::Notify;

use crate::{CANCELLED, open_browser};

/// How long [`cancel`] and [`closed`] wait for the flow's listener to close.
const RELEASE_WAIT: Duration = Duration::from_secs(5);

/// Prefix of every flow id; a flow id is also the id of its tile (`web:<flow>`).
pub const FLOW_PREFIX: &str = "oauth-";

/// A flow the helper opened for a client: what the events carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowInfo {
    /// `oauth-<12 hex>`; also the web view tile's id.
    pub flow: String,
    /// What signs in: the provider (`anthropic`) or MCP server name.
    pub label: String,
    /// The authorize URL.
    pub url: String,
}

/// What a flow tells its client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Open [`FlowInfo::url`] in the browser tile.
    Open,
    /// The tile was refused; the URL opened in the system browser instead (the note says so).
    Fallback,
    /// Signed in: close the tile or show "Signed in".
    SignedIn,
    /// The flow failed (the note says why): close the tile.
    Failed,
    /// Cancelled, or the tile closed: close the tile.
    Cancelled,
}

/// The engine's side of the tile path.
#[async_trait::async_trait]
pub trait TileHost: Send + Sync {
    /// Whether the owner turned `oauth_in_tile` on.
    async fn wanted(&self) -> bool;
    /// Tell the connected clients about `flow`. For [`Phase::Open`] the return value is whether a
    /// client is there to take it (`false`: the helper opens the system browser instead); other
    /// phases ignore it.
    async fn emit(&self, flow: &FlowInfo, phase: Phase, note: Option<&str>) -> bool;
    /// Open `url` in the system browser (the default is the OS handler).
    fn open_system(&self, url: &str) {
        open_browser(url);
    }
}

static HOST: RwLock<Option<Arc<dyn TileHost>>> = RwLock::new(None);

/// Install (or with `None` remove) the process-wide host the flows of [`begin`] use.
pub fn set_host(host: Option<Arc<dyn TileHost>>) {
    *HOST.write().unwrap_or_else(PoisonError::into_inner) = host;
}

fn host() -> Option<Arc<dyn TileHost>> {
    HOST.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Which part of the page a [`Refusal`] looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    /// The page's address.
    Url,
    /// The page's title.
    Title,
}

/// One sign of an embedded-browser refusal.
#[derive(Clone, Copy, Debug)]
pub struct Refusal {
    /// What to look at.
    pub field: Field,
    /// Lowercase text the field contains.
    pub needle: &'static str,
    /// The reason in the notice.
    pub reason: &'static str,
}

/// Every refusal pattern, in one table: an IdP that will not sign in inside an embedded browser
/// (Google answers `disallowed_useragent`) shows one of these in the address or the title.
pub const REFUSALS: &[Refusal] = &[
    Refusal {
        field: Field::Url,
        needle: "disallowed_useragent",
        reason: "the identity provider refused the embedded browser (disallowed_useragent)",
    },
    Refusal {
        field: Field::Url,
        needle: "accounts.google.com/signin/rejected",
        reason: "Google refused to sign in inside the embedded browser",
    },
    Refusal {
        field: Field::Title,
        needle: "disallowed_useragent",
        reason: "the identity provider refused the embedded browser (disallowed_useragent)",
    },
    Refusal {
        field: Field::Title,
        needle: "browser or app may not be secure",
        reason: "Google refused to sign in inside the embedded browser",
    },
    Refusal {
        field: Field::Title,
        needle: "couldn't sign you in",
        reason: "Google refused to sign in inside the embedded browser",
    },
    Refusal {
        field: Field::Title,
        needle: "unsupported browser",
        reason: "the identity provider does not support the embedded browser",
    },
];

/// The [`REFUSALS`] reason a page at `url` titled `title` matches, if any.
#[must_use]
pub fn refusal(url: &str, title: &str) -> Option<&'static str> {
    let (url, title) = (url.to_lowercase(), title.to_lowercase());
    REFUSALS
        .iter()
        .find(|r| {
            let seen = match r.field {
                Field::Url => &url,
                Field::Title => &title,
            };
            seen.contains(r.needle)
        })
        .map(|r| r.reason)
}

/// One flow running in a tile.
struct FlowState {
    info: FlowInfo,
    host: Arc<dyn TileHost>,
    /// Ends the wait: cancelled, or the tile closed.
    end: Notify,
    reason: Mutex<&'static str>,
    /// The URL is open in a tile now (cleared by a refusal fallback).
    in_tile: AtomicBool,
    /// The wait is over and its listener dropped.
    released: AtomicBool,
    released_note: Notify,
}

static FLOWS: LazyLock<Mutex<HashMap<String, Arc<FlowState>>>> = LazyLock::new(Mutex::default);

fn flows() -> std::sync::MutexGuard<'static, HashMap<String, Arc<FlowState>>> {
    FLOWS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn find(flow: &str) -> Option<Arc<FlowState>> {
    flows().get(flow).cloned()
}

/// Where [`begin`] opens the URL.
pub struct Start<'a> {
    /// What signs in (a provider or MCP server name); a new flow ends an older one of the label.
    pub label: &'a str,
    /// The authorize URL.
    pub url: &'a str,
    /// `false` when the client opens the URL itself (the provider's private-window case): the
    /// helper opens nothing and the flow is the listener, as before.
    pub open: bool,
}

/// A flow's wait: resolves with the listener's outcome (see the module docs).
pub struct Pending<T>(Pin<Box<dyn Future<Output = Result<T, String>> + Send>>);

impl<T> Future for Pending<T> {
    type Output = Result<T, String>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.0.as_mut().poll(cx)
    }
}

/// Open `start.url` where the owner wants it, using the installed host, and wrap `listener`.
pub async fn begin<T: Send + 'static>(
    start: Start<'_>,
    listener: impl Future<Output = Result<T, String>> + Send + 'static,
) -> Pending<T> {
    begin_with(host(), start, listener).await
}

/// [`begin`] with an explicit host (`None`: the system browser).
pub async fn begin_with<T: Send + 'static>(
    host: Option<Arc<dyn TileHost>>,
    start: Start<'_>,
    listener: impl Future<Output = Result<T, String>> + Send + 'static,
) -> Pending<T> {
    if !start.open {
        return Pending(Box::pin(listener));
    }
    let Some(host) = host else {
        open_browser(start.url);
        return Pending(Box::pin(listener));
    };
    if !host.wanted().await {
        host.open_system(start.url);
        return Pending(Box::pin(listener));
    }
    let flow = format!(
        "{FLOW_PREFIX}{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    );
    let state = Arc::new(FlowState {
        info: FlowInfo {
            flow: flow.clone(),
            label: start.label.to_owned(),
            url: start.url.to_owned(),
        },
        host: host.clone(),
        end: Notify::new(),
        reason: Mutex::new("cancelled"),
        in_tile: AtomicBool::new(true),
        released: AtomicBool::new(false),
        released_note: Notify::new(),
    });
    {
        // A new start of the label ends the one still waiting; a tile report of either finds its own.
        let mut all = flows();
        for old in all.values().filter(|f| f.info.label == start.label) {
            old.end.notify_one();
        }
        all.insert(flow.clone(), state.clone());
    }
    if !host.emit(&state.info, Phase::Open, None).await {
        flows().remove(&flow);
        host.open_system(start.url);
        return Pending(Box::pin(listener));
    }
    let mut guard = Guard {
        state: state.clone(),
        done: false,
    };
    Pending(Box::pin(async move {
        let mut listener = Box::pin(listener);
        let out = tokio::select! {
            biased;
            () = state.end.notified() => {
                let why = *state.reason.lock().unwrap_or_else(PoisonError::into_inner);
                Err(format!("{CANCELLED}: {why}"))
            }
            r = &mut listener => r,
        };
        // The port is free before anyone hears the flow ended.
        drop(listener);
        state.released.store(true, Ordering::SeqCst);
        state.released_note.notify_waiters();
        let (phase, note) = match &out {
            Ok(_) => (Phase::SignedIn, None),
            Err(e) if e.starts_with(CANCELLED) => (Phase::Cancelled, None),
            Err(e) => (Phase::Failed, Some(e.clone())),
        };
        guard.finish(phase, note).await;
        out
    }))
}

/// Removes the flow and tells the client when the wait is dropped before it ends (a cancelled
/// login task is aborted).
struct Guard {
    state: Arc<FlowState>,
    done: bool,
}

impl Guard {
    async fn finish(&mut self, phase: Phase, note: Option<String>) {
        self.done = true;
        flows().remove(&self.state.info.flow);
        if !self.state.in_tile.swap(false, Ordering::SeqCst) {
            return;
        }
        self.state
            .host
            .emit(&self.state.info, phase, note.as_deref())
            .await;
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        flows().remove(&self.state.info.flow);
        self.state.released.store(true, Ordering::SeqCst);
        self.state.released_note.notify_waiters();
        if self.state.in_tile.swap(false, Ordering::SeqCst)
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            let state = self.state.clone();
            rt.spawn(async move {
                state.host.emit(&state.info, Phase::Cancelled, None).await;
            });
        }
    }
}

/// End `flow` for `reason` and wait until its listener is closed (at most [`RELEASE_WAIT`]).
async fn end(flow: &str, reason: &'static str) -> bool {
    let Some(state) = find(flow) else {
        return false;
    };
    *state.reason.lock().unwrap_or_else(PoisonError::into_inner) = reason;
    let released = state.released_note.notified();
    tokio::pin!(released);
    released.as_mut().enable();
    state.end.notify_one();
    if !state.released.load(Ordering::SeqCst) {
        let _ = tokio::time::timeout(RELEASE_WAIT, released).await;
    }
    true
}

/// The client or user cancelled `flow` (the RPC `oauth_cancel`): its listener closes and its wait
/// resolves `Err` starting with [`CANCELLED`]. `false` when no such flow waits.
pub async fn cancel(flow: &str) -> bool {
    end(flow, "cancelled").await
}

/// The client reports `flow`'s tile closed: the same as [`cancel`].
///
/// After a refusal fallback the sign-in goes on in the system browser and the tile is closed by
/// the client on purpose; that close does not cancel it (`false`).
pub async fn closed(flow: &str) -> bool {
    let Some(state) = find(flow) else {
        return false;
    };
    if !state.in_tile.load(Ordering::SeqCst) {
        return false;
    }
    end(flow, "the sign-in tile was closed").await
}

/// The client reports the tile of `flow` was refused (`reason` is the client's words): the same
/// URL opens in the system browser, the listener stays, and the client gets the one-line notice
/// ([`Phase::Fallback`]). `false` when no flow waits in a tile (also after a first refusal).
pub async fn refused(flow: &str, reason: &str) -> bool {
    let Some(state) = find(flow) else {
        return false;
    };
    if !state.in_tile.swap(false, Ordering::SeqCst) {
        return false;
    }
    state.host.open_system(&state.info.url);
    let reason = reason.lines().next().unwrap_or_default().trim();
    let reason = if reason.is_empty() {
        "the embedded browser was refused"
    } else {
        reason
    };
    let note = format!(
        "{}: {reason}; opened the sign-in in your browser instead",
        state.info.label
    );
    state
        .host
        .emit(&state.info, Phase::Fallback, Some(&note))
        .await;
    true
}

/// The client reports where the tile of `flow` is: a page matching [`REFUSALS`] is a [`refused`]
/// report. `true` when it was one.
pub async fn page(flow: &str, url: &str, title: &str) -> bool {
    match refusal(url, title) {
        Some(reason) => refused(flow, reason).await,
        None => false,
    }
}

/// Flows waiting in a tile now (test and diagnostics).
#[must_use]
pub fn waiting() -> Vec<FlowInfo> {
    flows().values().map(|s| s.info.clone()).collect()
}

#[cfg(test)]
mod tests;
