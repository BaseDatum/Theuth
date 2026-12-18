//! ELF executables and objects (plus Mach-O and PE through `object`), with DWARF via gimli/addr2line.

use crate::mapsvg::{self, Block, Lane};
use crate::memimg::{MemImage, Start};
use crate::{
    arg_bool, arg_num, arg_str, arg_usize, file_stem, hex, human, rows_result, write_svg_png,
};
use addr2line::gimli;
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult};
use object::read::elf::{ElfFile, FileHeader, ProgramHeader};
use object::{
    Endianness, Object, ObjectSection, ObjectSegment, ObjectSymbol, SectionFlags, SectionKind,
    SymbolKind,
};
use regex::Regex;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

pub struct ElfFormat;

static INFO: FormatInfo = FormatInfo {
    id: "elf",
    name: "ELF executable / object with DWARF (also Mach-O and PE)",
    family: "firmware",
    // Desktop binaries (so, o, dylib, exe, dll, sys, efi) default to the `binary` format (formats-binary), which adds
    // disassembly and PE/Mach-O depth; pass `format: "elf"` for these views on them.
    extensions: &["elf", "axf", "out", "ko", "afx", "abs", "prx"],
    used_for: "Firmware/program binaries: sections, segments, symbol sizes, addr2line, size by compile unit/file, memory map, bloaty-style size diff, export to HEX/S-record/bin (disassembly: format `binary`)",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["hex", "srec", "bin"],
};

#[derive(Debug, Clone)]
struct Sec {
    index: usize,
    name: String,
    addr: u64,
    /// Load address (differs from `addr` for initialised RAM copied from flash).
    lma: u64,
    size: u64,
    file_range: Option<(u64, u64)>,
    category: &'static str,
    alloc: bool,
    flags: String,
    align: u64,
}

#[derive(Debug, Clone)]
struct Seg {
    index: usize,
    ptype: String,
    vaddr: u64,
    paddr: u64,
    memsz: u64,
    filesz: u64,
    offset: u64,
    flags: String,
}

#[derive(Debug, Clone)]
struct Sym {
    name: String,
    raw: String,
    addr: u64,
    size: u64,
    kind: &'static str,
    section: String,
    global: bool,
}

struct Bin {
    format: &'static str,
    arch: String,
    bits: u8,
    endian: &'static str,
    kind: String,
    entry: u64,
    build_id: Option<String>,
    relocatable: bool,
    sections: Vec<Sec>,
    segments: Vec<Seg>,
    symbols: Vec<Sym>,
}

fn category(kind: SectionKind) -> &'static str {
    match kind {
        SectionKind::Text => "code",
        SectionKind::ReadOnlyData
        | SectionKind::ReadOnlyDataWithRel
        | SectionKind::ReadOnlyString => "rodata",
        SectionKind::Data | SectionKind::Tls | SectionKind::TlsVariables => "data",
        SectionKind::UninitializedData | SectionKind::UninitializedTls => "bss",
        SectionKind::Debug | SectionKind::DebugString => "debug",
        _ => "other",
    }
}

fn ptype_name(t: object::elf::ProgramType) -> String {
    use object::elf::*;
    const NAMES: &[(ProgramType, &str)] = &[
        (PT_NULL, "NULL"),
        (PT_LOAD, "LOAD"),
        (PT_DYNAMIC, "DYNAMIC"),
        (PT_INTERP, "INTERP"),
        (PT_NOTE, "NOTE"),
        (PT_SHLIB, "SHLIB"),
        (PT_PHDR, "PHDR"),
        (PT_TLS, "TLS"),
        (PT_GNU_EH_FRAME, "GNU_EH_FRAME"),
        (PT_GNU_STACK, "GNU_STACK"),
        (PT_GNU_RELRO, "GNU_RELRO"),
        (PT_GNU_PROPERTY, "GNU_PROPERTY"),
    ];
    match NAMES.iter().find(|(v, _)| *v == t) {
        Some((_, n)) => n.to_string(),
        None if t.0 == 0x7000_0001 => "ARM_EXIDX".into(),
        None if t.0 == 0x7000_0003 => "RISCV_ATTRIBUTES".into(),
        None => format!("{:#x}", t.0),
    }
}

fn rwx(r: bool, w: bool, x: bool) -> String {
    format!(
        "{}{}{}",
        if r { 'R' } else { '-' },
        if w { 'W' } else { '-' },
        if x { 'X' } else { '-' }
    )
}

fn elf_segments<E: FileHeader<Endian = Endianness>>(f: &ElfFile<'_, E>) -> Vec<Seg> {
    let endian = f.endian();
    f.elf_program_headers()
        .iter()
        .enumerate()
        .map(|(i, ph)| {
            let fl = ph.p_flags(endian);
            Seg {
                index: i,
                ptype: ptype_name(ph.p_type(endian)),
                vaddr: ph.p_vaddr(endian).into(),
                paddr: ph.p_paddr(endian).into(),
                memsz: ph.p_memsz(endian).into(),
                filesz: ph.p_filesz(endian).into(),
                offset: ph.p_offset(endian).into(),
                flags: rwx(
                    fl.0 & object::elf::PF_R.0 != 0,
                    fl.0 & object::elf::PF_W.0 != 0,
                    fl.0 & object::elf::PF_X.0 != 0,
                ),
            }
        })
        .collect()
}

fn demangle(raw: &str) -> String {
    addr2line::demangle_auto(Cow::Borrowed(raw), None).into_owned()
}

