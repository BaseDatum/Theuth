//! Upstream `/push/v1` client: signed forwarding, `GET /push/v1` discovery + hourly refresh,
//! route skip cache, backoff pause windows, and rate-limited warnings (contract §3.1, §3.2, §3.4).

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::Context;
use dashmap::DashMap;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::frame::gone;
use crate::push::auth::{
    CONTENT_TYPE_PUSH_V1, CallerIdentity, HDR_HOPS, HDR_KEY, HDR_SIG, HDR_TIME, normalize_url_host,
    resolve_push_v1_url, unix_now,
};
use crate::record::Record;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const DISCOVERY_INTERVAL: Duration = Duration::from_secs(3600);
const NO_ROUTE_SKIP_TTL: Duration = Duration::from_secs(3600);
const DEFAULT_403_PAUSE_SECS: u64 = 600;
const DEFAULT_RETRY_AFTER_SECS: u64 = 60;
const WARN_INTERVAL: Duration = Duration::from_secs(3600);

#[derive(Deserialize)]
struct DiscoveryResponse {
    #[serde(default)]
    versions: Vec<u8>,
    #[serde(default)]
    routes: Vec<DiscoveryRoute>,
}

#[derive(Deserialize)]
struct DiscoveryRoute {
    family: u8,
    app: String,
}

#[derive(Deserialize)]
struct ReasonBody {
    reason: Option<String>,
}

/// Outcome of forwarding one push record to the configured upstream `/push/v1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpstreamOutcome {
    /// Upstream answered `204`.
    Sent,
    /// Upstream answered `410` with a `PUSH_GONE` code (`1`..=`3`).
    Gone(u8),
    /// Upstream answered `404 no_route` (or route is currently cached as missing).
    NoRoute,
    /// Upstream answered `429`.
    RateLimited {
        /// Upstream `reason` string.
        reason: String,
        /// `retry-after` seconds (if provided).
        retry_after: u64,
    },
    /// Upstream answered `503`.
    Overloaded {
        /// `retry-after` seconds.
        retry_after: u64,
    },
    /// Upstream answered `400` or `413`.
    Rejected,
    /// Upstream answered `508 loop`.
    Loop,
    /// Upstream answered `401`, `403`, `502`, or network/timeout error.
    Failed,
    /// Forwarding is temporarily paused due to a prior `403`, `429 caller|ip`, or `503`.
    Paused,
}

/// Client for an upstream `/push/v1` relay.
pub struct Upstream {
    url: Url,
    normalized_host: String,
    http: reqwest::Client,
    identity: Arc<CallerIdentity>,
    /// `1` when the last `GET /push/v1` returned valid 200 JSON with version `1`, else `0`.
    pub ok: AtomicU64,
    /// Cached `(family, app)` routes from the last successful `GET /push/v1`.
    discovered_routes: RwLock<Option<HashSet<(u8, String)>>>,
    /// Routes we have already logged once as missing from discovery.
    warned_missing_routes: DashMap<(u8, String), ()>,
    /// Routes skipped for 3600 s after upstream returned `404 no_route`.
    no_route_until: DashMap<(u8, String), Instant>,
    /// Global forwarding pause deadline (set on 403, 429 caller|ip, 503).
    paused_until: Mutex<Option<Instant>>,
    /// Rate-limited warning timestamps for `400` and `401`.
    last_warn_400: Mutex<Option<Instant>>,
    last_warn_401: Mutex<Option<Instant>>,
    warned_403: AtomicBool,
    warned_508: AtomicBool,
}

