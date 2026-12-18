//! The `binary` format: sniffing, arg schemas and op dispatch.

use crate::container::{self, Container};
use crate::query::{self, Loaded};
use crate::{arg_str, inspect, read_file};
use formats::{ext_of, Ctx, FmtError, Format, FormatInfo, Op, OpResult};
use serde_json::{json, Value};
use std::path::Path;

pub struct BinaryFormat;

static INFO: FormatInfo = FormatInfo {
    id: "binary",
    name: "Executable / library / object (ELF, PE, Mach-O incl. universal, WebAssembly, DOS MZ/.COM)",
    family: "binary",
    extensions: &[
        "exe", "dll", "sys", "efi", "scr", "ocx", "cpl", "drv", "so", "o", "obj", "dylib", "bundle", "node", "wasm", "com", "cubin", "elf",
    ],
    used_for: "Program binaries: container details (PE imports/exports/resources/version/signature, Mach-O load commands/dylibs/code signature/entitlements, ELF dynamic deps/hardening, wasm imports/exports), disassembly (x86/x64/x86-16, AArch64, ARM/Thumb; wasm as WAT), function CFGs and call graphs, strings, hexdump",
    ops: &[Op::Inspect, Op::Query, Op::Render],
    convert_to: &[],
};

fn elf_is_dyn(head: &[u8]) -> bool {
    let Some(t) = head.get(16..18) else {
        return false;
    };
    let et = if head.get(5) == Some(&2) {
        u16::from_be_bytes([t[0], t[1]])
    } else {
        u16::from_le_bytes([t[0], t[1]])
    };
    et == 3
}

/// Read and classify a file.
pub(crate) fn load(path: &Path) -> Result<Loaded, FmtError> {
    let data = read_file(path)?;
    let head = &data[..data.len().min(formats::SNIFF_BYTES)];
    let container = container::detect(head, &ext_of(path), data.len() as u64).ok_or_else(|| {
        FmtError::Parse(format!(
            "{} is not an ELF, PE, Mach-O, WebAssembly or DOS program",
            path.display()
        ))
    })?;
    Ok(Loaded { data, container })
}

fn schema(op: Op) -> Value {
    let target = json!({
        "symbol": {"type": "string", "description": "Function by raw or demangled name (exact, else a unique substring); bounds the decode to the symbol's size"},
        "address": {"type": ["string", "integer"], "description": "Virtual address (\"0x...\"); for relocatable objects the address within `section`"},
        "offset": {"type": ["string", "integer"], "description": "File offset; mapped to the section/address that contains it"},
        "section": {"type": "string", "description": "Section name to start in (e.g. .text, __text)"},
        "bytes": {"type": ["string", "integer"], "description": "Decode at most this many bytes from the start"},
        "arch": {"type": "string", "description": "Universal (fat) Mach-O slice: arm64, x86_64, ... (default: the first)"},
        "mode": {"type": "string", "enum": ["x86-16", "x86", "x86-64", "aarch64", "arm", "thumb"], "description": "Override the decode mode (raw images, Thumb/ARM interworking)"},
    });
    match op {
        Op::Inspect => json!({"type": "object", "properties": {
            "arch": {"type": "string", "description": "Universal (fat) Mach-O slice to detail (default: the first)"}
        }}),
        Op::Query => {
            let mut props = target.as_object().cloned().unwrap_or_default();
            for (k, v) in json!({
                "kind": {"type": "string", "enum": ["disasm", "cfg", "functions", "symbols", "sections", "imports", "exports", "strings", "hexdump", "resolve"],
                         "description": "disasm: instructions from a symbol/address/offset/section (default: entry point); cfg: basic blocks and edges of one function; functions/symbols: symbol table rows; sections; imports/exports; strings: ASCII and UTF-16LE runs; hexdump: bytes at an offset/address; resolve: address or offset -> section, symbol+offset, file offset"},
                "count": {"type": "integer", "description": "disasm: maximum instructions (default 2000 for a sized symbol, else 64; max 20000)"},
                "syntax": {"type": "string", "enum": ["intel", "att", "masm", "nasm"], "default": "intel", "description": "x86 assembler syntax"},
                "format": {"type": "string", "enum": ["text", "rows"], "default": "text", "description": "disasm/hexdump: an objdump-style listing, or structured rows (addr, offset, bytes, text, flow, target, note) for UIs"},
                "show_bytes": {"type": "boolean", "default": true, "description": "disasm text: include instruction bytes"},
                "function": {"type": ["string", "integer"], "description": "wasm disasm: function index or name (output is WAT with byte offsets)"},
                "include_insns": {"type": "boolean", "default": false, "description": "cfg: include each block's instruction rows"},
                "max_insns": {"type": "integer", "description": "cfg: instruction cap (default 20000)"},
                "pattern": {"type": "string", "description": "functions/symbols/imports/exports/strings: regex filter"},
                "min_len": {"type": "integer", "default": 4, "description": "strings: minimum run length"},
                "encoding": {"type": "string", "enum": ["ascii", "utf16", "both"], "default": "both", "description": "strings: encodings to scan"},
                "length": {"type": "integer", "default": 256, "description": "hexdump: bytes to dump (max 65536)"}
            }).as_object().cloned().unwrap_or_default() {
                props.insert(k, v);
            }
            json!({"type": "object", "required": ["kind"], "properties": props})
        }
        Op::Render => {
            let mut props = target.as_object().cloned().unwrap_or_default();
            for (k, v) in json!({
                "view": {"type": "string", "enum": ["cfg", "callgraph"], "default": "cfg", "description": "cfg: basic-block graph of one function; callgraph: direct calls from one function"},
                "depth": {"type": "integer", "default": 2, "description": "callgraph: call depth (max 6, at most 60 functions)"},
                "max_lines": {"type": "integer", "default": 30, "description": "cfg: instructions shown per block"},
                "syntax": {"type": "string", "enum": ["intel", "att", "masm", "nasm"], "default": "intel"},
                "width": {"type": "integer", "default": 1400, "description": "PNG width in pixels"}
            }).as_object().cloned().unwrap_or_default() {
                props.insert(k, v);
            }
            json!({"type": "object", "properties": props})
        }
        _ => json!({"type": "object"}),
    }
}

impl Format for BinaryFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let len = std::fs::metadata(path)
            .map(|m| m.len())
            .unwrap_or(head.len() as u64);
        match container::detect(head, &ext_of(path), len) {
            // Shared libraries and PIE executables are ours; static/bare-metal ELF (firmware) goes to `elf`.
            Some(Container::Elf) => {
                if elf_is_dyn(head) {
                    100
                } else {
                    90
                }
            }
            Some(Container::Pe | Container::MachO | Container::Fat | Container::Wasm) => 100,
            Some(Container::Mz) => 85,
            Some(Container::Coff) => 70,
            Some(Container::Com) => 50,
            None => 0,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        schema(op)
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let l = load(path)?;
        let mut summary = inspect::inspect(ctx, &l.data, l.container, arg_str(args, "arch"))?;
        summary["format"] = json!("binary");
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
            truncated: false,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let l = load(path)?;
        query::query(ctx, &l, args, &query::stem_of(path))
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let l = load(path)?;
        query::render(ctx, &l, args, &query::stem_of(path))
    }
}
