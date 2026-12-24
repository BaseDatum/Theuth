//! The netmon actor (lane `core`, 251 L1): one tick a second polls every observer, turns cumulative counters
//! into deltas ([`counters`]), keeps the 1 s buckets of the last 10 minutes in memory ([`window`]), writes
//! 1-minute rollups, the seen-sets, findings and the DNS log to the [`Store`], and keeps everything within the
//! hard caps. Tools read it through a [`NetmonHandle`] (cheap to clone).
//!
//! The actor runs on its own std thread (sources may block); when nothing is registered a tick is a few
//! empty loops, so an idle engine pays next to nothing. Ticks are driven by the clock in production and by
//! [`NetmonActor::tick_at`] in tests.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::dns::{Analyzer, DomainHistory};
use crate::enrich::{Enrich, NullEnrich};
use crate::observe::{MAX_DNS_EVENTS_MEM, MAX_SOCKETS, Observers};
use crate::store::{Rollup, SeenKind, Store};
use crate::tools::new::NewKind;
use crate::tools::usage::{Direction, UsageGroup};
use crate::types::{AddrScope, DnsEvent, Finding, Proto, SocketRow};

pub mod counters;
pub mod join;
pub mod report;
pub mod window;

use counters::Counters;
use join::DnsMap;
pub use report::{NewThing, UsageReport, UsageRow, UsageSeries};
use window::{Endpoint, Key, MEM_SPAN_MS, Windows};

/// Tick period.
pub const TICK: Duration = Duration::from_secs(1);
/// Most findings kept in memory.
pub const MAX_FINDINGS_MEM: usize = 10_000;
/// Most counter keys tracked per source.
pub const MAX_COUNTERS: usize = 20_000;
/// Process counters unseen this long are forgotten (process exit).
pub const PROC_TTL_MS: i64 = 30 * 60_000;
/// Socket counters unseen this long are forgotten (socket closed).
pub const SOCKET_TTL_MS: i64 = 10_000;
/// A seen key is written again (to move `last_seen`) at most this often.
pub const SEEN_REFRESH_MS: i64 = 60_000;
/// Most keys in the seen write-throttle cache.
pub const MAX_SEEN_CACHE: usize = 50_000;
/// Retention runs this often.
pub const PRUNE_EVERY_MS: i64 = 3_600_000;

/// Unix ms now.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// Domains seen this long after history starts are not "newly seen" findings yet: the seen-set is learning.
pub const LEARN_MS: i64 = 24 * 3_600_000;

/// The store's domain seen-set as the analyzer's [`DomainHistory`] (without a store the analyzer never leaves
/// its learning window, see [`NetmonActor::with_data_dir`]).
struct StoreHistory(Arc<Shared>);

impl DomainHistory for StoreHistory {
    fn first_seen(&self, registrable: &str) -> Option<i64> {
        lock(&self.0.store)
            .as_ref()
            .and_then(|s| s.domain_first_seen(registrable))
    }

    fn record(&self, registrable: &str, ts: i64) {
        if let Some(s) = lock(&self.0.store).as_mut() {
            s.record_domain(registrable, ts);
        }
    }
}

/// `net_dns` filters ([`NetmonHandle::dns`]).
#[derive(Debug, Clone, Default)]
pub struct DnsFilter {
    /// Process name (case-insensitive substring) or pid.
    pub process: Option<String>,
    /// Domain (case-insensitive suffix or substring of the name).
    pub domain: Option<String>,
}

impl DnsFilter {
    fn process_ok(&self, name: Option<&str>, pid: Option<u32>) -> bool {
        let Some(want) = self.process.as_deref() else {
            return true;
        };
        if let (Ok(p), Some(pid)) = (want.parse::<u32>(), pid) {
            return p == pid;
        }
        name.is_some_and(|n| n.to_ascii_lowercase().contains(&want.to_ascii_lowercase()))
    }

    fn domain_ok(&self, name: Option<&str>) -> bool {
        let Some(want) = self.domain.as_deref() else {
            return true;
        };
        name.is_some_and(|n| {
            n.to_ascii_lowercase()
                .contains(&want.trim_end_matches('.').to_ascii_lowercase())
        })
    }

