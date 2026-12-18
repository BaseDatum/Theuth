//! Word: create (docx-rs), edit (package-level XML), read/convert docx/docm/dotx/dotm. Lane docx owns this directory.

use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, Registry, edit_target};
use serde_json::{Value, json};

use crate::CreateReport;

mod create;
mod edit;
mod pkg;
mod read;

use pkg::{CT_DOCX, CT_DOTX, Package, set_core_properties};
use read::Block;

/// Register this lane's formats.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(Docx));
}

/// Write a new file at `out` from `spec`.
pub fn create(spec: &Value, out: &Path) -> Result<CreateReport, FmtError> {
    let (doc, b) = create::build_docx(spec)?;
    let mut buf = std::io::Cursor::new(Vec::new());
    doc.pack(&mut buf)
        .map_err(|e| FmtError::Other(format!("docx build: {e}")))?;
    let mut pkg = Package::from_bytes(buf.into_inner())?;
    let mut warnings = b.warnings;
    if let Some(p) = spec.get("properties").and_then(Value::as_object) {
        let mut f = Vec::new();
        for (k, el) in [
            ("title", "dc:title"),
            ("author", "dc:creator"),
            ("subject", "dc:subject"),
            ("keywords", "cp:keywords"),
            ("description", "dc:description"),
        ] {
            if let Some(v) = p.get(k).and_then(Value::as_str) {
                f.push((el, v.to_string()));
            }
        }
        for k in p.keys() {
            if !["title", "author", "subject", "keywords", "description"].contains(&k.as_str()) {
                warnings.push(format!("unknown property `{k}` ignored"));
            }
        }
        if !f.is_empty() {
            set_core_properties(&mut pkg, &f);
        }
    }
    let ext = formats::ext_of(out);
    if ext == "dotx" {
        let ct = pkg
            .get_str("[Content_Types].xml")
            .unwrap_or_default()
            .replace(CT_DOCX, CT_DOTX);
        pkg.set("[Content_Types].xml", ct.into_bytes());
    } else if ext != "docx" {
        warnings.push(format!(
            "extension `.{ext}` is not docx/dotx; wrote a .docx package"
        ));
    }
    pkg.write(out)?;
    Ok(CreateReport {
        summary: json!({"path": out, "headings": b.headings, "paragraphs": b.paragraphs, "tables": b.tables,
            "images": b.images, "lists": b.lists, "template": ext == "dotx"}),
        warnings,
    })
}

/// JSON Schema of `create`'s spec.
pub fn spec_schema() -> Value {
    create::schema()
}

/// The registry format for docx/docm/dotx/dotm.
pub struct Docx;

static INFO: FormatInfo = FormatInfo {
    id: "docx",
    name: "Microsoft Word (OOXML)",
    family: "office",
    extensions: &["docx", "docm", "dotx", "dotm"],
    used_for: "Word documents and templates: outline, text, tables; convert to md/txt/html/json; edit text, placeholders, blocks",
    ops: &[Op::Inspect, Op::Query, Op::Convert, Op::Diff, Op::Edit],
    convert_to: &["md", "txt", "html", "json"],
};

fn open(path: &Path) -> Result<(Package, read::Doc), FmtError> {
    let pkg = Package::open(path)?;
    let doc = read::parse(&pkg)?;
    Ok((pkg, doc))
}

fn core_props(pkg: &Package) -> Value {
    let mut m = serde_json::Map::new();
    let Some(x) = pkg.get_str("docProps/core.xml") else {
        return Value::Object(m);
    };
    for (el, key) in [
        ("dc:title", "title"),
        ("dc:creator", "author"),
        ("dc:subject", "subject"),
        ("cp:keywords", "keywords"),
        ("dc:description", "description"),
        ("cp:lastModifiedBy", "last_modified_by"),
        ("dcterms:created", "created"),
        ("dcterms:modified", "modified"),
    ] {
        let open = format!("<{el}");
        if let Some(a) = x.find(&open) {
            let Some(gt) = x[a..].find('>') else { continue };
            if x[a..a + gt].ends_with('/') {
                continue;
            }
            let s = a + gt + 1;
            if let Some(e) = x[s..].find(&format!("</{el}>")) {
                let v = quick_xml::escape::unescape(&x[s..s + e])
                    .map(|c| c.into_owned())
                    .unwrap_or_default();
                if !v.is_empty() {
                    m.insert(key.into(), json!(v));
                }
            }
        }
    }
    Value::Object(m)
}

fn kind(pkg: &Package) -> &'static str {
    let ct = pkg.get_str("[Content_Types].xml").unwrap_or_default();
    if ct.contains("template.macroEnabledTemplate") || ct.contains("ms-word.template.macroEnabled")
    {
        "dotm"
    } else if ct.contains("document.macroEnabled") {
        "docm"
    } else if ct.contains(CT_DOTX) {
        "dotx"
    } else {
        "docx"
    }
}

