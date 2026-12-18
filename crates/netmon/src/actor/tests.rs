use std::collections::VecDeque;
use std::net::Ipv4Addr;
use std::sync::Arc;

use super::*;
use crate::observe::{DnsSource, IfaceSource, ProcBytesSource, SocketSource};
use crate::types::{DnsTransport, Enrichment, IfaceCounters, ListHit, ProcBytes, ProcRef};

/// A minute boundary (2027-01-15 08:00 UTC), so tests control which minute a tick falls in.
const T0: i64 = 1_800_000_000_000;

struct Script<T>(VecDeque<Vec<T>>);

impl<T> Script<T> {
    fn new(polls: Vec<Vec<T>>) -> Box<Self> {
        Box::new(Self(polls.into()))
    }
    fn next(&mut self) -> Vec<T> {
        self.0.pop_front().unwrap_or_default()
    }
}

impl SocketSource for Script<SocketRow> {
    fn name(&self) -> &'static str {
        "socket_script"
    }
    fn snapshot(&mut self) -> anyhow::Result<Vec<SocketRow>> {
        Ok(self.next())
    }
    fn blind_spots(&self) -> Vec<String> {
        vec!["other users' sockets".into()]
    }
}

impl ProcBytesSource for Script<ProcBytes> {
    fn name(&self) -> &'static str {
        "proc_script"
    }
    fn poll(&mut self) -> anyhow::Result<Vec<ProcBytes>> {
        Ok(self.next())
    }
    fn blind_spots(&self) -> Vec<String> {
        Vec::new()
    }
}

impl IfaceSource for Script<IfaceCounters> {
    fn poll(&mut self) -> anyhow::Result<Vec<IfaceCounters>> {
        Ok(self.next())
    }
}