    /// Whether `ev` passes.
    pub fn event(&self, ev: &DnsEvent) -> bool {
        self.process_ok(
            ev.proc_.as_ref().map(|p| p.name.as_str()),
            ev.proc_.as_ref().map(|p| p.pid),
        ) && self.domain_ok(ev.name.as_deref())
    }

    /// Whether `f` passes.
    pub fn finding(&self, f: &Finding) -> bool {
        self.process_ok(f.process.as_deref(), None) && self.domain_ok(f.domain.as_deref())
    }
}

/// What the actor reports to `net_status`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NetStatus {
    /// The actor thread is running in this process.
    pub running: bool,
    /// Actor start, unix ms.
    pub started_at: i64,
    /// Ticks run.
    pub ticks: u64,
    /// Registered sources (`socket_table`, `nettop`, …).
    pub sources: Vec<String>,
    /// Connection-table sources.
    pub socket_sources: Vec<String>,
    /// Per-process byte counter sources.
    pub byte_sources: Vec<String>,
    /// DNS sources.
    pub dns_sources: Vec<String>,
    /// Interface counter sources.
    pub iface_sources: usize,
    /// What the sources cannot see.
    pub blind_spots: Vec<String>,
    /// The last error of each failing source.
    pub source_errors: Vec<String>,
    /// Sockets in the latest snapshot.
    pub sockets: usize,
    /// Counter keys tracked.
    pub counters: usize,
    /// 1 s buckets held.
    pub buckets: usize,
    /// DNS events in memory.
    pub dns_events: usize,
    /// IP → name entries.
    pub dns_answers: usize,
    /// Findings in memory.
    pub findings: usize,
    /// Oldest history: first rollup minute or seen entry, unix ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_since: Option<i64>,
    /// Why the store is not used, when it is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_error: Option<String>,
}

struct State {
    sockets: Vec<SocketRow>,
    windows: Windows,
    dns: VecDeque<DnsEvent>,
    dns_map: DnsMap,
    findings: VecDeque<Finding>,
    status: NetStatus,
    /// Start of the next minute to flush to `rollups_1m`.
    flushed_until: i64,
}

struct Shared {
    state: Mutex<State>,
    store: Mutex<Option<Store>>,
    enrich: Arc<dyn Enrich>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Read access to a (running or stopped) actor's state and store, for the tools. Cheap to clone.
#[derive(Clone)]
pub struct NetmonHandle {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for NetmonHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetmonHandle").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ProcKey {
    pid: u32,
    name: String,
    iface: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SockKey {
    proto: Proto,
    local: SocketAddr,
    remote: SocketAddr,
    pid: Option<u32>,
}

/// The engine-side monitor: observers, counters and the shared state the handle reads.
pub struct NetmonActor {
    observers: Observers,
    analyzer: Analyzer,
    proc_counters: Vec<Counters<ProcKey, 2>>,
    iface_counters: Counters<String, 4>,
    sock_counters: Counters<SockKey, 2>,
    seen_cache: HashMap<(SeenKind, String), i64>,
    last_prune: i64,
    watch: Option<Arc<crate::watch::WatchEngine>>,
    shared: Arc<Shared>,
}

impl NetStatus {
    /// Sources and blind spots of `o` (not running, nothing counted yet).
    pub fn of(o: &Observers) -> Self {
        Self {
            sources: o.names(),
            socket_sources: o.sockets.iter().map(|s| s.name().to_owned()).collect(),
            byte_sources: o.proc_bytes.iter().map(|s| s.name().to_owned()).collect(),
            dns_sources: o.dns.iter().map(|s| s.name().to_owned()).collect(),
            iface_sources: o.ifaces.len(),
            blind_spots: o.blind_spots(),
            ..Self::default()
        }
    }
}

impl NetmonActor {
    /// An actor over `observers`, in-memory store, no enrichment, no configured resolvers; nothing runs until
    /// [`NetmonActor::spawn`] or [`NetmonActor::tick`].
    pub fn new(observers: Observers) -> Self {
        Self::build(
            observers,
            Store::in_memory().map_err(|e| format!("{e:#}")),
            Arc::new(NullEnrich),
        )
    }

