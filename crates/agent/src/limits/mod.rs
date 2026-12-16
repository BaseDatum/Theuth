//! Usage limits (160 §5): one engine-wide cache of every provider's rate
//! buckets, subscription windows and balances, plus theuth's own budget caps.
//!
//! Fed by response headers (`observe_headers`, from `Backend::stream`'s
//! [`HeaderTap`] — every model call, success or failure) and by background
//! pollers ([`poll`], started once in `supervisor::start`). The RPC path
//! reads [`LimitsHub::snapshot`]: memory only, never the network. The cache
//! survives restarts in `<data_dir>/limits/snapshot.json`, served as `stale`
//! until fresh data arrives.

pub(crate) mod agy;
mod budgets;
pub(crate) mod headers;
mod poll;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use genai::chat::{ChatFrameSink, FrameCtx, RawFrameRef};
pub(crate) use platform::time::now_ms;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::supervisor::Auth;
use poll::{Outcome, PollData, PollError, Schedule, Source};

/// Health of one provider's limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LimitStatus {
    /// Within limits.
    Ok,
    /// Close to a limit.
    Warn,
    /// At a limit.
    Limited,
    /// The newest observation is old.
    Stale,
    /// The provider exposes nothing.
    Unavailable,
    /// No credential.
    NotConfigured,
    /// A hard failure.
    Error,
}

/// One observed reading of a usage window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct UsageSample {
    /// When the reading was observed (Unix ms).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub at_ms: u64,
    /// 0.0 = unused, 1.0 = exhausted; may exceed 1.0.
    pub used_fraction: f64,
}

/// A subscription usage window (Codex primary/secondary, Claude 5-hour/weekly…).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct UsageWindow {
    /// `primary` | `secondary` | `five_hour` | `seven_day` | `seven_day_opus` | …
    pub id: String,
    /// `5-hour` | `Weekly` | `Weekly · Opus`.
    pub label: String,
    /// 0.0 = unused, 1.0 = exhausted (percent / 100); may exceed 1.0.
    pub used_fraction: f64,
    /// Reset time.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub resets_at_ms: Option<u64>,
    /// Window length.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub window_secs: Option<u64>,
    /// Readings of the current window, oldest first, newest last (may be empty).
    #[serde(default)]
    pub history: Vec<UsageSample>,
}

/// A per-minute API rate-limit bucket observed in response headers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct RateLimit {
    /// `requests` | `tokens` | `input_tokens` | `output_tokens` | `project_tokens`.
    pub id: String,
    /// `Requests / min`.
    pub label: String,
    /// Model class the bucket applies to when the provider scopes it (Anthropic: per model group).
    pub scope: Option<String>,
    /// Bucket size.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub limit: u64,
    /// Left in the bucket.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub remaining: u64,
    /// Reset time.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub resets_at_ms: Option<u64>,
}

/// Credits / key limit / prepaid balance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Balance {
    /// Display label.
    pub label: String,
    /// `USD` or `credits`.
    pub currency: String,
    /// Left.
    pub remaining: Option<f64>,
    /// Cap.
    pub limit: Option<f64>,
    /// Used.
    pub used: Option<f64>,
}

/// One provider's limits snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ProviderLimits {
    /// Stable row key, e.g. "anthropic:api_key", "openai:oauth", "amazon-bedrock".
    pub id: String,
    /// Provider id.
    pub provider: String,
    /// "Anthropic API", "ChatGPT · Codex", "Amazon Bedrock".
    pub label: String,
    /// "api_key" | "oauth" | "aws" | "gateway" | "login".
    pub auth: String,
    /// Truncated account id / email exactly as the source states it — never a credential.
    pub account: Option<String>,
    /// Plan name.
    pub plan: Option<String>,
    /// Health.
    pub status: LimitStatus,
    /// Human-readable detail.
    pub message: Option<String>,
    /// Subscription windows.
    pub windows: Vec<UsageWindow>,
    /// Rate-limit buckets.
    pub rates: Vec<RateLimit>,
    /// Credits / balance.
    pub balance: Option<Balance>,
    /// Provider-nominated binding window id (e.g. Anthropic's `representative-claim`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub representative_claim: Option<String>,
    /// "response headers" | "usage endpoint" | "headers + usage endpoint" | "none".
    pub source: String,
    /// Newest observation.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub observed_at_ms: Option<u64>,
}

/// A theuth budget cap.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BudgetLimit {
    /// "agent:<name>" | "routine:<name>" | "session:<id>".
    pub id: String,
    /// Display label.
    pub label: String,
    /// "month" | "night" | "run".
    pub period: String,
    /// Cap in dollars.
    pub cap_usd: f64,
    /// Spent in dollars.
    pub spent_usd: f64,
    /// Reset time.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub resets_at_ms: Option<u64>,
}

/// `usage_limits()` answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct UsageLimits {
    /// Provider rows.
    pub providers: Vec<ProviderLimits>,
    /// Budget rows.
    pub budgets: Vec<BudgetLimit>,
    /// Snapshot time.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub generated_at_ms: u64,
}

const MIN: u64 = 60_000;
/// Header data counts as stale after this long without a call (§5.3).
const HEADERS_STALE_MS: u64 = 15 * MIN;
/// Not-configured providers are shown only with calls this recent (§5.3).
const RECENT_MS: u64 = 30 * 24 * 60 * MIN;
/// The probe runs only while someone looks (a kick this recent) and no
/// real Anthropic call refreshed the buckets for 5 minutes (recon §3.1).
const PROBE_VISIBLE_MS: u64 = 3 * MIN;
const PROBE_IDLE_MS: u64 = 5 * MIN;
/// `agy -p "/usage"` runs only while an `agy` session is active or the Costs
/// view / an `agy` chat kicked within this window, and never sooner than
/// [`AGY_MIN_INTERVAL_MS`] since the last observation or attempt.
const AGY_VISIBLE_MS: u64 = 3 * MIN;
pub(crate) const AGY_MIN_INTERVAL_MS: u64 = 5 * MIN;
/// Snapshot writes trail the last change by this much.
const WRITE_DEBOUNCE: Duration = Duration::from_secs(2);
/// Pollers wait this long after engine start (the engine has better things to do).
const FIRST_POLL_MS: u64 = 20_000;
const DIR: &str = "limits";
const SNAPSHOT: &str = "snapshot.json";

/// A response's headers with lower-case names (non-UTF-8 values dropped).
pub(crate) fn lower(h: &reqwest::header::HeaderMap) -> Vec<(String, String)> {
    h.iter()
        .filter_map(|(k, v)| Some((k.as_str().to_ascii_lowercase(), v.to_str().ok()?.to_owned())))
        .collect()
}

