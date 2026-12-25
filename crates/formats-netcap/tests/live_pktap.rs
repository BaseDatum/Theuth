//! Integration tests for `DLT_PKTAP` decoding and `LiveAnalysis` streaming accumulation.

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use formats_netcap::capture::read_capture;
use formats_netcap::decode::{decode, internet_checksum, SYN};
use formats_netcap::live::{LiveAnalysis, LiveConfig, LivePacket};
use formats_netcap::pktap::{decode_pktap, parse_pktap_header, DLT_PKTAP, PKTAP_MIN_HEADER};
use pcap_file::DataLink;

struct PktapSpec<'a> {
    header_len: u32,
    type_next: u32,
    inner_dlt: u32,
    iface: &'a str,
    pid: i32,
    comm: &'a str,
    epid: i32,
    ecomm: &'a str,
}

fn build_pktap_header(spec: &PktapSpec<'_>) -> Vec<u8> {
    let mut hdr = vec![0u8; (spec.header_len as usize).max(PKTAP_MIN_HEADER)];
    hdr[0..4].copy_from_slice(&spec.header_len.to_le_bytes());
    hdr[4..8].copy_from_slice(&spec.type_next.to_le_bytes());
    hdr[8..12].copy_from_slice(&spec.inner_dlt.to_le_bytes());

    let if_bytes = spec.iface.as_bytes();
    let if_len = if_bytes.len().min(23);
    hdr[12..12 + if_len].copy_from_slice(&if_bytes[..if_len]);

    hdr[52..56].copy_from_slice(&spec.pid.to_le_bytes());
    let comm_bytes = spec.comm.as_bytes();
    let comm_len = comm_bytes.len().min(19);
    hdr[56..56 + comm_len].copy_from_slice(&comm_bytes[..comm_len]);

    hdr[84..88].copy_from_slice(&spec.epid.to_le_bytes());
    let ecomm_bytes = spec.ecomm.as_bytes();
    let ecomm_len = ecomm_bytes.len().min(19);
    hdr[88..88 + ecomm_len].copy_from_slice(&ecomm_bytes[..ecomm_len]);

    hdr
}

/// Build a valid Ethernet II + IPv4 + TCP frame with verified IPv4 and TCP checksums.
fn build_eth_ipv4_tcp(
    src_ip: Ipv4Addr,
    dst_ip: Ipv4Addr,
    sport: u16,
    dport: u16,
    flags: u8,
    payload: &[u8],
) -> Vec<u8> {
    let mut eth = Vec::with_capacity(14 + 20 + 20 + payload.len());
    // Destination MAC, source MAC, EtherType = IPv4 (0x0800)
    eth.extend_from_slice(&[0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x02]);
    eth.extend_from_slice(&[0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x01]);
    eth.extend_from_slice(&[0x08, 0x00]);

    let tcp_len = 20 + payload.len();
    let ip_total_len = (20 + tcp_len) as u16;
    let mut ip = [0u8; 20];
    ip[0] = 0x45; // IPv4, IHL = 5 (20 bytes)
    ip[2..4].copy_from_slice(&ip_total_len.to_be_bytes());
    ip[4..6].copy_from_slice(&[0x12, 0x34]); // Identification
    ip[6..8].copy_from_slice(&[0x40, 0x00]); // Don't Fragment
    ip[8] = 64; // TTL
    ip[9] = 6; // Protocol = TCP
    ip[12..16].copy_from_slice(&src_ip.octets());
    ip[16..20].copy_from_slice(&dst_ip.octets());
    let ip_csum = internet_checksum(&[&ip]);
    ip[10..12].copy_from_slice(&ip_csum.to_be_bytes());

    let mut tcp = Vec::with_capacity(tcp_len);
    tcp.extend_from_slice(&sport.to_be_bytes());
    tcp.extend_from_slice(&dport.to_be_bytes());
    tcp.extend_from_slice(&1_000u32.to_be_bytes()); // seq
    tcp.extend_from_slice(&0u32.to_be_bytes()); // ack
    tcp.push(0x50); // data offset = 5 (20 bytes)
    tcp.push(flags);
    tcp.extend_from_slice(&65_535u16.to_be_bytes()); // window
    tcp.extend_from_slice(&[0x00, 0x00]); // checksum placeholder
    tcp.extend_from_slice(&[0x00, 0x00]); // urgent pointer
    tcp.extend_from_slice(payload);

    let tcp_len_be = (tcp.len() as u16).to_be_bytes();
    let mut pseudo = [0u8; 12];
    pseudo[0..4].copy_from_slice(&src_ip.octets());
    pseudo[4..8].copy_from_slice(&dst_ip.octets());
    pseudo[9] = 6;
    pseudo[10..12].copy_from_slice(&tcp_len_be);
    let tcp_csum = internet_checksum(&[&pseudo, &tcp]);
    tcp[16..18].copy_from_slice(&tcp_csum.to_be_bytes());

    eth.extend_from_slice(&ip);
    eth.extend_from_slice(&tcp);
    eth
}

