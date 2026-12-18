//! Rate-limit buckets, `--push-callers` allowlist/quotas, and caller error-budget suspension
//! for `POST /push/v1` (contract §3.4).

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::Context;
use dashmap::DashMap;
use serde::Deserialize;

const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(24 * 3600);
const IP_PER_HOUR: f64 = 1800.0;
const IP_BURST: f64 = 120.0;
const DEFAULT_CALLER_PER_HOUR: f64 = 600.0;
const DEFAULT_CALLER_BURST: f64 = 60.0;
const TOKEN_PER_HOUR: f64 = 60.0;
const TOKEN_BURST: f64 = 10.0;
const ERROR_BUDGET_MIN_SENDS: usize = 20;
const PRUNE_THRESHOLD: usize = 4096;

/// Default relay-side minimum spacing between WidgetKit pushes to the same token (coalescing).
pub const DEFAULT_WIDGET_COALESCE_SECS: u64 = 15;
/// Default relay-side daily WidgetKit push ceiling per device token (Apple budgets ~40–70/day).
pub const DEFAULT_WIDGET_MAX_PER_DAY: usize = 60;
/// Cooldown applied to a widget push token after APNs responds with `429 TooManyRequests`.
pub const WIDGET_PROVIDER_429_COOLDOWN_SECS: u64 = 300;

/// One entry in the `--push-callers` YAML sequence.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct CallerEntry {
    /// Caller Ed25519 public key (43-char base64url, no pad).
    pub key: String,
    /// Human-readable caller relay name.
    pub name: String,
    /// Allowed pushes per hour for this caller.
    pub per_hour: u32,
}

/// Load a `--push-callers` YAML file into a map keyed by caller public key.
pub fn load_callers_file(path: &Path) -> anyhow::Result<HashMap<String, CallerEntry>> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading --push-callers {}", path.display()))?;
    parse_callers_yaml(&raw)
}

/// Parse a `--push-callers` YAML string.
pub fn parse_callers_yaml(yaml: &str) -> anyhow::Result<HashMap<String, CallerEntry>> {
    if yaml.trim().is_empty() {
        return Ok(HashMap::new());
    }
    let list: Vec<CallerEntry> =
        serde_yaml::from_str(yaml).context("parsing --push-callers YAML")?;
    let mut map = HashMap::with_capacity(list.len());
    for entry in list {
        map.insert(entry.key.clone(), entry);
    }
    Ok(map)
}

#[derive(Clone, Debug)]
pub(crate) struct TokenBucket {
    tokens: f64,
    at: Instant,
}

impl TokenBucket {
    pub(crate) fn new(burst: f64, now: Instant) -> Self {
        Self {
            tokens: burst,
            at: now,
        }
    }

    /// Refill and try consuming one token. Returns `Ok(())` or `Err(retry_after_secs >= 1)`.
    pub(crate) fn take(&mut self, rate_per_sec: f64, burst: f64, now: Instant) -> Result<(), u64> {
        let elapsed = now.duration_since(self.at).as_secs_f64();
        self.tokens = (self.tokens + elapsed * rate_per_sec).min(burst);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Ok(())
        } else {
            let needed = 1.0 - self.tokens;
            let secs = if rate_per_sec > 0.0 {
                (needed / rate_per_sec).ceil().max(1.0) as u64
            } else {
                60
            };
            Err(secs.max(1))
        }
    }

    /// True once the bucket has refilled back to full capacity (`>= burst`) at `now`.
    pub(crate) fn is_full(&self, rate_per_sec: f64, burst: f64, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        (self.tokens + elapsed * rate_per_sec) >= burst
    }
}

struct CallerBudget {
    events: VecDeque<(Instant, bool /* is_gone */)>,
    suspended_until: Option<Instant>,
    last_seen: Instant,
}

/// Which rate-limit bucket rejected a `POST /push/v1` request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitRejection {
    /// Global relay cap exceeded → `503 overloaded`.
    Overloaded(u64),
    /// Per source IP cap exceeded → `429 ip`.
    Ip(u64),
    /// Per caller key cap exceeded → `429 caller`.
    Caller(u64),
    /// Per token hash cap exceeded → `429 token`.
    Token(u64),
}

