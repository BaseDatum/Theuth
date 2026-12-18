//! End-to-end tests on Wireshark test captures (tests/fixtures, see SOURCES.md) and a synthetic capture built with
//! etherparse.

use etherparse::PacketBuilder;
use formats::{Ctx, Op, OutputKind, Registry};
use pcap_file::pcap::{PcapHeader, PcapPacket, PcapWriter};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_netcap::register(&mut r);
    r
}

/// Output dir: $NETCAP_TEST_OUT/<name> when set (to look at the images), else a temp dir.
fn ctx(name: &str) -> (Ctx, Option<tempfile::TempDir>) {
    if let Some(d) = std::env::var_os("NETCAP_TEST_OUT") {
        let p = PathBuf::from(d).join(name);
        let _ = std::fs::remove_dir_all(&p);
        (Ctx::new(p, Duration::from_secs(120)).unwrap(), None)
    } else {
        let t = tempfile::tempdir().unwrap();
        (
            Ctx::new(t.path().join("out"), Duration::from_secs(120)).unwrap(),
            Some(t),
        )
    }
}

fn fmt(r: &Registry, p: &Path) -> &'static str {
    r.detect(p).unwrap().info().id
}

// ------------------------------------------------------------------ synthetic capture

const CLIENT: [u8; 4] = [192, 168, 1, 10];
const DNS: [u8; 4] = [192, 168, 1, 1];
const WEB: [u8; 4] = [93, 184, 216, 34];
const INTRA: [u8; 4] = [10, 0, 0, 80];
const PLC: [u8; 4] = [192, 168, 1, 50];
const CMAC: [u8; 6] = [0x00, 0x11, 0x22, 0x33, 0x44, 0x55];
const GW: [u8; 6] = [0x00, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];

fn client_hello(sni: &str, alpn: &[&str]) -> Vec<u8> {
    let mut ext = Vec::new();
    // server_name
    let name = sni.as_bytes();
    let mut sn = vec![];
    sn.extend(((name.len() + 3) as u16).to_be_bytes());
    sn.push(0);
    sn.extend((name.len() as u16).to_be_bytes());
    sn.extend(name);
    ext.extend(0u16.to_be_bytes());
    ext.extend((sn.len() as u16).to_be_bytes());
    ext.extend(sn);
    // ALPN
    let mut list = vec![];
    for a in alpn {
        list.push(a.len() as u8);
        list.extend(a.as_bytes());
    }
    let mut al = (list.len() as u16).to_be_bytes().to_vec();
    al.extend(list);
    ext.extend(16u16.to_be_bytes());
    ext.extend((al.len() as u16).to_be_bytes());
    ext.extend(al);
    // supported_versions: TLS 1.3, 1.2
    ext.extend(43u16.to_be_bytes());
    ext.extend(5u16.to_be_bytes());
    ext.extend([4, 0x03, 0x04, 0x03, 0x03]);

    let mut body = vec![0x03, 0x03];
    body.extend([7u8; 32]); // random
    body.push(0); // session id
    body.extend(4u16.to_be_bytes());
    body.extend([0x13, 0x01, 0x13, 0x02]);
    body.extend([1, 0]); // compression
    body.extend((ext.len() as u16).to_be_bytes());
    body.extend(ext);
    let mut hs = vec![1u8];
    hs.extend(&(body.len() as u32).to_be_bytes()[1..]);
    hs.extend(body);
    let mut rec = vec![22u8, 0x03, 0x01];
    rec.extend((hs.len() as u16).to_be_bytes());
    rec.extend(hs);
    rec
}

fn dns_msg(id: u16, name: &str, answer: Option<[u8; 4]>) -> Vec<u8> {
    let mut m = id.to_be_bytes().to_vec();
    m.extend(if answer.is_some() {
        [0x81u8, 0x80]
    } else {
        [0x01, 0x00]
    });
    m.extend(1u16.to_be_bytes());
    m.extend((answer.is_some() as u16).to_be_bytes());
    m.extend([0, 0, 0, 0]);
    for l in name.split('.') {
        m.push(l.len() as u8);
        m.extend(l.as_bytes());
    }
    m.push(0);
    m.extend([0, 1, 0, 1]);
    if let Some(ip) = answer {
        m.extend([0xc0, 12, 0, 1, 0, 1, 0, 0, 0x0e, 0x10, 0, 4]);
        m.extend(ip);
    }
    m
}

