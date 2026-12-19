//! Microsoft 365 tokens for the engine's m365 tools, captured from Outlook and Teams on the web (no app
//! registration; modelled on opencalendarcompanion's `OwaTokenProvider`, MIT).
//!
//! Two hidden windows, one per [`Site`]: [`Site::Outlook`] (`m365`) loads Outlook on the web and yields
//! the Outlook REST, Microsoft Graph and Teams presence tokens; [`Site::Teams`] (`m365-teams`) loads Teams
//! on the web, only when a `teams` token is asked for, and yields the Substrate token the transcript tools
//! use (crates/m365/TEAMS-TOKENS.md). Both share one persistent data store (cookies survive restarts and
//! one Microsoft sign-in serves both; tokens never leave memory). The user's SSO signs them in; a window is
//! shown, centred, only when sign-in needs the user. The bearer tokens the pages send are captured two ways:
//!
//! - on every platform, [`CAPTURE_JS`] (injected at document start, main frame) wraps `fetch` and
//!   `XMLHttpRequest` and reports `{origin, token}` over Tauri IPC to the inlined plugin command
//!   `plugin:m365|capture`; `capabilities/m365.json` grants that one command to these windows' own page
//!   origins only. It does not see worker requests: on macOS and Linux it turns service workers off in
//!   these windows so the pages call from the document.
//! - on Windows also WebView2's `WebResourceRequested` with source kinds `ALL` (`windows.rs`), which sees
//!   dedicated, shared and service worker requests too.
//!
//! Either way a token is kept only when [`origins::Cloud::classify`] accepts the triple (the window's site,
//! its own top-level URL, which the navigation pinning keeps on its pages or sign-in pages, and the request
//! origin), its tenant and account match the session's (the first `tid`/`oid` pin them), its audience does
//! not name another resource and it is not the token Microsoft last rejected ([`broker`]). The log says
//! where each token came from, its resource, expiry and tenant, never the token.
//!
//! Navigation ([`top_level_decision`]): the top frame may load Outlook, Teams, Microsoft sign-in, `about:`,
//! and the https pages of a federated identity provider while a sign-in is in progress: the current page is a
//! Microsoft sign-in page or a hop reached from one, or the page moves away from the site's own page while a
//! token is awaited (on macOS a server redirect Microsoft sign-in → IdP commits once, at the IdP), or the
//! origin is one a sign-in passed through on its way to a token earlier this session. Anything else is
//! refused and never handed to the system browser (a refused load is the page navigating itself); a second
//! refusal of one origin in a load, or three in 30 s, stops the sign-in with a reason until the user signs in
//! explicitly ([`note_refusal`]). An OAuth error redirect stops it too ([`oauth_error`]). Only a pop-up the
//! user sees opens in the system browser, rate-limited ([`OpenLimiter`]). On Windows `on_navigation` sees
//! top-level navigations only; on macOS and Linux it also sees subframes (with no frame flag), so there it
//! refuses only non-web schemes and the top-level rule runs when a page load starts ([`on_page_load`]),
//! sending a refused page back.
//!
//! The engine asks for tokens over the shell's own owner WebSocket ([`engine`]).

mod broker;
mod claims;
mod engine;
mod origins;
#[cfg(windows)]
mod windows;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::webview::{NewWindowResponse, PageLoadEvent, PageLoadPayload};
use tauri::{
    AppHandle, Emitter, EventTarget, Manager, Runtime, Url, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::{oneshot, watch};

use broker::{Broker, Capture, Captured, Failure, Reply, Request};
use claims::Claims;
use origins::Cloud;

pub(crate) use engine::start;

/// The API a token is for; the same serde names as `m365::Resource` (CONTRACT.md §1). The desktop does
/// not link the engine crates, so the names are repeated here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Resource {
    Graph,
    Outlook,
    Presence,
    /// Substrate (`substrate.office.com`), from Teams on the web.
    Teams,
}

impl Resource {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Graph => "graph",
            Self::Outlook => "outlook",
            Self::Presence => "presence",
            Self::Teams => "teams",
        }
    }

    /// The site whose page sends this resource's token.
    pub(crate) const fn site(self) -> Site {
        match self {
            Self::Teams => Site::Teams,
            Self::Graph | Self::Outlook | Self::Presence => Site::Outlook,
        }
    }
}

/// A web app whose page the desktop loads to capture tokens: one hidden window each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Site {
    Outlook,
    Teams,
}

impl Site {
    const ALL: [Self; 2] = [Self::Outlook, Self::Teams];

    const fn idx(self) -> usize {
        self as usize
    }

    /// The window's label; `capabilities/m365.json` names both.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Outlook => "m365",
            Self::Teams => "m365-teams",
        }
    }

    fn from_label(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.label() == label)
    }

    const fn title(self) -> &'static str {
        match self {
            Self::Outlook => "Sign in to Microsoft 365 — theuth",
            Self::Teams => "Sign in to Microsoft Teams — theuth",
        }
    }

    const fn app(self) -> &'static str {
        match self {
            Self::Outlook => "Outlook on the web",
            Self::Teams => "Teams on the web",
        }
    }
}

/// Outlook on the web, unless `THEUTH_M365_OWA_URL` names another commercial Outlook URL.
pub(crate) const DEFAULT_OWA: &str = "https://outlook.office.com/mail/";
/// Teams on the web (new Teams; `teams.microsoft.com` redirects here or serves it too).
const TEAMS_URL: &str = "https://teams.cloud.microsoft/";
const OWA_ENV: &str = "THEUTH_M365_OWA_URL";
/// The windows' own WebKit data store (macOS 14+; older systems use the app's default store).
#[cfg(target_os = "macos")]
const DATA_STORE: [u8; 16] = *b"theuth-m365-owa1";
/// Settings listens for this ([`Status`]).
pub(crate) const STATUS_EVENT: &str = "m365-status";

/// No token this long after a load starts: show the window for sign-in.
const PROMPT_AFTER: Duration = Duration::from_secs(20);
/// A request waits this long before it shows the window or answers `unavailable`.
const WAIT_FOR: Duration = Duration::from_secs(45);
/// A sign-in page still up this long after it finished loading needs the user.
const SIGN_IN_SETTLE: Duration = Duration::from_secs(3);
/// Unload a page (about:blank) after this long without a request.
const IDLE_UNLOAD: Duration = Duration::from_secs(120);
/// F2: this many refused top-level loads of any origin within [`REFUSAL_WINDOW`] are a loop.
const REFUSALS_IN_WINDOW: usize = 3;
const REFUSAL_WINDOW: Duration = Duration::from_secs(30);
/// F3: the system browser opens at most once per origin per [`OPEN_WINDOW`], and this often in all.
const OPENS_PER_WINDOW: usize = 3;
const OPEN_WINDOW: Duration = Duration::from_secs(60);

const CAPTURE_JS: &str = include_str!("capture.js");

/// What the user reads when a wait ends without a token.
const NEEDS_SIGN_IN: &str = "Open theuth desktop and sign in to Microsoft 365 in its sign-in window (or Settings › Integrations › Microsoft 365 › Sign in), then try again.";
const CANCELLED: &str = "Microsoft 365 sign-in was cancelled (the sign-in window was closed). Sign in from theuth Settings › Integrations › Microsoft 365, then try again.";
const SIGNED_OUT: &str = "Signed out of Microsoft 365. Sign in from theuth Settings › Integrations › Microsoft 365, then try again.";

