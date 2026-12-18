//! "Anything fishy with my DNS?": DGA-looking names, NXDOMAIN bursts, tunnelling, query-rate spikes, newly seen
//! domains, resolver bypass (plain DNS to a resolver the OS does not use, DoH endpoints), known-bad domains and
//! answers, rebinding and fast flux (Part B §2.5), each producing a [`Finding`].
//!
//! [`Analyzer`] is fed one [`DnsEvent`] at a time (with the latest socket table) and keeps sliding windows per
//! process, per parent domain and per name, keyed on event time so replaying `log show` history gives the same
//! findings as the live stream. Findings are deduplicated by id (`<kind>:<subject>`): a repeat only moves
//! `last_seen` and adds evidence; [`Analyzer::ingest`] returns a finding when it is new or its severity rose.
//!
//! Names may be hidden (macOS hashes them): then only the checks that work on a stable per-name key run —
//! per-process NXDOMAIN bursts, query-rate and unique-name spikes, and DoH endpoints matched by name hash
//! ([`super::macos::fnv1a_name`]) — and the rest is reported as a blind spot by the source.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::sync::Arc;

use super::DomainHistory;
use super::psl::{has_public_suffix, registrable_domain, registrable_label};
use crate::enrich::Enrich;
use crate::types::{AddrScope, DnsEvent, Finding, ListHit, Proto, Severity, SocketRow};

/// Window of the NXDOMAIN burst count.
pub const NX_WINDOW_MS: i64 = 60_000;
/// Distinct NXDOMAIN names from one process in [`NX_WINDOW_MS`] for a medium finding (Part B: ≥ 20 in 60 s).
pub const NX_BURST_MEDIUM: usize = 20;
/// Distinct NXDOMAIN names from one process in [`NX_WINDOW_MS`] for a high finding.
pub const NX_BURST_HIGH: usize = 50;
/// Window of the NXDOMAIN ratio, the unique-name and DGA burst counts.
pub const WINDOW_5M_MS: i64 = 5 * 60_000;
/// Distinct names a process must ask in [`WINDOW_5M_MS`] before its NXDOMAIN ratio counts (Part B: ≥ 30).
pub const NX_RATIO_MIN_NAMES: usize = 30;
/// Share of a process's distinct names that are NXDOMAIN for a medium finding (Part B: ≥ 50 %).
pub const NX_RATIO: f64 = 0.5;

/// Shortest registrable label scored for DGA (Part B: ≥ 10 chars).
pub const DGA_MIN_LEN: usize = 10;
/// Shannon entropy (bits/char) a DGA-looking label reaches (Part B: ≥ 3.5), lowered to 90 % of `log2(len)` for
/// labels too short to reach it.
pub const DGA_MIN_ENTROPY: f64 = 3.5;
/// Largest share of a label's letter bigrams that are common English/tech bigrams for it to look generated.
pub const DGA_MAX_COMMON_BIGRAMS: f64 = 0.3;
/// Consonant run that, with [`DGA_MIN_DIGIT_RATIO`], marks a label as generated (Part B: ≥ 5).
pub const DGA_CONSONANT_RUN: usize = 5;
/// Digit share that, with [`DGA_CONSONANT_RUN`], marks a label as generated (Part B: ≥ 0.3).
pub const DGA_MIN_DIGIT_RATIO: f64 = 0.3;
/// Distinct DGA-looking registrable domains from one process in [`WINDOW_5M_MS`] for a high finding.
pub const DGA_BURST: usize = 5;

/// A label this long is a tunnelling sign (Part B: ≥ 52).
pub const TUNNEL_LABEL_LEN: usize = 52;
/// A name this long is a tunnelling sign (Part B: ≥ 180).
pub const TUNNEL_NAME_LEN: usize = 180;
/// More unique subdomains than this under one parent in [`WINDOW_5M_MS`] is a tunnelling sign (Part B: > 50).
pub const TUNNEL_UNIQUE_SUBDOMAINS: usize = 50;
/// TXT/NULL share of a parent's queries that is a tunnelling sign (Part B: > 30 %).
pub const TUNNEL_TXT_SHARE: f64 = 0.3;
/// Queries of a parent before its TXT/NULL share counts.
pub const TUNNEL_TXT_MIN_QUERIES: usize = 20;
/// Name bytes under one parent in [`WINDOW_5M_MS`] that is a tunnelling sign ("high query bytes").
pub const TUNNEL_BYTES_5M: usize = 8 * 1024;

/// Queries from one process in a minute for a query-rate spike.
pub const SPIKE_QUERIES_PER_MIN: usize = 600;
/// Distinct names (or name hashes) from one process in [`WINDOW_5M_MS`] for a unique-name spike.
pub const SPIKE_UNIQUE_NAMES_5M: usize = 300;

/// Window of the fast-flux check.
pub const FLUX_WINDOW_MS: i64 = 3_600_000;
/// Distinct A records of one name in [`FLUX_WINDOW_MS`] (Part B: ≥ 5).
pub const FLUX_MIN_ADDRS: usize = 5;
/// Largest TTL that counts toward fast flux (Part B: ≤ 300 s).
pub const FLUX_MAX_TTL: u32 = 300;
/// Distinct ASNs among those addresses (Part B: ≥ 3).
pub const FLUX_MIN_ASNS: usize = 3;