fn parse(data: &[u8]) -> Result<(object::File<'_>, Bin), FmtError> {
    let file = object::File::parse(data)
        .map_err(|e| FmtError::Parse(format!("not a readable object file: {e}")))?;
    let format = match file.format() {
        object::BinaryFormat::Elf => "elf",
        object::BinaryFormat::MachO => "macho",
        object::BinaryFormat::Pe => "pe",
        object::BinaryFormat::Coff => "coff",
        object::BinaryFormat::Wasm => "wasm",
        object::BinaryFormat::Xcoff => "xcoff",
        _ => "other",
    };
    let segments = match &file {
        object::File::Elf32(f) => elf_segments(f),
        object::File::Elf64(f) => elf_segments(f),
        _ => file
            .segments()
            .enumerate()
            .map(|(i, s)| {
                let (off, fsz) = s.file_range();
                let flags = match s.flags() {
                    object::SegmentFlags::MachO { initprot, .. } => rwx(
                        initprot.0 & 1 != 0,
                        initprot.0 & 2 != 0,
                        initprot.0 & 4 != 0,
                    ),
                    object::SegmentFlags::Coff { characteristics } => rwx(
                        characteristics.0 & 0x4000_0000 != 0,
                        characteristics.0 & 0x8000_0000 != 0,
                        characteristics.0 & 0x2000_0000 != 0,
                    ),
                    _ => "---".into(),
                };
                Seg {
                    index: i,
                    ptype: s.name().ok().flatten().unwrap_or("LOAD").to_string(),
                    vaddr: s.address(),
                    paddr: s.address(),
                    memsz: s.size(),
                    filesz: fsz,
                    offset: off,
                    flags,
                }
            })
            .collect(),
    };
    let relocatable = file.kind() == object::ObjectKind::Relocatable;
    let mut sections = Vec::new();
    for s in file.sections() {
        let name = s.name().unwrap_or("").to_string();
        if name.is_empty() && s.size() == 0 {
            continue;
        }
        let cat = category(s.kind());
        let (alloc, w, x) = match s.flags() {
            SectionFlags::Elf { sh_flags, .. } => (
                sh_flags.0 & object::elf::SHF_ALLOC.0 != 0,
                sh_flags.0 & object::elf::SHF_WRITE.0 != 0,
                sh_flags.0 & object::elf::SHF_EXECINSTR.0 != 0,
            ),
            _ => (
                cat != "debug" && cat != "other" || s.address() != 0,
                cat == "data" || cat == "bss",
                cat == "code",
            ),
        };
        let file_range = if cat == "bss" { None } else { s.file_range() };
        let addr = s.address();
        // LMA: the load segment holding this section's file bytes decides where it is stored.
        let lma = file_range
            .and_then(|(off, _)| {
                segments
                    .iter()
                    .find(|g| {
                        g.ptype == "LOAD"
                            && g.filesz > 0
                            && off >= g.offset
                            && off < g.offset + g.filesz
                    })
                    .map(|g| g.paddr + (off - g.offset))
            })
            .unwrap_or(addr);
        sections.push(Sec {
            index: s.index().0,
            name,
            addr,
            lma,
            size: s.size(),
            file_range,
            category: cat,
            alloc,
            flags: format!(
                "{}{}{}",
                if alloc { "A" } else { "" },
                if w { "W" } else { "" },
                if x { "X" } else { "" }
            ),
            align: s.align(),
        });
    }
    let sec_name: HashMap<usize, String> =
        sections.iter().map(|s| (s.index, s.name.clone())).collect();
    let mut symbols: Vec<Sym> = Vec::new();
    // Arm symbol values carry the Thumb bit; report the real instruction address.
    let thumb = file.architecture() == object::Architecture::Arm;
    let add_syms = |symbols: &mut Vec<Sym>, it: object::SymbolIterator<'_, '_>| {
        for s in it {
            let kind = match s.kind() {
                SymbolKind::Text => "function",
                SymbolKind::Data => "object",
                SymbolKind::Tls => "tls",
                SymbolKind::Label => "label",
                SymbolKind::Section | SymbolKind::File => continue,
                _ => "other",
            };
            let raw = match s.name() {
                Ok(n) if !n.is_empty() => n,
                _ => continue,
            };
            // ARM/AArch64/RISC-V mapping symbols ($t, $d, $x.123) mark code/data runs, not entities.
            if raw.starts_with('$') && raw.len() <= 2
                || raw.starts_with("$x.")
                || raw.starts_with("$d.")
                || raw.starts_with("$t.")
            {
                continue;
            }
            let section = s
                .section_index()
                .and_then(|i| sec_name.get(&i.0).cloned())
                .unwrap_or_else(|| {
                    if s.is_undefined() {
                        "*UND*".into()
                    } else {
                        "*ABS*".into()
                    }
                });
            symbols.push(Sym {
                name: demangle(raw),
                raw: raw.to_string(),
                addr: if thumb && kind == "function" {
                    s.address() & !1
                } else {
                    s.address()
                },
                size: s.size(),
                kind,
                section,
                global: s.is_global(),
            });
        }
    };
    add_syms(&mut symbols, file.symbols());
    if symbols.is_empty() {
        add_syms(&mut symbols, file.dynamic_symbols());
    }
    let build_id = match file.build_id() {
        Ok(Some(b)) => Some(b.iter().map(|x| format!("{x:02x}")).collect()),
        _ => match file.mach_uuid() {
            Ok(Some(u)) => Some(u.iter().map(|x| format!("{x:02x}")).collect()),
            _ => match file.pdb_info() {
                Ok(Some(p)) => Some(format!(
                    "{}-{}",
                    p.guid()
                        .iter()
                        .map(|x| format!("{x:02x}"))
                        .collect::<String>(),
                    p.age()
                )),
                _ => None,
            },
        },
    };
    let bin = Bin {
        format,
        arch: format!("{:?}", file.architecture()),
        bits: if file.is_64() { 64 } else { 32 },
        endian: if file.is_little_endian() {
            "little"
        } else {
            "big"
        },
        kind: format!("{:?}", file.kind()).to_lowercase(),
        entry: file.entry(),
        build_id,
        relocatable,
        sections,
        segments,
        symbols,
    };
    Ok((file, bin))
}

fn read_file(path: &Path) -> Result<Vec<u8>, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > 4 << 30 {
        return Err(FmtError::TooLarge(format!(
            "{} object file; limit is 4 GiB",
            human(len)
        )));
    }
    Ok(std::fs::read(path)?)
}

/// Berkeley `size`-style totals.
fn totals(b: &Bin) -> Value {
    let (mut text, mut data, mut bss) = (0u64, 0u64, 0u64);
    for s in b.sections.iter().filter(|s| s.alloc) {
        match s.category {
            "bss" => bss += s.size,
            _ if s.flags.contains('W') => data += s.size,
            _ => text += s.size,
        }
    }
    json!({"text": text, "data": data, "bss": bss, "flash_estimate": text + data, "ram_estimate": data + bss,
           "text_h": human(text), "data_h": human(data), "bss_h": human(bss)})
}

type Dw<'a> = gimli::Dwarf<gimli::EndianSlice<'a, gimli::RunTimeEndian>>;

fn load_dwarf_sections<'d>(file: &object::File<'d>) -> gimli::DwarfSections<Cow<'d, [u8]>> {
    let load = |id: gimli::SectionId| -> Result<Cow<'d, [u8]>, gimli::Error> {
        Ok(file
            .section_by_name(id.name())
            .and_then(|s| s.uncompressed_data().ok())
            .unwrap_or(Cow::Borrowed(&[])))
    };
    gimli::DwarfSections::load(load).expect("section loader is infallible")
}

fn has_dwarf(file: &object::File<'_>) -> bool {
    file.section_by_name(".debug_info")
        .is_some_and(|s| s.size() > 0)
}