struct W {
    w: PcapWriter<std::fs::File>,
    t: Duration,
}

impl W {
    fn pkt(&mut self, dt_ms: u64, bytes: Vec<u8>) {
        self.t += Duration::from_millis(dt_ms);
        let p = PcapPacket::new(self.t, bytes.len() as u32, bytes).unwrap();
        self.w.write_packet(&p).unwrap();
    }
    #[allow(clippy::too_many_arguments)]
    fn tcp(
        &mut self,
        dt: u64,
        from_client: bool,
        c: ([u8; 4], u16),
        s: ([u8; 4], u16),
        seq: u32,
        ack: Option<u32>,
        flags: &str,
        payload: &[u8],
    ) {
        let (src, dst, sm, dm) = if from_client {
            (c, s, CMAC, GW)
        } else {
            (s, c, GW, CMAC)
        };
        let mut b = PacketBuilder::ethernet2(sm, dm)
            .ipv4(src.0, dst.0, 64)
            .tcp(src.1, dst.1, seq, 64240);
        if flags.contains('S') {
            b = b.syn();
        }
        if flags.contains('F') {
            b = b.fin();
        }
        if flags.contains('R') {
            b = b.rst();
        }
        if flags.contains('P') {
            b = b.psh();
        }
        if let Some(a) = ack {
            b = b.ack(a);
        }
        let mut v = Vec::new();
        b.write(&mut v, payload).unwrap();
        self.pkt(dt, v);
    }
    fn udp(&mut self, dt: u64, src: ([u8; 4], u16), dst: ([u8; 4], u16), payload: &[u8]) {
        let mut v = Vec::new();
        PacketBuilder::ethernet2(CMAC, GW)
            .ipv4(src.0, dst.0, 64)
            .udp(src.1, dst.1)
            .write(&mut v, payload)
            .unwrap();
        self.pkt(dt, v);
    }
}

/// A small but varied capture: DNS lookup, TLS handshake start with SNI (+ one retransmission), an HTTP request,
/// a Modbus read and a reset connection. `extra` adds a second DNS name and a new host.
fn synthetic_capture(path: &Path, extra: bool) {
    let w = PcapWriter::with_header(std::fs::File::create(path).unwrap(), PcapHeader::default())
        .unwrap();
    let mut w = W {
        w,
        t: Duration::from_secs(1_700_000_000),
    };
    let c = |p| (CLIENT, p);
    w.udp(
        0,
        c(53001),
        (DNS, 53),
        &dns_msg(0x1234, "example.org", None),
    );
    w.udp(
        12,
        (DNS, 53),
        c(53001),
        &dns_msg(0x1234, "example.org", Some(WEB)),
    );
    // TLS to WEB:443
    let s = (WEB, 443);
    w.tcp(5, true, c(50000), s, 1000, None, "S", &[]);
    w.tcp(20, false, c(50000), s, 5000, Some(1001), "S", &[]);
    w.tcp(1, true, c(50000), s, 1001, Some(5001), "", &[]);
    let ch = client_hello("example.org", &["h2", "http/1.1"]);
    w.tcp(1, true, c(50000), s, 1001, Some(5001), "P", &ch);
    w.tcp(200, true, c(50000), s, 1001, Some(5001), "P", &ch); // retransmission
    w.tcp(
        20,
        false,
        c(50000),
        s,
        5001,
        Some(1001 + ch.len() as u32),
        "",
        &[0x17, 0x03, 0x03, 0x00, 0x04, 1, 2, 3, 4],
    );
    w.tcp(
        30,
        true,
        c(50000),
        s,
        1001 + ch.len() as u32,
        Some(5010),
        "F",
        &[],
    );
    w.tcp(
        20,
        false,
        c(50000),
        s,
        5010,
        Some(1002 + ch.len() as u32),
        "F",
        &[],
    );
    // HTTP to INTRA:80
    let h = (INTRA, 80);
    w.tcp(50, true, c(50001), h, 1, None, "S", &[]);
    w.tcp(2, false, c(50001), h, 100, Some(2), "S", &[]);
    let req = b"GET /index.html HTTP/1.1\r\nHost: intranet.local\r\nUser-Agent: curl/8.0\r\n\r\n";
    w.tcp(1, true, c(50001), h, 2, Some(101), "P", req);
    let resp = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 5\r\n\r\nhello";
    w.tcp(
        3,
        false,
        c(50001),
        h,
        101,
        Some(2 + req.len() as u32),
        "P",
        resp,
    );
    // Modbus read holding registers to PLC:502
    let m = (PLC, 502);
    w.tcp(100, true, c(50002), m, 7, None, "S", &[]);
    w.tcp(1, false, c(50002), m, 70, Some(8), "S", &[]);
    w.tcp(
        1,
        true,
        c(50002),
        m,
        8,
        Some(71),
        "P",
        &[0, 1, 0, 0, 0, 6, 1, 3, 0, 0, 0, 2],
    );
    w.tcp(
        4,
        false,
        c(50002),
        m,
        71,
        Some(20),
        "P",
        &[0, 1, 0, 0, 0, 7, 1, 3, 4, 0, 10, 0, 20],
    );
    // A refused connection
    w.tcp(50, true, c(50003), (WEB, 8443), 9, None, "S", &[]);
    w.tcp(1, false, c(50003), (WEB, 8443), 0, Some(10), "R", &[]);
    if extra {
        w.udp(
            10,
            c(53002),
            (DNS, 53),
            &dns_msg(0x2222, "new.example.net", None),
        );
        w.udp(
            10,
            (DNS, 53),
            c(53002),
            &dns_msg(0x2222, "new.example.net", Some([203, 0, 113, 7])),
        );
        w.tcp(
            10,
            true,
            c(50004),
            ([203, 0, 113, 7], 443),
            1,
            None,
            "S",
            &[],
        );
    }
}

