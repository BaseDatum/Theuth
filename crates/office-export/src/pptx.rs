//! The block tree as a PowerPoint deck (ppt-rs): a title slide, then one slide per `#`/`##`
//! section. Text becomes bullets; every table, code block and picture gets its own slide; a
//! section that does not fit continues on "(cont.)" slides.
//!
//! ppt-rs reads every bullet as markdown (`*` and `_` toggle italics, `` ` `` code) with no
//! escape, and ignores a bullet's own format. So each bullet goes to ppt-rs as a marker, and
//! [`fill`] swaps the marker's run for the line's literal, styled runs (bold, italic, strike,
//! monospace, hyperlinks) once the package is written.

use std::io::{Cursor, Read, Write};

use ppt_rs::generator::{
    AutoFit, BulletPoint, BulletStyle, Image, SlideContent, SlideLayout, Table, TableCell,
    TableRow, create_pptx_with_content,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::Asset;
use crate::image::{self, EMU_PER_PX, Picture};
use crate::ir::{Block, Inline, plain};

/// Content area of the 4:3 slide (10 in × 7.5 in), EMU.
const BODY_X: u32 = 457_200;
const BODY_Y: u32 = 1_600_200;
const BODY_W: u32 = 8_229_600;
const BODY_H: u32 = 4_800_000;
/// Text budget per slide: a line costs 1 plus 1 per 80 characters past the first 80.
const LINE_BUDGET: usize = 9;
const CHARS_PER_LINE: usize = 80;
const TABLE_ROWS_PER_SLIDE: usize = 10;
const CODE_LINES_PER_SLIDE: usize = 16;
const MONO: &str = "Consolas";
/// A bullet's placeholder text: `MARK_OPEN`, the index into the deck's bodies, `MARK_CLOSE`.
/// Private-use characters, none of which ppt-rs's markdown pass or XML escaping touches.
const MARK_OPEN: &str = "\u{E000}theuth:";
const MARK_CLOSE: char = '\u{E001}';
const REL_HYPERLINK: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink";

/// A styled piece of a line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Run {
    text: String,
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: Option<String>,
}

impl Run {
    fn same_style(&self, o: &Run) -> bool {
        (self.bold, self.italic, self.strike, self.code, &self.link)
            == (o.bold, o.italic, o.strike, o.code, &o.link)
    }
}

struct Line {
    level: u32,
    runs: Vec<Run>,
    style: BulletStyle,
}

impl Line {
    fn chars(&self) -> usize {
        self.runs.iter().map(|r| r.text.chars().count()).sum()
    }
}

