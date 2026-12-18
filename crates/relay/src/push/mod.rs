//! Push notification subsystem: local APNs/FCM routes, `/push/v1` HTTP server & client,
//! uplink `0x05 PUSH` / `0x06 PUSH_GONE` dispatch, metrics, and `theuth-relay push send`
//! (design doc 42 §4–§5, contract §2–§4).

pub mod apns;
pub mod auth;
pub mod fcm;
pub mod limits;
pub mod upstream;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use anyhow::{Context, bail};
use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, HOST, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::Bytes;
use clap::{Args, ValueEnum};
use serde::Serialize;
use serde_json::json;
use tokio::sync::{Semaphore, mpsc};
use tokio_util::sync::CancellationToken;

use crate::App;
use crate::frame::gone;
use crate::push::apns::Apns;
use crate::push::auth::{
    CONTENT_TYPE_PUSH_V1, CallerIdentity, HDR_HOPS, HDR_KEY, HDR_SIG, HDR_TIME,
    MAX_CLOCK_SKEW_SECS, MAX_HOPS, b64url_decode_exact, normalize_host, normalize_url_host,
    resolve_push_v1_url, unix_now, verify_signature,
};
use crate::push::fcm::Fcm;
use crate::push::limits::{
    DEFAULT_WIDGET_COALESCE_SECS, DEFAULT_WIDGET_MAX_PER_DAY, LimitRejection, Limits,
    WIDGET_PROVIDER_429_COOLDOWN_SECS, WidgetBudget, WidgetBudgetDrop, load_callers_file,
};
use crate::push::upstream::{Upstream, UpstreamOutcome};
use crate::record::{
    self, DecodeError, FAMILY_APNS, FAMILY_FCM, FLAG_APNS_SANDBOX, MAX_RECORD_LEN,
    MAX_RECORD_LEN_V2, Record, VERSION,
};
use crate::relay::{Metrics, UpOut};

/// Maximum HTTP body bytes accepted on `POST /push/v1` (stream cap).
const MAX_HTTP_BODY_BYTES: usize = 4096;
/// Maximum concurrent spawned uplink push tasks.
const MAX_INFLIGHT_UPLINK_PUSHES: usize = 1024;

/// Default upstream relay URL (`--push-upstream`).
pub const DEFAULT_UPSTREAM: &str = "https://relay.theuth.io";

/// `--push-serve` mode controlling `GET`/`POST /push/v1`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum ServeMode {
    /// Disabled: `/push/v1` returns `404`.
    #[default]
    Off,
    /// Open: any valid Ed25519 signature accepted; `--push-callers` overrides per-caller quota.
    Open,
    /// Registered-only: only keys listed in `--push-callers` may call (`403 registration_required`).
    Registered,
}

impl ServeMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Open => "open",
            Self::Registered => "registered",
        }
    }
}

/// Internal result of one provider send attempt (APNs or FCM).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    /// Accepted by Apple/Google (`200`).
    Sent,
    /// Token permanently dead (`gone::UNREGISTERED`, `gone::BAD_TOKEN`, or `gone::WRONG_APP`).
    Gone(u8),
    /// Provider rate-limited us (`429`).
    RateLimited,
    /// Provider 5xx, auth error, timeout, or transport failure (`502`).
    ProviderError,
}

#[derive(Clone)]
enum Sender {
    Apns(Arc<Apns>),
    Fcm(Arc<Fcm>),
}

/// Plain-text push counters emitted in `Relay::render_metrics()` (contract §3.6).
#[derive(Default)]
pub struct PushMetrics {
    /// `0x05 PUSH` frames received from engine uplinks.
    pub frames: AtomicU64,
    /// Pushes accepted by local APNs sender.
    pub sent_apns: AtomicU64,
    /// WidgetKit pushes (`apns-push-type: widgets`) accepted by local APNs sender.
    pub sent_apns_widgets: AtomicU64,
    /// WidgetKit pushes coalesced within the per-token coalesce window.
    pub widget_coalesced: AtomicU64,
    /// WidgetKit pushes dropped because the per-token Apple budget or 429 cooldown was exceeded.
    pub widget_budget_dropped: AtomicU64,
    /// Pushes accepted by local FCM sender.
    pub sent_fcm: AtomicU64,
    /// Pushes whose token was reported permanently gone (local or upstream `410`).
    pub gone: AtomicU64,
    /// Pushes that failed (provider error, upstream 401/403/502/503, network).
    pub failed: AtomicU64,
    /// Pushes dropped (paused upstream or concurrency cap).
    pub dropped: AtomicU64,
    /// Malformed push frames or upstream 400/413/508 rejections.
    pub rejected: AtomicU64,
    /// Pushes with no matching route (`404 no_route`).
    pub no_route: AtomicU64,
    /// Pushes accepted (`204`) by upstream `/push/v1`.
    pub forwarded: AtomicU64,
    /// Pushes rejected by a rate limit (local provider 429 or upstream 429).
    pub rate_limited: AtomicU64,
    /// `POST /push/v1` responses by HTTP status code.
    pub served_204: AtomicU64,
    /// `POST /push/v1` 400 responses.
    pub served_400: AtomicU64,
    /// `POST /push/v1` 401 responses.
    pub served_401: AtomicU64,
    /// `POST /push/v1` 403 responses.
    pub served_403: AtomicU64,
    /// `POST /push/v1` 404 responses.
    pub served_404: AtomicU64,
    /// `POST /push/v1` 410 responses.
    pub served_410: AtomicU64,
    /// `POST /push/v1` 413 responses.
    pub served_413: AtomicU64,
    /// `POST /push/v1` 429 responses.
    pub served_429: AtomicU64,
    /// `POST /push/v1` 502 responses.
    pub served_502: AtomicU64,
    /// `POST /push/v1` 503 responses.
    pub served_503: AtomicU64,
    /// `POST /push/v1` 508 responses.
    pub served_508: AtomicU64,
}

