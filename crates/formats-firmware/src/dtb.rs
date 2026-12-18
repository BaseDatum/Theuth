//! Flattened device-tree blobs (.dtb / .dtbo): node tree, properties, CPU address map, diff,
//! edit and DTS output. The tree model and operations here are shared with the DTS source format.

use crate::dts::{self, Compiled};
use crate::mapsvg::{self, Block, Lane};
use crate::{arg_str, arg_usize, file_stem, hex, rows_result};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub struct DtbFormat;

static INFO: FormatInfo = FormatInfo {
    id: "dtb",
    name: "Flattened device tree blob (DTB/DTBO)",
    family: "firmware",
    extensions: &["dtb", "dtbo"],
    used_for: "Linux/Zephyr/U-Boot hardware descriptions: node tree, compatible strings, reg ranges, properties by path; decompile to DTS",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff, Op::Edit],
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
        self.props
            .iter()
            .find(|(k, _)| k == n)
            .map(|(_, v)| v.as_slice())
    }
    fn u32_prop(&self, n: &str) -> Option<u32> {
        self.prop(n)
            .filter(|v| v.len() == 4)
            .map(|v| u32::from_be_bytes([v[0], v[1], v[2], v[3]]))
    }
    fn strings(&self, n: &str) -> Vec<String> {
        self.prop(n).map(split_strings).unwrap_or_default()
    }
}

#[derive(Debug, Clone)]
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
    let rest = d
        .get(off..)
        .ok_or_else(|| FmtError::Parse("string offset out of range".into()))?;
    let n = rest
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| FmtError::Parse("unterminated string".into()))?;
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
    let strings = d
        .get(off_strings..)
        .ok_or_else(|| FmtError::Parse("strings block out of range".into()))?;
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
            return Err(FmtError::Parse(
                "unterminated memory reservation map".into(),
            ));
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
                stack.push(Node {
                    name,
                    props: vec![],
                    children: vec![],
                });
            }
            2 => {
                let n = stack
                    .pop()
                    .ok_or_else(|| FmtError::Parse("unbalanced END_NODE".into()))?;
                match stack.last_mut() {
                    Some(parent) => parent.children.push(n),
                    None => root = Some(n),
                }
            }
            3 => {
                let len = be32(d, p)? as usize;
                let nameoff = be32(d, p + 4)? as usize;
                p += 8;
                let val = d
                    .get(p..p + len)
                    .ok_or_else(|| FmtError::Parse("property value out of range".into()))?
                    .to_vec();
                p += len.div_ceil(4) * 4;
                let (name, _) = cstr(strings, nameoff)?;
                stack
                    .last_mut()
                    .ok_or_else(|| FmtError::Parse("property outside a node".into()))?
                    .props
                    .push((name, val));
            }
            4 => {}
            9 => break,
            t => {
                return Err(FmtError::Parse(format!(
                    "bad structure token {t:#x} at {:#x}",
                    p - 4
                )))
            }
        }
    }
    let root = root.ok_or_else(|| FmtError::Parse("no root node".into()))?;
    Ok(Fdt {
        version,
        last_comp_version,
        boot_cpuid,
        total_size,
        reserved,
        root,
    })
}

pub(crate) fn split_strings(v: &[u8]) -> Vec<String> {
    v.split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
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

pub(crate) fn dts_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
}

/// DTS text for a property value (without the `name = ` and `;`). Empty for boolean properties.
pub(crate) fn value_dts(v: &[u8]) -> String {
    if v.is_empty() {
        String::new()
    } else if is_string_list(v) {
        split_strings(v)
            .iter()
            .map(|s| format!("\"{}\"", dts_escape(s)))
            .collect::<Vec<_>>()
            .join(", ")
    } else if v.len().is_multiple_of(4) {
        let cells: Vec<String> = v
            .chunks(4)
            .map(|c| format!("{:#x}", u32::from_be_bytes([c[0], c[1], c[2], c[3]])))
            .collect();
        format!("<{}>", cells.join(" "))
    } else {
        let bytes: Vec<String> = v.iter().map(|b| format!("{b:02x}")).collect();
        format!("[{}]", bytes.join(" "))
    }
}

pub(crate) fn value_json(v: &[u8]) -> Value {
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
        json!(v
            .chunks(4)
            .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
            .collect::<Vec<_>>())
    } else {
        json!(v
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" "))
    }
}

fn write_node(
    out: &mut String,
    n: &Node,
    path: &str,
    depth: usize,
    labels: &HashMap<String, Vec<String>>,
) {
    let ind = "\t".repeat(depth);
    let lbl: String = labels
        .get(path)
        .map(|v| v.iter().map(|l| format!("{l}: ")).collect())
        .unwrap_or_default();
    out.push_str(&format!(
        "{ind}{lbl}{} {{\n",
        if depth == 0 { "/" } else { &n.name }
    ));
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
        write_node(out, c, &child_path(path, &c.name), depth + 1, labels);
    }
    out.push_str(&format!("{ind}}};\n"));
}

pub(crate) fn child_path(parent: &str, name: &str) -> String {
    if parent == "/" {
        format!("/{name}")
    } else {
        format!("{parent}/{name}")
    }
}

/// DTS text; `labels` maps node paths to labels to re-attach (empty for blobs).
pub fn to_dts_labeled(f: &Fdt, labels: &HashMap<String, Vec<String>>) -> String {
    let mut s = String::from("/dts-v1/;\n\n");
    for (a, l) in &f.reserved {
        s.push_str(&format!("/memreserve/ {a:#018x} {l:#018x};\n"));
    }
    if !f.reserved.is_empty() {
        s.push('\n');
    }
    write_node(&mut s, &f.root, "/", 0, labels);
    s
}

pub fn to_dts(f: &Fdt) -> String {
    to_dts_labeled(f, &HashMap::new())
}