fn synth(dir: &Path, name: &str, extra: bool) -> PathBuf {
    let p = dir.join(name);
    synthetic_capture(&p, extra);
    p
}

fn check_png(o: &formats::Output) {
    assert_eq!(o.kind, OutputKind::Image);
    let b = std::fs::read(&o.path).unwrap();
    assert!(
        b.starts_with(b"\x89PNG"),
        "{} is not a PNG",
        o.path.display()
    );
    assert!(
        b.len() > 5000,
        "{} looks empty ({} bytes)",
        o.path.display(),
        b.len()
    );
}

// ------------------------------------------------------------------ tests

#[test]
fn registry_detects_and_schemas_document_every_op() {
    let r = reg();
    assert_eq!(fmt(&r, &fixture("dhcp.pcap")), "pcap");
    assert_eq!(fmt(&r, &fixture("many_interfaces.pcapng")), "pcapng");
    // misnamed: pcapng content under .pcap still decodes
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("x.pcap");
    std::fs::copy(fixture("comments.pcapng"), &p).unwrap();
    let f = r.detect(&p).unwrap();
    let (c, _g) = ctx("misnamed");
    assert!(
        f.inspect(&c, &p, &Value::Null).unwrap().summary["packets"]
            .as_u64()
            .unwrap()
            > 0
    );
    for f in r.iter() {
        assert_eq!(f.info().family, "network");
        for op in f.info().ops {
            let s = f.args_schema(*op);
            assert_eq!(s["type"], "object");
            for (k, v) in s["properties"].as_object().unwrap() {
                assert!(
                    v["description"].as_str().is_some_and(|d| !d.is_empty()),
                    "{:?}.{k} lacks a description",
                    op
                );
            }
        }
        assert!(
            f.args_schema(Op::Query)["properties"]["filter"]["description"]
                .as_str()
                .unwrap()
                .contains("port")
        );
    }
    std::fs::write(t.path().join("bad.pcap"), b"not a capture at all").unwrap();
    assert!(r.detect(&t.path().join("bad.pcap")).is_err());
}

