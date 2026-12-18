//! WebAssembly modules (and a top-level view of components) through wasmparser; WAT through wasmprinter.

use crate::{hex, human};
use formats::{Ctx, FmtError};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use wasmparser::{Encoding, ExternalKind, KnownCustom, Name, Parser, Payload, TypeRef};

/// Largest module wasmprinter is asked to print (it cannot be interrupted).
const MAX_PRINT: usize = 64 << 20;

pub(crate) struct Import {
    pub module: String,
    pub name: String,
    pub kind: &'static str,
}

pub(crate) struct Export {
    pub name: String,
    pub kind: &'static str,
    pub index: u32,
}

pub(crate) struct Func {
    pub index: u32,
    pub name: Option<String>,
    pub imported: bool,
    /// Body range in the file (defined functions).
    pub body: Option<(usize, usize)>,
}

#[derive(Default)]
pub(crate) struct Module {
    pub component: bool,
    pub version: u16,
    pub sections: Vec<(String, usize, usize)>,
    pub imports: Vec<Import>,
    pub exports: Vec<Export>,
    pub funcs: Vec<Func>,
    pub types: u32,
    pub tables: u32,
    pub memories: Vec<String>,
    pub globals: u32,
    pub data_segments: u32,
    pub elements: u32,
    pub start: Option<u32>,
    pub custom: Vec<String>,
    pub producers: BTreeMap<String, Vec<String>>,
}

fn kind_name(k: ExternalKind) -> &'static str {
    match k {
        ExternalKind::Func | ExternalKind::FuncExact => "func",
        ExternalKind::Table => "table",
        ExternalKind::Memory => "memory",
        ExternalKind::Global => "global",
        ExternalKind::Tag => "tag",
    }
}

fn pe(e: wasmparser::BinaryReaderError) -> FmtError {
    FmtError::Parse(format!("wasm: {e}"))
}