/// Flatten to a version-17 blob laid out exactly like dtc does.
pub fn serialize(f: &Fdt) -> Vec<u8> {
    fn intern(strings: &mut Vec<u8>, s: &str) -> u32 {
        let needle = s.as_bytes();
        for i in 0..strings.len() {
            let rest = &strings[i..];
            if rest.len() > needle.len() && rest.starts_with(needle) && rest[needle.len()] == 0 {
                return i as u32;
            }
        }
        let off = strings.len() as u32;
        strings.extend_from_slice(needle);
        strings.push(0);
        off
    }
    fn pad(v: &mut Vec<u8>) {
        while !v.len().is_multiple_of(4) {
            v.push(0);
        }
    }
    fn node(n: &Node, st: &mut Vec<u8>, strings: &mut Vec<u8>) {
        st.extend_from_slice(&1u32.to_be_bytes());
        st.extend_from_slice(n.name.as_bytes());
        st.push(0);
        pad(st);
        for (k, v) in &n.props {
            let off = intern(strings, k);
            st.extend_from_slice(&3u32.to_be_bytes());
            st.extend_from_slice(&(v.len() as u32).to_be_bytes());
            st.extend_from_slice(&off.to_be_bytes());
            st.extend_from_slice(v);
            pad(st);
        }
        for c in &n.children {
            node(c, st, strings);
        }
        st.extend_from_slice(&2u32.to_be_bytes());
    }
    let mut st = Vec::new();
    let mut strings = Vec::new();
    node(&f.root, &mut st, &mut strings);
    st.extend_from_slice(&9u32.to_be_bytes());
    let rsv_off = 40usize;
    let rsv_len = (f.reserved.len() + 1) * 16;
    let struct_off = rsv_off + rsv_len;
    let strings_off = struct_off + st.len();
    let total = strings_off + strings.len();
    let mut out = Vec::with_capacity(total);
    for v in [
        MAGIC,
        total as u32,
        struct_off as u32,
        strings_off as u32,
        rsv_off as u32,
        17,
        16,
        f.boot_cpuid,
        strings.len() as u32,
        st.len() as u32,
    ] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    for (a, s) in f.reserved.iter().chain([(0, 0)].iter()) {
        out.extend_from_slice(&a.to_be_bytes());
        out.extend_from_slice(&s.to_be_bytes());
    }
    out.extend_from_slice(&st);
    out.extend_from_slice(&strings);
    out
}

type Visitor<'a, 'f> = &'f mut dyn FnMut(&'a Node, &str, (u32, u32), usize);

/// Visit nodes depth-first with their full path and the parent's (#address-cells, #size-cells).
pub(crate) fn walk<'a>(
    n: &'a Node,
    path: &str,
    cells: (u32, u32),
    f: Visitor<'a, '_>,
    depth: usize,
) {
    f(n, path, cells, depth);
    let my_cells = (
        n.u32_prop("#address-cells").unwrap_or(2),
        n.u32_prop("#size-cells").unwrap_or(1),
    );
    for c in &n.children {
        walk(c, &child_path(path, &c.name), my_cells, f, depth + 1);
    }
}

fn be_cells(v: &[u8]) -> Vec<u64> {
    v.as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_be_bytes(*c) as u64)
        .collect()
}

fn join_cells(c: &[u64]) -> u64 {
    c.iter().fold(0u64, |a, &x| (a << 32) | x)
}

/// `reg` as (address, size) pairs; empty when the cell counts don't fit.
fn reg_pairs(v: &[u8], (ac, sc): (u32, u32)) -> Vec<(u64, u64)> {
    let cells = be_cells(v);
    let step = (ac + sc) as usize;
    if step == 0 || !cells.len().is_multiple_of(step) || ac > 2 || sc > 2 {
        return vec![];
    }
    cells
        .chunks(step)
        .map(|c| (join_cells(&c[..ac as usize]), join_cells(&c[ac as usize..])))
        .collect()
}

fn decode_reg(v: &[u8], cells: (u32, u32)) -> Vec<String> {
    reg_pairs(v, cells)
        .into_iter()
        .map(|(a, s)| {
            if cells.1 == 0 {
                hex(a)
            } else {
                format!("{}+{s:#x}", hex(a))
            }
        })
        .collect()
}

fn load(path: &Path) -> Result<Fdt, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > 64 << 20 {
        return Err(FmtError::TooLarge(format!(
            "{len} byte DTB; limit is 64 MiB"
        )));
    }
    parse(&std::fs::read(path)?)
}

/// Load a blob or compile a source, by content.
pub(crate) fn load_any(
    ctx: &Ctx,
    path: &Path,
    args: &Value,
) -> Result<(Fdt, Option<Compiled>), FmtError> {
    let mut head = [0u8; 4];
    let n = std::io::Read::read(&mut std::fs::File::open(path)?, &mut head)?;
    if n == 4 && u32::from_be_bytes(head) == MAGIC {
        return Ok((load(path)?, None));
    }
    let c = dts::compile(ctx, path, &dts::options(args)?)?;
    Ok((c.fdt.clone(), Some(c)))
}

fn status_ok(n: &Node) -> bool {
    n.strings("status")
        .first()
        .is_none_or(|s| s == "okay" || s == "ok")
}

