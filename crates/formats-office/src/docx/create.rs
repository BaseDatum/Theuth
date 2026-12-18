//! Spec → docx-rs `Docx`. The block builder here also feeds `append`/`insert_after` (edit builds a scratch package
//! from the blocks and splices its body, relationships, media and numbering into the target).

use std::path::Path;

use docx_rs::{
    AbstractNumbering, AlignmentType, BreakType, Docx, Footer, Header, Hyperlink, HyperlinkType,
    IndentLevel, Level, LevelJc, LevelText, NumPages, NumberFormat, Numbering, NumberingId,
    PageMargin, PageNum, PageOrientationType, Paragraph, Pic, Run, RunFonts, Shading,
    SpecialIndentType, Start, Style, StyleType, Table, TableCell, TableOfContents, TableRow,
    WidthType,
};
use formats::FmtError;
use serde_json::{Value, json};

/// Counts and notes while building.
#[derive(Default)]
pub(crate) struct Build {
    pub warnings: Vec<String>,
    pub headings: usize,
    pub paragraphs: usize,
    pub tables: usize,
    pub images: usize,
    pub lists: usize,
    next_num: usize,
    /// Usable text width in twips (for table widths and image caps).
    text_width_twips: u32,
}

const EMU_PER_PX: u32 = 9525;
const EMU_PER_TWIP: u32 = 635;

/// Word's built-in paragraph/character styles this builder refers to.
pub(crate) fn builtin_styles() -> Vec<Style> {
    let sizes = [32, 26, 24, 22, 22, 22];
    let mut v: Vec<Style> = (1..=6)
        .map(|n| {
            Style::new(format!("Heading{n}"), StyleType::Paragraph)
                .name(format!("heading {n}"))
                .based_on("Normal")
                .next("Normal")
                .q_format(true)
                .ui_priority(9)
                .bold()
                .size(sizes[n - 1])
                .color("1F3864")
                .outline_lvl(n - 1)
        })
        .collect();
    v.push(
        Style::new("Title", StyleType::Paragraph)
            .name("Title")
            .based_on("Normal")
            .next("Normal")
            .q_format(true)
            .size(52),
    );
    v.push(
        Style::new("Quote", StyleType::Paragraph)
            .name("Quote")
            .based_on("Normal")
            .next("Normal")
            .q_format(true)
            .italic()
            .color("404040"),
    );
    v.push(
        Style::new("Caption", StyleType::Paragraph)
            .name("caption")
            .based_on("Normal")
            .next("Normal")
            .q_format(true)
            .italic()
            .size(18)
            .color("44546A"),
    );
    v.push(
        Style::new("ListParagraph", StyleType::Paragraph)
            .name("List Paragraph")
            .based_on("Normal")
            .q_format(true),
    );
    v.push(
        Style::new("Hyperlink", StyleType::Character)
            .name("Hyperlink")
            .color("0563C1")
            .underline("single"),
    );
    v
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

fn mm_to_twips(mm: f64) -> i32 {
    (mm * 1440.0 / 25.4).round() as i32
}

/// Build a whole document. Returns the `Docx` and the build counters.
pub(crate) fn build_docx(spec: &Value) -> Result<(Docx, Build), FmtError> {
    if !spec.is_object() {
        return Err(FmtError::Args(
            "docx spec must be a JSON object (see spec_schema)".into(),
        ));
    }
    let mut b = Build::default();
    for k in spec.as_object().into_iter().flat_map(|o| o.keys()) {
        if ![
            "properties",
            "page",
            "default_font",
            "header",
            "footer",
            "blocks",
        ]
        .contains(&k.as_str())
        {
            b.warnings.push(format!("unknown key `{k}` ignored"));
        }
    }
    let mut doc = Docx::new();
    for st in builtin_styles() {
        doc = doc.add_style(st);
    }

    // Page.
    let page = spec.get("page").cloned().unwrap_or(json!({}));
    let (mut w, mut h) = match page
        .get("size")
        .and_then(Value::as_str)
        .unwrap_or("a4")
        .to_ascii_lowercase()
        .as_str()
    {
        "letter" => (12240u32, 15840u32),
        "a4" => (11906, 16838),
        other => {
            b.warnings
                .push(format!("page.size `{other}` unknown; using a4"));
            (11906, 16838)
        }
    };
    let landscape = page.get("orientation").and_then(Value::as_str) == Some("landscape");
    if landscape {
        std::mem::swap(&mut w, &mut h);
    }
    let margin = mm_to_twips(
        page.get("margins_mm")
            .and_then(Value::as_f64)
            .unwrap_or(25.0)
            .clamp(0.0, 100.0),
    );
    doc = doc.page_size(w, h).page_margin(
        PageMargin::new()
            .top(margin)
            .bottom(margin)
            .left(margin)
            .right(margin)
            .header(708)
            .footer(708),
    );
    if landscape {
        doc = doc.page_orient(PageOrientationType::Landscape);
    }
    b.text_width_twips = w.saturating_sub(2 * margin.max(0) as u32).max(1440);

    if let Some(f) = spec.get("default_font") {
        if let Some(name) = s(f, "name") {
            doc = doc.default_fonts(
                RunFonts::new()
                    .ascii(&name)
                    .hi_ansi(&name)
                    .cs(&name)
                    .east_asia(&name),
            );
        }
        if let Some(sz) = f.get("size").and_then(Value::as_f64) {
            doc = doc.default_size((sz * 2.0).round().clamp(2.0, 3276.0) as usize);
        }
    }
    if let Some(t) = s(spec, "header") {
        doc = doc.header(Header::new().add_paragraph(field_paragraph(&t)));
    }
    if let Some(t) = s(spec, "footer") {
        doc = doc
            .footer(Footer::new().add_paragraph(field_paragraph(&t).align(AlignmentType::Center)));
    }

    let blocks = match spec.get("blocks") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a.clone(),
        Some(_) => return Err(FmtError::Args("`blocks` must be an array".into())),
    };
    doc = add_blocks(doc, &blocks, &mut b)?;
    Ok((doc, b))
}

