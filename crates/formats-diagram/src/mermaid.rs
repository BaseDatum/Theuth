//! Mermaid via merman: its typed semantic model for structure, its Dagre layout and resvg-safe SVG for rendering.
//! Also reads ```mermaid fenced blocks out of Markdown files.

use crate::model::{Diagnostic, Graph};
use crate::{Backend, Theme, guarded, read_text};
use formats::{FmtError, FormatInfo, Op};
use merman::model::semantic::SemanticDiagramModel;
use merman::{OperationControl, RenderError, Renderer};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::LazyLock;

pub struct Mermaid;

static INFO: FormatInfo = FormatInfo {
    id: "mermaid",
    name: "Mermaid",
    family: "diagram",
    extensions: &["mmd", "mermaid", "md", "markdown"],
    used_for: "Diagrams written as text in docs and READMEs: flowcharts, sequence, class, state, ER, gantt, pie, mindmap, git graphs (also ```mermaid blocks inside Markdown).",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["svg", "png", "json", "dot"],
};

const HEADERS: &[&str] = &[
    "flowchart",
    "graph",
    "sequencediagram",
    "classdiagram",
    "statediagram",
    "erdiagram",
    "gantt",
    "pie",
    "mindmap",
    "gitgraph",
    "journey",
    "timeline",
    "quadrantchart",
    "requirementdiagram",
    "kanban",
    "xychart",
    "block",
    "architecture",
    "c4context",
    "c4container",
    "c4component",
    "c4dynamic",
    "c4deployment",
];

/// The first meaningful line (after front matter, comments and directives), lowercased.
fn header_word(src: &str) -> Option<String> {
    let mut lines = src.lines().map(str::trim).peekable();
    if lines.peek() == Some(&"---") {
        lines.next();
        for l in lines.by_ref() {
            if l == "---" {
                break;
            }
        }
    }
    lines
        .find(|l| !l.is_empty() && !l.starts_with("%%"))
        .map(|l| {
            l.split(|c: char| c.is_whitespace() || c == '-' || c == ':')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
        })
}

/// Fenced ```mermaid blocks of a Markdown document: (first line of the body, 1-based; body).
pub(crate) fn fenced_blocks(md: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut cur: Option<(usize, String, String)> = None;
    for (i, line) in md.lines().enumerate() {
        let t = line.trim_start();
        match &mut cur {
            None => {
                let fence: String = t.chars().take_while(|&c| c == '`' || c == '~').collect();
                if fence.len() >= 3
                    && fence
                        .chars()
                        .all(|c| c == fence.chars().next().unwrap_or('`'))
                {
                    let info = t[fence.len()..].trim().to_ascii_lowercase();
                    let lang = info
                        .split(|c: char| c.is_whitespace() || c == '{')
                        .next()
                        .unwrap_or("");
                    if lang == "mermaid" || lang == "mermaid-example" {
                        cur = Some((i + 2, fence, String::new()));
                    }
                }
            }
            Some((start, fence, body)) => {
                if t.starts_with(fence.as_str())
                    && t.trim_end().chars().all(|c| c == '`' || c == '~')
                {
                    out.push((*start, std::mem::take(body)));
                    cur = None;
                } else {
                    body.push_str(line);
                    body.push('\n');
                }
            }
        }
    }
    out
}

fn is_markdown(path: &Path) -> bool {
    matches!(formats::ext_of(path).as_str(), "md" | "markdown")
}

