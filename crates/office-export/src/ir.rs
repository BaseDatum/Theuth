//! Markdown → a small block tree both writers walk. Total over any input: every event lands
//! somewhere, unknown containers flatten into their parent, nothing panics.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// Character style of a run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
}

/// Inline content of a paragraph, heading or table cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inline {
    Text {
        text: String,
        style: Style,
        link: Option<String>,
    },
    Image {
        src: String,
        alt: String,
    },
    Break,
}

/// A block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Heading(u8, Vec<Inline>),
    Para(Vec<Inline>),
    List {
        ordered: bool,
        start: u64,
        items: Vec<Vec<Block>>,
    },
    Code {
        lang: String,
        text: String,
    },
    Quote(Vec<Block>),
    Table {
        head: Vec<Vec<Inline>>,
        rows: Vec<Vec<Vec<Inline>>>,
    },
    Rule,
}

/// Plain text of inline content (links keep their text, images their alt).
pub fn plain(inlines: &[Inline]) -> String {
    let mut s = String::new();
    for i in inlines {
        match i {
            Inline::Text { text, .. } => s.push_str(text),
            Inline::Image { alt, src } => {
                s.push_str(if alt.is_empty() { src } else { alt });
            }
            Inline::Break => s.push(' '),
        }
    }
    s
}

enum Frame {
    /// Root, block quote, footnote definition and other block containers.
    Blocks {
        blocks: Vec<Block>,
        quote: bool,
    },
    List {
        ordered: bool,
        start: u64,
        items: Vec<Vec<Block>>,
    },
    Item(Vec<Block>),
    /// `implicit`: opened for inline content outside a paragraph (tight list items).
    Para {
        inlines: Vec<Inline>,
        implicit: bool,
    },
    Heading(u8, Vec<Inline>),
    Code {
        lang: String,
        text: String,
    },
    Table {
        head: Vec<Vec<Inline>>,
        rows: Vec<Vec<Vec<Inline>>>,
        row: Vec<Vec<Inline>>,
    },
    Cell(Vec<Inline>),
    /// Raw HTML block: its text, tags stripped, becomes a paragraph.
    Html(String),
    /// Front matter and other content that prints nothing.
    Skip,
}

struct Builder {
    stack: Vec<Frame>,
    bold: u32,
    italic: u32,
    strike: u32,
    links: Vec<String>,
    /// Inside `![alt](src)`: the src and the alt collected so far.
    image: Option<(String, String)>,
}

/// Parse `md` (CommonMark + GFM tables, strikethrough, task lists, footnotes).
pub fn parse(md: &str) -> Vec<Block> {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let mut b = Builder {
        stack: vec![Frame::Blocks {
            blocks: Vec::new(),
            quote: false,
        }],
        bold: 0,
        italic: 0,
        strike: 0,
        links: Vec::new(),
        image: None,
    };
    // XML 1.0 forbids C0 controls other than tab and newlines, and U+FFFE / U+FFFF.
    let md: String = md
        .chars()
        .filter(|&c| {
            !matches!(c, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}')
        })
        .collect();
    for ev in Parser::new_ext(&md, opts) {
        b.event(ev);
    }
    while b.stack.len() > 1 {
        b.pop();
    }
    match b.stack.pop() {
        Some(Frame::Blocks { blocks, .. }) => blocks,
        _ => Vec::new(),
    }
}

impl Builder {
    fn skipping(&self) -> bool {
        self.stack.iter().any(|f| matches!(f, Frame::Skip))
    }

