use super::*;

const OPERATIONAL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/windows/dns_client_operational.xml"
));
const ETW_RECORDS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/windows/dns_client_etw_records.jsonl"
));

fn parse_all(records: &[EtwRecord], source: &str) -> Vec<(u32, DnsEvent)> {
    let mut p = DnsClientParser::default();
    records.iter().filter_map(|r| p.ingest(r, source)).collect()
}

#[test]
fn event_log_xml_becomes_records() {
    let evs = records_from_xml(OPERATIONAL);
    assert_eq!(evs.len(), 49);
    let first = &evs[0];
    assert_eq!(first.record.provider, PROVIDER);
    assert_eq!(first.record.event_id, 3006);
    assert_eq!(first.record.pid, 11336);
    assert_eq!(first.record_id, Some(10));
    // 2026-12-17T17:25:52.4476293Z
    assert_eq!(first.record.ts_unix_ns, 1_797_528_352_447_629_300);
    assert_eq!(
        first.record.props["QueryName"],
        PropValue::Str("example.com".into())
    );
    assert_eq!(first.record.props["ServerList"], PropValue::Str("".into()));
}

#[test]
fn operational_log_yields_one_event_per_completed_query() {
    let recs: Vec<EtwRecord> = records_from_xml(OPERATIONAL)
        .into_iter()
        .map(|e| e.record)
        .collect();
    let evs = parse_all(&recs, "dns_client_log");
    let names: Vec<_> = evs.iter().map(|(_, e)| e.name.clone().unwrap()).collect();
    assert_eq!(
        names,
        [
            "example.com",
            "www.microsoft.com",
            "nxdomain-theuth-zz.example",
            "github.com",
            "example.com",
            "ipv4only.arpa",
            "www.wikipedia.org",
            "www.wikipedia.org"
        ]
    );
    assert!(
        evs.iter()
            .all(|(pid, e)| *pid == 11336 && e.source == "dns_client_log" && e.proc_.is_none())
    );

    let (_, ex) = &evs[0];
    assert_eq!(ex.qtype.as_deref(), Some("AAAA"));
    assert_eq!(ex.rcode.as_deref(), Some("noerror"));
    assert_eq!(
        ex.answers,
        [
            "2606:4700:10::ac42:93f3",
            "2606:4700:10::6814:179a",
            "172.66.147.243",
            "104.20.23.154"
        ]
    );
    assert_eq!(ex.resolver.as_deref(), Some("192.168.8.53"));
    assert_eq!(ex.transport, DnsTransport::Unknown);

    let (_, ms) = &evs[1];
    assert_eq!(
        &ms.answers[..2],
        [
            "www.microsoft.com-c-3.edgekey.net",
            "e13678.dscb.akamaiedge.net"
        ]
    );
    assert_eq!(ms.answers.last().map(String::as_str), Some("2.18.170.61"));

    let (_, nx) = &evs[2];
    assert_eq!(nx.rcode.as_deref(), Some("nxdomain"));
    assert!(
        nx.answers.is_empty(),
        "the SOA of a negative answer is not an answer: {:?}",
        nx.answers
    );

    let (_, txt) = &evs[4];
    assert_eq!(txt.qtype.as_deref(), Some("TXT"));
    assert_eq!(
        txt.answers,
        ["_k2n1y4vw3qtb4skdx9e7dxt97qrmmq9", "v=spf1 -all"]
    );

    let (_, nodata) = &evs[5];
    assert_eq!(nodata.rcode.as_deref(), Some("nodata"));
    assert!(nodata.answers.is_empty());

    let (_, odd) = &evs[6];
    assert_eq!(odd.rcode.as_deref(), Some("status_87"));
}

#[test]
fn helper_records_parse_like_the_event_log() {
    let recs: Vec<EtwRecord> = ETW_RECORDS
        .lines()
        .map(|l| serde_json::from_str(l).expect("C4 kind-3 Record JSON"))
        .collect();
    assert_eq!(recs.len(), 18);
    let evs = parse_all(&recs, "etw_dns_client");
    assert_eq!(evs.len(), 3);
    let (pid, ex) = &evs[0];
    assert_eq!(*pid, 11336);
    assert_eq!(ex.name.as_deref(), Some("example.com"));
    assert_eq!(ex.resolver.as_deref(), Some("192.168.8.53"));
    assert_eq!(ex.ts, 1_797_528_352_460);
    assert_eq!(evs[2].1.rcode.as_deref(), Some("nxdomain"));
}

#[test]
fn other_providers_and_ids_are_ignored() {
    let mut p = DnsClientParser::default();
    let mut r = EtwRecord {
        capture_id: 0,
        provider: "Microsoft-Windows-Kernel-Network".into(),
        event_id: 3008,
        ts_unix_ns: 0,
        pid: 1,
        props: BTreeMap::from([("QueryName".into(), PropValue::Str("x.example".into()))]),
    };
    assert!(p.ingest(&r, "t").is_none());
    r.provider = PROVIDER.into();
    r.event_id = 3006;
    assert!(p.ingest(&r, "t").is_none());
}

#[test]
fn results_parse() {
    assert_eq!(parse_results(""), Vec::<String>::new());
    assert_eq!(
        parse_results("::ffff:1.2.3.4;1.2.3.4;2001:db8::1;"),
        ["1.2.3.4", "2001:db8::1"]
    );
    assert_eq!(
        parse_results("type: 5 a.example.;type: 6 ns.example;type: 15 mx.example 10;"),
        ["a.example", "mx.example 10"]
    );
}

#[test]
fn names_and_codes() {
    assert_eq!(normalise_name("WWW.Example.COM."), "www.example.com");
    assert_eq!(type_name(65), "HTTPS");
    assert_eq!(type_name(99), "TYPE99");
    assert_eq!(status_name(9003), "nxdomain");
    assert_eq!(status_name(9501), "nodata");
    assert_eq!(status_name(4), "status_4");
}

#[test]
fn xml_details() {
    let xml = "<Event xmlns='x'><System><Provider Name=\"P &amp; Q\"/><EventID>7</EventID>\
               <TimeCreated SystemTime='1970-01-01T00:00:01Z'/><EventRecordID>42</EventRecordID>\
               <Execution ProcessID='9' ThreadID='1'/></System><EventData><Data Name='A'>x&lt;y&#x41;</Data>\
               <Data Name='B'/></EventData></Event>";
    let evs = records_from_xml(xml);
    assert_eq!(evs.len(), 1);
    let e = &evs[0];
    assert_eq!(e.record.provider, "P & Q");
    assert_eq!(
        (e.record.event_id, e.record.pid, e.record_id),
        (7, 9, Some(42))
    );
    assert_eq!(e.record.ts_unix_ns, 1_000_000_000);
    assert_eq!(e.record.props["A"], PropValue::Str("x<yA".into()));
    assert_eq!(e.record.props["B"], PropValue::Str("".into()));
}

#[test]
fn system_time() {
    assert_eq!(
        parse_system_time("2000-03-01T00:00:00.5Z"),
        Some(951_868_800_500_000_000)
    );
    assert_eq!(parse_system_time("garbage"), None);
}
