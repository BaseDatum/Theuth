//! Editorial two-register Board Reader (`BoardReader.tsx` + `board.css`, Design 71 M1–M13).
//!
//! Renders a read-first editorial document from a live Yjs `"document-store"` fragment:
//! - Serif prose column (`max-w-[720px]`) paired with mono chrome (`board-chrome`)
//! - Wide breakout blocks (`max-w-[1040px]`) for Diagrams, Excerpts, Tables, JsonRender,
//!   Model3D, Mermaid, and Typst fences
//! - Inline `code:` anchor links with live drift styling, hover cross-highlighting across
//!   prose/excerpt/diagram, and click-to-pin in the resizable SidePane
//! - Collapsible `##` sections (`sections.rs`), left TOC rail / floating card (`toc.rs`),
//!   live drawing badge (`reveal.rs`), text-selection floating Ask (`ask.rs`), and fullscreen
//!   guided Tour modal (`tour.rs`)
//!
//! Owned by lane `viewer-board`.

use std::collections::BTreeMap;

use rune::{
    col, el, rich, row, text, Color, Cursor, Cx, Drag, El, Key, KeyEvent, Link, LinkPaint, Phase,
    ScrollSpec, SelectionChange, Span, SurfaceFit, TextStyle, Tx,
};
use rune_kit::syntax::SyntaxTheme;

use crate::app::State;
use crate::doc_sync::DocConnectionState;
use crate::icons;
use crate::library::router::{parse_view_path, LibraryRoute};
use crate::panes::lib_panes::{active_pane_leaf, tile_of};
use crate::session::surface::registry::with_builtin_highlighter;
use crate::session::{mermaid_card, model3d_card, surface, typst_card};
use crate::theme::{font, tok};
use crate::theme_kit::kit;
use crate::viewers::editor::{image_lightbox, note_images};
use crate::wire::types::LocateStatus;

use super::anchors::{
    active_of, format_anchor, overlaps, Anchor, ElementKind, RegisteredAnchor,
};
use super::ask::{
    ask_board, current_default_place, place_of_stale, selection_anchor_in_host, view_ask_float,
    Place,
};
use super::blocks::{
    classify_code, code_anchor, excerpt_lines, memoized_blocks, plain_text, BlockKind, CodeKind,
    DocBlock, Inline, InlineRun, TableContent,
};
use super::live::{chip_text, ensure_locate, excerpt_key, to_locate, view_live_pill};
use super::reveal::{
    drawing_section_title, pulse_sequence, reveal_anchor, rise_sequence, view_drawing_badge,
};
use super::sections::{sections_of, toc_of, view_section};
use super::side_pane::{self, view_board_excerpt};
use super::toc::{self, use_rail, TOC_WIDTH};
use super::tour::{
    self, close_tour, go_tour_stop, open_board_tour, tour_key_index, view_board_diagram,
};
use super::units::board_stops;
use super::{unpin_and_restore_focus, PANE_MAX, PANE_MIN};

#[inline]
fn mono(size: f32, lh: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(lh).mono()
}

#[inline]
fn prose_font(size: f32, lh: f32, weight: f32, serif: bool) -> TextStyle {
    TextStyle::new(size, weight)
        .lh(lh)
        .family(if serif { font::SERIF } else { font::SANS })
}

/// Resolve the active board `doc_id` for global keyboard shortcuts (`on_key`).
fn active_board_doc_id(s: &State) -> Option<String> {
    // 1. Any board with an active fullscreen Tour takes highest priority.
    for (doc_id, ui) in &s.viewers.board.by_doc {
        if ui.anchors.tour.is_some() || ui.tour_step.is_some() {
            return Some(doc_id.clone());
        }
    }

    // 2. Currently focused/selected pane if it displays a NoteDetail whose doc is a board.
    if let Some(leaf) = active_pane_leaf(s) {
        let history_path = tile_of(&leaf)
            .and_then(|tid| s.library.view_tile_history.get(tid))
            .and_then(|stack| stack.last())
            .cloned();
        let param_path = {
            let doc = s.panes.ws.get_document();
            doc.views
                .get(&leaf)
                .and_then(|r| r.params.as_ref())
                .and_then(|p| p.get("path"))
                .and_then(|v| v.as_str())
                .map(str::to_owned)
        };
        if let Some(path) = history_path.or(param_path) {
            if let LibraryRoute::NoteDetail { doc_id, edit, .. } = parse_view_path(&path) {
                if !edit && is_board_doc(s, &doc_id) {
                    return Some(doc_id);
                }
            }
        }
    }

    // 3. Fallback: most recently viewed or single open board.
    if let Some(ref last) = s.viewers.board.last_viewed_doc {
        if is_board_doc(s, last) || s.viewers.board.by_doc.contains_key(last) {
            return Some(last.clone());
        }
    }
    if s.viewers.board.by_doc.len() == 1 {
        return s.viewers.board.by_doc.keys().next().cloned();
    }
    None
}

fn is_board_doc(s: &State, doc_id: &str) -> bool {
    s.doc_sync
        .channels
        .get(doc_id)
        .and_then(|c| c.meta.as_ref())
        .map(|m| m.kind == "board")
        .unwrap_or(false)
}

