//! Card kind body dispatcher (`Sticky`, `Text`, `Image`, `Page`, `Task`, `View`, `Web`).
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/canvas/cards/bodies.tsx` across
//! all 3 `LodLevel`s (`Full`, `Compact`, `Schematic`) and all 4 `CardState`s
//! (`Idle`, `Editing`, `AgentUpdating`, `Error`).
//!
//! Owned by lane `whiteboard-cards`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use rune::{
    Color, Cursor, Cx, El, ImageLimits, Key, KeyEvent, Pixels, ScrollSpec, SurfaceFit,
    SvgRasterOptions, TextEdit, Tx, col, el, row, text, text_input,
};
use rune_kit::Markdown;

use crate::app::State;
use crate::bg;
use crate::icons;
use crate::rpc::ConnState;
use crate::theme::{Tok, text_px, text_xs, tok, weight};
use crate::theme_kit;
use crate::whiteboard::lod::LodLevel;
use crate::whiteboard::model::{Card, CardKind, CardState, FrameColour};
use crate::wire::methods;

use super::{page_card, task_card, view_card, web_card, web_live};

/// Maximum characters accepted in a sticky note (`STICKY_MAX` in `bodies.tsx` / `218 §3`).
pub const STICKY_MAX: usize = 280;

// ---------------------------------------------------------------------------
// Kind & colour helpers (ported from `bodies.tsx`)
// ---------------------------------------------------------------------------

/// Human-readable display name for a `CardKind` (`KIND_NAME` in `bodies.tsx`).
pub fn kind_name(kind: &CardKind) -> &'static str {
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

/// Icon element for a `CardKind` (`kindIcon` in `bodies.tsx`).
pub fn kind_icon(kind: &CardKind, size: f32, color: Color) -> El {
    match kind {
        CardKind::Sticky => icons::sticky_note(size, color),
        CardKind::Page { .. } => icons::book_open(size, color),
        CardKind::Diagram { .. } => icons::workflow(size, color),
        CardKind::Excerpt { .. } => icons::file_code(size, color),
        CardKind::Diff { .. } => icons::file_diff(size, color),
        CardKind::Note { .. } => icons::file_text(size, color),
        CardKind::Terminal { .. } => icons::terminal(size, color),
        CardKind::Web { .. } => icons::globe(size, color),
        CardKind::Image { .. } => icons::image(size, color),
        CardKind::Session { .. } => icons::message_square(size, color),
        CardKind::View { .. } => icons::layout_dashboard(size, color),
        CardKind::Task { .. } => icons::list_todo(size, color),
        CardKind::Deck { .. } => icons::layers(size, color),
        CardKind::Model { .. } => icons::box_icon(size, color),
    }
}

/// Map an optional `FrameColour` onto the whiteboard theme palette.
pub fn frame_colour(colour: Option<FrameColour>, t: &Tok) -> Option<Color> {
    match colour {
        Some(FrameColour::Blue) => Some(t.wb_blue),
        Some(FrameColour::Green) => Some(t.wb_green),
        Some(FrameColour::Amber) => Some(t.wb_amber),
        Some(FrameColour::Red) => Some(t.wb_red),
        Some(FrameColour::Violet) => Some(t.wb_violet),
        Some(FrameColour::Neutral) | None => None,
    }
}

/// Centered info / error pill used across card kinds (`InfoChip` in `bodies.tsx`).
pub fn info_chip(t: &Tok, icon: El, label: &str, detail: Option<&str>, danger: bool) -> El {
    let (bg, fg, border) = if danger {
        (t.status_danger_bg, t.status_danger_fg, t.status_danger_border)
    } else {
        (t.bg_layer_2, t.fg_secondary, t.border_subtle)
    };
    let mut inner = col()
        .items_center()
        .gap(4.0)
        .child(
            row()
                .px(10.0)
                .py(6.0)
                .gap(6.0)
                .items_center()
                .radius(8.0)
                .fill(bg)
                .border(1.0, border)
                .child(icon)
                .child(text(label).font(text_xs(weight::MEDIUM)).color(fg)),
        );
    if let Some(d) = detail.map(str::trim).filter(|d| !d.is_empty()) {
        inner = inner.child(
            text(d).font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .max_lines(2)
                .wrap(),
        );
    }
    col()
        .w_full()
        .h_full()
        .padding(12.0)
        .items_center()
        .justify_center()
        .child(inner)
}

// ---------------------------------------------------------------------------
// Inline editing helpers (`Sticky` and editable cards)
// ---------------------------------------------------------------------------

/// Namespaced key used to store live `TextEdit` state for an editing whiteboard card.
pub fn card_edit_key(doc_id: &str, card_id: &str) -> String {
    format!("wb-card:{doc_id}:{card_id}")
}

/// Enter inline edit mode for `card_id` on `doc_id`, seeding its `TextEdit` from `card.body`.
pub fn enter_edit(s: &mut State, doc_id: &str, card_id: &str, tx: &mut Tx) {
    let initial = s
        .whiteboard
        .open
        .get(doc_id)
        .and_then(|b| b.board.cards.get(card_id))
        .map(|c| {
            if !c.body.is_empty() {
                c.body.clone()
            } else {
                c.title.clone()
            }
        })
        .unwrap_or_default();

    let edit_key = card_edit_key(doc_id, card_id);
    s.session
        .editors
        .access_notes
        .insert(edit_key, TextEdit::new(initial));

    if let Some(open) = s.whiteboard.open.get_mut(doc_id) {
        for (id, c) in open.board.cards.iter_mut() {
            if id == card_id {
                c.state = CardState::Editing;
            } else if c.state == CardState::Editing {
                c.state = CardState::Idle;
            }
        }
        open.yjs_revision = open.yjs_revision.wrapping_add(1);
    }
    tx.instant();
}

/// Sync live text from the active `TextEdit` into `Card.body` (and truncate to `max_chars` if any).
fn sync_edit_text(s: &mut State, doc_id: &str, card_id: &str, max_chars: Option<usize>) {
    let edit_key = card_edit_key(doc_id, card_id);
    let Some(raw) = s
        .session
        .editors
        .access_notes
        .get(&edit_key)
        .map(|e| e.text.clone())
    else {
        return;
    };
    let next = match max_chars {
        Some(limit) if raw.chars().count() > limit => raw.chars().take(limit).collect(),
        _ => raw,
    };
    if let Some(open) = s.whiteboard.open.get_mut(doc_id)
        && let Some(card) = open.board.cards.get_mut(card_id)
        && card.body != next
    {
        card.body = next;
        open.yjs_revision = open.yjs_revision.wrapping_add(1);
    }
}

/// Commit the active inline edit for `card_id` via `ops::*` and return the card to `CardState::Idle`.
pub fn commit_edit(s: &mut State, doc_id: &str, card_id: &str, tx: &mut Tx) {
    let is_sticky = s
        .whiteboard
        .open
        .get(doc_id)
        .and_then(|b| b.board.cards.get(card_id))
        .is_some_and(|c| matches!(c.kind, CardKind::Sticky));
    let max_chars = is_sticky.then_some(STICKY_MAX);

    sync_edit_text(s, doc_id, card_id, max_chars);

    let edit_key = card_edit_key(doc_id, card_id);
    s.session.editors.access_notes.remove(&edit_key);

    let updated = s
        .whiteboard
        .open
        .get(doc_id)
        .and_then(|open| open.board.cards.get(card_id))
        .cloned();

    if let Some(mut card) = updated {
        card.state = CardState::Idle;
        if is_sticky {
            let body_text = card.body.clone();
            if let Some(open) = s.whiteboard.open.get_mut(doc_id)
                && let Some(c) = open.board.cards.get_mut(card_id)
            {
                c.state = CardState::Idle;
            }
            crate::whiteboard::ops::set_sticky(s, doc_id, card_id, &body_text, tx);
        } else {
            crate::whiteboard::ops::update_card(s, doc_id, card, tx);
        }
    }
    tx.instant();
}

fn first_summary_line(title: &str, body: &str, fallback: &str) -> String {
    if !title.trim().is_empty() {
        return title.trim().to_string();
    }
    for line in body.lines() {
        let cleaned = line
            .trim()
            .trim_start_matches('#')
            .trim_start_matches(['-', '*', '>'])
            .trim();
        if !cleaned.is_empty() {
            return cleaned.to_string();
        }
    }
    fallback.to_string()
}

// ---------------------------------------------------------------------------
// Sticky card (`CardKind::Sticky`)
// ---------------------------------------------------------------------------

fn sticky_palette(card: &Card, t: &Tok) -> (Color, Color, Color) {
    match frame_colour(card.colour, t) {
        Some(accent) => (accent.alpha(0.16), accent.alpha(0.36), t.fg_primary),
        None => (t.wb_sticky_bg, t.wb_sticky_border, t.wb_sticky_fg),
    }
}

fn sticky_markdown_kit(cx: &Cx<State>, bg: Color, fg: Color) -> rune_kit::Kit {
    let mut k = theme_kit::kit(cx);
    k.c.page = bg;
    k.c.bg_base = bg;
    k.c.layer_01 = bg;
    k.c.surface_base = bg;
    k.c.surface_weak = bg;
    k.c.text_base = fg;
    k.c.text_strong = fg;
    k.c.text_muted = fg.alpha(0.76);
    k.c.text_weak = fg.alpha(0.76);
    k.c.text_faint = fg.alpha(0.56);
    k.c.icon_base = fg;
    k.c.icon_muted = fg.alpha(0.72);
    k
}

fn view_sticky(s: &State, cx: &mut Cx<State>, doc_id: &str, card: &Card, lod: LodLevel) -> El {
    let t = tok(cx);
    let (bg, border, fg) = sticky_palette(card, t);

    // 1. Schematic: ultra-cheap sticky colour block + icon + single truncated line.
    if lod == LodLevel::Schematic {
        let label = first_summary_line(&card.title, &card.body, "Sticky");
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .justify_center()
            .fill(bg)
            .border(1.0, border)
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::sticky_note(15.0, fg.alpha(0.78)))
                    .child(
                        text(&label).font(text_xs(weight::SEMIBOLD))
                            .color(fg)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    // 2. Full / Compact LOD: live `text_input` when `CardState::Editing`, else Markdown preview + double-click to edit.
    if card.state == CardState::Editing {
        let edit_key = card_edit_key(doc_id, &card.id);
        let fallback = TextEdit::new(if !card.body.is_empty() {
            card.body.clone()
        } else {
            card.title.clone()
        });
        let edit_ref = s
            .session
            .editors
            .access_notes
            .get(&edit_key)
            .unwrap_or(&fallback);
        let char_count = edit_ref.text.chars().count();

        let key_edit = edit_key.clone();
        let initial_seed = fallback.text.clone();
        let doc_change = doc_id.to_string();
        let card_change = card.id.clone();
        let doc_key = doc_id.to_string();
        let card_key = card.id.clone();
        let doc_blur = doc_id.to_string();
        let card_blur = card.id.clone();

        let field = text_input(edit_ref, text_px(13.5, 19.5, weight::NORMAL))
            .key(format!("wb-sticky-input-{}-{}", doc_id, card.id))
            .label("Edit sticky note")
            .autofocus()
            .max_len(STICKY_MAX)
            .return_inserts_newline(true)
            .wrap_anywhere()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .color(fg)
            .caret(fg, fg.alpha(0.22))
            .on_edit(move |st: &mut State| {
                st.session
                    .editors
                    .access_notes
                    .entry(key_edit.clone())
                    .or_insert_with(|| TextEdit::new(initial_seed.clone()))
            })
            .on_input_change(move |st: &mut State, _tx: &mut Tx| {
                sync_edit_text(st, &doc_change, &card_change, Some(STICKY_MAX));
            })
            .on_input_key(move |st: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                if ev.key == Key::Escape {
                    commit_edit(st, &doc_key, &card_key, tx);
                    tx.blur();
                    return true;
                }
                false
            })
            .on_focus_change(move |st: &mut State, focused: bool, tx: &mut Tx| {
                if !focused {
                    commit_edit(st, &doc_blur, &card_blur, tx);
                }
            });

        let counter_color = if char_count >= STICKY_MAX {
            t.status_danger_fg
        } else if char_count >= STICKY_MAX - 40 {
            t.status_warning_fg
        } else {
            fg.alpha(0.55)
        };

        return col()
            .w_full()
            .h_full()
            .padding(12.0)
            .gap(6.0)
            .fill(bg)
            .border(1.5, t.ring)
            .clip_soft(0.0)
            .child(field)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_end()
                    .gap(6.0)
                    .child(
                        text("Esc to finish").font(text_px(10.0, 13.0, weight::NORMAL))
                            .color(fg.alpha(0.45)),
                    )
                    .child(
                        text(&format!("{char_count}/{STICKY_MAX}")).font(text_px(10.0, 13.0, weight::MEDIUM))
                        .color(counter_color),
                    ),
            );
    }

    // Unfocused Full sticky: warm palette + Markdown preview (no scroll until entered).
    let doc_dbl = doc_id.to_string();
    let card_dbl = card.id.clone();

    let mut content = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(12.0)
        .gap(6.0);

    if !card.title.trim().is_empty() && !card.body.trim().is_empty() {
        content = content.child(
            text(card.title.trim()).font(text_px(13.0, 18.0, weight::SEMIBOLD))
                .color(fg)
                .wrap(),
        );
    }

    let md_src = if !card.body.trim().is_empty() {
        card.body.trim()
    } else if !card.title.trim().is_empty() {
        card.title.trim()
    } else {
        ""
    };

    if md_src.is_empty() {
        content = content.child(
            text("Double-click to write…").font(text_px(13.0, 18.0, weight::NORMAL))
                .color(fg.alpha(0.48)),
        );
    } else {
        let kit = sticky_markdown_kit(cx, bg, fg);
        content = content.child(Markdown::new(md_src).build(&kit));
    }

    col()
        .w_full()
        .h_full()
        .fill(bg)
        .border(1.0, border)
        .clip_soft(0.0)
        .cursor(Cursor::Text)
        .on_double_press(move |st: &mut State, tx: &mut Tx| {
            enter_edit(st, &doc_dbl, &card_dbl, tx);
        })
        .child(content)
}

// ---------------------------------------------------------------------------
// Diagram card (`CardKind::Diagram`)
// ---------------------------------------------------------------------------

fn view_diagram(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    card: &Card,
    lang: &str,
    lod: LodLevel,
) -> El {
    let t = tok(cx);
    let accent = frame_colour(card.colour, t).unwrap_or(t.wb_violet);
    let label = first_summary_line(&card.title, &card.body, "Diagram");

    if lod == LodLevel::Schematic {
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .justify_center()
            .fill(accent.alpha(0.08))
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::workflow(15.0, accent))
                    .child(
                        text(&label)
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    let trimmed = card.body.trim();
    if trimmed.is_empty() {
        return info_chip(t, icons::workflow(15.0, t.fg_tertiary), "Empty diagram", None, false);
    }

    let lang_lc = lang.trim().to_ascii_lowercase();
    let key = format!("wb-diagram:{doc_id}:{}", card.id);

    if matches!(lang_lc.as_str(), "mermaid" | "mmd") {
        return col()
            .w_full()
            .h_full()
            .fill(t.bg_layer_1)
            .clip_soft(0.0)
            .child(crate::session::mermaid_card::view_fill(
                s,
                cx,
                &key,
                trimmed,
                "",
                (!card.title.trim().is_empty()).then_some(card.title.as_str()),
            ));
    }

    if matches!(
        lang_lc.as_str(),
        "json-render" | "json_render" | "jsonrender" | "spec"
    ) {
        let mut wrap = col()
            .w_full()
            .h_full()
            .padding(12.0)
            .fill(t.bg_layer_1)
            .clip_soft(0.0)
            .child(crate::session::surface::view_json_render_fence(
                s, cx, &key, trimmed, false, "",
            ));
        if card.state == CardState::Editing {
            wrap = wrap.scroll(ScrollSpec::default());
        }
        return wrap;
    }

    if matches!(lang_lc.as_str(), "openui" | "open-ui" | "open_ui") {
        let mut wrap = col()
            .w_full()
            .h_full()
            .padding(12.0)
            .fill(t.bg_layer_1)
            .clip_soft(0.0)
            .child(crate::session::surface::openui::view_openui_fence(
                s, cx, &key, trimmed, false, "",
            ));
        if card.state == CardState::Editing {
            wrap = wrap.scroll(ScrollSpec::default());
        }
        return wrap;
    }

    if lang_lc == "svg" || trimmed.starts_with("<svg") {
        let cache_key = format!("wb-svg:{doc_id}:{}:{}", card.id, trimmed.len());
        let entry = IMAGE_CACHE.with(|c| c.borrow().get(&cache_key).cloned());
        let px = match entry {
            Some(ImageEntry::Ready(p)) => Some(p),
            Some(_) => None,
            None => {
                decode_bytes_into_cache(cache_key.clone(), trimmed.as_bytes().to_vec());
                IMAGE_CACHE.with(|c| match c.borrow().get(&cache_key) {
                    Some(ImageEntry::Ready(p)) => Some(p.clone()),
                    _ => None,
                })
            }
        };
        if let Some(pixels) = px {
            return el()
                .w_full()
                .h_full()
                .fill(t.bg_layer_1)
                .clip_soft(0.0)
                .pixels_fit(&pixels, SurfaceFit::Fit);
        }
    }

    let mut code_box = col()
        .w_full()
        .h_full()
        .padding(12.0)
        .fill(t.bg_layer_1)
        .clip_soft(0.0)
        .child(
            text(trimmed)
                .font(text_px(11.5, 16.5, weight::NORMAL).family(crate::theme::font::MONO))
                .color(t.fg_primary)
                .wrap(),
        );
    if card.state == CardState::Editing {
        code_box = code_box.scroll(ScrollSpec::default());
    }
    code_box
}

// ---------------------------------------------------------------------------
// Excerpt card (`CardKind::Excerpt`)
// ---------------------------------------------------------------------------

fn view_excerpt(
    cx: &mut Cx<State>,
    card: &Card,
    path: &str,
    start: u32,
    end: u32,
    lod: LodLevel,
) -> El {
    let t = tok(cx);
    let accent = frame_colour(card.colour, t).unwrap_or(t.wb_blue);
    let title = if !card.title.trim().is_empty() {
        card.title.trim().to_owned()
    } else if !path.trim().is_empty() {
        path.rsplit('/').next().unwrap_or(path).to_owned()
    } else {
        "Excerpt".to_owned()
    };
    let range_label = if end >= start && start > 0 {
        format!("{path}:{start}–{end}")
    } else {
        path.to_owned()
    };

    if lod == LodLevel::Schematic {
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .justify_center()
            .fill(accent.alpha(0.08))
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::file_code(15.0, accent))
                    .child(
                        text(&title)
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    if lod == LodLevel::Compact {
        let preview: String = card.body.lines().take(5).collect::<Vec<_>>().join("\n");
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .gap(4.0)
            .fill(t.bg_layer_1)
            .clip_soft(0.0)
            .child(
                text(&range_label)
                    .font(text_px(10.5, 14.0, weight::MEDIUM).family(crate::theme::font::MONO))
                    .color(t.fg_tertiary)
                    .truncate(),
            )
            .child(
                text(if preview.is_empty() { "Empty excerpt" } else { &preview })
                    .font(text_px(11.0, 15.5, weight::NORMAL).family(crate::theme::font::MONO))
                    .color(t.fg_secondary)
                    .wrap()
                    .max_lines(5),
            );
    }

    let mut lines_col = col().w_full().gap(1.0);
    let base_line = start.max(1);
    for (idx, line) in card.body.lines().take(120).enumerate() {
        let ln = base_line + idx as u32;
        lines_col = lines_col.child(
            row()
                .w_full()
                .gap(8.0)
                .items_start()
                .child(
                    text(format!("{ln:>4}"))
                        .font(text_px(11.0, 16.0, weight::NORMAL).family(crate::theme::font::MONO))
                        .color(t.fg_tertiary)
                        .shrink_by(0.0),
                )
                .child(
                    text(line)
                        .font(text_px(11.5, 16.0, weight::NORMAL).family(crate::theme::font::MONO))
                        .color(t.fg_primary)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    let mut body = col()
        .w_full()
        .h_full()
        .padding(10.0)
        .gap(6.0)
        .fill(t.bg_layer_1)
        .clip_soft(0.0);
    if !range_label.trim().is_empty() {
        body = body.child(
            text(&range_label)
                .font(text_px(10.5, 14.0, weight::MEDIUM).family(crate::theme::font::MONO))
                .color(t.fg_tertiary)
                .truncate(),
        );
    }
    let mut code_wrap = col().w_full().grow(1.0).min_h(0.0).child(lines_col);
    if card.state == CardState::Editing {
        code_wrap = code_wrap.scroll(ScrollSpec::default());
    }
    body.child(code_wrap)
}

// ---------------------------------------------------------------------------
// Diff card (`CardKind::Diff`)
// ---------------------------------------------------------------------------

fn view_diff(
    cx: &mut Cx<State>,
    card: &Card,
    path: Option<&str>,
    base: Option<&str>,
    head: Option<&str>,
    lod: LodLevel,
) -> El {
    let t = tok(cx);
    let accent = frame_colour(card.colour, t).unwrap_or(t.wb_amber);
    let label = if !card.title.trim().is_empty() {
        card.title.trim().to_owned()
    } else if let Some(p) = path.filter(|s| !s.is_empty()) {
        p.to_owned()
    } else {
        "Working tree diff".to_owned()
    };
    let subtitle = match (base, head) {
        (Some(b), Some(h)) if !b.is_empty() && !h.is_empty() => format!("{b}..{h}"),
        _ => path.unwrap_or("Working tree").to_owned(),
    };

    if lod == LodLevel::Schematic {
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .justify_center()
            .fill(accent.alpha(0.08))
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::file_diff(15.0, accent))
                    .child(
                        text(&label)
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    if lod == LodLevel::Compact {
        return info_chip(t, icons::file_diff(15.0, accent), &label, Some(&subtitle), false);
    }

    let trimmed = card.body.trim();
    if trimmed.is_empty() || trimmed.starts_with('{') {
        return info_chip(t, icons::file_diff(15.0, accent), &label, Some(&subtitle), false);
    }

    let mut diff_lines = col().w_full().gap(1.0);
    for line in trimmed.lines().take(120) {
        let (bg, fg) = if line.starts_with('+') && !line.starts_with("+++") {
            (t.status_success_bg.alpha(0.55), t.status_success_fg)
        } else if line.starts_with('-') && !line.starts_with("---") {
            (t.status_danger_bg.alpha(0.55), t.status_danger_fg)
        } else if line.starts_with("@@") {
            (t.status_info_bg.alpha(0.45), t.status_info_fg)
        } else {
            (Color::TRANSPARENT, t.fg_primary)
        };
        diff_lines = diff_lines.child(
            el().w_full()
                .px(6.0)
                .py(1.0)
                .fill(bg)
                .child(
                    text(line)
                        .font(text_px(11.0, 15.5, weight::NORMAL).family(crate::theme::font::MONO))
                        .color(fg)
                        .wrap(),
                ),
        );
    }

    let mut wrap = col()
        .w_full()
        .h_full()
        .padding(8.0)
        .fill(t.bg_layer_1)
        .clip_soft(0.0)
        .child(diff_lines);
    if card.state == CardState::Editing {
        wrap = wrap.scroll(ScrollSpec::default());
    }
    wrap
}

// ---------------------------------------------------------------------------
// Terminal card (`CardKind::Terminal`)
// ---------------------------------------------------------------------------

fn view_terminal(
    s: &State,
    cx: &mut Cx<State>,
    card: &Card,
    pty_id: &str,
    lod: LodLevel,
) -> El {
    let t = tok(cx);
    let accent = frame_colour(card.colour, t).unwrap_or(t.wb_green);
    let label = if !card.title.trim().is_empty() {
        card.title.trim()
    } else if !pty_id.is_empty() {
        pty_id
    } else {
        "Terminal"
    };

    if lod == LodLevel::Schematic {
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .justify_center()
            .fill(accent.alpha(0.08))
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::terminal(15.0, accent))
                    .child(
                        text(label)
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    if lod == LodLevel::Full && !pty_id.is_empty() && card.state == CardState::Editing {
        return col()
            .w_full()
            .h_full()
            .fill(t.bg_layer_1)
            .clip_soft(0.0)
            .child(crate::viewers::terminals::node_terminal::view_pty(
                s,
                cx,
                pty_id,
                &crate::library::router::ViewHost::FullWindow,
            ));
    }

    let detail = if pty_id.is_empty() {
        Some("No terminal attached")
    } else {
        Some(pty_id)
    };
    info_chip(t, icons::terminal(15.0, accent), label, detail, false)
}

// ---------------------------------------------------------------------------
// Session card (`CardKind::Session`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum SessionSnippetEntry {
    Loading,
    Ready(Vec<(bool, String)>), // (is_user, text)
    Empty,
}

thread_local! {
    static SESSION_SNIPPET_CACHE: RefCell<BTreeMap<String, SessionSnippetEntry>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn extract_loaded_snippets(loaded: &crate::wire::types::Loaded) -> Vec<(bool, String)> {
    use crate::wire::types::HistoryEntry;
    let mut turns = Vec::new();
    for entry in &loaded.history {
        let (is_user, body) = match entry {
            HistoryEntry::User { text, .. } => (true, text.as_str()),
            HistoryEntry::Assistant { text, .. } => (false, text.as_str()),
            _ => continue,
        };
        let cleaned = body.trim();
        if !cleaned.is_empty() {
            let trimmed: String = cleaned.chars().take(180).collect();
            turns.push((is_user, trimmed));
        }
    }
    if turns.len() > 6 {
        turns.split_off(turns.len() - 6)
    } else {
        turns
    }
}

fn ensure_session_snippets(s: &State, session_id: &str) -> Option<SessionSnippetEntry> {
    if session_id.is_empty() {
        return None;
    }
    if let Some(slice) = s.session.slices.get(session_id)
        && !slice.entries.is_empty()
    {
        let mut turns = Vec::new();
        for e in &slice.entries {
            match &e.kind {
                crate::session::EntryKind::User { text, .. } if !text.trim().is_empty() => {
                    turns.push((true, text.trim().chars().take(180).collect()));
                }
                crate::session::EntryKind::Assistant { text, .. } if !text.trim().is_empty() => {
                    turns.push((false, text.trim().chars().take(180).collect()));
                }
                _ => {}
            }
        }
        if turns.len() > 6 {
            turns = turns.split_off(turns.len() - 6);
        }
        return Some(if turns.is_empty() {
            SessionSnippetEntry::Empty
        } else {
            SessionSnippetEntry::Ready(turns)
        });
    }
    if let Some(existing) = SESSION_SNIPPET_CACHE.with(|c| c.borrow().get(session_id).cloned()) {
        return Some(existing);
    }
    if rune::is_headless() || s.conn != ConnState::Open {
        return None;
    }
    SESSION_SNIPPET_CACHE.with(|c| {
        c.borrow_mut()
            .insert(session_id.to_owned(), SessionSnippetEntry::Loading);
    });
    let sid = session_id.to_owned();
    s.rpc.call::<methods::LoadSession>(
        (sid.clone(), None, Some(24), None),
        move |_st, res, tx| {
            let entry = match res {
                Ok(loaded) => {
                    let turns = extract_loaded_snippets(&loaded);
                    if turns.is_empty() {
                        SessionSnippetEntry::Empty
                    } else {
                        SessionSnippetEntry::Ready(turns)
                    }
                }
                Err(_) => SessionSnippetEntry::Empty,
            };
            SESSION_SNIPPET_CACHE.with(|c| {
                c.borrow_mut().insert(sid, entry);
            });
            tx.instant();
        },
    );
    Some(SessionSnippetEntry::Loading)
}

fn view_session_card(
    s: &State,
    cx: &mut Cx<State>,
    card: &Card,
    session_id: &str,
    lod: LodLevel,
) -> El {
    let t = tok(cx);
    let accent = frame_colour(card.colour, t).unwrap_or(t.wb_blue);
    let session_meta = s
        .sidebar
        .store
        .sessions
        .iter()
        .find(|sess| sess.id == session_id);
    let title = if !card.title.trim().is_empty() {
        card.title.trim().to_owned()
    } else if let Some(sm) = session_meta
        && !sm.title.trim().is_empty()
    {
        sm.title.clone()
    } else if !session_id.is_empty() {
        format!("Session {}", &session_id[..session_id.len().min(8)])
    } else {
        "Session".to_owned()
    };

    if lod == LodLevel::Schematic {
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .justify_center()
            .fill(accent.alpha(0.08))
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::message_square(15.0, accent))
                    .child(
                        text(&title)
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    if let Some(SessionSnippetEntry::Ready(turns)) = ensure_session_snippets(s, session_id) {
        let mut feed = col()
            .w_full()
            .h_full()
            .padding(10.0)
            .gap(6.0)
            .fill(t.bg_layer_1)
            .clip_soft(0.0);
        for (is_user, snippet) in turns {
            let role_lbl = if is_user { "You" } else { "Assistant" };
            let row_bg = if is_user {
                t.bg_layer_2
            } else {
                t.bg_page.alpha(0.7)
            };
            feed = feed.child(
                col()
                    .w_full()
                    .px(8.0)
                    .py(6.0)
                    .gap(2.0)
                    .radius(6.0)
                    .fill(row_bg)
                    .child(
                        text(role_lbl)
                            .font(text_px(9.5, 12.0, weight::SEMIBOLD))
                            .color(if is_user { accent } else { t.fg_tertiary }),
                    )
                    .child(
                        text(&snippet)
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.fg_primary)
                            .wrap()
                            .max_lines(3),
                    ),
            );
        }
        return feed;
    }

    let subtitle = session_meta
        .and_then(|sm| (!sm.model.is_empty()).then_some(sm.model.as_str()))
        .or_else(|| (!session_id.is_empty()).then_some(session_id));
    info_chip(t, icons::message_square(15.0, accent), &title, subtitle, false)
}

// ---------------------------------------------------------------------------
// Deck card (`CardKind::Deck`)
// ---------------------------------------------------------------------------

fn view_deck_card(
    s: &State,
    cx: &mut Cx<State>,
    card: &Card,
    deck_id: &str,
    section: Option<&str>,
    lod: LodLevel,
) -> El {
    let t = tok(cx);
    let accent = frame_colour(card.colour, t).unwrap_or(t.wb_violet);
    let label = if !card.title.trim().is_empty() {
        card.title.trim()
    } else if !deck_id.is_empty() {
        deck_id
    } else {
        "Deck"
    };

    if lod == LodLevel::Schematic {
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .justify_center()
            .fill(accent.alpha(0.08))
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::layers(15.0, accent))
                    .child(
                        text(label)
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    if lod == LodLevel::Compact || deck_id.is_empty() {
        return info_chip(t, icons::layers(15.0, accent), label, section, false);
    }

    col()
        .w_full()
        .h_full()
        .fill(t.bg_layer_1)
        .clip_soft(0.0)
        .child(crate::deck::card_body::view_embedded_deck_card(
            s,
            cx,
            deck_id,
            section,
            &crate::library::router::ViewHost::FullWindow,
        ))
}

// ---------------------------------------------------------------------------
// 3D Model card (`CardKind::Model`)
// ---------------------------------------------------------------------------

fn view_model_card(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    card: &Card,
    path: Option<&str>,
    artifact_id: Option<&str>,
    lod: LodLevel,
) -> El {
    let t = tok(cx);
    let accent = frame_colour(card.colour, t).unwrap_or(t.wb_blue);
    let label = if !card.title.trim().is_empty() {
        card.title.trim()
    } else if let Some(p) = path.filter(|s| !s.is_empty()) {
        p.rsplit('/').next().unwrap_or(p)
    } else if let Some(a) = artifact_id.filter(|s| !s.is_empty()) {
        a
    } else {
        "3D Model"
    };

    if lod == LodLevel::Schematic {
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .justify_center()
            .fill(accent.alpha(0.08))
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::box_icon(15.0, accent))
                    .child(
                        text(label)
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    if lod == LodLevel::Full && !card.body.trim().is_empty() {
        let key = format!("wb-model:{doc_id}:{}", card.id);
        return col()
            .w_full()
            .h_full()
            .fill(t.bg_layer_1)
            .clip_soft(0.0)
            .child(crate::session::model3d_card::view(
                s,
                cx,
                &key,
                card.body.trim(),
                "",
            ));
    }

    let detail = path.or(artifact_id);
    info_chip(t, icons::box_icon(15.0, accent), label, detail, false)
}

// ---------------------------------------------------------------------------
// Image / Media card (`CardKind::Image` + lazy `WbBlobGet` + off-thread decode)
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum ImageEntry {
    Loading,
    Ready(Pixels),
    Unavailable(String),
}

thread_local! {
    static IMAGE_CACHE: RefCell<BTreeMap<String, ImageEntry>> = const { RefCell::new(BTreeMap::new()) };
}

fn image_cache_key(doc_id: &str, blob_id: Option<&str>, url: Option<&str>) -> Option<String> {
    if let Some(b) = blob_id.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(format!("blob:{doc_id}:{b}"));
    }
    if let Some(u) = url.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(format!("url:{u}"));
    }
    None
}

fn rasterize_bytes(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let trimmed = bytes
        .iter()
        .copied()
        .skip_while(|b| b.is_ascii_whitespace())
        .take(64)
        .collect::<Vec<u8>>();
    let looks_svg = trimmed.starts_with(b"<svg")
        || trimmed.starts_with(b"<?xml")
            && String::from_utf8_lossy(bytes)
                .get(..512)
                .is_some_and(|head| head.contains("<svg"));

    if looks_svg {
        rune::svg_rgba_with_options(bytes, &SvgRasterOptions::new(1600)).ok()
    } else {
        rune::raster_rgba_contain(bytes, 2048, 2048, ImageLimits::new()).ok()
    }
}

fn decode_data_url_bytes(url: &str) -> Option<Vec<u8>> {
    let rest = url.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    if meta.ends_with(";base64") {
        B64.decode(payload.trim().as_bytes()).ok()
    } else {
        Some(payload.as_bytes().to_vec())
    }
}

fn decode_bytes_into_cache(cache_key: String, bytes: Vec<u8>) {
    if bg::handle().is_some() && !rune::is_headless() {
        bg::spawn_then(
            "wb-image-decode",
            move || rasterize_bytes(&bytes),
            move |_st, decoded, tx| {
                let entry = match decoded {
                    Some((w, h, rgba)) => ImageEntry::Ready(Pixels::from_rgba(w, h, rgba)),
                    None => ImageEntry::Unavailable("Could not decode image".to_string()),
                };
                IMAGE_CACHE.with(|c| {
                    c.borrow_mut().insert(cache_key, entry);
                });
                tx.instant();
            },
        );
    } else {
        let entry = match rasterize_bytes(&bytes) {
            Some((w, h, rgba)) => ImageEntry::Ready(Pixels::from_rgba(w, h, rgba)),
            None => ImageEntry::Unavailable("Could not decode image".to_string()),
        };
        IMAGE_CACHE.with(|c| {
            c.borrow_mut().insert(cache_key, entry);
        });
    }
}

fn decode_b64_payload(b64: &str) -> Option<Vec<u8>> {
    let trimmed = b64.trim();
    let payload = if let Some(after) = trimmed.strip_prefix("data:") {
        after.split_once(',').map(|(_, p)| p.trim()).unwrap_or(trimmed)
    } else {
        trimmed
    };
    let clean: String = if payload.contains(['\n', '\r', ' ']) {
        payload.chars().filter(|c| !c.is_whitespace()).collect()
    } else {
        payload.to_owned()
    };
    B64.decode(clean.as_bytes()).ok().filter(|b| !b.is_empty())
}

fn resolve_image(
    s: &State,
    doc_id: &str,
    blob_id: Option<&str>,
    url: Option<&str>,
) -> Option<ImageEntry> {
    let key = image_cache_key(doc_id, blob_id, url)?;

    if let Some(existing) = IMAGE_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return Some(existing);
    }

    // 1. Synchronous hit in `OpenBoardState.blob_cache` (works in headless scenes too).
    if let Some(bid) = blob_id.map(str::trim).filter(|s| !s.is_empty())
        && let Some(bytes) = s
            .whiteboard
            .open
            .get(doc_id)
            .and_then(|open| open.blob_cache.get(bid))
            .filter(|b| !b.is_empty())
    {
        IMAGE_CACHE.with(|c| {
            c.borrow_mut().insert(key.clone(), ImageEntry::Loading);
        });
        decode_bytes_into_cache(key.clone(), bytes.clone());
        return IMAGE_CACHE.with(|c| c.borrow().get(&key).cloned());
    }

    // 2. Inline `data:` URL (works in headless scenes too).
    if let Some(u) = url.map(str::trim).filter(|u| u.starts_with("data:")) {
        if let Some(bytes) = decode_data_url_bytes(u) {
            IMAGE_CACHE.with(|c| {
                c.borrow_mut().insert(key.clone(), ImageEntry::Loading);
            });
            decode_bytes_into_cache(key.clone(), bytes);
            return IMAGE_CACHE.with(|c| c.borrow().get(&key).cloned());
        }
        let err = ImageEntry::Unavailable("Invalid image data URL".to_string());
        IMAGE_CACHE.with(|c| {
            c.borrow_mut().insert(key, err.clone());
        });
        return Some(err);
    }

    // 3. Live `WbBlobGet` RPC fetch for blob-backed images.
    if let Some(bid) = blob_id.map(str::trim).filter(|s| !s.is_empty())
        && !doc_id.is_empty()
        && !rune::is_headless()
        && s.conn == ConnState::Open
    {
        IMAGE_CACHE.with(|c| {
            c.borrow_mut().insert(key.clone(), ImageEntry::Loading);
        });
        let rpc = s.rpc.clone();
        let key_cb = key.clone();
        let doc_cb = doc_id.to_string();
        let bid_cb = bid.to_string();
        rpc.call::<methods::WbBlobGet>((doc_cb.clone(), bid_cb.clone()), move |st, res, tx| {
            match res {
                Ok(Some(blob)) => match decode_b64_payload(&blob.data) {
                    Some(bytes) => {
                        if let Some(open) = st.whiteboard.open.get_mut(&doc_cb) {
                            open.blob_cache.insert(bid_cb, bytes.clone());
                        }
                        decode_bytes_into_cache(key_cb, bytes);
                    }
                    None => {
                        IMAGE_CACHE.with(|c| {
                            c.borrow_mut().insert(
                                key_cb,
                                ImageEntry::Unavailable("Corrupt image blob".to_string()),
                            );
                        });
                    }
                },
                Ok(None) => {
                    IMAGE_CACHE.with(|c| {
                        c.borrow_mut().insert(
                            key_cb,
                            ImageEntry::Unavailable("Image blob missing".to_string()),
                        );
                    });
                }
                Err(err) => {
                    IMAGE_CACHE.with(|c| {
                        c.borrow_mut().insert(
                            key_cb,
                            ImageEntry::Unavailable(err.to_string()),
                        );
                    });
                }
            }
            tx.instant();
        });
        return Some(ImageEntry::Loading);
    }

    // 4. Live artifact (`artifact://{session}/{call_id}` or `artifact://{call_id}`) or engine path fetch.
    if let Some(u) = url.map(str::trim).filter(|u| !u.is_empty())
        && !rune::is_headless()
        && s.conn == ConnState::Open
    {
        if let Some(rest) = u.strip_prefix("artifact://") {
            let (session_opt, call_id) = match rest.split_once('/') {
                Some((sess, cid)) if !sess.is_empty() && !cid.is_empty() => {
                    (Some(sess.to_owned()), cid.to_owned())
                }
                _ => (None, rest.to_owned()),
            };
            IMAGE_CACHE.with(|c| {
                c.borrow_mut().insert(key.clone(), ImageEntry::Loading);
            });
            let key_cb = key.clone();
            s.rpc.call::<methods::GetArtifact>(
                (call_id, session_opt),
                move |st, res, tx| match res {
                    Ok(art) => {
                        let key_att = key_cb.clone();
                        st.rpc.call::<methods::GetAttachment>(
                            (art.path, Some(art.session)),
                            move |_st2, res2, tx2| {
                                match res2 {
                                    Ok(b64) => match decode_b64_payload(&b64) {
                                        Some(bytes) => decode_bytes_into_cache(key_att, bytes),
                                        None => {
                                            IMAGE_CACHE.with(|c| {
                                                c.borrow_mut().insert(
                                                    key_att,
                                                    ImageEntry::Unavailable(
                                                        "Corrupt image attachment".to_string(),
                                                    ),
                                                );
                                            });
                                        }
                                    },
                                    Err(err) => {
                                        IMAGE_CACHE.with(|c| {
                                            c.borrow_mut().insert(
                                                key_att,
                                                ImageEntry::Unavailable(err.to_string()),
                                            );
                                        });
                                    }
                                }
                                tx2.instant();
                            },
                        );
                    }
                    Err(err) => {
                        IMAGE_CACHE.with(|c| {
                            c.borrow_mut().insert(
                                key_cb,
                                ImageEntry::Unavailable(err.to_string()),
                            );
                        });
                        tx.instant();
                    }
                },
            );
            return Some(ImageEntry::Loading);
        } else if !u.starts_with("http://") && !u.starts_with("https://") {
            IMAGE_CACHE.with(|c| {
                c.borrow_mut().insert(key.clone(), ImageEntry::Loading);
            });
            let key_cb = key.clone();
            s.rpc.call::<methods::GetAttachment>(
                (u.to_owned(), None),
                move |_st, res, tx| {
                    match res {
                        Ok(b64) => match decode_b64_payload(&b64) {
                            Some(bytes) => decode_bytes_into_cache(key_cb, bytes),
                            None => {
                                IMAGE_CACHE.with(|c| {
                                    c.borrow_mut().insert(
                                        key_cb,
                                        ImageEntry::Unavailable("Corrupt image".to_string()),
                                    );
                                });
                            }
                        },
                        Err(err) => {
                            IMAGE_CACHE.with(|c| {
                                c.borrow_mut().insert(
                                    key_cb,
                                    ImageEntry::Unavailable(err.to_string()),
                                );
                            });
                        }
                    }
                    tx.instant();
                },
            );
            return Some(ImageEntry::Loading);
        }
    }

    None
}