/// Managed state: the token broker and the windows' state, behind one lock never held across `.await`.
pub(crate) struct M365 {
    inner: Mutex<Inner>,
    /// The live engine connection (`engine.rs`), for owner RPCs outside a token request (`m365_signin_reset`).
    engine: Mutex<Option<engine::Rpc>>,
}

struct Inner {
    broker: Broker,
    cloud: &'static Cloud,
    sites: [SiteState; 2],
    /// Origins of identity providers a sign-in passed through on its way to a captured token, for the
    /// process lifetime: their pages may load at the top level without a Microsoft hop first (F1).
    idps: HashSet<String>,
    /// System-browser opens (F3).
    opens: OpenLimiter,
}

/// One window's state.
struct SiteState {
    /// The page it loads.
    url: Url,
    /// Shown for sign-in.
    visible: bool,
    /// Its page (not about:blank) is the target of the window.
    loaded: bool,
    /// The current top-level page is a sign-in page or a federated hop reached from one.
    signing_in: bool,
    /// The last top-level page allowed to load (F1: leaving the site's own page while a token is awaited
    /// is a sign-in).
    prev_page: Option<Url>,
    /// Identity-provider origins this sign-in passed through; learned into [`Inner::idps`] with a token.
    hops: Vec<String>,
    /// Refused top-level loads of the current load (F2).
    refusals: Refusals,
    /// Counts top-level page loads, so a delayed check knows whether the page moved on.
    page_loads: u64,
    /// Bumped by every request and capture; the idle timer only unloads when it is unchanged.
    idle_gen: u64,
    /// Calls of the page script, for the "no capture at all" diagnostic.
    script_reports: u64,
    /// The window is on screen: claimed requests tell the engine `signin_required` (`engine.rs`).
    shown: watch::Sender<bool>,
}

impl SiteState {
    fn new(url: Url) -> Self {
        Self {
            url,
            visible: false,
            loaded: false,
            signing_in: false,
            prev_page: None,
            hops: Vec::new(),
            refusals: Refusals::default(),
            page_loads: 0,
            idle_gen: 0,
            script_reports: 0,
            shown: watch::Sender::new(false),
        }
    }

    /// Record whether the window is on screen.
    fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        self.shown
            .send_if_modified(|v| std::mem::replace(v, visible) != visible);
    }
}

impl Inner {
    fn site(&mut self, site: Site) -> &mut SiteState {
        &mut self.sites[site.idx()]
    }
}

impl Default for M365 {
    fn default() -> Self {
        let (owa, cloud) = configured_owa();
        Self {
            inner: Mutex::new(Inner {
                broker: Broker::default(),
                cloud,
                sites: [
                    SiteState::new(owa),
                    SiteState::new(Url::parse(TEAMS_URL).expect("Teams URL")),
                ],
                idps: HashSet::new(),
                opens: OpenLimiter::default(),
            }),
            engine: Mutex::new(None),
        }
    }
}

/// Refused top-level loads of one load (F2).
#[derive(Default)]
struct Refusals {
    by_origin: HashMap<String, u32>,
    recent: VecDeque<Instant>,
}

/// What [`note_refusal`] decided.
#[derive(Debug, PartialEq, Eq)]
enum RefusalVerdict {
    /// Send the page back to the site's page (macOS, Linux) or just cancel it (Windows).
    Back,
    /// A redirect loop: stop the sign-in ([`stop_sign_in`]).
    Stop,
}

/// Count a refused top-level load of `origin`: the second of one origin in a load, or the
/// [`REFUSALS_IN_WINDOW`]th of any within [`REFUSAL_WINDOW`], is a loop.
fn note_refusal(st: &mut SiteState, origin: &str, now: Instant) -> RefusalVerdict {
    let r = &mut st.refusals;
    let same = r.by_origin.entry(origin.to_owned()).or_default();
    *same += 1;
    let same = *same;
    r.recent
        .retain(|t| now.saturating_duration_since(*t) < REFUSAL_WINDOW);
    r.recent.push_back(now);
    if same >= 2 || r.recent.len() >= REFUSALS_IN_WINDOW {
        RefusalVerdict::Stop
    } else {
        RefusalVerdict::Back
    }
}

/// System-browser opens: at most one per origin and [`OPENS_PER_WINDOW`] in all per [`OPEN_WINDOW`] (F3).
#[derive(Default)]
struct OpenLimiter {
    opened: VecDeque<(String, Instant)>,
}

impl OpenLimiter {
    fn allow(&mut self, origin: &str, now: Instant) -> bool {
        self.opened
            .retain(|(_, t)| now.saturating_duration_since(*t) < OPEN_WINDOW);
        if self.opened.len() >= OPENS_PER_WINDOW || self.opened.iter().any(|(o, _)| o == origin) {
            return false;
        }
        self.opened.push_back((origin.to_owned(), now));
        true
    }
}

/// `THEUTH_M365_OWA_URL` when it is an https Outlook on the web URL of the commercial cloud, else
/// [`DEFAULT_OWA`].
fn configured_owa() -> (Url, &'static Cloud) {
    let default = || {
        (
            Url::parse(DEFAULT_OWA).expect("default OWA URL"),
            &origins::COMMERCIAL,
        )
    };
    let Ok(raw) = std::env::var(OWA_ENV) else {
        return default();
    };
    match Url::parse(raw.trim())
        .ok()
        .and_then(|u| Cloud::for_owa(&u).map(|c| (u, c)))
    {
        Some((url, cloud)) => {
            tracing::info!(owa = %origin_of(&url), cloud = cloud.name, "m365: Outlook URL from {OWA_ENV}");
            (url, cloud)
        }
        None => {
            tracing::warn!(
                "m365: {OWA_ENV} is not an https Outlook on the web URL of the commercial cloud; using {DEFAULT_OWA}"
            );
            default()
        }
    }
}

fn lock<R: Runtime>(app: &AppHandle<R>) -> std::sync::MutexGuard<'_, Inner> {
    app.state::<M365>()
        .inner()
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Follows whether `site`'s window is on screen.
pub(crate) fn shown<R: Runtime>(app: &AppHandle<R>, site: Site) -> watch::Receiver<bool> {
    lock(app).site(site).shown.subscribe()
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// `exp` as RFC 3339 UTC for the log, with minutes left.
fn expiry_text(exp: i64, now: i64) -> String {
    let days = exp.div_euclid(86_400);
    let secs = exp.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z ({} min left)",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60,
        (exp - now) / 60
    )
}

/// Origin of `url` for the log (no path, query or userinfo).
fn origin_of(url: &Url) -> String {
    match url.scheme() {
        "http" | "https" => url.origin().ascii_serialization(),
        other => format!("{other}:"),
    }
}

/// Origin and path of `url` for the log (no query, fragment or userinfo): an IdP hop's path says which step
/// of its flow it was (`/login/agentlessDsso/auth`).
fn origin_path(url: &Url) -> String {
    match url.scheme() {
        "http" | "https" => format!("{}{}", url.origin().ascii_serialization(), url.path()),
        other => format!("{other}:"),
    }
}

fn blank() -> Url {
    Url::parse("about:blank").expect("about:blank")
}

// ---------------------------------------------------------------------------------------------------------------------
// Token requests (the engine round trip, `engine.rs`).