fn endian_of(file: &object::File<'_>) -> gimli::RunTimeEndian {
    if file.is_little_endian() {
        gimli::RunTimeEndian::Little
    } else {
        gimli::RunTimeEndian::Big
    }
}

fn attr_str(
    dwarf: &Dw<'_>,
    unit: &gimli::Unit<gimli::EndianSlice<'_, gimli::RunTimeEndian>>,
    v: gimli::AttributeValue<gimli::EndianSlice<'_, gimli::RunTimeEndian>>,
) -> Option<String> {
    dwarf
        .attr_string(unit, v)
        .ok()
        .map(|s| s.to_string_lossy().into_owned())
}

struct CuInfo {
    name: String,
    comp_dir: String,
    producer: String,
    language: String,
}

fn cu_root_info(
    dwarf: &Dw<'_>,
    unit: &gimli::Unit<gimli::EndianSlice<'_, gimli::RunTimeEndian>>,
) -> CuInfo {
    let mut info = CuInfo {
        name: unit
            .name
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        comp_dir: unit
            .comp_dir
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        producer: String::new(),
        language: String::new(),
    };
    let mut entries = unit.entries();
    if let Ok(Some(root)) = entries.next_dfs() {
        if let Some(v) = root.attr_value(gimli::DW_AT_producer) {
            info.producer = attr_str(dwarf, unit, v).unwrap_or_default();
        }
        if let Some(gimli::AttributeValue::Language(l)) = root.attr_value(gimli::DW_AT_language) {
            info.language = l
                .static_string()
                .unwrap_or("unknown")
                .trim_start_matches("DW_LANG_")
                .to_string();
        }
    }
    info
}

fn debug_summary(ctx: &Ctx, file: &object::File<'_>, b: &Bin) -> Result<Value, FmtError> {
    let debug_sections: Vec<Value> = b
        .sections
        .iter()
        .filter(|s| {
            s.category == "debug" || s.name.starts_with(".debug") || s.name.starts_with("__debug")
        })
        .map(|s| json!({"name": s.name, "size": s.size}))
        .collect();
    if !has_dwarf(file) {
        return Ok(json!({"has_dwarf": false, "sections": debug_sections,
            "gnu_debuglink": file.gnu_debuglink().ok().flatten().map(|(n, _)| String::from_utf8_lossy(n).into_owned())}));
    }
    let cow = load_dwarf_sections(file);
    let endian = endian_of(file);
    let dwarf = cow.borrow(|s| gimli::EndianSlice::new(s, endian));
    let mut units = dwarf.units();
    let mut count = 0usize;
    let mut producers: BTreeMap<String, usize> = BTreeMap::new();
    let mut langs: BTreeMap<String, usize> = BTreeMap::new();
    let mut version = None;
    while let Ok(Some(h)) = units.next() {
        count += 1;
        version.get_or_insert(h.version());
        if count <= 2000 {
            ctx.check_deadline()?;
            if let Ok(u) = dwarf.unit(h) {
                let i = cu_root_info(&dwarf, &u);
                if !i.producer.is_empty() {
                    *producers.entry(i.producer).or_default() += 1;
                }
                if !i.language.is_empty() {
                    *langs.entry(i.language).or_default() += 1;
                }
            }
        }
    }
    let mut prods: Vec<(String, usize)> = producers.into_iter().collect();
    prods.sort_by_key(|p| std::cmp::Reverse(p.1));
    Ok(json!({
        "has_dwarf": true,
        "dwarf_version": version,
        "compile_units": count,
        "languages": langs,
        "producers": prods.into_iter().take(5).map(|(p, n)| json!({"producer": p, "units": n})).collect::<Vec<_>>(),
        "sections": debug_sections,
    }))
}

fn inspect(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let data = read_file(path)?;
    let (file, b) = parse(&data)?;
    let top_n = arg_usize(args, "top_symbols", 50)?;
    let mut by_size: Vec<&Sym> = b.symbols.iter().filter(|s| s.size > 0).collect();
    by_size.sort_by(|a, c| c.size.cmp(&a.size).then(a.name.cmp(&c.name)));
    let sections: Vec<Value> = b
        .sections
        .iter()
        .take(ctx.max_rows)
        .map(|s| {
            let mut v = json!({"name": s.name, "addr": hex(s.addr), "size": s.size, "kind": s.category, "flags": s.flags, "align": s.align});
            if s.lma != s.addr {
                v["lma"] = json!(hex(s.lma));
            }
            v
        })
        .collect();
    let segments: Vec<Value> = b
        .segments
        .iter()
        .map(|g| {
            json!({"index": g.index, "type": g.ptype, "vaddr": hex(g.vaddr), "paddr": hex(g.paddr), "memsz": g.memsz, "filesz": g.filesz, "flags": g.flags})
        })
        .collect();
    let funcs = b.symbols.iter().filter(|s| s.kind == "function").count();
    let objs = b.symbols.iter().filter(|s| s.kind == "object").count();
    let summary = json!({
        "format": b.format,
        "arch": b.arch,
        "bits": b.bits,
        "endian": b.endian,
        "kind": b.kind,
        "entry": hex(b.entry),
        "build_id": b.build_id,
        "file_bytes": data.len(),
        "size": totals(&b),
        "section_count": b.sections.len(),
        "sections": sections,
        "segments": segments,
        "symbol_count": b.symbols.len(),
        "function_count": funcs,
        "object_count": objs,
        "top_symbols_by_size": by_size.iter().take(top_n).map(|s| json!({"name": s.name, "addr": hex(s.addr), "size": s.size, "kind": s.kind, "section": s.section})).collect::<Vec<_>>(),
        "debug": debug_summary(ctx, &file, &b)?,
    });
    Ok(OpResult {
        summary,
        outputs: vec![],
        truncated: b.sections.len() > ctx.max_rows,
    })
}

// ---------- query ----------

