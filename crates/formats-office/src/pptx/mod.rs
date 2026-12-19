//! PowerPoint: create, template fill, edit (ppt-rs), read pptx/potx/potm/ppsx. Lane pptx owns this directory.
//!
//! Create without a template goes through ppt-rs's generator. Template create, read and every edit op work on the
//! OPC package directly (zip + string-level XML): parts an op does not touch are raw-copied, so they stay byte for
//! byte (a `.pptm`'s `vbaProject.bin` included).

use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, Registry};
use serde_json::{Value, json};

use crate::CreateReport;

mod build;
mod chart;
mod pkg;
mod read;
mod slides;
mod text;

use pkg::Pkg;
use slides::SlideSpec;

/// Register this lane's formats.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(Pptx));
}

const OUT_EXTS: &[&str] = &["pptx", "pptm", "potx", "potm", "ppsx", "ppsm"];
const TOP_KEYS: &[&str] = &[
    "template",
    "properties",
    "size",
    "slides",
    "fill",
    "notes_default",
    "keep_template_slides",
    "title",
];

/// Write a new file at `out` from `spec`.
pub fn create(spec: &Value, out: &Path) -> Result<CreateReport, FmtError> {
    let o = spec
        .as_object()
        .ok_or_else(|| FmtError::Args("pptx spec must be a JSON object".into()))?;
    let mut warn = Vec::new();
    for k in o.keys() {
        if !TOP_KEYS.contains(&k.as_str()) {
            warn.push(format!("unknown key `{k}` ignored"));
        }
    }
    let ext = formats::ext_of(out);
    if !OUT_EXTS.contains(&ext.as_str()) {
        return Err(FmtError::Args(format!(
            "output must end in one of {OUT_EXTS:?}, got {}",
            out.display()
        )));
    }
    let slides_v = match o.get("slides") {
        Some(Value::Array(a)) => a.clone(),
        None | Some(Value::Null) => Vec::new(),
        Some(_) => {
            return Err(FmtError::Args(
                "`slides` must be an array of slide objects".into(),
            ));
        }
    };
    let notes_default = o.get("notes_default").and_then(Value::as_str);
    let mut specs = Vec::with_capacity(slides_v.len());
    for (i, s) in slides_v.iter().enumerate() {
        let mut sp = SlideSpec::parse(s, &format!("slides[{i}]"), &mut warn)?;
        if sp.notes.is_none() {
            sp.notes = notes_default.map(str::to_string);
        }
        specs.push(sp);
    }
    let props = o.get("properties").cloned().unwrap_or(json!({}));
    let title = props
        .get("title")
        .and_then(Value::as_str)
        .or_else(|| o.get("title").and_then(Value::as_str))
        .or_else(|| specs.first().and_then(|s| s.title.as_deref()))
        .unwrap_or("")
        .to_string();
    let author = props.get("author").and_then(Value::as_str);
    let fill = fill_values(o.get("fill"))?;

    let (bytes, template_slides) = if let Some(t) = o.get("template").and_then(Value::as_str) {
        let tbytes = std::fs::read(t).map_err(|e| FmtError::Args(format!("template {t}: {e}")))?;
        let mut p = Pkg::open(tbytes)?;
        if o.contains_key("size") {
            warn.push(
                "`size` is ignored with a template (the template's slide size is used)".into(),
            );
        }
        let keep = o
            .get("keep_template_slides")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let mut kept = 0;
        if keep {
            kept = p.slides()?.len();
        } else {
            while !p.slides()?.is_empty() {
                slides::remove_slide(&mut p, 1)?;
            }
        }
        for s in &specs {
            slides::add_slide(&mut p, s, None, &mut warn)?;
        }
        if !fill.is_empty() {
            for (k, v) in &fill {
                slides::replace_all(&mut p, &format!("{{{{{k}}}}}"), v, true, true)?;
            }
        }
        build::set_properties(
            &mut p,
            Some(&title).filter(|t| !t.is_empty()).map(String::as_str),
            author,
        )?;
        p.set_main_content_type(&ext);
        (p.finish()?, kept)
    } else {
        if specs.is_empty() {
            return Err(FmtError::Args(
                "`slides` is empty and no `template` was given".into(),
            ));
        }
        let wide = match o.get("size").and_then(Value::as_str) {
            None | Some("16:9") => true,
            Some("4:3") => false,
            Some(other) => {
                return Err(FmtError::Args(format!(
                    "`size` must be \"16:9\" or \"4:3\", got {other:?}"
                )));
            }
        };
        let mut b = build::create(&title, &specs, wide, author, &ext, &mut warn)?;
        if !fill.is_empty() {
            let mut p = Pkg::open(b)?;
            for (k, v) in &fill {
                slides::replace_all(&mut p, &format!("{{{{{k}}}}}"), v, true, true)?;
            }
            b = p.finish()?;
        }
        (b, 0)
    };
    std::fs::write(out, &bytes)?;
    let mut p = Pkg::open(bytes)?;
    let read = read::read_slides(&mut p)?;
    Ok(CreateReport {
        summary: json!({
            "path": out.display().to_string(),
            "slides": read.len(),
            "template_slides": template_slides,
            "titles": read.iter().map(|s| s.title.clone()).collect::<Vec<_>>(),
            "tables": read.iter().map(|s| s.tables.len()).sum::<usize>(),
            "charts": read.iter().map(|s| s.charts).sum::<usize>(),
            "images": read.iter().map(|s| s.images).sum::<usize>(),
            "notes": read.iter().filter(|s| s.notes.is_some()).count(),
        }),
        warnings: warn,
    })
}

