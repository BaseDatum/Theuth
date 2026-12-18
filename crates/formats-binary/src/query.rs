//! `query` kinds and `render` (CFG / call graph).

use crate::cfg;
use crate::container::Container;
use crate::disasm::{self, Insn, Mode, Syntax};
use crate::program::{Program, Section, Symbol};
use crate::wasm;
use crate::{arg_bool, arg_num, arg_str, file_stem, hex, rows_result, xml_esc};
use formats::{Ctx, FmtError, OpResult, Output};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};

/// Instruction cap for one disasm/cfg call.
const MAX_INSNS: usize = 20_000;
/// Byte cap for one hexdump.
const MAX_DUMP: u64 = 64 << 10;

fn pattern(args: &Value) -> Result<Option<Regex>, FmtError> {
    arg_str(args, "pattern")
        .map(|p| Regex::new(p).map_err(|e| FmtError::Args(format!("pattern: {e}"))))
        .transpose()
}

/// Where a disassembly starts and how far it may go.
pub(crate) struct Range<'p> {
    pub sec: &'p Section,
    pub start: u64,
    pub end: u64,
    pub symbol: Option<&'p Symbol>,
    /// "symbol" (bounded by the symbol's size), "section" or "count" (linear sweep).
    pub bounded_by: &'static str,
}

pub(crate) fn range<'p>(p: &'p Program<'_>, args: &Value) -> Result<Range<'p>, FmtError> {
    let section_end = |s: &Section| s.addr + s.file.map(|f| f.1).unwrap_or(0).min(s.size);
    if let Some(name) = arg_str(args, "symbol") {
        let s = p.find_symbol(name)?;
        let sec = p
            .section_of(s.section, s.addr)
            .filter(|sec| sec.file.is_some())
            .ok_or_else(|| FmtError::Args(format!("symbol {name:?} has no bytes in the file")))?;
        let end = if s.size > 0 {
            (s.addr + s.size).min(section_end(sec))
        } else {
            section_end(sec)
        };
        return Ok(Range {
            sec,
            start: s.addr,
            end,
            symbol: Some(s),
            bounded_by: if s.size > 0 { "symbol" } else { "count" },
        });
    }
    if let Some(name) = arg_str(args, "section") {
        let sec = p
            .sections
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| FmtError::Args(format!("no section {name:?}")))?;
        let start = arg_num(args, "address")?.unwrap_or(sec.addr);
        return Ok(Range {
            sec,
            start,
            end: section_end(sec),
            symbol: None,
            bounded_by: "section",
        });
    }
    let (sec, start) = if let Some(a) = arg_num(args, "address")? {
        let sec = p.section_of(None, a).ok_or_else(|| {
            FmtError::Args(format!(
                "address {} is not inside a section with file bytes",
                hex(a)
            ))
        })?;
        (sec, a)
    } else if let Some(o) = arg_num(args, "offset")? {
        let (sec, a) = p.addr_of_offset(o).ok_or_else(|| {
            FmtError::Args(format!("file offset {} is not inside a section", hex(o)))
        })?;
        (sec, a)
    } else if let Some(e) = p.entry.filter(|&e| p.section_of(None, e & !1).is_some()) {
        (p.section_of(None, e & !1).expect("checked"), e & !1)
    } else if let Some(f) = p.functions().into_iter().find(|f| {
        p.section_of(f.section, f.addr)
            .is_some_and(|s| s.file.is_some())
    }) {
        let sec = p.section_of(f.section, f.addr).expect("checked");
        let end = if f.size > 0 {
            (f.addr + f.size).min(section_end(sec))
        } else {
            section_end(sec)
        };
        return Ok(Range {
            sec,
            start: f.addr,
            end,
            symbol: Some(f),
            bounded_by: if f.size > 0 { "symbol" } else { "count" },
        });
    } else {
        let sec = p
            .sections
            .iter()
            .find(|s| s.exec && s.file.is_some())
            .ok_or_else(|| {
                FmtError::Args("no code section with file bytes; pass `address` or `offset`".into())
            })?;
        (sec, sec.addr)
    };
    let end = match arg_num(args, "bytes")? {
        Some(b) => start.saturating_add(b).min(section_end(sec)),
        None => section_end(sec),
    };
    // An address at a symbol start disassembles that symbol.
    let symbol = p
        .symbol_at(start, Some(sec.index))
        .filter(|(s, off)| *off == 0 && s.kind == "function" && s.size > 0)
        .map(|x| x.0);
    match symbol {
        Some(s) if arg_num(args, "bytes")?.is_none() => Ok(Range {
            sec,
            start,
            end: (s.addr + s.size).min(section_end(sec)),
            symbol: Some(s),
            bounded_by: "symbol",
        }),
        _ => Ok(Range {
            sec,
            start,
            end,
            symbol: None,
            bounded_by: "count",
        }),
    }
}

