//! `net_dns` (lane `dns`): resolver events per process and the DNS findings.
//!
//! With the engine's monitor running, the answer is its events and findings ([`crate::NetmonHandle::dns`]); the
//! part of the window before the monitor's first tick (all of it without a monitor) is the OS's own history
//! (`DnsSource::history`, e.g. `log show --last`) replayed through a fresh [`Analyzer`] with the current socket
//! table.

use std::sync::Arc;
use std::time::Duration;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::NetmonCtx;
use crate::actor::DnsFilter;
use crate::cards::{self, Tone};
use crate::dns::{self, Analyzer, MemoryHistory};
use crate::types::{DnsEvent, Finding, Severity, SocketRow, SourceReport};

/// Rows per page (and the most a call returns).
pub const MAX_ROWS: usize = 200;
/// Findings listed in `content`.
const CONTENT_FINDINGS: usize = 12;
/// Processes listed in `content`.
const CONTENT_PROCESSES: usize = 10;

/// `net_dns` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetDnsArgs {
    /// Window ending now (default `1h`): `<n><s|m|h|d>`.
    #[serde(default)]
    pub window: Option<String>,
    /// Only queries of this process (name, pid or glob).
    #[serde(default)]
    pub process: Option<String>,
    /// Only names equal to or under this domain.
    #[serde(default)]
    pub domain: Option<String>,
    /// Only findings, no query rows (default false).
    #[serde(default)]
    pub only_findings: Option<bool>,
    /// Include answer records (default true).
    #[serde(default)]
    pub include_answers: Option<bool>,
    /// First row to return (from a previous `next_offset`).
    #[serde(default)]
    pub offset: Option<u32>,
    /// Rows to return (default and max 200).
    #[serde(default)]
    pub limit: Option<u32>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// The `net_dns` tool.
pub struct NetDnsTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetDnsTool {
    const NAME: &'static str = "net_dns";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetDnsArgs;

    fn description(&self) -> String {
        format!(
            "DNS queries on this machine and anything fishy about them: per query time, process, name (or a stable \
             hash where the OS redacts names), type, response code, answers, resolver and transport, plus findings \
             (DGA-looking names, NXDOMAIN bursts, tunnelling, resolver bypass, known-bad domains, rebinding, fast \
             flux, newly seen domains) each with a reason and evidence. Answers 'anything fishy with my DNS \
             queries?'. Pages of 200 rows with next_offset.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetDnsArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let engine = a.engine.clone();
        super::run(Self::NAME, engine.as_deref(), async move || {
            let window = match parse_window(a.window.as_deref().unwrap_or("1h")) {
                Ok(w) => w,
                Err(e) => return Ok(ToolOutput::err(e)),
            };
            let ctx = self.ctx.clone();
            tokio::task::spawn_blocking(move || gather(&ctx, &a, window)).await?
        })
        .await
    }
}

/// `<n><s|m|h|d>` → duration (1 s … 30 d).
pub fn parse_window(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let bad = || format!("window {s:?}: expected <number><s|m|h|d>, e.g. 15m or 1h");
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).ok_or_else(bad)?);
    let n: u64 = num.parse().map_err(|_| bad())?;
    let secs = match unit {
        "s" => n,
        "m" => n * 60,
        "h" => n * 3600,
        "d" => n * 86_400,
        _ => return Err(bad()),
    };
    if secs == 0 || secs > 30 * 86_400 {
        return Err(format!("window {s:?}: between 1s and 30d"));
    }
    Ok(Duration::from_secs(secs))
}