fn q_symbols(ctx: &Ctx, b: &Bin, args: &Value) -> Result<OpResult, FmtError> {
    let name = arg_str(args, "name");
    let re = arg_str(args, "pattern")
        .map(Regex::new)
        .transpose()
        .map_err(|e| FmtError::Args(format!("bad `pattern` regex: {e}")))?;
    let section = arg_str(args, "section");
    let kind = arg_str(args, "symbol_kind");
    let min_size = arg_num(args, "min_size")?.unwrap_or(0);
    let at = arg_num(args, "address")?;
    let mut hits: Vec<&Sym> = b
        .symbols
        .iter()
        .filter(|s| name.is_none_or(|n| s.name == n || s.raw == n))
        .filter(|s| {
            re.as_ref()
                .is_none_or(|r| r.is_match(&s.name) || r.is_match(&s.raw))
        })
        .filter(|s| section.is_none_or(|n| s.section == n))
        .filter(|s| kind.is_none_or(|k| s.kind == k))
        .filter(|s| s.size >= min_size)
        .filter(|s| {
            at.is_none_or(|a| {
                a == s.addr
                    || (a >= s.addr && a < s.addr + s.size)
                    || (a & !1) >= s.addr && (a & !1) < s.addr + s.size
            })
        })
        .collect();
    match arg_str(args, "sort").unwrap_or("size") {
        "addr" | "address" => hits.sort_by_key(|s| s.addr),
        "name" => hits.sort_by(|a, c| a.name.cmp(&c.name)),
        _ => hits.sort_by(|a, c| c.size.cmp(&a.size).then(a.addr.cmp(&c.addr))),
    }
    let total: u64 = hits.iter().map(|s| s.size).sum();
    let rows = hits
        .iter()
        .map(|s| {
            vec![
                s.name.clone(),
                s.raw.clone(),
                hex(s.addr),
                s.size.to_string(),
                s.kind.to_string(),
                s.section.clone(),
                if s.global { "global" } else { "local" }.to_string(),
            ]
        })
        .collect();
    let (rows, outputs, truncated) = rows_result(
        ctx,
        "symbols",
        &[
            "name", "raw_name", "addr", "size", "kind", "section", "binding",
        ],
        rows,
        false,
    )?;
    Ok(OpResult {
        summary: json!({"query": "symbols", "matches": hits.len(), "total_size": total, "rows": rows}),
        outputs,
        truncated,
    })
}

fn addresses_arg(args: &Value) -> Result<Vec<u64>, FmtError> {
    let list = match args.get("addresses").or_else(|| args.get("address")) {
        Some(Value::Array(a)) => a.clone(),
        Some(v) => vec![v.clone()],
        None => {
            return Err(FmtError::Args(
                "`addresses` is required: a list of addresses (hex strings or integers)".into(),
            ))
        }
    };
    list.iter()
        .map(|v| crate::parse_num(v).ok_or_else(|| FmtError::Args(format!("bad address {v}"))))
        .collect()
}

fn q_addr2line(
    ctx: &Ctx,
    file: &object::File<'_>,
    b: &Bin,
    args: &Value,
) -> Result<OpResult, FmtError> {
    let addrs = addresses_arg(args)?;
    let symmap = file.symbol_map();
    let sym_of = |a: u64| -> Option<String> {
        let s = symmap.containing(a).or_else(|| symmap.containing(a & !1))?;
        let off = a.saturating_sub(s.address());
        Some(if off == 0 {
            demangle(s.name())
        } else {
            format!("{}+{off:#x}", demangle(s.name()))
        })
    };
    // ELF symbol table as a second source (symbol_map only keeps functions/objects with names).
    let containing = |a: u64| -> Option<&Sym> {
        b.symbols
            .iter()
            .filter(|s| s.size > 0 && a >= s.addr && a < s.addr + s.size)
            .min_by_key(|s| s.size)
    };
    let mut rows = Vec::new();
    let mut results = Vec::new();
    let dwarf_present = has_dwarf(file);
    let cow = load_dwarf_sections(file);
    let endian = endian_of(file);
    let ctx2 = if dwarf_present {
        Some(
            addr2line::Context::from_dwarf(cow.borrow(|s| gimli::EndianSlice::new(s, endian)))
                .map_err(|e| FmtError::Parse(format!("DWARF: {e}")))?,
        )
    } else {
        None
    };
    for a in addrs {
        ctx.check_deadline()?;
        let mut frames = Vec::new();
        if let Some(c) = &ctx2 {
            for probe in [a, a & !1] {
                let mut it = c
                    .find_frames(probe)
                    .skip_all_loads()
                    .map_err(|e| FmtError::Parse(format!("DWARF: {e}")))?;
                while let Ok(Some(f)) = it.next() {
                    let func = f
                        .function
                        .as_ref()
                        .and_then(|n| n.demangle().ok())
                        .map(|n| n.into_owned());
                    let (file, line, col) = f
                        .location
                        .as_ref()
                        .map(|l| (l.file.map(str::to_string), l.line, l.column))
                        .unwrap_or((None, None, None));
                    frames
                        .push(json!({"function": func, "file": file, "line": line, "column": col}));
                }
                if !frames.is_empty() || probe == (a & !1) {
                    break;
                }
            }
        }
        let symbol =
            sym_of(a).or_else(|| containing(a).map(|s| format!("{}+{:#x}", s.name, a - s.addr)));
        let section = b
            .sections
            .iter()
            .find(|s| s.alloc && a >= s.addr && a < s.addr + s.size.max(1))
            .map(|s| s.name.clone());
        // frames[0] is the innermost (possibly inlined) function; the last is the real caller.
        let first = frames.first().cloned().unwrap_or(Value::Null);
        rows.push(vec![
            hex(a),
            first
                .get("function")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| symbol.clone())
                .unwrap_or_default(),
            first
                .get("file")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            first
                .get("line")
                .and_then(Value::as_u64)
                .map(|l| l.to_string())
                .unwrap_or_default(),
            symbol.clone().unwrap_or_default(),
            section.clone().unwrap_or_default(),
        ]);
        results.push(json!({
            "address": hex(a),
            "function": first.get("function").cloned().unwrap_or(Value::Null),
            "file": first.get("file").cloned().unwrap_or(Value::Null),
            "line": first.get("line").cloned().unwrap_or(Value::Null),
            "inline_frames": if frames.len() > 1 { Value::Array(frames) } else { Value::Null },
            "symbol": symbol,
            "section": section,
        }));
    }
    let (_, outputs, truncated) = rows_result(
        ctx,
        "addr2line",
        &["address", "function", "file", "line", "symbol", "section"],
        rows,
        false,
    )?;
    let n = results.len().min(ctx.max_rows);
    results.truncate(n);
    Ok(OpResult {
        summary: json!({"query": "addr2line", "dwarf": dwarf_present, "results": results}),
        outputs,
        truncated,
    })
}

fn alloc_ranges(b: &Bin) -> Vec<(u64, u64)> {
    let mut r: Vec<(u64, u64)> = b
        .sections
        .iter()
        .filter(|s| s.alloc && s.size > 0)
        .map(|s| (s.addr, s.addr + s.size))
        .collect();
    r.sort_unstable();
    r
}

fn in_ranges(r: &[(u64, u64)], a: u64) -> bool {
    let i = r.partition_point(|x| x.0 <= a);
    i > 0 && a < r[i - 1].1
}