#[test]
fn pktap_decodes_ethernet_ipv4_tcp_with_pid_and_comm() {
    let src_ip = Ipv4Addr::new(10, 0, 0, 5);
    let dst_ip = Ipv4Addr::new(93, 184, 216, 34);
    let inner = build_eth_ipv4_tcp(src_ip, dst_ip, 51_234, 443, SYN, b"hello");

    let mut frame = build_pktap_header(&PktapSpec {
        header_len: PKTAP_MIN_HEADER as u32,
        type_next: 1,
        inner_dlt: 1,
        iface: "en0",
        pid: 4242,
        comm: "curl",
        epid: -1,
        ecomm: "",
    });
    frame.extend_from_slice(&inner);

    let hdr = parse_pktap_header(&frame).expect("valid pktap header");
    assert_eq!(hdr.header_len, PKTAP_MIN_HEADER);
    assert_eq!(hdr.inner_dlt, 1);
    assert_eq!(hdr.iface, "en0");
    assert_eq!(hdr.pid, Some(4242));
    assert_eq!(hdr.comm.as_deref(), Some("curl"));

    let d = decode(DataLink::from(DLT_PKTAP), &frame, frame.len() as u32);
    assert_eq!(d.stack, ["pktap", "eth", "ipv4", "tcp"]);
    assert_eq!(d.pid, Some(4242));
    assert_eq!(d.comm.as_deref(), Some("curl"));
    assert_eq!(d.src, Some(IpAddr::V4(src_ip)));
    assert_eq!(d.dst, Some(IpAddr::V4(dst_ip)));
    assert_eq!(d.sport(), Some(51_234));
    assert_eq!(d.dport(), Some(443));
    assert_eq!(d.tcp_flags(), Some(SYN));
    assert_eq!(d.ip_off, Some(PKTAP_MIN_HEADER + 14));
    assert_eq!(d.l4_off, Some(PKTAP_MIN_HEADER + 34));
    assert_eq!(d.payload_off, PKTAP_MIN_HEADER + 54);
    assert_eq!(d.payload(&frame), b"hello");
    assert!(d.malformed.is_none());
    assert!(!d.ipv4_checksum_bad);
    assert!(!d.l4_checksum_bad);
}