fn insn_rows(p: &Program<'_>, sec: &Section, insns: &[Insn]) -> Vec<Value> {
    insns
        .iter()
        .map(|i| {
            let mut v = json!({
                "addr": hex(i.addr),
                "offset": p.offset_of(sec, i.addr).map(hex),
                "bytes": i.bytes.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                "text": i.text,
                "flow": i.flow.as_str(),
            });
            if let Some(t) = i.target {
                v["target"] = json!(hex(t));
            }
            if let Some(n) = &i.note {
                v["note"] = json!(n);
            }
            if i.invalid {
                v["invalid"] = json!(true);
            }
            v
        })
        .collect()
}

pub(crate) struct Loaded {
    pub data: Vec<u8>,
    pub container: Container,
}

fn q_disasm(ctx: &Ctx, l: &Loaded, args: &Value, stem: &str) -> Result<OpResult, FmtError> {
    if l.container == Container::Wasm {
        let m = wasm::parse(ctx, &l.data)?;
        let which = arg_str(args, "function")
            .or_else(|| arg_str(args, "symbol"))
            .map(str::to_string)
            .or_else(|| {
                arg_num(args, "function")
                    .ok()
                    .flatten()
                    .map(|n| n.to_string())
            });
        let which = which.ok_or_else(|| {
            FmtError::Args(
                "wasm: pass `function` (index or name); list them with kind `functions`".into(),
            )
        })?;
        let (idx, mut wat) = wasm::function_wat(ctx, &l.data, &m, &which)?;
        let truncated = ctx.cap_text(&mut wat);
        return Ok(OpResult {
            summary: json!({"kind": "disasm", "arch": "wasm", "function_index": idx, "syntax": "wat", "listing": wat}),
            outputs: Vec::new(),
            truncated,
        });
    }
    let p = Program::load(&l.data, l.container, arg_str(args, "arch"))?;
    let r = range(&p, args)?;
    let mode = disasm::mode_for(&p, r.start, arg_str(args, "mode"))?;
    let syntax = Syntax::parse(arg_str(args, "syntax"))?;
    let default = if r.bounded_by == "symbol" { 2000 } else { 64 };
    let count = (arg_num(args, "count")?.unwrap_or(default) as usize).clamp(1, MAX_INSNS);
    let insns = disasm::decode(ctx, &p, r.sec, r.start, r.end, count, mode, syntax)?;
    let next = insns.last().map(|i| i.addr + i.bytes.len() as u64);
    let more = next.is_some_and(|n| n < r.end);
    let show_bytes = arg_bool(args, "show_bytes", true);
    let mut s = json!({
        "kind": "disasm",
        "arch": mode.name(),
        "syntax": if matches!(mode, Mode::X86(_)) { format!("{syntax:?}").to_lowercase() } else { "arm".into() },
        "section": r.sec.name,
        "start": hex(r.start),
        "end": next.map(hex),
        "instructions": insns.len(),
        "bounded_by": r.bounded_by,
        "more": more,
    });
    if let Some(sym) = r.symbol {
        s["symbol"] = json!(sym.demangled);
        s["symbol_size"] = json!(sym.size);
    }
    if r.bounded_by != "symbol" {
        s["warning"] = json!(
            "linear sweep without function bounds: data embedded in code decodes as instructions"
        );
    }
    if more {
        s["next_address"] = json!(next.map(hex));
    }
    if p.relocatable {
        s["note"] = json!("relocatable object: branch/call operands are unrelocated; `; reloc <name>` shows the relocation target");
    }
    let mut outputs = Vec::new();
    let mut truncated = false;
    if arg_str(args, "format") == Some("rows") {
        let rows = insn_rows(&p, r.sec, &insns);
        truncated = rows.len() > ctx.max_rows;
        s["rows"] = Value::Array(rows.into_iter().take(ctx.max_rows).collect());
    } else {
        let mut text = disasm::listing(&insns, show_bytes);
        if ctx.cap_text(&mut text) {
            truncated = true;
            let path = ctx.out_path(&format!("{stem}-disasm"), "txt");
            std::fs::write(&path, disasm::listing(&insns, show_bytes))?;
            outputs.push(Output::file(path));
        }
        s["listing"] = json!(text);
    }
    Ok(OpResult {
        summary: s,
        outputs,
        truncated,
    })
}