/// Answer from the running actor (its events and findings since its first tick) plus the OS's own history for the
/// part of the window before that; without an actor, from the OS history alone.
fn gather(ctx: &NetmonCtx, a: &NetDnsArgs, window: Duration) -> anyhow::Result<ToolOutput> {
    let now = dns::now_ms();
    let window_ms = i64::try_from(window.as_millis()).unwrap_or(i64::MAX);
    let from = now.saturating_sub(window_ms);
    let actor = ctx.handle.as_ref().filter(|h| h.ticks() > 0);
    let mut sources = dns::platform_sources();
    if sources.is_empty() && actor.is_none() {
        return Ok(super::unavailable(
            "no DNS source on this operating system",
            Some("packet capture (net_capture) sees DNS on any OS"),
            json!({"tool": "net_dns"}),
        ));
    }
    let mut report = SourceReport::default();
    let mut events: Vec<DnsEvent> = Vec::new();
    let mut findings: Vec<Finding> = Vec::new();
    let history_until = actor.map_or(i64::MAX, |h| h.started_at());
    if history_until > from {
        for s in &mut sources {
            match s.history(window) {
                Ok(ev) => events.extend(ev),
                Err(e) => report
                    .blind_spots
                    .push(format!("{} history could not be read: {e:#}", s.name())),
            }
        }
        events.retain(|e| e.ts >= from && e.ts < history_until);
        events.sort_by_key(|e| e.ts);
        events.truncate(crate::observe::MAX_DNS_EVENTS_MEM);
        let sockets = match actor {
            Some(h) => h.sockets(),
            None => socket_snapshot(&mut report),
        };
        // The replay has no seen-domain history of its own: "newly seen" is judged by the actor only.
        let mut an = Analyzer::new(Arc::new(MemoryHistory::default()), ctx.enrich.clone());
        an.set_resolvers(dns::system_resolvers());
        an.learning_until(i64::MAX);
        an.check_sockets(&sockets, now);
        for e in &events {
            an.ingest(e, &[]);
        }
        findings = an.findings();
        report.blind_spots.push(match actor {
            Some(_) => "the part of the window before the monitor started comes from the OS's own history, where \
                        'newly seen domain' is not judged"
                .to_owned(),
            None => "one-shot answer from the OS's own history (the monitor is not running in this process): \
                     'newly seen domain' is not judged"
                .to_owned(),
        });
    }
    for s in &sources {
        report.sources.push(s.name().to_owned());
        report.blind_spots.extend(s.blind_spots());
    }
    if let Some(h) = actor {
        let (mut live, live_findings) = h.dns(window_ms, &DnsFilter::default());
        live.reverse(); // oldest first, after the history part
        events.extend(live);
        // The actor's version of a finding (more evidence, newer last_seen) wins.
        let ids: std::collections::HashSet<&str> =
            live_findings.iter().map(|f| f.id.as_str()).collect();
        findings.retain(|f| !ids.contains(f.id.as_str()));
        findings.extend(live_findings);
        report.sources.push("netmon_monitor".to_owned());
    }
    Ok(answer(a, window, events, findings, report))
}

fn socket_snapshot(report: &mut SourceReport) -> Vec<SocketRow> {
    let mut obs = crate::observe::platform();
    let mut rows = Vec::new();
    for s in &mut obs.sockets {
        if let Ok(r) = s.snapshot() {
            rows.extend(r);
            report.sources.push(s.name().to_owned());
        }
    }
    if obs.sockets.is_empty() {
        report.blind_spots.push("no socket table on this build: resolver bypass by plain DNS or DoH address is not checked".to_owned());
    }
    rows
}

/// Whether `e` passes the `process` and `domain` filters (a hashed name matches a domain only exactly, by hash).
fn keep(e: &DnsEvent, process: Option<&str>, domain: Option<&str>) -> bool {
    if let Some(p) = process {
        let Some(pr) = &e.proc_ else { return false };
        let pid_match = p.parse::<u32>().is_ok_and(|n| n == pr.pid);
        if !pid_match && !glob(&p.to_ascii_lowercase(), &pr.name.to_ascii_lowercase()) {
            return false;
        }
    }
    if let Some(d) = domain {
        let d = d.trim().trim_end_matches('.').to_ascii_lowercase();
        return match (&e.name, &e.name_hash) {
            (Some(n), _) => {
                let n = n.trim_end_matches('.').to_ascii_lowercase();
                n == d || n.ends_with(&format!(".{d}"))
            }
            (None, Some(h)) => *h == dns::macos::fnv1a_name(&d),
            _ => false,
        };
    }
    true
}

/// `*`/`?` glob; a pattern without wildcards matches case-insensitively as a whole name.
fn glob(p: &str, s: &str) -> bool {
    fn go(p: &[char], s: &[char]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some('*'), _) => go(&p[1..], s) || (!s.is_empty() && go(p, &s[1..])),
            (Some('?'), Some(_)) => go(&p[1..], &s[1..]),
            (Some(a), Some(b)) if a == b => go(&p[1..], &s[1..]),
            _ => false,
        }
    }
    let p: Vec<char> = p.chars().collect();
    let s: Vec<char> = s.chars().collect();
    go(&p, &s)
}

