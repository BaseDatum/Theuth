//! Diagrams as code: Graphviz DOT, Mermaid, PlantUML and D2, parsed into one normalized graph
//! (`model::Graph`) and rendered natively to SVG and PNG.
//!
//! Every language plugs in through [`Backend`]; [`DiagramFormat`] implements the `formats::Format`
//! operations on top of it, so inspect, query, render, convert and diff behave the same for all four.

#![cfg_attr(
    not(any(
        feature = "dot",
        feature = "mermaid",
        feature = "plantuml",
        feature = "d2"
    )),
    allow(dead_code, unused_imports)
)]

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, Registry};
use serde_json::{Value, json};
use std::path::Path;

#[cfg(feature = "d2")]
mod d2;
#[cfg(feature = "dot")]
mod dot;
#[cfg(any(feature = "dot", feature = "plantuml"))]
mod layout;
#[cfg(feature = "mermaid")]
mod mermaid;
mod model;
#[cfg(feature = "plantuml")]
mod plantuml;
mod theme;

use model::Graph;

/// Register the diagram formats.
/// Each engine is behind its cargo feature (`dot`, `mermaid`, `plantuml`, `d2`; all on by default).
pub fn register(reg: &mut Registry) {
    #[cfg(feature = "dot")]
    reg.add(Box::new(DiagramFormat(dot::Dot)));
    #[cfg(feature = "mermaid")]
    reg.add(Box::new(DiagramFormat(mermaid::Mermaid)));
    #[cfg(feature = "plantuml")]
    reg.add(Box::new(DiagramFormat(plantuml::PlantUml)));
    #[cfg(feature = "d2")]
    reg.add(Box::new(DiagramFormat(d2::D2)));
    let _ = reg;
}

/// Render options shared by every language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Theme {
    Light,
    Dark,
}

impl Theme {
    fn from_args(args: &Value) -> Result<Self, FmtError> {
        match args.get("theme").and_then(Value::as_str) {
            None | Some("light") => Ok(Theme::Light),
            Some("dark") => Ok(Theme::Dark),
            Some(other) => Err(FmtError::Args(format!(
                "theme must be \"light\" or \"dark\", got {other:?}"
            ))),
        }
    }
}

/// One diagram language.
pub(crate) trait Backend: Send + Sync + 'static {
    fn info(&self) -> &'static FormatInfo;
    fn sniff(&self, path: &Path, head: &[u8]) -> u8;
    /// The diagram source for `path` (a Markdown file may hold several fenced blocks; `args.block` picks one).
    fn source(&self, path: &Path, _args: &Value) -> Result<String, FmtError> {
        read_text(path)
    }
    /// Extra facts about the file for `inspect` (e.g. the fenced blocks of a Markdown file).
    fn file_facts(&self, _path: &Path) -> Option<Value> {
        None
    }
    /// Parse into the normalized graph. Syntax errors land in `Graph::errors`, never as `Err`.
    fn parse(&self, src: &str) -> Graph;
    /// Render to a standalone SVG. The returned SVG may lack a background; the caller adds it.
    /// `Ok((svg, native_theme))`: `native_theme` is true when the backend already applied `theme`.
    fn render_svg(&self, src: &str, theme: Theme) -> Result<(String, bool), FmtError>;
}

pub(crate) fn read_text(path: &Path) -> Result<String, FmtError> {
    let bytes = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok(text
        .strip_prefix('\u{feff}')
        .map(str::to_string)
        .unwrap_or(text))
}

pub(crate) struct DiagramFormat<B: Backend>(pub B);

const DEFAULT_WIDTH: u32 = 1600;
/// Above this many rows a query also writes a CSV.
const CSV_ROWS: usize = 50;

fn width_arg(args: &Value) -> Result<u32, FmtError> {
    match args.get("width") {
        None | Some(Value::Null) => Ok(DEFAULT_WIDTH),
        Some(v) => v
            .as_u64()
            .filter(|w| (16..=16384).contains(w))
            .map(|w| w as u32)
            .ok_or_else(|| FmtError::Args("width must be an integer between 16 and 16384".into())),
    }
}

impl<B: Backend> DiagramFormat<B> {
    fn load(&self, path: &Path, args: &Value) -> Result<(String, Graph), FmtError> {
        let src = self.0.source(path, args)?;
        let graph = self.0.parse(&src);
        Ok((src, graph))
    }