/// Append `blocks` to `doc`.
pub(crate) fn add_blocks(mut doc: Docx, blocks: &[Value], b: &mut Build) -> Result<Docx, FmtError> {
    if b.text_width_twips == 0 {
        b.text_width_twips = 9000;
    }
    for (i, blk) in blocks.iter().enumerate() {
        let Some(o) = blk.as_object() else {
            return Err(FmtError::Args(format!("blocks[{i}] must be an object")));
        };
        if let Some(t) = o.get("heading") {
            let level = o
                .get("level")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, 6);
            let p = runs_paragraph(t, b, i)?.style(&format!("Heading{level}"));
            doc = doc.add_paragraph(p);
            b.headings += 1;
        } else if let Some(t) = o.get("paragraph") {
            let mut p = runs_paragraph(t, b, i)?;
            if let Some(st) = o.get("style").and_then(Value::as_str) {
                p = p.style(&st.replace(' ', ""));
            }
            if let Some(a) = o.get("align").and_then(Value::as_str) {
                p = p.align(match a {
                    "center" => AlignmentType::Center,
                    "right" => AlignmentType::Right,
                    "justify" | "both" => AlignmentType::Both,
                    _ => AlignmentType::Left,
                });
            }
            doc = doc.add_paragraph(p);
            b.paragraphs += 1;
        } else if let Some(items) = o.get("list") {
            let ordered = o.get("ordered").and_then(Value::as_bool).unwrap_or(false);
            let Some(items) = items.as_array() else {
                return Err(FmtError::Args(format!("blocks[{i}].list must be an array")));
            };
            b.next_num += 1;
            let id = b.next_num;
            doc = doc
                .add_abstract_numbering(abstract_list(id, ordered))
                .add_numbering(Numbering::new(id, id));
            let mut paras = Vec::new();
            list_items(items, id, 0, b, i, &mut paras)?;
            for p in paras {
                doc = doc.add_paragraph(p);
            }
            b.lists += 1;
        } else if let Some(t) = o.get("table") {
            doc = doc.add_table(table(t, b, i)?);
            b.tables += 1;
        } else if let Some(im) = o.get("image") {
            match image_paragraph(im, b) {
                Ok(p) => {
                    doc = doc.add_paragraph(p.align(AlignmentType::Center));
                    b.images += 1;
                    if let Some(c) = s(im, "caption") {
                        doc = doc.add_paragraph(
                            Paragraph::new()
                                .style("Caption")
                                .align(AlignmentType::Center)
                                .add_run(Run::new().add_text(c)),
                        );
                    }
                }
                Err(e) => b.warnings.push(format!("blocks[{i}] image skipped: {e}")),
            }
        } else if o.get("page_break").and_then(Value::as_bool) == Some(true) {
            doc =
                doc.add_paragraph(Paragraph::new().add_run(Run::new().add_break(BreakType::Page)));
        } else if o.get("toc").and_then(Value::as_bool) == Some(true) {
            let depth = o
                .get("levels")
                .and_then(Value::as_u64)
                .unwrap_or(3)
                .clamp(1, 6) as usize;
            doc = doc.add_table_of_contents(
                TableOfContents::new()
                    .heading_styles_range(1, depth)
                    .alias("Table of contents")
                    .auto(),
            );
        } else {
            return Err(FmtError::Args(format!(
                "blocks[{i}] has none of heading, paragraph, list, table, image, page_break, toc"
            )));
        }
    }
    Ok(doc)
}

