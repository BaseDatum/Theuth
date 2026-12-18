//! Edits on the mxfile DOM. Untouched XML is kept as is; the result is written
//! uncompressed (draw.io opens it) to a copy unless `in_place` is set.

use super::decode::{self, Container};
use super::dom::{Element, Node};
use super::model::{self, Kind};
use formats::{FmtError, OpResult, Output};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;

pub fn schema() -> Value {
    let target = json!({
        "id": {"type": "string", "description": "Cell id."},
        "match": {"type": "string", "description": "Case-insensitive label substring; must hit exactly one cell unless all=true."},
        "all": {"type": "boolean", "default": false, "description": "Apply to every cell matching `match`."}
    });
    let with = |extra: Value| {
        let mut p = target.as_object().unwrap().clone();
        for (k, v) in extra.as_object().unwrap() {
            p.insert(k.clone(), v.clone());
        }
        Value::Object(p)
    };
    json!({
        "type": "object",
        "description": "Apply edit operations in order and write a copy (uncompressed .drawio XML). Give `ops` as a list, or one op's fields at top level.",
        "properties": {
            "ops": {
                "type": "array",
                "items": {
                    "oneOf": [
                        {"type": "object", "description": "Set a cell's label.", "properties": with(json!({
                            "op": {"const": "set_label"}, "page": {"description": "1-based index or name; default: search all pages"},
                            "value": {"type": "string", "description": "New label (plain text; escaped when the cell is html=1)."},
                            "html": {"type": "boolean", "default": false, "description": "Value is already HTML."}})), "required": ["op", "value"]},
                        {"type": "object", "description": "Set (or remove, with value null) a style key, or replace the whole style string.", "properties": with(json!({
                            "op": {"const": "set_style"}, "page": {},
                            "key": {"type": "string", "description": "Style key, e.g. fillColor."},
                            "value": {"type": ["string", "null"], "description": "Value; null removes the key."},
                            "style": {"type": "string", "description": "Whole style string (instead of key/value)."}})), "required": ["op"]},
                        {"type": "object", "description": "Move/resize a vertex.", "properties": with(json!({
                            "op": {"const": "set_geometry"}, "page": {},
                            "x": {"type": "number"}, "y": {"type": "number"}, "width": {"type": "number"}, "height": {"type": "number"}})), "required": ["op"]},
                        {"type": "object", "description": "Set a custom data attribute (converts the cell to a UserObject if needed).", "properties": with(json!({
                            "op": {"const": "set_data"}, "page": {}, "key": {"type": "string"}, "value": {"type": ["string", "null"]}})), "required": ["op", "key"]},
                        {"type": "object", "description": "Add a vertex.", "properties": {
                            "op": {"const": "add_vertex"}, "page": {"description": "Page (default first)."},
                            "id": {"type": "string", "description": "New id (default generated)."},
                            "label": {"type": "string"}, "x": {"type": "number"}, "y": {"type": "number"},
                            "width": {"type": "number", "default": 120}, "height": {"type": "number", "default": 60},
                            "style": {"type": "string", "default": "rounded=0;whiteSpace=wrap;html=1;"},
                            "parent": {"type": "string", "description": "Parent cell id (layer or container); default first layer."}}, "required": ["op"]},
                        {"type": "object", "description": "Add an edge between two cells (ids or unique labels).", "properties": {
                            "op": {"const": "add_edge"}, "page": {},
                            "id": {"type": "string"}, "source": {"type": "string"}, "target": {"type": "string"}, "label": {"type": "string"},
                            "style": {"type": "string", "default": "edgeStyle=orthogonalEdgeStyle;rounded=0;orthogonalLoop=1;jettySize=auto;html=1;"}}, "required": ["op", "source", "target"]},
                        {"type": "object", "description": "Delete a cell, its children and the edges connected to them.", "properties": with(json!({"op": {"const": "delete"}, "page": {}})), "required": ["op"]}
                    ]
                }
            },
            "out": {"type": "string", "description": "Output path (default <stem>.edited.drawio next to the input)."},
            "in_place": {"type": "boolean", "default": false, "description": "Overwrite the input (.drawio/.xml only)."}
        }
    })
}

