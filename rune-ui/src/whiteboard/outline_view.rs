//! Outline side drawer & markdown outline serializer for Whiteboard.
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/OutlineView.tsx` and
//! `crates/desktop/ui/src/components/whiteboard/outline-layout.ts`.

#![allow(dead_code)]

use std::collections::BTreeMap;

use rune::{Color, Cursor, Cx, Drag, El, Phase, ScrollSpec, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::status::NoticeKind;
use crate::theme::{radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};

use super::model::{Board, Card, CardKind, Frame};
use super::whiteboard_view::{
    board_chrome, focus_box, frame_colour_swatch, notify, resolved_board_title, swallow_pointer,
    wb_glass, with_board_chrome_mut,
};

const MIN_OUTLINE_W: f32 = 180.0;
const MAX_OUTLINE_W: f32 = 960.0;
const DEFAULT_OUTLINE_W: f32 = 300.0;

/// Human-readable kind badge label for a `CardKind`.
pub fn kind_label(kind: &CardKind) -> &'static str {
    match kind {
        CardKind::Sticky => "Sticky",
        CardKind::Page { .. } => "Page",
        CardKind::Diagram { .. } => "Diagram",
        CardKind::Excerpt { .. } => "Excerpt",
        CardKind::Diff { .. } => "Diff",
        CardKind::Note { .. } => "Note",
        CardKind::Terminal { .. } => "Terminal",
        CardKind::Web { .. } => "Web",
        CardKind::Image { .. } => "Image",
        CardKind::Session { .. } => "Session",
        CardKind::View { .. } => "View",
        CardKind::Task { .. } => "Task",
        CardKind::Deck { .. } => "Deck",
        CardKind::Model { .. } => "Model",
    }
}

fn card_display_title(card: &Card) -> String {
    let t = card.title.trim();
    if !t.is_empty() {
        return t.to_string();
    }
    let first_line = card
        .body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if !first_line.is_empty() {
        let mut s: String = first_line.chars().take(48).collect();
        if first_line.chars().count() > 48 {
            s.push('…');
        }
        return s;
    }
    match &card.kind {
        CardKind::Web { url, .. } if !url.trim().is_empty() => url.clone(),
        CardKind::View { path, .. } if !path.trim().is_empty() => path.clone(),
        CardKind::Excerpt { path, .. } if !path.trim().is_empty() => path.clone(),
        CardKind::Diff { path: Some(p), .. } if !p.trim().is_empty() => p.clone(),
        CardKind::Model { path: Some(p), .. } if !p.trim().is_empty() => p.clone(),
        CardKind::Image { caption, .. } if !caption.trim().is_empty() => caption.clone(),
        _ => format!("Untitled {}", kind_label(&card.kind).to_lowercase()),
    }
}

/// Group cards into spatial reading-order rows (matching `outline-layout.ts`).
fn group_into_rows<'a>(mut cards: Vec<&'a Card>) -> Vec<Vec<&'a Card>> {
    cards.sort_by(|a, b| {
        a.y.partial_cmp(&b.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });
    let mut rows: Vec<Vec<&'a Card>> = Vec::new();
    for c in cards {
        let mid_y = c.y + c.h * 0.5;
        let placed = rows.last_mut().is_some_and(|r| {
            let ref_c = r[0];
            let r_mid = ref_c.y + ref_c.h * 0.5;
            let tol = (ref_c.h.max(c.h) * 0.55).max(40.0);
            if (mid_y - r_mid).abs() <= tol {
                r.push(c);
                true
            } else {
                false
            }
        });
        if !placed {
            rows.push(vec![c]);
        }
    }
    for r in &mut rows {
        r.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
    }
    rows
}

fn find_containing_frame<'a>(card: &Card, frames: &[&'a Frame]) -> Option<&'a str> {
    if let Some(fid) = &card.frame_id
        && let Some(f) = frames.iter().find(|f| f.id == *fid)
    {
        return Some(f.id.as_str());
    }
    let cx = card.x + card.w * 0.5;
    let cy = card.y + card.h * 0.5;
    frames
        .iter()
        .filter(|f| cx >= f.x && cx <= f.x + f.w && cy >= f.y && cy <= f.y + f.h)
        .min_by(|a, b| {
            (a.w * a.h)
                .partial_cmp(&(b.w * b.h))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|f| f.id.as_str())
}

/// Produce a clean Markdown outline of the board (used by Copy outline & Export brief).
pub fn outline_text(board: &Board, title: &str) -> String {
    let mut out = String::new();
    let heading = if title.trim().is_empty() {
        "Untitled whiteboard"
    } else {
        title.trim()
    };
    out.push_str(&format!("# {heading}\n"));

    let mut frames: Vec<&Frame> = board.frames.values().collect();
    frames.sort_by(|a, b| {
        a.y.partial_cmp(&b.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });

    let mut by_frame: BTreeMap<String, Vec<&Card>> = BTreeMap::new();
    let mut outside: Vec<&Card> = Vec::new();
    for card in board.cards.values() {
        if let Some(fid) = find_containing_frame(card, &frames) {
            by_frame.entry(fid.to_string()).or_default().push(card);
        } else {
            outside.push(card);
        }
    }

    for frame in &frames {
        let f_title = if frame.title.trim().is_empty() {
            "Untitled frame"
        } else {
            frame.title.trim()
        };
        out.push_str(&format!("\n## {f_title}\n"));
        if let Some(cards) = by_frame.remove(&frame.id) {
            for r in group_into_rows(cards) {
                for c in r {
                    let alias = board
                        .aliases
                        .get(&c.id)
                        .map(|a| format!("[{a}] "))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "- {alias}**{}** ({})\n",
                        card_display_title(c),
                        kind_label(&c.kind)
                    ));
                    if !c.body.trim().is_empty() {
                        for line in c.body.lines().take(4) {
                            out.push_str(&format!("  {line}\n"));
                        }
                    }
                }
            }
        }
    }

    if !outside.is_empty() {
        out.push_str("\n## Cards\n");
        for r in group_into_rows(outside) {
            for c in r {
                let alias = board
                    .aliases
                    .get(&c.id)
                    .map(|a| format!("[{a}] "))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "- {alias}**{}** ({})\n",
                    card_display_title(c),
                    kind_label(&c.kind)
                ));
            }
        }
    }

    if !board.links.is_empty() {
        out.push_str("\n## Links\n");
        for link in board.links.values() {
            let from_name = board
                .cards
                .get(&link.from_id)
                .map(card_display_title)
                .unwrap_or_else(|| link.from_id.clone());
            let to_name = board
                .cards
                .get(&link.to_id)
                .map(card_display_title)
                .unwrap_or_else(|| link.to_id.clone());
            if let Some(lbl) = &link.label
                && !lbl.trim().is_empty()
            {
                out.push_str(&format!("- {from_name} → {to_name} (\"{}\")\n", lbl.trim()));
            } else {
                out.push_str(&format!("- {from_name} → {to_name}\n"));
            }
        }
    }

    out
}

fn card_outline_row(
    cx: &Cx<State>,
    doc_id: &str,
    card: &Card,
    alias: Option<&str>,
    selected: bool,
) -> El {
    let t = tok(cx);
    let cid = card.id.clone();
    let cid_open = card.id.clone();
    let cid_dbl = card.id.clone();
    let doc_sel = doc_id.to_string();
    let doc_open = doc_id.to_string();
    let doc_dbl = doc_id.to_string();
    let (cx_w, cy_w, cw, ch_w) = (card.x, card.y, card.w, card.h);

    let title_str = card_display_title(card);
    let badge_str = kind_label(&card.kind);

    let mut left = row().items_center().gap(6.0).grow(1.0).min_w(0.0);
    if let Some(al) = alias {
        left = left.child(
            el()
                .px(4.5)
                .py(1.0)
                .radius(4.0)
                .fill(t.bg_layer_2)
                .child(
                    text(al.to_string())
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.fg_secondary)
                        .single_line(),
                ),
        );
    }
    left = left.child(
        text(title_str)
            .font(text_xs(if selected {
                weight::SEMIBOLD
            } else {
                weight::NORMAL
            }))
            .color(if selected { t.fg_accent } else { t.fg_primary })
            .single_line()
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );

    let inspect_btn = el()
        .key(format!("wb/{doc_id}/outline/open/{cid}"))
        .role("button")
        .label("Inspect card")
        .size(20.0, 20.0)
        .radius(radius::SM)
        .center()
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.6))
        .group_opacity(0.0, 1.0)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if let Some(ob) = s.whiteboard.open.get_mut(&doc_open) {
                ob.inspector_card = Some(cid_open.clone());
            }
            tx.instant();
        })
        .child(icons::maximize_2(11.0, t.fg_secondary));

    row()
        .key(format!("wb/{doc_id}/outline/card/{cid}"))
        .role("button")
        .w_full()
        .min_h(28.0)
        .px(8.0)
        .py(4.0)
        .items_center()
        .gap(6.0)
        .radius(radius::SM)
        .fill(if selected {
            t.primary.alpha(0.14)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.accent.alpha(0.45))
        .hover_group()
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if let Some(ob) = s.whiteboard.open.get_mut(&doc_sel) {
                ob.selected_cards.clear();
                ob.selected_frames.clear();
                ob.selected_links.clear();
                ob.selected_cards.insert(cid.clone());
                focus_box(ob, &doc_sel, cx_w, cy_w, cw, ch_w);
            }
            tx.instant();
        })
        .on_double_press(move |s: &mut State, tx: &mut Tx| {
            if let Some(ob) = s.whiteboard.open.get_mut(&doc_dbl) {
                ob.inspector_card = Some(cid_dbl.clone());
            }
            tx.instant();
        })
        .child(left)
        .child(
            text(badge_str)
                .font(text_px(10.0, 13.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .single_line(),
        )
        .child(inspect_btn)
}

/// Frozen seam: Outline side drawer (returns `None` when `outline_open` is false).
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let ob = s.whiteboard.open.get(doc_id)?;
    if !ob.outline_open {
        return None;
    }

    let t = tok(cx);
    let ch = board_chrome(doc_id);
    let width = ch.outline_width.clamp(MIN_OUTLINE_W, MAX_OUTLINE_W);
    let board = &ob.board;

    // Header bar
    let id_copy = doc_id.to_string();
    let id_close = doc_id.to_string();
    let header = row()
        .w_full()
        .h(42.0)
        .px(12.0)
        .items_center()
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icons::list_tree(14.0, t.fg_accent))
        .child(
            text("Outline")
                .font(text_sm(weight::SEMIBOLD))
                .color(t.fg_primary)
                .grow(1.0)
                .min_w(0.0)
                .single_line(),
        )
        .child(
            el()
                .key(format!("wb/{doc_id}/outline/copy"))
                .role("button")
                .label("Copy outline")
                .size(26.0, 26.0)
                .radius(radius::SM)
                .center()
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .hover_fill(t.accent.alpha(0.5))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    let title = resolved_board_title(s, &id_copy);
                    let md = s
                        .whiteboard
                        .open
                        .get(&id_copy)
                        .map(|o| outline_text(&o.board, &title))
                        .unwrap_or_default();
                    tx.copy(md);
                    notify(s, NoticeKind::Done, "Outline copied", None);
                    tx.instant();
                })
                .child(icons::copy(13.0, t.fg_secondary)),
        )
        .child(
            el()
                .key(format!("wb/{doc_id}/outline/close"))
                .role("button")
                .label("Close outline")
                .size(26.0, 26.0)
                .radius(radius::SM)
                .center()
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .hover_fill(t.accent.alpha(0.5))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if let Some(o) = s.whiteboard.open.get_mut(&id_close) {
                        o.outline_open = false;
                    }
                    tx.instant();
                })
                .child(icons::x(13.5, t.fg_secondary)),
        );

    // Organize frames + cards
    let mut frames: Vec<&Frame> = board.frames.values().collect();
    frames.sort_by(|a, b| {
        a.y.partial_cmp(&b.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });

    let mut by_frame: BTreeMap<String, Vec<&Card>> = BTreeMap::new();
    let mut outside: Vec<&Card> = Vec::new();
    for card in board.cards.values() {
        if let Some(fid) = find_containing_frame(card, &frames) {
            by_frame.entry(fid.to_string()).or_default().push(card);
        } else {
            outside.push(card);
        }
    }

    let mut content = col().w_full().gap(10.0).px(8.0).py(10.0);

    if board.frames.is_empty() && board.cards.is_empty() && board.links.is_empty() {
        content = content.child(
            col()
                .w_full()
                .py(28.0)
                .px(10.0)
                .center()
                .gap(6.0)
                .child(icons::layers(18.0, t.fg_tertiary))
                .child(
                    text("Nothing on the board yet")
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(
                    text("Add sticky notes, frames, pages, or tasks — they appear here in spatial reading order.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .w_full()
                        .wrap(),
                ),
        );
    } else {
        // Frames sections
        for frame in &frames {
            let fid = frame.id.clone();
            let doc_f = doc_id.to_string();
            let f_selected = ob.selected_frames.contains(&frame.id);
            let dot_col = frame_colour_swatch(t, frame.colour);
            let f_title = if frame.title.trim().is_empty() {
                "Untitled frame".to_string()
            } else {
                frame.title.clone()
            };
            let (fx, fy, fw, fh) = (frame.x, frame.y, frame.w, frame.h);
            let cards_in_frame = by_frame.remove(&frame.id).unwrap_or_default();
            let count = cards_in_frame.len();

            let mut sec = col().w_full().gap(2.0).child(
                row()
                    .key(format!("wb/{doc_id}/outline/frame/{fid}"))
                    .role("button")
                    .w_full()
                    .h(28.0)
                    .px(8.0)
                    .items_center()
                    .gap(6.0)
                    .radius(radius::SM)
                    .fill(if f_selected {
                        dot_col.alpha(0.16)
                    } else {
                        t.bg_layer_2.alpha(0.45)
                    })
                    .hover_fill(dot_col.alpha(0.18))
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        if let Some(o) = s.whiteboard.open.get_mut(&doc_f) {
                            o.selected_cards.clear();
                            o.selected_links.clear();
                            o.selected_frames.clear();
                            o.selected_frames.insert(fid.clone());
                            focus_box(o, &doc_f, fx, fy, fw, fh);
                        }
                        tx.instant();
                    })
                    .child(el().size(8.0, 8.0).radius(radius::FULL).fill(dot_col))
                    .child(
                        text(f_title)
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .single_line()
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        text(format!("{count}"))
                            .font(text_px(10.5, 13.0, weight::MEDIUM))
                            .color(t.fg_tertiary)
                            .single_line(),
                    ),
            );

            let mut children_col = col().w_full().pl(10.0).gap(1.0);
            for r in group_into_rows(cards_in_frame) {
                for c in r {
                    let selected = ob.selected_cards.contains(&c.id);
                    let alias = board.aliases.get(&c.id).map(String::as_str);
                    children_col =
                        children_col.child(card_outline_row(cx, doc_id, c, alias, selected));
                }
            }
            sec = sec.child(children_col);
            content = content.child(sec);
        }

        // Outside frames
        if !outside.is_empty() {
            let mut sec = col().w_full().gap(2.0).child(
                text(if frames.is_empty() {
                    "Cards"
                } else {
                    "Outside frames"
                })
                .font(text_px(10.5, 14.0, weight::SEMIBOLD))
                .color(t.fg_tertiary)
                .px(8.0)
                .py(2.0),
            );
            for r in group_into_rows(outside) {
                for c in r {
                    let selected = ob.selected_cards.contains(&c.id);
                    let alias = board.aliases.get(&c.id).map(String::as_str);
                    sec = sec.child(card_outline_row(cx, doc_id, c, alias, selected));
                }
            }
            content = content.child(sec);
        }

        // Links
        if !board.links.is_empty() {
            let mut sec = col().w_full().gap(2.0).child(
                text(format!("Links ({})", board.links.len()))
                    .font(text_px(10.5, 14.0, weight::SEMIBOLD))
                    .color(t.fg_tertiary)
                    .px(8.0)
                    .py(2.0),
            );
            for link in board.links.values() {
                let lid = link.id.clone();
                let doc_l = doc_id.to_string();
                let l_sel = ob.selected_links.contains(&link.id);
                let from_name = board
                    .cards
                    .get(&link.from_id)
                    .map(card_display_title)
                    .unwrap_or_else(|| link.from_id.clone());
                let to_name = board
                    .cards
                    .get(&link.to_id)
                    .map(card_display_title)
                    .unwrap_or_else(|| link.to_id.clone());
                let label_text = match &link.label {
                    Some(lbl) if !lbl.trim().is_empty() => {
                        format!("{from_name} → {to_name} · {}", lbl.trim())
                    }
                    _ => format!("{from_name} → {to_name}"),
                };
                let focus_card_box = board
                    .cards
                    .get(&link.from_id)
                    .map(|c| (c.x, c.y, c.w, c.h));

                sec = sec.child(
                    row()
                        .key(format!("wb/{doc_id}/outline/link/{lid}"))
                        .role("button")
                        .w_full()
                        .min_h(26.0)
                        .px(8.0)
                        .py(3.0)
                        .items_center()
                        .gap(6.0)
                        .radius(radius::SM)
                        .fill(if l_sel {
                            t.primary.alpha(0.14)
                        } else {
                            Color::TRANSPARENT
                        })
                        .hover_fill(t.accent.alpha(0.45))
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            if let Some(o) = s.whiteboard.open.get_mut(&doc_l) {
                                o.selected_cards.clear();
                                o.selected_frames.clear();
                                o.selected_links.clear();
                                o.selected_links.insert(lid.clone());
                                if let Some((x, y, w, h)) = focus_card_box {
                                    focus_box(o, &doc_l, x, y, w, h);
                                }
                            }
                            tx.instant();
                        })
                        .child(icons::spline(12.0, t.fg_tertiary))
                        .child(
                            text(label_text)
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_secondary)
                                .single_line()
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0),
                        ),
                );
            }
            content = content.child(sec);
        }

        // Marks summary
        if !board.marks.is_empty() {
            content = content.child(
                row()
                    .w_full()
                    .px(8.0)
                    .py(4.0)
                    .items_center()
                    .gap(6.0)
                    .child(icons::pin(12.0, t.fg_tertiary))
                    .child(
                        text(format!("{} mark(s)", board.marks.len()))
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );
        }
    }

    let scroll_body = col()
        .key(format!("wb/{doc_id}/outline/scroll"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(content);

    // Right-edge resize handle (drag to resize, double-click to reset to 300px)
    let id_drag = doc_id.to_string();
    let id_reset = doc_id.to_string();
    let resize_handle = el()
        .key(format!("wb/{doc_id}/outline/resize"))
        .pin(None, Some(0.0), Some(-3.0), Some(0.0))
        .w(6.0)
        .cursor(Cursor::ResizeEw)
        .hover_fill(t.primary.alpha(0.35))
        .on_drag(move |_s: &mut State, drag: &mut Drag, tx: &mut Tx| {
            match drag.phase {
                Phase::Down => {
                    drag.data = board_chrome(&id_drag).outline_width;
                }
                Phase::Move | Phase::Up => {
                    let next = (drag.data + drag.dx).clamp(MIN_OUTLINE_W, MAX_OUTLINE_W);
                    with_board_chrome_mut(&id_drag, |c| c.outline_width = next);
                    tx.instant();
                }
            }
        })
        .on_double_press(move |_s: &mut State, tx: &mut Tx| {
            with_board_chrome_mut(&id_reset, |c| c.outline_width = DEFAULT_OUTLINE_W);
            tx.instant();
        });

    let panel = col()
        .key(format!("wb/{doc_id}/outline"))
        .w(width)
        .h_full()
        .min_h(0.0)
        .radius(radius::XL)
        .clip_rounded(0.0)
        .child(header)
        .child(scroll_body)
        .child(resize_handle);

    Some(
        swallow_pointer(wb_glass(cx, panel)).pin(Some(10.0), Some(10.0), None, Some(10.0)),
    )
}
