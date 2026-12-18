//! macOS DNS source: the mDNSResponder unified log (Part B §2.2) — live through a supervised
//! `log stream --style ndjson`, history through `log show --last <window>`. No privilege needed.
//!
//! What the log shows on a stock Mac (measured on 333, macOS 26, 2026-12-17; fixture
//! `tests/fixtures/dns/macos_mdns_sample.ndjson`):
//! - `[R<n>] DNSServiceQueryRecord START -- qname: <mask.hash: '…'>, qtype: A, …, client pid: <pid> (<name>),
//!   name hash: a870b410` — the `name hash` is FNV-1a 32 of the lower-cased wire-format name ([`fnv1a_name`]),
//!   unsalted, so names on known lists can be matched without the name ever appearing.
//! - `[R<n>] getaddrinfo start -- … hostname: <mask.hash: '…'>, …, client pid: <pid> (<name>)` and
//!   `[R<n>->Q<m>] getaddrinfo result -- …, name: BBxxxxxx, type: A, rdata: BBxxxxxx|<none>, expired: no` or
//!   `…, reason: nxdomain|no-data|query-suppressed` — names and answers are redacted to per-boot tokens.
//! - `[Q<m>] Received acceptable <n>-byte response from <IPv4:BB…> over UDP via en0/… -- …, flags: 0x8103
//!   (R/Query, RD, NXDomain), …` — the response code of a question; the resolver address is redacted.
//! - No TTLs anywhere.
//!
//! The parser keeps the request (`R`) → question (`Q`) map and emits one [`DnsEvent`] per request and query
//! type when the request stops. The private-data logging profile is never suggested (Part B §4.3): the packet
//! capture helper (phase 2) is the way to see names.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use crate::types::{DnsEvent, DnsTransport, ProcRef};

/// Source name in `sources`.
pub const SOURCE: &str = "mdns_log";

/// The `log` predicate. Measured on 333: request/result lines are subsystem `com.apple.mDNSResponder`, the
/// response lines (`Received acceptable …`, which carry the rcode) are subsystem `com.apple.mdns` category
/// `resolver`, so the predicate is on the process; it keeps ~6.6k of ~6.7k lines per busy 10 minutes and drops
/// cache and interface chatter. `log stream` at the default level sees all of them.
pub const LOG_PREDICATE: &str = r#"process == "mDNSResponder" AND (eventMessage CONTAINS "DNSServiceQueryRecord" OR eventMessage CONTAINS "getaddrinfo" OR eventMessage CONTAINS "Received acceptable" OR eventMessage CONTAINS "Question assigned")"#;

/// Longest history window `log show` is asked for.
pub const MAX_HISTORY: Duration = Duration::from_secs(24 * 3600);
/// Deadline of one `log show` run.
pub const HISTORY_DEADLINE: Duration = Duration::from_secs(90);
/// Requests still open after this long are dropped (their STOP line was never logged or fell outside the window).
pub const OPEN_REQUEST_TTL_MS: i64 = 5 * 60 * 1000;
/// Most requests tracked at once.
pub const MAX_OPEN_REQUESTS: usize = 20_000;

/// What the redaction hides (blind spots of this source).
pub fn blind_spots() -> Vec<String> {
    vec![
        "macOS redacts DNS names in the resolver log: names, answers and resolver addresses show only as stable \
         hashes or tokens, so DGA, tunnelling, rebinding, newly-seen-domain, known-bad-domain and fast-flux checks \
         cannot run on them; per-app query counts, NXDOMAIN bursts, query-rate spikes and DoH endpoints known by \
         name hash still work. The packet-capture helper (phase 2) restores names."
            .to_owned(),
        "the resolver log carries no TTLs".to_owned(),
        "queries an app sends straight to its own DNS server or over DoH skip mDNSResponder and are not in this \
         log; resolver bypass is judged from the socket table instead"
            .to_owned(),
    ]
}

