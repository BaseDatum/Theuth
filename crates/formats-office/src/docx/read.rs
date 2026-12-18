//! Walk `document.xml` (quick-xml) into a small block model; render it as Markdown, text, HTML or JSON.

use std::collections::{BTreeSet, HashMap};

use formats::FmtError;
use quick_xml::events::{BytesStart, Event};
use serde_json::{Value, json};

use super::pkg::{Package, rels_entries, rels_name, resolve};

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub link: Option<String>,
    /// An image (target part name), `text` is its alt text.
    pub image: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum Block {
    Para {
        style: Option<String>,
        heading: Option<u8>,
        /// (level, ordered)
        list: Option<(u8, bool)>,
        spans: Vec<Span>,
    },
    Table(Vec<Vec<String>>),
}

impl Block {
    pub fn text(&self) -> String {
        match self {
            Block::Para { spans, .. } => spans
                .iter()
                .filter(|s| s.image.is_none())
                .map(|s| s.text.as_str())
                .collect(),
            Block::Table(rows) => rows
                .iter()
                .map(|r| r.join("\t"))
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
}

/// Everything the converters need.
pub(crate) struct Doc {
    pub blocks: Vec<Block>,
    pub styles_used: BTreeSet<String>,
    pub sections: usize,
    pub images: usize,
}

fn attr(e: &BytesStart, local: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == local)
        .and_then(|a| {
            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()
                .map(|v| v.into_owned())
        })
}

fn on(e: &BytesStart) -> bool {
    !matches!(
        attr(e, "val").as_deref(),
        Some("0" | "false" | "off" | "none")
    )
}

/// Style id → heading level, from styles.xml names ("heading 1") or outline levels.
fn heading_styles(pkg: &Package) -> HashMap<String, u8> {
    let mut map = HashMap::new();
    let Some(x) = pkg.get_str("word/styles.xml") else {
        return map;
    };
    let mut r = quick_xml::Reader::from_str(&x);
    let mut cur: Option<String> = None;
    loop {
        match r.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                "style" => cur = attr(&e, "styleId"),
                "name" => {
                    if let (Some(id), Some(n)) = (&cur, attr(&e, "val")) {
                        let n = n.to_ascii_lowercase();
                        if let Some(l) = n
                            .strip_prefix("heading ")
                            .and_then(|l| l.trim().parse::<u8>().ok())
                        {
                            map.insert(id.clone(), l.clamp(1, 9));
                        } else if n == "title" {
                            map.entry(id.clone()).or_insert(1);
                        }
                    }
                }
                "outlineLvl" => {
                    if let (Some(id), Some(l)) =
                        (&cur, attr(&e, "val").and_then(|v| v.parse::<u8>().ok()))
                        && l < 9
                    {
                        map.entry(id.clone()).or_insert(l + 1);
                    }
                }
                _ => {}
            },
            Ok(Event::End(e)) if e.local_name().as_ref() == "style" => cur = None,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    map
}

/// numId → abstract levels that are ordered (not bullets).
fn numbering(pkg: &Package) -> HashMap<String, Vec<bool>> {
    let mut out = HashMap::new();
    let Some(x) = pkg.get_str("word/numbering.xml") else {
        return out;
    };
    let mut r = quick_xml::Reader::from_str(&x);
    let mut abs: HashMap<String, Vec<bool>> = HashMap::new();
    let mut num_to_abs: Vec<(String, String)> = Vec::new();
    let (mut cur_abs, mut cur_num, mut cur_lvl): (Option<String>, Option<String>, usize) =
        (None, None, 0);
    loop {
        match r.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                "abstractNum" => cur_abs = attr(&e, "abstractNumId"),
                "lvl" => cur_lvl = attr(&e, "ilvl").and_then(|v| v.parse().ok()).unwrap_or(0),
                "numFmt" => {
                    if let Some(a) = &cur_abs {
                        let v = abs.entry(a.clone()).or_insert_with(|| vec![false; 9]);
                        if cur_lvl < 9 {
                            v[cur_lvl] =
                                !matches!(attr(&e, "val").as_deref(), Some("bullet" | "none"));
                        }
                    }
                }
                "num" => cur_num = attr(&e, "numId"),
                "abstractNumId" => {
                    if let (Some(n), Some(a)) = (&cur_num, attr(&e, "val")) {
                        num_to_abs.push((n.clone(), a));
                    }
                }
                _ => {}
            },
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "abstractNum" => cur_abs = None,
                "num" => cur_num = None,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    for (n, a) in num_to_abs {
        if let Some(v) = abs.get(&a) {
            out.insert(n, v.clone());
        }
    }
    out
}

/// Parse a Word package's main document.
pub(crate) fn parse(pkg: &Package) -> Result<Doc, FmtError> {
    let doc_name = pkg.doc_name();
    let xml = pkg
        .get_str(&doc_name)
        .ok_or_else(|| FmtError::Parse(format!("missing {doc_name}")))?;
    let rels: HashMap<String, (String, bool)> =
        rels_entries(&pkg.get_str(&rels_name(&doc_name)).unwrap_or_default())
            .into_iter()
            .map(|r| {
                let t = if r.external {
                    r.target.clone()
                } else {
                    resolve(&doc_name, &r.target)
                };
                (r.id, (t, r.external))
            })
            .collect();
    let heads = heading_styles(pkg);
    let nums = numbering(pkg);
    parse_xml(&xml, &rels, &heads, &nums)
}

struct ParaState {
    style: Option<String>,
    ilvl: Option<u8>,
    num_id: Option<String>,
    outline: Option<u8>,
    spans: Vec<Span>,
}

fn parse_xml(
    xml: &str,
    rels: &HashMap<String, (String, bool)>,
    heads: &HashMap<String, u8>,
    nums: &HashMap<String, Vec<bool>>,
) -> Result<Doc, FmtError> {
    let mut r = quick_xml::Reader::from_str(xml);
    let mut doc = Doc {
        blocks: Vec::new(),
        styles_used: BTreeSet::new(),
        sections: 0,
        images: 0,
    };
    let mut saw_body = false;
    let mut para: Option<ParaState> = None;
    // Tables: stack of (rows, current row, current cell text).
    let mut tables: Vec<(Vec<Vec<String>>, Vec<String>, String)> = Vec::new();
    let (mut bold, mut italic, mut in_rpr, mut in_text, mut in_del) =
        (false, false, false, false, false);
    let mut link: Option<String> = None;
    let mut alt = String::new();
    loop {
        let ev = r.read_event().map_err(|e| {
            FmtError::Parse(format!("document.xml at {}: {e}", r.buffer_position()))
        })?;
        let (start, empty) = match &ev {
            Event::Start(_) => (true, false),
            Event::Empty(_) => (true, true),
            _ => (false, false),
        };
        match &ev {
            Event::Start(e) | Event::Empty(e) if start => match e.local_name().as_ref() {
                "body" => saw_body = true,
                "tbl" => tables.push((Vec::new(), Vec::new(), String::new())),
                "tr" => {
                    if let Some(t) = tables.last_mut() {
                        t.1.clear();
                    }
                }
                "tc" => {
                    if let Some(t) = tables.last_mut() {
                        t.2.clear();
                    }
                }
                "p" if !empty => {
                    para = Some(ParaState {
                        style: None,
                        ilvl: None,
                        num_id: None,
                        outline: None,
                        spans: Vec::new(),
                    })
                }
                "pStyle" => {
                    if let (Some(p), Some(v)) = (para.as_mut(), attr(e, "val")) {
                        p.style = Some(v);
                    }
                }
                "ilvl" => {
                    if let Some(p) = para.as_mut() {
                        p.ilvl = attr(e, "val").and_then(|v| v.parse().ok());
                    }
                }
                "numId" => {
                    if let Some(p) = para.as_mut() {
                        p.num_id = attr(e, "val").filter(|v| v != "0");
                    }
                }
                "outlineLvl" => {
                    if let Some(p) = para.as_mut() {
                        p.outline = attr(e, "val")
                            .and_then(|v| v.parse::<u8>().ok())
                            .filter(|l| *l < 9);
                    }
                }
                "r" if !empty => {
                    bold = false;
                    italic = false;
                }
                "rPr" if !empty => in_rpr = true,
                "b" if in_rpr => bold = on(e),
                "i" if in_rpr => italic = on(e),
                "hyperlink" if !empty => {
                    link = attr(e, "id")
                        .and_then(|id| rels.get(&id).map(|t| t.0.clone()))
                        .or_else(|| attr(e, "anchor").map(|a| format!("#{a}")));
                }
                "t" if !empty => in_text = true,
                "del" if !empty => in_del = true,
                "tab" if para.is_some() && !in_rpr => {
                    push_text(&mut para, "\t", bold, italic, &link)
                }
                "br" | "cr" if para.is_some() => {
                    if attr(e, "type").as_deref() != Some("page") {
                        push_text(&mut para, "\n", bold, italic, &link)
                    }
                }
                "docPr" => {
                    alt = attr(e, "descr")
                        .filter(|s| !s.is_empty())
                        .or_else(|| attr(e, "name"))
                        .unwrap_or_default()
                }
                "blip" => {
                    let target = attr(e, "embed").and_then(|id| rels.get(&id).map(|t| t.0.clone()));
                    if let (Some(t), Some(p)) = (target, para.as_mut()) {
                        doc.images += 1;
                        p.spans.push(Span {
                            text: alt.clone(),
                            image: Some(t),
                            ..Default::default()
                        });
                    }
                }
                "sectPr" => doc.sections += 1,
                _ => {}
            },
            Event::Text(t) if in_text && !in_del => {
                let s = quick_xml::escape::unescape(t)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| t.to_string());
                push_text(&mut para, &s, bold, italic, &link);
            }
            Event::GeneralRef(g) if in_text && !in_del => {
                let name = g.to_string();
                let s = match name.as_str() {
                    "amp" => "&".to_string(),
                    "lt" => "<".into(),
                    "gt" => ">".into(),
                    "quot" => "\"".into(),
                    "apos" => "'".into(),
                    n => n
                        .strip_prefix("#x")
                        .and_then(|h| u32::from_str_radix(h, 16).ok())
                        .or_else(|| n.strip_prefix('#').and_then(|d| d.parse().ok()))
                        .and_then(char::from_u32)
                        .map(String::from)
                        .unwrap_or_default(),
                };
                push_text(&mut para, &s, bold, italic, &link);
            }
            Event::End(e) => match e.local_name().as_ref() {
                "t" => in_text = false,
                "rPr" => in_rpr = false,
                "del" => in_del = false,
                "hyperlink" => link = None,
                "p" => {
                    if let Some(p) = para.take() {
                        if let Some(st) = &p.style {
                            doc.styles_used.insert(st.clone());
                        }
                        if let Some(t) = tables.last_mut() {
                            let txt: String = p.spans.iter().map(|s| s.text.as_str()).collect();
                            if !t.2.is_empty() && !txt.is_empty() {
                                t.2.push(' ');
                            }
                            t.2.push_str(txt.trim());
                        } else {
                            let heading = p
                                .style
                                .as_ref()
                                .and_then(|s| heads.get(s).copied())
                                .or(p.outline.map(|l| l + 1));
                            let list = p.num_id.as_ref().map(|n| {
                                let l = p.ilvl.unwrap_or(0).min(8);
                                (l, nums.get(n).is_some_and(|v| v[l as usize]))
                            });
                            doc.blocks.push(Block::Para {
                                style: p.style,
                                heading,
                                list,
                                spans: merge(p.spans),
                            });
                        }
                    }
                }
                "tc" => {
                    if let Some(t) = tables.last_mut() {
                        let c = std::mem::take(&mut t.2);
                        t.1.push(c);
                    }
                }
                "tr" => {
                    if let Some(t) = tables.last_mut() {
                        let row = std::mem::take(&mut t.1);
                        t.0.push(row);
                    }
                }
                "tbl" => {
                    if let Some((rows, _, _)) = tables.pop() {
                        match tables.last_mut() {
                            // A nested table's text joins the outer cell.
                            Some(outer) => {
                                let flat = rows
                                    .iter()
                                    .map(|r| r.join(" "))
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                outer.2.push_str(&flat);
                            }
                            None => doc.blocks.push(Block::Table(rows)),
                        }
                    }
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    if !saw_body {
        return Err(FmtError::Parse("document.xml has no w:body".into()));
    }
    Ok(doc)
}

fn push_text(
    para: &mut Option<ParaState>,
    s: &str,
    bold: bool,
    italic: bool,
    link: &Option<String>,
) {
    if let Some(p) = para.as_mut() {
        p.spans.push(Span {
            text: s.to_string(),
            bold,
            italic,
            link: link.clone(),
            image: None,
        });
    }
}

fn merge(spans: Vec<Span>) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    for s in spans {
        if let Some(last) = out.last_mut()
            && last.image.is_none()
            && s.image.is_none()
            && last.bold == s.bold
            && last.italic == s.italic
            && last.link == s.link
        {
            last.text.push_str(&s.text);
            continue;
        }
        out.push(s);
    }
    out
}

fn md_escape_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

fn spans_md(spans: &[Span]) -> String {
    let mut o = String::new();
    for s in spans {
        if let Some(img) = &s.image {
            o.push_str(&format!("![{}]({})", s.text, img));
            continue;
        }
        let t = s.text.as_str();
        if t.trim().is_empty() {
            o.push_str(t);
            continue;
        }
        let lead = &t[..t.len() - t.trim_start().len()];
        let trail = &t[t.trim_end().len()..];
        let mut core = t.trim().to_string();
        if s.bold && s.italic {
            core = format!("***{core}***");
        } else if s.bold {
            core = format!("**{core}**");
        } else if s.italic {
            core = format!("*{core}*");
        }
        if let Some(l) = &s.link {
            core = format!("[{core}]({l})");
        }
        o.push_str(lead);
        o.push_str(&core);
        o.push_str(trail);
    }
    o
}

pub(crate) fn to_markdown(doc: &Doc) -> String {
    let mut out = String::new();
    let mut prev_list = false;
    for b in &doc.blocks {
        match b {
            Block::Para {
                heading: Some(l),
                spans,
                ..
            } => {
                let t = spans_md(spans);
                if t.trim().is_empty() {
                    continue;
                }
                out.push_str(&format!(
                    "{} {}\n\n",
                    "#".repeat(usize::from(*l).min(6)),
                    t.trim()
                ));
                prev_list = false;
            }
            Block::Para {
                list: Some((lvl, ordered)),
                spans,
                ..
            } => {
                let marker = if *ordered { "1." } else { "-" };
                out.push_str(&format!(
                    "{}{marker} {}\n",
                    "  ".repeat(usize::from(*lvl)),
                    spans_md(spans).trim()
                ));
                prev_list = true;
            }
            Block::Para { spans, .. } => {
                if prev_list {
                    out.push('\n');
                }
                prev_list = false;
                let t = spans_md(spans);
                if t.trim().is_empty() {
                    continue;
                }
                out.push_str(t.trim_end());
                out.push_str("\n\n");
            }
            Block::Table(rows) => {
                if prev_list {
                    out.push('\n');
                }
                prev_list = false;
                let n = rows.iter().map(Vec::len).max().unwrap_or(0);
                if n == 0 {
                    continue;
                }
                for (i, r) in rows.iter().enumerate() {
                    let cells: Vec<String> = (0..n)
                        .map(|c| md_escape_cell(r.get(c).map(String::as_str).unwrap_or("")))
                        .collect();
                    out.push_str(&format!("| {} |\n", cells.join(" | ")));
                    if i == 0 {
                        out.push_str(&format!("|{}\n", " --- |".repeat(n)));
                    }
                }
                out.push('\n');
            }
        }
    }
    out.trim_end().to_string() + "\n"
}

pub(crate) fn to_text(doc: &Doc) -> String {
    let mut out = String::new();
    for b in &doc.blocks {
        match b {
            Block::Para {
                list: Some((lvl, _)),
                ..
            } => out.push_str(&format!(
                "{}• {}\n",
                "  ".repeat(usize::from(*lvl)),
                b.text().trim()
            )),
            _ => {
                out.push_str(b.text().trim_end());
                out.push('\n');
            }
        }
    }
    out
}

fn h(s: &str) -> String {
    super::pkg::xml_escape(s)
}

pub(crate) fn to_html(doc: &Doc, title: &str) -> String {
    let mut out = format!(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>{}</title></head><body>\n",
        h(title)
    );
    let mut open_lists: Vec<bool> = Vec::new();
    let close_to = |out: &mut String, open: &mut Vec<bool>, depth: usize| {
        while open.len() > depth {
            let ordered = open.pop().unwrap_or(false);
            out.push_str(if ordered { "</ol>\n" } else { "</ul>\n" });
        }
    };
    for b in &doc.blocks {
        let spans_html = |spans: &[Span]| {
            spans
                .iter()
                .map(|s| {
                    if let Some(img) = &s.image {
                        return format!("<img src=\"{}\" alt=\"{}\">", h(img), h(&s.text));
                    }
                    let mut t = h(&s.text).replace('\n', "<br>");
                    if s.bold {
                        t = format!("<strong>{t}</strong>");
                    }
                    if s.italic {
                        t = format!("<em>{t}</em>");
                    }
                    if let Some(l) = &s.link {
                        t = format!("<a href=\"{}\">{t}</a>", h(l));
                    }
                    t
                })
                .collect::<String>()
        };
        match b {
            Block::Para {
                list: Some((lvl, ordered)),
                spans,
                ..
            } => {
                let depth = usize::from(*lvl) + 1;
                close_to(&mut out, &mut open_lists, depth);
                while open_lists.len() < depth {
                    open_lists.push(*ordered);
                    out.push_str(if *ordered { "<ol>\n" } else { "<ul>\n" });
                }
                out.push_str(&format!("<li>{}</li>\n", spans_html(spans)));
            }
            Block::Para { heading, spans, .. } => {
                close_to(&mut out, &mut open_lists, 0);
                let inner = spans_html(spans);
                match heading {
                    Some(l) => {
                        let l = (*l).clamp(1, 6);
                        out.push_str(&format!("<h{l}>{inner}</h{l}>\n"));
                    }
                    None if inner.is_empty() => {}
                    None => out.push_str(&format!("<p>{inner}</p>\n")),
                }
            }
            Block::Table(rows) => {
                close_to(&mut out, &mut open_lists, 0);
                out.push_str("<table border=\"1\">\n");
                for (i, r) in rows.iter().enumerate() {
                    let tag = if i == 0 { "th" } else { "td" };
                    let cells: String = r
                        .iter()
                        .map(|c| format!("<{tag}>{}</{tag}>", h(c)))
                        .collect();
                    out.push_str(&format!("<tr>{cells}</tr>\n"));
                }
                out.push_str("</table>\n");
            }
        }
    }
    close_to(&mut out, &mut open_lists, 0);
    out.push_str("</body></html>\n");
    out
}

pub(crate) fn block_json(b: &Block) -> Value {
    match b {
        Block::Para {
            style,
            heading,
            list,
            spans,
        } => {
            let mut v = json!({"type": if heading.is_some() { "heading" } else if list.is_some() { "list_item" } else { "paragraph" },
                "text": b.text()});
            if let Some(l) = heading {
                v["level"] = json!(l);
            }
            if let Some((l, o)) = list {
                v["level"] = json!(l);
                v["ordered"] = json!(o);
            }
            if let Some(s) = style {
                v["style"] = json!(s);
            }
            let links: Vec<&String> = spans.iter().filter_map(|s| s.link.as_ref()).collect();
            if !links.is_empty() {
                v["links"] = json!(links);
            }
            let imgs: Vec<&String> = spans.iter().filter_map(|s| s.image.as_ref()).collect();
            if !imgs.is_empty() {
                v["images"] = json!(imgs);
            }
            v
        }
        Block::Table(rows) => json!({"type": "table", "rows": rows}),
    }
}