/// Decode the function at the requested range and build its CFG.
fn function_cfg<'p>(
    ctx: &Ctx,
    p: &'p Program<'_>,
    args: &Value,
) -> Result<(Range<'p>, Mode, cfg::Cfg), FmtError> {
    let mut r = range(p, args)?;
    let mode = disasm::mode_for(p, r.start, arg_str(args, "mode"))?;
    let syntax = Syntax::parse(arg_str(args, "syntax"))?;
    let max =
        (arg_num(args, "max_insns")?.unwrap_or(MAX_INSNS as u64) as usize).clamp(1, MAX_INSNS);
    let mut insns = disasm::decode(ctx, p, r.sec, r.start, r.end, max, mode, syntax)?;
    if r.bounded_by != "symbol" && arg_num(args, "bytes")?.is_none() {
        // No size known (stripped binary, entry point): end the function at the first return/jump/trap that no
        // earlier forward branch jumps past.
        let mut furthest = r.start;
        let mut cut = insns.len();
        for (k, i) in insns.iter().enumerate() {
            if let Some(t) = i
                .target
                .filter(|_| matches!(i.flow, disasm::Flow::Jump | disasm::Flow::CondJump))
            {
                if t > i.addr && t < r.end {
                    furthest = furthest.max(t);
                }
            }
            let next = i.addr + i.bytes.len() as u64;
            if matches!(
                i.flow,
                disasm::Flow::Return
                    | disasm::Flow::Stop
                    | disasm::Flow::Jump
                    | disasm::Flow::IndirectJump
            ) && next > furthest
            {
                cut = k + 1;
                break;
            }
        }
        insns.truncate(cut);
        r.bounded_by = "heuristic";
    }
    Ok((r, mode, cfg::build(insns)))
}

fn q_cfg(ctx: &Ctx, l: &Loaded, args: &Value) -> Result<OpResult, FmtError> {
    if l.container == Container::Wasm {
        return Err(FmtError::Unsupported(
            "wasm control flow is structured (block/loop/if); read it with kind `disasm`".into(),
        ));
    }
    let p = Program::load(&l.data, l.container, arg_str(args, "arch"))?;
    let (r, mode, g) = function_cfg(ctx, &p, args)?;
    let sec_idx = r.sec.index;
    let mut s = g.to_json(&|a| p.name_for(a, Some(sec_idx)));
    s["kind"] = json!("cfg");
    s["arch"] = json!(mode.name());
    s["start"] = json!(hex(r.start));
    s["bounded_by"] = json!(r.bounded_by);
    s["symbol"] = json!(r.symbol.map(|x| x.demangled.clone()));
    if arg_bool(args, "include_insns", false) {
        let blocks = s["blocks"].as_array_mut().expect("blocks");
        let mut budget = ctx.max_rows * 4;
        for (b, v) in g.blocks.iter().zip(blocks.iter_mut()) {
            let rows = insn_rows(&p, r.sec, &b.insns[..b.insns.len().min(budget)]);
            budget = budget.saturating_sub(rows.len());
            v["rows"] = Value::Array(rows);
        }
    }
    let truncated = g.blocks.len() > ctx.max_rows;
    Ok(OpResult {
        summary: s,
        outputs: Vec::new(),
        truncated,
    })
}

fn q_functions(ctx: &Ctx, l: &Loaded, args: &Value, stem: &str) -> Result<OpResult, FmtError> {
    let pat = pattern(args)?;
    let keep = |n: &str| pat.as_ref().is_none_or(|r| r.is_match(n));
    if l.container == Container::Wasm {
        let m = wasm::parse(ctx, &l.data)?;
        let rows: Vec<Vec<String>> = m
            .funcs
            .iter()
            .filter(|f| keep(f.name.as_deref().unwrap_or("")))
            .map(|f| {
                vec![
                    f.index.to_string(),
                    f.name.clone().unwrap_or_default(),
                    if f.imported {
                        "import".into()
                    } else {
                        "defined".into()
                    },
                    f.body.map(|b| hex(b.0 as u64)).unwrap_or_default(),
                    f.body.map(|b| b.1.to_string()).unwrap_or_default(),
                ]
            })
            .collect();
        let total = rows.len();
        let (v, outputs, truncated) = rows_result(
            ctx,
            &format!("{stem}-functions"),
            &["index", "name", "kind", "offset", "size"],
            rows,
        )?;
        return Ok(OpResult {
            summary: json!({"kind": "functions", "total": total, "rows": v}),
            outputs,
            truncated,
        });
    }
    let p = Program::load(&l.data, l.container, arg_str(args, "arch"))?;
    let all = arg_str(args, "kind") == Some("symbols");
    let rows: Vec<Vec<String>> = p
        .symbols
        .iter()
        .filter(|s| all || s.kind == "function")
        .filter(|s| keep(&s.name) || keep(&s.demangled))
        .map(|s| {
            let sec = p.section_of(s.section, s.addr);
            vec![
                s.demangled.clone(),
                s.name.clone(),
                hex(s.addr),
                s.size.to_string(),
                sec.map(|x| x.name.clone()).unwrap_or_default(),
                sec.and_then(|x| p.offset_of(x, s.addr))
                    .map(hex)
                    .unwrap_or_default(),
                s.kind.to_string(),
            ]
        })
        .collect();
    let total = rows.len();
    let (v, outputs, truncated) = rows_result(
        ctx,
        &format!("{stem}-functions"),
        &[
            "name", "raw_name", "addr", "size", "section", "offset", "kind",
        ],
        rows,
    )?;
    let mut s =
        json!({"kind": if all { "symbols" } else { "functions" }, "total": total, "rows": v});
    if total == 0 && !all {
        s["note"] = json!(
            "no function symbols (stripped?); disassemble from the entry point or an address"
        );
    }
    Ok(OpResult {
        summary: s,
        outputs,
        truncated,
    })
}

