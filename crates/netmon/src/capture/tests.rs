//! Unit and integration tests for `crates/netmon/src/capture` (lane `L2-capture-tools`).

use std::path::Path;
use std::sync::Arc;

use ::tools::{SessionResources, Tool, ToolCx};
use formats_netcap::capture::read_capture;
use formats_netcap::live::{LiveAnalysis, LivePacket};
use netcap_proto::Iface;
use serde_json::{Value, json};

use super::existing::{pick_default_iface, pick_default_iface_with};
use super::ring::{CaptureRing, lookup_saved_capture, record_saved_capture};
use super::{CaptureManager, HELPER_WISH_FILE, SavedCaptureRecord};
use crate::cards;
use crate::tools::NetmonCtx;
use crate::tools::capture::{CaptureAction, NetCaptureArgs, NetCaptureTool};
use crate::tools::flows::{NetFlowsArgs, NetFlowsTool};

fn test_cx(dir: &Path) -> ToolCx {
    ToolCx {
        session: runtime::SessionId::new(),
        call_id: "c1".into(),
        quiet: false,
        resources: SessionResources::durable_arc(dir),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    }
}

fn ipv4_checksum(hdr: &[u8]) -> u16 {
    let mut sum = 0u32;
    for chunk in hdr.as_chunks::<2>().0 {
        sum += u32::from(u16::from_be_bytes(*chunk));
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn build_eth_ipv4(src: [u8; 4], dst: [u8; 4], proto: u8, payload: &[u8]) -> Vec<u8> {
    let total_len = (20 + payload.len()) as u16;
    let mut frame = Vec::with_capacity(14 + 20 + payload.len());
    // Ethernet header: dst MAC, src MAC, EtherType IPv4 (0x0800)
    frame.extend_from_slice(&[0x00, 0x11, 0x22, 0x33, 0x44, 0x55]);
    frame.extend_from_slice(&[0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb]);
    frame.extend_from_slice(&0x0800u16.to_be_bytes());
    // IPv4 header (20 bytes)
    let mut ip = [0u8; 20];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&total_len.to_be_bytes());
    ip[4..6].copy_from_slice(&1u16.to_be_bytes());
    ip[8] = 64;
    ip[9] = proto;
    ip[12..16].copy_from_slice(&src);
    ip[16..20].copy_from_slice(&dst);
    let csum = ipv4_checksum(&ip);
    ip[10..12].copy_from_slice(&csum.to_be_bytes());
    frame.extend_from_slice(&ip);
    frame.extend_from_slice(payload);
    frame
}

fn build_dns_query_frame(src: [u8; 4], dst: [u8; 4], sport: u16, dport: u16) -> Vec<u8> {
    // Minimal DNS standard query for `example.com` (QTYPE=A, QCLASS=IN)
    let mut dns = Vec::new();
    dns.extend_from_slice(&0x1234u16.to_be_bytes()); // id
    dns.extend_from_slice(&0x0100u16.to_be_bytes()); // flags: RD
    dns.extend_from_slice(&1u16.to_be_bytes()); // qdcount
    dns.extend_from_slice(&0u16.to_be_bytes()); // ancount
    dns.extend_from_slice(&0u16.to_be_bytes()); // nscount
    dns.extend_from_slice(&0u16.to_be_bytes()); // arcount
    dns.push(7);
    dns.extend_from_slice(b"example");
    dns.push(3);
    dns.extend_from_slice(b"com");
    dns.push(0);
    dns.extend_from_slice(&1u16.to_be_bytes()); // A
    dns.extend_from_slice(&1u16.to_be_bytes()); // IN

    let udp_len = (8 + dns.len()) as u16;
    let mut udp = Vec::with_capacity(8 + dns.len());
    udp.extend_from_slice(&sport.to_be_bytes());
    udp.extend_from_slice(&dport.to_be_bytes());
    udp.extend_from_slice(&udp_len.to_be_bytes());
    udp.extend_from_slice(&0u16.to_be_bytes()); // checksum 0 (omitted for IPv4 UDP)
    udp.extend_from_slice(&dns);
    build_eth_ipv4(src, dst, 17, &udp)
}

fn build_tls_client_hello_frame(
    src: [u8; 4],
    dst: [u8; 4],
    sport: u16,
    dport: u16,
    sni: &str,
) -> Vec<u8> {
    // SNI extension (type 0x0000)
    let name_bytes = sni.as_bytes();
    let list_len = (1 + 2 + name_bytes.len()) as u16;
    let ext_len = 2 + list_len;
    let mut exts = Vec::new();
    exts.extend_from_slice(&0x0000u16.to_be_bytes());
    exts.extend_from_slice(&ext_len.to_be_bytes());
    exts.extend_from_slice(&list_len.to_be_bytes());
    exts.push(0); // host_name
    exts.extend_from_slice(&(name_bytes.len() as u16).to_be_bytes());
    exts.extend_from_slice(name_bytes);

    // ClientHello handshake body
    let mut ch = Vec::new();
    ch.extend_from_slice(&0x0303u16.to_be_bytes()); // legacy version TLS 1.2
    ch.extend_from_slice(&[0xaa; 32]); // random
    ch.push(0); // session_id len
    ch.extend_from_slice(&2u16.to_be_bytes()); // cipher_suites len
    ch.extend_from_slice(&0x1301u16.to_be_bytes()); // TLS_AES_128_GCM_SHA256
    ch.push(1); // compression methods len
    ch.push(0); // null compression
    ch.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    ch.extend_from_slice(&exts);

    // Handshake header (type=1 ClientHello, 3-byte len)
    let ch_len = ch.len();
    let mut hs = Vec::with_capacity(4 + ch_len);
    hs.push(1);
    hs.push(((ch_len >> 16) & 0xff) as u8);
    hs.push(((ch_len >> 8) & 0xff) as u8);
    hs.push((ch_len & 0xff) as u8);
    hs.extend_from_slice(&ch);

    // TLS record header (type=22 handshake, version=TLS 1.0, 2-byte len)
    let mut tls = Vec::with_capacity(5 + hs.len());
    tls.push(22);
    tls.extend_from_slice(&0x0301u16.to_be_bytes());
    tls.extend_from_slice(&(hs.len() as u16).to_be_bytes());
    tls.extend_from_slice(&hs);

    // TCP header (20 bytes, PSH|ACK)
    let mut tcp = Vec::with_capacity(20 + tls.len());
    tcp.extend_from_slice(&sport.to_be_bytes());
    tcp.extend_from_slice(&dport.to_be_bytes());
    tcp.extend_from_slice(&1u32.to_be_bytes()); // seq
    tcp.extend_from_slice(&0u32.to_be_bytes()); // ack
    tcp.push(0x50); // data offset = 5 (20 bytes)
    tcp.push(0x18); // PSH | ACK
    tcp.extend_from_slice(&65535u16.to_be_bytes());
    tcp.extend_from_slice(&0u16.to_be_bytes()); // checksum
    tcp.extend_from_slice(&0u16.to_be_bytes()); // urgent
    tcp.extend_from_slice(&tls);
    build_eth_ipv4(src, dst, 6, &tcp)
}

#[test]
fn ring_rotates_and_finalizes_to_valid_pcapng() {
    let dir = tempfile::tempdir().unwrap();
    let capture_dir = dir.path().join("cap-ring");
    let dest = dir.path().join("saved").join("final.pcapng");

    let frame = build_dns_query_frame([192, 168, 1, 10], [1, 1, 1, 1], 54321, 53);
    let pkt_len = frame.len() as u32;
    // Rotate after every 2 packets (2 * pkt_len), keeping only the newest 2 ring files.
    let max_file_bytes = u64::from(pkt_len) * 2;
    let mut ring = CaptureRing::new(
        capture_dir.clone(),
        "en0".into(),
        1,
        262_144,
        2,
        max_file_bytes,
    )
    .unwrap();

    for i in 0..6u64 {
        let pkt = LivePacket {
            ts_ns: 1_735_000_000_000_000_000 + i * 1_000_000_000,
            iface: 0,
            linktype: 1,
            orig_len: pkt_len,
            pid: None,
            comm: None,
            data: frame.clone(),
        };
        ring.push(&pkt).unwrap();
    }

    assert_eq!(ring.total_packets(), 6);
    assert_eq!(ring.total_bytes(), 6 * u64::from(pkt_len));
    // First ring file must have been pruned when the 3rd file rotated in.
    assert!(!capture_dir.join("ring-0000.pcapng").exists());
    assert!(capture_dir.join("ring-0001.pcapng").exists());
    assert!(capture_dir.join("ring-0002.pcapng").exists());

    let (saved, file_bytes) = ring.finalize_to_pcapng(&dest).unwrap();
    assert_eq!(saved, 4);
    assert!(file_bytes > 0);
    assert!(dest.is_file());
    assert!(
        !capture_dir.exists(),
        "temporary ring directory must be removed after finalize"
    );

    let mut read_back = Vec::new();
    let meta = read_capture(&dest, None, |_meta, fr| {
        read_back.push((fr.ts.as_secs(), fr.orig_len));
        Ok(true)
    })
    .unwrap();
    assert_eq!(meta.packets, 4);
    assert_eq!(read_back.len(), 4);
    assert!(read_back.windows(2).all(|w| w[0].0 <= w[1].0));
}

#[test]
fn saved_capture_index_roundtrip_and_resolve() {
    let dir = tempfile::tempdir().unwrap();
    let pcap_path = dir.path().join("demo.pcapng");
    std::fs::write(&pcap_path, b"dummy").unwrap();

    let rec = SavedCaptureRecord {
        artifact_id: "netcap-1-1735000000000".into(),
        name: "demo".into(),
        path: pcap_path.display().to_string(),
        iface: "en0".into(),
        backend: "bpf".into(),
        packets: 42,
        bytes: 8_192,
        created_at: 1_735_000_000_000,
    };
    record_saved_capture(dir.path(), rec.clone()).unwrap();

    let found = lookup_saved_capture(dir.path(), "netcap-1-1735000000000");
    assert_eq!(found, Some(rec));
    assert_eq!(lookup_saved_capture(dir.path(), "does-not-exist"), None);

    let mgr = CaptureManager::new(dir.path().to_path_buf());
    assert_eq!(
        mgr.resolve_artifact("netcap-1-1735000000000"),
        Some(pcap_path.clone())
    );
    assert_eq!(
        mgr.resolve_artifact(&pcap_path.display().to_string()),
        Some(pcap_path)
    );
    assert_eq!(mgr.resolve_artifact("/no/such/capture.pcapng"), None);
}

#[test]
fn pick_default_iface_prefers_up_non_loopback() {
    let ifaces = vec![
        Iface {
            name: "lo0".into(),
            description: Some("Loopback".into()),
            linktype: 0,
            addrs: vec!["127.0.0.1".into(), "::1".into()],
            up: true,
        },
        Iface {
            name: "awdl0".into(),
            description: None,
            linktype: 1,
            addrs: vec!["fe80::1".into()],
            up: true,
        },
        Iface {
            name: "en1".into(),
            description: None,
            linktype: 1,
            addrs: vec!["192.168.1.99".into()],
            up: false,
        },
        Iface {
            name: "en0".into(),
            description: Some("Wi-Fi".into()),
            linktype: 1,
            addrs: vec!["fe80::2".into(), "192.168.1.42".into()],
            up: true,
        },
    ];
    assert_eq!(pick_default_iface_with(&ifaces, None), Some("en0".into()));
    assert_eq!(pick_default_iface(&[]), None);
}

#[test]
fn pick_default_iface_follows_the_default_route_over_name_preference() {
    // Machine 333: Ethernet `en14` carries the default route while Wi-Fi `en0` is also up.
    let iface = |name: &str, addr: &str| Iface {
        name: name.into(),
        description: None,
        linktype: 1,
        addrs: vec!["fe80::1".into(), addr.into()],
        up: true,
    };
    let ifaces = vec![iface("en14", "192.168.8.11"), iface("en0", "192.168.8.21")];
    let route = Some("192.168.8.11".parse().unwrap());
    assert_eq!(pick_default_iface_with(&ifaces, route), Some("en14".into()));
    // A route address on no listed interface falls back to the name heuristics.
    let elsewhere = Some("10.9.9.9".parse().unwrap());
    assert_eq!(
        pick_default_iface_with(&ifaces, elsewhere),
        Some("en0".into())
    );
}

#[tokio::test]
async fn net_capture_helper_wish_and_status_card_validates() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Arc::new(NetmonCtx::offline(dir.path().to_path_buf()));
    let tool = NetCaptureTool { ctx };

    // 1. status
    let out = Tool::call(
        &tool,
        NetCaptureArgs {
            action: CaptureAction::Status,
            ..Default::default()
        },
        test_cx(dir.path()),
    )
    .await
    .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let v = out.structured.unwrap();
    assert_eq!(v["available"], true);
    assert_eq!(v["action"], "status");
    assert!(v["helper"].is_string());
    assert!(v["captures"].is_array());
    assert_eq!(v["sources"], json!(["helper_probe"]));
    surface::parse(&v["card"].to_string()).unwrap();

    // 2. install_helper
    let out = Tool::call(
        &tool,
        NetCaptureArgs {
            action: CaptureAction::InstallHelper,
            ..Default::default()
        },
        test_cx(dir.path()),
    )
    .await
    .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let v = out.structured.unwrap();
    assert_eq!(v["available"], true);
    assert_eq!(v["action"], "install_helper");
    assert_eq!(v["action_required"], "open_settings_network");
    assert_eq!(v["settings_route"], "/settings/machine");
    assert!(v["wish_path"].is_string());
    surface::parse(&v["card"].to_string()).unwrap();

    let wish_path = crate::netmon_dir(dir.path()).join(HELPER_WISH_FILE);
    let wish: Value = serde_json::from_slice(&std::fs::read(&wish_path).unwrap()).unwrap();
    assert_eq!(wish["desired"], "enabled");
    assert!(wish["requested_at"].as_i64().unwrap() > 0);

    // 3. uninstall_helper
    let out = Tool::call(
        &tool,
        NetCaptureArgs {
            action: CaptureAction::UninstallHelper,
            ..Default::default()
        },
        test_cx(dir.path()),
    )
    .await
    .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let v = out.structured.unwrap();
    assert_eq!(v["available"], true);
    assert_eq!(v["action"], "uninstall_helper");
    assert_eq!(v["action_required"], "open_settings_network");
    assert_eq!(v["settings_route"], "/settings/machine");
    surface::parse(&v["card"].to_string()).unwrap();

    let wish: Value = serde_json::from_slice(&std::fs::read(&wish_path).unwrap()).unwrap();
    assert_eq!(wish["desired"], "disabled");
}

