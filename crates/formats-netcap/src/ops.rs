//! The ops: inspect, query, render, convert, diff, edit.

use crate::analysis::{category, flow_key, proto_name, Analysis, Flow, FlowKey, CATS};
use crate::anon::{truncate_len, Anon};
use crate::capture::{read_capture, CapWriter, Frame, Kind, Meta, WriteOpts};
use crate::charts::{self, SeqPkt, SEQ_COLORS};
use crate::decode::{
    self, app_info, decode, flag_string, mac_str, App, Decoded, ACK, FIN, L4, RST, SYN,
};
use crate::filter::{self, Expr, PktView};
use crate::util::{
    arg_bool, arg_str, arg_usize, file_stem, human_bytes, iso_time, rows_result, width,
    write_svg_png,
};
use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::time::Duration;

/// Rows kept for CSV outputs (JSON is capped separately by `ctx.max_rows`).
const MAX_CSV_ROWS: usize = 1_000_000;

/// Stream `path`, decode every packet and hand those matching `f` to `each` (with the first packet's timestamp).
fn scan(
    ctx: &Ctx,
    path: &Path,
    f: &Expr,
    mut each: impl FnMut(&Meta, &Frame, &Decoded, Duration) -> Result<bool, FmtError>,
) -> Result<Meta, FmtError> {
    let mut first: Option<Duration> = None;
    read_capture(path, Some(ctx), |meta, fr| {
        let first_ts = *first.get_or_insert(fr.ts);
        let d = decode(fr.linktype, fr.data, fr.orig_len);
        let v = PktView {
            ts: fr.ts,
            first_ts,
            orig_len: fr.orig_len,
            iface: fr.iface,
            data: fr.data,
            d: &d,
        };
        if f.is_always() || f.eval(&v) {
            each(meta, fr, &d, first_ts)
        } else {
            Ok(true)
        }
    })
}

pub fn analyze(ctx: &Ctx, path: &Path, f: &Expr) -> Result<(Meta, Analysis), FmtError> {
    let mut a = Analysis::default();
    let meta = scan(ctx, path, f, |_, fr, d, _| {
        a.add(fr, d);
        Ok(true)
    })?;
    Ok((meta, a))
}

fn filter_note(f: &Expr) -> Value {
    if f.is_always() {
        Value::Null
    } else {
        json!(f.describe())
    }
}

// ---------------------------------------------------------------- inspect

pub fn inspect(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let f = filter::from_args(args)?;
    let top = arg_usize(args, "top", 10)?.clamp(1, 200);
    let (meta, a) = analyze(ctx, path, &f)?;
    let mut summary = json!({
        "file": path.display().to_string(),
        "file_bytes": std::fs::metadata(path)?.len(),
        "capture": meta.to_json(),
    });
    if let (Some(o), Value::Object(s)) = (summary.as_object_mut(), a.summary_json(top)) {
        o.extend(s);
        if !f.is_always() {
            o.insert("filter".into(), filter_note(&f));
        }
        let per_iface: Vec<Value> = a
            .iface_pkts
            .iter()
            .map(|(i, (p, b))| json!({"iface": i, "packets": p, "bytes": b}))
            .collect();
        if meta.interfaces.len() > 1 {
            o.insert("packets_per_interface".into(), Value::Array(per_iface));
        }
    }
    let mut truncated = false;
    if let Some(dn) = summary.get("dns_names_total").and_then(Value::as_u64) {
        truncated |= dn > 50;
    }
    Ok(OpResult {
        summary,
        outputs: vec![],
        truncated,
    })
}

// ---------------------------------------------------------------- query

const PACKET_HEADERS: [&str; 13] = [
    "no", "time", "rel_s", "iface", "len", "caplen", "src", "dst", "proto", "sport", "dport",
    "flags", "info",
];

fn opt<T: ToString>(v: Option<T>) -> String {
    v.map(|x| x.to_string()).unwrap_or_default()
}

fn src_str(d: &Decoded) -> String {
    d.src
        .map(|a| a.to_string())
        .or_else(|| d.src_mac.map(|m| mac_str(&m)))
        .unwrap_or_default()
}
fn dst_str(d: &Decoded) -> String {
    d.dst
        .map(|a| a.to_string())
        .or_else(|| d.dst_mac.map(|m| mac_str(&m)))
        .unwrap_or_default()
}

fn packet_row(fr: &Frame, d: &Decoded, origin: Duration) -> Vec<String> {
    vec![
        fr.index.to_string(),
        iso_time(fr.ts),
        format!("{:.6}", fr.ts.as_secs_f64() - origin.as_secs_f64()),
        fr.iface.to_string(),
        fr.orig_len.to_string(),
        fr.data.len().to_string(),
        src_str(d),
        dst_str(d),
        d.top().to_string(),
        opt(d.sport()),
        opt(d.dport()),
        d.tcp_flags().map(flag_string).unwrap_or_default(),
        d.info(),
    ]
}

/// A packet field by name, for `stats` grouping.
fn field(
    name: &str,
    fr: &Frame,
    d: &Decoded,
    origin: Duration,
    interval: f64,
) -> Result<String, FmtError> {
    Ok(match name {
        "src" => src_str(d),
        "dst" => dst_str(d),
        "host_pair" => {
            let (mut a, mut b) = (src_str(d), dst_str(d));
            if a > b {
                std::mem::swap(&mut a, &mut b);
            }
            format!("{a} <-> {b}")
        }
        "proto" | "protocol" => d.top().to_string(),
        "transport" => d.transport().to_string(),
        "stack" => d.stack.join("/"),
        "category" => CATS[category(d)].to_string(),
        "app" => d
            .app
            .as_ref()
            .map(|a| match a {
                App::Dns(_) => "dns",
                App::Http(_) => "http",
                App::Tls(_) => "tls",
                App::Dhcp(_) => "dhcp",
                App::Modbus(_) => "modbus",
            })
            .unwrap_or("")
            .to_string(),
        "sport" => opt(d.sport()),
        "dport" => opt(d.dport()),
        "port" | "service_port" => match (d.sport(), d.dport()) {
            (Some(s), Some(t)) => format!("{}/{}", d.transport(), s.min(t)),
            _ => String::new(),
        },
        "src_mac" => d.src_mac.map(|m| mac_str(&m)).unwrap_or_default(),
        "dst_mac" => d.dst_mac.map(|m| mac_str(&m)).unwrap_or_default(),
        "vlan" => opt(d.vlan),
        "iface" => fr.iface.to_string(),
        "flags" => d.tcp_flags().map(flag_string).unwrap_or_default(),
        "ttl" => opt(d.ttl),
        "len" => fr.orig_len.to_string(),
        "len_bucket" => {
            let l = fr.orig_len;
            match l {
                0..=63 => "0-63",
                64..=127 => "64-127",
                128..=255 => "128-255",
                256..=511 => "256-511",
                512..=1023 => "512-1023",
                1024..=1517 => "1024-1517",
                _ => "1518+",
            }
            .to_string()
        }
        "time" | "time_bucket" => {
            let rel = fr.ts.as_secs_f64() - origin.as_secs_f64();
            format!("{:.3}", (rel / interval).floor() * interval)
        }
        "dns_name" => match &d.app {
            Some(App::Dns(x)) => x.questions.first().map(|q| q.0.clone()).unwrap_or_default(),
            _ => String::new(),
        },
        "sni" => match &d.app {
            Some(App::Tls(t)) => t.sni.clone().unwrap_or_default(),
            _ => String::new(),
        },
        "http_host" => match &d.app {
            Some(App::Http(h)) => h.host.clone().unwrap_or_default(),
            _ => String::new(),
        },
        "modbus_function" => match &d.app {
            Some(App::Modbus(m)) => {
                format!("{} {}", m.function, decode::modbus_fc_name(m.function))
            }
            _ => String::new(),
        },
        f => {
            return Err(FmtError::Args(format!(
                "unknown group_by field `{f}`; use one of: {}",
                STATS_FIELDS.join(", ")
            )))
        }
    })
}