/// Frozen public seam: global keyboard handler for Board Reader shortcuts.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(doc_id) = active_board_doc_id(s) else {
        return false;
    };

    // 1. Active Tour modal owns Escape and stepping keys.
    let active_tour = {
        let blocks = s
            .doc_sync
            .channels
            .get(&doc_id)
            .map(|ch| memoized_blocks(&doc_id, &ch.doc, ch.revision))
            .unwrap_or_default();
        s.viewers
            .board
            .by_doc
            .get(&doc_id)
            .and_then(|u| u.effective_tour(&blocks))
    };

    if let Some(tour_session) = active_tour {
        if k.key == Key::Escape {
            close_tour(s, &doc_id);
            return true;
        }
        if !tx.text_focused() {
            if let Some(next_idx) =
                tour_key_index(k, tour_session.index, tour_session.stops.len())
            {
                // Ensure `ui.anchors.tour` is materialized if opened via `tour_step`.
                if s.viewers
                    .board
                    .by_doc
                    .get(&doc_id)
                    .map(|u| u.anchors.tour.is_none())
                    .unwrap_or(true)
                {
                    s.viewers.board.ui_mut(&doc_id).anchors.open_tour(
                        tour_session.stops,
                        tour_session.index,
                        tour_session.by,
                        tour_session.block_id,
                    );
                }
                go_tour_stop(s, &doc_id, next_idx, tx);
                return true;
            }
        }
        return false;
    }

    // 2. Escape closes floating TOC card, then SidePane.
    if k.key == Key::Escape {
        let toc_card = s
            .viewers
            .board
            .by_doc
            .get(&doc_id)
            .map(|u| u.toc_card_open)
            .unwrap_or(false);
        if toc_card {
            s.viewers.board.ui_mut(&doc_id).toc_card_open = false;
            return true;
        }
        let side_open = s
            .viewers
            .board
            .by_doc
            .get(&doc_id)
            .map(|u| u.is_side_pane_open())
            .unwrap_or(false);
        if side_open {
            unpin_and_restore_focus(s, &doc_id, tx);
            return true;
        }
        return false;
    }

    if tx.text_focused() {
        return false;
    }

    // 3. `⌘⇧A` / `Ctrl+Shift+A` — select-to-ask (selection -> pin -> board).
    let is_mod_shift_a = (k.mods.cmd || k.mods.ctrl)
        && k.mods.shift
        && !k.mods.alt
        && matches!(&k.key, Key::Text(ch) if ch.eq_ignore_ascii_case("a"));
    if is_mod_shift_a {
        let place = current_default_place(s, &doc_id);
        ask_board(s, &doc_id, place, tx);
        return true;
    }

    // 4. `t` / `T` — open board tour if board has tourable stops.
    let is_tour_key = !k.mods.cmd
        && !k.mods.ctrl
        && !k.mods.alt
        && matches!(&k.key, Key::Text(ch) if ch == "t" || ch == "T");
    if is_tour_key {
        let has_stops = s
            .doc_sync
            .channels
            .get(&doc_id)
            .map(|ch| {
                let blocks = memoized_blocks(&doc_id, &ch.doc, ch.revision);
                !board_stops(&blocks).is_empty()
            })
            .unwrap_or(false);
        if has_stops {
            open_board_tour(s, &doc_id, tx);
            return true;
        }
    }

    false
}

/// Action encoded into an inline `Link` id inside `view_inlines`.
#[derive(Clone, Debug)]
enum InlineLinkTarget {
    Anchor {
        anchor: Anchor,
        claim: String,
        span_id: String,
    },
    InternalBlock(String),
    ExternalUrl(String),
}