    /// An actor storing into `<data_dir>/netmon/netmon.sqlite` (memory only, reported in `net_status`, when it
    /// cannot be opened), enriching with `enrich` and judging resolver bypass against this machine's resolvers.
    pub fn with_data_dir(observers: Observers, data_dir: &Path, enrich: Arc<dyn Enrich>) -> Self {
        let mut actor = Self::build(
            observers,
            Store::open_in(data_dir).map_err(|e| format!("{e:#}")),
            enrich,
        );
        actor.analyzer.set_resolvers(crate::dns::system_resolvers());
        actor
    }

    fn build(observers: Observers, store: Result<Store, String>, enrich: Arc<dyn Enrich>) -> Self {
        let now = now_ms();
        let status = NetStatus {
            started_at: now,
            store_error: store.as_ref().err().cloned(),
            ..NetStatus::of(&observers)
        };
        let proc_counters = (0..observers.proc_bytes.len())
            .map(|_| Counters::new(PROC_TTL_MS, MAX_COUNTERS))
            .collect();
        let state = State {
            sockets: Vec::new(),
            windows: Windows::default(),
            dns: VecDeque::new(),
            dns_map: DnsMap::default(),
            findings: VecDeque::new(),
            status,
            flushed_until: window::minute(now),
        };
        // "Newly seen domain" is judged once the stored seen-set has had [`LEARN_MS`] to fill; never without a
        // store.
        let learning_until = match &store {
            Ok(s) => history_since(s).unwrap_or(now).saturating_add(LEARN_MS),
            Err(_) => i64::MAX,
        };
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            store: Mutex::new(store.ok()),
            enrich: enrich.clone(),
        });
        let mut analyzer = Analyzer::new(Arc::new(StoreHistory(shared.clone())), enrich);
        analyzer.learning_until(learning_until);
        Self {
            observers,
            analyzer,
            proc_counters,
            iface_counters: Counters::new(PROC_TTL_MS, MAX_COUNTERS),
            sock_counters: Counters::new(SOCKET_TTL_MS, MAX_COUNTERS),
            seen_cache: HashMap::new(),
            last_prune: 0,
            watch: None,
            shared,
        }
    }

    /// Attach a [`crate::watch::WatchEngine`] evaluated at the end of every tick (phase 3).
    pub fn with_watch(mut self, watch: Arc<crate::watch::WatchEngine>) -> Self {
        self.watch = Some(watch);
        self
    }

    /// The handle tools read through.
    pub fn handle(&self) -> NetmonHandle {
        NetmonHandle {
            shared: self.shared.clone(),
        }
    }

    /// Ticks run so far.
    pub fn ticks(&self) -> u64 {
        lock(&self.shared.state).status.ticks
    }

    /// The latest socket snapshot (capped at [`MAX_SOCKETS`]).
    pub fn sockets(&self) -> Vec<SocketRow> {
        lock(&self.shared.state).sockets.clone()
    }

    /// One tick at the current time.
    pub fn tick(&mut self) {
        self.tick_at(now_ms());
    }

