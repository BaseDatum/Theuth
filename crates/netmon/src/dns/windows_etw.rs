//! `Microsoft-Windows-DNS-Client` events → [`DnsEvent`]s, for both Windows DNS paths:
//!
//! - the `Microsoft-Windows-DNS-Client/Operational` event log, read with `EvtQuery` and rendered as XML
//!   ([`records_from_xml`]), and
//! - the phase-2 helper's `etw_dns` stream (251 C4 `kind 3` Records), which carry the same manifest properties.
//!
//! Both become [`EtwRecord`]s and go through one [`DnsClientParser`].
//!
//! Event IDs and properties measured on Windows 11 build 26200 (fixtures in `tests/fixtures/windows/`):
//!
//! | id | logged by | properties |
//! |---|---|---|
//! | 3006 | client process | QueryName, QueryType, QueryOptions, ServerList, IsNetworkQuery, NetworkQueryIndex, InterfaceIndex, IsAsyncQuery |
//! | 3008 | client process | QueryName, QueryType, QueryOptions, QueryStatus, QueryResults |
//! | 3009 | Dnscache | QueryName, IsParallelNetworkQuery, NetworkIndex, InterfaceCount, AdapterName, LocalAddress, DNSServerAddress, ClientPID, QueryBlob, ParentBlob |
//! | 3010 | Dnscache | QueryName, QueryType, DnsServerIpAddress, ClientPID |
//! | 3011 | Dnscache | QueryName, QueryType, DnsServerIpAddress, ResponseStatus, ClientPID, SendBlob, SendBlobContext |
//! | 3016 | Dnscache | QueryName, QueryType, QueryOptions, InterfaceIndex, ClientPID, QueryBlob |
//! | 3018 | Dnscache | QueryName, QueryType, QueryOptions, Status, QueryResults, ClientPID, QueryBlob |
//! | 3019 | Dnscache | QueryName, QueryType, InterfaceIndex, NetworkIndex, ClientPID, QueryBlob |
//! | 3020 | Dnscache | QueryName, QueryType, NetworkIndex, InterfaceIndex, Status, QueryResults, ClientPID, QueryBlob |
//!
//! One query yields one 3008 in the asking process (header pid = the client), after the cache lookup (3018) and,
//! on a miss, the wire exchange (3010/3011/3020, logged by the Dnscache service with the client in `ClientPID`).
//! The parser emits one [`DnsEvent`] per 3008 and takes the resolver from the matching 3011.
//! `QueryResults` is `;`-separated: addresses (IPv4 as `::ffff:a.b.c.d` in AAAA-family results), and other
//! records as `type: <n> <data>` (`type: 5` CNAME targets; `type: 6` the SOA of a negative answer).

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv6Addr};

use crate::types::{DnsEvent, DnsTransport};

/// The DNS-Client ETW provider name (GUID `{1c95126e-7eea-49a9-a3fe-a378b03ddb4d}`).
pub(crate) const PROVIDER: &str = "Microsoft-Windows-DNS-Client";
/// Query completed (client process).
pub(crate) const EV_QUERY_COMPLETED: u16 = 3008;
/// Response received from a server (Dnscache; carries the resolver address).
pub(crate) const EV_SERVER_RESPONSE: u16 = 3011;

/// Resolver addresses remembered per (client pid, name) between a 3011 and its 3008.
const MAX_PENDING: usize = 4096;

use netcap_proto::PropValue;
/// One decoded ETW event: the helper's 251 C4 `kind 3` Record (`capture_id` 0 for event-log records).
pub(crate) use netcap_proto::Record as EtwRecord;

/// Typed access to a record's properties.
trait Props {
    /// Property as text (numbers are formatted).
    fn text(&self, key: &str) -> Option<String>;
    /// Property as an unsigned number (numeric strings too: the event log renders everything as text).
    fn num(&self, key: &str) -> Option<u64>;
}

impl Props for EtwRecord {
    fn text(&self, key: &str) -> Option<String> {
        Some(match self.props.get(key)? {
            PropValue::Str(s) => s.clone(),
            PropValue::UInt(n) => n.to_string(),
            PropValue::Int(n) => n.to_string(),
            PropValue::Float(n) => n.to_string(),
        })
    }