/// The engine-wide limits cache. Cheap to clone (Arc inside).
#[derive(Clone, Default)]
pub struct LimitsHub {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    state: parking_lot::Mutex<State>,
    /// One wake-up per running poller, for `kick`.
    sources: parking_lot::Mutex<Vec<(Source, Arc<Notify>)>>,
    /// Woken on every change; the writer persists after a debounce.
    changed: Notify,
    dirty: AtomicBool,
    last_kick_ms: AtomicU64,
    /// Number of currently live local `agy` ACP sessions on this engine.
    agy_sessions: AtomicUsize,
    /// Last time an `agy` chat or `agy` kick signalled interest (Unix ms).
    agy_activity_ms: AtomicU64,
    /// Last successful `agy` observation (from ACP `/usage` or `agy -p "/usage"`, Unix ms).
    agy_last_observed_ms: AtomicU64,
    /// Suppress repeated logs when `agy` is missing or unparseable until recovery.
    agy_warned: AtomicBool,
    started: AtomicBool,
}

/// RAII registration for a live local `agy` ACP session on [`LimitsHub`].
#[cfg(not(target_os = "ios"))]
pub(crate) struct AgySessionGuard {
    hub: LimitsHub,
}

#[cfg(not(target_os = "ios"))]
impl Drop for AgySessionGuard {
    fn drop(&mut self) {
        self.hub
            .inner
            .agy_sessions
            .fetch_sub(1, Ordering::Relaxed);
    }
}

impl std::fmt::Debug for LimitsHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LimitsHub").finish_non_exhaustive()
    }
}

