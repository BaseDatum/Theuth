//! Flattened device-tree blobs (.dtb / .dtbo), read-only: node tree, properties, DTS output.

use crate::{arg_str, arg_usize, file_stem, hex, rows_result};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

pub struct DtbFormat;

static INFO: FormatInfo = FormatInfo {
    id: "dtb",
    name: "Flattened device tree blob (DTB/DTBO)",
    family: "firmware",
    extensions: &["dtb", "dtbo"],
    used_for: "Linux/Zephyr/U-Boot hardware descriptions: node tree, compatible strings, reg ranges, properties by path; decompile to DTS",
    ops: &[Op::Inspect, Op::Query, Op::Convert],
    convert_to: &["dts"],
};

const MAGIC: u32 = 0xd00d_feed;

#[derive(Debug, Clone)]
pub struct Node {
    pub name: String,
    pub props: Vec<(String, Vec<u8>)>,
    pub children: Vec<Node>,
}

impl Node {
    fn prop(&self, n: &str) -> Option<&[u8]> {
        self.props.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_slice())
    }
    fn u32_prop(&self, n: &str) -> Option<u32> {
        self.prop(n).filter(|v| v.len() == 4).map(|v| u32::from_be_bytes([v[0], v[1], v[2], v[3]]))
    }
    fn strings(&self, n: &str) -> Vec<String> {
        self.prop(n).map(split_strings).unwrap_or_default()
    }
}

pub struct Fdt {
    pub version: u32,
    pub last_comp_version: u32,
    pub boot_cpuid: u32,
    pub total_size: u32,
    pub reserved: Vec<(u64, u64)>,
    pub root: Node,
}

fn be32(d: &[u8], off: usize) -> Result<u32, FmtError> {
    d.get(off..off + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| FmtError::Parse(format!("truncated blob at offset {off:#x}")))
}

fn cstr(d: &[u8], off: usize) -> Result<(String, usize), FmtError> {
    let rest = d.get(off..).ok_or_else(|| FmtError::Parse("string offset out of range".into()))?;
    let n = rest.iter().position(|&b| b == 0).ok_or_else(|| FmtError::Parse("unterminated string".into()))?;
    Ok((String::from_utf8_lossy(&rest[..n]).into_owned(), n + 1))
}

pub fn parse(d: &[u8]) -> Result<Fdt, FmtError> {
    if be32(d, 0)? != MAGIC {
        return Err(FmtError::Parse("not a device tree blob (bad magic)".into()));
    }
    let total_size = be32(d, 4)?;
    let off_struct = be32(d, 8)? as usize;
    let off_strings = be32(d, 12)? as usize;
    let off_rsv = be32(d, 16)? as usize;
    let version = be32(d, 20)?;
    let last_comp_version = be32(d, 24)?;
    let boot_cpuid = if version >= 2 { be32(d, 28)? } else { 0 };
    let strings = d.get(off_strings..).ok_or_else(|| FmtError::Parse("strings block out of range".into()))?;
    let mut reserved = Vec::new();
    let mut p = off_rsv;
    loop {
        let a = ((be32(d, p)? as u64) << 32) | be32(d, p + 4)? as u64;
        let s = ((be32(d, p + 8)? as u64) << 32) | be32(d, p + 12)? as u64;
        p += 16;
        if a == 0 && s == 0 {
            break;
        }
        reserved.push((a, s));
        if reserved.len() > 4096 {
            return Err(FmtError::Parse("unterminated memory reservation map".into()));
        }
    }
    let mut stack: Vec<Node> = Vec::new();
    let mut root: Option<Node> = None;
    let mut p = off_struct;
    loop {
        let tok = be32(d, p)?;
        p += 4;
        match tok {
            1 => {
                let (name, n) = cstr(d, p)?;
                p += n.div_ceil(4) * 4;
                stack.push(Node { name, props: vec![], children: vec![] });
            }
            2 => {
                let n = stack.pop().ok_or_else(|| FmtError::Parse("unbalanced END_NODE".into()))?;
                match stack.last_mut() {
                    Some(parent) => parent.children.push(n),
                    None => root = Some(n),
                }
            }
            3 => {
                let len = be32(d, p)? as usize;
                let nameoff = be32(d, p + 4)? as usize;
                p += 8;
                let val = d.get(p..p + len).ok_or_else(|| FmtError::Parse("property value out of range".into()))?.to_vec();
                p += len.div_ceil(4) * 4;
                let (name, _) = cstr(strings, nameoff)?;
                stack.last_mut().ok_or_else(|| FmtError::Parse("property outside a node".into()))?.props.push((name, val));
            }
            4 => {}
            9 => break,
            t => return Err(FmtError::Parse(format!("bad structure token {t:#x} at {:#x}", p - 4))),
        }
    }
    let root = root.ok_or_else(|| FmtError::Parse("no root node".into()))?;
    Ok(Fdt { version, last_comp_version, boot_cpuid, total_size, reserved, root })
}