pub const STATS_FIELDS: [&str; 24] = [
    "src",
    "dst",
    "host_pair",
    "proto",
    "transport",
    "stack",
    "category",
    "app",
    "sport",
    "dport",
    "port",
    "src_mac",
    "dst_mac",
    "vlan",
    "iface",
    "flags",
    "ttl",
    "len",
    "len_bucket",
    "time_bucket",
    "dns_name",
    "sni",
    "http_host",
    "modbus_function",
];

pub const QUERY_MODES: [&str; 9] = [
    "packets",
    "flows",
    "dns",
    "http",
    "tls",
    "dhcp",
    "modbus",
    "stats",
    "conversations",
];

/// stats mode: (packets, bytes, first, last) per group.
type GroupStat = (u64, u64, Option<Duration>, Duration);

pub fn query(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let f = filter::from_args(args)?;
    let mode = arg_str(args, "mode").unwrap_or("packets");
    let stem = format!("{}-{mode}", file_stem(path));
    let mut extra = serde_json::Map::new();
    let (headers, rows): (Vec<&str>, Vec<Vec<String>>) = match mode {
        "packets" => {
            let limit = arg_usize(args, "limit", MAX_CSV_ROWS)?.min(MAX_CSV_ROWS);
            let mut rows = Vec::new();
            let mut matched = 0u64;
            scan(ctx, path, &f, |_, fr, d, origin| {
                matched += 1;
                if rows.len() < limit {
                    rows.push(packet_row(fr, d, origin));
                }
                Ok(true)
            })?;
            extra.insert("matched".into(), json!(matched));
            (PACKET_HEADERS.to_vec(), rows)
        }
        "flows" => {
            // Flows come from every packet (stable ids, whole-flow counters); the filter selects flows with at least
            // one matching packet.
            let mut a = Analysis::default();
            let mut hit: HashSet<FlowKey> = HashSet::new();
            let mut first: Option<Duration> = None;
            read_capture(path, Some(ctx), |_, fr| {
                let first_ts = *first.get_or_insert(fr.ts);
                let d = decode(fr.linktype, fr.data, fr.orig_len);
                a.add(fr, &d);
                if let Some(k) = flow_key(&d) {
                    let v = PktView {
                        ts: fr.ts,
                        first_ts,
                        orig_len: fr.orig_len,
                        iface: fr.iface,
                        data: fr.data,
                        d: &d,
                    };
                    if f.is_always() || f.eval(&v) {
                        hit.insert(k);
                    }
                }
                Ok(true)
            })?;
            let mut flows: Vec<(&FlowKey, &Flow)> =
                a.flows.iter().filter(|(k, _)| hit.contains(*k)).collect();
            match arg_str(args, "sort").unwrap_or("bytes") {
                "packets" => flows
                    .sort_by(|x, y| (y.1.pkts[0] + y.1.pkts[1]).cmp(&(x.1.pkts[0] + x.1.pkts[1]))),
                "start" | "id" => flows.sort_by_key(|x| x.1.id),
                "duration" => flows.sort_by(|x, y| y.1.duration().total_cmp(&x.1.duration())),
                "retransmissions" => flows.sort_by_key(|x| std::cmp::Reverse(x.1.retrans)),
                "bytes" => flows.sort_by(|x, y| {
                    y.1.total_bytes()
                        .cmp(&x.1.total_bytes())
                        .then(x.1.id.cmp(&y.1.id))
                }),
                s => {
                    return Err(FmtError::Args(format!(
                        "unknown sort `{s}` (bytes, packets, start, duration, retransmissions)"
                    )))
                }
            }
            let origin = a.origin();
            let rows = flows.iter().map(|(_, fl)| fl.row(origin)).collect();
            extra.insert("flows_total".into(), json!(a.flows.len()));
            (Flow::HEADERS.to_vec(), rows)
        }
        "conversations" => {
            let (_, a) = analyze(ctx, path, &f)?;
            let names = charts::dns_names_by_ip(&a);
            let rows = a
                .top_convs(usize::MAX)
                .into_iter()
                .map(|((x, y), c)| {
                    vec![
                        x.to_string(),
                        names.get(&x).cloned().unwrap_or_default(),
                        y.to_string(),
                        names.get(&y).cloned().unwrap_or_default(),
                        c.pkts.to_string(),
                        (c.bytes_ab + c.bytes_ba).to_string(),
                        c.bytes_ab.to_string(),
                        c.bytes_ba.to_string(),
                        format!(
                            "{:.6}",
                            c.first
                                .map(|t| c.last.saturating_sub(t).as_secs_f64())
                                .unwrap_or(0.0)
                        ),
                    ]
                })
                .collect();
            (
                vec![
                    "a",
                    "a_name",
                    "b",
                    "b_name",
                    "packets",
                    "bytes",
                    "bytes_a_to_b",
                    "bytes_b_to_a",
                    "duration_s",
                ],
                rows,
            )
        }
        "dns" | "http" | "tls" | "dhcp" | "modbus" => {
            let mut rows = Vec::new();
            let all_tls = arg_bool(args, "all_records", false);
            scan(ctx, path, &f, |_, fr, d, origin| {
                let rel = format!("{:.6}", fr.ts.as_secs_f64() - origin.as_secs_f64());
                let (s, t) = (src_str(d), dst_str(d));
                let ep = |ip: String, p: Option<u16>| match p {
                    Some(p) if ip.contains(':') => format!("[{ip}]:{p}"),
                    Some(p) => format!("{ip}:{p}"),
                    None => ip,
                };
                let row = match (&d.app, mode) {
                    (Some(App::Dns(x)), "dns") => {
                        let (qn, qt) = x
                            .questions
                            .first()
                            .map(|(n, t)| (n.clone(), decode::rr_type(*t)))
                            .unwrap_or_default();
                        let ans: Vec<String> = x
                            .answers
                            .iter()
                            .map(|(n, t, v)| format!("{n} {} {v}", decode::rr_type(*t)))
                            .collect();
                        Some(vec![
                            fr.index.to_string(),
                            rel,
                            s,
                            t,
                            format!("0x{:04x}", x.id),
                            if x.response { "response" } else { "query" }.into(),
                            qn,
                            qt,
                            if x.response {
                                decode::rcode_name(x.rcode).into()
                            } else {
                                String::new()
                            },
                            ans.join("; "),
                        ])
                    }
                    (Some(App::Http(h)), "http") => Some(vec![
                        fr.index.to_string(),
                        rel,
                        ep(s, d.sport()),
                        ep(t, d.dport()),
                        if h.method.is_some() {
                            "request"
                        } else {
                            "response"
                        }
                        .into(),
                        h.method.clone().unwrap_or_default(),
                        h.uri.clone().unwrap_or_default(),
                        h.host.clone().unwrap_or_default(),
                        opt(h.status),
                        h.user_agent.clone().unwrap_or_default(),
                        h.content_type.clone().unwrap_or_default(),
                    ]),
                    (Some(App::Tls(x)), "tls")
                        if all_tls
                            || !matches!(x.kind, "application_data" | "change_cipher_spec") =>
                    {
                        Some(vec![
                            fr.index.to_string(),
                            rel,
                            ep(s, d.sport()),
                            ep(t, d.dport()),
                            x.kind.into(),
                            x.sni.clone().unwrap_or_default(),
                            x.alpn.join(","),
                            x.version.clone().unwrap_or_default(),
                            x.record_version.clone(),
                            if x.cipher_suites > 0 {
                                x.cipher_suites.to_string()
                            } else {
                                String::new()
                            },
                        ])
                    }
                    (Some(App::Dhcp(x)), "dhcp") => Some(vec![
                        fr.index.to_string(),
                        rel,
                        s,
                        t,
                        decode::dhcp_type(x.msg_type).into(),
                        format!("0x{:08x}", x.xid),
                        mac_str(&x.client_mac),
                        if x.ciaddr.is_unspecified() {
                            String::new()
                        } else {
                            x.ciaddr.to_string()
                        },
                        if x.yiaddr.is_unspecified() {
                            String::new()
                        } else {
                            x.yiaddr.to_string()
                        },
                        opt(x.requested_ip),
                        opt(x.server_id),
                        x.hostname.clone().unwrap_or_default(),
                    ]),
                    (Some(App::Modbus(m)), "modbus") => Some(vec![
                        fr.index.to_string(),
                        rel,
                        ep(s, d.sport()),
                        ep(t, d.dport()),
                        if m.response { "response" } else { "query" }.into(),
                        m.transaction.to_string(),
                        m.unit.to_string(),
                        m.function.to_string(),
                        decode::modbus_fc_name(m.function).into(),
                        opt(m.exception),
                    ]),
                    _ => None,
                };
                if let Some(r) = row {
                    if rows.len() < MAX_CSV_ROWS {
                        rows.push(r);
                    }
                }
                Ok(true)
            })?;
            let headers: Vec<&str> = match mode {
                "dns" => vec![
                    "no", "rel_s", "src", "dst", "id", "kind", "qname", "qtype", "rcode", "answers",
                ],
                "http" => vec![
                    "no",
                    "rel_s",
                    "client",
                    "server",
                    "kind",
                    "method",
                    "uri",
                    "host",
                    "status",
                    "user_agent",
                    "content_type",
                ],
                "tls" => vec![
                    "no",
                    "rel_s",
                    "src",
                    "dst",
                    "kind",
                    "sni",
                    "alpn",
                    "version",
                    "record_version",
                    "cipher_suites",
                ],
                "dhcp" => vec![
                    "no",
                    "rel_s",
                    "src",
                    "dst",
                    "type",
                    "xid",
                    "client_mac",
                    "ciaddr",
                    "yiaddr",
                    "requested_ip",
                    "server_id",
                    "hostname",
                ],
                _ => vec![
                    "no",
                    "rel_s",
                    "src",
                    "dst",
                    "kind",
                    "transaction",
                    "unit",
                    "function",
                    "function_name",
                    "exception",
                ],
            };
            (headers, rows)
        }
        "stats" => {
            let group: Vec<String> = match args.get("group_by") {
                Some(Value::String(s)) => s
                    .split(',')
                    .map(|x| x.trim().to_string())
                    .filter(|x| !x.is_empty())
                    .collect(),
                Some(Value::Array(a)) => a
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                None | Some(Value::Null) => vec!["proto".into()],
                _ => {
                    return Err(FmtError::Args(
                        "`group_by` must be a field name or a list".into(),
                    ))
                }
            };
            if group.is_empty() {
                return Err(FmtError::Args("`group_by` is empty".into()));
            }
            let interval = args
                .get("interval")
                .and_then(Value::as_f64)
                .unwrap_or(1.0)
                .max(1e-6);
            let mut groups: BTreeMap<Vec<String>, GroupStat> = BTreeMap::new();
            let mut err = None;
            scan(ctx, path, &f, |_, fr, d, origin| {
                let mut key = Vec::with_capacity(group.len());
                for g in &group {
                    match field(g, fr, d, origin, interval) {
                        Ok(v) => key.push(v),
                        Err(e) => {
                            err = Some(e);
                            return Ok(false);
                        }
                    }
                }
                let e = groups.entry(key).or_default();
                e.0 += 1;
                e.1 += u64::from(fr.orig_len);
                e.2 = Some(e.2.map_or(fr.ts, |t| t.min(fr.ts)));
                e.3 = e.3.max(fr.ts);
                Ok(true)
            })?;
            if let Some(e) = err {
                return Err(e);
            }
            let mut v: Vec<(Vec<String>, GroupStat)> = groups.into_iter().collect();
            let by_time = group.iter().any(|g| g == "time_bucket" || g == "time");
            if !by_time {
                v.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then(a.0.cmp(&b.0)));
            } else {
                v.sort_by(|a, b| {
                    let ta =
                        a.0.iter()
                            .zip(&group)
                            .find(|(_, g)| g.starts_with("time"))
                            .and_then(|(x, _)| x.parse::<f64>().ok())
                            .unwrap_or(0.0);
                    let tb =
                        b.0.iter()
                            .zip(&group)
                            .find(|(_, g)| g.starts_with("time"))
                            .and_then(|(x, _)| x.parse::<f64>().ok())
                            .unwrap_or(0.0);
                    ta.total_cmp(&tb).then(a.0.cmp(&b.0))
                });
            }
            let total: u64 = v.iter().map(|x| x.1 .1).sum::<u64>().max(1);
            let rows = v
                .into_iter()
                .map(|(mut k, (p, b, first, last))| {
                    k.push(p.to_string());
                    k.push(b.to_string());
                    k.push(format!("{:.1}", b as f64 * 100.0 / total as f64));
                    k.push(format!(
                        "{:.6}",
                        first
                            .map(|f| last.saturating_sub(f).as_secs_f64())
                            .unwrap_or(0.0)
                    ));
                    k
                })
                .collect();
            let headers: Vec<&str> = group
                .iter()
                .map(|s| s.as_str())
                .chain(["packets", "bytes", "pct_bytes", "span_s"])
                .collect();
            let (rows_json, outputs, truncated) = rows_result(ctx, &stem, &headers, rows, false)?;
            let n = rows_json.as_array().map(Vec::len).unwrap_or(0);
            return Ok(OpResult {
                summary: json!({"mode": mode, "group_by": group, "filter": filter_note(&f), "groups": n, "rows": rows_json}),
                outputs,
                truncated,
            });
        }
        m => {
            return Err(FmtError::Args(format!(
                "unknown mode `{m}`; use one of {}",
                QUERY_MODES.join(", ")
            )))
        }
    };
    let total = rows.len();
    let (rows_json, outputs, truncated) = rows_result(ctx, &stem, &headers, rows, false)?;
    let mut summary =
        json!({"mode": mode, "filter": filter_note(&f), "rows_total": total, "rows": rows_json});
    if let Some(o) = summary.as_object_mut() {
        o.extend(extra);
        if truncated {
            o.insert(
                "note".into(),
                json!(format!(
                    "showing {} of {total} rows; every row is in the CSV output",
                    ctx.max_rows
                )),
            );
        }
    }
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