impl LimitsHub {
    /// The process-wide hub. Production code uses only this one; tests build their own with `default()`.
    pub fn global() -> &'static LimitsHub {
        static HUB: LazyLock<LimitsHub> = LazyLock::new(LimitsHub::default);
        &HUB
    }

    /// The current snapshot, from memory (microseconds; never touches the network).
    pub fn snapshot(&self) -> UsageLimits {
        self.inner.state.lock().render(now_ms())
    }

    /// Explicit 429 retry-after / reset wait duration (ms) for `provider` + `model`
    /// recorded from response headers (`retry-after`, `retry-after-ms`, exhausted
    /// bucket reset, or rejected subscription window). Never returns the synthetic
    /// 60 s fallback when no reset header was sent.
    pub fn explicit_retry_wait_ms(&self, provider: &str, model: &str, now_ms: u64) -> Option<u64> {
        self.inner
            .state
            .lock()
            .explicit_retry_wait_ms(provider, model, now_ms)
    }

    /// Best known 429 / usage-limit reset instant for `provider` + `model` from
    /// response headers (`explicit_limited`, `limited`, or an exhausted usage window)
    /// that is still in the future at `now_ms`.
    pub fn limited_until_ms(&self, provider: &str, model: &str, now_ms: u64) -> Option<u64> {
        self.inner
            .state
            .lock()
            .limited_until_ms(provider, model, now_ms)
    }

    /// One response's headers (lower-case names) from a model call to `provider` with `auth`,
    /// for `model` (scope derivation). Called on every response, success or failure.
    pub fn observe_headers(
        &self,
        provider: &str,
        auth: &str,
        model: &str,
        status: u16,
        headers: &[(String, String)],
        now_ms: u64,
    ) {
        let changed = self
            .inner
            .state
            .lock()
            .observe(provider, auth, model, status, headers, now_ms);
        if changed {
            self.mark_changed();
        }
    }

    /// Ask the pollers to refresh soon (debounced per source; returns immediately).
    pub fn kick(&self, provider: Option<&str>) {
        let now = now_ms();
        self.inner.last_kick_ms.store(now, Ordering::Relaxed);
        if provider == Some("agy") {
            self.inner.agy_activity_ms.store(now, Ordering::Relaxed);
        }
        for (source, wake) in self.inner.sources.lock().iter() {
            let hit = match provider {
                None => true,
                Some(p) => p == source.provider(),
            };
            if hit {
                wake.notify_one();
            }
        }
    }

    /// Register a live local `agy` ACP session so the hub knows `agy` is active.
    #[cfg(not(target_os = "ios"))]
    pub(crate) fn register_agy_session(&self) -> AgySessionGuard {
        self.inner.agy_sessions.fetch_add(1, Ordering::Relaxed);
        AgySessionGuard { hub: self.clone() }
    }

    /// True when no `agy` quota observation was recorded within [`AGY_MIN_INTERVAL_MS`].
    pub(crate) fn agy_needs_refresh(&self, now_ms: u64) -> bool {
        let last = self.inner.agy_last_observed_ms.load(Ordering::Relaxed);
        last == 0 || now_ms.saturating_sub(last) >= AGY_MIN_INTERVAL_MS
    }

    /// Record parsed `agy` quota windows (from ACP `/usage` or `agy -p "/usage"`).
    pub(crate) fn observe_agy(&self, data: PollData, source_label: &str, now_ms: u64) {
        if data.windows.is_empty() {
            return;
        }
        self.inner
            .agy_last_observed_ms
            .fetch_max(now_ms, Ordering::Relaxed);
        self.inner
            .agy_activity_ms
            .fetch_max(now_ms, Ordering::Relaxed);
        self.inner.agy_warned.store(false, Ordering::Relaxed);
        self.inner
            .state
            .lock()
            .apply_agy(now_ms, data, source_label);
        self.mark_changed();
    }

    /// Record the Antigravity subscription tier reported in ACP session `_meta`
    /// (e.g. `"Google AI Ultra"`), attached to the `agy:cli` row once observed.
    #[cfg(not(target_os = "ios"))]
    pub(crate) fn set_agy_plan(&self, plan: &str) {
        if self.inner.state.lock().set_agy_plan(plan) {
            self.mark_changed();
        }
    }

    /// Run one gated, rate-limited `agy -p "/usage"` poll step.
    ///
    /// Skips silently when neither an `agy` session is active nor the Costs view /
    /// an `agy` chat recently kicked, or when fresh `agy` data was already observed
    /// within [`AGY_MIN_INTERVAL_MS`]. Missing binary or unparseable output logs
    /// once and leaves cached data intact with no error banner.
    pub(crate) async fn poll_agy_once(
        &self,
        data_dir: &Path,
        path_env: Option<&OsStr>,
        now: u64,
    ) -> Outcome {
        let kicked = self.inner.last_kick_ms.load(Ordering::Relaxed);
        let agy_act = self.inner.agy_activity_ms.load(Ordering::Relaxed);
        let active = self.inner.agy_sessions.load(Ordering::Relaxed) > 0
            || (kicked > 0 && now >= kicked && now - kicked <= AGY_VISIBLE_MS)
            || (agy_act > 0 && now >= agy_act && now - agy_act <= AGY_VISIBLE_MS);
        if !active {
            return Outcome::Done;
        }
        if !self.agy_needs_refresh(now) {
            return Outcome::Done;
        }
        let Some(cmd) = agy::resolve_binary_with_path(data_dir, path_env) else {
            if !self.inner.agy_warned.swap(true, Ordering::Relaxed) {
                tracing::debug!("limits: agy binary not found; agy quota disabled until available");
            }
            return Outcome::Throttled;
        };
        match agy::fetch_cli(&cmd).await {
            agy::AgyFetch::Ok(data) => {
                self.observe_agy(data, "agy cli", now);
                Outcome::Done
            }
            agy::AgyFetch::Absent => {
                if !self.inner.agy_warned.swap(true, Ordering::Relaxed) {
                    tracing::debug!(
                        "limits: agy binary {} missing; suppressing further logs",
                        cmd.program.display()
                    );
                }
                Outcome::Throttled
            }
            agy::AgyFetch::Failed(why) => {
                if !self.inner.agy_warned.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        "limits: agy quota check failed ({why}); keeping cached values and suppressing further logs until recovery"
                    );
                }
                Outcome::Throttled
            }
        }
    }

    fn mark_changed(&self) {
        self.inner.dirty.store(true, Ordering::Relaxed);
        self.inner.changed.notify_one();
    }

    /// 160 §5.3: load the last snapshot, then run the pollers and the
    /// snapshot writer until shutdown. Called once, from `supervisor::start`;
    /// a second call (another engine in the same test process) is a no-op.
    pub(crate) fn start(&self, rt: &runtime::Runtime, auth: Auth) {
        if self.inner.started.swap(true, Ordering::Relaxed) {
            return;
        }
        let path = rt.data_dir.join(DIR).join(SNAPSHOT);
        if let Some(snap) = load(&path) {
            if let Some(obs) = snap
                .providers
                .iter()
                .find(|p| p.id == "agy:cli")
                .and_then(|p| p.observed_at_ms)
            {
                self.inner
                    .agy_last_observed_ms
                    .fetch_max(obs, Ordering::Relaxed);
            }
            *self.inner.state.lock() = State::restore(snap);
        }
        let cfg: LimitsConfig = if rt.config.contains("limits") {
            rt.section("limits").unwrap_or_else(|e| {
                tracing::warn!("limits: bad config section, using defaults: {e}");
                LimitsConfig::default()
            })
        } else {
            LimitsConfig::default()
        };
        let http = match reqwest::Client::builder().timeout(poll::TIMEOUT).build() {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("limits: no HTTP client ({e}); pollers off");
                return;
            }
        };
        let ctx = Arc::new(Ctx {
            auth,
            http,
            db: open_db(&rt.data_dir.join("sessions.sqlite")),
            data_dir: rt.data_dir.clone(),
            pause_all: rt.pause_all_gate().clone(),
            #[cfg(test)]
            test_base_url: None,
        });
        {
            let hub = self.clone();
            let shutdown = rt.shutdown.clone();
            tokio::spawn(async move { hub.writer(path, shutdown).await });
        }
        for source in Source::ALL {
            let on = match source {
                Source::Local => true,
                Source::Probe => cfg.probe(source.provider()),
                _ => cfg.poll(source.provider()),
            };
            if !on {
                tracing::info!("limits: {} poller off by config", source.provider());
                continue;
            }
            let wake = Arc::new(Notify::new());
            self.inner.sources.lock().push((source, wake.clone()));
            let (hub, ctx, shutdown) = (self.clone(), ctx.clone(), rt.shutdown.clone());
            tokio::spawn(async move { hub.run(source, ctx, wake, shutdown).await });
        }
    }

    /// One source's tick loop (the `update` plugin's pattern): sleep until
    /// due or kicked, run, reschedule. One task per source = one in flight.
    async fn run(
        &self,
        source: Source,
        ctx: Arc<Ctx>,
        wake: Arc<Notify>,
        shutdown: tokio_util::sync::CancellationToken,
    ) {
        let first = if source == Source::Local {
            5_000
        } else {
            FIRST_POLL_MS
        };
        let last = source.row().and_then(|id| {
            let st = self.inner.state.lock();
            st.rows.get(id).and_then(|r| r.observed_at_ms)
        });
        let mut sched = Schedule::new(source, now_ms() + first, last);
        let mut pause_watch = ctx.pause_all.subscribe();
        let is_network = source != Source::Local;
        loop {
            if is_network && ctx.pause_all.is_paused() {
                loop {
                    tokio::select! {
                        () = shutdown.cancelled() => return,
                        () = wake.notified() => {}
                        changed = pause_watch.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            if !ctx.pause_all.is_paused() {
                                break;
                            }
                        }
                    }
                }
                sched.kick(now_ms());
                continue;
            }
            let wait = sched.next_due.saturating_sub(now_ms());
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = wake.notified() => {
                    sched.kick(now_ms());
                    continue;
                }
                changed = pause_watch.changed(), if is_network => {
                    if changed.is_err() {
                        return;
                    }
                    continue;
                }
                () = tokio::time::sleep(Duration::from_millis(wait)) => {}
            }
            if is_network && ctx.pause_all.is_paused() {
                continue;
            }
            if now_ms() < sched.next_due {
                continue;
            }
            let outcome = self.run_once(source, &ctx).await;
            sched.ran(now_ms(), outcome, poll::jitter());
        }
    }

    async fn run_once(&self, source: Source, ctx: &Ctx) -> Outcome {
        if source != Source::Local && ctx.pause_all.is_paused() {
            return Outcome::Done;
        }
        let now = now_ms();
        match source {
            Source::Local => {
                let presence = presence(&ctx.auth);
                let (pieces, recent_from_cube) = match crate::costs::CostService::engine() {
                    Some(costs) => {
                        let pieces = costs.pieces().await.unwrap_or_else(|e| {
                            tracing::debug!("limits: reported pieces: {e:#}");
                            Arc::default()
                        });
                        let recent = costs.recent_providers(now);
                        (pieces, recent)
                    }
                    None => (Arc::default(), None),
                };
                let budgets = budgets::read(&ctx.db, &ctx.data_dir, now, &pieces).await;
                let recent = match recent_from_cube {
                    Some(r) => Ok(r),
                    None => budgets::recent_providers(&ctx.db, now).await,
                };
                let mut st = self.inner.state.lock();
                st.apply_presence(presence);
                match budgets {
                    Ok(b) => st.budgets = b,
                    Err(e) => tracing::debug!("limits: budgets: {e:#}"),
                }
                match recent {
                    Ok(r) => st.recent = r,
                    Err(e) => tracing::debug!("limits: recent providers: {e:#}"),
                }
                drop(st);
                self.mark_changed();
                Outcome::Done
            }
            Source::Agy => {
                self.poll_agy_once(&ctx.data_dir, std::env::var_os("PATH").as_deref(), now)
                    .await
            }
            Source::Probe => {
                let kicked = self.inner.last_kick_ms.load(Ordering::Relaxed);
                let idle = self
                    .inner
                    .state
                    .lock()
                    .rows
                    .get("anthropic:api_key")
                    .and_then(|r| r.observed_at_ms)
                    .is_none_or(|t| now.saturating_sub(t) > PROBE_IDLE_MS);
                let Some(key) = poll::anthropic_key(&ctx.auth) else {
                    return Outcome::Done;
                };
                if now.saturating_sub(kicked) > PROBE_VISIBLE_MS || !idle {
                    return Outcome::Done;
                }
                match poll::probe(
                    &key,
                    &ctx.http,
                    #[cfg(test)]
                    ctx.test_base_url.as_deref(),
                )
                .await
                {
                    Ok((status, h)) => {
                        self.observe_headers(
                            "anthropic",
                            "api_key",
                            poll::PROBE_MODEL,
                            status,
                            &h,
                            now_ms(),
                        );
                        if status == 429 {
                            Outcome::Throttled
                        } else {
                            Outcome::Done
                        }
                    }
                    Err(e) => {
                        tracing::debug!("limits: probe: {e:?}");
                        Outcome::Done
                    }
                }
            }
            _ => {
                if !poll::has_credential(source, &ctx.auth) {
                    return Outcome::Done;
                }
                let res = tokio::time::timeout(
                    poll::TIMEOUT * 3,
                    poll::fetch(
                        source,
                        &ctx.auth,
                        &ctx.http,
                        now,
                        #[cfg(test)]
                        ctx.test_base_url.as_deref(),
                    ),
                )
                .await
                .unwrap_or_else(|_| Err(PollError::Transient("usage endpoint timed out".into())));
                let res = match res {
                    Ok(None) => return Outcome::Done,
                    Ok(Some(d)) => Ok(d),
                    Err(e) => Err(e),
                };
                let throttled = matches!(res, Err(PollError::Throttled));
                self.inner.state.lock().apply_poll(source, now_ms(), res);
                self.mark_changed();
                if throttled {
                    Outcome::Throttled
                } else {
                    Outcome::Done
                }
            }
        }
    }

    /// Persist the snapshot after each burst of changes, and once at shutdown.
    async fn writer(&self, path: PathBuf, shutdown: tokio_util::sync::CancellationToken) {
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = self.inner.changed.notified() => {}
            }
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = tokio::time::sleep(WRITE_DEBOUNCE) => {}
            }
            self.save(&path);
        }
        self.save(&path);
    }

    fn save(&self, path: &Path) {
        if !self.inner.dirty.swap(false, Ordering::Relaxed) {
            return;
        }
        if let Err(e) = save(path, &self.snapshot()) {
            tracing::warn!("limits: snapshot write {}: {e}", path.display());
        }
    }
}