fn split_strings(v: &[u8]) -> Vec<String> {
    v.split(|&b| b == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect()
}

/// dtc's heuristic: a non-empty run of printable NUL-terminated strings.
fn is_string_list(v: &[u8]) -> bool {
    if v.is_empty() || *v.last().unwrap() != 0 || v[0] == 0 {
        return false;
    }
    let mut prev_nul = false;
    for &b in &v[..v.len() - 1] {
        if b == 0 {
            if prev_nul {
                return false;
            }
            prev_nul = true;
        } else if !(0x20..0x7f).contains(&b) && b != b'\t' && b != b'\n' {
            return false;
        } else {
            prev_nul = false;
        }
    }
    true
}

fn dts_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\t', "\\t")
}

/// DTS text for a property value (without the `name = ` and `;`). Empty for boolean properties.
fn value_dts(v: &[u8]) -> String {
    if v.is_empty() {
        String::new()
    } else if is_string_list(v) {
        split_strings(v).iter().map(|s| format!("\"{}\"", dts_escape(s))).collect::<Vec<_>>().join(", ")
    } else if v.len().is_multiple_of(4) {
        let cells: Vec<String> = v.chunks(4).map(|c| format!("{:#x}", u32::from_be_bytes([c[0], c[1], c[2], c[3]]))).collect();
        format!("<{}>", cells.join(" "))
    } else {
        let bytes: Vec<String> = v.iter().map(|b| format!("{b:02x}")).collect();
        format!("[{}]", bytes.join(" "))
    }
}

fn value_json(v: &[u8]) -> Value {
    if v.is_empty() {
        json!(true)
    } else if is_string_list(v) {
        let s = split_strings(v);
        if s.len() == 1 {
            json!(s[0])
        } else {
            json!(s)
        }
    } else if v.len().is_multiple_of(4) {
        json!(v.chunks(4).map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]])).collect::<Vec<_>>())
    } else {
        json!(v.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" "))
    }
}

fn write_node(out: &mut String, n: &Node, depth: usize) {
    let ind = "\t".repeat(depth);
    out.push_str(&format!("{ind}{} {{\n", if depth == 0 { "/" } else { &n.name }));
    for (k, v) in &n.props {
        let val = value_dts(v);
        if val.is_empty() {
            out.push_str(&format!("{ind}\t{k};\n"));
        } else {
            out.push_str(&format!("{ind}\t{k} = {val};\n"));
        }
    }
    for c in &n.children {
        out.push('\n');
        write_node(out, c, depth + 1);
    }
    out.push_str(&format!("{ind}}};\n"));
}

pub fn to_dts(f: &Fdt) -> String {
    let mut s = String::from("/dts-v1/;\n\n");
    for (a, l) in &f.reserved {
        s.push_str(&format!("/memreserve/ {a:#018x} {l:#018x};\n"));
    }
    if !f.reserved.is_empty() {
        s.push('\n');
    }
    write_node(&mut s, &f.root, 0);
    s
}

type Visitor<'a, 'f> = &'f mut dyn FnMut(&'a Node, &str, (u32, u32), usize);

/// Visit nodes depth-first with their full path and the parent's (#address-cells, #size-cells).
fn walk<'a>(n: &'a Node, path: &str, cells: (u32, u32), f: Visitor<'a, '_>, depth: usize) {
    f(n, path, cells, depth);
    let my_cells = (n.u32_prop("#address-cells").unwrap_or(2), n.u32_prop("#size-cells").unwrap_or(1));
    for c in &n.children {
        let p = if path == "/" { format!("/{}", c.name) } else { format!("{path}/{}", c.name) };
        walk(c, &p, my_cells, f, depth + 1);
    }
}

fn decode_reg(v: &[u8], (ac, sc): (u32, u32)) -> Vec<String> {
    let cells: Vec<u64> = v.as_chunks::<4>().0.iter().map(|c| u32::from_be_bytes(*c) as u64).collect();
    let step = (ac + sc) as usize;
    if step == 0 || !cells.len().is_multiple_of(step) || ac > 2 || sc > 2 {
        return vec![];
    }
    let join = |c: &[u64]| c.iter().fold(0u64, |a, &x| (a << 32) | x);
    cells
        .chunks(step)
        .map(|c| {
            let a = join(&c[..ac as usize]);
            if sc == 0 {
                hex(a)
            } else {
                format!("{}+{:#x}", hex(a), join(&c[ac as usize..]))
            }
        })
        .collect()
}