enum Chunk {
    Lines(Vec<Line>),
    Table {
        head: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Code {
        text: String,
    },
    Picture(Picture, String),
}

struct Section {
    title: String,
    chunks: Vec<Chunk>,
}

/// The slides plus the runs each bullet marker stands for.
#[derive(Default)]
struct Deck {
    slides: Vec<SlideContent>,
    bodies: Vec<Vec<Run>>,
}

impl Deck {
    /// A bullet whose text [`fill`] replaces with `runs`.
    fn bullet(&mut self, slide: &mut SlideContent, runs: Vec<Run>) -> BulletPoint {
        let mark = format!("{MARK_OPEN}{}{MARK_CLOSE}", self.bodies.len());
        self.bodies.push(runs);
        slide.content.push(mark.clone());
        BulletPoint::new(&mark)
    }
}

pub fn write(title: &str, blocks: &[Block], assets: &[Asset<'_>]) -> Result<Vec<u8>, String> {
    let title = if title.trim().is_empty() {
        "Untitled"
    } else {
        title.trim()
    };
    let mut deck = Deck::default();
    deck.slides
        .push(SlideContent::new(title).layout(SlideLayout::CenteredTitle));
    for s in sections(title, blocks, assets) {
        section_slides(s, &mut deck);
    }
    let bytes = create_pptx_with_content(title, deck.slides).map_err(|e| format!("pptx: {e}"))?;
    fill(bytes, &deck.bodies).map_err(|e| format!("pptx: {e}"))
}

fn sections(doc_title: &str, blocks: &[Block], assets: &[Asset<'_>]) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::new();
    let mut cur = Section {
        title: doc_title.to_owned(),
        chunks: Vec::new(),
    };
    for b in blocks {
        if let Block::Heading(1 | 2, inlines) = b {
            if !cur.chunks.is_empty() {
                out.push(cur);
            }
            let t = plain(inlines).trim().to_owned();
            cur = Section {
                title: if t.is_empty() {
                    doc_title.to_owned()
                } else {
                    t
                },
                chunks: Vec::new(),
            };
            continue;
        }
        collect(b, 0, false, assets, &mut cur.chunks);
    }
    if !cur.chunks.is_empty() || out.is_empty() && cur.title != doc_title {
        out.push(cur);
    }
    out
}

/// Push a text line, merging into the trailing `Lines` chunk.
fn line(chunks: &mut Vec<Chunk>, l: Line) {
    if l.runs.is_empty() {
        return;
    }
    if let Some(Chunk::Lines(ls)) = chunks.last_mut() {
        ls.push(l);
    } else {
        chunks.push(Chunk::Lines(vec![l]));
    }
}

fn collect(b: &Block, level: u32, italic: bool, assets: &[Asset<'_>], out: &mut Vec<Chunk>) {
    match b {
        Block::Heading(_, inlines) => {
            let (runs, _) = runs(inlines, true, italic, None);
            line(
                out,
                Line {
                    level,
                    runs,
                    style: BulletStyle::None,
                },
            );
        }
        Block::Para(inlines) => para(inlines, level, BulletStyle::None, italic, assets, out),
        Block::List { ordered, items, .. } => {
            let style = if *ordered {
                BulletStyle::Number
            } else {
                BulletStyle::Bullet
            };
            for item in items {
                let mut first = true;
                for ib in item {
                    match ib {
                        Block::Para(inlines) if first => {
                            para(inlines, level, style, italic, assets, out);
                        }
                        Block::List { .. } => collect(ib, level + 1, italic, assets, out),
                        other => collect(other, level + 1, italic, assets, out),
                    }
                    first = false;
                }
            }
        }
        Block::Code { text, .. } => out.push(Chunk::Code {
            text: text.trim_end_matches('\n').to_owned(),
        }),
        Block::Quote(inner) => {
            for ib in inner {
                collect(ib, level, true, assets, out);
            }
        }
        Block::Table { head, rows } => out.push(Chunk::Table {
            head: head.iter().map(|c| plain(c)).collect(),
            rows: rows
                .iter()
                .map(|r| r.iter().map(|c| plain(c)).collect())
                .collect(),
        }),
        Block::Rule => {}
    }
}

/// A paragraph: its text as one line; each picture it holds becomes a picture chunk.
fn para(
    inlines: &[Inline],
    level: u32,
    style: BulletStyle,
    italic: bool,
    assets: &[Asset<'_>],
    out: &mut Vec<Chunk>,
) {
    let (runs, pictures) = runs(inlines, false, italic, Some(assets));
    line(out, Line { level, runs, style });
    for (pic, alt) in pictures {
        out.push(Chunk::Picture(pic, alt));
    }
}

/// Styled runs of inline content, whitespace collapsed to single spaces and trimmed. With
/// `assets`, pictures found there are returned apart and missing ones print as `[image: …]`;
/// without (headings), a picture prints as its alt text.
fn runs(
    inlines: &[Inline],
    bold: bool,
    italic: bool,
    assets: Option<&[Asset<'_>]>,
) -> (Vec<Run>, Vec<(Picture, String)>) {
    let base = Run {
        bold,
        italic,
        ..Run::default()
    };
    let mut raw: Vec<Run> = Vec::new();
    let mut pictures = Vec::new();
    for i in inlines {
        match i {
            Inline::Text { text, style, link } => raw.push(Run {
                text: text.clone(),
                bold: bold || style.bold,
                italic: italic || style.italic,
                strike: style.strike,
                code: style.code,
                link: link.clone().filter(|l| is_url(l)),
            }),
            Inline::Break => raw.push(Run {
                text: " ".into(),
                ..base.clone()
            }),
            Inline::Image { src, alt } => {
                let found = assets
                    .and_then(|a| image::find(a, src).and_then(|a| image::decode(a.bytes, false)));
                let label = if alt.is_empty() { src } else { alt };
                let text = match (found, assets) {
                    (Some(pic), _) => {
                        pictures.push((pic, alt.clone()));
                        continue;
                    }
                    (None, Some(_)) => format!("[image: {label}]"),
                    (None, None) => label.clone(),
                };
                raw.push(Run {
                    text,
                    ..base.clone()
                });
            }
        }
    }
    (collapse(raw), pictures)
}

/// Collapse whitespace runs to one space across run boundaries, trim both ends, merge
/// neighbours of the same style and drop empty runs.
fn collapse(raw: Vec<Run>) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    let mut space = true;
    for r in raw {
        let mut t = String::with_capacity(r.text.len());
        for c in r.text.chars() {
            if c.is_whitespace() {
                if !space {
                    t.push(' ');
                    space = true;
                }
            } else {
                t.push(c);
                space = false;
            }
        }
        if t.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.same_style(&r) => last.text.push_str(&t),
            _ => out.push(Run { text: t, ..r }),
        }
    }
    if let Some(last) = out.last_mut()
        && last.text.ends_with(' ')
    {
        last.text.pop();
        if last.text.is_empty() {
            out.pop();
        }
    }
    out
}

/// Hyperlinks only for absolute targets (`https:`, `mailto:`, ...); `#anchor` and relative
/// paths mean nothing inside a deck and stay plain text.
fn is_url(l: &str) -> bool {
    l.split_once(':').is_some_and(|(scheme, _)| {
        scheme.len() > 1
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

fn cost(l: &Line) -> usize {
    1 + l.chars().saturating_sub(1) / CHARS_PER_LINE
}

fn section_slides(s: Section, deck: &mut Deck) {
    let first = deck.slides.len();
    let next_title = |deck: &Deck| {
        if deck.slides.len() == first {
            s.title.clone()
        } else {
            format!("{} (cont.)", s.title)
        }
    };
    for chunk in s.chunks {
        match chunk {
            Chunk::Lines(lines) => {
                let mut page: Vec<Line> = Vec::new();
                let mut used = 0;
                for l in lines {
                    let c = cost(&l);
                    if !page.is_empty() && used + c > LINE_BUDGET {
                        let title = next_title(deck);
                        text_slide(deck, &title, std::mem::take(&mut page));
                        used = 0;
                    }
                    used += c;
                    page.push(l);
                }
                if !page.is_empty() {
                    let title = next_title(deck);
                    text_slide(deck, &title, page);
                }
            }
            Chunk::Table { head, rows } => {
                let cols = rows
                    .iter()
                    .map(Vec::len)
                    .chain(std::iter::once(head.len()))
                    .max()
                    .unwrap_or(0);
                if cols == 0 {
                    continue;
                }
                let pages: Vec<&[Vec<String>]> = if rows.is_empty() {
                    vec![&[]]
                } else {
                    rows.chunks(TABLE_ROWS_PER_SLIDE).collect()
                };
                for page in pages {
                    let title = next_title(deck);
                    deck.slides.push(table_slide(&title, &head, page, cols));
                }
            }
            Chunk::Code { text, .. } => {
                // ppt-rs's `CodeBlock` without its `syntect` feature writes `<a:t>` straight into
                // `<p:txBody>` (no `<a:p>`), which readers drop; code is monospace body text instead.
                let lines: Vec<&str> = text.split('\n').collect();
                for page in lines.chunks(CODE_LINES_PER_SLIDE) {
                    let title = next_title(deck);
                    let mut slide = SlideContent::new(&title)
                        .title_size(32)
                        .content_size(14)
                        .autofit(AutoFit::ShrinkText);
                    for l in page {
                        // An empty paragraph collapses; a no-break space keeps the blank line.
                        let l = if l.is_empty() { "\u{a0}" } else { l };
                        let run = Run {
                            text: l.to_owned(),
                            code: true,
                            ..Run::default()
                        };
                        let b = deck.bullet(&mut slide, vec![run]);
                        slide.bullets.push(b.with_style(BulletStyle::None));
                    }
                    deck.slides.push(slide);
                }
            }
            Chunk::Picture(pic, alt) => {
                let title = next_title(deck);
                let (w, h) = image::fit(
                    u64::from(pic.width) * EMU_PER_PX,
                    u64::from(pic.height) * EMU_PER_PX,
                    u64::from(BODY_W),
                    u64::from(BODY_H),
                );
                let format = if pic.jpeg { "JPEG" } else { "PNG" };
                let mut img = Image::from_bytes(pic.bytes, w, h, format)
                    .position(BODY_X + (BODY_W - w.min(BODY_W)) / 2, BODY_Y);
                if !alt.is_empty() {
                    img = img.with_alt_text(&alt);
                }
                let mut slide = SlideContent::new(&title).title_size(32);
                slide.has_image = true;
                slide.images.push(img);
                deck.slides.push(slide);
            }
        }
    }
    if deck.slides.len() == first {
        deck.slides
            .push(SlideContent::new(&s.title).layout(SlideLayout::TitleOnly));
    }
}

fn text_slide(deck: &mut Deck, title: &str, lines: Vec<Line>) {
    let mut slide = SlideContent::new(title)
        .title_size(32)
        .content_size(20)
        .autofit(AutoFit::ShrinkText);
    for l in lines {
        let b = deck.bullet(&mut slide, l.runs);
        slide
            .bullets
            .push(b.with_level(l.level.min(4)).with_style(l.style));
    }
    deck.slides.push(slide);
}

fn table_slide(title: &str, head: &[String], rows: &[Vec<String>], cols: usize) -> SlideContent {
    let col_w = BODY_W / cols as u32;
    let size = if cols <= 4 { 14 } else { 11 };
    let row = |cells: &[String], header: bool| {
        TableRow::new(
            (0..cols)
                .map(|i| {
                    let c = TableCell::new(cells.get(i).map_or("", String::as_str)).font_size(size);
                    if header { c.bold() } else { c }
                })
                .collect(),
        )
    };
    let mut out = Vec::with_capacity(rows.len() + 1);
    if !head.is_empty() {
        out.push(row(head, true));
    }
    for r in rows {
        out.push(row(r, false));
    }
    let mut slide = SlideContent::new(title).title_size(32);
    slide.has_table = true;
    slide.table = Some(Table::new(out, vec![col_w; cols], BODY_X, BODY_Y));
    slide
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c => o.push(c),
        }
    }
    o
}

/// `<a:r>` elements for `runs` at font size `sz` (hundredths of a point, as ppt-rs wrote it);
/// each hyperlink's URL is pushed to `links` and referenced as `rIdLink{n}` (1-based).
fn runs_xml(runs: &[Run], sz: &str, links: &mut Vec<String>) -> String {
    let mut x = String::new();
    for r in runs {
        x.push_str(&format!(
            r#"<a:r><a:rPr lang="en-US" sz="{sz}" b="{}" i="{}""#,
            u8::from(r.bold),
            u8::from(r.italic)
        ));
        if r.link.is_some() {
            x.push_str(r#" u="sng""#);
        }
        if r.strike {
            x.push_str(r#" strike="sngStrike""#);
        }
        x.push_str(r#" dirty="0">"#);
        if r.link.is_some() {
            x.push_str(r#"<a:solidFill><a:schemeClr val="hlink"/></a:solidFill>"#);
        }
        if r.code {
            x.push_str(&format!(
                r#"<a:latin typeface="{MONO}"/><a:cs typeface="{MONO}"/>"#
            ));
        }
        if let Some(url) = &r.link {
            links.push(url.clone());
            x.push_str(&format!(r#"<a:hlinkClick r:id="rIdLink{}"/>"#, links.len()));
        }
        x.push_str(&format!("</a:rPr><a:t>{}</a:t></a:r>", esc(&r.text)));
    }
    x
}

/// Replace every bullet marker's `<a:r>` in `xml` with its runs; returns the new XML and the
/// hyperlink URLs it references. Marker-like text that is not one of ours is left as it is.
fn fill_slide(xml: &str, bodies: &[Vec<Run>]) -> (String, Vec<String>) {
    let mut out = String::with_capacity(xml.len() + 256);
    let mut links = Vec::new();
    let mut rest = xml;
    while let Some(m) = rest.find(MARK_OPEN) {
        let num = m + MARK_OPEN.len();
        let marker = rest[num..]
            .find(MARK_CLOSE)
            .and_then(|c| rest[num..num + c].parse::<usize>().ok())
            .and_then(|n| bodies.get(n));
        let start = rest[..m].rfind("<a:r>");
        let end = rest[m..].find("</a:r>").map(|e| m + e + "</a:r>".len());
        let (Some(runs), Some(start), Some(end)) = (marker, start, end) else {
            out.push_str(&rest[..num]);
            rest = &rest[num..];
            continue;
        };
        let run = &rest[start..end];
        let sz = run
            .split_once(" sz=\"")
            .and_then(|(_, v)| v.split_once('"'))
            .map_or("1800", |(v, _)| v);
        out.push_str(&rest[..start]);
        out.push_str(&runs_xml(runs, sz, &mut links));
        rest = &rest[end..];
    }
    out.push_str(rest);
    (out, links)
}

/// Put the bullets' runs into the slides ppt-rs wrote, and their hyperlinks into the slides'
/// relationship parts.
fn fill(bytes: Vec<u8>, bodies: &[Vec<Run>]) -> Result<Vec<u8>, String> {
    let zerr = |e: zip::result::ZipError| e.to_string();
    let ioerr = |e: std::io::Error| e.to_string();
    let mut z = ZipArchive::new(Cursor::new(bytes)).map_err(zerr)?;
    let read = |z: &mut ZipArchive<Cursor<Vec<u8>>>, name: &str| -> Result<String, String> {
        let mut s = String::new();
        z.by_name(name)
            .map_err(zerr)?
            .read_to_string(&mut s)
            .map_err(ioerr)?;
        Ok(s)
    };
    let names: Vec<String> = z
        .file_names()
        .map(|n| n.map(|n| n.into_owned()))
        .collect::<Result<_, _>>()
        .map_err(zerr)?;
    let mut changed: Vec<(String, String)> = Vec::new();
    for name in &names {
        let Some(file) = name.strip_prefix("ppt/slides/") else {
            continue;
        };
        if file.contains('/') || !file.ends_with(".xml") {
            continue;
        }
        let xml = read(&mut z, name)?;
        if !xml.contains(MARK_OPEN) {
            continue;
        }
        let (xml, links) = fill_slide(&xml, bodies);
        changed.push((name.clone(), xml));
        if links.is_empty() {
            continue;
        }
        let rels_name = format!("ppt/slides/_rels/{file}.rels");
        let rels = read(&mut z, &rels_name)?;
        let extra: String = links
            .iter()
            .enumerate()
            .map(|(i, url)| {
                format!(
                    r#"<Relationship Id="rIdLink{}" Type="{REL_HYPERLINK}" Target="{}" TargetMode="External"/>"#,
                    i + 1,
                    esc(url)
                )
            })
            .collect();
        let at = rels
            .rfind("</Relationships>")
            .ok_or_else(|| format!("{rels_name}: no </Relationships>"))?;
        changed.push((rels_name, format!("{}{extra}{}", &rels[..at], &rels[at..])));
    }
    if changed.is_empty() {
        return Ok(z.into_inner().into_inner());
    }
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for i in 0..z.len() {
        let f = z.by_index_raw(i).map_err(zerr)?;
        let name = f.name().map_err(zerr)?.into_owned();
        match changed.iter().find(|(n, _)| *n == name) {
            Some((_, xml)) => {
                drop(f);
                w.start_file(name.as_str(), opts).map_err(zerr)?;
                w.write_all(xml.as_bytes()).map_err(ioerr)?;
            }
            None => w.raw_copy_file(f).map_err(zerr)?,
        }
    }
    Ok(w.finish().map_err(zerr)?.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str) -> Run {
        Run {
            text: text.into(),
            ..Run::default()
        }
    }

    #[test]
    fn collapse_joins_whitespace_across_runs_and_trims() {
        let bold = Run {
            bold: true,
            ..run(" b  ")
        };
        let got = collapse(vec![run("  a \n"), bold, run(" c "), run("d  ")]);
        assert_eq!(
            got,
            vec![
                run("a "),
                Run {
                    bold: true,
                    ..run("b ")
                },
                run("c d"),
            ]
        );
    }
}