impl Backend for Mermaid {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let text = String::from_utf8_lossy(head);
        let ext = formats::ext_of(path);
        if ext == "md" || ext == "markdown" {
            // Markdown belongs to other formats unless it carries a mermaid block.
            return if text.contains("```mermaid") || text.contains("~~~mermaid") {
                70
            } else {
                0
            };
        }
        let known = header_word(&text).is_some_and(|w| HEADERS.contains(&w.as_str()));
        match (ext.as_str(), known) {
            ("mmd" | "mermaid", true) => 100,
            ("mmd" | "mermaid", false) => 70,
            (_, true) => 30,
            _ => 0,
        }
    }

    fn source(&self, path: &Path, args: &Value) -> Result<String, FmtError> {
        let text = read_text(path)?;
        if !is_markdown(path) {
            return Ok(text);
        }
        let blocks = fenced_blocks(&text);
        let idx = args.get("block").and_then(Value::as_u64).unwrap_or(0) as usize;
        if blocks.is_empty() {
            return Err(FmtError::Parse(
                "no ```mermaid fenced block in this Markdown file".into(),
            ));
        }
        blocks
            .into_iter()
            .nth(idx)
            .map(|(_, b)| b)
            .ok_or_else(|| FmtError::Args(format!("block {idx} out of range")))
    }

    fn file_facts(&self, path: &Path) -> Option<Value> {
        if !is_markdown(path) {
            return None;
        }
        let text = read_text(path).ok()?;
        let blocks: Vec<Value> = fenced_blocks(&text)
            .iter()
            .enumerate()
            .map(|(i, (line, body))| {
                json!({"block": i, "line": line, "diagram_type": parse(body).diagram_type, "lines": body.lines().count()})
            })
            .collect();
        Some(json!({"markdown_blocks": blocks}))
    }

    fn parse(&self, src: &str) -> Graph {
        parse(src)
    }

    fn render_svg(&self, src: &str, theme: Theme) -> Result<(String, bool), FmtError> {
        let src = if theme == Theme::Dark
            && !src.contains("%%{init")
            && !src.trim_start().starts_with("---")
        {
            format!("%%{{init: {{\"theme\": \"dark\"}}}}%%\n{src}")
        } else {
            src.to_string()
        };
        let svg = guarded("mermaid render", || RENDERER.render_svg(&src))?
            .map_err(|e| render_err(&src, e))?;
        Ok((svg.svg().to_string(), theme == Theme::Dark))
    }
}

static RENDERER: LazyLock<Renderer> = LazyLock::new(|| {
    Renderer::builder()
        .with_svg_pipeline(merman::svg::SvgPipeline::resvg_safe())
        .build()
        .unwrap_or_default()
});

