//! Inline `[[note-link]]` parser, 5-tier candidate ranker, popover UI, and navigation/creation.
//!
//! Ports `crates/desktop/ui/src/components/editor/noteLinks.tsx`.

use std::cell::RefCell;
use std::collections::HashMap;

use rune::{Align, Cursor, Cx, El, Side, Tx, col, el, row, text};

use crate::app::{State, navigate_view};
use crate::icons;
use crate::theme::{radius, text_sm, text_xs, tok, weight};
use crate::ui::PopoverProps;
use crate::ui::popover::popover_portal;
use crate::viewers::editor::blocks;
use crate::wire::{methods, types};

pub const NOTE_LINK_TRIGGER: &str = "[[";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteLinkCandidate {
    pub id: String,
    pub title: String,
    pub updated_ms: i64,
}

#[derive(Clone, Debug, Default)]
pub struct NoteLinkPopupState {
    pub open: bool,
    pub block_id: String,
    pub query: String,
    pub selected: usize,
}

thread_local! {
    static NOTE_CANDIDATES: RefCell<Vec<NoteLinkCandidate>> = const { RefCell::new(Vec::new()) };
    static NOTES_LOADING: RefCell<bool> = const { RefCell::new(false) };
    static NOTES_LOADED: RefCell<bool> = const { RefCell::new(false) };
    static POPUP_STATES: RefCell<HashMap<String, NoteLinkPopupState>> = RefCell::new(HashMap::new());
}

