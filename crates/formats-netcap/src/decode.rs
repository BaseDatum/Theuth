//! Per-packet decoding: link → network → transport through `etherparse` (lax, so truncated frames still decode as
//! far as they go), then small hand-written application decoders (DNS, HTTP/1.x, TLS ClientHello, DHCP,
//! Modbus/TCP).

use etherparse::{LaxLinkExtSlice, LaxNetSlice, LaxSlicedPacket, LinkSlice, TransportSlice};
use pcap_file::DataLink;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// TCP flag bits as in the header byte (plus ECE/CWR).
pub const FIN: u8 = 0x01;
pub const SYN: u8 = 0x02;
pub const RST: u8 = 0x04;
pub const PSH: u8 = 0x08;
pub const ACK: u8 = 0x10;
pub const URG: u8 = 0x20;
pub const ECE: u8 = 0x40;
pub const CWR: u8 = 0x80;

/// Names of the TCP flags, in bit order.
pub const FLAG_NAMES: [(u8, &str); 8] = [
    (FIN, "fin"),
    (SYN, "syn"),
    (RST, "rst"),
    (PSH, "psh"),
    (ACK, "ack"),
    (URG, "urg"),
    (ECE, "ece"),
    (CWR, "cwr"),
];

/// `SYN|ACK` → "SA"-style compact flag string ("S", "SA", "FA", "R", "PA").
pub fn flag_string(f: u8) -> String {
    const L: [(u8, char); 8] = [
        (SYN, 'S'),
        (FIN, 'F'),
        (RST, 'R'),
        (PSH, 'P'),
        (ACK, 'A'),
        (URG, 'U'),
        (ECE, 'E'),
        (CWR, 'C'),
    ];
    L.iter()
        .filter(|(b, _)| f & b != 0)
        .map(|(_, c)| *c)
        .collect()
}

#[derive(Debug, Clone, Default)]
pub enum L4 {
    #[default]
    None,
    Tcp {
        sport: u16,
        dport: u16,
        seq: u32,
        ack: u32,
        flags: u8,
        win: u16,
    },
    Udp {
        sport: u16,
        dport: u16,
    },
    Icmp {
        v6: bool,
        typ: u8,
        code: u8,
    },
    Other(u8),
}

#[derive(Debug, Clone)]
pub enum App {
    Dns(Dns),
    Http(Http),
    Tls(Tls),
    Dhcp(Dhcp),
    Modbus(Modbus),
}

#[derive(Debug, Clone, Default)]
pub struct Dns {
    pub id: u16,
    pub response: bool,
    pub opcode: u8,
    pub rcode: u8,
    pub questions: Vec<(String, u16)>,
    /// (name, type, value)
    pub answers: Vec<(String, u16, String)>,
}