fn line_of(src: &str, byte: usize) -> usize {
    src.as_bytes()[..byte.min(src.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

fn render_err(src: &str, e: RenderError) -> FmtError {
    match e {
        RenderError::NoDiagram => FmtError::Parse("no Mermaid diagram detected".into()),
        RenderError::Parse(d) => {
            let line = d
                .terminal_diagnostic_details()
                .span
                .map(|s| line_of(src, s.start));
            FmtError::Parse(match line {
                Some(l) => format!("line {l}: {}", d.terminal_safe_message()),
                None => d.terminal_safe_message(),
            })
        }
        other => FmtError::Other(format!("mermaid: {other}")),
    }
}

pub(crate) fn parse(src: &str) -> Graph {
    let mut g = Graph::new(&header_word(src).unwrap_or_default(), true);
    let parsed = guarded("mermaid parse", || {
        RENDERER.parse_semantic(src, OperationControl::new())
    });
    let artifact = match parsed {
        Err(e) => {
            g.errors.push(Diagnostic {
                line: None,
                message: e.to_string(),
            });
            return g;
        }
        Ok(Err(RenderError::Parse(d))) => {
            let line = d
                .terminal_diagnostic_details()
                .span
                .map(|s| line_of(src, s.start));
            g.errors.push(Diagnostic {
                line,
                message: d.terminal_safe_message(),
            });
            return g;
        }
        Ok(Err(e)) => {
            g.errors.push(Diagnostic {
                line: None,
                message: e.to_string(),
            });
            return g;
        }
        Ok(Ok(None)) => {
            g.errors.push(Diagnostic {
                line: None,
                message: "no Mermaid diagram detected".into(),
            });
            return g;
        }
        Ok(Ok(Some(a))) => a,
    };
    g.diagram_type = artifact.diagram_type().to_string();
    g.title = artifact.metadata().title.clone();
    let model = model_json(artifact.model());
    extract(&mut g, &model);
    g
}

/// The typed model as JSON (every family model is `Serialize`).
pub(crate) fn model_json(m: &SemanticDiagramModel) -> Value {
    let v = match m {
        SemanticDiagramModel::Flowchart(x) => serde_json::to_value(x),
        SemanticDiagramModel::Sequence(x) => serde_json::to_value(x),
        SemanticDiagramModel::State(x) => {
            Ok(json!({"direction": x.direction, "nodes": x.nodes, "edges": x.edges}))
        }
        SemanticDiagramModel::Class(x) => serde_json::to_value(x),
        SemanticDiagramModel::Er(x) => serde_json::to_value(x),
        SemanticDiagramModel::Mindmap(x) => serde_json::to_value(x),
        SemanticDiagramModel::Pie(x) => serde_json::to_value(x),
        SemanticDiagramModel::Gantt(x) => serde_json::to_value(x),
        SemanticDiagramModel::GitGraph(x) => serde_json::to_value(x),
        SemanticDiagramModel::Journey(x) => serde_json::to_value(x),
        SemanticDiagramModel::Timeline(x) => serde_json::to_value(x),
        SemanticDiagramModel::Requirement(x) => serde_json::to_value(x),
        SemanticDiagramModel::Kanban(x) => serde_json::to_value(x),
        SemanticDiagramModel::Block(x) => serde_json::to_value(x),
        SemanticDiagramModel::C4(x) => serde_json::to_value(x),
        SemanticDiagramModel::Architecture(x) => serde_json::to_value(x),
        SemanticDiagramModel::QuadrantChart(x) => serde_json::to_value(x),
        SemanticDiagramModel::XyChart(x) => serde_json::to_value(x),
        _ => Ok(Value::Null),
    };
    v.unwrap_or(Value::Null)
}

fn st(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Object(o) => o
            .get("text")
            .or_else(|| o.get("label"))
            .map(st)
            .unwrap_or_default(),
        other => other.to_string(),
    }
}

fn set_attr(attrs: &mut std::collections::BTreeMap<String, String>, k: &str, v: &Value) {
    let s = match v {
        Value::Array(a) if a.is_empty() => return,
        Value::Array(a) => a.iter().map(st).collect::<Vec<_>>().join(", "),
        other => st(other),
    };
    if !s.is_empty() {
        attrs.insert(k.to_string(), s);
    }
}

fn extract(g: &mut Graph, m: &Value) {
    let ty = g.diagram_type.to_ascii_lowercase();
    if let Some(d) = m.get("direction").and_then(Value::as_str) {
        g.attrs.insert("direction".into(), d.to_string());
    }
    if g.title.is_none() {
        g.title = m.get("title").and_then(Value::as_str).map(str::to_string);
    }
    match () {
        _ if ty.starts_with("flowchart") || ty == "graph" => flowchart(g, m),
        _ if ty == "sequence" => sequence(g, m),
        _ if ty.starts_with("class") => class(g, m),
        _ if ty.starts_with("state") => state(g, m),
        _ if ty == "er" => er(g, m),
        _ if ty == "mindmap" => mindmap(g, m),
        _ if ty == "pie" => {
            g.directed = false;
            for (i, s) in m["sections"].as_array().into_iter().flatten().enumerate() {
                let label = st(&s["label"]);
                let n = g.ensure_node(&format!("slice{i}"), Some(&label), "slice");
                set_attr(&mut g.nodes[n].attrs, "value", &s["value"]);
            }
        }
        _ => {}
    }
    // Sizes of the model's top-level collections, useful for families that are not graphs (gantt, journey, ...).
    if let Some(o) = m.as_object() {
        for (k, v) in o {
            let n = match v {
                Value::Array(a) => a.len(),
                Value::Object(o) if !o.is_empty() && o.values().all(Value::is_object) => o.len(),
                _ => continue,
            };
            if n > 0 {
                g.stats.insert(k.clone(), n);
            }
        }
    }
}

fn flowchart(g: &mut Graph, m: &Value) {
    let subgraphs: Vec<&Value> = m["subgraphs"].as_array().into_iter().flatten().collect();
    let sub_ids: Vec<String> = subgraphs.iter().map(|s| st(&s["id"])).collect();
    let members = |s: &Value| -> Vec<String> {
        s["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(st)
            .collect()
    };
    for s in &subgraphs {
        let id = st(&s["id"]);
        // Parent: the smallest other subgraph listing this one as a member.
        let parent = subgraphs
            .iter()
            .filter(|p| members(p).contains(&id))
            .min_by_key(|p| members(p).len())
            .map(|p| st(&p["id"]));
        let mut c = crate::model::Cluster {
            id: id.clone(),
            label: st(&s["title"]),
            parent,
            ..Default::default()
        };
        set_attr(&mut c.attrs, "direction", &s["dir"]);
        g.clusters.push(c);
    }
    for n in m["nodes"].as_array().into_iter().flatten() {
        let id = st(&n["id"]);
        if sub_ids.contains(&id) {
            continue;
        }
        let label = st(&n["label"]);
        let i = g.ensure_node(&id, Some(&label), "node");
        let node = &mut g.nodes[i];
        set_attr(&mut node.attrs, "shape", &n["shape"]);
        set_attr(&mut node.attrs, "classes", &n["classes"]);
        set_attr(&mut node.attrs, "style", &n["styles"]);
        set_attr(&mut node.attrs, "link", &n["link"]);
        node.cluster = subgraphs
            .iter()
            .filter(|s| members(s).contains(&id))
            .min_by_key(|s| members(s).len())
            .map(|s| st(&s["id"]));
    }
    for e in m["edges"].as_array().into_iter().flatten() {
        let label = st(&e["label"]);
        let directed = st(&e["endMarker"]) != "none" || st(&e["startMarker"]) != "none";
        let edge = g.add_edge(&st(&e["from"]), &st(&e["to"]), &label, directed);
        set_attr(&mut edge.attrs, "arrow", &e["arrow"]);
        set_attr(&mut edge.attrs, "stroke", &e["stroke"]);
        set_attr(&mut edge.attrs, "type", &e["type"]);
    }
}

/// Mermaid's sequence LINETYPE values that are messages between two participants.
const SEQ_MESSAGES: &[i64] = &[0, 1, 3, 4, 5, 6, 24, 25, 33, 34];
const SEQ_NOTE: i64 = 2;
const SEQ_BLOCKS: &[(i64, &str)] = &[
    (10, "loop"),
    (12, "alt"),
    (15, "opt"),
    (19, "par"),
    (27, "critical"),
    (30, "break"),
    (22, "rect"),
];

fn sequence(g: &mut Graph, m: &Value) {
    let order: Vec<String> = m["actorOrder"]
        .as_array()
        .into_iter()
        .flatten()
        .map(st)
        .collect();
    for id in &order {
        let a = &m["actors"][id];
        let label = st(&a["description"]);
        let kind = st(&a["type"]);
        let i = g.ensure_node(
            id,
            Some(&label),
            if kind.is_empty() {
                "participant"
            } else {
                &kind
            },
        );
        set_attr(&mut g.nodes[i].attrs, "type", &a["type"]);
    }
    for (bi, b) in m["boxes"].as_array().into_iter().flatten().enumerate() {
        let id = format!("box{bi}");
        let label = st(&b["name"]);
        g.clusters.push(crate::model::Cluster {
            id: id.clone(),
            label,
            ..Default::default()
        });
        for a in b["actorKeys"].as_array().into_iter().flatten() {
            if let Some(n) = g.nodes.iter_mut().find(|n| n.id == st(a)) {
                n.cluster = Some(id.clone());
            }
        }
    }
    let mut notes = 0;
    let mut seq = 0;
    for msg in m["messages"].as_array().into_iter().flatten() {
        let t = msg["type"].as_i64().unwrap_or(-1);
        if t == SEQ_NOTE {
            notes += 1;
            continue;
        }
        if let Some((_, name)) = SEQ_BLOCKS.iter().find(|(k, _)| *k == t) {
            *g.stats.entry(format!("{name}_blocks")).or_default() += 1;
            continue;
        }
        if !SEQ_MESSAGES.contains(&t) {
            continue;
        }
        let (Some(from), Some(to)) = (msg["from"].as_str(), msg["to"].as_str()) else {
            continue;
        };
        seq += 1;
        let label = st(&msg["message"]);
        let e = g.add_edge(from, to, &label, true);
        e.attrs.insert("seq".into(), seq.to_string());
        let style = match t {
            1 | 4 | 6 | 25 | 34 => "dotted",
            _ => "solid",
        };
        e.attrs.insert("line".into(), style.into());
        if msg["activate"].as_bool() == Some(true) {
            e.attrs.insert("activate".into(), "true".into());
        }
    }
    if notes > 0 {
        g.stats.insert("notes".into(), notes);
    }
}

fn class(g: &mut Graph, m: &Value) {
    if let Some(classes) = m["classes"].as_object() {
        for (id, c) in classes {
            let label = st(&c["label"]);
            let i = g.ensure_node(id, Some(&label), "class");
            let node = &mut g.nodes[i];
            let members: Vec<Value> = c["members"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|x| x["displayText"].clone())
                .collect();
            let methods: Vec<Value> = c["methods"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|x| x["displayText"].clone())
                .collect();
            set_attr(&mut node.attrs, "attributes", &Value::Array(members));
            set_attr(&mut node.attrs, "methods", &Value::Array(methods));
            set_attr(&mut node.attrs, "annotations", &c["annotations"]);
        }
    }
    if let Some(ns) = m["namespaces"].as_object() {
        for (id, n) in ns {
            g.clusters.push(crate::model::Cluster {
                id: id.clone(),
                label: id.clone(),
                ..Default::default()
            });
            let members: Vec<String> = match &n["classes"] {
                Value::Object(o) => o.keys().cloned().collect(),
                Value::Array(a) => a.iter().map(st).collect(),
                _ => vec![],
            };
            for c in members {
                if let Some(node) = g.nodes.iter_mut().find(|x| x.id == c) {
                    node.cluster = Some(id.clone());
                }
            }
        }
    }
    for r in m["relations"].as_array().into_iter().flatten() {
        let rel = &r["relation"];
        let kind = |t: i64| match t {
            0 => "aggregation",
            1 => "extension",
            2 => "composition",
            3 => "dependency",
            4 => "lollipop",
            _ => "",
        };
        let t1 = rel["type1"].as_i64().unwrap_or(-1);
        let t2 = rel["type2"].as_i64().unwrap_or(-1);
        let e = g.add_edge(
            &st(&r["id1"]),
            &st(&r["id2"]),
            &st(&r["title"]),
            t1 >= 0 || t2 >= 0,
        );
        let k = [kind(t1), kind(t2)]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("/");
        e.attrs.insert(
            "relation".into(),
            if k.is_empty() {
                "association".into()
            } else {
                k
            },
        );
        e.attrs.insert(
            "line".into(),
            if rel["lineType"].as_i64() == Some(1) {
                "dotted"
            } else {
                "solid"
            }
            .into(),
        );
        set_attr(&mut e.attrs, "cardinality_from", &r["relationTitle1"]);
        set_attr(&mut e.attrs, "cardinality_to", &r["relationTitle2"]);
    }
    if let Some(n) = m["notes"].as_array().filter(|a| !a.is_empty()) {
        g.stats.insert("notes".into(), n.len());
    }
}

fn state(g: &mut Graph, m: &Value) {
    let nodes: Vec<&Value> = m["nodes"].as_array().into_iter().flatten().collect();
    for n in &nodes {
        if n["isGroup"].as_bool() == Some(true) {
            let id = st(&n["id"]);
            let label = st(&n["label"]);
            let label = if label.is_empty() {
                "(concurrent region)".to_string()
            } else {
                label
            };
            g.clusters.push(crate::model::Cluster {
                id,
                label,
                parent: n["parentId"].as_str().map(str::to_string),
                ..Default::default()
            });
        }
    }
    for n in &nodes {
        if n["isGroup"].as_bool() == Some(true) {
            continue;
        }
        let id = st(&n["id"]);
        let shape = st(&n["shape"]);
        let (kind, label) = match shape.as_str() {
            "stateStart" => ("start", "[*]".to_string()),
            "stateEnd" => ("end", "[*]".to_string()),
            "note" => ("note", st(&n["label"])),
            "fork" | "join" | "choice" => (shape.as_str(), id.clone()),
            _ => ("state", st(&n["label"])),
        };
        let kind = kind.to_string();
        let i = g.ensure_node(&id, Some(&label), &kind);
        let node = &mut g.nodes[i];
        node.cluster = n["parentId"].as_str().map(str::to_string);
        set_attr(&mut node.attrs, "description", &n["description"]);
        set_attr(&mut node.attrs, "shape", &n["shape"]);
    }
    for e in m["edges"].as_array().into_iter().flatten() {
        if st(&e["classes"]).contains("note-edge") {
            continue;
        }
        g.add_edge(&st(&e["start"]), &st(&e["end"]), &st(&e["label"]), true);
    }
}

fn er(g: &mut Graph, m: &Value) {
    g.directed = false;
    let mut by_internal = std::collections::HashMap::new();
    if let Some(ents) = m["entities"].as_object() {
        for (name, e) in ents {
            by_internal.insert(st(&e["id"]), name.clone());
            let alias = st(&e["alias"]);
            let label = if alias.is_empty() {
                name.clone()
            } else {
                alias
            };
            let i = g.ensure_node(name, Some(&label), "entity");
            let attrs: Vec<Value> = e["attributes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|a| {
                    let keys: Vec<String> =
                        a["keys"].as_array().into_iter().flatten().map(st).collect();
                    let mut s = format!("{} {}", st(&a["type"]), st(&a["name"]));
                    if !keys.is_empty() {
                        s.push_str(&format!(" [{}]", keys.join(",")));
                    }
                    json!(s)
                })
                .collect();
            set_attr(&mut g.nodes[i].attrs, "attributes", &Value::Array(attrs));
        }
    }
    for r in m["relationships"].as_array().into_iter().flatten() {
        let a = st(&r["entityA"]);
        let b = st(&r["entityB"]);
        let a = by_internal.get(&a).cloned().unwrap_or(a);
        let b = by_internal.get(&b).cloned().unwrap_or(b);
        let e = g.add_edge(&a, &b, &st(&r["roleA"]), false);
        set_attr(&mut e.attrs, "cardinality_a", &r["relSpec"]["cardA"]);
        set_attr(&mut e.attrs, "cardinality_b", &r["relSpec"]["cardB"]);
        set_attr(&mut e.attrs, "rel_type", &r["relSpec"]["relType"]);
    }
}

fn mindmap(g: &mut Graph, m: &Value) {
    g.directed = false;
    let nodes: Vec<&Value> = m["nodes"].as_array().into_iter().flatten().collect();
    let id_of = |n: &Value| st(&n["node_id"]);
    for n in &nodes {
        let i = g.ensure_node(
            &id_of(n),
            Some(&st(&n["descr"])),
            if n["is_root"].as_bool() == Some(true) {
                "root"
            } else {
                "idea"
            },
        );
        set_attr(&mut g.nodes[i].attrs, "icon", &n["icon"]);
        set_attr(&mut g.nodes[i].attrs, "level", &n["level"]);
    }
    for n in &nodes {
        for c in n["children"].as_array().into_iter().flatten() {
            if let Some(child) = c
                .as_u64()
                .and_then(|c| nodes.iter().find(|x| x["id"].as_u64() == Some(c)))
            {
                g.add_edge(&id_of(n), &id_of(child), "", false);
            }
        }
    }
}