/// Frozen seam (`CONTRACT.md`): find all `[[target]]` spans in `text` as `(start, end, target)`.
pub fn parse_note_links(text: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 3 < bytes.len() {
        if bytes[i] == b'[' && bytes[i + 1] == b'[' {
            let content_start = i + 2;
            if let Some(rel_end) = text[content_start..].find("]]") {
                let target = text[content_start..content_start + rel_end].trim();
                let full_end = content_start + rel_end + 2;
                if !target.is_empty() && !target.contains('[') && !target.contains('\n') {
                    out.push((i, full_end, target.to_owned()));
                }
                i = full_end;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Canonical route href for a linked note ID (`noteLinkHref` in `noteLinks.tsx`).
pub fn note_link_href(doc_id: &str) -> String {
    format!("/notes/{doc_id}")
}

/// Label for the bottom "Create new note" item (`createNoteItemLabel`).
pub fn create_note_item_label(query: &str) -> String {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        "Create new note".to_owned()
    } else {
        format!("Create \"{trimmed}\"")
    }
}

/// Whether `[[` autocomplete should open (`shouldOpenNoteLinks`: disabled in guest/read-only mode).
pub fn should_open_note_links(editable: bool, is_guest: bool) -> bool {
    editable && !is_guest
}

/// Relative date formatter matching `formatNoteRelativeDate` in `noteLinks.tsx`.
pub fn format_note_relative_date(updated_ms: i64, now_ms: i64) -> String {
    if updated_ms <= 0 {
        return String::new();
    }
    let delta_ms = (now_ms - updated_ms).max(0);
    let mins = delta_ms / 60_000;
    if mins < 1 {
        return "just now".to_owned();
    }
    if mins < 60 {
        return format!("{mins}m ago");
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{hours}h ago");
    }
    let days = hours / 24;
    if days < 7 {
        return format!("{days}d ago");
    }
    let weeks = days / 7;
    if weeks < 5 {
        return format!("{weeks}w ago");
    }
    let months = days / 30;
    if months < 12 {
        return format!("{months}mo ago");
    }
    let years = days / 365;
    format!("{years}y ago")
}

/// 5-tier candidate ranking matching `filterNoteLinkCandidates` in `noteLinks.tsx`:
/// 0: exact title match, 1: prefix match, 2: word-boundary match, 3: substring match,
/// 4: id prefix/substring match. Excludes `exclude_id`.
pub fn filter_note_link_candidates(
    candidates: &[NoteLinkCandidate],
    query: &str,
    exclude_id: &str,
) -> Vec<NoteLinkCandidate> {
    let q = query.trim().to_ascii_lowercase();
    let mut scored: Vec<(u8, i64, &NoteLinkCandidate)> = candidates
        .iter()
        .filter(|c| c.id != exclude_id)
        .filter_map(|c| {
            if q.is_empty() {
                return Some((0u8, c.updated_ms, c));
            }
            let title_lc = c.title.trim().to_ascii_lowercase();
            let id_lc = c.id.to_ascii_lowercase();
            let tier = if title_lc == q {
                0
            } else if title_lc.starts_with(&q) {
                1
            } else if title_lc
                .split(|ch: char| !ch.is_alphanumeric())
                .any(|w| w.starts_with(&q))
            {
                2
            } else if title_lc.contains(&q) {
                3
            } else if id_lc.contains(&q) {
                4
            } else {
                return None;
            };
            Some((tier, c.updated_ms, c))
        })
        .collect();

    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    scored
        .into_iter()
        .take(12)
        .map(|(_, _, c)| c.clone())
        .collect()
}

/// Detect whether `text` currently ends with an unclosed `[[query` trigger.
pub fn detect_active_note_link_query(text: &str) -> Option<String> {
    let open = text.rfind("[[")?;
    let after = &text[open + 2..];
    if after.contains("]]") || after.contains('\n') {
        return None;
    }
    Some(after.to_owned())
}

/// Ensure note list candidates have been fetched via `methods::DocList`.
pub fn ensure_notes_loaded(s: &mut State, tx: &mut Tx) {
    let should_fetch = NOTES_LOADED.with(|loaded| {
        if *loaded.borrow() {
            return false;
        }
        NOTES_LOADING.with(|loading| {
            if *loading.borrow() {
                false
            } else {
                *loading.borrow_mut() = true;
                true
            }
        })
    });
    if !should_fetch {
        return;
    }
    tx.live_only();
    s.rpc
        .call::<methods::DocList>((Some(types::DocKind::Note), Some(200)), |s2, res, tx2| {
            NOTES_LOADING.with(|l| *l.borrow_mut() = false);
            if let Ok(list) = res {
                NOTES_LOADED.with(|l| *l.borrow_mut() = true);
                let items: Vec<NoteLinkCandidate> = list
                    .into_iter()
                    .map(|d| NoteLinkCandidate {
                        id: d.id,
                        title: if d.title.trim().is_empty() {
                            "Untitled".to_owned()
                        } else {
                            d.title
                        },
                        updated_ms: d.updated_ms,
                    })
                    .collect();
                NOTE_CANDIDATES.with(|c| *c.borrow_mut() = items);
                let rev = s2.ui.highlighted_index("editor-note-links-rev");
                s2.ui
                    .set_highlighted_index("editor-note-links-rev", rev.wrapping_add(1));
                tx2.instant();
            }
        });
}

pub fn cached_candidates() -> Vec<NoteLinkCandidate> {
    NOTE_CANDIDATES.with(|c| c.borrow().clone())
}

/// Lookup a note ID by target string (exact ID match or case-insensitive title match).
pub fn resolve_note_target_id(target: &str) -> Option<String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("/notes/") {
        return Some(rest.to_owned());
    }
    NOTE_CANDIDATES.with(|c| {
        let list = c.borrow();
        if let Some(hit) = list.iter().find(|n| n.id == trimmed) {
            return Some(hit.id.clone());
        }
        let lc = trimmed.to_ascii_lowercase();
        list.iter()
            .find(|n| n.title.trim().to_ascii_lowercase() == lc)
            .map(|n| n.id.clone())
    })
}

/// Navigate to a `[[target]]` note link. If the target matches an existing note ID or title,
/// open it; otherwise create a new note titled `target` and open it.
pub fn navigate_note_link(s: &mut State, target: &str, tx: &mut Tx) {
    if let Some(id) = resolve_note_target_id(target) {
        navigate_view(s, note_link_href(&id), tx);
        return;
    }
    // If target looks like a raw doc id (uuid/slug with no spaces), navigate directly.
    let trimmed = target.trim();
    if !trimmed.is_empty() && !trimmed.contains(' ') && trimmed.len() >= 8 {
        navigate_view(s, note_link_href(trimmed), tx);
        return;
    }
    // Otherwise create a new note with that title via DocCreate.
    let title = trimmed.to_owned();
    s.rpc.call::<methods::DocCreate>(
        ("note".to_owned(), Some(title.clone()), None),
        move |s2, res, tx2| {
            if let Ok(doc) = res {
                NOTE_CANDIDATES.with(|c| {
                    c.borrow_mut().insert(
                        0,
                        NoteLinkCandidate {
                            id: doc.id.clone(),
                            title: if doc.title.is_empty() {
                                title.clone()
                            } else {
                                doc.title.clone()
                            },
                            updated_ms: doc.updated_ms,
                        },
                    );
                });
                navigate_view(s2, note_link_href(&doc.id), tx2);
            }
        },
    );
}

// ---------------------------------------------------------------------------
// Popup state helpers (driven by editor typing & shortcuts)
// ---------------------------------------------------------------------------

pub fn popup_state(doc_id: &str) -> NoteLinkPopupState {
    POPUP_STATES.with(|m| m.borrow().get(doc_id).cloned().unwrap_or_default())
}

pub fn set_popup_state(doc_id: &str, state: NoteLinkPopupState) {
    POPUP_STATES.with(|m| {
        m.borrow_mut().insert(doc_id.to_owned(), state);
    });
}

pub fn close_popup(doc_id: &str) {
    POPUP_STATES.with(|m| {
        if let Some(st) = m.borrow_mut().get_mut(doc_id) {
            st.open = false;
            st.query.clear();
            st.selected = 0;
        }
    });
}

pub fn update_popup_from_text(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    text: &str,
    editable: bool,
    tx: &mut Tx,
) {
    if !should_open_note_links(editable, false) {
        close_popup(doc_id);
        return;
    }
    if let Some(query) = detect_active_note_link_query(text) {
        ensure_notes_loaded(s, tx);
        let prev = popup_state(doc_id);
        set_popup_state(
            doc_id,
            NoteLinkPopupState {
                open: true,
                block_id: block_id.to_owned(),
                query,
                selected: if prev.open { prev.selected } else { 0 },
            },
        );
    } else {
        close_popup(doc_id);
    }
}

/// Complete an active `[[query` in `block_id` by inserting `[[title]]`.
pub fn insert_note_link_into_block(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    title: &str,
    tx: &mut Tx,
) {
    let flat = blocks::flatten_blocks(&blocks::cached_blocks(s, doc_id));
    let cur_text = flat
        .iter()
        .find(|b| b.id == block_id)
        .map(|b| b.text.clone())
        .unwrap_or_default();

    let next_text = if let Some(pos) = cur_text.rfind("[[") {
        format!("{}[[{title}]] ", &cur_text[..pos])
    } else {
        format!("{cur_text}[[{title}]] ")
    };

    close_popup(doc_id);
    blocks::update_block_text(s, doc_id, block_id, next_text, tx);
}

/// Create a brand-new note from the `[[` popup and insert a link to it.
pub fn create_and_insert_note_link(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    query: &str,
    tx: &mut Tx,
) {
    let title = if query.trim().is_empty() {
        "Untitled".to_owned()
    } else {
        query.trim().to_owned()
    };
    let doc_id_owned = doc_id.to_owned();
    let block_id_owned = block_id.to_owned();
    let title_for_rpc = title.clone();
    close_popup(doc_id);

    s.rpc.call::<methods::DocCreate>(
        ("note".to_owned(), Some(title_for_rpc.clone()), None),
        move |s2, res, tx2| {
            let final_title = match res {
                Ok(created) => {
                    let t = if created.title.trim().is_empty() {
                        title_for_rpc.clone()
                    } else {
                        created.title.clone()
                    };
                    if created.title.trim().is_empty() && t != "Untitled" {
                        s2.rpc
                            .call::<methods::DocRename>((created.id.clone(), t.clone()), |_, _, _| {});
                    }
                    NOTE_CANDIDATES.with(|c| {
                        c.borrow_mut().insert(
                            0,
                            NoteLinkCandidate {
                                id: created.id.clone(),
                                title: t.clone(),
                                updated_ms: created.updated_ms,
                            },
                        );
                    });
                    t
                }
                Err(_) => title_for_rpc.clone(),
            };
            insert_note_link_into_block(s2, &doc_id_owned, &block_id_owned, &final_title, tx2);
        },
    );
}

/// Handle Up/Down/Enter/Escape while the `[[` note-link popup is open.
pub fn handle_popup_key(
    s: &mut State,
    doc_id: &str,
    key: &rune::Key,
    tx: &mut Tx,
) -> bool {
    let st = popup_state(doc_id);
    if !st.open {
        return false;
    }
    let matches = filter_note_link_candidates(&cached_candidates(), &st.query, doc_id);
    let total = matches.len() + 1; // +1 for the "Create ..." action

    match key {
        rune::Key::Escape => {
            close_popup(doc_id);
            let rev = s.ui.highlighted_index("editor-note-links-rev");
            s.ui.set_highlighted_index("editor-note-links-rev", rev.wrapping_add(1));
            tx.instant();
            true
        }
        rune::Key::Down => {
            let mut next = st;
            next.selected = (next.selected + 1) % total.max(1);
            set_popup_state(doc_id, next);
            let rev = s.ui.highlighted_index("editor-note-links-rev");
            s.ui.set_highlighted_index("editor-note-links-rev", rev.wrapping_add(1));
            tx.instant();
            true
        }
        rune::Key::Up => {
            let mut next = st;
            next.selected = if next.selected == 0 {
                total.saturating_sub(1)
            } else {
                next.selected - 1
            };
            set_popup_state(doc_id, next);
            let rev = s.ui.highlighted_index("editor-note-links-rev");
            s.ui.set_highlighted_index("editor-note-links-rev", rev.wrapping_add(1));
            tx.instant();
            true
        }
        rune::Key::Enter | rune::Key::Tab => {
            if st.selected < matches.len() {
                let picked = &matches[st.selected];
                insert_note_link_into_block(s, doc_id, &st.block_id, &picked.title, tx);
            } else {
                create_and_insert_note_link(s, doc_id, &st.block_id, &st.query, tx);
            }
            true
        }
        _ => false,
    }
}

/// Render an inline clickable `[[note]]` link pill inside read/inactive block text.
pub fn view_note_link_pill(
    cx: &Cx<State>,
    key: String,
    target: &str,
) -> El {
    let t = tok(cx);
    let target_owned = target.to_owned();
    row()
        .key(key)
        .items_center()
        .gap(4.0)
        .px(6.0)
        .py(1.0)
        .radius(radius::SM)
        .fill(t.bg_layer_2)
        .hover_fill(t.bg_layer_3)
        .border(1.0, t.border_subtle)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .child(icons::sticky_note(11.0, t.fg_accent))
        .child(text(target).font(text_xs(weight::MEDIUM)).color(t.fg_accent))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            navigate_note_link(s, &target_owned, tx);
        })
}