/// FNV-1a 32 of the lower-cased DNS wire format of `name`, as mDNSResponder logs it in `name hash: %x`.
pub fn fnv1a_name(name: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    let mut eat = |b: u8| {
        h ^= u32::from(b.to_ascii_lowercase());
        h = h.wrapping_mul(0x0100_0193);
    };
    for label in name
        .trim_end_matches('.')
        .split('.')
        .filter(|l| !l.is_empty())
    {
        eat(label.len().min(63) as u8);
        label.bytes().for_each(&mut eat);
    }
    eat(0);
    format!("{h:x}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Api {
    QueryRecord,
    GetAddrInfo,
}

#[derive(Debug, Default)]
struct TypeResult {
    answers: Vec<String>,
    rcode: Option<String>,
    suppressed: bool,
}

#[derive(Debug)]
struct Request {
    ts: i64,
    api: Api,
    pid: u32,
    process: String,
    name_hash: String,
    qtype: Option<String>,
    results: BTreeMap<String, TypeResult>,
    questions: Vec<u32>,
    mdns: bool,
}

#[derive(Debug, Default, Clone)]
struct Response {
    rcode: Option<String>,
    resolver: Option<String>,
    transport: Option<DnsTransport>,
}

/// Turns mDNSResponder log messages into [`DnsEvent`]s (stateful: requests are matched to their results).
#[derive(Debug, Default)]
pub struct MdnsLogParser {
    open: HashMap<u32, Request>,
    responses: HashMap<u32, Response>,
    last_ts: i64,
}

impl MdnsLogParser {
    /// A parser with nothing open.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one `--style ndjson` line (non-JSON lines such as `log stream`'s header are ignored).
    pub fn feed_line(&mut self, line: &str) -> Vec<DnsEvent> {
        let line = line.trim();
        if !line.starts_with('{') {
            return Vec::new();
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            return Vec::new();
        };
        let (Some(msg), Some(ts)) = (
            v["eventMessage"].as_str(),
            v["timestamp"].as_str().and_then(parse_log_ts),
        ) else {
            return Vec::new();
        };
        self.feed_message(ts, msg)
    }

    /// Feed one message logged at `ts` (unix ms).
    pub fn feed_message(&mut self, ts: i64, msg: &str) -> Vec<DnsEvent> {
        self.last_ts = self.last_ts.max(ts);
        let Some((tag, body)) = split_tag(msg) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        match tag {
            Tag::R(r) if body.starts_with("DNSServiceQueryRecord START") => {
                if let (Some(hash), Some((pid, process))) =
                    (field(body, "name hash: "), client(body))
                {
                    self.open_request(
                        r,
                        Request {
                            ts,
                            api: Api::QueryRecord,
                            pid,
                            process,
                            name_hash: hash.to_owned(),
                            qtype: field(body, "qtype: ").map(str::to_owned),
                            results: BTreeMap::new(),
                            questions: Vec::new(),
                            mdns: false,
                        },
                    );
                }
            }
            Tag::R(r) if body.starts_with("getaddrinfo start") => {
                if let (Some(hash), Some((pid, process))) = (mask_hash(body), client(body)) {
                    self.open_request(
                        r,
                        Request {
                            ts,
                            api: Api::GetAddrInfo,
                            pid,
                            process,
                            name_hash: format!("m:{hash}"),
                            qtype: None,
                            results: BTreeMap::new(),
                            questions: Vec::new(),
                            mdns: false,
                        },
                    );
                }
            }
            Tag::R(r)
                if body.starts_with("DNSServiceQueryRecord STOP")
                    || body.starts_with("getaddrinfo stop") =>
            {
                if let Some(req) = self.open.remove(&r) {
                    out.extend(self.emit(req));
                }
            }
            Tag::RQ(r, q) => {
                let Some(req) = self.open.get_mut(&r) else {
                    return out;
                };
                match q {
                    Some(q) if !req.questions.contains(&q) => req.questions.push(q),
                    None => req.mdns = true,
                    _ => {}
                }
                if body.contains(" result -- ") {
                    let qtype = field(body, "type: ").unwrap_or("?").to_owned();
                    let rdata = after(body, "rdata: ")
                        .map(|r| r.split(", expired:").next().unwrap_or(r))
                        .map(|r| r.split(", reason:").next().unwrap_or(r));
                    let entry = req.results.entry(qtype).or_default();
                    match field(body, "reason: ") {
                        Some("nxdomain") => entry.rcode = Some("nxdomain".into()),
                        Some("no-data") => entry.rcode = Some("noerror".into()),
                        Some("query-suppressed") => entry.suppressed = true,
                        Some(other) => entry.rcode = Some(other.replace('-', "_")),
                        None => {}
                    }
                    if let Some(a) = rdata.and_then(answer)
                        && !entry.answers.contains(&a)
                    {
                        entry.answers.push(a);
                    }
                }
            }
            Tag::Q(q) if body.starts_with("Received acceptable") => {
                let resp = self.responses.entry(q).or_default();
                resp.rcode = flags_rcode(body);
                resp.resolver = after(body, "response from <")
                    .and_then(|s| s.split('>').next())
                    .map(redacted_addr);
                resp.transport = after(body, "> over ")
                    .and_then(|s| s.split(' ').next())
                    .map(transport);
            }
            _ => {}
        }
        self.evict(ts);
        out
    }

    /// Requests whose STOP has not been seen yet, emitted as they are (end of a `log show` window).
    pub fn flush(&mut self) -> Vec<DnsEvent> {
        let mut reqs: Vec<Request> = self.open.drain().map(|(_, r)| r).collect();
        reqs.sort_by_key(|r| r.ts);
        reqs.into_iter().flat_map(|r| self.emit(r)).collect()
    }

    fn open_request(&mut self, r: u32, req: Request) {
        if self.open.len() >= MAX_OPEN_REQUESTS
            && let Some(oldest) = self.open.iter().min_by_key(|(_, v)| v.ts).map(|(k, _)| *k)
        {
            self.open.remove(&oldest);
        }
        self.open.insert(r, req);
    }

    fn evict(&mut self, now: i64) {
        if self.open.len() < 256 && self.responses.len() < 4096 {
            return;
        }
        self.open.retain(|_, r| now - r.ts < OPEN_REQUEST_TTL_MS);
        let live: std::collections::HashSet<u32> = self
            .open
            .values()
            .flat_map(|r| r.questions.iter().copied())
            .collect();
        self.responses.retain(|q, _| live.contains(q));
    }

    fn emit(&mut self, req: Request) -> Vec<DnsEvent> {
        let resp = req
            .questions
            .iter()
            .filter_map(|q| self.responses.remove(q))
            .fold(Response::default(), |a, b| Response {
                rcode: pick_rcode(a.rcode, b.rcode),
                resolver: a.resolver.or(b.resolver),
                transport: a.transport.or(b.transport),
            });
        let transport = if req.mdns {
            DnsTransport::Mdns
        } else {
            resp.transport.unwrap_or(DnsTransport::Unknown)
        };
        let event = |qtype: Option<String>, answers: Vec<String>, rcode: Option<String>| DnsEvent {
            ts: req.ts,
            proc_: Some(ProcRef {
                pid: req.pid,
                name: req.process.clone(),
                path: None,
                user: None,
            }),
            name: None,
            name_hash: Some(req.name_hash.clone()),
            qtype,
            rcode,
            answers,
            ttl: None,
            resolver: resp.resolver.clone(),
            transport,
            source: SOURCE.to_owned(),
        };
        match req.api {
            Api::QueryRecord => {
                let mut answers = Vec::new();
                for a in req.results.into_values().flat_map(|r| r.answers) {
                    if !answers.contains(&a) {
                        answers.push(a);
                    }
                }
                // A negative answer served from the cache has no response line: the rcode stays unknown.
                let rcode = match (resp.rcode.clone(), answers.is_empty()) {
                    (Some(c), _) if c != "noerror" => Some(c),
                    (_, false) => Some("noerror".to_owned()),
                    (c, true) => c,
                };
                vec![event(req.qtype.clone(), answers, rcode)]
            }
            Api::GetAddrInfo => {
                let mut out = Vec::new();
                for (qtype, r) in &req.results {
                    if r.suppressed && r.answers.is_empty() {
                        continue;
                    }
                    let rcode = r.rcode.clone().or_else(|| Some("noerror".into()));
                    out.push(event(Some(qtype.clone()), r.answers.clone(), rcode));
                }
                if out.is_empty() && req.results.is_empty() {
                    out.push(event(None, Vec::new(), resp.rcode.clone()));
                }
                out
            }
        }
    }
}

/// The worse of two response codes (anything beats `noerror`).
fn pick_rcode(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) if a == "noerror" => Some(b),
        (Some(a), _) => Some(a),
        (None, b) => b,
    }
}

