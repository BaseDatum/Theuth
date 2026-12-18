//! Enrichment of remote addresses (251 C3, C7): rDNS cache (`rdns.rs`), DB-IP Lite / GeoLite2 mmdb country +
//! ASN (`geo.rs`), threat and user lists (`lists.rs`), IANA port → service (`services.rs`), and RDAP on request
//! (`rdap.rs`). Lane `enrich`.
//!
//! [`Enricher`] is the one implementation: [`default_enricher`] / [`shared`] hand out one per data dir, so the
//! actor and the tools share caches and memory-mapped databases. Hot-path calls ([`Enrich::enrich`]) never
//! wait for the network: databases and lists download in the background on first use, rDNS answers come from
//! the cache and are filled in behind.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use ipnet::IpNet;
use serde::Serialize;

use crate::types::{AddrScope, Enrichment, ListHit};

pub mod geo;
pub mod lists;
pub mod rdap;
pub mod rdns;
pub mod services;
#[cfg(test)]
mod testdb;

/// What the tools and the actor ask about an address or a domain. Cheap and synchronous: lookups that need the
/// network (rDNS, RDAP) are cached and filled in the background.
pub trait Enrich: Send + Sync {
    /// Everything known about `ip`.
    fn enrich(&self, ip: IpAddr) -> Enrichment;
    /// Enabled-list hits for a domain name.
    fn lookup_domain(&self, name: &str) -> Vec<ListHit>;
}

/// No databases, no lists: only the address scope.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullEnrich;

impl Enrich for NullEnrich {
    fn enrich(&self, ip: IpAddr) -> Enrichment {
        Enrichment::bare(ip)
    }

    fn lookup_domain(&self, _name: &str) -> Vec<ListHit> {
        Vec::new()
    }
}

// ----- shared plumbing (HTTP, vault) -----

/// A fresh HTTP client for one download session (each background download runs on its own runtime, and a
/// client's connection pool belongs to the runtime it was used on).
pub(crate) fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(format!("theuth-netmon/{}", platform::version::get()))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .build()
        .unwrap_or_default()
}

/// GET `url` into memory: `Ok(None)` on 404, `Err` on any other failure or past `max` bytes. Errors never
/// include the URL (keyed list URLs carry the user's key).
pub(crate) async fn download(
    client: &reqwest::Client,
    url: &str,
    max: usize,
) -> Result<Option<Vec<u8>>, String> {
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| e.without_url().to_string())?
    {
        if out.len() + chunk.len() > max {
            return Err(format!("download larger than {max} bytes"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(Some(out))
}

/// Whether the vault holds secret `name`.
pub(crate) fn vault_has(name: &str) -> bool {
    ::tools::secrets::has_secret(name, 0) == Some(true)
}

/// The value of vault secret `name`, when the vault is installed, unlocked and has it. Used only to build a
/// download URL; never logged or returned.
pub(crate) fn vault_secret(name: &str) -> Option<String> {
    if !vault_has(name) {
        return None;
    }
    let mut v = serde_json::Value::String(format!("{{{{secret:{name}}}}}"));
    ::tools::secrets::expand(&mut v).ok()?;
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains("{{secret:"))
        .map(str::to_owned)
}

// ----- lookups -----

/// What `net_lookup` was asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// One address.
    Ip(IpAddr),
    /// A host name.
    Domain(String),
    /// A network.
    Cidr(IpNet),
    /// An autonomous system.
    Asn(u32),
}

impl Target {
    /// Parse `1.1.1.1`, `2606:4700::1111`, `github.com`, `10.0.0.0/8`, `AS13335` (`as13335`, `ASN13335`).
    pub fn parse(s: &str) -> Result<Self, String> {
        let t = s.trim();
        let upper = t.to_ascii_uppercase();
        if let Some(n) = upper
            .strip_prefix("ASN")
            .or_else(|| upper.strip_prefix("AS"))
            && let Ok(n) = n.trim().parse::<u32>()
        {
            return Ok(Self::Asn(n));
        }
        if let Ok(ip) = t
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
        {
            return Ok(Self::Ip(ip));
        }
        if t.contains('/') {
            return t
                .parse::<IpNet>()
                .map(|n| Self::Cidr(n.trunc()))
                .map_err(|e| format!("{t:?}: {e}"));
        }
        let d = t.trim_end_matches('.').to_ascii_lowercase();
        let ok = !d.is_empty()
            && d.len() <= 253
            && d.split('.').all(|l| !l.is_empty() && l.len() <= 63)
            && d.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'));
        if ok {
            Ok(Self::Domain(d))
        } else {
            Err(format!("{t:?} is not an IP, domain, CIDR or AS number"))
        }
    }

    /// `ip`, `domain`, `cidr`, `asn`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Ip(_) => "ip",
            Self::Domain(_) => "domain",
            Self::Cidr(_) => "cidr",
            Self::Asn(_) => "asn",
        }
    }
}