// ---------------------------------------------------------------- render

/// The flow named by `args.flow`: an id from inspect/query flows, or "tcp 10.0.0.1:1234 > 10.0.0.2:80".
fn find_flow(a: &Analysis, spec: &Value) -> Result<Flow, FmtError> {
    let id = match spec {
        Value::Number(n) => n.as_u64().map(|x| x as usize),
        Value::String(s) => s.trim().parse::<usize>().ok(),
        _ => None,
    };
    if let Some(id) = id {
        return a
            .flows
            .values()
            .find(|f| f.id == id)
            .cloned()
            .ok_or_else(|| {
                FmtError::Args(format!(
                    "no flow with id {id}; the capture has {} flows (ids 1..={})",
                    a.flows.len(),
                    a.flows.len()
                ))
            });
    }
    let s = spec
        .as_str()
        .ok_or_else(|| FmtError::Args("`flow` must be a flow id or a flow string".into()))?;
    let norm = |x: &str| x.to_ascii_lowercase().replace(['<', '>', '-', ' '], "");
    let want = norm(s);
    a.flows
        .values()
        .find(|f| {
            let fwd = format!("{} {} > {}", proto_name(f.proto), crate::analysis::endpoint(&f.client.0, f.client.1), crate::analysis::endpoint(&f.server.0, f.server.1));
            let rev = format!("{} {} > {}", proto_name(f.proto), crate::analysis::endpoint(&f.server.0, f.server.1), crate::analysis::endpoint(&f.client.0, f.client.1));
            let bare_f = format!("{}{}", crate::analysis::endpoint(&f.client.0, f.client.1), crate::analysis::endpoint(&f.server.0, f.server.1));
            let bare_r = format!("{}{}", crate::analysis::endpoint(&f.server.0, f.server.1), crate::analysis::endpoint(&f.client.0, f.client.1));
            [norm(&fwd), norm(&rev), norm(&bare_f), norm(&bare_r)].contains(&want)
        })
        .cloned()
        .ok_or_else(|| FmtError::Args(format!("no flow matches `{s}`; use an id or \"tcp 10.0.0.1:1234 > 10.0.0.2:80\" from query mode=flows")))
}