    /// One tick at `now` (unix ms): poll every source once (a failing source is logged and skipped), apply
    /// deltas, write what is due to the store.
    pub fn tick_at(&mut self, now: i64) {
        let mut errors = Vec::new();
        let mut sockets = Vec::new();
        for s in &mut self.observers.sockets {
            match s.snapshot() {
                Ok(rows) => sockets.extend(rows),
                Err(e) => errors.push(format!("{}: {e:#}", s.name())),
            }
        }
        sockets.truncate(MAX_SOCKETS);

        let mut deltas: Vec<(Key, u64, u64)> = Vec::new();
        let sock_samples = sockets.iter().filter_map(|r| {
            let remote = r.remote?;
            if r.bytes_in.is_none() && r.bytes_out.is_none() {
                return None;
            }
            let key = SockKey {
                proto: r.proto,
                local: r.local,
                remote,
                pid: r.proc_.as_ref().map(|p| p.pid),
            };
            Some((key, [r.bytes_in.unwrap_or(0), r.bytes_out.unwrap_or(0)]))
        });
        for (k, [i, o]) in self
            .sock_counters
            .poll(now, sock_samples.collect::<Vec<_>>())
        {
            deltas.push((
                Key::Remote(Endpoint {
                    ip: k.remote.ip(),
                    port: k.remote.port(),
                    proto: k.proto,
                }),
                i,
                o,
            ));
        }

        let mut online: Vec<String> = Vec::new();
        for (idx, s) in self.observers.proc_bytes.iter_mut().enumerate() {
            match s.poll() {
                Ok(rows) => {
                    let samples = rows.into_iter().map(|r| {
                        (
                            ProcKey {
                                pid: r.proc_.pid,
                                name: r.proc_.name,
                                iface: r.iface,
                            },
                            [r.bytes_in, r.bytes_out],
                        )
                    });
                    for (k, [i, o]) in
                        self.proc_counters[idx].poll(now, samples.collect::<Vec<_>>())
                    {
                        online.push(k.name.clone());
                        deltas.push((Key::Process(k.name), i, o));
                    }
                }
                Err(e) => errors.push(format!("{}: {e:#}", s.name())),
            }
        }

        let mut iface_rows = Vec::new();
        for s in &mut self.observers.ifaces {
            match s.poll() {
                Ok(rows) => iface_rows.extend(rows),
                Err(e) => errors.push(format!("interfaces: {e:#}")),
            }
        }
        let iface_samples = iface_rows.into_iter().map(|r| {
            (
                r.name,
                [r.bytes_in, r.bytes_out, r.packets_in, r.packets_out],
            )
        });
        let iface_deltas = self
            .iface_counters
            .poll(now, iface_samples.collect::<Vec<_>>());

        let mut events = Vec::new();
        for s in &mut self.observers.dns {
            match s.poll() {
                Ok(evs) => events.extend(evs),
                Err(e) => errors.push(format!("{}: {e:#}", s.name())),
            }
        }
        for e in &errors {
            tracing::debug!("netmon source failed: {e}");
        }
        // Sockets are checked once a tick (each socket once over its life), events as they arrive.
        let mut findings = self.analyzer.check_sockets(&sockets, now);
        for ev in &events {
            findings.extend(self.analyzer.ingest(ev, &[]));
        }
        findings.extend(self.analyzer.tick(now));

        // Apply to the shared state, and work out the sightings and the minutes due while it is locked.
        let shared = self.shared.clone();
        let enrich = shared.enrich.clone();
        let (sightings, rollups) = {
            let mut st = lock(&shared.state);
            for ev in &events {
                st.dns_map.learn(ev);
            }
            for (k, i, o) in deltas {
                st.windows.add(now, k, i, o);
            }
            for (name, [i, o, pi, po]) in iface_deltas {
                st.windows.add(now, Key::Iface(name.clone()), i, o);
                if pi + po > 0 {
                    st.windows.add_packets(now, &name, pi + po);
                }
            }
            st.windows.evict(now);
            st.dns.extend(events.iter().cloned());
            let over = st.dns.len().saturating_sub(MAX_DNS_EVENTS_MEM);
            st.dns.drain(..over);
            // An escalated finding comes back under its id: the newest version replaces the old one.
            for f in &findings {
                if let Some(i) = st.findings.iter().rposition(|x| x.id == f.id) {
                    st.findings.remove(i);
                }
                st.findings.push_back(f.clone());
            }
            let over = st.findings.len().saturating_sub(MAX_FINDINGS_MEM);
            st.findings.drain(..over);

            let sightings = self.sightings(
                now,
                &sockets,
                &events,
                &online,
                &st.dns_map,
                enrich.as_ref(),
            );
            let rollups = due_rollups(&mut st, now, enrich.as_ref());

            st.sockets = sockets;
            let counters = self.sock_counters.len()
                + self.iface_counters.len()
                + self.proc_counters.iter().map(Counters::len).sum::<usize>();
            let s = &mut st.status;
            if s.ticks == 0 {
                s.started_at = now;
            }
            s.ticks += 1;
            s.running = true;
            s.source_errors = errors;
            s.counters = counters;
            let (n_sock, n_buckets, n_dns, n_answers, n_findings) = (
                st.sockets.len(),
                st.windows.len(),
                st.dns.len(),
                st.dns_map.len(),
                st.findings.len(),
            );
            let s = &mut st.status;
            s.sockets = n_sock;
            s.buckets = n_buckets;
            s.dns_events = n_dns;
            s.dns_answers = n_answers;
            s.findings = n_findings;
            (sightings, rollups)
        };

        let mut store = lock(&shared.store);
        if let Some(store) = store.as_mut() {
            let r = store
                .see(&sightings)
                .and_then(|()| store.log_dns(&events))
                .and_then(|()| store.put_findings(&findings))
                .and_then(|()| store.add_rollups(&rollups));
            if let Err(e) = r {
                tracing::debug!("netmon store write failed: {e:#}");
            }
            if now - self.last_prune >= PRUNE_EVERY_MS {
                self.last_prune = now;
                match store.prune(now) {
                    Ok(p) => tracing::debug!(?p, "netmon retention"),
                    Err(e) => tracing::debug!("netmon prune failed: {e:#}"),
                }
            }
        }
        if let Some(watch) = &self.watch {
            let sockets_snap = lock(&shared.state).sockets.clone();
            let store_ref = store.as_ref();
            let hist_since = store_ref.and_then(history_since);
            let proc_bytes_window = |metric: &str, window_ms: i64, group_key: &str| -> u64 {
                let start = now - window_ms;
                let (mut samples, flushed_until) = {
                    let st = lock(&shared.state);
                    let from = if window_ms <= MEM_SPAN_MS {
                        start
                    } else {
                        st.flushed_until.max(start)
                    };
                    (
                        mem_samples(&st, from, UsageGroup::Process, shared.enrich.as_ref()),
                        st.flushed_until,
                    )
                };
                if window_ms > MEM_SPAN_MS
                    && let Some(s) = store_ref
                    && let Ok(rows) = s.rollups("process", start, flushed_until)
                {
                    samples.extend(rows.into_iter().map(|r| report::Sample {
                        ts: r.ts,
                        key: r.key,
                        bytes_in: r.bytes_in,
                        bytes_out: r.bytes_out,
                    }));
                }
                let mut total_in = 0u64;
                let mut total_out = 0u64;
                for s in samples {
                    if group_key == "*" || s.key.eq_ignore_ascii_case(group_key) {
                        total_in = total_in.saturating_add(s.bytes_in);
                        total_out = total_out.saturating_add(s.bytes_out);
                    }
                }
                match metric {
                    "bytes_in" => total_in,
                    "bytes_out" => total_out,
                    _ => total_in.saturating_add(total_out),
                }
            };
            let wt = crate::watch::WatchTick {
                now_ms: now,
                history_since: hist_since,
                sockets: &sockets_snap,
                new_findings: &findings,
                sightings: &sightings,
                enrich: shared.enrich.as_ref(),
                store: store_ref,
                proc_bytes_window: &proc_bytes_window,
            };
            if let Err(e) = watch.evaluate_tick(&wt) {
                tracing::debug!("netmon watch evaluation failed: {e:#}");
            }
        }
    }