/// Atomic, owner-only (`platform::files::write_private`).
fn save(path: &Path, snap: &UsageLimits) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        platform::files::private_dir(dir)?;
    }
    let bytes = serde_json::to_vec(snap).map_err(std::io::Error::other)?;
    platform::files::write_private(path, &bytes)
}

fn load(path: &Path) -> Option<UsageLimits> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes)
        .inspect_err(|e| tracing::warn!("limits: ignoring {}: {e}", path.display()))
        .ok()
}

/// A lazy read-only pool on the engine's ledger (budgets, recent providers).
fn open_db(path: &Path) -> sqlx::SqlitePool {
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .busy_timeout(Duration::from_secs(5));
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(Some(Duration::from_secs(30)))
        .connect_lazy_with(opts)
}

/// What the pollers share.
struct Ctx {
    auth: Auth,
    http: reqwest::Client,
    db: sqlx::SqlitePool,
    data_dir: PathBuf,
    pause_all: runtime::PauseAllGate,
    #[cfg(test)]
    test_base_url: Option<String>,
}

/// `limits:` in config: `limits.<provider>.poll: false` turns a poller off;
/// `limits.anthropic.probe: true` allows the paid idle probe.
#[derive(Debug, Default, Deserialize)]
#[serde(transparent)]
struct LimitsConfig(HashMap<String, ProviderConfig>);

#[derive(Debug, Deserialize)]
#[serde(default)]
struct ProviderConfig {
    poll: bool,
    probe: bool,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            poll: true,
            probe: false,
        }
    }
}

impl LimitsConfig {
    fn poll(&self, provider: &str) -> bool {
        self.0.get(provider).is_none_or(|c| c.poll)
    }

    fn probe(&self, provider: &str) -> bool {
        self.0.get(provider).is_some_and(|c| c.probe)
    }
}

/// The `ChatFrameSink` `Backend::stream` installs on every genai call: hands
/// the response head to [`LimitsHub::global`]. The fork calls `on_response`
/// before its `is_success()` branch, so a 429 is seen too (genai's errors
/// carry no status on theuth's paths — review 160-LIM #4).
pub(crate) struct HeaderTap {
    provider: String,
    auth: &'static str,
    model: String,
    hub: LimitsHub,
    clock: Arc<dyn crate::clock::ParkClock>,
}

impl HeaderTap {
    #[cfg(test)]
    pub(crate) fn new(provider: &str, auth: &'static str, model: &str) -> Arc<Self> {
        Self::with_hub_and_clock(
            provider,
            auth,
            model,
            LimitsHub::global().clone(),
            crate::clock::system_clock(),
        )
    }

    pub(crate) fn with_hub_and_clock(
        provider: &str,
        auth: &'static str,
        model: &str,
        hub: LimitsHub,
        clock: Arc<dyn crate::clock::ParkClock>,
    ) -> Arc<Self> {
        Arc::new(Self {
            provider: provider.to_owned(),
            auth,
            model: model.to_owned(),
            hub,
            clock,
        })
    }
}