fn load(path: &Path) -> Result<Fdt, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > 64 << 20 {
        return Err(FmtError::TooLarge(format!("{len} byte DTB; limit is 64 MiB")));
    }
    parse(&std::fs::read(path)?)
}

fn inspect(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let f = load(path)?;
    let max_depth = arg_usize(args, "max_depth", 8)?;
    let mut nodes = 0usize;
    let mut props = 0usize;
    let mut compat: BTreeMap<String, usize> = BTreeMap::new();
    let mut tree = Vec::new();
    let mut disabled = 0usize;
    let mut memory = Vec::new();
    let mut phandles = 0usize;
    walk(&f.root, "/", (2, 1), &mut |n, p, cells, depth| {
        nodes += 1;
        props += n.props.len();
        let c = n.strings("compatible");
        for s in &c {
            *compat.entry(s.clone()).or_default() += 1;
        }
        let status = n.strings("status").into_iter().next();
        if status.as_deref().is_some_and(|s| s != "okay" && s != "ok") {
            disabled += 1;
        }
        if n.prop("phandle").is_some() || n.prop("linux,phandle").is_some() {
            phandles += 1;
        }
        let reg = n.prop("reg").map(|v| decode_reg(v, cells)).unwrap_or_default();
        if n.strings("device_type").first().map(String::as_str) == Some("memory") {
            memory.push(json!({"path": p, "reg": reg}));
        }
        if depth <= max_depth {
            let mut e = json!({"path": p, "depth": depth});
            if !c.is_empty() {
                e["compatible"] = json!(c);
            }
            if !reg.is_empty() {
                e["reg"] = json!(reg);
            }
            if let Some(s) = status {
                e["status"] = json!(s);
            }
            if !n.children.is_empty() {
                e["children"] = json!(n.children.len());
            }
            tree.push(e);
        }
    }, 0);
    let truncated = tree.len() > ctx.max_rows;
    tree.truncate(ctx.max_rows);
    let aliases: BTreeMap<String, Value> = f
        .root
        .children
        .iter()
        .find(|c| c.name == "aliases")
        .map(|a| a.props.iter().map(|(k, v)| (k.clone(), value_json(v))).collect())
        .unwrap_or_default();
    let chosen: BTreeMap<String, Value> = f
        .root
        .children
        .iter()
        .find(|c| c.name == "chosen")
        .map(|a| a.props.iter().map(|(k, v)| (k.clone(), value_json(v))).collect())
        .unwrap_or_default();
    let summary = json!({
        "version": f.version, "last_comp_version": f.last_comp_version, "boot_cpuid_phys": f.boot_cpuid, "total_size": f.total_size,
        "model": f.root.strings("model").first(),
        "compatible": f.root.strings("compatible"),
        "node_count": nodes, "property_count": props, "phandle_count": phandles, "disabled_nodes": disabled,
        "is_overlay": f.root.children.iter().any(|c| c.name == "__fixups__" || c.name.starts_with("fragment@")),
        "memory": memory,
        "reserved_memory": f.reserved.iter().map(|(a, s)| json!({"address": hex(*a), "size": format!("{s:#x}")})).collect::<Vec<_>>(),
        "aliases": aliases,
        "chosen": chosen,
        "compatible_strings": compat,
        "tree": tree,
    });
    Ok(OpResult { summary, outputs: vec![], truncated })
}