/// Render the anchored `[[` note-link autocomplete popover when active for `doc_id`.
pub fn view_note_link_popover(
    s: &State,
    cx: &Cx<State>,
    doc_id: &str,
) -> Option<El> {
    let _rev = s.ui.highlighted_index("editor-note-links-rev");
    let st = popup_state(doc_id);
    if !st.open {
        return None;
    }

    let t = tok(cx);
    let matches = filter_note_link_candidates(&cached_candidates(), &st.query, doc_id);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    let mut list = col().w_full().gap(2.0);
    list = list.child(
        row()
            .w_full()
            .px(8.0)
            .py(4.0)
            .items_center()
            .justify_between()
            .child(text("Link to note").font(text_xs(weight::MEDIUM)).color(t.fg_tertiary))
            .child(text(if st.query.is_empty() {
                    "Type to filter"
                } else {
                    st.query.as_str()
                }).font(text_xs(weight::NORMAL)).color(t.fg_secondary)),
    );

    for (idx, cand) in matches.iter().enumerate() {
        let is_selected = idx == st.selected;
        let d_id = doc_id.to_owned();
        let b_id = st.block_id.clone();
        let title = cand.title.clone();
        let date_str = format_note_relative_date(cand.updated_ms, now_ms);

        let mut item = row()
            .key(format!("note-link-opt-{doc_id}-{}", cand.id))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(8.0)
            .py(6.0)
            .radius(radius::MD)
            .cursor(Cursor::Pointer)
            .hover_fill(t.bg_layer_2)
            .press_on_return();
        if is_selected {
            item = item.fill(t.bg_layer_2);
        }
        item = item
            .child(icons::sticky_note(13.0, t.fg_secondary))
            .child(
                text(&cand.title).font(text_sm(weight::NORMAL)).color(t.fg_primary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
        if !date_str.is_empty() {
            item = item.child(text(date_str).font(text_xs(weight::NORMAL)).color(t.fg_tertiary));
        }
        item = item.on_press(move |s2: &mut State, tx: &mut Tx| {
            insert_note_link_into_block(s2, &d_id, &b_id, &title, tx);
        });
        list = list.child(item);
    }

    // Bottom "Create new note" row
    let create_idx = matches.len();
    let create_selected = st.selected == create_idx;
    let create_label = create_note_item_label(&st.query);
    let d_create = doc_id.to_owned();
    let b_create = st.block_id.clone();
    let q_create = st.query.clone();

    list = list.child(el().w_full().h(1.0).fill(t.border_subtle).my(2.0));
    let mut create_row = row()
        .key(format!("note-link-create-{doc_id}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(8.0)
        .py(6.0)
        .radius(radius::MD)
        .cursor(Cursor::Pointer)
        .hover_fill(t.bg_layer_2)
        .press_on_return()
        .child(icons::file_plus_2(13.0, t.fg_accent))
        .child(
            text(create_label).font(text_sm(weight::MEDIUM)).color(t.fg_accent)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .on_press(move |s2: &mut State, tx: &mut Tx| {
            create_and_insert_note_link(s2, &d_create, &b_create, &q_create, tx);
        });
    if create_selected {
        create_row = create_row.fill(t.bg_layer_2);
    }
    list = list.child(create_row);

    let d_close = doc_id.to_owned();
    Some(popover_portal(
        cx,
        format!("note-link-popover-{doc_id}"),
        true,
        list,
        PopoverProps::default()
            .side(Side::Bottom)
            .align(Align::Start)
            .width(Some(300.0))
            .max_height(280.0)
            .padding(6.0)
            .a11y_label("Link to note")
            .on_close(move |s2, tx| {
                close_popup(&d_close);
                let rev = s2.ui.highlighted_index("editor-note-links-rev");
                s2.ui
                    .set_highlighted_index("editor-note-links-rev", rev.wrapping_add(1));
                tx.instant();
            }),
    ))
}
