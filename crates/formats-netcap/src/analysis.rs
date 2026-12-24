//! One-pass aggregation over decoded packets: counts, protocol hierarchy, hosts, conversations, TCP/UDP flows,
//! application names, anomalies and a throughput series.

use crate::capture::Frame;
use crate::decode::{App, Decoded, ACK, FIN, L4, RST, SYN};
use crate::util::{human_bytes, iso_time};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::IpAddr;
use std::time::Duration;

/// Throughput categories (stack order in charts, bottom first).
pub const CATS: [&str; 10] = [
    "TLS",
    "HTTP",
    "DNS",
    "DHCP",
    "Modbus",
    "TCP other",
    "UDP other",
    "ICMP",
    "ARP",
    "Other",
];
pub const NCAT: usize = CATS.len();

pub fn category(d: &Decoded) -> usize {
    match &d.app {
        Some(App::Tls(_)) => 0,
        Some(App::Http(_)) => 1,
        Some(App::Dns(_)) => 2,
        Some(App::Dhcp(_)) => 3,
        Some(App::Modbus(_)) => 4,
        None => match d.l4 {
            L4::Tcp { .. } => 5,
            L4::Udp { .. } => 6,
            L4::Icmp { .. } => 7,
            _ if d.arp.is_some() || d.has("arp") => 8,
            _ => 9,
        },
    }
}

/// Bytes per time bucket and category, with buckets coarsened as the capture grows.
#[derive(Debug, Clone)]
pub struct Series {
    pub res: f64,
    pub buckets: HashMap<i64, [u64; NCAT]>,
}

impl Default for Series {
    fn default() -> Self {
        Series {
            res: 1e-4,
            buckets: HashMap::new(),
        }
    }
}

impl Series {
    pub fn add(&mut self, rel: f64, cat: usize, bytes: u64) {
        let k = (rel / self.res).floor() as i64;
        self.buckets.entry(k).or_insert([0; NCAT])[cat] += bytes;
        if self.buckets.len() > 40_000 {
            self.res *= 2.0;
            let old = std::mem::take(&mut self.buckets);
            for (k, v) in old {
                let e = self.buckets.entry(k.div_euclid(2)).or_insert([0; NCAT]);
                for i in 0..NCAT {
                    e[i] += v[i];
                }
            }
        }
    }

