//! Joins that turn a remote endpoint into the `net_usage` group keys beyond process/interface: host (the last
//! DNS name that answered with the IP, else rDNS, else the IP), registrable domain, country, ASN and service.
//! Country/ASN come from [`Enrich`]; the name from the actor's [`DnsMap`].

use std::collections::HashMap;
use std::net::IpAddr;

use crate::enrich::Enrich;
use crate::types::{AddrScope, DnsEvent, Proto};

use super::window::Endpoint;

/// Most IP → name entries kept.
pub const MAX_DNS_ANSWERS: usize = 100_000;

/// IP → the last name whose DNS answer contained it (better than rDNS for CDNs and clouds).
#[derive(Debug, Clone, Default)]
pub struct DnsMap {
    by_ip: HashMap<IpAddr, (String, i64)>,
}

impl DnsMap {
    /// Learn the answers of `ev` (addresses among `answers`; CNAME targets are ignored).
    pub fn learn(&mut self, ev: &DnsEvent) {
        let Some(name) = ev.name.as_deref().map(|n| n.trim_end_matches('.')).filter(|n| !n.is_empty()) else {
            return;
        };
        for a in &ev.answers {
            if let Ok(ip) = a.trim().parse::<IpAddr>() {
                self.by_ip.insert(ip, (name.to_ascii_lowercase(), ev.ts));
            }
        }
        if self.by_ip.len() > MAX_DNS_ANSWERS {
            // Keep the newer half.
            let mut ts: Vec<i64> = self.by_ip.values().map(|v| v.1).collect();
            ts.sort_unstable();
            let cut = ts[ts.len() / 2];
            self.by_ip.retain(|_, v| v.1 >= cut);
        }
    }

    /// The last name that answered with `ip`.
    pub fn name(&self, ip: &IpAddr) -> Option<&str> {
        self.by_ip.get(ip).map(|v| v.0.as_str())
    }

    /// Entries held.
    pub fn len(&self) -> usize {
        self.by_ip.len()
    }

    /// Whether nothing is held.
    pub fn is_empty(&self) -> bool {
        self.by_ip.is_empty()
    }
}

/// Second-level labels under which registrations sit one level deeper (`example.co.uk`).
const SECOND_LEVEL: &[&str] = &["co", "com", "net", "org", "gov", "edu", "ac", "ne", "or", "go", "gv"];

/// The registrable domain of `name` (`a.b.example.co.uk` → `example.co.uk`).
// TODO(int): use dns::psl::registrable_domain (dns lane) instead of this two/three-label fallback.
pub fn registrable(name: &str) -> String {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    if name.parse::<IpAddr>().is_ok() {
        return name;
    }
    let labels: Vec<&str> = name.split('.').filter(|l| !l.is_empty()).collect();
    let n = labels.len();
    let keep = if n >= 3 && labels[n - 1].len() == 2 && SECOND_LEVEL.contains(&labels[n - 2]) { 3 } else { 2 };
    labels[n.saturating_sub(keep)..].join(".")
}

/// Service name of a remote port.
// TODO(int): use the enrich lane's IANA service table.
pub fn service(proto: Proto, port: u16) -> String {
    let name = match (proto, port) {
        (_, 53) => "dns",
        (Proto::Tcp, 80) | (Proto::Tcp, 8080) => "http",
        (Proto::Tcp, 443) | (Proto::Tcp, 8443) => "https",
        (Proto::Udp, 443) => "quic",
        (_, 853) => "dns-over-tls",
        (Proto::Tcp, 22) => "ssh",
        (Proto::Tcp, 25) | (Proto::Tcp, 587) | (Proto::Tcp, 465) => "smtp",
        (Proto::Tcp, 993) => "imaps",
        (Proto::Tcp, 143) => "imap",
        (Proto::Udp, 123) => "ntp",
        (Proto::Udp, 5353) => "mdns",
        (Proto::Tcp, 5223) => "apple-push",
        (_, 3478) | (_, 19302) => "stun",
        (Proto::Udp, 51820) => "wireguard",
        _ => {
            let p = match proto {
                Proto::Tcp => "tcp".to_owned(),
                Proto::Udp => "udp".to_owned(),
                Proto::Icmp => "icmp".to_owned(),
                Proto::Other(n) => format!("ip{n}"),
            };
            return format!("{p}/{port}");
        }
    };
    name.to_owned()
}

/// Every group key of one endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Joined {
    /// The IP as text.
    pub ip: String,
    /// DNS name, else rDNS, else the IP.
    pub host: String,
    /// Registrable domain of the name, else the IP.
    pub domain: String,
    /// Country code, the address scope for non-public addresses, else `unknown`.
    pub country: String,
    /// `AS<n> <name>`, the scope for non-public addresses, else `unknown`.
    pub asn: String,
    /// Service from the port.
    pub service: String,
    /// The name, when one is known (DNS or rDNS).
    pub name: Option<String>,
}

