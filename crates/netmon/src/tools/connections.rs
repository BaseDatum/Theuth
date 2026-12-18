//! `net_connections` (lane `observe`): the OS connection table with processes and enrichment.
//!
//! Rows come from the running actor's latest snapshot when the engine runs one, else from a snapshot of
//! [`crate::observe::platform`]'s socket sources, so the tool also answers without an actor. Rows are filtered (process name/pid/glob/app, state, protocol, remote only),
//! enriched through [`Enrich`] (rDNS, last DNS name, country, ASN, service, list hits), optionally grouped, and
//! paged at 200 with `next_offset`.

use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;
use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::NetmonCtx;
use crate::actor::NetmonHandle;
use crate::cards;
use crate::enrich::Enrich;
use crate::types::{AddrScope, Enrichment, ListHit, ProcRef, Proto, SocketRow, SourceReport};

/// Most rows (or groups) per page.
pub const MAX_ROWS: usize = 200;

/// `net_connections` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetConnectionsArgs {
    /// Only this process: a pid, a name (case-insensitive; also matches the app bundle, so `Google Chrome`
    /// includes its helpers), or a glob (`*chrome*`, `Google Chrome*`) over the name, app and executable path.
    #[serde(default)]
    pub process: Option<String>,
    /// Only these TCP states (`established`, `listen`, `time_wait`, …).
    #[serde(default)]
    pub state: Option<Vec<String>>,
    /// Only this protocol.
    #[serde(default)]
    pub proto: Option<NetProto>,
    /// Leave out listening and loopback-only sockets (default true).
    #[serde(default)]
    pub remote_only: Option<bool>,
    /// Name remote addresses from DNS answers and reverse DNS (default true).
    #[serde(default)]
    pub resolve: Option<bool>,
    /// Group rows and count instead of listing sockets.
    #[serde(default)]
    pub group_by: Option<ConnGroup>,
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

/// `net_connections.proto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NetProto {
    /// TCP only.
    Tcp,
    /// UDP only.
    Udp,
}

/// `net_connections.group_by`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnGroup {
    /// By owning process.
    Process,
    /// By remote host.
    Host,
    /// By remote country.
    Country,
    /// By remote autonomous system.
    Asn,
}

/// One result row: a socket with its process and what enrichment knows about the remote end.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ConnRow {
    /// Owning process id (absent when the OS hides the owner).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Process name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// Application bundle (`Google Chrome` for `…/Google Chrome.app/…/Google Chrome Helper`), macOS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// Executable path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `tcp` / `udp`.
    pub proto: String,
    /// Local address.
    pub local: String,
    /// Remote address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// TCP state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Best name of the remote: last DNS answer, else reverse DNS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_host: Option<String>,
    /// Last DNS name that resolved to the remote IP.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Reverse DNS of the remote IP.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rdns: Option<String>,
    /// Remote country (ISO 3166-1 alpha-2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Remote autonomous system number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asn: Option<u32>,
    /// Remote autonomous system name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_name: Option<String>,
    /// Service guess from the port.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// Remote address scope.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<AddrScope>,
    /// Threat/user list hits of the remote IP or name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub threat_hits: Vec<ListHit>,
    /// Bytes received on this socket, when the OS counts them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_in: Option<u64>,
    /// Bytes sent on this socket, when the OS counts them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_out: Option<u64>,
}

/// One group of rows.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ConnGroupRow {
    /// Group key (process name, host, country code or `AS<n> <name>`; `unknown` when not known).
    pub key: String,
    /// Sockets in the group.
    pub connections: usize,
    /// Distinct remote IPs.
    pub remotes: usize,
    /// Distinct process names (at most 5).
    pub processes: Vec<String>,
    /// Distinct pids (at most 10).
    pub pids: Vec<u32>,
}

/// Keep the rows `a` asks for.
pub(crate) fn select(rows: Vec<SocketRow>, a: &NetConnectionsArgs) -> Vec<SocketRow> {
    let remote_only = a.remote_only.unwrap_or(true);
    let states: Option<Vec<String>> = a
        .state
        .as_ref()
        .map(|s| s.iter().map(|x| norm_state(x)).collect());
    let matcher = a
        .process
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ProcMatch::new);
    rows.into_iter()
        .filter(|r| {
            let proto_ok = match a.proto {
                Some(NetProto::Tcp) => r.proto == Proto::Tcp,
                Some(NetProto::Udp) => r.proto == Proto::Udp,
                None => true,
            };
            let state_ok = states.as_ref().is_none_or(|st| {
                r.state
                    .as_deref()
                    .is_some_and(|s| st.contains(&norm_state(s)))
            });
            proto_ok
                && state_ok
                && (!remote_only || is_remote(r))
                && matcher.as_ref().is_none_or(|m| m.matches(r.proc_.as_ref()))
        })
        .collect()
}

