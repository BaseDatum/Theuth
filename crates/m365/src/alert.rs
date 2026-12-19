//! The "Sign in to Microsoft 365" Attention item (CONTRACT.md §4.1). When the desktop answers a
//! token request with `signin_required` (it is showing the sign-in window), the engine raises ONE
//! item — deduplicated across resources and concurrent requests — naming the machine and the
//! tool (and session) waiting. It clears when a token arrives or the window is closed; when the
//! wait times out it turns into a "sign-in timed out" item carrying the retry hint, which leaves
//! the inbox on its own after [`FAILED_TTL`].

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use roster::attention::{AttentionAction, AttentionItem, AttentionKind};

use crate::wire::M365TokenRequestId;

/// Id of the open sign-in item.
pub const ITEM_ID: &str = "m365_signin";
/// Id prefix of a timed-out sign-in item (`m365_signin_failed:<ms>`).
pub const FAILED_PREFIX: &str = "m365_signin_failed:";
/// How long a timed-out item stays in the inbox.
pub const FAILED_TTL: Duration = Duration::from_secs(3600);
/// The item's action: RPC `m365_signin_show`, which publishes `m365.signin-show`.
pub const SHOW_ACTION_ID: &str = "m365_signin_show";

tokio::task_local! {
    /// The tool call a token request is made for (set by [`crate::tools::run`]); the sign-in
    /// item names it.
    pub static WAITER: Waiter;
}

/// Who waits for a token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiter {
    /// The calling session, if known.
    pub session: Option<String>,
    /// The tool name (`m365_calendar_view`).
    pub tool: String,
}

impl Waiter {
    /// The waiter of the current task, if a tool call set one.
    #[must_use]
    pub fn current() -> Option<Self> {
        WAITER.try_with(Clone::clone).ok()
    }
}

/// One request waiting on the sign-in window.
#[derive(Clone, Debug)]
struct Waiting {
    machine: String,
    waiter: Option<Waiter>,
    at_ms: u64,
}

#[derive(Default)]
struct State {
    /// Requests currently waiting on the sign-in window, by id.
    open: BTreeMap<M365TokenRequestId, Waiting>,
    /// The timed-out item, while it is shown.
    failed: Option<AttentionItem>,
}

type Notify = Box<dyn Fn() + Send + Sync>;

/// The sign-in item's state; also the Attention inbox source ([`roster::attention::Source`]).
#[derive(Default)]
pub struct SigninAlert {
    state: Mutex<State>,
    notify: Mutex<Option<Notify>>,
}

impl SigninAlert {
    /// A fresh alert holder.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Call `f` whenever the items change (the plugin asks the inbox to re-gather).
    pub fn set_notify(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.notify.lock() = Some(Box::new(f));
    }

    fn changed(&self) {
        if let Some(f) = self.notify.lock().as_ref() {
            f();
        }
    }

    /// Request `id` is waiting on the sign-in window shown on `machine`. Raises the item if none
    /// is open; a second request joins the open one.
    pub fn raise(&self, id: M365TokenRequestId, machine: &str, waiter: Option<Waiter>) {
        let first = {
            let mut s = self.state.lock();
            let first = s.open.is_empty();
            s.failed = None;
            s.open.entry(id).or_insert_with(|| Waiting {
                machine: machine.to_owned(),
                waiter,
                at_ms: now_ms(),
            });
            first
        };
        if first {
            tracing::info!(target: "m365", machine, "sign-in window shown; Attention item raised");
            self.changed();
        }
    }

    /// Request `id` got its token, or the window was closed: it stops waiting. The item goes
    /// when no request waits any more.
    pub fn resolve(&self, id: M365TokenRequestId) {
        let cleared = {
            let mut s = self.state.lock();
            s.open.remove(&id).is_some() && s.open.is_empty()
        };
        if cleared {
            tracing::info!(target: "m365", "sign-in Attention item cleared");
            self.changed();
        }
    }