/// `net_lookup` switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LookupOpts {
    /// Reverse-resolve addresses through the OS resolver.
    pub rdns: bool,
}

impl Default for LookupOpts {
    fn default() -> Self {
        Self { rdns: true }
    }
}

/// One address in a lookup.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AddrReport {
    /// The address.
    pub ip: IpAddr,
    /// What is known about it.
    #[serde(flatten)]
    pub enrichment: Enrichment,
}

/// A CIDR target.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct NetworkReport {
    /// Network (host bits cleared).
    pub cidr: String,
    /// Number of addresses (decimal string: IPv6 sizes overflow JSON numbers).
    pub addresses: String,
    /// Scope of the network address.
    pub scope: AddrScope,
    /// List entries containing or inside the network.
    pub list_hits: Vec<ListHit>,
}

/// An `AS…` target.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AsnReport {
    /// AS number.
    pub asn: u32,
    /// Organisation from the ASN database.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_name: Option<String>,
    /// Prefixes in the ASN database (as many as indexed).
    pub prefix_count: usize,
    /// The first prefixes (at most [`MAX_SHOWN_PREFIXES`]).
    pub prefixes: Vec<String>,
    /// ASN list hits (Spamhaus ASN-DROP).
    pub list_hits: Vec<ListHit>,
}

/// Prefixes shown per AS.
pub const MAX_SHOWN_PREFIXES: usize = 20;
/// Forward answers kept per domain.
pub const MAX_ANSWERS: usize = 16;
/// Wait for the OS resolver (forward lookups).
pub const FORWARD_DEADLINE: Duration = Duration::from_secs(2);
/// Wait for reverse lookups.
pub const RDNS_DEADLINE: Duration = Duration::from_millis(1500);
/// Longest a lookup waits for a first-use geo download (251: never block a tool more than 2 s for it).
pub const GEO_WAIT: Duration = Duration::from_secs(2);