#[derive(Debug, Clone, Default)]
pub struct Http {
    /// Request: method, URI. Response: status code + reason.
    pub method: Option<String>,
    pub uri: Option<String>,
    pub status: Option<u16>,
    pub reason: Option<String>,
    pub version: String,
    pub host: Option<String>,
    pub user_agent: Option<String>,
    pub content_type: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Tls {
    /// "client_hello" | "server_hello" | "handshake" | "application_data" | "alert" | "change_cipher_spec"
    pub kind: &'static str,
    /// Record-layer version ("TLS 1.2").
    pub record_version: String,
    pub sni: Option<String>,
    pub alpn: Vec<String>,
    /// Highest version from supported_versions (ClientHello) or the selected one (ServerHello).
    pub version: Option<String>,
    pub cipher_suites: usize,
}

#[derive(Debug, Clone)]
pub struct Dhcp {
    pub op: u8,
    pub msg_type: Option<u8>,
    pub xid: u32,
    pub client_mac: [u8; 6],
    pub ciaddr: Ipv4Addr,
    pub yiaddr: Ipv4Addr,
    pub server_id: Option<Ipv4Addr>,
    pub requested_ip: Option<Ipv4Addr>,
    pub hostname: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Modbus {
    pub transaction: u16,
    pub unit: u8,
    pub function: u8,
    pub exception: Option<u8>,
    pub response: bool,
}

/// One decoded frame. Offsets index into the captured bytes.
#[derive(Debug, Clone, Default)]
pub struct Decoded {
    /// Protocol stack from the link up: ["eth","vlan","ipv4","tcp","tls"].
    pub stack: Vec<&'static str>,
    pub src_mac: Option<[u8; 6]>,
    pub dst_mac: Option<[u8; 6]>,
    pub vlan: Option<u16>,
    pub src: Option<IpAddr>,
    pub dst: Option<IpAddr>,
    pub ttl: Option<u8>,
    pub l4: L4,
    /// Offset and length of the transport payload in the captured bytes.
    pub payload_off: usize,
    pub payload_len: usize,
    /// Offset of the IP header in the captured bytes, when there is one.
    pub ip_off: Option<usize>,
    /// Offset of the transport header.
    pub l4_off: Option<usize>,
    pub arp: Option<Arp>,
    pub app: Option<App>,
    /// Decoding stopped early (truncated or malformed); the text says where.
    pub malformed: Option<String>,
    pub ipv4_checksum_bad: bool,
    pub l4_checksum_bad: bool,
    pub fragment: bool,
    /// Per-packet owning process id (e.g. from macOS `DLT_PKTAP` / 258).
    pub pid: Option<u32>,
    /// Per-packet owning process command name (e.g. from macOS `DLT_PKTAP` / 258).
    pub comm: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Arp {
    pub op: u16,
    pub sender_mac: [u8; 6],
    pub sender_ip: Ipv4Addr,
    pub target_mac: [u8; 6],
    pub target_ip: Ipv4Addr,
    /// Offset of the ARP body in the frame.
    pub off: usize,
}

impl Decoded {
    pub fn sport(&self) -> Option<u16> {
        match self.l4 {
            L4::Tcp { sport, .. } | L4::Udp { sport, .. } => Some(sport),
            _ => None,
        }
    }
    pub fn dport(&self) -> Option<u16> {
        match self.l4 {
            L4::Tcp { dport, .. } | L4::Udp { dport, .. } => Some(dport),
            _ => None,
        }
    }
    pub fn tcp_flags(&self) -> Option<u8> {
        match self.l4 {
            L4::Tcp { flags, .. } => Some(flags),
            _ => None,
        }
    }
    /// Transport name: "tcp", "udp", "icmp", "icmpv6", "arp", "ip-<n>" or the top of the stack.
    pub fn transport(&self) -> &'static str {
        match self.l4 {
            L4::Tcp { .. } => "tcp",
            L4::Udp { .. } => "udp",
            L4::Icmp { v6: false, .. } => "icmp",
            L4::Icmp { v6: true, .. } => "icmpv6",
            _ => self.stack.last().copied().unwrap_or("unknown"),
        }
    }
    /// Highest decoded protocol.
    pub fn top(&self) -> &'static str {
        self.stack.last().copied().unwrap_or("unknown")
    }
    pub fn has(&self, proto: &str) -> bool {
        self.stack.contains(&proto)
    }
    pub fn payload<'a>(&self, data: &'a [u8]) -> &'a [u8] {
        let end = (self.payload_off + self.payload_len).min(data.len());
        data.get(self.payload_off.min(end)..end).unwrap_or(&[])
    }
    /// One-line description, Wireshark "Info" style.
    pub fn info(&self) -> String {
        if let Some(app) = &self.app {
            return app_info(app);
        }
        if let Some(a) = &self.arp {
            return match a.op {
                1 => format!("ARP who has {}? tell {}", a.target_ip, a.sender_ip),
                2 => format!("ARP {} is at {}", a.sender_ip, mac_str(&a.sender_mac)),
                o => format!("ARP op {o}"),
            };
        }
        match self.l4 {
            L4::Tcp {
                sport,
                dport,
                seq,
                ack,
                flags,
                win,
            } => {
                format!(
                    "{sport} → {dport} [{}] seq={seq} ack={ack} win={win} len={}",
                    flag_string(flags),
                    self.payload_len
                )
            }
            L4::Udp { sport, dport } => format!("{sport} → {dport} len={}", self.payload_len),
            L4::Icmp { typ, code, v6 } => format!(
                "{} {}",
                if v6 { "ICMPv6" } else { "ICMP" },
                icmp_name(v6, typ, code)
            ),
            L4::Other(n) => format!("IP protocol {n}"),
            L4::None => self.malformed.clone().unwrap_or_default(),
        }
    }
}

fn icmp_name(v6: bool, typ: u8, code: u8) -> String {
    let n = match (v6, typ) {
        (false, 0) => "echo reply",
        (false, 3) => "destination unreachable",
        (false, 5) => "redirect",
        (false, 8) => "echo request",
        (false, 11) => "time exceeded",
        (true, 1) => "destination unreachable",
        (true, 2) => "packet too big",
        (true, 3) => "time exceeded",
        (true, 128) => "echo request",
        (true, 129) => "echo reply",
        (true, 133) => "router solicitation",
        (true, 134) => "router advertisement",
        (true, 135) => "neighbor solicitation",
        (true, 136) => "neighbor advertisement",
        (true, 143) => "MLDv2 report",
        _ => "",
    };
    if n.is_empty() {
        format!("type={typ} code={code}")
    } else {
        format!("{n} (type={typ} code={code})")
    }
}