/// In-memory rate limits, caller allowlist, and error-budget state for `/push/v1`.
pub struct Limits {
    max_per_sec: u32,
    global: Mutex<TokenBucket>,
    ip_buckets: DashMap<IpAddr, TokenBucket>,
    caller_buckets: DashMap<String, TokenBucket>,
    token_buckets: DashMap<[u8; 32], TokenBucket>,
    budgets: DashMap<String, CallerBudget>,
    seen_callers: DashMap<String, Instant>,
    callers: RwLock<HashMap<String, CallerEntry>>,
}

impl Limits {
    /// Construct limit tables with `max_per_sec` global cap and initial caller map.
    pub fn new(max_per_sec: u32, callers: HashMap<String, CallerEntry>) -> Self {
        let now = Instant::now();
        let burst = f64::from(max_per_sec.max(1));
        Self {
            max_per_sec,
            global: Mutex::new(TokenBucket::new(burst, now)),
            ip_buckets: DashMap::new(),
            caller_buckets: DashMap::new(),
            token_buckets: DashMap::new(),
            budgets: DashMap::new(),
            seen_callers: DashMap::new(),
            callers: RwLock::new(callers),
        }
    }

    /// Atomically replace the caller allowlist/quota map (invoked on `SIGHUP`).
    pub fn replace_callers(&self, next: HashMap<String, CallerEntry>) {
        let mut g = self.callers.write().unwrap_or_else(|e| e.into_inner());
        *g = next;
    }

    /// Look up a caller entry in `--push-callers`.
    pub fn lookup_caller(&self, key: &str) -> Option<CallerEntry> {
        let g = self.callers.read().unwrap_or_else(|e| e.into_inner());
        g.get(key).cloned()
    }

    /// Record that a verified caller key was seen now (for `push_callers` gauge).
    pub fn note_caller_seen(&self, caller_key: &str, now: Instant) {
        if self.seen_callers.len() > PRUNE_THRESHOLD {
            self.seen_callers
                .retain(|_, at| now.duration_since(*at) < HOUR);
        }
        self.seen_callers.insert(caller_key.to_owned(), now);
    }

    /// Distinct verified caller keys seen within the last hour.
    pub fn distinct_callers_last_hour(&self) -> u64 {
        let now = Instant::now();
        self.seen_callers
            .iter()
            .filter(|e| now.duration_since(*e.value()) < HOUR)
            .count() as u64
    }

    /// Check if `caller_key` is currently suspended by the error budget.
    /// Returns `Some(remaining_secs)` if suspended.
    pub fn is_suspended(&self, caller_key: &str, now: Instant) -> Option<u64> {
        let mut entry = self.budgets.get_mut(caller_key)?;
        if let Some(until) = entry.suspended_until {
            if now < until {
                let rem = until.duration_since(now).as_secs().max(1);
                return Some(rem);
            }
            entry.suspended_until = None;
        }
        None
    }

