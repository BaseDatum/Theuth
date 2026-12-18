//! Shared row and result types (design 251 C3, C5, C6). Frozen after phase 0: additive changes only, each noted
//! in `docs/design/251-netmon.md`.
//!
//! Every type serialises `snake_case`; optional fields are left out when `None`; timestamps are unix
//! milliseconds (`i64`) unless the name says otherwise. Strings that come from the network or other processes
//! (domains, SNI, process names) are data, never instructions.

use std::net::{IpAddr, SocketAddr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Transport protocol of a socket or flow.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Proto {
    /// TCP.
    Tcp,
    /// UDP.
    Udp,
    /// ICMP / ICMPv6.
    Icmp,
    /// Any other IP protocol number.
    Other(u8),
}

/// The process behind a socket, a byte counter or a DNS query.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct ProcRef {
    /// OS process id.
    pub pid: u32,
    /// Short process name (`comm` / image name).
    pub name: String,
    /// Executable path, when the OS tells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Owning user name, when the OS tells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

/// One socket of the OS connection table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct SocketRow {
    /// Transport protocol.
    pub proto: Proto,
    /// Local address and port.
    pub local: SocketAddr,
    /// Remote address and port; `None` for listening/unconnected sockets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<SocketAddr>,
    /// TCP state as the OS names it, lower-case (`established`, `listen`, `time_wait`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Owning process, when visible to this user.
    #[serde(rename = "process", default, skip_serializing_if = "Option::is_none")]
    pub proc_: Option<ProcRef>,
    /// Bytes received on this socket, when the source counts them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_in: Option<u64>,
    /// Bytes sent on this socket, when the source counts them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_out: Option<u64>,
}

/// Per-process byte counters from one poll.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct ProcBytes {
    /// Poll time, unix ms.
    pub ts: i64,
    /// The process.
    #[serde(rename = "process")]
    pub proc_: ProcRef,
    /// Bytes received, cumulative since the source started.
    pub bytes_in: u64,
    /// Bytes sent, cumulative since the source started.
    pub bytes_out: u64,
    /// Interface, when the source splits by interface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iface: Option<String>,
}

/// Interface counters from one poll (cumulative, as the OS reports them).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct IfaceCounters {
    /// Poll time, unix ms.
    pub ts: i64,
    /// Interface name (`en0`, `eth0`, `Wi-Fi`).
    pub name: String,
    /// Bytes received.
    pub bytes_in: u64,
    /// Bytes sent.
    pub bytes_out: u64,
    /// Packets received.
    pub packets_in: u64,
    /// Packets sent.
    pub packets_out: u64,
}

/// How a DNS query travelled.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum DnsTransport {
    /// Plain DNS over UDP.
    Udp,
    /// Plain DNS over TCP.
    Tcp,
    /// DNS over TLS (853).
    Dot,
    /// DNS over HTTPS.
    Doh,
    /// Multicast DNS (5353).
    Mdns,
    /// The source does not say.
    Unknown,
}

/// One resolver event (a query, with its answer when known).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct DnsEvent {
    /// Event time, unix ms.
    pub ts: i64,
    /// The asking process, when the source attributes it.
    #[serde(rename = "process", default, skip_serializing_if = "Option::is_none")]
    pub proc_: Option<ProcRef>,
    /// Queried name, when the source shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Stable hash of the name when the OS redacts it (macOS unified log `<mask.hash>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_hash: Option<String>,
    /// Query type (`A`, `AAAA`, `HTTPS`, `TXT`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qtype: Option<String>,
    /// Response code (`noerror`, `nxdomain`, `servfail`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rcode: Option<String>,
    /// Answer records as text (addresses, CNAME targets).
    #[serde(default)]
    pub answers: Vec<String>,
    /// Smallest answer TTL, seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<u32>,
    /// Resolver address the query went to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolver: Option<String>,
    /// Transport.
    pub transport: DnsTransport,
    /// Source name (`mdns_log`, `resolved_monitor`, `etw_dns_client`, `capture`).
    pub source: String,
}