pub fn app_info(app: &App) -> String {
    match app {
        App::Dns(d) => {
            let q = d
                .questions
                .first()
                .map(|(n, t)| format!("{} {n}", rr_type(*t)))
                .unwrap_or_default();
            if d.response {
                let a: Vec<String> = d
                    .answers
                    .iter()
                    .take(4)
                    .map(|(_, t, v)| format!("{} {v}", rr_type(*t)))
                    .collect();
                format!(
                    "DNS response 0x{:04x} {q} → {}{}",
                    d.id,
                    rcode_name(d.rcode),
                    if a.is_empty() {
                        String::new()
                    } else {
                        format!(" {}", a.join(", "))
                    }
                )
            } else {
                format!("DNS query 0x{:04x} {q}", d.id)
            }
        }
        App::Http(h) => match (&h.method, h.status) {
            (Some(m), _) => format!(
                "HTTP {m} {}{}",
                h.uri.as_deref().unwrap_or(""),
                h.host
                    .as_ref()
                    .map(|x| format!(" Host: {x}"))
                    .unwrap_or_default()
            ),
            (None, Some(s)) => format!("HTTP {s} {}", h.reason.as_deref().unwrap_or("")),
            _ => "HTTP".into(),
        },
        App::Tls(t) => {
            let mut s = format!("TLS {}", t.kind.replace('_', " "));
            if let Some(n) = &t.sni {
                s.push_str(&format!(" SNI={n}"));
            }
            if !t.alpn.is_empty() {
                s.push_str(&format!(" ALPN={}", t.alpn.join(",")));
            }
            if let Some(v) = &t.version {
                s.push_str(&format!(" ({v})"));
            }
            s
        }
        App::Dhcp(d) => {
            let mut s = format!(
                "DHCP {} xid=0x{:08x} client={}",
                dhcp_type(d.msg_type),
                d.xid,
                mac_str(&d.client_mac)
            );
            if !d.yiaddr.is_unspecified() {
                s.push_str(&format!(" yiaddr={}", d.yiaddr));
            }
            if let Some(h) = &d.hostname {
                s.push_str(&format!(" hostname={h}"));
            }
            s
        }
        App::Modbus(m) => {
            let mut s = format!(
                "Modbus/TCP {} tid={} unit={} fc={} {}",
                if m.response { "response" } else { "query" },
                m.transaction,
                m.unit,
                m.function,
                modbus_fc_name(m.function)
            );
            if let Some(e) = m.exception {
                s.push_str(&format!(" exception={e}"));
            }
            s
        }
    }
}

pub fn mac_str(m: &[u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        m[0], m[1], m[2], m[3], m[4], m[5]
    )
}

pub fn rr_type(t: u16) -> String {
    match t {
        1 => "A".into(),
        2 => "NS".into(),
        5 => "CNAME".into(),
        6 => "SOA".into(),
        12 => "PTR".into(),
        13 => "HINFO".into(),
        15 => "MX".into(),
        16 => "TXT".into(),
        28 => "AAAA".into(),
        33 => "SRV".into(),
        41 => "OPT".into(),
        47 => "NSEC".into(),
        64 => "SVCB".into(),
        65 => "HTTPS".into(),
        255 => "ANY".into(),
        t => format!("TYPE{t}"),
    }
}

pub fn rcode_name(r: u8) -> &'static str {
    match r {
        0 => "NOERROR",
        1 => "FORMERR",
        2 => "SERVFAIL",
        3 => "NXDOMAIN",
        4 => "NOTIMP",
        5 => "REFUSED",
        _ => "RCODE?",
    }
}

pub fn dhcp_type(t: Option<u8>) -> &'static str {
    match t {
        Some(1) => "Discover",
        Some(2) => "Offer",
        Some(3) => "Request",
        Some(4) => "Decline",
        Some(5) => "ACK",
        Some(6) => "NAK",
        Some(7) => "Release",
        Some(8) => "Inform",
        Some(_) => "other",
        None => "BOOTP",
    }
}

pub fn modbus_fc_name(fc: u8) -> &'static str {
    match fc & 0x7f {
        1 => "Read Coils",
        2 => "Read Discrete Inputs",
        3 => "Read Holding Registers",
        4 => "Read Input Registers",
        5 => "Write Single Coil",
        6 => "Write Single Register",
        7 => "Read Exception Status",
        8 => "Diagnostics",
        11 => "Get Comm Event Counter",
        12 => "Get Comm Event Log",
        15 => "Write Multiple Coils",
        16 => "Write Multiple Registers",
        17 => "Report Server ID",
        20 => "Read File Record",
        21 => "Write File Record",
        22 => "Mask Write Register",
        23 => "Read/Write Multiple Registers",
        24 => "Read FIFO Queue",
        43 => "Encapsulated Interface Transport",
        _ => "Unknown",
    }
}