impl ChatFrameSink for HeaderTap {
    fn on_frame(&self, _ctx: &FrameCtx, _frame: RawFrameRef<'_>) {}

    fn on_response(
        &self,
        _ctx: &FrameCtx,
        status: reqwest::StatusCode,
        headers: &reqwest::header::HeaderMap,
    ) {
        self.hub.observe_headers(
            &self.provider,
            self.auth,
            &self.model,
            status.as_u16(),
            &lower(headers),
            self.clock.now_ms(),
        );
    }
}

/// The `auth` a genai call used, for its row: a `RequestOverride` target (or
/// xAI's bearer) is a `/login`, Bedrock is AWS, the rest an API key.
pub(crate) fn auth_mode(
    kind: genai::adapter::AdapterKind,
    target_auth: &genai::resolver::AuthData,
    xai_login: bool,
) -> &'static str {
    use genai::adapter::AdapterKind;
    match (kind, target_auth) {
        (_, genai::resolver::AuthData::RequestOverride { .. }) => "oauth",
        (AdapterKind::Xai, _) if xai_login => "oauth",
        (AdapterKind::BedrockSigv4 | AdapterKind::BedrockApi, _) => "aws",
        _ => "api_key",
    }
}

// region: state — pure: every mutation and the render take `now`

/// One row's accumulated knowledge.
#[derive(Clone, Debug, Default)]
struct Row {
    provider: String,
    label: String,
    auth: String,
    account: Option<String>,
    plan: Option<String>,
    /// Status and message for a provider with no source at all (Bedrock, Cursor, Gemini).
    fixed: Option<String>,
    /// A credential exists (a header-created row always has one).
    configured: bool,
    /// Listed by [`presence`] (else created by headers from an unlisted provider).
    known: bool,
    headers: bool,
    poll_every_ms: Option<u64>,
    /// Explicit display source label when a row is fed by a CLI/ACP source rather than HTTP headers/poll.
    source_override: Option<String>,
    windows: Vec<UsageWindow>,
    rates: Vec<RateObs>,
    balance: Option<Balance>,
    representative_claim: Option<String>,
    observed_at_ms: Option<u64>,
    /// 429 deadlines per model scope (`headers::model_group`; `""` = the whole
    /// row, from a poll): a 2xx clears only its own scope (review 160-LIM #3).
    limited: BTreeMap<String, u64>,
    /// Explicit retry-after / reset deadlines per model scope: `(until_ms, delay_ms, observed_at_ms)`
    /// (excludes the synthetic `DEFAULT_429_MS` fallback).
    explicit_limited: BTreeMap<String, (u64, u64, u64)>,
    /// The last poll failed: `Stale` (transient) or `Error` (hard) + message.
    failure: Option<(LimitStatus, String)>,
    /// From the snapshot file: `stale` until fresh data arrives.
    restored: bool,
}

/// A rate bucket and the server time it was observed at (merge order).
#[derive(Clone, Debug)]
struct RateObs {
    rate: RateLimit,
    date_ms: u64,
}

#[derive(Default)]
struct State {
    rows: BTreeMap<String, Row>,
    budgets: Vec<BudgetLimit>,
    /// Providers with calls in the last 30 days.
    recent: HashSet<String>,
    /// Last Antigravity subscription tier reported by ACP session `_meta`.
    agy_plan: Option<String>,
}

/// Row key: `<provider>:<auth>`, bare for providers with one way in.
fn row_id(provider: &str, auth: &str) -> String {
    match provider {
        "amazon-bedrock" | "cursor" => provider.to_owned(),
        _ => format!("{provider}:{auth}"),
    }
}

fn label(provider: &str, auth: &str) -> String {
    match (provider, auth) {
        ("anthropic", "oauth") => "Claude · subscription".into(),
        ("anthropic", _) => "Anthropic API".into(),
        ("openai", "oauth") => "ChatGPT · Codex".into(),
        ("openai", _) => "OpenAI API".into(),
        ("amazon-bedrock", _) => "Amazon Bedrock".into(),
        ("cursor", _) => "Cursor".into(),
        ("google", _) => "Google Gemini".into(),
        ("openrouter", _) => "OpenRouter".into(),
        ("opencode", _) => "OpenCode Zen".into(),
        ("opencode-go", _) => "OpenCode Go".into(),
        ("deepseek", _) => "DeepSeek".into(),
        ("xai", _) => "xAI".into(),
        ("groq", _) => "Groq".into(),
        ("agy", _) => "Antigravity".into(),
        (p, "gateway") => format!("{p} · gateway"),
        (p, _) => p.into(),
    }
}

const RATE_ORDER: [&str; 5] = [
    "requests",
    "tokens",
    "input_tokens",
    "output_tokens",
    "project_tokens",
];

fn hhmm(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(i64::try_from(ms).unwrap_or(i64::MAX))
        .map_or_else(String::new, |t| t.format("%Y-%m-%d %H:%M UTC").to_string())
}

/// A reading is recorded when the fraction changed or this long passed.
const SAMPLE_EVERY_MS: u64 = 5 * MIN;
/// Samples kept per window; beyond it the older half is thinned.
const HISTORY_CAP: usize = 300;
/// A fall in `used_fraction` larger than this means a new window.
const DROP_NEW_WINDOW: f64 = 0.05;

/// Replace windows by id, keep the rest. A replaced window inherits the
/// previous one's history (shared by headers and polls of the same row);
/// the new reading is then recorded at `now`.
fn merge_windows(into: &mut Vec<UsageWindow>, new: Vec<UsageWindow>, now: u64) {
    for mut w in new {
        match into.iter_mut().find(|x| x.id == w.id) {
            Some(x) => {
                if !is_new_window(x, &w) {
                    w.history = std::mem::take(&mut x.history);
                }
                record(&mut w, now);
                *x = w;
            }
            None => {
                record(&mut w, now);
                into.push(w);
            }
        }
    }
}

/// `new` starts another window than `old`: the reset moved forward by at
/// least half the window, or usage fell by more than [`DROP_NEW_WINDOW`].
fn is_new_window(old: &UsageWindow, new: &UsageWindow) -> bool {
    let reset_advanced = match (
        old.resets_at_ms,
        new.resets_at_ms,
        new.window_secs.or(old.window_secs),
    ) {
        (Some(a), Some(b), Some(secs)) => b.saturating_sub(a) >= secs.saturating_mul(500),
        _ => false,
    };
    reset_advanced || new.used_fraction < old.used_fraction - DROP_NEW_WINDOW
}