/// Render a slice of [`Inline`] nodes as one styled `rich(...)` Rune text element with full
/// inline marks, `code:` anchor cross-highlighting, hover/click handlers, and URL links.
#[allow(clippy::too_many_arguments)]
fn view_inlines(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    block_id: &str,
    inlines: &[Inline],
    base_style: TextStyle,
    base_color: Color,
    key_suffix: &str,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let ui = s.viewers.board.by_doc.get(doc_id);
    let active_anchor = ui
        .and_then(|u| active_of(&u.anchors).cloned())
        .or_else(|| ui.and_then(|u| u.effective_pinned().map(|p| p.anchor)));

    let link_wash = t.fg_accent.alpha(if dark { 0.22 } else { 0.14 });
    let code_bg = t.bg_layer_2;

    let mut buf = String::new();
    let mut spans: Vec<Span> = Vec::new();
    let mut strikes: Vec<(usize, usize, Option<Color>)> = Vec::new();
    let mut links: Vec<Link> = Vec::new();
    let mut link_targets: BTreeMap<String, InlineLinkTarget> = BTreeMap::new();
    let mut link_idx = 0usize;

    let push_run = |run: &InlineRun,
                    buf: &mut String,
                    spans: &mut Vec<Span>,
                    strikes: &mut Vec<(usize, usize, Option<Color>)>| {
        if run.text.is_empty() {
            return;
        }
        let start = buf.len();
        buf.push_str(&run.text);
        let end = buf.len();
        let st = &run.styles;
        if st.bold || st.italic || st.code || st.underline {
            let mut sp = Span::new(start, end);
            if st.bold {
                sp = sp.bold();
            }
            if st.italic {
                sp = sp.italic();
            }
            if st.code {
                sp = sp
                    .mono()
                    .size((base_style.size - 2.0).max(11.5))
                    .bg(code_bg, 3.0);
            }
            if st.underline {
                sp = sp.underline(base_color);
            }
            spans.push(sp);
        }
        if st.strike {
            strikes.push((start, end, None));
        }
    };

    for item in inlines {
        match item {
            Inline::Text(run) => push_run(run, &mut buf, &mut spans, &mut strikes),
            Inline::Link {
                href,
                content: runs,
            } => {
                let start = buf.len();
                let mut claim_text = String::new();
                for r in runs {
                    claim_text.push_str(&r.text);
                    push_run(r, &mut buf, &mut spans, &mut strikes);
                }
                let end = buf.len();
                if end <= start {
                    continue;
                }

                let link_id = format!("lnk:{block_id}:{key_suffix}:{link_idx}");
                link_idx += 1;

                if let Some(anchor) = code_anchor(href) {
                    let formatted = format_anchor(&anchor);
                    let loc = ui.and_then(|u| u.live.get(&formatted));
                    let is_active = active_anchor
                        .as_ref()
                        .map(|act| overlaps(&anchor, act))
                        .unwrap_or(false);

                    let (ul_color, fg_override, strike_missing) = match loc.map(|l| l.status) {
                        Some(LocateStatus::Missing) => (t.destructive, Some(t.destructive), true),
                        Some(LocateStatus::Changed | LocateStatus::Moved) => {
                            (t.status_warning_fg, None, false)
                        }
                        _ => (t.fg_accent.alpha(0.65), None, false),
                    };

                    let mut sp = Span::new(start, end).underline(ul_color);
                    if let Some(fg) = fg_override {
                        sp = sp.color(fg);
                    }
                    if is_active {
                        sp = sp.bg(link_wash, 2.0);
                    }
                    spans.push(sp);

                    if strike_missing {
                        strikes.push((start, end, Some(t.destructive)));
                    }

                    let tip = match loc.and_then(chip_text) {
                        Some(drift) => format!("{formatted} ({drift})"),
                        None => formatted.clone(),
                    };

                    links.push(
                        Link::new(start..end, link_id.clone())
                            .role("button")
                            .help(tip)
                            .hover(LinkPaint::new().bg(link_wash).underline(t.fg_accent))
                            .focused(LinkPaint::new().bg(link_wash).ring(t.fg_accent, 1.0)),
                    );

                    link_targets.insert(
                        link_id.clone(),
                        InlineLinkTarget::Anchor {
                            anchor,
                            claim: claim_text,
                            span_id: link_id,
                        },
                    );
                } else if let Some(target_block) = href.strip_prefix('#') {
                    spans.push(
                        Span::new(start, end)
                            .color(t.fg_accent)
                            .underline(t.fg_accent.alpha(0.55)),
                    );
                    links.push(
                        Link::new(start..end, link_id.clone())
                            .help(format!("Jump to #{target_block}"))
                            .hover(LinkPaint::new().bg(link_wash).underline(t.fg_accent)),
                    );
                    link_targets.insert(
                        link_id,
                        InlineLinkTarget::InternalBlock(target_block.to_owned()),
                    );
                } else {
                    spans.push(
                        Span::new(start, end)
                            .color(t.fg_accent)
                            .underline(t.fg_accent.alpha(0.55)),
                    );
                    links.push(
                        Link::new(start..end, link_id.clone())
                            .href(href.clone())
                            .help(href.clone())
                            .hover(LinkPaint::new().bg(link_wash).underline(t.fg_accent)),
                    );
                    link_targets.insert(
                        link_id,
                        InlineLinkTarget::ExternalUrl(href.clone()),
                    );
                }
            }
        }
    }

    if buf.is_empty() {
        return el().w(0.0).h(0.0);
    }

    let text_key = format!("board-txt-{block_id}-{key_suffix}");
    let mut node = rich(buf, spans)
        .key(text_key.clone())
        .w_full()
        .min_w(0.0)
        .wrap()
        .font(base_style)
        .color(base_color)
        .selectable(true);

    if !strikes.is_empty() {
        node = node.strikes(strikes);
    }

    if !links.is_empty() {
        for lnk in links {
            node = node.link(lnk);
        }

        let targets_click = link_targets.clone();
        let doc_click = doc_id.to_owned();
        let blk_click = block_id.to_owned();
        let focus_key = text_key;

        node = node.on_link(move |s: &mut State, id: &str, tx: &mut Tx| {
            let Some(target) = targets_click.get(id) else {
                return;
            };
            match target {
                InlineLinkTarget::Anchor {
                    anchor,
                    claim,
                    span_id,
                } => {
                    let formatted = format_anchor(anchor);
                    if let Some(req) = to_locate(anchor) {
                        ensure_locate(s, &doc_click, formatted.clone(), req);
                    }
                    let ui = s.viewers.board.ui_mut(&doc_click);
                    ui.anchors.register(
                        span_id.clone(),
                        RegisteredAnchor {
                            anchor: anchor.clone(),
                            kind: ElementKind::Span,
                            block_id: blk_click.clone(),
                        },
                    );
                    ui.anchors.pin(
                        anchor.clone(),
                        span_id.clone(),
                        (!claim.trim().is_empty()).then_some(claim.clone()),
                    );
                    ui.side_pane_open = true;
                    ui.active_anchor = Some(formatted);
                    ui.return_focus_key = Some(focus_key.clone());
                }
                InlineLinkTarget::InternalBlock(target_id) => {
                    reveal_anchor(s, &doc_click, target_id, tx);
                }
                InlineLinkTarget::ExternalUrl(url) => {
                    if url.starts_with("theuth://") {
                        reveal_anchor(s, &doc_click, url, tx);
                    } else {
                        let _ = tx.open_url(url);
                    }
                }
            }
        });

        let targets_hover = link_targets;
        let doc_hover = doc_id.to_owned();
        node = node.on_link_hover(move |s: &mut State, id: Option<&str>, _rect, _tx| {
            let ui = s.viewers.board.ui_mut(&doc_hover);
            match id.and_then(|k| targets_hover.get(k)) {
                Some(InlineLinkTarget::Anchor { anchor, .. }) => {
                    ui.anchors.set_hover(Some(anchor.clone()));
                }
                _ => {
                    ui.anchors.set_hover(None);
                }
            }
        });
    }

    node
}

/// Render a syntax-highlighted plain code block with language badge and Copy button.
fn view_plain_code(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    block_id: &str,
    lang: &str,
    code: &str,
) -> El {
    let t = tok(cx);
    let copied_key = format!("code:{block_id}");
    let is_copied = s
        .viewers
        .board
        .by_doc
        .get(doc_id)
        .and_then(|u| u.copied_key.as_deref())
        .map(|k| k == copied_key)
        .unwrap_or(false);

    let doc_copy = doc_id.to_owned();
    let code_copy = code.to_owned();
    let header = row()
        .w_full()
        .items_center()
        .justify_between()
        .px(12.0)
        .py(6.0)
        .fill(t.bg_layer_2)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            text(if lang.is_empty() {
                "code".to_owned()
            } else {
                lang.to_owned()
            })
            .font(mono(11.0, 15.0, 500.0))
            .color(t.fg_tertiary),
        )
        .child(
            row()
                .key(format!("board-code-copy-{doc_id}-{block_id}"))
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_3)
                .child(if is_copied {
                    icons::check(11.5, t.status_success_fg)
                } else {
                    icons::copy(11.5, t.fg_tertiary)
                })
                .child(
                    text(if is_copied { "Copied" } else { "Copy" })
                        .font(mono(10.5, 14.0, 500.0))
                        .color(if is_copied {
                            t.status_success_fg
                        } else {
                            t.fg_secondary
                        }),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.copy(code_copy.clone());
                    s.viewers.board.ui_mut(&doc_copy).copied_key = Some(copied_key.clone());
                }),
        );

    let k = kit(cx);
    let syn_theme = SyntaxTheme::from_kit(&k);
    let lines = excerpt_lines(code);
    let body = with_builtin_highlighter(|hl| {
        let mut inner = col().w_full().px(14.0).py(10.0).gap(1.0).scroll_x();
        let lang_opt = (!lang.is_empty()).then_some(lang);
        for &line in &lines {
            let tokens = hl.highlight(lang_opt, line);
            let spans = syn_theme.spans(&tokens, 0);
            let line_el = if spans.is_empty() {
                text(if line.is_empty() {
                    " ".to_owned()
                } else {
                    line.to_owned()
                })
                .font(mono(12.5, 19.0, 400.0))
                .color(t.fg_primary)
                .nowrap()
                .selectable(true)
            } else {
                rich(line, spans)
                    .font(mono(12.5, 19.0, 400.0))
                    .color(t.fg_primary)
                    .nowrap()
                    .selectable(true)
            };
            inner = inner.child(line_el);
        }
        inner
    });

    col()
        .w_full()
        .my(14.0)
        .radius(8.0)
        .clip_rounded(8.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(header)
        .child(body)
}