/// Human name of a link type.
pub fn linktype_name(dl: DataLink) -> String {
    match dl {
        DataLink::NULL => "NULL (BSD loopback)".into(),
        DataLink::ETHERNET => "ETHERNET".into(),
        DataLink::RAW => "RAW (IP)".into(),
        DataLink::IPV4 => "IPV4".into(),
        DataLink::IPV6 => "IPV6".into(),
        DataLink::LOOP => "LOOP (OpenBSD loopback)".into(),
        DataLink::LINUX_SLL => "LINUX_SLL (Linux cooked)".into(),
        DataLink::LINUX_SLL2 => "LINUX_SLL2 (Linux cooked v2)".into(),
        DataLink::IEEE802_11 => "IEEE802_11".into(),
        DataLink::IEEE802_11_RADIOTAP => "IEEE802_11_RADIOTAP".into(),
        DataLink::Unknown(crate::pktap::DLT_PKTAP) => "PKTAP (macOS process metadata)".into(),
        other => format!("{other:?} ({})", u32::from(other)),
    }
}

fn off_of(base: &[u8], sub: &[u8]) -> usize {
    (sub.as_ptr() as usize)
        .saturating_sub(base.as_ptr() as usize)
        .min(base.len())
}

/// Decode one captured frame of link type `dl`. `orig_len` is the on-wire length.
pub fn decode(dl: DataLink, data: &[u8], orig_len: u32) -> Decoded {
    let mut d = Decoded::default();
    let truncated = (data.len() as u64) < u64::from(orig_len);
    let sliced = match dl {
        DataLink::ETHERNET => match LaxSlicedPacket::from_ethernet(data) {
            Ok(p) => p,
            Err(e) => {
                d.stack.push("eth");
                d.malformed = Some(format!("ethernet: {e}"));
                return d;
            }
        },
        DataLink::RAW | DataLink::IPV4 | DataLink::IPV6 => match LaxSlicedPacket::from_ip(data) {
            Ok(p) => p,
            Err(e) => {
                d.stack.push("raw");
                d.malformed = Some(format!("ip: {e}"));
                return d;
            }
        },
        DataLink::NULL | DataLink::LOOP => {
            d.stack.push("null");
            if data.len() < 4 {
                d.malformed = Some("loopback header truncated".into());
                return d;
            }
            match LaxSlicedPacket::from_ip(&data[4..]) {
                Ok(p) => p,
                Err(e) => {
                    d.malformed = Some(format!("ip: {e}"));
                    return d;
                }
            }
        }
        DataLink::LINUX_SLL => {
            d.stack.push("sll");
            if data.len() < 16 {
                d.malformed = Some("linux cooked header truncated".into());
                return d;
            }
            let et = u16::from_be_bytes([data[14], data[15]]);
            LaxSlicedPacket::from_ether_type(etherparse::EtherType(et), &data[16..])
        }
        DataLink::LINUX_SLL2 => {
            d.stack.push("sll2");
            if data.len() < 20 {
                d.malformed = Some("linux cooked v2 header truncated".into());
                return d;
            }
            let et = u16::from_be_bytes([data[0], data[1]]);
            LaxSlicedPacket::from_ether_type(etherparse::EtherType(et), &data[20..])
        }
        DataLink::Unknown(crate::pktap::DLT_PKTAP) => {
            return crate::pktap::decode_pktap(data, orig_len);
        }
        other => {
            d.stack.push("link");
            d.malformed = Some(format!("link type {} is not decoded", linktype_name(other)));
            return d;
        }
    };

    if let Some(LinkSlice::Ethernet2(e)) = &sliced.link {
        d.stack.push("eth");
        d.src_mac = Some(e.source());
        d.dst_mac = Some(e.destination());
    }
    for ext in &sliced.link_exts {
        match ext {
            LaxLinkExtSlice::Vlan(v) => {
                d.stack.push("vlan");
                d.vlan.get_or_insert(v.vlan_identifier().value());
            }
            LaxLinkExtSlice::Macsec(_) => d.stack.push("macsec"),
        }
    }

    match &sliced.net {
        Some(LaxNetSlice::Ipv4(v4)) => {
            let h = v4.header();
            d.stack.push("ipv4");
            d.src = Some(IpAddr::V4(h.source_addr()));
            d.dst = Some(IpAddr::V4(h.destination_addr()));
            d.ttl = Some(h.ttl());
            d.ip_off = Some(off_of(data, h.slice()));
            d.ipv4_checksum_bad = internet_checksum(&[h.slice()]) != 0;
            d.fragment = v4.is_payload_fragmented();
        }
        Some(LaxNetSlice::Ipv6(v6)) => {
            let h = v6.header();
            d.stack.push("ipv6");
            d.src = Some(IpAddr::V6(h.source_addr()));
            d.dst = Some(IpAddr::V6(h.destination_addr()));
            d.ttl = Some(h.hop_limit());
            d.ip_off = Some(off_of(data, h.slice()));
            d.fragment = v6.is_payload_fragmented();
        }
        Some(LaxNetSlice::Arp(a)) => {
            d.stack.push("arp");
            let s = a.slice();
            // Ethernet/IPv4 ARP only (hlen 6, plen 4).
            if s.len() >= 28 && s[4] == 6 && s[5] == 4 {
                d.arp = Some(Arp {
                    op: u16::from_be_bytes([s[6], s[7]]),
                    sender_mac: s[8..14].try_into().unwrap_or_default(),
                    sender_ip: Ipv4Addr::new(s[14], s[15], s[16], s[17]),
                    target_mac: s[18..24].try_into().unwrap_or_default(),
                    target_ip: Ipv4Addr::new(s[24], s[25], s[26], s[27]),
                    off: off_of(data, s),
                });
            }
        }
        None => {}
    }

    match &sliced.transport {
        Some(TransportSlice::Tcp(t)) => {
            d.stack.push("tcp");
            let flags = t.header_slice().get(13).copied().unwrap_or(0);
            d.l4 = L4::Tcp {
                sport: t.source_port(),
                dport: t.destination_port(),
                seq: t.sequence_number(),
                ack: t.acknowledgment_number(),
                flags,
                win: t.window_size(),
            };
            d.l4_off = Some(off_of(data, t.slice()));
            d.payload_off = off_of(data, t.payload());
            d.payload_len = t.payload().len();
        }
        Some(TransportSlice::Udp(u)) => {
            d.stack.push("udp");
            d.l4 = L4::Udp {
                sport: u.source_port(),
                dport: u.destination_port(),
            };
            d.l4_off = Some(off_of(data, u.slice()));
            d.payload_off = off_of(data, u.payload());
            d.payload_len = u.payload().len();
        }
        Some(TransportSlice::Icmpv4(i)) => {
            d.stack.push("icmp");
            d.l4 = L4::Icmp {
                v6: false,
                typ: i.type_u8(),
                code: i.code_u8(),
            };
            d.l4_off = Some(off_of(data, i.slice()));
            d.payload_off = off_of(data, i.payload());
            d.payload_len = i.payload().len();
        }
        Some(TransportSlice::Icmpv6(i)) => {
            d.stack.push("icmpv6");
            d.l4 = L4::Icmp {
                v6: true,
                typ: i.type_u8(),
                code: i.code_u8(),
            };
            d.l4_off = Some(off_of(data, i.slice()));
            d.payload_off = off_of(data, i.payload());
            d.payload_len = i.payload().len();
        }
        Some(TransportSlice::Igmp(_)) => {
            d.stack.push("igmp");
            d.l4 = L4::Other(2);
        }
        None => {
            if let Some(p) = sliced.ip_payload() {
                if !d.fragment {
                    let n = p.ip_number.0;
                    d.l4 = L4::Other(n);
                    d.stack.push(ip_proto_label(n));
                } else {
                    d.stack.push("fragment");
                }
                d.payload_off = off_of(data, p.payload);
                d.payload_len = p.payload.len();
            }
        }
    }

    if let Some((err, layer)) = &sliced.stop_err {
        d.malformed = Some(format!("{layer:?}: {err}"));
    }

    if !truncated && !d.fragment {
        d.l4_checksum_bad = l4_checksum_bad(&d, data);
    }

    let payload = d.payload(data);
    if let Some(app) = decode_app(&d, payload) {
        d.stack.push(match app {
            App::Dns(_) => {
                if matches!(
                    d.l4,
                    L4::Udp { sport: 5353, .. } | L4::Udp { dport: 5353, .. }
                ) {
                    "mdns"
                } else {
                    "dns"
                }
            }
            App::Http(_) => "http",
            App::Tls(_) => "tls",
            App::Dhcp(_) => "dhcp",
            App::Modbus(_) => "modbus",
        });
        d.app = Some(app);
    }
    d
}