pub(crate) fn parse(ctx: &Ctx, data: &[u8]) -> Result<Module, FmtError> {
    let mut m = Module::default();
    let mut imported_funcs = 0u32;
    let mut defined = 0u32;
    let mut names: BTreeMap<u32, String> = BTreeMap::new();
    let mut depth = 0usize;
    for payload in Parser::new(0).parse_all(data) {
        ctx.check_deadline()?;
        let payload = payload.map_err(pe)?;
        // Nested modules/components: only the outermost level is summarised.
        match &payload {
            Payload::ModuleSection { .. } | Payload::ComponentSection { .. } => {
                depth += 1;
                m.sections.push(("nested".into(), 0, 0));
                continue;
            }
            Payload::End(_) if depth > 0 => {
                depth -= 1;
                continue;
            }
            _ if depth > 0 => continue,
            _ => {}
        }
        if let Some((id, range)) = payload.as_section() {
            let name = match &payload {
                Payload::CustomSection(c) => format!("custom:{}", c.name()),
                _ => section_name(id, m.component).to_string(),
            };
            m.sections.push((
                name,
                range.start as usize,
                (range.end - range.start) as usize,
            ));
        }
        match payload {
            Payload::Version { num, encoding, .. } => {
                m.version = num;
                m.component = encoding == Encoding::Component;
            }
            Payload::TypeSection(r) => m.types = r.count(),
            Payload::ImportSection(r) => {
                for group in r {
                    for imp in group.map_err(pe)? {
                        let (_, imp) = imp.map_err(pe)?;
                        let kind = match imp.ty {
                            TypeRef::Func(_) | TypeRef::FuncExact(_) => {
                                m.funcs.push(Func {
                                    index: imported_funcs,
                                    name: None,
                                    imported: true,
                                    body: None,
                                });
                                imported_funcs += 1;
                                "func"
                            }
                            TypeRef::Table(_) => "table",
                            TypeRef::Memory(_) => "memory",
                            TypeRef::Global(_) => "global",
                            TypeRef::Tag(_) => "tag",
                        };
                        m.imports.push(Import {
                            module: imp.module.to_string(),
                            name: imp.name.to_string(),
                            kind,
                        });
                    }
                }
            }
            Payload::TableSection(r) => m.tables = r.count(),
            Payload::MemorySection(r) => {
                for mem in r {
                    let mem = mem.map_err(pe)?;
                    let max = mem
                        .maximum
                        .map(|x| x.to_string())
                        .unwrap_or_else(|| "none".into());
                    m.memories.push(format!(
                        "{} pages initial, max {max}{}",
                        mem.initial,
                        if mem.memory64 { ", 64-bit" } else { "" }
                    ));
                }
            }
            Payload::GlobalSection(r) => m.globals = r.count(),
            Payload::ExportSection(r) => {
                for e in r {
                    let e = e.map_err(pe)?;
                    m.exports.push(Export {
                        name: e.name.to_string(),
                        kind: kind_name(e.kind),
                        index: e.index,
                    });
                }
            }
            Payload::StartSection { func, .. } => m.start = Some(func),
            Payload::ElementSection(r) => m.elements = r.count(),
            Payload::DataSection(r) => m.data_segments = r.count(),
            Payload::CodeSectionEntry(body) => {
                let r = body.range();
                m.funcs.push(Func {
                    index: imported_funcs + defined,
                    name: None,
                    imported: false,
                    body: Some((r.start as usize, (r.end - r.start) as usize)),
                });
                defined += 1;
            }
            Payload::CustomSection(c) => {
                m.custom.push(c.name().to_string());
                match c.as_known() {
                    KnownCustom::Name(r) => {
                        for n in r {
                            if let Ok(Name::Function(map)) = n {
                                for nm in map.into_iter().flatten() {
                                    names.insert(nm.index, nm.name.to_string());
                                }
                            }
                        }
                    }
                    KnownCustom::Producers(r) => {
                        for f in r.into_iter().flatten() {
                            let vals: Vec<String> = f
                                .values
                                .into_iter()
                                .flatten()
                                .map(|v| format!("{} {}", v.name, v.version).trim().to_string())
                                .collect();
                            m.producers.insert(f.name.to_string(), vals);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    for f in &mut m.funcs {
        f.name = names.get(&f.index).cloned();
    }
    for e in m.exports.iter().filter(|e| e.kind == "func") {
        if let Some(f) = m
            .funcs
            .iter_mut()
            .find(|f| f.index == e.index && f.name.is_none())
        {
            f.name = Some(e.name.clone());
        }
    }
    for (k, imp) in m.imports.iter().filter(|i| i.kind == "func").enumerate() {
        if let Some(f) = m.funcs.get_mut(k) {
            if f.name.is_none() {
                f.name = Some(format!("{}.{}", imp.module, imp.name));
            }
        }
    }
    Ok(m)
}

fn section_name(id: u8, component: bool) -> &'static str {
    if component {
        return match id {
            1 => "core-module",
            2 => "core-instance",
            3 => "core-type",
            4 => "component",
            5 => "instance",
            6 => "alias",
            7 => "type",
            8 => "canon",
            9 => "start",
            10 => "import",
            11 => "export",
            _ => "unknown",
        };
    }
    match id {
        1 => "type",
        2 => "import",
        3 => "function",
        4 => "table",
        5 => "memory",
        6 => "global",
        7 => "export",
        8 => "start",
        9 => "element",
        10 => "code",
        11 => "data",
        12 => "datacount",
        13 => "tag",
        _ => "unknown",
    }
}

pub(crate) fn inspect(ctx: &Ctx, data: &[u8]) -> Result<Value, FmtError> {
    let m = parse(ctx, data)?;
    let cap = ctx.max_rows.min(200);
    let sections: Vec<Value> = m
        .sections
        .iter()
        .map(|(n, o, s)| json!({"name": n, "offset": hex(*o as u64), "size": s}))
        .collect();
    let imports: Vec<Value> = m
        .imports
        .iter()
        .take(cap)
        .map(|i| json!({"module": i.module, "name": i.name, "kind": i.kind}))
        .collect();
    let exports: Vec<Value> = m
        .exports
        .iter()
        .take(cap)
        .map(|e| json!({"name": e.name, "kind": e.kind, "index": e.index}))
        .collect();
    let named = m.funcs.iter().filter(|f| f.name.is_some()).count();
    let code: usize = m.funcs.iter().filter_map(|f| f.body.map(|b| b.1)).sum();
    Ok(json!({
        "container": "wasm",
        "kind": if m.component { "component" } else { "module" },
        "version": m.version,
        "file_size": data.len(),
        "sections": sections,
        "types": m.types,
        "functions": {"imported": m.funcs.iter().filter(|f| f.imported).count(), "defined": m.funcs.iter().filter(|f| !f.imported).count(), "named": named, "code_bytes": code, "code_size": human(code as u64)},
        "imports": imports,
        "imports_total": m.imports.len(),
        "exports": exports,
        "exports_total": m.exports.len(),
        "tables": m.tables,
        "memories": m.memories,
        "globals": m.globals,
        "data_segments": m.data_segments,
        "element_segments": m.elements,
        "start_function": m.start,
        "custom_sections": m.custom,
        "producers": m.producers,
        "next": "file_query kinds: functions, disasm {function: name|index} (WAT with byte offsets), imports, exports, strings, hexdump",
    }))
}

/// WAT for one function (by index or name), with `(;@offset;)` byte offsets per instruction.
pub(crate) fn function_wat(
    ctx: &Ctx,
    data: &[u8],
    m: &Module,
    which: &str,
) -> Result<(u32, String), FmtError> {
    let f = match which.parse::<u32>() {
        Ok(i) => m.funcs.iter().find(|f| f.index == i),
        Err(_) => m.funcs.iter().find(|f| f.name.as_deref() == Some(which)),
    }
    .ok_or_else(|| {
        FmtError::Args(format!(
            "no wasm function {which:?}; list them with query kind `functions`"
        ))
    })?;
    if f.imported {
        return Err(FmtError::Args(format!(
            "function {which:?} is imported; it has no body"
        )));
    }
    if data.len() > MAX_PRINT {
        return Err(FmtError::TooLarge(format!(
            "{} module; WAT printing is limited to {}",
            human(data.len() as u64),
            human(MAX_PRINT as u64)
        )));
    }
    ctx.check_deadline()?;
    let mut cfg = wasmprinter::Config::new();
    cfg.print_offsets(true);
    let mut out = String::new();
    cfg.print(data, &mut wasmprinter::PrintFmtWrite(&mut out))
        .map_err(|e| FmtError::Parse(format!("wasm print: {e}")))?;
    let tag = format!("(;{};)", f.index);
    let lines: Vec<&str> = out.lines().collect();
    // Lines may carry a `(;@1a ;)` offset prefix; module fields are the shallowest `(` lines after it.
    let body = |l: &'_ str| -> String {
        match l.trim_start().strip_prefix("(;@") {
            Some(r) => r.split_once(";)").map(|x| x.1).unwrap_or(r).to_string(),
            None => l.to_string(),
        }
    };
    let indent = |l: &str| {
        let b = body(l);
        b.len() - b.trim_start().len()
    };
    let start = lines
        .iter()
        .position(|l| body(l).trim_start().starts_with("(func ") && l.contains(&tag))
        .ok_or_else(|| FmtError::Other(format!("function {} not found in printed WAT", f.index)))?;
    let base = indent(lines[start]);
    let mut text = String::from(lines[start]);
    for l in &lines[start + 1..] {
        let b = body(l);
        if indent(l) <= base && b.trim_start().starts_with('(') {
            break;
        }
        text.push('\n');
        text.push_str(l);
    }
    Ok((f.index, text))
}
