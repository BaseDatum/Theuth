//! The block tree as a Word document (docx-rs): built-in heading styles, numbered and bulleted
//! lists, grid tables, shaded monospace code, block quotes, pictures sized to the page width.

use docx_rs::{
    AbstractNumbering, AlignmentType, Docx, Hyperlink, HyperlinkType, IndentLevel, Level, LevelJc,
    LevelText, NumberFormat, Numbering, NumberingId, Paragraph, Pic, Run, RunFonts, Shading,
    ShdType, SpecialIndentType, Start, Style, StyleType, Table, TableCell, TableRow, WidthType,
};

use crate::Asset;
use crate::image::{self, EMU_PER_PX};
use crate::ir::{Block, Inline, Style as RunStyle};

/// A4 in twips.
const PAGE_W: u32 = 11_906;
const PAGE_H: u32 = 16_838;
/// Text width of A4 with docx-rs's default 1440-twip side margins, in EMU (635 EMU per twip).
const TEXT_W_EMU: u64 = (PAGE_W as u64 - 2 * 1440) * 635;
/// Tallest picture: 8 in.
const MAX_PIC_H_EMU: u64 = 8 * 914_400;
const MONO: &str = "Consolas";
const CODE_FILL: &str = "F2F2F2";
const LINK_COLOR: &str = "0563C1";
const BULLET_ABSTRACT: usize = 1;
const BULLET_NUM: usize = 1;
/// Left indent per list level, twips.
const LIST_INDENT: i32 = 720;

struct Writer<'a> {
    doc: Docx,
    assets: &'a [Asset<'a>],
    /// Next numbering id (each ordered list gets its own so it restarts at its start).
    next_num: usize,
}