fn ip_proto_label(n: u8) -> &'static str {
    match n {
        47 => "gre",
        50 => "esp",
        51 => "ah",
        89 => "ospf",
        103 => "pim",
        112 => "vrrp",
        132 => "sctp",
        _ => "ip-other",
    }
}

/// Ones'-complement sum folded; 0 when a header including its checksum field verifies.
pub fn internet_checksum(parts: &[&[u8]]) -> u16 {
    let mut sum: u32 = 0;
    let mut carry: Option<u8> = None;
    for p in parts {
        for &b in p.iter() {
            match carry.take() {
                Some(hi) => sum += u32::from(u16::from_be_bytes([hi, b])),
                None => carry = Some(b),
            }
        }
    }
    if let Some(hi) = carry {
        sum += u32::from(u16::from_be_bytes([hi, 0]));
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// TCP/UDP checksum mismatch on a complete segment (UDP checksum 0 = not computed).
fn l4_checksum_bad(d: &Decoded, data: &[u8]) -> bool {
    let (Some(l4_off), Some(src), Some(dst)) = (d.l4_off, d.src, d.dst) else {
        return false;
    };
    let (proto, seg_end) = match d.l4 {
        L4::Tcp { .. } => (6u8, d.payload_off + d.payload_len),
        L4::Udp { .. } => {
            let Some(c) = data.get(l4_off + 6..l4_off + 8) else {
                return false;
            };
            if c == [0, 0] {
                return false;
            }
            (17u8, d.payload_off + d.payload_len)
        }
        _ => return false,
    };
    let Some(seg) = data.get(l4_off..seg_end) else {
        return false;
    };
    let len = (seg.len() as u32).to_be_bytes();
    let ok = match (src, dst) {
        (IpAddr::V4(s), IpAddr::V4(t)) => {
            let ph = [&s.octets()[..], &t.octets()[..], &[0, proto], &len[2..]].concat();
            internet_checksum(&[&ph, seg]) == 0
        }
        (IpAddr::V6(s), IpAddr::V6(t)) => {
            let ph = [
                &s.octets()[..],
                &t.octets()[..],
                &len[..],
                &[0, 0, 0, proto],
            ]
            .concat();
            internet_checksum(&[&ph, seg]) == 0
        }
        _ => true,
    };
    !ok
}

fn decode_app(d: &Decoded, p: &[u8]) -> Option<App> {
    if p.is_empty() {
        return None;
    }
    match d.l4 {
        L4::Udp { sport, dport } => {
            if [53, 5353, 5355].contains(&sport) || [53, 5353, 5355].contains(&dport) {
                return parse_dns(p, false).map(App::Dns);
            }
            if (sport == 67 || sport == 68) && (dport == 67 || dport == 68) {
                return parse_dhcp(p).map(App::Dhcp);
            }
            None
        }
        L4::Tcp { sport, dport, .. } => {
            if sport == 502 || dport == 502 {
                if let Some(m) = parse_modbus(p, sport == 502) {
                    return Some(App::Modbus(m));
                }
            }
            if sport == 53 || dport == 53 {
                if let Some(x) = parse_dns(p, true) {
                    return Some(App::Dns(x));
                }
            }
            if let Some(t) = parse_tls(p) {
                return Some(App::Tls(t));
            }
            parse_http(p).map(App::Http)
        }
        _ => None,
    }
}

// ---------------------------------------------------------------- DNS

fn be16(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?]))
}
fn be32(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *b.get(i)?,
        *b.get(i + 1)?,
        *b.get(i + 2)?,
        *b.get(i + 3)?,
    ]))
}