#[test]
fn inspect_pcapng_interfaces_and_comments() {
    let r = reg();
    let (c, _g) = ctx("inspect-ifaces");
    let p = fixture("many_interfaces.pcapng");
    let s = r
        .get("pcapng")
        .unwrap()
        .inspect(&c, &p, &json!({}))
        .unwrap()
        .summary;
    let ifaces = s["capture"]["interfaces"].as_array().unwrap();
    assert!(ifaces.len() > 1, "{s}");
    assert!(
        ifaces.iter().any(|i| i["name"].as_str().is_some()),
        "interface names: {ifaces:?}"
    );
    assert!(ifaces
        .iter()
        .any(|i| i["filter"].as_str().is_some_and(|f| f.contains("host"))));
    let secs = s["capture"]["sections"].as_array().unwrap();
    assert!(
        secs.iter()
            .any(|x| x["application"].as_str().is_some() && x["os"].as_str().is_some()),
        "{secs:?}"
    );
    assert!(s["packets_per_interface"].as_array().is_some());

    let s = r
        .get("pcapng")
        .unwrap()
        .inspect(&c, &fixture("comments.pcapng"), &json!({}))
        .unwrap()
        .summary;
    let pc = s["packet_comments"].as_array().unwrap();
    assert!(
        pc.iter()
            .any(|x| x["comment"].as_str().unwrap().contains("hello")),
        "{pc:?}"
    );
    assert!(s["dns_names_total"].as_u64().unwrap() > 0);
}

#[test]
fn inspect_application_protocols() {
    let r = reg();
    let (c, _g) = ctx("inspect-apps");
    let pcap = r.get("pcap").unwrap();
    let ng = r.get("pcapng").unwrap();

    let s = pcap
        .inspect(&c, &fixture("dns-mdns.pcap"), &json!({}))
        .unwrap()
        .summary;
    assert!(
        s["dns_names_total"].as_u64().unwrap() >= 3,
        "{}",
        s["dns_names"]
    );
    let h = s["protocol_hierarchy"].to_string();
    assert!(h.contains("\"mdns\"") && h.contains("\"ipv6\""), "{h}");

    let s = ng
        .inspect(&c, &fixture("tls12-dsb.pcapng"), &json!({}))
        .unwrap()
        .summary;
    assert!(
        s["tls_sni"]["example.com"].as_u64().unwrap() >= 1,
        "{}",
        s["tls_sni"]
    );
    assert!(
        s["tls_alpn"]["http/1.1"].as_u64().is_some(),
        "{}",
        s["tls_alpn"]
    );

    let s = pcap
        .inspect(&c, &fixture("dhcp.pcap"), &json!({}))
        .unwrap()
        .summary;
    let d = s["dhcp_clients"].as_array().unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(
        d[0]["messages"],
        json!(["Discover", "Offer", "Request", "ACK"])
    );
    assert!(d[0]["assigned_ip"].as_str().is_some());

    let s = ng
        .inspect(&c, &fixture("mbtcp_coverage.pcapng"), &json!({}))
        .unwrap()
        .summary;
    let fc = s["modbus"]["function_codes"].as_array().unwrap();
    assert!(fc.len() >= 3, "{fc:?}");
    assert!(fc
        .iter()
        .any(|f| f["name"] == "Read Holding Registers" || f["name"] == "Read Coils"));

    let s = pcap
        .inspect(&c, &fixture("http-ooo.pcap"), &json!({}))
        .unwrap()
        .summary;
    assert!(
        s["http"]["methods"]
            .as_object()
            .is_some_and(|m| !m.is_empty()),
        "{}",
        s["http"]
    );

    let s = pcap
        .inspect(&c, &fixture("arp-dup-storm.pcap"), &json!({}))
        .unwrap()
        .summary;
    assert!(s["protocol_hierarchy"].to_string().contains("\"arp\""));
}