/// Everything `net_lookup` reports about one target.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct LookupResult {
    /// The target as given.
    pub target: String,
    /// `ip`, `domain`, `cidr`, `asn`, or `invalid`.
    pub kind: String,
    /// Why nothing was looked up / what failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The address, the domain's forward answers, or the CIDR's network address.
    pub addresses: Vec<AddrReport>,
    /// Domain targets: registrable domain.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registrable_domain: Option<String>,
    /// Domain targets: list hits on the name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub domain_hits: Vec<ListHit>,
    /// CIDR targets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkReport>,
    /// ASN targets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asn: Option<AsnReport>,
    /// RDAP answer when `whois: true` (filled by the tool).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rdap: Option<rdap::RdapReport>,
    /// First/last seen on this engine and the processes that contacted it (IP and domain targets; filled by
    /// the tool from the netmon store).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seen_here: Option<crate::store::SeenSummary>,
    /// Remarks (downloads in progress, resolver errors).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl LookupResult {
    fn new(target: &str, kind: &str) -> Self {
        Self {
            target: target.into(),
            kind: kind.into(),
            error: None,
            addresses: Vec::new(),
            registrable_domain: None,
            domain_hits: Vec::new(),
            network: None,
            asn: None,
            rdap: None,
            seen_here: None,
            notes: Vec::new(),
        }
    }

    /// Every list hit in the result.
    pub fn all_hits(&self) -> Vec<&ListHit> {
        let mut v: Vec<&ListHit> = self.domain_hits.iter().collect();
        v.extend(self.addresses.iter().flat_map(|a| &a.enrichment.list_hits));
        v.extend(self.network.iter().flat_map(|n| &n.list_hits));
        v.extend(self.asn.iter().flat_map(|a| &a.list_hits));
        v
    }

    /// A result that only carries `error`.
    pub fn failed(target: &str, error: String) -> Self {
        let mut r = Self::new(target, "invalid");
        r.error = Some(error);
        r
    }

    /// Whether a country or AS is shown (attribution needed).
    pub fn shows_geo(&self) -> bool {
        self.asn.as_ref().is_some_and(|a| a.as_name.is_some())
            || self
                .addresses
                .iter()
                .any(|a| a.enrichment.country.is_some() || a.enrichment.asn.is_some())
    }
}

/// Enrichment state for `net_status` / `net_lists`.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct EnrichStatus {
    /// Geo databases.
    pub geo: geo::GeoStatus,
    /// Lists.
    pub lists: Vec<lists::ListView>,
    /// A background list refresh is running.
    pub lists_updating: bool,
}

/// DB-IP/GeoLite2 + lists + rDNS for one data dir.
pub struct Enricher {
    geo: Arc<geo::Geo>,
    lists: Arc<lists::Lists>,
    rdns: rdns::Rdns,
    auto_update: bool,
}

impl std::fmt::Debug for Enricher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Enricher")
            .field("geo", &self.geo)
            .field("lists", &self.lists)
            .finish_non_exhaustive()
    }
}

static SHARED: LazyLock<Mutex<HashMap<PathBuf, Arc<Enricher>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The process-wide [`Enricher`] of `data_dir` (one per data dir, created on first use): what
/// [`crate::tools::NetmonCtx::new`] hands the actor, the DNS analyzer and the tools.
pub fn shared(data_dir: &Path) -> Arc<Enricher> {
    let dir = crate::netmon_dir(data_dir);
    let mut m = SHARED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    m.entry(dir.clone())
        .or_insert_with(|| Arc::new(Enricher::new(&dir, true)))
        .clone()
}

/// The enricher the actor and the DNS analyzer use (251 contract): [`shared`] as `dyn Enrich`.
pub fn default_enricher(data_dir: &Path) -> Arc<dyn Enrich> {
    shared(data_dir)
}

impl Enricher {
    /// An enricher over `<netmon_dir>/geo` and `<netmon_dir>/lists`. `auto_update`: download missing / stale
    /// databases and lists in the background on use (off in tests).
    pub fn new(netmon_dir: &Path, auto_update: bool) -> Self {
        Self::with_rdns(netmon_dir, auto_update, rdns::Rdns::default())
    }

    /// [`Enricher::new`] with a given rDNS cache.
    pub fn with_rdns(netmon_dir: &Path, auto_update: bool, rdns: rdns::Rdns) -> Self {
        Self {
            geo: Arc::new(geo::Geo::new(netmon_dir.join("geo"))),
            lists: Arc::new(lists::Lists::new(netmon_dir.join("lists"))),
            rdns,
            auto_update,
        }
    }

    /// Geo databases.
    pub fn geo(&self) -> &Arc<geo::Geo> {
        &self.geo
    }

    /// Lists.
    pub fn lists(&self) -> &Arc<lists::Lists> {
        &self.lists
    }

