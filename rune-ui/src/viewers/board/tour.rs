//! Board diagram frames and fullscreen guided Tour mode (`Tour.tsx`, Design 71 M3, M4, M11).
//!
//! Renders wide addressable diagrams (`BoardDiagram`) with interactive unit chips and
//! `"Tour · N stops"` launchers, plus the fullscreen split-pane Tour modal
//! (`[stage | 10 px draggable resizer | numbered stop feed]`) with keyboard stepping
//! (`j`/`k`, `←`/`→`/`↑`/`↓`, `Home`/`End`, `Escape`).
//!
//! Owned by lane `viewer-board`.

use rune::{
    col, el, row, text, Cursor, Cx, Drag, El, Key, KeyEvent, Phase, ScrollSpec, TextStyle, Tx,
};

use crate::app::State;
use crate::icons;
use crate::session::surface::diagrams::render_diagram;
use crate::theme::{font, tok};

use super::anchors::{
    active_of, format_anchor, overlaps, Anchor, ElementKind, RegisteredAnchor, TourStop,
};
use super::ask::{ask_board, BoardAt, Place};
use super::blocks::{
    classify_code, excerpts_of, memoized_blocks, plain_text, BlockKind, CodeKind, Diagram,
    DocBlock, ExcerptProps,
};
use super::live::{ensure_locate, excerpt_key, to_locate};
use super::side_pane::{view_anchor_body, view_board_excerpt};
use super::units::{board_stops, diagram_stops, highlight_of, unit_by, units_of};

pub const TOUR_PANE_MIN: f32 = 360.0;
pub const TOUR_PANE_MAX: f32 = 760.0;
pub const TOUR_PANE_DEFAULT: f32 = 594.0;
pub const TOUR_STAGE_MIN: f32 = 480.0;

#[inline]
fn mono(size: f32, lh: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(lh).mono()
}

#[inline]
fn tnum(style: TextStyle) -> TextStyle {
    style.features("'tnum' 1")
}

/// Compute the active tour stop index from viewport-relative stop card tops (`activeStop` in `Tour.tsx`).
pub fn active_stop_for_scroll(tops: &[f32], viewport_h: f32) -> usize {
    if tops.is_empty() {
        return 0;
    }
    let line = viewport_h * 0.30;
    let mut hit = 0usize;
    for (i, &top) in tops.iter().enumerate() {
        if top <= line {
            hit = i;
        }
    }
    hit
}

/// Resolve a keyboard navigation event inside Tour mode to the target stop index (`tourKey` in `Tour.tsx`).
pub fn tour_key_index(k: &KeyEvent, current: usize, count: usize) -> Option<usize> {
    if count == 0 || !k.mods.is_empty() {
        return None;
    }
    match &k.key {
        Key::Down | Key::Right => Some((current + 1).min(count - 1)),
        Key::Up | Key::Left => Some(current.saturating_sub(1)),
        Key::Home => Some(0),
        Key::End => Some(count - 1),
        Key::Text(s) if s == "j" => Some((current + 1).min(count - 1)),
        Key::Text(s) if s == "k" => Some(current.saturating_sub(1)),
        _ => None,
    }
}

/// Open a board-wide tour across every anchored element in `doc_id`.
pub fn open_board_tour(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let blocks = s
        .doc_sync
        .channels
        .get(doc_id)
        .map(|ch| memoized_blocks(doc_id, &ch.doc, ch.revision))
        .unwrap_or_default();
    let stops = board_stops(&blocks);
    if stops.is_empty() {
        return;
    }
    prefetch_stop_anchor(s, doc_id, &stops[0]);
    let ui = s.viewers.board.ui_mut(doc_id);
    ui.anchors
        .open_tour(stops, 0, format!("board-toc-tour-{doc_id}"), None);
    ui.tour_step = Some(0);
    ui.toc_card_open = false;
    tx.scroll_key_to(format!("board-tour-stop-{doc_id}-0"), 16.0);
}

