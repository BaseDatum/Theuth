//! Threat and user lists (251 A1.6, C7): a registry of licence-compatible public lists, downloaded at runtime
//! (never bundled, mirrored or re-hosted) into `<data_dir>/netmon/lists/<id>.txt` with `lists/index.json`
//! (source URL, licence, fetched, sha256, entries), plus the user's own files added with `net_lists add_file`.
//!
//! Matching: IPs by longest CIDR prefix, domains by exact host or any parent down to the registrable domain
//! (so an entry `evil.example` hits `a.b.evil.example`, and nothing matches on a bare public suffix), ASNs by
//! number (Spamhaus ASN-DROP). Lists that need a key (URLhaus, ThreatFox) use the user's own abuse.ch Auth-Key
//! from the vault; without it they are listed with instructions and never downloaded.
//!
//! Automatic refresh of enabled lists happens at most once a day; `net_lists update` refreshes on demand and
//! reports how many entries were added and removed.

use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::types::ListHit;

/// How a list file is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// One IP, CIDR or `a-b` range per line; `#` comments (also trailing).
    Ips,
    /// One domain per line (subdomains implied); `#` comments.
    Domains,
    /// hosts file lines `0.0.0.0 name [name…]`.
    Hosts,
    /// Spamhaus DROP JSON lines `{"cidr": …}`.
    SpamhausCidrJson,
    /// Spamhaus ASN-DROP JSON lines `{"asn": …}`.
    SpamhausAsnJson,
    /// User lists (Sniffnet-style): any of IP / CIDR / range / domain / hosts line, one per line.
    Mixed,
}

/// One list theuth knows how to fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListDef {
    /// Stable id (`feodo`); also the file name.
    pub id: &'static str,
    /// Human title.
    pub title: &'static str,
    /// Download URLs; `{key}` is replaced by the user's key for keyed lists.
    pub urls: &'static [&'static str],
    /// File format.
    pub format: Format,
    /// What the entries are (`ip`, `domain`, `asn`, `ip+domain`).
    pub kind: &'static str,
    /// Licence (SPDX id where there is one).
    pub licence: &'static str,
    /// Where the licence / terms are.
    pub licence_url: &'static str,
    /// Attribution shown with the list and its hits.
    pub attribution: &'static str,
    /// On unless the user turns it off.
    pub default_enabled: bool,
    /// Vault secret with the user's key, for keyed lists.
    pub key_secret: Option<&'static str>,
    /// Shown with the list.
    pub note: Option<&'static str>,
}

/// Every built-in list. Default-enabled lists are CC0 / MIT / GPL data only (251 A1.6).
pub const REGISTRY: &[ListDef] = &[
    ListDef {
        id: "feodo",
        title: "abuse.ch Feodo Tracker botnet C2 IP blocklist",
        urls: &["https://feodotracker.abuse.ch/downloads/ipblocklist.txt"],
        format: Format::Ips,
        kind: "ip",
        licence: "CC0-1.0",
        licence_url: "https://abuse.ch/terms-of-use/",
        attribution: "abuse.ch Feodo Tracker",
        default_enabled: true,
        key_secret: None,
        note: None,
    },
    ListDef {
        id: "sslbl",
        title: "abuse.ch SSLBL botnet C2 IP blacklist",
        urls: &["https://sslbl.abuse.ch/blacklist/sslipblacklist.txt"],
        format: Format::Ips,
        kind: "ip",
        licence: "CC0-1.0",
        licence_url: "https://abuse.ch/terms-of-use/",
        attribution: "abuse.ch SSLBL",
        // Off by default: an empty list would only cost a daily download.
        default_enabled: false,
        key_secret: None,
        note: Some(
            "upstream marked this list deprecated on 2025-01-03; it currently has no entries (off by default)",
        ),
    },
    ListDef {
        id: "hagezi-tif",
        title: "HaGeZi Threat Intelligence Feeds (domains)",
        urls: &[
            "https://raw.githubusercontent.com/hagezi/dns-blocklists/main/wildcard/tif-onlydomains.txt",
        ],
        format: Format::Domains,
        kind: "domain",
        licence: "GPL-3.0",
        licence_url: "https://github.com/hagezi/dns-blocklists/blob/main/LICENSE",
        attribution: "HaGeZi DNS blocklists (github.com/hagezi/dns-blocklists)",
        default_enabled: true,
        key_secret: None,
        note: None,
    },
    ListDef {
        id: DOH_LIST_ID,
        title: "Public DNS-over-HTTPS servers (domains + IPs)",
        urls: &[
            "https://raw.githubusercontent.com/dibdot/DoH-IP-blocklists/master/doh-domains.txt",
            "https://raw.githubusercontent.com/dibdot/DoH-IP-blocklists/master/doh-ipv4.txt",
            "https://raw.githubusercontent.com/dibdot/DoH-IP-blocklists/master/doh-ipv6.txt",
        ],
        format: Format::Mixed,
        kind: "ip+domain",
        licence: "GPL-3.0",
        licence_url: "https://github.com/dibdot/DoH-IP-blocklists/blob/master/LICENSE",
        attribution: "dibdot DoH-IP-blocklists (github.com/dibdot/DoH-IP-blocklists)",
        default_enabled: true,
        key_secret: None,
        note: Some(
            "not a threat list: a hit means a public DoH resolver (used for the DNS bypass check)",
        ),
    },
    ListDef {
        id: "stevenblack",
        title: "StevenBlack hosts (ads + malware)",
        urls: &["https://raw.githubusercontent.com/StevenBlack/hosts/master/hosts"],
        format: Format::Hosts,
        kind: "domain",
        licence: "MIT",
        licence_url: "https://github.com/StevenBlack/hosts/blob/master/license.txt",
        attribution: "StevenBlack/hosts (upstream sources carry their own terms)",
        default_enabled: false,
        key_secret: None,
        note: Some("mostly advertising and tracking hosts: noisy as a threat signal"),
    },
    ListDef {
        id: "spamhaus-drop",
        title: "Spamhaus DROP / DROPv6 (hijacked and criminal netblocks)",
        urls: &[
            "https://www.spamhaus.org/drop/drop_v4.json",
            "https://www.spamhaus.org/drop/drop_v6.json",
        ],
        format: Format::SpamhausCidrJson,
        kind: "ip",
        licence: "Spamhaus DROP terms (not reviewed)",
        licence_url: "https://www.spamhaus.org/blocklists/do-not-route-or-peer/",
        attribution: "Spamhaus DROP",
        default_enabled: false,
        key_secret: None,
        note: Some("read the Spamhaus terms at the licence URL before enabling"),
    },
    ListDef {
        id: "spamhaus-asndrop",
        title: "Spamhaus ASN-DROP (criminal autonomous systems)",
        urls: &["https://www.spamhaus.org/drop/asndrop.json"],
        format: Format::SpamhausAsnJson,
        kind: "asn",
        licence: "Spamhaus DROP terms (not reviewed)",
        licence_url: "https://www.spamhaus.org/blocklists/do-not-route-or-peer/",
        attribution: "Spamhaus ASN-DROP",
        default_enabled: false,
        key_secret: None,
        note: Some("read the Spamhaus terms at the licence URL before enabling"),
    },
    ListDef {
        id: "urlhaus",
        title: "abuse.ch URLhaus malware hosts",
        urls: &["https://urlhaus-api.abuse.ch/v2/files/exports/{key}/hostfile.txt"],
        format: Format::Hosts,
        kind: "domain",
        licence: "CC0-1.0 (abuse.ch terms; Auth-Key required)",
        licence_url: "https://abuse.ch/terms-of-use/",
        attribution: "abuse.ch URLhaus",
        default_enabled: false,
        key_secret: Some("netmon.urlhaus.key"),
        note: None,
    },
    ListDef {
        id: "threatfox",
        title: "abuse.ch ThreatFox IOC hosts",
        urls: &["https://threatfox-api.abuse.ch/v2/files/exports/{key}/hostfile.txt"],
        format: Format::Hosts,
        kind: "domain",
        licence: "CC0-1.0 (abuse.ch terms; Auth-Key required)",
        licence_url: "https://abuse.ch/terms-of-use/",
        attribution: "abuse.ch ThreatFox",
        default_enabled: false,
        key_secret: Some("netmon.threatfox.key"),
        note: None,
    },
];