/// What [`begin`] decided.
pub(crate) enum Begin {
    /// A cached, unexpired token of the current load.
    Ready(Captured),
    /// Wait on [`finish`]; `load`: nothing else of its site was waiting, so call [`load`] (after claiming).
    Wait {
        rx: oneshot::Receiver<Reply>,
        load: bool,
    },
}

/// Start a token request for `resource`: the cached token, or a wait.
pub(crate) fn begin<R: Runtime>(app: &AppHandle<R>, resource: Resource) -> Result<Begin, Failure> {
    let mut inner = lock(app);
    inner.site(resource.site()).idle_gen += 1;
    match inner.broker.request(resource, now_secs()) {
        Request::Ready(c) => Ok(Begin::Ready(c)),
        Request::Wait { rx, load } => Ok(Begin::Wait { rx, load }),
        Request::Failed(f) => Err(f),
    }
}

/// Wait for the token of [`Begin::Wait`], up to `limit` (the engine's wait after a claim). After
/// [`WAIT_FOR`], a load that captured other tokens but not this one while nobody is signing in ends with
/// [`Failure::Unavailable`]; a load that captured nothing shows the sign-in window and keeps waiting.
pub(crate) async fn finish<R: Runtime>(
    app: &AppHandle<R>,
    resource: Resource,
    mut rx: oneshot::Receiver<Reply>,
    limit: Duration,
) -> Result<Captured, Failure> {
    let site = resource.site();
    let start = tokio::time::Instant::now();
    let soft = start + WAIT_FOR;
    let hard = start + limit.max(WAIT_FOR);
    let mut until = soft;
    let result = loop {
        match tokio::time::timeout_at(until, &mut rx).await {
            Ok(Ok(reply)) => break reply,
            Ok(Err(_)) => {
                break Err(Failure::Other(
                    "the Microsoft 365 token wait was dropped".into(),
                ));
            }
            Err(_) => {
                let (captured, visible) = {
                    let mut inner = lock(app);
                    let captured = inner.broker.captured_since_load(site);
                    (captured, inner.site(site).visible)
                };
                if until == soft && hard > soft && (visible || !captured) {
                    tracing::info!(
                        resource = resource.name(),
                        wait_s = (hard - soft).as_secs(),
                        "m365: no token yet; waiting for the user to sign in"
                    );
                    if !visible {
                        show_for_sign_in(app, site, "no token within 45 s of the request");
                    }
                    until = hard;
                    continue;
                }
                tracing::warn!(
                    resource = resource.name(),
                    captured_since_load = captured,
                    window_shown = visible,
                    waited_s = start.elapsed().as_secs(),
                    "m365: no token in time"
                );
                break Err(if captured {
                    Failure::Unavailable(resource)
                } else {
                    Failure::NotSignedIn(NEEDS_SIGN_IN.into())
                });
            }
        }
    };
    schedule_idle_unload(app, site);
    result
}