enum Tag {
    R(u32),
    /// `R<n>->Q<m>` (or `R<n>->mDNS`: `None`).
    RQ(u32, Option<u32>),
    Q(u32),
}

fn split_tag(msg: &str) -> Option<(Tag, &str)> {
    let rest = msg.strip_prefix('[')?;
    let (tag, body) = rest.split_once("] ")?;
    let num = |s: &str| s.parse::<u32>().ok();
    let t = if let Some((r, q)) = tag.split_once("->") {
        let r = num(r.strip_prefix('R')?)?;
        // `R1->DupQ2->Q3`: the last hop is the question that answers.
        let last = q.rsplit("->").next()?;
        match last.strip_prefix('Q') {
            Some(n) => Tag::RQ(r, Some(num(n)?)),
            None if last == "mDNS" => Tag::RQ(r, None),
            None => return None,
        }
    } else if let Some(r) = tag.strip_prefix('R') {
        Tag::R(num(r)?)
    } else {
        Tag::Q(num(tag.strip_prefix('Q')?)?)
    };
    Some((t, body))
}

/// Text after `key` up to the next `, `.
fn field<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    let s = after(body, key)?;
    Some(s.split(", ").next().unwrap_or(s).trim())
}

fn after<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    body.find(key).map(|i| &body[i + key.len()..])
}