    fn num(&self, key: &str) -> Option<u64> {
        match self.props.get(key)? {
            PropValue::UInt(n) => Some(*n),
            PropValue::Int(n) => u64::try_from(*n).ok(),
            PropValue::Str(s) => s.trim().parse().ok(),
            PropValue::Float(_) => None,
        }
    }
}

/// An event-log event rendered as XML: its record id (the read cursor) and the record.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct XmlEvent {
    /// `System/EventRecordID`.
    pub record_id: Option<u64>,
    /// The event as an [`EtwRecord`] (all properties as strings).
    pub record: EtwRecord,
}

/// Turns DNS-Client records into [`DnsEvent`]s (process left `None`: the caller resolves `pid`).
#[derive(Debug, Default)]
pub(crate) struct DnsClientParser {
    resolvers: HashMap<(u32, String), String>,
}

impl DnsClientParser {
    /// Feed one record; a completed query comes back as `(client pid, event)`.
    pub(crate) fn ingest(&mut self, r: &EtwRecord, source: &str) -> Option<(u32, DnsEvent)> {
        if r.provider != PROVIDER {
            return None;
        }
        match r.event_id {
            EV_SERVER_RESPONSE => {
                let client = r
                    .num("ClientPID")
                    .and_then(|p| u32::try_from(p).ok())
                    .unwrap_or(r.pid);
                let name = normalise_name(&r.text("QueryName")?);
                let server = r.text("DnsServerIpAddress").filter(|s| !s.is_empty())?;
                if self.resolvers.len() >= MAX_PENDING {
                    self.resolvers.clear();
                }
                self.resolvers.insert((client, name), server);
                None
            }
            EV_QUERY_COMPLETED => {
                let name = normalise_name(&r.text("QueryName")?);
                let status = r.num("QueryStatus").unwrap_or(0);
                let resolver = self.resolvers.remove(&(r.pid, name.clone()));
                let ev = DnsEvent {
                    ts: i64::try_from(r.ts_unix_ns / 1_000_000).unwrap_or(i64::MAX),
                    proc_: None,
                    name: Some(name),
                    name_hash: None,
                    qtype: r.num("QueryType").map(type_name),
                    rcode: Some(status_name(status)),
                    answers: r
                        .text("QueryResults")
                        .map(|s| parse_results(&s))
                        .unwrap_or_default(),
                    ttl: None,
                    resolver,
                    transport: DnsTransport::Unknown,
                    source: source.to_owned(),
                };
                Some((r.pid, ev))
            }
            _ => None,
        }
    }
}

/// Lower-case, without the trailing root dot.
pub(crate) fn normalise_name(name: &str) -> String {
    name.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// DNS record type number → mnemonic (`TYPE<n>` for the rest).
pub(crate) fn type_name(t: u64) -> String {
    let s = match t {
        1 => "A",
        2 => "NS",
        5 => "CNAME",
        6 => "SOA",
        12 => "PTR",
        15 => "MX",
        16 => "TXT",
        28 => "AAAA",
        33 => "SRV",
        35 => "NAPTR",
        39 => "DNAME",
        64 => "SVCB",
        65 => "HTTPS",
        255 => "ANY",
        _ => return format!("TYPE{t}"),
    };
    s.to_owned()
}

/// Windows DNS status (`DNS_ERROR_*` / Win32 error) → response code name.
pub(crate) fn status_name(status: u64) -> String {
    let s = match status {
        0 => "noerror",
        9001 => "formerr",
        9002 => "servfail",
        9003 => "nxdomain",
        9004 => "notimp",
        9005 => "refused",
        9501 => "nodata",
        1460 => "timeout",
        1223 => "cancelled",
        _ => return format!("status_{status}"),
    };
    s.to_owned()
}

/// `QueryResults` → answer strings: addresses (v4-mapped shown as IPv4) and record data; SOA (authority of a
/// negative answer) left out; duplicates dropped.
pub(crate) fn parse_results(results: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in results.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let answer = if let Some(rest) = item.strip_prefix("type:") {
            let rest = rest.trim_start();
            let (num, data) = rest.split_once(' ').unwrap_or((rest, ""));
            if num == "6" || data.trim().is_empty() {
                continue;
            }
            data.trim().trim_end_matches('.').to_owned()
        } else {
            match item.parse::<IpAddr>() {
                Ok(IpAddr::V6(v6)) => unmap(v6),
                Ok(ip) => ip.to_string(),
                Err(_) => item.to_owned(),
            }
        };
        if !out.contains(&answer) {
            out.push(answer);
        }
    }
    out
}