#[tokio::test]
async fn net_flows_reads_pcapng_file_groups_and_builds_sankey() {
    let dir = tempfile::tempdir().unwrap();
    let pcap_path = dir.path().join("flows.pcapng");

    let dns_bytes = build_dns_query_frame([192, 168, 1, 10], [1, 1, 1, 1], 54321, 53);
    let tls_bytes = build_tls_client_hello_frame(
        [192, 168, 1, 10],
        [8, 8, 8, 8],
        54322,
        443,
        "api.example.com",
    );

    let pkts = vec![
        LivePacket {
            ts_ns: 1_735_000_000_000_000_000,
            iface: 0,
            linktype: 1,
            orig_len: dns_bytes.len() as u32,
            pid: None,
            comm: None,
            data: dns_bytes,
        },
        LivePacket {
            ts_ns: 1_735_000_001_000_000_000,
            iface: 0,
            linktype: 1,
            orig_len: tls_bytes.len() as u32,
            pid: None,
            comm: None,
            data: tls_bytes,
        },
    ];
    LiveAnalysis::write_pcapng(&pcap_path, &[("en0".into(), 1, 262_144)], &pkts).unwrap();

    let enrich = Arc::new(crate::enrich::tests::fixture(&crate::netmon_dir(
        dir.path(),
    )));
    let ctx = Arc::new(NetmonCtx {
        enrich,
        ..NetmonCtx::offline(dir.path().to_path_buf())
    });
    let tool = NetFlowsTool { ctx };

    let out = Tool::call(
        &tool,
        NetFlowsArgs {
            source: pcap_path.display().to_string(),
            group_by: Some(vec!["process".into(), "host".into(), "country".into()]),
            ..Default::default()
        },
        test_cx(dir.path()),
    )
    .await
    .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let v = out.structured.unwrap();
    assert_eq!(v["available"], true);
    assert_eq!(v["source_kind"], "file");
    assert_eq!(v["total_flows"], 2);
    let rows = v["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let countries: Vec<&str> = rows.iter().filter_map(|r| r["country"].as_str()).collect();
    assert!(countries.contains(&"AU"), "expected AU in {rows:?}");
    assert!(countries.contains(&"US"), "expected US in {rows:?}");

    let card_str = v["card"].to_string();
    assert!(
        card_str.contains("\"Sankey\""),
        "expected Sankey component in card: {card_str}"
    );
    assert!(
        card_str.contains(cards::DBIP_ATTRIBUTION),
        "expected DB-IP attribution in card: {card_str}"
    );
    surface::parse(&card_str).unwrap();
}

#[tokio::test]
async fn net_flows_live_without_active_capture_returns_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Arc::new(NetmonCtx::offline(dir.path().to_path_buf()));
    let tool = NetFlowsTool { ctx };

    let out = Tool::call(
        &tool,
        NetFlowsArgs {
            source: "live".into(),
            ..Default::default()
        },
        test_cx(dir.path()),
    )
    .await
    .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let v = out.structured.unwrap();
    assert_eq!(v["available"], false);
    assert_eq!(v["reason"], "no active capture matches source");
    assert_eq!(v["source"], "live");
}