fn mask_hash(body: &str) -> Option<&str> {
    after(body, "<mask.hash: '")?.split('\'').next()
}

/// `client pid: 1360 (WhatsApp)` → `(1360, "WhatsApp")` (names are cut to 15 bytes by the OS).
fn client(body: &str) -> Option<(u32, String)> {
    let s = after(body, "client pid: ")?;
    let (pid, rest) = s.split_once(" (")?;
    let name = rest.rsplit_once(')').map_or(rest, |(n, _)| n);
    let name = name.split("), ").next().unwrap_or(name);
    Some((pid.trim().parse().ok()?, name.trim().to_owned()))
}

/// A redacted rdata as an answer string: `redacted:<token>`; `<none>` is no answer.
fn answer(rdata: &str) -> Option<String> {
    let r = rdata.trim();
    if r.is_empty() || r == "<none>" {
        return None;
    }
    if let Some(h) = r
        .strip_prefix("<mask.hash: '")
        .and_then(|s| s.split('\'').next())
    {
        return Some(format!("redacted:{h}"));
    }
    if r.len() == 8
        && r.starts_with("BB")
        && r.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    {
        return Some(format!("redacted:{r}"));
    }
    Some(r.chars().take(200).collect())
}

/// `IPv4:BBeWggpH` → `redacted:BBeWggpH`; a clear address stays as it is.
fn redacted_addr(s: &str) -> String {
    match s.split_once(':') {
        Some((fam, tok)) if fam.starts_with("IPv") && tok.starts_with("BB") => {
            format!("redacted:{tok}")
        }
        Some((fam, addr)) if fam.starts_with("IPv") => addr.to_owned(),
        _ => s.to_owned(),
    }
}

fn transport(s: &str) -> DnsTransport {
    match s {
        "UDP" => DnsTransport::Udp,
        "TCP" => DnsTransport::Tcp,
        "TLS" => DnsTransport::Dot,
        "HTTPS" => DnsTransport::Doh,
        _ => DnsTransport::Unknown,
    }
}

/// The rcode named last in `flags: 0x8103 (R/Query, RD, NXDomain)`.
fn flags_rcode(body: &str) -> Option<String> {
    let inner = after(body, "flags: ")?
        .split_once('(')?
        .1
        .split(')')
        .next()?;
    let last = inner.rsplit(", ").next()?.trim();
    Some(match last {
        "NoError" => "noerror".to_owned(),
        "NXDomain" => "nxdomain".to_owned(),
        "ServFail" => "servfail".to_owned(),
        "Refused" => "refused".to_owned(),
        "FormErr" => "formerr".to_owned(),
        other => other.to_ascii_lowercase(),
    })
}