/// Read a (possibly compressed) DNS name at `pos`; returns the name and the position after it.
fn dns_name(msg: &[u8], mut pos: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut end = None;
    let mut jumps = 0;
    loop {
        let len = *msg.get(pos)? as usize;
        if len == 0 {
            pos += 1;
            break;
        }
        if len & 0xc0 == 0xc0 {
            let ptr = usize::from(be16(msg, pos)?) & 0x3fff;
            end.get_or_insert(pos + 2);
            jumps += 1;
            if jumps > 32 || ptr >= msg.len() {
                return None;
            }
            pos = ptr;
            continue;
        }
        if len & 0xc0 != 0 {
            return None;
        }
        let l = msg.get(pos + 1..pos + 1 + len)?;
        labels.push(
            l.iter()
                .map(|&c| if c.is_ascii_graphic() { c as char } else { '?' })
                .collect(),
        );
        pos += 1 + len;
        if labels.len() > 128 {
            return None;
        }
    }
    let name = if labels.is_empty() {
        ".".to_string()
    } else {
        labels.join(".")
    };
    Some((name, end.unwrap_or(pos)))
}

pub fn parse_dns(p: &[u8], tcp: bool) -> Option<Dns> {
    let msg = if tcp {
        let l = usize::from(be16(p, 0)?);
        let m = p.get(2..)?;
        if l < 12 {
            return None;
        }
        &m[..l.min(m.len())]
    } else {
        p
    };
    if msg.len() < 12 {
        return None;
    }
    let flags = be16(msg, 2)?;
    let qd = be16(msg, 4)?;
    let an = be16(msg, 6)?;
    let ns = be16(msg, 8)?;
    let ar = be16(msg, 10)?;
    let opcode = ((flags >> 11) & 0xf) as u8;
    if qd > 64 || an > 512 || ns > 512 || ar > 512 || opcode > 6 {
        return None;
    }
    let mut d = Dns {
        id: be16(msg, 0)?,
        response: flags & 0x8000 != 0,
        opcode,
        rcode: (flags & 0xf) as u8,
        ..Default::default()
    };
    let mut pos = 12;
    for _ in 0..qd {
        let (name, np) = dns_name(msg, pos)?;
        let t = be16(msg, np)?;
        be16(msg, np + 2)?;
        d.questions.push((name, t));
        pos = np + 4;
    }
    if qd == 0 && an == 0 && !d.response {
        return None;
    }
    // Answers only; authority/additional are skipped for brevity (still validated while walking).
    for _ in 0..an {
        let Some((name, np)) = dns_name(msg, pos) else {
            break;
        };
        let (Some(t), Some(rdlen)) = (be16(msg, np), be16(msg, np + 8)) else {
            break;
        };
        let rd_start = np + 10;
        let rd_end = rd_start + usize::from(rdlen);
        let Some(rd) = msg.get(rd_start..rd_end) else {
            break;
        };
        let value = match t {
            1 if rd.len() == 4 => Ipv4Addr::new(rd[0], rd[1], rd[2], rd[3]).to_string(),
            28 if rd.len() == 16 => {
                let a: [u8; 16] = rd.try_into().unwrap_or_default();
                Ipv6Addr::from(a).to_string()
            }
            2 | 5 | 12 => dns_name(msg, rd_start).map(|x| x.0).unwrap_or_default(),
            15 => dns_name(msg, rd_start + 2).map(|x| x.0).unwrap_or_default(),
            33 => dns_name(msg, rd_start + 6)
                .map(|x| format!("{}:{}", x.0, be16(msg, rd_start + 4).unwrap_or(0)))
                .unwrap_or_default(),
            16 => {
                let mut s = String::new();
                let mut i = 0;
                while i < rd.len() {
                    let l = rd[i] as usize;
                    let part = rd.get(i + 1..(i + 1 + l).min(rd.len())).unwrap_or(&[]);
                    s.push_str(&String::from_utf8_lossy(part));
                    i += 1 + l;
                }
                s.chars().take(200).collect()
            }
            _ => format!("{} bytes", rd.len()),
        };
        d.answers.push((name, t, value));
        pos = rd_end;
    }
    Some(d)
}