/// Open a single-diagram tour for `block_id`.
pub fn open_diagram_tour(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    diagram: &Diagram,
    tx: &mut Tx,
) {
    let stops = diagram_stops(diagram, block_id);
    if stops.is_empty() {
        return;
    }
    prefetch_stop_anchor(s, doc_id, &stops[0]);
    let ui = s.viewers.board.ui_mut(doc_id);
    ui.anchors.open_tour(
        stops,
        0,
        format!("board-diag-tour-btn-{block_id}"),
        Some(block_id.to_owned()),
    );
    ui.tour_step = Some(0);
    ui.toc_card_open = false;
    tx.scroll_key_to(format!("board-tour-stop-{doc_id}-0"), 16.0);
}

/// Jump to stop `index` in an active tour, prefetching its live anchor and scrolling the stop feed.
pub fn go_tour_stop(s: &mut State, doc_id: &str, index: usize, tx: &mut Tx) {
    let stop = {
        let ui = s.viewers.board.ui_mut(doc_id);
        let clamped = ui.anchors.step_tour(index).unwrap_or(index);
        ui.tour_step = Some(clamped);
        ui.anchors
            .tour
            .as_ref()
            .and_then(|t| t.stops.get(clamped).cloned())
    };
    if let Some(st) = stop {
        prefetch_stop_anchor(s, doc_id, &st);
    }
    tx.scroll_key_to(format!("board-tour-stop-{doc_id}-{index}"), 16.0);
}

/// Close the active tour for `doc_id`.
pub fn close_tour(s: &mut State, doc_id: &str) {
    let ui = s.viewers.board.ui_mut(doc_id);
    ui.anchors.close_tour();
    ui.tour_step = None;
}

fn prefetch_stop_anchor(s: &mut State, doc_id: &str, stop: &TourStop) {
    if let Some(ref anchor) = stop.anchor {
        if let Some(req) = to_locate(anchor) {
            ensure_locate(s, doc_id, format_anchor(anchor), req);
        }
    }
}

