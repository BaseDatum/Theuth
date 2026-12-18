//! D2 via d2-rs (a Rust port of D2 v0.10.1): d2-rs-language for diagnostics, the d2-rs-wasm facade (which runs
//! natively) for compile, Dagre layout and SVG.

use crate::model::{Diagnostic, Graph};
use crate::{Backend, Theme, guarded};
use d2_rs_core::ast::Shared;
use formats::{FmtError, FormatInfo, Op};
use serde_json::{Value, json};
use std::path::Path;

pub struct D2;

static INFO: FormatInfo = FormatInfo {
    id: "d2",
    name: "D2 (Declarative Diagramming)",
    family: "diagram",
    extensions: &["d2"],
    used_for: "Architecture and software diagrams as code: containers, connections, SQL tables, classes, sequence diagrams.",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["svg", "png", "json", "dot"],
};

/// D2's "Dark Mauve" theme.
const DARK_THEME_ID: i64 = 200;

impl Backend for D2 {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        if formats::ext_of(path) != "d2" {
            return 0;
        }
        // Binary data is not D2 source.
        if head.contains(&0) { 10 } else { 100 }
    }

    fn parse(&self, src: &str) -> Graph {
        let mut g = Graph::new("d2", true);
        g.errors = diagnostics(src);
        if !g.errors.is_empty() {
            return g;
        }
        let target = guarded("d2 compile", || {
            d2_rs_wasm::compile_d2_target_json(src, "{}")
        });
        match target {
            Ok(Ok(json)) => match serde_json::from_str::<Value>(&json) {
                Ok(v) => extract(&mut g, &v),
                Err(e) => g.errors.push(Diagnostic {
                    line: None,
                    message: format!("d2 target json: {e}"),
                }),
            },
            // On native targets the facade's error path cannot build its JS error value; the diagnostics above cover
            // source errors, so anything reaching here is an engine failure.
            Ok(Err(_)) | Err(_) => g.errors.push(Diagnostic {
                line: None,
                message: "d2 compile failed".into(),
            }),
        }
        g
    }

    fn render_svg(&self, src: &str, theme: Theme) -> Result<(String, bool), FmtError> {
        if let Some(e) = diagnostics(src).into_iter().next() {
            return Err(FmtError::Parse(match e.line {
                Some(l) => format!("line {l}: {}", e.message),
                None => e.message,
            }));
        }
        let opts = match theme {
            Theme::Light => json!({}),
            Theme::Dark => json!({"theme_id": DARK_THEME_ID}),
        };
        let src = src.to_string();
        let svg = guarded("d2 render", move || {
            d2_rs_wasm::render_d2_source(&src, &opts.to_string())
        })?
        .map_err(|_| FmtError::Other("d2 render failed".into()))?;
        // The SVG embeds its fonts with @font-face, which resvg does not load; give each D2 family a sans fallback.
        static FONT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"font-family:(d2-\d+-font-[a-z]+)").unwrap()
        });
        let svg = FONT
            .replace_all(&svg, "font-family:$1,Helvetica,Arial,sans-serif")
            .into_owned();
        Ok((svg, theme == Theme::Dark))
    }
}

/// Parse and compile diagnostics with 1-based lines.
fn diagnostics(src: &str) -> Vec<Diagnostic> {
    let conv = |e: &d2_rs_core::ast::Error| Diagnostic {
        line: (e.range.start.line >= 0).then_some(e.range.start.line as usize + 1),
        message: e.message.clone(),
    };
    let out = match guarded("d2 parse", || {
        d2_rs_language::parse("input.d2", src.as_bytes(), None)
    }) {
        Ok(o) => o,
        Err(e) => {
            return vec![Diagnostic {
                line: None,
                message: e.to_string(),
            }];
        }
    };
    if let Some(err) = &out.error {
        let errs: Vec<Diagnostic> = err.errors.iter().flatten().map(conv).collect();
        if !errs.is_empty() {
            return errs;
        }
        return vec![Diagnostic {
            line: None,
            message: err.to_string(),
        }];
    }
    match guarded("d2 compile", || {
        d2_rs_language::compiler::compile_ir(Shared::new(out.map))
    }) {
        Ok(Ok((compiler, _))) => compiler.errors.iter().map(conv).collect(),
        Ok(Err(e)) => vec![Diagnostic {
            line: None,
            message: e.to_string(),
        }],
        Err(e) => vec![Diagnostic {
            line: None,
            message: e.to_string(),
        }],
    }
}