/// The engine got a 401 with the token for `resource`: drop it (and refuse it again); the next request
/// reloads the page.
pub(crate) fn invalidate<R: Runtime>(app: &AppHandle<R>, resource: Resource) {
    let dropped = lock(app).broker.invalidate(resource);
    tracing::info!(
        resource = resource.name(),
        dropped,
        "m365: token invalidated by the engine"
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// Capture.

/// Where a token was read.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Source {
    /// [`CAPTURE_JS`] in the page.
    Script,
    /// WebView2 `WebResourceRequested` (Windows), with the request's source kind. Built on Windows
    /// only; the kind is read only through `Debug` (the capture logs).
    #[allow(dead_code)]
    WebView2(&'static str),
}

/// A bearer token `site`'s page sent to `request` while `page` was its top-level document.
pub(crate) fn on_token<R: Runtime>(
    app: &AppHandle<R>,
    site: Site,
    request: &Url,
    page: &Url,
    bearer: &str,
    source: Source,
) {
    let token = claims::strip_bearer(bearer);
    if token.is_empty() {
        // A probe: a request to an allowed host without an Authorization header, so "no traffic" and
        // "traffic we could not read a token from" stay apart in the log. Origin and source only.
        tracing::info!(?site, request = %origin_of(request), page = %origin_of(page), ?source, "m365: probe: a request without an Authorization header");
        return;
    }
    let now = now_secs();
    let mut inner = lock(app);
    if matches!(source, Source::Script) {
        inner.site(site).script_reports += 1;
    }
    let cloud = inner.cloud;
    let Some(resource) = cloud.classify(site, request, page) else {
        tracing::info!(
            ?site,
            request = %origin_of(request),
            page = %origin_of(page),
            ?source,
            "m365: ignored an Authorization header: not an allowed page and service pair"
        );
        return;
    };
    let claims = Claims::read(token);
    let outcome = inner.broker.capture(
        cloud,
        resource,
        &origin_of(request),
        token,
        claims.as_ref(),
        now,
    );
    match outcome {
        Capture::Stored {
            seq,
            answered,
            new_user,
        } => {
            let audience = claims
                .as_ref()
                .map_or_else(|| "claims unreadable".to_owned(), Claims::audience_text);
            let expires = claims.as_ref().and_then(|c| c.expires).map_or_else(
                || "unknown (assumed 45 min)".into(),
                |e| expiry_text(e, now),
            );
            tracing::info!(
                resource = resource.name(),
                from = %origin_of(request),
                page = %origin_of(page),
                ?source,
                seq,
                load = inner.broker.epoch(site),
                tenant = inner.broker.tenant().unwrap_or("unknown"),
                %audience,
                %expires,
                answered,
                "m365: captured a token"
            );
            if let Some(base) = cloud.api_base_for(request, page) {
                tracing::debug!(outlook_base = %base, "m365: Outlook REST origin in use by the page");
            }
            let state = inner.site(site);
            state.idle_gen += 1;
            let hide = state.visible;
            state.set_visible(false);
            state.signing_in = false;
            // The sign-in that led here worked: its identity providers may load directly next time (F1).
            for idp in std::mem::take(&mut state.hops) {
                if inner.idps.insert(idp.clone()) {
                    tracing::info!(?site, %idp, "m365: learned an identity provider of this sign-in");
                }
            }
            let pending = inner.broker.pending_on(site);
            drop(inner);
            if hide {
                tracing::info!(?site, "m365: tokens flow; hiding the sign-in window");
                if let Some(w) = app.get_webview_window(site.label()) {
                    log_err(w.hide(), "hide");
                }
            }
            if new_user || hide {
                emit_status(app);
            }
            if pending == 0 {
                schedule_idle_unload(app, site);
            }
        }
        Capture::Duplicate | Capture::KeptPreferred => {}
        Capture::Rejected => {
            // The page's own cache still holds the token Microsoft revoked (a claims challenge, a password
            // reset): only an interactive sign-in gets a new one.
            let waiting =
                inner.broker.pending_resources().contains(&resource) && !inner.site(site).visible;
            drop(inner);
            tracing::info!(
                resource = resource.name(),
                waiting,
                "m365: the page sent the token Microsoft just rejected"
            );
            if waiting {
                show_for_sign_in(app, site, "the page still holds the rejected token");
            }
        }
        Capture::OtherAccount => tracing::warn!(
            resource = resource.name(),
            "m365: refused a token of another account than this session's (switch account in Settings to change it)"
        ),
        Capture::Opaque => tracing::info!(
            resource = resource.name(),
            from = %origin_of(request),
            "m365: refused a token that is not a JWT (personal accounts send opaque tokens)"
        ),
        Capture::OtherTenant { pinned, tenant } => tracing::warn!(
            resource = resource.name(),
            %tenant,
            %pinned,
            "m365: refused a token of another tenant than this session's"
        ),
        Capture::WrongAudience => tracing::warn!(
            resource = resource.name(),
            audience = %claims.as_ref().map(Claims::audience_text).unwrap_or_default(),
            "m365: refused a token whose audience belongs to another service"
        ),
    }
}

/// `plugin:m365|capture`: [`CAPTURE_JS`] reports a token. Only these windows' own page origins reach it
/// (`capabilities/m365.json`); the page is the webview's own URL, not anything the script says.
#[tauri::command]
async fn capture<R: Runtime>(
    webview: tauri::Webview<R>,
    origin: String,
    token: String,
) -> Result<(), String> {
    let Some(site) = Site::from_label(webview.label()) else {
        return Err("refused".into());
    };
    let page = webview.url().map_err(|e| e.to_string())?;
    let request = Url::parse(&origin).map_err(|_| "bad origin".to_owned())?;
    on_token(
        webview.app_handle(),
        site,
        &request,
        &page,
        &token,
        Source::Script,
    );
    Ok(())
}

/// The inlined plugin that serves [`capture`] (`build.rs` declares its permission).
pub(crate) fn plugin<R: Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("m365")
        .invoke_handler(tauri::generate_handler![capture])
        .build()
}

// ---------------------------------------------------------------------------------------------------------------------
// The windows.

/// [`CAPTURE_JS`] for `site`: its page hosts and, per resource it serves, the request hosts.
fn capture_script(cloud: &Cloud, site: Site) -> String {
    let targets: Vec<(&str, &[&str])> = match site {
        Site::Outlook => vec![
            (Resource::Graph.name(), cloud.graph),
            (Resource::Presence.name(), cloud.presence),
            (Resource::Outlook.name(), cloud.outlook),
        ],
        Site::Teams => vec![(Resource::Teams.name(), cloud.substrate)],
    };
    CAPTURE_JS
        .replace(
            "__PAGES__",
            &serde_json::to_string(cloud.pages(site)).unwrap_or_else(|_| "[]".into()),
        )
        .replace(
            "__TARGETS__",
            &serde_json::to_string(&targets).unwrap_or_else(|_| "[]".into()),
        )
        // Windows reads service-worker requests through WebView2 (`windows.rs`); elsewhere they would be
        // invisible, so the script turns service workers off and the page calls from the document.
        .replace("__BLOCK_SW__", if cfg!(windows) { "false" } else { "true" })
}

/// `site`'s window, created hidden on first use.
fn window<R: Runtime>(app: &AppHandle<R>, site: Site) -> Result<WebviewWindow<R>, String> {
    if let Some(w) = app.get_webview_window(site.label()) {
        return Ok(w);
    }
    let cloud = lock(app).cloud;
    let nav_app = app.clone();
    let popup_app = app.clone();
    let builder = WebviewWindowBuilder::new(app, site.label(), WebviewUrl::External(blank()))
        .title(site.title())
        .inner_size(900.0, 760.0)
        .visible(false)
        .focused(false)
        .center()
        .initialization_script(capture_script(cloud, site))
        .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
        .on_navigation(move |url| on_navigation(&nav_app, site, url))
        // `window.open` (an MFA or consent pop-up): a Microsoft sign-in, Outlook or Teams page loads in
        // place, anything else opens in the system browser.
        .on_new_window(move |url, _features| {
            let cloud = lock(&popup_app).cloud;
            if url.scheme() == "https" && cloud.may_navigate(&url) {
                tracing::info!(?site, to = %origin_of(&url), "m365: a pop-up loads in the sign-in window");
                if let Some(w) = popup_app.get_webview_window(site.label()) {
                    log_err(w.navigate(url), "navigate to the pop-up");
                }
            } else {
                open_outside(&popup_app, &url, "a pop-up");
            }
            NewWindowResponse::Deny
        })
        .on_page_load(move |w, payload| on_page_load(&w, site, &payload));
    // One store for both windows: one Microsoft sign-in serves Outlook and Teams.
    #[cfg(target_os = "macos")]
    let builder = builder
        .user_agent(crate::webview::user_agent())
        .profile_identifier(DATA_STORE);
    #[cfg(not(target_os = "macos"))]
    let builder = builder.data_directory(
        app.path()
            .app_data_dir()
            .map_err(|e| e.to_string())?
            .join("m365-webview"),
    );
    let w = builder
        .build()
        .map_err(|e| format!("could not open the Microsoft 365 sign-in window: {e}"))?;
    #[cfg(windows)]
    windows::install(&w, cloud, site);
    tracing::info!(?site, cloud = cloud.name, "m365: sign-in webview created");
    Ok(w)
}

/// Start a load of `site`'s page: a new epoch, then the prompt and give-up timers of that epoch. Never
/// under a sign-in in progress: the request joins it.
pub(crate) fn load<R: Runtime>(app: &AppHandle<R>, site: Site) -> Result<(), String> {
    let w = window(app, site)?;
    let (epoch, url) = {
        let mut inner = lock(app);
        let state = inner.site(site);
        if state.loaded && (state.visible || state.signing_in) {
            tracing::info!(
                ?site,
                "m365: a sign-in is in progress; joining it instead of reloading"
            );
            return Ok(());
        }
        state.loaded = true;
        state.refusals = Refusals::default();
        state.hops.clear();
        let url = state.url.clone();
        (inner.broker.begin_load(site), url)
    };
    tracing::info!(?site, load = epoch, url = %origin_of(&url), "m365: loading {}", site.app());
    w.navigate(url).map_err(|e| e.to_string())?;
    let prompt_app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(PROMPT_AFTER).await;
        let (current, pending, captured, visible, script_reports) = {
            let mut inner = lock(&prompt_app);
            let current = inner.broker.epoch(site) == epoch;
            let pending = inner.broker.pending_on(site);
            let captured = inner.broker.captured_since_load(site);
            let state = inner.site(site);
            (
                current,
                pending,
                captured,
                state.visible,
                state.script_reports,
            )
        };
        if current && pending > 0 && !captured && !visible {
            tracing::info!(
                ?site,
                load = epoch,
                script_reports,
                "m365: no token {} s after load",
                PROMPT_AFTER.as_secs()
            );
            show_for_sign_in(&prompt_app, site, "no token 20 s after the load");
        }
    });
    let give_up_app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(WAIT_FOR).await;
        let gone = {
            let mut inner = lock(&give_up_app);
            if inner.broker.epoch(site) != epoch
                || !inner.broker.captured_since_load(site)
                || inner.broker.pending_on(site) == 0
                || inner.site(site).visible
            {
                return;
            }
            let why = inner.broker.why_gave_up(site);
            let gone = inner.broker.give_up(site);
            tracing::warn!(
                ?site,
                load = epoch,
                "m365: {} signed in but did not call these services: {why}",
                site.app()
            );
            gone
        };
        if !gone.is_empty() {
            unload(&give_up_app, site, "gave up waiting");
        }
    });
    Ok(())
}

