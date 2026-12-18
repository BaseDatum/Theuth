//! Op implementations shared by the three formats, all working on a loaded `Model`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{json, Value};

use crate::draw;
use crate::model::{self, Model, Relation};

/// Rasterise an SVG of known size so the PNG stays within the raster limits.
pub fn svg_and_png(
    ctx: &Ctx,
    svg: &str,
    stem: &str,
    width: u32,
    role: Option<&str>,
) -> Result<Vec<Output>, FmtError> {
    let (w, h) = svg_size(svg);
    let max_w = (16000.0 * w / h.max(1.0)) as u32;
    let px = width.min(max_w).max(200);
    let svg_path = ctx.out_path(stem, "svg");
    std::fs::write(&svg_path, svg)?;
    let png_path = ctx.out_path(stem, "png");
    formats::render::svg_to_png(svg, &png_path, px)?;
    let mut png = Output::file(png_path);
    let mut sv = Output::file(svg_path);
    if let Some(r) = role {
        png = png.with_role(r);
        sv = sv.with_role(format!("{r}-svg"));
    }
    Ok(vec![png, sv])
}

fn svg_size(svg: &str) -> (f32, f32) {
    let num = |key: &str| -> f32 {
        svg.find(key)
            .and_then(|p| svg[p + key.len()..].split('"').next())
            .and_then(|v| v.parse().ok())
            .unwrap_or(1000.0)
    };
    (num("width=\""), num("height=\""))
}

pub fn width_arg(args: &Value) -> u32 {
    args.get("width")
        .and_then(Value::as_u64)
        .map(|w| w.clamp(400, 8000) as u32)
        .unwrap_or(1600)
}

pub fn inspect(ctx: &Ctx, m: &Model, args: &Value) -> OpResult {
    let (summary, truncated) = model::overview(m, args, ctx.max_rows);
    OpResult {
        summary,
        outputs: vec![],
        truncated,
    }
}

fn write_csv(
    ctx: &Ctx,
    stem: &str,
    headers: &[String],
    rows: &[Vec<String>],
) -> Result<Output, FmtError> {
    let p = ctx.out_path(stem, "csv");
    formats::table::write_csv(headers, rows, &p)?;
    Ok(Output::file(p))
}

