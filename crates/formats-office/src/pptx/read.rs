//! Read a deck: slides in show order with titles, text, tables, pictures, charts, layouts and notes.

use quick_xml::Reader;
use quick_xml::events::Event;
use serde_json::{Value, json};

use super::pkg::{self, Pkg};
use formats::FmtError;

/// One slide as read.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Slide {
    /// 1-based position.
    pub index: usize,
    /// Part name (`ppt/slides/slide3.xml`).
    pub part: String,
    /// Title placeholder text.
    pub title: Option<String>,
    /// Layout name (`<p:cSld name>` of its layout).
    pub layout: Option<String>,
    /// Non-title paragraphs with their outline level.
    pub paragraphs: Vec<(u32, String)>,
    /// Tables: rows of cell text.
    pub tables: Vec<Vec<Vec<String>>>,
    /// `<p:pic>` count.
    pub images: usize,
    /// Charts (graphic frames whose data is a chart).
    pub charts: usize,
    /// Speaker notes text.
    pub notes: Option<String>,
}

impl Slide {
    /// Every text on the slide (title, paragraphs, table cells, notes), one per line.
    pub fn all_text(&self) -> Vec<String> {
        let mut v = Vec::new();
        if let Some(t) = &self.title {
            v.push(t.clone());
        }
        v.extend(self.paragraphs.iter().map(|(_, p)| p.clone()));
        for t in &self.tables {
            for r in t {
                v.push(r.join(" | "));
            }
        }
        if let Some(n) = &self.notes {
            v.extend(n.lines().map(str::to_string));
        }
        v
    }
}

/// Parsed shapes of one slide-like part.
#[derive(Default)]
struct Parsed {
    title: Option<String>,
    paragraphs: Vec<(u32, String)>,
    body_ph: Vec<String>,
    tables: Vec<Vec<Vec<String>>>,
    images: usize,
    charts: usize,
}

fn local(name: &[u8]) -> &[u8] {
    match name.iter().rposition(|&c| c == b':') {
        Some(i) => &name[i + 1..],
        None => name,
    }
}

fn attr_of(e: &quick_xml::events::BytesStart<'_>, key: &[u8]) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| local(a.key.as_ref().as_bytes()) == key)
        .map(|a| {
            let raw = a.value.to_string();
            pkg::xml_unescape(&raw)
        })
}