fn finding_keep(f: &Finding, process: Option<&str>, domain: Option<&str>) -> bool {
    if let Some(p) = process
        && !f
            .process
            .as_deref()
            .is_some_and(|n| glob(&p.to_ascii_lowercase(), &n.to_ascii_lowercase()))
    {
        return false;
    }
    if let Some(d) = domain {
        let d = d.trim().trim_end_matches('.').to_ascii_lowercase();
        return f
            .domain
            .as_deref()
            .is_some_and(|n| n == d || n.ends_with(&format!(".{d}")));
    }
    true
}

/// Build the result from events and findings (pure: the fixture tests drive it directly).
pub fn answer(
    a: &NetDnsArgs,
    window: Duration,
    events: Vec<DnsEvent>,
    findings: Vec<Finding>,
    report: SourceReport,
) -> ToolOutput {
    let process = a.process.as_deref().filter(|s| !s.trim().is_empty());
    let domain = a.domain.as_deref().filter(|s| !s.trim().is_empty());
    let only_findings = a.only_findings.unwrap_or(false);
    let include_answers = a.include_answers.unwrap_or(true);
    let mut findings: Vec<Finding> = findings
        .into_iter()
        .filter(|f| finding_keep(f, process, domain))
        .collect();
    findings.sort_by(|x, y| {
        y.severity
            .cmp(&x.severity)
            .then(y.last_seen.cmp(&x.last_seen))
    });
    let mut rows: Vec<DnsEvent> = events
        .into_iter()
        .filter(|e| keep(e, process, domain))
        .collect();
    rows.reverse(); // newest first

    let total = rows.len();
    let nx = rows
        .iter()
        .filter(|e| e.rcode.as_deref() == Some("nxdomain"))
        .count();
    let mut per_proc: std::collections::BTreeMap<String, (usize, usize)> =
        std::collections::BTreeMap::new();
    for e in &rows {
        let k = e
            .proc_
            .as_ref()
            .map_or_else(|| "?".to_owned(), |p| p.name.clone());
        let c = per_proc.entry(k).or_default();
        c.0 += 1;
        c.1 += usize::from(e.rcode.as_deref() == Some("nxdomain"));
    }
    let mut top: Vec<(String, (usize, usize))> = per_proc.into_iter().collect();
    top.sort_by(|x, y| y.1.0.cmp(&x.1.0).then(x.0.cmp(&y.0)));
    let hashed = rows
        .iter()
        .filter(|e| e.name.is_none() && e.name_hash.is_some())
        .count();
    let count = |s: Severity| findings.iter().filter(|f| f.severity == s).count();
    let (hi, me, lo, inf) = (
        count(Severity::High),
        count(Severity::Medium),
        count(Severity::Low),
        count(Severity::Info),
    );

    // Page.
    let offset = a.offset.unwrap_or(0) as usize;
    let limit = a
        .limit
        .map_or(MAX_ROWS, |l| (l as usize).clamp(1, MAX_ROWS));
    let page: Vec<DnsEvent> = if only_findings {
        Vec::new()
    } else {
        rows.iter()
            .skip(offset)
            .take(limit)
            .cloned()
            .map(|mut e| {
                if !include_answers {
                    e.answers.clear();
                }
                e
            })
            .collect()
    };
    let next_offset =
        (!only_findings && offset + page.len() < total).then_some(offset + page.len());

    // Content.
    let win = fmt_window(window);
    let mut c = String::new();
    if findings.is_empty() {
        c.push_str(&format!(
            "Nothing fishy found in the last {win}: {total} DNS queries"
        ));
    } else {
        c.push_str(&format!(
            "{} finding(s) in the last {win} ({hi} high, {me} medium, {lo} low, {inf} info) over {total} DNS queries",
            findings.len()
        ));
    }
    c.push_str(&format!(" from {} processes, {nx} NXDOMAIN", top.len()));
    if hashed > 0 {
        c.push_str(&format!(
            "; {hashed} names are hashed by the OS (see blind_spots)"
        ));
    }
    c.push_str(&format!(". Sources: {}.\n", report.sources.join(", ")));
    for f in findings.iter().take(CONTENT_FINDINGS) {
        c.push_str(&format!(
            "- [{}] {} — {}{}\n",
            sev_word(f.severity),
            f.kind,
            f.reason,
            f.process
                .as_deref()
                .map(|p| format!(" (process {p:?})"))
                .unwrap_or_default()
        ));
    }
    if findings.len() > CONTENT_FINDINGS {
        c.push_str(&format!(
            "- … {} more in `findings`\n",
            findings.len() - CONTENT_FINDINGS
        ));
    }
    if !top.is_empty() {
        let list: Vec<String> = top
            .iter()
            .take(CONTENT_PROCESSES)
            .map(|(p, (q, n))| {
                if *n > 0 {
                    format!("{p:?} {q} ({n} NXDOMAIN)")
                } else {
                    format!("{p:?} {q}")
                }
            })
            .collect();
        c.push_str(&format!("Queries by process: {}.\n", list.join(", ")));
    }
    if !only_findings {
        c.push_str(&format!(
            "{} query rows in `queries` (newest first){}.",
            page.len(),
            match next_offset {
                Some(n) => format!(", more from offset {n}"),
                None => String::new(),
            }
        ));
    }

    // Card.
    let mut parts = vec![cards::metric_grid(&[
        ("Queries", total.to_string()),
        ("Processes", top.len().to_string()),
        ("NXDOMAIN", nx.to_string()),
        ("Findings", findings.len().to_string()),
    ])];
    if let Some(worst) = findings.first() {
        let tone = match worst.severity {
            Severity::High => Tone::Error,
            Severity::Medium => Tone::Warning,
            _ => Tone::Info,
        };
        parts.push(cards::alert(
            tone,
            &format!("{} — {}", sev_word(worst.severity), worst.kind),
            &worst.reason,
        ));
    } else {
        parts.push(cards::alert(
            Tone::Success,
            "Nothing fishy",
            &format!("No DNS findings in the last {win}."),
        ));
    }
    if !findings.is_empty() {
        let items: Vec<(String, String, Option<String>)> = findings
            .iter()
            .take(cards::MAX_TABLE_ROWS)
            .map(|f| {
                (
                    fmt_time(f.last_seen),
                    format!("{} · {}", sev_word(f.severity), f.kind),
                    Some(f.reason.clone()),
                )
            })
            .collect();
        parts.push(cards::timeline("Findings", &items));
    }
    if !page.is_empty() {
        let flag = |e: &DnsEvent| -> String {
            let p = e.proc_.as_ref().map(|p| p.name.as_str());
            findings
                .iter()
                .find(|f| f.process.as_deref() == p && (f.domain.is_none() || f.domain == e.name))
                .map(|f| format!("{} {}", sev_word(f.severity), f.kind))
                .unwrap_or_default()
        };
        let rows = page.iter().map(|e| {
            vec![
                fmt_time(e.ts),
                e.proc_
                    .as_ref()
                    .map(|p| format!("{} ({})", p.name, p.pid))
                    .unwrap_or_default(),
                e.name
                    .clone()
                    .or_else(|| e.name_hash.as_ref().map(|h| format!("#{h}")))
                    .unwrap_or_default(),
                e.qtype.clone().unwrap_or_default(),
                e.rcode.clone().unwrap_or_default(),
                e.answers.join(" "),
                flag(e),
            ]
        });
        parts.push(cards::table(
            &[
                "time (UTC)",
                "process",
                "name",
                "type",
                "rcode",
                "answers",
                "finding",
            ],
            rows,
        ));
    }
    let card = cards::card(&format!("DNS — last {win}"), parts);

    let mut fields = json!({
        "window": win,
        "totals": {"queries": total, "processes": top.len(), "nxdomain": nx, "hashed_names": hashed,
                   "findings": {"high": hi, "medium": me, "low": lo, "info": inf}},
        "findings": findings,
    });
    if !only_findings {
        fields["queries"] = json!(page);
        fields["next_offset"] = next_offset.map_or(Value::Null, |n| json!(n));
    }
    super::output(c, fields, Some(card), &report)
}

