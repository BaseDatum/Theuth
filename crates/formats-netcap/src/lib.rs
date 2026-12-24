//! Network captures: pcap and pcapng (Wireshark/tcpdump). Decodes Ethernet/VLAN/IPv4/IPv6/ARP/TCP/UDP/ICMP with
//! `etherparse` and DNS, HTTP/1.x, TLS ClientHello/ServerHello (SNI, ALPN), DHCP and Modbus/TCP by hand; tracks
//! TCP/UDP flows; renders throughput, protocol share, conversation graphs and flow ladders; converts between pcap,
//! pcapng, CSV and JSONL; diffs captures; anonymises and trims copies.

pub mod analysis;
mod anon;
pub mod capture;
mod charts;
pub mod decode;
pub mod filter;
pub mod live;
mod ops;
pub mod pktap;
mod util;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Registry};
use serde_json::{json, Value};
use std::path::Path;

const OPS: &[Op] = &[
    Op::Inspect,
    Op::Query,
    Op::Render,
    Op::Convert,
    Op::Diff,
    Op::Edit,
];
const CONVERT_TO: &[&str] = &["csv", "jsonl", "pcap", "pcapng"];

static PCAP: FormatInfo = FormatInfo {
    id: "pcap",
    name: "pcap (libpcap / tcpdump capture)",
    family: "network",
    extensions: &["pcap", "cap", "dmp"],
    used_for: "Packet captures from tcpdump/Wireshark: protocol hierarchy, hosts, flows, DNS/TLS/HTTP names, throughput charts, filtering, anonymisation",
    ops: OPS,
    convert_to: CONVERT_TO,
};

static PCAPNG: FormatInfo = FormatInfo {
    id: "pcapng",
    name: "pcapng (pcap next generation capture)",
    family: "network",
    extensions: &["pcapng", "ntar"],
    used_for: "Multi-interface packet captures with comments (Wireshark default): interfaces, protocol hierarchy, flows, DNS/TLS/HTTP names, charts, filtering, anonymisation",
    ops: OPS,
    convert_to: CONVERT_TO,
};

/// pcap or pcapng; either reads both containers (sniffed from the magic), so a misnamed file still works.
pub struct NetCapture {
    info: &'static FormatInfo,
    kind: capture::Kind,
}

impl NetCapture {
    pub fn pcap() -> Self {
        NetCapture {
            info: &PCAP,
            kind: capture::Kind::Pcap,
        }
    }
    pub fn pcapng() -> Self {
        NetCapture {
            info: &PCAPNG,
            kind: capture::Kind::PcapNg,
        }
    }
}

/// Register pcap and pcapng.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(NetCapture::pcap()));
    reg.add(Box::new(NetCapture::pcapng()));
}

fn schema(props: serde_json::Map<String, Value>, required: &[&str]) -> Value {
    json!({"type": "object", "properties": Value::Object(props), "required": required, "additionalProperties": true})
}

fn with_filter(extra: Value) -> serde_json::Map<String, Value> {
    let mut m = filter::schema_props();
    if let Value::Object(e) = extra {
        m.extend(e);
    }
    m
}