fn scope_label(s: AddrScope) -> &'static str {
    match s {
        AddrScope::Public => "public",
        AddrScope::Private => "private",
        AddrScope::Loopback => "loopback",
        AddrScope::LinkLocal => "link-local",
        AddrScope::Multicast => "multicast",
        AddrScope::Bogon => "bogon",
    }
}

/// Join `ep` with the DNS map and enrichment.
pub fn join(ep: &Endpoint, dns: &DnsMap, enrich: &dyn Enrich) -> Joined {
    let e = enrich.enrich(ep.ip);
    let name = dns.name(&ep.ip).map(str::to_owned).or_else(|| e.domain.clone()).or_else(|| e.rdns.clone());
    let ip = ep.ip.to_string();
    let public = e.scope == AddrScope::Public;
    let country = match (&e.country, public) {
        (Some(c), _) => c.clone(),
        (None, false) => scope_label(e.scope).to_owned(),
        (None, true) => "unknown".to_owned(),
    };
    let asn = match (e.asn, public) {
        (Some(n), _) => match &e.as_name {
            Some(org) => format!("AS{n} {org}"),
            None => format!("AS{n}"),
        },
        (None, false) => scope_label(e.scope).to_owned(),
        (None, true) => "unknown".to_owned(),
    };
    Joined {
        host: name.clone().unwrap_or_else(|| ip.clone()),
        domain: name.as_deref().map(registrable).unwrap_or_else(|| ip.clone()),
        ip,
        country,
        asn,
        service: e.service.clone().unwrap_or_else(|| service(ep.proto, ep.port)),
        name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enrich::NullEnrich;
    use crate::types::{DnsTransport, Enrichment, ListHit};

    fn ev(name: &str, answers: &[&str], ts: i64) -> DnsEvent {
        DnsEvent {
            ts,
            proc_: None,
            name: Some(name.into()),
            name_hash: None,
            qtype: None,
            rcode: None,
            answers: answers.iter().map(|s| s.to_string()).collect(),
            ttl: None,
            resolver: None,
            transport: DnsTransport::Unknown,
            source: "t".into(),
        }
    }

    struct Geo;
    impl Enrich for Geo {
        fn enrich(&self, ip: IpAddr) -> Enrichment {
            Enrichment { country: Some("US".into()), asn: Some(13335), as_name: Some("CLOUDFLARENET".into()), ..Enrichment::bare(ip) }
        }
        fn lookup_domain(&self, _: &str) -> Vec<ListHit> {
            Vec::new()
        }
    }

    #[test]
    fn registrable_domains() {
        assert_eq!(registrable("a.b.example.com."), "example.com");
        assert_eq!(registrable("www.bbc.co.uk"), "bbc.co.uk");
        assert_eq!(registrable("example.com"), "example.com");
        assert_eq!(registrable("localhost"), "localhost");
        assert_eq!(registrable("1.2.3.4"), "1.2.3.4");
    }

    #[test]
    fn endpoint_joins_dns_name_and_enrichment() {
        let mut m = DnsMap::default();
        m.learn(&ev("Edge.Example.COM.", &["104.16.1.1", "cname.example.net"], 1));
        let ep = Endpoint { ip: "104.16.1.1".parse().unwrap(), port: 443, proto: Proto::Tcp };
        let j = join(&ep, &m, &Geo);
        assert_eq!(j.host, "edge.example.com");
        assert_eq!(j.domain, "example.com");
        assert_eq!(j.country, "US");
        assert_eq!(j.asn, "AS13335 CLOUDFLARENET");
        assert_eq!(j.service, "https");
        // Without a name, geo DB or a public address.
        let ep = Endpoint { ip: "192.168.1.9".parse().unwrap(), port: 8009, proto: Proto::Tcp };
        let j = join(&ep, &m, &NullEnrich);
        assert_eq!((j.host.as_str(), j.domain.as_str()), ("192.168.1.9", "192.168.1.9"));
        assert_eq!((j.country.as_str(), j.asn.as_str(), j.service.as_str()), ("private", "private", "tcp/8009"));
        let ep = Endpoint { ip: "9.9.9.9".parse().unwrap(), port: 53, proto: Proto::Udp };
        assert_eq!(join(&ep, &m, &NullEnrich).country, "unknown");
    }

    #[test]
    fn dns_map_is_capped() {
        let mut m = DnsMap::default();
        for i in 0..(MAX_DNS_ANSWERS as u32 + 10) {
            let ip = std::net::Ipv4Addr::from(i).to_string();
            m.learn(&ev("x.example", &[&ip], i64::from(i)));
        }
        assert!(m.len() <= MAX_DNS_ANSWERS);
        let newest: IpAddr = std::net::Ipv4Addr::from(MAX_DNS_ANSWERS as u32 + 9).into();
        assert_eq!(m.name(&newest), Some("x.example"));
    }
}
