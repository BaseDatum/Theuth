//! Intel HEX, Motorola S-record and raw binary images.

use crate::mapsvg::{self, Block, Lane};
use crate::memimg::{self, diff_images, preview, range_str, Change, MemImage, Start};
use crate::{
    arg_bool, arg_num, arg_str, arg_usize, file_stem, hex, human, rows_result, write_svg_png,
};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use serde_json::{json, Value};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Ihex,
    Srec,
    Bin,
}

pub struct IhexFormat;
pub struct SrecFormat;
pub struct BinFormat;

static IHEX_INFO: FormatInfo = FormatInfo {
    id: "ihex",
    name: "Intel HEX firmware image",
    family: "firmware",
    extensions: &["hex", "ihex", "ihx", "h86", "a43", "a90"],
    used_for: "Microcontroller flash images: address ranges, checksums, start address; convert to S-record/bin; byte diff",
    ops: &[Op::Inspect, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["srec", "bin", "hex"],
};

static SREC_INFO: FormatInfo = FormatInfo {
    id: "srec",
    name: "Motorola S-record firmware image",
    family: "firmware",
    extensions: &["srec", "s19", "s28", "s37", "mot", "s", "sx", "mhx", "exo"],
    used_for: "Microcontroller flash images: address ranges, checksums, start address; convert to Intel HEX/bin; byte diff",
    ops: &[Op::Inspect, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["hex", "bin", "srec"],
};

static BIN_INFO: FormatInfo = FormatInfo {
    id: "bin",
    name: "Raw binary firmware image",
    family: "firmware",
    extensions: &["bin"],
    used_for: "Flat flash dumps: size, CRC-32, Cortex-M vector table guess; convert to Intel HEX/S-record at a base address; byte diff",
    ops: &[Op::Inspect, Op::Convert, Op::Diff],
    convert_to: &["hex", "srec"],
};

fn load(kind: Kind, path: &Path, args: &Value) -> Result<MemImage, FmtError> {
    match kind {
        Kind::Ihex => memimg::parse_ihex(&String::from_utf8_lossy(&std::fs::read(path)?)),
        Kind::Srec => memimg::parse_srec(&String::from_utf8_lossy(&std::fs::read(path)?)),
        Kind::Bin => {
            let base = arg_num(args, "base_address")?.unwrap_or(0);
            let meta = std::fs::metadata(path)?;
            if meta.len() > 1 << 30 {
                return Err(FmtError::TooLarge(format!(
                    "{} raw binary; limit is 1 GiB",
                    human(meta.len())
                )));
            }
            Ok(memimg::from_bin(std::fs::read(path)?, base))
        }
    }
}

fn start_json(s: Option<Start>) -> Value {
    match s {
        None => Value::Null,
        Some(Start::Linear(a)) => json!({"kind": "linear", "address": hex(a)}),
        Some(Start::Segment { cs, ip }) => {
            json!({"kind": "segment", "cs": format!("{cs:#06x}"), "ip": format!("{ip:#06x}"), "linear": hex(((cs as u64) << 4) + ip as u64)})
        }
    }
}

/// Cortex-M images begin with the initial stack pointer and the Thumb reset vector.
fn vector_table_guess(img: &MemImage) -> Value {
    let Some(base) = img.min_addr() else {
        return Value::Null;
    };
    let (Some(sp), Some(reset)) = (img.read_u32_le(base), img.read_u32_le(base + 4)) else {
        return Value::Null;
    };
    let sp_ok = (0x1000_0000..=0x3FFF_FFFF).contains(&sp) && sp % 4 == 0;
    let reset_ok = reset & 1 == 1
        && (reset as u64) > base
        && (reset as u64) < img.end_addr().unwrap_or(0) + 0x1000_0000;
    if sp_ok && reset_ok {
        json!({"likely_cortex_m": true, "initial_sp": hex(sp as u64), "reset_handler": hex((reset & !1) as u64)})
    } else {
        Value::Null
    }
}

fn inspect_img(ctx: &Ctx, kind: Kind, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let img = load(kind, path, args)?;
    let total_ranges = img.chunks.len();
    let ranges: Vec<Value> = img
        .chunks
        .iter()
        .take(ctx.max_rows)
        .map(|(a, d)| json!({"start": hex(*a), "end": hex(a + d.len() as u64), "size": d.len(), "size_h": human(d.len() as u64)}))
        .collect();
    let span = img.end_addr().unwrap_or(0) - img.min_addr().unwrap_or(0);
    let mut summary = json!({
        "format": match kind { Kind::Ihex => "ihex", Kind::Srec => "srec", Kind::Bin => "bin" },
        "file_bytes": std::fs::metadata(path)?.len(),
        "data_bytes": img.total_bytes(),
        "data_bytes_h": human(img.total_bytes()),
        "range_count": total_ranges,
        "lowest_address": img.min_addr().map(hex),
        "end_address": img.end_addr().map(hex),
        "span_bytes": span,
        "fill_ratio": if span > 0 { (img.total_bytes() as f64 / span as f64 * 1000.0).round() / 1000.0 } else { 0.0 },
        "ranges": ranges,
        "start_address": start_json(img.start),
        "crc32": format!("{:#010x}", img.crc32()),
        "byte_sum32": format!("{:#010x}", img.byte_sum() as u32),
        "vector_table": vector_table_guess(&img),
    });
    if kind != Kind::Bin {
        summary["records"] = json!(img.records);
        summary["record_checksums_ok"] = json!(img.bad.is_empty());
        summary["bad_records"] = json!(img
            .bad
            .iter()
            .take(50)
            .map(|b| json!({"line": b.line, "reason": b.reason}))
            .collect::<Vec<_>>());
        summary["bad_record_count"] = json!(img.bad.len());
        summary["overlapping_bytes"] = json!(img.overlap_bytes);
    }
    if kind == Kind::Srec {
        summary["header"] = json!(img.header);
        let data_recs: usize = ["S1", "S2", "S3"]
            .iter()
            .map(|k| img.records.get(*k).copied().unwrap_or(0))
            .sum();
        summary["declared_record_count"] = json!(img.declared_count);
        summary["record_count_ok"] = json!(img.declared_count.map(|c| c as usize == data_recs));
    }
    if kind == Kind::Bin {
        let d = img.chunks.values().next().map(|v| &v[..]).unwrap_or(&[]);
        let trailing_ff = d.iter().rev().take_while(|&&b| b == 0xFF).count();
        let trailing_00 = d.iter().rev().take_while(|&&b| b == 0x00).count();
        summary["trailing_erased_0xff"] = json!(trailing_ff);
        summary["trailing_zero"] = json!(trailing_00);
        summary["base_address"] = json!(hex(arg_num(args, "base_address")?.unwrap_or(0)));
    }
    Ok(OpResult {
        summary,
        outputs: vec![],
        truncated: total_ranges > ctx.max_rows,
    })
}

fn render_img(ctx: &Ctx, kind: Kind, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let img = load(kind, path, args)?;
    if img.chunks.is_empty() {
        return Err(FmtError::Parse("image holds no data".into()));
    }
    let width = arg_usize(args, "width", 1600)? as u32;
    let blocks: Vec<Block> = img
        .chunks
        .iter()
        .take(400)
        .map(|(a, d)| Block {
            start: *a,
            size: d.len() as u64,
            label: range_str(*a, d.len() as u64),
            sub: String::new(),
            fill: mapsvg::CODE.0,
            stroke: mapsvg::CODE.1,
        })
        .collect();
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("image");
    let sub = format!(
        "{} in {} range(s) · start {} · CRC-32 {:#010x}",
        human(img.total_bytes()),
        img.chunks.len(),
        img.start
            .map(|s| hex(s.linear()))
            .unwrap_or_else(|| "none".into()),
        img.crc32()
    );
    let svg = mapsvg::memory_map_svg(
        name,
        &sub,
        &[Lane {
            title: "Data ranges".into(),
            weight: 1.0,
            blocks,
        }],
        &[],
    );
    let outputs = write_svg_png(ctx, &format!("{}-map", file_stem(path)), &svg, width, None)?;
    Ok(OpResult {
        summary: json!({"ranges_drawn": img.chunks.len().min(400), "range_count": img.chunks.len()}),
        outputs,
        truncated: img.chunks.len() > 400,
    })
}

pub(crate) fn write_image(
    ctx: &Ctx,
    img: &MemImage,
    stem: &str,
    to: &str,
    args: &Value,
) -> Result<OpResult, FmtError> {
    let mut img = img.clone();
    if let (Some(f), t) = (arg_num(args, "from")?, arg_num(args, "to")?) {
        img = img.clip(f, t.unwrap_or(u64::MAX));
    } else if let Some(t) = arg_num(args, "to")? {
        img = img.clip(0, t);
    }
    if let Some(s) = arg_num(args, "start_address")? {
        img.start = Some(Start::Linear(s));
    }
    if img.chunks.is_empty() {
        return Err(FmtError::Args(
            "no data in the selected address range".into(),
        ));
    }
    let record_len = arg_usize(args, "record_len", if to == "hex" { 16 } else { 32 })?;
    let lo = img.min_addr().unwrap_or(0);
    let hi = img.end_addr().unwrap_or(0);
    let (path, extra) = match to {
        "hex" | "ihex" => {
            let p = ctx.out_path(stem, "hex");
            std::fs::write(&p, memimg::write_ihex(&img, record_len)?)?;
            (p, json!({}))
        }
        "srec" | "s19" | "s28" | "s37" | "mot" => {
            let p = ctx.out_path(stem, if to == "srec" { "srec" } else { to });
            let header = arg_str(args, "header").unwrap_or(stem);
            std::fs::write(&p, memimg::write_srec(&img, record_len, header)?)?;
            (p, json!({}))
        }
        "bin" => {
            let fill = arg_num(args, "fill")?.unwrap_or(0xFF);
            if fill > 0xFF {
                return Err(FmtError::Args("`fill` must be a byte (0..255)".into()));
            }
            let span = hi - lo;
            let max = arg_num(args, "max_bytes")?.unwrap_or(256 << 20);
            if span > max {
                return Err(FmtError::TooLarge(format!(
                    "flat binary would span {} ({}..{}); pass `from`/`to` to pick one region or raise `max_bytes`",
                    human(span),
                    hex(lo),
                    hex(hi)
                )));
            }
            let p = ctx.out_path(stem, "bin");
            std::fs::write(&p, img.flatten(lo, hi, fill as u8))?;
            let gaps = img.chunks.len().saturating_sub(1);
            (
                p,
                json!({"base_address": hex(lo), "filled_gaps": gaps, "fill": format!("{fill:#04x}"),
                       "note": "a raw binary has no addresses: reload it with base_address set to base_address"}),
            )
        }
        other => {
            return Err(FmtError::Unsupported(format!(
                "convert to `{other}`; targets: hex, srec, bin"
            )))
        }
    };
    let mut summary = json!({
        "written": path.display().to_string(),
        "to": to,
        "data_bytes": img.total_bytes(),
        "ranges": img.chunks.len(),
        "lowest_address": hex(lo),
        "end_address": hex(hi),
        "start_address": start_json(img.start),
        "crc32": format!("{:#010x}", img.crc32()),
    });
    if let (Value::Object(m), Value::Object(e)) = (&mut summary, extra) {
        m.extend(e);
    }
    Ok(OpResult {
        summary,
        outputs: vec![Output::file(path)],
        truncated: false,
    })
}

fn convert_img(
    ctx: &Ctx,
    kind: Kind,
    path: &Path,
    to: &str,
    args: &Value,
) -> Result<OpResult, FmtError> {
    if kind == Kind::Bin && arg_num(args, "base_address")?.is_none() && to != "bin" {
        return Err(FmtError::Args(
            "raw binaries carry no address: pass `base_address` (e.g. \"0x08000000\") for the first byte".into(),
        ));
    }
    let img = load(kind, path, args)?;
    write_image(ctx, &img, &file_stem(path), to, args)
}

pub(crate) fn diff_mem(
    ctx: &Ctx,
    a: &MemImage,
    b: &MemImage,
    names: (&str, &str),
    args: &Value,
) -> Result<OpResult, FmtError> {
    let changes = diff_images(a, b);
    let mut counts = [0u64; 3];
    let mut rows = Vec::new();
    for &(s, len, c) in &changes {
        counts[c as usize] += len;
        rows.push(vec![
            c.as_str().to_string(),
            hex(s),
            hex(s + len),
            len.to_string(),
            if c == Change::Added {
                String::new()
            } else {
                preview(a, s, len, 16)
            },
            if c == Change::Removed {
                String::new()
            } else {
                preview(b, s, len, 16)
            },
        ]);
    }
    let (rows_json, mut outputs, truncated) = rows_result(
        ctx,
        "byte-diff",
        &["change", "start", "end", "bytes", "before", "after"],
        rows,
        false,
    )?;
    let identical = changes.is_empty();
    let mut summary = json!({
        "identical": identical,
        "before": {"data_bytes": a.total_bytes(), "ranges": a.chunks.len(), "crc32": format!("{:#010x}", a.crc32()), "start_address": start_json(a.start)},
        "after": {"data_bytes": b.total_bytes(), "ranges": b.chunks.len(), "crc32": format!("{:#010x}", b.crc32()), "start_address": start_json(b.start)},
        "start_address_changed": a.start != b.start,
        "bytes_added": counts[Change::Added as usize],
        "bytes_removed": counts[Change::Removed as usize],
        "bytes_changed": counts[Change::Changed as usize],
        "change_ranges": changes.len(),
        "changes": rows_json,
    });
    if arg_bool(args, "visual", true) && !identical {
        let width = arg_usize(args, "width", 1600)? as u32;
        // For the picture, fold same-kind change ranges separated by small gaps into one mark.
        let span = a.end_addr().max(b.end_addr()).unwrap_or(0)
            - a.min_addr().min(b.min_addr()).unwrap_or(0);
        let join_gap = (span / 100).max(32);
        let mut vis: Vec<(u64, u64, Change, usize)> = Vec::new();
        for &(s, len, c) in &changes {
            match vis.last_mut() {
                Some(v) if v.2 == c && s <= v.0 + v.1 + join_gap => {
                    v.1 = s + len - v.0;
                    v.3 += 1;
                }
                _ => vis.push((s, len, c, 1)),
            }
        }
        let lane_for = |img: &MemImage, other_kind: Change| -> Vec<Lane> {
            let data = img
                .chunks
                .iter()
                .take(300)
                .map(|(s, d)| Block {
                    start: *s,
                    size: d.len() as u64,
                    label: range_str(*s, d.len() as u64),
                    sub: String::new(),
                    fill: mapsvg::OTHER.0,
                    stroke: mapsvg::OTHER.1,
                })
                .collect();
            let marks = vis
                .iter()
                .filter(|c| c.2 == Change::Changed || c.2 == other_kind)
                .take(300)
                .map(|&(s, len, c, n)| {
                    let (f, st) = match c {
                        Change::Added => mapsvg::ADDED,
                        Change::Removed => mapsvg::REMOVED,
                        Change::Changed => mapsvg::CHANGED,
                    };
                    let label = if n > 1 {
                        format!("{} ×{n}", c.as_str())
                    } else {
                        c.as_str().into()
                    };
                    Block {
                        start: s,
                        size: len,
                        label,
                        sub: range_str(s, len),
                        fill: f,
                        stroke: st,
                    }
                })
                .collect();
            vec![
                Lane {
                    title: "Data ranges".into(),
                    weight: 1.0,
                    blocks: data,
                },
                Lane {
                    title: "Differences".into(),
                    weight: 1.0,
                    blocks: marks,
                },
            ]
        };
        let legend = vec![
            ("added".to_string(), mapsvg::ADDED.0, mapsvg::ADDED.1),
            ("removed".to_string(), mapsvg::REMOVED.0, mapsvg::REMOVED.1),
            ("changed".to_string(), mapsvg::CHANGED.0, mapsvg::CHANGED.1),
        ];
        let sub = format!(
            "+{} added · −{} removed · {} changed",
            human(counts[0]),
            human(counts[1]),
            human(counts[2])
        );
        let (la, lb) = (lane_for(a, Change::Removed), lane_for(b, Change::Added));
        let svg_a = mapsvg::memory_map_svg_aligned(
            &format!("Before: {}", names.0),
            &sub,
            &la,
            &legend,
            &lb,
        );
        let svg_b =
            mapsvg::memory_map_svg_aligned(&format!("After: {}", names.1), &sub, &lb, &legend, &la);
        let mut o = write_svg_png(ctx, "diff-before", &svg_a, width, Some("before"))?;
        o.extend(write_svg_png(
            ctx,
            "diff-after",
            &svg_b,
            width,
            Some("after"),
        )?);
        o.append(&mut outputs);
        outputs = o;
    }
    if let Some(m) = summary.as_object_mut() {
        m.insert(
            "note".into(),
            json!("byte ranges compare memory contents by address; record layout is ignored"),
        );
    }
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

/// Load any memory-image-like file (hex, srec, bin, ELF load segments) for cross-format diffs.
pub(crate) fn load_any(path: &Path, args: &Value) -> Result<MemImage, FmtError> {
    let head = formats::read_head(path)?;
    if head.starts_with(b"\x7fELF") {
        return crate::elf::load_image(path);
    }
    let ext = crate::lower_ext(path);
    if head.first() == Some(&b':') {
        load(Kind::Ihex, path, args)
    } else if head.first() == Some(&b'S') && head.get(1).is_some_and(u8::is_ascii_digit) {
        load(Kind::Srec, path, args)
    } else if ext == "bin" || ext.is_empty() {
        load(Kind::Bin, path, args)
    } else {
        Err(FmtError::Parse(format!(
            "{} is not a HEX, S-record, ELF or bin image",
            path.display()
        )))
    }
}

fn diff_img(ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let ia = load_any(a, args)?;
    let ib = load_any(b, args)?;
    let na = a.file_name().and_then(|n| n.to_str()).unwrap_or("a");
    let nb = b.file_name().and_then(|n| n.to_str()).unwrap_or("b");
    diff_mem(ctx, &ia, &ib, (na, nb), args)
}

fn schema(kind: Kind, op: Op) -> Value {
    let base = json!({"base_address": {"type": ["string", "integer"], "description": "Address of the first byte of the raw binary (e.g. \"0x08000000\"). Required to convert a .bin; default 0 elsewhere."}});
    let width = json!({"type": "integer", "default": 1600, "description": "PNG width in pixels"});
    let mut props = match op {
        Op::Inspect => json!({}),
        Op::Render => json!({"width": width}),
        Op::Convert => json!({
            "from": {"type": ["string", "integer"], "description": "Only export bytes at or above this address (hex string or integer)"},
            "to": {"type": ["string", "integer"], "description": "Only export bytes below this address"},
            "record_len": {"type": "integer", "description": "Data bytes per record (HEX default 16, S-record default 32)"},
            "fill": {"type": ["string", "integer"], "default": "0xFF", "description": "Gap fill byte for bin output"},
            "max_bytes": {"type": "integer", "default": 268435456, "description": "Refuse bin outputs spanning more than this many bytes"},
            "start_address": {"type": ["string", "integer"], "description": "Override the execution start address written to HEX/S-record"},
            "header": {"type": "string", "description": "S0 header text for S-record output (default: input file stem)"}
        }),
        Op::Diff => json!({
            "visual": {"type": "boolean", "default": true, "description": "Write before/after address-map PNGs highlighting changed ranges"},
            "width": width
        }),
        _ => json!({}),
    };
    if kind == Kind::Bin {
        props
            .as_object_mut()
            .unwrap()
            .extend(base.as_object().unwrap().clone());
    }
    let mut s = json!({"type": "object", "properties": props, "additionalProperties": false});
    if op == Op::Diff {
        s["description"] = json!("Byte-range diff by address. The other file may be Intel HEX, S-record, raw bin (base_address applies to both) or ELF (load segments).");
    }
    s
}

fn text_sniff(head: &[u8], ihex: bool) -> bool {
    let line = head
        .split(|&b| b == b'\n')
        .find(|l| !l.iter().all(u8::is_ascii_whitespace));
    let Some(line) = line else { return false };
    let line: Vec<u8> = line
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if ihex {
        line.len() >= 11 && line[0] == b':' && line[1..].iter().all(u8::is_ascii_hexdigit)
    } else {
        line.len() >= 8
            && line[0] == b'S'
            && line[1].is_ascii_digit()
            && line[2..].iter().all(u8::is_ascii_hexdigit)
    }
}

macro_rules! image_format {
    ($t:ty, $kind:expr, $info:expr, $sniff:expr) => {
        impl Format for $t {
            fn info(&self) -> &'static FormatInfo {
                &$info
            }
            fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
                let f: fn(&Path, &[u8]) -> u8 = $sniff;
                f(path, head)
            }
            fn args_schema(&self, op: Op) -> Value {
                schema($kind, op)
            }
            fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
                inspect_img(ctx, $kind, path, args)
            }
            fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
                if $kind == Kind::Bin {
                    return Err(FmtError::Unsupported(
                        "render of raw binaries; convert to hex first".into(),
                    ));
                }
                render_img(ctx, $kind, path, args)
            }
            fn convert(
                &self,
                ctx: &Ctx,
                path: &Path,
                to: &str,
                args: &Value,
            ) -> Result<OpResult, FmtError> {
                convert_img(ctx, $kind, path, to, args)
            }
            fn diff(
                &self,
                ctx: &Ctx,
                a: &Path,
                b: &Path,
                args: &Value,
            ) -> Result<OpResult, FmtError> {
                diff_img(ctx, a, b, args)
            }
        }
    };
}

image_format!(IhexFormat, Kind::Ihex, IHEX_INFO, |path, head| {
    let ext = crate::lower_ext(path);
    match (
        text_sniff(head, true),
        IHEX_INFO.extensions.contains(&ext.as_str()),
    ) {
        (true, true) => 100,
        (true, false) => 80,
        (false, true) => 5,
        _ => 0,
    }
});

image_format!(SrecFormat, Kind::Srec, SREC_INFO, |path, head| {
    let ext = crate::lower_ext(path);
    match (
        text_sniff(head, false),
        SREC_INFO.extensions.contains(&ext.as_str()),
    ) {
        (true, true) => 100,
        (true, false) => 75,
        (false, true) => 5,
        _ => 0,
    }
});

image_format!(BinFormat, Kind::Bin, BIN_INFO, |path, _head| {
    if crate::lower_ext(path) == "bin" {
        10
    } else {
        0
    }
});