fn flow_chart(
    ctx: &Ctx,
    path: &Path,
    a: &Analysis,
    spec: &Value,
    max_packets: usize,
    w: u32,
) -> Result<(Value, Vec<Output>), FmtError> {
    let fl = find_flow(a, spec)?;
    let key = FlowKey {
        proto: fl.proto,
        a: fl.client.min(fl.server),
        b: fl.client.max(fl.server),
    };
    let mut isn: [Option<u32>; 2] = [None, None];
    // highest sequence end seen per direction, to flag retransmitted segments
    let mut seq_end: [Option<u32>; 2] = [None, None];
    let mut pkts: Vec<SeqPkt> = Vec::new();
    let mut total = 0usize;
    let origin = fl.first;
    scan(ctx, path, &Expr::always(), |_, fr, d, _| {
        if flow_key(d) != Some(key) {
            return Ok(true);
        }
        total += 1;
        if pkts.len() >= max_packets {
            return Ok(true);
        }
        let from_client = d.src == Some(fl.client.0) && d.sport() == Some(fl.client.1);
        let dir = usize::from(!from_client);
        let (label, color) = match d.l4 {
            L4::Tcp {
                seq,
                ack,
                flags,
                win,
                ..
            } => {
                let base = *isn[dir].get_or_insert(seq);
                let rseq = seq.wrapping_sub(base);
                let other = isn[1 - dir];
                let rack = if flags & ACK != 0 {
                    other
                        .map(|b| ack.wrapping_sub(b).to_string())
                        .unwrap_or_else(|| ack.to_string())
                } else {
                    String::new()
                };
                let mut l = format!("[{}] seq={rseq}", flag_string(flags));
                if !rack.is_empty() {
                    l.push_str(&format!(" ack={rack}"));
                }
                l.push_str(&format!(" win={win} len={}", d.payload_len));
                if d.payload_len > 0 && flags & SYN == 0 {
                    let end = seq.wrapping_add(d.payload_len as u32);
                    match seq_end[dir] {
                        Some(me) if (me.wrapping_sub(end) as i32) >= 0 => {
                            l.push_str(" · RETRANSMISSION")
                        }
                        _ => seq_end[dir] = Some(end),
                    }
                }
                if let Some(app) = &d.app {
                    l.push_str(&format!(" · {}", app_info(app)));
                }
                let c = if flags & RST != 0 || l.contains("RETRANSMISSION") {
                    SEQ_COLORS[2]
                } else if flags & (SYN | FIN) != 0 {
                    SEQ_COLORS[3]
                } else if from_client {
                    SEQ_COLORS[0]
                } else {
                    SEQ_COLORS[1]
                };
                (l, c)
            }
            _ => {
                let mut l = format!("len={}", d.payload_len);
                if let Some(app) = &d.app {
                    l = format!("{l} · {}", app_info(app));
                }
                (
                    l,
                    if from_client {
                        SEQ_COLORS[0]
                    } else {
                        SEQ_COLORS[1]
                    },
                )
            }
        };
        let label: String = if label.chars().count() > 110 {
            format!("{}…", label.chars().take(109).collect::<String>())
        } else {
            label
        };
        pkts.push(SeqPkt {
            rel: fr.ts.as_secs_f64() - origin.as_secs_f64(),
            from_client,
            label,
            color,
        });
        Ok(true)
    })?;
    let title = format!(
        "Flow {} · {}{}",
        fl.id,
        fl.key_string(),
        fl.detail
            .as_ref()
            .map(|d| format!(" · {d}"))
            .unwrap_or_default()
    );
    let client = crate::analysis::endpoint(&fl.client.0, fl.client.1);
    let server = crate::analysis::endpoint(&fl.server.0, fl.server.1);
    let svg = charts::flow_svg(
        &title,
        &client,
        &server,
        &pkts,
        total.saturating_sub(pkts.len()),
    );
    let outs = write_svg_png(ctx, &format!("flow-{}", fl.id), &svg, w, Some("flow"))?;
    Ok((
        json!({"flow": fl.to_json(a.origin()), "packets_drawn": pkts.len(), "packets_in_flow": total}),
        outs,
    ))
}