pub fn write(title: &str, blocks: &[Block], assets: &[Asset<'_>]) -> Result<Vec<u8>, String> {
    let mut w = Writer {
        doc: base(),
        assets,
        next_num: 2,
    };
    if !title.trim().is_empty() {
        w.doc = w.doc.add_paragraph(
            Paragraph::new()
                .style("Title")
                .add_run(Run::new().add_text(title)),
        );
    }
    w.blocks(blocks, 0, 0);
    let mut out = std::io::Cursor::new(Vec::new());
    w.doc
        .build()
        .pack(&mut out)
        .map_err(|e| format!("docx pack: {e}"))?;
    Ok(out.into_inner())
}

/// Styles (Title, Heading1..6, Quote, Code) and the bullet numbering.
fn base() -> Docx {
    let sizes = [32, 28, 26, 24, 22, 22];
    let mut doc = Docx::new()
        .page_size(PAGE_W, PAGE_H)
        .default_fonts(
            RunFonts::new()
                .ascii("Calibri")
                .hi_ansi("Calibri")
                .cs("Calibri"),
        )
        .default_size(22)
        .add_style(
            Style::new("Title", StyleType::Paragraph)
                .name("Title")
                .based_on("Normal")
                .next("Normal")
                .size(48)
                .color("1F3864"),
        )
        .add_style(
            Style::new("Quote", StyleType::Paragraph)
                .name("Quote")
                .based_on("Normal")
                .italic()
                .color("404040")
                .indent(Some(LIST_INDENT), None, None, None),
        )
        .add_style(
            Style::new("Code", StyleType::Paragraph)
                .name("Code")
                .based_on("Normal")
                .fonts(RunFonts::new().ascii(MONO).hi_ansi(MONO).cs(MONO))
                .size(18),
        );
    for (i, size) in sizes.into_iter().enumerate() {
        let n = i + 1;
        doc = doc.add_style(
            Style::new(format!("Heading{n}"), StyleType::Paragraph)
                .name(format!("heading {n}"))
                .based_on("Normal")
                .next("Normal")
                .outline_lvl(i)
                .size(size)
                .bold()
                .color("1F3864"),
        );
    }
    let glyphs = ["•", "◦", "▪"];
    let mut bullets = AbstractNumbering::new(BULLET_ABSTRACT);
    for l in 0..9 {
        bullets = bullets.add_level(
            Level::new(
                l,
                Start::new(1),
                NumberFormat::new("bullet"),
                LevelText::new(glyphs[l % glyphs.len()]),
                LevelJc::new("left"),
            )
            .indent(
                Some(LIST_INDENT * (l as i32 + 1)),
                Some(SpecialIndentType::Hanging(360)),
                None,
                None,
            ),
        );
    }
    doc.add_abstract_numbering(bullets)
        .add_numbering(Numbering::new(BULLET_NUM, BULLET_ABSTRACT))
}

impl Writer<'_> {
    /// `depth`: list nesting (indent of non-list paragraphs inside items); `quote`: quote depth.
    fn blocks(&mut self, blocks: &[Block], depth: usize, quote: usize) {
        for b in blocks {
            self.block(b, depth, quote);
        }
    }

    fn block(&mut self, b: &Block, depth: usize, quote: usize) {
        match b {
            Block::Heading(level, inlines) => {
                let p = Paragraph::new().style(&format!("Heading{}", (*level).clamp(1, 6)));
                let p = self.inlines(p, inlines, RunStyle::default());
                self.push(p);
            }
            Block::Para(inlines) => {
                let lone_image = matches!(inlines.as_slice(), [Inline::Image { .. }]);
                let mut p = self.para(depth, quote);
                if lone_image {
                    p = p.align(AlignmentType::Center);
                }
                let p = self.inlines(p, inlines, RunStyle::default());
                self.push(p);
            }
            Block::List {
                ordered,
                start,
                items,
            } => {
                let num = if *ordered {
                    self.ordered_numbering(*start)
                } else {
                    BULLET_NUM
                };
                for item in items {
                    self.item(item, num, depth, quote);
                }
            }
            Block::Code { text, .. } => {
                let text = text.strip_suffix('\n').unwrap_or(text);
                let mut p = self.para(depth, quote).style("Code");
                for (i, line) in text.split('\n').enumerate() {
                    if i > 0 {
                        p = p.add_run(Run::new().add_break(docx_rs::BreakType::TextWrapping));
                    }
                    p = p.add_run(code_run(line));
                }
                self.push(p);
            }
            Block::Quote(inner) => self.blocks(inner, depth, quote + 1),
            Block::Table { head, rows } => self.table(head, rows),
            Block::Rule => {
                let p = Paragraph::new()
                    .align(AlignmentType::Center)
                    .add_run(Run::new().add_text("*        *        *").color("808080"));
                self.push(p);
            }
        }
    }

    /// One list item: its first paragraph carries the number, the rest are indented under it.
    fn item(&mut self, item: &[Block], num: usize, depth: usize, quote: usize) {
        let mut numbered = false;
        for b in item {
            match b {
                Block::Para(inlines) if !numbered => {
                    numbered = true;
                    let p = Paragraph::new()
                        .numbering(NumberingId::new(num), IndentLevel::new(depth.min(8)));
                    let p = if quote > 0 { p.style("Quote") } else { p };
                    let p = self.inlines(p, inlines, RunStyle::default());
                    self.push(p);
                }
                Block::List { .. } => self.block(b, depth + 1, quote),
                other => {
                    if !numbered {
                        // An item that opens with a non-paragraph still shows its marker.
                        numbered = true;
                        self.push(
                            Paragraph::new()
                                .numbering(NumberingId::new(num), IndentLevel::new(depth.min(8))),
                        );
                    }
                    self.block(other, depth + 1, quote);
                }
            }
        }
        if !numbered {
            self.push(
                Paragraph::new().numbering(NumberingId::new(num), IndentLevel::new(depth.min(8))),
            );
        }
    }

    fn ordered_numbering(&mut self, start: u64) -> usize {
        let id = self.next_num;
        self.next_num += 1;
        let start = usize::try_from(start).unwrap_or(1);
        let mut abs = AbstractNumbering::new(id);
        for l in 0..9 {
            let (fmt, text) = match l % 3 {
                0 => ("decimal", format!("%{}.", l + 1)),
                1 => ("lowerLetter", format!("%{}.", l + 1)),
                _ => ("lowerRoman", format!("%{}.", l + 1)),
            };
            abs = abs.add_level(
                Level::new(
                    l,
                    Start::new(if l == 0 { start } else { 1 }),
                    NumberFormat::new(fmt),
                    LevelText::new(text),
                    LevelJc::new("left"),
                )
                .indent(
                    Some(LIST_INDENT * (l as i32 + 1)),
                    Some(SpecialIndentType::Hanging(360)),
                    None,
                    None,
                ),
            );
        }
        let doc = std::mem::take(&mut self.doc);
        self.doc = doc
            .add_abstract_numbering(abs)
            .add_numbering(Numbering::new(id, id));
        id
    }

    fn table(&mut self, head: &[Vec<Inline>], rows: &[Vec<Vec<Inline>>]) {
        let cols = rows
            .iter()
            .map(Vec::len)
            .chain(std::iter::once(head.len()))
            .max()
            .unwrap_or(0);
        if cols == 0 {
            return;
        }
        let col_w = (PAGE_W as usize - 2 * 1440) / cols;
        let mut out = Vec::with_capacity(rows.len() + 1);
        if !head.is_empty() {
            out.push(self.row(head, cols, col_w, true));
        }
        for r in rows {
            out.push(self.row(r, cols, col_w, false));
        }
        let t = Table::new(out)
            .set_grid(vec![col_w; cols])
            .width(col_w * cols, WidthType::Dxa);
        let doc = std::mem::take(&mut self.doc);
        // A paragraph after the table keeps two adjacent tables from merging in Word.
        self.doc = doc.add_table(t).add_paragraph(Paragraph::new());
    }

    fn row(&mut self, cells: &[Vec<Inline>], cols: usize, col_w: usize, header: bool) -> TableRow {
        let mut out = Vec::with_capacity(cols);
        for i in 0..cols {
            let inlines = cells.get(i).map(Vec::as_slice).unwrap_or(&[]);
            let style = RunStyle {
                bold: header,
                ..RunStyle::default()
            };
            let p = self.inlines(Paragraph::new(), inlines, style);
            let mut cell = TableCell::new()
                .add_paragraph(p)
                .width(col_w, WidthType::Dxa);
            if header {
                cell = cell.shading(Shading::new().shd_type(ShdType::Clear).fill("D9E2F3"));
            }
            out.push(cell);
        }
        TableRow::new(out)
    }

    fn para(&self, depth: usize, quote: usize) -> Paragraph {
        let mut p = Paragraph::new();
        if quote > 0 {
            p = p.style("Quote");
        }
        let left = LIST_INDENT * (depth as i32 + quote as i32);
        if left > 0 {
            p = p.indent(Some(left), None, None, None);
        }
        p
    }

    fn inlines(&self, mut p: Paragraph, inlines: &[Inline], base: RunStyle) -> Paragraph {
        for i in inlines {
            match i {
                Inline::Text { text, style, link } => {
                    let s = RunStyle {
                        bold: style.bold || base.bold,
                        italic: style.italic || base.italic,
                        strike: style.strike || base.strike,
                        code: style.code || base.code,
                    };
                    let mut run = styled(text, s);
                    match link.as_deref() {
                        Some(url) if !url.is_empty() && !url.starts_with('#') => {
                            run = run.color(LINK_COLOR).underline("single");
                            p = p.add_hyperlink(
                                Hyperlink::new(url, HyperlinkType::External).add_run(run),
                            );
                        }
                        _ => p = p.add_run(run),
                    }
                }
                Inline::Image { src, alt } => p = p.add_run(self.picture(src, alt)),
                Inline::Break => {
                    p = p.add_run(Run::new().add_break(docx_rs::BreakType::TextWrapping));
                }
            }
        }
        p
    }

    /// The asset `src` names as an inline picture, or `[image: …]` text when it is missing or
    /// not PNG/JPEG.
    fn picture(&self, src: &str, alt: &str) -> Run {
        let pic = image::find(self.assets, src).and_then(|a| image::decode(a.bytes, true));
        let Some(pic) = pic else {
            let label = if alt.is_empty() { src } else { alt };
            return Run::new().add_text(format!("[image: {label}]")).italic();
        };
        let (w, h) = image::fit(
            u64::from(pic.width) * EMU_PER_PX,
            u64::from(pic.height) * EMU_PER_PX,
            TEXT_W_EMU,
            MAX_PIC_H_EMU,
        );
        Run::new().add_image(Pic::new_with_dimensions(pic.bytes, pic.width, pic.height).size(w, h))
    }

    fn push(&mut self, p: Paragraph) {
        let doc = std::mem::take(&mut self.doc);
        self.doc = doc.add_paragraph(p);
    }
}

fn styled(text: &str, s: RunStyle) -> Run {
    let mut run = Run::new().add_text(text);
    if s.bold {
        run = run.bold();
    }
    if s.italic {
        run = run.italic();
    }
    if s.strike {
        run = run.strike();
    }
    if s.code {
        run = run
            .fonts(RunFonts::new().ascii(MONO).hi_ansi(MONO).cs(MONO))
            .shading(Shading::new().shd_type(ShdType::Clear).fill(CODE_FILL));
    }
    run
}

fn code_run(line: &str) -> Run {
    Run::new()
        .add_text(line)
        .fonts(RunFonts::new().ascii(MONO).hi_ansi(MONO).cs(MONO))
        .shading(Shading::new().shd_type(ShdType::Clear).fill(CODE_FILL))
}
