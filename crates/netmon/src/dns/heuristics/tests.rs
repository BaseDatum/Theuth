//! Fixture tests (`tests/fixtures/dns/`): each synthetic scenario fires its finding; benign traffic fires none.

use std::net::IpAddr;

use super::*;
use crate::enrich::NullEnrich;
use crate::types::{Enrichment, ProcRef};

macro_rules! fixture {
    ($f:literal) => {
        include_str!(concat!("../../../tests/fixtures/dns/", $f))
    };
}

fn events(text: &str) -> Vec<DnsEvent> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Threat/DoH lists and ASNs for the tests: `bad-domain.example` and `203.0.113.66` are listed, `9.9.9.9` is on
/// the DoH list, the ASN is the first octet.
struct TestEnrich;

impl Enrich for TestEnrich {
    fn enrich(&self, ip: IpAddr) -> Enrichment {
        let mut e = Enrichment::bare(ip);
        if let IpAddr::V4(v4) = ip {
            e.asn = Some(u32::from(v4.octets()[0]));
        }
        let hit = |list: &str| ListHit {
            list: list.into(),
            entry: ip.to_string(),
            licence: "test".into(),
        };
        match ip.to_string().as_str() {
            "203.0.113.66" => e.list_hits.push(hit("feodo")),
            "9.9.9.9" => e.list_hits.push(hit(DOH_LIST)),
            _ => {}
        }
        e
    }

    fn lookup_domain(&self, name: &str) -> Vec<ListHit> {
        if name.ends_with("bad-domain.example") {
            vec![ListHit {
                list: "urlhaus".into(),
                entry: "bad-domain.example".into(),
                licence: "test".into(),
            }]
        } else {
            Vec::new()
        }
    }
}

fn analyzer(enrich: Arc<dyn Enrich>) -> Analyzer {
    let mut a = Analyzer::new(Arc::new(MemoryHistory::default()), enrich);
    a.set_resolvers(["192.168.8.53".parse().unwrap()]);
    a.learning_until(i64::MAX);
    a
}

fn run(text: &str) -> Vec<Finding> {
    let mut a = analyzer(Arc::new(TestEnrich));
    for e in events(text) {
        a.ingest(&e, &[]);
    }
    a.findings()
}

fn kinds(f: &[Finding]) -> Vec<(String, Severity)> {
    f.iter().map(|f| (f.kind.clone(), f.severity)).collect()
}

#[test]
fn dga_burst_is_high_and_names_the_process() {
    let f = run(fixture!("dga_burst.jsonl"));
    let dga = f
        .iter()
        .find(|f| f.kind == "dga" && f.severity == Severity::High)
        .unwrap_or_else(|| panic!("{f:#?}"));
    assert_eq!(dga.process.as_deref(), Some("updaterd"));
    assert!(dga.reason.contains("machine-generated"), "{}", dga.reason);
    assert!(dga.evidence.len() >= DGA_BURST);
    assert!(dga.first_seen < dga.last_seen);
    assert!(
        f.iter()
            .any(|f| f.kind == "nxdomain_burst" && f.severity >= Severity::Medium),
        "{:?}",
        kinds(&f)
    );
}

#[test]
fn tunnel_is_high() {
    let f = run(fixture!("tunnel.jsonl"));
    let t = f
        .iter()
        .find(|f| f.kind == "tunnel" && f.severity == Severity::High)
        .unwrap_or_else(|| panic!("{:?}", kinds(&f)));
    assert_eq!(t.domain.as_deref(), Some("exfil-tunnel.com"));
    assert!(t.reason.contains("TXT"), "{}", t.reason);
    assert!(
        f.iter().any(|f| f.id.starts_with("tunnel:long:")),
        "long labels flagged: {:?}",
        kinds(&f)
    );
    // Hex chunks are not DGA-scored: their registrable label is `exfil-tunnel`.
    assert!(!f.iter().any(|f| f.kind == "dga"), "{:?}", kinds(&f));
}

