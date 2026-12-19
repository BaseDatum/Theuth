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
        CardKind::Text => "Text",
        CardKind::Image { .. } => "Image",
        CardKind::Page { .. } => "Page",
        CardKind::Task { .. } => "Task",
        CardKind::View { .. } => "View",
        CardKind::Web { .. } => "Web",
    }
}

/// Icon element for a `CardKind` (`kindIcon` in `bodies.tsx`).
pub fn kind_icon(kind: &CardKind, size: f32, color: Color) -> El {
    match kind {
        CardKind::Sticky => icons::sticky_note(size, color),
        CardKind::Text => icons::shapes(size, color),
        CardKind::Image { .. } => icons::image(size, color),
        CardKind::Page { .. } => icons::file_text(size, color),
        CardKind::Task { .. } => icons::list_todo(size, color),
        CardKind::View { .. } => icons::layout_dashboard(size, color),
        CardKind::Web { .. } => icons::globe(size, color),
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
                .child(text(label, text_xs(weight::MEDIUM)).color(fg)),
        );
    if let Some(d) = detail.map(str::trim).filter(|d| !d.is_empty()) {
        inner = inner.child(
            text(d, text_px(11.0, 15.0, weight::NORMAL))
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
// Inline editing helpers (`Sticky` and `Text` cards)
// ---------------------------------------------------------------------------

/// Namespaced key used to store live `TextEdit` state for an editing whiteboard card.
///
/// Backed by `s.session.editors.access_notes` (frozen Surface 3 `BTreeMap<String, TextEdit>`)
/// because `OpenBoardState` is frozen without a `card_edits` field; see
/// `rune-ui/notes/library/whiteboard-cards.md` for the 2-line integrator migration.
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

/// Commit the active inline edit for `card_id` and return the card to `CardState::Idle`.
pub fn commit_edit(s: &mut State, doc_id: &str, card_id: &str, tx: &mut Tx) {
    let max_chars = s
        .whiteboard
        .open
        .get(doc_id)
        .and_then(|b| b.board.cards.get(card_id))
        .and_then(|c| matches!(c.kind, CardKind::Sticky).then_some(STICKY_MAX));

    sync_edit_text(s, doc_id, card_id, max_chars);

    let edit_key = card_edit_key(doc_id, card_id);
    s.session.editors.access_notes.remove(&edit_key);

    if let Some(open) = s.whiteboard.open.get_mut(doc_id)
        && let Some(card) = open.board.cards.get_mut(card_id)
        && card.state == CardState::Editing
    {
        card.state = CardState::Idle;
        open.yjs_revision = open.yjs_revision.wrapping_add(1);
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
                        text(&label, text_xs(weight::SEMIBOLD))
                            .color(fg)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    // 2. Compact: warm sticky surface + 4-line clamped plain text (zero Markdown / TextEdit).
    if lod == LodLevel::Compact {
        let preview = if !card.body.trim().is_empty() {
            card.body.trim().to_string()
        } else if !card.title.trim().is_empty() {
            card.title.trim().to_string()
        } else {
            "Empty sticky".to_string()
        };
        let is_empty = card.body.trim().is_empty() && card.title.trim().is_empty();
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .gap(4.0)
            .fill(bg)
            .border(1.0, border)
            .clip_soft(0.0)
            .child(
                text(&preview, text_px(12.5, 17.5, weight::NORMAL))
                    .color(if is_empty { fg.alpha(0.5) } else { fg })
                    .wrap()
                    .max_lines(4),
            );
    }

    // 3. Full LOD: live `text_input` when `CardState::Editing`, else Markdown preview + double-click to edit.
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
                        text("Esc to finish", text_px(10.0, 13.0, weight::NORMAL))
                            .color(fg.alpha(0.45)),
                    )
                    .child(
                        text(
                            &format!("{char_count}/{STICKY_MAX}"),
                            text_px(10.0, 13.0, weight::MEDIUM),
                        )
                        .color(counter_color),
                    ),
            );
    }

    // Unfocused Full sticky: warm palette + Markdown preview + double-click to edit.
    let doc_dbl = doc_id.to_string();
    let card_dbl = card.id.clone();

    let mut content = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(12.0)
        .gap(6.0)
        .scroll(ScrollSpec::default());

    if !card.title.trim().is_empty() && !card.body.trim().is_empty() {
        content = content.child(
            text(card.title.trim(), text_px(13.0, 18.0, weight::SEMIBOLD))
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
            text("Double-click to write…", text_px(13.0, 18.0, weight::NORMAL))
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
// Shape / Text label card (`CardKind::Text`)
// ---------------------------------------------------------------------------

fn view_text(s: &State, cx: &mut Cx<State>, doc_id: &str, card: &Card, lod: LodLevel) -> El {
    let t = tok(cx);
    let accent = frame_colour(card.colour, t);
    let bg = match accent {
        Some(c) => c.alpha(0.10),
        None => t.bg_layer_1.alpha(0.0),
    };
    let fg = t.fg_primary;

    // 1. Schematic: minimal colour block + icon + single truncated label.
    if lod == LodLevel::Schematic {
        let label = first_summary_line(&card.title, &card.body, "Text");
        let block_bg = accent.map(|c| c.alpha(0.14)).unwrap_or(t.bg_layer_2);
        let icon_color = accent.unwrap_or(t.fg_secondary);
        return col()
            .w_full()
            .h_full()
            .padding(8.0)
            .justify_center()
            .fill(block_bg)
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::shapes(14.0, icon_color))
                    .child(
                        text(&label, text_xs(weight::SEMIBOLD))
                            .color(fg)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    // 2. Compact: frameless typography clamped to 4 lines.
    if lod == LodLevel::Compact {
        let preview = first_summary_line(&card.title, &card.body, "");
        let mut box_el = col()
            .w_full()
            .h_full()
            .padding(10.0)
            .justify_center()
            .fill(bg)
            .clip_soft(0.0);
        if let Some(c) = accent {
            box_el = box_el.border(1.0, c.alpha(0.32));
        }
        if !preview.is_empty() {
            box_el = box_el.child(
                text(&preview, text_px(13.0, 18.0, weight::MEDIUM))
                    .color(fg)
                    .wrap()
                    .max_lines(4),
            );
        }
        return box_el;
    }

    // 3. Full LOD: live `text_input` when `CardState::Editing`.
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

        let key_edit = edit_key.clone();
        let initial_seed = fallback.text.clone();
        let doc_change = doc_id.to_string();
        let card_change = card.id.clone();
        let doc_key = doc_id.to_string();
        let card_key = card.id.clone();
        let doc_blur = doc_id.to_string();
        let card_blur = card.id.clone();

        let field = text_input(edit_ref, text_px(14.0, 20.0, weight::NORMAL))
            .key(format!("wb-text-input-{}-{}", doc_id, card.id))
            .label("Edit text card")
            .autofocus()
            .return_inserts_newline(true)
            .wrap_anywhere()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .color(fg)
            .caret(fg, t.fg_accent.alpha(0.25))
            .on_edit(move |st: &mut State| {
                st.session
                    .editors
                    .access_notes
                    .entry(key_edit.clone())
                    .or_insert_with(|| TextEdit::new(initial_seed.clone()))
            })
            .on_input_change(move |st: &mut State, _tx: &mut Tx| {
                sync_edit_text(st, &doc_change, &card_change, None);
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

        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .fill(accent.map(|c| c.alpha(0.10)).unwrap_or(t.bg_layer_1))
            .border(1.5, t.ring)
            .clip_soft(0.0)
            .child(field);
    }

    // Unfocused Full text/shape card.
    let doc_dbl = doc_id.to_string();
    let card_dbl = card.id.clone();

    let mut root = col()
        .w_full()
        .h_full()
        .padding(10.0)
        .gap(6.0)
        .fill(bg)
        .clip_soft(0.0)
        .cursor(Cursor::Text)
        .on_double_press(move |st: &mut State, tx: &mut Tx| {
            enter_edit(st, &doc_dbl, &card_dbl, tx);
        });

    if let Some(c) = accent {
        root = root.border(1.0, c.alpha(0.32));
    }

    if card.body.trim().is_empty() && !card.title.trim().is_empty() {
        // Pure typographic label / geometric shape title.
        root = root.justify_center().child(
            text(card.title.trim(), text_px(16.0, 22.0, weight::SEMIBOLD))
                .color(fg)
                .wrap(),
        );
    } else if !card.body.trim().is_empty() {
        let mut inner = col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(4.0)
            .scroll(ScrollSpec::default());
        if !card.title.trim().is_empty() {
            inner = inner.child(
                text(card.title.trim(), text_px(14.0, 19.0, weight::SEMIBOLD))
                    .color(fg)
                    .wrap(),
            );
        }
        let kit = theme_kit::kit(cx);
        inner = inner.child(Markdown::new(card.body.trim()).build(&kit));
        root = root.child(inner);
    } else {
        root = root.justify_center().child(
            text("Double-click to add text", text_xs(weight::NORMAL)).color(t.fg_tertiary),
        );
    }

    root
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
    if bg::handle().is_some() {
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
                Ok(Some(blob)) => match B64.decode(blob.data.as_bytes()) {
                    Ok(bytes) if !bytes.is_empty() => {
                        if let Some(open) = st.whiteboard.open.get_mut(&doc_cb) {
                            open.blob_cache.insert(bid_cb, bytes.clone());
                        }
                        decode_bytes_into_cache(key_cb, bytes);
                    }
                    _ => {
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
                        text(label, text_xs(weight::SEMIBOLD))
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
            .child(text("Loading image…", text_xs(weight::NORMAL)).color(t.fg_tertiary)),
        Some(ImageEntry::Unavailable(reason)) => info_chip(
            t,
            icons::alert_circle(14.0, t.status_danger_fg),
            "Image unavailable",
            Some(&reason),
            true,
        ),
        None => {
            if let Some(u) = url.map(str::trim).filter(|u| !u.is_empty()) {
                let host = web_live::host_of(u).unwrap_or_else(|| u.to_string());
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
                    text(display_caption, text_px(11.5, 15.5, weight::NORMAL))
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
    if lod == LodLevel::Schematic {
        let label = first_summary_line(&card.title, &card.body, "Error");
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
                        text(&label, text_xs(weight::SEMIBOLD))
                            .color(t.status_danger_fg)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }
    let detail = (!card.body.trim().is_empty()).then_some(card.body.trim());
    col()
        .w_full()
        .h_full()
        .fill(t.bg_layer_1)
        .clip_soft(0.0)
        .child(info_chip(
            t,
            icons::alert_circle(15.0, t.status_danger_fg),
            "Card failed to render",
            detail,
            true,
        ))
}

fn wrap_agent_updating(inner: El, t: &Tok, lod: LodLevel) -> El {
    if lod == LodLevel::Schematic {
        return el()
            .w_full()
            .h_full()
            .clip_soft(0.0)
            .child(inner)
            .child(
                el().w_full()
                    .h_full()
                    .fill(t.status_info_bg.alpha(0.35))
                    .border(1.5, t.status_info_border)
                    .absolute(0.0, 0.0),
            );
    }
    el().w_full()
        .h_full()
        .clip_soft(0.0)
        .child(inner.dim(0.82))
        .child(
            el().w_full()
                .h_full()
                .fill(t.status_info_bg.alpha(0.22))
                .border(1.5, t.status_info_border)
                .absolute(0.0, 0.0),
        )
        .child(
            row()
                .px(8.0)
                .py(3.0)
                .gap(4.0)
                .items_center()
                .radius(999.0)
                .fill(t.status_info_bg)
                .border(1.0, t.status_info_border)
                .absolute(8.0, 8.0)
                .child(icons::sparkles(11.0, t.status_info_fg))
                .child(
                    text("Updating…", text_px(10.5, 14.0, weight::MEDIUM))
                        .color(t.status_info_fg),
                ),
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

    let inner = match &card.kind {
        CardKind::Sticky => view_sticky(s, cx, doc_id, card, lod),
        CardKind::Text => view_text(s, cx, doc_id, card, lod),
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
        CardKind::Page { .. } => page_card::view(s, cx, card, lod),
        CardKind::Task { .. } => task_card::view(s, cx, card, lod),
        CardKind::View { .. } => view_card::view(s, cx, card, lod),
        CardKind::Web { .. } => web_card::view(s, cx, doc_id, card, lod),
    };

    if card.state == CardState::AgentUpdating {
        wrap_agent_updating(inner, t, lod)
    } else {
        inner
    }
}