#[test]
fn inspect_synthetic_flows_and_anomalies() {
    let t = tempfile::tempdir().unwrap();
    let p = synth(t.path(), "s.pcap", false);
    let r = reg();
    let (c, _g) = ctx("inspect-synth");
    let s = r
        .get("pcap")
        .unwrap()
        .inspect(&c, &p, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["packets"], 20);
    assert_eq!(s["flows"], 5);
    assert_eq!(
        s["anomalies"]["tcp_retransmissions"], 1,
        "{}",
        s["anomalies"]
    );
    assert_eq!(s["anomalies"]["tcp_resets"], 1);
    assert!(
        s["anomalies"].get("tcp_udp_checksum_mismatches").is_none(),
        "{}",
        s["anomalies"]
    );
    assert_eq!(s["tls_sni"]["example.org"], 2);
    assert_eq!(s["http"]["hosts"]["intranet.local"], 1);
    assert_eq!(s["dns_names"][0]["answers"], json!(["A 93.184.216.34"]));
    assert_eq!(
        s["modbus"]["function_codes"][0]["name"],
        "Read Holding Registers"
    );
    let flows = s["top_flows"].as_array().unwrap();
    let tls = flows.iter().find(|f| f["app"] == "tls").unwrap();
    assert_eq!(tls["flow"], "tcp 192.168.1.10:50000 > 93.184.216.34:443");
    assert_eq!(tls["state"], "closed");
    assert_eq!(tls["detail"], "example.org");
    let reset = flows.iter().find(|f| f["state"] == "reset").unwrap();
    assert_eq!(reset["flow"], "tcp 192.168.1.10:50003 > 93.184.216.34:8443");
    assert_eq!(s["top_talkers"][0]["host"], "192.168.1.10");
    // filter narrows inspect
    let s = r
        .get("pcap")
        .unwrap()
        .inspect(&c, &p, &json!({"filter": "udp"}))
        .unwrap()
        .summary;
    assert_eq!(s["packets"], 2);
}

#[test]
fn query_modes_and_filters() {
    let t = tempfile::tempdir().unwrap();
    let p = synth(t.path(), "s.pcap", false);
    let r = reg();
    let f = r.get("pcap").unwrap();
    let (c, _g) = ctx("query");

    // text and structured filters agree
    let a = f
        .query(
            &c,
            &p,
            &json!({"filter": "tcp and port 443 and host 192.168.1.10"}),
        )
        .unwrap()
        .summary;
    let b = f
        .query(
            &c,
            &p,
            &json!({"protocol": "tcp", "port": 443, "host": "192.168.1.10"}),
        )
        .unwrap()
        .summary;
    assert_eq!(a["rows_total"], 8);
    assert_eq!(a["rows"], b["rows"]);
    let syn = f
        .query(&c, &p, &json!({"filter": "flags syn,!ack"}))
        .unwrap()
        .summary;
    assert_eq!(syn["rows_total"], 4);
    assert!(syn["rows"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["flags"] == "S"));
    let cont = f
        .query(&c, &p, &json!({"contains": "intranet"}))
        .unwrap()
        .summary;
    assert_eq!(cont["rows_total"], 1);
    assert!(cont["rows"][0]["info"]
        .as_str()
        .unwrap()
        .contains("GET /index.html"));
    let hex = f
        .query(&c, &p, &json!({"contains_hex": "160301"}))
        .unwrap()
        .summary;
    assert_eq!(hex["rows_total"], 2);
    let net = f
        .query(
            &c,
            &p,
            &json!({"filter": "dst net 192.168.0.0/16 and not udp and len > 60"}),
        )
        .unwrap()
        .summary;
    assert!(net["rows"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["dst"].as_str().unwrap().starts_with("192.168.")));
    let time = f
        .query(&c, &p, &json!({"time_from": 0.0, "time_to": 0.02}))
        .unwrap()
        .summary;
    assert_eq!(time["rows_total"], 3);
    assert!(f
        .query(&c, &p, &json!({"filter": "tcp and frobnicate"}))
        .is_err());

    // flows mode: ids are stable across filters
    let fl = f
        .query(&c, &p, &json!({"mode": "flows", "port": 502}))
        .unwrap()
        .summary;
    assert_eq!(fl["rows_total"], 1);
    assert_eq!(fl["rows"][0]["app"], "modbus");
    assert_eq!(fl["rows"][0]["id"], "4");
    assert_eq!(fl["flows_total"], 5);

    let dns = f.query(&c, &p, &json!({"mode": "dns"})).unwrap().summary;
    assert_eq!(dns["rows"][1]["answers"], "example.org A 93.184.216.34");
    let http = f.query(&c, &p, &json!({"mode": "http"})).unwrap().summary;
    assert_eq!(http["rows"][0]["host"], "intranet.local");
    assert_eq!(http["rows"][1]["status"], "200");
    let tls = f.query(&c, &p, &json!({"mode": "tls"})).unwrap().summary;
    assert_eq!(tls["rows"][0]["sni"], "example.org");
    assert_eq!(tls["rows"][0]["alpn"], "h2,http/1.1");
    assert_eq!(tls["rows"][0]["version"], "TLS 1.3");
    let mb = f.query(&c, &p, &json!({"mode": "modbus"})).unwrap().summary;
    assert_eq!(mb["rows"][1]["kind"], "response");
    let dh = f
        .query(&c, &fixture("dhcp.pcap"), &json!({"mode": "dhcp"}))
        .unwrap()
        .summary;
    assert_eq!(dh["rows"][1]["type"], "Offer");

    let st = f
        .query(
            &c,
            &p,
            &json!({"mode": "stats", "group_by": ["transport", "dport"]}),
        )
        .unwrap()
        .summary;
    assert_eq!(st["rows"][0]["transport"], "tcp");
    let st = f
        .query(
            &c,
            &p,
            &json!({"mode": "stats", "group_by": "time_bucket", "interval": 0.1}),
        )
        .unwrap()
        .summary;
    assert_eq!(st["rows"][0]["time_bucket"], "0.000");
    assert!(f
        .query(&c, &p, &json!({"mode": "stats", "group_by": "nope"}))
        .is_err());

    // large results: capped JSON + full CSV
    let mut small = Ctx::new(c.out_dir.clone(), Duration::from_secs(60)).unwrap();
    small.max_rows = 5;
    let res = f.query(&small, &p, &json!({"mode": "packets"})).unwrap();
    assert!(res.truncated);
    assert_eq!(res.summary["rows"].as_array().unwrap().len(), 5);
    let csv = std::fs::read_to_string(&res.outputs[0].path).unwrap();
    assert_eq!(csv.lines().count(), 21);
}