#[test]
fn nxdomain_burst_works_on_hashed_names() {
    let f = run(fixture!("nxdomain_burst_hashed.jsonl"));
    assert_eq!(kinds(&f), [("nxdomain_burst".to_owned(), Severity::Medium)]);
    assert_eq!(f[0].process.as_deref(), Some("helperd"));
    assert!(
        f[0].evidence
            .iter()
            .all(|e| e.starts_with("NXDOMAIN hash ")),
        "{:?}",
        f[0].evidence
    );
}

#[test]
fn doh_bypass_by_name_hash_and_socket() {
    let mut a = analyzer(Arc::new(TestEnrich));
    let sockets: Vec<SocketRow> =
        serde_json::from_str(fixture!("doh_bypass_sockets.json")).unwrap();
    for e in events(fixture!("doh_bypass.jsonl")) {
        a.ingest(&e, &sockets);
    }
    let f = a.findings();
    let by = |p: &str| {
        f.iter()
            .filter(|x| x.kind == "bypass" && x.process.as_deref() == Some(p))
            .collect::<Vec<_>>()
    };
    assert_eq!(by("sketchy-agent")[0].severity, Severity::Medium, "{f:#?}");
    assert_eq!(by("sketchy-agent")[0].domain.as_deref(), Some("dns.google"));
    assert_eq!(
        by("firefox").iter().map(|x| x.severity).max(),
        Some(Severity::Info),
        "browsers may use DoH"
    );
    let py = by("Python");
    assert_eq!(
        py[0].domain.as_deref(),
        Some("cloudflare-dns.com"),
        "matched by name hash: {f:#?}"
    );
    assert_eq!(py[0].severity, Severity::Medium);
    assert!(by("miner")[0].reason.contains("8.8.8.8"));
    assert_eq!(by("agentd")[0].severity, Severity::Medium);
    assert!(
        by("mDNSResponder").is_empty(),
        "the OS resolver is not a bypass"
    );
    assert!(
        by("curl").is_empty(),
        "the configured resolver is not a bypass"
    );
    assert!(by("git-remote-http").is_empty());
    // Each socket is judged once, however many events arrive.
    let before = a.findings();
    let again = a.check_sockets(&sockets, 0);
    assert!(again.is_empty());
    assert_eq!(a.findings().len(), before.len());
}

#[test]
fn rebinding_only_for_public_names() {
    let f = run(fixture!("rebinding.jsonl"));
    assert_eq!(
        kinds(&f),
        [("rebinding".to_owned(), Severity::Medium)],
        "{f:#?}"
    );
    assert_eq!(f[0].domain.as_deref(), Some("attacker-rebind.com"));
}

#[test]
fn fast_flux_needs_addresses_ttl_and_asns() {
    let f = run(fixture!("fast_flux.jsonl"));
    let ff = f
        .iter()
        .find(|f| f.kind == "fast_flux")
        .unwrap_or_else(|| panic!("{f:#?}"));
    assert_eq!(ff.domain.as_deref(), Some("flux.bad-flux.net"));
    assert!(ff.reason.contains("3 networks"), "{}", ff.reason);
    // Without ASN data there is no fast-flux finding.
    let mut a = analyzer(Arc::new(NullEnrich));
    for e in events(fixture!("fast_flux.jsonl")) {
        a.ingest(&e, &[]);
    }
    assert!(!a.findings().iter().any(|f| f.kind == "fast_flux"));
}

#[test]
fn benign_traffic_produces_no_findings() {
    let f = run(fixture!("benign.jsonl"));
    assert!(f.is_empty(), "{f:#?}");
}

/// False-positive guard: a real 5-minute `log show` of this Mac's mDNSResponder (333, 2026-12-17 21:15 UTC,
/// reduced to `timestamp` + `eventMessage`; names hashed by the OS) yields no high-severity finding.
#[test]
fn real_five_minutes_of_macos_traffic_has_no_high_findings() {
    let events = super::super::macos::parse_ndjson(fixture!("macos_mdns_5m.ndjson"));
    assert!(events.len() > 100, "{} events", events.len());
    let mut a = analyzer(Arc::new(NullEnrich));
    for e in &events {
        a.ingest(e, &[]);
    }
    let high: Vec<Finding> = a
        .findings()
        .into_iter()
        .filter(|f| f.severity == Severity::High)
        .collect();
    assert!(high.is_empty(), "{high:#?}");
}