/// `2026-12-17 16:58:01.123456-0800` (unified log) → unix ms.
pub fn parse_log_ts(s: &str) -> Option<i64> {
    let (date, rest) = s.split_once(' ')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, mo, da) = (d.next()??, d.next()??, d.next()??);
    let split = rest.rfind(['+', '-'])?;
    let (time, tz) = rest.split_at(split);
    let mut t = time.split(':');
    let (h, mi, sec) = (
        t.next()?.parse::<i64>().ok()?,
        t.next()?.parse::<i64>().ok()?,
        t.next()?,
    );
    let (s_whole, frac) = sec.split_once('.').unwrap_or((sec, "0"));
    let ms = format!("{frac:0<3}")[..3].parse::<i64>().ok()?;
    let sign = if tz.starts_with('-') { -1 } else { 1 };
    let tz = tz[1..].replace(':', "");
    let off = sign
        * (tz.get(..2)?.parse::<i64>().ok()? * 60
            + tz.get(2..4).unwrap_or("0").parse::<i64>().ok()?);
    let days = days_from_civil(y, mo, da);
    Some(
        ((days * 86_400 + h * 3600 + mi * 60 + s_whole.parse::<i64>().ok()?) - off * 60) * 1000
            + ms,
    )
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse a whole `log show --style ndjson` output (history), flushing requests left open at the end.
pub fn parse_ndjson(text: &str) -> Vec<DnsEvent> {
    let mut p = MdnsLogParser::new();
    let mut out: Vec<DnsEvent> = text.lines().flat_map(|l| p.feed_line(l)).collect();
    out.extend(p.flush());
    out.sort_by_key(|e| e.ts);
    out
}

/// The live source: `log stream` under a supervisor; `log show` for history.
#[cfg(target_os = "macos")]
pub struct MacLogSource {
    stream: Option<super::supervise::Supervised>,
    parser: MdnsLogParser,
    error: Option<String>,
}

#[cfg(target_os = "macos")]
impl MacLogSource {
    /// A source; the `log stream` child starts on the first poll.
    pub fn new() -> Self {
        Self {
            stream: None,
            parser: MdnsLogParser::new(),
            error: None,
        }
    }
}