    /// Re-bin into bins of `bw` seconds covering [0, span]; values are bytes per bin.
    pub fn bins(&self, bw: f64, span: f64) -> Vec<[u64; NCAT]> {
        let n = ((span / bw).ceil() as usize).max(1);
        let mut out = vec![[0u64; NCAT]; n];
        for (k, v) in &self.buckets {
            let t = (*k as f64 + 0.5) * self.res;
            let i = ((t / bw).floor().max(0.0) as usize).min(n - 1);
            for c in 0..NCAT {
                out[i][c] += v[c];
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FlowKey {
    pub proto: u8,
    pub a: (IpAddr, u16),
    pub b: (IpAddr, u16),
}

impl FlowKey {
    fn canonical(proto: u8, s: (IpAddr, u16), d: (IpAddr, u16)) -> FlowKey {
        if s <= d {
            FlowKey { proto, a: s, b: d }
        } else {
            FlowKey { proto, a: d, b: s }
        }
    }
}

pub fn endpoint(ip: &IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V4(a) => format!("{a}:{port}"),
        IpAddr::V6(a) => format!("[{a}]:{port}"),
    }
}

pub fn proto_name(p: u8) -> &'static str {
    match p {
        6 => "tcp",
        17 => "udp",
        _ => "ip",
    }
}

#[derive(Debug, Clone)]
pub struct Flow {
    pub id: usize,
    pub proto: u8,
    pub client: (IpAddr, u16),
    pub server: (IpAddr, u16),
    pub pkts: [u64; 2],
    pub bytes: [u64; 2],
    pub payload: [u64; 2],
    pub first: Duration,
    pub last: Duration,
    pub syn: u32,
    pub synack: u32,
    pub fin: u32,
    pub rst: u32,
    pub retrans: u32,
    max_end: [Option<u32>; 2],
    pub app: Option<&'static str>,
    pub detail: Option<String>,
    /// Owning process id when attributed by capture (PKTAP / helper / socket join).
    pub pid: Option<u32>,
    /// Owning process command name when attributed by capture.
    pub process: Option<String>,
}

impl Flow {
    pub fn key_string(&self) -> String {
        format!(
            "{} {} > {}",
            proto_name(self.proto),
            endpoint(&self.client.0, self.client.1),
            endpoint(&self.server.0, self.server.1)
        )
    }
    pub fn duration(&self) -> f64 {
        self.last.saturating_sub(self.first).as_secs_f64()
    }
    pub fn state(&self) -> &'static str {
        if self.proto != 6 {
            return "-";
        }
        if self.rst > 0 {
            "reset"
        } else if self.fin >= 2 {
            "closed"
        } else if self.syn > 0 && self.synack > 0 {
            if self.fin > 0 {
                "half-closed"
            } else {
                "established"
            }
        } else if self.syn > 0 {
            "syn-only"
        } else {
            "mid-stream"
        }
    }
    pub fn total_bytes(&self) -> u64 {
        self.bytes[0] + self.bytes[1]
    }
    pub const HEADERS: [&'static str; 18] = [
        "id",
        "proto",
        "client",
        "server",
        "app",
        "detail",
        "state",
        "start",
        "duration_s",
        "packets",
        "bytes",
        "pkts_c2s",
        "pkts_s2c",
        "bytes_c2s",
        "bytes_s2c",
        "payload_c2s",
        "payload_s2c",
        "retransmissions",
    ];
    pub fn row(&self, origin: Duration) -> Vec<String> {
        vec![
            self.id.to_string(),
            proto_name(self.proto).into(),
            endpoint(&self.client.0, self.client.1),
            endpoint(&self.server.0, self.server.1),
            self.app.unwrap_or("").into(),
            self.detail.clone().unwrap_or_default(),
            self.state().into(),
            format!("{:.6}", self.first.as_secs_f64() - origin.as_secs_f64()),
            format!("{:.6}", self.duration()),
            (self.pkts[0] + self.pkts[1]).to_string(),
            self.total_bytes().to_string(),
            self.pkts[0].to_string(),
            self.pkts[1].to_string(),
            self.bytes[0].to_string(),
            self.bytes[1].to_string(),
            self.payload[0].to_string(),
            self.payload[1].to_string(),
            self.retrans.to_string(),
        ]
    }
    pub fn to_json(&self, origin: Duration) -> Value {
        json!({
            "id": self.id,
            "flow": self.key_string(),
            "app": self.app,
            "detail": self.detail,
            "state": self.state(),
            "start_s": (self.first.as_secs_f64() - origin.as_secs_f64() ) ,
            "duration_s": self.duration(),
            "packets": self.pkts[0] + self.pkts[1],
            "bytes": self.total_bytes(),
            "bytes_c2s": self.bytes[0],
            "bytes_s2c": self.bytes[1],
            "retransmissions": self.retrans,
        })
    }
}

#[derive(Debug, Default, Clone)]
pub struct HostStat {
    pub tx_pkts: u64,
    pub tx_bytes: u64,
    pub rx_pkts: u64,
    pub rx_bytes: u64,
}

#[derive(Debug, Default, Clone)]
pub struct Conv {
    pub pkts: u64,
    pub bytes_ab: u64,
    pub bytes_ba: u64,
    pub first: Option<Duration>,
    pub last: Duration,
}

#[derive(Debug, Default, Clone)]
pub struct DnsName {
    pub queries: u64,
    pub responses: u64,
    pub types: BTreeSet<String>,
    pub answers: BTreeSet<String>,
    pub rcodes: BTreeSet<&'static str>,
}

#[derive(Debug, Default, Clone)]
pub struct DhcpClient {
    pub hostname: Option<String>,
    pub messages: Vec<&'static str>,
    pub assigned: Option<String>,
    pub server: Option<String>,
}

/// Flows beyond this many are counted but not tracked individually.
const MAX_FLOWS: usize = 500_000;

#[derive(Debug, Default)]
pub struct Analysis {
    pub packets: u64,
    pub bytes: u64,
    pub captured_bytes: u64,
    pub first_ts: Option<Duration>,
    pub min_ts: Option<Duration>,
    pub max_ts: Option<Duration>,
    last_ts: Option<Duration>,
    pub out_of_order: u64,
    pub truncated: u64,
    pub malformed: u64,
    pub malformed_examples: Vec<(u64, String)>,
    pub ipv4_checksum_bad: u64,
    pub l4_checksum_bad: u64,
    pub fragments: u64,
    pub hier: BTreeMap<String, (u64, u64)>,
    pub hosts: HashMap<IpAddr, HostStat>,
    pub convs: HashMap<(IpAddr, IpAddr), Conv>,
    pub flows: HashMap<FlowKey, Flow>,
    pub flows_untracked: u64,
    pub dns: BTreeMap<String, DnsName>,
    pub sni: BTreeMap<String, u64>,
    pub alpn: BTreeMap<String, u64>,
    pub tls_versions: BTreeMap<String, u64>,
    pub http_hosts: BTreeMap<String, u64>,
    pub http_methods: BTreeMap<String, u64>,
    pub http_status: BTreeMap<u16, u64>,
    pub dhcp: BTreeMap<String, DhcpClient>,
    pub modbus_fc: BTreeMap<u8, u64>,
    pub modbus_exceptions: u64,
    pub modbus_units: BTreeSet<u8>,
    pub macs: HashSet<[u8; 6]>,
    pub vlans: BTreeMap<u16, u64>,
    pub iface_pkts: BTreeMap<u32, (u64, u64)>,
    pub comments: Vec<(u64, String)>,
    pub series: Series,
    pub cat_bytes: [u64; NCAT],
    pub cat_pkts: [u64; NCAT],
    pub tcp_resets: u64,
    pub tcp_syns: u64,
    pub retransmissions: u64,
}

impl Analysis {
    /// Origin for relative times: the earliest timestamp (or the first packet's while streaming).
    pub fn origin(&self) -> Duration {
        self.min_ts.or(self.first_ts).unwrap_or_default()
    }
    pub fn span(&self) -> f64 {
        match (self.min_ts, self.max_ts) {
            (Some(a), Some(b)) => b.saturating_sub(a).as_secs_f64(),
            _ => 0.0,
        }
    }