#[test]
fn pktap_falls_back_to_effective_pid_and_rejects_truncated_or_nested() {
    let inner = build_eth_ipv4_tcp(
        Ipv4Addr::new(192, 168, 1, 10),
        Ipv4Addr::new(1, 1, 1, 1),
        55_000,
        443,
        SYN,
        &[],
    );

    let mut eff_frame = build_pktap_header(&PktapSpec {
        header_len: PKTAP_MIN_HEADER as u32,
        type_next: 1,
        inner_dlt: 1,
        iface: "en0",
        pid: -1,
        comm: "",
        epid: 777,
        ecomm: "Safari",
    });
    eff_frame.extend_from_slice(&inner);

    let hdr = parse_pktap_header(&eff_frame).expect("effective pid fallback");
    assert_eq!(hdr.pid, Some(777));
    assert_eq!(hdr.comm.as_deref(), Some("Safari"));

    let d = decode(
        DataLink::from(DLT_PKTAP),
        &eff_frame,
        eff_frame.len() as u32,
    );
    assert_eq!(d.pid, Some(777));
    assert_eq!(d.comm.as_deref(), Some("Safari"));
    assert!(d.malformed.is_none());

    // Truncated (< 4 bytes)
    assert!(parse_pktap_header(&[0x01, 0x02]).is_err());
    let d_tiny = decode_pktap(&[0x01, 0x02], 2);
    assert_eq!(d_tiny.stack, ["pktap"]);
    assert!(d_tiny.malformed.is_some());

    // Header length smaller than PKTAP_MIN_HEADER (108)
    let mut short_hdr = [0u8; 64];
    short_hdr[0..4].copy_from_slice(&64u32.to_le_bytes());
    assert!(parse_pktap_header(&short_hdr).is_err());
    let d_short = decode_pktap(&short_hdr, 64);
    assert_eq!(d_short.stack, ["pktap"]);
    assert!(d_short.malformed.is_some());

    // Header length exceeds captured slice (< 108 bytes available)
    let mut over_hdr = [0u8; 64];
    over_hdr[0..4].copy_from_slice(&(PKTAP_MIN_HEADER as u32).to_le_bytes());
    assert!(parse_pktap_header(&over_hdr).is_err());
    let d_over = decode_pktap(&over_hdr, PKTAP_MIN_HEADER as u32);
    assert!(d_over.malformed.is_some());

    // Nested DLT_PKTAP (inner_dlt == 258) must not recurse
    let mut nested = build_pktap_header(&PktapSpec {
        header_len: PKTAP_MIN_HEADER as u32,
        type_next: 1,
        inner_dlt: DLT_PKTAP,
        iface: "en0",
        pid: 123,
        comm: "loop",
        epid: -1,
        ecomm: "",
    });
    nested.extend_from_slice(&inner);
    let d_nested = decode(DataLink::from(DLT_PKTAP), &nested, nested.len() as u32);
    assert_eq!(d_nested.stack, ["pktap"]);
    assert!(d_nested
        .malformed
        .as_deref()
        .is_some_and(|m| m.contains("nested")));

    // Metadata-only PKTAP frame (no inner bytes)
    let meta_only = build_pktap_header(&PktapSpec {
        header_len: PKTAP_MIN_HEADER as u32,
        type_next: 0,
        inner_dlt: 1,
        iface: "en0",
        pid: 99,
        comm: "mDNSResponder",
        epid: -1,
        ecomm: "",
    });
    let d_meta = decode_pktap(&meta_only, meta_only.len() as u32);
    assert_eq!(d_meta.stack, ["pktap"]);
    assert_eq!(d_meta.pid, Some(99));
    assert_eq!(d_meta.comm.as_deref(), Some("mDNSResponder"));
    assert!(d_meta.malformed.is_none());
}