// ---------------------------------------------------------------- HTTP

const HTTP_METHODS: [&str; 9] = [
    "GET", "POST", "PUT", "DELETE", "HEAD", "OPTIONS", "PATCH", "CONNECT", "TRACE",
];

pub fn parse_http(p: &[u8]) -> Option<Http> {
    let head_end = p
        .windows(2)
        .position(|w| w == b"\r\n")
        .or_else(|| p.iter().position(|&c| c == b'\n'))?;
    let line = std::str::from_utf8(&p[..head_end]).ok()?;
    let mut h = Http::default();
    let mut parts = line.splitn(3, ' ');
    let a = parts.next()?;
    if a.starts_with("HTTP/1.") {
        h.version = a.to_string();
        h.status = parts.next()?.parse().ok();
        h.status?;
        h.reason = parts.next().map(str::to_string);
    } else if HTTP_METHODS.contains(&a) {
        h.method = Some(a.to_string());
        let uri = parts.next()?;
        let ver = parts.next()?;
        if !ver.starts_with("HTTP/1.") {
            return None;
        }
        h.uri = Some(uri.chars().take(512).collect());
        h.version = ver.to_string();
    } else {
        return None;
    }
    let rest = String::from_utf8_lossy(&p[head_end..]);
    for l in rest.lines().skip(1) {
        let l = l.trim_end_matches('\r');
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            let v = v.trim().to_string();
            match k.trim().to_ascii_lowercase().as_str() {
                "host" => h.host = Some(v),
                "user-agent" => h.user_agent = Some(v),
                "content-type" => h.content_type = Some(v),
                _ => {}
            }
        }
    }
    Some(h)
}

// ---------------------------------------------------------------- TLS

fn tls_version(v: u16) -> String {
    match v {
        0x0300 => "SSL 3.0".into(),
        0x0301 => "TLS 1.0".into(),
        0x0302 => "TLS 1.1".into(),
        0x0303 => "TLS 1.2".into(),
        0x0304 => "TLS 1.3".into(),
        v if v & 0x0f0f == 0x0a0a => "GREASE".into(),
        v => format!("0x{v:04x}"),
    }
}