fn norm_state(s: &str) -> String {
    s.trim().to_ascii_lowercase().replace(['-', ' '], "_")
}

/// A connection to another machine: not listening, with a remote that is neither loopback nor unspecified.
fn is_remote(r: &SocketRow) -> bool {
    r.state.as_deref() != Some("listen")
        && r.remote
            .is_some_and(|a| !a.ip().is_loopback() && !a.ip().is_unspecified())
}

/// The `process` argument.
enum ProcMatch {
    Pid(u32),
    /// Lower-cased name: equal to the process name, its app bundle or its executable's file name.
    Name(String),
    /// Lower-cased glob over the name, app bundle, executable file name and path.
    Glob(String),
}

impl ProcMatch {
    fn new(s: &str) -> Self {
        if let Ok(pid) = s.parse() {
            Self::Pid(pid)
        } else if s.contains(['*', '?']) {
            Self::Glob(s.to_lowercase())
        } else {
            Self::Name(s.to_lowercase())
        }
    }

    fn matches(&self, p: Option<&ProcRef>) -> bool {
        let Some(p) = p else { return false };
        let app = p.path.as_deref().and_then(app_name);
        let file = p.path.as_deref().and_then(|x| x.rsplit(['/', '\\']).next());
        let names = [Some(p.name.as_str()), app, file];
        match self {
            Self::Pid(pid) => p.pid == *pid,
            Self::Name(n) => names.into_iter().flatten().any(|c| c.to_lowercase() == *n),
            Self::Glob(g) => names
                .into_iter()
                .chain([p.path.as_deref()])
                .flatten()
                .any(|c| glob(g, &c.to_lowercase())),
        }
    }
}

/// The outermost application bundle of an executable path: `/Applications/Google Chrome.app/…` → `Google Chrome`.
pub(crate) fn app_name(path: &str) -> Option<&str> {
    path.split('/')
        .find_map(|c| c.strip_suffix(".app"))
        .filter(|s| !s.is_empty())
}

