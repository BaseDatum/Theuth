//! `net_flows` (lane `live`): grouped flows and time series of a live or saved capture.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use formats_netcap::analysis::{Analysis, Flow, NCAT, category, proto_name};
use formats_netcap::capture::read_capture;
use formats_netcap::decode::decode;
use formats_netcap::filter::{Dir, Expr, PktView, Pred, TimeSpec, parse_text};
use formats_netcap::live::LiveBucket;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::NetmonCtx;
use crate::cards;
use crate::enrich::Enrich;
use crate::types::{AddrScope, Enrichment, Proto, SocketRow, SourceReport};

const SUPPORTED_GROUP_FIELDS: [&str; 8] = [
    "process", "host", "domain", "country", "asn", "service", "proto", "port",
];
const SUPPORTED_METRICS: [&str; 5] = ["bytes", "packets", "flows", "duration", "retrans"];

/// `net_flows` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetFlowsArgs {
    /// `live`, a capture id, or an artifact id / absolute path of a pcap or pcapng file.
    pub source: String,
    /// Display filter (the file_query filter language), e.g. `dns || tls.sni ~ "example"`.
    #[serde(default)]
    pub filter: Option<String>,
    /// Fields to group by, in order.
    #[serde(default)]
    pub group_by: Option<Vec<String>>,
    /// Metrics per group.
    #[serde(default)]
    pub metrics: Option<Vec<String>>,
    /// Time bucket for series (`1s`, `1m`, …).
    #[serde(default)]
    pub bucket: Option<String>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// The `net_flows` tool.
pub struct NetFlowsTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetFlowsTool {
    const NAME: &'static str = "net_flows";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetFlowsArgs;

    fn description(&self) -> String {
        format!(
            "Flows of a capture, grouped and bucketed: `source` is `live`, a capture id from net_capture, or a \
             pcap/pcapng artifact id or path; `filter` uses the file_query display-filter language; `group_by` \
             fields (process, host, domain, country, asn, service, proto, port) and `metrics` (bytes, packets, \
             flows, duration, retrans) shape the rows; grouping by process→host→country gives a Sankey card.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetFlowsArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || {
            let group_by = normalize_fields(
                a.group_by.as_deref(),
                &["process", "host"],
                &SUPPORTED_GROUP_FIELDS,
                "group_by",
            );
            let group_by = match group_by {
                Ok(v) => v,
                Err(msg) => return Ok(ToolOutput::err(format!("net_flows: {msg}"))),
            };
            let metrics = normalize_fields(
                a.metrics.as_deref(),
                &["bytes", "packets", "flows"],
                &SUPPORTED_METRICS,
                "metrics",
            );
            let metrics = match metrics {
                Ok(v) => v,
                Err(msg) => return Ok(ToolOutput::err(format!("net_flows: {msg}"))),
            };
            let bucket_secs = match a.bucket.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(b) => match super::window_ms(b) {
                    Ok(ms) => (ms / 1_000).max(1),
                    Err(e) => {
                        return Ok(ToolOutput::err(format!("net_flows: invalid bucket: {e}")));
                    }
                },
                None => 1,
            };
            let filter_expr = match a.filter.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(f) => match parse_text(f) {
                    Ok(expr) => Some(expr),
                    Err(e) => {
                        return Ok(ToolOutput::err(format!("net_flows: invalid filter: {e}")));
                    }
                },
                None => None,
            };

            let ctx = self.ctx.clone();
            let source = a.source.clone();
            tokio::task::spawn_blocking(move || {
                execute(
                    &ctx,
                    &source,
                    filter_expr.as_ref(),
                    &group_by,
                    &metrics,
                    bucket_secs,
                )
            })
            .await?
        })
        .await
    }
}

fn normalize_fields(
    raw: Option<&[String]>,
    defaults: &[&str],
    allowed: &[&str],
    arg_name: &str,
) -> Result<Vec<String>, String> {
    let items: Vec<String> = match raw {
        Some(list) if !list.is_empty() => list
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect(),
        _ => defaults.iter().map(|s| (*s).to_owned()).collect(),
    };
    if items.is_empty() {
        return Ok(defaults.iter().map(|s| (*s).to_owned()).collect());
    }
    for f in &items {
        if !allowed.contains(&f.as_str()) {
            return Err(format!(
                "unsupported {arg_name} field `{f}` (supported: {})",
                allowed.join(", ")
            ));
        }
    }
    Ok(items)
}