    /// SVG with background and theme applied, plus the PNG next to it.
    fn render_files(
        &self,
        ctx: &Ctx,
        src: &str,
        stem: &str,
        args: &Value,
        want_svg: bool,
        want_png: bool,
    ) -> Result<(Vec<Output>, Value), FmtError> {
        let theme = Theme::from_args(args)?;
        let width = width_arg(args)?;
        ctx.check_deadline()?;
        let (svg, native) = self.0.render_svg(src, theme)?;
        let svg = theme::finish(&svg, theme, native);
        let mut outputs = Vec::new();
        let (w, h) = theme::svg_size(&svg).unwrap_or((0.0, 0.0));
        if want_svg {
            let p = ctx.out_path(stem, "svg");
            std::fs::write(&p, &svg)?;
            outputs.push(Output::file(p));
        }
        if want_png {
            ctx.check_deadline()?;
            let p = ctx.out_path(stem, "png");
            formats::render::svg_to_png(&svg, &p, width)?;
            outputs.push(Output::file(p));
        }
        let info = json!({
            "theme": if theme == Theme::Dark { "dark" } else { "light" },
            "svg_size": {"width": w, "height": h},
            "png_width": if want_png { Some(width) } else { None },
        });
        Ok((outputs, info))
    }
}

fn stem_of(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("diagram")
        .to_string()
}

fn truncate_list<T: Clone>(items: &[T], max: usize) -> (Vec<T>, bool) {
    if items.len() > max {
        (items[..max].to_vec(), true)
    } else {
        (items.to_vec(), false)
    }
}

fn cluster_tree(g: &Graph) -> Vec<Value> {
    fn build(g: &Graph, parent: Option<&str>) -> Vec<Value> {
        g.clusters
            .iter()
            .filter(|c| c.parent.as_deref() == parent)
            .map(|c| {
                let members = g.nodes.iter().filter(|n| n.cluster.as_deref() == Some(c.id.as_str())).count();
                json!({"id": c.id, "label": c.label, "nodes": members, "children": build(g, Some(c.id.as_str()))})
            })
            .collect()
    }
    build(g, None)
}

fn block_schema() -> Value {
    json!({"type": "integer", "minimum": 0, "description": "Markdown files only: index of the ```mermaid fenced block to use (default 0). inspect lists the blocks."})
}

fn theme_schema() -> Value {
    json!({"type": "string", "enum": ["light", "dark"], "default": "light", "description": "Colour theme. Dark uses the language's own dark theme where it has one, else a lightness-inverted palette on a dark background."})
}

fn width_schema() -> Value {
    json!({"type": "integer", "minimum": 16, "maximum": 16384, "default": DEFAULT_WIDTH, "description": "PNG width in pixels; height follows the diagram's aspect ratio."})
}

