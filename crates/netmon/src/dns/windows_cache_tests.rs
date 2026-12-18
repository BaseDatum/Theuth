use super::*;

const CACHE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/windows/dns_client_cache.json"
));

fn rows() -> Vec<CacheRow> {
    serde_json::from_str(CACHE).expect("Get-DnsClientCache JSON recorded on P50")
}

fn find<'a>(evs: &'a [DnsEvent], name: &str, qtype: &str) -> &'a DnsEvent {
    evs.iter()
        .find(|e| e.name.as_deref() == Some(name) && e.qtype.as_deref() == Some(qtype))
        .unwrap_or_else(|| panic!("no {name} {qtype} in {evs:#?}"))
}

#[test]
fn snapshot_groups_by_entry_and_type() {
    let evs = cache_events(&rows(), 1000);
    assert_eq!(evs.len(), 12, "{evs:#?}");
    assert!(
        evs.iter()
            .all(|e| e.ts == 1000 && e.source == NAME && e.proc_.is_none())
    );

    let a = find(&evs, "daily-cloudcode-pa.googleapis.com", "A");
    assert_eq!(a.answers.len(), 8);
    assert_eq!(a.ttl, Some(8));
    assert_eq!(a.rcode.as_deref(), Some("noerror"));

    let mx = find(&evs, "github.com", "MX");
    assert_eq!(mx.answers, ["github-com.mail.protection.outlook.com 0"]);

    let ptr = find(&evs, "1.208.18.172.in-addr.arpa", "PTR");
    assert_eq!(ptr.answers, ["P50.mshome.net"]);

    // TXT data is not rendered by the CIM class: the entry is there, the text is not.
    let txt = find(&evs, "example.com", "TXT");
    assert!(txt.answers.is_empty());
}

#[test]
fn aaaa_placeholder_is_nodata() {
    let evs = cache_events(&rows(), 0);
    for name in ["github.com", "ipv4only.arpa"] {
        let e = find(&evs, name, "AAAA");
        assert_eq!(e.rcode.as_deref(), Some("nodata"), "{name}");
        assert!(e.answers.is_empty());
    }
    // The SOA in the authority section is not an event of its own.
    assert!(!evs.iter().any(|e| e.qtype.as_deref() == Some("SOA")));
}

#[test]
fn negative_entries_keep_their_status() {
    let r = CacheRow {
        entry: "nx.example".into(),
        r#type: 1,
        status: 9003,
        section: 0,
        time_to_live: 60,
        data: None,
    };
    let evs = cache_events(&[r], 5);
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].rcode.as_deref(), Some("nxdomain"));
}

#[test]
fn seen_entries_report_once_until_expiry() {
    let mut seen = SeenEntries::default();
    let snap = cache_events(&rows(), 0);
    assert_eq!(seen.fresh(snap.clone(), 0).len(), 12);
    assert!(seen.fresh(snap.clone(), 1000).is_empty());
    // A transient empty enumeration (measured on P50) forgets nothing.
    assert!(seen.fresh(Vec::new(), 1500).is_empty());
    assert!(seen.fresh(snap.clone(), 2000).is_empty());
    // After 8 s the 8-s entries (daily-cloudcode A) come back as new lookups; the 4-s AAAA placeholders too.
    let again = seen.fresh(snap, 9000);
    let names: Vec<_> = again
        .iter()
        .map(|e| (e.name.clone().unwrap(), e.qtype.clone().unwrap()))
        .collect();
    assert!(
        names.contains(&("daily-cloudcode-pa.googleapis.com".into(), "A".into())),
        "{names:?}"
    );
    assert!(
        names.contains(&("github.com".into(), "AAAA".into())),
        "{names:?}"
    );
    assert!(
        !names.contains(&("example.com".into(), "A".into())),
        "76-s entry still fresh: {names:?}"
    );
}

#[test]
fn live_snapshot_reads() {
    // Elevated, the cache lists; unelevated it is empty (measured). Either way the query itself works.
    snapshot().unwrap();
}