fn label_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(o) => o
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    }
}

/// Fills the graph from the compiled target JSON: `nodes[]` (id, parent index, label, target_shape) and
/// `edges[]` (source/target node indices, label, arrows, table_columns).
fn extract(g: &mut Graph, v: &Value) {
    if v["root_sequence_diagram"].as_bool() == Some(true) {
        g.diagram_type = "sequence_diagram".into();
    }
    if let Some(d) = v["direction"].as_str() {
        g.attrs.insert("direction".into(), d.to_string());
    }
    let nodes: Vec<&Value> = v["nodes"].as_array().into_iter().flatten().collect();
    let id_at = |i: &Value| {
        i.as_u64()
            .and_then(|i| nodes.get(i as usize))
            .and_then(|n| n["id"].as_str())
            .map(str::to_string)
    };
    let is_parent: std::collections::HashSet<u64> =
        nodes.iter().filter_map(|n| n["parent"].as_u64()).collect();
    for (i, n) in nodes.iter().enumerate() {
        let id = n["id"].as_str().unwrap_or_default().to_string();
        let label = label_of(&n["label"]);
        let shape = &n["target_shape"];
        let parent = id_at(&n["parent"]);
        if is_parent.contains(&(i as u64)) {
            let mut c = crate::model::Cluster {
                id,
                label,
                parent,
                ..Default::default()
            };
            if let Some(t) = shape["type"].as_str() {
                c.attrs.insert("shape".into(), t.to_string());
            }
            g.clusters.push(c);
            continue;
        }
        let kind = shape["type"].as_str().unwrap_or("rectangle").to_string();
        let idx = g.ensure_node(&id, Some(&label), &kind);
        let node = &mut g.nodes[idx];
        node.cluster = parent;
        node.attrs.insert("shape".into(), kind);
        let cols: Vec<String> = shape["columns"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| {
                let cons: Vec<&str> = c["constraint"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let mut s = format!(
                    "{} {}",
                    label_of(&c["name"]["label"]),
                    label_of(&c["type"]["label"])
                );
                if !cons.is_empty() {
                    s.push_str(&format!(" [{}]", cons.join(",")));
                }
                s
            })
            .collect();
        if !cols.is_empty() {
            node.attrs.insert("columns".into(), cols.join(", "));
        }
        for key in ["fields", "methods"] {
            let items: Vec<String> = shape[key]
                .as_array()
                .into_iter()
                .flatten()
                .map(|f| {
                    format!("{} {}", label_of(&f["name"]), label_of(&f["type"]))
                        .trim()
                        .to_string()
                })
                .collect();
            if !items.is_empty() {
                node.attrs.insert(key.into(), items.join(", "));
            }
        }
        for key in ["link", "tooltip", "icon"] {
            if let Some(s) = shape[key].as_str().filter(|s| !s.is_empty()) {
                node.attrs.insert(key.into(), s.to_string());
            }
        }
    }
    for e in v["edges"].as_array().into_iter().flatten() {
        let (Some(from), Some(to)) = (id_at(&e["source"]), id_at(&e["target"])) else {
            continue;
        };
        let directed = e["arrows"]["source"].as_bool() == Some(true)
            || e["arrows"]["target"].as_bool() == Some(true);
        let label = label_of(&e["label"]);
        let edge = g.add_edge(&from, &to, &label, directed);
        if let Some(id) = e["abs_id"].as_str() {
            edge.attrs.insert("id".into(), id.to_string());
        }
        if e["arrows"]["source"].as_bool() == Some(true)
            && e["arrows"]["target"].as_bool() == Some(true)
        {
            edge.attrs.insert("arrows".into(), "both".into());
        } else if e["arrows"]["source"].as_bool() == Some(true) {
            edge.attrs.insert("arrows".into(), "back".into());
        }
        let col = |side: &str, node: &str| -> Option<String> {
            let i = e["table_columns"][side].as_u64()?;
            let n = nodes.iter().find(|n| n["id"].as_str() == Some(node))?;
            let c = n["target_shape"]["columns"].get(i as usize)?;
            Some(label_of(&c["name"]["label"]))
        };
        if let Some(c) = col("source", &from) {
            edge.attrs.insert("from_column".into(), c);
        }
        if let Some(c) = col("target", &to) {
            edge.attrs.insert("to_column".into(), c);
        }
    }
    let boards = v["boards"].as_array().map_or(0, Vec::len);
    if boards > 0 {
        g.stats.insert("boards".into(), boards);
    }
}