    pub fn add(&mut self, fr: &Frame, d: &Decoded) {
        let len = u64::from(fr.orig_len);
        self.packets += 1;
        self.bytes += len;
        self.captured_bytes += fr.data.len() as u64;
        let first = *self.first_ts.get_or_insert(fr.ts);
        if let Some(l) = self.last_ts {
            if fr.ts < l {
                self.out_of_order += 1;
            }
        }
        self.last_ts = Some(fr.ts);
        self.min_ts = Some(self.min_ts.map_or(fr.ts, |m| m.min(fr.ts)));
        self.max_ts = Some(self.max_ts.map_or(fr.ts, |m| m.max(fr.ts)));
        if (fr.data.len() as u64) < len {
            self.truncated += 1;
        }
        if let Some(m) = &d.malformed {
            if (fr.data.len() as u64) >= len {
                self.malformed += 1;
                if self.malformed_examples.len() < 10 {
                    self.malformed_examples.push((fr.index, m.clone()));
                }
            }
        }
        if d.ipv4_checksum_bad {
            self.ipv4_checksum_bad += 1;
        }
        if d.l4_checksum_bad {
            self.l4_checksum_bad += 1;
        }
        if d.fragment {
            self.fragments += 1;
        }
        let e = self.iface_pkts.entry(fr.iface).or_default();
        e.0 += 1;
        e.1 += len;
        for c in &fr.comments {
            if self.comments.len() < 100 {
                self.comments.push((fr.index, c.clone()));
            }
        }
        let mut path = String::new();
        for p in &d.stack {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(p);
            let e = self.hier.entry(path.clone()).or_default();
            e.0 += 1;
            e.1 += len;
        }
        if let Some(m) = d.src_mac {
            self.macs.insert(m);
        }
        if let Some(v) = d.vlan {
            *self.vlans.entry(v).or_default() += 1;
        }
        let cat = category(d);
        self.cat_bytes[cat] += len;
        self.cat_pkts[cat] += 1;
        let rel = fr.ts.as_secs_f64() - first.as_secs_f64();
        self.series.add(rel, cat, len);

        if let (Some(s), Some(t)) = (d.src, d.dst) {
            let h = self.hosts.entry(s).or_default();
            h.tx_pkts += 1;
            h.tx_bytes += len;
            let h = self.hosts.entry(t).or_default();
            h.rx_pkts += 1;
            h.rx_bytes += len;
            let (k, ab) = if s <= t {
                ((s, t), true)
            } else {
                ((t, s), false)
            };
            let c = self.convs.entry(k).or_default();
            c.pkts += 1;
            if ab {
                c.bytes_ab += len;
            } else {
                c.bytes_ba += len;
            }
            c.first.get_or_insert(fr.ts);
            c.last = c.last.max(fr.ts);
        }
        self.add_flow(fr, d, len);
        self.add_app(d);
    }