fn query(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let f = load(path)?;
    let mut want_path = arg_str(args, "path").map(str::to_string);
    // Resolve an alias ("serial0" or "serial0/child").
    if let Some(p) = &want_path {
        if !p.starts_with('/') {
            let (alias, rest) = p.split_once('/').map(|(a, r)| (a, format!("/{r}"))).unwrap_or((p.as_str(), String::new()));
            let target = f
                .root
                .children
                .iter()
                .find(|c| c.name == "aliases")
                .and_then(|a| a.strings(alias).into_iter().next())
                .ok_or_else(|| FmtError::Args(format!("`{p}` is neither an absolute path nor an alias")))?;
            want_path = Some(format!("{target}{rest}"));
        }
    }
    let compat = arg_str(args, "compatible");
    let prop = arg_str(args, "property");
    let phandle = crate::arg_num(args, "phandle")?;
    let recursive = crate::arg_bool(args, "recursive", false);
    if want_path.is_none() && compat.is_none() && prop.is_none() && phandle.is_none() {
        return Err(FmtError::Args("pass `path` (or an alias), `compatible`, `property` or `phandle`".into()));
    }
    let mut nodes = Vec::new();
    let mut rows = Vec::new();
    walk(&f.root, "/", (2, 1), &mut |n, p, cells, _| {
        let path_ok = want_path.as_deref().is_none_or(|w| {
            let w = w.trim_end_matches('/');
            let w = if w.is_empty() { "/" } else { w };
            // Unit address may be omitted: "/soc/serial" matches "/soc/serial@9000000" if unique by name.
            p == w || (recursive && (w == "/" || p.starts_with(&format!("{w}/")))) || (!w.contains('@') && p.split('@').next() == Some(w))
        });
        let compat_ok = compat.is_none_or(|c| n.strings("compatible").iter().any(|s| s == c || s.contains(c)));
        let prop_ok = prop.is_none_or(|k| n.prop(k).is_some());
        let ph_ok = phandle.is_none_or(|h| n.u32_prop("phandle").or(n.u32_prop("linux,phandle")) == Some(h as u32));
        if path_ok && compat_ok && prop_ok && ph_ok {
            let mut pm = serde_json::Map::new();
            for (k, v) in &n.props {
                if prop.is_some_and(|w| w != k) && !recursive && want_path.is_none() {
                    continue;
                }
                pm.insert(k.clone(), value_json(v));
                rows.push(vec![p.to_string(), k.clone(), value_dts(v)]);
            }
            let mut e = json!({"path": p, "properties": pm, "children": n.children.iter().map(|c| c.name.clone()).collect::<Vec<_>>()});
            if let Some(r) = n.prop("reg") {
                e["reg_decoded"] = json!(decode_reg(r, cells));
            }
            nodes.push(e);
        }
    }, 0);
    if nodes.is_empty() {
        return Err(FmtError::Args("no node matched".into()));
    }
    let n = nodes.len();
    let truncated_nodes = n > ctx.max_rows;
    nodes.truncate(ctx.max_rows);
    let (_, outputs, truncated) = rows_result(ctx, "dtb-props", &["path", "property", "value"], rows, false)?;
    Ok(OpResult { summary: json!({"matches": n, "nodes": nodes}), outputs, truncated: truncated || truncated_nodes })
}

fn convert(ctx: &Ctx, path: &Path, to: &str) -> Result<OpResult, FmtError> {
    if to != "dts" {
        return Err(FmtError::Unsupported(format!("convert DTB to `{to}`; only dts")));
    }
    let f = load(path)?;
    let text = to_dts(&f);
    let out = ctx.out_path(&file_stem(path), "dts");
    std::fs::write(&out, &text)?;
    let mut o = Output::file(&out);
    o.kind = formats::OutputKind::Text;
    o.mime = "text/plain".into();
    Ok(OpResult {
        summary: json!({"written": out.display().to_string(), "bytes": text.len(), "lines": text.lines().count(),
                        "note": "labels and phandle references are numeric in a compiled blob; values use dtc's string/cell/byte heuristics"}),
        outputs: vec![o],
        truncated: false,
    })
}

impl Format for DtbFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }
    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        if head.len() >= 4 && u32::from_be_bytes([head[0], head[1], head[2], head[3]]) == MAGIC {
            100
        } else {
            0
        }
    }
    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => json!({"type": "object", "properties": {
                "max_depth": {"type": "integer", "default": 8, "description": "Deepest node level listed in `tree`"}
            }}),
            Op::Query => json!({"type": "object", "description": "Nodes matching every given filter, with all properties decoded.", "properties": {
                "path": {"type": "string", "description": "Absolute node path (\"/soc/serial@9000000\"; the @unit may be omitted) or an alias (\"serial0\")"},
                "recursive": {"type": "boolean", "default": false, "description": "With `path`: include every descendant"},
                "compatible": {"type": "string", "description": "Nodes whose compatible list contains this string (substring match)"},
                "property": {"type": "string", "description": "Nodes that have this property"},
                "phandle": {"type": ["string", "integer"], "description": "The node with this phandle"}
            }}),
            Op::Convert => json!({"type": "object", "description": "to=dts: decompile to device-tree source", "properties": {}}),
            _ => json!({"type": "object", "properties": {}}),
        }
    }
    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        inspect(ctx, path, args)
    }
    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        query(ctx, path, args)
    }
    fn convert(&self, ctx: &Ctx, path: &Path, to: &str, _args: &Value) -> Result<OpResult, FmtError> {
        convert(ctx, path, to)
    }
}