/// Render a parsed markdown/BlockNote table block.
fn view_table(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    block_id: &str,
    table: &TableContent,
    serif: bool,
) -> El {
    let t = tok(cx);
    if table.rows.is_empty() {
        return el().w(0.0).h(0.0);
    }

    let mut tbl = col()
        .w_full()
        .radius(8.0)
        .clip_rounded(8.0)
        .border(1.0, t.border_subtle)
        .fill(t.bg_layer_1);

    for (r_idx, trow) in table.rows.iter().enumerate() {
        let is_header = r_idx == 0;
        let mut row_el = row()
            .w_full()
            .items_stretch()
            .fill(if is_header { t.bg_layer_2 } else { t.bg_layer_1 });
        if r_idx > 0 {
            row_el = row_el.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
        }

        for (c_idx, cell) in trow.cells.iter().enumerate() {
            let style = TextStyle::new(13.5, if is_header { 600.0 } else { 400.0 })
                .lh(20.0)
                .family(if is_header || !serif {
                    font::SANS
                } else {
                    font::SERIF
                });
            let mut cell_el = el()
                .grow(1.0)
                .min_w(120.0)
                .px(12.0)
                .py(8.0)
                .child(view_inlines(
                    s,
                    cx,
                    doc_id,
                    block_id,
                    &cell.content,
                    style,
                    t.fg_primary,
                    &format!("r{r_idx}c{c_idx}"),
                ));
            if c_idx > 0 {
                cell_el = cell_el.border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle);
            }
            row_el = row_el.child(cell_el);
        }

        tbl = tbl.child(row_el);
    }

    el().w_full().my(16.0).scroll_x().child(tbl)
}

/// Wrap a block in either the prose column (`max_w(720.0)`) or the wide breakout column (`max_w(1040.0)`).
fn place_block(child: El, wide: bool, narrow: bool) -> El {
    let px = if narrow { 16.0 } else { 32.0 };
    row()
        .w_full()
        .justify_center()
        .px(px)
        .child(
            el()
                .w_full()
                .max_w(if wide { 1040.0 } else { 720.0 })
                .min_w(0.0)
                .child(child),
        )
}

/// Render all top-level blocks of `doc_id` from its memoized Yjs snapshot (called by `blocks::view_blocks`).
pub fn view_doc_blocks(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    let (win_w, _) = cx.window_size();
    let narrow = win_w <= 720.0;
    let serif = s
        .viewers
        .board
        .by_doc
        .get(doc_id)
        .map(|u| u.serif)
        .unwrap_or(true);
    let blocks = s
        .doc_sync
        .channels
        .get(doc_id)
        .map(|ch| memoized_blocks(doc_id, &ch.doc, ch.revision))
        .unwrap_or_default();
    view_blocks_slice(s, cx, doc_id, &blocks, serif, narrow, true)
}

/// Render a list of blocks, folding consecutive numbered list items for 1..N counters.
pub fn view_blocks_slice(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    blocks: &[DocBlock],
    serif: bool,
    narrow: bool,
    top_level: bool,
) -> El {
    let mut out = col().w_full();
    let mut num_counter: usize = 0;

    for b in blocks {
        if matches!(b.kind, BlockKind::Frontmatter { .. }) {
            continue;
        }
        if matches!(b.kind, BlockKind::NumberedListItem { .. }) {
            num_counter += 1;
        } else {
            num_counter = 0;
        }

        let (node, is_wide) = view_single_block(s, cx, doc_id, b, num_counter, serif, narrow);
        let wrapped = if top_level {
            place_block(node, is_wide, narrow)
        } else {
            node
        };
        out = out.child(wrapped);
    }

    out
}

