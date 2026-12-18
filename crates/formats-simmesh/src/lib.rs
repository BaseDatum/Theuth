//! Simulation mesh formats for the `formats` registry: Gmsh `.msh` (2.x / 4.1, ASCII and binary), Abaqus `.inp`
//! and Nastran bulk data (`.bdf`, `.dat`, `.nas`, `.fem`). All three read into one finite-element model, so inspect,
//! query, render, convert and diff behave the same; edits are format-specific and preserve the source text.

// Index loops over parallel field arrays read clearer than iterator chains here; the summary tuples are local.
#![allow(clippy::needless_range_loop, clippy::type_complexity)]

use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, Registry};
use serde_json::{Value, json};

mod abaqus;
mod gmsh;
mod model;
mod nastran;
mod ops;

use model::Model;

const OPS: &[Op] = &[
    Op::Inspect,
    Op::Query,
    Op::Render,
    Op::Convert,
    Op::Diff,
    Op::Edit,
];

/// Register the Gmsh, Abaqus and Nastran formats.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(Gmsh));
    reg.add(Box::new(Abaqus));
    reg.add(Box::new(Nastran));
}

const MAX_BYTES: u64 = 8 << 30;

fn check_size(path: &Path) -> Result<(), FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_BYTES {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; simulation meshes above 8 GiB are not loaded"
        )));
    }
    Ok(())
}

/// Load any of the three formats, by content first and extension second.
fn load_any(ctx: &Ctx, path: &Path) -> Result<Model, FmtError> {
    check_size(path)?;
    let mut head = vec![0u8; 8192];
    let n = {
        use std::io::Read;
        let mut f = std::fs::File::open(path)?;
        f.read(&mut head)?
    };
    head.truncate(n);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if gmsh::sniff(&head) {
        return gmsh::parse(ctx, &std::fs::read(path)?);
    }
    let (a, b) = (abaqus::sniff(&head), nastran::sniff(&head));
    if ext == "inp" || (a > b && a > 0) {
        abaqus::parse(ctx, path)
    } else if b > 0 || matches!(ext.as_str(), "bdf" | "nas" | "dat" | "fem" | "blk" | "bulk") {
        nastran::parse(ctx, path)
    } else {
        Err(FmtError::Parse("not a Gmsh, Abaqus or Nastran mesh".into()))
    }
}

fn query_args() -> Value {
    ops::query_schema()
}

fn write_edit(target: &Path, text: &str) -> Result<(), FmtError> {
    if let Some(dir) = target.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(target, text)?;
    Ok(())
}

fn edit_result(
    target: &Path,
    changes: Vec<Value>,
    check: Value,
    extra: Option<(&str, Value)>,
) -> OpResult {
    let mut summary = json!({"written": target, "changes": changes, "reparse_check": check});
    if let Some((k, v)) = extra {
        summary[k] = v;
    }
    OpResult {
        summary,
        outputs: vec![Output::file(target)],
        truncated: false,
    }
}

fn string_map(v: &Value, what: &str) -> Result<Vec<(String, String)>, FmtError> {
    match v {
        Value::Null => Ok(Vec::new()),
        Value::Object(o) => o
            .iter()
            .map(|(k, x)| match x {
                Value::String(s) => Ok((k.clone(), s.clone())),
                Value::Number(n) => Ok((k.clone(), n.to_string())),
                _ => Err(FmtError::Args(format!(
                    "{what}: value for {k:?} must be a string"
                ))),
            })
            .collect(),
        _ => Err(FmtError::Args(format!(
            "{what} must be an object {{\"old\": \"new\"}}"
        ))),
    }
}

macro_rules! common_ops {
    () => {
        fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
            ops::inspect(ctx, &self.load(ctx, path)?)
        }
        fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
            ops::query(ctx, &self.load(ctx, path)?, args, &ops::stem(path))
        }
        fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
            ops::render(ctx, &self.load(ctx, path)?, args, &ops::stem(path))
        }
        fn convert(
            &self,
            ctx: &Ctx,
            path: &Path,
            to: &str,
            args: &Value,
        ) -> Result<OpResult, FmtError> {
            ops::convert(
                ctx,
                &self.load(ctx, path)?,
                &to.to_ascii_lowercase(),
                args,
                &ops::stem(path),
            )
        }
        fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
            let ma = self.load(ctx, a)?;
            let mb = load_any(ctx, b)?;
            let (sa, mut sb) = (ops::stem(a), ops::stem(b));
            if sa == sb {
                sb.push_str("-b");
            }
            ops::diff(ctx, &ma, &mb, args, (&sa, &sb))
        }
    };
}