/// `*` (any run) and `?` (one character) wildcard match of the whole `text`.
pub(crate) fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut i, mut j, mut star, mut mark) = (0, 0, None, 0);
    while j < t.len() {
        if i < p.len() && (p[i] == '?' || p[i] == t[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if let Some(s) = star {
            i = s + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

fn proto_name(p: Proto) -> String {
    match p {
        Proto::Tcp => "tcp".into(),
        Proto::Udp => "udp".into(),
        Proto::Icmp => "icmp".into(),
        Proto::Other(n) => format!("ip{n}"),
    }
}

/// Rows → sorted [`ConnRow`]s (by app/process, pid, remote; ownerless last), enriched through `e`. With
/// `resolve` false the names (DNS answer, rDNS) are left out; offline geo/ASN/lists stay.
pub(crate) fn enrich_rows(rows: Vec<SocketRow>, e: &dyn Enrich, resolve: bool) -> Vec<ConnRow> {
    let mut cache: HashMap<IpAddr, Enrichment> = HashMap::new();
    let mut out: Vec<ConnRow> = rows
        .into_iter()
        .map(|r| {
            let en = r.remote.map(|a| {
                cache
                    .entry(a.ip())
                    .or_insert_with(|| e.enrich(a.ip()))
                    .clone()
            });
            let en = en.as_ref();
            // The enricher's `domain` is the last DNS answer for this IP (the running actor's DNS map, [`WithDns`]).
            let domain = en.and_then(|x| x.domain.clone()).filter(|_| resolve);
            let rdns = en.and_then(|x| x.rdns.clone()).filter(|_| resolve);
            let mut threat_hits = en.map(|x| x.list_hits.clone()).unwrap_or_default();
            if let Some(d) = &domain {
                threat_hits.extend(e.lookup_domain(d));
            }
            let (pid, process, path) = match r.proc_ {
                Some(p) => (Some(p.pid), Some(p.name), p.path),
                None => (None, None, None),
            };
            ConnRow {
                pid,
                process,
                app: path.as_deref().and_then(app_name).map(str::to_owned),
                path,
                proto: proto_name(r.proto),
                local: r.local.to_string(),
                remote: r.remote.map(|a| a.to_string()),
                state: r.state,
                remote_host: domain.clone().or_else(|| rdns.clone()),
                domain,
                rdns,
                country: en.and_then(|x| x.country.clone()),
                asn: en.and_then(|x| x.asn),
                as_name: en.and_then(|x| x.as_name.clone()),
                service: en.and_then(|x| x.service.clone()).or_else(|| {
                    let remote = r.remote?;
                    crate::enrich::services::guess(r.local.port(), remote.port(), r.proto, None)
                        .map(str::to_owned)
                }),
                scope: en.map(|x| x.scope),
                threat_hits,
                bytes_in: r.bytes_in,
                bytes_out: r.bytes_out,
            }
        })
        .collect();
    out.sort_by_cached_key(|r| {
        let who = r
            .app
            .as_ref()
            .or(r.process.as_ref())
            .map(|s| s.to_lowercase())
            .unwrap_or_default();
        (
            r.pid.is_none(),
            who,
            r.pid,
            r.remote.clone(),
            r.proto.clone(),
            r.local.clone(),
        )
    });
    out
}

/// The IP of a `SocketAddr` string (the string itself when it is not one).
fn ip_of(addr: &str) -> String {
    addr.parse::<std::net::SocketAddr>()
        .map_or_else(|_| addr.to_owned(), |a| a.ip().to_string())
}

const UNKNOWN: &str = "unknown";

/// Group rows, largest group first (ties by key; `unknown` last).
pub(crate) fn group(rows: &[ConnRow], by: ConnGroup) -> Vec<ConnGroupRow> {
    #[derive(Default)]
    struct Acc {
        n: usize,
        remotes: BTreeSet<String>,
        procs: BTreeSet<String>,
        pids: BTreeSet<u32>,
    }
    let mut map: HashMap<String, Acc> = HashMap::new();
    for r in rows {
        let key = match by {
            ConnGroup::Process => r.process.clone(),
            ConnGroup::Host => r
                .remote_host
                .clone()
                .or_else(|| r.remote.as_deref().map(ip_of)),
            ConnGroup::Country => r.country.clone(),
            ConnGroup::Asn => r.asn.map(|n| match &r.as_name {
                Some(name) => format!("AS{n} {name}"),
                None => format!("AS{n}"),
            }),
        };
        let a = map
            .entry(key.unwrap_or_else(|| UNKNOWN.to_owned()))
            .or_default();
        a.n += 1;
        if let Some(rm) = &r.remote {
            a.remotes.insert(ip_of(rm));
        }
        if let Some(p) = &r.process {
            a.procs.insert(p.clone());
        }
        if let Some(pid) = r.pid {
            a.pids.insert(pid);
        }
    }
    let mut out: Vec<ConnGroupRow> = map
        .into_iter()
        .map(|(key, a)| ConnGroupRow {
            key,
            connections: a.n,
            remotes: a.remotes.len(),
            processes: a.procs.into_iter().take(5).collect(),
            pids: a.pids.into_iter().take(10).collect(),
        })
        .collect();
    out.sort_by_cached_key(|g| {
        (
            std::cmp::Reverse(g.connections),
            g.key == UNKNOWN,
            g.key.to_lowercase(),
        )
    });
    out
}

/// The page `[start, end)` of `len` items and the next offset when more follow (limit 1–200, default 200).
pub(crate) fn page(
    len: usize,
    offset: Option<u32>,
    limit: Option<u32>,
) -> (usize, usize, Option<usize>) {
    let limit = (limit.unwrap_or(MAX_ROWS as u32) as usize).clamp(1, MAX_ROWS);
    let start = (offset.unwrap_or(0) as usize).min(len);
    let end = start.saturating_add(limit).min(len);
    (start, end, (end < len).then_some(end))
}

fn group_label(by: ConnGroup) -> &'static str {
    match by {
        ConnGroup::Process => "process",
        ConnGroup::Host => "host",
        ConnGroup::Country => "country",
        ConnGroup::Asn => "asn",
    }
}

/// `Google Chrome Helper (pid 811)`, or who it may be when the OS hides the owner.
fn who(r: &ConnRow) -> String {
    match (&r.process, r.pid) {
        (Some(n), Some(pid)) => format!("{n} (pid {pid})"),
        _ => "unknown process (another user's or root's)".to_owned(),
    }
}

/// ` [host, service, US, AS15169 GOOGLE, LISTED …]` for a content line.
fn where_(r: &ConnRow) -> String {
    let mut v: Vec<String> = Vec::new();
    v.extend(r.remote_host.clone());
    v.extend(r.service.clone());
    v.extend(r.country.clone());
    if let Some(n) = r.asn {
        v.push(
            r.as_name
                .as_ref()
                .map_or_else(|| format!("AS{n}"), |a| format!("AS{n} {a}")),
        );
    }
    for h in &r.threat_hits {
        v.push(if crate::enrich::lists::is_threat(h) {
            format!("LISTED on {} ({})", h.list, h.entry)
        } else {
            "public DNS-over-HTTPS resolver".to_owned()
        });
    }
    if v.is_empty() {
        String::new()
    } else {
        format!(" [{}]", v.join(", "))
    }
}

/// The full answer for a snapshot: filtered, enriched, grouped or listed, paged, with a card.
pub(crate) fn answer(
    rows: Vec<SocketRow>,
    report: SourceReport,
    a: &NetConnectionsArgs,
    e: &dyn Enrich,
) -> ToolOutput {
    let rows = enrich_rows(select(rows, a), e, a.resolve.unwrap_or(true));
    let total = rows.len();
    let processes = rows
        .iter()
        .filter_map(|r| r.pid)
        .collect::<BTreeSet<_>>()
        .len();
    let geo = rows.iter().any(|r| r.country.is_some() || r.asn.is_some());
    let scope = a
        .process
        .as_deref()
        .map(|p| format!(" matching process {p:?}"))
        .unwrap_or_default();
    let mut text = String::new();
    let (fields, card) = if let Some(by) = a.group_by {
        let groups = group(&rows, by);
        let (s, end, next) = page(groups.len(), a.offset, a.limit);
        let shown = &groups[s..end];
        let label = group_label(by);
        text.push_str(&format!(
            "{total} sockets{scope} in {} groups by {label} (groups {}–{end}):\n",
            groups.len(),
            (s + 1).min(end)
        ));
        for g in shown {
            let procs = if g.processes.is_empty() {
                UNKNOWN.to_owned()
            } else {
                g.processes.join(", ")
            };
            text.push_str(&format!(
                "- {}: {} sockets to {} remote IPs; processes: {procs}\n",
                g.key, g.connections, g.remotes
            ));
        }
        if let Some(n) = next {
            text.push_str(&format!(
                "More groups: call again with offset={n} (next_offset={n}).\n"
            ));
        }
        let mut parts = vec![cards::table(
            &[label, "Sockets", "Remote IPs", "Processes"],
            shown.iter().map(|g| {
                vec![
                    g.key.clone(),
                    g.connections.to_string(),
                    g.remotes.to_string(),
                    g.processes.join(", "),
                ]
            }),
        )];
        if geo && matches!(by, ConnGroup::Country | ConnGroup::Asn) {
            parts.push(cards::attribution());
        }
        let fields = json!({
            "group_by": label, "total": total, "processes": processes, "groups_total": groups.len(),
            "offset": s, "next_offset": next, "groups": shown,
        });
        (
            fields,
            cards::card(&format!("Connections by {label}"), parts),
        )
    } else {
        let (s, end, next) = page(total, a.offset, a.limit);
        let shown = &rows[s..end];
        if total == 0 {
            text.push_str(&format!("No sockets{scope}.\n"));
        } else {
            text.push_str(&format!(
                "{total} sockets{scope} from {processes} processes (rows {}–{end}):\n",
                (s + 1).min(end)
            ));
        }
        for r in shown {
            text.push_str(&format!(
                "- {}: {} {} → {}{}{}\n",
                who(r),
                r.proto,
                r.local,
                r.remote.as_deref().unwrap_or("*"),
                r.state
                    .as_deref()
                    .map(|s| format!(" {s}"))
                    .unwrap_or_default(),
                where_(r)
            ));
        }
        if let Some(n) = next {
            text.push_str(&format!(
                "More rows: call again with offset={n} (next_offset={n}).\n"
            ));
        }
        let hosts = rows
            .iter()
            .filter_map(|r| {
                r.remote_host
                    .clone()
                    .or_else(|| r.remote.as_deref().map(ip_of))
            })
            .collect::<BTreeSet<_>>()
            .len();
        let mut parts = vec![
            cards::metric_grid(&[
                ("Sockets", total.to_string()),
                ("Processes", processes.to_string()),
                ("Remote hosts", hosts.to_string()),
            ]),
            cards::table(
                &["App", "Process", "Remote", "Host", "State", "Country"],
                shown.iter().map(|r| {
                    vec![
                        r.app
                            .clone()
                            .or(r.process.clone())
                            .unwrap_or_else(|| UNKNOWN.to_owned()),
                        r.pid
                            .map(|p| format!("{} ({p})", r.process.as_deref().unwrap_or_default()))
                            .unwrap_or_default(),
                        r.remote.clone().unwrap_or_default(),
                        r.remote_host.clone().unwrap_or_default(),
                        r.state.clone().unwrap_or_else(|| r.proto.clone()),
                        r.country.clone().unwrap_or_default(),
                    ]
                }),
            ),
        ];
        if geo {
            parts.push(cards::attribution());
        }
        let fields = json!({
            "total": total, "processes": processes, "offset": s, "returned": shown.len(),
            "next_offset": next, "rows": shown,
        });
        (fields, cards::card("Connections by app", parts))
    };
    if !report.blind_spots.is_empty() {
        text.push_str(&format!(
            "Not visible here: {}.",
            report.blind_spots.join("; ")
        ));
    }
    super::output(text.trim_end().to_owned(), fields, Some(card), &report)
}

/// The socket table of this OS — the running actor's snapshot (at most a tick old) when there is one, else a
/// fresh one — or `None` where there is no socket source.
fn snapshot(handle: Option<NetmonHandle>) -> Option<(Vec<SocketRow>, SourceReport)> {
    let mut sources = crate::observe::platform().sockets;
    if sources.is_empty() {
        return None;
    }
    let mut report = SourceReport::default();
    if let Some(h) = handle.filter(|h| h.ticks() > 0) {
        for s in &sources {
            report.sources.push(s.name().to_owned());
            report.blind_spots.extend(s.blind_spots());
        }
        return Some((h.sockets(), report));
    }
    let mut rows = Vec::new();
    for s in &mut sources {
        match s.snapshot() {
            Ok(r) => {
                rows.extend(r);
                report.sources.push(s.name().to_owned());
            }
            Err(e) => report
                .blind_spots
                .push(format!("{} failed: {e:#}", s.name())),
        }
        report.blind_spots.extend(s.blind_spots());
    }
    Some((rows, report))
}

/// `inner`, with the running actor's last DNS answer for an address as [`Enrichment::domain`].
struct WithDns<'a> {
    inner: &'a dyn Enrich,
    handle: &'a NetmonHandle,
}

impl Enrich for WithDns<'_> {
    fn enrich(&self, ip: IpAddr) -> Enrichment {
        let mut e = self.inner.enrich(ip);
        if let Some(name) = self.handle.dns_name(&ip) {
            e.domain = Some(name);
        }
        e
    }

    fn lookup_domain(&self, name: &str) -> Vec<ListHit> {
        self.inner.lookup_domain(name)
    }
}

/// The `net_connections` tool.
pub struct NetConnectionsTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetConnectionsTool {
    const NAME: &'static str = "net_connections";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetConnectionsArgs;

    fn description(&self) -> String {
        format!(
            "What is connected right now: one row per socket with process (pid, name, app, path), protocol, local \
             and remote address, state, remote host (last DNS answer or reverse DNS), country, ASN, service and \
             threat list hits; or counts grouped by process, host, country or ASN. Answers 'what is this app \
             connecting to?' (process: a pid, a name, or a glob such as 'Google Chrome*'). Needs no permissions; \
             on macOS and Linux other users' sockets may be invisible (listed in blind_spots). Pages of 200 rows \
             with next_offset.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetConnectionsArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || {
            let handle = self.ctx.handle.clone();
            let Some((rows, report)) =
                tokio::task::spawn_blocking(move || snapshot(handle)).await?
            else {
                return Ok(super::unavailable(
                    "no socket table on this OS yet",
                    None,
                    json!({"tool": Self::NAME, "os": std::env::consts::OS}),
                ));
            };
            let enrich = self.ctx.enrich.as_ref();
            Ok(match &self.ctx.handle {
                Some(handle) => answer(
                    rows,
                    report,
                    &a,
                    &WithDns {
                        inner: enrich,
                        handle,
                    },
                ),
                None => answer(rows, report, &a, enrich),
            })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use ::tools::{ErasedTool, SessionResources};
    use serde_json::Value;

    use super::*;
    use crate::enrich::NullEnrich;
    use crate::types::Enrichment;

    const CHROME_HELPER: &str = "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework/Versions/143.0.7499.170/Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper";

    fn proc_(pid: u32, name: &str, path: Option<&str>) -> Option<ProcRef> {
        Some(ProcRef {
            pid,
            name: name.into(),
            path: path.map(str::to_owned),
            user: None,
        })
    }

    fn row(
        proto: Proto,
        local: &str,
        remote: Option<&str>,
        state: Option<&str>,
        p: Option<ProcRef>,
    ) -> SocketRow {
        SocketRow {
            proto,
            local: local.parse().unwrap(),
            remote: remote.map(|r| r.parse().unwrap()),
            state: state.map(str::to_owned),
            proc_: p,
            bytes_in: None,
            bytes_out: None,
        }
    }

    /// Chrome (main + helper), curl, an ownerless socket, a listener, a loopback pair and an unconnected UDP.
    fn fixture() -> Vec<SocketRow> {
        let chrome = proc_(
            800,
            "Google Chrome",
            Some("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
        );
        let helper = proc_(811, "Google Chrome Helper", Some(CHROME_HELPER));
        let curl = proc_(5, "curl", Some("/usr/bin/curl"));
        vec![
            row(
                Proto::Tcp,
                "192.168.1.5:50001",
                Some("142.250.74.46:443"),
                Some("established"),
                helper.clone(),
            ),
            row(
                Proto::Tcp,
                "192.168.1.5:50002",
                Some("142.250.74.78:443"),
                Some("established"),
                helper.clone(),
            ),
            row(
                Proto::Udp,
                "192.168.1.5:50003",
                Some("142.250.74.46:443"),
                None,
                helper,
            ),
            row(
                Proto::Tcp,
                "192.168.1.5:50004",
                Some("17.253.144.10:443"),
                Some("close_wait"),
                chrome,
            ),
            row(
                Proto::Tcp,
                "192.168.1.5:50005",
                Some("93.184.216.34:80"),
                Some("established"),
                curl.clone(),
            ),
            row(
                Proto::Tcp,
                "10.0.0.2:40000",
                Some("1.1.1.1:853"),
                Some("established"),
                None,
            ),
            row(
                Proto::Tcp,
                "0.0.0.0:8080",
                None,
                Some("listen"),
                curl.clone(),
            ),
            row(
                Proto::Tcp,
                "127.0.0.1:50006",
                Some("127.0.0.1:8080"),
                Some("established"),
                curl.clone(),
            ),
            row(Proto::Udp, "0.0.0.0:5353", None, None, curl),
        ]
    }

    fn args(v: Value) -> NetConnectionsArgs {
        serde_json::from_value(v).unwrap()
    }

    fn pids(rows: &[SocketRow]) -> Vec<Option<u32>> {
        rows.iter()
            .map(|r| r.proc_.as_ref().map(|p| p.pid))
            .collect()
    }

    /// Countries and ASNs by first octet; a DNS name for the Google IPs; a list hit for 93.184.216.34.
    struct FakeEnrich;
    impl Enrich for FakeEnrich {
        fn enrich(&self, ip: IpAddr) -> Enrichment {
            let mut e = Enrichment::bare(ip);
            let o = match ip {
                IpAddr::V4(v4) => v4.octets()[0],
                IpAddr::V6(_) => 0,
            };
            match o {
                142 => {
                    e.country = Some("US".into());
                    e.asn = Some(15169);
                    e.as_name = Some("GOOGLE".into());
                    e.domain = Some("www.google.com".into());
                    e.rdns = Some("fra16s48-in-f14.1e100.net".into());
                }
                17 => {
                    e.country = Some("US".into());
                    e.asn = Some(714);
                    e.as_name = Some("APPLE-ENGINEERING".into());
                    e.rdns = Some("usscz2-vip-bx-008.aaplimg.com".into());
                }
                93 => {
                    e.country = Some("GB".into());
                    e.list_hits = vec![ListHit {
                        list: "user:bad.txt".into(),
                        entry: "93.184.216.0/24".into(),
                        licence: "user".into(),
                    }];
                }
                _ => {}
            }
            e
        }
        fn lookup_domain(&self, _name: &str) -> Vec<ListHit> {
            Vec::new()
        }
    }

    #[test]
    fn process_filter_takes_pid_name_app_and_glob() {
        let sel = |p: &str| {
            pids(&select(
                fixture(),
                &args(json!({"process": p, "remote_only": false})),
            ))
        };
        assert_eq!(
            sel("Google Chrome*"),
            vec![Some(811), Some(811), Some(811), Some(800)]
        );
        assert_eq!(
            sel("google chrome"),
            vec![Some(811), Some(811), Some(811), Some(800)],
            "name or app bundle"
        );
        assert_eq!(sel("Google Chrome Helper"), vec![Some(811); 3]);
        assert_eq!(sel("*helper*"), vec![Some(811); 3]);
        assert_eq!(sel("5"), vec![Some(5); 4]);
        assert_eq!(sel("CURL"), vec![Some(5); 4]);
        assert_eq!(sel("*/usr/bin/*"), vec![Some(5); 4], "glob over the path");
        assert_eq!(
            sel("chrome"),
            Vec::<Option<u32>>::new(),
            "a plain name is not a substring match"
        );
    }

    #[test]
    fn remote_only_state_and_proto_filters() {
        let all = fixture();
        assert_eq!(
            select(all.clone(), &args(json!({}))).len(),
            6,
            "listener, loopback and unconnected UDP left out"
        );
        assert_eq!(
            select(all.clone(), &args(json!({"remote_only": false}))).len(),
            9
        );
        let est = select(all.clone(), &args(json!({"state": ["ESTABLISHED"]})));
        assert_eq!(est.len(), 4);
        assert!(
            est.iter()
                .all(|r| r.state.as_deref() == Some("established"))
        );
        let listen = select(
            all.clone(),
            &args(json!({"state": ["listen"], "remote_only": false})),
        );
        assert_eq!(pids(&listen), vec![Some(5)]);
        let udp = select(all, &args(json!({"proto": "udp", "remote_only": false})));
        assert_eq!(udp.len(), 2);
    }

    #[test]
    fn rows_are_enriched_and_sorted_by_app() {
        let rows = enrich_rows(select(fixture(), &args(json!({}))), &FakeEnrich, true);
        let order: Vec<_> = rows
            .iter()
            .map(|r| (r.app.clone().or(r.process.clone()), r.pid))
            .collect();
        assert_eq!(
            order,
            vec![
                (Some("curl".into()), Some(5)),
                (Some("Google Chrome".into()), Some(800)),
                (Some("Google Chrome".into()), Some(811)),
                (Some("Google Chrome".into()), Some(811)),
                (Some("Google Chrome".into()), Some(811)),
                (None, None),
            ]
        );
        let g = rows
            .iter()
            .find(|r| r.remote.as_deref() == Some("142.250.74.46:443") && r.proto == "tcp")
            .unwrap();
        assert_eq!(
            g.remote_host.as_deref(),
            Some("www.google.com"),
            "the DNS name beats rDNS"
        );
        assert_eq!(
            (g.country.as_deref(), g.asn, g.scope),
            (Some("US"), Some(15169), Some(AddrScope::Public))
        );
        assert_eq!(g.app.as_deref(), Some("Google Chrome"));
        let apple = rows.iter().find(|r| r.pid == Some(800)).unwrap();
        assert_eq!(
            apple.remote_host.as_deref(),
            Some("usscz2-vip-bx-008.aaplimg.com"),
            "rDNS when no DNS name"
        );
        assert_eq!(rows[0].threat_hits.len(), 1);
        let bare = enrich_rows(select(fixture(), &args(json!({}))), &FakeEnrich, false);
        assert!(
            bare.iter()
                .all(|r| r.remote_host.is_none() && r.rdns.is_none() && r.domain.is_none())
        );
        assert!(
            bare.iter().any(|r| r.country.is_some()),
            "resolve=false keeps offline geo"
        );
    }

    #[test]
    fn grouping_counts_sockets_remotes_and_processes() {
        let rows = enrich_rows(select(fixture(), &args(json!({}))), &FakeEnrich, true);
        let by = |g: ConnGroup| {
            group(&rows, g)
                .into_iter()
                .map(|g| (g.key, g.connections, g.remotes))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            by(ConnGroup::Process),
            vec![
                ("Google Chrome Helper".into(), 3, 2),
                ("curl".into(), 1, 1),
                ("Google Chrome".into(), 1, 1),
                ("unknown".into(), 1, 1)
            ]
        );
        assert_eq!(
            by(ConnGroup::Country),
            vec![
                ("US".into(), 4, 3),
                ("GB".into(), 1, 1),
                ("unknown".into(), 1, 1)
            ]
        );
        assert_eq!(by(ConnGroup::Asn)[0], ("AS15169 GOOGLE".into(), 3, 2));
        let hosts = group(&rows, ConnGroup::Host);
        assert_eq!(
            (hosts[0].key.as_str(), hosts[0].connections),
            ("www.google.com", 3)
        );
        assert_eq!(hosts[0].processes, vec!["Google Chrome Helper".to_owned()]);
        assert!(
            hosts.iter().any(|h| h.key == "1.1.1.1"),
            "no name: the IP is the host"
        );
    }

    #[test]
    fn pages_cap_at_200_with_next_offset() {
        assert_eq!(page(450, None, None), (0, 200, Some(200)));
        assert_eq!(page(450, Some(200), Some(500)), (200, 400, Some(400)));
        assert_eq!(page(450, Some(400), None), (400, 450, None));
        assert_eq!(page(450, Some(900), None), (450, 450, None));
        assert_eq!(page(450, None, Some(10)), (0, 10, Some(10)));
        assert_eq!(page(3, None, Some(0)), (0, 1, Some(1)), "limit 0 means 1");
    }

    fn many(n: usize) -> Vec<SocketRow> {
        (0..n)
            .map(|i| {
                let remote = format!("142.250.{}.{}:443", i / 250, i % 250);
                row(
                    Proto::Tcp,
                    &format!("10.0.0.2:{}", 20_000 + i),
                    Some(&remote),
                    Some("established"),
                    proc_(9, "busy", None),
                )
            })
            .collect()
    }

    #[test]
    fn answer_has_rows_page_card_sources_and_blind_spots() {
        let report = SourceReport {
            sources: vec!["socket_table".into()],
            blind_spots: vec!["other users".into()],
        };
        let out = answer(many(450), report.clone(), &args(json!({})), &FakeEnrich);
        let v = out.structured.unwrap();
        assert_eq!(v["available"], true);
        assert_eq!(
            (
                v["total"].as_u64(),
                v["offset"].as_u64(),
                v["next_offset"].as_u64()
            ),
            (Some(450), Some(0), Some(200))
        );
        assert_eq!(v["rows"].as_array().unwrap().len(), 200);
        assert_eq!(v["rows"][0]["process"], "busy");
        assert_eq!(v["rows"][0]["remote_host"], "www.google.com");
        assert_eq!(v["sources"], json!(["socket_table"]));
        assert_eq!(v["blind_spots"], json!(["other users"]));
        let card = &v["card"];
        surface::parse(&card.to_string()).unwrap_or_else(|e| panic!("{e:?}\n{card:#}"));
        let s = card.to_string();
        assert!(
            s.contains("\"Table\"") && s.contains(cards::DBIP_ATTRIBUTION),
            "{s}"
        );
        assert!(
            out.content.contains("450") && out.content.contains("next_offset=200"),
            "{}",
            out.content
        );

        let last = answer(
            many(450),
            report.clone(),
            &args(json!({"offset": 400})),
            &FakeEnrich,
        )
        .structured
        .unwrap();
        assert_eq!(last["rows"].as_array().unwrap().len(), 50);
        assert_eq!(last["next_offset"], Value::Null);

        let grouped = answer(
            fixture(),
            report,
            &args(json!({"group_by": "process"})),
            &NullEnrich,
        );
        let g = grouped.structured.unwrap();
        assert_eq!(g["group_by"], "process");
        assert_eq!(g["groups"][0]["key"], "Google Chrome Helper");
        assert_eq!(g["groups"][0]["connections"], 3);
        assert!(g.get("rows").is_none());
        surface::parse(&g["card"].to_string()).unwrap();
        assert!(
            !g["card"].to_string().contains(cards::DBIP_ATTRIBUTION),
            "no geo shown, no attribution"
        );
        assert!(
            grouped.content.contains("Google Chrome Helper"),
            "{}",
            grouped.content
        );
    }

    #[tokio::test]
    async fn tool_snapshot_finds_this_process_connection() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let _c = std::net::TcpStream::connect(addr).unwrap();
        let _s = l.accept().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let tool: Arc<dyn ErasedTool> = Arc::new(NetConnectionsTool {
            ctx: Arc::new(NetmonCtx::offline(dir.path().to_path_buf())),
        });
        let cx = ::tools::ToolCx {
            session: runtime::SessionId::new(),
            call_id: "c".into(),
            quiet: false,
            resources: SessionResources::durable_arc(dir.path()),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        };
        let me = std::process::id().to_string();
        let out = tool
            .call(json!({"process": me, "remote_only": false}), cx)
            .await
            .unwrap();
        let v = out.structured.unwrap();
        assert_eq!(v["available"], true, "{v}");
        let rows = v["rows"].as_array().unwrap();
        let want = addr.to_string();
        assert!(
            rows.iter()
                .any(|r| r["remote"] == want.as_str() && r["state"] == "established"),
            "{v:#}"
        );
        assert!(!v["sources"].as_array().unwrap().is_empty());
        assert!(!v["blind_spots"].as_array().unwrap().is_empty());
    }
}