fn q_size_by(
    ctx: &Ctx,
    file: &object::File<'_>,
    b: &Bin,
    args: &Value,
) -> Result<OpResult, FmtError> {
    let group = arg_str(args, "group").unwrap_or("compile_unit");
    if group == "section" {
        let mut secs: Vec<&Sec> = b
            .sections
            .iter()
            .filter(|s| s.alloc && s.size > 0)
            .collect();
        secs.sort_by_key(|s| std::cmp::Reverse(s.size));
        let rows = secs
            .iter()
            .map(|s| {
                vec![
                    s.name.clone(),
                    s.size.to_string(),
                    s.category.to_string(),
                    hex(s.addr),
                ]
            })
            .collect();
        let (rows, outputs, truncated) = rows_result(
            ctx,
            "size-by-section",
            &["section", "size", "kind", "addr"],
            rows,
            false,
        )?;
        return Ok(OpResult {
            summary: json!({"query": "size_by", "group": "section", "rows": rows}),
            outputs,
            truncated,
        });
    }
    if !has_dwarf(file) {
        return Err(FmtError::Unsupported(format!(
            "size by {group} needs DWARF debug info, which this file lacks; use group=\"section\" or the symbols query"
        )));
    }
    let ranges = alloc_ranges(b);
    let cow = load_dwarf_sections(file);
    let endian = endian_of(file);
    let dwarf = cow.borrow(|s| gimli::EndianSlice::new(s, endian));
    let mut sizes: HashMap<String, (u64, String)> = HashMap::new();
    let mut units = dwarf.units();
    let mut covered = 0u64;
    while let Some(h) = units
        .next()
        .map_err(|e| FmtError::Parse(format!("DWARF: {e}")))?
    {
        ctx.check_deadline()?;
        let Ok(unit) = dwarf.unit(h) else { continue };
        match group {
            "file" | "source_file" => {
                let Some(program) = unit.line_program.clone() else {
                    continue;
                };
                let mut rows = program.rows();
                let mut names: HashMap<u64, String> = HashMap::new();
                let mut prev: Option<(u64, u64)> = None;
                while let Ok(Some((header, row))) = rows.next_row() {
                    let a = row.address();
                    if let Some((pa, pf)) = prev.take() {
                        if a > pa && in_ranges(&ranges, pa) {
                            let name = names
                                .entry(pf)
                                .or_insert_with(|| {
                                    header
                                        .file(pf)
                                        .map(|f| {
                                            let n = attr_str(&dwarf, &unit, f.path_name())
                                                .unwrap_or_default();
                                            let d = f
                                                .directory(header)
                                                .and_then(|d| attr_str(&dwarf, &unit, d));
                                            match d {
                                                Some(d) if !n.starts_with('/') && !d.is_empty() => {
                                                    format!("{d}/{n}")
                                                }
                                                _ => n,
                                            }
                                        })
                                        .unwrap_or_else(|| "?".into())
                                })
                                .clone();
                            let e = sizes.entry(name).or_default();
                            e.0 += a - pa;
                            covered += a - pa;
                        }
                    }
                    if !row.end_sequence() {
                        prev = Some((a, row.file_index()));
                    }
                }
            }
            "compile_unit" | "cu" => {
                let info = cu_root_info(&dwarf, &unit);
                let mut total = 0u64;
                if let Ok(mut it) = dwarf.unit_ranges(&unit) {
                    while let Ok(Some(r)) = it.next() {
                        if r.end > r.begin && in_ranges(&ranges, r.begin) {
                            total += r.end - r.begin;
                        }
                    }
                }
                let name = if info.name.is_empty() {
                    format!("<unit @{:?}>", unit.header.offset())
                } else if !info.name.starts_with('/') && !info.comp_dir.is_empty() {
                    format!("{}/{}", info.comp_dir, info.name)
                } else {
                    info.name
                };
                let e = sizes.entry(name).or_default();
                e.0 += total;
                e.1 = info.language;
                covered += total;
            }
            g => {
                return Err(FmtError::Args(format!(
                    "unknown group `{g}`; use compile_unit, file or section"
                )))
            }
        }
    }
    let mut v: Vec<(String, (u64, String))> =
        sizes.into_iter().filter(|(_, (s, _))| *s > 0).collect();
    v.sort_by(|a, c| c.1 .0.cmp(&a.1 .0).then(a.0.cmp(&c.0)));
    let headers: &[&str] = if group == "file" || group == "source_file" {
        &["file", "code_bytes"]
    } else {
        &["compile_unit", "code_bytes", "language"]
    };
    let rows = v
        .iter()
        .map(|(n, (s, l))| {
            let mut r = vec![n.clone(), s.to_string()];
            if headers.len() == 3 {
                r.push(l.clone());
            }
            r
        })
        .collect();
    let (rows, outputs, truncated) =
        rows_result(ctx, &format!("size-by-{group}"), headers, rows, false)?;
    Ok(OpResult {
        summary: json!({"query": "size_by", "group": group, "groups": v.len(), "attributed_bytes": covered,
            "note": "bytes of code/data address ranges described by DWARF (line tables for files, DW_AT_ranges for units)", "rows": rows}),
        outputs,
        truncated,
    })
}

fn q_strings(ctx: &Ctx, data: &[u8], b: &Bin, args: &Value) -> Result<OpResult, FmtError> {
    let min_len = arg_usize(args, "min_len", 4)?.max(1);
    let re = arg_str(args, "pattern")
        .map(Regex::new)
        .transpose()
        .map_err(|e| FmtError::Args(format!("bad `pattern` regex: {e}")))?;
    let wanted: Option<Vec<String>> = match args.get("section") {
        Some(Value::String(s)) => Some(vec![s.clone()]),
        Some(Value::Array(a)) => Some(
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
        ),
        _ => None,
    };
    let secs: Vec<&Sec> = b
        .sections
        .iter()
        .filter(|s| s.file_range.is_some())
        .filter(|s| match &wanted {
            Some(w) => w.contains(&s.name),
            None => {
                s.alloc && s.category != "code" && s.category != "bss"
                    || (!s.alloc && s.name == ".comment")
            }
        })
        .collect();
    if secs.is_empty() {
        return Err(FmtError::Args(
            "no matching sections with file data; pass `section` (e.g. \".rodata\")".into(),
        ));
    }
    let mut rows = Vec::new();
    for s in &secs {
        ctx.check_deadline()?;
        let (off, len) = s.file_range.unwrap();
        let Some(bytes) = data.get(off as usize..(off + len) as usize) else {
            continue;
        };
        let mut i = 0;
        while i < bytes.len() {
            let start = i;
            while i < bytes.len() && (bytes[i] == b'\t' || (0x20..0x7f).contains(&bytes[i])) {
                i += 1;
            }
            if i - start >= min_len {
                let text = String::from_utf8_lossy(&bytes[start..i]).into_owned();
                if re.as_ref().is_none_or(|r| r.is_match(&text)) {
                    let mut t = text;
                    if t.len() > 300 {
                        t.truncate(300);
                        t.push('…');
                    }
                    rows.push(vec![hex(s.addr + start as u64), s.name.clone(), t]);
                }
            }
            i += 1;
        }
    }
    let n = rows.len();
    let (rows, outputs, truncated) =
        rows_result(ctx, "strings", &["addr", "section", "string"], rows, false)?;
    Ok(OpResult {
        summary: json!({"query": "strings", "sections": secs.iter().map(|s| s.name.clone()).collect::<Vec<_>>(), "matches": n, "rows": rows}),
        outputs,
        truncated,
    })
}