fn parse_part(xml: &str) -> Result<Parsed, FmtError> {
    let mut r = Reader::from_str(xml);
    let mut out = Parsed::default();
    // Shape state
    let mut ph: Option<String> = None;
    let mut sp_paras: Vec<(u32, String)> = Vec::new();
    let mut in_sp = 0usize;
    // Paragraph state
    let mut para: Option<(u32, String)> = None;
    let mut in_t = false;
    // Table state
    let mut table: Option<Vec<Vec<String>>> = None;
    let mut cell: Option<String> = None;
    let mut depth = 0i64;
    loop {
        let ev = r
            .read_event()
            .map_err(|e| FmtError::Parse(format!("slide XML: {e}")))?;
        let is_empty = matches!(ev, Event::Empty(_));
        match &ev {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            _ => {}
        }
        match ev {
            Event::Start(e) | Event::Empty(e) => {
                let name = local(e.name().as_ref().as_bytes()).to_vec();
                match name.as_slice() {
                    b"sp" => {
                        in_sp += 1;
                        ph = None;
                        sp_paras.clear();
                    }
                    b"ph" if in_sp > 0 => {
                        ph = Some(attr_of(&e, b"type").unwrap_or_else(|| "obj".into()));
                    }
                    b"p" => para = Some((0, String::new())),
                    b"pPr" => {
                        if let Some(p) = para.as_mut() {
                            p.0 = attr_of(&e, b"lvl")
                                .and_then(|v| v.parse().ok())
                                .unwrap_or(0);
                        }
                    }
                    b"t" => in_t = true,
                    b"br" => {
                        if let Some(p) = para.as_mut() {
                            p.1.push('\n');
                        }
                    }
                    b"tbl" => table = Some(Vec::new()),
                    b"tr" => {
                        if let Some(t) = table.as_mut() {
                            t.push(Vec::new());
                        }
                    }
                    b"tc" => cell = Some(String::new()),
                    b"pic" => out.images += 1,
                    b"graphicData"
                        if attr_of(&e, b"uri").is_some_and(|u| u.ends_with("/chart")) =>
                    {
                        out.charts += 1;
                    }
                    _ => {}
                }
                // An empty element closes at once.
                if is_empty {
                    close(
                        &name,
                        &mut in_t,
                        &mut para,
                        &mut cell,
                        &mut table,
                        &mut sp_paras,
                        &mut in_sp,
                        &mut ph,
                        &mut out,
                    );
                }
            }
            Event::End(e) => {
                let name = local(e.name().as_ref().as_bytes()).to_vec();
                close(
                    &name,
                    &mut in_t,
                    &mut para,
                    &mut cell,
                    &mut table,
                    &mut sp_paras,
                    &mut in_sp,
                    &mut ph,
                    &mut out,
                );
            }
            Event::Text(t) if in_t => {
                if let Some(p) = para.as_mut() {
                    p.1.push_str(&t.xml10_content());
                }
            }
            Event::GeneralRef(g) if in_t => {
                if let Some(p) = para.as_mut() {
                    if let Ok(Some(c)) = g.resolve_char_ref() {
                        p.1.push(c);
                    } else {
                        let n = g.xml10_content();
                        p.1.push_str(match n.as_ref() {
                            "amp" => "&",
                            "lt" => "<",
                            "gt" => ">",
                            "quot" => "\"",
                            "apos" => "'",
                            _ => "",
                        });
                    }
                }
            }
            Event::Eof if depth != 0 => {
                return Err(FmtError::Parse("slide XML: unclosed elements".into()));
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn close(
    name: &[u8],
    in_t: &mut bool,
    para: &mut Option<(u32, String)>,
    cell: &mut Option<String>,
    table: &mut Option<Vec<Vec<String>>>,
    sp_paras: &mut Vec<(u32, String)>,
    in_sp: &mut usize,
    ph: &mut Option<String>,
    out: &mut Parsed,
) {
    match name {
        b"t" => *in_t = false,
        b"p" => {
            if let Some(p) = para.take() {
                if let Some(c) = cell.as_mut() {
                    if !c.is_empty() {
                        c.push('\n');
                    }
                    c.push_str(&p.1);
                } else if *in_sp > 0 {
                    sp_paras.push(p);
                }
            }
        }
        b"tc" => {
            if let (Some(c), Some(t)) = (cell.take(), table.as_mut())
                && let Some(row) = t.last_mut()
            {
                row.push(c);
            }
        }
        b"tbl" => {
            if let Some(t) = table.take() {
                out.tables.push(t);
            }
        }
        b"sp" if *in_sp > 0 => {
            *in_sp -= 1;
            let paras: Vec<(u32, String)> = std::mem::take(sp_paras);
            match ph.take().as_deref() {
                Some("title") | Some("ctrTitle") => {
                    let t = paras
                        .iter()
                        .map(|p| p.1.trim())
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    if out.title.is_none() && !t.is_empty() {
                        out.title = Some(t);
                    }
                }
                Some(kind @ ("dt" | "ftr" | "sldNum" | "hdr")) => {
                    let _ = kind;
                }
                other => {
                    let is_body = matches!(other, Some("body") | Some("obj"));
                    for p in paras {
                        if p.1.trim().is_empty() {
                            continue;
                        }
                        if is_body {
                            out.body_ph.push(p.1.clone());
                        }
                        out.paragraphs.push(p);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Read every slide of a deck.
pub fn read_slides(pkg: &mut Pkg) -> Result<Vec<Slide>, FmtError> {
    let list = pkg.slides()?;
    let mut out = Vec::new();
    for (i, (_, _, part)) in list.into_iter().enumerate() {
        let xml = pkg.read_str(&part)?;
        let p = parse_part(&xml)?;
        let layout = pkg
            .rel_target(&part, pkg::REL_LAYOUT)
            .and_then(|l| pkg.try_str(&l))
            .and_then(|x| layout_name(&x));
        let notes = match pkg.rel_target(&part, pkg::REL_NOTES) {
            Some(n) if pkg.has(&n) => {
                let nx = pkg.read_str(&n)?;
                let np = parse_part(&nx)?;
                let t = np.body_ph.join("\n");
                if t.trim().is_empty() { None } else { Some(t) }
            }
            _ => None,
        };
        out.push(Slide {
            index: i + 1,
            part,
            title: p.title,
            layout,
            paragraphs: p.paragraphs,
            tables: p.tables,
            images: p.images,
            charts: p.charts,
            notes,
        });
    }
    Ok(out)
}

/// `<p:cSld name="…">` of a layout.
pub fn layout_name(xml: &str) -> Option<String> {
    pkg::elements(xml, "cSld")
        .first()
        .and_then(|t| pkg::attr(t, "name"))
        .map(pkg::xml_unescape)
}

/// Document properties from docProps/core.xml.
pub fn properties(pkg: &mut Pkg) -> Value {
    let Some(core) = pkg.try_str("docProps/core.xml") else {
        return json!({});
    };
    let get = |tag: &str| {
        pkg::section(&core, tag)
            .map(pkg::xml_unescape)
            .filter(|s| !s.is_empty())
    };
    json!({"title": get("title"), "author": get("creator"), "subject": get("subject")})
}

/// Slide size `(cx, cy)` in EMU.
pub fn slide_size(pkg: &mut Pkg) -> Option<(u64, u64)> {
    let pres = pkg.try_str("ppt/presentation.xml")?;
    let t = pkg::elements(&pres, "sldSz").into_iter().next()?;
    Some((
        pkg::attr(t, "cx")?.parse().ok()?,
        pkg::attr(t, "cy")?.parse().ok()?,
    ))
}

/// Markdown: `# deck title`, then one `## title` section per slide.
pub fn to_markdown(slides: &[Slide], deck_title: Option<&str>) -> String {
    let mut md = String::new();
    if let Some(t) = deck_title {
        md.push_str(&format!("# {t}\n\n"));
    }
    for s in slides {
        let title = s
            .title
            .clone()
            .unwrap_or_else(|| format!("Slide {}", s.index));
        md.push_str(&format!("## {}\n\n", title.replace('\n', " ")));
        for (lvl, p) in &s.paragraphs {
            md.push_str(&format!(
                "{}- {}\n",
                "  ".repeat(*lvl as usize),
                p.replace('\n', " ")
            ));
        }
        if !s.paragraphs.is_empty() {
            md.push('\n');
        }
        for t in &s.tables {
            for (ri, row) in t.iter().enumerate() {
                let cells: Vec<String> = row
                    .iter()
                    .map(|c| c.replace('|', "\\|").replace('\n', " "))
                    .collect();
                md.push_str(&format!("| {} |\n", cells.join(" | ")));
                if ri == 0 {
                    md.push_str(&format!("|{}\n", " --- |".repeat(row.len().max(1))));
                }
            }
            md.push('\n');
        }
        if s.images > 0 {
            md.push_str(&format!("*{} picture(s)*\n\n", s.images));
        }
        if s.charts > 0 {
            md.push_str(&format!("*{} chart(s)*\n\n", s.charts));
        }
        if let Some(n) = &s.notes {
            for l in n.lines() {
                md.push_str(&format!("> Notes: {l}\n"));
            }
            md.push('\n');
        }
    }
    md
}

/// Plain text: slide by slide.
pub fn to_text(slides: &[Slide]) -> String {
    let mut s = String::new();
    for sl in slides {
        s.push_str(&format!("--- Slide {} ---\n", sl.index));
        for l in sl.all_text() {
            s.push_str(&l);
            s.push('\n');
        }
        s.push('\n');
    }
    s
}