    /// rDNS cache.
    pub fn rdns(&self) -> &rdns::Rdns {
        &self.rdns
    }

    fn kick(&self) {
        if self.auto_update {
            self.geo.ensure();
            self.lists.ensure();
        }
    }

    /// Scope, country / AS for public addresses, and list hits (address and AS) of `ip`. No rDNS.
    fn base(&self, ip: IpAddr) -> Enrichment {
        let mut e = Enrichment::bare(ip);
        e.scope = rdns::scope(ip);
        if e.scope == AddrScope::Public {
            let g = self.geo.lookup(ip);
            e.country = g.country;
            e.asn = g.asn;
            e.as_name = g.as_name;
        }
        e.list_hits = self.lists.match_ip(ip);
        if let Some(asn) = e.asn {
            e.list_hits.extend(self.lists.match_asn(asn));
        }
        e
    }

    /// Geo, lists and status in one value.
    pub fn status(&self) -> EnrichStatus {
        EnrichStatus {
            geo: self.geo.status(),
            lists: self.lists.list(),
            lists_updating: self.lists.updating(),
        }
    }

    fn notes(&self, out: &mut Vec<String>, wants_geo: bool) {
        if wants_geo && !self.geo.ready() {
            let st = self.geo.status();
            out.push(match (st.downloading, st.last_error) {
                (true, _) => {
                    "country/ASN unknown for now: the DB-IP database is downloading (first use); ask again in \
                              a minute"
                        .into()
                }
                (false, Some(e)) => format!("country/ASN unknown: the geo database download failed ({e})"),
                (false, None) => "country/ASN unknown: no geo database yet (net_lists action=update list=geo \
                                  downloads it)"
                    .into(),
            });
        }
        if self.lists.updating()
            && self
                .lists
                .index()
                .lists
                .values()
                .all(|e| e.fetched.is_none())
        {
            out.push(
                "threat lists are downloading (first use): list hits may be missing for now".into(),
            );
        }
    }

    /// Everything known locally about `target` (blocking: forward DNS, rDNS and a first-use geo download are
    /// each bounded; run it off the async runtime). RDAP is the tool's job ([`rdap::query`]).
    pub fn lookup(&self, target: &str, opts: LookupOpts) -> LookupResult {
        let t0 = Instant::now();
        self.kick();
        let parsed = match Target::parse(target) {
            Ok(t) => t,
            Err(e) => {
                let mut r = LookupResult::new(target, "invalid");
                r.error = Some(e);
                return r;
            }
        };
        let mut r = LookupResult::new(target, parsed.kind());
        let mut ips: Vec<IpAddr> = Vec::new();
        let mut domain = None;
        match &parsed {
            Target::Ip(ip) => ips.push(*ip),
            Target::Domain(name) => {
                r.registrable_domain = Some(crate::dns::psl::registrable_domain(name));
                r.domain_hits = self.lists.match_domain(name);
                match rdns::forward(name, FORWARD_DEADLINE) {
                    Ok(a) => ips.extend(a.into_iter().take(MAX_ANSWERS)),
                    Err(e) => r.notes.push(format!("forward lookup failed: {e}")),
                }
                domain = Some(name.clone());
            }
            Target::Cidr(net) => {
                ips.push(net.network());
                r.network = Some(NetworkReport {
                    cidr: net.to_string(),
                    addresses: match net {
                        IpNet::V4(n) => (1u64 << (32 - u32::from(n.prefix_len()))).to_string(),
                        IpNet::V6(n) => 1u128
                            .checked_shl(128 - u32::from(n.prefix_len()))
                            .map_or_else(
                                || "340282366920938463463374607431768211456".to_owned(),
                                |v| v.to_string(),
                            ),
                    },
                    scope: rdns::scope(net.network()),
                    list_hits: self.lists.match_net(*net, 20),
                });
            }
            Target::Asn(_) => {}
        }
        let wants_geo = matches!(parsed, Target::Asn(_))
            || ips.iter().any(|ip| rdns::scope(*ip) == AddrScope::Public);
        if wants_geo && !self.geo.ready() {
            self.geo.wait_ready(GEO_WAIT.saturating_sub(t0.elapsed()));
        }
        if let Target::Asn(n) = parsed {
            let info = self.geo.asn_info(n);
            r.asn = Some(AsnReport {
                asn: n,
                as_name: info.as_ref().map(|i| i.0.clone()),
                prefix_count: info.as_ref().map_or(0, |i| i.1.len()),
                prefixes: info
                    .map(|i| i.1.into_iter().take(MAX_SHOWN_PREFIXES).collect())
                    .unwrap_or_default(),
                list_hits: self.lists.match_asn(n),
            });
            if r.asn.as_ref().is_some_and(|a| a.as_name.is_none()) && self.geo.ready() {
                r.notes
                    .push(format!("AS{n} has no prefixes in the ASN database"));
            }
        }
        let names = if opts.rdns {
            self.rdns.resolve(&ips, RDNS_DEADLINE)
        } else {
            vec![None; ips.len()]
        };
        for (ip, name) in ips.into_iter().zip(names) {
            let mut e = self.base(ip);
            e.rdns = name;
            e.domain.clone_from(&domain);
            r.addresses.push(AddrReport { ip, enrichment: e });
        }
        self.notes(&mut r.notes, wants_geo);
        r
    }
}