#[test]
fn live_analysis_tracks_flows_with_pid_and_evicts_idle() {
    let cfg = LiveConfig {
        max_flows: 100,
        max_buckets: 5,
        idle_flow_secs: 300,
    };
    let mut live = LiveAnalysis::new(cfg);
    assert_eq!(live.config(), cfg);

    let mut pkt1_bytes = build_pktap_header(&PktapSpec {
        header_len: PKTAP_MIN_HEADER as u32,
        type_next: 1,
        inner_dlt: 1,
        iface: "en0",
        pid: 1001,
        comm: "ssh",
        epid: -1,
        ecomm: "",
    });
    pkt1_bytes.extend_from_slice(&build_eth_ipv4_tcp(
        Ipv4Addr::new(10, 0, 0, 10),
        Ipv4Addr::new(10, 0, 0, 20),
        50_001,
        22,
        SYN,
        &[],
    ));

    let mut pkt2_bytes = build_pktap_header(&PktapSpec {
        header_len: PKTAP_MIN_HEADER as u32,
        type_next: 1,
        inner_dlt: 1,
        iface: "en0",
        pid: 2002,
        comm: "curl",
        epid: -1,
        ecomm: "",
    });
    pkt2_bytes.extend_from_slice(&build_eth_ipv4_tcp(
        Ipv4Addr::new(10, 0, 0, 10),
        Ipv4Addr::new(93, 184, 216, 34),
        50_002,
        443,
        SYN,
        b"ping",
    ));

    let pkt1 = LivePacket {
        ts_ns: 10 * 1_000_000_000,
        iface: 0,
        linktype: DLT_PKTAP,
        orig_len: pkt1_bytes.len() as u32,
        pid: None,
        comm: None,
        data: pkt1_bytes,
    };
    let pkt2 = LivePacket {
        ts_ns: 400 * 1_000_000_000,
        iface: 0,
        linktype: DLT_PKTAP,
        orig_len: pkt2_bytes.len() as u32,
        pid: None,
        comm: None,
        data: pkt2_bytes,
    };

    let d1 = live.ingest(&pkt1);
    let d2 = live.ingest(&pkt2);
    assert_eq!(d1.pid, Some(1001));
    assert_eq!(d2.pid, Some(2002));
    assert_eq!(live.totals().active_flows, 2);
    assert_eq!(live.totals().packets, 2);
    assert_eq!(live.totals().evicted_flows, 0);

    let evicted = live.evict(400 * 1_000_000_000);
    assert_eq!(evicted, 1);

    let totals = live.totals();
    assert_eq!(totals.active_flows, 1);
    assert_eq!(totals.evicted_flows, 1);

    let flows = live.flows();
    assert_eq!(flows.len(), 1);
    assert_eq!(flows[0].pid, Some(2002));
    assert_eq!(flows[0].process.as_deref(), Some("curl"));

    // Verify bucket window respects max_buckets (5) and preserves oldest-first ordering
    for sec in 401u64..=408 {
        let mut p = pkt2.clone();
        p.ts_ns = sec * 1_000_000_000;
        live.ingest(&p);
    }
    let buckets = live.buckets();
    assert_eq!(buckets.len(), 5);
    assert_eq!(buckets[0].sec, 404);
    assert_eq!(buckets[4].sec, 408);
    assert!(buckets.windows(2).all(|w| w[0].sec < w[1].sec));
}