struct Doc {
    mxfile: Element,
    next_id: usize,
}

fn diagrams(mxfile: &mut Element) -> Vec<&mut Element> {
    mxfile
        .elements_mut()
        .filter(|e| e.name == "diagram")
        .collect()
}

fn root_of(d: &mut Element) -> Result<&mut Element, FmtError> {
    d.child_mut("mxGraphModel")
        .and_then(|m| m.child_mut("root"))
        .ok_or_else(|| FmtError::Parse("diagram without mxGraphModel/root".into()))
}

/// The page indexes an op applies to.
fn op_pages(doc: &Doc, op: &Value) -> Result<Vec<usize>, FmtError> {
    let diagram = model::build(&doc.mxfile);
    match op.get("page") {
        None | Some(Value::Null) => Ok((0..diagram.pages.len()).collect()),
        Some(v) => {
            if let Some(i) = v.as_u64() {
                if i >= 1 && (i as usize) <= diagram.pages.len() {
                    return Ok(vec![i as usize - 1]);
                }
                return Err(FmtError::Args(format!("page {i} out of range")));
            }
            let s = v.as_str().unwrap_or("");
            diagram
                .pages
                .iter()
                .find(|p| p.name == s || p.id == s)
                .map(|p| vec![p.index])
                .ok_or_else(|| FmtError::Args(format!("no page {s:?}")))
        }
    }
}

/// Matching (page, cell id) pairs for an op's id/match target.
fn targets(doc: &Doc, op: &Value) -> Result<Vec<(usize, String)>, FmtError> {
    let pages = op_pages(doc, op)?;
    let diagram = model::build(&doc.mxfile);
    let mut hits = vec![];
    if let Some(id) = op.get("id").and_then(Value::as_str) {
        for &pi in &pages {
            if diagram.pages[pi].get(id).is_some() {
                hits.push((pi, id.to_string()));
            }
        }
        if hits.is_empty() {
            return Err(FmtError::Args(format!("no cell with id {id:?}")));
        }
        if hits.len() > 1 {
            return Err(FmtError::Args(format!(
                "id {id:?} exists on several pages; pass page"
            )));
        }
        return Ok(hits);
    }
    let m = op
        .get("match")
        .and_then(Value::as_str)
        .ok_or_else(|| FmtError::Args("op needs `id` or `match`".into()))?;
    let m = model::norm(m);
    for &pi in &pages {
        for c in &diagram.pages[pi].cells {
            if matches!(c.kind, Kind::Vertex | Kind::Edge) && model::norm(&c.label).contains(&m) {
                hits.push((pi, c.id.clone()));
            }
        }
    }
    if hits.is_empty() {
        return Err(FmtError::Args(format!("no cell label contains {m:?}")));
    }
    // Prefer an exact label match when the substring is ambiguous.
    if hits.len() > 1 && op.get("all").and_then(Value::as_bool) != Some(true) {
        let exact: Vec<_> = hits
            .iter()
            .filter(|(pi, id)| {
                diagram.pages[*pi]
                    .get(id)
                    .is_some_and(|c| model::norm(&c.label) == m)
            })
            .cloned()
            .collect();
        if exact.len() == 1 {
            return Ok(exact);
        }
        let list: Vec<String> = hits
            .iter()
            .take(10)
            .map(|(pi, id)| {
                format!(
                    "{id} ({:?})",
                    diagram.pages[*pi]
                        .get(id)
                        .map(|c| c.label.as_str())
                        .unwrap_or("")
                )
            })
            .collect();
        return Err(FmtError::Args(format!(
            "match {m:?} hits {} cells; pass id or all=true: {}",
            hits.len(),
            list.join(", ")
        )));
    }
    Ok(hits)
}