pub fn parse_tls(p: &[u8]) -> Option<Tls> {
    let ct = *p.first()?;
    let ver = be16(p, 1)?;
    if !(20..=24).contains(&ct) || !(0x0300..=0x0304).contains(&ver) {
        return None;
    }
    let rec_len = usize::from(be16(p, 3)?);
    if rec_len == 0 || rec_len > 18432 {
        return None;
    }
    let mut t = Tls {
        record_version: tls_version(ver),
        ..Default::default()
    };
    t.kind = match ct {
        20 => "change_cipher_spec",
        21 => "alert",
        23 => "application_data",
        24 => "heartbeat",
        _ => "handshake",
    };
    if ct != 22 {
        return Some(t);
    }
    let body = &p[5..(5 + rec_len).min(p.len())];
    let ht = *body.first()?;
    match ht {
        1 => t.kind = "client_hello",
        2 => t.kind = "server_hello",
        11 => t.kind = "certificate",
        _ => return Some(t),
    }
    if ht == 11 {
        return Some(t);
    }
    // handshake header: type(1) len(3); body: version(2) random(32) sid(1+n)
    let h = body.get(4..)?;
    let mut legacy = be16(h, 0).map(tls_version);
    let mut i = 34;
    let sid_len = *h.get(i)? as usize;
    i += 1 + sid_len;
    if ht == 1 {
        let cs_len = usize::from(be16(h, i)?);
        t.cipher_suites = cs_len / 2;
        i += 2 + cs_len;
        let comp_len = *h.get(i)? as usize;
        i += 1 + comp_len;
    } else {
        i += 2 + 1; // cipher suite + compression
    }
    let ext_total = usize::from(be16(h, i).unwrap_or(0));
    i += 2;
    let ext_end = (i + ext_total).min(h.len());
    while i + 4 <= ext_end {
        let et = be16(h, i)?;
        let el = usize::from(be16(h, i + 2)?);
        let e = h.get(i + 4..(i + 4 + el).min(h.len()))?;
        match et {
            0 if ht == 1 => {
                // server_name list: len(2) [type(1) len(2) name]
                if e.len() >= 5 && e[2] == 0 {
                    let n = usize::from(be16(e, 3)?);
                    if let Some(name) = e.get(5..5 + n) {
                        t.sni = Some(String::from_utf8_lossy(name).into_owned());
                    }
                }
            }
            16 => {
                let mut j = 2;
                while j < e.len() {
                    let l = e[j] as usize;
                    if let Some(proto) = e.get(j + 1..j + 1 + l) {
                        t.alpn.push(String::from_utf8_lossy(proto).into_owned());
                    }
                    j += 1 + l;
                }
            }
            43 => {
                if ht == 1 {
                    let mut best = 0u16;
                    let mut j = 1;
                    while j + 1 < e.len() {
                        let v = u16::from_be_bytes([e[j], e[j + 1]]);
                        if v & 0x0f0f != 0x0a0a {
                            best = best.max(v);
                        }
                        j += 2;
                    }
                    if best != 0 {
                        legacy = Some(tls_version(best));
                    }
                } else if let Some(v) = be16(e, 0) {
                    legacy = Some(tls_version(v));
                }
            }
            _ => {}
        }
        i += 4 + el;
    }
    t.version = legacy;
    Some(t)
}

// ---------------------------------------------------------------- DHCP

pub fn parse_dhcp(p: &[u8]) -> Option<Dhcp> {
    if p.len() < 240 || be32(p, 236)? != 0x6382_5363 {
        return None;
    }
    let ip = |i: usize| Ipv4Addr::new(p[i], p[i + 1], p[i + 2], p[i + 3]);
    let mut d = Dhcp {
        op: p[0],
        xid: be32(p, 4)?,
        ciaddr: ip(12),
        yiaddr: ip(16),
        client_mac: p[28..34].try_into().ok()?,
        msg_type: None,
        server_id: None,
        requested_ip: None,
        hostname: None,
    };
    let mut i = 240;
    while i < p.len() {
        let code = p[i];
        if code == 255 {
            break;
        }
        if code == 0 {
            i += 1;
            continue;
        }
        let l = *p.get(i + 1)? as usize;
        let v = p.get(i + 2..i + 2 + l)?;
        match code {
            53 if l >= 1 => d.msg_type = Some(v[0]),
            54 if l == 4 => d.server_id = Some(Ipv4Addr::new(v[0], v[1], v[2], v[3])),
            50 if l == 4 => d.requested_ip = Some(Ipv4Addr::new(v[0], v[1], v[2], v[3])),
            12 => d.hostname = Some(String::from_utf8_lossy(v).into_owned()),
            _ => {}
        }
        i += 2 + l;
    }
    Some(d)
}

// ---------------------------------------------------------------- Modbus/TCP

pub fn parse_modbus(p: &[u8], from_server: bool) -> Option<Modbus> {
    // MBAP: transaction(2) protocol(2)=0 length(2) unit(1); PDU: function(1) ...
    if p.len() < 8 || be16(p, 2)? != 0 {
        return None;
    }
    let len = usize::from(be16(p, 4)?);
    if !(2..=254).contains(&len) {
        return None;
    }
    let function = p[7];
    if function == 0 {
        return None;
    }
    Some(Modbus {
        transaction: be16(p, 0)?,
        unit: p[6],
        function: function & 0x7f,
        exception: if function & 0x80 != 0 {
            p.get(8).copied()
        } else {
            None
        },
        response: from_server,
    })
}
