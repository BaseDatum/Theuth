//! CMSIS-SVD device descriptions (read-only) via svd-parser.

use crate::mapsvg::{self, Block, Lane};
use crate::{arg_bool, arg_num, arg_str, arg_usize, file_stem, hex, rows_result, write_svg_png};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use svd_parser::svd::{self, Access};

pub struct SvdFormat;

static INFO: FormatInfo = FormatInfo {
    id: "svd",
    name: "CMSIS-SVD System View Description",
    family: "firmware",
    extensions: &["svd"],
    used_for: "Microcontroller register maps: peripherals and base addresses, registers/fields with reset values and access, address lookup, value decoding, register diff",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["csv"],
};

#[derive(Debug, Clone, PartialEq)]
struct Fld {
    name: String,
    lsb: u32,
    msb: u32,
    access: String,
    desc: String,
    enums: Vec<(u64, String)>,
}

#[derive(Debug, Clone)]
struct Reg {
    name: String,
    addr: u64,
    offset: u64,
    size: u32,
    access: String,
    reset: Option<u64>,
    reset_mask: Option<u64>,
    desc: String,
    fields: Vec<Fld>,
}

#[derive(Debug, Clone)]
struct Periph {
    name: String,
    group: String,
    base: u64,
    span: u64,
    desc: String,
    derived_from: Option<String>,
    interrupts: Vec<(String, u32)>,
    regs: Vec<Reg>,
}

struct Dev {
    name: String,
    vendor: Option<String>,
    version: String,
    description: String,
    series: Option<String>,
    width: u32,
    address_unit_bits: u32,
    cpu: Value,
    periphs: Vec<Periph>,
}

fn access_str(a: Option<Access>) -> String {
    match a {
        Some(Access::ReadOnly) => "read-only",
        Some(Access::WriteOnly) => "write-only",
        Some(Access::ReadWrite) | None => "read-write",
        Some(Access::WriteOnce) => "writeOnce",
        Some(Access::ReadWriteOnce) => "read-writeOnce",
    }
    .into()
}