impl<B: Backend> Format for DiagramFormat<B> {
    fn info(&self) -> &'static FormatInfo {
        self.0.info()
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        self.0.sniff(path, head)
    }

    fn args_schema(&self, op: Op) -> Value {
        let block = block_schema();
        match op {
            Op::Inspect => json!({
                "type": "object",
                "properties": {
                    "block": block,
                    "max_labels": {"type": "integer", "minimum": 0, "default": 100, "description": "How many node labels to list in the overview."}
                },
                "additionalProperties": false
            }),
            Op::Query => json!({
                "type": "object",
                "properties": {
                    "block": block,
                    "what": {"type": "string", "enum": ["nodes", "edges", "clusters"], "default": "nodes", "description": "Which elements to list. Nodes include participants, classes, states, entities; edges include messages and relations."},
                    "match": {"type": "string", "description": "Case-insensitive regular expression matched against id and label (for edges: from, to and label)."},
                    "kind": {"type": "string", "description": "Nodes only: keep this kind (e.g. node, class, participant, state, entity, actor)."},
                    "cluster": {"type": "string", "description": "Nodes: keep members of this cluster/subgraph/package id. Clusters: keep children of it."},
                    "node": {"type": "string", "description": "Edges only: keep edges touching this node id."},
                    "from": {"type": "string", "description": "Edges only: keep edges leaving this node id."},
                    "to": {"type": "string", "description": "Edges only: keep edges entering this node id."},
                    "attrs": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Keep elements whose attributes equal all of these key/value pairs (e.g. {\"shape\":\"box\"})."}
                },
                "additionalProperties": false
            }),
            Op::Render => json!({
                "type": "object",
                "properties": {"block": block, "theme": theme_schema(), "width": width_schema()},
                "additionalProperties": false
            }),
            Op::Convert => json!({
                "type": "object",
                "description": "Targets: svg, png (rendered), json (normalized graph: nodes, edges, clusters, attributes, diagnostics), dot (the normalized graph as Graphviz DOT).",
                "properties": {"block": block, "theme": theme_schema(), "width": width_schema()},
                "additionalProperties": false
            }),
            Op::Diff => json!({
                "type": "object",
                "description": "Structural diff: nodes by id (added, removed, relabelled, attribute changes), edges by (from, to, occurrence) (added, removed, relabelled), clusters by id. Writes before/after PNGs.",
                "properties": {
                    "block": block,
                    "theme": theme_schema(),
                    "width": width_schema(),
                    "images": {"type": "boolean", "default": true, "description": "Render before/after PNGs."}
                },
                "additionalProperties": false
            }),
            Op::Edit => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (src, g) = self.load(path, args)?;
        let max_labels = args
            .get("max_labels")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(100)
            .min(ctx.max_rows);
        let mut kinds = std::collections::BTreeMap::<&str, usize>::new();
        for n in &g.nodes {
            *kinds.entry(n.kind.as_str()).or_default() += 1;
        }
        let labels: Vec<Value> = g
            .nodes
            .iter()
            .map(|n| json!({"id": n.id, "label": n.label, "kind": n.kind}))
            .collect();
        let (labels, cut_labels) = truncate_list(&labels, max_labels);
        let edge_labels: Vec<String> = g
            .edges
            .iter()
            .filter(|e| !e.label.is_empty())
            .map(|e| e.label.clone())
            .collect();
        let (edge_labels, cut_edges) = truncate_list(&edge_labels, max_labels);
        let (errors, cut_err) = truncate_list(&g.errors, ctx.max_rows);
        let mut summary = json!({
            "format": self.0.info().id,
            "diagram_type": g.diagram_type,
            "directed": g.directed,
            "title": g.title,
            "valid": g.errors.is_empty(),
            "counts": {"nodes": g.nodes.len(), "edges": g.edges.len(), "clusters": g.clusters.len(), "source_lines": src.lines().count()},
            "node_kinds": kinds,
            "stats": g.stats,
            "graph_attrs": g.attrs,
            "nodes": labels,
            "edge_labels": edge_labels,
            "clusters": cluster_tree(&g),
            "errors": errors,
            "warnings": g.warnings,
        });
        if let Some(facts) = self.0.file_facts(path) {
            summary["file"] = facts;
        }
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated: cut_labels || cut_edges || cut_err,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (_, g) = self.load(path, args)?;
        let what = args.get("what").and_then(Value::as_str).unwrap_or("nodes");
        let re = match args.get("match").and_then(Value::as_str) {
            Some(p) => Some(
                regex::RegexBuilder::new(p)
                    .case_insensitive(true)
                    .size_limit(1 << 20)
                    .build()
                    .map_err(|e| FmtError::Args(format!("match: {e}")))?,
            ),
            None => None,
        };
        let s = |k: &str| args.get(k).and_then(Value::as_str);
        let attrs: Vec<(String, String)> = args
            .get("attrs")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            v.as_str().map(str::to_string).unwrap_or(v.to_string()),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let attrs_ok = |a: &std::collections::BTreeMap<String, String>| {
            attrs.iter().all(|(k, v)| a.get(k) == Some(v))
        };
        let hit = |fields: &[&str]| {
            re.as_ref()
                .is_none_or(|r| fields.iter().any(|f| r.is_match(f)))
        };

        let (headers, rows): (Vec<&str>, Vec<Vec<String>>) = match what {
            "nodes" => (
                vec!["id", "label", "kind", "cluster", "line", "attrs"],
                g.nodes
                    .iter()
                    .filter(|n| hit(&[&n.id, &n.label]))
                    .filter(|n| s("kind").is_none_or(|k| n.kind == k))
                    .filter(|n| s("cluster").is_none_or(|c| n.cluster.as_deref() == Some(c)))
                    .filter(|n| attrs_ok(&n.attrs))
                    .map(|n| {
                        vec![
                            n.id.clone(),
                            n.label.clone(),
                            n.kind.clone(),
                            n.cluster.clone().unwrap_or_default(),
                            n.line.map(|l| l.to_string()).unwrap_or_default(),
                            attrs_text(&n.attrs),
                        ]
                    })
                    .collect(),
            ),
            "edges" => (
                vec!["from", "to", "label", "directed", "line", "attrs"],
                g.edges
                    .iter()
                    .filter(|e| hit(&[&e.from, &e.to, &e.label]))
                    .filter(|e| s("node").is_none_or(|n| e.from == n || e.to == n))
                    .filter(|e| s("from").is_none_or(|n| e.from == n))
                    .filter(|e| s("to").is_none_or(|n| e.to == n))
                    .filter(|e| attrs_ok(&e.attrs))
                    .map(|e| {
                        vec![
                            e.from.clone(),
                            e.to.clone(),
                            e.label.clone(),
                            e.directed.to_string(),
                            e.line.map(|l| l.to_string()).unwrap_or_default(),
                            attrs_text(&e.attrs),
                        ]
                    })
                    .collect(),
            ),
            "clusters" => (
                vec!["id", "label", "parent", "nodes", "attrs"],
                g.clusters
                    .iter()
                    .filter(|c| hit(&[&c.id, &c.label]))
                    .filter(|c| s("cluster").is_none_or(|p| c.parent.as_deref() == Some(p)))
                    .filter(|c| attrs_ok(&c.attrs))
                    .map(|c| {
                        let n = g
                            .nodes
                            .iter()
                            .filter(|n| n.cluster.as_deref() == Some(c.id.as_str()))
                            .count();
                        vec![
                            c.id.clone(),
                            c.label.clone(),
                            c.parent.clone().unwrap_or_default(),
                            n.to_string(),
                            attrs_text(&c.attrs),
                        ]
                    })
                    .collect(),
            ),
            other => {
                return Err(FmtError::Args(format!(
                    "what must be nodes, edges or clusters, got {other:?}"
                )));
            }
        };
        let total = rows.len();
        let mut outputs = Vec::new();
        if total > CSV_ROWS {
            let p = ctx.out_path(&format!("{}-{what}", stem_of(path)), "csv");
            let h: Vec<String> = headers.iter().map(|s| s.to_string()).collect();
            formats::table::write_csv(&h, &rows, &p)?;
            outputs.push(Output::file(p));
        }
        let truncated = total > ctx.max_rows;
        let shown: Vec<Value> = rows
            .iter()
            .take(ctx.max_rows)
            .map(|r| {
                let obj: serde_json::Map<String, Value> = headers
                    .iter()
                    .zip(r)
                    .filter(|(_, v)| !v.is_empty())
                    .map(|(h, v)| (h.to_string(), json!(v)))
                    .collect();
                Value::Object(obj)
            })
            .collect();
        Ok(OpResult {
            summary: json!({"what": what, "diagram_type": g.diagram_type, "total": total, "rows": shown, "errors": g.errors}),
            outputs,
            truncated,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let src = self.0.source(path, args)?;
        let (outputs, info) = self.render_files(ctx, &src, &stem_of(path), args, true, true)?;
        let g = self.0.parse(&src);
        let mut summary = info;
        summary["diagram_type"] = json!(g.diagram_type);
        summary["counts"] =
            json!({"nodes": g.nodes.len(), "edges": g.edges.len(), "clusters": g.clusters.len()});
        summary["errors"] = json!(g.errors);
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
        let stem = stem_of(path);
        match to {
            "svg" | "png" => {
                let src = self.0.source(path, args)?;
                let (outputs, info) =
                    self.render_files(ctx, &src, &stem, args, to == "svg", to == "png")?;
                Ok(OpResult {
                    summary: info,
                    outputs,
                    truncated: false,
                })
            }
            "json" | "dot" => {
                let (_, g) = self.load(path, args)?;
                let p = ctx.out_path(&stem, to);
                let text = if to == "json" {
                    serde_json::to_string_pretty(&g.to_json())
                        .map_err(|e| FmtError::Other(e.to_string()))?
                } else {
                    g.to_dot()
                };
                std::fs::write(&p, text)?;
                Ok(OpResult {
                    summary: json!({
                        "diagram_type": g.diagram_type,
                        "counts": {"nodes": g.nodes.len(), "edges": g.edges.len(), "clusters": g.clusters.len()},
                        "errors": g.errors,
                    }),
                    outputs: vec![Output::file(p)],
                    truncated: false,
                })
            }
            other => Err(FmtError::Unsupported(format!(
                "convert to {other}; supported: {}",
                self.0.info().convert_to.join(", ")
            ))),
        }
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (sa, ga) = self.load(a, args)?;
        let (sb, gb) = self.load(b, args)?;
        let mut summary = model::diff(&ga, &gb);
        summary["errors"] = json!({"before": ga.errors, "after": gb.errors});
        let mut outputs = Vec::new();
        if args.get("images").and_then(Value::as_bool) != Some(false) {
            for (role, src, path) in [("before", &sa, a), ("after", &sb, b)] {
                match self.render_files(
                    ctx,
                    src,
                    &format!("{}-{role}", stem_of(path)),
                    args,
                    false,
                    true,
                ) {
                    Ok((outs, _)) => outputs.extend(outs.into_iter().map(|o| o.with_role(role))),
                    Err(FmtError::Timeout) => return Err(FmtError::Timeout),
                    Err(e) => {
                        summary[format!("{role}_render_error")] = json!(e.to_string());
                    }
                }
            }
        }
        Ok(OpResult {
            summary,
            outputs,
            truncated: false,
        })
    }
}

fn attrs_text(a: &std::collections::BTreeMap<String, String>) -> String {
    a.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Run a third-party layout/render call that may panic on odd input, turning the panic into an error.
pub(crate) fn guarded<T>(what: &str, f: impl FnOnce() -> T) -> Result<T, FmtError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|p| {
        let msg = p
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_else(|| "panic".into());
        FmtError::Other(format!("{what} failed: {msg}"))
    })
}
