use super::*;
use crate::types::{DnsTransport, Severity};

const NOW: i64 = 1_800_000_000_000;

fn roll(ts: i64, kind: &str, key: &str, i: u64, o: u64) -> Rollup {
    Rollup {
        ts,
        kind: kind.into(),
        key: key.into(),
        bytes_in: i,
        bytes_out: o,
        packets: None,
    }
}

fn dns(ts: i64) -> DnsEvent {
    DnsEvent {
        ts,
        proc_: None,
        name: Some("example.com".into()),
        name_hash: None,
        qtype: Some("A".into()),
        rcode: None,
        answers: vec!["93.184.215.14".into()],
        ttl: None,
        resolver: None,
        transport: DnsTransport::Udp,
        source: "test".into(),
    }
}

#[test]
fn schema_migrates_from_empty_and_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open_in(dir.path()).unwrap();
    assert_eq!(s.version().unwrap(), MIGRATIONS.len());
    assert_eq!(s.path().unwrap(), db_path(dir.path()));
    assert_eq!(
        s.counts().unwrap(),
        vec![
            ("rollups_1m", 0),
            ("seen", 0),
            ("findings", 0),
            ("dns_log", 0)
        ]
    );
    drop(s);
    // Reopening applies nothing twice.
    let s = Store::open_in(dir.path()).unwrap();
    assert_eq!(s.version().unwrap(), MIGRATIONS.len());
    // A newer file is refused rather than written with the wrong schema.
    let c = rusqlite::Connection::open(db_path(dir.path())).unwrap();
    c.pragma_update(None, "user_version", (MIGRATIONS.len() + 1) as i64)
        .unwrap();
    drop(c);
    drop(s);
    let err = Store::open_in(dir.path()).unwrap_err().to_string();
    assert!(err.contains("newer"), "{err}");
}

#[test]
fn rollups_add_up_and_select_by_window() {
    let mut s = Store::in_memory().unwrap();
    s.add_rollups(&[
        roll(NOW, "process", "curl", 10, 1),
        roll(NOW + 60_000, "process", "curl", 5, 5),
    ])
    .unwrap();
    // The same minute flushed again adds up.
    s.add_rollups(&[roll(NOW, "process", "curl", 1, 1)])
        .unwrap();
    let r = s.rollups("process", NOW, NOW + 60_000).unwrap();
    assert_eq!(r, vec![roll(NOW, "process", "curl", 11, 2)]);
    assert_eq!(s.bytes_of("process", "curl", NOW).unwrap(), (16, 7));
    assert_eq!(s.bytes_of("process", "curl", NOW + 1).unwrap(), (5, 5));
    assert_eq!(s.first_rollup().unwrap(), Some(NOW));
    assert!(s.rollups("interface", 0, i64::MAX).unwrap().is_empty());
}

#[test]
fn seen_keeps_the_first_sighting_and_its_process() {
    let mut s = Store::in_memory().unwrap();
    s.see(&[(
        SeenKind::Domain,
        "example.com".into(),
        NOW,
        Some("curl".into()),
    )])
    .unwrap();
    s.see(&[(
        SeenKind::Domain,
        "example.com".into(),
        NOW + 5_000,
        Some("Safari".into()),
    )])
    .unwrap();
    assert_eq!(
        s.first_seen(SeenKind::Domain, "example.com").unwrap(),
        Some(NOW)
    );
    let new = s.new_since(SeenKind::Domain, NOW, 10).unwrap();
    assert_eq!(new.len(), 1);
    assert_eq!(new[0].first_seen, NOW);
    assert_eq!(new[0].last_seen, NOW + 5_000);
    assert_eq!(new[0].first_process.as_deref(), Some("curl"));
    // An earlier sighting arriving late moves first_seen back with its process.
    s.see(&[(
        SeenKind::Domain,
        "example.com".into(),
        NOW - 1_000,
        Some("wget".into()),
    )])
    .unwrap();
    let new = s.new_since(SeenKind::Domain, 0, 10).unwrap();
    assert_eq!(
        (new[0].first_seen, new[0].first_process.as_deref()),
        (NOW - 1_000, Some("wget"))
    );
    assert!(s.new_since(SeenKind::Domain, NOW, 10).unwrap().is_empty());
    assert_eq!(s.count_new_since(SeenKind::Domain, 0).unwrap(), 1);
    // Kinds are separate.
    assert_eq!(s.first_seen(SeenKind::Ip, "example.com").unwrap(), None);
    s.record_domain("other.org", NOW);
    assert_eq!(s.domain_first_seen("other.org"), Some(NOW));
}