fn sev_word(s: Severity) -> &'static str {
    match s {
        Severity::High => "high",
        Severity::Medium => "medium",
        Severity::Low => "low",
        Severity::Info => "info",
    }
}

fn fmt_window(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        s if s % 86_400 == 0 => format!("{}d", s / 86_400),
        s if s % 3600 == 0 => format!("{}h", s / 3600),
        s if s % 60 == 0 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

/// Unix ms → `YYYY-MM-DD HH:MM:SS` (UTC).
pub fn fmt_time(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil from days (Howard Hinnant).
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
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_parse() {
        assert_eq!(parse_window("15m"), Ok(Duration::from_secs(900)));
        assert_eq!(parse_window("1h"), Ok(Duration::from_secs(3600)));
        assert!(parse_window("0s").is_err());
        assert!(parse_window("31d").is_err());
        assert!(parse_window("h").is_err());
        assert!(parse_window("5 min").is_err());
        assert_eq!(fmt_time(1_797_555_481_000), "2026-12-18 00:58:01");
    }

    #[test]
    fn globs_and_hashed_domain_filters() {
        assert!(glob("fire*", "firefox"));
        assert!(glob("firefox", "firefox"));
        assert!(!glob("fire", "firefox"));
        let e = DnsEvent {
            ts: 1,
            proc_: Some(crate::types::ProcRef {
                pid: 7,
                name: "curl".into(),
                path: None,
                user: None,
            }),
            name: None,
            name_hash: Some(dns::macos::fnv1a_name("www.wikipedia.org")),
            qtype: None,
            rcode: None,
            answers: vec![],
            ttl: None,
            resolver: None,
            transport: crate::types::DnsTransport::Unknown,
            source: "t".into(),
        };
        assert!(keep(&e, Some("7"), Some("WWW.wikipedia.org.")));
        assert!(keep(&e, Some("cu*"), None));
        assert!(
            !keep(&e, None, Some("wikipedia.org")),
            "a hash matches only the exact name"
        );
    }

    fn fixture_answer(args: NetDnsArgs) -> Value {
        let text = include_str!("../../tests/fixtures/dns/dga_burst.jsonl");
        let mut events: Vec<DnsEvent> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        events.extend(dns::macos::parse_ndjson(include_str!(
            "../../tests/fixtures/dns/macos_mdns_sample.ndjson"
        )));
        events.sort_by_key(|e| e.ts);
        let mut an = Analyzer::new(
            Arc::new(MemoryHistory::default()),
            Arc::new(crate::enrich::NullEnrich),
        );
        an.learning_until(i64::MAX);
        for e in &events {
            an.ingest(e, &[]);
        }
        let report = SourceReport {
            sources: vec!["fixture".into()],
            blind_spots: vec!["names hashed".into()],
        };
        let out = answer(
            &args,
            Duration::from_secs(3600),
            events,
            an.findings(),
            report,
        );
        assert!(!out.is_error);
        let mut v = out.structured.unwrap();
        v["content"] = json!(out.content);
        v
    }

    #[test]
    fn answer_pages_filters_and_renders_a_valid_card() {
        let v = fixture_answer(NetDnsArgs {
            limit: Some(10),
            ..Default::default()
        });
        if let Err(e) = surface::parse(&v["card"].to_string()) {
            panic!("invalid card: {e:?}\n{:#}", v["card"]);
        }
        assert_eq!(v["available"], true);
        assert_eq!(v["queries"].as_array().unwrap().len(), 10);
        assert_eq!(v["next_offset"], 10);
        assert_eq!(
            v["findings"][0]["severity"], "high",
            "worst first: {:#}",
            v["findings"]
        );
        assert!(v["totals"]["hashed_names"].as_u64().unwrap() > 0);
        assert!(
            v["content"]
                .as_str()
                .unwrap()
                .contains("finding(s) in the last 1h"),
            "{}",
            v["content"]
        );
        assert_eq!(v["sources"], json!(["fixture"]));
        let card = v["card"].to_string();
        assert!(
            card.contains("Alert") && card.contains("Timeline") && card.contains("Table"),
            "{card}"
        );

        let only = fixture_answer(NetDnsArgs {
            only_findings: Some(true),
            ..Default::default()
        });
        assert!(only.get("queries").is_none());
        let curl = fixture_answer(NetDnsArgs {
            process: Some("curl".into()),
            ..Default::default()
        });
        assert!(
            curl["queries"]
                .as_array()
                .unwrap()
                .iter()
                .all(|q| q["process"]["name"] == "curl")
        );
        assert!(curl["findings"].as_array().unwrap().is_empty());
        assert!(
            curl["content"]
                .as_str()
                .unwrap()
                .starts_with("Nothing fishy found in the last 1h"),
            "{}",
            curl["content"]
        );
        let wiki = fixture_answer(NetDnsArgs {
            domain: Some("www.wikipedia.org".into()),
            include_answers: Some(false),
            ..Default::default()
        });
        let rows = wiki["queries"].as_array().unwrap();
        assert!(!rows.is_empty() && rows.iter().all(|q| q["answers"] == json!([])));
    }
}