    /// Check all four buckets in contract §3.2 order: global → IP → caller → token-hash.
    pub fn check_buckets(
        &self,
        ip: IpAddr,
        caller_key: &str,
        caller_entry: Option<&CallerEntry>,
        token_hash: [u8; 32],
        now: Instant,
    ) -> Result<(), LimitRejection> {
        // 1. Global relay bucket
        {
            let rate = f64::from(self.max_per_sec);
            let burst = f64::from(self.max_per_sec.max(1));
            let mut g = self.global.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(retry) = g.take(rate, burst, now) {
                return Err(LimitRejection::Overloaded(retry));
            }
        }

        // 2. Per source IP bucket (1800/h, burst 120)
        {
            if self.ip_buckets.len() > PRUNE_THRESHOLD {
                self.ip_buckets
                    .retain(|_, b| now.duration_since(b.at) < HOUR);
            }
            let mut b = self
                .ip_buckets
                .entry(ip)
                .or_insert_with(|| TokenBucket::new(IP_BURST, now));
            if let Err(retry) = b.take(IP_PER_HOUR / 3600.0, IP_BURST, now) {
                return Err(LimitRejection::Ip(retry));
            }
        }

        // 3. Per caller key bucket
        {
            if self.caller_buckets.len() > PRUNE_THRESHOLD {
                self.caller_buckets
                    .retain(|_, b| now.duration_since(b.at) < HOUR);
            }
            let (per_hour, burst) = match caller_entry {
                Some(e) => (f64::from(e.per_hour), f64::from((e.per_hour / 10).max(1))),
                None => (DEFAULT_CALLER_PER_HOUR, DEFAULT_CALLER_BURST),
            };
            let mut b = self
                .caller_buckets
                .entry(caller_key.to_owned())
                .or_insert_with(|| TokenBucket::new(burst, now));
            if let Err(retry) = b.take(per_hour / 3600.0, burst, now) {
                return Err(LimitRejection::Caller(retry));
            }
        }

        // 4. Per token hash bucket (60/h, burst 10)
        {
            if self.token_buckets.len() > PRUNE_THRESHOLD {
                self.token_buckets
                    .retain(|_, b| now.duration_since(b.at) < HOUR);
            }
            let mut b = self
                .token_buckets
                .entry(token_hash)
                .or_insert_with(|| TokenBucket::new(TOKEN_BURST, now));
            if let Err(retry) = b.take(TOKEN_PER_HOUR / 3600.0, TOKEN_BURST, now) {
                return Err(LimitRejection::Token(retry));
            }
        }

        Ok(())
    }

    /// Record a completed push send (`is_gone = true` for `410`, `false` for `204`)
    /// into the caller's rolling 1-hour error budget.
    /// Suspends the caller for 1 hour if `>= 20` sends and `> 50%` were `410`.
    pub fn record_outcome(&self, caller_key: &str, is_gone: bool, now: Instant) -> bool {
        if self.budgets.len() > PRUNE_THRESHOLD {
            self.budgets.retain(|_, b| {
                now.duration_since(b.last_seen) < HOUR || b.suspended_until.is_some_and(|u| now < u)
            });
        }
        let mut b = self
            .budgets
            .entry(caller_key.to_owned())
            .or_insert_with(|| CallerBudget {
                events: VecDeque::new(),
                suspended_until: None,
                last_seen: now,
            });
        b.last_seen = now;
        b.events.push_back((now, is_gone));
        while let Some((at, _)) = b.events.front() {
            if now.duration_since(*at) >= HOUR {
                b.events.pop_front();
            } else {
                break;
            }
        }
        let total = b.events.len();
        let gone = b.events.iter().filter(|(_, g)| *g).count();
        if total >= ERROR_BUDGET_MIN_SENDS && gone * 2 > total {
            b.suspended_until = Some(now + HOUR);
            let prefix = &caller_key[..caller_key.len().min(8)];
            tracing::warn!(
                caller = prefix,
                total,
                gone,
                "push: caller suspended for 1h due to error budget"
            );
            true
        } else {
            false
        }
    }
}

/// Reason a WidgetKit push was coalesced or dropped by the relay-side budget gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidgetBudgetDrop {
    /// Another WidgetKit push for this token was sent within the coalesce window.
    Coalesced(u64),
    /// Per-token 24-hour Apple budget (or APNs 429 cooldown) was exceeded.
    BudgetExceeded(u64),
}

struct WidgetTokenState {
    sent: VecDeque<Instant>,
    last_sent: Option<Instant>,
    cooldown_until: Option<Instant>,
}

/// Per-token WidgetKit push coalesce & daily-budget gate on the relay (T-822).
/// Prevents chatty engines or multi-engine bursts from exhausting Apple's ~40–70/day WidgetKit
/// budget while the encrypted snapshot mailbox keeps the latest snapshot.
pub struct WidgetBudget {
    min_interval: Duration,
    max_per_day: usize,
    provider_cooldown: Duration,
    tokens: DashMap<[u8; 32], WidgetTokenState>,
}

impl Default for WidgetBudget {
    fn default() -> Self {
        Self::new(
            Duration::from_secs(DEFAULT_WIDGET_COALESCE_SECS),
            DEFAULT_WIDGET_MAX_PER_DAY,
            Duration::from_secs(WIDGET_PROVIDER_429_COOLDOWN_SECS),
        )
    }
}

