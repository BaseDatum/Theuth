//! The block tree as a PowerPoint deck (ppt-rs): a title slide, then one slide per `#`/`##`
//! section. Text becomes bullets; every table, code block and picture gets its own slide; a
//! section that does not fit continues on "(cont.)" slides.

use ppt_rs::generator::{
    AutoFit, BulletPoint, BulletStyle, BulletTextFormat, Image, SlideContent, SlideLayout, Table,
    TableCell, TableRow, create_pptx_with_content,
};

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

struct Line {
    level: u32,
    text: String,
    style: BulletStyle,
    bold: bool,
    italic: bool,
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

pub fn write(title: &str, blocks: &[Block], assets: &[Asset<'_>]) -> Result<Vec<u8>, String> {
    let title = if title.trim().is_empty() {
        "Untitled"
    } else {
        title.trim()
    };
    let mut slides = vec![SlideContent::new(title).layout(SlideLayout::CenteredTitle)];
    for s in sections(title, blocks, assets) {
        slides.extend(section_slides(s));
    }
    create_pptx_with_content(title, slides).map_err(|e| format!("pptx: {e}"))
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
    if l.text.trim().is_empty() {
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
        Block::Heading(_, inlines) => line(
            out,
            Line {
                level,
                text: plain(inlines),
                style: BulletStyle::None,
                bold: true,
                italic,
            },
        ),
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
    let mut text = String::new();
    let mut bold_all = true;
    let mut pictures = Vec::new();
    for i in inlines {
        match i {
            Inline::Text {
                text: t, style: s, ..
            } => {
                bold_all &= s.bold || t.trim().is_empty();
                text.push_str(t);
            }
            Inline::Break => text.push(' '),
            Inline::Image { src, alt } => {
                match image::find(assets, src).and_then(|a| image::decode(a.bytes, false)) {
                    Some(pic) => pictures.push((pic, alt.clone())),
                    None => {
                        let label = if alt.is_empty() { src } else { alt };
                        text.push_str(&format!("[image: {label}]"));
                    }
                }
            }
        }
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let has_text = !text.is_empty();
    line(
        out,
        Line {
            level,
            text,
            style,
            bold: bold_all && has_text,
            italic,
        },
    );
    for (pic, alt) in pictures {
        out.push(Chunk::Picture(pic, alt));
    }
}

fn cost(l: &Line) -> usize {
    1 + l.text.chars().count().saturating_sub(1) / CHARS_PER_LINE
}

fn section_slides(s: Section) -> Vec<SlideContent> {
    let mut slides: Vec<SlideContent> = Vec::new();
    let next_title = |slides: &Vec<SlideContent>| {
        if slides.is_empty() {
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
                        slides.push(text_slide(&next_title(&slides), std::mem::take(&mut page)));
                        used = 0;
                    }
                    used += c;
                    page.push(l);
                }
                if !page.is_empty() {
                    slides.push(text_slide(&next_title(&slides), page));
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
                    let title = next_title(&slides);
                    slides.push(table_slide(&title, &head, page, cols));
                }
            }
            Chunk::Code { text, .. } => {
                // ppt-rs's `CodeBlock` without its `syntect` feature writes `<a:t>` straight into
                // `<p:txBody>` (no `<a:p>`), which readers drop; code is monospace body text instead.
                let lines: Vec<&str> = text.split('\n').collect();
                for page in lines.chunks(CODE_LINES_PER_SLIDE) {
                    let title = next_title(&slides);
                    let mut slide = SlideContent::new(&title)
                        .title_size(32)
                        .content_size(14)
                        .autofit(AutoFit::ShrinkText);
                    for l in page {
                        // An empty paragraph collapses; a no-break space keeps the blank line.
                        let l = if l.is_empty() { "\u{a0}" } else { l };
                        slide.content.push(l.to_owned());
                        slide.bullets.push(
                            BulletPoint::new(l)
                                .with_style(BulletStyle::None)
                                .with_format(
                                    BulletTextFormat::new().font_family(MONO).font_size(14),
                                ),
                        );
                    }
                    slides.push(slide);
                }
            }
            Chunk::Picture(pic, alt) => {
                let title = next_title(&slides);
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
                slides.push(slide);
            }
        }
    }
    if slides.is_empty() {
        slides.push(SlideContent::new(&s.title).layout(SlideLayout::TitleOnly));
    }
    slides
}

fn text_slide(title: &str, lines: Vec<Line>) -> SlideContent {
    let mut slide = SlideContent::new(title)
        .title_size(32)
        .content_size(20)
        .autofit(AutoFit::ShrinkText);
    for l in lines {
        let mut f = BulletTextFormat::new();
        if l.bold {
            f = f.bold();
        }
        if l.italic {
            f = f.italic();
        }
        slide.content.push(l.text.clone());
        slide.bullets.push(
            BulletPoint::new(&l.text)
                .with_level(l.level.min(4))
                .with_style(l.style)
                .with_format(f),
        );
    }
    slide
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