    /// The `seen` rows to write this tick: destinations, their domain/country/ASN, processes that went
    /// online and process→domain pairs; each key at most once per [`SEEN_REFRESH_MS`].
    fn sightings(
        &mut self,
        now: i64,
        sockets: &[SocketRow],
        events: &[DnsEvent],
        online: &[String],
        dns: &DnsMap,
        enrich: &dyn Enrich,
    ) -> Vec<(SeenKind, String, i64, Option<String>)> {
        let mut want: Vec<(SeenKind, String, Option<String>)> = Vec::new();
        let mut ips: HashSet<IpAddr> = HashSet::new();
        for r in sockets {
            let Some(remote) = r.remote else { continue };
            let ip = remote.ip();
            if !matches!(AddrScope::of(ip), AddrScope::Public | AddrScope::Private) {
                continue;
            }
            let process = r.proc_.as_ref().map(|p| p.name.clone());
            if let Some(p) = &process {
                want.push((SeenKind::Process, p.clone(), None));
            }
            let ip_key = (SeenKind::Ip, ip.to_string());
            if !ips.insert(ip) || self.fresh(&ip_key, now) {
                if let (Some(p), Some(name)) = (&process, dns.name(&ip)) {
                    want.push((
                        SeenKind::ProcessDomain,
                        format!("{p} → {}", join::registrable(name)),
                        None,
                    ));
                }
                continue;
            }
            want.push((SeenKind::Ip, ip_key.1, process.clone()));
            let j = join::join(
                &Endpoint {
                    ip,
                    port: remote.port(),
                    proto: r.proto,
                },
                dns,
                enrich,
            );
            if let Some(name) = &j.name {
                want.push((SeenKind::Domain, join::registrable(name), process.clone()));
                if let Some(p) = &process {
                    want.push((
                        SeenKind::ProcessDomain,
                        format!("{p} → {}", j.domain),
                        Some(p.clone()),
                    ));
                }
            }
            let e = enrich.enrich(ip);
            if let Some(c) = e.country {
                want.push((SeenKind::Country, c, process.clone()));
            }
            if e.asn.is_some() {
                want.push((SeenKind::Asn, j.asn, process.clone()));
            }
        }
        for ev in events {
            let Some(name) = ev.name.as_deref().filter(|n| !n.is_empty()) else {
                continue;
            };
            let domain = join::registrable(name);
            let process = ev.proc_.as_ref().map(|p| p.name.clone());
            if let Some(p) = &process {
                want.push((
                    SeenKind::ProcessDomain,
                    format!("{p} → {domain}"),
                    Some(p.clone()),
                ));
            }
            want.push((SeenKind::Domain, domain, process));
        }
        for p in online {
            want.push((SeenKind::Process, p.clone(), None));
        }
        let mut out = Vec::new();
        for (kind, key, process) in want {
            let ck = (kind, key);
            if self.fresh(&ck, now) {
                continue;
            }
            if self.seen_cache.len() >= MAX_SEEN_CACHE {
                self.seen_cache.clear();
            }
            self.seen_cache.insert(ck.clone(), now);
            let process = process.or_else(|| (kind == SeenKind::Process).then(|| ck.1.clone()));
            out.push((kind, ck.1, now, process));
        }
        out
    }