/// The built-in list `id`.
pub fn def(id: &str) -> Option<&'static ListDef> {
    REGISTRY.iter().find(|d| d.id == id)
}

/// How to add a keyed list's key (no value ever passes through the model).
pub fn key_hint(def: &ListDef) -> Option<String> {
    def.key_secret.map(|s| {
        format!(
            "{} needs your own free abuse.ch Auth-Key (create one at https://auth.abuse.ch/). Add it with \
             secret_request name=`{s}` (you type the value; the model never sees it), then run net_lists \
             action=enable list={}.",
            def.title, def.id
        )
    })
}

/// Largest list download / user file accepted.
pub const MAX_LIST_BYTES: usize = 64 << 20;
/// Least time between automatic refreshes of one list.
pub const AUTO_REFRESH: Duration = Duration::from_secs(86_400);
/// Least time between two automatic refresh checks in one process.
const AUTO_CHECK: Duration = Duration::from_secs(3600);
/// Licence shown for the user's own lists.
pub const USER_LICENCE: &str = "user's own list";
const INDEX: &str = "index.json";

/// Id of the public DNS-over-HTTPS resolver list: a hit names a DoH resolver (the DNS bypass check), not a threat.
pub const DOH_LIST_ID: &str = "doh";

/// Whether `hit` is a threat-list hit (every list but [`DOH_LIST_ID`]).
pub fn is_threat(hit: &ListHit) -> bool {
    hit.list != DOH_LIST_ID
}

// ----- registrable domain -----

// ----- sets -----

/// FNV-1a 64 of `s` (stable, fast; collisions over a list of a million domains are ~1e-7).
fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// CIDR set with longest-prefix match: one hash set per prefix length, probed from the longest.
#[derive(Debug, Default, Clone)]
pub struct CidrSet {
    v4: BTreeMap<u8, HashSet<u32>>,
    v6: BTreeMap<u8, HashSet<u128>>,
    len: usize,
}

fn mask4(len: u8) -> u32 {
    if len == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(len))
    }
}

fn mask6(len: u8) -> u128 {
    if len == 0 {
        0
    } else {
        u128::MAX << (128 - u32::from(len))
    }
}