/// Evidence lines kept per finding.
pub const MAX_EVIDENCE: usize = 12;
/// Most processes, parents and names tracked at once (oldest dropped first).
pub const MAX_TRACKED: usize = 20_000;
/// Most findings kept in memory (oldest dropped first; core's store keeps the full record).
pub const MAX_FINDINGS: usize = 10_000;

/// Id of the DoH resolver list (dibdot/DoH-IP-blocklists: domains and addresses).
pub const DOH_LIST: &str = crate::enrich::lists::DOH_LIST_ID;

/// Well-known public DoH endpoints. Names are also checked against the [`DOH_LIST`] (`Enrich::lookup_domain`); this
/// built-in set covers hashed names (the list cannot be searched by hash) and machines without the list.
pub const DOH_HOSTS: &[&str] = &[
    "dns.google",
    "dns.google.com",
    "dns64.dns.google",
    "cloudflare-dns.com",
    "mozilla.cloudflare-dns.com",
    "chrome.cloudflare-dns.com",
    "1dot1dot1dot1.cloudflare-dns.com",
    "one.one.one.one",
    "security.cloudflare-dns.com",
    "family.cloudflare-dns.com",
    "dns.quad9.net",
    "dns9.quad9.net",
    "dns10.quad9.net",
    "dns11.quad9.net",
    "doh.opendns.com",
    "doh.familyshield.opendns.com",
    "dns.nextdns.io",
    "doh.cleanbrowsing.org",
    "dns.adguard.com",
    "dns.adguard-dns.com",
    "unfiltered.adguard-dns.com",
    "doh.mullvad.net",
    "dns.mullvad.net",
    "doh.dns.sb",
    "dns.alidns.com",
    "doh.pub",
    "dns.controld.com",
    "freedns.controld.com",
    "doh.libredns.gr",
    "dns0.eu",
    "ordns.he.net",
    "doh.xfinity.com",
    "dns.twnic.tw",
];

/// Process names (lower-case prefixes; macOS cuts names to 15 bytes) allowed to use DoH without a finding.
pub const BROWSERS: &[&str] = &[
    "firefox",
    "google chrome",
    "chrome",
    "chromium",
    "safari",
    "com.apple.webkit",
    "brave",
    "microsoft edge",
    "msedge",
    "arc",
    "vivaldi",
    "opera",
    "orion",
    "librewolf",
    "waterfox",
    "zen",
];

/// The OS resolvers themselves (their traffic to upstreams is not a bypass).
pub const RESOLVER_PROCESSES: &[&str] = &[
    "mdnsresponder",
    "systemd-resolved",
    "systemd-resolve",
    "dnsmasq",
    "unbound",
    "named",
    "svchost.exe",
    "dnscache",
];

/// Suffixes that are never public, whatever the PSL wildcard says.
const LOCAL_SUFFIXES: &[&str] = &[
    "local",
    "lan",
    "home",
    "internal",
    "home.arpa",
    "localhost",
    "corp",
    "intranet",
    "private",
    "test",
    "invalid",
    // Windows Internet Connection Sharing / Hyper-V / WSL host names (`<host>.mshome.net` → the virtual switch).
    "mshome.net",
];

/// CDN parents whose generated-looking labels are normal.
const DGA_SUPPRESS: &[&str] = &[
    "cloudfront.net",
    "akamaiedge.net",
    "akamaihd.net",
    "akamaized.net",
    "edgekey.net",
    "azureedge.net",
    "azurefd.net",
    "fastly.net",
    "fastlylb.net",
    "amazonaws.com",
    "googleusercontent.com",
    "googlevideo.com",
    "gvt1.com",
    "cdn77.org",
    "b-cdn.net",
    "trafficmanager.net",
    "cloudapp.net",
    "in-addr.arpa",
    "ip6.arpa",
];

/// Common English and tech-word letter bigrams (what real names are made of; generated names rarely hit them).
const COMMON_BIGRAMS: &[&str] = &[
    "th", "he", "in", "er", "an", "re", "on", "at", "en", "nd", "ti", "es", "or", "te", "of", "ed",
    "is", "it", "al", "ar", "st", "to", "nt", "ng", "se", "ha", "as", "ou", "io", "le", "ve", "co",
    "me", "de", "hi", "ri", "ro", "ic", "ne", "ea", "ra", "ce", "li", "ch", "ll", "be", "ma", "si",
    "om", "ur", "ca", "el", "ta", "la", "ns", "ge", "ly", "ei", "os", "no", "pe", "do", "su", "pa",
    "ec", "ac", "ot", "di", "ol", "tr", "sh", "ad", "us", "il", "ap", "pp", "ie", "ud", "lo", "oo",
    "og", "gl", "ob", "ub", "am", "ex", "et", "ts", "ck", "ok", "bo", "ai", "ay", "ia", "na", "ni",
    "mo", "mi", "ki", "ke", "po", "pi", "pl", "pr", "ss", "ee", "ft", "fi", "fo", "fa", "ga", "go",
    "gi", "id", "im", "ip", "iv", "ow", "wa", "we", "wi", "wo", "ww", "ys", "yo", "zo", "ab", "ag",
    "ak", "av", "aw", "ba", "bi", "bu", "cl", "cr", "cu", "da", "dr", "du", "ef", "em", "ep", "ev",
    "fl", "fr", "gr", "gu", "ho", "hu", "ir", "ja", "ju", "ka", "ld", "lu", "mp", "mu", "nc", "nk",
    "ny", "oc", "od", "oi", "ol", "op", "oa", "ph", "pu", "qu", "rd", "rk", "rm", "rn", "rs", "rt",
    "ru", "ry", "sa", "sc", "sk", "sl", "sm", "sn", "so", "sp", "ty", "ua", "ue", "ui", "um", "un",
    "up", "ut", "va", "vi", "vo", "wh", "xp", "ye", "ze",
];