#[test]
fn live_write_pcapng_roundtrips_through_read_capture() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("live_roundtrip.pcapng");

    let eth_ip_src = Ipv4Addr::new(10, 1, 2, 3);
    let eth_ip_dst = Ipv4Addr::new(1, 1, 1, 1);
    let eth_data = build_eth_ipv4_tcp(eth_ip_src, eth_ip_dst, 40_001, 443, SYN, b"eth");

    let pktap_ip_src = Ipv4Addr::new(10, 1, 2, 4);
    let pktap_ip_dst = Ipv4Addr::new(8, 8, 8, 8);
    let mut pktap_data = build_pktap_header(&PktapSpec {
        header_len: PKTAP_MIN_HEADER as u32,
        type_next: 1,
        inner_dlt: 1,
        iface: "en0",
        pid: 9001,
        comm: "dig",
        epid: -1,
        ecomm: "",
    });
    pktap_data.extend_from_slice(&build_eth_ipv4_tcp(
        pktap_ip_src,
        pktap_ip_dst,
        40_002,
        53,
        SYN,
        b"pktap",
    ));

    let ts0 = 1_700_000_001_123_456_789u64;
    let ts1 = 1_700_000_002_987_654_321u64;
    let packets = [
        LivePacket {
            ts_ns: ts0,
            iface: 0,
            linktype: 1,
            orig_len: eth_data.len() as u32,
            pid: None,
            comm: None,
            data: eth_data,
        },
        LivePacket {
            ts_ns: ts1,
            iface: 1,
            linktype: DLT_PKTAP,
            orig_len: pktap_data.len() as u32,
            pid: None,
            comm: None,
            data: pktap_data,
        },
    ];
    let ifaces = [
        ("en0".to_string(), 1u32, 262_144u32),
        ("pktap0".to_string(), DLT_PKTAP, 262_144u32),
    ];

    let written = LiveAnalysis::write_pcapng(&path, &ifaces, &packets).expect("write_pcapng");
    assert_eq!(written, 2);
    // Section header in host byte order (pcap-file defaults to big-endian, which Apple's tcpdump cannot read).
    let head = std::fs::read(&path).expect("read pcapng");
    assert_eq!(
        &head[8..12],
        &0x1A2B_3C4Du32.to_ne_bytes(),
        "byte-order magic"
    );

    let mut seen = Vec::new();
    let meta = read_capture(&path, None, |_meta, fr| {
        let d = decode(fr.linktype, fr.data, fr.orig_len);
        seen.push((fr.linktype, fr.ts, fr.orig_len, d));
        Ok(true)
    })
    .expect("read_capture");

    assert_eq!(meta.packets, 2);
    assert!(meta.read_error.is_none());
    assert_eq!(meta.interfaces.len(), 2);
    assert_eq!(meta.interfaces[0].name.as_deref(), Some("en0"));
    assert_eq!(meta.interfaces[1].name.as_deref(), Some("pktap0"));
    assert_eq!(seen.len(), 2);

    assert_eq!(seen[0].0, DataLink::ETHERNET);
    assert_eq!(seen[0].1, Duration::from_nanos(ts0));
    assert_eq!(seen[0].2, packets[0].orig_len);
    assert_eq!(seen[0].3.src, Some(IpAddr::V4(eth_ip_src)));
    assert_eq!(seen[0].3.dst, Some(IpAddr::V4(eth_ip_dst)));
    assert_eq!(seen[0].3.sport(), Some(40_001));
    assert_eq!(seen[0].3.dport(), Some(443));

    assert_eq!(seen[1].0, DataLink::PKTAP);
    assert_eq!(seen[1].1, Duration::from_nanos(ts1));
    assert_eq!(seen[1].2, packets[1].orig_len);
    assert_eq!(seen[1].3.src, Some(IpAddr::V4(pktap_ip_src)));
    assert_eq!(seen[1].3.dst, Some(IpAddr::V4(pktap_ip_dst)));
    assert_eq!(seen[1].3.sport(), Some(40_002));
    assert_eq!(seen[1].3.dport(), Some(53));
    assert_eq!(seen[1].3.pid, Some(9001));
    assert_eq!(seen[1].3.comm.as_deref(), Some("dig"));
}

#[test]
fn live_analysis_enforces_max_flows_and_external_pid_fallback() {
    let mut live = LiveAnalysis::new(LiveConfig {
        max_flows: 2,
        max_buckets: 10,
        idle_flow_secs: 300,
    });

    for i in 0u16..3 {
        let data = build_eth_ipv4_tcp(
            Ipv4Addr::new(10, 0, 0, 1),
            Ipv4Addr::new(10, 0, 0, 2),
            60_000 + i,
            443,
            SYN,
            &[],
        );
        let pkt = LivePacket {
            ts_ns: u64::from(i + 1) * 1_000_000_000,
            iface: 0,
            linktype: 1,
            orig_len: data.len() as u32,
            pid: Some(500 + u32::from(i)),
            comm: Some(format!("proc{i}")),
            data,
        };
        let d = live.ingest(&pkt);
        assert_eq!(d.pid, Some(500 + u32::from(i)));
        assert_eq!(d.comm.as_deref(), Some(format!("proc{i}").as_str()));
    }

    let totals = live.totals();
    assert_eq!(totals.packets, 3);
    assert_eq!(totals.active_flows, 2);
    assert_eq!(totals.evicted_flows, 1);

    let remaining_pids: Vec<Option<u32>> = live.flows().into_iter().map(|f| f.pid).collect();
    assert!(!remaining_pids.contains(&Some(500)));
    assert!(remaining_pids.contains(&Some(501)));
    assert!(remaining_pids.contains(&Some(502)));
    assert_eq!(live.analysis().packets, 3);
}