    fn add_flow(&mut self, fr: &Frame, d: &Decoded, len: u64) {
        let Some(key) = flow_key(d) else { return };
        let (Some(src), Some(dst)) = (d.src, d.dst) else {
            return;
        };
        let (sp, dp) = (d.sport().unwrap_or(0), d.dport().unwrap_or(0));
        let flags = d.tcp_flags().unwrap_or(0);
        if flags & SYN != 0 && flags & ACK == 0 {
            self.tcp_syns += 1;
        }
        if flags & RST != 0 {
            self.tcp_resets += 1;
        }
        let next_id = self.flows.len() + 1;
        if !self.flows.contains_key(&key) && self.flows.len() >= MAX_FLOWS {
            self.flows_untracked += 1;
            return;
        }
        let f = self.flows.entry(key).or_insert_with(|| {
            // Initiator: the SYN sender; else the side with the higher (ephemeral) port.
            let src_is_client = if key.proto == 6 && flags & SYN != 0 {
                flags & ACK == 0
            } else {
                !(sp < dp && sp < 49152 && dp >= 1024) && !(sp < 1024 && dp >= 1024)
            };
            let (client, server) = if src_is_client {
                ((src, sp), (dst, dp))
            } else {
                ((dst, dp), (src, sp))
            };
            Flow {
                id: next_id,
                proto: key.proto,
                client,
                server,
                pkts: [0; 2],
                bytes: [0; 2],
                payload: [0; 2],
                first: fr.ts,
                last: fr.ts,
                syn: 0,
                synack: 0,
                fin: 0,
                rst: 0,
                retrans: 0,
                max_end: [None; 2],
                app: None,
                detail: None,
                pid: None,
                process: None,
            }
        });
        if f.pid.is_none() && d.pid.is_some() {
            f.pid = d.pid;
        }
        if f.process.is_none() && d.comm.is_some() {
            f.process = d.comm.clone();
        }
        let dir = if (src, sp) == f.client { 0 } else { 1 };
        f.pkts[dir] += 1;
        f.bytes[dir] += len;
        f.payload[dir] += d.payload_len as u64;
        f.first = f.first.min(fr.ts);
        f.last = f.last.max(fr.ts);
        if let L4::Tcp { seq, flags, .. } = d.l4 {
            if flags & SYN != 0 {
                if flags & ACK != 0 {
                    f.synack += 1;
                } else {
                    f.syn += 1;
                }
            }
            if flags & FIN != 0 {
                f.fin += 1;
            }
            if flags & RST != 0 {
                f.rst += 1;
            }
            let seg = d.payload_len as u32 + u32::from(flags & (SYN | FIN) != 0);
            if seg > 0 {
                let end = seq.wrapping_add(seg);
                match f.max_end[dir] {
                    Some(me) if (me.wrapping_sub(end) as i32) >= 0 && flags & SYN == 0 => {
                        // Seen this sequence range already. One-byte keepalives just below the edge are not counted.
                        let keepalive = d.payload_len <= 1 && seq.wrapping_add(1) == me;
                        if !keepalive {
                            f.retrans += 1;
                            self.retransmissions += 1;
                        }
                    }
                    Some(me) if (end.wrapping_sub(me) as i32) > 0 => f.max_end[dir] = Some(end),
                    None => f.max_end[dir] = Some(end),
                    _ => {}
                }
            }
        }
        if f.app.is_none() || f.detail.is_none() {
            if let Some(app) = &d.app {
                let (name, detail) = match app {
                    App::Tls(t) => ("tls", t.sni.clone()),
                    App::Http(h) => ("http", h.host.clone()),
                    App::Dns(x) => ("dns", x.questions.first().map(|q| q.0.clone())),
                    App::Dhcp(_) => ("dhcp", None),
                    App::Modbus(m) => ("modbus", Some(format!("unit {}", m.unit))),
                };
                f.app.get_or_insert(name);
                if f.detail.is_none() {
                    f.detail = detail;
                }
            }
        }
    }