/// Shannon entropy of `s` in bits per char.
pub fn entropy(s: &str) -> f64 {
    let n = s.chars().count();
    if n == 0 {
        return 0.0;
    }
    let mut counts: HashMap<char, usize> = HashMap::new();
    for c in s.chars() {
        *counts.entry(c).or_default() += 1;
    }
    counts
        .values()
        .map(|&c| {
            let p = c as f64 / n as f64;
            -p * p.log2()
        })
        .sum()
}

/// Share of `label`'s letter bigrams that are in the common set. A label without letter bigrams scores 0.0 when
/// it still has at least 4 letters (letters and digits interleaved, `x7k2q9z4`) and 1.0 otherwise (numbers).
pub fn common_bigram_share(label: &str) -> f64 {
    let b: Vec<char> = label.chars().collect();
    let pairs: Vec<String> = b
        .windows(2)
        .filter(|w| w[0].is_ascii_alphabetic() && w[1].is_ascii_alphabetic())
        .map(|w| w.iter().collect())
        .collect();
    if pairs.is_empty() {
        let letters = b.iter().filter(|c| c.is_ascii_alphabetic()).count();
        return if letters >= 4 { 0.0 } else { 1.0 };
    }
    pairs
        .iter()
        .filter(|p| COMMON_BIGRAMS.contains(&p.as_str()))
        .count() as f64
        / pairs.len() as f64
}

fn longest_consonant_run(label: &str) -> usize {
    let (mut best, mut run) = (0, 0);
    for c in label.chars() {
        if c.is_ascii_alphabetic() && !"aeiouy".contains(c) {
            run += 1;
            best = best.max(run);
        } else {
            run = 0;
        }
    }
    best
}

/// Why `name`'s registrable label looks machine-generated, or `None`.
pub fn dga_reason(name: &str) -> Option<String> {
    let reg = registrable_domain(name);
    if DGA_SUPPRESS
        .iter()
        .any(|s| reg == *s || reg.ends_with(&format!(".{s}")))
        || is_local(name)
    {
        return None;
    }
    let label = registrable_label(name);
    if label.starts_with("xn--") {
        return None;
    }
    let n = label.chars().count();
    let digits = label.chars().filter(char::is_ascii_digit).count() as f64 / n.max(1) as f64;
    let run = longest_consonant_run(&label);
    if run >= DGA_CONSONANT_RUN && digits >= DGA_MIN_DIGIT_RATIO && n >= 8 {
        return Some(format!(
            "label '{label}' has a {run}-consonant run and {:.0}% digits (≥ {DGA_CONSONANT_RUN} and ≥ {:.0}%)",
            digits * 100.0,
            DGA_MIN_DIGIT_RATIO * 100.0
        ));
    }
    if n < DGA_MIN_LEN {
        return None;
    }
    let h = entropy(&label);
    let need = DGA_MIN_ENTROPY.min(0.9 * (n as f64).log2());
    let common = common_bigram_share(&label);
    (h >= need && common < DGA_MAX_COMMON_BIGRAMS).then(|| {
        format!(
            "label '{label}' ({n} chars) has entropy {h:.2} bits/char (≥ {need:.2}) and only {:.0}% common bigrams (< {:.0}%)",
            common * 100.0,
            DGA_MAX_COMMON_BIGRAMS * 100.0
        )
    })
}

/// Whether process `name` is this program (`exe`): equal, or `name` is the OS's 15-character cut of it.
fn is_self_name(name: &str, exe: &str) -> bool {
    !exe.is_empty() && (name == exe || (name.len() >= 15 && exe.starts_with(name)))
}

fn is_local(name: &str) -> bool {
    let n = name.trim_end_matches('.').to_ascii_lowercase();
    !n.contains('.')
        || LOCAL_SUFFIXES
            .iter()
            .any(|s| n == *s || n.ends_with(&format!(".{s}")))
}

/// Whether `process` is a browser (allowed to use DoH).
pub fn is_browser(process: &str) -> bool {
    let p = process.trim().to_ascii_lowercase();
    BROWSERS.iter().any(|b| {
        p == *b
            || p.starts_with(&format!("{b} "))
            || p.starts_with(&format!("{b}."))
            || p.starts_with(&format!("{b}-"))
    }) || p.starts_with("google chrome")
        || p.starts_with("microsoft edge")
}

fn is_resolver_process(process: &str) -> bool {
    let p = process.trim().to_ascii_lowercase();
    RESOLVER_PROCESSES.contains(&p.as_str())
}

/// Most entries a per-process window keeps (far above the spike thresholds): a query flood costs bounded
/// memory, and every per-query statistic below is O(log n) or bounded.
pub const MAX_WINDOW_ENTRIES: usize = 5_000;
/// Most queries a parent domain's tunnel window keeps.
pub const MAX_PARENT_ENTRIES: usize = 1_000;