impl DnsSource for Script<DnsEvent> {
    fn name(&self) -> &'static str {
        "dns_script"
    }
    fn poll(&mut self) -> anyhow::Result<Vec<DnsEvent>> {
        Ok(self.next())
    }
    fn blind_spots(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Failing;
impl SocketSource for Failing {
    fn name(&self) -> &'static str {
        "failing"
    }
    fn snapshot(&mut self) -> anyhow::Result<Vec<SocketRow>> {
        anyhow::bail!("permission denied")
    }
    fn blind_spots(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Geo;
impl Enrich for Geo {
    fn enrich(&self, ip: IpAddr) -> Enrichment {
        Enrichment {
            country: Some("US".into()),
            asn: Some(13335),
            as_name: Some("CF".into()),
            ..Enrichment::bare(ip)
        }
    }
    fn lookup_domain(&self, name: &str) -> Vec<ListHit> {
        if name == "example.com" {
            vec![ListHit {
                list: "user:test".into(),
                entry: name.into(),
                licence: "user".into(),
            }]
        } else {
            Vec::new()
        }
    }
}

fn proc_(pid: u32, name: &str) -> ProcRef {
    ProcRef {
        pid,
        name: name.into(),
        path: None,
        user: None,
    }
}

fn pb(pid: u32, name: &str, i: u64, o: u64) -> ProcBytes {
    ProcBytes {
        ts: 0,
        proc_: proc_(pid, name),
        bytes_in: i,
        bytes_out: o,
        iface: None,
    }
}

fn sock(remote: &str, pid: u32, name: &str, i: u64, o: u64) -> SocketRow {
    SocketRow {
        proto: Proto::Tcp,
        local: "192.168.1.2:50000".parse().unwrap(),
        remote: Some(remote.parse().unwrap()),
        state: Some("established".into()),
        proc_: Some(proc_(pid, name)),
        bytes_in: Some(i),
        bytes_out: Some(o),
    }
}

fn dns_ev(name: &str, answers: &[&str], process: Option<&str>) -> DnsEvent {
    DnsEvent {
        ts: T0,
        proc_: process.map(|p| proc_(9, p)),
        name: Some(name.into()),
        name_hash: None,
        qtype: Some("A".into()),
        rcode: Some("noerror".into()),
        answers: answers.iter().map(|s| s.to_string()).collect(),
        ttl: None,
        resolver: None,
        transport: DnsTransport::Udp,
        source: "dns_script".into(),
    }
}

fn keys(r: &UsageReport) -> Vec<(&str, u64, u64)> {
    r.rows
        .iter()
        .map(|r| (r.key.as_str(), r.bytes_in, r.bytes_out))
        .collect()
}

#[test]
fn tick_polls_sources_and_spawned_actor_stops() {
    let mut o = Observers::default();
    o.sockets.push(Script::new(vec![vec![sock(
        "1.1.1.1:443",
        1,
        "curl",
        0,
        0,
    )]]));
    o.sockets.push(Box::new(Failing));
    let mut a = NetmonActor::new(o);
    a.tick();
    assert_eq!(a.ticks(), 1);
    assert_eq!(a.sockets().len(), 1);
    let st = a.handle().status();
    assert_eq!(st.sources, ["socket_script", "failing"]);
    assert_eq!(st.blind_spots, ["other users' sockets"]);
    assert_eq!(st.source_errors, ["failing: permission denied"]);
    let h = NetmonActor::new(Observers::default()).spawn().unwrap();
    let handle = h.handle();
    h.stop();
    assert!(!handle.status().running);
}

#[test]
fn process_counters_become_usage_and_drops_are_new_baselines() {
    let mut o = Observers::default();
    o.proc_bytes.push(Script::new(vec![
        vec![pb(1, "curl", 1_000, 100)],
        vec![pb(1, "curl", 1_500, 150), pb(2, "ssh", 10, 20)],
        // curl's counter went down (a socket closed): nothing new, 200/10 is the new baseline.
        vec![pb(1, "curl", 200, 10), pb(2, "ssh", 10, 20)],
    ]));
    let mut a = NetmonActor::new(o);
    for i in 0..3 {
        a.tick_at(T0 + 10_000 + i * 1_000);
    }
    let r = a.handle().usage_at(
        T0 + 13_000,
        60_000,
        UsageGroup::Process,
        Direction::Both,
        10,
    );
    assert_eq!(keys(&r), [("curl", 500, 50), ("ssh", 10, 20)]);
    assert_eq!((r.total_in, r.total_out), (510, 70));
    assert_eq!(r.resolution, "1s");
    // Interface grouping sees nothing: no interface source.
    let r = a.handle().usage_at(
        T0 + 13_000,
        60_000,
        UsageGroup::Interface,
        Direction::Both,
        10,
    );
    assert!(r.rows.is_empty());
}

#[test]
fn socket_bytes_join_dns_and_enrichment_and_flush_minutes() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = Observers::default();
    o.sockets.push(Script::new(vec![
        vec![sock("104.16.1.1:443", 1, "curl", 100, 10)],
        vec![
            sock("104.16.1.1:443", 1, "curl", 600, 60),
            sock("9.9.9.9:53", 2, "dig", 5, 5),
        ],
        vec![sock("104.16.1.1:443", 1, "curl", 1_600, 160)],
    ]));
    o.ifaces.push(Script::new(vec![
        vec![IfaceCounters {
            ts: 0,
            name: "en0".into(),
            bytes_in: 0,
            bytes_out: 0,
            packets_in: 0,
            packets_out: 0,
        }],
        vec![IfaceCounters {
            ts: 0,
            name: "en0".into(),
            bytes_in: 4_000,
            bytes_out: 400,
            packets_in: 4,
            packets_out: 2,
        }],
    ]));
    o.dns.push(Script::new(vec![vec![dns_ev(
        "api.Example.com.",
        &["104.16.1.1"],
        Some("curl"),
    )]]));
    let mut a = NetmonActor::with_data_dir(o, dir.path(), Arc::new(Geo));
    a.tick_at(T0 + 58_000);
    a.tick_at(T0 + 59_000);
    a.tick_at(T0 + 60_000);
    let h = a.handle();
    let now = T0 + 61_000;
    let u = |g| h.usage_at(now, 300_000, g, Direction::In, 10);
    // First socket poll primes; dig's socket appeared after priming and counts in full.
    assert_eq!(
        keys(&u(UsageGroup::Host)),
        [("api.example.com", 1_500, 150), ("9.9.9.9", 5, 5)]
    );
    assert_eq!(keys(&u(UsageGroup::Domain))[0], ("example.com", 1_500, 150));
    assert_eq!(keys(&u(UsageGroup::Country)), [("US", 1_505, 155)]);
    assert_eq!(keys(&u(UsageGroup::Asn)), [("AS13335 CF", 1_505, 155)]);
    assert_eq!(
        keys(&u(UsageGroup::Service)),
        [("https", 1_500, 150), ("domain", 5, 5)]
    );
    assert_eq!(keys(&u(UsageGroup::Interface)), [("en0", 4_000, 400)]);
    assert_eq!(
        h.dns_name(&"104.16.1.1".parse().unwrap()).as_deref(),
        Some("api.example.com")
    );

    // The minute T0..T0+60s ended at the third tick: it is in rollups_1m.
    let mut rolled: Vec<(String, u64)> = h
        .with_store(|s| s.rollups("domain", T0, T0 + 60_000).unwrap())
        .unwrap()
        .into_iter()
        .map(|r| (r.key, r.bytes_in))
        .collect();
    rolled.sort();
    assert_eq!(
        rolled,
        [("9.9.9.9".to_owned(), 5), ("example.com".to_owned(), 500)]
    );
    let iface = h
        .with_store(|s| s.rollups("interface", T0, T0 + 60_000).unwrap())
        .unwrap();
    assert_eq!((iface[0].bytes_in, iface[0].packets), (4_000, Some(6)));
    // A 1 h window reads the stored minute plus the unflushed buckets: same totals at 1 min resolution.
    let long = h.usage_at(now, 3_600_000, UsageGroup::Domain, Direction::In, 10);
    assert_eq!(long.resolution, "1m");
    assert_eq!(keys(&long)[0], ("example.com", 1_500, 150));
    assert!(
        long.covered_secs < 3_600,
        "history is shorter than the window: {}",
        long.covered_secs
    );
}

#[test]
fn seen_sets_record_first_sightings() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = Observers::default();
    o.dns.push(Script::new(vec![vec![dns_ev(
        "api.example.com",
        &["104.16.1.1"],
        Some("curl"),
    )]]));
    o.sockets.push(Script::new(vec![
        vec![],
        vec![
            sock("104.16.1.1:443", 1, "curl", 0, 0),
            sock("127.0.0.1:8080", 1, "curl", 0, 0),
        ],
    ]));
    let mut a = NetmonActor::with_data_dir(o, dir.path(), Arc::new(Geo));
    a.tick_at(T0);
    a.tick_at(T0 + 1_000);
    let h = a.handle();
    let first = |k, key: &str| h.with_store(|s| s.first_seen(k, key).unwrap()).unwrap();
    assert_eq!(first(SeenKind::Domain, "example.com"), Some(T0));
    assert_eq!(
        first(SeenKind::ProcessDomain, "curl → example.com"),
        Some(T0)
    );
    assert_eq!(first(SeenKind::Ip, "104.16.1.1"), Some(T0 + 1_000));
    assert_eq!(first(SeenKind::Process, "curl"), Some(T0 + 1_000));
    assert_eq!(first(SeenKind::Country, "US"), Some(T0 + 1_000));
    assert_eq!(first(SeenKind::Asn, "AS13335 CF"), Some(T0 + 1_000));
    assert_eq!(
        first(SeenKind::Ip, "127.0.0.1"),
        None,
        "loopback is not a destination"
    );
    let new = h.new_since(T0, NewKind::Domains, 10).unwrap();
    assert_eq!(new.len(), 1);
    assert_eq!(
        (new[0].key.as_str(), new[0].first_process.as_deref()),
        ("example.com", Some("curl"))
    );
    assert_eq!(new[0].list_hits.len(), 1);
    assert!(
        h.new_since(T0 + 2_000, NewKind::Destinations, 10)
            .unwrap()
            .is_empty()
    );
    let new = h.new_since(T0, NewKind::Processes, 10).unwrap();
    assert_eq!(new[0].key, "curl");
}