#[test]
fn render_overview_and_flow() {
    let t = tempfile::tempdir().unwrap();
    let p = synth(t.path(), "s.pcap", false);
    let r = reg();
    let f = r.get("pcap").unwrap();
    let (c, _g) = ctx("render");
    let res = f.render(&c, &p, &json!({})).unwrap();
    let pngs: Vec<_> = res
        .outputs
        .iter()
        .filter(|o| o.kind == OutputKind::Image)
        .collect();
    assert_eq!(pngs.len(), 3);
    pngs.iter().for_each(|o| check_png(o));
    assert!(res.outputs.iter().any(|o| o.kind == OutputKind::Svg));
    let res = f
        .render(
            &c,
            &p,
            &json!({"flow": "tcp 192.168.1.10:50000 > 93.184.216.34:443"}),
        )
        .unwrap();
    check_png(&res.outputs[0]);
    assert_eq!(res.summary["flow"]["packets_in_flow"], 8);
    let svg = std::fs::read_to_string(&res.outputs[1].path).unwrap();
    assert!(
        svg.contains("[S] seq=0")
            && svg.contains("SNI=example.org")
            && svg.matches("RETRANSMISSION").count() == 1,
        "ladder labels"
    );
    let res = f
        .render(&c, &p, &json!({"kind": "flow", "flow": 3}))
        .unwrap();
    assert_eq!(res.summary["flow"]["flow"]["app"], "http");
    assert!(f.render(&c, &p, &json!({"flow": 99})).is_err());

    let res = f
        .render(&c, &fixture("dns-mdns.pcap"), &json!({"kind": "overview"}))
        .unwrap();
    res.outputs
        .iter()
        .filter(|o| o.kind == OutputKind::Image)
        .for_each(check_png);
    let res = r
        .get("pcapng")
        .unwrap()
        .render(
            &c,
            &fixture("mbtcp_coverage.pcapng"),
            &json!({"kind": "throughput", "filter": "modbus"}),
        )
        .unwrap();
    check_png(&res.outputs[0]);
}

