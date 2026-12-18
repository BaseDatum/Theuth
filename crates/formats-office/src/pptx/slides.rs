//! Package-level slide operations: a slide from a layout's placeholders (template create, `add_slide`), notes,
//! remove and move. Untouched parts are never rewritten.

use std::path::PathBuf;

use formats::FmtError;
use serde_json::Value;

use super::pkg::{self, Pkg, xml_escape};
use super::read;

/// A slide as the create spec / `add_slide` op describes it.
#[derive(Clone, Debug, Default)]
pub struct SlideSpec {
    pub layout: String,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub bullets: Vec<(u32, String)>,
    pub left: Vec<(u32, String)>,
    pub right: Vec<(u32, String)>,
    pub image: Option<PathBuf>,
    pub table: Option<Vec<Vec<String>>>,
    pub chart: Option<ChartSpec>,
    pub placeholders: Vec<(String, Vec<(u32, String)>)>,
    pub notes: Option<String>,
}

/// A chart on a slide.
#[derive(Clone, Debug, Default)]
pub struct ChartSpec {
    pub kind: String,
    pub title: Option<String>,
    pub categories: Vec<String>,
    pub series: Vec<(String, Vec<f64>)>,
}

impl ChartSpec {
    /// The chart's data as a table (header = categories).
    pub fn as_table(&self) -> Vec<Vec<String>> {
        let mut rows = vec![
            std::iter::once(String::new())
                .chain(self.categories.iter().cloned())
                .collect(),
        ];
        for (name, vals) in &self.series {
            rows.push(
                std::iter::once(name.clone())
                    .chain(vals.iter().map(|v| v.to_string()))
                    .collect(),
            );
        }
        rows
    }
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Bullets: strings, or `{text, level}` objects (level 0..8).
fn bullets(v: Option<&Value>, warn: &mut Vec<String>, at: &str) -> Vec<(u32, String)> {
    let Some(v) = v else { return Vec::new() };
    match v {
        Value::Array(a) => a
            .iter()
            .filter_map(|b| match b {
                Value::Object(o) => {
                    let t = o.get("text").and_then(text_of)?;
                    let lvl = o.get("level").and_then(Value::as_u64).unwrap_or(0).min(8) as u32;
                    Some((lvl, t))
                }
                other => text_of(other).map(|t| (0, t)).or_else(|| {
                    warn.push(format!("{at}: a bullet that is not text was skipped"));
                    None
                }),
            })
            .collect(),
        other => text_of(other)
            .map(|t| t.lines().map(|l| (0, l.to_string())).collect())
            .unwrap_or_default(),
    }
}

const SLIDE_KEYS: &[&str] = &[
    "layout",
    "title",
    "subtitle",
    "bullets",
    "left",
    "right",
    "image",
    "table",
    "chart",
    "placeholders",
    "notes",
];

impl SlideSpec {
    /// Parse one slide object; unknown keys warn.
    pub fn parse(v: &Value, at: &str, warn: &mut Vec<String>) -> Result<Self, FmtError> {
        let o = v
            .as_object()
            .ok_or_else(|| FmtError::Args(format!("{at} must be an object")))?;
        for k in o.keys() {
            if !SLIDE_KEYS.contains(&k.as_str()) {
                warn.push(format!("{at}: unknown key `{k}` ignored"));
            }
        }
        let s = |k: &str| o.get(k).and_then(text_of);
        let table = match o.get("table") {
            None | Some(Value::Null) => None,
            Some(Value::Array(rows)) => Some(
                rows.iter()
                    .map(|r| match r {
                        Value::Array(c) => {
                            Ok(c.iter().map(|x| text_of(x).unwrap_or_default()).collect())
                        }
                        _ => Err(FmtError::Args(format!(
                            "{at}.table must be an array of rows (arrays)"
                        ))),
                    })
                    .collect::<Result<Vec<Vec<String>>, _>>()?,
            ),
            Some(_) => {
                return Err(FmtError::Args(format!(
                    "{at}.table must be an array of rows"
                )));
            }
        };
        let chart = match o.get("chart") {
            None | Some(Value::Null) => None,
            Some(Value::Object(c)) => {
                let categories = c
                    .get("categories")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(text_of).collect());
                let series = c
                    .get("series")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .enumerate()
                            .map(|(i, s)| {
                                let name = s
                                    .get("name")
                                    .and_then(text_of)
                                    .unwrap_or_else(|| format!("Series {}", i + 1));
                                let vals = s
                                    .get("values")
                                    .and_then(Value::as_array)
                                    .map(|v| v.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect())
                                    .unwrap_or_default();
                                (name, vals)
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                if series.is_empty() {
                    return Err(FmtError::Args(format!(
                        "{at}.chart needs `series`: [{{name, values}}]"
                    )));
                }
                Some(ChartSpec {
                    kind: c
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("column")
                        .to_string(),
                    title: c.get("title").and_then(text_of),
                    categories: categories.unwrap_or_default(),
                    series,
                })
            }
            Some(_) => return Err(FmtError::Args(format!("{at}.chart must be an object"))),
        };
        let placeholders = match o.get("placeholders") {
            Some(Value::Object(m)) => m
                .iter()
                .map(|(k, v)| (k.clone(), bullets(Some(v), warn, at)))
                .collect(),
            Some(Value::Null) | None => Vec::new(),
            Some(_) => {
                return Err(FmtError::Args(format!(
                    "{at}.placeholders must be an object"
                )));
            }
        };
        let mut spec = SlideSpec {
            layout: s("layout").unwrap_or_default(),
            title: s("title"),
            subtitle: s("subtitle"),
            bullets: bullets(o.get("bullets"), warn, at),
            left: bullets(o.get("left"), warn, at),
            right: bullets(o.get("right"), warn, at),
            image: s("image").map(PathBuf::from),
            table,
            chart,
            placeholders,
            notes: s("notes"),
        };
        if spec.layout.is_empty() {
            spec.layout = spec.default_kind().to_string();
        }
        Ok(spec)
    }

    /// Built-in kind implied by the content when `layout` is absent.
    fn default_kind(&self) -> &'static str {
        if self.chart.is_some() {
            "chart"
        } else if self.table.is_some() {
            "table"
        } else if self.image.is_some() {
            "image"
        } else if !self.left.is_empty() || !self.right.is_empty() {
            "two_column"
        } else if self.subtitle.is_some() && self.bullets.is_empty() {
            "title"
        } else {
            "bullets"
        }
    }
}

/// A layout in the package.
#[derive(Clone, Debug)]
pub struct Layout {
    pub part: String,
    pub name: String,
    pub typ: String,
}

/// Every slide layout, in part-number order.
pub fn layouts(pkg: &mut Pkg) -> Vec<Layout> {
    let mut names: Vec<String> = pkg
        .part_names()
        .into_iter()
        .filter(|n| {
            n.starts_with("ppt/slideLayouts/") && n.ends_with(".xml") && !n.contains("/_rels/")
        })
        .collect();
    names.sort_by_key(|n| {
        n.trim_start_matches("ppt/slideLayouts/slideLayout")
            .trim_end_matches(".xml")
            .parse::<u32>()
            .unwrap_or(u32::MAX)
    });
    names
        .into_iter()
        .filter_map(|part| {
            let xml = pkg.try_str(&part)?;
            let typ = pkg::elements(&xml, "sldLayout")
                .first()
                .and_then(|t| pkg::attr(t, "type"))
                .unwrap_or("cust");
            Some(Layout {
                name: read::layout_name(&xml).unwrap_or_default(),
                typ: typ.to_string(),
                part,
            })
        })
        .collect()
}

/// Pick a layout by built-in kind or by name.
pub fn pick_layout<'a>(
    all: &'a [Layout],
    want: &str,
    warn: &mut Vec<String>,
) -> Result<&'a Layout, FmtError> {
    if all.is_empty() {
        return Err(FmtError::Parse("the deck has no slide layouts".into()));
    }
    let w = want.trim().to_ascii_lowercase();
    if let Some(l) = all.iter().find(|l| l.name.to_ascii_lowercase() == w) {
        return Ok(l);
    }
    let (types, names): (&[&str], &[&str]) = match w.as_str() {
        "title" => (&["title"], &["title slide"]),
        "bullets" | "content" => (&["obj", "tx"], &["title and content"]),
        "two_column" => (&["twoObj", "twoTxTwoObj"], &["two content", "comparison"]),
        "section" => (&["secHead"], &["section header"]),
        "image" | "table" | "chart" | "title_only" => {
            (&["titleOnly", "obj"], &["title only", "title and content"])
        }
        "blank" => (&["blank"], &["blank"]),
        _ => (&[], &[]),
    };
    for t in types {
        if let Some(l) = all.iter().find(|l| l.typ == *t) {
            return Ok(l);
        }
    }
    for n in names {
        if let Some(l) = all.iter().find(|l| l.name.to_ascii_lowercase() == *n) {
            return Ok(l);
        }
    }
    let fallback = all.iter().find(|l| l.typ == "obj").unwrap_or(&all[0]);
    warn.push(format!(
        "layout `{want}` not found; used `{}` (layouts: {})",
        fallback.name,
        all.iter()
            .map(|l| l.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ));
    Ok(fallback)
}

