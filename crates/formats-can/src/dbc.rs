//! CAN DBC databases: inspect, query (search + raw frame decode), bit-layout render, CSV/JSON convert, structural
//! diff and byte-preserving edits.

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::db::{decode, msg_json, parse_hex_data, sig_json, values_json, Db, Msg, Sig};
use crate::dbcedit::{self, Edit};
use crate::layout::{layout_svg, mux_values};
use crate::{
    arg_list, arg_str, arg_usize, file_stem, fnum, json_num, parse_num, write_svg_png, RowSink,
};

/// CAN DBC.
pub struct DbcFormat;

static INFO: FormatInfo = FormatInfo {
    id: "dbc",
    name: "CAN DBC (Vector CAN database)",
    family: "vehicle",
    extensions: &["dbc"],
    used_for: "CAN bus decoding database: messages, signals (bit layout, scaling, units), nodes, value tables; decodes raw frames and BLF/ASC/candump logs",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff, Op::Edit],
    convert_to: &["csv", "json"],
};

const SIG_HEADERS: [&str; 17] = [
    "message",
    "id",
    "extended",
    "dlc",
    "sender",
    "signal",
    "start_bit",
    "length",
    "byte_order",
    "signed",
    "factor",
    "offset",
    "min",
    "max",
    "unit",
    "receivers",
    "mux",
];

fn sig_row(m: &Msg, s: &Sig) -> Vec<String> {
    vec![
        m.name.clone(),
        m.id_hex(),
        m.ext.to_string(),
        m.size.to_string(),
        m.sender.clone().unwrap_or_default(),
        s.name.clone(),
        s.start.to_string(),
        s.size.to_string(),
        if s.little_endian {
            "little_endian"
        } else {
            "big_endian"
        }
        .into(),
        s.signed.to_string(),
        fnum(s.factor),
        fnum(s.offset),
        fnum(s.min),
        fnum(s.max),
        s.unit.clone(),
        s.receivers.join(" "),
        s.mux.label(),
    ]
}