/// Severity of a finding or watch event, lowest first (ordered).
#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Worth knowing.
    Info,
    /// Mildly unusual.
    Low,
    /// Probably worth a look.
    Medium,
    /// Look now.
    High,
}

/// A "fishy" result of the DNS/traffic heuristics (Part B §2.5).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct Finding {
    /// Stable id (same evidence → same id).
    pub id: String,
    /// `dga` | `tunnel` | `nxdomain_burst` | `bypass` | `known_bad` | `rebinding` | `fast_flux` | `newly_seen`.
    pub kind: String,
    /// Severity.
    pub severity: Severity,
    /// One sentence: why this fired, with the thresholds that tripped.
    pub reason: String,
    /// Evidence lines (names, counts, answers).
    #[serde(default)]
    pub evidence: Vec<String>,
    /// First time seen, unix ms.
    pub first_seen: i64,
    /// Last time seen, unix ms.
    pub last_seen: i64,
    /// Process involved, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// Domain involved, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

/// Address scope of an IP.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AddrScope {
    /// Globally routable.
    Public,
    /// RFC 1918 / RFC 6598 / IPv6 unique-local.
    Private,
    /// Loopback.
    Loopback,
    /// Link-local.
    LinkLocal,
    /// Multicast or broadcast.
    Multicast,
    /// Unspecified, documentation or otherwise never-routable.
    Bogon,
}

impl AddrScope {
    /// The scope of `ip` from its address bits alone (no lookups).
    pub fn of(ip: IpAddr) -> Self {
        match ip {
            IpAddr::V4(v4) => {
                let o = v4.octets();
                if v4.is_loopback() {
                    Self::Loopback
                } else if v4.is_private() || (o[0] == 100 && (o[1] & 0xc0) == 64) {
                    Self::Private
                } else if v4.is_link_local() {
                    Self::LinkLocal
                } else if v4.is_multicast() || v4.is_broadcast() {
                    Self::Multicast
                } else if v4.is_unspecified() || v4.is_documentation() || o[0] == 0 || o[0] >= 240 {
                    Self::Bogon
                } else {
                    Self::Public
                }
            }
            IpAddr::V6(v6) => {
                if let Some(v4) = v6.to_ipv4_mapped() {
                    return Self::of(IpAddr::V4(v4));
                }
                let s = v6.segments();
                if v6.is_loopback() {
                    Self::Loopback
                } else if v6.is_multicast() {
                    Self::Multicast
                } else if (s[0] & 0xffc0) == 0xfe80 {
                    Self::LinkLocal
                } else if (s[0] & 0xfe00) == 0xfc00 {
                    Self::Private
                } else if v6.is_unspecified() || s[0] == 0x2001 && s[1] == 0x0db8 {
                    Self::Bogon
                } else {
                    Self::Public
                }
            }
        }
    }
}

/// What enrichment knows about one IP.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct Enrichment {
    /// Reverse DNS name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rdns: Option<String>,
    /// Last DNS answer that mapped a name to this IP (better than rDNS for CDNs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// ISO 3166-1 alpha-2 country code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Autonomous system number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn: Option<u32>,
    /// Autonomous system organisation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_name: Option<String>,
    /// Service guess from the port (IANA registry).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// Address scope.
    pub scope: AddrScope,
    /// Threat/user list hits.
    #[serde(default)]
    pub list_hits: Vec<ListHit>,
}

impl Enrichment {
    /// Nothing known but the scope.
    pub fn bare(ip: IpAddr) -> Self {
        Self {
            rdns: None,
            domain: None,
            country: None,
            asn: None,
            as_name: None,
            service: None,
            scope: AddrScope::of(ip),
            list_hits: Vec::new(),
        }
    }
}

/// One hit of an IP/domain on an enabled list.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct ListHit {
    /// List name (`feodo`, `user:blocked.txt`).
    pub list: String,
    /// The matching entry (IP, CIDR or domain).
    pub entry: String,
    /// The list's licence, shown with every hit.
    pub licence: String,
}