impl WidgetBudget {
    /// Construct a WidgetKit push budget with explicit coalesce interval, 24h cap, and 429 cooldown.
    pub fn new(min_interval: Duration, max_per_day: usize, provider_cooldown: Duration) -> Self {
        Self {
            min_interval,
            max_per_day,
            provider_cooldown,
            tokens: DashMap::new(),
        }
    }

    /// Check whether a WidgetKit push for `token_hash` is permitted at `now`; records the send
    /// when allowed.
    pub fn check_and_record(
        &self,
        token_hash: [u8; 32],
        now: Instant,
    ) -> Result<(), WidgetBudgetDrop> {
        if self.tokens.len() > PRUNE_THRESHOLD {
            self.tokens.retain(|_, st| {
                st.last_sent
                    .is_some_and(|at| now.saturating_duration_since(at) < DAY)
                    || st.cooldown_until.is_some_and(|u| now < u)
            });
        }
        let mut st = self
            .tokens
            .entry(token_hash)
            .or_insert_with(|| WidgetTokenState {
                sent: VecDeque::new(),
                last_sent: None,
                cooldown_until: None,
            });
        while let Some(&oldest) = st.sent.front() {
            if now.saturating_duration_since(oldest) >= DAY {
                st.sent.pop_front();
            } else {
                break;
            }
        }
        if let Some(until) = st.cooldown_until {
            if now < until {
                let rem = until.duration_since(now).as_secs().max(1);
                return Err(WidgetBudgetDrop::BudgetExceeded(rem));
            }
            st.cooldown_until = None;
        }
        if let Some(last) = st.last_sent
            && !self.min_interval.is_zero()
        {
            let elapsed = now.saturating_duration_since(last);
            if elapsed < self.min_interval {
                let rem = (self.min_interval - elapsed).as_secs().max(1);
                return Err(WidgetBudgetDrop::Coalesced(rem));
            }
        }
        if st.sent.len() >= self.max_per_day {
            let rem = st
                .sent
                .front()
                .map(|oldest| {
                    let unlock = *oldest + DAY;
                    unlock.saturating_duration_since(now).as_secs().max(1)
                })
                .unwrap_or(60);
            return Err(WidgetBudgetDrop::BudgetExceeded(rem));
        }
        st.sent.push_back(now);
        st.last_sent = Some(now);
        Ok(())
    }

    /// Put `token_hash` into cooldown after APNs responds with `429 TooManyRequests`.
    pub fn record_provider_429(&self, token_hash: [u8; 32], now: Instant) {
        let mut st = self
            .tokens
            .entry(token_hash)
            .or_insert_with(|| WidgetTokenState {
                sent: VecDeque::new(),
                last_sent: None,
                cooldown_until: None,
            });
        let until = now + self.provider_cooldown;
        st.cooldown_until = Some(st.cooldown_until.map_or(until, |cur| cur.max(until)));
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn parse_callers_yaml_valid() {
        let yaml = r#"
- key: AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA
  name: acme-relay
  per_hour: 20000
- { key: BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB, name: small, per_hour: 5 }
"#;
        let map = parse_callers_yaml(yaml).unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(
            map["AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"].per_hour,
            20000
        );
        assert_eq!(
            map["BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"].name,
            "small"
        );
    }

    #[test]
    fn buckets_enforce_token_caller_ip_and_global() {
        let now = Instant::now();
        let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1));
        let tok = [1u8; 32];

        // Per-token burst is 10
        let lim = Limits::new(200, HashMap::new());
        for _ in 0..10 {
            assert_eq!(lim.check_buckets(ip, "caller1", None, tok, now), Ok(()));
        }
        assert!(matches!(
            lim.check_buckets(ip, "caller1", None, tok, now),
            Err(LimitRejection::Token(r)) if r >= 1
        ));