#[test]
fn known_bad_domain_and_answer() {
    let ev = |name: &str, answers: &[&str]| DnsEvent {
        ts: 10,
        proc_: Some(ProcRef {
            pid: 1,
            name: "app".into(),
            path: None,
            user: None,
        }),
        name: Some(name.into()),
        name_hash: None,
        qtype: Some("A".into()),
        rcode: Some("noerror".into()),
        answers: answers.iter().map(|s| (*s).to_owned()).collect(),
        ttl: Some(3600),
        resolver: None,
        transport: crate::types::DnsTransport::Udp,
        source: "t".into(),
    };
    let mut a = analyzer(Arc::new(TestEnrich));
    let new = a.ingest(&ev("cdn.bad-domain.example", &[]), &[]);
    assert_eq!(kinds(&new), [("known_bad".to_owned(), Severity::High)]);
    assert!(new[0].reason.contains("urlhaus"));
    let new = a.ingest(&ev("innocent-looking.com", &["203.0.113.66"]), &[]);
    assert_eq!(kinds(&new), [("known_bad".to_owned(), Severity::High)]);
    // Repeats are deduplicated: no new finding, last_seen moves.
    let mut again = ev("cdn.bad-domain.example", &[]);
    again.ts = 99;
    assert!(a.ingest(&again, &[]).is_empty());
    let f = a.findings();
    assert_eq!(f.len(), 2);
    assert_eq!(f[0].last_seen, 99);
}

#[test]
fn newly_seen_after_learning() {
    let mut a = Analyzer::new(Arc::new(MemoryHistory::default()), Arc::new(NullEnrich));
    a.learning_until(100);
    let ev = |ts: i64, name: &str| DnsEvent {
        ts,
        proc_: None,
        name: Some(name.into()),
        name_hash: None,
        qtype: Some("A".into()),
        rcode: Some("noerror".into()),
        answers: vec![],
        ttl: None,
        resolver: None,
        transport: crate::types::DnsTransport::Udp,
        source: "t".into(),
    };
    assert!(
        a.ingest(&ev(50, "www.known.com"), &[]).is_empty(),
        "learning"
    );
    assert!(
        a.ingest(&ev(150, "api.known.com"), &[]).is_empty(),
        "same registrable domain"
    );
    let new = a.ingest(&ev(200, "brand-new.org"), &[]);
    assert_eq!(kinds(&new), [("newly_seen".to_owned(), Severity::Info)]);
}

#[test]
fn dga_scoring_separates_words_from_noise() {
    for n in [
        "googlesyndication.com",
        "msftconnecttest.com",
        "microsoftonline.com",
        "githubusercontent.com",
        "cloudflare-dns.com",
        "wikipedia.org",
        "doubleclick.net",
        "whatsapp.net",
        "browser-intake-datadoghq.com",
        "app-measurement.com",
        "d2c8v52ll5s99u.cloudfront.net",
        "xn--80ak6aa92e.com",
        "1password.com",
    ] {
        assert!(dga_reason(n).is_none(), "{n}: {:?}", dga_reason(n));
    }
    for n in [
        "kxjwqpzrtmvbnc.com",
        "qwhfbsnlkdmrtz.net",
        "x7k2q9z4w8p3.biz",
    ] {
        assert!(dga_reason(n).is_some(), "{n} should look generated");
    }
}

#[test]
fn own_lookups_are_not_judged() {
    let mut a = analyzer(Arc::new(NullEnrich));
    let me = std::process::id();
    for i in 0..40 {
        let line = format!(
            r#"{{"ts":{},"process":{{"pid":{me},"name":"t"}},"qtype":"PTR","rcode":"nxdomain","answers":[],"transport":"udp","source":"fixture","name":"{i}.2.0.192.in-addr.arpa"}}"#,
            1_797_555_481_000i64 + i * 100
        );
        a.ingest(&serde_json::from_str(&line).unwrap(), &[]);
    }
    assert!(a.findings().is_empty(), "{:#?}", a.findings());
}