    fn fresh(&self, key: &(SeenKind, String), now: i64) -> bool {
        self.seen_cache
            .get(key)
            .is_some_and(|t| now - t < SEEN_REFRESH_MS)
    }

    /// Run [`NetmonActor::tick`] every [`TICK`] on a dedicated thread (sources may block) until the handle stops.
    pub fn spawn(mut self) -> std::io::Result<ActorHandle> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = self.handle();
        let join = std::thread::Builder::new()
            .name("netmon".into())
            .spawn(move || {
                while !flag.load(Ordering::Relaxed) {
                    self.tick();
                    std::thread::park_timeout(TICK);
                }
                lock(&self.shared.state).status.running = false;
            })?;
        Ok(ActorHandle {
            stop,
            join: Some(join),
            handle,
        })
    }
}

/// The rollup rows of every minute that ended since the last flush.
fn due_rollups(st: &mut State, now: i64, enrich: &dyn Enrich) -> Vec<Rollup> {
    let current = window::minute(now);
    if current - st.flushed_until > MEM_SPAN_MS {
        // Clock jump or a long stall: nothing older than the buckets can be flushed.
        st.flushed_until = st.windows.first_ts().map(window::minute).unwrap_or(current);
    }
    let mut out = Vec::new();
    while st.flushed_until < current {
        let start = st.flushed_until;
        let (bytes, packets) = st.windows.minute(start);
        let mut rows: HashMap<(&'static str, String), (u64, u64)> = HashMap::new();
        for (k, (i, o)) in bytes {
            let mut add = |kind: &'static str, key: String| {
                let e = rows.entry((kind, key)).or_default();
                e.0 += i;
                e.1 += o;
            };
            match k {
                Key::Process(p) => add("process", p),
                Key::Iface(n) => add("interface", n),
                Key::Remote(ep) => {
                    let j = join::join(&ep, &st.dns_map, enrich);
                    add("ip", j.ip);
                    add("host", j.host);
                    add("domain", j.domain);
                    add("country", j.country);
                    add("asn", j.asn);
                    add("service", j.service);
                }
            }
        }
        out.extend(rows.into_iter().map(|((kind, key), (i, o))| Rollup {
            ts: start,
            kind: kind.to_owned(),
            packets: (kind == "interface").then(|| packets.get(&key).copied().unwrap_or(0)),
            key,
            bytes_in: i,
            bytes_out: o,
        }));
        st.flushed_until += 60_000;
    }
    out
}