impl Format for NetCapture {
    fn info(&self) -> &'static FormatInfo {
        self.info
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        match capture::sniff_kind(head) {
            Some(k) if k == self.kind => 100,
            Some(_) => 60,
            None => 0,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => schema(
                with_filter(json!({
                    "top": {"type": "integer", "default": 10, "description": "How many top talkers, conversations, flows and services to list."}
                })),
                &[],
            ),
            Op::Query => schema(
                with_filter(json!({
                    "mode": {"type": "string", "enum": ops::QUERY_MODES, "default": "packets",
                             "description": "packets: one row per matching packet (no, time, src, dst, proto, ports, TCP flags, info). flows: TCP/UDP 5-tuple flows with at least one matching packet (ids match render.flow; bytes per direction, state, retransmissions). conversations: IP pairs. dns / http / tls / dhcp / modbus: decoded application messages. stats: packets and bytes grouped by `group_by`."},
                    "group_by": {"oneOf": [{"type": "string"}, {"type": "array", "items": {"type": "string", "enum": ops::STATS_FIELDS}}],
                                 "description": format!("stats mode: field(s) to group by (comma list or array): {}. time_bucket uses `interval`.", ops::STATS_FIELDS.join(", "))},
                    "interval": {"type": "number", "default": 1.0, "description": "stats mode: seconds per time_bucket."},
                    "sort": {"type": "string", "enum": ["bytes", "packets", "start", "duration", "retransmissions"], "default": "bytes", "description": "flows mode: sort order."},
                    "limit": {"type": "integer", "description": "packets mode: stop collecting after this many rows (the CSV holds at most 1,000,000)."},
                    "all_records": {"type": "boolean", "default": false, "description": "tls mode: include application_data and change_cipher_spec records, not just handshakes."}
                })),
                &[],
            ),
            Op::Render => schema(
                with_filter(json!({
                    "kind": {"type": "string", "enum": ["overview", "throughput", "protocols", "conversations", "flow"], "default": "overview",
                             "description": "overview = throughput + protocols + conversations. throughput: stacked bit/s by traffic category over time. protocols: category share bar and protocol packet counts. conversations: hosts as nodes, edges sized by bytes. flow: TCP/UDP ladder diagram of one flow (needs `flow`)."},
                    "flow": {"oneOf": [{"type": "integer"}, {"type": "string"}], "description": "Flow id (from inspect top_flows or query mode=flows) or \"tcp 10.0.0.1:51234 > 10.0.0.2:443\". Implies kind=flow."},
                    "max_packets": {"type": "integer", "default": 80, "description": "flow kind: packets drawn."},
                    "top": {"type": "integer", "default": 20, "description": "conversations kind: top N conversations by bytes."},
                    "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels."}
                })),
                &[],
            ),
            Op::Convert => schema(
                with_filter(json!({
                    "what": {"type": "string", "enum": ["packets", "flows"], "default": "packets", "description": "csv/jsonl: one record per packet or per flow."}
                })),
                &[],
            ),
            Op::Diff => schema(
                with_filter(json!({
                    "top": {"type": "integer", "default": 50, "description": "Max items listed per added/removed/changed list."},
                    "width": {"type": "integer", "default": 1600, "description": "PNG width of the before/after throughput charts."}
                })),
                &[],
            ),
            Op::Edit => schema(
                with_filter(json!({
                    "anonymize": {"type": "boolean", "default": false, "description": "Remap IPs (IPv4 → 10.0.x.y, IPv6 → fd00::n) and unicast MACs (→ 02:00:00:xx:xx:xx) consistently, fix checksums, drop comments and interface names, and keep 0 payload bytes unless payload_bytes is set."},
                    "payload_bytes": {"type": "integer", "description": "Keep at most this many transport payload bytes per packet (headers are kept; the on-wire length is preserved)."},
                    "format": {"type": "string", "enum": ["pcap", "pcapng"], "description": "Output container (default: same as input)."},
                    "out": {"type": "string", "description": "Output path (default <stem>.edited.<ext> next to the input)."},
                    "in_place": {"type": "boolean", "default": false, "description": "Overwrite the input instead of writing a copy."}
                })),
                &[],
            ),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let mut r = ops::inspect(ctx, path, args)?;
        r.summary["format"] = json!(self.info.id);
        Ok(r)
    }
    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        ops::query(ctx, path, args)
    }
    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        ops::render(ctx, path, args)
    }
    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        ops::convert(ctx, path, &to.to_ascii_lowercase(), args)
    }
    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        ops::diff(ctx, a, b, args)
    }
    fn edit(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        ops::edit(ctx, path, args)
    }
}