fn query(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let data = read_file(path)?;
    let (file, b) = parse(&data)?;
    match arg_str(args, "kind").unwrap_or("symbols") {
        "symbols" | "symbol" => q_symbols(ctx, &b, args),
        "addr2line" | "address" => q_addr2line(ctx, &file, &b, args),
        "size_by" | "sizes" => q_size_by(ctx, &file, &b, args),
        "strings" => q_strings(ctx, &data, &b, args),
        k => Err(FmtError::Args(format!(
            "unknown query kind `{k}`; use symbols, addr2line, size_by or strings"
        ))),
    }
}

// ---------- render ----------

fn cat_color(c: &str) -> (&'static str, &'static str) {
    match c {
        "code" => mapsvg::CODE,
        "rodata" => mapsvg::RODATA,
        "data" => mapsvg::DATA,
        "bss" => mapsvg::BSS,
        _ => mapsvg::OTHER,
    }
}

type Legend = Vec<(String, &'static str, &'static str)>;

fn map_parts(b: &Bin, show_lma: bool) -> (Vec<Lane>, String, Legend) {
    let mut secs: Vec<Sec> = b
        .sections
        .iter()
        .filter(|s| s.alloc && s.size > 0)
        .cloned()
        .collect();
    if b.relocatable {
        // Relocatable objects have every section at 0: lay them out back to back.
        let mut at = 0u64;
        for s in &mut secs {
            let al = s.align.max(1);
            at = at.div_ceil(al) * al;
            s.addr = at;
            s.lma = at;
            at += s.size;
        }
    }
    let sec_blocks: Vec<Block> = secs
        .iter()
        .map(|s| {
            let (f, st) = cat_color(s.category);
            Block {
                start: s.addr,
                size: s.size,
                label: s.name.clone(),
                sub: format!("{} {}", s.category, s.flags),
                fill: f,
                stroke: st,
            }
        })
        .collect();
    let mut lanes = Vec::new();
    let loads: Vec<&Seg> = b
        .segments
        .iter()
        .filter(|g| g.ptype == "LOAD" && g.memsz > 0)
        .collect();
    if !loads.is_empty() && !b.relocatable {
        let seg_blocks = loads
            .iter()
            .map(|g| {
                let (f, st) = if g.flags.contains('X') {
                    mapsvg::CODE
                } else if g.flags.contains('W') {
                    mapsvg::DATA
                } else {
                    mapsvg::RODATA
                };
                Block {
                    start: g.vaddr,
                    size: g.memsz,
                    label: format!("LOAD #{}", g.index),
                    sub: g.flags.clone(),
                    fill: f,
                    stroke: st,
                }
            })
            .collect();
        lanes.push(Lane {
            title: "Segments (VMA)".into(),
            weight: 0.75,
            blocks: seg_blocks,
        });
    }
    lanes.push(Lane {
        title: "Sections".into(),
        weight: 1.3,
        blocks: sec_blocks,
    });
    let lma_blocks: Vec<Block> = secs
        .iter()
        .filter(|s| s.lma != s.addr && s.file_range.is_some())
        .map(|s| {
            let (f, st) = cat_color(s.category);
            Block {
                start: s.lma,
                size: s.size,
                label: format!("{} (load image)", s.name),
                sub: format!("→ {}", hex(s.addr)),
                fill: f,
                stroke: st,
            }
        })
        .collect();
    if show_lma && !lma_blocks.is_empty() {
        lanes.push(Lane {
            title: "Load copies (LMA ≠ VMA)".into(),
            weight: 1.0,
            blocks: lma_blocks,
        });
    }
    let t = totals(b);
    let sub = format!(
        "{} {}-bit {} · entry {} · text {} · data {} · bss {}{}",
        b.arch,
        b.bits,
        b.kind,
        hex(b.entry),
        t["text_h"].as_str().unwrap_or(""),
        t["data_h"].as_str().unwrap_or(""),
        t["bss_h"].as_str().unwrap_or(""),
        if b.relocatable {
            " · relocatable: sections laid out back to back"
        } else {
            ""
        }
    );
    let legend: Legend = ["code", "rodata", "data", "bss", "other"]
        .iter()
        .filter(|c| secs.iter().any(|s| s.category == **c))
        .map(|c| {
            let (f, s) = cat_color(c);
            (c.to_string(), f, s)
        })
        .collect();
    (lanes, sub, legend)
}

fn map_svg(b: &Bin, title: &str, show_lma: bool) -> String {
    let (lanes, sub, legend) = map_parts(b, show_lma);
    mapsvg::memory_map_svg(title, &sub, &lanes, &legend)
}

/// Before/after maps with the same lanes, legend and row geometry, for a compare pair.
fn map_svg_pair(a: &Bin, b: &Bin, ta: &str, tb: &str) -> (String, String) {
    let (mut la, sa, ga) = map_parts(a, true);
    let (mut lb, sb, gb) = map_parts(b, true);
    let order = ["Segments (VMA)", "Sections", "Load copies (LMA ≠ VMA)"];
    for lanes in [&mut la, &mut lb] {
        let missing: Vec<&str> = order
            .iter()
            .copied()
            .filter(|t| !lanes.iter().any(|l| l.title == *t))
            .collect();
        for t in missing {
            let weight = match t {
                "Segments (VMA)" => 0.75,
                "Sections" => 1.3,
                _ => 1.0,
            };
            lanes.push(Lane {
                title: t.into(),
                weight,
                blocks: vec![],
            });
        }
        lanes.sort_by_key(|l| order.iter().position(|t| *t == l.title));
    }
    let mut legend = ga;
    for g in gb {
        if !legend.iter().any(|x| x.0 == g.0) {
            legend.push(g);
        }
    }
    (
        mapsvg::memory_map_svg_aligned(ta, &sa, &la, &legend, &lb),
        mapsvg::memory_map_svg_aligned(tb, &sb, &lb, &legend, &la),
    )
}