pub fn query(ctx: &Ctx, m: &Model, args: &Value, stem: &str) -> Result<OpResult, FmtError> {
    let mode = args
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("elements");
    let want_csv = args.get("csv").and_then(Value::as_bool).unwrap_or(false);
    let mut outputs = Vec::new();
    match mode {
        "elements" => {
            let hits = model::filter_elements(m, args)?;
            let truncated = hits.len() > ctx.max_rows;
            let rows: Vec<Value> = hits
                .iter()
                .take(ctx.max_rows)
                .map(|&i| m.element_json(i, ctx.max_text))
                .collect();
            if want_csv || hits.len() > 100 {
                let (h, r) = model::element_table(m, &hits);
                outputs.push(write_csv(ctx, &format!("{stem}-elements"), &h, &r)?);
            }
            Ok(OpResult {
                summary: json!({"mode": mode, "count": hits.len(), "elements": rows}),
                outputs,
                truncated,
            })
        }
        "relations" => {
            let el = match args.get("element").and_then(Value::as_str) {
                Some(e) => Some(m.find(e)?),
                None => None,
            };
            let rk = args
                .get("relation_kind")
                .and_then(Value::as_str)
                .map(str::to_lowercase);
            let dir = args
                .get("direction")
                .and_then(Value::as_str)
                .unwrap_or("both");
            let rels: Vec<&Relation> = m
                .relations
                .iter()
                .filter(|r| rk.as_ref().is_none_or(|k| r.kind.to_lowercase() == *k))
                .filter(|r| match el {
                    None => true,
                    Some(e) => match dir {
                        "out" | "outgoing" => r.source == e,
                        "in" | "incoming" => r.target == e,
                        _ => r.source == e || r.target == e,
                    },
                })
                .collect();
            let truncated = rels.len() > ctx.max_rows;
            let rows: Vec<Value> = rels
                .iter()
                .take(ctx.max_rows)
                .map(|r| m.relation_json(r))
                .collect();
            let mut summary = json!({"mode": mode, "count": rels.len(), "relations": rows});
            if let Some(e) = el {
                summary["element"] = m.element_json(e, ctx.max_text);
                let children: Vec<Value> = m.elements[e]
                    .children
                    .iter()
                    .take(ctx.max_rows)
                    .map(|&c| json!({"id": m.elements[c].id, "kind": m.elements[c].kind, "name": m.elements[c].name}))
                    .collect();
                summary["children"] = json!(children);
                let conns: Vec<Value> = m
                    .links
                    .iter()
                    .filter(|l| [l.a.block, l.b.block].iter().any(|&b| b == e || m.is_ancestor(e, b)))
                    .take(ctx.max_rows)
                    .map(|l| {
                        json!({"kind": l.kind, "label": l.label,
                            "a": format!("{}{}", m.path(l.a.block), l.a.port.as_ref().map(|p| format!(".{p}")).unwrap_or_default()),
                            "b": format!("{}{}", m.path(l.b.block), l.b.port.as_ref().map(|p| format!(".{p}")).unwrap_or_default())})
                    })
                    .collect();
                if !conns.is_empty() {
                    summary["connections"] = json!(conns);
                }
            }
            if want_csv || rels.len() > 100 {
                let (h, r) = model::relation_table(m, &rels);
                outputs.push(write_csv(ctx, &format!("{stem}-relations"), &h, &r)?);
            }
            Ok(OpResult {
                summary,
                outputs,
                truncated,
            })
        }
        "trace" => {
            let el = match args.get("element").and_then(Value::as_str) {
                Some(e) => Some(m.find(e)?),
                None => None,
            };
            let rels: Vec<&Relation> = m
                .relations
                .iter()
                .filter(|r| r.trace)
                .filter(|r| el.is_none_or(|e| r.source == e || r.target == e))
                .collect();
            // Per requirement: what traces to it, grouped by relation kind.
            let mut per_req: Vec<Value> = Vec::new();
            let reqs: Vec<usize> = match el {
                Some(e) => vec![e],
                None => (0..m.elements.len())
                    .filter(|&i| m.elements[i].requirement)
                    .collect(),
            };
            let mut untraced = Vec::new();
            for &rq in &reqs {
                let mut groups: std::collections::BTreeMap<String, Vec<Value>> = Default::default();
                for r in m
                    .relations
                    .iter()
                    .filter(|r| r.trace && (r.target == rq || r.source == rq))
                {
                    let (other, dir) = if r.target == rq {
                        (r.source, "by")
                    } else {
                        (r.target, "to")
                    };
                    let o = &m.elements[other];
                    groups
                        .entry(format!("{} {dir}", r.kind))
                        .or_default()
                        .push(json!({"id": o.id, "name": o.name, "kind": o.kind}));
                }
                if groups.is_empty() {
                    untraced.push(json!({"id": m.elements[rq].id, "name": m.elements[rq].name}));
                } else if per_req.len() < ctx.max_rows {
                    per_req.push(json!({"id": m.elements[rq].id, "name": m.elements[rq].name, "kind": m.elements[rq].kind, "trace": groups}));
                }
            }
            let truncated = per_req.len() >= ctx.max_rows || untraced.len() > ctx.max_rows;
            untraced.truncate(ctx.max_rows);
            let rows = m.trace_rows();
            let rows: Vec<Vec<String>> = match el {
                None => rows,
                Some(e) => rows
                    .into_iter()
                    .filter(|r| r[1] == m.elements[e].id || r[4] == m.elements[e].id)
                    .collect(),
            };
            if want_csv || rows.len() > 50 {
                let h: Vec<String> = model::TRACE_HEADERS.iter().map(|s| s.to_string()).collect();
                outputs.push(write_csv(ctx, &format!("{stem}-trace"), &h, &rows)?);
            }
            Ok(OpResult {
                summary: json!({"mode": mode, "trace_relations": rels.len(), "requirements": reqs.len(),
                    "traced": per_req, "untraced_requirements": untraced}),
                outputs,
                truncated,
            })
        }
        other => Err(FmtError::Args(format!(
            "mode must be elements|relations|trace, got {other:?}"
        ))),
    }
}

