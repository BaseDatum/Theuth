//! Board Table of Contents rail and floating card (`Toc.tsx`, Design 71 M8).
//!
//! Renders a 248 px always-open left rail when the window is wide enough
//! (`>= 1360 px`, or `>= 1940 px` when the SidePane is pinned), and falls back to
//! a compact 32×32 floating toggle pill expanding into a 248 px card on narrower
//! viewports. Includes the `"Tour"` launcher button (`T`) when the board has
//! tourable diagram stops.
//!
//! Owned by lane `viewer-board`.

use rune::{col, el, row, text, Cursor, Cx, El, ScrollSpec, TextStyle, Tx};

use crate::app::State;
use crate::icons;
use crate::theme::{font, tok};

use super::blocks::memoized_blocks;
use super::sections::{toc_of, TocEntry};
use super::units::board_stops;

/// Width of the TOC rail and expanded floating card (`248px` in `board.css`).
pub const TOC_WIDTH: f32 = 248.0;

/// Compute the active heading index from viewport-relative heading tops (`activeHeading` in `Toc.tsx`).
///
/// Picks the last heading whose top edge has crossed 28% down the viewport, or `-1` if none.
pub fn active_heading(tops: &[f32], viewport_height: f32) -> isize {
    let line = viewport_height * 0.28;
    let mut hit: isize = -1;
    for (i, &top) in tops.iter().enumerate() {
        if top <= line {
            hit = i as isize;
        }
    }
    hit
}

/// Whether the TOC should render as a persistent left rail rather than a floating toggle card
/// (`useRail` breakpoints in `Toc.tsx` / `board.css`: 1360 px unpinned, 1940 px pinned).
pub fn use_rail(window_width: f32, pinned: bool) -> bool {
    window_width >= 1360.0 && (!pinned || window_width >= 1940.0)
}

/// Render the TOC contents list (shared between rail mode and expanded floating card).
pub fn view_toc_panel(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    entries: &[TocEntry],
    has_tour: bool,
    floating: bool,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let marker_tint = t.fg_accent.alpha(if dark { 0.14 } else { 0.08 });
    let active_id = s
        .viewers
        .board
        .by_doc
        .get(doc_id)
        .and_then(|u| u.active_section.as_deref())
        .or_else(|| entries.first().map(|e| e.id.as_str()));

    let mut header = row()
        .w_full()
        .items_center()
        .justify_between()
        .px(8.0)
        .pb(6.0)
        .child(
            text("CONTENTS")
                .font(TextStyle::new(10.5, 500.0).lh(14.0).tracking(0.75).mono())
                .color(t.fg_tertiary),
        );

    let mut actions = row().items_center().gap(4.0);

    if has_tour {
        let doc_tour = doc_id.to_owned();
        actions = actions.child(
            row()
                .key(format!("board-toc-tour-{doc_id}"))
                .items_center()
                .gap(4.0)
                .px(7.0)
                .py(2.5)
                .radius(5.0)
                .border(1.0, t.border_subtle)
                .fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_3)
                .help("Tour this board (T)")
                .label("Tour this board")
                .child(icons::route(11.5, t.fg_secondary))
                .child(
                    text("Tour")
                        .font(TextStyle::new(11.0, 500.0).lh(14.0).mono())
                        .color(t.fg_secondary),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    super::tour::open_board_tour(s, &doc_tour, tx);
                }),
        );
    }

    if floating {
        let doc_close = doc_id.to_owned();
        actions = actions.child(
            el()
                .key(format!("board-toc-close-{doc_id}"))
                .size(22.0, 22.0)
                .radius(5.0)
                .center()
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2)
                .help("Close contents (Esc)")
                .label("Close table of contents")
                .child(icons::x(13.0, t.fg_tertiary))
                .on_press(move |s: &mut State| {
                    s.viewers.board.ui_mut(&doc_close).toc_card_open = false;
                }),
        );
    }

    header = header.child(actions);

    let mut list = col()
        .w_full()
        .gap(1.0)
        .scroll(ScrollSpec::default())
        .max_h(580.0);
    for entry in entries {
        let is_active = active_id == Some(entry.id.as_str());
        let pad_left = match entry.level {
            1 => 8.0,
            2 => 8.0,
            _ => 20.0,
        };
        let weight = if is_active {
            500.0
        } else if entry.level == 1 {
            600.0
        } else {
            400.0
        };
        let font_size = if entry.level >= 3 { 11.5 } else { 12.5 };

        let doc_click = doc_id.to_owned();
        let target_id = entry.id.clone();
        let sec_id = entry.section_id.clone();
        let close_card = floating;

        let mut item = row()
            .key(format!("board-toc-item-{doc_id}-{}", entry.id))
            .w_full()
            .items_center()
            .pl(pad_left)
            .pr(8.0)
            .py(5.0)
            .radius(6.0)
            .cursor(Cursor::Pointer)
            .hover_fill(if is_active {
                marker_tint
            } else {
                t.bg_layer_2
            })
            .child(
                text(entry.title.clone())
                    .font(TextStyle::new(font_size, weight).lh(17.0).family(font::SANS))
                    .color(if is_active {
                        t.fg_accent
                    } else if entry.level == 1 {
                        t.fg_primary
                    } else {
                        t.fg_secondary
                    })
                    .max_lines(2)
                    .grow(1.0)
                    .min_w(0.0),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                let ui = s.viewers.board.ui_mut(&doc_click);
                if let Some(ref sid) = sec_id {
                    ui.collapsed.remove(sid);
                }
                ui.active_section = Some(target_id.clone());
                if close_card {
                    ui.toc_card_open = false;
                }
                tx.scroll_key_to(format!("board-block-{target_id}"), 40.0);
            });

        if is_active {
            item = item.fill(marker_tint);
        }

        list = list.child(item);
    }

    let mut panel = col()
        .key(format!("board-toc-panel-{doc_id}"))
        .w(TOC_WIDTH)
        .max_h(640.0)
        .padding(8.0)
        .gap(2.0)
        .child(header)
        .child(list);

    if floating {
        panel = panel
            .radius(10.0)
            .fill(t.bg_elevated)
            .border(1.0, t.border_default)
            .shadow(6.0, 20.0, t.fg_primary.alpha(0.14));
    }

    panel
}