impl Upstream {
    /// Construct an upstream client after validating HTTPS / loopback-HTTP rules (§3.2).
    pub fn new(raw_url: &str, identity: Arc<CallerIdentity>) -> anyhow::Result<Self> {
        let url = resolve_push_v1_url(raw_url)?;
        let normalized_host = normalize_url_host(&url)?;
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        }
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("building upstream push HTTP client")?;
        Ok(Self {
            url,
            normalized_host,
            http,
            identity,
            ok: AtomicU64::new(0),
            discovered_routes: RwLock::new(None),
            warned_missing_routes: DashMap::new(),
            no_route_until: DashMap::new(),
            paused_until: Mutex::new(None),
            last_warn_400: Mutex::new(None),
            last_warn_401: Mutex::new(None),
            warned_403: AtomicBool::new(false),
            warned_508: AtomicBool::new(false),
        })
    }

    /// Configured endpoint URL (e.g. `https://relay.theuth.io/push/v1`).
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Fetch `GET <upstream>/push/v1` once, updating `ok` (`push_upstream_ok`) and cached routes.
    pub async fn refresh_discovery(&self) -> bool {
        let res = match self.http.get(self.url.clone()).send().await {
            Ok(r) => r,
            Err(e) => {
                self.ok.store(0, Ordering::Relaxed);
                tracing::debug!(url = %self.url, err = %e.without_url(), "push upstream discovery unreachable");
                return false;
            }
        };
        if !res.status().is_success() {
            self.ok.store(0, Ordering::Relaxed);
            tracing::debug!(url = %self.url, status = res.status().as_u16(), "push upstream discovery non-200");
            return false;
        }
        let Ok(body) = res.bytes().await else {
            self.ok.store(0, Ordering::Relaxed);
            return false;
        };
        let Ok(parsed) = serde_json::from_slice::<DiscoveryResponse>(&body) else {
            self.ok.store(0, Ordering::Relaxed);
            return false;
        };
        if !parsed.versions.contains(&1) {
            self.ok.store(0, Ordering::Relaxed);
            tracing::warn!(url = %self.url, "push upstream discovery does not advertise version 1");
            return false;
        }
        let set: HashSet<(u8, String)> = parsed
            .routes
            .into_iter()
            .map(|r| (r.family, r.app))
            .collect();
        *self
            .discovered_routes
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(set);
        self.ok.store(1, Ordering::Relaxed);
        true
    }

    /// Spawn the startup + hourly `GET /push/v1` discovery refresher.
    pub fn spawn_discovery(self: &Arc<Self>, shutdown: CancellationToken) {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            this.refresh_discovery().await;
            let mut interval = tokio::time::interval(DISCOVERY_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval.tick().await;
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = interval.tick() => {
                        this.refresh_discovery().await;
                    }
                }
            }
        });
    }

    fn is_paused(&self, now: Instant) -> bool {
        let mut g = self.paused_until.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(until) = *g {
            if now < until {
                return true;
            }
            *g = None;
        }
        false
    }

    fn pause_for(&self, secs: u64) {
        let until = Instant::now() + Duration::from_secs(secs.max(1));
        let mut g = self.paused_until.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(g.map_or(until, |cur| cur.max(until)));
    }

    fn check_discovery_route(&self, rec: &Record) {
        let key = (rec.family, rec.route_app().to_owned());
        let missing = {
            let g = self
                .discovered_routes
                .read()
                .unwrap_or_else(|e| e.into_inner());
            g.as_ref().is_some_and(|set| !set.contains(&key))
        };
        if missing && self.warned_missing_routes.insert(key, ()).is_none() {
            tracing::warn!(
                url = %self.url,
                family = rec.family,
                app = %rec.app,
                "push: upstream discovery does not advertise requested route"
            );
        }
    }

    fn should_warn(slot: &Mutex<Option<Instant>>) -> bool {
        let mut g = slot.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if g.is_none_or(|prev| now.duration_since(prev) >= WARN_INTERVAL) {
            *g = Some(now);
            true
        } else {
            false
        }
    }

    /// Forward raw push record bytes to upstream with `hops` (1 for local uplink, `hops + 1` when chaining).
    pub async fn forward(&self, rec: &Record, raw_body: &[u8], hops: u8) -> UpstreamOutcome {
        let now = Instant::now();
        if self.is_paused(now) {
            return UpstreamOutcome::Paused;
        }

        let route_key = (rec.family, rec.route_app().to_owned());
        if let Some(until) = self.no_route_until.get(&route_key) {
            if now < *until {
                return UpstreamOutcome::NoRoute;
            }
            drop(until);
            self.no_route_until.remove(&route_key);
        }

        self.check_discovery_route(rec);

        let signed = self
            .identity
            .sign_request(&self.normalized_host, unix_now(), hops, raw_body);

        let res = self
            .http
            .post(self.url.clone())
            .header("content-type", CONTENT_TYPE_PUSH_V1)
            .header(HDR_KEY, &signed.key)
            .header(HDR_TIME, &signed.time)
            .header(HDR_HOPS, &signed.hops)
            .header(HDR_SIG, &signed.sig)
            .body(raw_body.to_vec())
            .send()
            .await;

        let res = match res {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(
                    url = %self.url,
                    err = %e.without_url(),
                    "push: upstream POST failed"
                );
                return UpstreamOutcome::Failed;
            }
        };

        let status = res.status().as_u16();
        if status == 204 {
            return UpstreamOutcome::Sent;
        }
        let retry_after = res
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|&n| n >= 1);
        let body = res.bytes().await.unwrap_or_default();
        let reason = serde_json::from_slice::<ReasonBody>(&body)
            .ok()
            .and_then(|b| b.reason)
            .unwrap_or_default();

        match status {
            400 => {
                if Self::should_warn(&self.last_warn_400) {
                    tracing::warn!(url = %self.url, reason = %reason, "push: upstream rejected record (400)");
                }
                UpstreamOutcome::Rejected
            }
            401 => {
                if Self::should_warn(&self.last_warn_401) {
                    tracing::warn!(url = %self.url, reason = %reason, "push: upstream auth failed (401)");
                }
                UpstreamOutcome::Failed
            }
            403 => {
                let pause = retry_after.unwrap_or(DEFAULT_403_PAUSE_SECS);
                self.pause_for(pause);
                if !self.warned_403.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        url = %self.url,
                        reason = %reason,
                        pause_secs = pause,
                        caller = %self.identity.key_prefix(),
                        "push: upstream refused caller (403); pausing forwarding"
                    );
                }
                UpstreamOutcome::Failed
            }
            404 => {
                self.no_route_until
                    .insert(route_key, Instant::now() + NO_ROUTE_SKIP_TTL);
                UpstreamOutcome::NoRoute
            }
            410 => {
                let code = gone::from_reason(&reason).unwrap_or(gone::UNREGISTERED);
                UpstreamOutcome::Gone(code)
            }
            413 => UpstreamOutcome::Rejected,
            429 => {
                let ra = retry_after.unwrap_or(DEFAULT_RETRY_AFTER_SECS);
                if reason == "caller" || reason == "ip" {
                    self.pause_for(ra);
                }
                UpstreamOutcome::RateLimited {
                    reason,
                    retry_after: ra,
                }
            }
            502 => UpstreamOutcome::Failed,
            503 => {
                let ra = retry_after.unwrap_or(DEFAULT_RETRY_AFTER_SECS);
                self.pause_for(ra);
                UpstreamOutcome::Overloaded { retry_after: ra }
            }
            508 => {
                if !self.warned_508.swap(true, Ordering::Relaxed) {
                    tracing::warn!(url = %self.url, "push: upstream detected forwarding loop (508)");
                }
                UpstreamOutcome::Loop
            }
            _ => {
                tracing::warn!(url = %self.url, status, reason = %reason, "push: unexpected upstream status");
                UpstreamOutcome::Failed
            }
        }
    }
}