impl PushMetrics {
    fn count_served(&self, status: StatusCode) {
        let counter = match status.as_u16() {
            204 => &self.served_204,
            400 => &self.served_400,
            401 => &self.served_401,
            403 => &self.served_403,
            404 => &self.served_404,
            410 => &self.served_410,
            413 => &self.served_413,
            429 => &self.served_429,
            502 => &self.served_502,
            503 => &self.served_503,
            508 => &self.served_508,
            _ => return,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// Configuration for building [`Push`].
#[derive(Clone, Debug)]
pub struct PushConfig {
    /// `--apns-key` / `THEUTH_RELAY_APNS_KEY`
    pub apns_key: Option<String>,
    /// `--apns-key-id` / `THEUTH_RELAY_APNS_KEY_ID`
    pub apns_key_id: Option<String>,
    /// `--apns-team` / `THEUTH_RELAY_APNS_TEAM`
    pub apns_team: Option<String>,
    /// `--apns-topic` / `THEUTH_RELAY_APNS_TOPICS`
    pub apns_topics: Vec<String>,
    /// Optional separate sandbox APNs `.p8` key (`--apns-sandbox-key` / `THEUTH_RELAY_APNS_SANDBOX_KEY`).
    pub apns_sandbox_key: Option<String>,
    /// Optional separate sandbox APNs Key ID (`--apns-sandbox-key-id` / `THEUTH_RELAY_APNS_SANDBOX_KEY_ID`).
    pub apns_sandbox_key_id: Option<String>,
    /// Optional separate sandbox APNs Team ID (`--apns-sandbox-team` / `THEUTH_RELAY_APNS_SANDBOX_TEAM`).
    pub apns_sandbox_team: Option<String>,
    /// `--fcm-credentials` / `THEUTH_RELAY_FCM_CREDENTIALS`
    pub fcm_credentials: Option<String>,
    /// `--fcm-package` / `THEUTH_RELAY_FCM_PACKAGES`
    pub fcm_packages: Vec<String>,
    /// `--push-upstream` / `THEUTH_RELAY_PUSH_UPSTREAM`
    pub push_upstream: String,
    /// `--push-serve` / `THEUTH_RELAY_PUSH_SERVE`
    pub push_serve: ServeMode,
    /// `--push-callers` / `THEUTH_RELAY_PUSH_CALLERS`
    pub push_callers: Option<PathBuf>,
    /// `--push-key` / `THEUTH_RELAY_PUSH_KEY`
    pub push_key: Option<String>,
    /// `--push-max-per-sec` / `THEUTH_RELAY_PUSH_MAX_PER_SEC`
    pub push_max_per_sec: u32,
    /// Minimum spacing between WidgetKit pushes to the same token (coalescing, seconds).
    pub widget_coalesce_secs: u64,
    /// Rolling 24-hour WidgetKit push cap per device token.
    pub widget_max_per_day: usize,
    /// Decoded `--cookie-secret` bytes (fallback seed for caller identity).
    pub cookie_secret: Option<Vec<u8>>,
    /// Debug-only `--apns-host` override.
    pub apns_host: Option<String>,
    /// Debug-only `--fcm-host` override.
    pub fcm_host: Option<String>,
}

impl Default for PushConfig {
    fn default() -> Self {
        Self {
            apns_key: None,
            apns_key_id: None,
            apns_team: None,
            apns_topics: Vec::new(),
            apns_sandbox_key: None,
            apns_sandbox_key_id: None,
            apns_sandbox_team: None,
            fcm_credentials: None,
            fcm_packages: Vec::new(),
            push_upstream: "none".into(),
            push_serve: ServeMode::Off,
            push_callers: None,
            push_key: None,
            push_max_per_sec: 200,
            widget_coalesce_secs: DEFAULT_WIDGET_COALESCE_SECS,
            widget_max_per_day: DEFAULT_WIDGET_MAX_PER_DAY,
            cookie_secret: None,
            apns_host: None,
            fcm_host: None,
        }
    }
}

/// Shared push router and HTTP `/push/v1` service state.
pub struct Push {
    routes: HashMap<(u8, String), Sender>,
    upstream: Option<Arc<Upstream>>,
    serve: ServeMode,
    identity: Arc<CallerIdentity>,
    limits: Arc<Limits>,
    widget_budget: Arc<WidgetBudget>,
    #[cfg_attr(not(any(unix, test)), allow(dead_code))]
    callers_path: Option<PathBuf>,
    inflight: Arc<Semaphore>,
}

#[derive(Serialize)]
struct DiscoveryOut {
    versions: [u8; 1],
    serve: &'static str,
    max_hops: u8,
    widget_push: bool,
    routes: Vec<DiscoveryRouteOut>,
}

#[derive(Serialize)]
struct DiscoveryRouteOut {
    family: u8,
    app: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    sandbox: Option<bool>,
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

fn clean_list(items: Vec<String>) -> Vec<String> {
    items
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Read either an inline PEM/JSON string or a file path; returns `Ok(None)` with a warning
/// when configured as a file path that does not yet exist on disk (contract §4.1).
fn load_inline_or_optional_file(
    raw: &str,
    inline_check: impl FnOnce(&str) -> bool,
    kind: &str,
) -> anyhow::Result<Option<String>> {
    if inline_check(raw) {
        return Ok(Some(raw.to_owned()));
    }
    let path = Path::new(raw);
    if !path.exists() {
        tracing::warn!(
            path = raw,
            "{kind} file not found; {kind} push route disabled"
        );
        return Ok(None);
    }
    let contents =
        std::fs::read_to_string(path).with_context(|| format!("reading {kind} file {raw}"))?;
    if contents.trim().is_empty() {
        tracing::warn!(
            path = raw,
            "{kind} file is empty; {kind} push route disabled"
        );
        return Ok(None);
    }
    Ok(Some(contents))
}

impl Push {
    /// Build a disabled push instance (no routes, no upstream, serve off) for existing tests.
    #[cfg(test)]
    pub fn disabled() -> Self {
        Self::from_config(PushConfig::default()).expect("default push config is valid")
    }

    /// Construct [`Push`] from normalized CLI/env configuration.
    pub fn from_config(cfg: PushConfig) -> anyhow::Result<Self> {
        let identity = Arc::new(CallerIdentity::load(
            cfg.push_key.as_deref(),
            cfg.cookie_secret.as_deref(),
        )?);

        let mut routes: HashMap<(u8, String), Sender> = HashMap::new();

        // --- APNs route setup (optional-start semantics, contract §4.1) ---
        let apns_key = non_empty(cfg.apns_key);
        let apns_key_id = non_empty(cfg.apns_key_id);
        let apns_team = non_empty(cfg.apns_team);
        let apns_topics = clean_list(cfg.apns_topics);
        let apns_host = non_empty(cfg.apns_host);
        let apns_sandbox_key = non_empty(cfg.apns_sandbox_key);
        let apns_sandbox_key_id = non_empty(cfg.apns_sandbox_key_id);
        let apns_sandbox_team = non_empty(cfg.apns_sandbox_team);

        if let Some(raw_key) = apns_key {
            if let Some(pem) =
                load_inline_or_optional_file(&raw_key, |s| s.contains("-----BEGIN "), "APNs key")?
            {
                let Some(kid) = apns_key_id else {
                    bail!("--apns-key requires --apns-key-id, --apns-team, and --apns-topic");
                };
                let Some(team) = apns_team else {
                    bail!("--apns-key requires --apns-key-id, --apns-team, and --apns-topic");
                };
                if apns_topics.is_empty() {
                    bail!("--apns-key requires --apns-key-id, --apns-team, and --apns-topic");
                }
                let mut apns = Apns::new(&pem, kid, team.clone(), apns_host)?;
                if let Some(raw_sand_key) = apns_sandbox_key
                    && let Some(sand_pem) = load_inline_or_optional_file(
                        &raw_sand_key,
                        |s| s.contains("-----BEGIN "),
                        "APNs sandbox key",
                    )?
                {
                    let Some(sand_kid) = apns_sandbox_key_id else {
                        bail!("--apns-sandbox-key requires --apns-sandbox-key-id");
                    };
                    let sand_team = apns_sandbox_team.unwrap_or(team);
                    apns = apns.with_sandbox_credentials(&sand_pem, sand_kid, sand_team)?;
                }
                let sender = Arc::new(apns);
                for topic in apns_topics {
                    if !record::is_valid_app(topic.as_bytes()) {
                        bail!("invalid --apns-topic {topic:?}");
                    }
                    routes.insert((FAMILY_APNS, topic), Sender::Apns(Arc::clone(&sender)));
                }
            }
        } else if apns_key_id.is_some() || apns_team.is_some() {
            bail!("--apns-key-id and --apns-team require --apns-key and --apns-topic");
        } else if !apns_topics.is_empty() {
            tracing::warn!("--apns-topic set without --apns-key; APNs push route disabled");
        }

        // --- FCM route setup (optional-start semantics, contract §4.1) ---
        let fcm_creds = non_empty(cfg.fcm_credentials);
        let fcm_packages = clean_list(cfg.fcm_packages);
        let fcm_host = non_empty(cfg.fcm_host);

        if let Some(raw_creds) = fcm_creds {
            if let Some(json_str) = load_inline_or_optional_file(
                &raw_creds,
                |s| s.trim_start().starts_with('{'),
                "FCM credentials",
            )? {
                if fcm_packages.is_empty() {
                    bail!("--fcm-credentials requires at least one --fcm-package");
                }
                let sender = Arc::new(Fcm::new(&json_str, fcm_host)?);
                for pkg in fcm_packages {
                    if !record::is_valid_app(pkg.as_bytes()) {
                        bail!("invalid --fcm-package {pkg:?}");
                    }
                    routes.insert((FAMILY_FCM, pkg), Sender::Fcm(Arc::clone(&sender)));
                }
            }
        } else if !fcm_packages.is_empty() {
            tracing::warn!("--fcm-package set without --fcm-credentials; FCM push route disabled");
        }

        // --- Upstream setup ---
        let upstream_raw = cfg.push_upstream.trim();
        let upstream = if upstream_raw.is_empty() || upstream_raw.eq_ignore_ascii_case("none") {
            None
        } else {
            Some(Arc::new(Upstream::new(
                upstream_raw,
                Arc::clone(&identity),
            )?))
        };

        // --- Caller allowlist ---
        let callers_path = cfg.push_callers;
        let callers = match callers_path.as_deref() {
            Some(path) => load_callers_file(path)?,
            None => HashMap::new(),
        };
        let limits = Arc::new(Limits::new(cfg.push_max_per_sec, callers));
        let widget_budget = Arc::new(WidgetBudget::new(
            std::time::Duration::from_secs(cfg.widget_coalesce_secs),
            cfg.widget_max_per_day,
            std::time::Duration::from_secs(WIDGET_PROVIDER_429_COOLDOWN_SECS),
        ));

        Ok(Self {
            routes,
            upstream,
            serve: cfg.push_serve,
            identity,
            limits,
            widget_budget,
            callers_path,
            inflight: Arc::new(Semaphore::new(MAX_INFLIGHT_UPLINK_PUSHES)),
        })
    }

    fn route_for(&self, rec: &Record) -> Option<Sender> {
        self.routes
            .get(&(rec.family, rec.app.clone()))
            .or_else(|| {
                rec.is_widget()
                    .then(|| self.routes.get(&(rec.family, rec.route_app().to_owned())))
                    .flatten()
            })
            .cloned()
    }

    /// Whether this relay can handle `0x05 PUSH` frames (local route or upstream configured).
    /// Controls NK HELLO msg1 capability bit `0` (`CAP_PUSH`, contract §2.2).
    pub fn can_push(&self) -> bool {
        !self.routes.is_empty() || self.upstream.is_some()
    }

    /// Current `--push-serve` mode.
    pub fn serve_mode(&self) -> ServeMode {
        self.serve
    }

    /// This relay's Ed25519 caller identity.
    pub fn identity(&self) -> &Arc<CallerIdentity> {
        &self.identity
    }

    /// Distinct verified callers seen in the last hour (`push_callers` metric).
    pub fn distinct_callers_last_hour(&self) -> u64 {
        self.limits.distinct_callers_last_hour()
    }

    /// `push_upstream_ok` gauge value (`0` or `1`).
    pub fn upstream_ok(&self) -> u64 {
        self.upstream
            .as_ref()
            .map_or(0, |u| u.ok.load(Ordering::Relaxed))
    }

    /// Return a summary of configured routes for startup logging.
    pub fn route_summary(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .routes
            .keys()
            .map(|(fam, app)| {
                let name = if *fam == FAMILY_APNS { "apns" } else { "fcm" };
                format!("{name}:{app}")
            })
            .collect();
        out.sort();
        out
    }

    /// Configured upstream URL string (or `"none"`).
    pub fn upstream_display(&self) -> String {
        self.upstream
            .as_ref()
            .map_or_else(|| "none".into(), |u| u.url().to_string())
    }

    /// Spawn background tasks: upstream discovery refresh + Unix `SIGHUP` `--push-callers` reload.
    pub fn spawn_background(&self, shutdown: CancellationToken) {
        if let Some(up) = &self.upstream {
            up.spawn_discovery(shutdown.clone());
        }
        #[cfg(unix)]
        if let Some(path) = self.callers_path.clone() {
            let limits = Arc::clone(&self.limits);
            tokio::spawn(async move {
                let Ok(mut sig) =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
                else {
                    return;
                };
                loop {
                    tokio::select! {
                        _ = shutdown.cancelled() => break,
                        _ = sig.recv() => {
                            match load_callers_file(&path) {
                                Ok(map) => {
                                    let count = map.len();
                                    limits.replace_callers(map);
                                    tracing::info!(path = %path.display(), count, "push: reloaded callers on SIGHUP");
                                }
                                Err(e) => {
                                    tracing::warn!(path = %path.display(), err = %e, "push: failed to reload callers on SIGHUP; keeping previous table");
                                }
                            }
                        }
                    }
                }
            });
        }
    }

    /// Reload `--push-callers` from disk immediately (also used in tests).
    #[cfg(test)]
    pub fn reload_callers(&self) -> anyhow::Result<usize> {
        let Some(path) = self.callers_path.as_deref() else {
            return Ok(0);
        };
        let map = load_callers_file(path)?;
        let n = map.len();
        self.limits.replace_callers(map);
        Ok(n)
    }

    /// Handle a decoded `0x05 PUSH` frame from an engine uplink without blocking the read loop.
    pub fn dispatch_uplink(
        &self,
        tag: [u8; 8],
        rec: Record,
        raw: Bytes,
        back: Option<mpsc::Sender<UpOut>>,
        metrics: Arc<Metrics>,
    ) {
        let Ok(permit) = self.inflight.clone().try_acquire_owned() else {
            metrics.push.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };

        let route = self.route_for(&rec);
        let upstream = self.upstream.clone();
        let widget_budget = Arc::clone(&self.widget_budget);

        tokio::spawn(async move {
            let _permit = permit;
            let pm = &metrics.push;
            if rec.is_widget() {
                match widget_budget.check_and_record(rec.token_hash(), Instant::now()) {
                    Ok(()) => {}
                    Err(WidgetBudgetDrop::Coalesced(_)) => {
                        pm.widget_coalesced.fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                    Err(WidgetBudgetDrop::BudgetExceeded(_)) => {
                        pm.widget_budget_dropped.fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                }
            }
            if let Some(sender) = route {
                let outcome = match &sender {
                    Sender::Apns(a) => a.send(&rec).await,
                    Sender::Fcm(f) => f.send(&rec).await,
                };
                match outcome {
                    SendOutcome::Sent => match sender {
                        Sender::Apns(_) => {
                            pm.sent_apns.fetch_add(1, Ordering::Relaxed);
                            if rec.is_widget() {
                                pm.sent_apns_widgets.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        Sender::Fcm(_) => {
                            pm.sent_fcm.fetch_add(1, Ordering::Relaxed);
                        }
                    },
                    SendOutcome::Gone(code) => {
                        pm.gone.fetch_add(1, Ordering::Relaxed);
                        if let Some(tx) = back {
                            let _ = tx.try_send(UpOut::PushGone(tag, code));
                        }
                    }
                    SendOutcome::RateLimited => {
                        pm.rate_limited.fetch_add(1, Ordering::Relaxed);
                        if rec.is_widget() {
                            widget_budget.record_provider_429(rec.token_hash(), Instant::now());
                        }
                    }
                    SendOutcome::ProviderError => {
                        pm.failed.fetch_add(1, Ordering::Relaxed);
                    }
                }
            } else if let Some(up) = upstream {
                match up.forward(&rec, &raw, 1).await {
                    UpstreamOutcome::Sent => {
                        pm.forwarded.fetch_add(1, Ordering::Relaxed);
                    }
                    UpstreamOutcome::Gone(code) => {
                        pm.gone.fetch_add(1, Ordering::Relaxed);
                        if let Some(tx) = back {
                            let _ = tx.try_send(UpOut::PushGone(tag, code));
                        }
                    }
                    UpstreamOutcome::NoRoute => {
                        pm.no_route.fetch_add(1, Ordering::Relaxed);
                    }
                    UpstreamOutcome::RateLimited { .. } => {
                        pm.rate_limited.fetch_add(1, Ordering::Relaxed);
                        if rec.is_widget() {
                            widget_budget.record_provider_429(rec.token_hash(), Instant::now());
                        }
                    }
                    UpstreamOutcome::Rejected | UpstreamOutcome::Loop => {
                        pm.rejected.fetch_add(1, Ordering::Relaxed);
                    }
                    UpstreamOutcome::Overloaded { .. } | UpstreamOutcome::Failed => {
                        pm.failed.fetch_add(1, Ordering::Relaxed);
                    }
                    UpstreamOutcome::Paused => {
                        pm.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
            } else {
                pm.no_route.fetch_add(1, Ordering::Relaxed);
            }
        });
    }

    /// Build the `GET /push/v1` discovery payload.
    fn discovery_payload(&self) -> DiscoveryOut {
        let mut routes: Vec<DiscoveryRouteOut> = self
            .routes
            .keys()
            .map(|(family, app)| DiscoveryRouteOut {
                family: *family,
                app: app.clone(),
                sandbox: (*family == FAMILY_APNS).then_some(true),
            })
            .collect();
        routes.sort_by(|a, b| (a.family, &a.app).cmp(&(b.family, &b.app)));
        let widget_push = self.routes.keys().any(|(f, _)| *f == FAMILY_APNS);
        DiscoveryOut {
            versions: [1],
            serve: self.serve.as_str(),
            max_hops: MAX_HOPS,
            widget_push,
            routes,
        }
    }

    /// Process a `POST /push/v1` request following the exact contract §3.2 validation order.
    async fn handle_post(
        &self,
        parts: &axum::http::request::Parts,
        is_https: bool,
        ip: IpAddr,
        body: Body,
        shutting_down: bool,
        metrics: &Metrics,
    ) -> Response {
        let headers = &parts.headers;
        let authority = parts.uri.authority().map(|a| a.as_str());
        let pm = &metrics.push;
        // 1. serve == Off -> 404
        if self.serve == ServeMode::Off {
            return StatusCode::NOT_FOUND.into_response();
        }
        if shutting_down {
            return finish_served(
                pm,
                json_reason_retry(StatusCode::SERVICE_UNAVAILABLE, "shutting_down", 5),
            );
        }

        // 2. Body limit: 1024 stream cap, > 674 bytes -> 413 too_large
        let bytes = match axum::body::to_bytes(body, MAX_HTTP_BODY_BYTES).await {
            Ok(b) => b,
            Err(_) => {
                return finish_served(pm, json_reason(StatusCode::PAYLOAD_TOO_LARGE, "too_large"));
            }
        };
        let max_record = if bytes.first().copied() == Some(VERSION) {
            MAX_RECORD_LEN
        } else {
            MAX_RECORD_LEN_V2
        };
        if bytes.len() > max_record {
            return finish_served(pm, json_reason(StatusCode::PAYLOAD_TOO_LARGE, "too_large"));
        }

        // 3. content-type + record::decode
        let ct_ok = headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| {
                ct.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case(CONTENT_TYPE_PUSH_V1)
            });
        if !ct_ok {
            return finish_served(pm, json_reason(StatusCode::BAD_REQUEST, "malformed"));
        }
        let rec = match record::decode(&bytes) {
            Ok(r) => r,
            Err(DecodeError::UnsupportedVersion(_)) => {
                return finish_served(pm, json_reason(StatusCode::BAD_REQUEST, "version"));
            }
            Err(DecodeError::Malformed(_)) => {
                return finish_served(pm, json_reason(StatusCode::BAD_REQUEST, "malformed"));
            }
        };

        // 4. theuth-push-hops parse -> 400 malformed (0/bad) or 508 loop (> 3)
        let Some(hops_str) = header_str(headers, HDR_HOPS) else {
            return finish_served(pm, json_reason(StatusCode::BAD_REQUEST, "malformed"));
        };
        let Ok(hops) = hops_str.parse::<u8>() else {
            return finish_served(pm, json_reason(StatusCode::BAD_REQUEST, "malformed"));
        };
        if hops == 0 {
            return finish_served(pm, json_reason(StatusCode::BAD_REQUEST, "malformed"));
        }
        if hops > MAX_HOPS {
            return finish_served(pm, json_reason(StatusCode::LOOP_DETECTED, "loop"));
        }

        // 5. key, time, sig parse + self-key check + clock check + Ed25519 verify
        let Some(key_str) = header_str(headers, HDR_KEY) else {
            return finish_served(pm, json_reason(StatusCode::UNAUTHORIZED, "signature"));
        };
        if key_str.len() != 43 {
            return finish_served(pm, json_reason(StatusCode::UNAUTHORIZED, "signature"));
        }
        let Some(caller_pub) = b64url_decode_exact::<32>(key_str) else {
            return finish_served(pm, json_reason(StatusCode::UNAUTHORIZED, "signature"));
        };
        if &caller_pub == self.identity.public_key_bytes() {
            return finish_served(pm, json_reason(StatusCode::LOOP_DETECTED, "loop"));
        }

        let Some(time_str) = header_str(headers, HDR_TIME) else {
            return finish_served(pm, json_reason(StatusCode::UNAUTHORIZED, "clock"));
        };
        let Ok(req_time) = time_str.parse::<u64>() else {
            return finish_served(pm, json_reason(StatusCode::UNAUTHORIZED, "clock"));
        };
        let now_unix = unix_now();
        if now_unix.abs_diff(req_time) > MAX_CLOCK_SKEW_SECS {
            return finish_served(pm, json_reason(StatusCode::UNAUTHORIZED, "clock"));
        }

        let Some(sig_str) = header_str(headers, HDR_SIG) else {
            return finish_served(pm, json_reason(StatusCode::UNAUTHORIZED, "signature"));
        };
        if sig_str.len() != 86 {
            return finish_served(pm, json_reason(StatusCode::UNAUTHORIZED, "signature"));
        }
        let Some(sig_bytes) = b64url_decode_exact::<64>(sig_str) else {
            return finish_served(pm, json_reason(StatusCode::UNAUTHORIZED, "signature"));
        };

        let raw_host = header_str(headers, HOST).or(authority).unwrap_or("");
        let normalized_host = normalize_host(raw_host, is_https);
        if !verify_signature(
            &caller_pub,
            &sig_bytes,
            &normalized_host,
            time_str,
            hops_str,
            &bytes,
        ) {
            return finish_served(pm, json_reason(StatusCode::UNAUTHORIZED, "signature"));
        }

        let now = Instant::now();
        self.limits.note_caller_seen(key_str, now);

        // 6. Policy check: registered-only & suspended caller
        let caller_entry = self.limits.lookup_caller(key_str);
        if self.serve == ServeMode::Registered && caller_entry.is_none() {
            return finish_served(
                pm,
                json_reason(StatusCode::FORBIDDEN, "registration_required"),
            );
        }
        if let Some(rem) = self.limits.is_suspended(key_str, now) {
            return finish_served(
                pm,
                json_reason_retry(StatusCode::FORBIDDEN, "suspended", rem),
            );
        }

        // 7. Rate-limit buckets (global -> IP -> caller -> token-hash)
        if let Err(hit) =
            self.limits
                .check_buckets(ip, key_str, caller_entry.as_ref(), rec.token_hash(), now)
        {
            pm.rate_limited.fetch_add(1, Ordering::Relaxed);
            let res = match hit {
                LimitRejection::Overloaded(ra) => {
                    json_reason_retry(StatusCode::SERVICE_UNAVAILABLE, "overloaded", ra)
                }
                LimitRejection::Ip(ra) => {
                    json_reason_retry(StatusCode::TOO_MANY_REQUESTS, "ip", ra)
                }
                LimitRejection::Caller(ra) => {
                    json_reason_retry(StatusCode::TOO_MANY_REQUESTS, "caller", ra)
                }
                LimitRejection::Token(ra) => {
                    json_reason_retry(StatusCode::TOO_MANY_REQUESTS, "token", ra)
                }
            };
            return finish_served(pm, res);
        }

        // 8. Route lookup: local sender -> chained upstream -> 404 no_route
        if let Some(sender) = self.route_for(&rec) {
            if rec.is_widget() {
                match self.widget_budget.check_and_record(rec.token_hash(), now) {
                    Ok(()) => {}
                    Err(WidgetBudgetDrop::Coalesced(ra)) => {
                        pm.widget_coalesced.fetch_add(1, Ordering::Relaxed);
                        pm.rate_limited.fetch_add(1, Ordering::Relaxed);
                        return finish_served(
                            pm,
                            json_reason_retry(
                                StatusCode::TOO_MANY_REQUESTS,
                                "widget_coalesced",
                                ra,
                            ),
                        );
                    }
                    Err(WidgetBudgetDrop::BudgetExceeded(ra)) => {
                        pm.widget_budget_dropped.fetch_add(1, Ordering::Relaxed);
                        pm.rate_limited.fetch_add(1, Ordering::Relaxed);
                        return finish_served(
                            pm,
                            json_reason_retry(StatusCode::TOO_MANY_REQUESTS, "widget_budget", ra),
                        );
                    }
                }
            }
            let outcome = match &sender {
                Sender::Apns(a) => a.send(&rec).await,
                Sender::Fcm(f) => f.send(&rec).await,
            };
            let res = match outcome {
                SendOutcome::Sent => {
                    match sender {
                        Sender::Apns(_) => {
                            pm.sent_apns.fetch_add(1, Ordering::Relaxed);
                            if rec.is_widget() {
                                pm.sent_apns_widgets.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        Sender::Fcm(_) => {
                            pm.sent_fcm.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    self.limits.record_outcome(key_str, false, Instant::now());
                    StatusCode::NO_CONTENT.into_response()
                }
                SendOutcome::Gone(code) => {
                    pm.gone.fetch_add(1, Ordering::Relaxed);
                    self.limits.record_outcome(key_str, true, Instant::now());
                    json_reason(StatusCode::GONE, gone::as_reason(code))
                }
                SendOutcome::RateLimited => {
                    pm.rate_limited.fetch_add(1, Ordering::Relaxed);
                    if rec.is_widget() {
                        self.widget_budget
                            .record_provider_429(rec.token_hash(), Instant::now());
                    }
                    json_reason_retry(StatusCode::TOO_MANY_REQUESTS, "provider", 60)
                }
                SendOutcome::ProviderError => {
                    pm.failed.fetch_add(1, Ordering::Relaxed);
                    json_reason(StatusCode::BAD_GATEWAY, "provider")
                }
            };
            return finish_served(pm, res);
        }

        if let Some(up) = &self.upstream {
            let next_hops = hops.saturating_add(1);
            if next_hops > MAX_HOPS {
                pm.rejected.fetch_add(1, Ordering::Relaxed);
                return finish_served(pm, json_reason(StatusCode::LOOP_DETECTED, "loop"));
            }
            let res = match up.forward(&rec, &bytes, next_hops).await {
                UpstreamOutcome::Sent => {
                    pm.forwarded.fetch_add(1, Ordering::Relaxed);
                    self.limits.record_outcome(key_str, false, Instant::now());
                    StatusCode::NO_CONTENT.into_response()
                }
                UpstreamOutcome::Gone(code) => {
                    pm.gone.fetch_add(1, Ordering::Relaxed);
                    self.limits.record_outcome(key_str, true, Instant::now());
                    json_reason(StatusCode::GONE, gone::as_reason(code))
                }
                UpstreamOutcome::NoRoute => {
                    pm.no_route.fetch_add(1, Ordering::Relaxed);
                    json_reason(StatusCode::NOT_FOUND, "no_route")
                }
                UpstreamOutcome::RateLimited { retry_after, .. } => {
                    pm.rate_limited.fetch_add(1, Ordering::Relaxed);
                    json_reason_retry(StatusCode::TOO_MANY_REQUESTS, "provider", retry_after)
                }
                UpstreamOutcome::Overloaded { retry_after } => {
                    pm.failed.fetch_add(1, Ordering::Relaxed);
                    json_reason_retry(StatusCode::SERVICE_UNAVAILABLE, "overloaded", retry_after)
                }
                UpstreamOutcome::Loop => {
                    pm.rejected.fetch_add(1, Ordering::Relaxed);
                    json_reason(StatusCode::LOOP_DETECTED, "loop")
                }
                UpstreamOutcome::Rejected => {
                    pm.rejected.fetch_add(1, Ordering::Relaxed);
                    json_reason(StatusCode::BAD_GATEWAY, "provider")
                }
                UpstreamOutcome::Failed | UpstreamOutcome::Paused => {
                    pm.failed.fetch_add(1, Ordering::Relaxed);
                    json_reason(StatusCode::BAD_GATEWAY, "provider")
                }
            };
            return finish_served(pm, res);
        }

        pm.no_route.fetch_add(1, Ordering::Relaxed);
        finish_served(pm, json_reason(StatusCode::NOT_FOUND, "no_route"))
    }
}

/// Axum routes for `GET /push/v1` and `POST /push/v1`.
pub fn routes() -> Router<App> {
    Router::new().route("/push/v1", get(get_push_v1).post(post_push_v1))
}

async fn get_push_v1(State(app): State<App>) -> Response {
    if app.relay.push.serve_mode() == ServeMode::Off {
        return StatusCode::NOT_FOUND.into_response();
    }
    let body = app.relay.push.discovery_payload();
    let mut res = (StatusCode::OK, axum::Json(body)).into_response();
    res.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn post_push_v1(
    State(app): State<App>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let ip = crate::client_ip(&parts.headers, addr, app.proxy_hops);
    let is_https = request_is_https(&parts, app.proxy_hops, app.tls);
    app.relay
        .push
        .handle_post(
            &parts,
            is_https,
            ip,
            body,
            app.relay.shutdown.is_cancelled(),
            &app.relay.metrics,
        )
        .await
}

fn request_is_https(parts: &axum::http::request::Parts, proxy_hops: usize, tls: bool) -> bool {
    if proxy_hops > 0 {
        match header_str(&parts.headers, "x-forwarded-proto").map(str::trim) {
            Some(p) if p.eq_ignore_ascii_case("https") => return true,
            Some(p) if p.eq_ignore_ascii_case("http") => return false,
            _ => {}
        }
    }
    parts.uri.scheme_str() == Some("https") || tls
}

fn header_str<K: axum::http::header::AsHeaderName>(headers: &HeaderMap, key: K) -> Option<&str> {
    headers.get(key).and_then(|v| v.to_str().ok())
}

fn json_reason(status: StatusCode, reason: &str) -> Response {
    (status, axum::Json(json!({ "reason": reason }))).into_response()
}

fn json_reason_retry(status: StatusCode, reason: &str, retry_after_secs: u64) -> Response {
    let mut res = json_reason(status, reason);
    if let Ok(v) = HeaderValue::from_str(&retry_after_secs.max(1).to_string()) {
        res.headers_mut().insert(RETRY_AFTER, v);
    }
    res
}

fn finish_served(pm: &PushMetrics, res: Response) -> Response {
    pm.count_served(res.status());
    res
}

/// CLI arguments for `theuth-relay push send` (contract §4.2).
#[derive(Args, Debug, Clone)]
pub struct SendArgs {
    /// Target relay URL (`https://...`, or `http://` for loopback; appends `/push/v1` if path is empty or `/`).
    #[arg(long)]
    pub to: String,
    /// Raw push record bytes as hex (conflicts with `--family`/`--app`/`--token`/`--event`/`--sandbox`).
    #[arg(long, conflicts_with_all = ["family", "app", "token", "event", "sandbox"])]
    pub record: Option<String>,
    /// Push family: `1` = APNs, `2` = FCM.
    #[arg(long, required_unless_present = "record")]
    pub family: Option<u8>,
    /// Bundle ID (APNs) or Android package name (FCM).
    #[arg(long, required_unless_present = "record")]
    pub app: Option<String>,
    /// Target token (64 hex chars for APNs alerts, 2..=512 hex chars for APNs widgets, printable ASCII FID for FCM).
    #[arg(long, required_unless_present = "record")]
    pub token: Option<String>,
    /// Notification event: `1` = Response ready, `2` = Needs you, `3` = Turn failed, `4` = Widget reload.
    #[arg(long, required_unless_present = "record")]
    pub event: Option<u8>,
    /// APNs sandbox flag (`family = 1` only).
    #[arg(long, default_value_t = false)]
    pub sandbox: bool,
    /// Caller Ed25519 key (path or 43-char base64url 32-byte seed).
    #[arg(long, env = "THEUTH_RELAY_PUSH_KEY", hide_env_values = true)]
    pub push_key: Option<String>,
    /// Hop counter (`1..=3`).
    #[arg(long, default_value_t = 1)]
    pub hops: u8,
}

/// Build the binary record bytes for `theuth-relay push send`.
pub fn build_send_record(args: &SendArgs) -> anyhow::Result<Vec<u8>> {
    if let Some(hex_rec) = &args.record {
        return hex::decode(hex_rec.trim()).context("--record must be valid hex");
    }
    let family = args.family.context("--family is required")?;
    let app = args.app.clone().context("--app is required")?;
    let token_str = args.token.as_deref().context("--token is required")?;
    let event = args.event.context("--event is required")?;

    let token = match family {
        FAMILY_APNS => hex::decode(token_str.trim())
            .context("--token must be valid hex for family 1 (APNs)")?,
        FAMILY_FCM => token_str.as_bytes().to_vec(),
        _ => bail!("--family must be 1 (APNs) or 2 (FCM)"),
    };
    let flags = if args.sandbox { FLAG_APNS_SANDBOX } else { 0 };
    let rec = Record {
        event,
        family,
        flags,
        app,
        token,
        meta: None,
    };
    rec.encode()
        .map_err(|e| anyhow::anyhow!("invalid push record: {e}"))
}

/// Execute `theuth-relay push send` and return `(status_code, response_body_text)`.
pub async fn execute_send(
    args: &SendArgs,
    cookie_secret: Option<&[u8]>,
) -> anyhow::Result<(StatusCode, String)> {
    let url = resolve_push_v1_url(&args.to)?;
    let host = normalize_url_host(&url)?;
    let body = build_send_record(args)?;
    let identity = CallerIdentity::load(args.push_key.as_deref(), cookie_secret)?;
    let signed = identity.sign_request(&host, unix_now(), args.hops, &body);

    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("building push send HTTP client")?;

    let res = http
        .post(url)
        .header("content-type", CONTENT_TYPE_PUSH_V1)
        .header(HDR_KEY, &signed.key)
        .header(HDR_TIME, &signed.time)
        .header(HDR_HOPS, &signed.hops)
        .header(HDR_SIG, &signed.sig)
        .body(body)
        .send()
        .await
        .context("sending push request")?;

    let status = StatusCode::from_u16(res.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let text = res.text().await.unwrap_or_default();
    Ok((status, text))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod unit_tests {
    use super::*;
    use crate::relay::Relay;

    #[tokio::test]
    async fn dispatch_uplink_no_route_and_no_upstream_increments_no_route() {
        let push = Push::disabled();
        let metrics = Arc::new(Metrics::default());
        let rec = Record {
            event: crate::record::EVENT_RESPONSE_READY,
            family: FAMILY_APNS,
            flags: FLAG_APNS_SANDBOX,
            app: "io.theuth.ios".into(),
            token: vec![0xab; 32],
            meta: None,
        };
        let raw = Bytes::from(rec.encode().unwrap());
        push.dispatch_uplink(*b"12345678", rec, raw, None, Arc::clone(&metrics));
        for _ in 0..50 {
            if metrics.push.no_route.load(Ordering::Relaxed) == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(metrics.push.no_route.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.push.dropped.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn request_is_https_honors_forwarded_proto_only_when_proxy_hops_nonzero() {
        let make_parts = |uri: &str, xfp: Option<&str>| {
            let mut b = axum::http::Request::builder().uri(uri);
            if let Some(v) = xfp {
                b = b.header("x-forwarded-proto", v);
            }
            b.body(()).unwrap().into_parts().0
        };

        // proxy_hops == 0: ignore x-forwarded-proto; rely on URI scheme / tls state
        let p_spoof_https = make_parts("/push/v1", Some("https"));
        assert!(!request_is_https(&p_spoof_https, 0, false));
        assert!(request_is_https(&p_spoof_https, 0, true));

        let p_spoof_http = make_parts("/push/v1", Some("http"));
        assert!(request_is_https(&p_spoof_http, 0, true));
        assert!(!request_is_https(&p_spoof_http, 0, false));

        let p_https_uri = make_parts("https://relay.example/push/v1", Some("http"));
        assert!(request_is_https(&p_https_uri, 0, false));

        // proxy_hops > 0: trust x-forwarded-proto when present, else fall back to URI / tls
        assert!(request_is_https(&p_spoof_https, 1, false));
        assert!(!request_is_https(&p_spoof_http, 1, true));
        let p_no_hdr = make_parts("/push/v1", None);
        assert!(!request_is_https(&p_no_hdr, 1, false));
        assert!(request_is_https(&p_no_hdr, 1, true));
    }

    #[tokio::test]
    async fn post_push_v1_ignores_spoofed_forwarded_proto_when_proxy_hops_zero() {
        let spawn = |proxy_hops: usize| async move {
            let push = Arc::new(
                Push::from_config(PushConfig {
                    push_serve: ServeMode::Open,
                    ..Default::default()
                })
                .unwrap(),
            );
            let relay = Arc::new(Relay::with_push(16, push));
            let app = App {
                relay,
                web: None,
                oauth: Arc::new(crate::oauth_do::DoOauth::new(None)),
                claims: Arc::default(),
                widgets: Arc::default(),
                proxy_hops,
                tls: false,
            };
            let router = crate::build_router(app);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .await
                .unwrap();
            });
            addr
        };

        let direct_addr = spawn(0).await;
        let proxied_addr = spawn(1).await;

        let caller = CallerIdentity::random();
        let rec = Record {
            event: crate::record::EVENT_RESPONSE_READY,
            family: FAMILY_APNS,
            flags: FLAG_APNS_SANDBOX,
            app: "io.theuth.ios".into(),
            token: vec![0xcd; 32],
            meta: None,
        };
        let raw = rec.encode().unwrap();
        // Signed assuming HTTPS default-port stripping: `relay.example:443` -> `relay.example`.
        let signed = caller.sign_request("relay.example", unix_now(), 1, &raw);
        let client = reqwest::Client::new();

        // proxy_hops = 0: x-forwarded-proto: https is ignored, so :443 is NOT stripped -> 401 signature.
        let res_direct = client
            .post(format!("http://{direct_addr}/push/v1"))
            .header(HOST, "relay.example:443")
            .header("x-forwarded-proto", "https")
            .header(CONTENT_TYPE, CONTENT_TYPE_PUSH_V1)
            .header(HDR_KEY, &signed.key)
            .header(HDR_TIME, &signed.time)
            .header(HDR_HOPS, &signed.hops)
            .header(HDR_SIG, &signed.sig)
            .body(raw.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(res_direct.status(), StatusCode::UNAUTHORIZED);
        let body_direct: serde_json::Value = res_direct.json().await.unwrap();
        assert_eq!(body_direct["reason"], "signature");

        // proxy_hops = 1: x-forwarded-proto: https IS trusted, so :443 IS stripped -> signature verifies,
        // reaching route lookup (404 no_route since no routes are configured).
        let res_proxied = client
            .post(format!("http://{proxied_addr}/push/v1"))
            .header(HOST, "relay.example:443")
            .header("x-forwarded-proto", "https")
            .header(CONTENT_TYPE, CONTENT_TYPE_PUSH_V1)
            .header(HDR_KEY, &signed.key)
            .header(HDR_TIME, &signed.time)
            .header(HDR_HOPS, &signed.hops)
            .header(HDR_SIG, &signed.sig)
            .body(raw)
            .send()
            .await
            .unwrap();
        assert_eq!(res_proxied.status(), StatusCode::NOT_FOUND);
        let body_proxied: serde_json::Value = res_proxied.json().await.unwrap();
        assert_eq!(body_proxied["reason"], "no_route");
    }
}