/// A placeholder of a layout.
struct Ph {
    typ: String,
    idx: Option<String>,
    name: String,
    tag: String,
}

fn layout_placeholders(xml: &str) -> Vec<Ph> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = xml[i..].find("<p:sp>").or_else(|| xml[i..].find("<p:sp ")) {
        let s = i + off;
        let Some(e) = xml[s..].find("</p:sp>").map(|e| e + s + 7) else {
            break;
        };
        let sp = &xml[s..e];
        i = e;
        let Some(tag) = pkg::elements(sp, "ph").into_iter().next() else {
            continue;
        };
        let typ = pkg::attr(tag, "type").unwrap_or("obj").to_string();
        if matches!(typ.as_str(), "dt" | "ftr" | "sldNum" | "hdr") {
            continue;
        }
        let name = pkg::elements(sp, "cNvPr")
            .first()
            .and_then(|t| pkg::attr(t, "name"))
            .unwrap_or("")
            .to_string();
        // Normalise the tag to an empty element.
        let mut t = tag.trim_end_matches('>').trim_end_matches('/').to_string();
        t.push_str("/>");
        out.push(Ph {
            idx: pkg::attr(tag, "idx").map(str::to_string),
            typ,
            name: pkg::xml_unescape(&name),
            tag: t,
        });
    }
    out
}