/// Inspect summary for any tree; `src` adds what only sources know.
pub(crate) fn inspect_fdt(
    ctx: &Ctx,
    f: &Fdt,
    args: &Value,
    blob: bool,
) -> Result<(Value, bool), FmtError> {
    let max_depth = arg_usize(args, "max_depth", 8)?;
    let mut nodes = 0usize;
    let mut props = 0usize;
    let mut compat: BTreeMap<String, usize> = BTreeMap::new();
    let mut tree = Vec::new();
    let mut disabled = 0usize;
    let mut memory = Vec::new();
    let mut phandles = 0usize;
    walk(
        &f.root,
        "/",
        (2, 1),
        &mut |n, p, cells, depth| {
            nodes += 1;
            props += n.props.len();
            let c = n.strings("compatible");
            for s in &c {
                *compat.entry(s.clone()).or_default() += 1;
            }
            let status = n.strings("status").into_iter().next();
            if !status_ok(n) {
                disabled += 1;
            }
            if n.prop("phandle").is_some() || n.prop("linux,phandle").is_some() {
                phandles += 1;
            }
            let reg = n
                .prop("reg")
                .map(|v| decode_reg(v, cells))
                .unwrap_or_default();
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
        },
        0,
    );
    let truncated = tree.len() > ctx.max_rows;
    tree.truncate(ctx.max_rows);
    let child_props = |name: &str| -> BTreeMap<String, Value> {
        f.root
            .children
            .iter()
            .find(|c| c.name == name)
            .map(|a| {
                a.props
                    .iter()
                    .map(|(k, v)| (k.clone(), value_json(v)))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut summary = json!({
        "model": f.root.strings("model").first(),
        "compatible": f.root.strings("compatible"),
        "node_count": nodes, "property_count": props, "phandle_count": phandles, "disabled_nodes": disabled,
        "is_overlay": f.root.children.iter().any(|c| c.name == "__fixups__" || c.name.starts_with("fragment@")),
        "memory": memory,
        "reserved_memory": f.reserved.iter().map(|(a, s)| json!({"address": hex(*a), "size": format!("{s:#x}")})).collect::<Vec<_>>(),
        "aliases": child_props("aliases"),
        "chosen": child_props("chosen"),
        "compatible_strings": compat,
        "tree": tree,
    });
    if blob {
        summary["version"] = json!(f.version);
        summary["last_comp_version"] = json!(f.last_comp_version);
        summary["boot_cpuid_phys"] = json!(f.boot_cpuid);
        summary["total_size"] = json!(f.total_size);
    }
    Ok((summary, truncated))
}

fn inspect(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let f = load(path)?;
    let (summary, truncated) = inspect_fdt(ctx, &f, args, true)?;
    Ok(OpResult {
        summary,
        outputs: vec![],
        truncated,
    })
}

pub(crate) fn query_fdt(
    ctx: &Ctx,
    f: &Fdt,
    args: &Value,
    src: Option<&Compiled>,
) -> Result<OpResult, FmtError> {
    let mut want_path = arg_str(args, "path").map(str::to_string);
    if let Some(l) = arg_str(args, "label") {
        let src = src.ok_or_else(|| {
            FmtError::Args("`label` needs a .dts source; blobs carry no labels".into())
        })?;
        let p = src
            .labels
            .get(l.trim_start_matches('&'))
            .ok_or_else(|| FmtError::Args(format!("no label `{l}`")))?;
        want_path = Some(p.clone());
    }
    // Resolve an alias ("serial0" or "serial0/child") or, for sources, a label ("&uart0").
    if let Some(p) = &want_path {
        if !p.starts_with('/') {
            let (alias, rest) = p
                .split_once('/')
                .map(|(a, r)| (a, format!("/{r}")))
                .unwrap_or((p.as_str(), String::new()));
            let alias = alias.trim_start_matches('&');
            let target = f
                .root
                .children
                .iter()
                .find(|c| c.name == "aliases")
                .and_then(|a| a.strings(alias).into_iter().next())
                .or_else(|| src.and_then(|s| s.labels.get(alias).cloned()))
                .ok_or_else(|| {
                    FmtError::Args(format!(
                        "`{p}` is neither an absolute path, an alias nor a label"
                    ))
                })?;
            want_path = Some(format!("{target}{rest}"));
        }
    }
    let compat = arg_str(args, "compatible");
    let prop = arg_str(args, "property");
    let phandle = crate::arg_num(args, "phandle")?;
    let recursive = crate::arg_bool(args, "recursive", false);
    let status = arg_str(args, "status");
    if want_path.is_none()
        && compat.is_none()
        && prop.is_none()
        && phandle.is_none()
        && status.is_none()
    {
        return Err(FmtError::Args(
            "pass `path` (or an alias/label), `compatible`, `property`, `phandle` or `status`"
                .into(),
        ));
    }
    let mut nodes = Vec::new();
    let mut rows = Vec::new();
    walk(
        &f.root,
        "/",
        (2, 1),
        &mut |n, p, cells, _| {
            let path_ok = want_path.as_deref().is_none_or(|w| {
                let w = w.trim_end_matches('/');
                let w = if w.is_empty() { "/" } else { w };
                // Unit address may be omitted: "/soc/serial" matches "/soc/serial@9000000" if unique by name.
                p == w
                    || (recursive && (w == "/" || p.starts_with(&format!("{w}/"))))
                    || (!w.contains('@') && p.split('@').next() == Some(w))
            });
            let compat_ok = compat.is_none_or(|c| {
                n.strings("compatible")
                    .iter()
                    .any(|s| s == c || s.contains(c))
            });
            let prop_ok = prop.is_none_or(|k| n.prop(k).is_some());
            let ph_ok = phandle.is_none_or(|h| {
                n.u32_prop("phandle").or(n.u32_prop("linux,phandle")) == Some(h as u32)
            });
            let status_ok = status.is_none_or(|s| match s {
                "okay" | "enabled" => status_ok(n),
                "disabled" => !status_ok(n),
                other => n.strings("status").first().is_some_and(|v| v == other),
            });
            if path_ok && compat_ok && prop_ok && ph_ok && status_ok {
                let mut pm = serde_json::Map::new();
                for (k, v) in &n.props {
                    if prop.is_some_and(|w| w != k) && !recursive && want_path.is_none() {
                        continue;
                    }
                    pm.insert(k.clone(), value_json(v));
                    let at = src
                        .and_then(|s| {
                            s.prop_locs
                                .get(&(p.to_string(), k.clone()))
                                .map(|l| s.loc_str(*l))
                        })
                        .unwrap_or_default();
                    rows.push(vec![p.to_string(), k.clone(), value_dts(v), at]);
                }
                let mut e = json!({"path": p, "properties": pm, "children": n.children.iter().map(|c| c.name.clone()).collect::<Vec<_>>()});
                if let Some(r) = n.prop("reg") {
                    e["reg_decoded"] = json!(decode_reg(r, cells));
                }
                if let Some(s) = src {
                    let labels: Vec<&String> = s
                        .labels
                        .iter()
                        .filter(|(_, v)| v.as_str() == p)
                        .map(|(k, _)| k)
                        .collect();
                    if !labels.is_empty() {
                        e["labels"] = json!(labels);
                    }
                    if let Some(l) = s.node_locs.get(p) {
                        e["defined_at"] = json!(s.loc_str(*l));
                    }
                    let set_at: serde_json::Map<String, Value> = n
                        .props
                        .iter()
                        .filter(|(k, _)| pm.contains_key(k))
                        .filter_map(|(k, _)| {
                            s.prop_locs
                                .get(&(p.to_string(), k.clone()))
                                .map(|l| (k.clone(), json!(s.loc_str(*l))))
                        })
                        .collect();
                    e["property_sources"] = Value::Object(set_at);
                }
                nodes.push(e);
            }
        },
        0,
    );
    if nodes.is_empty() {
        return Err(FmtError::Args("no node matched".into()));
    }
    let n = nodes.len();
    let truncated_nodes = n > ctx.max_rows;
    nodes.truncate(ctx.max_rows);
    let headers: &[&str] = if src.is_some() {
        &["path", "property", "value", "source"]
    } else {
        &["path", "property", "value"]
    };
    if src.is_none() {
        rows.iter_mut().for_each(|r| {
            r.pop();
        });
    }
    let (_, outputs, truncated) = rows_result(ctx, "dt-props", headers, rows, false)?;
    Ok(OpResult {
        summary: json!({"matches": n, "nodes": nodes}),
        outputs,
        truncated: truncated || truncated_nodes,
    })
}

fn query(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    query_fdt(ctx, &load(path)?, args, None)
}

pub(crate) fn text_output(
    ctx: &Ctx,
    stem: &str,
    ext: &str,
    text: &str,
) -> Result<Output, FmtError> {
    let out = ctx.out_path(stem, ext);
    std::fs::write(&out, text)?;
    let mut o = Output::file(&out);
    o.kind = formats::OutputKind::Text;
    o.mime = "text/plain".into();
    Ok(o)
}

fn convert(ctx: &Ctx, path: &Path, to: &str) -> Result<OpResult, FmtError> {
    if to != "dts" {
        return Err(FmtError::Unsupported(format!(
            "convert DTB to `{to}`; only dts"
        )));
    }
    let f = load(path)?;
    let text = to_dts(&f);
    let o = text_output(ctx, &file_stem(path), "dts", &text)?;
    Ok(OpResult {
        summary: json!({"written": o.path.display().to_string(), "bytes": text.len(), "lines": text.lines().count(),
                        "note": "labels and phandle references are numeric in a compiled blob; values use dtc's string/cell/byte heuristics"}),
        outputs: vec![o],
        truncated: false,
    })
}

// ---------- address map ----------

#[derive(Debug, Clone)]
pub(crate) struct Region {
    pub path: String,
    pub start: u64,
    pub size: u64,
    pub kind: &'static str,
    pub compatible: String,
    pub enabled: bool,
}

/// A bus's address translation: (child, parent, len) windows; empty = identity.
type Ranges = Vec<(u64, u64, u64)>;

/// Parse a bus's `ranges` into (child, parent, len) triples; `Some(empty)` means identity.
fn ranges_of(n: &Node, child_ac: u32, parent_ac: u32, sc: u32) -> Option<Ranges> {
    let v = n.prop("ranges")?;
    if v.is_empty() {
        return Some(vec![]);
    }
    let cells = be_cells(v);
    let step = (child_ac + parent_ac + sc) as usize;
    if step == 0 || !cells.len().is_multiple_of(step) || child_ac > 3 || parent_ac > 2 || sc > 2 {
        return None;
    }
    // PCI-style 3-cell child addresses: the low two cells are the address.
    let ca = |c: &[u64]| join_cells(if c.len() == 3 { &c[1..] } else { c });
    Some(
        cells
            .chunks(step)
            .map(|c| {
                let (a, rest) = c.split_at(child_ac as usize);
                let (p, s) = rest.split_at(parent_ac as usize);
                (ca(a), join_cells(p), join_cells(s))
            })
            .collect(),
    )
}

/// Every `reg` region translated to the CPU address space through parent `ranges`.
/// Nodes on buses without `ranges` (I2C, SPI, MDIO, ...) are not memory-mapped and are skipped.
pub(crate) fn regions(f: &Fdt) -> Vec<Region> {
    fn go(
        n: &Node,
        path: &str,
        cells: (u32, u32),
        chain: &mut Vec<Option<Ranges>>,
        out: &mut Vec<Region>,
        kind_hint: Option<&'static str>,
    ) {
        let is_root = path == "/";
        if !is_root && chain.iter().all(Option::is_some) {
            if let Some(r) = n.prop("reg") {
                let kind = if n.strings("device_type").first().map(String::as_str) == Some("memory")
                {
                    "memory"
                } else {
                    kind_hint.unwrap_or("device")
                };
                for (a, s) in reg_pairs(r, cells) {
                    let mut addr = Some(a);
                    for map in chain.iter().rev().flatten() {
                        addr = addr.and_then(|x| {
                            if map.is_empty() {
                                Some(x)
                            } else {
                                map.iter()
                                    .find(|(c, _, l)| x >= *c && x - c < *l)
                                    .map(|(c, p, _)| x - c + p)
                            }
                        });
                    }
                    if let (Some(addr), true) = (addr, s > 0) {
                        out.push(Region {
                            path: path.to_string(),
                            start: addr,
                            size: s,
                            kind,
                            compatible: n
                                .strings("compatible")
                                .into_iter()
                                .next()
                                .unwrap_or_default(),
                            enabled: status_ok(n),
                        });
                    }
                }
            }
        }
        let my = (
            n.u32_prop("#address-cells").unwrap_or(2),
            n.u32_prop("#size-cells").unwrap_or(1),
        );
        let hint = if n.name == "reserved-memory" {
            Some("reserved")
        } else {
            kind_hint
        };
        if !is_root {
            chain.push(ranges_of(n, my.0, cells.0, my.1));
        }
        for c in &n.children {
            if c.name.starts_with("__") || c.name == "cpus" {
                continue;
            }
            go(c, &child_path(path, &c.name), my, chain, out, hint);
        }
        if !is_root {
            chain.pop();
        }
    }
    let mut out = Vec::new();
    go(&f.root, "/", (2, 1), &mut Vec::new(), &mut out, None);
    for (a, s) in &f.reserved {
        out.push(Region {
            path: "/memreserve/".into(),
            start: *a,
            size: *s,
            kind: "reserved",
            compatible: String::new(),
            enabled: true,
        });
    }
    out
}

fn region_label(r: &Region) -> String {
    r.path
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(&r.path)
        .to_string()
}

fn lanes_for(
    regs: &[Region],
    color: &dyn Fn(&Region) -> (&'static str, &'static str),
    sub: &dyn Fn(&Region) -> String,
) -> Vec<Lane> {
    let mk = |kinds: &[&str]| -> Vec<Block> {
        regs.iter()
            .filter(|r| kinds.contains(&r.kind))
            .map(|r| {
                let (fill, stroke) = color(r);
                Block {
                    start: r.start,
                    size: r.size,
                    label: region_label(r),
                    sub: sub(r),
                    fill,
                    stroke,
                }
            })
            .collect()
    };
    vec![
        Lane {
            title: "Memory / reserved".into(),
            weight: 1.0,
            blocks: mk(&["memory", "reserved"]),
        },
        Lane {
            title: "Memory-mapped devices".into(),
            weight: 2.2,
            blocks: mk(&["device"]),
        },
    ]
}

fn vendor(c: &str) -> &str {
    c.split(',').next().unwrap_or(c)
}

pub(crate) fn render_fdt(
    ctx: &Ctx,
    f: &Fdt,
    stem: &str,
    args: &Value,
) -> Result<OpResult, FmtError> {
    let width = arg_usize(args, "width", 1600)?.clamp(400, 6000) as u32;
    let include_disabled = crate::arg_bool(args, "include_disabled", true);
    let max_blocks = arg_usize(args, "max_blocks", 400)?;
    let mut regs: Vec<Region> = regions(f)
        .into_iter()
        .filter(|r| include_disabled || r.enabled)
        .collect();
    if regs.is_empty() {
        return Err(FmtError::Unsupported("no memory-mapped `reg` regions to draw (nodes on buses without `ranges` are not CPU-addressable)".into()));
    }
    let total = regs.len();
    let truncated = total > max_blocks;
    regs.sort_by_key(|r| r.start);
    regs.truncate(max_blocks);
    // Distinct colours per compatible vendor, avoiding the memory/reserved/disabled ones.
    const VENDOR_COLORS: [usize; 7] = [1, 2, 3, 5, 6, 7, 8];
    let mut vendors: Vec<&str> = regs
        .iter()
        .filter(|r| r.enabled && r.kind == "device")
        .map(|r| vendor(&r.compatible))
        .collect();
    vendors.sort_unstable();
    vendors.dedup();
    let vendor_color = |v: &str| -> (&'static str, &'static str) {
        let i = vendors.iter().position(|x| *x == v).unwrap_or(0);
        mapsvg::PALETTE[VENDOR_COLORS[i % VENDOR_COLORS.len()]]
    };
    let color = |r: &Region| -> (&'static str, &'static str) {
        if !r.enabled {
            ("#f2f2f2", "#9a9a9a")
        } else if r.kind == "memory" {
            mapsvg::CODE
        } else if r.kind == "reserved" {
            mapsvg::BSS
        } else {
            vendor_color(vendor(&r.compatible))
        }
    };
    let sub = |r: &Region| -> String {
        let mut s = r.compatible.clone();
        if !r.enabled {
            s.push_str(if s.is_empty() {
                "disabled"
            } else {
                " · disabled"
            });
        }
        s
    };
    let lanes = lanes_for(&regs, &color, &sub);
    let mut legend: Vec<(String, &str, &str)> = vec![
        ("memory".into(), mapsvg::CODE.0, mapsvg::CODE.1),
        ("reserved".into(), mapsvg::BSS.0, mapsvg::BSS.1),
    ];
    for v in vendors.iter().take(VENDOR_COLORS.len()) {
        let (a, b) = vendor_color(v);
        legend.push((
            if v.is_empty() {
                "(no compatible)".into()
            } else {
                v.to_string()
            },
            a,
            b,
        ));
    }
    legend.push(("disabled".into(), "#f2f2f2", "#9a9a9a"));
    let title = f
        .root
        .strings("model")
        .into_iter()
        .next()
        .unwrap_or_else(|| stem.to_string());
    let n_dev = regs.iter().filter(|r| r.kind == "device").count();
    let n_dis = regs.iter().filter(|r| !r.enabled).count();
    let subtitle = format!("CPU address map · {n_dev} device regions · {n_dis} disabled · translated through bus `ranges`");
    let svg = mapsvg::memory_map_svg(&title, &subtitle, &lanes, &legend);
    let outputs = crate::write_svg_png(ctx, &format!("{stem}-map"), &svg, width, None)?;
    let rows: Vec<Vec<String>> = regs
        .iter()
        .map(|r| {
            vec![
                hex(r.start),
                format!("{:#x}", r.size),
                r.kind.to_string(),
                r.path.clone(),
                r.compatible.clone(),
                if r.enabled { "okay" } else { "disabled" }.into(),
            ]
        })
        .collect();
    let (table, mut more, _) = rows_result(
        ctx,
        &format!("{stem}-regions"),
        &["start", "size", "kind", "path", "compatible", "status"],
        rows,
        false,
    )?;
    let mut outputs = outputs;
    outputs.append(&mut more);
    Ok(OpResult {
        summary: json!({"regions": total, "drawn": regs.len(), "table": table}),
        outputs,
        truncated,
    })
}

// ---------- diff ----------

fn flatten(f: &Fdt, ignore: &HashSet<&str>) -> BTreeMap<String, BTreeMap<String, Vec<u8>>> {
    let mut m = BTreeMap::new();
    walk(
        &f.root,
        "/",
        (2, 1),
        &mut |n, p, _, _| {
            let props = n
                .props
                .iter()
                .filter(|(k, _)| !ignore.contains(k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            m.insert(p.to_string(), props);
        },
        0,
    );
    m
}

pub(crate) fn diff_fdt(
    ctx: &Ctx,
    a: &Fdt,
    b: &Fdt,
    names: (&str, &str),
    args: &Value,
) -> Result<OpResult, FmtError> {
    let ignore_phandles = crate::arg_bool(args, "ignore_phandles", true);
    let mut ignore: HashSet<&str> = HashSet::new();
    if ignore_phandles {
        ignore.extend(["phandle", "linux,phandle"]);
    }
    let (fa, fb) = (flatten(a, &ignore), flatten(b, &ignore));
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut changed_nodes: HashSet<String> = HashSet::new();
    let (mut added_n, mut removed_n, mut changed_p) = (0, 0, 0);
    for (p, pa) in &fa {
        match fb.get(p) {
            None => {
                removed_n += 1;
                rows.push(vec![
                    "node_removed".into(),
                    p.clone(),
                    String::new(),
                    String::new(),
                    String::new(),
                ]);
            }
            Some(pb) => {
                for (k, va) in pa {
                    match pb.get(k) {
                        None => rows.push(vec![
                            "property_removed".into(),
                            p.clone(),
                            k.clone(),
                            value_dts(va),
                            String::new(),
                        ]),
                        Some(vb) if vb != va => rows.push(vec![
                            "property_changed".into(),
                            p.clone(),
                            k.clone(),
                            value_dts(va),
                            value_dts(vb),
                        ]),
                        _ => continue,
                    }
                    changed_p += 1;
                    changed_nodes.insert(p.clone());
                }
                for (k, vb) in pb {
                    if !pa.contains_key(k) {
                        changed_p += 1;
                        changed_nodes.insert(p.clone());
                        rows.push(vec![
                            "property_added".into(),
                            p.clone(),
                            k.clone(),
                            String::new(),
                            value_dts(vb),
                        ]);
                    }
                }
            }
        }
    }
    for p in fb.keys().filter(|p| !fa.contains_key(*p)) {
        added_n += 1;
        rows.push(vec![
            "node_added".into(),
            p.clone(),
            String::new(),
            String::new(),
            String::new(),
        ]);
    }
    // Visual: both address maps with change colouring, aligned on the union of regions.
    let (ra, rb) = (regions(a), regions(b));
    // Regions are matched by node path: a moved or resized region is a change, not add + remove.
    let pa: HashSet<&str> = ra.iter().map(|r| r.path.as_str()).collect();
    let pb: HashSet<&str> = rb.iter().map(|r| r.path.as_str()).collect();
    let neutral = ("#e8eef5", "#7a8a9a");
    let mut outputs = Vec::new();
    if !ra.is_empty() || !rb.is_empty() {
        let color_a = |r: &Region| {
            if !pb.contains(r.path.as_str()) {
                mapsvg::REMOVED
            } else if changed_nodes.contains(&r.path) {
                mapsvg::CHANGED
            } else {
                neutral
            }
        };
        let color_b = |r: &Region| {
            if !pa.contains(r.path.as_str()) {
                mapsvg::ADDED
            } else if changed_nodes.contains(&r.path) {
                mapsvg::CHANGED
            } else {
                neutral
            }
        };
        let sub = |r: &Region| {
            if r.enabled {
                r.compatible.clone()
            } else {
                format!("{} · disabled", r.compatible)
            }
        };
        let la = lanes_for(&ra, &color_a, &sub);
        let lb = lanes_for(&rb, &color_b, &sub);
        let ghost = |l: &[Lane]| -> Vec<Lane> {
            l.iter()
                .map(|x| Lane {
                    title: x.title.clone(),
                    weight: x.weight,
                    blocks: x
                        .blocks
                        .iter()
                        .map(|b| Block {
                            start: b.start,
                            size: b.size,
                            label: String::new(),
                            sub: String::new(),
                            fill: b.fill,
                            stroke: b.stroke,
                        })
                        .collect(),
                })
                .collect()
        };
        let legend = vec![
            ("removed".to_string(), mapsvg::REMOVED.0, mapsvg::REMOVED.1),
            ("added".to_string(), mapsvg::ADDED.0, mapsvg::ADDED.1),
            (
                "properties changed".to_string(),
                mapsvg::CHANGED.0,
                mapsvg::CHANGED.1,
            ),
            ("unchanged".to_string(), neutral.0, neutral.1),
        ];
        let sub_t =
            format!("{added_n} nodes added · {removed_n} removed · {changed_p} property changes");
        let svg_a = mapsvg::memory_map_svg_aligned(
            &format!("Before: {}", names.0),
            &sub_t,
            &la,
            &legend,
            &ghost(&lb),
        );
        let svg_b = mapsvg::memory_map_svg_aligned(
            &format!("After: {}", names.1),
            &sub_t,
            &lb,
            &legend,
            &ghost(&la),
        );
        outputs.extend(crate::write_svg_png(
            ctx,
            "dt-diff-before",
            &svg_a,
            1600,
            Some("before"),
        )?);
        outputs.extend(crate::write_svg_png(
            ctx,
            "dt-diff-after",
            &svg_b,
            1600,
            Some("after"),
        )?);
    }
    let total = rows.len();
    let (changes, mut more, truncated) = rows_result(
        ctx,
        "dt-diff",
        &["change", "path", "property", "before", "after"],
        rows,
        false,
    )?;
    outputs.append(&mut more);
    Ok(OpResult {
        summary: json!({
            "identical": total == 0,
            "nodes_added": added_n, "nodes_removed": removed_n, "property_changes": changed_p,
            "memreserve_changed": a.reserved != b.reserved,
            "ignored_properties": ignore.iter().collect::<Vec<_>>(),
            "changes": changes,
        }),
        outputs,
        truncated,
    })
}

fn diff(ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let (fa, _) = load_any(ctx, a, args)?;
    let (fb, _) = load_any(ctx, b, args)?;
    diff_fdt(ctx, &fa, &fb, (&file_name(a), &file_name(b)), args)
}

pub(crate) fn file_name(p: &Path) -> String {
    p.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

// ---------- edit ----------

/// A property value from JSON: strings in DTS syntax (`<1 2>`, `"a", "b"`, `[01 02]`) are parsed,
/// other strings become a string property, numbers one cell, arrays cells or a string list, `true` empty.
pub(crate) fn json_value_dts(v: &Value) -> Result<String, FmtError> {
    Ok(match v {
        Value::Bool(true) | Value::Null => String::new(),
        Value::String(s) => {
            let t = s.trim_start();
            if t.starts_with('<')
                || t.starts_with('"')
                || t.starts_with('[')
                || t.starts_with("/bits/")
                || t.starts_with('&')
            {
                s.trim().trim_end_matches(';').to_string()
            } else {
                format!("\"{}\"", dts_escape(s))
            }
        }
        Value::Number(n) => {
            let x = n
                .as_u64()
                .ok_or_else(|| FmtError::Args(format!("{n}: cells are unsigned integers")))?;
            if x > u32::MAX as u64 {
                format!("/bits/ 64 <{x:#x}>")
            } else {
                format!("<{x:#x}>")
            }
        }
        Value::Array(a) if a.iter().all(Value::is_u64) => {
            format!(
                "<{}>",
                a.iter()
                    .map(|x| format!("{:#x}", x.as_u64().unwrap()))
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        }
        Value::Array(a) if a.iter().all(Value::is_string) => a
            .iter()
            .map(|x| format!("\"{}\"", dts_escape(x.as_str().unwrap())))
            .collect::<Vec<_>>()
            .join(", "),
        _ => {
            return Err(FmtError::Args(format!(
                "can't express {v} as a property value; use DTS syntax in a string"
            )))
        }
    })
}

pub(crate) struct Edits {
    pub set: Vec<(String, String, String)>,
    pub delete_property: Vec<(String, String)>,
    pub delete_node: Vec<String>,
    pub add_node: Vec<String>,
}

pub(crate) fn parse_edits(args: &Value) -> Result<Edits, FmtError> {
    let list = |k: &str| {
        args.get(k)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let field = |o: &Value, k: &str| -> Result<String, FmtError> {
        o.get(k)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| FmtError::Args(format!("each entry needs a string `{k}`")))
    };
    let mut e = Edits {
        set: vec![],
        delete_property: vec![],
        delete_node: vec![],
        add_node: vec![],
    };
    for o in list("set") {
        let v = o
            .get("value")
            .ok_or_else(|| FmtError::Args("`set` entries need `value`".into()))?;
        e.set.push((
            field(&o, "path")?,
            field(&o, "property")?,
            json_value_dts(v)?,
        ));
    }
    for o in list("delete_property") {
        e.delete_property
            .push((field(&o, "path")?, field(&o, "property")?));
    }
    for o in list("delete_node") {
        e.delete_node.push(
            o.as_str()
                .ok_or_else(|| FmtError::Args("`delete_node` is a list of paths".into()))?
                .to_string(),
        );
    }
    for o in list("add_node") {
        e.add_node.push(
            o.as_str()
                .ok_or_else(|| FmtError::Args("`add_node` is a list of paths".into()))?
                .to_string(),
        );
    }
    if e.set.is_empty()
        && e.delete_property.is_empty()
        && e.delete_node.is_empty()
        && e.add_node.is_empty()
    {
        return Err(FmtError::Args(
            "pass at least one of `set`, `delete_property`, `delete_node`, `add_node`".into(),
        ));
    }
    Ok(e)
}

fn node_mut<'n>(root: &'n mut Node, path: &str) -> Option<&'n mut Node> {
    let mut cur = root;
    for comp in path.split('/').filter(|c| !c.is_empty()) {
        let i = cur
            .children
            .iter()
            .position(|c| c.name == comp)
            .or_else(|| {
                let m: Vec<usize> = cur
                    .children
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.name.split('@').next() == Some(comp))
                    .map(|(i, _)| i)
                    .collect();
                (m.len() == 1).then(|| m[0])
            })?;
        cur = &mut cur.children[i];
    }
    Some(cur)
}

/// The exact path of a node named by a path whose unit addresses may be omitted.
pub(crate) fn find_path(root: &Node, p: &str) -> Option<String> {
    let mut cur = root;
    let mut out = String::from("/");
    for comp in p.split('/').filter(|c| !c.is_empty()) {
        let c = cur.children.iter().find(|c| c.name == comp).or_else(|| {
            let mut m = cur
                .children
                .iter()
                .filter(|c| c.name.split('@').next() == Some(comp));
            let first = m.next();
            if m.next().is_some() {
                None
            } else {
                first
            }
        })?;
        out = child_path(&out, &c.name);
        cur = c;
    }
    Some(out)
}

/// A property's value by exact node path.
pub(crate) fn prop_of(root: &Node, path: &str, k: &str) -> Option<Vec<u8>> {
    let mut cur = root;
    for comp in path.split('/').filter(|c| !c.is_empty()) {
        cur = cur.children.iter().find(|c| c.name == comp)?;
    }
    cur.prop(k).map(<[u8]>::to_vec)
}

/// Resolve an alias to a path in a blob.
fn blob_path(f: &Fdt, p: &str) -> Result<String, FmtError> {
    if p.starts_with('/') {
        return Ok(p.to_string());
    }
    f.root
        .children
        .iter()
        .find(|c| c.name == "aliases")
        .and_then(|a| a.strings(p).into_iter().next())
        .ok_or_else(|| {
            FmtError::Args(format!(
                "`{p}` is not an absolute path or alias (blobs have no labels)"
            ))
        })
}

pub(crate) fn output_path(path: &Path, args: &Value, ext: &str) -> PathBuf {
    if let Some(o) = arg_str(args, "out") {
        return PathBuf::from(o);
    }
    if crate::arg_bool(args, "in_place", false) {
        return path.to_path_buf();
    }
    path.with_file_name(format!("{}.edited.{ext}", file_stem(path)))
}

fn edit(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let mut f = load(path)?;
    let e = parse_edits(args)?;
    let mut log = Vec::new();
    for p in &e.add_node {
        let (parent, name) = p
            .rsplit_once('/')
            .ok_or_else(|| FmtError::Args(format!("bad path {p}")))?;
        let parent = if parent.is_empty() { "/" } else { parent };
        let n = node_mut(&mut f.root, parent)
            .ok_or_else(|| FmtError::Args(format!("no node {parent}")))?;
        if n.children.iter().any(|c| c.name == name) {
            return Err(FmtError::Args(format!("{p} already exists")));
        }
        n.children.push(Node {
            name: name.to_string(),
            props: vec![],
            children: vec![],
        });
        log.push(json!({"op": "add_node", "path": p}));
    }
    for (p, k, v) in &e.set {
        let p = blob_path(&f, p)?;
        let bytes = dts::parse_value(v, ctx)?;
        let n = node_mut(&mut f.root, &p).ok_or_else(|| FmtError::Args(format!("no node {p}")))?;
        match n.props.iter_mut().find(|(n, _)| n == k) {
            Some((_, old)) => {
                log.push(json!({"op": "set", "path": p, "property": k, "before": value_dts(old), "after": value_dts(&bytes)}));
                *old = bytes;
            }
            None => {
                log.push(json!({"op": "add_property", "path": p, "property": k, "after": value_dts(&bytes)}));
                n.props.push((k.clone(), bytes));
            }
        }
    }
    for (p, k) in &e.delete_property {
        let p = blob_path(&f, p)?;
        let n = node_mut(&mut f.root, &p).ok_or_else(|| FmtError::Args(format!("no node {p}")))?;
        let before = n.props.len();
        n.props.retain(|(n, _)| n != k);
        if n.props.len() == before {
            return Err(FmtError::Args(format!("{p} has no property `{k}`")));
        }
        log.push(json!({"op": "delete_property", "path": p, "property": k}));
    }
    for p in &e.delete_node {
        let p = blob_path(&f, p)?;
        let (parent, name) = p
            .rsplit_once('/')
            .ok_or_else(|| FmtError::Args(format!("bad path {p}")))?;
        let parent = if parent.is_empty() { "/" } else { parent };
        let n = node_mut(&mut f.root, parent)
            .ok_or_else(|| FmtError::Args(format!("no node {parent}")))?;
        let before = n.children.len();
        n.children.retain(|c| {
            c.name != name && !(c.name.split('@').next() == Some(name) && !name.contains('@'))
        });
        if n.children.len() == before {
            return Err(FmtError::Args(format!("no node {p}")));
        }
        log.push(json!({"op": "delete_node", "path": p}));
    }
    let out = output_path(path, args, "dtb");
    let blob = serialize(&f);
    std::fs::write(&out, &blob)?;
    Ok(OpResult {
        summary: json!({"written": out.display().to_string(), "bytes": blob.len(), "edits": log}),
        outputs: vec![Output::file(out)],
        truncated: false,
    })
}

pub(crate) fn edit_schema() -> Value {
    json!({"type": "object", "description": "Change properties and nodes. Never modifies the input unless in_place=true.", "properties": {
        "set": {"type": "array", "description": "Set (or add) properties", "items": {"type": "object", "required": ["path", "property", "value"], "properties": {
            "path": {"type": "string", "description": "Absolute node path or alias (sources also accept a label as \"&uart0\")"},
            "property": {"type": "string"},
            "value": {"description": "DTS syntax in a string (\"<0x1 0x2>\", \"\\\"okay\\\"\", \"[01 02]\", \"<&gpio0 3 0>\" in sources), or JSON: string -> string property, integer -> one cell, integer array -> cells, string array -> string list, true -> boolean (empty) property"}
        }}},
        "delete_property": {"type": "array", "items": {"type": "object", "required": ["path", "property"], "properties": {"path": {"type": "string"}, "property": {"type": "string"}}}},
        "delete_node": {"type": "array", "items": {"type": "string"}, "description": "Node paths to remove with their subtrees"},
        "add_node": {"type": "array", "items": {"type": "string"}, "description": "New empty node paths (parent must exist); fill them with `set`"},
        "out": {"type": "string", "description": "Output path (default <stem>.edited.<ext> next to the input)"},
        "in_place": {"type": "boolean", "default": false, "description": "Overwrite the input"}
    }})
}

pub(crate) fn render_schema() -> Value {
    json!({"type": "object", "description": "CPU address map of every memory-mapped `reg` region (memory, reserved, devices), translated through bus `ranges`, as PNG + SVG plus a region table", "properties": {
        "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels"},
        "include_disabled": {"type": "boolean", "default": true, "description": "Draw status=\"disabled\" devices (greyed)"},
        "max_blocks": {"type": "integer", "default": 400, "description": "Cap on regions drawn (lowest addresses first)"}
    }})
}

pub(crate) fn diff_schema(src: bool) -> Value {
    let mut s = json!({"type": "object", "description": "Node and property differences by path, plus before/after address maps on a shared scale. The other file may be a .dtb or a .dts.", "properties": {
        "ignore_phandles": {"type": "boolean", "default": true, "description": "Skip `phandle`/`linux,phandle` properties (renumbering noise)"}
    }});
    if src {
        s["properties"]["include_dirs"] = json!({"type": "array", "items": {"type": "string"}, "description": "Extra #include search directories for .dts inputs"});
        s["properties"]["defines"] =
            json!({"type": "object", "description": "Preprocessor macros (NAME -> value)"});
    }
    s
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
            Op::Query => {
                json!({"type": "object", "description": "Nodes matching every given filter, with all properties decoded.", "properties": {
                    "path": {"type": "string", "description": "Absolute node path (\"/soc/serial@9000000\"; the @unit may be omitted) or an alias (\"serial0\")"},
                    "recursive": {"type": "boolean", "default": false, "description": "With `path`: include every descendant"},
                    "compatible": {"type": "string", "description": "Nodes whose compatible list contains this string (substring match)"},
                    "property": {"type": "string", "description": "Nodes that have this property"},
                    "phandle": {"type": ["string", "integer"], "description": "The node with this phandle"},
                    "status": {"type": "string", "description": "\"okay\" (enabled, including no status), \"disabled\", or an exact status value"}
                }})
            }
            Op::Render => render_schema(),
            Op::Convert => {
                json!({"type": "object", "description": "to=dts: decompile to device-tree source", "properties": {}})
            }
            Op::Diff => diff_schema(false),
            Op::Edit => edit_schema(),
        }
    }
    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        inspect(ctx, path, args)
    }
    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        query(ctx, path, args)
    }
    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        render_fdt(ctx, &load(path)?, &file_stem(path), args)
    }
    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        _args: &Value,
    ) -> Result<OpResult, FmtError> {
        convert(ctx, path, to)
    }
    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        diff(ctx, a, b, args)
    }
    fn edit(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        edit(ctx, path, args)
    }
}