#[derive(Default)]
struct ProcWin {
    /// (ts, name key) of every query, oldest first.
    queries: VecDeque<(i64, String)>,
    /// How often each name key is in `queries` (its length is the distinct-name count).
    names: HashMap<String, usize>,
    /// (ts, name key) of NXDOMAIN answers.
    nx: VecDeque<(i64, String)>,
    /// (ts, registrable) of DGA-looking names.
    dga: VecDeque<(i64, String)>,
}

impl ProcWin {
    fn push_query(&mut self, ts: i64, key: String) {
        *self.names.entry(key.clone()).or_default() += 1;
        self.queries.push_back((ts, key));
        while self.queries.len() > MAX_WINDOW_ENTRIES {
            self.pop_query();
        }
    }

    fn pop_query(&mut self) {
        if let Some((_, k)) = self.queries.pop_front()
            && let Some(n) = self.names.get_mut(&k)
        {
            *n -= 1;
            if *n == 0 {
                self.names.remove(&k);
            }
        }
    }

    /// Drop everything older than `from`.
    fn prune(&mut self, from: i64) {
        while self.queries.front().is_some_and(|(t, _)| *t < from) {
            self.pop_query();
        }
        prune(&mut self.nx, from);
        prune(&mut self.dga, from);
    }

    /// Queries at or after `from` (the window is in arrival order, which is time order per source).
    fn queries_since(&self, from: i64) -> usize {
        self.queries.len() - self.queries.partition_point(|(t, _)| *t < from)
    }
}

#[derive(Default)]
struct ParentWin {
    /// (ts, subdomain, qtype is TXT/NULL, name bytes).
    q: VecDeque<(i64, String, bool, usize)>,
}

fn prune<T>(q: &mut VecDeque<(i64, T)>, from: i64) {
    while q.front().is_some_and(|(t, _)| *t < from) {
        q.pop_front();
    }
}

fn distinct<'a, T: std::hash::Hash + Eq + 'a>(it: impl Iterator<Item = &'a T>) -> usize {
    it.collect::<HashSet<_>>().len()
}

/// Ready-to-use in-memory [`DomainHistory`] (tests, one-shot tool calls).
#[derive(Debug, Default)]
pub struct MemoryHistory {
    seen: std::sync::Mutex<HashMap<String, i64>>,
}

impl DomainHistory for MemoryHistory {
    fn first_seen(&self, registrable: &str) -> Option<i64> {
        self.seen.lock().ok()?.get(registrable).copied()
    }

    fn record(&self, registrable: &str, ts: i64) {
        if let Ok(mut m) = self.seen.lock() {
            let e = m.entry(registrable.to_owned()).or_insert(ts);
            *e = (*e).min(ts);
        }
    }
}

/// The DNS heuristics engine.
pub struct Analyzer {
    history: Arc<dyn DomainHistory>,
    enrich: Arc<dyn Enrich>,
    resolvers: HashSet<IpAddr>,
    learning_until: i64,
    doh_hashes: HashMap<String, &'static str>,
    findings: HashMap<String, Finding>,
    order: VecDeque<String>,
    procs: HashMap<String, ProcWin>,
    parents: HashMap<String, ParentWin>,
    flux: HashMap<String, VecDeque<(i64, IpAddr)>>,
    checked_sockets: HashSet<(String, std::net::SocketAddr)>,
    /// This process and its executable name: their own (reverse) lookups are not judged.
    self_pid: u32,
    self_name: String,
}