    fn add_app(&mut self, d: &Decoded) {
        match &d.app {
            Some(App::Dns(x)) => {
                for (n, t) in &x.questions {
                    let e = self.dns.entry(n.to_ascii_lowercase()).or_default();
                    if x.response {
                        e.responses += 1;
                        e.rcodes.insert(crate::decode::rcode_name(x.rcode));
                    } else {
                        e.queries += 1;
                    }
                    e.types.insert(crate::decode::rr_type(*t));
                }
                if x.response {
                    for (n, t, v) in &x.answers {
                        if self.dns.len() > 20_000 {
                            break;
                        }
                        let e = self.dns.entry(n.to_ascii_lowercase()).or_default();
                        if e.answers.len() < 8 {
                            e.answers
                                .insert(format!("{} {v}", crate::decode::rr_type(*t)));
                        }
                    }
                }
            }
            Some(App::Tls(t)) => {
                if let Some(s) = &t.sni {
                    *self.sni.entry(s.to_ascii_lowercase()).or_default() += 1;
                }
                for a in &t.alpn {
                    *self.alpn.entry(a.clone()).or_default() += 1;
                }
                if let (Some(v), "server_hello") = (&t.version, t.kind) {
                    *self.tls_versions.entry(v.clone()).or_default() += 1;
                }
            }
            Some(App::Http(h)) => {
                if let Some(m) = &h.method {
                    *self.http_methods.entry(m.clone()).or_default() += 1;
                    if let Some(host) = &h.host {
                        *self
                            .http_hosts
                            .entry(host.to_ascii_lowercase())
                            .or_default() += 1;
                    }
                }
                if let Some(s) = h.status {
                    *self.http_status.entry(s).or_default() += 1;
                }
            }
            Some(App::Dhcp(x)) => {
                let c = self
                    .dhcp
                    .entry(crate::decode::mac_str(&x.client_mac))
                    .or_default();
                if let Some(h) = &x.hostname {
                    c.hostname = Some(h.clone());
                }
                if c.messages.len() < 16 {
                    c.messages.push(crate::decode::dhcp_type(x.msg_type));
                }
                if !x.yiaddr.is_unspecified() {
                    c.assigned = Some(x.yiaddr.to_string());
                }
                if let Some(s) = x.server_id {
                    c.server = Some(s.to_string());
                }
            }
            Some(App::Modbus(m)) => {
                *self.modbus_fc.entry(m.function).or_default() += 1;
                if m.exception.is_some() {
                    self.modbus_exceptions += 1;
                }
                self.modbus_units.insert(m.unit);
            }
            None => {}
        }
    }

    pub fn sorted_flows(&self) -> Vec<&Flow> {
        let mut v: Vec<&Flow> = self.flows.values().collect();
        v.sort_by_key(|f| f.id);
        v
    }

    /// Protocol hierarchy as a nested tree.
    pub fn hierarchy_json(&self) -> Value {
        fn build(h: &BTreeMap<String, (u64, u64)>, prefix: &str, total: u64) -> Vec<Value> {
            let depth = if prefix.is_empty() {
                0
            } else {
                prefix.matches('/').count() + 1
            };
            let mut v: Vec<(u64, Value)> = h
                .iter()
                .filter(|(k, _)| {
                    k.matches('/').count() == depth
                        && (prefix.is_empty() || k.starts_with(&format!("{prefix}/")))
                })
                .map(|(k, (p, b))| {
                    let name = k.rsplit('/').next().unwrap_or(k);
                    let mut o = json!({
                        "protocol": name,
                        "packets": p,
                        "bytes": b,
                        "pct_packets": (*p as f64 * 1000.0 / total.max(1) as f64).round() / 10.0,
                    });
                    let kids = build(h, k, total);
                    if !kids.is_empty() {
                        o["children"] = Value::Array(kids);
                    }
                    (*p, o)
                })
                .collect();
            v.sort_by_key(|x| std::cmp::Reverse(x.0));
            v.into_iter().map(|x| x.1).collect()
        }
        Value::Array(build(&self.hier, "", self.packets))
    }