    /// Request `id` timed out waiting for the sign-in: when it was the last waiting, the item
    /// becomes the timed-out item with the retry hint.
    pub fn fail(&self, id: M365TokenRequestId, wait: Duration) {
        let failed = {
            let mut s = self.state.lock();
            let Some(w) = s.open.remove(&id) else { return };
            if !s.open.is_empty() {
                return;
            }
            let now = now_ms();
            let detail = format!(
                "Nobody signed in to Microsoft 365 on {} within {} minutes, so {} failed. Open the \
                 theuth desktop app there, sign in to Microsoft 365 when the window appears, then \
                 ask the agent to retry.",
                w.machine,
                wait.as_secs().div_ceil(60),
                w.waiter
                    .as_ref()
                    .map_or_else(|| "the request".to_owned(), |x| format!("`{}`", x.tool)),
            );
            s.failed = Some(AttentionItem {
                session: w.waiter.and_then(|x| x.session),
                waiting_since_ms: None,
                expires_ms: Some(now + FAILED_TTL.as_millis() as u64),
                ..AttentionItem::new(
                    format!("{FAILED_PREFIX}{now}"),
                    AttentionKind::Blocked,
                    "Microsoft 365 sign-in timed out".into(),
                    Some(detail),
                    now,
                )
            });
            true
        };
        if failed {
            tracing::warn!(target: "m365", "sign-in timed out; Attention item marked failed");
            self.changed();
        }
    }

    /// The user signed in explicitly: the timed-out item (its hint asks for exactly that) goes.
    pub fn clear_failed(&self) {
        let cleared = self.state.lock().failed.take().is_some();
        if cleared {
            tracing::info!(target: "m365", "timed-out sign-in Attention item cleared by an explicit sign-in");
            self.changed();
        }
    }

    /// The current items: the open sign-in item, or the timed-out one, or nothing.
    #[must_use]
    pub fn items(&self) -> Vec<AttentionItem> {
        let mut s = self.state.lock();
        if let Some(first) = s.open.values().min_by_key(|w| w.at_ms).cloned() {
            let others = s.open.len() - 1;
            let who = match &first.waiter {
                Some(w) => format!("`{}`", w.tool),
                None => "A Microsoft 365 tool".to_owned(),
            };
            let more = match others {
                0 => String::new(),
                1 => " (and 1 more request)".to_owned(),
                n => format!(" (and {n} more requests)"),
            };
            let detail = format!(
                "theuth on {} is showing the Microsoft 365 sign-in window. {who}{more} is waiting \
                 for you to sign in there.",
                first.machine
            );
            let mut params = BTreeMap::new();
            params.insert("machine".to_owned(), first.machine.clone());
            return vec![AttentionItem {
                session: first.waiter.and_then(|w| w.session),
                actions: vec![AttentionAction {
                    id: SHOW_ACTION_ID.into(),
                    label: "Show sign-in window".into(),
                    method: "m365_signin_show".into(),
                    params,
                }],
                ..AttentionItem::new(
                    ITEM_ID.into(),
                    AttentionKind::Blocked,
                    "Sign in to Microsoft 365".into(),
                    Some(detail),
                    first.at_ms,
                )
            }];
        }
        if s.failed
            .as_ref()
            .is_some_and(|f| f.expires_ms.is_some_and(|e| e <= now_ms()))
        {
            s.failed = None;
        }
        s.failed.iter().cloned().collect()
    }
}

#[async_trait::async_trait]
impl roster::attention::Source for SigninAlert {
    async fn items(&self) -> Vec<AttentionItem> {
        SigninAlert::items(self)
    }
}

/// The engine's one sign-in item holder (a [`runtime::Runtime`] extension), shared by the token
/// source and the explicit sign-in reset.
pub fn shared(rt: &runtime::Runtime) -> Arc<SigninAlert> {
    rt.extension(SigninAlert::new)
}

/// Register `alert` with the Attention inbox once it runs, and re-gather on every change.
pub async fn register(rt: runtime::Runtime, alert: Arc<SigninAlert>) {
    use roster::attention::{ATTENTION_ACTOR, Attention, ForceRecheck, RegisterSource};
    let Some(attention) = rt.lookup_when::<Attention>(ATTENTION_ACTOR).await else {
        tracing::info!(target: "m365", "no Attention inbox on this engine; sign-in items are not shown");
        return;
    };
    let weak = attention.downgrade();
    alert.set_notify(move || {
        if let Some(a) = weak.upgrade() {
            tokio::spawn(async move {
                let _ = a.tell(ForceRecheck).await;
            });
        }
    });
    let source: Arc<dyn roster::attention::Source> = alert;
    if let Err(e) = attention.tell(RegisterSource(source)).await {
        tracing::warn!(target: "m365", error = %e, "attention source not registered");
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