/// Render one [`DocBlock`], returning `(element, is_wide_breakout)`.
fn view_single_block(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    b: &DocBlock,
    list_index: usize,
    serif: bool,
    narrow: bool,
) -> (El, bool) {
    let t = tok(cx);
    let dark = cx.system_dark();
    let ui = s.viewers.board.by_doc.get(doc_id);
    let is_pulsed = ui
        .and_then(|u| u.reveal.pulse_target.as_deref())
        .map(|p| p == b.id)
        .unwrap_or(false);
    let is_risen = ui
        .map(|u| u.reveal.risen.contains(&b.id))
        .unwrap_or(false);

    let mut is_wide = false;

    let body: El = match &b.kind {
        BlockKind::Frontmatter { .. } => el().w(0.0).h(0.0),

        BlockKind::Heading { level, content } => {
            let (size, lh, tracking, mt, mb) = match level {
                1 => (32.0, 38.4, -0.64, 8.0, 12.0),
                2 => (24.0, 30.0, -0.36, 32.0, 8.0),
                _ => (19.0, 25.0, -0.19, 26.0, 6.0),
            };
            el().w_full().mt(mt).mb(mb).child(view_inlines(
                s,
                cx,
                doc_id,
                &b.id,
                content,
                prose_font(size, lh, 500.0, serif).tracking(tracking),
                t.fg_primary,
                "h",
            ))
        }

        BlockKind::Paragraph { content } => {
            if content.is_empty() && b.children.is_empty() {
                el().w_full().h(10.0)
            } else {
                el().w_full().my(7.0).child(view_inlines(
                    s,
                    cx,
                    doc_id,
                    &b.id,
                    content,
                    prose_font(17.0, 28.5, 400.0, serif),
                    t.fg_primary,
                    "p",
                ))
            }
        }

        BlockKind::Quote { content } => el()
            .w_full()
            .my(14.0)
            .pl(18.0)
            .py(2.0)
            .border_sides([0.0, 0.0, 0.0, 2.0], t.fg_accent.alpha(0.75))
            .child(view_inlines(
                s,
                cx,
                doc_id,
                &b.id,
                content,
                prose_font(16.5, 27.0, 400.0, serif).italic(),
                t.fg_secondary,
                "q",
            )),

        BlockKind::Divider => el()
            .w_full()
            .my(24.0)
            .h(1.0)
            .fill(t.border_subtle),

        BlockKind::BulletListItem { content } => row()
            .w_full()
            .items_start()
            .gap(10.0)
            .my(3.0)
            .pl(6.0)
            .child(
                text("•")
                    .font(prose_font(17.0, 28.0, 600.0, serif))
                    .color(t.fg_tertiary)
                    .shrink_by(0.0),
            )
            .child(
                el().grow(1.0).min_w(0.0).child(view_inlines(
                    s,
                    cx,
                    doc_id,
                    &b.id,
                    content,
                    prose_font(17.0, 28.0, 400.0, serif),
                    t.fg_primary,
                    "li",
                )),
            ),

        BlockKind::NumberedListItem { content } => row()
            .w_full()
            .items_start()
            .gap(8.0)
            .my(3.0)
            .pl(4.0)
            .child(
                text(format!("{}.", list_index.max(1)))
                    .font(mono(13.0, 28.0, 500.0).features("'tnum' 1"))
                    .color(t.fg_tertiary)
                    .w(24.0)
                    .shrink_by(0.0),
            )
            .child(
                el().grow(1.0).min_w(0.0).child(view_inlines(
                    s,
                    cx,
                    doc_id,
                    &b.id,
                    content,
                    prose_font(17.0, 28.0, 400.0, serif),
                    t.fg_primary,
                    "oli",
                )),
            ),

        BlockKind::CheckListItem { checked, content } => row()
            .w_full()
            .items_start()
            .gap(10.0)
            .my(4.0)
            .pl(4.0)
            .child(
                el()
                    .mt(6.0)
                    .size(15.0, 15.0)
                    .radius(4.0)
                    .shrink_by(0.0)
                    .center()
                    .fill(if *checked { t.fg_accent } else { t.bg_layer_1 })
                    .border(
                        1.0,
                        if *checked {
                            t.fg_accent
                        } else {
                            t.border_default
                        },
                    )
                    .child(if *checked {
                        icons::check(10.0, t.fg_inverse)
                    } else {
                        el().w(0.0).h(0.0)
                    }),
            )
            .child(
                el().grow(1.0).min_w(0.0).child(view_inlines(
                    s,
                    cx,
                    doc_id,
                    &b.id,
                    content,
                    prose_font(17.0, 28.0, 400.0, serif),
                    if *checked {
                        t.fg_tertiary
                    } else {
                        t.fg_primary
                    },
                    "cli",
                )),
            ),

        BlockKind::ToggleListItem { content } => row()
            .w_full()
            .items_start()
            .gap(8.0)
            .my(4.0)
            .child(
                el()
                    .mt(6.0)
                    .shrink_by(0.0)
                    .child(icons::chevron_down(14.0, t.fg_tertiary)),
            )
            .child(
                el().grow(1.0).min_w(0.0).child(view_inlines(
                    s,
                    cx,
                    doc_id,
                    &b.id,
                    content,
                    prose_font(17.0, 28.0, 500.0, serif),
                    t.fg_primary,
                    "tli",
                )),
            ),

        BlockKind::Table(table) => {
            is_wide = true;
            view_table(s, cx, doc_id, &b.id, table, serif)
        }

        BlockKind::CodeBlock { language, content } => {
            let raw = plain_text(content);
            let card_key = format!("board-card-{doc_id}-{}", b.id);
            match classify_code(language, &raw) {
                CodeKind::Excerpt(ex) => {
                    is_wide = true;
                    let lk = excerpt_key(&ex);
                    el().w_full().my(16.0).child(view_board_excerpt(
                        s, cx, doc_id, &b.id, &ex, &lk, None, false, None,
                    ))
                }
                CodeKind::Diagram(d) => {
                    is_wide = true;
                    el().w_full().my(18.0).child(view_board_diagram(
                        s, cx, doc_id, &b.id, &d,
                    ))
                }
                CodeKind::Surface { code, is_model3d } => {
                    is_wide = true;
                    if is_model3d {
                        el().w_full().my(16.0).child(model3d_card::view_fence(
                            s, cx, &card_key, &code, false, true, None, "",
                        ))
                    } else {
                        el().w_full().my(16.0).child(surface::view_json_render_fence(
                            s, cx, &card_key, &code, false, "",
                        ))
                    }
                }
                CodeKind::Invalid { code, error } => {
                    is_wide = true;
                    el().w_full().my(16.0).child(surface::view_fence_fallback(
                        s,
                        cx,
                        &card_key,
                        &code,
                        "Interactive view unavailable",
                        Some(&error),
                    ))
                }
                CodeKind::Mermaid { code } => {
                    is_wide = true;
                    el().w_full()
                        .my(16.0)
                        .child(mermaid_card::view(s, cx, &card_key, &code, ""))
                }
                CodeKind::Typst { code } => {
                    is_wide = true;
                    el().w_full()
                        .my(16.0)
                        .child(typst_card::view(s, cx, &card_key, &code, ""))
                }
                CodeKind::Code { lang, text: code } => {
                    view_plain_code(s, cx, doc_id, &b.id, &lang, &code)
                }
            }
        }

        BlockKind::Image {
            url,
            caption,
            preview_width,
        } => {
            is_wide = preview_width.is_some_and(|w| w > 720.0);
            view_board_image(s, cx, doc_id, &b.id, url, caption, *preview_width)
        }

        BlockKind::File {
            url,
            name,
            caption,
            size,
        } => view_board_file(cx, doc_id, &b.id, url, name, caption, *size),

        BlockKind::Unsupported { block_type, raw } => el()
            .w_full()
            .my(8.0)
            .padding(10.0)
            .radius(6.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(
                text(format!("[{block_type}] {raw}"))
                    .font(mono(12.0, 18.0, 400.0))
                    .color(t.fg_tertiary),
            ),
    };

    let mut container = col()
        .key(format!("board-block-{}", b.id))
        .w_full()
        .child(body);

    if !b.children.is_empty() {
        container = container.child(
            col().w_full().pl(22.0).child(view_blocks_slice(
                s,
                cx,
                doc_id,
                &b.children,
                serif,
                narrow,
                false,
            )),
        );
    }

    if is_risen {
        let order = ui
            .and_then(|u| u.reveal.risen_order.get(&b.id).copied())
            .unwrap_or(0);
        container = container.sequence(rise_sequence(order));
    }

    if is_pulsed {
        let pulse_gen = ui.map(|u| u.reveal.pulse_gen).unwrap_or(0);
        container = container.child(
            el().key(format!("board-pulse-{doc_id}-{}-{pulse_gen}", b.id))
                .pin(Some(-4.0), Some(-8.0), Some(-4.0), Some(-8.0))
                .radius(8.0)
                .fill(t.fg_accent.alpha(if dark { 0.16 } else { 0.10 }))
                .border(1.0, t.fg_accent.alpha(0.35))
                .sequence(pulse_sequence()),
        );
    }

    (container, is_wide)
}

/// Render the top `board-chrome` strip above the prose column (live verification status,
/// M12 `"Ask to refresh"` when stale, Tour launcher, and TOC toggle).
fn view_board_chrome_strip(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    has_tour: bool,
    narrow: bool,
    clear_floating_toc: bool,
) -> Option<El> {
    let t = tok(cx);
    let live_pill = view_live_pill(s, cx, doc_id);
    let stale_count = s
        .viewers
        .board
        .by_doc
        .get(doc_id)
        .map(|u| u.live.stale_count())
        .unwrap_or(0);

    if live_pill.is_none() && stale_count == 0 && !has_tour {
        return None;
    }

    let mut strip = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(8.0)
        .flex_wrap();
    if clear_floating_toc {
        strip = strip.pl(28.0);
    }
    let mut left = row().min_w(0.0).items_center().gap(8.0).flex_wrap();

    if let Some(pill) = live_pill {
        left = left.child(pill);
    }

    if stale_count > 0 {
        let doc_refresh = doc_id.to_owned();
        left = left.child(
            row()
                .key(format!("board-ask-refresh-{doc_id}"))
                .items_center()
                .gap(5.0)
                .px(9.0)
                .py(3.5)
                .radius(9999.0)
                .fill(t.status_warning_fg.alpha(0.12))
                .border(1.0, t.status_warning_fg.alpha(0.35))
                .cursor(Cursor::Pointer)
                .hover_fill(t.status_warning_fg.alpha(0.20))
                .help("Ask theuth to refresh stale anchors on this board")
                .child(icons::message_square_quote(11.5, t.status_warning_fg))
                .child(
                    text("Ask to refresh")
                        .font(mono(11.0, 14.0, 500.0))
                        .color(t.status_warning_fg),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    let place = s
                        .viewers
                        .board
                        .by_doc
                        .get(&doc_refresh)
                        .map(|u| {
                            let stale = u.live.stale_entries();
                            place_of_stale(&stale)
                        })
                        .unwrap_or_default();
                    ask_board(s, &doc_refresh, place, tx);
                }),
        );
    }

    let mut right = row().items_center().gap(6.0);
    if has_tour {
        let doc_tour = doc_id.to_owned();
        right = right.child(
            row()
                .key(format!("board-chrome-tour-{doc_id}"))
                .items_center()
                .gap(5.0)
                .px(9.0)
                .py(3.5)
                .radius(6.0)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_3)
                .help("Tour this board (T)")
                .child(icons::route(12.0, t.fg_secondary))
                .child(
                    text("Tour")
                        .font(mono(11.0, 14.0, 500.0))
                        .color(t.fg_secondary),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    open_board_tour(s, &doc_tour, tx);
                }),
        );
    }

    strip = strip.child(left).child(right);
    Some(place_block(
        el().w_full().pb(16.0).child(strip),
        false,
        narrow,
    ))
}