/// Show `site`'s window centred for the user to sign in, loading its page when it is not loaded.
/// Shows only: an automatic prompt never lifts a block ([`explicit_sign_in`] does, F4).
pub(crate) fn show_for_sign_in<R: Runtime>(app: &AppHandle<R>, site: Site, why: &str) {
    let needs_load = {
        let mut inner = lock(app);
        let state = inner.site(site);
        state.idle_gen += 1;
        let needs_load = !state.loaded;
        // Mark it on screen after the load decision: `load` joins a visible window instead of loading.
        if !needs_load {
            state.set_visible(true);
        }
        needs_load
    };
    if needs_load {
        if let Err(e) = load(app, site) {
            tracing::warn!(?site, error = %e, "m365: could not load {}", site.app());
            return;
        }
        lock(app).site(site).set_visible(true);
    }
    let Ok(w) = window(app, site) else { return };
    tracing::info!(?site, why, "m365: showing the sign-in window");
    log_err(w.center(), "center");
    log_err(w.show(), "show");
    log_err(w.unminimize(), "unminimize");
    log_err(w.set_focus(), "focus");
    emit_status(app);
}

/// The user asked to sign in (Settings › Sign in or Switch account, the Inbox action): lift the block of a
/// failed sign-in here (F4) and the engine's sign-in latch (`m365_signin_reset`, F5). The automatic prompts
/// do neither.
fn explicit_sign_in<R: Runtime>(app: &AppHandle<R>) {
    lock(app).broker.allow_retry();
    engine::signin_reset(app);
}

/// The engine's Inbox action: show the window of each site a request waits on (Outlook when none). An
/// explicit sign-in.
pub(crate) fn show_waiting<R: Runtime>(app: &AppHandle<R>, why: &str) {
    explicit_sign_in(app);
    let waiting: Vec<Site> = {
        let mut inner = lock(app);
        Site::ALL
            .into_iter()
            .filter(|s| inner.broker.pending_on(*s) > 0)
            .collect()
    };
    if waiting.is_empty() {
        show_for_sign_in(app, Site::Outlook, why);
    }
    for site in waiting {
        show_for_sign_in(app, site, why);
    }
}

/// Release a page's memory: navigate to about:blank (not while the user is signing in or a wait is open).
fn unload<R: Runtime>(app: &AppHandle<R>, site: Site, why: &str) {
    {
        let mut inner = lock(app);
        let pending = inner.broker.pending_on(site);
        let state = inner.site(site);
        if state.visible || !state.loaded || pending > 0 {
            return;
        }
        state.loaded = false;
        state.signing_in = false;
    }
    if let Some(w) = app.get_webview_window(site.label()) {
        tracing::info!(?site, why, "m365: unloading {}", site.app());
        log_err(w.navigate(blank()), "navigate about:blank");
    }
}

/// After [`IDLE_UNLOAD`] without a request or capture, unload.
fn schedule_idle_unload<R: Runtime>(app: &AppHandle<R>, site: Site) {
    let generation = {
        let mut inner = lock(app);
        let state = inner.site(site);
        state.idle_gen += 1;
        state.idle_gen
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(IDLE_UNLOAD).await;
        if lock(&app).site(site).idle_gen == generation {
            unload(&app, site, "idle");
        }
    });
}

/// The user closed a sign-in window: hide it, fail its waits, unload. True for our windows.
pub(crate) fn on_close_requested<R: Runtime>(window: &tauri::Window<R>) -> bool {
    let Some(site) = Site::from_label(window.label()) else {
        return false;
    };
    let app = window.app_handle();
    log_err(window.hide(), "hide");
    {
        let mut inner = lock(app);
        inner.site(site).set_visible(false);
        if inner.broker.pending_on(site) > 0 {
            tracing::info!(?site, waiting = ?inner.broker.pending_resources(), "m365: sign-in window closed; failing its waits");
        }
        inner
            .broker
            .fail_site(site, &Failure::NotSignedIn(CANCELLED.into()));
    }
    unload(app, site, "sign-in window closed");
    emit_status(app);
    true
}

fn open_outside<R: Runtime>(app: &AppHandle<R>, url: &Url, what: &str) {
    if !matches!(url.scheme(), "http" | "https") {
        tracing::info!(
            scheme = url.scheme(),
            "m365: refused {what} to a non-web URL"
        );
        return;
    }
    let origin = origin_of(url);
    if !lock(app).opens.allow(&origin, Instant::now()) {
        tracing::info!(to = %origin, "m365: dropped {what} to the system browser (at most once per site and three times a minute)");
        return;
    }
    tracing::info!(to = %origin, "m365: {what} opens in the system browser");
    if let Err(e) = app.opener().open_url(url.as_str(), None::<&str>) {
        tracing::warn!(error = %e, "m365: could not open the system browser");
    }
}

/// What a window's state says about a top-level navigation ([`top_level_decision`]).
struct NavState<'a> {
    signing_in: bool,
    /// A token request of the site is pending.
    pending: bool,
    visible: bool,
    /// The last top-level page allowed to load.
    prev: Option<&'a Url>,
    /// Identity providers learned this session ([`Inner::idps`]).
    idps: &'a HashSet<String>,
}

/// [`top_level_decision`]'s verdict; `signing_in` is the window's sign-in state once the page loads.
#[derive(Debug, PartialEq, Eq)]
enum TopLevel {
    Allow { signing_in: bool },
    Refuse,
}

/// The top-level rule, in order: Outlook, Teams, Microsoft sign-in and `about:` always; any https page while
/// a sign-in is in progress; an https page reached from the site's own page while a token is awaited (a
/// server redirect Microsoft sign-in → IdP commits once, at the IdP, on macOS: F1); an https page of an
/// identity provider learned this session. Token capture stays pinned to the site's own pages
/// ([`Cloud::classify`]), so an IdP page never supplies a token.
fn top_level_decision(cloud: &Cloud, site: Site, st: &NavState<'_>, url: &Url) -> TopLevel {
    let https = url.scheme() == "https";
    if cloud.may_navigate(url) {
        return TopLevel::Allow {
            signing_in: cloud.is_sign_in(url)
                || (st.signing_in && https && !cloud.is_page(site, url)),
        };
    }
    if !https {
        return TopLevel::Refuse;
    }
    let from_page = st.prev.is_some_and(|p| cloud.is_page(site, p));
    if st.signing_in
        || (from_page && (st.pending || st.visible))
        || st.idps.contains(&origin_of(url))
    {
        TopLevel::Allow { signing_in: true }
    } else {
        TopLevel::Refuse
    }
}

/// The OAuth / OpenID Connect error a top-level URL carries in its query or fragment (`error` and
/// `error_description`), as a short reason with the AADSTS code: `None` when there is none, or when it only
/// says the user must interact (the window's own prompt handles that).
///
/// TODO(fix plan F7, security review first): recognise an identity provider's own 403 page (Okta and the like) by its
/// content. That needs a page script on IdP origins, which widens `capabilities/m365.json`; until it is reviewed, the
/// refusal loop breaker (F2) is what stops such a loop.
fn oauth_error(url: &Url) -> Option<String> {
    let pairs = |u: &Url| {
        let (mut error, mut description) = (None, None);
        for (k, v) in u.query_pairs() {
            match &*k {
                "error" => error = Some(v.into_owned()),
                "error_description" => description = Some(v.into_owned()),
                _ => {}
            }
        }
        Some((error?, description?))
    };
    let (error, description) = pairs(url).or_else(|| {
        let mut f = url.clone();
        f.set_query(url.fragment());
        pairs(&f)
    })?;
    // Page-supplied text: keep an OAuth error code's characters only.
    let error: String = error
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(64)
        .collect();
    if error.is_empty()
        || matches!(
            error.as_str(),
            "interaction_required" | "login_required" | "consent_required"
        )
    {
        return None;
    }
    let code = description.find("AADSTS").map(|i| {
        description[i..]
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .take(16)
            .collect::<String>()
    });
    Some(match code {
        Some(code) => format!("Microsoft sign-in returned {error}: {code}"),
        None => format!("Microsoft sign-in returned {error}"),
    })
}