/// (wrapper index or cell index in root children, whether it's a wrapper)
fn find_node(root: &mut Element, id: &str) -> Option<usize> {
    root.children
        .iter()
        .position(|n| matches!(n, Node::Element(e) if e.attr("id") == Some(id)))
}

fn with_cell<T>(
    doc: &mut Doc,
    page: usize,
    id: &str,
    f: impl FnOnce(Option<&mut Element>, &mut Element) -> T,
) -> Result<T, FmtError> {
    let mut ds = diagrams(&mut doc.mxfile);
    let d = ds
        .get_mut(page)
        .ok_or_else(|| FmtError::Args("page".into()))?;
    let root = root_of(d)?;
    let i = find_node(root, id).ok_or_else(|| FmtError::Args(format!("cell {id:?} not found")))?;
    let Node::Element(e) = &mut root.children[i] else {
        unreachable!()
    };
    if e.name == "mxCell" {
        Ok(f(None, e))
    } else {
        // UserObject / object wrapper with an inner mxCell: edit a copy of the cell, then put it back.
        let pos = e
            .children
            .iter()
            .position(|n| matches!(n, Node::Element(c) if c.name == "mxCell"))
            .ok_or_else(|| FmtError::Parse(format!("wrapper {id:?} has no mxCell")))?;
        let Node::Element(inner) = &e.children[pos] else {
            unreachable!()
        };
        let mut cell = inner.clone();
        let r = f(Some(e), &mut cell);
        e.children[pos] = Node::Element(cell);
        Ok(r)
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\n', "<br>")
}

fn set_style_key(style: &str, key: &str, value: Option<&str>) -> String {
    let mut parts: Vec<String> = style
        .split(';')
        .filter(|p| !p.trim().is_empty())
        .map(String::from)
        .collect();
    let pos = parts.iter().position(|p| {
        p.split_once('=')
            .map(|(k, _)| k.trim() == key)
            .unwrap_or(false)
    });
    match (pos, value) {
        (Some(i), Some(v)) => parts[i] = format!("{key}={v}"),
        (Some(i), None) => {
            parts.remove(i);
        }
        (None, Some(v)) => parts.push(format!("{key}={v}")),
        (None, None) => {}
    }
    let mut s = parts.join(";");
    if !s.is_empty() {
        s.push(';');
    }
    s
}

fn fresh_id(doc: &mut Doc, page: usize) -> String {
    let d = model::build(&doc.mxfile);
    loop {
        doc.next_id += 1;
        let id = format!("fmt-{}", doc.next_id);
        if d.pages[page].get(&id).is_none() {
            return id;
        }
    }
}

fn first_page(doc: &Doc, op: &Value) -> Result<usize, FmtError> {
    Ok(*op_pages(doc, op)?
        .first()
        .ok_or_else(|| FmtError::Args("file has no pages".into()))?)
}

fn resolve_ref(doc: &Doc, page: usize, r: &str) -> Result<String, FmtError> {
    let d = model::build(&doc.mxfile);
    let p = &d.pages[page];
    if p.get(r).is_some() {
        return Ok(r.to_string());
    }
    let l = model::norm(r);
    let hits: Vec<&model::Cell> = p
        .vertices()
        .filter(|c| model::norm(&c.label) == l)
        .collect();
    let hits = if hits.is_empty() {
        p.vertices()
            .filter(|c| model::norm(&c.label).contains(&l))
            .collect()
    } else {
        hits
    };
    match hits.len() {
        1 => Ok(hits[0].id.clone()),
        0 => Err(FmtError::Args(format!(
            "no vertex {r:?} on page {:?}",
            p.name
        ))),
        n => Err(FmtError::Args(format!(
            "{r:?} matches {n} vertices; use an id"
        ))),
    }
}

fn apply(doc: &mut Doc, op: &Value) -> Result<Value, FmtError> {
    let kind = op
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| FmtError::Args("each op needs \"op\"".into()))?;
    let s = |k: &str| op.get(k).and_then(Value::as_str);
    let n = |k: &str| op.get(k).and_then(Value::as_f64);
    match kind {
        "set_label" => {
            let value = s("value")
                .ok_or_else(|| FmtError::Args("set_label needs value".into()))?
                .to_string();
            let raw_html = op.get("html").and_then(Value::as_bool) == Some(true);
            let mut done = vec![];
            for (p, id) in targets(doc, op)? {
                let before = with_cell(doc, p, &id, |w, c| {
                    let html = c
                        .attr("style")
                        .map(|st| {
                            model::parse_style(st)
                                .1
                                .get("html")
                                .is_some_and(|v| v == "1")
                        })
                        .unwrap_or(false);
                    let v = if html && !raw_html {
                        html_escape(&value)
                    } else {
                        value.clone()
                    };
                    match w {
                        Some(w) => {
                            let b = w.attr("label").unwrap_or("").to_string();
                            w.set_attr("label", &v);
                            b
                        }
                        None => {
                            let b = c.attr("value").unwrap_or("").to_string();
                            c.set_attr("value", &v);
                            b
                        }
                    }
                })?;
                done.push(json!({"page": p + 1, "id": id, "before": before, "after": value}));
            }
            Ok(json!({"op": "set_label", "cells": done}))
        }
        "set_style" => {
            let mut done = vec![];
            for (p, id) in targets(doc, op)? {
                let (b, a) = with_cell(doc, p, &id, |_, c| {
                    let before = c.attr("style").unwrap_or("").to_string();
                    let after = match (s("style"), s("key")) {
                        (Some(st), _) => st.to_string(),
                        (None, Some(k)) => set_style_key(&before, k, s("value")),
                        (None, None) => before.clone(),
                    };
                    c.set_attr("style", &after);
                    (before, after)
                })?;
                if s("style").is_none() && s("key").is_none() {
                    return Err(FmtError::Args(
                        "set_style needs key (+value) or style".into(),
                    ));
                }
                done.push(json!({"page": p + 1, "id": id, "before": b, "after": a}));
            }
            Ok(json!({"op": "set_style", "cells": done}))
        }
        "set_geometry" => {
            let mut done = vec![];
            for (p, id) in targets(doc, op)? {
                with_cell(doc, p, &id, |_, c| {
                    if c.child("mxGeometry").is_none() {
                        let mut g = Element::new("mxGeometry");
                        g.set_attr("as", "geometry");
                        c.children.push(Node::Element(g));
                    }
                    let g = c.child_mut("mxGeometry").unwrap();
                    for (k, a) in [
                        ("x", "x"),
                        ("y", "y"),
                        ("width", "width"),
                        ("height", "height"),
                    ] {
                        if let Some(v) = n(k) {
                            g.set_attr(a, &fmt_num(v));
                        }
                    }
                })?;
                done.push(json!({"page": p + 1, "id": id}));
            }
            Ok(json!({"op": "set_geometry", "cells": done}))
        }
        "set_data" => {
            let key = s("key")
                .ok_or_else(|| FmtError::Args("set_data needs key".into()))?
                .to_string();
            if matches!(key.as_str(), "id" | "label") {
                return Err(FmtError::Args(
                    "use set_label for the label; ids cannot be changed".into(),
                ));
            }
            let mut done = vec![];
            for (p, id) in targets(doc, op)? {
                // Promote a plain mxCell to a UserObject so it can carry data.
                {
                    let mut ds = diagrams(&mut doc.mxfile);
                    let root = root_of(ds[p])?;
                    let i = find_node(root, &id)
                        .ok_or_else(|| FmtError::Args(format!("cell {id:?} not found")))?;
                    if let Node::Element(e) = &mut root.children[i]
                        && e.name == "mxCell"
                    {
                        let mut cell = std::mem::take(e);
                        let mut w = Element::new("UserObject");
                        w.set_attr("label", cell.attr("value").unwrap_or(""));
                        w.set_attr("id", &id);
                        cell.remove_attr("value");
                        cell.remove_attr("id");
                        w.children.push(Node::Element(cell));
                        *e = w;
                    }
                }
                with_cell(doc, p, &id, |w, _| {
                    let w = w.expect("wrapper");
                    match s("value") {
                        Some(v) => w.set_attr(&key, v),
                        None => w.remove_attr(&key),
                    }
                })?;
                done.push(json!({"page": p + 1, "id": id, "key": key, "value": s("value")}));
            }
            Ok(json!({"op": "set_data", "cells": done}))
        }
        "add_vertex" => {
            let p = first_page(doc, op)?;
            let id = match s("id") {
                Some(i) => i.to_string(),
                None => fresh_id(doc, p),
            };
            let d = model::build(&doc.mxfile);
            if d.pages[p].get(&id).is_some() {
                return Err(FmtError::Args(format!("id {id:?} already exists")));
            }
            let parent = match s("parent") {
                Some(pr) => resolve_ref(doc, p, pr)?,
                None => d.pages[p]
                    .layers()
                    .next()
                    .map(|l| l.id.clone())
                    .ok_or_else(|| FmtError::Parse("page has no layer".into()))?,
            };
            let style = s("style").unwrap_or("rounded=0;whiteSpace=wrap;html=1;");
            let label = s("label").unwrap_or("");
            let html = model::parse_style(style)
                .1
                .get("html")
                .is_some_and(|v| v == "1");
            let mut c = Element::new("mxCell");
            c.set_attr("id", &id);
            c.set_attr(
                "value",
                &if html {
                    html_escape(label)
                } else {
                    label.to_string()
                },
            );
            c.set_attr("style", style);
            c.set_attr("vertex", "1");
            c.set_attr("parent", &parent);
            let mut g = Element::new("mxGeometry");
            g.set_attr("x", &fmt_num(n("x").unwrap_or(0.0)));
            g.set_attr("y", &fmt_num(n("y").unwrap_or(0.0)));
            g.set_attr("width", &fmt_num(n("width").unwrap_or(120.0)));
            g.set_attr("height", &fmt_num(n("height").unwrap_or(60.0)));
            g.set_attr("as", "geometry");
            c.children.push(Node::Element(g));
            let mut ds = diagrams(&mut doc.mxfile);
            root_of(ds[p])?.children.push(Node::Element(c));
            Ok(json!({"op": "add_vertex", "page": p + 1, "id": id, "parent": parent}))
        }
        "add_edge" => {
            let p = first_page(doc, op)?;
            let src = resolve_ref(
                doc,
                p,
                s("source").ok_or_else(|| FmtError::Args("add_edge needs source".into()))?,
            )?;
            let dst = resolve_ref(
                doc,
                p,
                s("target").ok_or_else(|| FmtError::Args("add_edge needs target".into()))?,
            )?;
            let id = match s("id") {
                Some(i) => i.to_string(),
                None => fresh_id(doc, p),
            };
            let d = model::build(&doc.mxfile);
            if d.pages[p].get(&id).is_some() {
                return Err(FmtError::Args(format!("id {id:?} already exists")));
            }
            let parent = d.pages[p]
                .layers()
                .next()
                .map(|l| l.id.clone())
                .ok_or_else(|| FmtError::Parse("page has no layer".into()))?;
            let mut c = Element::new("mxCell");
            c.set_attr("id", &id);
            c.set_attr("value", &html_escape(s("label").unwrap_or("")));
            c.set_attr("style", s("style").unwrap_or("edgeStyle=orthogonalEdgeStyle;rounded=0;orthogonalLoop=1;jettySize=auto;html=1;"));
            c.set_attr("edge", "1");
            c.set_attr("parent", &parent);
            c.set_attr("source", &src);
            c.set_attr("target", &dst);
            let mut g = Element::new("mxGeometry");
            g.set_attr("relative", "1");
            g.set_attr("as", "geometry");
            c.children.push(Node::Element(g));
            let mut ds = diagrams(&mut doc.mxfile);
            root_of(ds[p])?.children.push(Node::Element(c));
            Ok(json!({"op": "add_edge", "page": p + 1, "id": id, "source": src, "target": dst}))
        }
        "delete" => {
            let mut done = vec![];
            for (p, id) in targets(doc, op)? {
                let d = model::build(&doc.mxfile);
                let page = &d.pages[p];
                if page
                    .get(&id)
                    .is_some_and(|c| matches!(c.kind, Kind::Root | Kind::Layer))
                    && page.layers().count() <= 1
                {
                    return Err(FmtError::Args("refusing to delete the only layer".into()));
                }
                let mut gone: HashSet<String> = HashSet::from([id.clone()]);
                loop {
                    let before = gone.len();
                    for c in &page.cells {
                        let attached = c.parent.as_ref().is_some_and(|x| gone.contains(x))
                            || c.source.as_ref().is_some_and(|x| gone.contains(x))
                            || c.target.as_ref().is_some_and(|x| gone.contains(x));
                        if attached {
                            gone.insert(c.id.clone());
                        }
                    }
                    if gone.len() == before {
                        break;
                    }
                }
                let mut ds = diagrams(&mut doc.mxfile);
                let root = root_of(ds[p])?;
                root.children.retain(|n| !matches!(n, Node::Element(e) if e.attr("id").is_some_and(|i| gone.contains(i))));
                let mut ids: Vec<String> = gone.into_iter().collect();
                ids.sort();
                done.push(json!({"page": p + 1, "id": id, "deleted": ids}));
            }
            Ok(json!({"op": "delete", "cells": done}))
        }
        other => Err(FmtError::Args(format!(
            "unknown op {other:?}; ops: set_label, set_style, set_geometry, set_data, add_vertex, add_edge, delete"
        ))),
    }
}