fn one_line(s: &Option<String>) -> String {
    s.as_deref()
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn load(path: &Path) -> Result<Dev, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > 256 << 20 {
        return Err(FmtError::TooLarge(format!(
            "{len} byte SVD; limit is 256 MiB"
        )));
    }
    let xml = std::fs::read_to_string(path)
        .map_err(|e| FmtError::Parse(format!("SVD is not UTF-8 text: {e}")))?;
    let mut cfg = svd_parser::Config::default();
    cfg.validate_level = svd::ValidateLevel::Disabled;
    let raw =
        svd_parser::parse_with_config(&xml, &cfg).map_err(|e| FmtError::Parse(format!("{e:#}")))?;
    let derived: BTreeMap<String, String> = raw
        .peripherals
        .iter()
        .filter_map(|p| p.derived_from.clone().map(|d| (p.name.clone(), d)))
        .collect();
    let mut dev = svd_parser::expand(&raw)
        .map_err(|e| FmtError::Parse(format!("expanding derivedFrom/arrays: {e:#}")))?;
    svd_parser::expand_properties(&mut dev);
    let default_size = dev.default_register_properties.size.unwrap_or(32);
    let mut periphs = Vec::new();
    for p in &dev.peripherals {
        let mut regs = Vec::new();
        for r in p.all_registers() {
            let size = r.properties.size.unwrap_or(default_size);
            let mut fields: Vec<Fld> = r
                .fields()
                .map(|f| Fld {
                    name: f.name.clone(),
                    lsb: f.bit_range.lsb(),
                    msb: f.bit_range.msb(),
                    access: access_str(f.access.or(r.properties.access)),
                    desc: one_line(&f.description),
                    enums: f
                        .enumerated_values
                        .iter()
                        .flat_map(|ev| ev.values.iter())
                        .filter_map(|v| v.value.map(|x| (x, v.name.clone())))
                        .collect(),
                })
                .collect();
            fields.sort_by_key(|f| f.lsb);
            regs.push(Reg {
                name: r.name.clone(),
                addr: p.base_address + r.address_offset as u64,
                offset: r.address_offset as u64,
                size,
                access: access_str(r.properties.access),
                reset: r.properties.reset_value,
                reset_mask: r.properties.reset_mask,
                desc: one_line(&r.description),
                fields,
            });
        }
        regs.sort_by(|a, b| a.offset.cmp(&b.offset).then(a.name.cmp(&b.name)));
        let block_span = p
            .address_block
            .as_ref()
            .and_then(|bs| bs.iter().map(|b| b.offset as u64 + b.size as u64).max())
            .unwrap_or(0);
        let reg_span = regs
            .iter()
            .map(|r| r.offset + (r.size as u64).div_ceil(8))
            .max()
            .unwrap_or(0);
        periphs.push(Periph {
            name: p.name.clone(),
            group: p.group_name.clone().unwrap_or_default(),
            base: p.base_address,
            span: block_span.max(reg_span),
            desc: one_line(&p.description),
            derived_from: derived.get(&p.name).cloned(),
            interrupts: p
                .interrupt
                .iter()
                .map(|i| (i.name.clone(), i.value))
                .collect(),
            regs,
        });
    }
    periphs.sort_by(|a, b| a.base.cmp(&b.base).then(a.name.cmp(&b.name)));
    let cpu = dev
        .cpu
        .as_ref()
        .map(|c| {
            json!({
                "name": c.name, "revision": c.revision, "endian": format!("{:?}", c.endian).to_lowercase(),
                "mpu": c.mpu_present, "fpu": c.fpu_present, "fpu_double_precision": c.fpu_double_precision,
                "dsp": c.dsp_present, "icache": c.icache_present, "dcache": c.dcache_present,
                "vtor": c.vtor_present, "nvic_priority_bits": c.nvic_priority_bits,
                "vendor_systick": c.has_vendor_systick, "device_num_interrupts": c.device_num_interrupts,
            })
        })
        .unwrap_or(Value::Null);
    Ok(Dev {
        name: dev.name.clone(),
        vendor: dev.vendor.clone(),
        version: dev.version.clone(),
        description: one_line(&Some(dev.description.clone())),
        series: dev.series.clone(),
        width: dev.width,
        address_unit_bits: dev.address_unit_bits,
        cpu,
        periphs,
    })
}

fn reset_str(v: Option<u64>, size: u32) -> String {
    match v {
        Some(v) => format!("{:#0w$x}", v, w = (size.div_ceil(4) as usize).max(1) + 2),
        None => String::new(),
    }
}

fn bits(f: &Fld) -> String {
    if f.msb == f.lsb {
        format!("[{}]", f.lsb)
    } else {
        format!("[{}:{}]", f.msb, f.lsb)
    }
}