fn scope_label(scope: AddrScope) -> &'static str {
    match scope {
        AddrScope::Public => "public",
        AddrScope::Private => "private",
        AddrScope::Loopback => "loopback",
        AddrScope::LinkLocal => "link-local",
        AddrScope::Multicast => "multicast",
        AddrScope::Bogon => "bogon",
    }
}

fn flow_proto(proto: u8) -> Proto {
    match proto {
        6 => Proto::Tcp,
        17 => Proto::Udp,
        1 | 58 => Proto::Icmp,
        n => Proto::Other(n),
    }
}

fn flow_matches_expr(flow: &Flow, expr: &Expr, origin: Duration) -> bool {
    match expr {
        Expr::And(v) => v.iter().all(|e| flow_matches_expr(flow, e, origin)),
        Expr::Or(v) => v.iter().any(|e| flow_matches_expr(flow, e, origin)),
        Expr::Not(e) => !flow_matches_expr(flow, e, origin),
        Expr::P(pred) => match pred {
            Pred::Proto(p) => match p.as_str() {
                "tcp" => flow.proto == 6,
                "udp" => flow.proto == 17,
                "icmp" | "icmpv6" => flow.proto == 1 || flow.proto == 58,
                "ip" | "ipv4" => flow.client.0.is_ipv4() || flow.server.0.is_ipv4(),
                "ip6" | "ipv6" => flow.client.0.is_ipv6() || flow.server.0.is_ipv6(),
                other => flow.app.is_some_and(|a| a.eq_ignore_ascii_case(other)),
            },
            Pred::Host(dir, cidr) => match dir {
                Dir::Any => cidr.contains(&flow.client.0) || cidr.contains(&flow.server.0),
                Dir::Src => cidr.contains(&flow.client.0),
                Dir::Dst => cidr.contains(&flow.server.0),
            },
            Pred::Port(dir, lo, hi) => {
                let in_range = |port: u16| port >= *lo && port <= *hi;
                match dir {
                    Dir::Any => in_range(flow.client.1) || in_range(flow.server.1),
                    Dir::Src => in_range(flow.client.1),
                    Dir::Dst => in_range(flow.server.1),
                }
            }
            Pred::After(spec) => {
                let t = match spec {
                    TimeSpec::Rel(_) => flow.last.as_secs_f64() - origin.as_secs_f64(),
                    TimeSpec::Abs(_) => flow.last.as_secs_f64(),
                };
                let lim = match spec {
                    TimeSpec::Rel(s) | TimeSpec::Abs(s) => *s,
                };
                t >= lim
            }
            Pred::Before(spec) => {
                let t = match spec {
                    TimeSpec::Rel(_) => flow.first.as_secs_f64() - origin.as_secs_f64(),
                    TimeSpec::Abs(_) => flow.first.as_secs_f64(),
                };
                let lim = match spec {
                    TimeSpec::Rel(s) | TimeSpec::Abs(s) => *s,
                };
                t <= lim
            }
            _ => true,
        },
    }
}

fn read_file_flows(
    path: &Path,
    filter: Option<&Expr>,
) -> anyhow::Result<(Vec<Flow>, Vec<LiveBucket>)> {
    let mut analysis = Analysis::default();
    let mut buckets: BTreeMap<i64, LiveBucket> = BTreeMap::new();
    let mut first_ts: Option<Duration> = None;

    read_capture(path, None, |_meta, fr| {
        let first = *first_ts.get_or_insert(fr.ts);
        let decoded = decode(fr.linktype, fr.data, fr.orig_len);
        if let Some(expr) = filter {
            let view = PktView {
                ts: fr.ts,
                first_ts: first,
                orig_len: fr.orig_len,
                iface: fr.iface,
                data: fr.data,
                d: &decoded,
            };
            if !expr.eval(&view) {
                return Ok(true);
            }
        }
        analysis.add(fr, &decoded);
        let sec = fr.ts.as_secs() as i64;
        let cat = category(&decoded);
        let entry = buckets.entry(sec).or_insert_with(|| LiveBucket {
            sec,
            bytes: [0u64; NCAT],
            packets: 0,
        });
        entry.bytes[cat] = entry.bytes[cat].saturating_add(u64::from(fr.orig_len));
        entry.packets = entry.packets.saturating_add(1);
        Ok(true)
    })
    .map_err(|e| anyhow::anyhow!("failed to read capture {}: {e}", path.display()))?;

    let flows = analysis.sorted_flows().into_iter().cloned().collect();
    let series = buckets.into_values().collect();
    Ok((flows, series))
}