impl NetmonHandle {
    /// The latest socket snapshot.
    pub fn sockets(&self) -> Vec<SocketRow> {
        lock(&self.shared.state).sockets.clone()
    }

    /// Ticks run so far (0: no snapshot yet).
    pub fn ticks(&self) -> u64 {
        lock(&self.shared.state).status.ticks
    }

    /// When the actor's first tick ran (unix ms; 0 before it).
    pub fn started_at(&self) -> i64 {
        let st = lock(&self.shared.state);
        if st.status.ticks == 0 {
            0
        } else {
            st.status.started_at
        }
    }

    /// The enricher the actor joins with.
    pub fn enrich(&self) -> Arc<dyn Enrich> {
        self.shared.enrich.clone()
    }

    /// The last DNS name that answered with `ip`.
    pub fn dns_name(&self, ip: &IpAddr) -> Option<String> {
        lock(&self.shared.state).dns_map.name(ip).map(str::to_owned)
    }

    /// Run `f` on the store (`None` when it could not be opened).
    pub fn with_store<T>(&self, f: impl FnOnce(&Store) -> T) -> Option<T> {
        lock(&self.shared.store).as_ref().map(f)
    }

    /// Status for `net_status`.
    pub fn status(&self) -> NetStatus {
        let mut s = lock(&self.shared.state).status.clone();
        s.history_since = self.with_store(history_since).flatten();
        s
    }

    /// Top talkers over the last `window_ms` grouped by `group`: windows up to 10 minutes from the 1 s buckets,
    /// longer ones from the stored minutes plus the buckets not flushed yet.
    pub fn usage(
        &self,
        window_ms: i64,
        group: UsageGroup,
        direction: Direction,
        top: usize,
    ) -> UsageReport {
        self.usage_at(now_ms(), window_ms, group, direction, top)
    }

    /// [`NetmonHandle::usage`] as of `now`.
    pub fn usage_at(
        &self,
        now: i64,
        window_ms: i64,
        group: UsageGroup,
        direction: Direction,
        top: usize,
    ) -> UsageReport {
        let kind = report::group_kind(group);
        let start = now - window_ms;
        let (mut samples, flushed_until, started_at) = {
            let st = lock(&self.shared.state);
            let from = if window_ms <= MEM_SPAN_MS {
                start
            } else {
                st.flushed_until.max(start)
            };
            (
                mem_samples(&st, from, group, self.shared.enrich.as_ref()),
                st.flushed_until,
                st.status.started_at,
            )
        };
        let mut history = Some(started_at);
        let resolution_ms = if window_ms <= MEM_SPAN_MS {
            1_000
        } else {
            if let Some(Ok(rows)) = self.with_store(|s| s.rollups(kind, start, flushed_until)) {
                samples.extend(rows.into_iter().map(|r| report::Sample {
                    ts: r.ts,
                    key: r.key,
                    bytes_in: r.bytes_in,
                    bytes_out: r.bytes_out,
                }));
            }
            if let Some(Some(h)) = self.with_store(history_since) {
                history = Some(h.min(started_at));
            }
            60_000
        };
        let covered = history.map(|h| (now - h).clamp(0, window_ms)).unwrap_or(0);
        report::usage(
            report::UsageQuery {
                now,
                window_ms,
                covered_ms: covered,
                resolution_ms,
                group,
                direction,
                top,
            },
            &samples,
        )
    }

    /// DNS events and findings of the last `window_ms` that pass `filter`, newest first.
    pub fn dns(&self, window_ms: i64, filter: &DnsFilter) -> (Vec<DnsEvent>, Vec<Finding>) {
        let since = now_ms() - window_ms;
        let st = lock(&self.shared.state);
        let events = st
            .dns
            .iter()
            .rev()
            .filter(|e| e.ts >= since && filter.event(e))
            .cloned()
            .collect();
        let findings = st
            .findings
            .iter()
            .rev()
            .filter(|f| f.last_seen >= since && filter.finding(f))
            .cloned()
            .collect();
        (events, findings)
    }