#[test]
fn eviction_caps_hold() {
    let mut o = Observers::default();
    let many: Vec<SocketRow> = (0..MAX_SOCKETS as u32 + 5)
        .map(|i| SocketRow {
            proto: Proto::Udp,
            local: SocketAddr::new(Ipv4Addr::from(i).into(), 1),
            remote: None,
            state: None,
            proc_: None,
            bytes_in: None,
            bytes_out: None,
        })
        .collect();
    o.sockets.push(Script::new(vec![many]));
    let events: Vec<DnsEvent> = (0..MAX_DNS_EVENTS_MEM + 5)
        .map(|_| dns_ev("a.example", &[], None))
        .collect();
    o.dns.push(Script::new(vec![events]));
    let mut a = NetmonActor::new(o);
    a.tick_at(T0);
    let st = a.handle().status();
    assert_eq!(st.sockets, MAX_SOCKETS);
    assert_eq!(st.dns_events, MAX_DNS_EVENTS_MEM);
    for i in 1..700 {
        a.tick_at(T0 + i * 1_000);
    }
    assert!(a.handle().status().buckets <= window::MAX_BUCKETS);
}

#[test]
fn dns_filter_matches_process_and_domain() {
    let mut o = Observers::default();
    let now = now_ms();
    let mut e1 = dns_ev("api.example.com", &[], Some("curl"));
    let mut e2 = dns_ev("cdn.other.net", &[], Some("Safari"));
    e1.ts = now;
    e2.ts = now;
    o.dns.push(Script::new(vec![vec![e1, e2]]));
    let mut a = NetmonActor::new(o);
    a.tick();
    let h = a.handle();
    let f = DnsFilter {
        process: Some("SAF".into()),
        domain: None,
    };
    assert_eq!(h.dns(60_000, &f).0.len(), 1);
    let f = DnsFilter {
        process: None,
        domain: Some("example.com".into()),
    };
    assert_eq!(
        h.dns(60_000, &f).0[0].name.as_deref(),
        Some("api.example.com")
    );
    let f = DnsFilter {
        process: Some("9".into()),
        domain: None,
    };
    assert_eq!(h.dns(60_000, &f).0.len(), 2, "pid 9 asked both");
}