type SockProcMap = HashMap<(Proto, IpAddr, u16, IpAddr, u16), String>;

fn build_socket_proc_map(sockets: &[SocketRow]) -> SockProcMap {
    let mut map = HashMap::new();
    for s in sockets {
        if let (Some(remote), Some(proc_)) = (s.remote, &s.proc_) {
            map.insert(
                (
                    s.proto,
                    s.local.ip(),
                    s.local.port(),
                    remote.ip(),
                    remote.port(),
                ),
                proc_.name.clone(),
            );
            map.insert(
                (
                    s.proto,
                    remote.ip(),
                    remote.port(),
                    s.local.ip(),
                    s.local.port(),
                ),
                proc_.name.clone(),
            );
        }
    }
    map
}

#[derive(Default)]
struct GroupAgg {
    bytes: u64,
    packets: u64,
    flows: u64,
    duration_s: f64,
    retrans: u64,
}

fn flow_hostname(flow: &Flow) -> Option<String> {
    let detail = flow.detail.as_deref()?.trim();
    if detail.is_empty() {
        return None;
    }
    match flow.app {
        Some("tls" | "http" | "dns") => Some(detail.trim_end_matches('.').to_ascii_lowercase()),
        _ => None,
    }
}

fn pick_remote_endpoint(flow: &Flow) -> (IpAddr, u16, u16) {
    let server_local = matches!(
        AddrScope::of(flow.server.0),
        AddrScope::Private | AddrScope::Loopback | AddrScope::LinkLocal
    );
    let client_public = AddrScope::of(flow.client.0) == AddrScope::Public;
    if server_local && client_public {
        (flow.client.0, flow.client.1, flow.server.1)
    } else {
        (flow.server.0, flow.server.1, flow.client.1)
    }
}

fn resolve_flow_fields(
    flow: &Flow,
    ctx: &NetmonCtx,
    sock_procs: &SockProcMap,
    enrich_cache: &mut HashMap<IpAddr, Enrichment>,
) -> HashMap<&'static str, String> {
    let (remote_ip, remote_port, local_port) = pick_remote_endpoint(flow);
    let en = enrich_cache
        .entry(remote_ip)
        .or_insert_with(|| ctx.enrich.enrich(remote_ip))
        .clone();
    let proto = flow_proto(flow.proto);
    let dns_name = ctx.handle.as_ref().and_then(|h| h.dns_name(&remote_ip));
    let best_name = dns_name
        .or_else(|| en.domain.clone())
        .or_else(|| flow_hostname(flow))
        .or_else(|| en.rdns.clone());
    let ip_str = remote_ip.to_string();
    let host = best_name.clone().unwrap_or_else(|| ip_str.clone());
    let domain = best_name
        .as_deref()
        .map(crate::actor::join::registrable)
        .unwrap_or_else(|| ip_str.clone());
    let public = en.scope == AddrScope::Public;
    let country = match (&en.country, public) {
        (Some(c), _) => c.clone(),
        (None, false) => scope_label(en.scope).to_owned(),
        (None, true) => "unknown".to_owned(),
    };
    let asn = match (en.asn, public) {
        (Some(n), _) => match &en.as_name {
            Some(org) => format!("AS{n} {org}"),
            None => format!("AS{n}"),
        },
        (None, false) => scope_label(en.scope).to_owned(),
        (None, true) => "unknown".to_owned(),
    };
    let service = flow
        .app
        .map(str::to_owned)
        .or_else(|| en.service.clone())
        .or_else(|| {
            crate::enrich::services::guess(local_port, remote_port, proto, Some(true))
                .map(str::to_owned)
        })
        .unwrap_or_else(|| crate::actor::join::service(proto, remote_port));
    let process = flow
        .process
        .clone()
        .or_else(|| {
            sock_procs
                .get(&(
                    proto,
                    flow.client.0,
                    flow.client.1,
                    flow.server.0,
                    flow.server.1,
                ))
                .cloned()
        })
        .or_else(|| flow.pid.map(|p| format!("pid:{p}")))
        .unwrap_or_else(|| "unknown".to_owned());

    let mut out = HashMap::with_capacity(8);
    out.insert("process", process);
    out.insert("host", host);
    out.insert("domain", domain);
    out.insert("country", country);
    out.insert("asn", asn);
    out.insert("service", service);
    out.insert("proto", proto_name(flow.proto).to_owned());
    out.insert("port", remote_port.to_string());
    out
}