fn enums_str(f: &Fld) -> String {
    f.enums
        .iter()
        .map(|(v, n)| format!("{v}={n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn inspect(ctx: &Ctx, path: &Path) -> Result<OpResult, FmtError> {
    let d = load(path)?;
    let regs: usize = d.periphs.iter().map(|p| p.regs.len()).sum();
    let fields: usize = d
        .periphs
        .iter()
        .flat_map(|p| p.regs.iter())
        .map(|r| r.fields.len())
        .sum();
    let mut irqs: Vec<(u32, String)> = d
        .periphs
        .iter()
        .flat_map(|p| p.interrupts.iter().map(|(n, v)| (*v, n.clone())))
        .collect();
    irqs.sort();
    irqs.dedup();
    let mut groups: BTreeMap<&str, usize> = BTreeMap::new();
    for p in &d.periphs {
        *groups
            .entry(if p.group.is_empty() {
                "(none)"
            } else {
                &p.group
            })
            .or_default() += 1;
    }
    let periphs: Vec<Value> = d
        .periphs
        .iter()
        .take(ctx.max_rows)
        .map(|p| {
            json!({"name": p.name, "base": hex(p.base), "size": p.span, "group": p.group, "registers": p.regs.len(),
                   "interrupts": p.interrupts.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>(),
                   "derived_from": p.derived_from, "description": p.desc})
        })
        .collect();
    let summary = json!({
        "device": d.name, "vendor": d.vendor, "series": d.series, "version": d.version, "description": d.description,
        "width": d.width, "address_unit_bits": d.address_unit_bits, "cpu": d.cpu,
        "peripheral_count": d.periphs.len(), "register_count": regs, "field_count": fields,
        "interrupt_count": irqs.len(),
        "address_range": {"lowest": d.periphs.first().map(|p| hex(p.base)), "highest_end": d.periphs.iter().map(|p| p.base + p.span).max().map(hex)},
        "groups": groups,
        "peripherals": periphs,
        "interrupts": irqs.iter().take(ctx.max_rows).map(|(v, n)| json!({"irq": v, "name": n})).collect::<Vec<_>>(),
    });
    Ok(OpResult {
        summary,
        outputs: vec![],
        truncated: d.periphs.len() > ctx.max_rows || irqs.len() > ctx.max_rows,
    })
}

fn find_periph<'a>(d: &'a Dev, name: &str) -> Result<&'a Periph, FmtError> {
    d.periphs
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| {
            let mut close: Vec<&str> = d
                .periphs
                .iter()
                .map(|p| p.name.as_str())
                .filter(|n| {
                    n.to_ascii_lowercase()
                        .contains(&name.to_ascii_lowercase()[..name.len().min(3)])
                })
                .take(10)
                .collect();
            if close.is_empty() {
                close = d.periphs.iter().map(|p| p.name.as_str()).take(20).collect();
            }
            FmtError::Args(format!(
                "no peripheral `{name}`; candidates: {}",
                close.join(", ")
            ))
        })
}

fn field_rows(p: &Periph, r: &Reg) -> Vec<Vec<String>> {
    if r.fields.is_empty() {
        return vec![vec![
            p.name.clone(),
            r.name.clone(),
            hex(r.addr),
            format!("{:#x}", r.offset),
            r.size.to_string(),
            r.access.clone(),
            reset_str(r.reset, r.size),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            r.desc.clone(),
        ]];
    }
    r.fields
        .iter()
        .map(|f| {
            vec![
                p.name.clone(),
                r.name.clone(),
                hex(r.addr),
                format!("{:#x}", r.offset),
                r.size.to_string(),
                r.access.clone(),
                reset_str(r.reset, r.size),
                f.name.clone(),
                bits(f),
                f.access.clone(),
                enums_str(f),
                f.desc.clone(),
            ]
        })
        .collect()
}

const FIELD_HEADERS: [&str; 12] = [
    "peripheral",
    "register",
    "address",
    "offset",
    "size",
    "access",
    "reset",
    "field",
    "bits",
    "field_access",
    "values",
    "description",
];
const REG_HEADERS: [&str; 10] = [
    "peripheral",
    "register",
    "address",
    "offset",
    "size",
    "access",
    "reset",
    "reset_mask",
    "fields",
    "description",
];

fn reg_row(p: &Periph, r: &Reg) -> Vec<String> {
    vec![
        p.name.clone(),
        r.name.clone(),
        hex(r.addr),
        format!("{:#x}", r.offset),
        r.size.to_string(),
        r.access.clone(),
        reset_str(r.reset, r.size),
        reset_str(r.reset_mask, r.size),
        r.fields.len().to_string(),
        r.desc.clone(),
    ]
}

fn decode(r: &Reg, value: u64) -> Value {
    let fields: Vec<Value> = r
        .fields
        .iter()
        .map(|f| {
            let w = f.msb - f.lsb + 1;
            let mask = if w >= 64 { u64::MAX } else { (1u64 << w) - 1 };
            let v = (value >> f.lsb) & mask;
            json!({"field": f.name, "bits": bits(f), "value": v, "hex": format!("{v:#x}"),
                   "meaning": f.enums.iter().find(|(x, _)| *x == v).map(|(_, n)| n.clone())})
        })
        .collect();
    json!({"register": r.name, "value": format!("{value:#x}"), "fields": fields})
}