fn canon(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

impl CidrSet {
    /// Add `net` (host bits are cleared).
    pub fn insert(&mut self, net: IpNet) {
        let fresh = match net.trunc() {
            IpNet::V4(n) => self
                .v4
                .entry(n.prefix_len())
                .or_default()
                .insert(u32::from(n.network())),
            IpNet::V6(n) => self
                .v6
                .entry(n.prefix_len())
                .or_default()
                .insert(u128::from(n.network())),
        };
        self.len += usize::from(fresh);
    }

    /// Number of networks.
    pub fn len(&self) -> usize {
        self.len
    }

    /// No networks.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The most specific network containing `ip` (IPv4-mapped IPv6 is matched as IPv4).
    pub fn longest_match(&self, ip: IpAddr) -> Option<IpNet> {
        match canon(ip) {
            IpAddr::V4(v4) => {
                let a = u32::from(v4);
                self.v4
                    .iter()
                    .rev()
                    .find(|(l, s)| s.contains(&(a & mask4(**l))))
                    .map(|(l, _)| {
                        IpNet::V4(Ipv4Net::new((a & mask4(*l)).into(), *l).expect("prefix ≤ 32"))
                    })
            }
            IpAddr::V6(v6) => {
                let a = u128::from(v6);
                self.v6
                    .iter()
                    .rev()
                    .find(|(l, s)| s.contains(&(a & mask6(**l))))
                    .map(|(l, _)| {
                        IpNet::V6(Ipv6Net::new((a & mask6(*l)).into(), *l).expect("prefix ≤ 128"))
                    })
            }
        }
    }

    /// Networks that contain `net` or lie inside it, at most `cap`.
    pub fn overlapping(&self, net: IpNet, cap: usize) -> Vec<IpNet> {
        let mut out = Vec::new();
        match net.trunc() {
            IpNet::V4(n) => {
                let (a, nl) = (u32::from(n.network()), n.prefix_len());
                for (l, s) in &self.v4 {
                    if *l <= nl {
                        if s.contains(&(a & mask4(*l))) {
                            out.extend(
                                Ipv4Net::new((a & mask4(*l)).into(), *l).ok().map(IpNet::V4),
                            );
                        }
                    } else {
                        out.extend(
                            s.iter()
                                .filter(|x| *x & mask4(nl) == a)
                                .filter_map(|x| Ipv4Net::new((*x).into(), *l).ok().map(IpNet::V4)),
                        );
                    }
                }
            }
            IpNet::V6(n) => {
                let (a, nl) = (u128::from(n.network()), n.prefix_len());
                for (l, s) in &self.v6 {
                    if *l <= nl {
                        if s.contains(&(a & mask6(*l))) {
                            out.extend(
                                Ipv6Net::new((a & mask6(*l)).into(), *l).ok().map(IpNet::V6),
                            );
                        }
                    } else {
                        out.extend(
                            s.iter()
                                .filter(|x| *x & mask6(nl) == a)
                                .filter_map(|x| Ipv6Net::new((*x).into(), *l).ok().map(IpNet::V6)),
                        );
                    }
                }
            }
        }
        out.sort();
        out.truncate(cap);
        out
    }
}

/// Domain set stored as sorted 64-bit hashes (a million domains ≈ 8 MB).
#[derive(Debug, Default, Clone)]
pub struct DomainSet {
    hashes: Vec<u64>,
}

impl DomainSet {
    fn from_hashes(mut hashes: Vec<u64>) -> Self {
        hashes.sort_unstable();
        hashes.dedup();
        Self { hashes }
    }

    fn contains(&self, d: &str) -> bool {
        self.hashes.binary_search(&fnv(d)).is_ok()
    }

    /// Number of domains.
    pub fn len(&self) -> usize {
        self.hashes.len()
    }

    /// No domains.
    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty()
    }

    /// The entry matching `host`: the host itself or a parent, never above its registrable domain.
    pub fn matching(&self, host: &str) -> Option<String> {
        if self.hashes.is_empty() {
            return None;
        }
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let floor = crate::dns::psl::registrable_domain(&host);
        let mut cand = host.as_str();
        loop {
            if self.contains(cand) {
                return Some(cand.to_owned());
            }
            if cand.len() <= floor.len() {
                return None;
            }
            match cand.split_once('.') {
                Some((_, rest)) if rest.len() >= floor.len() => cand = rest,
                _ => return None,
            }
        }
    }
}

/// One parsed list.
#[derive(Debug, Default, Clone)]
pub struct ListData {
    /// IPs and networks.
    pub ips: CidrSet,
    /// Domains.
    pub domains: DomainSet,
    /// AS numbers.
    pub asns: HashSet<u32>,
    /// Lines that were not empty, not comments and not understood.
    pub invalid: usize,
    /// Hashes of the normalised entries (for update diffs), sorted and unique.
    keys: Vec<u64>,
}

impl ListData {
    /// Entries (networks + domains + ASNs).
    pub fn entries(&self) -> usize {
        self.keys.len()
    }
}

fn norm_domain(s: &str) -> Option<String> {
    let s = s
        .trim()
        .trim_end_matches('.')
        .trim_start_matches("*.")
        .to_ascii_lowercase();
    let ok = s.len() <= 253
        && s.contains('.')
        && !s.starts_with('.')
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        && s.parse::<IpAddr>().is_err();
    ok.then_some(s)
}

const HOSTS_IGNORED: &[&str] = &[
    "localhost",
    "localhost.localdomain",
    "local",
    "broadcasthost",
    "0.0.0.0",
];

fn parse_net(tok: &str) -> Option<Vec<IpNet>> {
    if let Ok(ip) = tok.parse::<IpAddr>() {
        return Some(vec![IpNet::from(canon(ip))]);
    }
    if let Ok(net) = tok.parse::<IpNet>() {
        return Some(vec![net]);
    }
    let (a, b) = tok.split_once('-')?;
    match (
        a.trim().parse::<IpAddr>().ok()?,
        b.trim().parse::<IpAddr>().ok()?,
    ) {
        (IpAddr::V4(a), IpAddr::V4(b)) if a <= b => {
            Some(ipnet::Ipv4Subnets::new(a, b, 0).map(IpNet::V4).collect())
        }
        (IpAddr::V6(a), IpAddr::V6(b)) if a <= b => {
            Some(ipnet::Ipv6Subnets::new(a, b, 0).map(IpNet::V6).collect())
        }
        _ => None,
    }
}

/// Parse a list file of `format`.
pub fn parse(text: &str, format: Format) -> ListData {
    let mut d = ListData::default();
    let mut domains = Vec::new();
    let mut keys = Vec::new();
    let add_net = |d: &mut ListData, keys: &mut Vec<u64>, net: IpNet| {
        let net = net.trunc();
        keys.push(fnv(&net.to_string()));
        d.ips.insert(net);
    };
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or_default().trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('!') {
            continue;
        }
        let ok = match format {
            Format::Ips => match line.split_whitespace().next().and_then(parse_net) {
                Some(nets) => {
                    nets.into_iter().for_each(|n| add_net(&mut d, &mut keys, n));
                    true
                }
                None => false,
            },
            Format::Domains => match line.split_whitespace().next().and_then(norm_domain) {
                Some(dom) => {
                    keys.push(fnv(&dom));
                    domains.push(fnv(&dom));
                    true
                }
                None => false,
            },
            Format::SpamhausCidrJson | Format::SpamhausAsnJson => {
                match serde_json::from_str::<serde_json::Value>(line) {
                    Ok(v) if v.get("type").is_some_and(|t| t == "metadata") => true,
                    Ok(v) => {
                        if let Some(nets) = v["cidr"].as_str().and_then(parse_net) {
                            nets.into_iter().for_each(|n| add_net(&mut d, &mut keys, n));
                            true
                        } else if let Some(asn) =
                            v["asn"].as_u64().and_then(|a| u32::try_from(a).ok())
                        {
                            keys.push(fnv(&format!("AS{asn}")));
                            d.asns.insert(asn);
                            true
                        } else {
                            false
                        }
                    }
                    Err(_) => false,
                }
            }
            Format::Hosts | Format::Mixed => {
                let mut f = line.split_whitespace();
                let first = f.next().unwrap_or_default();
                let rest: Vec<&str> = f.collect();
                if !rest.is_empty() && first.parse::<IpAddr>().is_ok() {
                    // hosts line: the names are the entries, the address is a sinkhole.
                    for name in rest {
                        if HOSTS_IGNORED.contains(&name) || name.starts_with("ip6-") {
                            continue;
                        }
                        if let Some(dom) = norm_domain(name) {
                            keys.push(fnv(&dom));
                            domains.push(fnv(&dom));
                        }
                    }
                    true
                } else if format == Format::Hosts {
                    false
                } else if let Some(nets) = parse_net(first) {
                    nets.into_iter().for_each(|n| add_net(&mut d, &mut keys, n));
                    true
                } else if let Some(dom) = norm_domain(first) {
                    keys.push(fnv(&dom));
                    domains.push(fnv(&dom));
                    true
                } else {
                    false
                }
            }
        };
        d.invalid += usize::from(!ok);
    }
    d.domains = DomainSet::from_hashes(domains);
    keys.sort_unstable();
    keys.dedup();
    d.keys = keys;
    d
}