fn unmap(v6: Ipv6Addr) -> String {
    match v6.to_ipv4_mapped() {
        Some(v4) => v4.to_string(),
        None => v6.to_string(),
    }
}

/// Every `<Event>` in event-log XML (one rendered event, or `wevtutil qe /f:xml` output).
pub(crate) fn records_from_xml(xml: &str) -> Vec<XmlEvent> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<Event ").or_else(|| rest.find("<Event>")) {
        let body = &rest[start..];
        let Some(end) = body.find("</Event>") else {
            break;
        };
        if let Some(ev) = parse_event(&body[..end]) {
            out.push(ev);
        }
        rest = &body[end + "</Event>".len()..];
    }
    out
}

fn parse_event(ev: &str) -> Option<XmlEvent> {
    let provider = attr(ev, "<Provider ", "Name")?;
    let event_id = element(ev, "EventID")?.trim().parse().ok()?;
    let ts_unix_ns = attr(ev, "<TimeCreated ", "SystemTime")
        .and_then(|t| parse_system_time(&t))
        .unwrap_or(0);
    let pid = attr(ev, "<Execution ", "ProcessID")
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    let record_id = element(ev, "EventRecordID").and_then(|s| s.trim().parse().ok());
    let mut props = BTreeMap::new();
    let mut rest = ev;
    while let Some(i) = rest.find("<Data Name=") {
        let tag = &rest[i..];
        let Some(close) = tag.find('>') else { break };
        let open = &tag[..close];
        let name = quoted(&open["<Data Name=".len()..]).unwrap_or_default();
        if open.ends_with('/') {
            props.insert(name, PropValue::Str(String::new()));
            rest = &tag[close + 1..];
            continue;
        }
        let after = &tag[close + 1..];
        let Some(end) = after.find("</Data>") else {
            break;
        };
        props.insert(name, PropValue::Str(unescape(&after[..end])));
        rest = &after[end..];
    }
    Some(XmlEvent {
        record_id,
        record: EtwRecord {
            capture_id: 0,
            provider,
            event_id,
            ts_unix_ns,
            pid,
            props,
        },
    })
}

/// Text of the first `<tag>…</tag>`.
fn element<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let i = xml.find(&open)? + open.len();
    let end = xml[i..].find('<')?;
    Some(&xml[i..i + end])
}

/// Value of attribute `name` in the first element starting with `prefix`.
fn attr(xml: &str, prefix: &str, name: &str) -> Option<String> {
    let el = &xml[xml.find(prefix)?..];
    let el = &el[..el.find('>')?];
    let key = format!(" {name}=");
    let i = el.find(&key)? + key.len();
    quoted(&el[i..])
}

/// The `'…'` / `"…"` string at the start of `s`, unescaped.
fn quoted(s: &str) -> Option<String> {
    let q = s.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let inner = &s[1..];
    Some(unescape(&inner[..inner.find(q)?]))
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(semi) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let ent = &tail[1..semi];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => out.push(c),
            None => out.push_str(&tail[..=semi]),
        }
        rest = &tail[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// `2026-12-17T17:25:52.4476354Z` → unix ns (UTC; the event log always writes `Z`).
pub(crate) fn parse_system_time(s: &str) -> Option<u64> {
    let s = s.trim().strip_suffix('Z').unwrap_or(s.trim());
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let (hms, frac) = time.split_once('.').unwrap_or((time, ""));
    let mut t = hms.split(':').map(|x| x.parse::<i64>().ok());
    let (h, mi, sec) = (t.next()??, t.next()??, t.next()??);
    let digits: String = frac
        .chars()
        .take_while(char::is_ascii_digit)
        .take(9)
        .collect();
    let nanos: i64 = if digits.is_empty() {
        0
    } else {
        format!("{digits:0<9}").parse().ok()?
    };
    let secs = days_from_civil(y, m, day) * 86_400 + h * 3600 + mi * 60 + sec;
    u64::try_from(secs)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(u64::try_from(nanos).ok()?)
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

#[cfg(test)]
#[path = "windows_etw_tests.rs"]
mod tests;
