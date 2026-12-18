//! Golden JSON for one value of every shared type: the wire shape lanes and the deck rely on.

use std::fmt::Debug;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::*;

/// `v` serialises to exactly `golden` and `golden` deserialises back to `v`.
fn golden<T: Serialize + DeserializeOwned + PartialEq + Debug>(v: &T, golden: Value) {
    assert_eq!(serde_json::to_value(v).unwrap(), golden);
    let back: T = serde_json::from_value(golden).unwrap();
    assert_eq!(&back, v);
}

fn safari() -> ProcRef {
    ProcRef {
        pid: 412,
        name: "Safari".into(),
        path: Some("/Applications/Safari.app".into()),
        user: None,
    }
}

#[test]
fn proto_and_proc_ref() {
    golden(&Proto::Tcp, json!("tcp"));
    golden(&Proto::Other(47), json!({"other": 47}));
    golden(
        &safari(),
        json!({"pid": 412, "name": "Safari", "path": "/Applications/Safari.app"}),
    );
}

#[test]
fn socket_row() {
    let row = SocketRow {
        proto: Proto::Tcp,
        local: "192.168.1.5:51234".parse().unwrap(),
        remote: Some("[2606:4700::1111]:443".parse().unwrap()),
        state: Some("established".into()),
        proc_: Some(safari()),
        bytes_in: Some(10),
        bytes_out: None,
    };
    golden(
        &row,
        json!({
            "proto": "tcp", "local": "192.168.1.5:51234", "remote": "[2606:4700::1111]:443",
            "state": "established", "process": {"pid": 412, "name": "Safari", "path": "/Applications/Safari.app"},
            "bytes_in": 10
        }),
    );
    let listen = SocketRow {
        remote: None,
        state: None,
        proc_: None,
        bytes_in: None,
        ..row
    };
    golden(
        &listen,
        json!({"proto": "tcp", "local": "192.168.1.5:51234"}),
    );
}

#[test]
fn counters() {
    golden(
        &ProcBytes {
            ts: 1_766_000_000_000,
            proc_: safari(),
            bytes_in: 5,
            bytes_out: 6,
            iface: Some("en0".into()),
        },
        json!({"ts": 1_766_000_000_000_i64, "process": {"pid": 412, "name": "Safari", "path": "/Applications/Safari.app"},
               "bytes_in": 5, "bytes_out": 6, "iface": "en0"}),
    );
    golden(
        &IfaceCounters {
            ts: 1,
            name: "en0".into(),
            bytes_in: 1,
            bytes_out: 2,
            packets_in: 3,
            packets_out: 4,
        },
        json!({"ts": 1, "name": "en0", "bytes_in": 1, "bytes_out": 2, "packets_in": 3, "packets_out": 4}),
    );
}

#[test]
fn dns_event_and_finding() {
    golden(
        &DnsEvent {
            ts: 2,
            proc_: None,
            name: None,
            name_hash: Some("9f1c".into()),
            qtype: Some("A".into()),
            rcode: Some("nxdomain".into()),
            answers: vec![],
            ttl: None,
            resolver: None,
            transport: DnsTransport::Udp,
            source: "mdns_log".into(),
        },
        json!({"ts": 2, "name_hash": "9f1c", "qtype": "A", "rcode": "nxdomain", "answers": [],
               "transport": "udp", "source": "mdns_log"}),
    );
    golden(&DnsTransport::Doh, json!("doh"));
    golden(
        &Finding {
            id: "f1".into(),
            kind: "nxdomain_burst".into(),
            severity: Severity::Medium,
            reason: "25 NXDOMAIN in 60 s".into(),
            evidence: vec!["a.example".into()],
            first_seen: 1,
            last_seen: 2,
            process: Some("curl".into()),
            domain: None,
        },
        json!({"id": "f1", "kind": "nxdomain_burst", "severity": "medium", "reason": "25 NXDOMAIN in 60 s",
               "evidence": ["a.example"], "first_seen": 1, "last_seen": 2, "process": "curl"}),
    );
    assert!(Severity::High > Severity::Medium && Severity::Low > Severity::Info);
}

#[test]
fn enrichment_list_hit_and_report() {
    let mut e = Enrichment::bare("1.1.1.1".parse().unwrap());
    e.country = Some("AU".into());
    e.asn = Some(13335);
    e.list_hits.push(ListHit {
        list: "feodo".into(),
        entry: "1.1.1.0/24".into(),
        licence: "CC0".into(),
    });
    golden(
        &e,
        json!({"country": "AU", "asn": 13335, "scope": "public",
               "list_hits": [{"list": "feodo", "entry": "1.1.1.0/24", "licence": "CC0"}]}),
    );
    golden(
        &SourceReport {
            sources: vec!["socket_table".into()],
            blind_spots: vec!["other users' sockets".into()],
        },
        json!({"sources": ["socket_table"], "blind_spots": ["other users' sockets"]}),
    );
    golden(&HelperState::RequiresApproval, json!("requires_approval"));
    golden(&PidAttribution::SocketJoin, json!("socket_join"));
}

#[test]
fn addr_scope() {
    let s = |a: &str| AddrScope::of(a.parse().unwrap());
    assert_eq!(s("8.8.8.8"), AddrScope::Public);
    assert_eq!(s("10.1.2.3"), AddrScope::Private);
    assert_eq!(s("100.64.0.1"), AddrScope::Private);
    assert_eq!(s("127.0.0.1"), AddrScope::Loopback);
    assert_eq!(s("169.254.1.1"), AddrScope::LinkLocal);
    assert_eq!(s("224.0.0.251"), AddrScope::Multicast);
    assert_eq!(s("0.0.0.0"), AddrScope::Bogon);
    assert_eq!(s("::1"), AddrScope::Loopback);
    assert_eq!(s("fe80::1"), AddrScope::LinkLocal);
    assert_eq!(s("fd00::1"), AddrScope::Private);
    assert_eq!(s("ff02::fb"), AddrScope::Multicast);
    assert_eq!(s("2001:db8::1"), AddrScope::Bogon);
    assert_eq!(s("::ffff:10.0.0.1"), AddrScope::Private);
    assert_eq!(s("2606:4700::1111"), AddrScope::Public);
}

#[test]
fn watch_types() {
    let rule: WatchRule =
        serde_json::from_value(json!({"name": "new", "kind": "new_destination"})).unwrap();
    assert_eq!(rule.min_severity, Severity::Low);
    assert_eq!(rule.learning_days, 7);
    golden(
        &rule,
        json!({"name": "new", "kind": "new_destination", "params": null, "min_severity": "low",
               "learning_days": 7, "muted_until": null}),
    );
    golden(
        &WatchEvent {
            id: "01J".into(),
            rule: "new".into(),
            kind: WatchKind::NewDestination,
            ts: 3,
            severity: Severity::Low,
            title: "Safari → example.com".into(),
            process: Some("Safari".into()),
            host: Some("example.com".into()),
            country: None,
            evidence: vec![],
        },
        json!({"id": "01J", "rule": "new", "kind": "new_destination", "ts": 3, "severity": "low",
               "title": "Safari → example.com", "process": "Safari", "host": "example.com", "evidence": []}),
    );
    golden(
        &WatchFile::default(),
        json!({"version": 1, "rules": [], "events": []}),
    );
}