#[test]
fn convert_round_trips_and_filters() {
    let r = reg();
    let (c, _g) = ctx("convert");
    let ng = r.get("pcapng").unwrap();
    let pc = r.get("pcap").unwrap();

    // pcapng (several interfaces) → pcap → pcapng keeps packets and timestamps
    let src = fixture("many_interfaces.pcapng");
    let before = ng.inspect(&c, &src, &json!({})).unwrap().summary;
    let res = ng.convert(&c, &src, "pcap", &json!({})).unwrap();
    let as_pcap = res.outputs[0].path.clone();
    let skipped = res.summary["skipped_other_linktype"].as_u64().unwrap_or(0);
    assert_eq!(
        res.summary["packets_written"].as_u64().unwrap() + skipped,
        before["packets"].as_u64().unwrap()
    );
    assert_eq!(fmt(&r, &as_pcap), "pcap");
    let mid = pc.inspect(&c, &as_pcap, &json!({})).unwrap().summary;
    if skipped == 0 {
        assert_eq!(mid["time"]["first"], before["time"]["first"]);
    }
    let back = pc.convert(&c, &as_pcap, "pcapng", &json!({})).unwrap();
    let again = ng
        .inspect(&c, &back.outputs[0].path, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(again["packets"], mid["packets"]);
    assert_eq!(again["bytes"], mid["bytes"]);
    assert_eq!(again["time"], mid["time"]);

    // pcapng → pcapng keeps interfaces and comments
    let res = ng
        .convert(&c, &fixture("comments.pcapng"), "pcapng", &json!({}))
        .unwrap();
    let s = ng
        .inspect(&c, &res.outputs[0].path, &json!({}))
        .unwrap()
        .summary;
    assert!(s["packet_comments"].to_string().contains("hello"));

    // filtered capture with original timestamps
    let t = tempfile::tempdir().unwrap();
    let p = synth(t.path(), "s.pcap", false);
    let res = pc
        .convert(&c, &p, "pcapng", &json!({"filter": "port 80"}))
        .unwrap();
    assert_eq!(res.summary["packets_written"], 4);
    let rows = ng
        .query(&c, &res.outputs[0].path, &json!({}))
        .unwrap()
        .summary;
    let orig = pc.query(&c, &p, &json!({"port": 80})).unwrap().summary;
    // same packets, same absolute timestamps (numbering and relative times restart in the new file)
    let key = |v: &Value| {
        v.as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["time"].clone(),
                    r["src"].clone(),
                    r["dst"].clone(),
                    r["info"].clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(key(&rows["rows"]), key(&orig["rows"]));

    let res = pc.convert(&c, &p, "csv", &json!({})).unwrap();
    let csv = std::fs::read_to_string(&res.outputs[0].path).unwrap();
    assert!(
        csv.starts_with("no,time,rel_s,iface,len,caplen,src,dst,proto,sport,dport,flags,info\n")
    );
    assert_eq!(csv.lines().count(), 21);
    let res = pc
        .convert(&c, &p, "csv", &json!({"what": "flows"}))
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&res.outputs[0].path)
            .unwrap()
            .lines()
            .count(),
        6
    );
    let res = pc
        .convert(&c, &p, "jsonl", &json!({"protocol": "dns"}))
        .unwrap();
    let lines: Vec<Value> = std::fs::read_to_string(&res.outputs[0].path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1]["dns"]["answers"][0]["value"], "93.184.216.34");
    assert!(pc.convert(&c, &p, "parquet", &json!({})).is_err());
}