pub fn render(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let f = filter::from_args(args)?;
    let w = width(args)?;
    let kind = arg_str(args, "kind").unwrap_or(if args.get("flow").is_some() {
        "flow"
    } else {
        "overview"
    });
    let top = arg_usize(args, "top", 20)?.clamp(1, 200);
    let (_, a) = analyze(ctx, path, &f)?;
    let stem = file_stem(path);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("capture");
    let suffix = if f.is_always() {
        String::new()
    } else {
        format!(" [{}]", f.describe())
    };
    let mut outputs = Vec::new();
    let mut summary = json!({"kind": kind, "filter": filter_note(&f), "packets": a.packets, "bytes": a.bytes, "duration_s": a.span()});
    let kinds: Vec<&str> = match kind {
        "overview" => vec!["throughput", "protocols", "conversations"],
        "throughput" | "protocols" | "conversations" | "flow" => vec![kind],
        k => {
            return Err(FmtError::Args(format!(
                "unknown kind `{k}` (overview, throughput, protocols, conversations, flow)"
            )))
        }
    };
    for k in kinds {
        match k {
            "throughput" => {
                let span = a
                    .max_ts
                    .zip(a.first_ts)
                    .map(|(m, f)| m.saturating_sub(f).as_secs_f64())
                    .unwrap_or(0.0);
                let fr = charts::throughput_frame(span);
                let svg = charts::throughput_svg(&a, &format!("Throughput · {name}{suffix}"), fr);
                outputs.extend(write_svg_png(
                    ctx,
                    &format!("{stem}-throughput"),
                    &svg,
                    w,
                    Some("throughput"),
                )?);
                summary["throughput_bin_s"] = json!(fr.bin);
                summary["peak_bit_rate"] =
                    json!(crate::util::human_rate(charts::throughput_peak(&a, fr)));
            }
            "protocols" => {
                let svg = charts::protocols_svg(&a, &format!("Protocols · {name}{suffix}"));
                outputs.extend(write_svg_png(
                    ctx,
                    &format!("{stem}-protocols"),
                    &svg,
                    w,
                    Some("protocols"),
                )?);
            }
            "conversations" => {
                let svg =
                    charts::conversations_svg(&a, &format!("Conversations · {name}{suffix}"), top);
                outputs.extend(write_svg_png(
                    ctx,
                    &format!("{stem}-conversations"),
                    &svg,
                    w,
                    Some("conversations"),
                )?);
                summary["conversations"] = json!(a.convs.len());
            }
            _ => {
                let spec = args.get("flow").ok_or_else(|| FmtError::Args("kind=flow needs `flow` (an id from inspect/query mode=flows, or \"tcp a:port > b:port\")".into()))?;
                let max_packets = arg_usize(args, "max_packets", 80)?.clamp(1, 1000);
                // Flow ids are assigned over the unfiltered capture.
                let full;
                let base = if f.is_always() {
                    &a
                } else {
                    full = analyze(ctx, path, &Expr::always())?.1;
                    &full
                };
                let (fs, outs) = flow_chart(ctx, path, base, spec, max_packets, w)?;
                summary["flow"] = fs;
                outputs.extend(outs);
            }
        }
    }
    Ok(OpResult {
        summary,
        outputs,
        truncated: false,
    })
}

// ---------------------------------------------------------------- convert

fn app_json(app: &App) -> Value {
    match app {
        App::Dns(d) => {
            json!({"dns": {"id": d.id, "response": d.response, "opcode": d.opcode, "rcode": decode::rcode_name(d.rcode),
            "questions": d.questions.iter().map(|(n, t)| json!({"name": n, "type": decode::rr_type(*t)})).collect::<Vec<_>>(),
            "answers": d.answers.iter().map(|(n, t, v)| json!({"name": n, "type": decode::rr_type(*t), "value": v})).collect::<Vec<_>>()}})
        }
        App::Http(h) => {
            json!({"http": {"method": h.method, "uri": h.uri, "status": h.status, "reason": h.reason, "version": h.version, "host": h.host, "user_agent": h.user_agent, "content_type": h.content_type}})
        }
        App::Tls(t) => {
            json!({"tls": {"kind": t.kind, "sni": t.sni, "alpn": t.alpn, "version": t.version, "record_version": t.record_version}})
        }
        App::Dhcp(d) => {
            json!({"dhcp": {"type": decode::dhcp_type(d.msg_type), "op": if d.op == 1 { "request" } else { "reply" }, "xid": d.xid, "client_mac": mac_str(&d.client_mac), "yiaddr": d.yiaddr.to_string(), "hostname": d.hostname, "server_id": d.server_id.map(|s| s.to_string())}})
        }
        App::Modbus(m) => {
            json!({"modbus": {"transaction": m.transaction, "unit": m.unit, "function": m.function, "function_name": decode::modbus_fc_name(m.function), "exception": m.exception, "response": m.response}})
        }
    }
}

fn packet_json(fr: &Frame, d: &Decoded, origin: Duration) -> Value {
    let mut o = json!({
        "no": fr.index, "time": iso_time(fr.ts), "rel_s": fr.ts.as_secs_f64() - origin.as_secs_f64(),
        "iface": fr.iface, "len": fr.orig_len, "caplen": fr.data.len(), "stack": d.stack, "info": d.info(),
    });
    let m = o.as_object_mut().expect("object");
    if let Some(x) = d.src_mac {
        m.insert("src_mac".into(), json!(mac_str(&x)));
    }
    if let Some(x) = d.dst_mac {
        m.insert("dst_mac".into(), json!(mac_str(&x)));
    }
    if let Some(v) = d.vlan {
        m.insert("vlan".into(), json!(v));
    }
    if let Some(x) = d.src {
        m.insert("src".into(), json!(x.to_string()));
    }
    if let Some(x) = d.dst {
        m.insert("dst".into(), json!(x.to_string()));
    }
    if let Some(p) = d.sport() {
        m.insert("sport".into(), json!(p));
    }
    if let Some(p) = d.dport() {
        m.insert("dport".into(), json!(p));
    }
    if let L4::Tcp {
        seq,
        ack,
        flags,
        win,
        ..
    } = d.l4
    {
        m.insert(
            "tcp".into(),
            json!({"seq": seq, "ack": ack, "flags": flag_string(flags), "win": win}),
        );
    }
    if d.payload_len > 0 {
        m.insert("payload_len".into(), json!(d.payload_len));
    }
    if let Some(app) = &d.app {
        if let Value::Object(x) = app_json(app) {
            m.extend(x);
        }
    }
    if !fr.comments.is_empty() {
        m.insert("comments".into(), json!(fr.comments));
    }
    if let Some(e) = &d.malformed {
        m.insert("malformed".into(), json!(e));
    }
    o
}