#[test]
fn retention_prunes_each_table() {
    let mut s = Store::in_memory().unwrap();
    let old_roll = NOW - ROLLUP_RETENTION_MS - 1;
    s.add_rollups(&[
        roll(old_roll, "process", "a", 1, 1),
        roll(NOW, "process", "b", 1, 1),
    ])
    .unwrap();
    s.see(&[
        (
            SeenKind::Ip,
            "1.1.1.1".into(),
            NOW - SEEN_RETENTION_MS - 1,
            None,
        ),
        // First seen long ago but seen recently: kept.
        (
            SeenKind::Ip,
            "8.8.8.8".into(),
            NOW - SEEN_RETENTION_MS - 1,
            None,
        ),
        (SeenKind::Ip, "8.8.8.8".into(), NOW - 1, None),
    ])
    .unwrap();
    let f = |id: &str, last: i64| Finding {
        id: id.into(),
        kind: "dga".into(),
        severity: Severity::Medium,
        reason: "r".into(),
        evidence: vec![],
        first_seen: last,
        last_seen: last,
        process: None,
        domain: None,
    };
    s.put_findings(&[f("old", NOW - FINDING_RETENTION_MS - 1), f("new", NOW)])
        .unwrap();
    s.log_dns(&[dns(NOW - DNS_LOG_RETENTION_MS - 1), dns(NOW)])
        .unwrap();
    let p = s.prune(NOW).unwrap();
    assert_eq!(
        p,
        Pruned {
            rollups: 1,
            seen: 1,
            findings: 1,
            dns_log: 1
        }
    );
    assert_eq!(s.rollups("process", 0, i64::MAX).unwrap().len(), 1);
    assert_eq!(
        s.first_seen(SeenKind::Ip, "8.8.8.8").unwrap(),
        Some(NOW - SEEN_RETENTION_MS - 1)
    );
    assert_eq!(s.first_seen(SeenKind::Ip, "1.1.1.1").unwrap(), None);
    assert_eq!(
        s.findings(0, 10)
            .unwrap()
            .iter()
            .map(|f| f.id.as_str())
            .collect::<Vec<_>>(),
        ["new"]
    );
    assert_eq!(s.dns_log(0, 10).unwrap(), vec![dns(NOW)]);
}

#[test]
fn dns_log_is_bounded_by_rows() {
    let mut s = Store::in_memory().unwrap();
    let n = MAX_DNS_LOG_ROWS as usize + 3;
    s.log_dns(&(0..n).map(|i| dns(NOW + i as i64)).collect::<Vec<_>>())
        .unwrap();
    let p = s.prune(NOW).unwrap();
    assert_eq!(p.dns_log, 3);
    let newest = s.dns_log(0, 1).unwrap();
    assert_eq!(newest[0].ts, NOW + n as i64 - 1);
}

#[test]
fn findings_upsert_keeps_first_seen() {
    let mut s = Store::in_memory().unwrap();
    let mut f = Finding {
        id: "x".into(),
        kind: "nxdomain_burst".into(),
        severity: Severity::Low,
        reason: "r".into(),
        evidence: vec![],
        first_seen: NOW,
        last_seen: NOW,
        process: Some("curl".into()),
        domain: None,
    };
    s.put_findings(std::slice::from_ref(&f)).unwrap();
    f.first_seen = NOW + 10;
    f.last_seen = NOW + 10;
    f.severity = Severity::High;
    s.put_findings(&[f]).unwrap();
    let got = s.findings(0, 10).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0].first_seen, got[0].last_seen, got[0].severity),
        (NOW, NOW + 10, Severity::High)
    );
}

#[test]
fn disk_used_counts_the_netmon_dir() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(disk_used(dir.path()), 0);
    std::fs::create_dir_all(dir.path().join("netmon/geo")).unwrap();
    std::fs::write(dir.path().join("netmon/geo/a.mmdb"), [0u8; 100]).unwrap();
    std::fs::write(dir.path().join("other"), [0u8; 50]).unwrap();
    assert_eq!(disk_used(dir.path()), 100);
}

#[test]
fn seen_summary_lists_the_processes_of_a_domain_only() {
    let mut s = Store::in_memory().unwrap();
    s.see(&[
        (
            SeenKind::Domain,
            "example.com".into(),
            NOW,
            Some("curl".into()),
        ),
        (SeenKind::Domain, "example.com".into(), NOW + 5_000, None),
        (
            SeenKind::ProcessDomain,
            "curl → example.com".into(),
            NOW,
            Some("curl".into()),
        ),
        (
            SeenKind::ProcessDomain,
            "Google Chrome Helper → example.com".into(),
            NOW + 1_000,
            None,
        ),
        (
            SeenKind::ProcessDomain,
            "curl → notexample.com".into(),
            NOW,
            None,
        ),
        (
            SeenKind::Ip,
            "93.184.215.14".into(),
            NOW,
            Some("curl".into()),
        ),
    ])
    .unwrap();
    let d = s
        .seen_summary(SeenKind::Domain, "example.com")
        .unwrap()
        .unwrap();
    assert_eq!(
        (d.first_seen, d.last_seen, d.first_process.as_deref()),
        (NOW, NOW + 5_000, Some("curl"))
    );
    assert_eq!(d.processes, ["Google Chrome Helper", "curl"]);
    let ip = s
        .seen_summary(SeenKind::Ip, "93.184.215.14")
        .unwrap()
        .unwrap();
    assert!(ip.processes.is_empty());
    assert_eq!(s.seen_summary(SeenKind::Domain, "other.org").unwrap(), None);
}