    pub fn top_talkers(&self, n: usize) -> Vec<Value> {
        let mut v: Vec<(&IpAddr, &HostStat)> = self.hosts.iter().collect();
        v.sort_by(|a, b| {
            (b.1.tx_bytes + b.1.rx_bytes)
                .cmp(&(a.1.tx_bytes + a.1.rx_bytes))
                .then(a.0.cmp(b.0))
        });
        v.into_iter()
            .take(n)
            .map(|(ip, h)| {
                json!({"host": ip.to_string(), "bytes": h.tx_bytes + h.rx_bytes, "tx_bytes": h.tx_bytes, "rx_bytes": h.rx_bytes, "packets": h.tx_pkts + h.rx_pkts})
            })
            .collect()
    }

    pub fn top_convs(&self, n: usize) -> Vec<((IpAddr, IpAddr), Conv)> {
        let mut v: Vec<(&(IpAddr, IpAddr), &Conv)> = self.convs.iter().collect();
        v.sort_by(|a, b| {
            (b.1.bytes_ab + b.1.bytes_ba)
                .cmp(&(a.1.bytes_ab + a.1.bytes_ba))
                .then(a.0.cmp(b.0))
        });
        v.into_iter()
            .take(n)
            .map(|(k, c)| (*k, c.clone()))
            .collect()
    }

    /// Server-side ports: "tcp/443" → (flows, bytes).
    pub fn service_ports(&self) -> BTreeMap<String, (u64, u64)> {
        let mut m: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        for f in self.flows.values() {
            let e = m
                .entry(format!("{}/{}", proto_name(f.proto), f.server.1))
                .or_default();
            e.0 += 1;
            e.1 += f.total_bytes();
        }
        m
    }

    pub fn summary_json(&self, top: usize) -> Value {
        let span = self.span();
        let origin = self.origin();
        let convs: Vec<Value> = self
            .top_convs(top)
            .into_iter()
            .map(|((a, b), c)| {
                json!({"a": a.to_string(), "b": b.to_string(), "packets": c.pkts, "bytes": c.bytes_ab + c.bytes_ba, "bytes_a_to_b": c.bytes_ab, "bytes_b_to_a": c.bytes_ba,
                       "duration_s": c.first.map(|f| c.last.saturating_sub(f).as_secs_f64()).unwrap_or(0.0)})
            })
            .collect();
        let mut flows: Vec<&Flow> = self.flows.values().collect();
        flows.sort_by(|a, b| b.total_bytes().cmp(&a.total_bytes()).then(a.id.cmp(&b.id)));
        let top_flows: Vec<Value> = flows.iter().take(top).map(|f| f.to_json(origin)).collect();
        let mut dns: Vec<(&String, &DnsName)> = self.dns.iter().collect();
        dns.sort_by(|a, b| {
            (b.1.queries + b.1.responses)
                .cmp(&(a.1.queries + a.1.responses))
                .then(a.0.cmp(b.0))
        });
        let dns_total = dns.len();
        let dns_json: Vec<Value> = dns
            .into_iter()
            .take(50)
            .map(|(n, d)| {
                let mut o = json!({"name": n, "queries": d.queries, "responses": d.responses, "types": d.types});
                if !d.answers.is_empty() {
                    o["answers"] = json!(d.answers);
                }
                if d.rcodes.iter().any(|r| *r != "NOERROR") {
                    o["rcodes"] = json!(d.rcodes);
                }
                o
            })
            .collect();
        let cat: Vec<Value> = CATS
            .iter()
            .enumerate()
            .filter(|(i, _)| self.cat_pkts[*i] > 0)
            .map(|(i, c)| json!({"category": c, "packets": self.cat_pkts[i], "bytes": self.cat_bytes[i]}))
            .collect();
        let mut ports: Vec<(String, (u64, u64))> = self.service_ports().into_iter().collect();
        ports.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then(a.0.cmp(&b.0)));
        let ports: Vec<Value> = ports
            .into_iter()
            .take(top)
            .map(|(p, (f, b))| json!({"service": p, "flows": f, "bytes": b}))
            .collect();
        let mut o = json!({
            "packets": self.packets,
            "bytes": self.bytes,
            "bytes_human": human_bytes(self.bytes),
            "captured_bytes": self.captured_bytes,
            "time": {
                "first": self.min_ts.map(iso_time),
                "last": self.max_ts.map(iso_time),
                "duration_s": span,
                "avg_packet_rate_pps": if span > 0.0 { (self.packets as f64 / span * 10.0).round() / 10.0 } else { 0.0 },
                "avg_bit_rate": if span > 0.0 { crate::util::human_rate(self.bytes as f64 * 8.0 / span) } else { "-".into() },
            },
            "avg_packet_bytes": self.bytes.checked_div(self.packets).unwrap_or(0),
            "protocol_hierarchy": self.hierarchy_json(),
            "traffic_by_category": cat,
            "hosts": self.hosts.len(),
            "mac_addresses": self.macs.len(),
            "top_talkers": self.top_talkers(top),
            "conversations": self.convs.len(),
            "top_conversations": convs,
            "flows": self.flows.len(),
            "top_flows": top_flows,
            "top_services": ports,
            "dns_names_total": dns_total,
            "dns_names": dns_json,
            "tls_sni": self.sni,
            "anomalies": self.anomalies_json(),
        });
        let m = o.as_object_mut().expect("object");
        if !self.alpn.is_empty() {
            m.insert("tls_alpn".into(), json!(self.alpn));
        }
        if !self.tls_versions.is_empty() {
            m.insert("tls_versions_negotiated".into(), json!(self.tls_versions));
        }
        if !self.http_hosts.is_empty() || !self.http_methods.is_empty() {
            m.insert(
                "http".into(),
                json!({"hosts": self.http_hosts, "methods": self.http_methods,
                        "status_codes": self.http_status.iter().map(|(k, v)| (k.to_string(), *v)).collect::<BTreeMap<_, _>>()}),
            );
        }
        if !self.dhcp.is_empty() {
            let v: Vec<Value> = self
                .dhcp
                .iter()
                .map(|(mac, c)| json!({"client_mac": mac, "hostname": c.hostname, "messages": c.messages, "assigned_ip": c.assigned, "server": c.server}))
                .collect();
            m.insert("dhcp_clients".into(), Value::Array(v));
        }
        if !self.modbus_fc.is_empty() {
            let fc: Vec<Value> = self
                .modbus_fc
                .iter()
                .map(|(f, n)| json!({"function": f, "name": crate::decode::modbus_fc_name(*f), "count": n}))
                .collect();
            m.insert("modbus".into(), json!({"function_codes": fc, "exceptions": self.modbus_exceptions, "units": self.modbus_units}));
        }
        if !self.vlans.is_empty() {
            m.insert(
                "vlans".into(),
                json!(self
                    .vlans
                    .iter()
                    .map(|(k, v)| (k.to_string(), *v))
                    .collect::<BTreeMap<_, _>>()),
            );
        }
        if !self.comments.is_empty() {
            let v: Vec<Value> = self
                .comments
                .iter()
                .map(|(i, c)| json!({"packet": i, "comment": c}))
                .collect();
            m.insert("packet_comments".into(), Value::Array(v));
        }
        o
    }