pub fn convert(ctx: &Ctx, path: &Path, to: &str, args: &Value) -> Result<OpResult, FmtError> {
    let f = filter::from_args(args)?;
    let stem = format!(
        "{}{}",
        file_stem(path),
        if f.is_always() { "" } else { ".filtered" }
    );
    let what = arg_str(args, "what").unwrap_or("packets");
    match to {
        "pcap" | "pcapng" => {
            let kind = if to == "pcap" {
                Kind::Pcap
            } else {
                Kind::PcapNg
            };
            let out = ctx.out_path(&stem, to);
            let (written, skipped, meta) = write_filtered(ctx, path, &out, kind, &f, None, true)?;
            let mut summary = json!({"to": to, "packets_written": written, "filter": filter_note(&f), "source_packets": meta.packets, "output": out.display().to_string()});
            if skipped > 0 {
                summary["skipped_other_linktype"] = json!(skipped);
                summary["note"] = json!("a pcap file holds one link type; packets from interfaces with another link type were skipped (convert to pcapng to keep them)");
            }
            Ok(OpResult {
                summary,
                outputs: vec![Output::file(out)],
                truncated: false,
            })
        }
        "csv" | "jsonl" if what == "flows" => {
            let (_, a) = analyze(ctx, path, &f)?;
            let origin = a.origin();
            let flows = a.sorted_flows();
            let out = ctx.out_path(&format!("{stem}-flows"), to);
            if to == "csv" {
                let rows: Vec<Vec<String>> = flows.iter().map(|fl| fl.row(origin)).collect();
                let h: Vec<String> = Flow::HEADERS.iter().map(|s| s.to_string()).collect();
                formats::table::write_csv(&h, &rows, &out)?;
            } else {
                use std::io::Write;
                let mut w = std::io::BufWriter::new(std::fs::File::create(&out)?);
                for fl in &flows {
                    let mut o = fl.to_json(origin);
                    o["client"] = json!(crate::analysis::endpoint(&fl.client.0, fl.client.1));
                    o["server"] = json!(crate::analysis::endpoint(&fl.server.0, fl.server.1));
                    o["proto"] = json!(proto_name(fl.proto));
                    writeln!(w, "{o}")?;
                }
                w.flush()?;
            }
            Ok(OpResult {
                summary: json!({"to": to, "what": "flows", "flows": flows.len(), "filter": filter_note(&f), "output": out.display().to_string()}),
                outputs: vec![Output::file(out)],
                truncated: false,
            })
        }
        "csv" | "jsonl" if what == "packets" => {
            use std::io::Write;
            let out = ctx.out_path(&stem, to);
            let mut n = 0u64;
            if to == "csv" {
                let mut w = csv_writer(&out)?;
                w.write_record(PACKET_HEADERS)
                    .map_err(|e| FmtError::Other(format!("csv: {e}")))?;
                scan(ctx, path, &f, |_, fr, d, origin| {
                    w.write_record(packet_row(fr, d, origin))
                        .map_err(|e| FmtError::Other(format!("csv: {e}")))?;
                    n += 1;
                    Ok(true)
                })?;
                w.flush()?;
            } else {
                let mut w = std::io::BufWriter::new(std::fs::File::create(&out)?);
                scan(ctx, path, &f, |_, fr, d, origin| {
                    writeln!(w, "{}", packet_json(fr, d, origin))?;
                    n += 1;
                    Ok(true)
                })?;
                w.flush()?;
            }
            Ok(OpResult {
                summary: json!({"to": to, "what": "packets", "packets": n, "filter": filter_note(&f), "output": out.display().to_string()}),
                outputs: vec![Output::file(out)],
                truncated: false,
            })
        }
        "csv" | "jsonl" => Err(FmtError::Args(format!(
            "unknown `what` `{what}` (packets, flows)"
        ))),
        t => Err(FmtError::Unsupported(format!(
            "convert to `{t}` (supported: csv, jsonl, pcap, pcapng)"
        ))),
    }
}

fn csv_writer(out: &Path) -> Result<csv_lite::Writer, FmtError> {
    csv_lite::Writer::create(out)
}

/// Minimal RFC 4180 CSV streaming writer (the shared helper takes whole tables; packet dumps stream).
mod csv_lite {
    use formats::FmtError;
    use std::io::Write;

    pub struct Writer(std::io::BufWriter<std::fs::File>);

    impl Writer {
        pub fn create(p: &std::path::Path) -> Result<Self, FmtError> {
            Ok(Writer(std::io::BufWriter::new(std::fs::File::create(p)?)))
        }
        pub fn write_record<I, S>(&mut self, rec: I) -> std::io::Result<()>
        where
            I: IntoIterator<Item = S>,
            S: AsRef<str>,
        {
            let mut first = true;
            for f in rec {
                if !first {
                    self.0.write_all(b",")?;
                }
                first = false;
                let f = f.as_ref();
                if f.contains([',', '"', '\n', '\r']) {
                    write!(self.0, "\"{}\"", f.replace('"', "\"\""))?;
                } else {
                    self.0.write_all(f.as_bytes())?;
                }
            }
            self.0.write_all(b"\n")
        }
        pub fn flush(&mut self) -> std::io::Result<()> {
            self.0.flush()
        }
    }
}

/// Write packets matching `f` (optionally transformed) to `out`. Returns (written, skipped for link type, meta).
/// Rewrites a frame's bytes on the way out (anonymise, truncate).
type Transform<'t> = dyn FnMut(&Frame, &Decoded) -> Vec<u8> + 't;

fn write_filtered(
    ctx: &Ctx,
    path: &Path,
    out: &Path,
    kind: Kind,
    f: &Expr,
    mut transform: Option<&mut Transform>,
    keep_metadata: bool,
) -> Result<(u64, u64, Meta), FmtError> {
    let mut w: Option<CapWriter> = None;
    let mut written = 0u64;
    let mut skipped = 0u64;
    let meta = scan(ctx, path, f, |meta, fr, d, _| {
        if w.is_none() {
            w = Some(CapWriter::create(
                out,
                kind,
                meta,
                WriteOpts { keep_metadata },
            )?);
        }
        let wr = w.as_mut().expect("created");
        let ok = match transform.as_mut() {
            Some(t) => {
                let buf = t(fr, d);
                wr.write(meta, fr, &buf)?
            }
            None => wr.write(meta, fr, fr.data)?,
        };
        if ok {
            written += 1;
        } else {
            skipped += 1;
        }
        Ok(true)
    })?;
    let w = match w {
        Some(w) => w,
        None => CapWriter::create(out, kind, &meta, WriteOpts { keep_metadata })?,
    };
    w.finish()?;
    Ok((written, skipped, meta))
}