#[cfg(unix)]
#[test]
fn helper_client_speaks_netcap_proto_over_unix_socket() {
    use std::os::unix::net::UnixListener;

    use netcap_proto::{
        Backend, Control, Hello, Message, Op, PROTO_VERSION, PidMode, Response, Status, Stream,
        read_message, write_message,
    };

    use super::client::HelperClient;

    let dir = tempfile::tempdir().unwrap();
    let sock_path = dir.path().join("netcapd.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        while let Ok(Some(msg)) = read_message(&mut stream) {
            if let Message::Control(Control::Request(req)) = msg {
                let result = match req.op {
                    Op::Hello { .. } => json!(Hello {
                        proto: PROTO_VERSION,
                        version: "0.1.0-mock".into(),
                        os: "macos".into(),
                        backends: vec![Backend {
                            name: "pktap".into(),
                            streams: vec![Stream::Packets],
                            pid: PidMode::PerPacket,
                        }],
                    }),
                    Op::ListIfaces => json!(vec![Iface {
                        name: "en0".into(),
                        description: Some("Wi-Fi".into()),
                        linktype: 1,
                        addrs: vec!["192.168.1.5".into()],
                        up: true,
                    }]),
                    Op::Status => json!(Status { captures: vec![] }),
                    Op::Start(_) | Op::Stop { .. } => json!({}),
                };
                let resp = Message::Control(Control::Response(Response {
                    id: req.id,
                    ok: true,
                    result,
                    error: None,
                }));
                write_message(&mut stream, &resp).unwrap();
            }
        }
    });

    let (mut client, hello) = HelperClient::connect_unix_path(&sock_path).unwrap();
    assert_eq!(hello.proto, PROTO_VERSION);
    assert_eq!(hello.backends.len(), 1);
    assert_eq!(hello.backends[0].name, "pktap");

    let ifaces = client.list_ifaces().unwrap();
    assert_eq!(ifaces.len(), 1);
    assert_eq!(ifaces[0].name, "en0");

    let st = client.status().unwrap();
    assert!(st.captures.is_empty());

    drop(client);
    server.join().unwrap();
}