/// Append `w`'s current reading to its history when it changed or the last
/// sample is [`SAMPLE_EVERY_MS`] old; thin the older half past [`HISTORY_CAP`].
fn record(w: &mut UsageWindow, now: u64) {
    let due = match w.history.last() {
        None => true,
        Some(last) => {
            now >= last.at_ms
                && (last.used_fraction != w.used_fraction || now - last.at_ms >= SAMPLE_EVERY_MS)
        }
    };
    if !due {
        return;
    }
    w.history.push(UsageSample {
        at_ms: now,
        used_fraction: w.used_fraction,
    });
    if w.history.len() > HISTORY_CAP {
        // Drop every other sample of the older half; index 0 stays, the
        // newest is in the untouched newer half.
        let half = w.history.len() / 2;
        let mut i = 0;
        w.history.retain(|_| {
            let keep = i >= half || i % 2 == 0;
            i += 1;
            keep
        });
    }
}

impl State {
    fn row_mut(&mut self, provider: &str, auth: &str) -> &mut Row {
        self.rows
            .entry(row_id(provider, auth))
            .or_insert_with(|| Row {
                provider: provider.to_owned(),
                label: label(provider, auth),
                auth: auth.to_owned(),
                configured: true,
                ..Row::default()
            })
    }

    /// §5.3 header merge: per (scope, bucket) the newest server `date` wins,
    /// a tie goes to the lower `remaining`. `true` when anything changed.
    fn observe(
        &mut self,
        provider: &str,
        auth: &str,
        model: &str,
        status: u16,
        h: &[(String, String)],
        now: u64,
    ) -> bool {
        let p = headers::parse(model, status, h, now);
        let ok = (200..300).contains(&status);
        let scope = headers::model_group(model);
        if p.is_empty() {
            // A success after a 429 lifts its scope's limit; nothing else to learn.
            return match self.rows.get_mut(&row_id(provider, auth)) {
                Some(row) if ok => {
                    let a = row.limited.remove(&scope).is_some();
                    let b = row.explicit_limited.remove(&scope).is_some();
                    a || b
                }
                _ => false,
            };
        }
        let date = p.date_ms.unwrap_or(now);
        let row = self.row_mut(provider, auth);
        row.headers = true;
        row.configured = true;
        row.restored = false;
        row.failure = None;
        row.observed_at_ms = row.observed_at_ms.max(Some(now));
        for rate in p.rates {
            let obs = RateObs {
                rate,
                date_ms: date,
            };
            match row
                .rates
                .iter_mut()
                .find(|o| o.rate.id == obs.rate.id && o.rate.scope == obs.rate.scope)
            {
                Some(old)
                    if obs.date_ms > old.date_ms
                        || (obs.date_ms == old.date_ms
                            && obs.rate.remaining < old.rate.remaining) =>
                {
                    *old = obs;
                }
                Some(_) => {}
                None => row.rates.push(obs),
            }
        }
        merge_windows(&mut row.windows, p.windows, now);
        if p.balance.is_some() {
            row.balance = p.balance;
        }
        if p.representative_claim.is_some() {
            row.representative_claim = p.representative_claim;
        }
        if let Some(until) = p.limited_until_ms {
            row.limited.insert(scope.clone(), until);
        } else if ok {
            row.limited.remove(&scope);
        }
        if let Some(until) = p.explicit_until_ms {
            let delay = until.saturating_sub(now);
            row.explicit_limited.insert(scope, (until, delay, now));
        } else if ok {
            row.explicit_limited.remove(&scope);
        }
        true
    }