#[test]
fn diff_reports_changes_with_images() {
    let t = tempfile::tempdir().unwrap();
    let a = synth(t.path(), "a.pcap", false);
    let b = synth(t.path(), "b.pcap", true);
    let r = reg();
    let (c, _g) = ctx("diff");
    let res = r.get("pcap").unwrap().diff(&c, &a, &b, &json!({})).unwrap();
    let s = &res.summary;
    assert_eq!(s["hosts"]["added"][0]["host"], "203.0.113.7");
    assert_eq!(s["hosts"]["removed_count"], 0);
    assert_eq!(s["dns_names"]["added"], json!(["new.example.net"]));
    assert_eq!(s["flows"]["added_count"], 2);
    assert!(s["flows"]["added"].to_string().contains("203.0.113.7:443"));
    assert_eq!(s["volume"]["packets_delta"], 3);
    assert_eq!(
        s["ports"]["added"],
        json!([]),
        "tcp/443 and udp/53 existed before"
    );
    assert!(s["ports"]["changed"].to_string().contains("tcp/443"));
    assert_eq!(s["identical_traffic"], false);
    let roles: Vec<_> = res
        .outputs
        .iter()
        .filter(|o| o.kind == OutputKind::Image)
        .map(|o| o.role.clone().unwrap())
        .collect();
    assert_eq!(roles, ["before", "after"]);
    res.outputs
        .iter()
        .filter(|o| o.kind == OutputKind::Image)
        .for_each(check_png);
    let same = r.get("pcap").unwrap().diff(&c, &a, &a, &json!({})).unwrap();
    assert_eq!(same.summary["identical_traffic"], true);
}

#[test]
fn edit_anonymizes_and_trims_copies() {
    let t = tempfile::tempdir().unwrap();
    let p = synth(t.path(), "s.pcap", false);
    let orig = std::fs::read(&p).unwrap();
    let r = reg();
    let f = r.get("pcap").unwrap();
    let (c, _g) = ctx("edit");

    // anonymise keeping payloads: addresses remapped, checksums still valid, flows preserved
    let out = t.path().join("anon.pcap");
    let res = f
        .edit(
            &c,
            &p,
            &json!({"anonymize": true, "payload_bytes": 65535, "out": out.to_str().unwrap()}),
        )
        .unwrap();
    assert_eq!(res.outputs[0].path, out);
    assert_eq!(res.summary["ip_addresses_remapped"], 5);
    assert_eq!(std::fs::read(&p).unwrap(), orig, "input untouched");
    let s = f.inspect(&c, &out, &json!({})).unwrap().summary;
    assert!(
        s["anomalies"].get("tcp_udp_checksum_mismatches").is_none(),
        "{}",
        s["anomalies"]
    );
    assert!(s["anomalies"].get("ipv4_header_checksum_errors").is_none());
    assert_eq!(s["flows"], 5);
    let talkers = s["top_talkers"].to_string();
    assert!(
        !talkers.contains("192.168.1.10") && talkers.contains("10.0.0."),
        "{talkers}"
    );
    assert_eq!(s["tls_sni"]["example.org"], 2, "payload kept");

    // default anonymise drops payloads; default output path next to the input
    let res = f.edit(&c, &p, &json!({"anonymize": true})).unwrap();
    assert_eq!(res.outputs[0].path, t.path().join("s.edited.pcap"));
    let s = f
        .inspect(&c, &res.outputs[0].path, &json!({}))
        .unwrap()
        .summary;
    assert!(s["tls_sni"].as_object().unwrap().is_empty());
    assert_eq!(
        s["anomalies"]["truncated_packets"],
        res.summary["packets_truncated"]
    );
    assert_eq!(s["flows"], 5);

    // trim by time and filter into pcapng
    let res = f
        .edit(
            &c,
            &p,
            &json!({"time_from": 0.0, "time_to": 0.3, "filter": "not udp", "format": "pcapng"}),
        )
        .unwrap();
    assert_eq!(res.outputs[0].path, t.path().join("s.edited.pcapng"));
    assert_eq!(fmt(&r, &res.outputs[0].path), "pcapng");
    assert_eq!(res.summary["packets_written"], 7);
    assert!(f.edit(&c, &p, &json!({})).is_err());
}

#[test]
fn larger_sample_if_present() {
    // Optional: a big capture under $NETCAP_BIG (skipped when absent).
    let Some(p) = std::env::var_os("NETCAP_BIG")
        .map(PathBuf::from)
        .filter(|p| p.exists())
    else {
        return;
    };
    let r = reg();
    let f = r.detect(&p).unwrap();
    let (c, _g) = ctx("big");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert!(s["packets"].as_u64().unwrap() > 0);
}