fn render(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let data = read_file(path)?;
    let (_, b) = parse(&data)?;
    let n = b.sections.iter().filter(|s| s.alloc && s.size > 0).count();
    if n == 0 {
        return Err(FmtError::Unsupported(
            "no allocated sections to draw".into(),
        ));
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("binary");
    let svg = map_svg(
        &b,
        &format!("Memory map: {name}"),
        arg_bool(args, "show_lma", true),
    );
    let outputs = write_svg_png(
        ctx,
        &format!("{}-memmap", file_stem(path)),
        &svg,
        arg_usize(args, "width", 1600)? as u32,
        None,
    )?;
    Ok(OpResult {
        summary: json!({"sections_drawn": n, "segments": b.segments.len(), "size": totals(&b)}),
        outputs,
        truncated: false,
    })
}

// ---------- convert ----------

/// Flash image of an ELF: allocated sections with file contents at their load addresses (like objcopy).
pub(crate) fn load_image(path: &Path) -> Result<MemImage, FmtError> {
    let data = read_file(path)?;
    let (_, b) = parse(&data)?;
    if b.format != "elf" {
        return Err(FmtError::Unsupported(format!(
            "memory image export from {} files; only ELF is supported",
            b.format
        )));
    }
    let mut recs = Vec::new();
    for s in b.sections.iter().filter(|s| s.alloc && s.size > 0) {
        if let Some((off, len)) = s.file_range {
            if let Some(bytes) = data.get(off as usize..(off + len) as usize) {
                recs.push((s.lma, bytes.to_vec()));
            }
        }
    }
    if recs.is_empty() {
        // No section headers: fall back to PT_LOAD file contents at p_paddr.
        for g in b
            .segments
            .iter()
            .filter(|g| g.ptype == "LOAD" && g.filesz > 0)
        {
            if let Some(bytes) = data.get(g.offset as usize..(g.offset + g.filesz) as usize) {
                recs.push((g.paddr, bytes.to_vec()));
            }
        }
    }
    let (chunks, overlap) = MemImage::from_records(recs);
    Ok(MemImage {
        chunks,
        start: Some(Start::Linear(b.entry)),
        overlap_bytes: overlap,
        ..Default::default()
    })
}

fn convert(ctx: &Ctx, path: &Path, to: &str, args: &Value) -> Result<OpResult, FmtError> {
    let img = load_image(path)?;
    if img.chunks.is_empty() {
        return Err(FmtError::Unsupported(
            "no loadable contents (only NOBITS or no allocated sections)".into(),
        ));
    }
    let mut r = crate::hexfmt::write_image(ctx, &img, &file_stem(path), to, args)?;
    r.summary["source"] =
        json!("allocated ELF sections with file contents at their load addresses (LMA)");
    Ok(r)
}

// ---------- diff ----------

fn sym_keys(b: &Bin) -> BTreeMap<String, &Sym> {
    let mut m: BTreeMap<String, &Sym> = BTreeMap::new();
    for s in b.symbols.iter().filter(|s| s.section != "*UND*") {
        let key = if s.global {
            s.name.clone()
        } else {
            format!("{} [{}]", s.name, s.section)
        };
        let mut k = key.clone();
        let mut i = 2;
        while m.contains_key(&k) {
            k = format!("{key} #{i}");
            i += 1;
        }
        m.insert(k, s);
    }
    m
}

fn change(before: Option<u64>, after: Option<u64>) -> &'static str {
    match (before, after) {
        (None, Some(_)) => "added",
        (Some(_), None) => "removed",
        (Some(a), Some(b)) if b > a => "grown",
        (Some(a), Some(b)) if b < a => "shrunk",
        _ => "same",
    }
}

fn diff(ctx: &Ctx, pa: &Path, pb: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let da = read_file(pa)?;
    let db = read_file(pb)?;
    let (_, a) = parse(&da)?;
    let (_, b) = parse(&db)?;
    let include_same = arg_bool(args, "include_unchanged", false);

    let mut sec_rows: Vec<(i64, Vec<String>)> = Vec::new();
    let secs_a: BTreeMap<&str, &Sec> = a.sections.iter().map(|s| (s.name.as_str(), s)).collect();
    let secs_b: BTreeMap<&str, &Sec> = b.sections.iter().map(|s| (s.name.as_str(), s)).collect();
    let mut names: Vec<&str> = secs_a.keys().chain(secs_b.keys()).copied().collect();
    names.sort_unstable();
    names.dedup();
    for n in names {
        let x = secs_a.get(n).map(|s| s.size);
        let y = secs_b.get(n).map(|s| s.size);
        let c = change(x, y);
        if c == "same" && !include_same {
            continue;
        }
        let delta = y.unwrap_or(0) as i64 - x.unwrap_or(0) as i64;
        sec_rows.push((
            delta,
            vec![
                c.into(),
                n.into(),
                x.map(|v| v.to_string()).unwrap_or_default(),
                y.map(|v| v.to_string()).unwrap_or_default(),
                format!("{delta:+}"),
            ],
        ));
    }
    sec_rows.sort_by_key(|r| std::cmp::Reverse(r.0.abs()));

    let ka = sym_keys(&a);
    let kb = sym_keys(&b);
    let mut keys: Vec<&String> = ka.keys().chain(kb.keys()).collect();
    keys.sort_unstable();
    keys.dedup();
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut sym_rows: Vec<(i64, Vec<String>)> = Vec::new();
    for k in keys {
        let x = ka.get(k).map(|s| s.size);
        let y = kb.get(k).map(|s| s.size);
        let c = change(x, y);
        *counts.entry(c).or_default() += 1;
        if c == "same" && !include_same {
            continue;
        }
        let s = kb.get(k).or_else(|| ka.get(k)).unwrap();
        let delta = y.unwrap_or(0) as i64 - x.unwrap_or(0) as i64;
        if delta == 0 && c != "same" && x.is_some() && y.is_some() {
            continue;
        }
        sym_rows.push((
            delta,
            vec![
                c.into(),
                k.clone(),
                s.section.clone(),
                x.map(|v| v.to_string()).unwrap_or_default(),
                y.map(|v| v.to_string()).unwrap_or_default(),
                format!("{delta:+}"),
            ],
        ));
    }
    sym_rows.sort_by(|p, q| q.0.abs().cmp(&p.0.abs()).then(p.1[1].cmp(&q.1[1])));
    let ta = totals(&a);
    let tb = totals(&b);
    let d = |k: &str| tb[k].as_i64().unwrap_or(0) - ta[k].as_i64().unwrap_or(0);
    let (sec_json, mut outputs, t1) = rows_result(
        ctx,
        "section-diff",
        &["change", "section", "before", "after", "delta"],
        sec_rows.into_iter().map(|r| r.1).collect(),
        false,
    )?;
    let (sym_json, o2, t2) = rows_result(
        ctx,
        "symbol-diff",
        &["change", "symbol", "section", "before", "after", "delta"],
        sym_rows.into_iter().map(|r| r.1).collect(),
        false,
    )?;
    outputs.extend(o2);
    let summary = json!({
        "totals": {
            "before": ta, "after": tb,
            "delta": {"text": d("text"), "data": d("data"), "bss": d("bss"), "flash_estimate": d("flash_estimate"), "ram_estimate": d("ram_estimate")},
        },
        "file_bytes": {"before": da.len(), "after": db.len()},
        "symbol_changes": {"added": counts.get("added").copied().unwrap_or(0), "removed": counts.get("removed").copied().unwrap_or(0),
                            "grown": counts.get("grown").copied().unwrap_or(0), "shrunk": counts.get("shrunk").copied().unwrap_or(0),
                            "unchanged": counts.get("same").copied().unwrap_or(0)},
        "build_id": {"before": a.build_id, "after": b.build_id},
        "sections": sec_json,
        "symbols": sym_json,
    });
    if arg_bool(args, "visual", true) {
        let w = arg_usize(args, "width", 1600)? as u32;
        let na = pa.file_name().and_then(|s| s.to_str()).unwrap_or("before");
        let nb = pb.file_name().and_then(|s| s.to_str()).unwrap_or("after");
        if a.sections.iter().any(|s| s.alloc && s.size > 0)
            && b.sections.iter().any(|s| s.alloc && s.size > 0)
        {
            let (sa, sb) = map_svg_pair(&a, &b, &format!("Before: {na}"), &format!("After: {nb}"));
            let mut o = write_svg_png(ctx, "memmap-before", &sa, w, Some("before"))?;
            o.extend(write_svg_png(ctx, "memmap-after", &sb, w, Some("after"))?);
            o.extend(outputs);
            outputs = o;
        }
    }
    Ok(OpResult {
        summary,
        outputs,
        truncated: t1 || t2,
    })
}