#[cfg(target_os = "macos")]
impl Default for MacLogSource {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "macos")]
impl crate::observe::DnsSource for MacLogSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn poll(&mut self) -> anyhow::Result<Vec<DnsEvent>> {
        if self.stream.is_none() {
            match super::supervise::Supervised::spawn(
                "/usr/bin/log",
                &["stream", "--style", "ndjson", "--predicate", LOG_PREDICATE],
                |_| false,
            ) {
                Ok(s) => self.stream = Some(s),
                Err(e) => {
                    self.error = Some(format!(
                        "the resolver log could not be read: log stream: {e}"
                    ));
                    anyhow::bail!("log stream: {e}");
                }
            }
        }
        let lines = self
            .stream
            .as_mut()
            .map(super::supervise::Supervised::drain)
            .unwrap_or_default();
        Ok(lines
            .iter()
            .flat_map(|l| self.parser.feed_line(l))
            .collect())
    }

    fn blind_spots(&self) -> Vec<String> {
        let mut v = blind_spots();
        if let Some(e) = &self.error {
            v.push(e.clone());
        }
        v
    }

    fn history(&mut self, window: Duration) -> anyhow::Result<Vec<DnsEvent>> {
        let secs = window.min(MAX_HISTORY).as_secs().max(1);
        if window > MAX_HISTORY {
            self.error = Some(format!(
                "only the last {} h of the unified log are read; the rest of the window is not covered",
                MAX_HISTORY.as_secs() / 3600
            ));
        }
        let last = format!("{secs}s");
        let (text, cut) = super::supervise::run_bounded(
            "/usr/bin/log",
            &[
                "show",
                "--last",
                &last,
                "--style",
                "ndjson",
                "--predicate",
                LOG_PREDICATE,
            ],
            HISTORY_DEADLINE,
        )?;
        if cut {
            // `log show` prints oldest first, so a cut loses the newest part.
            self.error = Some(format!(
                "reading {secs} s of the unified log took longer than {} s; the newest part of the window is missing",
                HISTORY_DEADLINE.as_secs()
            ));
        }
        Ok(parse_ndjson(&text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = include_str!("../../tests/fixtures/dns/macos_mdns_sample.ndjson");

    #[test]
    fn name_hash_is_fnv1a_of_the_wire_name() {
        // Measured on 333: `dscacheutil -q host -a name …` → `name hash: …` in mDNSResponder's log.
        assert_eq!(fnv1a_name("netmon-probe-test.example.com"), "a870b410");
        assert_eq!(fnv1a_name("WWW.Wikipedia.org."), "818588a2");
    }

    #[test]
    fn timestamps_parse_with_offsets() {
        assert_eq!(parse_log_ts("1970-01-01 00:00:01.500000+0000"), Some(1500));
        assert_eq!(
            parse_log_ts("2026-12-17 16:58:01.000000-0800"),
            Some(1_797_555_481_000)
        );
        assert_eq!(parse_log_ts("garbage"), None);
    }

    #[test]
    fn real_sample_yields_attributed_hashed_queries() {
        let events = parse_ndjson(SAMPLE);
        assert!(!events.is_empty());
        for e in &events {
            assert_eq!(e.source, SOURCE);
            assert!(e.name.is_none(), "names are redacted on stock macOS");
            assert!(e.name_hash.is_some());
            assert!(
                e.proc_
                    .as_ref()
                    .is_some_and(|p| p.pid > 0 && !p.name.is_empty())
            );
        }
        // Recorded with `log stream` while running `dscacheutil -q host -a name netmon-fixture-dscache3.example.com`
        // (no data: example.com answers SOA), `… www.wikipedia.org` (answers) and `curl https://netmon-fixture-curl3
        // .example.com/`, plus one real WhatsApp getaddrinfo that came back NXDOMAIN.
        let by = |name: &str| -> Vec<&DnsEvent> {
            let h = fnv1a_name(name);
            events
                .iter()
                .filter(|e| e.name_hash.as_deref() == Some(h.as_str()))
                .collect()
        };
        let nodata = by("netmon-fixture-dscache3.example.com");
        assert_eq!(nodata.len(), 2, "{events:#?}");
        for e in &nodata {
            assert_eq!(e.proc_.as_ref().unwrap().name, "dscacheutil");
            assert_eq!(e.rcode.as_deref(), Some("noerror"));
            assert!(e.answers.is_empty());
            assert_eq!(e.resolver.as_deref(), Some("redacted:BBeWggpH"));
            assert_eq!(e.transport, DnsTransport::Udp);
        }
        let mut types: Vec<_> = nodata.iter().filter_map(|e| e.qtype.as_deref()).collect();
        types.sort_unstable();
        assert_eq!(types, ["A", "AAAA"]);
        let ok = by("www.wikipedia.org");
        assert!(
            ok.iter()
                .any(|e| e.rcode.as_deref() == Some("noerror") && !e.answers.is_empty()),
            "{ok:#?}"
        );
        assert!(
            ok.iter()
                .flat_map(|e| &e.answers)
                .all(|a| a.starts_with("redacted:"))
        );
        assert!(
            by("netmon-fixture-curl3.example.com")
                .iter()
                .all(|e| e.proc_.as_ref().unwrap().name == "curl")
        );
        // getaddrinfo: hashed by the log's mask; one event per query type, the suppressed AAAA left out.
        let gai: Vec<_> = events
            .iter()
            .filter(|e| e.name_hash.as_deref().is_some_and(|h| h.starts_with("m:")))
            .collect();
        assert_eq!(gai.len(), 2, "{gai:#?}");
        assert!(
            gai.iter()
                .all(|e| e.proc_.as_ref().unwrap().name == "WhatsApp"
                    && e.proc_.as_ref().unwrap().pid == 1360
                    && e.rcode.as_deref() == Some("nxdomain"))
        );
    }

    #[test]
    fn stream_header_and_junk_are_ignored() {
        let mut p = MdnsLogParser::new();
        assert!(
            p.feed_line("Filtering the log data using \"subsystem == …\"")
                .is_empty()
        );
        assert!(p.feed_line("{not json").is_empty());
        assert!(
            p.feed_message(
                1,
                "[R1] DNSServiceQueryRecord STOP -- name hash: 1, duration: 0s"
            )
            .is_empty()
        );
    }
}