/// Render a board diagram (`render_diagram` + interactive addressable unit chips).
pub fn view_diagram(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    block_id: &str,
    diagram: &Diagram,
    active_unit_id: Option<&str>,
    active_anchor_override: Option<&Anchor>,
    in_tour: bool,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let kind_name = diagram.kind.surface_kind();
    let units = units_of(diagram);

    let ui = s.viewers.board.by_doc.get(doc_id);
    let active_anchor = active_anchor_override.cloned().or_else(|| {
        ui.and_then(|u| active_of(&u.anchors).cloned())
            .or_else(|| ui.and_then(|u| u.effective_pinned().map(|p| p.anchor)))
    });

    let mut hl_ids = highlight_of(&units, active_anchor.as_ref());
    if let Some(uid) = active_unit_id {
        if !hl_ids.iter().any(|x| x == uid) {
            hl_ids.push(uid.to_owned());
        }
    }

    let mut props = diagram.props.clone();
    if !hl_ids.is_empty() {
        if let Some(obj) = props.as_object_mut() {
            obj.insert("highlightNodes".to_owned(), serde_json::json!(hl_ids));
        }
    }

    let key = if in_tour {
        format!("board-tour-diag-{doc_id}-{block_id}")
    } else {
        format!("board-diag-{doc_id}-{block_id}")
    };

    let diagram_el = render_diagram(s, cx, kind_name, &props, &key, "").min_w(0.0);

    let addressable: Vec<_> = if in_tour {
        units
    } else {
        units.into_iter().filter(|u| u.anchor.is_some()).collect()
    };

    if addressable.is_empty() {
        return diagram_el;
    }

    let block_risen = !in_tour && ui.is_some_and(|u| u.reveal.risen.contains(block_id));
    let mut chips = row().w_full().wrap().gap(6.0).pt(8.0);
    for (idx, unit) in addressable.into_iter().enumerate() {
        let is_active = active_unit_id == Some(unit.id.as_str())
            || unit
                .anchor
                .as_ref()
                .zip(active_anchor.as_ref())
                .map(|(u_a, act)| overlaps(u_a, act))
                .unwrap_or(false);

        let bg = if is_active {
            t.fg_accent.alpha(if dark { 0.22 } else { 0.14 })
        } else {
            t.bg_layer_2
        };
        let border = if is_active {
            t.fg_accent
        } else {
            t.border_subtle
        };
        let fg = if is_active {
            t.fg_accent
        } else {
            t.fg_secondary
        };

        let doc_click = doc_id.to_owned();
        let blk_click = block_id.to_owned();
        let uid_click = unit.id.clone();
        let label_click = unit.label.clone();
        let anchor_click = unit.anchor.clone();

        let tip = match unit.anchor.as_ref() {
            Some(a) => format!("{} — {}", unit.label, format_anchor(a)),
            None => unit.label.clone(),
        };

        let mut chip = row()
            .key(format!("board-unit-{block_id}-{}-{idx}", unit.id))
            .items_center()
            .gap(5.0)
            .px(8.0)
            .py(3.5)
            .radius(6.0)
            .fill(bg)
            .border(1.0, border)
            .cursor(Cursor::Pointer)
            .hover_fill(t.fg_accent.alpha(if dark { 0.16 } else { 0.10 }))
            .help(tip)
            .child(
                text(unit.label)
                    .font(mono(11.0, 15.0, if is_active { 600.0 } else { 400.0 }))
                    .color(fg),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if in_tour {
                    let target_idx = s
                        .viewers
                        .board
                        .by_doc
                        .get(&doc_click)
                        .and_then(|u| u.anchors.tour.as_ref())
                        .and_then(|tour| {
                            tour.stops.iter().position(|st| {
                                st.stage.as_ref().is_some_and(|stg| {
                                    stg.block_id == blk_click
                                        && stg.unit.as_deref() == Some(uid_click.as_str())
                                })
                            })
                        });
                    if let Some(i) = target_idx {
                        go_tour_stop(s, &doc_click, i, tx);
                        return;
                    }
                }
                if let Some(ref anchor) = anchor_click {
                    let formatted = format_anchor(anchor);
                    if let Some(req) = to_locate(anchor) {
                        ensure_locate(s, &doc_click, formatted.clone(), req);
                    }
                    let by = unit_by(&blk_click, &uid_click);
                    let ui = s.viewers.board.ui_mut(&doc_click);
                    ui.anchors.register(
                        by.clone(),
                        RegisteredAnchor {
                            anchor: anchor.clone(),
                            kind: ElementKind::Unit,
                            block_id: blk_click.clone(),
                        },
                    );
                    ui.anchors.pin(anchor.clone(), by, Some(label_click.clone()));
                    ui.side_pane_open = true;
                    ui.active_anchor = Some(formatted);
                }
            });

        if block_risen {
            chip = chip.sequence(super::reveal::unit_sequence(idx));
        }

        chips = chips.child(chip);
    }

    col().w_full().child(diagram_el).child(chips)
}

/// Render a wide board diagram block with its top-right `"Tour · N stops"` button (`BoardDiagram`).
pub fn view_board_diagram(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    block_id: &str,
    diagram: &Diagram,
) -> El {
    let t = tok(cx);
    let stops = diagram_stops(diagram, block_id);
    let stop_count = stops.len();

    let mut frame = col()
        .key(format!("board-diagram-frame-{block_id}"))
        .w_full()
        .gap(6.0);

    if stop_count > 0 {
        let doc_tour = doc_id.to_owned();
        let blk_tour = block_id.to_owned();
        let diag_tour = diagram.clone();
        let stops_label = if stop_count == 1 {
            "Tour · 1 stop".to_owned()
        } else {
            format!("Tour · {stop_count} stops")
        };

        let bar = row()
            .w_full()
            .items_center()
            .justify_end()
            .child(
                row()
                    .key(format!("board-diag-tour-btn-{block_id}"))
                    .items_center()
                    .gap(5.0)
                    .px(9.0)
                    .py(4.0)
                    .radius(6.0)
                    .fill(t.bg_layer_2)
                    .border(1.0, t.border_subtle)
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.bg_layer_3)
                    .help("Step through this diagram's grounded code")
                    .child(icons::route(12.0, t.fg_secondary))
                    .child(
                        text(stops_label)
                            .font(mono(11.0, 14.0, 500.0))
                            .color(t.fg_secondary),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        open_diagram_tour(s, &doc_tour, &blk_tour, &diag_tour, tx);
                    }),
            );
        frame = frame.child(bar);
    }

    frame.child(view_diagram(s, cx, doc_id, block_id, diagram, None, None, false))
}