/// Frozen public seam: render the complete Board Reader for `doc_id`.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    let (win_w, _) = cx.window_size();
    let narrow_pane = win_w <= 1080.0;
    let narrow_col = win_w <= 720.0;

    let channel = s.doc_sync.channels.get(doc_id);
    let blocks = channel
        .map(|ch| memoized_blocks(doc_id, &ch.doc, ch.revision))
        .unwrap_or_default();

    let ui = s.viewers.board.by_doc.get(doc_id);
    let serif = ui.map(|u| u.serif).unwrap_or(true);
    let side_open = ui.map(|u| u.is_side_pane_open()).unwrap_or(false);
    let toc_entries = toc_of(&blocks);
    let has_tour = !board_stops(&blocks).is_empty();
    let rail_toc = use_rail(win_w, side_open)
        && ui.map(|u| u.toc_open).unwrap_or(true)
        && (!toc_entries.is_empty() || has_tour);
    let clear_floating_toc = side_open && !rail_toc && (!toc_entries.is_empty() || has_tour);

    // Editorial body: loading, empty, or partitioned lead + collapsible sections.
    let doc_sel = doc_id.to_owned();
    let mut article = col()
        .key(format!("board-article-{doc_id}"))
        .w_full()
        .pt(32.0)
        .pb(96.0)
        .selection_group(true)
        .on_selection_change(move |s: &mut State, change: &SelectionChange, _tx| {
            let ui = s.viewers.board.ui_mut(&doc_sel);
            ui.selection_dragging = change.dragging();
            ui.selection = change.selection().and_then(|sel| {
                let quote = sel.text().trim();
                if quote.is_empty() {
                    None
                } else {
                    Some(Place {
                        block: None,
                        at: None,
                        quote: Some(quote.to_owned()),
                    })
                }
            });
        });

    if let Some(strip) =
        view_board_chrome_strip(s, cx, doc_id, has_tour, narrow_col, clear_floating_toc)
    {
        article = article.child(strip);
    }

    if blocks.is_empty() {
        let is_loading = channel
            .map(|c| matches!(c.conn, DocConnectionState::Idle | DocConnectionState::Opening))
            .unwrap_or(true);
        let empty = col()
            .w_full()
            .py(64.0)
            .gap(8.0)
            .items_center()
            .child(icons::book_open(24.0, t.fg_tertiary))
            .child(
                text(if is_loading {
                    "Loading board…"
                } else {
                    "This board is empty"
                })
                .font(prose_font(18.0, 24.0, 500.0, serif))
                .color(t.fg_secondary),
            )
            .child(
                text(if is_loading {
                    "Syncing document stream from theuth."
                } else {
                    "Ask theuth to draw a board, or switch to Edit to write."
                })
                .font(mono(12.0, 17.0, 400.0))
                .color(t.fg_tertiary),
            );
        article = article.child(place_block(empty, false, narrow_col));
    } else {
        let partitioned = sections_of(&blocks);
        if !partitioned.lead.is_empty() {
            article = article.child(view_blocks_slice(
                s,
                cx,
                doc_id,
                &partitioned.lead,
                serif,
                narrow_col,
                true,
            ));
        }

        for section in &partitioned.sections {
            let collapsed = ui
                .map(|u| u.collapsed.contains(&section.id))
                .unwrap_or(false);
            if collapsed {
                let sec_el = view_section(
                    s,
                    cx,
                    doc_id,
                    section,
                    true,
                    serif,
                    narrow_col,
                    |_s, _cx, _b| el().w(0.0).h(0.0),
                );
                article = article.child(place_block(sec_el, false, narrow_col));
            } else {
                // Render the section header at prose measure and each body block with its own
                // prose vs wide breakout measure so Diagrams/Excerpts break out to 1040px!
                let header_only = view_section(
                    s,
                    cx,
                    doc_id,
                    section,
                    false,
                    serif,
                    narrow_col,
                    |_s, _cx, _b| el().w(0.0).h(0.0),
                );
                article = article
                    .child(place_block(header_only, false, narrow_col))
                    .child(view_blocks_slice(
                        s,
                        cx,
                        doc_id,
                        &section.body,
                        serif,
                        narrow_col,
                        true,
                    ));
            }
        }
    }

    let scroll_stage = col()
        .key(format!("board-scroll-{doc_id}"))
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .scroll(ScrollSpec::default())
        .child(article);

    // Combine left TOC rail (when wide) with scrollable editorial column.
    let mut reader_area = row().grow(1.0).min_w(0.0).h_full();
    if rail_toc {
        let toc_rail = col()
            .w(TOC_WIDTH + 24.0)
            .h_full()
            .shrink_by(0.0)
            .pt(28.0)
            .pl(16.0)
            .pr(8.0)
            .child(toc::view_toc_panel(
                s,
                cx,
                doc_id,
                &toc_entries,
                has_tour,
                false,
            ));
        reader_area = reader_area.child(toc_rail);
    }
    reader_area = reader_area.child(scroll_stage);

    // Wrap reader_area so floating overlays (floating TOC pill/card, DrawingBadge, AskFloat)
    // sit inside the reader stage without blocking scroll.
    let host_key = format!("board-reader-host-{doc_id}");
    let mut reader_host = el()
        .key(host_key.clone())
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .child(reader_area);

    if !rail_toc && (!toc_entries.is_empty() || has_tour) {
        reader_host = reader_host.child(
            el()
                .pin(Some(18.0), Some(18.0), None, None)
                .child(toc::view(s, cx, doc_id)),
        );
    }

    let active_drawing_sec = drawing_section_title(
        &blocks,
        ui.and_then(|u| u.reveal.last_fresh.as_deref()),
    );
    if let Some(badge) = view_drawing_badge(s, cx, doc_id, active_drawing_sec.as_deref()) {
        reader_host =
            reader_host.child(el().pin(None, Some(18.0), Some(24.0), None).child(badge));
    }

    if let Some(ask_float) = view_ask_float(s, cx, doc_id) {
        let positioned = if let Some((left, top)) = selection_anchor_in_host(cx, &host_key) {
            ask_float.absolute(left, top)
        } else {
            el().pin(None, None, Some(28.0), Some(24.0)).child(ask_float)
        };
        reader_host = reader_host.child(positioned);
    }

    // Main split with optional SidePane (+ 10px draggable resizer on wide viewports).
    let main_layout = if side_open {
        let pane_el = side_pane::view(s, cx, doc_id);
        if narrow_pane {
            col()
                .w_full()
                .h_full()
                .child(reader_host)
                .child(pane_el)
        } else {
            let doc_drag = doc_id.to_owned();
            let resizer = el()
                .key(format!("board-pane-resizer-{doc_id}"))
                .w(10.0)
                .h_full()
                .shrink_by(0.0)
                .cursor(Cursor::ResizeColumn)
                .hover_fill(t.fg_accent.alpha(0.14))
                .center()
                .child(el().w(1.0).h_full().fill(t.border_subtle))
                .on_drag(move |s: &mut State, drag: &mut Drag, _tx| {
                    let ui = s.viewers.board.ui_mut(&doc_drag);
                    match drag.phase {
                        Phase::Down => {
                            drag.data = ui.side_pane_width;
                            ui.dragging_pane = true;
                        }
                        Phase::Move => {
                            ui.side_pane_width =
                                (drag.data - drag.dx).clamp(PANE_MIN, PANE_MAX);
                        }
                        Phase::Up => {
                            ui.dragging_pane = false;
                        }
                    }
                });
            row()
                .w_full()
                .h_full()
                .child(reader_host)
                .child(resizer)
                .child(pane_el)
        }
    } else {
        reader_host.w_full()
    };

    let mut root = el()
        .key(format!("board-reader-{doc_id}"))
        .w_full()
        .h_full()
        .fill(t.bg_page)
        .child(main_layout);

    if let Some(tour_overlay) = tour::view(s, cx, doc_id) {
        root = root.portal(crate::ui::OVERLAY_MODALS, tour_overlay);
    }
    if let Some(lb) = image_lightbox::view(s, cx) {
        root = root.portal(crate::ui::OVERLAY_MODALS, lb);
    }

    root
}