fn schema_for(op: Op, edit: Value) -> Value {
    match op {
        Op::Inspect => {
            json!({"type": "object", "properties": {}, "description": "No arguments. Returns counts by element kind and source type, groups, node/element sets, parts/instances, materials, sections/properties, steps, bounds, units, and quality (size and aspect ratio per element kind, worst elements)."})
        }
        Op::Query => query_args(),
        Op::Render => ops::render_schema(),
        Op::Convert => ops::convert_schema(),
        Op::Diff => ops::diff_schema(),
        Op::Edit => edit,
    }
}

// ------------------------------------------------------------------ Gmsh

struct Gmsh;

static GMSH: FormatInfo = FormatInfo {
    id: "gmsh",
    name: "Gmsh MSH mesh (2.x / 4.1, ASCII and binary)",
    family: "simulation",
    extensions: &["msh"],
    used_for: "Finite-element meshes from Gmsh: nodes, elements by type, physical groups and entities",
    ops: OPS,
    convert_to: ops::CONVERT_TO,
};

impl Gmsh {
    fn load(&self, ctx: &Ctx, path: &Path) -> Result<Model, FmtError> {
        check_size(path)?;
        gmsh::parse(ctx, &std::fs::read(path)?)
    }
}

impl Format for Gmsh {
    fn info(&self) -> &'static FormatInfo {
        &GMSH
    }
    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        if gmsh::sniff(head) { 100 } else { 0 }
    }
    fn args_schema(&self, op: Op) -> Value {
        schema_for(
            op,
            ops::edit_schema(json!({
                "rename_sets": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Rename physical groups: {\"old name\": \"new name\"}."},
                "assign": {"type": "array", "items": {"type": "object", "properties": {"set": {"type": "string", "description": "Physical group whose elements move."}, "to": {"type": "string", "description": "Existing physical group (same dimension) they move to."}}, "required": ["set", "to"]}, "description": "Move the elements of one physical group to another."}
            })),
        )
    }
    common_ops!();
    fn edit(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let bytes = std::fs::read(path)?;
        let before = gmsh::parse(ctx, &bytes)?;
        let rename = string_map(&args["rename_sets"], "rename_sets")?;
        let assign: Vec<(String, String)> = args["assign"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|x| {
                        Ok((
                            x["set"]
                                .as_str()
                                .ok_or_else(|| FmtError::Args("assign[].set required".into()))?
                                .to_string(),
                            x["to"]
                                .as_str()
                                .ok_or_else(|| FmtError::Args("assign[].to required".into()))?
                                .to_string(),
                        ))
                    })
                    .collect::<Result<Vec<_>, FmtError>>()
            })
            .transpose()?
            .unwrap_or_default();
        let (noff, eoff) = ops::renumber_args(args);
        let binary = before
            .meta
            .get("binary")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (text, changes, note) = if binary {
            let (t, c) = gmsh_edit_model(&before, &rename, &assign, noff, eoff)?;
            (
                t,
                c,
                Some((
                    "note",
                    json!(
                        "binary input rewritten as ASCII of the same version; entities regrouped one per physical group"
                    ),
                )),
            )
        } else {
            let (t, c) = gmsh_edit_text(
                &String::from_utf8_lossy(&bytes),
                &rename,
                &assign,
                noff,
                eoff,
            )?;
            (t, c, None)
        };
        let target = ops::edit_target(path, args);
        let after = gmsh::parse(ctx, text.as_bytes())?;
        let check = ops::verify_edit(&before, &after, noff, eoff)?;
        for (_, new) in &rename {
            if !after.elem_sets.iter().any(|s| &s.name == new)
                && !after.meta["physical_names"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|p| p["name"] == json!(new)))
            {
                return Err(FmtError::Other(format!(
                    "re-parse check failed: physical group {new:?} missing"
                )));
            }
        }
        write_edit(&target, &text)?;
        Ok(edit_result(&target, changes, check, note))
    }
}