fn q_sections(ctx: &Ctx, l: &Loaded, args: &Value, stem: &str) -> Result<OpResult, FmtError> {
    let rows: Vec<Vec<String>> = if l.container == Container::Wasm {
        wasm::parse(ctx, &l.data)?
            .sections
            .iter()
            .map(|(n, o, s)| {
                vec![
                    n.clone(),
                    String::new(),
                    s.to_string(),
                    hex(*o as u64),
                    String::new(),
                ]
            })
            .collect()
    } else {
        let p = Program::load(&l.data, l.container, arg_str(args, "arch"))?;
        p.sections
            .iter()
            .map(|s| {
                vec![
                    s.name.clone(),
                    hex(s.addr),
                    s.size.to_string(),
                    s.file.map(|f| hex(p.base_off + f.0)).unwrap_or_default(),
                    s.kind.to_string(),
                ]
            })
            .collect()
    };
    let total = rows.len();
    let (v, outputs, truncated) = rows_result(
        ctx,
        &format!("{stem}-sections"),
        &["name", "addr", "size", "offset", "kind"],
        rows,
    )?;
    Ok(OpResult {
        summary: json!({"kind": "sections", "total": total, "rows": v}),
        outputs,
        truncated,
    })
}

fn q_imports_exports(
    ctx: &Ctx,
    l: &Loaded,
    args: &Value,
    stem: &str,
    exports: bool,
) -> Result<OpResult, FmtError> {
    use object::Object;
    let pat = pattern(args)?;
    let mut rows: Vec<Vec<String>> = Vec::new();
    let what = if exports { "exports" } else { "imports" };
    match l.container {
        Container::Wasm => {
            let m = wasm::parse(ctx, &l.data)?;
            if exports {
                rows = m
                    .exports
                    .iter()
                    .map(|e| vec![e.name.clone(), e.kind.into(), e.index.to_string()])
                    .collect();
            } else {
                rows = m
                    .imports
                    .iter()
                    .map(|i| vec![i.module.clone(), i.name.clone(), i.kind.into()])
                    .collect();
            }
        }
        Container::Pe => {
            let pe =
                goblin::pe::PE::parse(&l.data).map_err(|e| FmtError::Parse(format!("pe: {e}")))?;
            if exports {
                rows = pe
                    .exports
                    .iter()
                    .map(|e| {
                        vec![
                            e.name.unwrap_or("").to_string(),
                            hex(e.rva as u64),
                            e.reexport
                                .as_ref()
                                .map(|r| format!("{r:?}"))
                                .unwrap_or_default(),
                        ]
                    })
                    .collect();
            } else {
                rows = pe
                    .imports
                    .iter()
                    .map(|i| {
                        vec![
                            i.dll.to_string(),
                            i.name.to_string(),
                            i.ordinal.to_string(),
                            hex(pe.image_base + i.rva as u64),
                        ]
                    })
                    .collect();
            }
        }
        _ => {
            let p = Program::load(&l.data, l.container, arg_str(args, "arch"))?;
            let f = object::File::parse(p.data).map_err(|e| FmtError::Parse(e.to_string()))?;
            if exports {
                for e in f
                    .exports()
                    .map_err(|e| FmtError::Parse(e.to_string()))?
                    .flatten()
                {
                    let n = match e.name() {
                        object::NameOrOrdinal::Name(n) => String::from_utf8_lossy(n).into_owned(),
                        object::NameOrOrdinal::Ordinal(o) => format!("#{o}"),
                    };
                    let addr = match e.target() {
                        object::ExportTarget::Address { address } => hex(address),
                        object::ExportTarget::Absolute { value } => format!("abs {}", hex(value)),
                        _ => "forwarded".into(),
                    };
                    rows.push(vec![crate::demangle(&n), n, addr]);
                }
            } else {
                for i in f
                    .imports()
                    .map_err(|e| FmtError::Parse(e.to_string()))?
                    .flatten()
                {
                    let n = match i.name() {
                        object::NameOrOrdinal::Name(n) => String::from_utf8_lossy(n).into_owned(),
                        object::NameOrOrdinal::Ordinal(o) => format!("#{o}"),
                    };
                    rows.push(vec![
                        String::from_utf8_lossy(i.library()).into_owned(),
                        crate::demangle(&n),
                        n,
                    ]);
                }
            }
        }
    }
    rows.retain(|r| {
        pat.as_ref()
            .is_none_or(|re| r.iter().any(|c| re.is_match(c)))
    });
    let headers: &[&str] = match (l.container, exports) {
        (Container::Wasm, true) => &["name", "kind", "index"],
        (Container::Wasm, false) => &["module", "name", "kind"],
        (Container::Pe, true) => &["name", "rva", "forwarded"],
        (Container::Pe, false) => &["dll", "name", "ordinal", "iat_slot"],
        (_, true) => &["name", "raw_name", "addr"],
        (_, false) => &["library", "name", "raw_name"],
    };
    let total = rows.len();
    let (v, outputs, truncated) = rows_result(ctx, &format!("{stem}-{what}"), headers, rows)?;
    Ok(OpResult {
        summary: json!({"kind": what, "total": total, "rows": v}),
        outputs,
        truncated,
    })
}