enum StageBlock {
    Diagram(Diagram),
    Excerpt(ExcerptProps),
}

fn find_stage_block(blocks: &[DocBlock], block_id: &str) -> Option<StageBlock> {
    for b in blocks {
        if b.id == block_id {
            if let BlockKind::CodeBlock { language, content } = &b.kind {
                match classify_code(language, &plain_text(content)) {
                    CodeKind::Diagram(d) => return Some(StageBlock::Diagram(d)),
                    CodeKind::Excerpt(e) => return Some(StageBlock::Excerpt(e)),
                    _ => {}
                }
            }
        }
        if let Some(found) = find_stage_block(&b.children, block_id) {
            return Some(found);
        }
    }
    None
}

/// Frozen public seam: render the fullscreen Tour modal overlay when a Tour is active for `doc_id`.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let blocks = s
        .doc_sync
        .channels
        .get(doc_id)
        .map(|ch| memoized_blocks(doc_id, &ch.doc, ch.revision))
        .unwrap_or_default();

    let ui = s.viewers.board.by_doc.get(doc_id)?;
    let session = ui.effective_tour(&blocks)?;
    if session.stops.is_empty() {
        return None;
    }

    let t = tok(cx);
    let dark = cx.system_dark();
    let (win_w, win_h) = cx.window_size();
    let narrow = win_w <= 1080.0;

    let idx = session.index.min(session.stops.len() - 1);
    let total = session.stops.len();
    let active_stop = &session.stops[idx];
    let excerpts = excerpts_of(&blocks);

    let pane_w = ui.tour_pane_width.clamp(TOUR_PANE_MIN, TOUR_PANE_MAX);

    let stage_block_id = active_stop
        .stage
        .as_ref()
        .map(|stg| stg.block_id.as_str())
        .or(session.block_id.as_deref());
    let stage_unit_id = active_stop.stage.as_ref().and_then(|stg| stg.unit.as_deref());
    let stage_target = stage_block_id.and_then(|bid| find_stage_block(&blocks, bid));

    let stage_title = match &stage_target {
        Some(StageBlock::Diagram(d)) => d
            .props
            .get("title")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if session.block_id.is_some() {
                    "Diagram Tour".to_owned()
                } else {
                    "Board Tour".to_owned()
                }
            }),
        Some(StageBlock::Excerpt(e)) => e.path.clone(),
        None => "Board Tour".to_owned(),
    };

    let stage_header = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(12.0)
        .px(20.0)
        .py(12.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            row()
                .items_center()
                .gap(8.0)
                .grow(1.0)
                .min_w(0.0)
                .child(icons::route(14.0, t.fg_accent))
                .child(
                    text(stage_title)
                        .font(TextStyle::new(13.5, 600.0).lh(18.0).family(font::SANS))
                        .color(t.fg_primary)
                        .truncate(),
                )
                .child(text("·").font(mono(12.0, 16.0, 400.0)).color(t.fg_tertiary))
                .child(
                    text(active_stop.label.clone())
                        .font(TextStyle::new(13.0, 400.0).lh(18.0).family(font::SANS))
                        .color(t.fg_secondary)
                        .truncate(),
                ),
        )
        .child(
            text("j/k or ←/→ to step · Esc to exit")
                .font(mono(11.0, 15.0, 400.0))
                .color(t.fg_tertiary)
                .shrink_by(0.0),
        );

    let stage_body = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(24.0)
        .scroll(ScrollSpec::default())
        .child(match (stage_block_id, stage_target) {
            (Some(bid), Some(StageBlock::Diagram(ref diag))) => view_diagram(
                s,
                cx,
                doc_id,
                bid,
                diag,
                stage_unit_id,
                active_stop.anchor.as_ref(),
                true,
            ),
            (Some(bid), Some(StageBlock::Excerpt(ref ex))) => {
                let lk = excerpt_key(ex);
                view_board_excerpt(
                    s,
                    cx,
                    doc_id,
                    bid,
                    ex,
                    &lk,
                    None,
                    true,
                    active_stop.anchor.as_ref(),
                )
            }
            _ => el().padding(24.0).child(
                text("No stage visual for this stop")
                    .font(mono(12.0, 16.0, 400.0))
                    .color(t.fg_tertiary),
            ),
        });

    let mut stage = col()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg_page)
        .child(stage_header)
        .child(stage_body);
    if !narrow {
        stage = stage.min_w(TOUR_STAGE_MIN).h_full();
    } else {
        stage = stage.w_full();
    }

    let doc_prev = doc_id.to_owned();
    let doc_next = doc_id.to_owned();
    let doc_close = doc_id.to_owned();
    let doc_ask = doc_id.to_owned();
    let ask_stop = active_stop.clone();
    let ask_idx = idx;

    let can_prev = idx > 0;
    let can_next = idx + 1 < total;

    let prev_btn = el()
        .key(format!("board-tour-prev-{doc_id}"))
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .border(1.0, t.border_subtle)
        .fill(t.bg_layer_2)
        .cursor(if can_prev {
            Cursor::Pointer
        } else {
            Cursor::Default
        })
        .hover_fill(if can_prev { t.bg_layer_3 } else { t.bg_layer_2 })
        .help("Previous stop (k / ←)")
        .label("Previous stop")
        .child(icons::chevron_left(
            14.0,
            if can_prev {
                t.fg_primary
            } else {
                t.fg_tertiary.alpha(0.45)
            },
        ))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if can_prev {
                go_tour_stop(s, &doc_prev, idx - 1, tx);
            }
        });

    let next_btn = el()
        .key(format!("board-tour-next-{doc_id}"))
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .border(1.0, t.border_subtle)
        .fill(t.bg_layer_2)
        .cursor(if can_next {
            Cursor::Pointer
        } else {
            Cursor::Default
        })
        .hover_fill(if can_next { t.bg_layer_3 } else { t.bg_layer_2 })
        .help("Next stop (j / →)")
        .label("Next stop")
        .child(icons::chevron_right(
            14.0,
            if can_next {
                t.fg_primary
            } else {
                t.fg_tertiary.alpha(0.45)
            },
        ))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if can_next {
                go_tour_stop(s, &doc_next, idx + 1, tx);
            }
        });

    let ask_btn = row()
        .key(format!("board-tour-ask-{doc_id}"))
        .items_center()
        .gap(5.0)
        .px(8.0)
        .py(4.0)
        .radius(6.0)
        .fill(t.bg_layer_2)
        .border(1.0, t.border_subtle)
        .cursor(Cursor::Pointer)
        .hover_fill(t.bg_layer_3)
        .help("Ask about this stop")
        .child(icons::message_square_quote(12.5, t.fg_secondary))
        .child(
            text("Ask")
                .font(mono(11.0, 14.0, 500.0))
                .color(t.fg_primary),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let quote = match ask_stop.anchor.as_ref() {
                Some(a) => format!("{} · {}", ask_stop.label, format_anchor(a)),
                None => ask_stop.label.clone(),
            };
            let blk = ask_stop.stage.as_ref().map(|stg| stg.block_id.clone());
            close_tour(s, &doc_ask);
            ask_board(
                s,
                &doc_ask,
                Place {
                    block: blk,
                    at: Some(BoardAt::Step {
                        n: (ask_idx + 1) as u32,
                    }),
                    quote: Some(quote),
                },
                tx,
            );
        });

    let close_btn = el()
        .key(format!("board-tour-close-{doc_id}"))
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .cursor(Cursor::Pointer)
        .hover_fill(t.bg_layer_2)
        .help("Exit tour (Esc)")
        .label("Exit tour")
        .child(icons::x(15.0, t.fg_secondary))
        .on_press(move |s: &mut State| {
            close_tour(s, &doc_close);
        });

    let pane_header = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .px(16.0)
        .py(10.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .fill(t.bg_page)
        .child(
            text(format!("Step {} of {total}", idx + 1))
                .font(tnum(mono(12.0, 16.0, 500.0)))
                .color(t.fg_primary),
        )
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(prev_btn)
                .child(next_btn)
                .child(ask_btn)
                .child(close_btn),
        );

    let mut feed = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(16.0)
        .gap(12.0)
        .scroll(ScrollSpec::default());

    for (i, stop) in session.stops.iter().enumerate() {
        let is_cur = i == idx;
        let doc_jump = doc_id.to_owned();

        let badge = el()
            .size(24.0, 24.0)
            .radius(9999.0)
            .shrink_by(0.0)
            .center()
            .fill(if is_cur { t.fg_accent } else { t.bg_layer_3 })
            .child(
                text(format!("{}", i + 1))
                    .font(tnum(mono(11.0, 14.0, 600.0)))
                    .color(if is_cur {
                        t.fg_inverse
                    } else {
                        t.fg_secondary
                    }),
            );

        let mut card_hdr = row()
            .w_full()
            .items_center()
            .gap(10.0)
            .cursor(Cursor::Pointer)
            .child(badge)
            .child(
                text(stop.label.clone())
                    .font(TextStyle::new(13.5, 600.0).lh(19.0).family(font::SANS))
                    .color(t.fg_primary)
                    .grow(1.0)
                    .min_w(0.0),
            );

        if let Some(ref anchor) = stop.anchor {
            card_hdr = card_hdr.child(
                text(format_anchor(anchor))
                    .font(mono(10.5, 14.0, 400.0))
                    .color(t.fg_tertiary)
                    .max_w(180.0)
                    .truncate_middle()
                    .shrink_by(0.0),
            );
        }

        let mut card = col()
            .key(format!("board-tour-stop-{doc_id}-{i}"))
            .w_full()
            .padding(14.0)
            .gap(10.0)
            .radius(10.0)
            .fill(if is_cur { t.bg_elevated } else { t.bg_layer_1 })
            .border(
                if is_cur { 1.5 } else { 1.0 },
                if is_cur {
                    t.fg_accent
                } else {
                    t.border_subtle
                },
            )
            .child(card_hdr.on_press(move |s: &mut State, tx: &mut Tx| {
                go_tour_stop(s, &doc_jump, i, tx);
            }));

        if is_cur {
            card = card.shadow(4.0, 14.0, t.fg_accent.alpha(if dark { 0.18 } else { 0.10 }));
        }

        if let Some(ref detail) = stop.detail {
            if !detail.trim().is_empty() {
                card = card.child(
                    text(detail.clone())
                        .font(TextStyle::new(12.5, 400.0).lh(18.0).family(font::SANS))
                        .color(t.fg_secondary),
                );
            }
        }

        if let Some(ref anchor) = stop.anchor {
            card = card.child(view_anchor_body(
                s,
                cx,
                doc_id,
                anchor,
                &blocks,
                &excerpts,
                &format!("tour-{i}"),
            ));
        }

        feed = feed.child(card);
    }

    let mut pane = col().fill(t.bg_page).child(pane_header).child(feed);

    let layout = if narrow {
        let pane_h = (win_h * 0.48).clamp(260.0, 460.0);
        pane = pane
            .w_full()
            .h(pane_h)
            .shrink_by(0.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_default);
        col().w_full().h_full().child(stage).child(pane)
    } else {
        let doc_drag = doc_id.to_owned();
        let resizer = el()
            .key(format!("board-tour-resizer-{doc_id}"))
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
                        drag.data = ui.tour_pane_width;
                        ui.dragging_tour_pane = true;
                    }
                    Phase::Move => {
                        ui.tour_pane_width =
                            (drag.data - drag.dx).clamp(TOUR_PANE_MIN, TOUR_PANE_MAX);
                    }
                    Phase::Up => {
                        ui.dragging_tour_pane = false;
                    }
                }
            });

        pane = pane.w(pane_w).h_full().shrink_by(0.0);
        row()
            .w_full()
            .h_full()
            .child(stage)
            .child(resizer)
            .child(pane)
    };

    let doc_modal = doc_id.to_owned();
    Some(
        el()
            .key(format!("board-tour-overlay-{doc_id}"))
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(t.bg_page)
            .modal_tx(false, move |s: &mut State, _tx| {
                close_tour(s, &doc_modal);
            })
            .child(layout),
    )
}