/// Text-level edit of an ASCII MSH file (lossless for untouched content).
fn gmsh_edit_text(
    text: &str,
    rename: &[(String, String)],
    assign: &[(String, String)],
    noff: i64,
    eoff: i64,
) -> Result<(String, Vec<Value>), FmtError> {
    let mut out = String::with_capacity(text.len() + 1024);
    let mut changes = Vec::new();
    let mut version = 4.1;
    let mut section = String::new();
    let mut names: Vec<(i64, i64, String)> = Vec::new();
    let mut renamed = vec![0usize; rename.len()];
    let mut moved = vec![0usize; assign.len()];
    // v4 state
    let mut state: Vec<i64> = Vec::new(); // generic counters per section
    let mut ent_counts = [0i64; 4];
    let mut ent_dim = 0usize;
    let mut ent_left = 0i64;
    let shift = |t: &str, off: i64| -> String {
        t.parse::<i64>()
            .map(|v| (v + off).to_string())
            .unwrap_or_else(|_| t.to_string())
    };
    let resolve = |names: &[(i64, i64, String)], name: &str| {
        names.iter().find(|n| n.2 == name).map(|n| (n.0, n.1))
    };
    let pairs: Vec<(Option<(i64, i64)>, Option<(i64, i64)>)> = Vec::new();
    let mut pairs = pairs;
    for line in text.lines() {
        let t = line.trim();
        if let Some(sec) = t.strip_prefix('$') {
            if !sec.starts_with("End") {
                section = sec.to_string();
                state.clear();
                if section == "Entities" || section == "Elements" {
                    pairs = assign
                        .iter()
                        .map(|(a, b)| (resolve(&names, a), resolve(&names, b)))
                        .collect();
                    for (i, (a, b)) in assign.iter().enumerate() {
                        let (Some(pa), Some(pb)) = pairs[i] else {
                            return Err(FmtError::Args(format!(
                                "assign: physical group {:?} not found",
                                if pairs[i].0.is_none() { a } else { b }
                            )));
                        };
                        if pa.0 != pb.0 {
                            return Err(FmtError::Args(format!(
                                "assign: {a:?} is {}D but {b:?} is {}D",
                                pa.0, pb.0
                            )));
                        }
                    }
                }
            } else {
                section.clear();
            }
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let toks: Vec<&str> = t.split_whitespace().collect();
        let mut new: Option<String> = None;
        match section.as_str() {
            "MeshFormat" => version = toks.first().and_then(|v| v.parse().ok()).unwrap_or(4.1),
            "PhysicalNames" if toks.len() >= 3 => {
                let d: i64 = toks[0].parse().unwrap_or(0);
                let tag: i64 = toks[1].parse().unwrap_or(0);
                let name = t
                    .splitn(3, char::is_whitespace)
                    .nth(2)
                    .unwrap_or("")
                    .trim()
                    .trim_matches('"')
                    .to_string();
                let mut final_name = name.clone();
                for (i, (o, n)) in rename.iter().enumerate() {
                    if *o == name {
                        renamed[i] += 1;
                        final_name = n.clone();
                        new = Some(format!("{d} {tag} \"{n}\""));
                    }
                }
                names.push((d, tag, name));
                // Assign resolves the old names; keep the renamed one reachable too.
                if final_name != names.last().map(|x| x.2.clone()).unwrap_or_default() {
                    names.push((d, tag, final_name));
                }
            }
            "Entities" if version >= 4.0 => {
                if state.is_empty() {
                    for (k, c) in ent_counts.iter_mut().enumerate() {
                        *c = toks.get(k).and_then(|v| v.parse().ok()).unwrap_or(0);
                    }
                    state.push(1);
                    ent_dim = 0;
                    ent_left = ent_counts[0];
                    while ent_left == 0 && ent_dim < 3 {
                        ent_dim += 1;
                        ent_left = ent_counts[ent_dim];
                    }
                } else if !toks.is_empty() {
                    let at = if ent_dim == 0 { 4 } else { 7 };
                    let np: usize = toks.get(at).and_then(|v| v.parse().ok()).unwrap_or(0);
                    let mut v: Vec<String> = toks.iter().map(|s| s.to_string()).collect();
                    let mut changed = false;
                    for k in at + 1..at + 1 + np {
                        let p: i64 = v[k].parse().unwrap_or(0);
                        for (i, pr) in pairs.iter().enumerate() {
                            if let (Some(a), Some(b)) = pr
                                && a.0 == ent_dim as i64
                                && a.1 == p.abs()
                            {
                                v[k] = (b.1 * p.signum()).to_string();
                                moved[i] += 1;
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        new = Some(v.join(" "));
                    }
                    ent_left -= 1;
                    while ent_left == 0 && ent_dim < 3 {
                        ent_dim += 1;
                        ent_left = ent_counts[ent_dim];
                    }
                }
            }
            "Nodes" if version >= 4.0 => {
                // state: [header_done, in_block_tags_left, coords_left]
                if state.is_empty() {
                    let mut v: Vec<String> = toks.iter().map(|s| s.to_string()).collect();
                    if v.len() >= 4 && noff != 0 {
                        v[2] = shift(&v[2], noff);
                        v[3] = shift(&v[3], noff);
                        new = Some(v.join(" "));
                    }
                    state = vec![1, 0, 0];
                } else if state[1] > 0 {
                    if noff != 0 {
                        new = Some(shift(toks[0], noff));
                    }
                    state[1] -= 1;
                } else if state[2] > 0 {
                    state[2] -= 1;
                } else if toks.len() >= 4 {
                    let n: i64 = toks[3].parse().unwrap_or(0);
                    state[1] = n;
                    state[2] = n;
                }
            }
            "Nodes" => {
                if state.is_empty() {
                    state.push(1);
                } else if noff != 0 && !toks.is_empty() {
                    let mut v: Vec<String> = toks.iter().map(|s| s.to_string()).collect();
                    v[0] = shift(&v[0], noff);
                    new = Some(v.join(" "));
                }
            }
            "Elements" if version >= 4.0 => {
                if state.is_empty() {
                    let mut v: Vec<String> = toks.iter().map(|s| s.to_string()).collect();
                    if v.len() >= 4 && eoff != 0 {
                        v[2] = shift(&v[2], eoff);
                        v[3] = shift(&v[3], eoff);
                        new = Some(v.join(" "));
                    }
                    state = vec![1, 0];
                } else if state[1] > 0 {
                    if (noff != 0 || eoff != 0) && !toks.is_empty() {
                        let mut v: Vec<String> = Vec::with_capacity(toks.len());
                        v.push(shift(toks[0], eoff));
                        v.extend(toks[1..].iter().map(|s| shift(s, noff)));
                        new = Some(v.join(" "));
                    }
                    state[1] -= 1;
                } else if toks.len() >= 4 {
                    state[1] = toks[3].parse().unwrap_or(0);
                }
            }
            "Elements" => {
                if state.is_empty() {
                    state.push(1);
                } else if toks.len() >= 3 {
                    let ntags: usize = toks[2].parse().unwrap_or(0);
                    let ty: i32 = toks[1].parse().unwrap_or(0);
                    let mut v: Vec<String> = toks.iter().map(|s| s.to_string()).collect();
                    v[0] = shift(&v[0], eoff);
                    for k in 3 + ntags..v.len() {
                        v[k] = shift(&v[k], noff);
                    }
                    if ntags > 0 {
                        let p: i64 = v[3].parse().unwrap_or(0);
                        let dim = match ty {
                            15 => 0,
                            1 | 8 | 26..=28 => 1,
                            2 | 3 | 9 | 10 | 16 | 20..=25 | 36 | 37 => 2,
                            _ => 3,
                        };
                        for (i, pr) in pairs.iter().enumerate() {
                            if let (Some(a), Some(b)) = pr
                                && a.0 == dim
                                && a.1 == p
                            {
                                v[3] = b.1.to_string();
                                moved[i] += 1;
                            }
                        }
                    }
                    let joined = v.join(" ");
                    if joined != t {
                        new = Some(joined);
                    }
                }
            }
            _ => {}
        }
        match new {
            Some(n) => out.push_str(&n),
            None => out.push_str(line),
        }
        out.push('\n');
    }
    for (i, (o, n)) in rename.iter().enumerate() {
        if renamed[i] == 0 {
            return Err(FmtError::Args(format!("physical group {o:?} not found")));
        }
        changes.push(json!({"change": "rename_set", "from": o, "to": n}));
    }
    for (i, (a, b)) in assign.iter().enumerate() {
        if moved[i] == 0 {
            return Err(FmtError::Args(format!(
                "assign: no entities/elements carry physical group {a:?}"
            )));
        }
        changes.push(json!({"change": "assign", "from": a, "to": b, "references": moved[i]}));
    }
    if noff != 0 || eoff != 0 {
        changes.push(json!({"change": "renumber", "node_offset": noff, "element_offset": eoff}));
    }
    Ok((out, changes))
}

/// Model-level edit (binary input): apply and rewrite as ASCII of the same major version.
fn gmsh_edit_model(
    m: &Model,
    rename: &[(String, String)],
    assign: &[(String, String)],
    noff: i64,
    eoff: i64,
) -> Result<(String, Vec<Value>), FmtError> {
    let mut m = m.clone();
    let mut changes = Vec::new();
    for (o, n) in rename {
        let mut hits = 0;
        for e in &mut m.elements {
            if &e.group == o {
                e.group = n.clone();
                hits += 1;
            }
        }
        for s in &mut m.elem_sets {
            if &s.name == o {
                s.name = n.clone();
                hits += 1;
            }
        }
        if hits == 0 {
            return Err(FmtError::Args(format!("physical group {o:?} not found")));
        }
        changes.push(json!({"change": "rename_set", "from": o, "to": n}));
    }
    for (a, b) in assign {
        if !m.elements.iter().any(|e| &e.group == b) {
            return Err(FmtError::Args(format!(
                "assign: physical group {b:?} not found"
            )));
        }
        let mut hits = 0;
        for e in &mut m.elements {
            if &e.group == a {
                e.group = b.clone();
                hits += 1;
            }
        }
        if hits == 0 {
            return Err(FmtError::Args(format!(
                "assign: physical group {a:?} not found"
            )));
        }
        changes.push(json!({"change": "assign", "from": a, "to": b, "elements": hits}));
    }
    let sh = |v: u64, o: i64| (v as i64 + o).max(0) as u64;
    for n in &mut m.nodes {
        n.id = sh(n.id, noff);
    }
    for e in &mut m.elements {
        e.id = sh(e.id, eoff);
        for n in &mut e.nodes {
            *n = sh(*n, noff);
        }
    }
    if noff != 0 || eoff != 0 {
        changes.push(json!({"change": "renumber", "node_offset": noff, "element_offset": eoff}));
    }
    let v4 = m.version.as_deref().is_some_and(|v| v.starts_with('4'));
    let mut w = Vec::new();
    Ok((gmsh::write(&m, v4, &mut w), changes))
}

// ------------------------------------------------------------------ Abaqus

struct Abaqus;

static ABAQUS: FormatInfo = FormatInfo {
    id: "abaqus_inp",
    name: "Abaqus input deck (.inp)",
    family: "simulation",
    extensions: &["inp"],
    used_for: "Abaqus/CalculiX FE models: parts, instances, nodes, elements, sets, materials, sections, steps, *INCLUDE",
    ops: OPS,
    convert_to: ops::CONVERT_TO,
};

impl Abaqus {
    fn load(&self, ctx: &Ctx, path: &Path) -> Result<Model, FmtError> {
        check_size(path)?;
        abaqus::parse(ctx, path)
    }
}

impl Format for Abaqus {
    fn info(&self) -> &'static FormatInfo {
        &ABAQUS
    }
    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        abaqus::sniff(head)
    }
    fn args_schema(&self, op: Op) -> Value {
        schema_for(
            op,
            ops::edit_schema(json!({
                "rename_sets": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Rename node/element sets everywhere they are referenced (NSET=/ELSET= parameters, set data lines, loads/BCs): {\"old\": \"new\"}. Case-insensitive match."},
                "assign": {"type": "array", "items": {"type": "object", "properties": {"elset": {"type": "string", "description": "ELSET of the *... SECTION line."}, "material": {"type": "string", "description": "New MATERIAL= value."}}, "required": ["elset", "material"]}, "description": "Change the material of the section(s) assigned to an element set."}
            })),
        )
        .tap_note("Includes are expanded into the edited copy.")
    }
    common_ops!();
    fn edit(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let before = self.load(ctx, path)?;
        let rename = string_map(&args["rename_sets"], "rename_sets")?;
        let assign: Vec<(String, String)> = args["assign"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|x| {
                        Ok((
                            x["elset"]
                                .as_str()
                                .ok_or_else(|| FmtError::Args("assign[].elset required".into()))?
                                .to_string(),
                            x["material"]
                                .as_str()
                                .ok_or_else(|| FmtError::Args("assign[].material required".into()))?
                                .to_string(),
                        ))
                    })
                    .collect::<Result<Vec<_>, FmtError>>()
            })
            .transpose()?
            .unwrap_or_default();
        let (noff, eoff) = ops::renumber_args(args);
        let mut inc = Vec::new();
        let mut warn = Vec::new();
        let lines = abaqus::load_lines(path, &mut inc, &mut warn, 0)?;
        let (out, changes) = abaqus::edit_lines(
            &lines,
            &abaqus::Edit {
                rename: &rename,
                node_offset: noff,
                elem_offset: eoff,
                assign: &assign,
            },
        )?;
        let mut text = out.join("\n");
        text.push('\n');
        let mut after = Model::new("abaqus");
        abaqus::parse_lines(ctx, &out, &mut after)?;
        let check = ops::verify_edit(&before, &after, noff, eoff)?;
        for (_, n) in &rename {
            if after.find_elem_set(n).is_none()
                && after.find_node_set(n).is_none()
                && !after.sections.iter().any(|s| {
                    s["elset"]
                        .as_str()
                        .is_some_and(|e| e.eq_ignore_ascii_case(n))
                })
            {
                return Err(FmtError::Other(format!(
                    "re-parse check failed: set {n:?} missing after rename"
                )));
            }
        }
        for (set, mat) in &assign {
            if !after.sections.iter().any(|s| {
                s["elset"]
                    .as_str()
                    .is_some_and(|e| e.eq_ignore_ascii_case(set))
                    && s["material"].as_str() == Some(mat)
            }) {
                return Err(FmtError::Other(format!(
                    "re-parse check failed: section {set} does not use {mat}"
                )));
            }
        }
        let target = ops::edit_target(path, args);
        write_edit(&target, &text)?;
        Ok(edit_result(
            &target,
            changes,
            check,
            (!inc.is_empty()).then(|| ("includes_inlined", json!(inc))),
        ))
    }
}