/// Printable ASCII and UTF-16LE runs.
fn q_strings(ctx: &Ctx, l: &Loaded, args: &Value, stem: &str) -> Result<OpResult, FmtError> {
    let min = arg_num(args, "min_len")?.unwrap_or(4).clamp(2, 256) as usize;
    let enc = arg_str(args, "encoding").unwrap_or("both");
    if !matches!(enc, "ascii" | "utf16" | "both") {
        return Err(FmtError::Args(
            "encoding must be ascii, utf16 or both".into(),
        ));
    }
    let pat = pattern(args)?;
    let prog = if matches!(l.container, Container::Wasm) {
        None
    } else {
        Program::load(&l.data, l.container, arg_str(args, "arch")).ok()
    };
    let (lo, hi) = match (arg_str(args, "section"), &prog) {
        (Some(name), Some(p)) => {
            let s = p
                .sections
                .iter()
                .find(|s| s.name == name)
                .ok_or_else(|| FmtError::Args(format!("no section {name:?}")))?;
            let (o, n) = s
                .file
                .ok_or_else(|| FmtError::Args(format!("section {name:?} has no file bytes")))?;
            ((p.base_off + o) as usize, (p.base_off + o + n) as usize)
        }
        (Some(_), None) => {
            return Err(FmtError::Args(
                "`section` needs a parsed ELF/PE/Mach-O".into(),
            ))
        }
        _ => (0, l.data.len()),
    };
    let data = &l.data[lo.min(l.data.len())..hi.min(l.data.len())];
    let mut found: Vec<(usize, &'static str, String)> = Vec::new();
    let cap = 200_000;
    let printable = |b: u8| (0x20..0x7f).contains(&b) || b == b'\t';
    if enc != "utf16" {
        let mut start = None;
        for (i, &b) in data
            .iter()
            .enumerate()
            .chain(std::iter::once((data.len(), &0u8)))
        {
            if i % (1 << 20) == 0 {
                ctx.check_deadline()?;
            }
            if i < data.len() && printable(b) {
                start.get_or_insert(i);
            } else if let Some(s) = start.take() {
                if i - s >= min && found.len() < cap {
                    found.push((
                        lo + s,
                        "ascii",
                        String::from_utf8_lossy(&data[s..i.min(s + 512)]).into_owned(),
                    ));
                }
            }
        }
    }
    if enc != "ascii" {
        for phase in 0..2 {
            let mut run: Vec<u16> = Vec::new();
            let mut start = 0;
            let mut i = phase;
            while i + 1 < data.len() + 2 {
                if i % (1 << 20) < 2 {
                    ctx.check_deadline()?;
                }
                let ch = if i + 1 < data.len() {
                    Some((data[i], data[i + 1]))
                } else {
                    None
                };
                match ch {
                    Some((b, 0)) if printable(b) => {
                        if run.is_empty() {
                            start = i;
                        }
                        run.push(u16::from(b));
                    }
                    _ => {
                        if run.len() >= min && found.len() < cap {
                            found.push((
                                lo + start,
                                "utf16le",
                                String::from_utf16_lossy(&run[..run.len().min(512)]),
                            ));
                        }
                        run.clear();
                    }
                }
                i += 2;
            }
        }
    }
    found.sort_by_key(|f| f.0);
    found.retain(|f| pat.as_ref().is_none_or(|r| r.is_match(&f.2)));
    let rows: Vec<Vec<String>> = found
        .iter()
        .map(|(off, e, t)| {
            let (sec, addr) = prog
                .as_ref()
                .and_then(|p| p.addr_of_offset(*off as u64))
                .map(|(s, a)| (s.name.clone(), hex(a)))
                .unwrap_or_default();
            vec![hex(*off as u64), addr, sec, e.to_string(), t.clone()]
        })
        .collect();
    let total = rows.len();
    let (v, outputs, truncated) = rows_result(
        ctx,
        &format!("{stem}-strings"),
        &["offset", "addr", "section", "encoding", "text"],
        rows,
    )?;
    Ok(OpResult {
        summary: json!({"kind": "strings", "total": total, "capped_at": (total >= cap).then_some(cap), "rows": v}),
        outputs,
        truncated,
    })
}

fn q_hexdump(_ctx: &Ctx, l: &Loaded, args: &Value) -> Result<OpResult, FmtError> {
    let prog = if l.container == Container::Wasm {
        None
    } else {
        Program::load(&l.data, l.container, arg_str(args, "arch")).ok()
    };
    let start = match (arg_num(args, "offset")?, arg_num(args, "address")?) {
        (Some(o), _) => o,
        (None, Some(a)) => {
            let p = prog.as_ref().ok_or_else(|| {
                FmtError::Args("`address` needs a parsed image; pass `offset`".into())
            })?;
            let sec = p
                .section_of(None, a)
                .ok_or_else(|| FmtError::Args(format!("address {} has no file bytes", hex(a))))?;
            p.offset_of(sec, a)
                .ok_or_else(|| FmtError::Args(format!("address {} has no file bytes", hex(a))))?
        }
        (None, None) => 0,
    };
    let len = arg_num(args, "length")?.unwrap_or(256).clamp(1, MAX_DUMP);
    let s = (start as usize).min(l.data.len());
    let e = (start.saturating_add(len) as usize).min(l.data.len());
    let bytes = &l.data[s..e];
    let mut text = String::new();
    let mut rows = Vec::new();
    for (k, chunk) in bytes.chunks(16).enumerate() {
        let off = s as u64 + 16 * k as u64;
        let hx: String = chunk
            .iter()
            .enumerate()
            .map(|(j, b)| {
                if j == 8 {
                    format!(" {b:02x} ")
                } else {
                    format!("{b:02x} ")
                }
            })
            .collect();
        let asc: String = chunk
            .iter()
            .map(|&b| {
                if (0x20..0x7f).contains(&b) {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        let addr = prog
            .as_ref()
            .and_then(|p| p.addr_of_offset(off))
            .map(|(_, a)| a);
        text.push_str(&format!("{off:08x}  {hx:<49} |{asc}|\n"));
        rows.push(
            json!({"offset": hex(off), "addr": addr.map(hex), "hex": hx.trim_end(), "ascii": asc}),
        );
    }
    let mut v = json!({"kind": "hexdump", "offset": hex(s as u64), "length": bytes.len(), "file_size": l.data.len()});
    if arg_str(args, "format") == Some("rows") {
        v["rows"] = Value::Array(rows);
    } else {
        v["dump"] = json!(text);
    }
    if (e as u64) < start.saturating_add(len) {
        v["note"] = json!("stopped at end of file");
    }
    Ok(OpResult {
        summary: v,
        outputs: Vec::new(),
        truncated: false,
    })
}

fn q_resolve(_ctx: &Ctx, l: &Loaded, args: &Value) -> Result<OpResult, FmtError> {
    let p = Program::load(&l.data, l.container, arg_str(args, "arch"))?;
    let (sec, addr) = match (arg_num(args, "address")?, arg_num(args, "offset")?) {
        (Some(a), _) => (p.section_of(None, a), a),
        (None, Some(o)) => match p.addr_of_offset(o) {
            Some((s, a)) => (Some(s), a),
            None => {
                return Ok(OpResult {
                    summary: json!({"kind": "resolve", "offset": hex(o), "section": null}),
                    ..Default::default()
                })
            }
        },
        _ => return Err(FmtError::Args("resolve needs `address` or `offset`".into())),
    };
    let sym = p.symbol_at(addr, sec.map(|s| s.index));
    let mode = disasm::mode_for(&p, addr, None).ok().map(|m| m.name());
    Ok(OpResult {
        summary: json!({
            "kind": "resolve",
            "address": hex(addr),
            "section": sec.map(|s| s.name.clone()),
            "offset": sec.and_then(|s| p.offset_of(s, addr)).map(hex),
            "symbol": sym.map(|(s, _)| s.demangled.clone()),
            "symbol_offset": sym.map(|(_, o)| o),
            "symbol_addr": sym.map(|(s, _)| hex(s.addr)),
            "import": p.addr_names.get(&addr),
            "mode": mode,
        }),
        ..Default::default()
    })
}

pub(crate) fn query(ctx: &Ctx, l: &Loaded, args: &Value, stem: &str) -> Result<OpResult, FmtError> {
    let kind = arg_str(args, "kind").ok_or_else(|| FmtError::Args("`kind` is required".into()))?;
    match kind {
        "disasm" => q_disasm(ctx, l, args, stem),
        "cfg" => q_cfg(ctx, l, args),
        "functions" | "symbols" => {
            let mut a = args.clone();
            a["kind"] = json!(kind);
            q_functions(ctx, l, &a, stem)
        }
        "sections" => q_sections(ctx, l, args, stem),
        "imports" => q_imports_exports(ctx, l, args, stem, false),
        "exports" => q_imports_exports(ctx, l, args, stem, true),
        "strings" => q_strings(ctx, l, args, stem),
        "hexdump" => q_hexdump(ctx, l, args),
        "resolve" => q_resolve(ctx, l, args),
        o => Err(FmtError::Args(format!(
            "unknown kind {o:?}; use disasm, cfg, functions, symbols, sections, imports, exports, strings, hexdump or resolve"
        ))),
    }
}

// ---------- render ----------

pub(crate) fn render(
    ctx: &Ctx,
    l: &Loaded,
    args: &Value,
    stem: &str,
) -> Result<OpResult, FmtError> {
    if l.container == Container::Wasm {
        return Err(FmtError::Unsupported("render draws machine-code CFGs; wasm control flow is structured (use query kind `disasm`)".into()));
    }
    let p = Program::load(&l.data, l.container, arg_str(args, "arch"))?;
    let width = arg_num(args, "width")?.unwrap_or(1400).clamp(300, 8000) as u32;
    let view = arg_str(args, "view").unwrap_or("cfg");
    let (svg, summary) = match view {
        "cfg" => {
            let (r, mode, g) = function_cfg(ctx, &p, args)?;
            let max_lines = arg_num(args, "max_lines")?.unwrap_or(30).clamp(1, 400) as usize;
            if g.blocks.len() > 400 {
                return Err(FmtError::TooLarge(format!(
                    "{} basic blocks; render draws at most 400 (use query kind `cfg`)",
                    g.blocks.len()
                )));
            }
            let name = r
                .symbol
                .map(|s| s.demangled.clone())
                .unwrap_or_else(|| hex(r.start));
            let title = format!(
                "{name} — {} blocks, {} edges ({})",
                g.blocks.len(),
                g.edges.len(),
                mode.name()
            );
            let svg = g.svg(&title, max_lines);
            (
                svg,
                json!({"view": "cfg", "function": name, "blocks": g.blocks.len(), "edges": g.edges.len(), "calls": g.calls.len(), "indirect_jumps": g.indirect}),
            )
        }
        "callgraph" => callgraph(ctx, &p, args)?,
        o => {
            return Err(FmtError::Args(format!(
                "unknown view {o:?}; use cfg or callgraph"
            )))
        }
    };
    let svg_path = ctx.out_path(&format!("{stem}-{view}"), "svg");
    std::fs::write(&svg_path, &svg)?;
    let png_path = ctx.out_path(&format!("{stem}-{view}"), "png");
    formats::render::svg_to_png(&svg, &png_path, width)?;
    Ok(OpResult {
        summary,
        outputs: vec![Output::file(png_path), Output::file(svg_path)],
        truncated: false,
    })
}

/// Direct-call graph from one function, breadth first to `depth` (default 2), at most 60 functions.
fn callgraph(ctx: &Ctx, p: &Program<'_>, args: &Value) -> Result<(String, Value), FmtError> {
    let depth_max = arg_num(args, "depth")?.unwrap_or(2).clamp(1, 6) as usize;
    let r = range(p, args)?;
    let root = r.symbol.ok_or_else(|| {
        FmtError::Args(
            "callgraph needs a function: pass `symbol` or an `address` at a function start".into(),
        )
    })?;
    let mut nodes: Vec<(u64, String, usize)> = vec![(root.addr, root.demangled.clone(), 0)];
    let mut index: BTreeMap<u64, usize> = BTreeMap::from([(root.addr, 0)]);
    let mut edges = Vec::new();
    let mut queue = VecDeque::from([0usize]);
    let mut capped = false;
    while let Some(k) = queue.pop_front() {
        ctx.check_deadline()?;
        let (addr, _, d) = nodes[k].clone();
        let Some((sym, 0)) = p.symbol_at(addr, None) else {
            continue;
        };
        let Some(sec) = p
            .section_of(sym.section, sym.addr)
            .filter(|s| s.file.is_some())
        else {
            continue;
        };
        let Ok(mode) = disasm::mode_for(p, addr, arg_str(args, "mode")) else {
            continue;
        };
        let end = if sym.size > 0 {
            sym.addr + sym.size
        } else {
            addr + 4096
        };
        let insns = disasm::decode(ctx, p, sec, addr, end, MAX_INSNS, mode, Syntax::Intel)?;
        for t in insns
            .iter()
            .filter(|i| i.flow == disasm::Flow::Call)
            .filter_map(|i| i.target)
        {
            let name = p.name_for(t, Some(sec.index)).unwrap_or_else(|| hex(t));
            let j = match index.get(&t) {
                Some(&j) => j,
                None => {
                    if nodes.len() >= 60 {
                        capped = true;
                        continue;
                    }
                    nodes.push((t, name, d + 1));
                    index.insert(t, nodes.len() - 1);
                    if d + 1 < depth_max {
                        queue.push_back(nodes.len() - 1);
                    }
                    nodes.len() - 1
                }
            };
            if !edges.contains(&(k, j)) {
                edges.push((k, j));
            }
        }
    }
    let mut rows: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (k, n) in nodes.iter().enumerate() {
        rows.entry(n.2).or_default().push(k);
    }
    let bw = |k: usize| (nodes[k].1.chars().count().min(48) as f64 * 7.2 + 20.0).max(80.0);
    let row_w: Vec<f64> = rows
        .values()
        .map(|r| r.iter().map(|&k| bw(k)).sum::<f64>() + 24.0 * r.len() as f64)
        .collect();
    let width = row_w.iter().cloned().fold(400.0, f64::max) + 80.0;
    let mut pos = vec![(0.0, 0.0); nodes.len()];
    for (ri, ks) in rows.values().enumerate() {
        let mut x = (width - row_w[ri]) / 2.0 + 12.0;
        for &k in ks {
            pos[k] = (x, 50.0 + ri as f64 * 80.0);
            x += bw(k) + 24.0;
        }
    }
    let height = 50.0 + rows.len() as f64 * 80.0 + 10.0;
    let mut s = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width:.0}" height="{height:.0}" font-family="Menlo, DejaVu Sans Mono, monospace" font-size="12">
<defs><marker id="ar" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto"><path d="M0,0 L10,5 L0,10 z" fill="#546e7a"/></marker></defs>
<rect width="100%" height="100%" fill="#fff"/><text x="20" y="26" font-size="15" font-weight="bold">calls from {} (depth {depth_max})</text>
"##,
        xml_esc(&root.demangled)
    );
    for &(a, b) in &edges {
        let (ax, ay) = (pos[a].0 + bw(a) / 2.0, pos[a].1 + 28.0);
        let (bx, by) = if b == a {
            (pos[a].0 + bw(a), pos[a].1 + 14.0)
        } else {
            (pos[b].0 + bw(b) / 2.0, pos[b].1)
        };
        s.push_str(&format!(r##"<path d="M{ax:.1},{ay:.1} L{bx:.1},{by:.1}" stroke="#546e7a" stroke-width="1.4" fill="none" marker-end="url(#ar)"/>"##));
    }
    for (k, n) in nodes.iter().enumerate() {
        let (x, y) = pos[k];
        let label: String = if n.1.chars().count() > 48 {
            n.1.chars().take(47).collect::<String>() + "…"
        } else {
            n.1.clone()
        };
        let fill = if k == 0 {
            "#e8f5e9"
        } else if p.symbol_at(n.0, None).is_some() {
            "#f5f7fa"
        } else {
            "#fff3e0"
        };
        s.push_str(&format!(
            r##"<rect x="{x:.1}" y="{y:.1}" width="{:.1}" height="28" rx="5" fill="{fill}" stroke="#90a4ae"/><text x="{:.1}" y="{:.1}">{}</text>"##,
            bw(k),
            x + 10.0,
            y + 18.0,
            xml_esc(&label)
        ));
        s.push('\n');
    }
    s.push_str("</svg>\n");
    let list: Vec<Value> = nodes
        .iter()
        .map(|n| json!({"addr": hex(n.0), "name": n.1, "depth": n.2}))
        .collect();
    Ok((
        s,
        json!({"view": "callgraph", "root": root.demangled, "functions": list, "edges": edges.len(), "capped": capped}),
    ))
}

pub(crate) fn stem_of(path: &std::path::Path) -> String {
    file_stem(path)
}