/// Children drawn as blocks when `owner` is the diagram frame; falls back to the owner's type.
pub fn block_children(m: &Model, owner: usize) -> Vec<usize> {
    let mut seen = HashSet::new();
    let mut cur = owner;
    for _ in 0..6 {
        if !seen.insert(cur) {
            break;
        }
        let c: Vec<usize> = m.elements[cur]
            .children
            .iter()
            .copied()
            .filter(|&c| m.elements[c].block)
            .collect();
        if !c.is_empty() {
            return c;
        }
        match m
            .relations
            .iter()
            .find(|r| r.source == cur && (r.kind == "typed_by" || r.kind == "specializes"))
        {
            Some(r) => cur = r.target,
            None => break,
        }
    }
    Vec::new()
}

/// The element whose children carry the most connections.
pub fn default_block_owner(m: &Model) -> Option<usize> {
    let mut score: HashMap<usize, usize> = HashMap::new();
    for l in &m.links {
        // Lowest common ancestor of the two ends.
        let mut anc = HashSet::new();
        let mut c = Some(l.a.block);
        while let Some(x) = c {
            anc.insert(x);
            c = m.elements[x].parent;
        }
        let mut c = m.elements[l.b.block].parent.or(Some(l.b.block));
        if anc.contains(&l.b.block) {
            c = m.elements[l.b.block].parent;
        }
        while let Some(x) = c {
            if anc.contains(&x) && x != l.a.block && x != l.b.block {
                // Structural connections (component exchanges, physical links, connections) outrank dataflow.
                *score.entry(x).or_default() += if l.kind.contains("functional") || l.kind == "flow"
                {
                    1
                } else {
                    3
                };
                break;
            }
            c = m.elements[x].parent;
        }
    }
    score
        .into_iter()
        .filter(|(o, _)| !block_children(m, *o).is_empty())
        .max_by_key(|&(o, n)| (n, std::cmp::Reverse(o)))
        .map(|(o, _)| o)
}

pub fn render(
    ctx: &Ctx,
    m: &Model,
    args: &Value,
    stem: &str,
    title: &str,
) -> Result<OpResult, FmtError> {
    let view = args.get("view").and_then(Value::as_str).unwrap_or("auto");
    let width = width_arg(args);
    let element = match args.get("element").and_then(Value::as_str) {
        Some(e) if !e.is_empty() => Some(m.find(e)?),
        _ => None,
    };
    let mut outputs = Vec::new();
    let mut views = Vec::new();
    let auto = view == "auto";
    if auto || view == "tree" {
        let roots = element.map(|e| vec![e]).unwrap_or_else(|| m.roots());
        let hl = HashMap::new();
        let (svg, n) = draw::tree_svg(
            m,
            &draw::TreeOpts {
                roots,
                max_depth: args.get("depth").and_then(Value::as_u64).unwrap_or(6) as usize,
                max_nodes: args.get("max_nodes").and_then(Value::as_u64).unwrap_or(240) as usize,
                include: None,
                highlight: &hl,
                title: format!("{title}: containment tree"),
            },
        );
        let o = svg_and_png(ctx, &svg, &format!("{stem}-tree"), width, Some("tree"))?;
        outputs.extend(o);
        views.push(json!({"view": "tree", "nodes": n}));
    }
    if auto || view == "block" {
        let owner = match element {
            Some(e) => Some(e),
            None => default_block_owner(m),
        };
        match owner {
            Some(o) => {
                let blocks = block_children(m, o);
                if blocks.is_empty() {
                    if !auto {
                        return Err(FmtError::Args(format!(
                            "{} has no part/component children to draw; pick an element with nested parts",
                            m.elements[o].id
                        )));
                    }
                } else {
                    let (svg, ne) =
                        draw::block_svg(m, o, &blocks, &format!("{title}: {}", m.elements[o].name));
                    outputs.extend(svg_and_png(
                        ctx,
                        &svg,
                        &format!("{stem}-block"),
                        width,
                        Some("block"),
                    )?);
                    views.push(json!({"view": "block", "element": m.elements[o].id, "blocks": blocks.len(), "connections": ne}));
                }
            }
            None if !auto => {
                return Err(FmtError::Args(
                    "the model has no connections between parts; pass `element` to draw".into(),
                ))
            }
            None => {}
        }
    }
    if auto || view == "trace" {
        let depth = args.get("trace_depth").and_then(Value::as_u64).unwrap_or(2) as usize;
        let rels: Vec<&Relation> = match element {
            None => m.relations.iter().filter(|r| r.trace).collect(),
            Some(e) => {
                // Relations within `depth` hops of the element.
                let mut frontier: HashSet<usize> = [e].into();
                let mut keep: Vec<usize> = Vec::new();
                for _ in 0..depth.max(1) {
                    let mut next = HashSet::new();
                    for (k, r) in m.relations.iter().enumerate().filter(|(_, r)| r.trace) {
                        if (frontier.contains(&r.source) || frontier.contains(&r.target))
                            && !keep.contains(&k)
                        {
                            keep.push(k);
                            next.insert(r.source);
                            next.insert(r.target);
                        }
                    }
                    frontier = next;
                }
                keep.sort_unstable();
                keep.into_iter().map(|k| &m.relations[k]).collect()
            }
        };
        if !rels.is_empty() || !auto {
            let max_nodes = args.get("max_nodes").and_then(Value::as_u64).unwrap_or(120) as usize;
            let (svg, n, trunc) =
                draw::graph_svg(m, &rels, &format!("{title}: requirement trace"), max_nodes);
            outputs.extend(svg_and_png(
                ctx,
                &svg,
                &format!("{stem}-trace"),
                width,
                Some("trace"),
            )?);
            views.push(
                json!({"view": "trace", "relations": rels.len(), "nodes": n, "truncated": trunc}),
            );
        }
    }
    if views.is_empty() {
        return Err(FmtError::Args(format!(
            "view must be auto|tree|block|trace, got {view:?}"
        )));
    }
    Ok(OpResult {
        summary: json!({"views": views}),
        outputs,
        truncated: false,
    })
}