trait TapNote {
    fn tap_note(self, note: &str) -> Value;
}

impl TapNote for Value {
    fn tap_note(mut self, note: &str) -> Value {
        if self
            .get("properties")
            .and_then(|p| p.get("in_place"))
            .is_some()
        {
            let d = self["description"].as_str().unwrap_or("").to_string();
            self["description"] = json!(format!("{d} {note}").trim().to_string());
        }
        self
    }
}

// ------------------------------------------------------------------ Nastran

struct Nastran;

static NASTRAN: FormatInfo = FormatInfo {
    id: "nastran_bdf",
    name: "Nastran bulk data (.bdf/.dat/.nas)",
    family: "simulation",
    extensions: &["bdf", "nas", "dat", "fem", "blk", "bulk"],
    used_for: "MSC/NX/Optistruct Nastran decks: GRID, shells, solids, bars, RBE2/RBE3, PSHELL/PSOLID/MAT1, INCLUDE",
    ops: OPS,
    convert_to: ops::CONVERT_TO,
};

impl Nastran {
    fn load(&self, ctx: &Ctx, path: &Path) -> Result<Model, FmtError> {
        check_size(path)?;
        nastran::parse(ctx, path)
    }
}

impl Format for Nastran {
    fn info(&self) -> &'static FormatInfo {
        &NASTRAN
    }
    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        nastran::sniff(head)
    }
    fn args_schema(&self, op: Op) -> Value {
        schema_for(
            op,
            ops::edit_schema(json!({
                "rename_sets": {"type": "object", "additionalProperties": {"type": ["integer", "string"]}, "description": "Renumber a numbered set: {\"PID 1\": 7} renumbers a property and every element using it; {\"SPC 2\": 5} renumbers SPC/SPC1 cards and the case-control SPC= request; {\"SET1 3\": 4}."},
                "assign": {"type": "array", "items": {"type": "object", "properties": {
                    "property": {"type": "integer", "description": "Property id (PID)."},
                    "material": {"type": "integer", "description": "New material id for that property card (MID / MID1)."},
                    "to_property": {"type": "integer", "description": "Move every element of `property` to this PID instead."}
                }, "required": ["property"]}, "description": "Change a property's material, or reassign elements to another property."}
            })),
        )
        .tap_note("INCLUDE files are expanded into the edited copy; changed cards are rewritten in small field (large field when a value needs it).")
    }
    common_ops!();
    fn edit(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let before = self.load(ctx, path)?;
        let rename: Vec<(String, i64)> = string_map(&args["rename_sets"], "rename_sets")?
            .into_iter()
            .map(|(k, v)| {
                v.trim()
                    .parse::<i64>()
                    .map(|n| (k.clone(), n))
                    .map_err(|_| FmtError::Args(format!("rename_sets[{k:?}] must be a number")))
            })
            .collect::<Result<_, _>>()?;
        let mut prop_material = Vec::new();
        let mut reassign = Vec::new();
        for a in args["assign"].as_array().into_iter().flatten() {
            let pid = a["property"]
                .as_i64()
                .ok_or_else(|| FmtError::Args("assign[].property (integer) required".into()))?;
            match (a["material"].as_i64(), a["to_property"].as_i64()) {
                (Some(mid), None) => prop_material.push((pid, mid)),
                (None, Some(np)) => reassign.push((pid, np)),
                _ => {
                    return Err(FmtError::Args(
                        "assign[] needs exactly one of material or to_property".into(),
                    ));
                }
            }
        }
        let (noff, eoff) = ops::renumber_args(args);
        let mut inc = Vec::new();
        let mut warn = Vec::new();
        let lines = nastran::load_lines(path, &mut inc, &mut warn, 0)?;
        let (out, changes) = nastran::edit_lines(
            &lines,
            &nastran::Edit {
                rename: &rename,
                node_offset: noff,
                elem_offset: eoff,
                prop_material: &prop_material,
                reassign: &reassign,
            },
        )?;
        let mut text = out.join("\n");
        text.push('\n');
        let target = ops::edit_target(path, args);
        // Re-parse from a scratch copy so a failed check never touches the target.
        let scratch = ctx.out_path(
            &format!("{}-edit-check", ops::stem(path)),
            path.extension().and_then(|e| e.to_str()).unwrap_or("bdf"),
        );
        std::fs::write(&scratch, &text)?;
        let after = nastran::parse(ctx, &scratch);
        let _ = std::fs::remove_file(&scratch);
        let after = after?;
        let check = ops::verify_edit(&before, &after, noff, eoff)?;
        for (pid, mid) in &prop_material {
            if !after
                .sections
                .iter()
                .any(|s| s["pid"] == json!(pid) && s["mid"] == json!(mid))
            {
                return Err(FmtError::Other(format!(
                    "re-parse check failed: property {pid} does not reference material {mid}"
                )));
            }
        }
        for (o, n) in &reassign {
            if after.find_elem_set(&format!("PID {n}")).is_none()
                || before
                    .find_elem_set(&format!("PID {o}"))
                    .map(|s| s.ids.len())
                    == after
                        .find_elem_set(&format!("PID {o}"))
                        .map(|s| s.ids.len())
            {
                return Err(FmtError::Other(format!(
                    "re-parse check failed: elements of PID {o} not moved to {n}"
                )));
            }
        }
        write_edit(&target, &text)?;
        Ok(edit_result(
            &target,
            changes,
            check,
            (!inc.is_empty()).then(|| ("includes_inlined", json!(inc))),
        ))
    }
}