/// Render the compact 32×32 floating TOC toggle button (narrow/pinned viewports).
pub fn view_toc_pill(cx: &mut Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    let doc_open = doc_id.to_owned();
    el()
        .key(format!("board-toc-pill-{doc_id}"))
        .size(32.0, 32.0)
        .radius(8.0)
        .center()
        .fill(t.bg_elevated)
        .border(1.0, t.border_default)
        .shadow(3.0, 10.0, t.fg_primary.alpha(0.10))
        .cursor(Cursor::Pointer)
        .hover_fill(t.bg_layer_2)
        .help("Table of contents")
        .label("Open table of contents")
        .child(icons::list(15.0, t.fg_secondary))
        .on_press(move |s: &mut State| {
            let ui = s.viewers.board.ui_mut(&doc_open);
            ui.toc_card_open = !ui.toc_card_open;
            ui.toc_open = true;
        })
}

/// Frozen public seam: render the TOC for `doc_id` based on its live Yjs blocks.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    let blocks = s
        .doc_sync
        .channels
        .get(doc_id)
        .map(|ch| memoized_blocks(doc_id, &ch.doc, ch.revision))
        .unwrap_or_default();
    let entries = toc_of(&blocks);
    let has_tour = !board_stops(&blocks).is_empty();

    if entries.is_empty() && !has_tour {
        return el().w(0.0).h(0.0);
    }

    let (win_w, _) = cx.window_size();
    let ui = s.viewers.board.by_doc.get(doc_id);
    let pinned = ui.map(|u| u.is_side_pane_open()).unwrap_or(false);
    let rail = use_rail(win_w, pinned);
    let toc_open = ui.map(|u| u.toc_open).unwrap_or(true);

    if rail {
        if !toc_open {
            return el().w(0.0).h(0.0);
        }
        return view_toc_panel(s, cx, doc_id, &entries, has_tour, false);
    }

    let card_open = ui.map(|u| u.toc_card_open).unwrap_or(false);
    if card_open {
        view_toc_panel(s, cx, doc_id, &entries, has_tour, true)
    } else {
        view_toc_pill(cx, doc_id)
    }
}