/// A paragraph whose `{page}` / `{pages}` tokens become PAGE / NUMPAGES fields.
fn field_paragraph(t: &str) -> Paragraph {
    let mut p = Paragraph::new();
    let mut rest = t;
    while !rest.is_empty() {
        let next = [("{page}", 0), ("{pages}", 1)]
            .iter()
            .filter_map(|(tok, k)| rest.find(tok).map(|at| (at, *tok, *k)))
            .min_by_key(|x| x.0);
        match next {
            Some((at, tok, k)) => {
                if at > 0 {
                    p = p.add_run(Run::new().add_text(&rest[..at]));
                }
                p = if k == 0 {
                    p.add_page_num(PageNum::new())
                } else {
                    p.add_num_pages(NumPages::new())
                };
                rest = &rest[at + tok.len()..];
            }
            None => {
                p = p.add_run(Run::new().add_text(rest));
                rest = "";
            }
        }
    }
    p
}

/// A paragraph from a string or an array of run objects / strings.
fn runs_paragraph(v: &Value, b: &mut Build, i: usize) -> Result<Paragraph, FmtError> {
    let mut p = Paragraph::new();
    match v {
        Value::String(t) => p = p.add_run(Run::new().add_text(t)),
        Value::Array(runs) => {
            for r in runs {
                p = add_run(p, r, b);
            }
        }
        Value::Object(_) => p = add_run(p, v, b),
        Value::Number(_) | Value::Bool(_) => p = p.add_run(Run::new().add_text(v.to_string())),
        Value::Null => {}
    }
    let _ = i;
    Ok(p)
}