/// The sign-in cannot go on in the window (a redirect loop, an error redirect): end every wait with `why`
/// and refuse new ones until an explicit sign-in (F2, F7), stop the page and hide the window.
fn stop_sign_in<R: Runtime>(app: &AppHandle<R>, site: Site, why: &str) {
    let (first, hide) = {
        let mut inner = lock(app);
        let first = inner.broker.block(Failure::Other(why.to_owned()));
        let state = inner.site(site);
        let hide = state.visible;
        state.set_visible(false);
        state.loaded = false;
        state.signing_in = false;
        (first, hide)
    };
    if first {
        tracing::warn!(?site, "m365: sign-in stopped: {why}");
    }
    if let Some(w) = app.get_webview_window(site.label()) {
        if hide {
            log_err(w.hide(), "hide");
        }
        log_err(w.navigate(blank()), "navigate about:blank");
    }
    emit_status(app);
}

/// A top-level page of `site` was refused. Never handed to the system browser: the page navigated itself
/// (a redirect or a script), the user did not click. `go_back` (macOS, Linux, where the page already
/// committed): send the window back to the site's page, unless this is a loop ([`note_refusal`]).
fn on_refused<R: Runtime>(app: &AppHandle<R>, site: Site, url: &Url, go_back: bool) {
    let (verdict, back) = {
        let mut inner = lock(app);
        let state = inner.site(site);
        let verdict = note_refusal(state, &origin_of(url), Instant::now());
        let back = if state.loaded {
            state.url.clone()
        } else {
            blank()
        };
        (verdict, back)
    };
    tracing::info!(?site, to = %origin_path(url), ?verdict, "m365: refused a top-level page");
    match verdict {
        RefusalVerdict::Stop => {
            let host = url.host_str().map_or_else(|| origin_of(url), str::to_owned);
            stop_sign_in(
                app,
                site,
                &format!(
                    "Microsoft 365 sign-in was redirected to {host}, which theuth's sign-in window could not follow. Open theuth Settings › Integrations › Microsoft 365 and press Sign in."
                ),
            );
        }
        RefusalVerdict::Back if go_back => {
            if let Some(w) = app.get_webview_window(site.label()) {
                log_err(w.navigate(back), "navigate back");
            }
        }
        RefusalVerdict::Back => {}
    }
}

/// A top-level page of a cloud, proxy or account kind m365 tools cannot use: end every wait with the
/// reason (until the next explicit sign-in) and say it in the log. True when `url` is one.
fn refuse_unsupported<R: Runtime>(app: &AppHandle<R>, url: &Url) -> bool {
    let Some(why) = origins::unsupported(url) else {
        return false;
    };
    let first = lock(app).broker.block(Failure::Other(why.to_owned()));
    if first {
        tracing::warn!(page = %origin_of(url), "m365: unsupported Microsoft 365 setup: {why}");
        emit_status(app);
    }
    true
}

/// `on_navigation`: top-level only on Windows (wry hooks `NavigationStarting`), every frame on macOS and Linux.
fn on_navigation<R: Runtime>(app: &AppHandle<R>, site: Site, url: &Url) -> bool {
    if cfg!(windows) {
        if refuse_unsupported(app, url) {
            return false;
        }
        let decision = {
            let mut guard = lock(app);
            let inner = &mut *guard;
            let cloud = inner.cloud;
            let pending = inner.broker.pending_on(site) > 0;
            let state = &mut inner.sites[site.idx()];
            let decision = top_level_decision(
                cloud,
                site,
                &NavState {
                    signing_in: state.signing_in,
                    pending,
                    visible: state.visible,
                    prev: state.prev_page.as_ref(),
                    idps: &inner.idps,
                },
                url,
            );
            // The page load that follows keeps the hop inside the sign-in (lowered there on the site's page).
            if decision == (TopLevel::Allow { signing_in: true }) {
                state.signing_in = true;
            }
            decision
        };
        if decision == TopLevel::Refuse {
            // wry's `on_navigation` does not say whether WebView2 saw a redirect or a user gesture: never the
            // system browser here (F3). Out of the navigation handler before touching the window.
            let (app, url) = (app.clone(), url.clone());
            tauri::async_runtime::spawn(async move { on_refused(&app, site, &url, false) });
            return false;
        }
        true
    } else {
        // Subframes (the pages embed other Microsoft hosts, sign-in uses hidden iframes) cannot be told
        // apart here; refuse only what is never a web page. `on_page_load` pins the top level.
        matches!(url.scheme(), "https" | "about" | "blob" | "data")
    }
}

/// Top-level page loads: pinning on macOS/Linux, the sign-in state, and the sign-in prompt.
fn on_page_load<R: Runtime>(w: &WebviewWindow<R>, site: Site, payload: &PageLoadPayload<'_>) {
    let app = w.app_handle();
    let url = payload.url().clone();
    let started = matches!(payload.event(), PageLoadEvent::Started);
    if started && origins::unsupported(&url).is_some() {
        if refuse_unsupported(app, &url) {
            log_err(w.navigate(blank()), "navigate about:blank");
        }
        return;
    }
    if started && let Some(why) = oauth_error(&url) {
        tracing::info!(?site, page = %origin_path(&url), "m365: the sign-in came back with an error");
        stop_sign_in(app, site, &why);
        return;
    }
    let mut guard = lock(app);
    let inner = &mut *guard;
    let cloud = inner.cloud;
    let epoch = inner.broker.epoch(site);
    let pending = inner.broker.pending_on(site);
    let state = &mut inner.sites[site.idx()];
    if started {
        let decision = top_level_decision(
            cloud,
            site,
            &NavState {
                signing_in: state.signing_in,
                pending: pending > 0,
                visible: state.visible,
                prev: state.prev_page.as_ref(),
                idps: &inner.idps,
            },
            &url,
        );
        let TopLevel::Allow { signing_in } = decision else {
            // Not reachable on Windows (refused in `on_navigation`); on macOS/Linux the page is leaving our
            // origins: go back to the site's page (or blank), or stop a loop.
            drop(guard);
            on_refused(app, site, &url, true);
            return;
        };
        state.page_loads += 1;
        let was_signing_in = state.signing_in;
        state.signing_in = signing_in;
        state.prev_page = Some(url.clone());
        if signing_in && !cloud.may_navigate(&url) {
            let idp = origin_of(&url);
            if !state.hops.contains(&idp) {
                state.hops.push(idp);
            }
            tracing::info!(
                ?site,
                idp = %origin_path(&url),
                via = if was_signing_in { "sign-in" } else { "redirect from the site's page" },
                "m365: sign-in continues at an identity provider"
            );
        }
        tracing::debug!(?site, page = %origin_of(&url), load = epoch, "m365: page load started");
        return;
    }
    tracing::info!(?site, page = %origin_of(&url), load = epoch, "m365: page loaded");
    if !state.signing_in || state.visible || pending == 0 {
        return;
    }
    // A sign-in page (password, MFA, account picker) still up after a moment needs the user; a silent SSO
    // hop moves on at once.
    let page_load = state.page_loads;
    drop(guard);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(SIGN_IN_SETTLE).await;
        let still = {
            let mut inner = lock(&app);
            let pending = inner.broker.pending_on(site);
            let state = inner.site(site);
            state.page_loads == page_load && state.signing_in && !state.visible && pending > 0
        };
        if still {
            show_for_sign_in(&app, site, "a sign-in page needs the user");
        }
    });
}