pub fn convert_common(ctx: &Ctx, m: &Model, to: &str, stem: &str) -> Result<OpResult, FmtError> {
    match to {
        "json" => {
            let p = ctx.out_path(stem, "json");
            let v = model::model_json(m);
            std::fs::write(
                &p,
                serde_json::to_vec_pretty(&v).map_err(|e| FmtError::Other(e.to_string()))?,
            )?;
            Ok(OpResult {
                summary: json!({"to": "json", "elements": m.elements.len(), "relations": m.relations.len()}),
                outputs: vec![Output::file(p)],
                truncated: false,
            })
        }
        "csv" => {
            let all: Vec<usize> = (0..m.elements.len()).collect();
            let (h, r) = model::element_table(m, &all);
            let a = write_csv(ctx, &format!("{stem}-elements"), &h, &r)?;
            let rels: Vec<&Relation> = m.relations.iter().collect();
            let (h, r) = model::relation_table(m, &rels);
            let b = write_csv(ctx, &format!("{stem}-relations"), &h, &r)?;
            Ok(OpResult {
                summary: json!({"to": "csv", "elements": m.elements.len(), "relations": m.relations.len()}),
                outputs: vec![a.with_role("elements"), b.with_role("relations")],
                truncated: false,
            })
        }
        other => Err(FmtError::Unsupported(format!("convert to {other:?}"))),
    }
}