        // Listed caller with custom quota (per_hour=20 -> burst=2)
        let entry = CallerEntry {
            key: "listed".into(),
            name: "test".into(),
            per_hour: 20,
        };
        let lim2 = Limits::new(200, HashMap::from([("listed".into(), entry.clone())]));
        assert_eq!(
            lim2.check_buckets(ip, "listed", Some(&entry), [1u8; 32], now),
            Ok(())
        );
        assert_eq!(
            lim2.check_buckets(ip, "listed", Some(&entry), [2u8; 32], now),
            Ok(())
        );
        assert!(matches!(
            lim2.check_buckets(ip, "listed", Some(&entry), [3u8; 32], now),
            Err(LimitRejection::Caller(r)) if r >= 1
        ));

        // Global bucket cap
        let lim3 = Limits::new(2, HashMap::new());
        assert_eq!(lim3.check_buckets(ip, "c1", None, [1u8; 32], now), Ok(()));
        assert_eq!(lim3.check_buckets(ip, "c2", None, [2u8; 32], now), Ok(()));
        assert!(matches!(
            lim3.check_buckets(ip, "c3", None, [3u8; 32], now),
            Err(LimitRejection::Overloaded(r)) if r >= 1
        ));

        // Per-IP burst is 120 (use distinct callers and tokens so IP trips first)
        let lim4 = Limits::new(500, HashMap::new());
        for i in 0u32..120 {
            let mut t = [0u8; 32];
            t[..4].copy_from_slice(&i.to_le_bytes());
            assert_eq!(
                lim4.check_buckets(ip, &format!("c{i}"), None, t, now),
                Ok(())
            );
        }
        assert!(matches!(
            lim4.check_buckets(ip, "c999", None, [0xff; 32], now),
            Err(LimitRejection::Ip(r)) if r >= 1
        ));
    }

    #[test]
    fn error_budget_suspends_over_50_percent_after_20() {
        let lim = Limits::new(200, HashMap::new());
        let now = Instant::now();
        // 10 successes + 10 gones = 50% (NOT > 50%) -> not suspended
        for _ in 0..10 {
            assert!(!lim.record_outcome("callerA", false, now));
        }
        for _ in 0..10 {
            assert!(!lim.record_outcome("callerA", true, now));
        }
        assert!(lim.is_suspended("callerA", now).is_none());

        // 11th gone out of 21 (> 50%) -> suspended for 1 h
        assert!(lim.record_outcome("callerA", true, now));
        assert!(lim.is_suspended("callerA", now).is_some());

        // After 1 h, suspension expires
        let later = now + HOUR + Duration::from_secs(1);
        assert!(lim.is_suspended("callerA", later).is_none());
    }

    #[test]
    fn widget_budget_coalesces_caps_daily_and_respects_429_cooldown() {
        let b = WidgetBudget::new(Duration::from_secs(15), 3, Duration::from_secs(120));
        let tok = [0xaa; 32];
        let t0 = Instant::now();

        // First push succeeds; rapid second push within 15s is coalesced.
        assert_eq!(b.check_and_record(tok, t0), Ok(()));
        assert!(matches!(
            b.check_and_record(tok, t0 + Duration::from_secs(5)),
            Err(WidgetBudgetDrop::Coalesced(r)) if r >= 1
        ));

        // 2nd and 3rd pushes spaced >= 15s succeed, exhausting daily cap of 3.
        assert_eq!(
            b.check_and_record(tok, t0 + Duration::from_secs(15)),
            Ok(())
        );
        assert_eq!(
            b.check_and_record(tok, t0 + Duration::from_secs(30)),
            Ok(())
        );
        assert!(matches!(
            b.check_and_record(tok, t0 + Duration::from_secs(60)),
            Err(WidgetBudgetDrop::BudgetExceeded(r)) if r >= 1
        ));

        // After 24h window rolls over, budget opens again.
        let next_day = t0 + DAY + Duration::from_secs(1);
        assert_eq!(b.check_and_record(tok, next_day), Ok(()));

        // APNs 429 imposes provider cooldown.
        b.record_provider_429(tok, next_day);
        assert!(matches!(
            b.check_and_record(tok, next_day + Duration::from_secs(30)),
            Err(WidgetBudgetDrop::BudgetExceeded(r)) if r >= 1
        ));
        assert_eq!(
            b.check_and_record(tok, next_day + Duration::from_secs(121)),
            Ok(())
        );
    }
}