fn rebin_series(buckets: &[LiveBucket], bucket_secs: i64) -> Vec<Value> {
    let width = bucket_secs.max(1);
    let mut bins: BTreeMap<i64, (u64, u64)> = BTreeMap::new();
    for b in buckets {
        let key = b.sec.div_euclid(width) * width;
        let total_bytes: u64 = b.bytes.iter().copied().sum();
        let entry = bins.entry(key).or_default();
        entry.0 = entry.0.saturating_add(total_bytes);
        entry.1 = entry.1.saturating_add(b.packets);
    }
    bins.into_iter()
        .map(|(sec, (bytes, packets))| {
            json!({
                "ts": sec,
                "bytes": bytes,
                "packets": packets,
            })
        })
        .collect()
}

fn build_sankey_card(groups: &[(Vec<String>, GroupAgg)]) -> Option<Value> {
    const MAX_PER_STAGE: usize = 7;

    let mut stage_totals: [HashMap<String, u64>; 3] = Default::default();
    let mut edge_01: HashMap<(String, String), u64> = HashMap::new();
    let mut edge_12: HashMap<(String, String), u64> = HashMap::new();

    for (key, agg) in groups {
        if key.len() < 3 || agg.bytes == 0 {
            continue;
        }
        let s0 = &key[0];
        let s1 = &key[1];
        let s2 = &key[2];
        *stage_totals[0].entry(s0.clone()).or_default() += agg.bytes;
        *stage_totals[1].entry(s1.clone()).or_default() += agg.bytes;
        *stage_totals[2].entry(s2.clone()).or_default() += agg.bytes;
        *edge_01.entry((s0.clone(), s1.clone())).or_default() += agg.bytes;
        *edge_12.entry((s1.clone(), s2.clone())).or_default() += agg.bytes;
    }

    let mut owned_nodes: Vec<(String, String, usize)> = Vec::new();
    for (stage, totals) in stage_totals.iter().enumerate() {
        let mut sorted: Vec<(&String, &u64)> = totals.iter().collect();
        sorted.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        for (label, _) in sorted.into_iter().take(MAX_PER_STAGE) {
            owned_nodes.push((format!("s{stage}:{label}"), label.clone(), stage));
        }
    }

    let mut raw_flows: Vec<(String, String, u64)> = Vec::new();
    for ((a, b), bytes) in edge_01 {
        raw_flows.push((format!("s0:{a}"), format!("s1:{b}"), bytes));
    }
    for ((b, c), bytes) in edge_12 {
        raw_flows.push((format!("s1:{b}"), format!("s2:{c}"), bytes));
    }
    raw_flows.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

    let owned_flows: Vec<(String, String, f64)> = raw_flows
        .into_iter()
        .map(|(from, to, bytes)| {
            let kb = ((bytes as f64 / 1024.0) * 100.0).round() / 100.0;
            (from, to, kb.max(0.01))
        })
        .collect();

    if owned_nodes.is_empty() || owned_flows.is_empty() {
        return None;
    }

    let node_refs: Vec<(&str, &str, usize)> = owned_nodes
        .iter()
        .map(|(id, label, stage)| (id.as_str(), label.as_str(), *stage))
        .collect();
    let flow_refs: Vec<(&str, &str, f64)> = owned_flows
        .iter()
        .map(|(from, to, val)| (from.as_str(), to.as_str(), *val))
        .collect();

    Some(cards::sankey("Traffic flows", "KB", &node_refs, &flow_refs))
}