fn query(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let d = load(path)?;
    let with_fields = arg_bool(args, "fields", true);
    let headers: &[&str] = if with_fields {
        &FIELD_HEADERS
    } else {
        &REG_HEADERS
    };
    let rows_of = |p: &Periph, r: &Reg| {
        if with_fields {
            field_rows(p, r)
        } else {
            vec![reg_row(p, r)]
        }
    };
    let mut summary = json!({});
    let mut rows: Vec<Vec<String>> = Vec::new();
    if let Some(a) = arg_num(args, "address")? {
        let hits: Vec<&Periph> = d
            .periphs
            .iter()
            .filter(|p| a >= p.base && a < p.base + p.span.max(1))
            .collect();
        let mut matches = Vec::new();
        for p in &hits {
            for r in p
                .regs
                .iter()
                .filter(|r| a >= r.addr && a < r.addr + (r.size as u64).div_ceil(8).max(1))
            {
                matches.push(json!({"peripheral": p.name, "register": r.name, "offset_in_register": a - r.addr}));
                rows.extend(rows_of(p, r));
            }
        }
        summary = json!({"query": "address", "address": hex(a),
            "peripherals": hits.iter().map(|p| json!({"name": p.name, "base": hex(p.base), "offset": format!("{:#x}", a - p.base)})).collect::<Vec<_>>(),
            "registers": matches});
    } else if let Some(pn) = arg_str(args, "peripheral") {
        let p = find_periph(&d, pn)?;
        let re = match (arg_str(args, "register"), arg_str(args, "pattern")) {
            (Some(r), _) => Some(Regex::new(&format!("(?i)^{}$", regex::escape(r))).unwrap()),
            (None, Some(pat)) => {
                Some(Regex::new(pat).map_err(|e| FmtError::Args(format!("bad `pattern`: {e}")))?)
            }
            _ => None,
        };
        let regs: Vec<&Reg> = p
            .regs
            .iter()
            .filter(|r| re.as_ref().is_none_or(|re| re.is_match(&r.name)))
            .collect();
        if regs.is_empty() {
            return Err(FmtError::Args(format!(
                "no matching register in {}; registers: {}",
                p.name,
                p.regs
                    .iter()
                    .map(|r| r.name.as_str())
                    .take(40)
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        for r in &regs {
            rows.extend(rows_of(p, r));
        }
        summary = json!({"query": "peripheral", "peripheral": p.name, "base": hex(p.base), "group": p.group,
                         "description": p.desc, "registers": regs.len()});
        if let Some(v) = arg_num(args, "value")? {
            if regs.len() != 1 {
                return Err(FmtError::Args(
                    "`value` decoding needs exactly one register: pass `register`".into(),
                ));
            }
            summary["decoded"] = decode(regs[0], v);
        }
    } else if let Some(pat) = arg_str(args, "pattern") {
        let re = Regex::new(pat).map_err(|e| FmtError::Args(format!("bad `pattern`: {e}")))?;
        for p in &d.periphs {
            for r in &p.regs {
                if re.is_match(&format!("{}.{}", p.name, r.name))
                    || r.fields.iter().any(|f| re.is_match(&f.name))
                {
                    rows.extend(rows_of(p, r));
                }
            }
        }
        summary = json!({"query": "search", "pattern": pat});
    } else {
        return Err(FmtError::Args("pass `peripheral` (optionally `register`/`pattern`/`value`), `address`, or a `pattern` to search all registers".into()));
    }
    summary["row_count"] = json!(rows.len());
    let (rj, outputs, truncated) = rows_result(ctx, "svd-registers", headers, rows, false)?;
    summary["rows"] = rj;
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

fn render(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let d = load(path)?;
    let width = arg_usize(args, "width", 1600)? as u32;
    let (title, sub, lanes, legend, stem) = if let Some(pn) = arg_str(args, "peripheral") {
        let p = find_periph(&d, pn)?;
        let blocks = p
            .regs
            .iter()
            .map(|r| {
                let (f, s) = match r.access.as_str() {
                    "read-only" => mapsvg::RODATA,
                    "write-only" | "writeOnce" => mapsvg::DATA,
                    _ => mapsvg::CODE,
                };
                Block {
                    start: r.addr,
                    size: (r.size as u64).div_ceil(8).max(1),
                    label: r.name.clone(),
                    sub: format!(
                        "{} · reset {} · {} fields",
                        r.access,
                        reset_str(r.reset, r.size),
                        r.fields.len()
                    ),
                    fill: f,
                    stroke: s,
                }
            })
            .collect();
        let legend = vec![
            ("read-write".to_string(), mapsvg::CODE.0, mapsvg::CODE.1),
            ("read-only".to_string(), mapsvg::RODATA.0, mapsvg::RODATA.1),
            ("write-only".to_string(), mapsvg::DATA.0, mapsvg::DATA.1),
        ];
        (
            format!("{} · {} registers", d.name, p.name),
            format!(
                "base {} · {} registers · {}",
                hex(p.base),
                p.regs.len(),
                p.desc
            ),
            vec![Lane {
                title: format!("{} registers", p.name),
                weight: 1.0,
                blocks,
            }],
            legend,
            format!("{}-{}", file_stem(path), p.name),
        )
    } else {
        let mut groups: Vec<String> = d.periphs.iter().map(|p| p.group.clone()).collect();
        groups.sort();
        groups.dedup();
        let blocks = d
            .periphs
            .iter()
            .map(|p| {
                let (f, s) = mapsvg::palette(&p.group);
                Block {
                    start: p.base,
                    size: p.span.max(4),
                    label: p.name.clone(),
                    sub: {
                        let mut parts = vec![format!("{} regs", p.regs.len())];
                        if !p.group.is_empty() && p.group != p.name {
                            parts.insert(0, p.group.clone());
                        }
                        if !p.desc.is_empty() {
                            parts.push(p.desc.clone());
                        }
                        parts.join(" · ")
                    },
                    fill: f,
                    stroke: s,
                }
            })
            .collect();
        let legend = if groups.len() <= 24 {
            groups
                .iter()
                .map(|g| {
                    let (f, s) = mapsvg::palette(g);
                    (
                        if g.is_empty() {
                            "(no group)".into()
                        } else {
                            g.clone()
                        },
                        f,
                        s,
                    )
                })
                .collect()
        } else {
            vec![]
        };
        (
            format!("{} peripheral address map", d.name),
            [
                Some(format!("{} peripherals", d.periphs.len())),
                d.cpu
                    .get("name")
                    .and_then(Value::as_str)
                    .map(|c| format!("CPU {c}")),
                d.vendor.clone(),
                Some(d.description.clone()).filter(|s| !s.is_empty() && *s != d.name),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · "),
            vec![Lane {
                title: "Peripherals".into(),
                weight: 1.0,
                blocks,
            }],
            legend,
            format!("{}-periph-map", file_stem(path)),
        )
    };
    let svg = mapsvg::memory_map_svg(&title, &sub, &lanes, &legend);
    let outputs = write_svg_png(ctx, &stem, &svg, width, None)?;
    Ok(OpResult {
        summary: json!({"blocks": lanes[0].blocks.len()}),
        outputs,
        truncated: false,
    })
}

fn convert(ctx: &Ctx, path: &Path, to: &str, args: &Value) -> Result<OpResult, FmtError> {
    if to != "csv" {
        return Err(FmtError::Unsupported(format!(
            "convert SVD to `{to}`; only csv"
        )));
    }
    let d = load(path)?;
    let with_fields = arg_bool(args, "fields", false);
    let mut rows = Vec::new();
    for p in &d.periphs {
        ctx.check_deadline()?;
        for r in &p.regs {
            if with_fields {
                rows.extend(field_rows(p, r));
            } else {
                rows.push(reg_row(p, r));
            }
        }
    }
    let headers: Vec<String> = if with_fields {
        FIELD_HEADERS.iter()
    } else {
        REG_HEADERS.iter()
    }
    .map(|s| s.to_string())
    .collect();
    let out = ctx.out_path(&file_stem(path), "csv");
    formats::table::write_csv(&headers, &rows, &out)?;
    Ok(OpResult {
        summary: json!({"written": out.display().to_string(), "rows": rows.len(), "columns": headers, "level": if with_fields { "field" } else { "register" }}),
        outputs: vec![Output::file(out)],
        truncated: false,
    })
}

fn diff(ctx: &Ctx, a: &Path, b: &Path, _args: &Value) -> Result<OpResult, FmtError> {
    let da = load(a)?;
    let db = load(b)?;
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut push = |change: &str, kind: &str, id: String, detail: String| {
        *counts.entry(format!("{kind}_{change}")).or_default() += 1;
        rows.push(vec![change.into(), kind.into(), id, detail]);
    };
    let pa: BTreeMap<&str, &Periph> = da.periphs.iter().map(|p| (p.name.as_str(), p)).collect();
    let pb: BTreeMap<&str, &Periph> = db.periphs.iter().map(|p| (p.name.as_str(), p)).collect();
    for (n, p) in &pa {
        if !pb.contains_key(n) {
            push(
                "removed",
                "peripheral",
                n.to_string(),
                format!("base {} · {} registers", hex(p.base), p.regs.len()),
            );
        }
    }
    for (n, q) in &pb {
        let Some(p) = pa.get(n) else {
            push(
                "added",
                "peripheral",
                n.to_string(),
                format!("base {} · {} registers", hex(q.base), q.regs.len()),
            );
            continue;
        };
        let mut det = Vec::new();
        if p.base != q.base {
            det.push(format!("base {} → {}", hex(p.base), hex(q.base)));
        }
        if p.span != q.span {
            det.push(format!("size {:#x} → {:#x}", p.span, q.span));
        }
        if p.interrupts != q.interrupts {
            det.push(format!(
                "interrupts {:?} → {:?}",
                p.interrupts, q.interrupts
            ));
        }
        if !det.is_empty() {
            push("changed", "peripheral", n.to_string(), det.join("; "));
        }
        let ra: BTreeMap<&str, &Reg> = p.regs.iter().map(|r| (r.name.as_str(), r)).collect();
        let rb: BTreeMap<&str, &Reg> = q.regs.iter().map(|r| (r.name.as_str(), r)).collect();
        for (rn, r) in &ra {
            if !rb.contains_key(rn) {
                push(
                    "removed",
                    "register",
                    format!("{n}.{rn}"),
                    format!("offset {:#x}", r.offset),
                );
            }
        }
        for (rn, s) in &rb {
            let id = format!("{n}.{rn}");
            let Some(r) = ra.get(rn) else {
                push(
                    "added",
                    "register",
                    id,
                    format!(
                        "offset {:#x} · {} · reset {}",
                        s.offset,
                        s.access,
                        reset_str(s.reset, s.size)
                    ),
                );
                continue;
            };
            let mut det = Vec::new();
            if r.offset != s.offset {
                det.push(format!("offset {:#x} → {:#x}", r.offset, s.offset));
            }
            if r.size != s.size {
                det.push(format!("size {} → {}", r.size, s.size));
            }
            if r.access != s.access {
                det.push(format!("access {} → {}", r.access, s.access));
            }
            if r.reset != s.reset {
                det.push(format!(
                    "reset {} → {}",
                    reset_str(r.reset, r.size),
                    reset_str(s.reset, s.size)
                ));
            }
            if r.reset_mask != s.reset_mask {
                det.push(format!(
                    "reset_mask {} → {}",
                    reset_str(r.reset_mask, r.size),
                    reset_str(s.reset_mask, s.size)
                ));
            }
            if !det.is_empty() {
                push("changed", "register", id.clone(), det.join("; "));
            }
            let fa: BTreeMap<&str, &Fld> = r.fields.iter().map(|f| (f.name.as_str(), f)).collect();
            let fb: BTreeMap<&str, &Fld> = s.fields.iter().map(|f| (f.name.as_str(), f)).collect();
            for (fname, f) in &fa {
                if !fb.contains_key(fname) {
                    push("removed", "field", format!("{id}.{fname}"), bits(f));
                }
            }
            for (fname, g) in &fb {
                let Some(f) = fa.get(fname) else {
                    push(
                        "added",
                        "field",
                        format!("{id}.{fname}"),
                        format!("{} {}", bits(g), g.access),
                    );
                    continue;
                };
                let mut det = Vec::new();
                if (f.lsb, f.msb) != (g.lsb, g.msb) {
                    det.push(format!("bits {} → {}", bits(f), bits(g)));
                }
                if f.access != g.access {
                    det.push(format!("access {} → {}", f.access, g.access));
                }
                if f.enums != g.enums {
                    det.push(format!("values [{}] → [{}]", enums_str(f), enums_str(g)));
                }
                if !det.is_empty() {
                    push("changed", "field", format!("{id}.{fname}"), det.join("; "));
                }
            }
        }
    }
    let n = rows.len();
    let (rj, outputs, truncated) = rows_result(
        ctx,
        "svd-diff",
        &["change", "kind", "id", "detail"],
        rows,
        false,
    )?;
    Ok(OpResult {
        summary: json!({
            "before": {"device": da.name, "version": da.version, "peripherals": da.periphs.len()},
            "after": {"device": db.name, "version": db.version, "peripherals": db.periphs.len()},
            "identical": n == 0,
            "counts": counts,
            "changes": rj,
        }),
        outputs,
        truncated,
    })
}

fn schema(op: Op) -> Value {
    match op {
        Op::Query => {
            json!({"type": "object", "description": "Pick one mode: `peripheral` (+ optional `register`/`pattern`/`value`), `address`, or `pattern` alone to search every register.", "properties": {
                "peripheral": {"type": "string", "description": "Peripheral name (case-insensitive), e.g. \"GPIOA\""},
                "register": {"type": "string", "description": "Exact register name within the peripheral (case-insensitive)"},
                "pattern": {"type": "string", "description": "Regex over register names (with `peripheral`) or over \"PERIPH.REG\" and field names (alone)"},
                "address": {"type": ["string", "integer"], "description": "Absolute address: which peripheral and register live there"},
                "value": {"type": ["string", "integer"], "description": "Register value to decode into fields and enumerated meanings (needs one register)"},
                "fields": {"type": "boolean", "default": true, "description": "One row per field (true) or per register (false)"}
            }})
        }
        Op::Render => json!({"type": "object", "properties": {
            "peripheral": {"type": "string", "description": "Draw this peripheral's register map instead of the device peripheral map"},
            "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels"}
        }}),
        Op::Convert => {
            json!({"type": "object", "description": "to=csv: register table", "properties": {
                "fields": {"type": "boolean", "default": false, "description": "One row per field instead of per register"}
            }})
        }
        Op::Diff => {
            json!({"type": "object", "description": "Peripheral, register and field changes (base address, offset, size, access, reset value/mask, bit ranges, enumerated values).", "properties": {}})
        }
        _ => json!({"type": "object", "properties": {}}),
    }
}

impl Format for SvdFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }
    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let text = String::from_utf8_lossy(head);
        let has_device = text.contains("<device")
            && (text.contains("<peripherals")
                || text.contains("<cpu")
                || text.contains("<addressUnitBits"));
        match (crate::lower_ext(path) == "svd", has_device) {
            (true, true) => 100,
            (true, false) => 60,
            (false, true) => 70,
            _ => 0,
        }
    }
    fn args_schema(&self, op: Op) -> Value {
        schema(op)
    }
    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        inspect(ctx, path)
    }
    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        query(ctx, path, args)
    }
    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        render(ctx, path, args)
    }
    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        convert(ctx, path, to, args)
    }
    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        diff(ctx, a, b, args)
    }
}