// ---------- schema & trait ----------

fn schema(op: Op) -> Value {
    let width = json!({"type": "integer", "default": 1600, "description": "PNG width in pixels"});
    match op {
        Op::Inspect => json!({"type": "object", "properties": {
            "top_symbols": {"type": "integer", "default": 50, "description": "How many of the largest symbols to list"}
        }}),
        Op::Query => json!({"type": "object", "required": ["kind"], "properties": {
            "kind": {"type": "string", "enum": ["symbols", "addr2line", "size_by", "strings"],
                     "description": "symbols: look up symbols; addr2line: map addresses to function/file/line (DWARF, falls back to the symbol table); size_by: code size grouped by compile unit, source file or section; strings: printable strings in sections"},
            "name": {"type": "string", "description": "symbols: exact symbol name (raw or demangled)"},
            "pattern": {"type": "string", "description": "symbols/strings: regex matched against names or string text"},
            "section": {"type": ["string", "array"], "items": {"type": "string"}, "description": "symbols: only symbols in this section; strings: section(s) to scan (default: allocated read-only/data sections and .comment)"},
            "symbol_kind": {"type": "string", "enum": ["function", "object", "tls", "label", "other"], "description": "symbols: filter by kind"},
            "min_size": {"type": "integer", "description": "symbols: minimum size in bytes"},
            "address": {"type": ["string", "integer"], "description": "symbols: symbols containing this address; addr2line: a single address"},
            "addresses": {"type": "array", "items": {"type": ["string", "integer"]}, "description": "addr2line: addresses as \"0x...\" strings or integers (Thumb bit 0 tolerated)"},
            "sort": {"type": "string", "enum": ["size", "addr", "name"], "default": "size", "description": "symbols: row order"},
            "group": {"type": "string", "enum": ["compile_unit", "file", "section"], "default": "compile_unit", "description": "size_by: grouping"},
            "min_len": {"type": "integer", "default": 4, "description": "strings: minimum run of printable characters"}
        }}),
        Op::Render => json!({"type": "object", "properties": {
            "width": width,
            "show_lma": {"type": "boolean", "default": true, "description": "Add a lane with the flash load copies of sections whose load address differs (e.g. .data)"}
        }}),
        Op::Convert => {
            json!({"type": "object", "description": "Export allocated sections with contents at their load addresses (objcopy -O ihex/srec/binary).", "properties": {
                "from": {"type": ["string", "integer"], "description": "Only export bytes at or above this address"},
                "to": {"type": ["string", "integer"], "description": "Only export bytes below this address"},
                "record_len": {"type": "integer", "description": "Data bytes per HEX/S-record line"},
                "fill": {"type": ["string", "integer"], "default": "0xFF", "description": "bin: gap fill byte"},
                "max_bytes": {"type": "integer", "default": 268435456, "description": "bin: refuse outputs spanning more than this"},
                "start_address": {"type": ["string", "integer"], "description": "Override the start address record (default: ELF entry)"},
                "header": {"type": "string", "description": "S0 header text"}
            }})
        }
        Op::Diff => {
            json!({"type": "object", "description": "bloaty-style size diff: section and symbol sizes added, removed, grown or shrunk.", "properties": {
                "include_unchanged": {"type": "boolean", "default": false, "description": "Also list sections/symbols whose size did not change"},
                "visual": {"type": "boolean", "default": true, "description": "Write before/after memory-map PNGs"},
                "width": width
            }})
        }
        Op::Edit => json!({"type": "object"}),
    }
}

impl Format for ElfFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }
    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        if head.starts_with(b"\x7fELF") {
            // Shared objects and PIE executables (ET_DYN) are desktop programs: `binary` scores them higher.
            let et = head.get(16..18).map(|t| {
                if head.get(5) == Some(&2) {
                    u16::from_be_bytes([t[0], t[1]])
                } else {
                    u16::from_le_bytes([t[0], t[1]])
                }
            });
            return if et == Some(3) { 90 } else { 100 };
        }
        let m = head
            .get(..4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .unwrap_or(0);
        if matches!(m, 0xfeed_face | 0xfeed_facf | 0xcefa_edfe | 0xcffa_edfe) {
            return 90;
        }
        if head.starts_with(b"MZ")
            && matches!(
                crate::lower_ext(path).as_str(),
                "exe" | "dll" | "efi" | "sys"
            )
        {
            return 80;
        }
        0
    }
    fn args_schema(&self, op: Op) -> Value {
        schema(op)
    }
    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        inspect(ctx, path, args)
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