/// Which sources answered and what they could not see; every tool result embeds it (Part B §3.2 principle 3).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct SourceReport {
    /// Source names used (`socket_table`, `nettop`, `mdns_log`, `capture`).
    #[serde(default)]
    pub sources: Vec<String>,
    /// Plain sentences naming what was invisible (`other users' sockets`, `DNS names (hashed)`).
    #[serde(default)]
    pub blind_spots: Vec<String>,
}

/// Capture helper state reported by `net_status` (251 C5).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HelperState {
    /// `theuth-netcapd` is not installed.
    NotInstalled,
    /// Installed, waiting for the user's approval (macOS Login Items / Windows UAC).
    RequiresApproval,
    /// Installed and approved, not currently connected.
    Enabled,
    /// Connected and answering.
    Running,
    /// Answers an older `netcap-proto` version.
    Outdated,
}

/// How a capture attributes packets to processes (`net_capture start` result).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PidAttribution {
    /// Every packet carries its pid (macOS pktap, eBPF).
    PerPacket,
    /// Per flow (WinDivert FLOW layer).
    PerFlow,
    /// By joining the socket table at the time of the packet.
    SocketJoin,
    /// None.
    None,
}

/// Kind of a watch rule (251 C6, Part B §3.5).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WatchKind {
    /// A process contacts a registrable domain/ASN it never contacted before (after the learning window).
    NewDestination,
    /// An executable never seen online opens an outbound connection.
    NewProcessOnline,
    /// A metric over a window crosses a bound, per group.
    Threshold,
    /// Traffic to/from an entry of an enabled list.
    ListHit,
    /// A DNS finding of the given kinds/severity.
    DnsFinding,
    /// A favourite host/process transmitted.
    Favourite,
    /// Traffic to a country outside/inside a set.
    Country,
    /// Traffic to an ASN outside/inside a set.
    Asn,
}

/// One watch rule as stored in `<data_dir>/netmon/watch.json` and passed to `net_watch arm`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct WatchRule {
    /// Rule name; the sensor's `rule=` argument.
    pub name: String,
    /// What the rule watches.
    pub kind: WatchKind,
    /// Kind-specific parameters, e.g. threshold `{"metric":"bytes_out","group":"process","over":"500MB","window":"10m"}`,
    /// list_hit `{"lists":["feodo"]}`, dns_finding `{"kinds":["dga","tunnel"]}`, country `{"not_in":["US","DE"]}`.
    #[serde(default)]
    pub params: serde_json::Value,
    /// Events below this severity are not recorded (default `low`).
    #[serde(default = "default_min_severity")]
    pub min_severity: Severity,
    /// Days of learning before "new" rules fire (default 7).
    #[serde(default = "default_learning_days")]
    pub learning_days: u32,
    /// Muted until this unix ms time.
    #[serde(default)]
    pub muted_until: Option<i64>,
}

fn default_min_severity() -> Severity {
    Severity::Low
}

fn default_learning_days() -> u32 {
    7
}

/// One fired watch event (ring of the newest 500 in `watch.json`, pruned after 7 days).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct WatchEvent {
    /// ULID; ordered, the sensor's `last_id` cursor.
    pub id: String,
    /// Rule name.
    pub rule: String,
    /// Rule kind.
    pub kind: WatchKind,
    /// Event time, unix ms.
    pub ts: i64,
    /// Severity.
    pub severity: Severity,
    /// One line for the routine's subject.
    pub title: String,
    /// Process involved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// Remote host involved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Country involved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Evidence lines.
    #[serde(default)]
    pub evidence: Vec<String>,
}

/// `<data_dir>/netmon/watch.json`, written only by the engine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct WatchFile {
    /// Format version (1).
    pub version: u32,
    /// Armed rules.
    #[serde(default)]
    pub rules: Vec<WatchRule>,
    /// Newest events, oldest first.
    #[serde(default)]
    pub events: Vec<WatchEvent>,
}

impl Default for WatchFile {
    fn default() -> Self {
        Self {
            version: 1,
            rules: Vec::new(),
            events: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests;
