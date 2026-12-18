//! KiCad schematic (`.kicad_sch`, KiCad 6+): hierarchy, components, connectivity (nets), BOM, ERC-style checks,
//! queries, schematic rendering (SVG/PNG), BOM/netlist export, visual + connectivity diff and format-preserving
//! field edits.

#[path = "kicad_sch_render.rs"]
mod render;

use crate::kicad_pcb::BBox;
use crate::sexpr::{self, Node};
use crate::{
    arg_bool, arg_str, arg_u32, file_stem, natural_cmp, r4, read_text, rows_json, write_csv,
    write_json, write_svg_png,
};
use formats::{Ctx, FmtError, FormatInfo, Op, OpResult, Output};
use render::{Mark, MarkShape};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

pub struct KicadSchFormat;

static INFO: FormatInfo = FormatInfo {
    id: "kicad_sch",
    name: "KiCad schematic",
    family: "electronics",
    extensions: &["kicad_sch"],
    used_for: "KiCad 6+ schematics: render sheets to SVG/PNG, hierarchy, components/BOM, nets, ERC-style checks, netlist export, visual diff, field edits",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff, Op::Edit],
    convert_to: &["svg", "png", "csv", "net", "json"],
};

// ---------------------------------------------------------------------------------------------------------------
// Model

struct SchFile {
    path: PathBuf,
    src: String,
    root: Node,
}

impl SchFile {
    fn load(path: &Path) -> Result<Self, FmtError> {
        let src = read_text(path)?;
        let root = sexpr::parse(&src)?;
        if !root.is("kicad_sch") {
            return Err(FmtError::Parse(format!(
                "{} is not a KiCad 6+ schematic (no (kicad_sch ...) root)",
                path.display()
            )));
        }
        Ok(Self {
            path: path.to_path_buf(),
            src,
            root,
        })
    }
    fn uuid(&self) -> &str {
        self.root.val("uuid").unwrap_or("")
    }
    fn name(&self) -> String {
        self.path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string()
    }
}

#[derive(Clone, Debug)]
struct LibPin {
    number: String,
    name: String,
    etype: String,
    hidden: bool,
    pos: (f64, f64),
    unit: u32,
    style: u32,
}

#[derive(Clone, Debug, Default)]
struct LibSym {
    pins: Vec<LibPin>,
    power: bool,
    power_local: bool,
}

#[derive(Clone, Debug)]
struct SheetInst {
    file: usize,
    /// "/" for root, "/amp/" for a child.
    name_path: String,
    /// Sheet UUIDs from the root (root excluded), joined with "/" and leading "/" ("" for root).
    uuid_path: String,
    page: String,
    parent: Option<usize>,
    /// Sheet symbol UUID in the parent (for hierarchical label → sheet pin connection).
    sheet_uuid: String,
    name: String,
    depth: usize,
}

#[derive(Clone, Debug)]
struct Comp {
    reference: String,
    unit: u32,
    value: String,
    footprint: String,
    lib_id: String,
    datasheet: String,
    fields: BTreeMap<String, String>,
    in_bom: bool,
    on_board: bool,
    dnp: bool,
    power: bool,
    inst: usize,
    uuid: String,
}

#[derive(Clone, Debug)]
struct PinRef {
    comp: usize,
    number: String,
    name: String,
    etype: String,
    pos: (f64, f64),
    no_connect: bool,
}

#[derive(Clone, Debug)]
struct Net {
    name: String,
    /// Indices into `Design::pins`.
    pins: Vec<usize>,
    labels: Vec<String>,
}

struct Design {
    files: Vec<SchFile>,
    sheets: Vec<SheetInst>,
    comps: Vec<Comp>,
    pins: Vec<PinRef>,
    nets: Vec<Net>,
    /// Pin index → net index.
    pin_net: Vec<usize>,
    counts: BTreeMap<&'static str, usize>,
    warnings: Vec<String>,
}

fn lib_symbols(file: &SchFile) -> HashMap<String, LibSym> {
    let mut raw: HashMap<String, &Node> = HashMap::new();
    if let Some(ls) = file.root.get("lib_symbols") {
        for s in ls.all("symbol") {
            if let Some(n) = s.str_at(1) {
                raw.insert(n.to_string(), s);
            }
        }
    }
    let mut out = HashMap::new();
    for (name, node) in &raw {
        let mut sym = LibSym::default();
        if let Some(p) = node.get("power") {
            sym.power = true;
            sym.power_local = p.str_at(1) == Some("local");
        }
        // Derived symbols take the parent's pins.
        let mut src = *node;
        if let Some(parent) = node.val("extends") {
            let prefix = name
                .split_once(':')
                .map(|(l, _)| format!("{l}:"))
                .unwrap_or_default();
            if let Some(p) = raw
                .get(&format!("{prefix}{parent}"))
                .or_else(|| raw.get(parent))
            {
                src = p;
                if p.get("power").is_some() {
                    sym.power = true;
                }
            }
        }
        collect_pins(src, 0, 0, &mut sym.pins);
        out.insert(name.clone(), sym);
    }
    out
}

fn collect_pins(node: &Node, unit: u32, style: u32, out: &mut Vec<LibPin>) {
    for child in node.items() {
        if child.is("symbol") {
            let nm = child.str_at(1).unwrap_or("");
            let mut parts = nm.rsplitn(3, '_');
            let s = parts.next().and_then(|v| v.parse().ok());
            let u = parts.next().and_then(|v| v.parse().ok());
            let (u, s) = match (u, s) {
                (Some(u), Some(s)) => (u, s),
                _ => (unit, style),
            };
            collect_pins(child, u, s, out);
        } else if child.is("pin") {
            let Some((x, y, _)) = child.at() else {
                continue;
            };
            out.push(LibPin {
                number: child
                    .get("number")
                    .and_then(|n| n.str_at(1))
                    .unwrap_or("")
                    .to_string(),
                name: child
                    .get("name")
                    .and_then(|n| n.str_at(1))
                    .unwrap_or("")
                    .to_string(),
                etype: child.str_at(1).unwrap_or("unspecified").to_string(),
                hidden: child.flag("hide"),
                pos: (x, y),
                unit,
                style,
            });
        }
    }
}

/// Library pin coordinates (Y up) → sheet coordinates (Y down) for a symbol at `at` with `mirror`.
fn place(p: (f64, f64), at: (f64, f64, f64), mirror: Option<&str>) -> (f64, f64) {
    let (x, y) = (p.0, -p.1);
    let t = at.2.to_radians();
    let (s, c) = (t.sin().round(), t.cos().round());
    let (s, c) = if at.2 % 90.0 == 0.0 {
        (s, c)
    } else {
        (t.sin(), t.cos())
    };
    let mut q = (x * c + y * s, -x * s + y * c);
    match mirror {
        Some("x") => q.1 = -q.1,
        Some("y") => q.0 = -q.0,
        _ => {}
    }
    (at.0 + q.0, at.1 + q.1)
}

type Key = (usize, i64, i64);

fn key(inst: usize, p: (f64, f64)) -> Key {
    (inst, (p.0 * 1e4).round() as i64, (p.1 * 1e4).round() as i64)
}

#[derive(Default)]
struct Uf {
    parent: Vec<usize>,
}

impl Uf {
    fn add(&mut self) -> usize {
        self.parent.push(self.parent.len());
        self.parent.len() - 1
    }
    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }
    fn union(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.parent[a] = b;
        }
    }
}

#[derive(Hash, PartialEq, Eq, Clone)]
enum NodeKey {
    Pt(Key),
    Local(usize, String),
    Global(String),
    Hier(usize, String),
}

struct Graph {
    uf: Uf,
    ids: HashMap<NodeKey, usize>,
    /// Net-naming candidates per node: (priority, depth, name).
    names: Vec<(usize, u8, usize, String)>,
}

impl Graph {
    fn id(&mut self, k: NodeKey) -> usize {
        if let Some(&i) = self.ids.get(&k) {
            return i;
        }
        let i = self.uf.add();
        self.ids.insert(k, i);
        i
    }
}