fn add_run(p: Paragraph, r: &Value, b: &mut Build) -> Paragraph {
    let Some(o) = r.as_object() else {
        let t = r
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| r.to_string());
        return p.add_run(Run::new().add_text(t));
    };
    for k in o.keys() {
        if ![
            "text",
            "bold",
            "italic",
            "underline",
            "strike",
            "code",
            "color",
            "highlight",
            "size",
            "link",
        ]
        .contains(&k.as_str())
        {
            b.warnings.push(format!("unknown run key `{k}` ignored"));
        }
    }
    let flag = |k: &str| o.get(k).and_then(Value::as_bool) == Some(true);
    let mut run = Run::new().add_text(o.get("text").and_then(Value::as_str).unwrap_or(""));
    if flag("bold") {
        run = run.bold();
    }
    if flag("italic") {
        run = run.italic();
    }
    if flag("underline") {
        run = run.underline("single");
    }
    if flag("strike") {
        run = run.strike();
    }
    if flag("code") {
        run = run.fonts(
            RunFonts::new()
                .ascii("Courier New")
                .hi_ansi("Courier New")
                .cs("Courier New"),
        );
    }
    if let Some(c) = o.get("color").and_then(Value::as_str) {
        run = run.color(c.trim_start_matches('#'));
    }
    if let Some(c) = o.get("highlight").and_then(Value::as_str) {
        run = run.highlight(c);
    }
    if let Some(sz) = o.get("size").and_then(Value::as_f64) {
        run = run.size((sz * 2.0).round().clamp(2.0, 3276.0) as usize);
    }
    match o.get("link").and_then(Value::as_str) {
        Some(url) if !url.is_empty() => {
            let (target, ty) = match url.strip_prefix('#') {
                Some(anchor) => (anchor, HyperlinkType::Anchor),
                None => (url, HyperlinkType::External),
            };
            p.add_hyperlink(Hyperlink::new(target, ty).add_run(run.style("Hyperlink")))
        }
        _ => p.add_run(run),
    }
}

fn abstract_list(id: usize, ordered: bool) -> AbstractNumbering {
    let mut a = AbstractNumbering::new(id);
    for lvl in 0..9usize {
        let (fmt, text) = if ordered {
            let f = ["decimal", "lowerLetter", "lowerRoman"][lvl % 3];
            (f.to_string(), format!("%{}.", lvl + 1))
        } else {
            (
                "bullet".to_string(),
                ["\u{2022}", "\u{25E6}", "\u{25AA}"][lvl % 3].to_string(),
            )
        };
        a = a.add_level(
            Level::new(
                lvl,
                Start::new(1),
                NumberFormat::new(fmt),
                LevelText::new(text),
                LevelJc::new("left"),
            )
            .indent(
                Some(720 * (lvl as i32 + 1)),
                Some(SpecialIndentType::Hanging(360)),
                None,
                None,
            ),
        );
    }
    a
}

fn list_items(
    items: &[Value],
    id: usize,
    level: usize,
    b: &mut Build,
    i: usize,
    out: &mut Vec<Paragraph>,
) -> Result<(), FmtError> {
    for it in items {
        let (content, children) = match it {
            Value::Object(o) => (
                o.get("runs")
                    .or_else(|| o.get("text"))
                    .cloned()
                    .unwrap_or(Value::Null),
                o.get("children")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
            ),
            other => (other.clone(), Vec::new()),
        };
        let p = runs_paragraph(&content, b, i)?
            .style("ListParagraph")
            .numbering(NumberingId::new(id), IndentLevel::new(level.min(8)));
        out.push(p);
        b.paragraphs += 1;
        if !children.is_empty() {
            list_items(&children, id, level + 1, b, i, out)?;
        }
    }
    Ok(())
}