fn view_image(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    card: &Card,
    blob_id: Option<&str>,
    url: Option<&str>,
    caption: &str,
    lod: LodLevel,
) -> El {
    let t = tok(cx);
    let accent = frame_colour(card.colour, t).unwrap_or(t.wb_green);
    let display_caption = if !caption.trim().is_empty() {
        caption.trim()
    } else if !card.title.trim().is_empty() {
        card.title.trim()
    } else {
        ""
    };

    // 1. Schematic: ultra-cheap colour block + image icon + single truncated title/caption (zero decode/RPC).
    if lod == LodLevel::Schematic {
        let label = if !display_caption.is_empty() {
            display_caption
        } else {
            "Image"
        };
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .justify_center()
            .fill(accent.alpha(0.08))
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::image(15.0, accent))
                    .child(
                        text(label).font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    let resolved = resolve_image(s, doc_id, blob_id, url);

    let media_surface = match resolved {
        Some(ImageEntry::Ready(px)) => el()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .fill(t.bg_layer_2)
            .clip_soft(0.0)
            .pixels_fit(&px, SurfaceFit::Fit),
        Some(ImageEntry::Loading) => col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .items_center()
            .justify_center()
            .gap(6.0)
            .fill(t.bg_layer_2)
            .child(icons::loader_2(18.0, t.fg_tertiary))
            .child(text("Loading image…").font(text_xs(weight::NORMAL)).color(t.fg_tertiary)),
        Some(ImageEntry::Unavailable(reason)) => info_chip(
            t,
            icons::alert_circle(14.0, t.status_danger_fg),
            "Image unavailable",
            Some(&reason),
            true,
        ),
        None => {
            if let Some(u) = url.map(str::trim).filter(|u| !u.is_empty()) {
                let host = web_live::host_of(u);
                info_chip(
                    t,
                    icons::image(14.0, accent),
                    "External image",
                    Some(&host),
                    false,
                )
            } else {
                info_chip(
                    t,
                    icons::image(14.0, t.fg_tertiary),
                    "No image source",
                    None,
                    false,
                )
            }
        }
    };

    let mut root = col()
        .w_full()
        .h_full()
        .fill(t.bg_layer_1)
        .clip_soft(0.0)
        .child(media_surface);

    // Show caption bar at Full LOD when a caption or title is present.
    if lod == LodLevel::Full && !display_caption.is_empty() {
        root = root.child(
            row()
                .w_full()
                .px(10.0)
                .py(6.0)
                .items_center()
                .fill(t.bg_layer_2)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(
                    text(display_caption).font(text_px(11.5, 15.5, weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap()
                        .max_lines(2)
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }

    root
}

// ---------------------------------------------------------------------------
// CardState overlays (`Error` boundary & `AgentUpdating` shimmer)
// ---------------------------------------------------------------------------

fn view_error_card(t: &Tok, card: &Card, lod: LodLevel) -> El {
    let heading = if !card.title.trim().is_empty() {
        card.title.trim()
    } else {
        kind_name(&card.kind)
    };
    if lod == LodLevel::Schematic {
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .justify_center()
            .fill(t.status_danger_bg)
            .border(1.0, t.status_danger_border)
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::alert_circle(14.0, t.status_danger_fg))
                    .child(
                        text(heading)
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.status_danger_fg)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }
    col()
        .w_full()
        .h_full()
        .fill(t.bg_layer_1)
        .clip_soft(0.0)
        .child(info_chip(
            t,
            icons::alert_circle(15.0, t.status_danger_fg),
            heading,
            Some("could not render here — open it"),
            true,
        ))
}

/// React `.wb-shimmer` surface for agent-updating placeholder cards (`CardNode.tsx:555`).
fn wrap_agent_updating(card: &Card, t: &Tok, lod: LodLevel) -> El {
    let placeholder = if card.body.trim().is_empty() {
        "building…"
    } else {
        card.body.trim()
    };
    let shimmer_bg = t.accent.alpha(if lod == LodLevel::Schematic { 0.14 } else { 0.18 });
    col()
        .w_full()
        .h_full()
        .items_center()
        .justify_center()
        .padding(12.0)
        .fill(shimmer_bg)
        .clip_soft(0.0)
        .child(
            text(placeholder)
                .font(text_px(12.0, 16.0, weight::SEMIBOLD))
                .color(t.fg_secondary)
                .truncate(),
        )
}

// ---------------------------------------------------------------------------
// Frozen seam dispatcher
// ---------------------------------------------------------------------------

pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str, card: &Card, lod: LodLevel) -> El {
    let t = tok(cx);

    if card.state == CardState::Error {
        return view_error_card(t, card, lod);
    }

    if card.state == CardState::AgentUpdating {
        return wrap_agent_updating(card, t, lod);
    }

    match &card.kind {
        CardKind::Sticky => view_sticky(s, cx, doc_id, card, lod),
        CardKind::Page { .. } | CardKind::Note { .. } => page_card::view(s, cx, card, lod),
        CardKind::Diagram { lang } => view_diagram(s, cx, doc_id, card, lang.as_str(), lod),
        CardKind::Excerpt {
            path,
            start,
            end,
            lang: _,
        } => view_excerpt(cx, card, path, *start, *end, lod),
        CardKind::Diff { path, base, head } => {
            view_diff(cx, card, path.as_deref(), base.as_deref(), head.as_deref(), lod)
        }
        CardKind::Terminal { pty_id } => view_terminal(s, cx, card, pty_id, lod),
        CardKind::Web { .. } => web_card::view(s, cx, doc_id, card, lod),
        CardKind::Image {
            blob_id,
            url,
            caption,
        } => view_image(
            s,
            cx,
            doc_id,
            card,
            blob_id.as_deref(),
            url.as_deref(),
            caption,
            lod,
        ),
        CardKind::Session { session_id } => view_session_card(s, cx, card, session_id, lod),
        CardKind::View { .. } => view_card::view(s, cx, card, lod),
        CardKind::Task { .. } => task_card::view(s, cx, card, lod),
        CardKind::Deck { doc_id: deck_id, section } => {
            view_deck_card(s, cx, card, deck_id, section.as_deref(), lod)
        }
        CardKind::Model { path, artifact_id } => view_model_card(
            s,
            cx,
            doc_id,
            card,
            path.as_deref(),
            artifact_id.as_deref(),
            lod,
        ),
    }
}