    fn event(&mut self, ev: Event<'_>) {
        if self.skipping() {
            if let Event::End(TagEnd::MetadataBlock(_)) = ev {
                self.pop_to(|f| matches!(f, Frame::Skip));
            }
            return;
        }
        if let Some((_, alt)) = &mut self.image {
            match ev {
                Event::Text(t) | Event::Code(t) => alt.push_str(&t),
                Event::End(TagEnd::Image) => {
                    let (src, alt) = self.image.take().unwrap_or_default();
                    self.inline(Inline::Image { src, alt });
                }
                _ => {}
            }
            return;
        }
        match ev {
            Event::Start(tag) => self.start(tag),
            Event::End(end) => self.end(end),
            Event::Text(t) => self.text(&t, false),
            Event::Code(t) | Event::InlineMath(t) => self.text(&t, true),
            Event::DisplayMath(t) => self.text(&t, true),
            Event::SoftBreak => self.text(" ", false),
            Event::HardBreak => self.inline(Inline::Break),
            Event::Rule => self.block(Block::Rule),
            Event::TaskListMarker(done) => self.text(if done { "☒ " } else { "☐ " }, false),
            Event::FootnoteReference(name) => self.text(&format!("[^{name}]"), false),
            Event::Html(h) => {
                if let Some(Frame::Html(s)) = self.stack.last_mut() {
                    s.push_str(&h);
                }
            }
            Event::InlineHtml(h) => {
                let tag = h.trim().to_ascii_lowercase();
                if tag.starts_with("<br") {
                    self.inline(Inline::Break);
                }
            }
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => self.open(Frame::Para {
                inlines: Vec::new(),
                implicit: false,
            }),
            Tag::Heading { level, .. } => {
                self.open(Frame::Heading(heading_level(level), Vec::new()))
            }
            Tag::BlockQuote(_) => self.open(Frame::Blocks {
                blocks: Vec::new(),
                quote: true,
            }),
            Tag::CodeBlock(kind) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(l) => {
                        l.split_whitespace().next().unwrap_or("").to_owned()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                self.open(Frame::Code {
                    lang,
                    text: String::new(),
                });
            }
            Tag::HtmlBlock => self.open(Frame::Html(String::new())),
            Tag::List(start) => self.open(Frame::List {
                ordered: start.is_some(),
                start: start.unwrap_or(1),
                items: Vec::new(),
            }),
            Tag::Item => self.open(Frame::Item(Vec::new())),
            Tag::FootnoteDefinition(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition => self.open(Frame::Blocks {
                blocks: Vec::new(),
                quote: false,
            }),
            Tag::Table(_) => self.open(Frame::Table {
                head: Vec::new(),
                rows: Vec::new(),
                row: Vec::new(),
            }),
            Tag::TableHead | Tag::TableRow => {
                if let Some(Frame::Table { row, .. }) = self.stack.last_mut() {
                    row.clear();
                }
            }
            Tag::TableCell => self.stack.push(Frame::Cell(Vec::new())),
            Tag::Emphasis => self.italic += 1,
            Tag::Strong => self.bold += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { dest_url, .. } => self.links.push(dest_url.into_string()),
            Tag::Image { dest_url, .. } => {
                self.image = Some((dest_url.into_string(), String::new()))
            }
            Tag::MetadataBlock(_) => self.stack.push(Frame::Skip),
            Tag::Superscript | Tag::Subscript => {}
        }
    }

    fn end(&mut self, end: TagEnd) {
        match end {
            TagEnd::Paragraph => self.pop_to(|f| {
                matches!(
                    f,
                    Frame::Para {
                        implicit: false,
                        ..
                    }
                )
            }),
            TagEnd::Heading(_) => self.pop_to(|f| matches!(f, Frame::Heading(..))),
            TagEnd::BlockQuote(_)
            | TagEnd::FootnoteDefinition
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition => {
                self.pop_to(|f| matches!(f, Frame::Blocks { .. }));
            }
            TagEnd::CodeBlock => self.pop_to(|f| matches!(f, Frame::Code { .. })),
            TagEnd::HtmlBlock => self.pop_to(|f| matches!(f, Frame::Html(_))),
            TagEnd::List(_) => self.pop_to(|f| matches!(f, Frame::List { .. })),
            TagEnd::Item => self.pop_to(|f| matches!(f, Frame::Item(_))),
            TagEnd::Table => self.pop_to(|f| matches!(f, Frame::Table { .. })),
            TagEnd::TableHead | TagEnd::TableRow => {
                if let Some(Frame::Table { head, rows, row }) = self.stack.last_mut() {
                    let r = std::mem::take(row);
                    if matches!(end, TagEnd::TableHead) {
                        *head = r;
                    } else {
                        rows.push(r);
                    }
                }
            }
            TagEnd::TableCell => self.pop_to(|f| matches!(f, Frame::Cell(_))),
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => {
                self.links.pop();
            }
            TagEnd::Image | TagEnd::Superscript | TagEnd::Subscript => {}
            TagEnd::MetadataBlock(_) => self.pop_to(|f| matches!(f, Frame::Skip)),
        }
    }

    /// Open a block frame, closing an implicit paragraph first.
    fn open(&mut self, f: Frame) {
        if matches!(self.stack.last(), Some(Frame::Para { implicit: true, .. })) {
            self.pop();
        }
        self.stack.push(f);
    }

    /// Pop frames until one matching `is` is popped; nothing when none is open.
    fn pop_to(&mut self, is: impl Fn(&Frame) -> bool) {
        let Some(at) = self.stack.iter().rposition(&is) else {
            return;
        };
        if at == 0 {
            return;
        }
        while self.stack.len() > at {
            self.pop();
        }
    }

    /// Pop the top frame into its parent.
    fn pop(&mut self) {
        let Some(f) = self.stack.pop() else { return };
        match f {
            Frame::Blocks { blocks, quote } => {
                if quote {
                    self.block(Block::Quote(blocks));
                } else {
                    for b in blocks {
                        self.block(b);
                    }
                }
            }
            Frame::List {
                ordered,
                start,
                items,
            } => self.block(Block::List {
                ordered,
                start,
                items,
            }),
            Frame::Item(blocks) => match self.stack.last_mut() {
                Some(Frame::List { items, .. }) => items.push(blocks),
                _ => {
                    for b in blocks {
                        self.block(b);
                    }
                }
            },
            Frame::Para { inlines, .. } => {
                if !inlines.is_empty() {
                    self.block(Block::Para(inlines));
                }
            }
            Frame::Heading(level, inlines) => self.block(Block::Heading(level, inlines)),
            Frame::Code { lang, text } => self.block(Block::Code { lang, text }),
            Frame::Table { head, rows, .. } => self.block(Block::Table { head, rows }),
            Frame::Cell(inlines) => match self.stack.last_mut() {
                Some(Frame::Table { row, .. }) => row.push(inlines),
                _ => self.block(Block::Para(inlines)),
            },
            Frame::Html(raw) => {
                let text = strip_tags(&raw);
                if !text.is_empty() {
                    self.block(Block::Para(vec![Inline::Text {
                        text,
                        style: Style::default(),
                        link: None,
                    }]));
                }
            }
            Frame::Skip => {}
        }
    }

    /// Append a block to the innermost block container.
    fn block(&mut self, b: Block) {
        if matches!(self.stack.last(), Some(Frame::Para { implicit: true, .. })) {
            self.pop();
        }
        for f in self.stack.iter_mut().rev() {
            match f {
                Frame::Blocks { blocks, .. } | Frame::Item(blocks) => {
                    blocks.push(b);
                    return;
                }
                // Blocks inside a cell or heading (never from pulldown-cmark): their text inline.
                Frame::Cell(inlines) | Frame::Heading(_, inlines) | Frame::Para { inlines, .. } => {
                    inlines.push(Inline::Text {
                        text: block_text(&b),
                        style: Style::default(),
                        link: None,
                    });
                    return;
                }
                _ => {}
            }
        }
    }

    fn text(&mut self, t: &str, code: bool) {
        if let Some(Frame::Code { text, .. } | Frame::Html(text)) = self.stack.last_mut() {
            text.push_str(t);
            return;
        }
        let style = Style {
            bold: self.bold > 0,
            italic: self.italic > 0,
            strike: self.strike > 0,
            code,
        };
        let link = self.links.last().cloned();
        if let Some(Inline::Text {
            text,
            style: s,
            link: l,
        }) = self.target().last_mut()
            && *s == style
            && *l == link
        {
            text.push_str(t);
            return;
        }
        self.inline(Inline::Text {
            text: t.to_owned(),
            style,
            link,
        });
    }

    fn inline(&mut self, i: Inline) {
        self.target().push(i);
    }

    /// The inline list the next inline goes to; opens an implicit paragraph in a block container.
    fn target(&mut self) -> &mut Vec<Inline> {
        let needs_para = !matches!(
            self.stack.last(),
            Some(Frame::Para { .. } | Frame::Heading(..) | Frame::Cell(_))
        );
        if needs_para {
            self.stack.push(Frame::Para {
                inlines: Vec::new(),
                implicit: true,
            });
        }
        match self.stack.last_mut() {
            Some(
                Frame::Para { inlines, .. } | Frame::Heading(_, inlines) | Frame::Cell(inlines),
            ) => inlines,
            _ => unreachable!("an inline frame was just ensured"),
        }
    }
}

fn heading_level(l: HeadingLevel) -> u8 {
    match l {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn block_text(b: &Block) -> String {
    match b {
        Block::Heading(_, i) | Block::Para(i) => plain(i),
        Block::Code { text, .. } => text.clone(),
        Block::Quote(bs) => bs.iter().map(block_text).collect::<Vec<_>>().join(" "),
        Block::List { items, .. } => items
            .iter()
            .flatten()
            .map(block_text)
            .collect::<Vec<_>>()
            .join(" "),
        Block::Table { head, rows } => head
            .iter()
            .chain(rows.iter().flatten())
            .map(|c| plain(c))
            .collect::<Vec<_>>()
            .join(" "),
        Block::Rule => String::new(),
    }
}

/// Text of an HTML fragment: tags dropped, common entities decoded, whitespace collapsed.
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}