    fn matching_rows<'a>(&'a self, provider: &'a str) -> impl Iterator<Item = &'a Row> + 'a {
        self.rows.values().filter(move |r| {
            r.provider.eq_ignore_ascii_case(provider) || r.label.eq_ignore_ascii_case(provider)
        })
    }

    fn explicit_retry_wait_ms(&self, provider: &str, model: &str, now_ms: u64) -> Option<u64> {
        let scope = headers::model_group(model);
        self.matching_rows(provider)
            .filter_map(|row| {
                row.explicit_limited
                    .get(&scope)
                    .or_else(|| row.explicit_limited.get(""))
                    .copied()
            })
            .filter_map(|(until, delay, observed)| {
                // If caller clock tracks wall clock (`now_ms >= observed`), use remaining time.
                // If a mocked clock is anchored in another epoch, honour the recorded delay.
                if now_ms >= observed {
                    let rem = until.saturating_sub(now_ms);
                    (rem > 0).then_some(rem)
                } else {
                    (delay > 0).then_some(delay)
                }
            })
            .max()
    }

    fn limited_until_ms(&self, provider: &str, model: &str, now_ms: u64) -> Option<u64> {
        let scope = headers::model_group(model);
        let from_explicit = self
            .explicit_retry_wait_ms(provider, model, now_ms)
            .map(|w| now_ms.saturating_add(w));
        let from_windows = self
            .matching_rows(provider)
            .flat_map(|row| row.windows.iter())
            .filter(|w| w.used_fraction >= 1.0)
            .filter_map(|w| w.resets_at_ms)
            .filter(|&until| until > now_ms)
            .max();
        let from_limited = self
            .matching_rows(provider)
            .filter_map(|row| {
                row.limited
                    .get(&scope)
                    .or_else(|| row.limited.get(""))
                    .copied()
            })
            .filter(|&until| until > now_ms)
            .max();
        from_explicit.or(from_windows).or(from_limited)
    }

    /// One poll's result: data replaces by window id and clears failures;
    /// a failure keeps the last-good values.
    fn apply_poll(&mut self, source: Source, now: u64, res: Result<PollData, PollError>) {
        let Some(id) = source.row() else { return };
        let Some((provider, auth)) = id.split_once(':') else {
            return;
        };
        let row = self.row_mut(provider, auth);
        row.poll_every_ms = Some(source.cadence().0);
        match res {
            Ok(d) => {
                merge_windows(&mut row.windows, d.windows, now);
                if d.balance.is_some() {
                    row.balance = d.balance;
                }
                row.plan = d.plan.or(row.plan.take());
                row.account = d.account.or(row.account.take());
                if d.limited {
                    row.limited.insert(String::new(), now + source.cadence().0);
                } else {
                    row.limited.remove("");
                }
                row.observed_at_ms = row.observed_at_ms.max(Some(now));
                row.failure = None;
                row.restored = false;
            }
            Err(PollError::Throttled) => {
                row.failure = Some((
                    LimitStatus::Stale,
                    "usage endpoint throttled (429); showing last values".into(),
                ));
            }
            Err(PollError::Transient(m)) => row.failure = Some((LimitStatus::Stale, m)),
            Err(PollError::Hard(m)) => row.failure = Some((LimitStatus::Error, m)),
        }
    }

    /// Record parsed `agy` CLI/ACP quota windows without ever emitting an error banner.
    fn apply_agy(&mut self, now: u64, data: PollData, source_label: &str) {
        let plan = data.plan.or_else(|| self.agy_plan.clone());
        let row = self.row_mut("agy", "cli");
        row.known = true;
        row.configured = true;
        row.poll_every_ms = Some(Source::Agy.cadence().0);
        row.source_override = Some(source_label.to_owned());
        merge_windows(&mut row.windows, data.windows, now);
        if let Some(plan) = plan {
            row.plan = Some(plan);
        }
        if let Some(account) = data.account {
            row.account = Some(account);
        }
        row.observed_at_ms = row.observed_at_ms.max(Some(now));
        row.failure = None;
        row.restored = false;
    }

    #[cfg(not(target_os = "ios"))]
    fn set_agy_plan(&mut self, plan: &str) -> bool {
        let trimmed = plan.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.agy_plan = Some(trimmed.to_owned());
        if let Some(row) = self.rows.get_mut("agy:cli")
            && row.plan.as_deref() != Some(trimmed)
        {
            row.plan = Some(trimmed.to_owned());
            return true;
        }
        false
    }

    /// Re-read credentials: listed rows get their label, sources and
    /// configured flag; a row no longer listed but once listed is unconfigured.
    fn apply_presence(&mut self, presence: Vec<Present>) {
        let listed: HashSet<String> = presence.iter().map(|p| p.id.clone()).collect();
        for row in self
            .rows
            .iter_mut()
            .filter(|(id, _)| id.as_str() != "agy:cli" && !listed.contains(*id))
        {
            if row.1.known {
                row.1.configured = false;
            }
        }
        for p in presence {
            let row = self.rows.entry(p.id).or_default();
            row.provider = p.provider;
            row.label = p.label;
            row.auth = p.auth.into();
            row.configured = p.configured;
            row.known = true;
            row.fixed = p.fixed;
            row.headers = p.headers;
            row.poll_every_ms = p.poll.map(|s| s.cadence().0);
            if let Some(account) = p.account {
                row.account = Some(account);
            }
        }
    }

    fn status(row: &Row, now: u64) -> (LimitStatus, Option<String>) {
        if let Some(m) = &row.fixed {
            return (LimitStatus::Unavailable, Some(m.clone()));
        }
        if !row.configured {
            return (
                LimitStatus::NotConfigured,
                Some("no credential on this engine; calls seen in the last 30 days".into()),
            );
        }
        if let Some((LimitStatus::Error, m)) = &row.failure {
            return (LimitStatus::Error, Some(m.clone()));
        }
        if let Some(until) = row.limited.values().copied().filter(|t| *t > now).max() {
            return (
                LimitStatus::Limited,
                Some(format!("limited until {}", hhmm(until))),
            );
        }
        let windows = Self::windows_at(row, now);
        if let Some(w) = windows.iter().find(|w| w.used_fraction >= 1.0) {
            let until = w
                .resets_at_ms
                .map_or_else(String::new, |t| format!(" until {}", hhmm(t)));
            return (
                LimitStatus::Limited,
                Some(format!("{} limit reached{until}", w.label)),
            );
        }
        if row.restored {
            return (
                LimitStatus::Stale,
                Some("last known values from before the engine restarted".into()),
            );
        }
        if let Some((_, m)) = &row.failure {
            return (LimitStatus::Stale, Some(m.clone()));
        }
        let stale_after = row.poll_every_ms.map_or(0, |e| 2 * e).max(if row.headers {
            HEADERS_STALE_MS
        } else {
            0
        });
        match row.observed_at_ms {
            None => {
                let m = if row.poll_every_ms.is_some() {
                    "waiting for the first usage check"
                } else {
                    "no calls observed yet; limits arrive with the next call"
                };
                return (LimitStatus::Stale, Some(m.into()));
            }
            Some(t) if now.saturating_sub(t) > stale_after => {
                return (
                    LimitStatus::Stale,
                    Some(format!("no fresh data since {}", hhmm(t))),
                );
            }
            Some(_) => {}
        }
        if let Some(w) = windows.iter().find(|w| w.used_fraction >= 0.75) {
            return (
                LimitStatus::Warn,
                Some(format!("{} at {:.0} %", w.label, w.used_fraction * 100.0)),
            );
        }
        if let Some(r) = Self::rates_at(row, now)
            .iter()
            .find(|r| r.limit > 0 && r.remaining.saturating_mul(100) <= r.limit.saturating_mul(15))
        {
            let scope = r
                .scope
                .as_deref()
                .map_or_else(String::new, |s| format!(" ({s})"));
            return (
                LimitStatus::Warn,
                Some(format!(
                    "{}{scope}: {:.0} % left",
                    r.label,
                    r.remaining as f64 * 100.0 / r.limit as f64
                )),
            );
        }
        (LimitStatus::Ok, None)
    }

    /// Windows as of `now`: a passed reset reads as unused until re-observed.
    fn windows_at(row: &Row, now: u64) -> Vec<UsageWindow> {
        row.windows
            .iter()
            .map(|w| {
                let mut w = w.clone();
                if w.resets_at_ms.is_some_and(|t| t <= now) {
                    w.used_fraction = 0.0;
                    w.history.clear();
                }
                w
            })
            .collect()
    }

    /// Buckets as of `now` (a passed reset reads as full), by scope then bucket.
    fn rates_at(row: &Row, now: u64) -> Vec<RateLimit> {
        let mut rates: Vec<RateLimit> = row
            .rates
            .iter()
            .map(|o| {
                let mut r = o.rate.clone();
                if r.resets_at_ms.is_some_and(|t| t <= now) {
                    r.remaining = r.limit;
                }
                r
            })
            .collect();
        let rank = |id: &str| {
            RATE_ORDER
                .iter()
                .position(|x| *x == id)
                .unwrap_or(RATE_ORDER.len())
        };
        rates.sort_by(|a, b| a.scope.cmp(&b.scope).then(rank(&a.id).cmp(&rank(&b.id))));
        rates
    }

    fn render(&self, now: u64) -> UsageLimits {
        let configured: HashSet<&str> = self
            .rows
            .values()
            .filter(|r| r.configured)
            .map(|r| r.provider.as_str())
            .collect();
        let mut unconfigured_shown = HashSet::new();
        let mut providers: Vec<ProviderLimits> = Vec::new();
        for (id, row) in &self.rows {
            // `agy:cli` is silent when no valid quota has ever been parsed.
            if id == "agy:cli" && row.windows.is_empty() {
                continue;
            }
            if !row.configured
                && (!self.recent.contains(&row.provider)
                    || configured.contains(row.provider.as_str())
                    || !unconfigured_shown.insert(row.provider.clone()))
            {
                continue;
            }
            // A provider seen only in headers, silent for 30 days: gone.
            if !row.known
                && row
                    .observed_at_ms
                    .is_none_or(|t| now.saturating_sub(t) > RECENT_MS)
            {
                continue;
            }
            let (status, message) = Self::status(row, now);
            let source = row.source_override.as_deref().unwrap_or(match (
                row.headers,
                row.poll_every_ms.is_some(),
            ) {
                (true, true) => "headers + usage endpoint",
                (true, false) => "response headers",
                (false, true) => "usage endpoint",
                (false, false) => "none",
            });
            providers.push(ProviderLimits {
                id: id.clone(),
                provider: row.provider.clone(),
                label: row.label.clone(),
                auth: row.auth.clone(),
                account: row.account.clone(),
                plan: row.plan.clone(),
                status,
                message,
                windows: Self::windows_at(row, now),
                rates: Self::rates_at(row, now),
                balance: row.balance.clone(),
                representative_claim: row.representative_claim.clone(),
                source: source.into(),
                observed_at_ms: row.observed_at_ms,
            });
        }
        // Rows with something to show first; within a group, by id.
        providers.sort_by_key(|p| {
            matches!(
                p.status,
                LimitStatus::Unavailable | LimitStatus::NotConfigured
            )
        });
        UsageLimits {
            providers,
            budgets: self.budgets.clone(),
            generated_at_ms: now,
        }
    }

    /// Rebuild from a persisted snapshot: everything `stale` until refreshed.
    fn restore(snap: UsageLimits) -> State {
        let mut st = State {
            budgets: snap.budgets,
            ..State::default()
        };
        for p in snap.providers {
            if p.id == "agy:cli" && p.windows.is_empty() {
                continue;
            }
            let poll = Source::ALL
                .into_iter()
                .find(|s| s.row() == Some(p.id.as_str()));
            let is_agy = p.id == "agy:cli";
            let row = Row {
                fixed: (p.status == LimitStatus::Unavailable)
                    .then(|| p.message.clone().unwrap_or_default()),
                configured: p.status != LimitStatus::NotConfigured,
                known: is_agy,
                headers: p.source.contains("headers"),
                poll_every_ms: if is_agy || p.source.contains("usage endpoint") {
                    poll.map(|s| s.cadence().0)
                } else {
                    None
                },
                source_override: is_agy.then(|| p.source.clone()),
                rates: p
                    .rates
                    .into_iter()
                    .map(|rate| RateObs {
                        rate,
                        date_ms: p.observed_at_ms.unwrap_or(0),
                    })
                    .collect(),
                windows: p.windows,
                balance: p.balance,
                representative_claim: p.representative_claim,
                observed_at_ms: p.observed_at_ms,
                restored: true,
                provider: p.provider,
                label: p.label,
                auth: p.auth,
                account: p.account,
                plan: p.plan,
                limited: BTreeMap::new(),
                explicit_limited: BTreeMap::new(),
                failure: None,
            };
            st.rows.insert(p.id, row);
        }
        st
    }
}