fn cell_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn table(t: &Value, b: &mut Build, i: usize) -> Result<Table, FmtError> {
    let rows_v = match t {
        Value::Array(_) => t,
        _ => t
            .get("rows")
            .ok_or_else(|| FmtError::Args(format!("blocks[{i}].table needs `rows`")))?,
    };
    let Some(rows) = rows_v.as_array() else {
        return Err(FmtError::Args(format!(
            "blocks[{i}].table.rows must be an array of arrays"
        )));
    };
    let header = t.get("header").and_then(Value::as_bool).unwrap_or(true);
    let ncols = rows
        .iter()
        .filter_map(Value::as_array)
        .map(Vec::len)
        .max()
        .unwrap_or(0)
        .max(1);
    let total = b.text_width_twips as usize;
    let widths: Vec<usize> = match t.get("widths_pct").and_then(Value::as_array) {
        Some(p) if p.len() == ncols => {
            let sum: f64 = p.iter().filter_map(Value::as_f64).sum::<f64>().max(1.0);
            p.iter()
                .map(|x| (x.as_f64().unwrap_or(0.0) / sum * total as f64) as usize)
                .collect()
        }
        Some(_) => {
            b.warnings.push(format!(
                "blocks[{i}].table.widths_pct length differs from the column count; ignored"
            ));
            vec![total / ncols; ncols]
        }
        None => vec![total / ncols; ncols],
    };
    let mut trs = Vec::new();
    for (ri, row) in rows.iter().enumerate() {
        let cells = row.as_array().cloned().unwrap_or_else(|| vec![row.clone()]);
        let mut tcs = Vec::new();
        for (ci, w) in widths.iter().enumerate() {
            let text = cells.get(ci).map(cell_text).unwrap_or_default();
            let mut run = Run::new().add_text(text);
            let mut tc = TableCell::new().width(*w, WidthType::Dxa);
            if header && ri == 0 {
                run = run.bold();
                tc = tc.shading(Shading::new().fill("D9E2F3"));
            }
            tcs.push(tc.add_paragraph(Paragraph::new().add_run(run)));
        }
        trs.push(TableRow::new(tcs));
    }
    let plain = t.get("style").and_then(Value::as_str) == Some("plain");
    let tbl = if plain {
        Table::without_borders(trs)
    } else {
        Table::new(trs)
    };
    Ok(tbl.set_grid(widths).width(total, WidthType::Dxa))
}