impl Analyzer {
    /// An analyzer over the seen-domain `history` and the `enrich` lookups (threat and DoH lists, ASNs).
    pub fn new(history: Arc<dyn DomainHistory>, enrich: Arc<dyn Enrich>) -> Self {
        Self {
            history,
            enrich,
            resolvers: HashSet::new(),
            learning_until: i64::MIN,
            doh_hashes: DOH_HOSTS
                .iter()
                .map(|h| (super::macos::fnv1a_name(h), *h))
                .collect(),
            findings: HashMap::new(),
            order: VecDeque::new(),
            procs: HashMap::new(),
            parents: HashMap::new(),
            flux: HashMap::new(),
            checked_sockets: HashSet::new(),
            self_pid: std::process::id(),
            self_name: std::env::current_exe()
                .ok()
                .and_then(|p| p.file_stem().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_default(),
        }
    }

    /// The resolvers the OS is configured to use (plain DNS to anything else is a bypass).
    pub fn set_resolvers(&mut self, resolvers: impl IntoIterator<Item = IpAddr>) {
        self.resolvers = resolvers.into_iter().collect();
    }

    /// No "newly seen" findings for events before `ts` (while the seen-set is still learning, or when the
    /// history is empty because nothing recorded it — e.g. a one-shot call).
    pub fn learning_until(&mut self, ts: i64) {
        self.learning_until = ts;
    }

    /// Every finding so far, oldest first, with its latest `last_seen` and evidence.
    pub fn findings(&self) -> Vec<Finding> {
        self.order
            .iter()
            .filter_map(|id| self.findings.get(id).cloned())
            .collect()
    }

    /// Look at one event (and the current socket table); new or escalated findings come back.
    pub fn ingest(&mut self, ev: &DnsEvent, sockets: &[SocketRow]) -> Vec<Finding> {
        let mut out = self.check_sockets(sockets, ev.ts);
        // This program's own lookups (this process, or an earlier run of it in the OS history) are the monitor's
        // reverse DNS of the addresses it observes, many answering NXDOMAIN: not evidence about the traffic.
        if ev
            .proc_
            .as_ref()
            .is_some_and(|p| p.pid == self.self_pid || is_self_name(&p.name, &self.self_name))
        {
            return out;
        }
        let ts = ev.ts;
        let process = ev.proc_.as_ref().map(|p| p.name.clone());
        let who = process
            .clone()
            .unwrap_or_else(|| "an unknown process".to_owned());
        let pkey = process.clone().unwrap_or_else(|| "?".to_owned());
        let name = ev
            .name
            .as_deref()
            .map(|n| n.trim_end_matches('.').to_ascii_lowercase());
        let Some(key) = name.clone().or_else(|| ev.name_hash.clone()) else {
            return out;
        };
        let shown = name.clone().unwrap_or_else(|| format!("hash {key}"));
        let nx = ev.rcode.as_deref() == Some("nxdomain");

        // Per-process windows: rate, unique names, NXDOMAIN.
        if self.procs.len() >= MAX_TRACKED && !self.procs.contains_key(&pkey) {
            self.procs.clear();
        }
        let w = self.procs.entry(pkey.clone()).or_default();
        w.push_query(ts, key.clone());
        if nx {
            w.nx.push_back((ts, key.clone()));
            if w.nx.len() > MAX_WINDOW_ENTRIES {
                w.nx.pop_front();
            }
        }
        w.prune(ts - WINDOW_5M_MS);
        let per_min = w.queries_since(ts - 60_000);
        let unique_5m = w.names.len();
        // NXDOMAIN statistics only move on an NXDOMAIN answer.
        let (nx_1m, nx_5m) = if nx {
            let nx_1m = distinct(
                w.nx.iter()
                    .filter(|(t, _)| *t >= ts - NX_WINDOW_MS)
                    .map(|(_, k)| k),
            );
            (nx_1m, distinct(w.nx.iter().map(|(_, k)| k)))
        } else {
            (0, 0)
        };
        let first_nx = w.nx.front().map_or(ts, |(t, _)| *t);
        let first_q = w.queries.front().map_or(ts, |(t, _)| *t);

        if nx && nx_1m >= NX_BURST_MEDIUM {
            let sev = if nx_1m >= NX_BURST_HIGH {
                Severity::High
            } else {
                Severity::Medium
            };
            let reason = format!(
                "{who} got NXDOMAIN for {nx_1m} different names within a minute (≥ {NX_BURST_MEDIUM}), the pattern of \
                 malware trying generated domains"
            );
            out.extend(self.upsert(
                "nxdomain_burst",
                &pkey,
                sev,
                reason,
                format!("NXDOMAIN {shown}"),
                first_nx,
                ts,
                process.clone(),
                None,
            ));
        } else if nx
            && unique_5m >= NX_RATIO_MIN_NAMES
            && nx_5m as f64 / unique_5m as f64 >= NX_RATIO
        {
            let reason = format!(
                "{nx_5m} of the {unique_5m} different names {who} asked for in 5 minutes do not exist (≥ {:.0}%)",
                NX_RATIO * 100.0
            );
            out.extend(self.upsert(
                "nxdomain_burst",
                &pkey,
                Severity::Medium,
                reason,
                format!("NXDOMAIN {shown}"),
                first_nx,
                ts,
                process.clone(),
                None,
            ));
        }
        if per_min >= SPIKE_QUERIES_PER_MIN || unique_5m >= SPIKE_UNIQUE_NAMES_5M {
            let reason = format!(
                "{who} made {per_min} DNS queries in a minute and asked for {unique_5m} different names in 5 minutes \
                 (≥ {SPIKE_QUERIES_PER_MIN}/min or ≥ {SPIKE_UNIQUE_NAMES_5M} names)"
            );
            out.extend(self.upsert(
                "query_spike",
                &pkey,
                Severity::Low,
                reason,
                shown.clone(),
                first_q,
                ts,
                process.clone(),
                None,
            ));
        }

        // DoH endpoint asked for by name or by name hash.
        let doh_host = match &name {
            Some(n) => DOH_HOSTS
                .contains(&n.as_str())
                .then(|| n.clone())
                .or_else(|| {
                    self.enrich
                        .lookup_domain(n)
                        .iter()
                        .any(|h| h.list == DOH_LIST)
                        .then(|| n.clone())
                }),
            None => ev
                .name_hash
                .as_ref()
                .and_then(|h| self.doh_hashes.get(h))
                .map(|h| (*h).to_owned()),
        };
        if let Some(host) = doh_host
            && !process.as_deref().is_some_and(is_resolver_process)
        {
            let browser = process.as_deref().is_some_and(is_browser);
            let (sev, reason) = if browser {
                (
                    Severity::Info,
                    format!(
                        "{who} looked up the public DNS-over-HTTPS server {host}: the browser may resolve names itself, out of the OS resolver's sight"
                    ),
                )
            } else {
                (
                    Severity::Medium,
                    format!(
                        "{who}, which is not a browser, looked up the public DNS-over-HTTPS server {host}: it may resolve names itself and bypass the OS resolver"
                    ),
                )
            };
            out.extend(self.upsert(
                "bypass",
                &format!("doh:{pkey}:{host}"),
                sev,
                reason,
                format!("lookup {host} ({})", ev.qtype.as_deref().unwrap_or("?")),
                ts,
                ts,
                process.clone(),
                Some(host.clone()),
            ));
        }

        let Some(name) = name else { return out };
        let reg = registrable_domain(&name);

        // Known-bad domain.
        let hits: Vec<ListHit> = self
            .enrich
            .lookup_domain(&name)
            .into_iter()
            .filter(|h| h.list != DOH_LIST)
            .collect();
        if let Some(h) = hits.first() {
            let reason = format!(
                "{name} is on the threat list {} (entry {}, licence {})",
                h.list, h.entry, h.licence
            );
            out.extend(self.upsert(
                "known_bad",
                &format!("{pkey}:{reg}"),
                Severity::High,
                reason,
                format!("{who} asked for {name}"),
                ts,
                ts,
                process.clone(),
                Some(name.clone()),
            ));
        }

        // DGA.
        if let Some(why) = dga_reason(&name) {
            let w = self.procs.entry(pkey.clone()).or_default();
            w.dga.push_back((ts, reg.clone()));
            if w.dga.len() > MAX_WINDOW_ENTRIES {
                w.dga.pop_front();
            }
            prune(&mut w.dga, ts - WINDOW_5M_MS);
            let n = distinct(w.dga.iter().map(|(_, r)| r));
            let first = w.dga.front().map_or(ts, |(t, _)| *t);
            if n >= DGA_BURST {
                let reason = format!(
                    "{who} asked for {n} machine-generated-looking domains within 5 minutes (≥ {DGA_BURST}), like a DGA bot looking for its server"
                );
                out.extend(self.upsert(
                    "dga",
                    &format!("burst:{pkey}"),
                    Severity::High,
                    reason,
                    format!("{name}: {why}"),
                    first,
                    ts,
                    process.clone(),
                    None,
                ));
            } else {
                let sev = if nx { Severity::Medium } else { Severity::Low };
                let reason = format!(
                    "{name} looks machine-generated: {why}{}",
                    if nx { ", and it does not exist" } else { "" }
                );
                out.extend(self.upsert(
                    "dga",
                    &format!("{pkey}:{reg}"),
                    sev,
                    reason,
                    format!("{who} asked for {name}"),
                    ts,
                    ts,
                    process.clone(),
                    Some(reg.clone()),
                ));
            }
        }

        // Tunnelling: one long name, or many unique subdomains / TXT / bytes under one parent.
        let longest = name.split('.').map(str::len).max().unwrap_or(0);
        if longest >= TUNNEL_LABEL_LEN || name.len() >= TUNNEL_NAME_LEN {
            let reason = format!(
                "{name} has a {longest}-char label and is {} chars long (≥ {TUNNEL_LABEL_LEN} or ≥ {TUNNEL_NAME_LEN}): data may be encoded in the name",
                name.len()
            );
            out.extend(self.upsert(
                "tunnel",
                &format!("long:{pkey}:{reg}"),
                Severity::Medium,
                reason,
                format!("{who} asked for {name}"),
                ts,
                ts,
                process.clone(),
                Some(reg.clone()),
            ));
        }
        if reg != name && !is_local(&name) {
            if self.parents.len() >= MAX_TRACKED && !self.parents.contains_key(&reg) {
                self.parents.clear();
            }
            let txt = matches!(ev.qtype.as_deref(), Some("TXT" | "NULL"));
            let pw = self.parents.entry(reg.clone()).or_default();
            pw.q.push_back((ts, name.clone(), txt, name.len()));
            // Bounded per-query work under a flood: a thousand names is far past every tunnel threshold.
            if pw.q.len() > MAX_PARENT_ENTRIES {
                pw.q.pop_front();
            }
            while pw.q.front().is_some_and(|(t, ..)| *t < ts - WINDOW_5M_MS) {
                pw.q.pop_front();
            }
            let subs = distinct(pw.q.iter().map(|(_, s, ..)| s));
            let total = pw.q.len();
            let txt_share =
                pw.q.iter().filter(|(_, _, t, _)| *t).count() as f64 / total.max(1) as f64;
            let bytes: usize = pw.q.iter().map(|(.., b)| *b).sum();
            let first = pw.q.front().map_or(ts, |(t, ..)| *t);
            let heavy_txt = total >= TUNNEL_TXT_MIN_QUERIES && txt_share > TUNNEL_TXT_SHARE;
            if subs > TUNNEL_UNIQUE_SUBDOMAINS {
                let extra = heavy_txt || bytes >= TUNNEL_BYTES_5M;
                let sev = if extra {
                    Severity::High
                } else {
                    Severity::Medium
                };
                let reason = format!(
                    "{subs} different subdomains of {reg} were asked for within 5 minutes (> {TUNNEL_UNIQUE_SUBDOMAINS}), {:.0}% TXT/NULL, {bytes} bytes of names: the pattern of a DNS tunnel",
                    txt_share * 100.0
                );
                out.extend(self.upsert(
                    "tunnel",
                    &format!("subs:{reg}"),
                    sev,
                    reason,
                    format!(
                        "{who} asked for {name} ({})",
                        ev.qtype.as_deref().unwrap_or("?")
                    ),
                    first,
                    ts,
                    process.clone(),
                    Some(reg.clone()),
                ));
            } else if heavy_txt {
                let reason = format!(
                    "{:.0}% of {total} queries under {reg} in 5 minutes are TXT/NULL (> {:.0}%): records that carry data in tunnels",
                    txt_share * 100.0,
                    TUNNEL_TXT_SHARE * 100.0
                );
                out.extend(self.upsert(
                    "tunnel",
                    &format!("txt:{reg}"),
                    Severity::Low,
                    reason,
                    format!(
                        "{who} asked for {name} ({})",
                        ev.qtype.as_deref().unwrap_or("?")
                    ),
                    first,
                    ts,
                    process.clone(),
                    Some(reg.clone()),
                ));
            }
        }

        // Newly seen registrable domain.
        if !is_local(&name) {
            if ts >= self.learning_until && self.history.first_seen(&reg).is_none() {
                let reason = format!("{reg} was never seen on this machine before");
                out.extend(self.upsert(
                    "newly_seen",
                    &reg,
                    Severity::Info,
                    reason,
                    format!("{who} asked for {name}"),
                    ts,
                    ts,
                    process.clone(),
                    Some(reg.clone()),
                ));
            }
            self.history.record(&reg, ts);
        }

        // Answers: rebinding, known-bad addresses, fast flux.
        let addrs: Vec<IpAddr> = ev.answers.iter().filter_map(|a| a.parse().ok()).collect();
        let public = has_public_suffix(&name) && !is_local(&name);
        for ip in &addrs {
            let scope = AddrScope::of(*ip);
            // Shared address space (100.64.0.0/10, CGNAT) counts as private in `AddrScope`, but it is what VPN
            // overlays and fake-IP proxies answer with, not a LAN device: no rebinding finding for it.
            let cgnat = matches!(ip, IpAddr::V4(v4) if v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64);
            if public
                && !cgnat
                && matches!(
                    scope,
                    AddrScope::Private | AddrScope::Loopback | AddrScope::LinkLocal
                )
            {
                let reason = format!(
                    "the public name {name} resolved to the {} address {ip}: DNS rebinding lets a web page reach devices on this network",
                    scope_word(scope)
                );
                out.extend(self.upsert(
                    "rebinding",
                    &format!("{name}:{ip}"),
                    Severity::Medium,
                    reason,
                    format!("{who}: {name} → {ip}"),
                    ts,
                    ts,
                    process.clone(),
                    Some(name.clone()),
                ));
            }
            let e = self.enrich.enrich(*ip);
            if let Some(h) = e.list_hits.iter().find(|h| h.list != DOH_LIST) {
                let reason = format!(
                    "{name} resolved to {ip}, which is on the threat list {} (entry {}, licence {})",
                    h.list, h.entry, h.licence
                );
                out.extend(self.upsert(
                    "known_bad",
                    &format!("ip:{ip}"),
                    Severity::High,
                    reason,
                    format!("{who}: {name} → {ip}"),
                    ts,
                    ts,
                    process.clone(),
                    Some(name.clone()),
                ));
            }
        }
        let v4: Vec<IpAddr> = addrs.iter().copied().filter(IpAddr::is_ipv4).collect();
        if !v4.is_empty() && ev.ttl.is_some_and(|t| t <= FLUX_MAX_TTL) {
            if self.flux.len() >= MAX_TRACKED && !self.flux.contains_key(&name) {
                self.flux.clear();
            }
            let f = self.flux.entry(name.clone()).or_default();
            f.extend(v4.iter().map(|ip| (ts, *ip)));
            prune(f, ts - FLUX_WINDOW_MS);
            let ips: HashSet<IpAddr> = f.iter().map(|(_, ip)| *ip).collect();
            let first = f.front().map_or(ts, |(t, _)| *t);
            if ips.len() >= FLUX_MIN_ADDRS {
                let asns: HashSet<u32> = ips
                    .iter()
                    .filter_map(|ip| self.enrich.enrich(*ip).asn)
                    .collect();
                if asns.len() >= FLUX_MIN_ASNS {
                    let mut list: Vec<String> = ips.iter().map(ToString::to_string).collect();
                    list.sort();
                    let reason = format!(
                        "{name} resolved to {} addresses in {} networks within an hour with TTLs ≤ {FLUX_MAX_TTL} s (≥ {FLUX_MIN_ADDRS} addresses, ≥ {FLUX_MIN_ASNS} ASNs): fast flux hides a server behind many machines",
                        ips.len(),
                        asns.len()
                    );
                    out.extend(self.upsert(
                        "fast_flux",
                        &name,
                        Severity::Medium,
                        reason,
                        list.join(", "),
                        first,
                        ts,
                        process.clone(),
                        Some(name.clone()),
                    ));
                }
            }
        }
        out
    }

    /// Check the socket table for plain DNS (53/853) to resolvers the OS does not use and connections to DoH
    /// list addresses; each socket is looked at once.
    pub fn check_sockets(&mut self, sockets: &[SocketRow], now: i64) -> Vec<Finding> {
        let mut out = Vec::new();
        for s in sockets {
            let Some(remote) = s.remote else { continue };
            if !matches!(s.proto, Proto::Tcp | Proto::Udp) {
                continue;
            }
            let process = s.proc_.as_ref().map(|p| p.name.clone());
            let pkey = process.clone().unwrap_or_else(|| "?".to_owned());
            if self.checked_sockets.len() >= MAX_TRACKED {
                self.checked_sockets.clear();
            }
            if !self.checked_sockets.insert((pkey.clone(), remote)) {
                continue;
            }
            if process.as_deref().is_some_and(is_resolver_process) {
                continue;
            }
            let who = process
                .clone()
                .unwrap_or_else(|| "an unknown process".to_owned());
            let ip = remote.ip();
            let scope = AddrScope::of(ip);
            let port = remote.port();
            if (port == 53 || port == 853)
                && scope != AddrScope::Loopback
                && !self.resolvers.contains(&ip)
            {
                let kind = if port == 853 {
                    "DNS-over-TLS"
                } else {
                    "plain DNS"
                };
                let sev = if scope == AddrScope::Public {
                    Severity::Medium
                } else {
                    Severity::Low
                };
                let reason = format!(
                    "{who} talks {kind} straight to {ip}, which is not one of this machine's configured resolvers: its lookups bypass the OS resolver"
                );
                out.extend(self.upsert(
                    "bypass",
                    &format!("dns:{pkey}:{ip}"),
                    sev,
                    reason,
                    format!("{:?} {} → {remote}", s.proto, s.local),
                    now,
                    now,
                    process.clone(),
                    None,
                ));
            } else if port == 443 || port == 853 {
                let e = self.enrich.enrich(ip);
                if let Some(h) = e.list_hits.iter().find(|h| h.list == DOH_LIST) {
                    let browser = process.as_deref().is_some_and(is_browser);
                    let sev = if browser {
                        Severity::Info
                    } else {
                        Severity::Medium
                    };
                    let reason = if browser {
                        format!(
                            "{who} is connected to the public DNS-over-HTTPS server {ip} ({}): the browser resolves names itself",
                            h.list
                        )
                    } else {
                        format!(
                            "{who}, which is not a browser, is connected to the public DNS-over-HTTPS server {ip} ({}): its lookups bypass the OS resolver",
                            h.list
                        )
                    };
                    out.extend(self.upsert(
                        "bypass",
                        &format!("doh:{pkey}:{ip}"),
                        sev,
                        reason,
                        format!("{:?} {} → {remote}", s.proto, s.local),
                        now,
                        now,
                        process.clone(),
                        None,
                    ));
                }
            }
        }
        out
    }

    /// Drop window state older than an hour before `now_ms` (call every tick). Findings are produced by
    /// [`Analyzer::ingest`] as events arrive, so nothing new comes back here today.
    pub fn tick(&mut self, now_ms: i64) -> Vec<Finding> {
        let from = now_ms - FLUX_WINDOW_MS;
        self.procs.retain(|_, w| {
            w.prune(now_ms - WINDOW_5M_MS);
            !(w.queries.is_empty() && w.nx.is_empty() && w.dga.is_empty())
        });
        self.parents.retain(|_, p| {
            while p
                .q
                .front()
                .is_some_and(|(t, ..)| *t < now_ms - WINDOW_5M_MS)
            {
                p.q.pop_front();
            }
            !p.q.is_empty()
        });
        self.flux.retain(|_, f| {
            prune(f, from);
            !f.is_empty()
        });
        Vec::new()
    }

    #[allow(clippy::too_many_arguments)]
    fn upsert(
        &mut self,
        kind: &str,
        subject: &str,
        severity: Severity,
        reason: String,
        evidence: String,
        first: i64,
        ts: i64,
        process: Option<String>,
        domain: Option<String>,
    ) -> Option<Finding> {
        let id = format!("{kind}:{subject}");
        match self.findings.get_mut(&id) {
            Some(f) => {
                f.last_seen = f.last_seen.max(ts);
                f.first_seen = f.first_seen.min(first);
                if !f.evidence.contains(&evidence) && f.evidence.len() < MAX_EVIDENCE {
                    f.evidence.push(evidence);
                }
                if severity > f.severity {
                    f.severity = severity;
                    f.reason = reason;
                    return Some(f.clone());
                }
                if severity == f.severity {
                    f.reason = reason;
                }
                None
            }
            None => {
                let f = Finding {
                    id: id.clone(),
                    kind: kind.to_owned(),
                    severity,
                    reason,
                    evidence: vec![evidence],
                    first_seen: first,
                    last_seen: ts,
                    process,
                    domain,
                };
                if self.order.len() >= MAX_FINDINGS
                    && let Some(old) = self.order.pop_front()
                {
                    self.findings.remove(&old);
                }
                self.findings.insert(id.clone(), f.clone());
                self.order.push_back(id);
                Some(f)
            }
        }
    }
}

fn scope_word(s: AddrScope) -> &'static str {
    match s {
        AddrScope::Private => "private",
        AddrScope::Loopback => "loopback",
        AddrScope::LinkLocal => "link-local",
        AddrScope::Multicast => "multicast",
        AddrScope::Bogon => "reserved",
        AddrScope::Public => "public",
    }
}

#[cfg(test)]
mod tests;