fn log_err<E: std::fmt::Display>(r: Result<(), E>, what: &str) {
    if let Err(e) = r {
        tracing::warn!(error = %e, "m365: window {what} failed");
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Settings.

/// What Settings › Microsoft 365 shows. No token, ever.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct Status {
    /// The account of the last token (`upn` / `preferred_username`), when one was read this session.
    pub user: Option<String>,
    pub tenant: Option<String>,
    /// Resources with a usable token now.
    pub resources: Vec<Resource>,
    /// A sign-in window is on screen.
    pub signing_in: bool,
    /// The Outlook origin in use.
    pub outlook: String,
    /// Why the last sign-in failed (a redirect loop, an error redirect, an unsupported cloud), while that
    /// failure blocks every request until the user presses Sign in.
    pub error: Option<String>,
    /// Token requests fail at once until an explicit sign-in (Settings › Sign in, Switch account, the Inbox
    /// action).
    pub blocked_until_sign_in: bool,
}

fn status<R: Runtime>(app: &AppHandle<R>) -> Status {
    let inner = lock(app);
    let blocked = inner.broker.blocked();
    Status {
        error: blocked.map(Failure::message),
        blocked_until_sign_in: blocked.is_some(),
        user: inner.broker.user().map(str::to_owned),
        tenant: inner.broker.tenant().map(str::to_owned),
        resources: inner
            .broker
            .usable_tokens(now_secs())
            .into_iter()
            .map(|(r, _)| r)
            .collect(),
        signing_in: inner.sites.iter().any(|s| s.visible),
        outlook: origin_of(&inner.sites[Site::Outlook.idx()].url),
    }
}

fn emit_status<R: Runtime>(app: &AppHandle<R>) {
    let s = status(app);
    let ours = |label: &str| Site::from_label(label).is_some();
    let _ = app.emit_filter(STATUS_EVENT, s, |t| {
        !matches!(t, EventTarget::WebviewWindow { label } | EventTarget::Webview { label } | EventTarget::Window { label } if ours(label))
    });
}

#[tauri::command]
pub(crate) fn m365_status<R: Runtime>(app: AppHandle<R>) -> Status {
    status(&app)
}

#[tauri::command]
pub(crate) fn m365_sign_in<R: Runtime>(app: AppHandle<R>) {
    tracing::info!("m365: sign in (Settings)");
    explicit_sign_in(&app);
    show_for_sign_in(&app, Site::Outlook, "Settings › Sign in");
}

/// Clear the windows' shared data store (cookies, storage) and forget every token, the tenant and the
/// account; hide and unload both windows.
fn clear<R: Runtime>(app: &AppHandle<R>, why: &str) -> Result<(), String> {
    {
        let mut inner = lock(app);
        inner.broker.forget(why);
        // Another account may sign in through another identity provider.
        inner.idps.clear();
    }
    let w = window(app, Site::Outlook)?;
    w.clear_all_browsing_data()
        .map_err(|e| format!("could not clear the Microsoft 365 sign-in data: {e}"))?;
    for site in Site::ALL {
        lock(app).site(site).set_visible(false);
        if let Some(w) = app.get_webview_window(site.label()) {
            log_err(w.hide(), "hide");
        }
        unload(app, site, why);
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn m365_switch_account<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    tracing::info!("m365: switch account (Settings)");
    clear(&app, SIGNED_OUT)?;
    explicit_sign_in(&app);
    show_for_sign_in(&app, Site::Outlook, "Settings › Switch account");
    Ok(())
}

#[tauri::command]
pub(crate) fn m365_sign_out<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    tracing::info!("m365: sign out (Settings)");
    clear(&app, SIGNED_OUT)?;
    emit_status(&app);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_is_written_as_utc_with_minutes_left() {
        assert_eq!(
            expiry_text(1_893_456_000, 1_893_456_000 - 3600),
            "2030-01-01T00:00:00Z (60 min left)"
        );
        assert_eq!(
            expiry_text(951_782_400 + 3661, 951_782_400),
            "2000-02-29T01:01:01Z (61 min left)"
        );
    }

    #[test]
    fn the_capture_script_gets_each_sites_hosts_and_nothing_left_to_fill() {
        let outlook = capture_script(&origins::COMMERCIAL, Site::Outlook);
        assert!(outlook.contains(r#"["graph",["graph.microsoft.com"]]"#));
        assert!(outlook.contains(
            r#"["outlook.office.com","outlook.office365.com","outlook.cloud.microsoft"]"#
        ));
        let teams = capture_script(&origins::COMMERCIAL, Site::Teams);
        assert!(teams.contains(r#"[["teams",["substrate.office.com"]]]"#));
        assert!(!teams.contains("graph.microsoft.com"));
        for s in [outlook, teams] {
            for p in ["__PAGES__", "__TARGETS__", "__BLOCK_SW__"] {
                assert!(!s.contains(p), "{p} is left");
            }
        }
    }

    #[test]
    fn labels_name_their_sites_and_resources_their_site() {
        for site in Site::ALL {
            assert_eq!(Site::from_label(site.label()), Some(site));
        }
        assert_eq!(Site::from_label("main"), None);
        assert_eq!(Resource::Teams.site(), Site::Teams);
        assert_eq!(Resource::Graph.site(), Site::Outlook);
    }

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn nav<'a>(
        signing_in: bool,
        pending: bool,
        prev: Option<&'a Url>,
        idps: &'a HashSet<String>,
    ) -> NavState<'a> {
        NavState {
            signing_in,
            pending,
            visible: false,
            prev,
            idps,
        }
    }

    const ALLOW_SIGN_IN: TopLevel = TopLevel::Allow { signing_in: true };

    #[test]
    fn federated_identity_providers_load_only_during_a_sign_in() {
        let c = &origins::COMMERCIAL;
        let none = HashSet::new();
        let idp = url("https://sso.contoso.test/adfs/ls");
        let o = Site::Outlook;
        assert_eq!(
            top_level_decision(c, o, &nav(false, false, None, &none), &idp),
            TopLevel::Refuse
        );
        assert_eq!(
            top_level_decision(c, o, &nav(true, false, None, &none), &idp),
            ALLOW_SIGN_IN
        );
        assert_eq!(
            top_level_decision(
                c,
                o,
                &nav(false, true, None, &none),
                &url("https://login.microsoftonline.com/common/oauth2")
            ),
            ALLOW_SIGN_IN
        );
        // Back on Outlook the sign-in is over.
        assert_eq!(
            top_level_decision(
                c,
                o,
                &nav(true, true, None, &none),
                &url("https://outlook.office.com/mail/")
            ),
            TopLevel::Allow { signing_in: false }
        );
    }

    #[test]
    fn an_idp_reached_by_server_redirect_from_outlook_counts_as_a_sign_in() {
        let c = &origins::COMMERCIAL;
        let none = HashSet::new();
        let prev = url("https://outlook.cloud.microsoft/mail/");
        let idp = url("https://sso.contoso.test/login/agentlessDsso/auth");
        assert_eq!(
            top_level_decision(
                c,
                Site::Outlook,
                &nav(false, true, Some(&prev), &none),
                &idp
            ),
            ALLOW_SIGN_IN
        );
        let mut shown = nav(false, false, Some(&prev), &none);
        shown.visible = true;
        assert_eq!(
            top_level_decision(c, Site::Outlook, &shown, &idp),
            ALLOW_SIGN_IN
        );
        // From a page of the other site it is not this site's sign-in.
        assert_eq!(
            top_level_decision(c, Site::Teams, &nav(false, true, Some(&prev), &none), &idp),
            TopLevel::Refuse
        );
    }

    #[test]
    fn an_idp_after_outlook_is_refused_when_nothing_waits() {
        let c = &origins::COMMERCIAL;
        let none = HashSet::new();
        let prev = url("https://outlook.cloud.microsoft/mail/");
        let idp = url("https://sso.contoso.test/login/agentlessDsso/auth");
        assert_eq!(
            top_level_decision(
                c,
                Site::Outlook,
                &nav(false, false, Some(&prev), &none),
                &idp
            ),
            TopLevel::Refuse
        );
    }

    #[test]
    fn a_learned_idp_origin_is_allowed_without_a_microsoft_hop() {
        let c = &origins::COMMERCIAL;
        let idps: HashSet<String> = ["https://sso.contoso.test".to_owned()].into();
        let blank = blank();
        assert_eq!(
            top_level_decision(
                c,
                Site::Outlook,
                &nav(false, false, Some(&blank), &idps),
                &url("https://sso.contoso.test/app/sso")
            ),
            ALLOW_SIGN_IN
        );
        assert_eq!(
            top_level_decision(
                c,
                Site::Outlook,
                &nav(false, false, Some(&blank), &idps),
                &url("https://evil.contoso.test/")
            ),
            TopLevel::Refuse
        );
    }

    #[test]
    fn http_idp_pages_are_still_refused() {
        let c = &origins::COMMERCIAL;
        let idps: HashSet<String> = ["http://sso.contoso.test".to_owned()].into();
        let prev = url("https://outlook.office.com/mail/");
        let http = url("http://sso.contoso.test/login");
        for st in [
            nav(true, true, Some(&prev), &idps),
            nav(false, true, Some(&prev), &idps),
        ] {
            assert_eq!(
                top_level_decision(c, Site::Outlook, &st, &http),
                TopLevel::Refuse
            );
        }
    }

    #[test]
    fn a_second_refusal_of_the_same_origin_in_one_load_stops_the_loop() {
        let mut st = SiteState::new(url("https://outlook.office.com/mail/"));
        let t = Instant::now();
        assert_eq!(
            note_refusal(&mut st, "https://sso.contoso.test", t),
            RefusalVerdict::Back
        );
        assert_eq!(
            note_refusal(
                &mut st,
                "https://sso.contoso.test",
                t + Duration::from_secs(5)
            ),
            RefusalVerdict::Stop
        );
    }

    #[test]
    fn three_refusals_in_thirty_seconds_stop_the_loop() {
        let mut st = SiteState::new(url("https://outlook.office.com/mail/"));
        let t = Instant::now();
        assert_eq!(
            note_refusal(&mut st, "https://a.test", t),
            RefusalVerdict::Back
        );
        assert_eq!(
            note_refusal(&mut st, "https://b.test", t + Duration::from_secs(1)),
            RefusalVerdict::Back
        );
        assert_eq!(
            note_refusal(&mut st, "https://c.test", t + Duration::from_secs(29)),
            RefusalVerdict::Stop
        );
        // Spread over more than 30 s, three origins are not a loop.
        let mut st = SiteState::new(url("https://outlook.office.com/mail/"));
        note_refusal(&mut st, "https://a.test", t);
        note_refusal(&mut st, "https://b.test", t + Duration::from_secs(1));
        assert_eq!(
            note_refusal(&mut st, "https://c.test", t + Duration::from_secs(31)),
            RefusalVerdict::Back
        );
    }

    #[test]
    fn a_new_load_resets_the_refusal_count() {
        let mut st = SiteState::new(url("https://outlook.office.com/mail/"));
        let t = Instant::now();
        assert_eq!(
            note_refusal(&mut st, "https://sso.contoso.test", t),
            RefusalVerdict::Back
        );
        // What `load` does.
        st.refusals = Refusals::default();
        assert_eq!(
            note_refusal(&mut st, "https://sso.contoso.test", t),
            RefusalVerdict::Back
        );
    }

    #[test]
    fn the_system_browser_opens_once_per_origin_per_minute() {
        let mut l = OpenLimiter::default();
        let t = Instant::now();
        assert!(l.allow("https://a.test", t));
        assert!(!l.allow("https://a.test", t + Duration::from_secs(59)));
        assert!(l.allow("https://a.test", t + Duration::from_secs(60)));
    }

    #[test]
    fn at_most_three_system_browser_opens_per_minute() {
        let mut l = OpenLimiter::default();
        let t = Instant::now();
        assert!(l.allow("https://a.test", t));
        assert!(l.allow("https://b.test", t));
        assert!(l.allow("https://c.test", t));
        assert!(!l.allow("https://d.test", t + Duration::from_secs(30)));
        assert!(l.allow("https://d.test", t + Duration::from_secs(60)));
    }

    #[test]
    fn an_oauth_error_redirect_names_the_aadsts_code() {
        assert_eq!(
            oauth_error(&url(
                "https://outlook.office.com/mail/?error=access_denied&error_description=AADSTS50105%3A+The+signed+in+user+is+not+assigned"
            ))
            .as_deref(),
            Some("Microsoft sign-in returned access_denied: AADSTS50105")
        );
        assert_eq!(
            oauth_error(&url(
                "https://outlook.office.com/mail/#error=server_error&error_description=down"
            ))
            .as_deref(),
            Some("Microsoft sign-in returned server_error")
        );
        // Needs the user, not a failure; and an `error` alone is no OAuth error redirect.
        assert_eq!(
            oauth_error(&url(
                "https://outlook.office.com/?error=login_required&error_description=AADSTS50058"
            )),
            None
        );
        assert_eq!(
            oauth_error(&url("https://outlook.office.com/?error=x")),
            None
        );
        assert_eq!(oauth_error(&url("https://outlook.office.com/mail/")), None);
    }

    #[test]
    fn the_log_path_keeps_origin_and_path_only() {
        assert_eq!(
            origin_path(&url(
                "https://sso.contoso.test/login/agentlessDsso/auth?fromURI=x#y"
            )),
            "https://sso.contoso.test/login/agentlessDsso/auth"
        );
    }

    #[test]
    fn the_log_origin_drops_path_query_and_userinfo() {
        assert_eq!(
            origin_of(
                &Url::parse("https://user:pw@graph.microsoft.com/v1.0/users/a@b.test?x=1").unwrap()
            ),
            "https://graph.microsoft.com"
        );
        assert_eq!(origin_of(&Url::parse("about:blank").unwrap()), "about:");
    }
}