fn view_board_image(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    block_id: &str,
    url: &str,
    caption: &str,
    preview_width: Option<f32>,
) -> El {
    let _img_rev = s.ui.highlighted_index("editor-image-rev");
    let t = tok(cx);
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return el().w_full().h(0.0);
    }

    let max_w = preview_width.unwrap_or(640.0).clamp(180.0, 960.0);
    let load_state = note_images::get_image_state(doc_id, trimmed);

    let media = match load_state {
        None => {
            let d_load = doc_id.to_owned();
            let u_load = trimmed.to_owned();
            row()
                .key(format!("board-img-pending-{doc_id}-{block_id}"))
                .w_full()
                .max_w(max_w)
                .h(180.0)
                .radius(8.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .items_center()
                .justify_center()
                .gap(8.0)
                .cursor(Cursor::Pointer)
                .child(icons::image(18.0, t.fg_tertiary))
                .child(
                    text("Load image")
                        .font(mono(12.0, 16.0, 500.0))
                        .color(t.fg_secondary),
                )
                .on_press(move |s2: &mut State, tx: &mut Tx| {
                    note_images::ensure_image(s2, &d_load, &u_load);
                    tx.instant();
                })
        }
        Some(note_images::ImageLoadState::Loading) => row()
            .key(format!("board-img-loading-{doc_id}-{block_id}"))
            .w_full()
            .max_w(max_w)
            .h(200.0)
            .radius(8.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .items_center()
            .justify_center()
            .gap(8.0)
            .child(icons::loader_2(16.0, t.fg_tertiary))
            .child(
                text("Loading image…")
                    .font(mono(12.0, 16.0, 400.0))
                    .color(t.fg_tertiary),
            ),
        Some(note_images::ImageLoadState::Error(err)) => {
            let d_retry = doc_id.to_owned();
            let u_retry = trimmed.to_owned();
            row()
                .key(format!("board-img-err-{doc_id}-{block_id}"))
                .w_full()
                .max_w(max_w)
                .padding(12.0)
                .radius(8.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_default)
                .items_center()
                .justify_between()
                .gap(10.0)
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .grow(1.0)
                        .min_w(0.0)
                        .child(icons::image(16.0, t.status_danger_fg))
                        .child(
                            text(err)
                                .font(mono(12.0, 16.0, 400.0))
                                .color(t.fg_secondary)
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0),
                        ),
                )
                .child(
                    el()
                        .key(format!("board-img-retry-{doc_id}-{block_id}"))
                        .px(10.0)
                        .py(4.0)
                        .radius(6.0)
                        .fill(t.bg_layer_2)
                        .border(1.0, t.border_subtle)
                        .cursor(Cursor::Pointer)
                        .child(
                            text("Retry")
                                .font(mono(11.0, 15.0, 500.0))
                                .color(t.fg_primary),
                        )
                        .on_press(move |s2: &mut State, tx: &mut Tx| {
                            note_images::retry_image(s2, &d_retry, &u_retry);
                            tx.instant();
                        }),
                )
        }
        Some(note_images::ImageLoadState::Ready {
            pixels,
            natural_w,
            natural_h,
            ..
        }) => {
            let aspect = if natural_w > 0 && natural_h > 0 {
                natural_h as f32 / natural_w as f32
            } else {
                0.62
            };
            let display_w = if natural_w > 0 {
                (natural_w as f32).min(max_w)
            } else {
                max_w
            };
            let display_h = (display_w * aspect).clamp(96.0, 560.0);
            let d_lb = doc_id.to_owned();
            let u_lb = trimmed.to_owned();
            let cap_lb = caption.to_owned();

            el()
                .key(format!("board-img-px-{doc_id}-{block_id}"))
                .w_full()
                .max_w(display_w)
                .h(display_h)
                .radius(8.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .pixels_fit(&pixels, SurfaceFit::Fit)
                .cursor(Cursor::Pointer)
                .on_press(move |s2: &mut State, tx: &mut Tx| {
                    image_lightbox::open_single(s2, u_lb.clone(), cap_lb.clone(), Some(&d_lb), tx);
                })
        }
    };

    let mut frame = col()
        .key(format!("board-img-{doc_id}-{block_id}"))
        .w_full()
        .min_w(0.0)
        .my(14.0)
        .items_center()
        .gap(6.0)
        .child(media);

    if !caption.trim().is_empty() {
        frame = frame.child(
            text(caption.trim().to_owned())
                .font(mono(12.0, 17.0, 400.0))
                .color(t.fg_tertiary)
                .wrap()
                .w_full()
                .max_w(max_w),
        );
    }

    frame
}