fn png_dims(buf: &[u8]) -> Option<(u32, u32)> {
    if buf.len() >= 24 && buf.starts_with(b"\x89PNG\r\n\x1a\n") {
        let w = u32::from_be_bytes(buf[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(buf[20..24].try_into().ok()?);
        return Some((w, h));
    }
    None
}

fn image_paragraph(im: &Value, b: &mut Build) -> Result<Paragraph, String> {
    let path = match im {
        Value::String(p) => p.clone(),
        _ => s(im, "path").ok_or("image needs `path`")?,
    };
    let p = Path::new(&path);
    if !p.is_absolute() {
        return Err(format!("image path `{path}` must be absolute"));
    }
    let buf = std::fs::read(p).map_err(|e| format!("cannot read {path}: {e}"))?;
    let pic = match png_dims(&buf) {
        Some((w, h)) => Pic::new_with_dimensions(buf, w, h),
        None => {
            if !(buf.starts_with(&[0xFF, 0xD8, 0xFF]) || buf.starts_with(b"GIF8")) {
                return Err(format!("{path} is not a PNG or JPEG"));
            }
            std::panic::catch_unwind(|| Pic::new(&buf))
                .map_err(|_| format!("{path}: undecodable image"))?
        }
    };
    let (nw, nh) = (pic.size.0 / EMU_PER_PX, pic.size.1 / EMU_PER_PX);
    let (nw, nh) = (nw.max(1), nh.max(1));
    let want_w = im.get("width_px").and_then(Value::as_u64).map(|v| v as u32);
    let want_h = im
        .get("height_px")
        .and_then(Value::as_u64)
        .map(|v| v as u32);
    let (mut w, mut h) = match (want_w, want_h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, (u64::from(w) * u64::from(nh) / u64::from(nw)) as u32),
        (None, Some(h)) => ((u64::from(h) * u64::from(nw) / u64::from(nh)) as u32, h),
        (None, None) => (nw, nh),
    };
    let max_w = b.text_width_twips * EMU_PER_TWIP / EMU_PER_PX;
    if w > max_w {
        h = (u64::from(h) * u64::from(max_w) / u64::from(w.max(1))) as u32;
        w = max_w;
    }
    let pic = pic.size(w.max(1) * EMU_PER_PX, h.max(1) * EMU_PER_PX);
    Ok(Paragraph::new().add_run(Run::new().add_image(pic)))
}

/// The JSON Schema of the docx `create` spec.
pub fn schema() -> Value {
    let run = json!({"oneOf": [{"type": "string"}, {"type": "object", "properties": {
        "text": {"type": "string"}, "bold": {"type": "boolean"}, "italic": {"type": "boolean"},
        "underline": {"type": "boolean"}, "strike": {"type": "boolean"},
        "code": {"type": "boolean", "description": "monospace (Courier New)"},
        "color": {"type": "string", "description": "hex RGB, e.g. \"C00000\" or \"#C00000\""},
        "highlight": {"type": "string", "description": "Word highlight name: yellow, green, cyan, magenta, ..."},
        "size": {"type": "number", "description": "points"},
        "link": {"type": "string", "description": "URL, or #bookmark for an internal link"}},
        "required": ["text"]}]});
    let text = json!({"oneOf": [{"type": "string"}, {"type": "array", "items": run}]});
    let item = json!({"oneOf": [{"type": "string"}, {"type": "object", "properties": {
        "text": text, "children": {"type": "array", "description": "nested items (same shape)"}}}]});
    json!({
      "type": "object",
      "description": "A Word document. `.dotx` output when the path ends so. Image paths are absolute.",
      "properties": {
        "properties": {"type": "object", "properties": {"title": {"type": "string"}, "author": {"type": "string"},
            "subject": {"type": "string"}, "keywords": {"type": "string"}, "description": {"type": "string"}}},
        "page": {"type": "object", "properties": {
            "size": {"enum": ["a4", "letter"], "default": "a4"},
            "orientation": {"enum": ["portrait", "landscape"], "default": "portrait"},
            "margins_mm": {"type": "number", "default": 25}}},
        "default_font": {"type": "object", "properties": {"name": {"type": "string"}, "size": {"type": "number", "description": "points"}}},
        "header": {"type": "string", "description": "header text; {page} and {pages} become page fields"},
        "footer": {"type": "string", "description": "footer text, e.g. \"Page {page} of {pages}\""},
        "blocks": {"type": "array", "description": "body in order; each block has exactly one of these keys", "items": {"oneOf": [
          {"type": "object", "properties": {"heading": text, "level": {"type": "integer", "minimum": 1, "maximum": 6}}, "required": ["heading"]},
          {"type": "object", "properties": {"paragraph": text,
              "style": {"type": "string", "description": "paragraph style id, e.g. Quote, Title, Caption"},
              "align": {"enum": ["left", "center", "right", "justify"]}}, "required": ["paragraph"]},
          {"type": "object", "properties": {"list": {"type": "array", "items": item}, "ordered": {"type": "boolean"}}, "required": ["list"]},
          {"type": "object", "properties": {"table": {"type": "object", "properties": {
              "rows": {"type": "array", "items": {"type": "array"}},
              "header": {"type": "boolean", "default": true, "description": "first row is a bold shaded header"},
              "widths_pct": {"type": "array", "items": {"type": "number"}},
              "style": {"enum": ["grid", "plain"], "default": "grid"}}, "required": ["rows"]}}, "required": ["table"]},
          {"type": "object", "properties": {"image": {"type": "object", "properties": {
              "path": {"type": "string", "description": "absolute path to a PNG or JPEG"},
              "width_px": {"type": "integer"}, "height_px": {"type": "integer"}, "caption": {"type": "string"}},
              "required": ["path"]}}, "required": ["image"]},
          {"type": "object", "properties": {"page_break": {"const": true}}, "required": ["page_break"]},
          {"type": "object", "properties": {"toc": {"const": true}, "levels": {"type": "integer", "default": 3}}, "required": ["toc"]}
        ]}}
      },
      "examples": [{"properties": {"title": "Report"}, "footer": "Page {page} of {pages}", "blocks": [
        {"heading": "Overview", "level": 1}, {"paragraph": [{"text": "Bold ", "bold": true}, {"text": "link", "link": "https://example.com"}]},
        {"list": ["one", {"text": "two", "children": ["two.a"]}], "ordered": true},
        {"table": {"rows": [["Name", "Qty"], ["Apples", "3"]], "widths_pct": [70, 30]}}]}]
    })
}