fn paras_xml(items: &[(u32, String)]) -> String {
    if items.is_empty() {
        return "<a:p><a:endParaRPr lang=\"en-US\" dirty=\"0\"/></a:p>".into();
    }
    let mut s = String::new();
    for (lvl, text) in items {
        s.push_str("<a:p>");
        if *lvl > 0 {
            s.push_str(&format!("<a:pPr lvl=\"{lvl}\"/>"));
        }
        for (k, line) in text.split('\n').enumerate() {
            if k > 0 {
                s.push_str("<a:br><a:rPr lang=\"en-US\" dirty=\"0\"/></a:br>");
            }
            s.push_str(&format!(
                "<a:r><a:rPr lang=\"en-US\" dirty=\"0\"/><a:t>{}</a:t></a:r>",
                xml_escape(line)
            ));
        }
        s.push_str("</a:p>");
    }
    s
}

const NS: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main""#;
const TREE_HEAD: &str = r#"<p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>"#;

fn image_dims(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() > 24 && b.starts_with(b"\x89PNG") {
        let w = u32::from_be_bytes(b[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(b[20..24].try_into().ok()?);
        return Some((w, h));
    }
    if b.starts_with(&[0xFF, 0xD8]) {
        let mut i = 2;
        while i + 9 < b.len() {
            if b[i] != 0xFF {
                i += 1;
                continue;
            }
            let m = b[i + 1];
            let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
            if (0xC0..=0xCF).contains(&m) && m != 0xC4 && m != 0xC8 && m != 0xCC {
                let h = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
                let w = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
                return Some((w, h));
            }
            i += 2 + len;
        }
    }
    None
}

/// Image format (ext, content type) from magic bytes.
pub fn image_kind(b: &[u8]) -> Option<(&'static str, &'static str)> {
    if b.starts_with(b"\x89PNG") {
        Some(("png", "image/png"))
    } else if b.starts_with(&[0xFF, 0xD8]) {
        Some(("jpeg", "image/jpeg"))
    } else if b.starts_with(b"GIF8") {
        Some(("gif", "image/gif"))
    } else {
        None
    }
}

fn table_xml(id: u32, rows: &[Vec<String>], x: u64, y: u64, cx: u64) -> String {
    let ncols = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let colw = cx / ncols as u64;
    let rowh = 370_840u64;
    let mut s = format!(
        r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="{id}" name="Table {id}"/><p:cNvGraphicFramePr><a:graphicFrameLocks noGrp="1"/></p:cNvGraphicFramePr><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{}" cy="{}"/></p:xfrm><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl><a:tblPr firstRow="1" bandRow="1"/><a:tblGrid>"#,
        colw * ncols as u64,
        rowh * rows.len() as u64
    );
    for _ in 0..ncols {
        s.push_str(&format!("<a:gridCol w=\"{colw}\"/>"));
    }
    s.push_str("</a:tblGrid>");
    let border = "<a:solidFill><a:srgbClr val=\"808080\"/></a:solidFill>";
    for (ri, r) in rows.iter().enumerate() {
        s.push_str(&format!("<a:tr h=\"{rowh}\">"));
        for c in 0..ncols {
            let t = r.get(c).map(String::as_str).unwrap_or("");
            let b = if ri == 0 { " b=\"1\"" } else { "" };
            s.push_str(&format!(
                "<a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang=\"en-US\"{b} dirty=\"0\"/><a:t>{}</a:t></a:r></a:p></a:txBody><a:tcPr><a:lnL w=\"6350\">{border}</a:lnL><a:lnR w=\"6350\">{border}</a:lnR><a:lnT w=\"6350\">{border}</a:lnT><a:lnB w=\"6350\">{border}</a:lnB></a:tcPr></a:tc>",
                xml_escape(t)
            ));
        }
        s.push_str("</a:tr>");
    }
    s.push_str("</a:tbl></a:graphicData></a:graphic></p:graphicFrame>");
    s
}

/// Add a slide built from a layout of `pkg` at 1-based position `at` (None = end). Returns the slide part.
pub fn add_slide(
    pkg: &mut Pkg,
    spec: &SlideSpec,
    at: Option<usize>,
    warn: &mut Vec<String>,
) -> Result<String, FmtError> {
    let all = layouts(pkg);
    let layout = pick_layout(&all, &spec.layout, warn)?.clone();
    let lxml = pkg.read_str(&layout.part)?;
    let phs = layout_placeholders(&lxml);
    let (sw, sh) = read::slide_size(pkg).unwrap_or((9_144_000, 6_858_000));

    let part = pkg.fresh_name("ppt/slides/", "slide", "xml");
    pkg.add_override(&part, pkg::CT_SLIDE);
    pkg.add_rel(&part, pkg::REL_LAYOUT, &pkg::relative(&part, &layout.part));

    // Values per placeholder.
    let mut values: Vec<Option<Vec<(u32, String)>>> = vec![None; phs.len()];
    let is_title = |p: &Ph| p.typ == "title" || p.typ == "ctrTitle";
    let is_body = |p: &Ph| matches!(p.typ.as_str(), "body" | "obj" | "tx");
    let body_slots: Vec<usize> = (0..phs.len()).filter(|&i| is_body(&phs[i])).collect();
    if let Some(t) = &spec.title {
        match phs.iter().position(is_title) {
            Some(i) => values[i] = Some(vec![(0, t.clone())]),
            None => warn.push(format!(
                "layout `{}` has no title placeholder; title skipped",
                layout.name
            )),
        }
    }
    let mut next_body = 0usize;
    if let Some(sub) = &spec.subtitle {
        let slot = phs.iter().position(|p| p.typ == "subTitle").or_else(|| {
            let s = body_slots.get(next_body).copied();
            next_body += 1;
            s
        });
        match slot {
            Some(i) => values[i] = Some(vec![(0, sub.clone())]),
            None => warn.push(format!(
                "layout `{}` has no subtitle placeholder; subtitle skipped",
                layout.name
            )),
        }
    }
    for list in [&spec.bullets, &spec.left, &spec.right] {
        if list.is_empty() {
            continue;
        }
        match body_slots.get(next_body) {
            Some(&i) => values[i] = Some(list.clone()),
            None => warn.push(format!(
                "layout `{}` has no free body placeholder; text skipped",
                layout.name
            )),
        }
        next_body += 1;
    }
    for (key, items) in &spec.placeholders {
        let k = key.to_ascii_lowercase();
        let slot = phs.iter().position(|p| {
            p.name.to_ascii_lowercase() == k
                || p.idx.as_deref() == Some(key.as_str())
                || p.typ.to_ascii_lowercase() == k
                || (k == "title" && is_title(p))
                || (k == "subtitle" && p.typ == "subTitle")
        });
        let slot = slot.or_else(|| match k.as_str() {
            "body" | "content" | "left" => body_slots.first().copied(),
            "body2" | "right" => body_slots.get(1).copied(),
            _ => None,
        });
        match slot {
            Some(i) => values[i] = Some(items.clone()),
            None => warn.push(format!(
                "placeholder `{key}` not in layout `{}` (placeholders: {})",
                layout.name,
                phs.iter()
                    .map(|p| format!("{}[{}]", p.name, p.typ))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    let mut shapes = String::new();
    let mut id = 2u32;
    for (p, v) in phs.iter().zip(&values) {
        if v.is_none() && !is_title(p) {
            continue;
        }
        let items = v.clone().unwrap_or_default();
        shapes.push_str(&format!(
            "<p:sp><p:nvSpPr><p:cNvPr id=\"{id}\" name=\"{}\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr>{}</p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/>{}</p:txBody></p:sp>",
            xml_escape(&p.name),
            p.tag,
            paras_xml(&items)
        ));
        id += 1;
    }
    let (bx, by, bw, bh) = (sw / 12, sh * 22 / 100, sw * 10 / 12, sh * 68 / 100);
    if let Some(path) = &spec.image {
        match std::fs::read(path) {
            Ok(bytes) => match image_kind(&bytes) {
                Some((ext, ct)) => {
                    let media = pkg.fresh_name("ppt/media/", "image", ext);
                    pkg.write(&media, bytes.clone());
                    pkg.ensure_default(ext, ct);
                    let rid = pkg.add_rel(&part, pkg::REL_IMAGE, &pkg::relative(&part, &media));
                    let (iw, ih) = image_dims(&bytes).unwrap_or((4, 3));
                    let (iw, ih) = (iw.max(1) as u64, ih.max(1) as u64);
                    let (mut cx, mut cy) = (bw, bw * ih / iw);
                    if cy > bh {
                        cy = bh;
                        cx = bh * iw / ih;
                    }
                    let (x, y) = (bx + (bw - cx) / 2, by + (bh - cy) / 2);
                    shapes.push_str(&format!(
                        "<p:pic><p:nvPicPr><p:cNvPr id=\"{id}\" name=\"Picture {id}\"/><p:cNvPicPr><a:picLocks noChangeAspect=\"1\"/></p:cNvPicPr><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed=\"{rid}\"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x=\"{x}\" y=\"{y}\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr></p:pic>"
                    ));
                    id += 1;
                }
                None => warn.push(format!(
                    "image {} is not PNG/JPEG/GIF; skipped",
                    path.display()
                )),
            },
            Err(e) => warn.push(format!("image {}: {e}; skipped", path.display())),
        }
    }
    let mut table = spec.table.clone();
    if let Some(c) = &spec.chart {
        warn.push("charts on template slides are written as a data table (native charts need no template)".into());
        table.get_or_insert_with(|| c.as_table());
    }
    if let Some(rows) = &table {
        shapes.push_str(&table_xml(id, rows, bx, by, bw));
    }

    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:sld {NS}><p:cSld><p:spTree>{TREE_HEAD}{shapes}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"
    );
    pkg.write(&part, xml);

    // Register in presentation.xml.
    let rid = pkg.add_rel(
        "ppt/presentation.xml",
        pkg::REL_SLIDE,
        &pkg::relative("ppt/presentation.xml", &part),
    );
    let list = pkg.slides()?;
    let next_id = list.iter().map(|s| s.0).max().unwrap_or(255).max(255) + 1;
    let mut entries: Vec<(u32, String)> = list.into_iter().map(|(i, r, _)| (i, r)).collect();
    let pos = at
        .map(|a| a.saturating_sub(1).min(entries.len()))
        .unwrap_or(entries.len());
    entries.insert(pos, (next_id, rid));
    pkg.set_slide_list(&entries)?;
    pkg.normalize_presentation_rels()?;

    if let Some(n) = &spec.notes {
        set_notes(pkg, &part, n, warn)?;
    }
    Ok(part)
}

/// Set (or create) the speaker notes of a slide part.
pub fn set_notes(
    pkg: &mut Pkg,
    slide: &str,
    text: &str,
    warn: &mut Vec<String>,
) -> Result<(), FmtError> {
    let items: Vec<(u32, String)> = text.lines().map(|l| (0, l.to_string())).collect();
    let body = format!(
        "<p:txBody><a:bodyPr/><a:lstStyle/>{}</p:txBody>",
        paras_xml(&items)
    );
    if let Some(np) = pkg.rel_target(slide, pkg::REL_NOTES).filter(|n| pkg.has(n)) {
        let xml = pkg.read_str(&np)?;
        // The body placeholder's shape.
        let mut i = 0;
        while let Some(off) = xml[i..].find("<p:sp>").or_else(|| xml[i..].find("<p:sp ")) {
            let s = i + off;
            let Some(e) = xml[s..].find("</p:sp>").map(|e| e + s) else {
                break;
            };
            let sp = &xml[s..e];
            i = e + 7;
            let is_body = pkg::elements(sp, "ph")
                .first()
                .is_some_and(|t| pkg::attr(t, "type") == Some("body"));
            if !is_body {
                continue;
            }
            let new_sp = match pkg::section_span(sp, "p:txBody") {
                Some((a, b)) => format!("{}{}{}", &sp[..a], body, &sp[b..]),
                None => format!("{sp}{body}"),
            };
            pkg.write(&np, format!("{}{}{}", &xml[..s], new_sp, &xml[e..]));
            return Ok(());
        }
        warn.push(format!(
            "notes of {slide} have no body placeholder; notes not set"
        ));
        return Ok(());
    }
    let Some(master) = pkg.rel_target("ppt/presentation.xml", pkg::REL_NOTES_MASTER) else {
        warn.push("the deck has no notes master; speaker notes skipped".into());
        return Ok(());
    };
    let np = pkg.fresh_name("ppt/notesSlides/", "notesSlide", "xml");
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:notes {NS}><p:cSld><p:spTree>{TREE_HEAD}<p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Slide Image Placeholder 1\"/><p:cNvSpPr><a:spLocks noGrp=\"1\" noRot=\"1\" noChangeAspect=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"sldImg\"/></p:nvPr></p:nvSpPr><p:spPr/></p:sp><p:sp><p:nvSpPr><p:cNvPr id=\"3\" name=\"Notes Placeholder 2\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"body\" idx=\"1\"/></p:nvPr></p:nvSpPr><p:spPr/>{body}</p:sp></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:notes>"
    );
    pkg.write(&np, xml);
    pkg.add_override(&np, pkg::CT_NOTES);
    pkg.add_rel(&np, pkg::REL_NOTES_MASTER, &pkg::relative(&np, &master));
    pkg.add_rel(&np, pkg::REL_SLIDE, &pkg::relative(&np, slide));
    pkg.add_rel(slide, pkg::REL_NOTES, &pkg::relative(slide, &np));
    Ok(())
}

/// Remove the slide at 1-based `index` with its notes.
pub fn remove_slide(pkg: &mut Pkg, index: usize) -> Result<String, FmtError> {
    let list = pkg.slides()?;
    if index == 0 || index > list.len() {
        return Err(FmtError::Args(format!(
            "slide {index} does not exist (the deck has {})",
            list.len()
        )));
    }
    let (_, rid, part) = list[index - 1].clone();
    let entries: Vec<(u32, String)> = list
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != index - 1)
        .map(|(_, (i, r, _))| (*i, r.clone()))
        .collect();
    pkg.set_slide_list(&entries)?;
    pkg.remove_rel("ppt/presentation.xml", &rid);
    if let Some(np) = pkg.rel_target(&part, pkg::REL_NOTES) {
        pkg.delete(&np);
        pkg.delete(&pkg::rels_name(&np));
        pkg.remove_override(&np);
    }
    pkg.delete(&part);
    pkg.delete(&pkg::rels_name(&part));
    pkg.remove_override(&part);
    pkg.normalize_presentation_rels()?;
    Ok(part)
}

/// Move a slide from 1-based `from` to `to`.
pub fn move_slide(pkg: &mut Pkg, from: usize, to: usize) -> Result<(), FmtError> {
    let list = pkg.slides()?;
    let n = list.len();
    if from == 0 || from > n || to == 0 || to > n {
        return Err(FmtError::Args(format!(
            "move_slide {from} → {to}: the deck has {n} slides"
        )));
    }
    let mut entries: Vec<(u32, String)> = list.into_iter().map(|(i, r, _)| (i, r)).collect();
    let e = entries.remove(from - 1);
    entries.insert(to - 1, e);
    pkg.set_slide_list(&entries)
}

/// Apply `replace` to every slide and notes slide; returns the count.
pub fn replace_all(
    pkg: &mut Pkg,
    find: &str,
    rep: &str,
    all: bool,
    match_case: bool,
) -> Result<usize, FmtError> {
    let mut total = 0;
    for (_, _, part) in pkg.slides()? {
        let mut parts = vec![part.clone()];
        if let Some(np) = pkg.rel_target(&part, pkg::REL_NOTES) {
            parts.push(np);
        }
        for p in parts {
            if !all && total > 0 {
                return Ok(total);
            }
            let xml = pkg.read_str(&p)?;
            let (out, n) = super::text::replace_in_xml(&xml, find, rep, all, match_case);
            if n > 0 {
                pkg.write(&p, out);
                total += n;
            }
        }
    }
    Ok(total)
}