fn has_macros(pkg: &Package) -> bool {
    pkg.parts
        .iter()
        .any(|p| p.name.to_ascii_lowercase().ends_with("vbaproject.bin"))
}

fn cap_rows(ctx: &Ctx, rows: &mut Vec<Value>) -> bool {
    if rows.len() > ctx.max_rows {
        rows.truncate(ctx.max_rows);
        true
    } else {
        false
    }
}

impl Format for Docx {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        if !head.starts_with(b"PK\x03\x04") {
            return 0;
        }
        if INFO.extensions.contains(&formats::ext_of(path).as_str()) {
            return 60;
        }
        // A zip whose first entries name word/ parts.
        if head.windows(5).any(|w| w == b"word/") {
            50
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Query => json!({"type": "object", "properties": {
                "heading": {"type": "string", "description": "blocks under the first heading containing this text (until the next heading of the same or higher level)"},
                "contains": {"type": "string", "description": "paragraphs and table rows containing this text (case-insensitive)"},
                "tables": {"type": "boolean", "description": "return the tables as row arrays"}}}),
            Op::Edit => edit::schema(),
            Op::Convert => json!({"type": "object", "properties": {}}),
            Op::Diff => {
                json!({"type": "object", "properties": {}, "description": "paragraph-level text diff"})
            }
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let (pkg, doc) = open(path)?;
        let (mut paragraphs, mut headings, mut list_items, mut tables) = (0, 0, 0, 0);
        let mut outline = Vec::new();
        for b in &doc.blocks {
            match b {
                Block::Para {
                    heading: Some(l), ..
                } => {
                    headings += 1;
                    outline.push(json!({"level": l, "text": b.text().trim()}));
                }
                Block::Para { list: Some(_), .. } => list_items += 1,
                Block::Para { .. } => paragraphs += 1,
                Block::Table(_) => tables += 1,
            }
        }
        let truncated = cap_rows(ctx, &mut outline);
        let hf = pkg.header_footer_parts();
        let summary = json!({
            "kind": kind(&pkg),
            "paragraphs": paragraphs, "headings": headings, "list_items": list_items, "tables": tables,
            "images": doc.images, "sections": doc.sections.max(1),
            "headers": hf.iter().filter(|n| n.contains("header")).count(),
            "footers": hf.iter().filter(|n| n.contains("footer")).count(),
            "outline": outline,
            "styles_used": doc.styles_used,
            "properties": core_props(&pkg),
            "has_macros": has_macros(&pkg),
            "parts": pkg.parts.len(),
        });
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (_, doc) = open(path)?;
        let mut blocks: Vec<&Block> = doc.blocks.iter().collect();
        if let Some(hd) = args.get("heading").and_then(Value::as_str) {
            let needle = hd.to_lowercase();
            let start = blocks.iter().position(|b| {
                matches!(
                    b,
                    Block::Para {
                        heading: Some(_),
                        ..
                    }
                ) && b.text().to_lowercase().contains(&needle)
            });
            let Some(start) = start else {
                return Ok(OpResult {
                    summary: json!({"rows": [], "count": 0, "note": format!("no heading contains {hd:?}")}),
                    ..Default::default()
                });
            };
            let Block::Para {
                heading: Some(lvl), ..
            } = blocks[start]
            else {
                unreachable!()
            };
            let lvl = *lvl;
            let end = blocks[start + 1..]
                .iter()
                .position(|b| matches!(b, Block::Para { heading: Some(l), .. } if *l <= lvl))
                .map(|e| start + 1 + e)
                .unwrap_or(blocks.len());
            blocks = blocks[start..end].to_vec();
        }
        if args.get("tables").and_then(Value::as_bool) == Some(true) {
            blocks.retain(|b| matches!(b, Block::Table(_)));
        }
        let mut rows: Vec<Value> = Vec::new();
        if let Some(c) = args.get("contains").and_then(Value::as_str) {
            let needle = c.to_lowercase();
            for (i, b) in blocks.iter().enumerate() {
                match b {
                    Block::Table(t) => {
                        for (ri, r) in t.iter().enumerate() {
                            if r.join("\t").to_lowercase().contains(&needle) {
                                rows.push(
                                    json!({"type": "table_row", "block": i, "row": ri, "cells": r}),
                                );
                            }
                        }
                    }
                    _ if b.text().to_lowercase().contains(&needle) => {
                        let mut v = read::block_json(b);
                        v["block"] = json!(i);
                        rows.push(v);
                    }
                    _ => {}
                }
            }
        } else {
            rows = blocks.iter().map(|b| read::block_json(b)).collect();
        }
        let count = rows.len();
        let truncated = cap_rows(ctx, &mut rows);
        Ok(OpResult {
            summary: json!({"rows": rows, "count": count}),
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
        let (pkg, doc) = open(path)?;
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("document");
        let to = to.trim_start_matches('.').to_ascii_lowercase();
        let body = match to.as_str() {
            "md" | "markdown" => read::to_markdown(&doc),
            "txt" | "text" => read::to_text(&doc),
            "html" | "htm" => {
                let title = core_props(&pkg)
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(stem)
                    .to_string();
                read::to_html(&doc, &title)
            }
            "json" => serde_json::to_string_pretty(&json!({
                "properties": core_props(&pkg),
                "blocks": doc.blocks.iter().map(read::block_json).collect::<Vec<_>>(),
            }))
            .map_err(|e| FmtError::Other(e.to_string()))?,
            other => {
                return Err(FmtError::Unsupported(format!(
                    "docx → {other} (supported: md, txt, html, json)"
                )));
            }
        };
        let ext = match to.as_str() {
            "markdown" => "md",
            "text" => "txt",
            "htm" => "html",
            e => e,
        };
        let out = ctx.out_path(stem, ext);
        std::fs::write(&out, &body)?;
        let mut preview = body;
        let truncated = ctx.cap_text(&mut preview);
        Ok(OpResult {
            summary: json!({"format": ext, "bytes": std::fs::metadata(&out)?.len(), "blocks": doc.blocks.len(), "preview": preview}),
            outputs: vec![Output::file(out)],
            truncated,
        })
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let (_, da) = open(a)?;
        let (_, db) = open(b)?;
        let ta: Vec<String> = da
            .blocks
            .iter()
            .map(Block::text)
            .filter(|t| !t.trim().is_empty())
            .collect();
        let tb: Vec<String> = db
            .blocks
            .iter()
            .map(Block::text)
            .filter(|t| !t.trim().is_empty())
            .collect();
        let mut changes = paragraph_diff(&ta, &tb, ctx)?;
        let (added, removed) = (
            changes.iter().filter(|c| c["change"] == "added").count(),
            changes.iter().filter(|c| c["change"] == "removed").count(),
        );
        let truncated = cap_rows(ctx, &mut changes);
        Ok(OpResult {
            summary: json!({"paragraphs_a": ta.len(), "paragraphs_b": tb.len(), "added": added, "removed": removed,
                "identical": added == 0 && removed == 0, "changes": changes}),
            outputs: Vec::new(),
            truncated,
        })
    }

    fn edit(&self, _ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let ops = args
            .get("ops")
            .and_then(Value::as_array)
            .ok_or_else(|| FmtError::Args("edit needs `ops` (array)".into()))?;
        let strict = args.get("strict").and_then(Value::as_bool).unwrap_or(false);
        let mut pkg = Package::open(path)?;
        read::parse(&pkg)?;
        let (ops_summary, warnings) = edit::apply(&mut pkg, ops, strict)?;
        // The result must still parse.
        read::parse(&pkg)?;
        let out = edit_target(path, args);
        pkg.write(&out)?;
        Ok(OpResult {
            summary: json!({"path": out, "ops": ops_summary, "warnings": warnings}),
            outputs: vec![Output::file(out)],
            truncated: false,
        })
    }
}

/// LCS over paragraph texts; falls back to set difference on very long documents.
fn paragraph_diff(a: &[String], b: &[String], ctx: &Ctx) -> Result<Vec<Value>, FmtError> {
    let (n, m) = (a.len(), b.len());
    if n.saturating_mul(m) > 4_000_000 {
        let mut out: Vec<Value> = a
            .iter()
            .enumerate()
            .filter(|(_, t)| !b.contains(t))
            .map(|(i, t)| json!({"change": "removed", "a": i, "text": t}))
            .collect();
        out.extend(
            b.iter()
                .enumerate()
                .filter(|(_, t)| !a.contains(t))
                .map(|(i, t)| json!({"change": "added", "b": i, "text": t})),
        );
        return Ok(out);
    }
    let mut l = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        ctx.check_deadline()?;
        for j in (0..m).rev() {
            l[i][j] = if a[i] == b[j] {
                l[i + 1][j + 1] + 1
            } else {
                l[i + 1][j].max(l[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            i += 1;
            j += 1;
        } else if j < m && (i == n || l[i][j + 1] >= l[i + 1][j]) {
            out.push(json!({"change": "added", "b": j, "text": b[j]}));
            j += 1;
        } else {
            out.push(json!({"change": "removed", "a": i, "text": a[i]}));
            i += 1;
        }
    }
    Ok(out)
}