// endregion

/// One row [`presence`] lists.
#[derive(Clone, Debug)]
struct Present {
    id: String,
    provider: String,
    label: String,
    auth: &'static str,
    configured: bool,
    fixed: Option<String>,
    headers: bool,
    poll: Option<Source>,
    account: Option<String>,
}

/// Every provider row theuth can use on this engine (§5.1), configured or not.
/// No network, no token refresh.
fn presence(auth: &Auth) -> Vec<Present> {
    let row = |provider: &str, a: &'static str, configured: bool| Present {
        id: row_id(provider, a),
        provider: provider.to_owned(),
        label: label(provider, a),
        auth: a,
        configured,
        fixed: None,
        headers: true,
        poll: None,
        account: None,
    };
    let login_account = |ns: &str| {
        auth.oauth
            .load(ns)
            .and_then(|t| t.account_id)
            .map(|a| poll::truncate_account(&a))
    };
    let configured = crate::supervisor::configured(auth.clone());
    let mut out = vec![
        row("anthropic", "api_key", poll::anthropic_key(auth).is_some()),
        Present {
            poll: Some(Source::Claude),
            account: login_account("anthropic"),
            ..row("anthropic", "oauth", auth.oauth.load("anthropic").is_some())
        },
        Present {
            poll: Some(Source::Codex),
            account: login_account("openai"),
            ..row("openai", "oauth", auth.oauth.load("openai").is_some())
        },
        row(
            "openai",
            "api_key",
            poll::key(auth, "openai", "OPENAI_API_KEY").is_some(),
        ),
        Present {
            headers: false,
            fixed: Some(
                "Bedrock exposes no usage meter to theuth; quotas live in AWS Service Quotas"
                    .into(),
            ),
            ..row("amazon-bedrock", "aws", configured("bedrock_sigv4"))
        },
        Present {
            headers: false,
            fixed: Some("Cursor exposes no usage meter theuth can read yet".into()),
            ..row("cursor", "login", auth.oauth.load("cursor").is_some())
        },
        Present {
            headers: false,
            fixed: Some(
                "Gemini sends no rate-limit headers; quotas live in AI Studio / Cloud Console"
                    .into(),
            ),
            ..row("google", "api_key", auth.google_key().is_some())
        },
        Present {
            headers: false,
            poll: Some(Source::OpenRouter),
            ..row("openrouter", "api_key", auth.openrouter_key().is_some())
        },
        Present {
            headers: false,
            poll: Some(Source::OpencodeGo),
            ..row("opencode-go", "api_key", auth.opencode_go_key().is_some())
        },
        Present {
            poll: Some(Source::Xai),
            account: login_account("xai"),
            ..row("xai", "oauth", auth.oauth.load("xai").is_some())
        },
        Present {
            headers: false,
            poll: Some(Source::DeepSeek),
            ..row(
                "deepseek",
                "api_key",
                poll::key(auth, "deepseek", "DEEPSEEK_API_KEY").is_some(),
            )
        },
    ];
    if let Ok(gateways) = auth.gateways.read() {
        out.extend(gateways.keys().map(|name| row(name, "gateway", true)));
    }
    out
}

#[cfg(test)]
mod tests;