fn execute(
    ctx: &NetmonCtx,
    source: &str,
    filter: Option<&Expr>,
    group_by: &[String],
    metrics: &[String],
    bucket_secs: i64,
) -> anyhow::Result<ToolOutput> {
    let trimmed = source.trim();
    let (source_kind, mut flows, buckets, sources, mut blind_spots) = if trimmed
        .eq_ignore_ascii_case("live")
    {
        match ctx.capture.live_flows(None) {
            Ok((backend, flows, buckets)) => (
                "live",
                flows,
                buckets,
                vec![format!("capture:{backend}")],
                Vec::new(),
            ),
            Err(_) => {
                return Ok(super::unavailable(
                    "no active capture matches source",
                    Some(
                        "start a capture with `net_capture action=start` or pass a pcap/pcapng artifact id or path",
                    ),
                    json!({"source": source}),
                ));
            }
        }
    } else if let Ok(cap_id) = trimmed.parse::<u32>() {
        match ctx.capture.live_flows(Some(cap_id)) {
            Ok((backend, flows, buckets)) => (
                "capture_id",
                flows,
                buckets,
                vec![format!("capture:{backend}")],
                Vec::new(),
            ),
            Err(_) => {
                return Ok(super::unavailable(
                    "no active capture matches source",
                    Some(
                        "start a capture with `net_capture action=start` or pass a pcap/pcapng artifact id or path",
                    ),
                    json!({"source": source}),
                ));
            }
        }
    } else {
        let Some(path) = ctx.capture.resolve_artifact(trimmed) else {
            return Ok(super::unavailable(
                "capture source not found",
                Some(
                    "pass `live`, an active capture id, an artifact id from `net_capture action=stop`, or a readable pcap/pcapng file path",
                ),
                json!({"source": source}),
            ));
        };
        let (flows, buckets) = read_file_flows(&path, filter)?;
        (
            "file",
            flows,
            buckets,
            vec![format!("file:{}", path.display())],
            Vec::new(),
        )
    };

    if source_kind != "file"
        && let Some(expr) = filter
    {
        let origin = flows
            .iter()
            .map(|f| f.first)
            .min()
            .unwrap_or(Duration::ZERO);
        flows.retain(|f| flow_matches_expr(f, expr, origin));
    }

    let sock_procs = ctx
        .handle
        .as_ref()
        .map(|h| build_socket_proc_map(&h.sockets()))
        .unwrap_or_default();
    let mut enrich_cache: HashMap<IpAddr, Enrichment> = HashMap::new();
    let mut grouped: HashMap<Vec<String>, GroupAgg> = HashMap::new();
    let mut total_bytes = 0u64;
    let mut total_packets = 0u64;
    let mut any_missing_proc = false;

    for flow in &flows {
        let fields = resolve_flow_fields(flow, ctx, &sock_procs, &mut enrich_cache);
        if fields.get("process").is_some_and(|p| p == "unknown") {
            any_missing_proc = true;
        }
        let key: Vec<String> = group_by
            .iter()
            .map(|f| {
                fields
                    .get(f.as_str())
                    .cloned()
                    .unwrap_or_else(|| "unknown".into())
            })
            .collect();
        let bytes = flow.total_bytes();
        let packets = flow.pkts[0].saturating_add(flow.pkts[1]);
        total_bytes = total_bytes.saturating_add(bytes);
        total_packets = total_packets.saturating_add(packets);
        let entry = grouped.entry(key).or_default();
        entry.bytes = entry.bytes.saturating_add(bytes);
        entry.packets = entry.packets.saturating_add(packets);
        entry.flows = entry.flows.saturating_add(1);
        entry.duration_s += flow.duration();
        entry.retrans = entry.retrans.saturating_add(u64::from(flow.retrans));
    }

    if any_missing_proc && group_by.iter().any(|g| g == "process") {
        blind_spots.push(
            "some flows had no process metadata (needs macOS PKTAP helper or live socket join)"
                .to_owned(),
        );
    }

    let mut all_groups: Vec<(Vec<String>, GroupAgg)> = grouped.into_iter().collect();
    all_groups.sort_by(|a, b| {
        b.1.bytes
            .cmp(&a.1.bytes)
            .then_with(|| b.1.packets.cmp(&a.1.packets))
            .then_with(|| a.0.cmp(&b.0))
    });

    let total_groups = all_groups.len();
    let next_offset = (total_groups > cards::MAX_TABLE_ROWS).then_some(cards::MAX_TABLE_ROWS);
    let shown = &all_groups[..total_groups.min(cards::MAX_TABLE_ROWS)];

    let rows_json: Vec<Value> = shown
        .iter()
        .map(|(key, agg)| {
            let mut obj = Map::new();
            for (field, val) in group_by.iter().zip(key.iter()) {
                obj.insert(field.clone(), json!(val));
            }
            for metric in metrics {
                match metric.as_str() {
                    "bytes" => {
                        obj.insert("bytes".into(), json!(agg.bytes));
                    }
                    "packets" => {
                        obj.insert("packets".into(), json!(agg.packets));
                    }
                    "flows" => {
                        obj.insert("flows".into(), json!(agg.flows));
                    }
                    "duration" => {
                        obj.insert(
                            "duration".into(),
                            json!((agg.duration_s * 1000.0).round() / 1000.0),
                        );
                    }
                    "retrans" => {
                        obj.insert("retrans".into(), json!(agg.retrans));
                    }
                    _ => {}
                }
            }
            Value::Object(obj)
        })
        .collect();

    let series = rebin_series(&buckets, bucket_secs);

    let mut parts = vec![cards::metric_grid(&[
        ("Flows", flows.len().to_string()),
        ("Groups", total_groups.to_string()),
        ("Bytes", platform::fmt::bytes(total_bytes)),
        ("Packets", total_packets.to_string()),
    ])];

    let has_sankey = group_by.len() == 3;
    if has_sankey && let Some(sankey) = build_sankey_card(shown) {
        parts.push(sankey);
    }

    let columns: Vec<&str> = group_by
        .iter()
        .chain(metrics.iter())
        .map(String::as_str)
        .collect();
    parts.push(cards::table(
        &columns,
        shown.iter().map(|(key, agg)| {
            let mut row: Vec<String> = key.clone();
            for metric in metrics {
                let cell = match metric.as_str() {
                    "bytes" => platform::fmt::bytes(agg.bytes),
                    "packets" => agg.packets.to_string(),
                    "flows" => agg.flows.to_string(),
                    "duration" => format!("{:.2}s", agg.duration_s),
                    "retrans" => agg.retrans.to_string(),
                    _ => String::new(),
                };
                row.push(cell);
            }
            row
        }),
    ));

    let show_geo_attr = has_sankey
        || group_by
            .iter()
            .any(|g| matches!(g.as_str(), "country" | "asn"));
    if show_geo_attr {
        parts.push(cards::attribution());
    }

    let card = cards::card("Capture flows", parts);
    let report = SourceReport {
        sources,
        blind_spots,
    };

    let mut content = format!(
        "Analyzed {} flows ({}, {} packets) from {} grouped by {} ({} groups).",
        flows.len(),
        platform::fmt::bytes(total_bytes),
        total_packets,
        source,
        group_by.join(" → "),
        total_groups
    );
    for (key, agg) in shown.iter().take(10) {
        content.push_str(&format!(
            "\n- {} — {} ({} packets, {} flows)",
            key.join(" → "),
            platform::fmt::bytes(agg.bytes),
            agg.packets,
            agg.flows
        ));
    }

    Ok(super::output(
        content,
        json!({
            "source": source,
            "source_kind": source_kind,
            "total_flows": flows.len(),
            "rows": rows_json,
            "next_offset": next_offset,
            "series": series,
        }),
        Some(card),
        &report,
    ))
}