    pub fn anomalies_json(&self) -> Value {
        let mut o = serde_json::Map::new();
        let mut put = |k: &str, v: u64| {
            if v > 0 {
                o.insert(k.into(), json!(v));
            }
        };
        put("truncated_packets", self.truncated);
        put("malformed_packets", self.malformed);
        put("ipv4_header_checksum_errors", self.ipv4_checksum_bad);
        put("tcp_udp_checksum_mismatches", self.l4_checksum_bad);
        put("out_of_order_timestamps", self.out_of_order);
        put("ip_fragments", self.fragments);
        put("tcp_retransmissions", self.retransmissions);
        put("tcp_resets", self.tcp_resets);
        put("flows_untracked", self.flows_untracked);
        if self.l4_checksum_bad > 0 {
            o.insert(
                "note".into(),
                json!("TCP/UDP checksum mismatches on packets sent by the capturing host are usually checksum offload, not corruption"),
            );
        }
        if !self.malformed_examples.is_empty() {
            let v: Vec<Value> = self
                .malformed_examples
                .iter()
                .map(|(i, m)| json!({"packet": i, "error": m}))
                .collect();
            o.insert("malformed_examples".into(), Value::Array(v));
        }
        Value::Object(o)
    }
}

pub fn flow_key(d: &Decoded) -> Option<FlowKey> {
    let (s, t) = (d.src?, d.dst?);
    match d.l4 {
        L4::Tcp { sport, dport, .. } => Some(FlowKey::canonical(6, (s, sport), (t, dport))),
        L4::Udp { sport, dport } => Some(FlowKey::canonical(17, (s, sport), (t, dport))),
        _ => None,
    }
}