pub fn diff(
    ctx: &Ctx,
    a: &Model,
    b: &Model,
    args: &Value,
    stem: &str,
) -> Result<OpResult, FmtError> {
    let d = model::diff_models(a, b);
    let (summary, truncated) = model::diff_summary(a, b, &d, ctx.max_rows);
    let mut outputs = Vec::new();
    let render = args.get("render").and_then(Value::as_bool).unwrap_or(true);
    let identical = summary["identical"].as_bool().unwrap_or(false);
    if render && !identical {
        let width = width_arg(args);
        let side = |m: &Model,
                    marks: Vec<(usize, &'static str)>,
                    role: &str|
         -> Result<Vec<Output>, FmtError> {
            let mut include = HashSet::new();
            let mut hl = HashMap::new();
            for (i, c) in marks {
                hl.insert(i, c);
                let mut cur = Some(i);
                while let Some(x) = cur {
                    include.insert(x);
                    cur = m.elements[x].parent;
                }
            }
            let (svg, _) = draw::tree_svg(
                m,
                &draw::TreeOpts {
                    roots: m.roots(),
                    max_depth: 64,
                    max_nodes: 300,
                    include: Some(&include),
                    highlight: &hl,
                    title: format!(
                        "{role}: changed elements (green added, red removed, amber changed)"
                    ),
                },
            );
            svg_and_png(ctx, &svg, &format!("{stem}-diff-{role}"), width, Some(role))
        };
        let before: Vec<(usize, &'static str)> = d
            .removed
            .iter()
            .map(|&i| (i, "#fca5a5"))
            .chain(d.changed.iter().map(|c| (c.0, "#fcd34d")))
            .collect();
        let after: Vec<(usize, &'static str)> = d
            .added
            .iter()
            .map(|&i| (i, "#86efac"))
            .chain(d.changed.iter().map(|c| (c.1, "#fcd34d")))
            .collect();
        outputs.extend(side(a, before, "before")?);
        outputs.extend(side(b, after, "after")?);
    }
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

/// Stem for output files.
pub fn stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("model")
        .to_string()
}

// ---------- JSON Schemas shared by every format ----------

pub fn inspect_schema() -> Value {
    json!({"type": "object", "properties": {
        "depth": {"type": "integer", "minimum": 0, "default": 4, "description": "Depth of the containment tree in the summary."},
        "max_nodes": {"type": "integer", "minimum": 1, "default": 200, "description": "Node budget for the summary tree."}
    }})
}

pub fn query_schema() -> Value {
    json!({"type": "object", "properties": {
        "mode": {"type": "string", "enum": ["elements", "relations", "trace"], "default": "elements",
            "description": "elements: filter elements; relations: relationships (of `element` if given); trace: requirement traceability (what satisfies/verifies/allocates/traces each requirement, plus untraced requirements)."},
        "kind": {"type": "string", "description": "Element kind, case-insensitive exact match (e.g. 'part def', 'spec-object', 'LogicalComponent'); end with '*' for substring match ('part*')."},
        "name": {"type": "string", "description": "Case-insensitive substring of the element name."},
        "path": {"type": "string", "description": "Prefix of the containment path (segments joined by '/' or '::')."},
        "within": {"type": "string", "description": "Only descendants of this element (id, path or name)."},
        "layer": {"type": "string", "description": "Capella layer: OA, SA, LA, PA or EPBS."},
        "text": {"type": "string", "description": "Case-insensitive substring searched in name, documentation and attribute values."},
        "requirements_only": {"type": "boolean", "default": false, "description": "Only requirement elements."},
        "attribute": {"type": "object", "description": "Attribute filter.", "properties": {
            "name": {"type": "string", "description": "Attribute name (case-insensitive exact)."},
            "contains": {"type": "string", "description": "Case-insensitive substring of the value."}}},
        "element": {"type": "string", "description": "relations/trace modes: the element (id, path or name) whose relationships to list."},
        "relation_kind": {"type": "string", "description": "relations mode: only this relation kind (e.g. typed_by, satisfies, connects)."},
        "direction": {"type": "string", "enum": ["both", "out", "in"], "default": "both", "description": "relations mode with `element`: outgoing, incoming or both."},
        "csv": {"type": "boolean", "default": false, "description": "Always write the full result as CSV (written automatically above 100 rows)."}
    }})
}

pub fn render_schema(block_note: &str) -> Value {
    json!({"type": "object", "properties": {
        "view": {"type": "string", "enum": ["auto", "tree", "block", "trace"], "default": "auto",
            "description": format!("tree: containment hierarchy; block: interconnection diagram of the parts/components inside `element` with their connections ({block_note}); trace: requirement trace graph (around `element` if given); auto: tree plus block and trace when the model has them.")},
        "element": {"type": "string", "description": "Element id, path or name: tree root, block-diagram owner, or trace focus."},
        "depth": {"type": "integer", "default": 6, "description": "tree: maximum depth."},
        "trace_depth": {"type": "integer", "default": 2, "description": "trace with element: hops of trace relations to follow."},
        "max_nodes": {"type": "integer", "description": "Node cap (tree 240, trace 120 by default)."},
        "width": {"type": "integer", "minimum": 400, "maximum": 8000, "default": 1600, "description": "PNG width in pixels."}
    }})
}

pub fn convert_schema(targets: &str) -> Value {
    json!({"type": "object", "description": format!("Targets: {targets}. No extra arguments."), "properties": {}})
}

pub fn diff_schema() -> Value {
    json!({"type": "object", "properties": {
        "render": {"type": "boolean", "default": true, "description": "Write before/after PNGs of the containment tree with added (green), removed (red) and changed (amber) elements."},
        "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels."}
    }})
}