    /// Things of `kind` first seen at or after `since` (oldest first, at most `limit`).
    pub fn new_since(
        &self,
        since: i64,
        kind: NewKind,
        limit: usize,
    ) -> anyhow::Result<Vec<NewThing>> {
        self.with_store(|s| new_since(s, self.shared.enrich.as_ref(), since, kind, limit))
            .unwrap_or_else(|| anyhow::bail!("the netmon store is not available"))
    }
}

/// When stored history starts: the oldest rollup minute or seen entry.
pub fn history_since(s: &Store) -> Option<i64> {
    let a = s.first_rollup().ok().flatten();
    let b = s.seen_since().ok().flatten();
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// The [`SeenKind`] behind a `net_new` kind.
pub fn seen_kind(k: NewKind) -> SeenKind {
    match k {
        NewKind::Destinations => SeenKind::Ip,
        NewKind::Domains => SeenKind::Domain,
        NewKind::Processes => SeenKind::Process,
        NewKind::Countries => SeenKind::Country,
        NewKind::Asns => SeenKind::Asn,
    }
}

/// `net_new` from a store (works without a running actor): seen rows plus bytes and list hits.
pub fn new_since(
    s: &Store,
    enrich: &dyn Enrich,
    since: i64,
    kind: NewKind,
    limit: usize,
) -> anyhow::Result<Vec<NewThing>> {
    let sk = seen_kind(kind);
    let rows = s.new_since(sk, since, limit)?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let (bytes_in, bytes_out) =
            s.bytes_of(sk.as_str(), &r.key, window::minute(r.first_seen))?;
        let list_hits = match sk {
            SeenKind::Ip => r
                .key
                .parse()
                .map(|ip| enrich.enrich(ip).list_hits)
                .unwrap_or_default(),
            SeenKind::Domain => enrich.lookup_domain(&r.key),
            _ => Vec::new(),
        };
        out.push(NewThing {
            kind: sk.as_str().to_owned(),
            key: r.key,
            first_seen: r.first_seen,
            last_seen: r.last_seen,
            first_process: r.first_process,
            bytes_in,
            bytes_out,
            list_hits,
        });
    }
    Ok(out)
}

/// Samples of the 1 s buckets from `from` on, grouped by `group`.
fn mem_samples(
    st: &State,
    from: i64,
    group: UsageGroup,
    enrich: &dyn Enrich,
) -> Vec<report::Sample> {
    let mut joined: HashMap<Endpoint, String> = HashMap::new();
    let mut out = Vec::new();
    for b in st.windows.since(from) {
        let mut per: HashMap<String, (u64, u64)> = HashMap::new();
        for (k, (i, o)) in &b.bytes {
            let key = match (k, group) {
                (Key::Process(p), UsageGroup::Process) => p.clone(),
                (Key::Iface(n), UsageGroup::Interface) => n.clone(),
                (Key::Remote(ep), g)
                    if !matches!(g, UsageGroup::Process | UsageGroup::Interface) =>
                {
                    joined
                        .entry(ep.clone())
                        .or_insert_with(|| {
                            let j = join::join(ep, &st.dns_map, enrich);
                            match g {
                                UsageGroup::Host => j.host,
                                UsageGroup::Domain => j.domain,
                                UsageGroup::Country => j.country,
                                UsageGroup::Asn => j.asn,
                                _ => j.service,
                            }
                        })
                        .clone()
                }
                _ => continue,
            };
            let e = per.entry(key).or_default();
            e.0 += i;
            e.1 += o;
        }
        out.extend(per.into_iter().map(|(key, (i, o))| report::Sample {
            ts: b.ts,
            key,
            bytes_in: i,
            bytes_out: o,
        }));
    }
    out
}

/// Stops the actor thread when told to; dropping it leaves the thread running for the process lifetime.
pub struct ActorHandle {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    handle: NetmonHandle,
}

impl ActorHandle {
    /// The read handle of the running actor.
    pub fn handle(&self) -> NetmonHandle {
        self.handle.clone()
    }

    /// Stop the thread and wait for its current tick to end.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            j.thread().unpark();
            let _ = j.join();
        }
    }
}

#[cfg(test)]
mod tests;