fn fill_values(v: Option<&Value>) -> Result<Vec<(String, String)>, FmtError> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Object(m)) => Ok(m
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string()),
                )
            })
            .collect()),
        Some(_) => Err(FmtError::Args(
            "`fill`/`values` must be an object of {key: text}".into(),
        )),
    }
}

fn bullets_schema() -> Value {
    json!({"type": "array", "items": {"oneOf": [
        {"type": "string"},
        {"type": "object", "properties": {"text": {"type": "string"}, "level": {"type": "integer", "minimum": 0, "maximum": 8}}, "required": ["text"]}
    ]}})
}

fn slide_schema() -> Value {
    json!({
        "type": "object",
        "description": "One slide. `layout` is a built-in kind (title, bullets, two_column, image, table, chart, section, title_only, blank) or, with a template, a template layout name (e.g. \"Title and Content\"). Without `layout` the kind follows the content.",
        "properties": {
            "layout": {"type": "string"},
            "title": {"type": "string"},
            "subtitle": {"type": "string", "description": "title slides"},
            "bullets": bullets_schema(),
            "left": bullets_schema(),
            "right": bullets_schema(),
            "image": {"type": "string", "description": "absolute path of a PNG/JPEG/GIF"},
            "table": {"type": "array", "items": {"type": "array", "items": {"type": ["string", "number", "boolean", "null"]}}, "description": "rows; the first is the header"},
            "chart": {"type": "object", "properties": {
                "type": {"enum": ["column", "bar", "line", "pie", "doughnut", "area", "stacked_column"]},
                "title": {"type": "string"},
                "categories": {"type": "array", "items": {"type": "string"}},
                "series": {"type": "array", "items": {"type": "object", "properties": {"name": {"type": "string"}, "values": {"type": "array", "items": {"type": "number"}}}, "required": ["values"]}}
            }, "required": ["series"], "description": "native editable chart without a template; a data table on template slides"},
            "placeholders": {"type": "object", "additionalProperties": {"oneOf": [{"type": "string"}, bullets_schema()]}, "description": "template layouts: fill placeholders by type (title, subtitle, body, body2), shape name or idx"},
            "notes": {"type": "string", "description": "speaker notes"}
        }
    })
}

/// JSON Schema of `create`'s spec.
pub fn spec_schema() -> Value {
    json!({
        "type": "object",
        "description": "A PowerPoint deck. Output type follows the path: .pptx, .potx (template), .ppsx (show), .pptm/.potm/.ppsm.",
        "properties": {
            "template": {"type": "string", "description": "absolute path of a .potx/.pptx whose masters, layouts and theme the new slides use; its own slides are kept unless keep_template_slides is false"},
            "keep_template_slides": {"type": "boolean", "default": true},
            "properties": {"type": "object", "properties": {"title": {"type": "string"}, "author": {"type": "string"}}},
            "size": {"enum": ["16:9", "4:3"], "default": "16:9", "description": "without a template"},
            "slides": {"type": "array", "items": slide_schema()},
            "fill": {"type": "object", "additionalProperties": {"type": "string"}, "description": "replace {{key}} in every slide and its notes"},
            "notes_default": {"type": ["string", "null"], "description": "notes for slides without `notes`"}
        },
        "required": ["slides"]
    })
}