fn view_board_file(
    cx: &Cx<State>,
    doc_id: &str,
    block_id: &str,
    url: &str,
    name: &str,
    caption: &str,
    size: Option<u64>,
) -> El {
    let t = tok(cx);
    let label = if !name.trim().is_empty() {
        name.trim().to_owned()
    } else {
        url.rsplit('/').next().unwrap_or(url).to_owned()
    };
    let meta = match (size, caption.trim()) {
        (Some(bytes), "") => format_file_size(bytes),
        (Some(bytes), cap) => format!("{} · {cap}", format_file_size(bytes)),
        (None, "") => String::new(),
        (None, cap) => cap.to_owned(),
    };
    let mut info = col().grow(1.0).min_w(0.0).gap(2.0).child(
        text(label)
            .font(mono(12.5, 17.0, 500.0))
            .color(t.fg_primary)
            .truncate()
            .w_full(),
    );
    if !meta.is_empty() {
        info = info.child(
            text(meta)
                .font(mono(11.0, 15.0, 400.0))
                .color(t.fg_tertiary)
                .truncate()
                .w_full(),
        );
    }
    row()
        .key(format!("board-file-{doc_id}-{block_id}"))
        .w_full()
        .my(8.0)
        .px(12.0)
        .py(9.0)
        .radius(8.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .items_center()
        .gap(10.0)
        .child(icons::file_text(16.0, t.fg_secondary))
        .child(info)
}

fn format_file_size(bytes: u64) -> String {
    if bytes < 1_000 {
        format!("{bytes} B")
    } else if bytes < 1_000_000 {
        format!("{:.1} kB", bytes as f64 / 1_000.0)
    } else if bytes < 1_000_000_000 {
        format!("{:.1} MB", bytes as f64 / 1_000_000.0)
    } else {
        format!("{:.1} GB", bytes as f64 / 1_000_000_000.0)
    }
}