fn load_design(path: &Path, ctx: &Ctx) -> Result<Design, FmtError> {
    let root = SchFile::load(path)?;
    let root_uuid = root.uuid().to_string();
    let mut files = vec![root];
    let mut file_idx: HashMap<PathBuf, usize> = HashMap::new();
    file_idx.insert(canon(path), 0);
    let mut sheets = vec![SheetInst {
        file: 0,
        name_path: "/".into(),
        uuid_path: String::new(),
        page: "1".into(),
        parent: None,
        sheet_uuid: String::new(),
        name: "root".into(),
        depth: 0,
    }];
    let mut warnings = Vec::new();
    // Breadth-first over sheet symbols.
    let mut i = 0;
    while i < sheets.len() {
        ctx.check_deadline()?;
        let fi = sheets[i].file;
        let dir = files[fi]
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let mut children = Vec::new();
        for sh in files[fi].root.all("sheet") {
            let name = sh
                .property("Sheetname")
                .or_else(|| sh.property("Sheet name"))
                .unwrap_or("sheet")
                .to_string();
            let file = sh
                .property("Sheetfile")
                .or_else(|| sh.property("Sheet file"))
                .unwrap_or("")
                .to_string();
            let uuid = sh.val("uuid").unwrap_or("").to_string();
            let page = sh
                .get("instances")
                .and_then(|ins| {
                    ins.all("project")
                        .flat_map(|p| p.all("path"))
                        .find_map(|p| p.val("page"))
                })
                .unwrap_or("")
                .to_string();
            children.push((name, file, uuid, page));
        }
        for (name, file, uuid, mut page) in children {
            if sheets[i].depth >= 32 {
                warnings.push(format!("sheet nesting deeper than 32 at {name}; stopped"));
                continue;
            }
            let child_path = dir.join(&file);
            let c = canon(&child_path);
            let idx = match file_idx.get(&c) {
                Some(&k) => k,
                None => match SchFile::load(&child_path) {
                    Ok(sf) => {
                        files.push(sf);
                        file_idx.insert(c, files.len() - 1);
                        files.len() - 1
                    }
                    Err(e) => {
                        warnings.push(format!("sheet {name:?}: cannot load {file}: {e}"));
                        continue;
                    }
                },
            };
            let uuid_path = format!("{}/{}", sheets[i].uuid_path, uuid);
            if page.is_empty() {
                page = root_sheet_page(&files[0], &uuid_path).unwrap_or_default();
            }
            sheets.push(SheetInst {
                file: idx,
                name_path: format!("{}{}/", sheets[i].name_path, name),
                uuid_path,
                page,
                parent: Some(i),
                sheet_uuid: uuid,
                name,
                depth: sheets[i].depth + 1,
            });
        }
        i += 1;
    }

    let libs: Vec<HashMap<String, LibSym>> = files.iter().map(lib_symbols).collect();
    let mut comps = Vec::new();
    let mut pins: Vec<PinRef> = Vec::new();
    let mut g = Graph {
        uf: Uf::default(),
        ids: HashMap::new(),
        names: Vec::new(),
    };
    let mut pin_nodes: Vec<usize> = Vec::new();
    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut nc_points: Vec<Key> = Vec::new();

    for (si, sheet) in sheets.iter().enumerate() {
        ctx.check_deadline()?;
        let file = &files[sheet.file];
        let lib = &libs[sheet.file];
        let mut points: Vec<(f64, f64)> = Vec::new();
        let mut wires: Vec<((f64, f64), (f64, f64))> = Vec::new();
        for item in file.root.items() {
            match item.head() {
                Some("wire") => {
                    let pts: Vec<(f64, f64)> = item
                        .get("pts")
                        .map(|p| {
                            p.all("xy")
                                .filter_map(|xy| Some((xy.f64_at(1)?, xy.f64_at(2)?)))
                                .collect()
                        })
                        .unwrap_or_default();
                    for w in pts.windows(2) {
                        wires.push((w[0], w[1]));
                        let a = g.id(NodeKey::Pt(key(si, w[0])));
                        let b = g.id(NodeKey::Pt(key(si, w[1])));
                        g.uf.union(a, b);
                        points.push(w[0]);
                        points.push(w[1]);
                    }
                    *counts.entry("wires").or_default() += 1;
                }
                Some("bus") => *counts.entry("buses").or_default() += 1,
                Some("junction") => {
                    if let Some((x, y, _)) = item.at() {
                        g.id(NodeKey::Pt(key(si, (x, y))));
                        points.push((x, y));
                    }
                    *counts.entry("junctions").or_default() += 1;
                }
                Some("no_connect") => {
                    if let Some((x, y, _)) = item.at() {
                        nc_points.push(key(si, (x, y)));
                        points.push((x, y));
                        g.id(NodeKey::Pt(key(si, (x, y))));
                    }
                    *counts.entry("no_connects").or_default() += 1;
                }
                Some(kind @ ("label" | "global_label" | "hierarchical_label")) => {
                    let (Some(name), Some((x, y, _))) = (item.str_at(1), item.at()) else {
                        continue;
                    };
                    let p = g.id(NodeKey::Pt(key(si, (x, y))));
                    points.push((x, y));
                    let (k, prio, full) = match kind {
                        "label" => {
                            *counts.entry("local_labels").or_default() += 1;
                            (
                                NodeKey::Local(si, name.to_string()),
                                2u8,
                                format!("{}{}", sheet.name_path, name),
                            )
                        }
                        "global_label" => {
                            *counts.entry("global_labels").or_default() += 1;
                            (NodeKey::Global(name.to_string()), 3, name.to_string())
                        }
                        _ => {
                            *counts.entry("hierarchical_labels").or_default() += 1;
                            (
                                NodeKey::Hier(si, name.to_string()),
                                1,
                                format!("{}{}", sheet.name_path, name),
                            )
                        }
                    };
                    let l = g.id(k);
                    g.uf.union(p, l);
                    g.names.push((p, prio, sheet.depth, full));
                }
                Some("sheet") => {
                    let uuid = item.val("uuid").unwrap_or("");
                    let child = sheets
                        .iter()
                        .position(|c| c.parent == Some(si) && c.sheet_uuid == uuid);
                    for pin in item.all("pin") {
                        let (Some(name), Some((x, y, _))) = (pin.str_at(1), pin.at()) else {
                            continue;
                        };
                        let p = g.id(NodeKey::Pt(key(si, (x, y))));
                        points.push((x, y));
                        if let Some(c) = child {
                            let h = g.id(NodeKey::Hier(c, name.to_string()));
                            g.uf.union(p, h);
                        }
                    }
                }
                Some("symbol") => {
                    let lib_id = item.val("lib_id").unwrap_or("").to_string();
                    let lib_key = item.val("lib_name").unwrap_or(&lib_id).to_string();
                    let Some(at) = item.at() else { continue };
                    let mirror = item.val("mirror");
                    let unit = item
                        .val("unit")
                        .and_then(|u| u.parse().ok())
                        .unwrap_or(1u32);
                    let style = item
                        .val("convert")
                        .or_else(|| item.val("body_style"))
                        .and_then(|u| u.parse().ok())
                        .unwrap_or(1u32);
                    let uuid = item.val("uuid").unwrap_or("").to_string();
                    let reference = instance_ref(file, item, &root_uuid, sheet, &files[0], &uuid)
                        .unwrap_or_else(|| item.property("Reference").unwrap_or("?").to_string());
                    let ls = lib.get(&lib_key).cloned().unwrap_or_default();
                    if !lib.contains_key(&lib_key) {
                        warnings.push(format!("{reference}: symbol {lib_key:?} missing from lib_symbols; its pins are unknown"));
                    }
                    let power = ls.power || reference.starts_with('#');
                    let mut fields = BTreeMap::new();
                    for p in item.all("property") {
                        if let (Some(k), Some(v)) = (p.str_at(1), p.str_at(2)) {
                            fields.insert(k.to_string(), v.to_string());
                        }
                    }
                    let value = fields.get("Value").cloned().unwrap_or_default();
                    let yesno = |k: &str| item.val(k).map(|v| v == "yes");
                    let ci = comps.len();
                    comps.push(Comp {
                        reference: reference.clone(),
                        unit,
                        value: value.clone(),
                        footprint: fields.get("Footprint").cloned().unwrap_or_default(),
                        lib_id: lib_id.clone(),
                        datasheet: fields.get("Datasheet").cloned().unwrap_or_default(),
                        in_bom: yesno("in_bom").unwrap_or(true),
                        on_board: yesno("on_board").unwrap_or(true),
                        dnp: yesno("dnp").unwrap_or(false),
                        fields,
                        power,
                        inst: si,
                        uuid,
                    });
                    *counts
                        .entry(if power { "power_symbols" } else { "symbols" })
                        .or_default() += 1;
                    for lp in ls.pins.iter().filter(|p| {
                        (p.unit == 0 || p.unit == unit) && (p.style == 0 || p.style == style)
                    }) {
                        let pos = place(lp.pos, at, mirror);
                        let n = g.id(NodeKey::Pt(key(si, pos)));
                        points.push(pos);
                        if ls.power {
                            let k = if ls.power_local {
                                NodeKey::Local(si, value.clone())
                            } else {
                                NodeKey::Global(value.clone())
                            };
                            let gk = g.id(k);
                            g.uf.union(n, gk);
                            let nm = if ls.power_local {
                                format!("{}{}", sheet.name_path, value)
                            } else {
                                value.clone()
                            };
                            g.names.push((n, 3, 0, nm));
                        } else if lp.hidden && lp.etype == "power_in" && !lp.name.is_empty() {
                            // Legacy invisible power pins join the global net of their name.
                            let gk = g.id(NodeKey::Global(lp.name.clone()));
                            g.uf.union(n, gk);
                            g.names.push((n, 3, 0, lp.name.clone()));
                        }
                        pins.push(PinRef {
                            comp: ci,
                            number: lp.number.clone(),
                            name: lp.name.clone(),
                            etype: lp.etype.clone(),
                            pos,
                            no_connect: false,
                        });
                        pin_nodes.push(n);
                    }
                }
                _ => {}
            }
        }
        // Points lying on a wire interior join that wire.
        for p in &points {
            for (a, b) in &wires {
                if on_segment(*p, *a, *b) {
                    let x = g.id(NodeKey::Pt(key(si, *p)));
                    let y = g.id(NodeKey::Pt(key(si, *a)));
                    g.uf.union(x, y);
                }
            }
        }
    }
    let nc: BTreeSet<Key> = nc_points.into_iter().collect();
    for (pi, p) in pins.iter_mut().enumerate() {
        let _ = pi;
        p.no_connect = nc.contains(&key(comps[p.comp].inst, p.pos));
    }

    // Group pins by root.
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (pi, &n) in pin_nodes.iter().enumerate() {
        let r = g.uf.find(n);
        groups.entry(r).or_default().push(pi);
    }
    let mut group_names: HashMap<usize, Vec<(u8, usize, String)>> = HashMap::new();
    let names = std::mem::take(&mut g.names);
    for (n, prio, depth, name) in names {
        let r = g.uf.find(n);
        group_names.entry(r).or_default().push((prio, depth, name));
    }
    let mut nets = Vec::new();
    let mut pin_net = vec![usize::MAX; pins.len()];
    for (root, mut members) in groups {
        let real: Vec<usize> = members
            .iter()
            .copied()
            .filter(|&p| !comps[pins[p].comp].power)
            .collect();
        let mut cands = group_names.remove(&root).unwrap_or_default();
        cands.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        cands.dedup_by(|a, b| a.2 == b.2);
        let name = match cands.first() {
            Some(c) => c.2.clone(),
            None => {
                let mut rp = real.clone();
                rp.sort_by(|&a, &b| {
                    natural_cmp(
                        &comps[pins[a].comp].reference,
                        &comps[pins[b].comp].reference,
                    )
                    .then_with(|| natural_cmp(&pins[a].number, &pins[b].number))
                });
                match rp.first() {
                    Some(&p) => format!(
                        "Net-({}-Pad{})",
                        comps[pins[p].comp].reference, pins[p].number
                    ),
                    None => continue,
                }
            }
        };
        members.sort_by(|&a, &b| {
            natural_cmp(
                &comps[pins[a].comp].reference,
                &comps[pins[b].comp].reference,
            )
            .then_with(|| natural_cmp(&pins[a].number, &pins[b].number))
        });
        let ni = nets.len();
        for &m in &members {
            pin_net[m] = ni;
        }
        nets.push(Net {
            name,
            pins: members,
            labels: cands.into_iter().map(|c| c.2).collect(),
        });
    }
    // Disambiguate duplicate auto names.
    let mut seen: HashMap<String, usize> = HashMap::new();
    for n in &mut nets {
        let c = seen.entry(n.name.clone()).or_default();
        *c += 1;
        if *c > 1 {
            n.name = format!("{}_{}", n.name, c);
        }
    }
    counts.insert("nets", nets.len());
    counts.insert("sheets", sheets.len());
    counts.insert("sheet_files", files.len());
    Ok(Design {
        files,
        sheets,
        comps,
        pins,
        nets,
        pin_net,
        counts,
        warnings,
    })
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn on_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> bool {
    let eps = 1e-4;
    if p.0 < a.0.min(b.0) - eps
        || p.0 > a.0.max(b.0) + eps
        || p.1 < a.1.min(b.1) - eps
        || p.1 > a.1.max(b.1) + eps
    {
        return false;
    }
    let cross = (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
    let len = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt().max(1e-9);
    (cross / len).abs() < eps
}

fn root_sheet_page(root: &SchFile, uuid_path: &str) -> Option<String> {
    root.root
        .get("sheet_instances")?
        .all("path")
        .find(|p| p.str_at(1) == Some(uuid_path))
        .and_then(|p| p.val("page"))
        .map(str::to_string)
}

/// Reference of a placed symbol in a given sheet instance: KiCad 7+ `(instances (project (path ...)))` first, then the
/// KiCad 6 root `symbol_instances`, else None (caller uses the Reference property).
fn instance_ref(
    _file: &SchFile,
    sym: &Node,
    root_uuid: &str,
    sheet: &SheetInst,
    root: &SchFile,
    uuid: &str,
) -> Option<String> {
    let want_full = format!("/{root_uuid}{}", sheet.uuid_path);
    if let Some(ins) = sym.get("instances") {
        let mut paths = ins.all("project").flat_map(|p| p.all("path"));
        if let Some(p) = paths.find(|p| {
            let s = p.str_at(1).unwrap_or("");
            s == want_full
                || (sheet.uuid_path.is_empty() && s == "/")
                || strip_first(s) == sheet.uuid_path
        }) {
            return p.val("reference").map(str::to_string);
        }
    }
    let key = format!("{}/{}", sheet.uuid_path, uuid);
    root.root
        .get("symbol_instances")
        .and_then(|si| si.all("path").find(|p| p.str_at(1) == Some(&key)))
        .and_then(|p| p.val("reference"))
        .map(str::to_string)
}

/// "/a/b/c" → "/b/c" (drop the root sheet UUID).
fn strip_first(s: &str) -> &str {
    let t = s.strip_prefix('/').unwrap_or(s);
    match t.find('/') {
        Some(i) => &t[i..],
        None => "",
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Derived views

impl Design {
    /// Non-power components merged by reference (units folded).
    fn components(&self) -> Vec<(&Comp, Vec<u32>)> {
        let mut by: BTreeMap<String, (usize, Vec<u32>)> = BTreeMap::new();
        for (i, c) in self.comps.iter().enumerate() {
            if c.power {
                continue;
            }
            let e = by.entry(c.reference.clone()).or_insert((i, Vec::new()));
            e.1.push(c.unit);
        }
        let mut v: Vec<(&Comp, Vec<u32>)> = by
            .into_values()
            .map(|(i, mut u)| {
                u.sort();
                (&self.comps[i], u)
            })
            .collect();
        v.sort_by(|a, b| natural_cmp(&a.0.reference, &b.0.reference));
        v
    }

    fn bom(&self) -> Vec<(Vec<String>, &Comp)> {
        let mut groups: BTreeMap<(String, String, bool), (Vec<String>, &Comp)> = BTreeMap::new();
        for (c, _) in self.components() {
            if !c.in_bom {
                continue;
            }
            let e = groups
                .entry((c.value.clone(), c.footprint.clone(), c.dnp))
                .or_insert((Vec::new(), c));
            e.0.push(c.reference.clone());
        }
        let mut v: Vec<(Vec<String>, &Comp)> = groups.into_values().collect();
        for g in &mut v {
            g.0.sort_by(|a, b| natural_cmp(a, b));
        }
        v.sort_by(|a, b| natural_cmp(&a.0[0], &b.0[0]));
        v
    }

    fn bom_rows(&self) -> Vec<Vec<String>> {
        self.bom()
            .into_iter()
            .map(|(refs, c)| {
                vec![
                    refs.join(","),
                    c.value.clone(),
                    c.datasheet.clone(),
                    c.footprint.clone(),
                    refs.len().to_string(),
                    if c.dnp { "DNP".into() } else { String::new() },
                ]
            })
            .collect()
    }

    fn sheet_name(&self, comp: &Comp) -> &str {
        &self.sheets[comp.inst].name_path
    }

    fn pin_row(&self, pi: usize) -> Vec<String> {
        let p = &self.pins[pi];
        let c = &self.comps[p.comp];
        let net = self
            .nets
            .get(self.pin_net[pi])
            .map(|n| n.name.clone())
            .unwrap_or_default();
        vec![
            net,
            c.reference.clone(),
            p.number.clone(),
            p.name.clone(),
            p.etype.clone(),
            self.sheet_name(c).to_string(),
        ]
    }

    /// Connectivity as `net name → set of "REF.PIN"` (power-symbol pins dropped).
    fn net_sets(&self) -> BTreeMap<String, BTreeSet<String>> {
        let mut m = BTreeMap::new();
        for n in &self.nets {
            let s: BTreeSet<String> = n
                .pins
                .iter()
                .filter(|&&p| !self.comps[self.pins[p].comp].power)
                .map(|&p| {
                    format!(
                        "{}.{}",
                        self.comps[self.pins[p].comp].reference, self.pins[p].number
                    )
                })
                .collect();
            if !s.is_empty() {
                m.insert(n.name.clone(), s);
            }
        }
        m
    }

    fn checks(&self) -> Value {
        // Unconnected pins: alone on their net, no label, no no-connect flag, not a no_connect pin type.
        let mut unconnected = Vec::new();
        let mut single_pin = Vec::new();
        let mut undriven = Vec::new();
        for n in &self.nets {
            let real: Vec<usize> = n
                .pins
                .iter()
                .copied()
                .filter(|&p| !self.comps[self.pins[p].comp].power)
                .collect();
            let has_power_sym = n.pins.len() > real.len();
            if real.len() == 1 && !has_power_sym {
                let p = &self.pins[real[0]];
                if !p.no_connect && p.etype != "no_connect" {
                    let c = &self.comps[p.comp];
                    if n.labels.is_empty() {
                        unconnected.push(json!({"ref": c.reference, "pin": p.number, "name": p.name, "type": p.etype, "sheet": self.sheet_name(c)}));
                    } else {
                        single_pin
                            .push(json!({"net": n.name, "ref": c.reference, "pin": p.number}));
                    }
                }
            }
            let drives = real
                .iter()
                .any(|&p| matches!(self.pins[p].etype.as_str(), "power_out"))
                || n.pins.iter().any(|&p| {
                    let c = &self.comps[self.pins[p].comp];
                    c.reference.starts_with("#FLG") || c.value == "PWR_FLAG"
                });
            let power_in: Vec<String> = real
                .iter()
                .filter(|&&p| self.pins[p].etype == "power_in")
                .map(|&p| {
                    format!(
                        "{}.{}",
                        self.comps[self.pins[p].comp].reference, self.pins[p].number
                    )
                })
                .collect();
            if !power_in.is_empty() && !drives {
                undriven.push(json!({"net": n.name, "power_in_pins": power_in}));
            }
        }
        // Duplicate references: same ref + unit placed twice.
        let mut seen: HashMap<(String, u32), usize> = HashMap::new();
        for c in self.comps.iter().filter(|c| !c.power) {
            *seen.entry((c.reference.clone(), c.unit)).or_default() += 1;
        }
        let mut dups: Vec<String> = seen
            .iter()
            .filter(|(_, &n)| n > 1)
            .map(|((r, u), n)| format!("{r} (unit {u}) x{n}"))
            .collect();
        dups.sort();
        let comps = self.components();
        let mut unannotated: Vec<String> = comps
            .iter()
            .filter(|(c, _)| c.reference.ends_with('?'))
            .map(|(c, _)| c.reference.clone())
            .collect();
        unannotated.dedup();
        let missing_fp: Vec<String> = comps
            .iter()
            .filter(|(c, _)| c.on_board && c.footprint.trim().is_empty())
            .map(|(c, _)| c.reference.clone())
            .collect();
        json!({
            "unconnected_pins": unconnected,
            "single_pin_labeled_nets": single_pin,
            "power_input_not_driven": undriven,
            "duplicate_references": dups,
            "unannotated": unannotated,
            "missing_footprint": missing_fp,
            "note": "Quick checks from connectivity; buses and bus entries are not expanded.",
        })
    }

    fn hierarchy(&self, i: usize) -> Value {
        let s = &self.sheets[i];
        let symbols = self
            .comps
            .iter()
            .filter(|c| c.inst == i && !c.power)
            .count();
        let children: Vec<Value> = (0..self.sheets.len())
            .filter(|&c| self.sheets[c].parent == Some(i))
            .map(|c| self.hierarchy(c))
            .collect();
        let mut v = json!({"name": s.name, "path": s.name_path, "file": self.files[s.file].name(), "page": s.page, "symbols": symbols});
        if !children.is_empty() {
            v["children"] = Value::Array(children);
        }
        v
    }

    fn component_json(&self, c: &Comp, units: &[u32]) -> Value {
        json!({
            "ref": c.reference, "value": c.value, "footprint": c.footprint, "lib_id": c.lib_id,
            "units": units, "sheet": self.sheet_name(c), "dnp": c.dnp, "in_bom": c.in_bom, "on_board": c.on_board,
            "fields": c.fields.iter().filter(|(k, _)| !matches!(k.as_str(), "Reference" | "Value" | "Footprint")).map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect::<serde_json::Map<_, _>>(),
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Rendering

impl Design {
    /// Instance references of the placed symbols in sheet instance `si` (symbol UUID → reference).
    fn instance_refs(&self, si: usize) -> HashMap<String, String> {
        self.comps
            .iter()
            .filter(|c| c.inst == si)
            .map(|c| (c.uuid.clone(), c.reference.clone()))
            .collect()
    }

    fn page_of(&self, si: usize) -> String {
        let p = &self.sheets[si].page;
        if p.is_empty() {
            (si + 1).to_string()
        } else {
            p.clone()
        }
    }

    fn scene(&self, si: usize, page_frame: bool) -> render::Scene {
        let s = &self.sheets[si];
        let file = &self.files[s.file];
        let opts = render::Opts {
            page_frame,
            sheet_path: s.name_path.clone(),
            file_name: file.name(),
            page: self.page_of(si),
            pages: self.sheets.len(),
        };
        render::scene(&file.root, &self.instance_refs(si), &opts)
    }

    /// Sheet instance chosen by `sel`: a path ("/amp/"), sheet name, page number or file name; None = root.
    fn pick_sheet(&self, sel: Option<&str>) -> Result<usize, FmtError> {
        let Some(sel) = sel else { return Ok(0) };
        let t = sel.trim_matches('/');
        self.sheets
            .iter()
            .position(|s| {
                s.name_path.trim_matches('/') == t
                    || s.name == sel
                    || s.page == sel
                    || self.files[s.file].name() == sel
            })
            .ok_or_else(|| {
                FmtError::Args(format!("no sheet {sel:?}; sheets: {}", self.sheet_list()))
            })
    }

    fn sheet_list(&self) -> String {
        self.sheets
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{} (page {})", s.name_path, self.page_of(i)))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

type Pt = (i64, i64);

fn pt(p: (f64, f64)) -> Pt {
    ((p.0 * 1000.0).round() as i64, (p.1 * 1000.0).round() as i64)
}

fn unpt(p: Pt) -> (f64, f64) {
    (p.0 as f64 / 1000.0, p.1 as f64 / 1000.0)
}

fn fmt_pt(p: Pt) -> String {
    let q = unpt(p);
    format!("{},{}", crate::f(q.0), crate::f(q.1))
}

/// Comparable connectivity-drawing items of one sheet.
#[derive(Default)]
struct SheetItems {
    wires: BTreeSet<(Pt, Pt)>,
    buses: BTreeSet<(Pt, Pt)>,
    junctions: BTreeSet<Pt>,
    no_connects: BTreeSet<Pt>,
    /// (kind, text, anchor).
    labels: BTreeSet<(String, String, Pt)>,
    texts: BTreeSet<(String, Pt)>,
    /// Shown reference → (x, y, rotation, mirror, body box).
    symbols: BTreeMap<String, (f64, f64, f64, String, BBox)>,
}

fn sheet_items(root: &Node, sc: &render::Scene) -> SheetItems {
    let mut it = SheetItems::default();
    let segs = |n: &Node, out: &mut BTreeSet<(Pt, Pt)>| {
        let pts: Vec<Pt> = n
            .get("pts")
            .map(|p| {
                p.all("xy")
                    .filter_map(|xy| Some(pt((xy.f64_at(1)?, xy.f64_at(2)?))))
                    .collect()
            })
            .unwrap_or_default();
        for w in pts.windows(2) {
            out.insert(if w[0] <= w[1] {
                (w[0], w[1])
            } else {
                (w[1], w[0])
            });
        }
    };
    for n in root.items() {
        let at = n.at().map(|(x, y, _)| pt((x, y)));
        match n.head() {
            Some("wire") => segs(n, &mut it.wires),
            Some("bus") => segs(n, &mut it.buses),
            Some("junction") => it.junctions.extend(at),
            Some("no_connect") => it.no_connects.extend(at),
            Some(k @ ("label" | "global_label" | "hierarchical_label" | "directive_label")) => {
                if let Some(a) = at {
                    it.labels
                        .insert((k.to_string(), n.str_at(1).unwrap_or("").to_string(), a));
                }
            }
            Some("text") => {
                if let Some(a) = at {
                    it.texts.insert((n.str_at(1).unwrap_or("").to_string(), a));
                }
            }
            _ => {}
        }
    }
    for d in &sc.symbols {
        it.symbols.insert(
            d.reference.clone(),
            (d.at.0, d.at.1, d.at.2, d.mirror.clone(), d.bbox),
        );
    }
    it
}

fn pt_box(p: Pt, r: f64) -> BBox {
    let q = unpt(p);
    BBox {
        min: (q.0 - r, q.1 - r),
        max: (q.0 + r, q.1 + r),
    }
}

/// Placement/drawing changes between two renders of the same sheet. Pushes CSV rows and diff marks.
struct VisualDiff {
    summary: Value,
    marks_a: Vec<Mark>,
    marks_b: Vec<Mark>,
    changes: usize,
}

fn sheet_visual_diff(
    sheet: &str,
    a: &SheetItems,
    b: &SheetItems,
    comp_changed: &BTreeSet<String>,
    sa: &render::Scene,
    sb: &render::Scene,
    rows: &mut Vec<Vec<String>>,
) -> VisualDiff {
    let mut marks_a = Vec::new();
    let mut marks_b = Vec::new();
    let mut changes = 0;
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut moved = Vec::new();
    for (r, (x, y, rot, mir, bb)) in &b.symbols {
        match a.symbols.get(r) {
            None => {
                added.push(r.clone());
                marks_b.push(Mark {
                    shape: MarkShape::Box(*bb),
                    color: render::ADDED,
                    label: format!("+{r}"),
                });
                rows.push(vec![
                    "symbol_added".into(),
                    r.clone(),
                    sheet.into(),
                    String::new(),
                    format!("{},{} {}°", crate::f(*x), crate::f(*y), crate::f(*rot)),
                ]);
            }
            Some((x0, y0, rot0, mir0, bb0)) => {
                let mv = (x - x0).abs() > 1e-4 || (y - y0).abs() > 1e-4;
                let rt = (rot - rot0).abs() > 1e-4;
                let mr = mir != mir0;
                if mv || rt || mr {
                    let mut kinds = Vec::new();
                    if mv {
                        kinds.push("moved");
                    }
                    if rt {
                        kinds.push("rotated");
                    }
                    if mr {
                        kinds.push("mirrored");
                    }
                    moved.push(json!({"ref": r, "change": kinds, "from": {"x": r4(*x0), "y": r4(*y0), "rotation": rot0, "mirror": mir0}, "to": {"x": r4(*x), "y": r4(*y), "rotation": rot, "mirror": mir}}));
                    rows.push(vec![
                        format!("symbol_{}", kinds.join("_")),
                        r.clone(),
                        sheet.into(),
                        format!(
                            "{},{} {}° {mir0}",
                            crate::f(*x0),
                            crate::f(*y0),
                            crate::f(*rot0)
                        ),
                        format!(
                            "{},{} {}° {mir}",
                            crate::f(*x),
                            crate::f(*y),
                            crate::f(*rot)
                        ),
                    ]);
                    marks_a.push(Mark {
                        shape: MarkShape::Box(*bb0),
                        color: render::CHANGED,
                        label: format!("{r} {}", kinds.join("+")),
                    });
                    marks_b.push(Mark {
                        shape: MarkShape::Box(*bb),
                        color: render::CHANGED,
                        label: format!("{r} {}", kinds.join("+")),
                    });
                }
            }
        }
    }
    for (r, (x, y, rot, _, bb)) in &a.symbols {
        if !b.symbols.contains_key(r) {
            removed.push(r.clone());
            marks_a.push(Mark {
                shape: MarkShape::Box(*bb),
                color: render::REMOVED,
                label: format!("-{r}"),
            });
            rows.push(vec![
                "symbol_removed".into(),
                r.clone(),
                sheet.into(),
                format!("{},{} {}°", crate::f(*x), crate::f(*y), crate::f(*rot)),
                String::new(),
            ]);
        }
    }
    changes += added.len() + removed.len() + moved.len();
    // Field/value changes (from the component diff) on symbols that did not move: highlight them too.
    let moved_refs: BTreeSet<String> = moved
        .iter()
        .filter_map(|m| m["ref"].as_str().map(str::to_string))
        .collect();
    let mut field_changed = Vec::new();
    for (side, marks) in [(sa, &mut marks_a), (sb, &mut marks_b)] {
        for d in &side.symbols {
            if comp_changed.contains(&d.ref_base) && !moved_refs.contains(&d.reference) {
                marks.push(Mark {
                    shape: MarkShape::Box(d.bbox),
                    color: render::CHANGED,
                    label: d.reference.clone(),
                });
                if std::ptr::eq(side, sb) {
                    field_changed.push(d.reference.clone());
                }
            }
        }
    }
    changes += field_changed.len();
    let mut segs = |name: &str,
                    sa: &BTreeSet<(Pt, Pt)>,
                    sb: &BTreeSet<(Pt, Pt)>,
                    marks_a: &mut Vec<Mark>,
                    marks_b: &mut Vec<Mark>| {
        let add: Vec<&(Pt, Pt)> = sb.difference(sa).collect();
        let del: Vec<&(Pt, Pt)> = sa.difference(sb).collect();
        for s in &add {
            marks_b.push(Mark {
                shape: MarkShape::Seg(unpt(s.0), unpt(s.1)),
                color: render::ADDED,
                label: String::new(),
            });
            rows.push(vec![
                format!("{name}_added"),
                String::new(),
                sheet.into(),
                String::new(),
                format!("{} - {}", fmt_pt(s.0), fmt_pt(s.1)),
            ]);
        }
        for s in &del {
            marks_a.push(Mark {
                shape: MarkShape::Seg(unpt(s.0), unpt(s.1)),
                color: render::REMOVED,
                label: String::new(),
            });
            rows.push(vec![
                format!("{name}_removed"),
                String::new(),
                sheet.into(),
                format!("{} - {}", fmt_pt(s.0), fmt_pt(s.1)),
                String::new(),
            ]);
        }
        json!({"added": add.len(), "removed": del.len()})
    };
    let wires = segs("wire", &a.wires, &b.wires, &mut marks_a, &mut marks_b);
    let buses = segs("bus", &a.buses, &b.buses, &mut marks_a, &mut marks_b);
    let mut points = |name: &str,
                      sa: &BTreeSet<Pt>,
                      sb: &BTreeSet<Pt>,
                      marks_a: &mut Vec<Mark>,
                      marks_b: &mut Vec<Mark>| {
        let add: Vec<Pt> = sb.difference(sa).copied().collect();
        let del: Vec<Pt> = sa.difference(sb).copied().collect();
        for p in &add {
            marks_b.push(Mark {
                shape: MarkShape::Box(pt_box(*p, 1.0)),
                color: render::ADDED,
                label: String::new(),
            });
            rows.push(vec![
                format!("{name}_added"),
                String::new(),
                sheet.into(),
                String::new(),
                fmt_pt(*p),
            ]);
        }
        for p in &del {
            marks_a.push(Mark {
                shape: MarkShape::Box(pt_box(*p, 1.0)),
                color: render::REMOVED,
                label: String::new(),
            });
            rows.push(vec![
                format!("{name}_removed"),
                String::new(),
                sheet.into(),
                fmt_pt(*p),
                String::new(),
            ]);
        }
        json!({"added": add.iter().map(|p| [unpt(*p).0, unpt(*p).1]).collect::<Vec<_>>(), "removed": del.iter().map(|p| [unpt(*p).0, unpt(*p).1]).collect::<Vec<_>>()})
    };
    let junctions = points(
        "junction",
        &a.junctions,
        &b.junctions,
        &mut marks_a,
        &mut marks_b,
    );
    let no_connects = points(
        "no_connect",
        &a.no_connects,
        &b.no_connects,
        &mut marks_a,
        &mut marks_b,
    );
    let mut labels = |sa: &BTreeSet<(String, String, Pt)>,
                      sb: &BTreeSet<(String, String, Pt)>,
                      marks_a: &mut Vec<Mark>,
                      marks_b: &mut Vec<Mark>| {
        let add: Vec<&(String, String, Pt)> = sb.difference(sa).collect();
        let del: Vec<&(String, String, Pt)> = sa.difference(sb).collect();
        for (k, t, p) in &add {
            marks_b.push(Mark {
                shape: MarkShape::Box(pt_box(*p, 1.5)),
                color: render::ADDED,
                label: format!("+{t}"),
            });
            rows.push(vec![
                format!("{k}_added"),
                t.clone(),
                sheet.into(),
                String::new(),
                fmt_pt(*p),
            ]);
        }
        for (k, t, p) in &del {
            marks_a.push(Mark {
                shape: MarkShape::Box(pt_box(*p, 1.5)),
                color: render::REMOVED,
                label: format!("-{t}"),
            });
            rows.push(vec![
                format!("{k}_removed"),
                t.clone(),
                sheet.into(),
                fmt_pt(*p),
                String::new(),
            ]);
        }
        let j = |v: &Vec<&(String, String, Pt)>| {
            v.iter()
                .map(|(k, t, p)| json!({"kind": k, "text": t, "at": [unpt(*p).0, unpt(*p).1]}))
                .collect::<Vec<_>>()
        };
        json!({"added": j(&add), "removed": j(&del)})
    };
    let label_diff = labels(&a.labels, &b.labels, &mut marks_a, &mut marks_b);
    let text_add = b.texts.difference(&a.texts).count();
    let text_del = a.texts.difference(&b.texts).count();
    let count = |v: &Value, k: &str| {
        v[k].as_u64()
            .map(|n| n as usize)
            .unwrap_or_else(|| v[k].as_array().map_or(0, Vec::len))
    };
    for v in [&wires, &buses, &junctions, &no_connects, &label_diff] {
        changes += count(v, "added") + count(v, "removed");
    }
    changes += text_add + text_del;
    let summary = json!({
        "sheet": sheet,
        "changes": changes,
        "symbols": {"added": added, "removed": removed, "moved": moved, "fields_changed": field_changed},
        "wires": wires, "buses": buses, "junctions": junctions, "no_connects": no_connects, "labels": label_diff,
        "texts": {"added": text_add, "removed": text_del},
    });
    VisualDiff {
        summary,
        marks_a,
        marks_b,
        changes,
    }
}

/// Visual diff over all sheet instances matched by path; renders the chosen sheet (or the first changed one) as a
/// before/after pair on one shared extent.
#[allow(clippy::too_many_arguments)]
fn visual_diff(
    ctx: &Ctx,
    da: &Design,
    db: &Design,
    a: &Path,
    b: &Path,
    args: &Value,
    comp_changed: &BTreeSet<String>,
    rows: &mut Vec<Vec<String>>,
) -> Result<(Value, Vec<Output>, usize), FmtError> {
    let mut per_sheet = Vec::new();
    let mut total = 0;
    let mut first_changed: Option<(usize, usize)> = None;
    let mut results: Vec<(usize, usize, render::Scene, render::Scene, VisualDiff)> = Vec::new();
    for (ia, s) in da.sheets.iter().enumerate() {
        ctx.check_deadline()?;
        let Some(ib) = db.sheets.iter().position(|t| t.name_path == s.name_path) else {
            continue;
        };
        let sa = da.scene(ia, true);
        let sb = db.scene(ib, true);
        let ita = sheet_items(&da.files[s.file].root, &sa);
        let itb = sheet_items(&db.files[db.sheets[ib].file].root, &sb);
        let vd = sheet_visual_diff(&s.name_path, &ita, &itb, comp_changed, &sa, &sb, rows);
        total += vd.changes;
        if vd.changes > 0 {
            per_sheet.push(vd.summary.clone());
            first_changed.get_or_insert((ia, ib));
        }
        results.push((ia, ib, sa, sb, vd));
    }
    let sheets_removed: Vec<&str> = da
        .sheets
        .iter()
        .filter(|s| !db.sheets.iter().any(|t| t.name_path == s.name_path))
        .map(|s| s.name_path.as_str())
        .collect();
    let sheets_added: Vec<&str> = db
        .sheets
        .iter()
        .filter(|s| !da.sheets.iter().any(|t| t.name_path == s.name_path))
        .map(|s| s.name_path.as_str())
        .collect();
    total += sheets_removed.len() + sheets_added.len();
    let (ia, ib) = match arg_str(args, "sheet") {
        Some(sel) => {
            let ia = da.pick_sheet(Some(sel))?;
            let ib = db
                .sheets
                .iter()
                .position(|t| t.name_path == da.sheets[ia].name_path)
                .unwrap_or(db.pick_sheet(Some(sel)).unwrap_or(0));
            (ia, ib)
        }
        None => first_changed.unwrap_or((0, 0)),
    };
    let width = arg_u32(args, "width", 1600);
    let mut outputs = Vec::new();
    let (sa, sb, ma, mb) = match results.iter_mut().position(|r| r.0 == ia && r.1 == ib) {
        Some(i) => {
            let r = results.swap_remove(i);
            (r.2, r.3, r.4.marks_a, r.4.marks_b)
        }
        None => (
            da.scene(ia, true),
            db.scene(ib, true),
            Vec::new(),
            Vec::new(),
        ),
    };
    let mut frame = render::view_box(&sa, true);
    frame.union(&render::view_box(&sb, true));
    let svg_a = render::svg(&sa, frame, true, &ma);
    let svg_b = render::svg(&sb, frame, true, &mb);
    outputs.extend(write_svg_png(
        ctx,
        &format!("{}-before", file_stem(a)),
        &svg_a,
        width,
        Some("before"),
    )?);
    outputs.extend(write_svg_png(
        ctx,
        &format!("{}-after", file_stem(b)),
        &svg_b,
        width,
        Some("after"),
    )?);
    let summary = json!({
        "rendered_sheet": da.sheets[ia].name_path,
        "changes": total,
        "sheets_added": sheets_added,
        "sheets_removed": sheets_removed,
        "per_sheet": per_sheet,
        "highlights": "before: removed (red), changed/moved (orange); after: added (green), changed/moved (orange)",
    });
    Ok((summary, outputs, total))
}

// ---------------------------------------------------------------------------------------------------------------
// Ops

impl formats::Format for KicadSchFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        let s = String::from_utf8_lossy(&head[..head.len().min(256)]);
        if s.trim_start().starts_with("(kicad_sch") {
            100
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => json!({"type": "object", "properties": {
                "hierarchy": {"type": "boolean", "default": true, "description": "Load sub-sheets (Sheetfile paths relative to this file) and analyse the whole design. false = this file only."}
            }}),
            Op::Query => json!({"type": "object", "properties": {
                "kind": {"type": "string", "enum": ["components", "net", "component_nets", "nets"], "default": "components",
                         "description": "components: placed parts matching the filters; net: the pins on net(s) named `net`; component_nets: each pin of `ref` and its net; nets: net list with pin counts"},
                "ref": {"type": "string", "description": "Reference designator filter (e.g. \"U1\"; with exact=false a substring/prefix like \"R\")"},
                "value": {"type": "string", "description": "Value filter (e.g. \"10k\")"},
                "footprint": {"type": "string", "description": "Footprint filter (e.g. \"Resistor_SMD:R_0603\")"},
                "lib_id": {"type": "string", "description": "Library symbol filter (e.g. \"Device:R\")"},
                "field": {"type": "object", "properties": {"name": {"type": "string"}, "value": {"type": "string"}}, "required": ["name"],
                          "description": "Custom field filter, e.g. {\"name\":\"MPN\",\"value\":\"LM358\"}; omit value to require the field to exist"},
                "net": {"type": "string", "description": "Net name for kind=net/nets (e.g. \"GND\" or \"/amp/OUT\")"},
                "exact": {"type": "boolean", "default": false, "description": "Exact (case-sensitive) match instead of case-insensitive substring"},
                "csv": {"type": "boolean", "default": false, "description": "Always write the rows to a CSV output (written anyway above 50 rows)"}
            }}),
            Op::Render => json!({"type": "object", "properties": {
                "sheet": {"type": "string", "description": "Sheet instance to draw: path (\"/\" root, \"/amp/\"), sheet name, page number or sheet file name. Default: root sheet. Errors list the available sheets."},
                "all_sheets": {"type": "boolean", "default": false, "description": "Render every sheet instance of the hierarchy (one PNG + SVG each, role \"page-<n>\")"},
                "frame": {"type": "string", "enum": ["page", "content"], "default": "page", "description": "page = whole paper with border and title block (like KiCad's plot); content = crop to the drawn items without the frame (bigger text for small circuits)"},
                "width": {"type": "integer", "minimum": 64, "maximum": 8192, "default": 1600, "description": "PNG width in pixels"},
                "hierarchy": {"type": "boolean", "default": true, "description": "Load sub-sheets, so sub-sheet instances can be picked and references are resolved per instance"}
            }, "description": "Draws symbols from the embedded lib_symbols (graphics, pins with names/numbers, fields) under each placement's rotation/mirror, wires, buses, junctions, no-connects, local/global/hierarchical labels, sheet boxes with pins, notes and the title block, in KiCad's default colours. Writes PNG + SVG."}),
            Op::Convert => json!({"type": "object", "properties": {
                "table": {"type": "string", "enum": ["bom", "netlist", "components"], "default": "bom",
                          "description": "For to=csv: bom = KiCad-style grouped BOM (Reference,Value,Datasheet,Footprint,Qty,DNP); netlist = one row per pin (Net,Ref,Pin,PinName,PinType,Sheet); components = one row per part with all fields"},
                "sheet": {"type": "string", "description": "For to=svg/png: sheet instance to draw (see render)"},
                "all_sheets": {"type": "boolean", "default": false, "description": "For to=svg/png: every sheet instance"},
                "frame": {"type": "string", "enum": ["page", "content"], "default": "page", "description": "For to=svg/png: see render"},
                "width": {"type": "integer", "default": 1600, "description": "For to=png: width in pixels"}
            }, "description": "to=svg/png = schematic drawing (same as render), csv (see table), net = KiCad s-expression netlist (export version E) for Pcbnew import, json = full design (components, nets, BOM, hierarchy)"}),
            Op::Diff => json!({"type": "object", "properties": {
                "hierarchy": {"type": "boolean", "default": true, "description": "Compare whole designs including sub-sheets"},
                "sheet": {"type": "string", "description": "Sheet instance to draw as the before/after pair (path, name, page or file). Default: the first sheet with drawing changes, else the root."},
                "width": {"type": "integer", "minimum": 64, "maximum": 8192, "default": 1600, "description": "Width of the before/after PNGs"}
            }, "description": "Compares components by reference (added/removed, value/footprint/lib/field changes), net connectivity (pins joining or leaving each net, renamed nets) and the drawing per sheet (symbols added/removed/moved/rotated/mirrored, wires, buses, junctions, no-connects, labels). Writes before/after PNGs on one shared page extent with the changes highlighted, plus a CSV of every change."}),
            Op::Edit => json!({"type": "object", "required": ["ref"], "properties": {
                "ref": {"type": "string", "description": "Reference designator to edit (every unit of a multi-unit part is changed)"},
                "value": {"type": "string", "description": "New Value"},
                "footprint": {"type": "string", "description": "New Footprint (lib:name)"},
                "fields": {"type": "object", "additionalProperties": {"type": ["string", "null"]},
                           "description": "Fields to set, e.g. {\"MPN\":\"RC0603FR-0710KL\",\"Datasheet\":\"...\"}; a missing field is added (hidden); null removes it"},
                "dnp": {"type": "boolean", "description": "Set Do-Not-Populate"},
                "out": {"type": "string", "description": "Output path (default <stem>.edited.kicad_sch next to the input)"},
                "in_place": {"type": "boolean", "default": false, "description": "Overwrite the input"}
            }, "description": "Splices the original text, so the rest of the file stays byte-identical; the result is re-parsed to verify."}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let d = load_scoped(ctx, path, args)?;
        let root = &d.files[0].root;
        let mut truncated = false;
        let bom_rows = d.bom_rows();
        let bom: Vec<Value> = bom_rows
            .iter()
            .take(ctx.max_rows)
            .map(|r| json!({"refs": r[0], "value": r[1], "footprint": r[3], "qty": r[4].parse::<u64>().unwrap_or(0), "dnp": !r[5].is_empty()}))
            .collect();
        truncated |= bom_rows.len() > ctx.max_rows;
        let mut nets: Vec<&Net> = d.nets.iter().collect();
        nets.sort_by(|a, b| {
            b.pins
                .len()
                .cmp(&a.pins.len())
                .then_with(|| a.name.cmp(&b.name))
        });
        let net_list: Vec<Value> = nets.iter().take(ctx.max_rows).map(|n| json!({"name": n.name, "pins": n.pins.iter().filter(|&&p| !d.comps[d.pins[p].comp].power).count()})).collect();
        truncated |= nets.len() > ctx.max_rows;
        let mut power_nets: BTreeSet<String> = BTreeSet::new();
        for c in d
            .comps
            .iter()
            .filter(|c| c.power && !c.reference.starts_with("#FLG") && c.value != "PWR_FLAG")
        {
            power_nets.insert(c.value.clone());
        }
        let power_flags = d
            .comps
            .iter()
            .filter(|c| c.power && (c.reference.starts_with("#FLG") || c.value == "PWR_FLAG"))
            .count();
        let comps = d.components();
        let title: serde_json::Map<String, Value> = root
            .get("title_block")
            .map(|tb| {
                tb.items()
                    .iter()
                    .skip(1)
                    .filter_map(|n| {
                        let k = n.head()?;
                        let v = if k == "comment" {
                            n.str_at(2)
                        } else {
                            n.str_at(1)
                        }?;
                        let k = if k == "comment" {
                            format!("comment_{}", n.str_at(1).unwrap_or(""))
                        } else {
                            k.to_string()
                        };
                        Some((k, Value::String(v.to_string())))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut counts = json!(d.counts);
        counts["components"] = json!(comps.len());
        counts["power_flags"] = json!(power_flags);
        counts["dnp"] = json!(comps.iter().filter(|(c, _)| c.dnp).count());
        let summary = json!({
            "format": "kicad_sch",
            "file": d.files[0].name(),
            "version": root.val("version"),
            "generator": root.val("generator"),
            "generator_version": root.val("generator_version"),
            "paper": root.val("paper"),
            "title_block": title,
            "units": "mm",
            "hierarchy": d.hierarchy(0),
            "counts": counts,
            "bom": bom,
            "power_nets": power_nets,
            "nets": net_list,
            "checks": d.checks(),
            "warnings": d.warnings,
        });
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let d = load_design(path, ctx)?;
        let exact = arg_bool(args, "exact", false);
        let m = |hay: &str, needle: Option<&str>| match needle {
            None => true,
            Some(n) if exact => hay == n,
            Some(n) => hay.to_lowercase().contains(&n.to_lowercase()),
        };
        let kind = arg_str(args, "kind").unwrap_or("components");
        let (headers, rows): (Vec<&str>, Vec<Vec<String>>) = match kind {
            "components" => {
                let field = args.get("field");
                let fname = field.and_then(|f| f.get("name")).and_then(Value::as_str);
                let fval = field.and_then(|f| f.get("value")).and_then(Value::as_str);
                let rows = d
                    .components()
                    .into_iter()
                    .filter(|(c, _)| {
                        m(&c.reference, arg_str(args, "ref"))
                            && m(&c.value, arg_str(args, "value"))
                            && m(&c.footprint, arg_str(args, "footprint"))
                            && m(&c.lib_id, arg_str(args, "lib_id"))
                            && fname
                                .is_none_or(|fname| c.fields.get(fname).is_some_and(|v| m(v, fval)))
                    })
                    .map(|(c, units)| {
                        let extra: serde_json::Map<String, Value> = c
                            .fields
                            .iter()
                            .filter(|(k, _)| {
                                !matches!(
                                    k.as_str(),
                                    "Reference" | "Value" | "Footprint" | "Datasheet"
                                )
                            })
                            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                            .collect();
                        vec![
                            c.reference.clone(),
                            c.value.clone(),
                            c.footprint.clone(),
                            c.lib_id.clone(),
                            units
                                .iter()
                                .map(u32::to_string)
                                .collect::<Vec<_>>()
                                .join(","),
                            d.sheet_name(c).to_string(),
                            c.dnp.to_string(),
                            c.in_bom.to_string(),
                            c.datasheet.clone(),
                            Value::Object(extra).to_string(),
                        ]
                    })
                    .collect();
                (
                    vec![
                        "ref",
                        "value",
                        "footprint",
                        "lib_id",
                        "units",
                        "sheet",
                        "dnp",
                        "in_bom",
                        "datasheet",
                        "fields",
                    ],
                    rows,
                )
            }
            "net" => {
                let net = arg_str(args, "net")
                    .ok_or_else(|| FmtError::Args("kind=net needs `net`".into()))?;
                let mut rows = Vec::new();
                for n in d.nets.iter().filter(|n| m(&n.name, Some(net))) {
                    for &p in &n.pins {
                        if !d.comps[d.pins[p].comp].power {
                            rows.push(d.pin_row(p));
                        }
                    }
                }
                (
                    vec!["net", "ref", "pin", "pin_name", "pin_type", "sheet"],
                    rows,
                )
            }
            "component_nets" => {
                let r = arg_str(args, "ref")
                    .ok_or_else(|| FmtError::Args("kind=component_nets needs `ref`".into()))?;
                let mut idx: Vec<usize> = (0..d.pins.len())
                    .filter(|&p| {
                        let c = &d.comps[d.pins[p].comp];
                        !c.power && m(&c.reference, Some(r))
                    })
                    .collect();
                idx.sort_by(|&a, &b| {
                    natural_cmp(
                        &d.comps[d.pins[a].comp].reference,
                        &d.comps[d.pins[b].comp].reference,
                    )
                    .then_with(|| natural_cmp(&d.pins[a].number, &d.pins[b].number))
                });
                (
                    vec!["net", "ref", "pin", "pin_name", "pin_type", "sheet"],
                    idx.into_iter().map(|p| d.pin_row(p)).collect(),
                )
            }
            "nets" => {
                let rows = d
                    .nets
                    .iter()
                    .filter(|n| m(&n.name, arg_str(args, "net")))
                    .map(|n| {
                        let pins: Vec<String> = n
                            .pins
                            .iter()
                            .filter(|&&p| !d.comps[d.pins[p].comp].power)
                            .map(|&p| {
                                format!(
                                    "{}.{}",
                                    d.comps[d.pins[p].comp].reference, d.pins[p].number
                                )
                            })
                            .collect();
                        vec![n.name.clone(), pins.len().to_string(), pins.join(" ")]
                    })
                    .collect();
                (vec!["net", "pin_count", "pins"], rows)
            }
            k => {
                return Err(FmtError::Args(format!(
                    "unknown kind {k:?}; use components, net, component_nets or nets"
                )))
            }
        };
        let (out_rows, truncated) = rows_json(ctx, &headers, &rows);
        let mut outputs = Vec::new();
        if rows.len() > 50 || arg_bool(args, "csv", false) {
            outputs.push(write_csv(
                ctx,
                &format!("{}-{kind}", file_stem(path)),
                &headers,
                &rows,
            )?);
        }
        Ok(OpResult {
            summary: json!({"kind": kind, "count": rows.len(), "rows": out_rows}),
            outputs,
            truncated,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let d = load_scoped(ctx, path, args)?;
        let width = arg_u32(args, "width", 1600);
        let frame_mode = arg_str(args, "frame").unwrap_or("page");
        if !matches!(frame_mode, "page" | "content") {
            return Err(FmtError::Args(format!(
                "frame {frame_mode:?}: use page or content"
            )));
        }
        let page_frame = frame_mode == "page";
        let all = arg_bool(args, "all_sheets", false);
        let targets: Vec<usize> = if all {
            (0..d.sheets.len()).collect()
        } else {
            vec![d.pick_sheet(arg_str(args, "sheet"))?]
        };
        let stem = file_stem(path);
        let mut outputs = Vec::new();
        let mut sheets = Vec::new();
        for si in targets {
            ctx.check_deadline()?;
            let sc = d.scene(si, page_frame);
            let vb = render::view_box(&sc, page_frame);
            let svg = render::svg(&sc, vb, page_frame, &[]);
            let s = &d.sheets[si];
            let name = if si == 0 {
                stem.clone()
            } else {
                format!("{stem}-{}", s.name_path.trim_matches('/').replace('/', "_"))
            };
            let role = all.then(|| format!("page-{}", d.page_of(si)));
            outputs.extend(write_svg_png(ctx, &name, &svg, width, role.as_deref())?);
            let c = sc.content;
            sheets.push(json!({
                "sheet": s.name_path, "page": d.page_of(si), "file": d.files[s.file].name(),
                "paper": d.files[s.file].root.val("paper"), "page_mm": [sc.page.0, sc.page.1],
                "content_mm": if c.valid() { json!([r4(c.min.0), r4(c.min.1), r4(c.max.0), r4(c.max.1)]) } else { Value::Null },
                "symbols_drawn": sc.symbols.len(),
            }));
        }
        let mut summary = json!({"frame": frame_mode, "width_px": width, "rendered": sheets});
        if !all && d.sheets.len() > 1 {
            summary["other_sheets"] = json!(d.sheet_list());
        }
        Ok(OpResult {
            summary,
            outputs,
            truncated: false,
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        if matches!(to, "svg" | "png") {
            let r = self.render(ctx, path, args)?;
            let outputs = r
                .outputs
                .into_iter()
                .filter(|o| o.path.extension().and_then(|e| e.to_str()) == Some(to))
                .collect();
            return Ok(OpResult {
                summary: r.summary,
                outputs,
                truncated: false,
            });
        }
        let d = load_design(path, ctx)?;
        let stem = file_stem(path);
        match to {
            "csv" => {
                let table = arg_str(args, "table").unwrap_or("bom");
                let (headers, rows): (Vec<&str>, Vec<Vec<String>>) = match table {
                    "bom" => (
                        vec!["Reference", "Value", "Datasheet", "Footprint", "Qty", "DNP"],
                        d.bom_rows(),
                    ),
                    "netlist" => {
                        let mut rows = Vec::new();
                        for n in &d.nets {
                            for &p in &n.pins {
                                if !d.comps[d.pins[p].comp].power {
                                    rows.push(d.pin_row(p));
                                }
                            }
                        }
                        (
                            vec!["Net", "Ref", "Pin", "PinName", "PinType", "Sheet"],
                            rows,
                        )
                    }
                    "components" => {
                        let comps = d.components();
                        let mut keys: BTreeSet<String> = BTreeSet::new();
                        for (c, _) in &comps {
                            keys.extend(
                                c.fields
                                    .keys()
                                    .filter(|k| {
                                        !matches!(k.as_str(), "Reference" | "Value" | "Footprint")
                                    })
                                    .cloned(),
                            );
                        }
                        let mut h: Vec<String> = vec![
                            "Reference".into(),
                            "Value".into(),
                            "Footprint".into(),
                            "LibId".into(),
                            "Sheet".into(),
                            "DNP".into(),
                        ];
                        h.extend(keys.iter().cloned());
                        let rows: Vec<Vec<String>> = comps
                            .iter()
                            .map(|(c, _)| {
                                let mut r = vec![
                                    c.reference.clone(),
                                    c.value.clone(),
                                    c.footprint.clone(),
                                    c.lib_id.clone(),
                                    d.sheet_name(c).to_string(),
                                    c.dnp.to_string(),
                                ];
                                r.extend(
                                    keys.iter()
                                        .map(|k| c.fields.get(k).cloned().unwrap_or_default()),
                                );
                                r
                            })
                            .collect();
                        let p = ctx.out_path(&format!("{stem}-components"), "csv");
                        formats::table::write_csv(&h, &rows, &p)?;
                        return Ok(OpResult {
                            summary: json!({"table": "components", "rows": rows.len(), "columns": h}),
                            outputs: vec![Output::file(p)],
                            truncated: false,
                        });
                    }
                    t => {
                        return Err(FmtError::Args(format!(
                            "unknown table {t:?}; use bom, netlist or components"
                        )))
                    }
                };
                let out = write_csv(ctx, &format!("{stem}-{table}"), &headers, &rows)?;
                Ok(OpResult {
                    summary: json!({"table": table, "rows": rows.len(), "columns": headers}),
                    outputs: vec![out],
                    truncated: false,
                })
            }
            "net" | "netlist" => {
                let text = kicad_netlist(&d, path);
                let p = ctx.out_path(&stem, "net");
                std::fs::write(&p, &text)?;
                let mut o = Output::file(p);
                o.kind = formats::OutputKind::Text;
                o.mime = "text/plain".into();
                Ok(OpResult {
                    summary: json!({"format": "kicad netlist (export version E)", "components": d.components().len(), "nets": d.nets.len()}),
                    outputs: vec![o],
                    truncated: false,
                })
            }
            "json" => {
                let comps: Vec<Value> = d
                    .components()
                    .iter()
                    .map(|(c, u)| d.component_json(c, u))
                    .collect();
                let nets: Vec<Value> = d
                    .nets
                    .iter()
                    .map(|n| json!({"name": n.name, "pins": n.pins.iter().filter(|&&p| !d.comps[d.pins[p].comp].power).map(|&p| json!({"ref": d.comps[d.pins[p].comp].reference, "pin": d.pins[p].number, "name": d.pins[p].name, "type": d.pins[p].etype})).collect::<Vec<_>>()}))
                    .collect();
                let bom: Vec<Value> = d.bom_rows().into_iter().map(|r| json!({"refs": r[0], "value": r[1], "datasheet": r[2], "footprint": r[3], "qty": r[4], "dnp": !r[5].is_empty()})).collect();
                let v = json!({"source": d.files[0].name(), "hierarchy": d.hierarchy(0), "components": comps, "nets": nets, "bom": bom, "checks": d.checks()});
                let out = write_json(ctx, &stem, &v)?;
                Ok(OpResult {
                    summary: json!({"components": comps.len(), "nets": nets.len()}),
                    outputs: vec![out],
                    truncated: false,
                })
            }
            t => Err(FmtError::Unsupported(format!(
                "convert kicad_sch to {t:?}; use svg, png, csv, net or json"
            ))),
        }
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let da = load_scoped(ctx, a, args)?;
        let db = load_scoped(ctx, b, args)?;
        let ca: BTreeMap<String, (&Comp, Vec<u32>)> = da
            .components()
            .into_iter()
            .map(|(c, u)| (c.reference.clone(), (c, u)))
            .collect();
        let cb: BTreeMap<String, (&Comp, Vec<u32>)> = db
            .components()
            .into_iter()
            .map(|(c, u)| (c.reference.clone(), (c, u)))
            .collect();
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let mut changed = Vec::new();
        let mut rows: Vec<Vec<String>> = Vec::new();
        for (r, (c, u)) in &cb {
            if !ca.contains_key(r) {
                added.push(json!({"ref": r, "value": c.value, "footprint": c.footprint, "lib_id": c.lib_id}));
                rows.push(vec![
                    "added".into(),
                    r.clone(),
                    String::new(),
                    String::new(),
                    format!("{} {}", c.value, c.footprint),
                ]);
                let _ = u;
            }
        }
        for (r, (c, _)) in &ca {
            match cb.get(r) {
                None => {
                    removed.push(json!({"ref": r, "value": c.value, "footprint": c.footprint, "lib_id": c.lib_id}));
                    rows.push(vec![
                        "removed".into(),
                        r.clone(),
                        String::new(),
                        format!("{} {}", c.value, c.footprint),
                        String::new(),
                    ]);
                }
                Some((c2, _)) => {
                    let mut ch = serde_json::Map::new();
                    let mut cmp = |k: &str, x: &str, y: &str| {
                        if x != y {
                            ch.insert(k.to_string(), json!({"before": x, "after": y}));
                            rows.push(vec![
                                "changed".into(),
                                r.clone(),
                                k.to_string(),
                                x.to_string(),
                                y.to_string(),
                            ]);
                        }
                    };
                    cmp("value", &c.value, &c2.value);
                    cmp("footprint", &c.footprint, &c2.footprint);
                    cmp("lib_id", &c.lib_id, &c2.lib_id);
                    cmp("dnp", &c.dnp.to_string(), &c2.dnp.to_string());
                    let keys: BTreeSet<&String> = c.fields.keys().chain(c2.fields.keys()).collect();
                    for k in keys {
                        if matches!(k.as_str(), "Reference" | "Value" | "Footprint") {
                            continue;
                        }
                        let x = c.fields.get(k).map(String::as_str).unwrap_or("");
                        let y = c2.fields.get(k).map(String::as_str).unwrap_or("");
                        cmp(&format!("field:{k}"), x, y);
                    }
                    if !ch.is_empty() {
                        changed.push(json!({"ref": r, "changes": ch}));
                    }
                }
            }
        }
        // Connectivity: for each pin present in both, compare the set of other pins on its net.
        let na = da.net_sets();
        let nb = db.net_sets();
        let pin_to_net = |m: &BTreeMap<String, BTreeSet<String>>| {
            let mut h: HashMap<String, String> = HashMap::new();
            for (n, s) in m {
                for p in s {
                    h.insert(p.clone(), n.clone());
                }
            }
            h
        };
        let pa = pin_to_net(&na);
        let pb = pin_to_net(&nb);
        let mut net_changes = Vec::new();
        let mut renamed = Vec::new();
        let mut matched_b: BTreeSet<String> = BTreeSet::new();
        for (name, set) in &na {
            if let Some(s2) = nb.get(name) {
                matched_b.insert(name.clone());
                if s2 != set {
                    let joined: Vec<&String> = s2.difference(set).collect();
                    let left: Vec<&String> = set.difference(s2).collect();
                    net_changes
                        .push(json!({"net": name, "pins_joined": joined, "pins_left": left}));
                    for p in &joined {
                        rows.push(vec![
                            "net".into(),
                            (*p).clone(),
                            "joined".into(),
                            pa.get(*p).cloned().unwrap_or_default(),
                            name.clone(),
                        ]);
                    }
                    for p in &left {
                        rows.push(vec![
                            "net".into(),
                            (*p).clone(),
                            "left".into(),
                            name.clone(),
                            pb.get(*p).cloned().unwrap_or_default(),
                        ]);
                    }
                }
            } else if let Some((n2, _)) = nb
                .iter()
                .find(|(n2, s2)| *s2 == set && !na.contains_key(*n2))
            {
                matched_b.insert(n2.clone());
                renamed.push(json!({"before": name, "after": n2}));
                rows.push(vec![
                    "net_renamed".into(),
                    String::new(),
                    String::new(),
                    name.clone(),
                    n2.clone(),
                ]);
            } else {
                net_changes.push(json!({"net": name, "status": "removed_or_split", "pins": set, "now_on": set.iter().filter_map(|p| pb.get(p)).collect::<BTreeSet<_>>()}));
                rows.push(vec![
                    "net_removed".into(),
                    String::new(),
                    String::new(),
                    name.clone(),
                    String::new(),
                ]);
            }
        }
        for (name, set) in &nb {
            if !matched_b.contains(name) && !na.contains_key(name) {
                net_changes.push(json!({"net": name, "status": "added_or_merged", "pins": set, "was_on": set.iter().filter_map(|p| pa.get(p)).collect::<BTreeSet<_>>()}));
                rows.push(vec![
                    "net_added".into(),
                    String::new(),
                    String::new(),
                    String::new(),
                    name.clone(),
                ]);
            }
        }
        let comp_changed: BTreeSet<String> = changed
            .iter()
            .filter_map(|c| c["ref"].as_str().map(str::to_string))
            .collect();
        let (visual, mut outputs, drawing_changes) =
            visual_diff(ctx, &da, &db, a, b, args, &comp_changed, &mut rows)?;
        outputs.retain(|o| o.kind != formats::OutputKind::Svg);
        let cap = ctx.max_rows;
        let truncated = added.len() > cap
            || removed.len() > cap
            || changed.len() > cap
            || net_changes.len() > cap;
        if !rows.is_empty() {
            outputs.push(write_csv(
                ctx,
                &format!("{}-vs-{}", file_stem(a), file_stem(b)),
                &["change", "item", "detail", "before", "after"],
                &rows,
            )?);
        }
        let identical = added.is_empty()
            && removed.is_empty()
            && changed.is_empty()
            && net_changes.is_empty()
            && renamed.is_empty()
            && drawing_changes == 0;
        Ok(OpResult {
            summary: json!({
                "identical": identical,
                "components": {"before": ca.len(), "after": cb.len(), "added": cap_vec(added, cap), "removed": cap_vec(removed, cap), "changed": cap_vec(changed, cap)},
                "nets": {"before": na.len(), "after": nb.len(), "renamed": renamed, "connectivity_changes": cap_vec(net_changes, cap)},
                "drawing": visual,
            }),
            outputs,
            truncated,
        })
    }

    fn edit(&self, _ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let reference = arg_str(args, "ref")
            .or_else(|| arg_str(args, "reference"))
            .ok_or_else(|| FmtError::Args("`ref` is required".into()))?;
        let mut sets: Vec<(String, Option<String>)> = Vec::new();
        if let Some(v) = args.get("value").and_then(Value::as_str) {
            sets.push(("Value".into(), Some(v.into())));
        }
        if let Some(v) = args.get("footprint").and_then(Value::as_str) {
            sets.push(("Footprint".into(), Some(v.into())));
        }
        if let Some(Value::Object(m)) = args.get("fields") {
            for (k, v) in m {
                match v {
                    Value::String(s) => sets.push((k.clone(), Some(s.clone()))),
                    Value::Null => sets.push((k.clone(), None)),
                    other => sets.push((k.clone(), Some(other.to_string()))),
                }
            }
        }
        let dnp = args.get("dnp").and_then(Value::as_bool);
        if sets.is_empty() && dnp.is_none() {
            return Err(FmtError::Args(
                "nothing to change: give value, footprint, fields or dnp".into(),
            ));
        }
        if sets.iter().any(|(k, v)| k == "Reference" && v.is_some()) {
            return Err(FmtError::Args(
                "renaming the Reference is not supported by edit (instances would go stale)".into(),
            ));
        }
        let file = SchFile::load(path)?;
        let version: u64 = file
            .root
            .val("version")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let hide = if version >= 20231120 {
            "(hide yes)"
        } else {
            "hide"
        };
        let targets: Vec<&Node> = file
            .root
            .all("symbol")
            .filter(|s| {
                s.property("Reference") == Some(reference)
                    || s.get("instances").is_some_and(|i| {
                        i.all("project")
                            .flat_map(|p| p.all("path"))
                            .any(|p| p.val("reference") == Some(reference))
                    })
            })
            .collect();
        if targets.is_empty() {
            let hint = locate_ref(path, reference);
            return Err(FmtError::Args(format!(
                "reference {reference:?} not found in {}{hint}",
                file.name()
            )));
        }
        // Collect splices: (start, end, replacement).
        let mut splices: Vec<(usize, usize, String)> = Vec::new();
        let mut changes = Vec::new();
        for sym in &targets {
            for (k, v) in &sets {
                let prop = sym
                    .all("property")
                    .find(|p| p.str_at(1) == Some(k.as_str()));
                match (prop, v) {
                    (Some(p), Some(v)) => {
                        let node = &p.items()[2];
                        let (s, e) = node.span();
                        changes.push(json!({"field": k, "before": node.atom(), "after": v}));
                        splices.push((s, e, sexpr::quote(v)));
                    }
                    (Some(p), None) => {
                        let (s, e) = p.span();
                        let ls = line_start(&file.src, s);
                        let (s, e) = if file.src[ls..s].trim().is_empty() {
                            (ls, line_end(&file.src, e))
                        } else {
                            (s, e)
                        };
                        changes.push(json!({"field": k, "removed": true}));
                        splices.push((s, e, String::new()));
                    }
                    (None, Some(v)) => {
                        let anchor = sym
                            .all("property")
                            .last()
                            .map(Node::span)
                            .unwrap_or_else(|| sym.items()[0].span());
                        let indent = indent_of(&file.src, anchor.0);
                        let (x, y, _) = sym.at().unwrap_or((0.0, 0.0, 0.0));
                        let text = format!(
                            "\n{indent}(property {} {} (at {} {} 0) (effects (font (size 1.27 1.27)) {hide}))",
                            sexpr::quote(k),
                            sexpr::quote(v),
                            crate::f(x),
                            crate::f(y)
                        );
                        changes.push(json!({"field": k, "added": v}));
                        splices.push((anchor.1, anchor.1, text));
                    }
                    (None, None) => {}
                }
            }
            if let Some(dnp) = dnp {
                let yn = if dnp { "yes" } else { "no" };
                match sym.get("dnp") {
                    Some(n) if n.items().len() > 1 => {
                        let (s, e) = n.items()[1].span();
                        splices.push((s, e, yn.into()));
                    }
                    _ => {
                        let anchor = sym
                            .get("in_bom")
                            .or_else(|| sym.get("unit"))
                            .map(Node::span)
                            .unwrap_or_else(|| sym.items()[0].span());
                        let indent = indent_of(&file.src, anchor.0);
                        splices.push((anchor.1, anchor.1, format!("\n{indent}(dnp {yn})")));
                    }
                }
                changes.push(json!({"field": "dnp", "after": dnp}));
            }
        }
        // KiCad 6 root files repeat value/footprint in symbol_instances.
        if let Some(si) = file.root.get("symbol_instances") {
            for p in si
                .all("path")
                .filter(|p| p.val("reference") == Some(reference))
            {
                for (k, field) in [("Value", "value"), ("Footprint", "footprint")] {
                    if let (Some(Some(v)), Some(n)) = (
                        sets.iter().find(|(kk, _)| kk == k).map(|(_, v)| v),
                        p.get(field),
                    ) {
                        if let Some(a) = n.items().get(1) {
                            let (s, e) = a.span();
                            splices.push((s, e, sexpr::quote(v)));
                        }
                    }
                }
            }
        }
        splices.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        let mut out = file.src.clone();
        for (s, e, t) in &splices {
            out.replace_range(*s..*e, t);
        }
        // Verify.
        let check = sexpr::parse(&out)
            .map_err(|e| FmtError::Other(format!("edited file does not re-parse: {e}")))?;
        for sym in check.all("symbol").filter(|s| {
            s.property("Reference") == Some(reference)
                || s.get("instances").is_some_and(|i| {
                    i.all("project")
                        .flat_map(|p| p.all("path"))
                        .any(|p| p.val("reference") == Some(reference))
                })
        }) {
            for (k, v) in &sets {
                if sym.property(k) != v.as_deref() {
                    return Err(FmtError::Other(format!(
                        "verification failed: field {k} is {:?} after edit",
                        sym.property(k)
                    )));
                }
            }
        }
        let target = formats::edit_target(path, args);
        std::fs::write(&target, &out)?;
        Ok(OpResult {
            summary: json!({"ref": reference, "units_edited": targets.len(), "changes": changes, "written": target.display().to_string(), "bytes_changed_regions": splices.len(), "verified": true}),
            outputs: vec![Output::file(target)],
            truncated: false,
        })
    }
}

fn cap_vec(mut v: Vec<Value>, cap: usize) -> Vec<Value> {
    v.truncate(cap);
    v
}

fn load_scoped(ctx: &Ctx, path: &Path, args: &Value) -> Result<Design, FmtError> {
    if arg_bool(args, "hierarchy", true) {
        return load_design(path, ctx);
    }
    // Single-file mode: copy to a temp dir so sub-sheets are not found.
    let tmp = std::env::temp_dir().join(format!(
        "kicad-sch-single-{}-{}",
        std::process::id(),
        file_stem(path)
    ));
    std::fs::create_dir_all(&tmp)?;
    let p = tmp.join(path.file_name().unwrap_or_default());
    std::fs::copy(path, &p)?;
    let d = load_design(&p, ctx);
    let _ = std::fs::remove_dir_all(&tmp);
    let mut d = d?;
    d.warnings.retain(|w| !w.contains("cannot load"));
    d.files[0].path = path.to_path_buf();
    Ok(d)
}

/// Hint for edit: where a reference lives when it is not in the given file.
fn locate_ref(path: &Path, reference: &str) -> String {
    let dir = path.parent().unwrap_or(Path::new("."));
    let Ok(rd) = std::fs::read_dir(dir) else {
        return String::new();
    };
    for e in rd.flatten() {
        let p = e.path();
        if p != path && p.extension().and_then(|x| x.to_str()) == Some("kicad_sch") {
            if let Ok(s) = std::fs::read_to_string(&p) {
                if s.contains(&format!("(reference {})", sexpr::quote(reference)))
                    || s.contains(&format!("\"Reference\" {}", sexpr::quote(reference)))
                {
                    return format!(
                        "; it is placed in {} (edit that file)",
                        p.file_name().and_then(|n| n.to_str()).unwrap_or("")
                    );
                }
            }
        }
    }
    String::new()
}

fn line_start(s: &str, i: usize) -> usize {
    s[..i].rfind('\n').map(|p| p + 1).unwrap_or(0)
}

fn line_end(s: &str, i: usize) -> usize {
    s[i..].find('\n').map(|p| i + p + 1).unwrap_or(s.len())
}

fn indent_of(s: &str, i: usize) -> String {
    let ls = line_start(s, i);
    s[ls..i].chars().take_while(|c| c.is_whitespace()).collect()
}

/// KiCad s-expression netlist (export version "E").
fn kicad_netlist(d: &Design, path: &Path) -> String {
    let q = sexpr::quote;
    let mut o = String::new();
    o.push_str("(export (version \"E\")\n  (design\n");
    o.push_str(&format!(
        "    (source {})\n    (tool \"theuth formats-electronics\")\n",
        q(&path.display().to_string())
    ));
    for s in &d.sheets {
        o.push_str(&format!(
            "    (sheet (number {}) (name {}) (tstamps {}))\n",
            q(&s.page),
            q(&s.name_path),
            q(&format!("{}/", s.uuid_path))
        ));
    }
    o.push_str("  )\n  (components\n");
    for (c, _) in d.components() {
        let (lib, part) = c.lib_id.split_once(':').unwrap_or(("", &c.lib_id));
        o.push_str(&format!(
            "    (comp (ref {})\n      (value {})\n",
            q(&c.reference),
            q(&c.value)
        ));
        if !c.footprint.is_empty() {
            o.push_str(&format!("      (footprint {})\n", q(&c.footprint)));
        }
        if !c.datasheet.is_empty() {
            o.push_str(&format!("      (datasheet {})\n", q(&c.datasheet)));
        }
        let extra: Vec<(&String, &String)> = c
            .fields
            .iter()
            .filter(|(k, _)| {
                !matches!(
                    k.as_str(),
                    "Reference" | "Value" | "Footprint" | "Datasheet"
                )
            })
            .collect();
        if !extra.is_empty() {
            o.push_str("      (fields");
            for (k, v) in extra {
                o.push_str(&format!(" (field (name {}) {})", q(k), q(v)));
            }
            o.push_str(")\n");
        }
        o.push_str(&format!(
            "      (libsource (lib {}) (part {}))\n",
            q(lib),
            q(part)
        ));
        let s = &d.sheets[c.inst];
        o.push_str(&format!(
            "      (sheetpath (names {}) (tstamps {}))\n      (tstamps {}))\n",
            q(&s.name_path),
            q(&format!("{}/", s.uuid_path)),
            q(&c.uuid)
        ));
    }
    o.push_str("  )\n  (nets\n");
    for (i, n) in d.nets.iter().enumerate() {
        let pins: Vec<usize> = n
            .pins
            .iter()
            .copied()
            .filter(|&p| !d.comps[d.pins[p].comp].power)
            .collect();
        if pins.is_empty() {
            continue;
        }
        o.push_str(&format!(
            "    (net (code {}) (name {})\n",
            q(&(i + 1).to_string()),
            q(&n.name)
        ));
        for p in pins {
            let pr = &d.pins[p];
            o.push_str(&format!(
                "      (node (ref {}) (pin {}) (pinfunction {}) (pintype {}))\n",
                q(&d.comps[pr.comp].reference),
                q(&pr.number),
                q(&pr.name),
                q(&pr.etype)
            ));
        }
        o.push_str("    )\n");
    }
    o.push_str("  )\n)\n");
    o
}