static INFO: FormatInfo = FormatInfo {
    id: "pptx",
    name: "PowerPoint (pptx/pptm/potx/potm/ppsx/ppsm)",
    family: "office",
    extensions: &["pptx", "pptm", "potx", "potm", "ppsx", "ppsm"],
    used_for: "PowerPoint decks and templates: slide titles, text, tables, charts, notes; edit text, fill {{placeholders}}, add/remove/move slides, set notes",
    ops: &[Op::Inspect, Op::Query, Op::Convert, Op::Diff, Op::Edit],
    convert_to: &["md", "txt", "json"],
};

/// The `pptx` registry format.
pub struct Pptx;

fn open(path: &Path) -> Result<Pkg, FmtError> {
    let bytes = std::fs::read(path)?;
    Pkg::open(bytes)
}

fn slide_json(s: &read::Slide) -> Value {
    json!({
        "index": s.index,
        "title": s.title,
        "layout": s.layout,
        "text": s.paragraphs.iter().map(|p| p.1.clone()).collect::<Vec<_>>(),
        "tables": s.tables,
        "images": s.images,
        "charts": s.charts,
        "notes": s.notes,
    })
}

impl Format for Pptx {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        if !head.starts_with(b"PK\x03\x04") {
            return 0;
        }
        let ext = formats::ext_of(path);
        if INFO.extensions.contains(&ext.as_str()) {
            return 60;
        }
        // An OOXML zip whose first entries name ppt/ parts.
        if head.windows(4).any(|w| w == b"ppt/") {
            40
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Query => json!({"type": "object", "properties": {
                "slide": {"type": "integer", "minimum": 1, "description": "1-based slide"},
                "contains": {"type": "string", "description": "case-insensitive text the slide (title, text, tables, notes) contains"}
            }}),
            Op::Edit => json!({"type": "object", "properties": {
                "ops": {"type": "array", "items": {"oneOf": [
                    {"type": "object", "properties": {"op": {"const": "replace"}, "find": {"type": "string"}, "replace": {"type": "string"}, "all": {"type": "boolean", "default": true}, "match_case": {"type": "boolean", "default": true}}, "required": ["op", "find", "replace"]},
                    {"type": "object", "properties": {"op": {"const": "fill"}, "values": {"type": "object", "additionalProperties": {"type": "string"}}}, "required": ["op", "values"], "description": "replace {{key}} everywhere"},
                    {"type": "object", "properties": {"op": {"const": "add_slide"}, "slide": slide_schema(), "at": {"type": "integer", "minimum": 1}}, "required": ["op", "slide"], "description": "a slide from one of the deck's layouts"},
                    {"type": "object", "properties": {"op": {"const": "remove_slide"}, "index": {"type": "integer", "minimum": 1}}, "required": ["op", "index"]},
                    {"type": "object", "properties": {"op": {"const": "move_slide"}, "from": {"type": "integer", "minimum": 1}, "to": {"type": "integer", "minimum": 1}}, "required": ["op", "from", "to"]},
                    {"type": "object", "properties": {"op": {"const": "set_notes"}, "index": {"type": "integer", "minimum": 1}, "text": {"type": "string"}}, "required": ["op", "index", "text"]}
                ]}},
                "strict": {"type": "boolean", "description": "an op that matches nothing is an error (default: a warning)"},
                "out": {"type": "string"},
                "in_place": {"type": "boolean"}
            }, "required": ["ops"]}),
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, _ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let mut p = open(path)?;
        let sl = read::read_slides(&mut p)?;
        let layouts = slides::layouts(&mut p);
        let size = read::slide_size(&mut p);
        let props = read::properties(&mut p);
        let names = p.part_names();
        let has_macros = names.iter().any(|n| n.ends_with("vbaProject.bin"));
        let masters = names
            .iter()
            .filter(|n| {
                n.starts_with("ppt/slideMasters/") && n.ends_with(".xml") && !n.contains("_rels")
            })
            .count();
        let ct = p.try_str("[Content_Types].xml").unwrap_or_default();
        let kind = ["template", "slideshow", "presentation"]
            .into_iter()
            .find(|k| {
                ct.contains(&format!("presentationml.{k}.main"))
                    || ct.contains(&format!("powerpoint.{k}.macroEnabled"))
            })
            .unwrap_or("presentation");
        Ok(OpResult {
            summary: json!({
                "kind": kind,
                "slides": sl.len(),
                "slide_size_emu": size.map(|(w, h)| json!([w, h])),
                "aspect": size.map(|(w, h)| if w * 3 == h * 4 { "4:3" } else if w * 9 == h * 16 { "16:9" } else { "custom" }),
                "properties": props,
                "has_macros": has_macros,
                "masters": masters,
                "layouts": layouts.iter().map(|l| json!({"name": l.name, "type": l.typ})).collect::<Vec<_>>(),
                "images": sl.iter().map(|s| s.images).sum::<usize>(),
                "tables": sl.iter().map(|s| s.tables.len()).sum::<usize>(),
                "charts": sl.iter().map(|s| s.charts).sum::<usize>(),
                "notes": sl.iter().filter(|s| s.notes.is_some()).count(),
                "slide_list": sl.iter().map(|s| json!({
                    "index": s.index, "title": s.title, "layout": s.layout, "images": s.images,
                    "tables": s.tables.len(), "charts": s.charts, "has_notes": s.notes.is_some()
                })).collect::<Vec<_>>(),
            }),
            outputs: Vec::new(),
            truncated: false,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let mut p = open(path)?;
        let sl = read::read_slides(&mut p)?;
        let want = args
            .get("slide")
            .and_then(Value::as_u64)
            .map(|v| v as usize);
        if let Some(w) = want
            && (w == 0 || w > sl.len())
        {
            return Err(FmtError::Args(format!(
                "slide {w} does not exist (the deck has {})",
                sl.len()
            )));
        }
        let needle = args
            .get("contains")
            .and_then(Value::as_str)
            .map(str::to_lowercase);
        let mut rows: Vec<Value> = sl
            .iter()
            .filter(|s| want.is_none_or(|w| s.index == w))
            .filter(|s| {
                needle.as_ref().is_none_or(|n| {
                    s.all_text()
                        .iter()
                        .any(|t| t.to_lowercase().contains(n.as_str()))
                })
            })
            .map(slide_json)
            .collect();
        let truncated = rows.len() > ctx.max_rows;
        rows.truncate(ctx.max_rows);
        Ok(OpResult {
            summary: json!({"slides": rows, "total": sl.len()}),
            outputs: Vec::new(),
            truncated,
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        _args: &Value,
    ) -> Result<OpResult, FmtError> {
        let mut p = open(path)?;
        let sl = read::read_slides(&mut p)?;
        let props = read::properties(&mut p);
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("deck");
        let (body, ext) = match to {
            "md" | "markdown" => (read::to_markdown(&sl, props.get("title").and_then(Value::as_str)), "md"),
            "txt" | "text" => (read::to_text(&sl), "txt"),
            "json" => (
                serde_json::to_string_pretty(&json!({"properties": props, "slides": sl.iter().map(slide_json).collect::<Vec<_>>()}))
                    .map_err(|e| FmtError::Other(e.to_string()))?,
                "json",
            ),
            other => return Err(FmtError::Unsupported(format!("pptx → {other} (use md, txt or json)"))),
        };
        let out = ctx.out_path(stem, ext);
        std::fs::write(&out, &body)?;
        let mut preview = body;
        let truncated = ctx.cap_text(&mut preview);
        Ok(OpResult {
            summary: json!({"slides": sl.len(), "path": out.display().to_string(), "text": preview}),
            outputs: vec![Output::file(out)],
            truncated,
        })
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let sa = read::read_slides(&mut open(a)?)?;
        let sb = read::read_slides(&mut open(b)?)?;
        let mut changes = Vec::new();
        for i in 0..sa.len().max(sb.len()) {
            match (sa.get(i), sb.get(i)) {
                (Some(x), Some(y)) => {
                    let (tx, ty) = (x.all_text(), y.all_text());
                    let removed: Vec<&String> = tx.iter().filter(|t| !ty.contains(t)).collect();
                    let added: Vec<&String> = ty.iter().filter(|t| !tx.contains(t)).collect();
                    if x.title != y.title || !removed.is_empty() || !added.is_empty() || x.layout != y.layout
                        || x.images != y.images || x.charts != y.charts
                    {
                        changes.push(json!({
                            "slide": i + 1, "change": "modified",
                            "title": if x.title != y.title { json!({"before": x.title, "after": y.title}) } else { json!(x.title) },
                            "added": added, "removed": removed,
                            "layout": if x.layout != y.layout { json!({"before": x.layout, "after": y.layout}) } else { Value::Null },
                        }));
                    }
                }
                (Some(x), None) => changes.push(json!({"slide": i + 1, "change": "removed", "title": x.title})),
                (None, Some(y)) => changes.push(json!({"slide": i + 1, "change": "added", "title": y.title, "text": y.all_text()})),
                (None, None) => {}
            }
        }
        let truncated = changes.len() > ctx.max_rows;
        changes.truncate(ctx.max_rows);
        Ok(OpResult {
            summary: json!({"slides_before": sa.len(), "slides_after": sb.len(), "changed": changes.len(), "changes": changes}),
            outputs: Vec::new(),
            truncated,
        })
    }

    fn edit(&self, _ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let ops = args.get("ops").and_then(Value::as_array).ok_or_else(|| {
            FmtError::Args("`ops` must be an array (replace, fill, add_slide, remove_slide, move_slide, set_notes)".into())
        })?;
        let strict = args.get("strict").and_then(Value::as_bool).unwrap_or(false);
        let mut p = open(path)?;
        let mut warn = Vec::new();
        let mut done = Vec::new();
        let idx = |o: &Value, k: &str| -> Result<usize, FmtError> {
            o.get(k)
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .ok_or_else(|| FmtError::Args(format!("`{k}` must be a 1-based slide number")))
        };
        for (i, o) in ops.iter().enumerate() {
            let op = o.get("op").and_then(Value::as_str).unwrap_or("");
            let summary = match op {
                "replace" => {
                    let find = o
                        .get("find")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            FmtError::Args(format!("ops[{i}]: replace needs a non-empty `find`"))
                        })?;
                    let rep = o.get("replace").and_then(Value::as_str).ok_or_else(|| {
                        FmtError::Args(format!("ops[{i}]: replace needs `replace`"))
                    })?;
                    let all = o.get("all").and_then(Value::as_bool).unwrap_or(true);
                    let mc = o.get("match_case").and_then(Value::as_bool).unwrap_or(true);
                    let n = slides::replace_all(&mut p, find, rep, all, mc)?;
                    if n == 0 {
                        let m = format!("ops[{i}]: `{find}` not found");
                        if strict {
                            return Err(FmtError::Args(m));
                        }
                        warn.push(m);
                    }
                    json!({"op": "replace", "count": n})
                }
                "fill" => {
                    let vals = fill_values(o.get("values"))?;
                    let mut counts = serde_json::Map::new();
                    for (k, v) in &vals {
                        let n =
                            slides::replace_all(&mut p, &format!("{{{{{k}}}}}"), v, true, true)?;
                        if n == 0 {
                            let m = format!("ops[{i}]: {{{{{k}}}}} not found");
                            if strict {
                                return Err(FmtError::Args(m));
                            }
                            warn.push(m);
                        }
                        counts.insert(k.clone(), json!(n));
                    }
                    json!({"op": "fill", "count": counts})
                }
                "add_slide" => {
                    let s = o.get("slide").ok_or_else(|| {
                        FmtError::Args(format!("ops[{i}]: add_slide needs `slide`"))
                    })?;
                    let spec = SlideSpec::parse(s, &format!("ops[{i}].slide"), &mut warn)?;
                    let at = o.get("at").and_then(Value::as_u64).map(|v| v as usize);
                    let part = slides::add_slide(&mut p, &spec, at, &mut warn)?;
                    json!({"op": "add_slide", "part": part, "slides": p.slides()?.len()})
                }
                "remove_slide" => {
                    let n = idx(o, "index")?;
                    let part = slides::remove_slide(&mut p, n)?;
                    json!({"op": "remove_slide", "index": n, "part": part})
                }
                "move_slide" => {
                    let (f, t) = (idx(o, "from")?, idx(o, "to")?);
                    slides::move_slide(&mut p, f, t)?;
                    json!({"op": "move_slide", "from": f, "to": t})
                }
                "set_notes" => {
                    let n = idx(o, "index")?;
                    let text = o.get("text").and_then(Value::as_str).ok_or_else(|| {
                        FmtError::Args(format!("ops[{i}]: set_notes needs `text`"))
                    })?;
                    let list = p.slides()?;
                    let part = list
                        .get(n.wrapping_sub(1))
                        .map(|s| s.2.clone())
                        .ok_or_else(|| {
                            FmtError::Args(format!(
                                "slide {n} does not exist (the deck has {})",
                                list.len()
                            ))
                        })?;
                    slides::set_notes(&mut p, &part, text, &mut warn)?;
                    json!({"op": "set_notes", "index": n})
                }
                other => {
                    return Err(FmtError::Args(format!(
                        "ops[{i}]: unknown op `{other}` (replace, fill, add_slide, remove_slide, move_slide, set_notes)"
                    )));
                }
            };
            done.push(summary);
        }
        let target = formats::edit_target(path, args);
        let ext = formats::ext_of(&target);
        if ext != formats::ext_of(path) {
            p.set_main_content_type(&ext);
        }
        let bytes = p.finish()?;
        std::fs::write(&target, bytes)?;
        Ok(OpResult {
            summary: json!({"path": target.display().to_string(), "ops": done, "warnings": warn}),
            outputs: vec![Output::file(target)],
            truncated: false,
        })
    }
}