impl Format for DbcFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let t = String::from_utf8_lossy(head);
        let hits = ["\nBO_ ", "\nBU_:", "NS_ :", "\nBS_:", " SG_ "]
            .iter()
            .filter(|k| t.contains(*k))
            .count();
        let starts = t.trim_start().starts_with("VERSION \"");
        match (hits, starts) {
            (h, _) if h >= 2 => 95,
            (1, true) => 90,
            (_, true) => 70,
            (1, false) => 50,
            _ if crate::lower_ext_is(path, "dbc") => 20,
            _ => 0,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        let msg = json!({"type": "string", "description": "Message name or CAN id (`0x1F0`, `496`; extended ids as `0x18FEF100`)."});
        match op {
            Op::Inspect => json!({"type": "object", "properties": {
                "signals": {"type": "boolean", "default": true, "description": "Include each message's signals (start bit, length, byte order, sign, factor, offset, min/max, unit, receivers, mux, comment, value table, attributes)."},
                "message": msg,
            }}),
            Op::Query => json!({"type": "object", "properties": {
                "kind": {"type": "string", "enum": ["signals", "messages"], "default": "signals", "description": "Search signals (one row per signal) or messages."},
                "message": msg,
                "id": {"type": ["integer", "string"], "description": "CAN id filter, or with `data` the frame id to decode."},
                "signal": {"type": "string", "description": "Signal name (exact, case-insensitive) filter."},
                "node": {"type": "string", "description": "Node name: messages it sends or signals it receives."},
                "regex": {"type": "string", "description": "Case-insensitive regex matched against message and signal names, units and comments."},
                "unit": {"type": "string", "description": "Exact unit filter."},
                "data": {"type": "string", "description": "Raw payload hex (`01 A0 0F A6 60 3B D1 40` or `01A00FA6603BD140`). With `id` (or `message`) decodes the frame into physical values, honouring multiplexing and value tables."},
                "decode": {"type": "array", "description": "Several frames to decode: [{\"id\": \"0x1F0\", \"data\": \"...\"}].", "items": {"type": "object", "properties": {"id": {"type": ["integer", "string"]}, "data": {"type": "string"}}, "required": ["id", "data"]}}
            }}),
            Op::Render => json!({"type": "object", "properties": {
                "message": msg,
                "messages": {"type": "array", "items": {"type": "string"}, "description": "Several messages to render (names or ids)."},
                "mux": {"type": "integer", "description": "For multiplexed messages: only this multiplexer value (default: one image per value)."},
                "limit": {"type": "integer", "default": 8, "description": "Max layout images when no message is named."},
                "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels."}
            }}),
            Op::Convert => {
                json!({"type": "object", "description": "to=csv: one row per signal. to=json: the full database (messages, signals, nodes, value tables, attributes).", "properties": {}})
            }
            Op::Diff => json!({"type": "object", "properties": {
                "message": {"type": "string", "description": "Message to draw as the before/after layout pair (default: the first changed message)."},
                "width": {"type": "integer", "default": 1600}
            }}),
            Op::Edit => {
                json!({"type": "object", "description": "Edits are applied to the text so every untouched byte is preserved; the result is re-parsed and each edit checked before writing.",
                    "properties": {
                    "edits": {"type": "array", "description": "Edits applied in order. Each is one of: {\"op\":\"rename_signal\",\"message\",\"signal\",\"new_name\"} (also renames comment/value-table/attribute/mux references); {\"op\":\"set_signal\",\"message\",\"signal\", any of \"factor\",\"offset\",\"min\",\"max\" (numbers), \"unit\",\"comment\" (strings)}; {\"op\":\"add_value\",\"message\",\"signal\",\"value\" (integer raw value),\"label\"} (adds or relabels a value-table entry).",
                        "items": {"type": "object", "properties": {
                            "op": {"type": "string", "enum": ["rename_signal", "set_signal", "add_value"]},
                            "message": {"type": "string"}, "signal": {"type": "string"}, "new_name": {"type": "string"},
                            "factor": {"type": "number"}, "offset": {"type": "number"}, "min": {"type": "number"}, "max": {"type": "number"},
                            "unit": {"type": "string"}, "comment": {"type": "string"}, "value": {"type": "integer"}, "label": {"type": "string"}
                        }, "required": ["op", "message", "signal"]}},
                    "op": {"type": "string", "description": "Shorthand for a single edit: put its fields at top level instead of `edits`."},
                    "out": {"type": "string", "description": "Output path (default `<stem>.edited.dbc` next to the input)."},
                    "in_place": {"type": "boolean", "default": false, "description": "Overwrite the input."}
                }})
            }
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let db = Db::load(path)?;
        let with_signals = args.get("signals").and_then(Value::as_bool).unwrap_or(true);
        let only = arg_str(args, "message")
            .map(|k| {
                db.find_message(k)
                    .map(|m| m.name.clone())
                    .ok_or_else(|| FmtError::Args(format!("no message {k:?}")))
            })
            .transpose()?;
        let mut budget = ctx.max_rows;
        let mut truncated = false;
        let mut msgs = Vec::new();
        for m in db
            .msgs
            .iter()
            .filter(|m| only.as_ref().is_none_or(|n| *n == m.name))
        {
            if budget == 0 {
                truncated = true;
                break;
            }
            budget -= 1;
            let mut v = msg_json(m, false);
            if with_signals {
                let take = m.signals.len().min(budget.max(1));
                budget = budget.saturating_sub(take);
                if take < m.signals.len() {
                    truncated = true;
                }
                v["signals"] = Value::Array(m.signals.iter().take(take).map(sig_json).collect());
            }
            msgs.push(v);
        }
        let nodes: Vec<Value> = db
            .nodes
            .iter()
            .map(|n| {
                let tx = db
                    .msgs
                    .iter()
                    .filter(|m| m.sender.as_deref() == Some(n.as_str()))
                    .count();
                let rx = db
                    .msgs
                    .iter()
                    .flat_map(|m| &m.signals)
                    .filter(|s| s.receivers.iter().any(|r| r == n))
                    .count();
                let mut v = json!({"name": n, "tx_messages": tx, "rx_signals": rx});
                if let Some(c) = db.node_comments.get(n) {
                    v["comment"] = json!(c);
                }
                let attrs: Vec<(String, Value)> = db
                    .node_attrs
                    .iter()
                    .filter(|(nn, _, _)| nn == n)
                    .map(|(_, k, v)| (k.clone(), v.clone()))
                    .collect();
                if !attrs.is_empty() {
                    v["attributes"] = crate::db::attrs_json(&attrs);
                }
                v
            })
            .collect();
        let summary = json!({
            "format": "dbc",
            "version": db.version,
            "counts": {
                "nodes": db.nodes.len(),
                "messages": db.msgs.len(),
                "signals": db.signal_count(),
                "extended_id_messages": db.msgs.iter().filter(|m| m.ext).count(),
                "can_fd_messages": db.msgs.iter().filter(|m| m.size > 8).count(),
                "multiplexed_messages": db.msgs.iter().filter(|m| m.is_multiplexed()).count(),
                "signals_with_value_tables": db.msgs.iter().flat_map(|m| &m.signals).filter(|s| !s.values.is_empty()).count(),
                "float_signals": db.msgs.iter().flat_map(|m| &m.signals).filter(|s| s.float_bits.is_some()).count(),
                "value_tables": db.value_tables.len(),
                "attribute_definitions": db.attr_defs.len(),
                "environment_variables": db.env_vars.len(),
                "signal_groups": db.signal_groups,
            },
            "comment": db.db_comment,
            "bit_timing": db.bit_timing,
            "database_attributes": crate::db::attrs_json(&db.db_attrs),
            "nodes": nodes,
            "attribute_definitions": db.attr_defs,
            "value_tables": db.value_tables.iter().map(|(n, v)| json!({"name": n, "values": values_json(v)})).collect::<Vec<_>>(),
            "messages": msgs,
        });
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let db = Db::load(path)?;
        // Frame decode.
        let mut frames: Vec<(String, String)> = Vec::new();
        if let Some(arr) = args.get("decode").and_then(Value::as_array) {
            for f in arr {
                let id = f
                    .get("id")
                    .map(id_arg)
                    .ok_or_else(|| FmtError::Args("decode entries need `id`".into()))?;
                let data = f
                    .get("data")
                    .and_then(Value::as_str)
                    .ok_or_else(|| FmtError::Args("decode entries need `data`".into()))?;
                frames.push((id, data.to_string()));
            }
        }
        if let Some(data) = arg_str(args, "data") {
            let id = args
                .get("id")
                .map(id_arg)
                .or_else(|| arg_str(args, "message").map(str::to_string))
                .ok_or_else(|| FmtError::Args("`data` needs `id` or `message`".into()))?;
            frames.push((id, data.to_string()));
        }
        if !frames.is_empty() {
            let mut out = Vec::new();
            let mut rows = RowSink::new(
                ctx,
                &format!("{}-decoded", file_stem(path)),
                &["message", "id", "signal", "raw", "value", "unit", "label"],
            )?;
            for (id, data) in &frames {
                let m = db.find_message(id).ok_or_else(|| {
                    FmtError::Args(format!("no message with id/name {id:?} in the DBC"))
                })?;
                let bytes = parse_hex_data(data)?;
                let dec = decode(m, &bytes);
                let sigs: Vec<Value> = dec
                    .iter()
                    .map(|d| {
                        let mut v = json!({"signal": d.sig.name, "raw": json_num(d.raw), "value": json_num(d.value), "unit": d.sig.unit});
                        if let Some(l) = d.label {
                            v["label"] = json!(l);
                        }
                        if (d.value < d.sig.min || d.value > d.sig.max) && (d.sig.min != 0.0 || d.sig.max != 0.0) {
                            v["out_of_range"] = json!(true);
                        }
                        v
                    })
                    .collect();
                for d in &dec {
                    rows.push(vec![
                        m.name.clone(),
                        m.id_hex(),
                        d.sig.name.clone(),
                        fnum(d.raw),
                        fnum(d.value),
                        d.sig.unit.clone(),
                        d.label.unwrap_or("").into(),
                    ])?;
                }
                let mut note = Value::Null;
                if (bytes.len() as u64) < m.size {
                    note = json!(format!("payload has {} bytes, message defines {}; signals beyond the payload are skipped", bytes.len(), m.size));
                }
                out.push(json!({"message": m.name, "id": m.id_hex(), "data": bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" "), "signals": sigs, "note": note}));
            }
            let (_, outputs, _) = rows.finish(50, false)?;
            return Ok(OpResult {
                summary: json!({"decoded": out}),
                outputs,
                truncated: false,
            });
        }

        let kind = arg_str(args, "kind").unwrap_or("signals");
        let re = arg_str(args, "regex")
            .map(|r| {
                Regex::new(&format!("(?i){r}")).map_err(|e| FmtError::Args(format!("regex: {e}")))
            })
            .transpose()?;
        let mfilter = arg_str(args, "message")
            .or_else(|| arg_str(args, "id"))
            .map(str::to_string)
            .or_else(|| {
                args.get("id")
                    .and_then(|v| v.as_u64())
                    .map(|n| n.to_string())
            });
        let mfilter = mfilter
            .map(|k| {
                db.find_message(&k)
                    .map(|m| (m.id, m.ext))
                    .ok_or_else(|| FmtError::Args(format!("no message {k:?}")))
            })
            .transpose()?;
        let signal = arg_str(args, "signal");
        let node = arg_str(args, "node");
        let unit = arg_str(args, "unit");
        let stem = format!("{}-{kind}", file_stem(path));
        match kind {
            "messages" => {
                let headers = [
                    "message",
                    "id",
                    "extended",
                    "dlc",
                    "sender",
                    "signals",
                    "cycle_ms",
                    "multiplexed",
                    "comment",
                ];
                let mut sink = RowSink::new(ctx, &stem, &headers)?;
                for m in &db.msgs {
                    if mfilter.is_some_and(|k| k != (m.id, m.ext)) {
                        continue;
                    }
                    if let Some(n) = node {
                        if m.sender.as_deref() != Some(n)
                            && !m.signals.iter().any(|s| s.receivers.iter().any(|r| r == n))
                        {
                            continue;
                        }
                    }
                    if let Some(r) = &re {
                        if !r.is_match(&m.name)
                            && !m.comment.as_deref().is_some_and(|c| r.is_match(c))
                            && !m.signals.iter().any(|s| r.is_match(&s.name))
                        {
                            continue;
                        }
                    }
                    if let Some(sn) = signal {
                        if !m.signals.iter().any(|s| s.name.eq_ignore_ascii_case(sn)) {
                            continue;
                        }
                    }
                    sink.push(vec![
                        m.name.clone(),
                        m.id_hex(),
                        m.ext.to_string(),
                        m.size.to_string(),
                        m.sender.clone().unwrap_or_default(),
                        m.signals.len().to_string(),
                        m.cycle_ms().map(fnum).unwrap_or_default(),
                        m.is_multiplexed().to_string(),
                        m.comment.clone().unwrap_or_default(),
                    ])?;
                }
                let total = sink.total;
                let (rows, outputs, truncated) = sink.finish(50, false)?;
                Ok(OpResult {
                    summary: json!({"kind": "messages", "matched": total, "rows": rows}),
                    outputs,
                    truncated,
                })
            }
            "signals" => {
                let mut headers = SIG_HEADERS.to_vec();
                headers.extend(["comment", "values"]);
                let mut sink = RowSink::new(ctx, &stem, &headers)?;
                for m in &db.msgs {
                    if mfilter.is_some_and(|k| k != (m.id, m.ext)) {
                        continue;
                    }
                    for s in &m.signals {
                        if signal.is_some_and(|n| !s.name.eq_ignore_ascii_case(n)) {
                            continue;
                        }
                        if unit.is_some_and(|u| s.unit != u) {
                            continue;
                        }
                        if let Some(n) = node {
                            if m.sender.as_deref() != Some(n) && !s.receivers.iter().any(|r| r == n)
                            {
                                continue;
                            }
                        }
                        if let Some(r) = &re {
                            if !r.is_match(&s.name)
                                && !r.is_match(&m.name)
                                && !r.is_match(&s.unit)
                                && !s.comment.as_deref().is_some_and(|c| r.is_match(c))
                            {
                                continue;
                            }
                        }
                        let mut row = sig_row(m, s);
                        row.push(s.comment.clone().unwrap_or_default());
                        row.push(
                            s.values
                                .iter()
                                .map(|(k, l)| format!("{k}={l}"))
                                .collect::<Vec<_>>()
                                .join("; "),
                        );
                        sink.push(row)?;
                    }
                }
                let total = sink.total;
                let (rows, outputs, truncated) = sink.finish(50, false)?;
                Ok(OpResult {
                    summary: json!({"kind": "signals", "matched": total, "rows": rows}),
                    outputs,
                    truncated,
                })
            }
            k => Err(FmtError::Args(format!(
                "kind {k:?}: expected signals or messages"
            ))),
        }
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let db = Db::load(path)?;
        let width = arg_usize(args, "width", 1600)? as u32;
        let limit = arg_usize(args, "limit", 8)?;
        let mut keys = arg_list(args, "messages");
        if let Some(m) = arg_str(args, "message") {
            keys.insert(0, m.to_string());
        }
        if let Some(n) = args.get("message").and_then(Value::as_u64) {
            keys.insert(0, n.to_string());
        }
        let msgs: Vec<&Msg> = if keys.is_empty() {
            db.msgs.iter().take(limit).collect()
        } else {
            keys.iter()
                .map(|k| {
                    db.find_message(k)
                        .ok_or_else(|| FmtError::Args(format!("no message {k:?}")))
                })
                .collect::<Result<_, _>>()?
        };
        if msgs.is_empty() {
            return Err(FmtError::Args("the DBC has no messages to render".into()));
        }
        let mux_arg = args.get("mux").and_then(parse_num);
        let mut outputs = Vec::new();
        let mut rendered = Vec::new();
        for m in msgs {
            ctx.check_deadline()?;
            let muxes: Vec<Option<u64>> = match mux_arg {
                Some(v) => vec![Some(v)],
                None if m.is_multiplexed() => {
                    let v = mux_values(m);
                    if v.is_empty() {
                        vec![None]
                    } else {
                        v.into_iter().take(16).map(Some).collect()
                    }
                }
                None => vec![None],
            };
            for mx in muxes {
                let svg = layout_svg(m, mx, "", &[]);
                let stem = match mx {
                    Some(v) => format!("{}-mux{v}", m.name),
                    None => m.name.clone(),
                };
                let role = match mx {
                    Some(v) => format!("{}-mux-{v}", m.name),
                    None => m.name.clone(),
                };
                outputs.extend(write_svg_png(ctx, &stem, &svg, width, Some(&role))?);
                rendered.push(json!({"message": m.name, "id": m.id_hex(), "mux": mx}));
            }
        }
        let more = if keys.is_empty() && db.msgs.len() > limit {
            db.msgs.len() - limit
        } else {
            0
        };
        Ok(OpResult {
            summary: json!({"rendered": rendered, "messages_not_rendered": more, "hint": if more > 0 { "pass `message` or `messages` to pick others" } else { "" }}),
            outputs,
            truncated: more > 0,
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        _args: &Value,
    ) -> Result<OpResult, FmtError> {
        let db = Db::load(path)?;
        match to {
            "csv" => {
                let mut headers = SIG_HEADERS.to_vec();
                headers.extend(["comment", "values"]);
                let mut sink =
                    RowSink::new(ctx, &format!("{}-signals", file_stem(path)), &headers)?;
                for m in &db.msgs {
                    for s in &m.signals {
                        let mut row = sig_row(m, s);
                        row.push(s.comment.clone().unwrap_or_default());
                        row.push(
                            s.values
                                .iter()
                                .map(|(k, l)| format!("{k}={l}"))
                                .collect::<Vec<_>>()
                                .join("; "),
                        );
                        sink.push(row)?;
                    }
                }
                let total = sink.total;
                let (_, outputs, _) = sink.finish(0, true)?;
                Ok(OpResult {
                    summary: json!({"to": "csv", "rows": total, "columns": headers}),
                    outputs,
                    truncated: false,
                })
            }
            "json" => {
                let v = json!({
                    "version": db.version,
                    "nodes": db.nodes,
                    "comment": db.db_comment,
                    "database_attributes": crate::db::attrs_json(&db.db_attrs),
                    "attribute_definitions": db.attr_defs,
                    "value_tables": db.value_tables.iter().map(|(n, v)| json!({"name": n, "values": values_json(v)})).collect::<Vec<_>>(),
                    "messages": db.msgs.iter().map(|m| msg_json(m, true)).collect::<Vec<_>>(),
                });
                let p = ctx.out_path(&file_stem(path), "json");
                std::fs::write(
                    &p,
                    serde_json::to_string_pretty(&v).map_err(|e| FmtError::Other(e.to_string()))?,
                )?;
                Ok(OpResult {
                    summary: json!({"to": "json", "messages": db.msgs.len(), "signals": db.signal_count()}),
                    outputs: vec![Output::file(p)],
                    truncated: false,
                })
            }
            t => Err(FmtError::Unsupported(format!(
                "dbc → {t}: expected csv or json"
            ))),
        }
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let da = Db::load(a)?;
        let db = Db::load(b)?;
        let width = arg_usize(args, "width", 1600)? as u32;
        let ka: BTreeMap<(u32, bool), &Msg> = da.msgs.iter().map(|m| ((m.id, m.ext), m)).collect();
        let kb: BTreeMap<(u32, bool), &Msg> = db.msgs.iter().map(|m| ((m.id, m.ext), m)).collect();
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let mut changed = Vec::new();
        let mut first_changed: Option<(&Msg, &Msg, Vec<String>)> = None;
        let mut sig_counts = (0usize, 0usize, 0usize);
        for (k, m) in &ka {
            if !kb.contains_key(k) {
                removed.push(json!({"id": m.id_hex(), "name": m.name, "signals": m.signals.len()}));
            }
        }
        for (k, mb) in &kb {
            let Some(ma) = ka.get(k) else {
                added
                    .push(json!({"id": mb.id_hex(), "name": mb.name, "signals": mb.signals.len()}));
                continue;
            };
            if *ma == *mb {
                continue;
            }
            let mut fields = serde_json::Map::new();
            let mut fd = |name: &str, x: Value, y: Value| {
                if x != y {
                    fields.insert(name.into(), json!({"before": x, "after": y}));
                }
            };
            fd("name", json!(ma.name), json!(mb.name));
            fd("dlc", json!(ma.size), json!(mb.size));
            fd("sender", json!(ma.sender), json!(mb.sender));
            fd("comment", json!(ma.comment), json!(mb.comment));
            fd(
                "attributes",
                crate::db::attrs_json(&ma.attrs),
                crate::db::attrs_json(&mb.attrs),
            );
            let sa: BTreeMap<&str, &Sig> =
                ma.signals.iter().map(|s| (s.name.as_str(), s)).collect();
            let sb: BTreeMap<&str, &Sig> =
                mb.signals.iter().map(|s| (s.name.as_str(), s)).collect();
            let s_removed: Vec<&str> = sa
                .keys()
                .filter(|n| !sb.contains_key(*n))
                .copied()
                .collect();
            let s_added: Vec<&str> = sb
                .keys()
                .filter(|n| !sa.contains_key(*n))
                .copied()
                .collect();
            let mut s_changed = Vec::new();
            let mut touched: Vec<String> = s_added.iter().map(|s| s.to_string()).collect();
            for (n, x) in &sa {
                let Some(y) = sb.get(n) else { continue };
                let jx = sig_json(x);
                let jy = sig_json(y);
                let mut f = serde_json::Map::new();
                let keys: BTreeSet<&String> = jx
                    .as_object()
                    .into_iter()
                    .chain(jy.as_object())
                    .flat_map(|o| o.keys())
                    .collect();
                for key in keys {
                    let (vx, vy) = (
                        jx.get(key).cloned().unwrap_or(Value::Null),
                        jy.get(key).cloned().unwrap_or(Value::Null),
                    );
                    if vx != vy {
                        f.insert(key.clone(), json!({"before": vx, "after": vy}));
                    }
                }
                if !f.is_empty() {
                    s_changed.push(json!({"signal": n, "fields": f}));
                    touched.push(n.to_string());
                }
            }
            sig_counts.0 += s_added.len();
            sig_counts.1 += s_removed.len();
            sig_counts.2 += s_changed.len();
            if first_changed.is_none()
                || arg_str(args, "message").is_some_and(|k| {
                    k == mb.name || db.find_message(k).is_some_and(|m| m.name == mb.name)
                })
            {
                first_changed = Some((ma, mb, touched));
            }
            changed.push(json!({
                "id": mb.id_hex(), "name": mb.name, "fields": fields,
                "signals_added": s_added, "signals_removed": s_removed, "signals_changed": s_changed,
            }));
        }
        let nodes_added: Vec<&String> = db.nodes.iter().filter(|n| !da.nodes.contains(n)).collect();
        let nodes_removed: Vec<&String> =
            da.nodes.iter().filter(|n| !db.nodes.contains(n)).collect();
        let defs_a: BTreeSet<String> = da.attr_defs.iter().map(|v| v.to_string()).collect();
        let defs_b: BTreeSet<String> = db.attr_defs.iter().map(|v| v.to_string()).collect();
        let vt_a: BTreeMap<&str, &Vec<(i64, String)>> = da
            .value_tables
            .iter()
            .map(|(n, v)| (n.as_str(), v))
            .collect();
        let vt_b: BTreeMap<&str, &Vec<(i64, String)>> = db
            .value_tables
            .iter()
            .map(|(n, v)| (n.as_str(), v))
            .collect();
        let vt_changed: Vec<&str> = vt_a
            .iter()
            .filter(|(n, v)| vt_b.get(*n).is_some_and(|w| w != *v))
            .map(|(n, _)| *n)
            .collect();
        let mut outputs = Vec::new();
        // Before/after layout of the requested or first changed message; added/removed messages draw on one side.
        let pick = arg_str(args, "message");
        let pair: Option<(Option<&Msg>, Option<&Msg>, Vec<String>)> = match (pick, &first_changed) {
            (Some(k), _) => {
                let x = da.find_message(k);
                let y = db.find_message(k);
                if x.is_none() && y.is_none() {
                    return Err(FmtError::Args(format!("no message {k:?} in either DBC")));
                }
                let touched = first_changed
                    .as_ref()
                    .filter(|(_, mb, _)| y.is_some_and(|y| y.name == mb.name))
                    .map(|t| t.2.clone())
                    .unwrap_or_default();
                Some((x, y, touched))
            }
            (None, Some((x, y, t))) => Some((Some(*x), Some(*y), t.clone())),
            (None, None) => None,
        };
        if let Some((x, y, touched)) = pair {
            for (m, role, other) in [(x, "before", y), (y, "after", x)] {
                if let Some(m) = m {
                    let hl: Vec<String> = if role == "before" {
                        m.signals
                            .iter()
                            .filter(|s| other.is_none_or(|o| o.signal(&s.name) != Some(s)))
                            .map(|s| s.name.clone())
                            .collect()
                    } else {
                        touched.clone()
                    };
                    let svg = layout_svg(m, None, &format!(" · {role}"), &hl);
                    outputs.extend(write_svg_png(
                        ctx,
                        &format!("{}-{role}", m.name),
                        &svg,
                        width,
                        Some(role),
                    )?);
                }
            }
        }
        let identical = added.is_empty()
            && removed.is_empty()
            && changed.is_empty()
            && nodes_added.is_empty()
            && nodes_removed.is_empty()
            && defs_a == defs_b
            && vt_changed.is_empty();
        let n_changed = changed.len();
        let truncated = changed.len() > ctx.max_rows;
        changed.truncate(ctx.max_rows);
        Ok(OpResult {
            summary: json!({
                "identical": identical,
                "counts": {
                    "messages_added": added.len(), "messages_removed": removed.len(), "messages_changed": n_changed,
                    "signals_added": sig_counts.0, "signals_removed": sig_counts.1, "signals_changed": sig_counts.2,
                },
                "messages_added": added,
                "messages_removed": removed,
                "messages_changed": changed,
                "nodes_added": nodes_added,
                "nodes_removed": nodes_removed,
                "attribute_definitions_added": defs_b.difference(&defs_a).collect::<Vec<_>>(),
                "attribute_definitions_removed": defs_a.difference(&defs_b).collect::<Vec<_>>(),
                "value_tables_added": vt_b.keys().filter(|n| !vt_a.contains_key(*n)).collect::<Vec<_>>(),
                "value_tables_removed": vt_a.keys().filter(|n| !vt_b.contains_key(*n)).collect::<Vec<_>>(),
                "value_tables_changed": vt_changed,
            }),
            outputs,
            truncated,
        })
    }

    fn edit(&self, _ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (text, latin1) = crate::read_text(path)?;
        let db = Db::parse_text(&text)?;
        let edits: Vec<Edit> = match args.get("edits").and_then(Value::as_array) {
            Some(a) => a.iter().map(Edit::from_json).collect::<Result<_, _>>()?,
            None if args.get("op").is_some() => vec![Edit::from_json(args)?],
            None => {
                return Err(FmtError::Args(
                    "pass `edits` (a list) or a single edit with `op`".into(),
                ))
            }
        };
        if edits.is_empty() {
            return Err(FmtError::Args("`edits` is empty".into()));
        }
        let (new_text, log) = dbcedit::apply(&text, &db, &edits)?;
        dbcedit::verify(&new_text, &db, &edits)?;
        let target = formats::edit_target(path, args);
        let bytes: Vec<u8> = if latin1 {
            new_text
                .chars()
                .map(|c| if (c as u32) < 256 { c as u8 } else { b'?' })
                .collect()
        } else {
            new_text.into_bytes()
        };
        let changed_lines = {
            let a: Vec<&[u8]> = text.as_bytes().split(|&b| b == b'\n').collect();
            let b: Vec<&[u8]> = bytes.split(|&b| b == b'\n').collect();
            let same_prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
            let same_suffix = a
                .iter()
                .rev()
                .zip(b.iter().rev())
                .take_while(|(x, y)| x == y)
                .count();
            json!({"lines_before": a.len(), "lines_after": b.len(), "unchanged_prefix_lines": same_prefix, "unchanged_suffix_lines": same_suffix})
        };
        std::fs::write(&target, &bytes)?;
        let mut out = Output::file(&target);
        out.mime = "text/plain".into();
        out.kind = formats::OutputKind::Text;
        Ok(OpResult {
            summary: json!({"written": target, "edits": log, "reparsed": true, "text": changed_lines, "encoding": if latin1 { "latin-1" } else { "utf-8" }}),
            outputs: vec![out],
            truncated: false,
        })
    }
}

/// An id argument as a lookup key string.
fn id_arg(v: &Value) -> String {
    match v {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