// ---------------------------------------------------------------- diff

fn set_diff<T: Ord + Clone>(a: &BTreeSet<T>, b: &BTreeSet<T>) -> (Vec<T>, Vec<T>) {
    (
        b.difference(a).cloned().collect(),
        a.difference(b).cloned().collect(),
    )
}

fn capped<T: Clone + Into<Value>>(v: &[T], n: usize) -> Value {
    Value::Array(v.iter().take(n).cloned().map(Into::into).collect())
}

pub fn diff(ctx: &Ctx, pa: &Path, pb: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let f = filter::from_args(args)?;
    let w = width(args)?;
    let n = arg_usize(args, "top", 50)?.clamp(1, 1000);
    let (_, a) = analyze(ctx, pa, &f)?;
    let (_, b) = analyze(ctx, pb, &f)?;
    let mut truncated = false;

    let totals = |x: &Analysis| json!({"packets": x.packets, "bytes": x.bytes, "duration_s": x.span(), "hosts": x.hosts.len(), "flows": x.flows.len(), "conversations": x.convs.len(), "dns_names": x.dns.len()});
    let delta = |x: u64, y: u64| y as i64 - x as i64;

    // hosts
    let ha: BTreeSet<_> = a.hosts.keys().copied().collect();
    let hb: BTreeSet<_> = b.hosts.keys().copied().collect();
    let (h_add, h_rem) = set_diff(&ha, &hb);
    fn host_bytes(x: &Analysis, ip: &std::net::IpAddr) -> u64 {
        x.hosts
            .get(ip)
            .map(|h| h.tx_bytes + h.rx_bytes)
            .unwrap_or(0)
    }
    let mut h_changed: Vec<(i64, Value)> = ha
        .intersection(&hb)
        .filter_map(|ip| {
            let (x, y) = (host_bytes(&a, ip), host_bytes(&b, ip));
            (x != y).then(|| (delta(x, y).abs(), json!({"host": ip.to_string(), "bytes_before": x, "bytes_after": y, "delta": delta(x, y)})))
        })
        .collect();
    h_changed.sort_by_key(|x| std::cmp::Reverse(x.0));
    truncated |= h_add.len() > n || h_rem.len() > n || h_changed.len() > n;
    let hb_sorted = |v: &[std::net::IpAddr], x: &Analysis| {
        let mut v: Vec<Value> = v
            .iter()
            .map(|ip| json!({"host": ip.to_string(), "bytes": host_bytes(x, ip)}))
            .collect();
        v.sort_by(|p, q| q["bytes"].as_u64().cmp(&p["bytes"].as_u64()));
        v
    };

    // flows (5-tuple)
    let fa: BTreeSet<FlowKey> = a.flows.keys().copied().collect();
    let fb: BTreeSet<FlowKey> = b.flows.keys().copied().collect();
    let (f_add, f_rem) = set_diff(&fa, &fb);
    let flow_list = |keys: &[FlowKey], x: &Analysis| {
        let mut v: Vec<&Flow> = keys.iter().filter_map(|k| x.flows.get(k)).collect();
        v.sort_by_key(|f| std::cmp::Reverse(f.total_bytes()));
        v.iter().take(n).map(|fl| json!({"flow": fl.key_string(), "id": fl.id, "app": fl.app, "detail": fl.detail, "bytes": fl.total_bytes(), "packets": fl.pkts[0] + fl.pkts[1]})).collect::<Vec<_>>()
    };
    let mut f_changed: Vec<(i64, Value)> = fa
        .intersection(&fb)
        .filter_map(|k| {
            let (x, y) = (&a.flows[k], &b.flows[k]);
            let changed = x.total_bytes() != y.total_bytes() || x.state() != y.state() || x.retrans != y.retrans;
            changed.then(|| {
                (delta(x.total_bytes(), y.total_bytes()).abs(), json!({"flow": x.key_string(), "id_before": x.id, "id_after": y.id,
                    "bytes_before": x.total_bytes(), "bytes_after": y.total_bytes(), "state_before": x.state(), "state_after": y.state(),
                    "retransmissions_before": x.retrans, "retransmissions_after": y.retrans}))
            })
        })
        .collect();
    f_changed.sort_by_key(|x| std::cmp::Reverse(x.0));
    truncated |= f_add.len() > n || f_rem.len() > n || f_changed.len() > n;

    // protocols (hierarchy paths)
    let pa_: BTreeSet<String> = a.hier.keys().cloned().collect();
    let pb_: BTreeSet<String> = b.hier.keys().cloned().collect();
    let (p_add, p_rem) = set_diff(&pa_, &pb_);
    let proto_rows: Vec<Value> = pa_
        .union(&pb_)
        .map(|p| {
            let (x, y) = (a.hier.get(p).copied().unwrap_or_default(), b.hier.get(p).copied().unwrap_or_default());
            json!({"protocol": p.replace('/', " > "), "packets_before": x.0, "packets_after": y.0, "bytes_before": x.1, "bytes_after": y.1, "bytes_delta": delta(x.1, y.1)})
        })
        .filter(|v| v["bytes_delta"] != json!(0) || v["packets_before"] != v["packets_after"])
        .collect();

    // names and services
    let da: BTreeSet<String> = a.dns.keys().cloned().collect();
    let db: BTreeSet<String> = b.dns.keys().cloned().collect();
    let (d_add, d_rem) = set_diff(&da, &db);
    let sa: BTreeSet<String> = a.sni.keys().cloned().collect();
    let sb: BTreeSet<String> = b.sni.keys().cloned().collect();
    let (s_add, s_rem) = set_diff(&sa, &sb);
    let wa: BTreeSet<String> = a.http_hosts.keys().cloned().collect();
    let wb: BTreeSet<String> = b.http_hosts.keys().cloned().collect();
    let (w_add, w_rem) = set_diff(&wa, &wb);
    let spa = a.service_ports();
    let spb = b.service_ports();
    let ka: BTreeSet<String> = spa.keys().cloned().collect();
    let kb: BTreeSet<String> = spb.keys().cloned().collect();
    let (port_add, port_rem) = set_diff(&ka, &kb);
    let port_changed: Vec<Value> = ka
        .intersection(&kb)
        .filter(|k| spa[*k] != spb[*k])
        .map(|k| json!({"service": k, "flows_before": spa[k].0, "flows_after": spb[k].0, "bytes_before": spa[k].1, "bytes_after": spb[k].1}))
        .collect();
    truncated |= d_add.len() > n || d_rem.len() > n;

    let cat: Vec<Value> = CATS
        .iter()
        .enumerate()
        .filter(|(i, _)| a.cat_bytes[*i] > 0 || b.cat_bytes[*i] > 0)
        .map(|(i, c)| json!({"category": c, "bytes_before": a.cat_bytes[i], "bytes_after": b.cat_bytes[i], "delta": delta(a.cat_bytes[i], b.cat_bytes[i])}))
        .collect();

    let summary = json!({
        "filter": filter_note(&f),
        "before": totals(&a),
        "after": totals(&b),
        "volume": {"packets_delta": delta(a.packets, b.packets), "bytes_delta": delta(a.bytes, b.bytes),
                   "bytes_before_human": human_bytes(a.bytes), "bytes_after_human": human_bytes(b.bytes), "by_category": cat},
        "hosts": {"added_count": h_add.len(), "removed_count": h_rem.len(), "changed_count": h_changed.len(),
                  "added": capped(&hb_sorted(&h_add, &b), n), "removed": capped(&hb_sorted(&h_rem, &a), n),
                  "changed": capped(&h_changed.iter().map(|x| x.1.clone()).collect::<Vec<_>>(), n)},
        "flows": {"added_count": f_add.len(), "removed_count": f_rem.len(), "changed_count": f_changed.len(),
                  "added": flow_list(&f_add, &b), "removed": flow_list(&f_rem, &a),
                  "changed": capped(&f_changed.iter().map(|x| x.1.clone()).collect::<Vec<_>>(), n)},
        "protocols": {"added": p_add.iter().map(|p| p.replace('/', " > ")).collect::<Vec<_>>(),
                      "removed": p_rem.iter().map(|p| p.replace('/', " > ")).collect::<Vec<_>>(), "changed": capped(&proto_rows, n)},
        "ports": {"added": port_add, "removed": port_rem, "changed": capped(&port_changed, n)},
        "dns_names": {"added_count": d_add.len(), "removed_count": d_rem.len(), "added": capped(&d_add, n), "removed": capped(&d_rem, n)},
        "tls_sni": {"added": s_add, "removed": s_rem},
        "http_hosts": {"added": w_add, "removed": w_rem},
        "identical_traffic": a.packets == b.packets && a.bytes == b.bytes && f_add.is_empty() && f_rem.is_empty() && f_changed.is_empty() && h_add.is_empty() && h_rem.is_empty(),
    });

    // before/after throughput on one relative time axis and one y scale
    let span_of = |x: &Analysis| {
        x.max_ts
            .zip(x.first_ts)
            .map(|(m, f)| m.saturating_sub(f).as_secs_f64())
            .unwrap_or(0.0)
    };
    let mut fr = charts::throughput_frame(span_of(&a).max(span_of(&b)));
    fr.ymax = Some(charts::throughput_peak(&a, fr).max(charts::throughput_peak(&b, fr)));
    let na = pa.file_name().and_then(|x| x.to_str()).unwrap_or("before");
    let nb = pb.file_name().and_then(|x| x.to_str()).unwrap_or("after");
    let mut outputs = write_svg_png(
        ctx,
        "diff-before-throughput",
        &charts::throughput_svg(&a, &format!("Before · {na}"), fr),
        w,
        Some("before"),
    )?;
    outputs.extend(write_svg_png(
        ctx,
        "diff-after-throughput",
        &charts::throughput_svg(&b, &format!("After · {nb}"), fr),
        w,
        Some("after"),
    )?);
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

// ---------------------------------------------------------------- edit

pub fn edit(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let f = filter::from_args(args)?;
    let anonymize = arg_bool(args, "anonymize", false);
    let payload_bytes = match args.get("payload_bytes") {
        Some(v) if !v.is_null() => Some(v.as_u64().ok_or_else(|| {
            FmtError::Args("`payload_bytes` must be a non-negative integer".into())
        })? as usize),
        _ => {
            if anonymize {
                Some(0)
            } else {
                None
            }
        }
    };
    if !anonymize && payload_bytes.is_none() && f.is_always() {
        return Err(FmtError::Args("nothing to do: set `anonymize`, `payload_bytes`, or a filter / time_from / time_to to trim".into()));
    }
    let src_kind = {
        let head = formats::read_head(path)?;
        crate::capture::sniff_kind(&head)
            .ok_or_else(|| FmtError::Parse("not a pcap or pcapng capture".into()))?
    };
    let kind = match arg_str(args, "format") {
        None => src_kind,
        Some("pcap") => Kind::Pcap,
        Some("pcapng") => Kind::PcapNg,
        Some(x) => {
            return Err(FmtError::Args(format!(
                "`format` must be pcap or pcapng, not `{x}`"
            )))
        }
    };
    let mut target = formats::edit_target(path, args);
    if args.get("out").is_none()
        && args.get("in_place").and_then(Value::as_bool) != Some(true)
        && kind != src_kind
    {
        target.set_extension(kind.id());
    }
    let in_place = target == path;
    let write_to = if in_place {
        path.with_extension(format!("{}.tmp-edit", kind.id()))
    } else {
        target.clone()
    };

    let mut anon = Anon::default();
    let mut payload_cut = 0u64;
    let mut transform = |fr: &Frame, d: &Decoded| -> Vec<u8> {
        let mut buf = fr.data.to_vec();
        if anonymize {
            anon.rewrite(fr.linktype, &mut buf, d);
        }
        if let Some(k) = payload_bytes {
            let n = truncate_len(d, buf.len(), k);
            if n < buf.len() {
                payload_cut += 1;
                buf.truncate(n);
            }
        }
        buf
    };
    let needs_transform = anonymize || payload_bytes.is_some();
    let res = if needs_transform {
        write_filtered(
            ctx,
            path,
            &write_to,
            kind,
            &f,
            Some(&mut transform),
            !anonymize,
        )
    } else {
        write_filtered(ctx, path, &write_to, kind, &f, None, true)
    };
    let (written, skipped, meta) = match res {
        Ok(x) => x,
        Err(e) => {
            let _ = std::fs::remove_file(&write_to);
            return Err(e);
        }
    };
    if in_place {
        std::fs::rename(&write_to, path)?;
    }
    let mut summary = json!({
        "output": target.display().to_string(),
        "format": kind.id(),
        "source_packets": meta.packets,
        "packets_written": written,
        "packets_dropped_by_filter": meta.packets.saturating_sub(written + skipped),
        "filter": filter_note(&f),
        "anonymized": anonymize,
    });
    if anonymize {
        summary["ip_addresses_remapped"] = json!(anon.hosts_mapped());
        summary["mac_addresses_remapped"] = json!(anon.macs_mapped());
        summary["note"] = json!("IPv4 → 10.0.x.y, IPv6 → fd00::n (link-local fe80::n), unicast MACs → 02:00:00:xx:xx:xx, consistently across the file; comments and interface names are dropped; checksums are updated");
    }
    if let Some(k) = payload_bytes {
        summary["payload_bytes_kept"] = json!(k);
        summary["packets_truncated"] = json!(payload_cut);
    }
    if skipped > 0 {
        summary["skipped_other_linktype"] = json!(skipped);
    }
    Ok(OpResult {
        summary,
        outputs: vec![Output::file(target)],
        truncated: false,
    })
}