/// `(added, removed)` between two sorted unique key lists.
fn diff(old: &[u64], new: &[u64]) -> (usize, usize) {
    let (mut i, mut j, mut added, mut removed) = (0, 0, 0, 0);
    while i < old.len() || j < new.len() {
        match (old.get(i), new.get(j)) {
            (Some(a), Some(b)) if a == b => {
                i += 1;
                j += 1;
            }
            (Some(a), Some(b)) if a < b => {
                removed += 1;
                i += 1;
            }
            (Some(_), None) => {
                removed += 1;
                i += 1;
            }
            _ => {
                added += 1;
                j += 1;
            }
        }
    }
    (added, removed)
}

// ----- on-disk state -----

/// `lists/index.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Index {
    /// Format version (1).
    pub version: u32,
    /// By list id.
    pub lists: BTreeMap<String, IndexEntry>,
}

/// One list in `index.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct IndexEntry {
    /// Explicit on/off (absent = the registry default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Source URLs (keys replaced by `<auth-key>`) or the user file path.
    #[serde(default)]
    pub source: Vec<String>,
    /// Licence.
    #[serde(default)]
    pub licence: String,
    /// Last successful download (unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched: Option<i64>,
    /// sha256 of the downloaded bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Entries in the stored file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entries: Option<usize>,
    /// Last download error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Last attempt (unix ms), successful or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempted: Option<i64>,
}

/// A list as `net_lists` shows it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ListView {
    /// Id (`feodo`, `user:blocked`).
    pub id: String,
    /// Title.
    pub title: String,
    /// On or off.
    pub enabled: bool,
    /// What the entries are.
    pub kind: String,
    /// Licence.
    pub licence: String,
    /// Licence / terms URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub licence_url: Option<String>,
    /// Attribution.
    pub attribution: String,
    /// Source URLs (keys hidden) or file path.
    pub source: Vec<String>,
    /// Needs the user's key.
    pub keyed: bool,
    /// Vault secret holding the key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_secret: Option<String>,
    /// Whether that key is stored (`None`: vault unavailable or not keyed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_key: Option<bool>,
    /// Entries in the stored copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entries: Option<usize>,
    /// Last download (unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched: Option<i64>,
    /// Last error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Note.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The user's own list.
    pub user: bool,
}

/// What one update did to one list.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct UpdateReport {
    /// List id.
    pub id: String,
    /// `updated`, `fresh` (refreshed in the last day, not due), `needs_key`, `error`.
    pub status: String,
    /// Entries now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entries: Option<usize>,
    /// Entries added since the previous copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added: Option<usize>,
    /// Entries removed since the previous copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed: Option<usize>,
    /// Unparseable lines.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_lines: Option<usize>,
    /// Error or instructions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl UpdateReport {
    fn status(id: &str, status: &str, error: Option<String>) -> Self {
        Self {
            id: id.into(),
            status: status.into(),
            entries: None,
            added: None,
            removed: None,
            invalid_lines: None,
            error,
        }
    }
}

struct Loaded {
    id: String,
    licence: String,
    data: ListData,
}

/// The lists of one data dir.
pub struct Lists {
    dir: PathBuf,
    loaded: RwLock<Arc<Vec<Loaded>>>,
    load_once: OnceLock<()>,
    writer: tokio::sync::Mutex<()>,
    auto: Mutex<(bool, Option<Instant>)>,
}

impl std::fmt::Debug for Lists {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lists")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn file_name(id: &str) -> String {
    format!("{}.txt", id.replace(':', "-"))
}