impl Enrich for Enricher {
    fn enrich(&self, ip: IpAddr) -> Enrichment {
        self.kick();
        let mut e = self.base(ip);
        e.rdns = self.rdns.cached(ip).flatten();
        if e.rdns.is_none() {
            self.rdns.request(ip);
        }
        e
    }

    fn lookup_domain(&self, name: &str) -> Vec<ListHit> {
        self.kick();
        self.lists.match_domain(name)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An offline enricher over a temp dir with test geo databases, a Feodo copy and a domain list.
    pub(crate) fn fixture(dir: &Path) -> Enricher {
        let en = Enricher::with_rdns(
            dir,
            false,
            rdns::Rdns::with_resolver(|ip| {
                (ip == "1.1.1.1".parse::<IpAddr>().unwrap()).then(|| "one.one.one.one".to_owned())
            }),
        );
        let ym = geo::month(chrono::Utc::now(), 0);
        let epoch = chrono::Utc::now().timestamp() as u64 - 3600;
        en.geo
            .install_gz(
                geo::Provider::Dbip,
                geo::Edition::Country,
                &ym,
                &testdb::gzip(&testdb::country_db(epoch)),
            )
            .unwrap();
        en.geo
            .install_gz(
                geo::Provider::Dbip,
                geo::Edition::Asn,
                &ym,
                &testdb::gzip(&testdb::asn_db(epoch)),
            )
            .unwrap();
        en.geo.reload();
        en.lists
            .store("feodo", b"8.8.8.8\n203.0.113.9\n", vec!["u".into()]);
        en.lists
            .store("hagezi-tif", b"evil.example\n", vec!["u".into()]);
        en.lists.reload();
        en
    }

    #[test]
    fn targets_parse() {
        assert_eq!(
            Target::parse(" 1.1.1.1 ").unwrap(),
            Target::Ip("1.1.1.1".parse().unwrap())
        );
        assert_eq!(
            Target::parse("[::1]").unwrap(),
            Target::Ip("::1".parse().unwrap())
        );
        assert_eq!(Target::parse("AS13335").unwrap(), Target::Asn(13335));
        assert_eq!(Target::parse("asn15169").unwrap(), Target::Asn(15169));
        assert_eq!(
            Target::parse("10.1.2.3/8").unwrap(),
            Target::Cidr("10.0.0.0/8".parse().unwrap())
        );
        assert_eq!(
            Target::parse("GitHub.com.").unwrap(),
            Target::Domain("github.com".into())
        );
        assert!(Target::parse("not a target").is_err());
        assert!(Target::parse("10.0.0.0/33").is_err());
        assert!(Target::parse("a..b").is_err());
    }

    #[test]
    fn enrich_is_offline_and_complete_for_public_addresses() {
        let dir = tempfile::tempdir().unwrap();
        let en = fixture(dir.path());
        let e = en.enrich("8.8.8.8".parse().unwrap());
        assert_eq!(e.country.as_deref(), Some("US"));
        assert_eq!(
            (e.asn, e.as_name.as_deref()),
            (Some(15169), Some("Google LLC"))
        );
        assert_eq!(e.scope, AddrScope::Public);
        assert_eq!(
            e.list_hits,
            vec![ListHit {
                list: "feodo".into(),
                entry: "8.8.8.8".into(),
                licence: "CC0-1.0".into()
            }]
        );
        let p = en.enrich("192.168.1.10".parse().unwrap());
        assert_eq!((p.scope, p.country), (AddrScope::Private, None));
        assert_eq!(
            en.lookup_domain("cdn.evil.example")[0].entry,
            "evil.example"
        );
        assert!(en.lookup_domain("example.com").is_empty());
    }

    #[test]
    fn lookup_covers_ip_cidr_asn_domain_and_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let en = fixture(dir.path());
        let r = en.lookup("1.1.1.1", LookupOpts { rdns: true });
        let a = &r.addresses[0].enrichment;
        assert_eq!(
            (a.country.as_deref(), a.asn, a.rdns.as_deref()),
            (Some("AU"), Some(13335), Some("one.one.one.one"))
        );
        assert!(r.shows_geo() && r.notes.is_empty(), "{:?}", r.notes);

        let r = en.lookup("1.1.1.1", LookupOpts { rdns: false });
        assert_eq!(r.addresses[0].enrichment.rdns, None);

        let r = en.lookup("203.0.113.0/24", LookupOpts { rdns: false });
        let n = r.network.as_ref().unwrap();
        assert_eq!(
            (n.cidr.as_str(), n.addresses.as_str(), n.scope),
            ("203.0.113.0/24", "256", AddrScope::Bogon)
        );
        assert_eq!(n.list_hits[0].entry, "203.0.113.9/32");
        let r = en.lookup("10.0.0.0/8", LookupOpts { rdns: false });
        assert_eq!(r.network.as_ref().unwrap().scope, AddrScope::Private);
        assert!(r.all_hits().is_empty());

        let r = en.lookup("AS13335", LookupOpts::default());
        let asn = r.asn.as_ref().unwrap();
        assert_eq!(
            (asn.as_name.as_deref(), asn.prefix_count),
            (Some("Cloudflare, Inc."), 2)
        );
        assert!(r.shows_geo());

        let r = en.lookup("localhost", LookupOpts { rdns: false });
        assert_eq!(r.kind, "domain");
        assert!(r.addresses.iter().any(|a| a.ip.is_loopback()), "{r:?}");
        assert!(
            r.addresses
                .iter()
                .all(|a| a.enrichment.domain.as_deref() == Some("localhost"))
        );

        let r = en.lookup("??", LookupOpts::default());
        assert_eq!(r.kind, "invalid");
        assert!(r.error.is_some());
    }

    #[test]
    fn missing_geo_database_answers_null_with_a_note_quickly() {
        let dir = tempfile::tempdir().unwrap();
        let en = Enricher::with_rdns(dir.path(), false, rdns::Rdns::with_resolver(|_| None));
        let t = Instant::now();
        let r = en.lookup("1.1.1.1", LookupOpts { rdns: false });
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        assert_eq!(r.addresses[0].enrichment.country, None);
        assert!(
            r.notes.iter().any(|n| n.contains("no geo database")),
            "{:?}",
            r.notes
        );
    }
}