fn fmt_num(v: f64) -> String {
    if v == v.trunc() {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

pub fn run(path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let file = decode::load(path)?;
    let ops: Vec<Value> = match args.get("ops") {
        Some(Value::Array(a)) => a.clone(),
        Some(_) => return Err(FmtError::Args("ops must be an array".into())),
        None if args.get("op").is_some() => vec![args.clone()],
        None => {
            return Err(FmtError::Args(
                "give `ops` (array) or a single op with \"op\"".into(),
            ));
        }
    };
    if ops.is_empty() {
        return Err(FmtError::Args("ops is empty".into()));
    }
    let mut doc = Doc {
        mxfile: file.mxfile,
        next_id: 0,
    };
    let mut applied = vec![];
    for op in &ops {
        applied.push(apply(&mut doc, op)?);
    }
    let mut out = formats::edit_target(path, args);
    let in_place =
        args.get("in_place").and_then(Value::as_bool) == Some(true) && args.get("out").is_none();
    if file.container != Container::Xml {
        if in_place {
            return Err(FmtError::Args("in_place is only allowed for .drawio/.xml files; this model is embedded in an image, so the edit is written as .drawio".into()));
        }
        if args.get("out").is_none() {
            out = out.with_extension("drawio");
        }
    }
    let xml = decode::to_drawio_xml(&doc.mxfile);
    // Validate before writing: the result must load again.
    decode::load_bytes(xml.as_bytes())?;
    std::fs::write(&out, xml)?;
    Ok(OpResult {
        summary: json!({"written": out, "applied": applied, "compressed": false}),
        outputs: vec![Output::file(out)],
        truncated: false,
    })
}