fn user_id(path: &Path) -> String {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("list");
    let clean: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(48)
        .collect();
    format!("user:{clean}")
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("part");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

impl Lists {
    /// The lists under `lists_dir` (`<data_dir>/netmon/lists`); nothing is read until first use.
    pub fn new(lists_dir: PathBuf) -> Self {
        Self {
            dir: lists_dir,
            loaded: RwLock::new(Arc::new(Vec::new())),
            load_once: OnceLock::new(),
            writer: tokio::sync::Mutex::new(()),
            auto: Mutex::new((false, None)),
        }
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `index.json` (empty when missing or unreadable).
    pub fn index(&self) -> Index {
        std::fs::read(self.dir.join(INDEX))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Index {
                version: 1,
                lists: BTreeMap::new(),
            })
    }

    fn save_index(&self, idx: &Index) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let bytes = serde_json::to_vec_pretty(idx).map_err(|e| e.to_string())?;
        write_atomic(&self.dir.join(INDEX), &bytes).map_err(|e| format!("write index.json: {e}"))
    }

    fn enabled_in(idx: &Index, id: &str) -> bool {
        let entry = idx.lists.get(id).and_then(|e| e.enabled);
        entry.unwrap_or_else(|| def(id).is_some_and(|d| d.default_enabled))
    }

    fn licence_of(id: &str) -> String {
        def(id).map_or_else(|| USER_LICENCE.to_owned(), |d| d.licence.to_owned())
    }

    fn format_of(id: &str) -> Format {
        def(id).map_or(Format::Mixed, |d| d.format)
    }

    /// Re-read every enabled list's stored copy.
    pub fn reload(&self) {
        let idx = self.index();
        let ids = REGISTRY
            .iter()
            .map(|d| d.id.to_owned())
            .chain(idx.lists.keys().filter(|k| k.starts_with("user:")).cloned());
        let mut loaded = Vec::new();
        for id in ids.collect::<Vec<_>>() {
            if !Self::enabled_in(&idx, &id) {
                continue;
            }
            let Ok(text) = std::fs::read(self.dir.join(file_name(&id))) else {
                continue;
            };
            let data = parse(&String::from_utf8_lossy(&text), Self::format_of(&id));
            loaded.push(Loaded {
                licence: Self::licence_of(&id),
                id,
                data,
            });
        }
        if let Ok(mut g) = self.loaded.write() {
            *g = Arc::new(loaded);
        }
    }

    fn current(&self) -> Arc<Vec<Loaded>> {
        self.load_once.get_or_init(|| self.reload());
        self.loaded.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// Hits of `ip` on enabled lists (longest matching network per list).
    pub fn match_ip(&self, ip: IpAddr) -> Vec<ListHit> {
        self.current()
            .iter()
            .filter_map(|l| {
                let net = l.data.ips.longest_match(ip)?;
                let entry = if net.prefix_len() == net.max_prefix_len() {
                    net.addr().to_string()
                } else {
                    net.to_string()
                };
                Some(ListHit {
                    list: l.id.clone(),
                    entry,
                    licence: l.licence.clone(),
                })
            })
            .collect()
    }

    /// Hits of a host name on enabled lists.
    pub fn match_domain(&self, host: &str) -> Vec<ListHit> {
        self.current()
            .iter()
            .filter_map(|l| {
                let entry = l.data.domains.matching(host)?;
                Some(ListHit {
                    list: l.id.clone(),
                    entry,
                    licence: l.licence.clone(),
                })
            })
            .collect()
    }

    /// Hits of an AS number on enabled lists.
    pub fn match_asn(&self, asn: u32) -> Vec<ListHit> {
        self.current()
            .iter()
            .filter(|l| l.data.asns.contains(&asn))
            .map(|l| ListHit {
                list: l.id.clone(),
                entry: format!("AS{asn}"),
                licence: l.licence.clone(),
            })
            .collect()
    }

    /// Enabled-list networks overlapping `net` (containing it or inside it), at most `cap` per list.
    pub fn match_net(&self, net: IpNet, cap: usize) -> Vec<ListHit> {
        self.current()
            .iter()
            .flat_map(|l| {
                l.data
                    .ips
                    .overlapping(net, cap)
                    .into_iter()
                    .map(|n| ListHit {
                        list: l.id.clone(),
                        entry: n.to_string(),
                        licence: l.licence.clone(),
                    })
            })
            .collect()
    }

    /// Every built-in and user list with its state.
    pub fn list(&self) -> Vec<ListView> {
        let idx = self.index();
        let mut out: Vec<ListView> = REGISTRY
            .iter()
            .map(|d| {
                let e = idx.lists.get(d.id).cloned().unwrap_or_default();
                ListView {
                    id: d.id.into(),
                    title: d.title.into(),
                    enabled: Self::enabled_in(&idx, d.id),
                    kind: d.kind.into(),
                    licence: d.licence.into(),
                    licence_url: Some(d.licence_url.into()),
                    attribution: d.attribution.into(),
                    source: d
                        .urls
                        .iter()
                        .map(|u| u.replace("{key}", "<auth-key>"))
                        .collect(),
                    keyed: d.key_secret.is_some(),
                    key_secret: d.key_secret.map(str::to_owned),
                    has_key: d
                        .key_secret
                        .and_then(|s| ::tools::secrets::has_secret(s, 0)),
                    entries: e.entries,
                    fetched: e.fetched,
                    error: e.error,
                    note: d.note.map(str::to_owned),
                    user: false,
                }
            })
            .collect();
        out.extend(
            idx.lists
                .iter()
                .filter(|(k, _)| k.starts_with("user:"))
                .map(|(id, e)| ListView {
                    id: id.clone(),
                    title: format!("user list {}", e.source.first().map_or("", String::as_str)),
                    enabled: Self::enabled_in(&idx, id),
                    kind: "ip+domain".into(),
                    licence: USER_LICENCE.into(),
                    licence_url: None,
                    attribution: "the user".into(),
                    source: e.source.clone(),
                    keyed: false,
                    key_secret: None,
                    has_key: None,
                    entries: e.entries,
                    fetched: e.fetched,
                    error: e.error.clone(),
                    note: None,
                    user: true,
                }),
        );
        out
    }

    fn known(&self, id: &str) -> bool {
        def(id).is_some() || (id.starts_with("user:") && self.index().lists.contains_key(id))
    }

    /// Turn a list on or off. Returns an error for an unknown id.
    pub async fn set_enabled(&self, id: &str, on: bool) -> Result<(), String> {
        if !self.known(id) {
            return Err(format!(
                "unknown list {id:?}; net_lists action=list shows the ids"
            ));
        }
        {
            let _w = self.writer.lock().await;
            let mut idx = self.index();
            let e = idx.lists.entry(id.to_owned()).or_default();
            e.enabled = Some(on);
            if e.licence.is_empty() {
                e.licence = Self::licence_of(id);
            }
            self.save_index(&idx)?;
        }
        self.reload();
        Ok(())
    }

    /// Validate `bytes` as list `id` and store them: atomic file write, index entry, diff against the previous
    /// copy, reload. `source` is what the index records (URLs with keys hidden, or the user file path).
    pub fn store(&self, id: &str, bytes: &[u8], source: Vec<String>) -> UpdateReport {
        let text = String::from_utf8_lossy(bytes);
        let format = Self::format_of(id);
        let data = parse(&text, format);
        let path = self.dir.join(file_name(id));
        let old = std::fs::read(&path)
            .ok()
            .map(|b| parse(&String::from_utf8_lossy(&b), format));
        let (added, removed) = diff(old.as_ref().map_or(&[][..], |o| &o.keys), &data.keys);
        let mut idx = self.index();
        let result = std::fs::create_dir_all(&self.dir)
            .and_then(|()| write_atomic(&path, bytes))
            .map_err(|e| format!("write {}: {e}", path.display()));
        let e = idx.lists.entry(id.to_owned()).or_default();
        e.attempted = Some(now_ms());
        e.licence = Self::licence_of(id);
        e.source = source;
        if let Err(err) = result {
            e.error = Some(err.clone());
            let _ = self.save_index(&idx);
            return UpdateReport::status(id, "error", Some(err));
        }
        e.fetched = e.attempted;
        e.sha256 = Some(hex::encode(Sha256::digest(bytes)));
        e.entries = Some(data.entries());
        e.error = None;
        if let Err(err) = self.save_index(&idx) {
            return UpdateReport::status(id, "error", Some(err));
        }
        UpdateReport {
            id: id.into(),
            status: "updated".into(),
            entries: Some(data.entries()),
            added: Some(added),
            removed: Some(removed),
            invalid_lines: (data.invalid > 0).then_some(data.invalid),
            error: None,
        }
    }

    fn record_error(&self, id: &str, err: &str) {
        let mut idx = self.index();
        let e = idx.lists.entry(id.to_owned()).or_default();
        e.attempted = Some(now_ms());
        e.error = Some(err.to_owned());
        if e.licence.is_empty() {
            e.licence = Self::licence_of(id);
        }
        let _ = self.save_index(&idx);
    }

    /// Add a local text file (IP / CIDR / range / domain / hosts lines) as the user list `user:<file stem>`,
    /// enabled. The file is copied; `update` re-reads it from `path` when it still exists.
    pub async fn add_file(&self, path: &Path) -> Result<UpdateReport, String> {
        if !path.is_absolute() {
            return Err(format!("{} is not an absolute path", path.display()));
        }
        let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if !meta.is_file() || meta.len() as usize > MAX_LIST_BYTES {
            return Err(format!(
                "{} is not a file of at most {MAX_LIST_BYTES} bytes",
                path.display()
            ));
        }
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if parse(&String::from_utf8_lossy(&bytes), Format::Mixed).entries() == 0 {
            return Err(format!(
                "{} has no IPs, CIDRs or domains (one per line)",
                path.display()
            ));
        }
        let id = user_id(path);
        let report = {
            let _w = self.writer.lock().await;
            let r = self.store(&id, &bytes, vec![path.display().to_string()]);
            let mut idx = self.index();
            idx.lists.entry(id.clone()).or_default().enabled = Some(true);
            self.save_index(&idx)?;
            r
        };
        self.reload();
        Ok(report)
    }

    /// Whether list `id` is due for an automatic refresh.
    fn due(idx: &Index, id: &str) -> bool {
        let e = idx.lists.get(id);
        let last = e.and_then(|e| e.attempted.or(e.fetched));
        last.is_none_or(|t| now_ms() - t >= AUTO_REFRESH.as_millis() as i64)
    }

    /// Download enabled lists (or just `only`, enabled or not). `force: false` skips lists refreshed in the
    /// last day (the automatic path); `net_lists update` passes `true`.
    pub async fn update(&self, only: Option<&str>, force: bool) -> Vec<UpdateReport> {
        if let Some(id) = only
            && !self.known(id)
        {
            return vec![UpdateReport::status(
                id,
                "error",
                Some(format!("unknown list {id:?}")),
            )];
        }
        let _w = self.writer.lock().await;
        let idx = self.index();
        let ids: Vec<String> = match only {
            Some(id) => vec![id.to_owned()],
            None => REGISTRY
                .iter()
                .map(|d| d.id.to_owned())
                .chain(idx.lists.keys().filter(|k| k.starts_with("user:")).cloned())
                .filter(|id| Self::enabled_in(&idx, id))
                .collect(),
        };
        let client = super::http_client();
        let mut out = Vec::new();
        for id in ids {
            if !force && !Self::due(&idx, &id) {
                out.push(UpdateReport::status(&id, "fresh", None));
                continue;
            }
            let report = match def(&id) {
                Some(d) => self.fetch(&client, d).await,
                None => self.refresh_user(&id, &idx),
            };
            out.push(report);
        }
        drop(_w);
        self.reload();
        out
    }

    async fn fetch(&self, client: &reqwest::Client, d: &ListDef) -> UpdateReport {
        let key = match d.key_secret {
            Some(s) => match super::vault_secret(s) {
                Some(k) => Some(k),
                None => return UpdateReport::status(d.id, "needs_key", key_hint(d)),
            },
            None => None,
        };
        let mut body = Vec::new();
        for url in d.urls {
            let real = match &key {
                Some(k) => url.replace("{key}", k),
                None => (*url).to_owned(),
            };
            let shown = url.replace("{key}", "<auth-key>");
            match super::download(client, &real, MAX_LIST_BYTES).await {
                Ok(Some(b)) => {
                    body.extend(format!("# source: {shown}\n").as_bytes());
                    body.extend(b);
                    body.push(b'\n');
                }
                Ok(None) => {
                    let err = format!("{shown}: 404 not found");
                    self.record_error(d.id, &err);
                    return UpdateReport::status(d.id, "error", Some(err));
                }
                Err(e) => {
                    let err = format!("{shown}: {e}");
                    self.record_error(d.id, &err);
                    return UpdateReport::status(d.id, "error", Some(err));
                }
            }
        }
        let shown = d
            .urls
            .iter()
            .map(|u| u.replace("{key}", "<auth-key>"))
            .collect();
        self.store(d.id, &body, shown)
    }

    fn refresh_user(&self, id: &str, idx: &Index) -> UpdateReport {
        let source = idx
            .lists
            .get(id)
            .and_then(|e| e.source.first().cloned())
            .unwrap_or_default();
        match std::fs::read(&source) {
            Ok(b) if b.len() <= MAX_LIST_BYTES => self.store(id, &b, vec![source]),
            Ok(_) => UpdateReport::status(
                id,
                "error",
                Some(format!("{source} is larger than {MAX_LIST_BYTES} bytes")),
            ),
            Err(e) => UpdateReport::status(
                id,
                "error",
                Some(format!("{source}: {e}; the stored copy stays in use")),
            ),
        }
    }

    /// Start a background refresh of due enabled lists (first use downloads the default lists); checks at most
    /// hourly per process. Never blocks.
    pub fn ensure(self: &Arc<Self>) {
        {
            let Ok(mut a) = self.auto.lock() else { return };
            if a.0 || a.1.is_some_and(|t| t.elapsed() < AUTO_CHECK) {
                return;
            }
            a.1 = Some(Instant::now());
            let idx = self.index();
            let due = REGISTRY.iter().any(|d| {
                Self::enabled_in(&idx, d.id)
                    && Self::due(&idx, d.id)
                    && d.key_secret.is_none_or(super::vault_has)
            });
            if !due {
                return;
            }
            a.0 = true;
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new().name("netmon-lists-update".into()).spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                let reports = rt.block_on(me.update(None, false));
                for r in reports.iter().filter(|r| r.error.is_some() && r.status != "needs_key") {
                    tracing::info!(list = %r.id, error = ?r.error, "netmon lists: refresh failed");
                }
            }
            if let Ok(mut a) = me.auto.lock() {
                a.0 = false;
            }
        });
        if spawned.is_err()
            && let Ok(mut a) = self.auto.lock()
        {
            a.0 = false;
        }
    }

    /// Whether a background refresh is running.
    pub fn updating(&self) -> bool {
        self.auto.lock().map(|a| a.0).unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn ip_list_with_comments_ranges_and_v6() {
        let text = "# Feodo Tracker\n\
                    # DstIP\n\
                    162.243.103.246\n\
                    50.16.16.211   # trailing comment\n\
                    10.0.0.0/8\n\
                    192.0.2.10-192.0.2.13\n\
                    2001:db8::/32\n\
                    not-an-ip\n\
                    \n";
        let d = parse(text, Format::Ips);
        // 192.0.2.10-13 is one /31 + one /31 → 2 networks.
        assert_eq!(d.entries(), 2 + 1 + 2 + 1);
        assert_eq!(d.invalid, 1);
        assert_eq!(
            d.ips.longest_match(ip("162.243.103.246")),
            Some("162.243.103.246/32".parse().unwrap())
        );
        assert_eq!(
            d.ips.longest_match(ip("10.9.8.7")),
            Some("10.0.0.0/8".parse().unwrap())
        );
        assert_eq!(
            d.ips.longest_match(ip("192.0.2.12")),
            Some("192.0.2.12/31".parse().unwrap())
        );
        assert_eq!(d.ips.longest_match(ip("192.0.2.14")), None);
        assert_eq!(
            d.ips.longest_match(ip("::ffff:50.16.16.211")),
            Some("50.16.16.211/32".parse().unwrap())
        );
        assert_eq!(
            d.ips.longest_match(ip("2001:db8:1::5")),
            Some("2001:db8::/32".parse().unwrap())
        );
        assert_eq!(d.ips.longest_match(ip("1.1.1.1")), None);
    }

    #[test]
    fn longest_prefix_wins_and_overlaps_are_found() {
        let mut s = CidrSet::default();
        for n in ["10.0.0.0/8", "10.1.0.0/16", "10.1.2.0/24", "11.0.0.0/8"] {
            s.insert(n.parse().unwrap());
        }
        s.insert("10.1.2.0/24".parse().unwrap());
        assert_eq!(s.len(), 4, "duplicates count once");
        assert_eq!(
            s.longest_match(ip("10.1.2.3")),
            Some("10.1.2.0/24".parse().unwrap())
        );
        assert_eq!(
            s.longest_match(ip("10.1.3.3")),
            Some("10.1.0.0/16".parse().unwrap())
        );
        assert_eq!(
            s.longest_match(ip("10.2.0.1")),
            Some("10.0.0.0/8".parse().unwrap())
        );
        let over: Vec<String> = s
            .overlapping("10.1.0.0/16".parse().unwrap(), 10)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(over, ["10.0.0.0/8", "10.1.0.0/16", "10.1.2.0/24"]);
        assert_eq!(s.overlapping("12.0.0.0/8".parse().unwrap(), 10), vec![]);
    }

    #[test]
    fn domain_list_matches_host_and_parents_down_to_registrable() {
        let d = parse(
            "# Syntax: Domains (without subdomains)\nevil.example\nsub.bad.co.uk\nco.uk\nEXAMPLE.ORG.\n",
            Format::Domains,
        );
        assert_eq!(d.entries(), 4);
        let m = |h: &str| d.domains.matching(h);
        assert_eq!(m("evil.example").as_deref(), Some("evil.example"));
        assert_eq!(m("a.b.evil.example").as_deref(), Some("evil.example"));
        assert_eq!(m("notevil.example"), None);
        assert_eq!(m("x.sub.bad.co.uk").as_deref(), Some("sub.bad.co.uk"));
        assert_eq!(
            m("other.bad.co.uk"),
            None,
            "a public suffix entry (co.uk) never matches"
        );
        assert_eq!(m("WWW.example.org").as_deref(), Some("example.org"));
    }

    #[test]
    fn hosts_file_skips_localhost_lines() {
        let text = "127.0.0.1 localhost\n::1 ip6-localhost ip6-loopback\n0.0.0.0 0.0.0.0\n\
                    0.0.0.0 ads.example.com tracker.example.net # two names\n127.0.0.1\tmalware.test\n";
        let d = parse(text, Format::Hosts);
        assert_eq!(d.entries(), 3);
        assert_eq!(
            d.domains.matching("ads.example.com").as_deref(),
            Some("ads.example.com")
        );
        assert_eq!(
            d.domains.matching("malware.test").as_deref(),
            Some("malware.test")
        );
        assert!(d.ips.is_empty(), "sinkhole addresses are not entries");
    }

    #[test]
    fn spamhaus_json_lines() {
        let v4 = "{\"cidr\":\"1.10.16.0/20\",\"sblid\":\"SBL256894\",\"rir\":\"apnic\"}\n\
                  {\"cidr\":\"2001:678:254::/48\",\"sblid\":\"SBL697648\",\"rir\":\"ripencc\"}\n\
                  {\"type\":\"metadata\",\"timestamp\":1766000000,\"size\":2,\"records\":2}\n";
        let d = parse(v4, Format::SpamhausCidrJson);
        assert_eq!((d.entries(), d.invalid), (2, 0));
        assert_eq!(
            d.ips.longest_match(ip("1.10.20.1")),
            Some("1.10.16.0/20".parse().unwrap())
        );
        let asn =
            "{\"asn\":245,\"rir\":\"arin\",\"domain\":\"x\",\"cc\":\"US\",\"asname\":\"PRC-AS\"}\n";
        let d = parse(asn, Format::SpamhausAsnJson);
        assert!(d.asns.contains(&245));
    }

    #[test]
    fn mixed_user_list_and_doh_format() {
        let text = "1.0.0.1             # one.one.one.one\n\
                    2001:148f:fffe::1   # odvr.nic.cz\n\
                    dns.example\n\
                    203.0.113.0/24\n\
                    0.0.0.0 hosts-style.example\n\
                    ; comment\n";
        let d = parse(text, Format::Mixed);
        assert_eq!((d.entries(), d.invalid), (5, 0));
        assert!(d.ips.longest_match(ip("1.0.0.1")).is_some());
        assert!(d.domains.matching("a.dns.example").is_some());
        assert!(d.domains.matching("hosts-style.example").is_some());
    }

    #[test]
    fn diff_counts() {
        assert_eq!(diff(&[1, 2, 3], &[2, 3, 4, 5]), (2, 1));
        assert_eq!(diff(&[], &[1]), (1, 0));
        assert_eq!(diff(&[1], &[]), (0, 1));
    }

    #[tokio::test]
    async fn store_match_disable_and_user_files() {
        let dir = tempfile::tempdir().unwrap();
        let lists = Lists::new(dir.path().join("lists"));
        // A first copy of the Feodo list, then an update that adds one entry and removes one.
        let r = lists.store(
            "feodo",
            b"# x\n203.0.113.9\n198.51.100.1\n",
            vec!["u".into()],
        );
        assert_eq!(
            (r.status.as_str(), r.entries, r.added, r.removed),
            ("updated", Some(2), Some(2), Some(0))
        );
        let r = lists.store("feodo", b"203.0.113.9\n192.0.2.77\n", vec!["u".into()]);
        assert_eq!((r.entries, r.added, r.removed), (Some(2), Some(1), Some(1)));
        lists.store("hagezi-tif", b"evil.example\n", vec!["u".into()]);
        lists.reload();
        assert_eq!(
            lists.match_ip(ip("203.0.113.9")),
            vec![ListHit {
                list: "feodo".into(),
                entry: "203.0.113.9".into(),
                licence: "CC0-1.0".into()
            }]
        );
        assert_eq!(
            lists.match_domain("x.evil.example")[0].entry,
            "evil.example"
        );
        assert_eq!(
            lists.match_net("203.0.113.0/24".parse().unwrap(), 5)[0].entry,
            "203.0.113.9/32"
        );
        let idx = lists.index();
        let e = &idx.lists["feodo"];
        assert_eq!(e.entries, Some(2));
        assert_eq!(e.sha256.as_deref().map(str::len), Some(64));
        assert!(e.fetched.is_some());

        lists.set_enabled("feodo", false).await.unwrap();
        assert!(
            lists.match_ip(ip("203.0.113.9")).is_empty(),
            "disabled lists do not match"
        );
        assert!(lists.set_enabled("nope", true).await.is_err());

        // A list that is off by default is not matched until enabled.
        lists.store("stevenblack", b"0.0.0.0 ads.example\n", vec!["u".into()]);
        lists.reload();
        assert!(lists.match_domain("ads.example").is_empty());
        lists.set_enabled("stevenblack", true).await.unwrap();
        assert_eq!(lists.match_domain("ads.example")[0].list, "stevenblack");

        let user = dir.path().join("My Blocklist.txt");
        std::fs::write(&user, "# mine\n100.64.1.1\nbad.example\n").unwrap();
        let r = lists.add_file(&user).await.unwrap();
        assert_eq!((r.id.as_str(), r.entries), ("user:my-blocklist", Some(2)));
        let hits = lists.match_domain("bad.example");
        assert_eq!(
            hits,
            vec![ListHit {
                list: "user:my-blocklist".into(),
                entry: "bad.example".into(),
                licence: USER_LICENCE.into()
            }]
        );
        assert!(
            lists
                .list()
                .iter()
                .any(|v| v.id == "user:my-blocklist" && v.user && v.enabled)
        );
        assert!(lists.add_file(Path::new("relative.txt")).await.is_err());
        let empty = dir.path().join("empty.txt");
        std::fs::write(&empty, "# nothing\n").unwrap();
        assert!(lists.add_file(&empty).await.unwrap_err().contains("no IPs"));
        // The user file changes: `update` re-reads it.
        std::fs::write(&user, "bad.example\nworse.example\n100.64.1.1\n").unwrap();
        let r = lists.update(Some("user:my-blocklist"), true).await;
        assert_eq!((r[0].added, r[0].removed), (Some(1), Some(0)));
    }

    #[test]
    fn registry_defaults_and_keyed_lists() {
        let on: Vec<&str> = REGISTRY
            .iter()
            .filter(|d| d.default_enabled)
            .map(|d| d.id)
            .collect();
        assert_eq!(on, ["feodo", "hagezi-tif", "doh"]);
        for d in REGISTRY.iter().filter(|d| d.default_enabled) {
            assert!(
                ["CC0-1.0", "MIT", "GPL-3.0"].contains(&d.licence),
                "{}",
                d.id
            );
            assert!(d.key_secret.is_none());
        }
        assert_eq!(
            def("urlhaus").unwrap().key_secret,
            Some("netmon.urlhaus.key")
        );
        assert_eq!(
            def("threatfox").unwrap().key_secret,
            Some("netmon.threatfox.key")
        );
        assert!(
            key_hint(def("urlhaus").unwrap())
                .unwrap()
                .contains("secret_request")
        );
        let dir = tempfile::tempdir().unwrap();
        let views = Lists::new(dir.path().to_path_buf()).list();
        let u = views.iter().find(|v| v.id == "urlhaus").unwrap();
        assert!(!u.enabled && u.keyed);
        assert_eq!(
            u.source,
            ["https://urlhaus-api.abuse.ch/v2/files/exports/<auth-key>/hostfile.txt"]
        );
        let s = views.iter().find(|v| v.id == "spamhaus-drop").unwrap();
        assert!(!s.enabled && s.licence_url.as_deref().unwrap().contains("spamhaus.org"));
    }

    #[tokio::test]
    async fn keyed_list_without_a_key_is_not_downloaded() {
        let dir = tempfile::tempdir().unwrap();
        let lists = Lists::new(dir.path().to_path_buf());
        let r = lists.update(Some("urlhaus"), true).await;
        assert_eq!(r[0].status, "needs_key");
        assert!(
            r[0].error
                .as_deref()
                .unwrap()
                .contains("netmon.urlhaus.key")
        );
        assert!(!dir.path().join("urlhaus.txt").exists());
    }
}
