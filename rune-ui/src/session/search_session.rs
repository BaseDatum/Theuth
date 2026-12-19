//! In-session find bar (`Cmd+F`) with match counter, keyboard typing/navigation, and row jump
//! (`SearchSession.tsx`).
//!
//! Lane: `session-transcript-messages`.
//! React source: `crates/desktop/ui/src/components/chat/SearchSession.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cursor, Cx, El, Key, KeyEvent, Tx, el, row, text};

use crate::app::State;
use crate::icons;
use crate::session::{EntryKind, Row, SessionSlice, scroll};
use crate::theme::{Tok, radius, text_px, text_xs, tok, weight};

/// One matching transcript row for the current in-session find query.
#[derive(Clone, Debug)]
pub(crate) struct SearchMatch {
    pub row_index: usize,
    pub row_key: String,
    pub entry_id: Option<String>,
}

/// Computes every row in `slice` whose visible text matches `slice.search_query`
/// (case-insensitive substring match).
pub(crate) fn find_matches(slice: &SessionSlice) -> Vec<SearchMatch> {
    let q = slice.search_query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let needle = q.to_ascii_lowercase();
    let mut out = Vec::new();

    for (row_index, row_item) in slice.rows.iter().enumerate() {
        match row_item {
            Row::Entry { key, entry_idx, .. } => {
                let Some(entry) = slice.entries.get(*entry_idx) else {
                    continue;
                };
                if entry_matches_query(entry, &needle) {
                    out.push(SearchMatch {
                        row_index,
                        row_key: key.clone(),
                        entry_id: Some(entry.id.clone()),
                    });
                }
            }
            Row::Run {
                key, entry_indices, ..
            } => {
                if entry_indices.iter().any(|&idx| {
                    slice
                        .entries
                        .get(idx)
                        .is_some_and(|e| entry_matches_query(e, &needle))
                }) {
                    out.push(SearchMatch {
                        row_index,
                        row_key: key.clone(),
                        entry_id: entry_indices
                            .first()
                            .and_then(|&i| slice.entries.get(i))
                            .map(|e| e.id.clone()),
                    });
                }
            }
            Row::Gap { key, label } => {
                if label.to_ascii_lowercase().contains(&needle) {
                    out.push(SearchMatch {
                        row_index,
                        row_key: key.clone(),
                        entry_id: None,
                    });
                }
            }
            _ => {}
        }
    }

    out
}

fn entry_matches_query(entry: &crate::session::Entry, needle_lower: &str) -> bool {
    match &entry.kind {
        EntryKind::User { text, .. }
        | EntryKind::Assistant { text, .. }
        | EntryKind::Reasoning { text, .. }
        | EntryKind::Peer { text, .. }
        | EntryKind::Engine { text, .. }
        | EntryKind::ContactMessage { text, .. }
        | EntryKind::Info { text, .. }
        | EntryKind::Advisory { text, .. }
        | EntryKind::SiblingNote { text, .. } => text.to_ascii_lowercase().contains(needle_lower),
        EntryKind::Tool { name, input, output, .. } => {
            name.to_ascii_lowercase().contains(needle_lower)
                || input.to_string().to_ascii_lowercase().contains(needle_lower)
                || output
                    .as_ref()
                    .is_some_and(|v| v.to_string().to_ascii_lowercase().contains(needle_lower))
        }
        EntryKind::Error { message, code, .. } => {
            message.to_ascii_lowercase().contains(needle_lower)
                || code
                    .as_deref()
                    .is_some_and(|c| c.to_ascii_lowercase().contains(needle_lower))
        }
        EntryKind::Compacted { summary, .. } => summary
            .as_deref()
            .is_some_and(|m| m.to_ascii_lowercase().contains(needle_lower)),
        EntryKind::Vision { caption, .. } => caption.to_ascii_lowercase().contains(needle_lower),
        EntryKind::Desk { title, summary, .. } => {
            title.to_ascii_lowercase().contains(needle_lower)
                || summary.to_ascii_lowercase().contains(needle_lower)
        }
        EntryKind::ContactInbox {
            from,
            subject,
            preview,
            ..
        } => {
            from.to_ascii_lowercase().contains(needle_lower)
                || subject.to_ascii_lowercase().contains(needle_lower)
                || preview.to_ascii_lowercase().contains(needle_lower)
        }
        EntryKind::File { name, .. } => name.to_ascii_lowercase().contains(needle_lower),
        EntryKind::StreamDone { summary, .. } => summary
            .as_deref()
            .is_some_and(|m| m.to_ascii_lowercase().contains(needle_lower)),
        _ => false,
    }
}

/// Renders the in-session find bar (`SearchSession.tsx`) when `slice.search_open` is `true`.
pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let Some(slice) = s.session.slices.get(session_id) else {
        return el().key(format!("session/{session_id}/search-absent"));
    };
    if !slice.search_open {
        return el().key(format!("session/{session_id}/search-closed"));
    }

    let t = tok(cx);
    let matches = find_matches(slice);
    let match_count = matches.len();
    let clamped_idx = if match_count == 0 {
        0
    } else {
        slice.search_match_idx.min(match_count - 1)
    };

    let count_text = if slice.search_query.trim().is_empty() {
        String::new()
    } else if match_count == 0 {
        "No matches".to_string()
    } else {
        format!("{} / {}", clamped_idx + 1, match_count)
    };

    let input_key = format!("session/{session_id}/search-input");
    let scroll_key = format!("session/{session_id}/transcript/scroll");

    let sid_edit = session_id.to_string();
    let sid_change = session_id.to_string();
    let skey_change = scroll_key.clone();
    let sid_key = session_id.to_string();
    let skey_key = scroll_key.clone();
    let sid_prev = session_id.to_string();
    let skey_prev = scroll_key.clone();
    let sid_next = session_id.to_string();
    let skey_next = scroll_key.clone();
    let sid_clear = session_id.to_string();
    let sid_close = session_id.to_string();

    let search_edit = s
        .session
        .editors
        .search
        .get(session_id)
        .unwrap_or(&s.session.editors.empty_edit);

    let field = rune::text_input(search_edit, text_xs(weight::NORMAL))
        .key(input_key.clone())
        .label("Find in session")
        .placeholder("Find in session…", t.fg_tertiary)
        .single_line()
        .align_y(rune::Align::Center)
        .autofocus()
        .h(26.0)
        .min_w(120.0)
        .grow(1.0)
        .color(t.fg_primary)
        .caret(t.fg_primary, t.fg_accent.alpha(0.25))
        .on_edit(move |st: &mut State| {
            let initial = st
                .session
                .slices
                .get(&sid_edit)
                .map(|sl| sl.search_query.clone())
                .unwrap_or_default();
            st.session
                .editors
                .search
                .entry(sid_edit.clone())
                .or_insert_with(|| {
                    let mut te = rune::TextEdit::default();
                    te.text = initial.clone();
                    te.anchor = te.text.len();
                    te.focus = te.text.len();
                    te
                })
        })
        .on_input_change(move |st: &mut State, tx: &mut Tx| {
            let next_q = st
                .session
                .editors
                .search
                .get(&sid_change)
                .map(|te| te.text.clone())
                .unwrap_or_default();
            if let Some(sl) = st.session.slices.get_mut(&sid_change) {
                sl.search_query = next_q;
                sl.search_match_idx = 0;
            }
            jump_to_current_match(st, &sid_change, &skey_change, tx);
        })
        .on_input_key(move |st: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            match ev.key {
                Key::Escape => {
                    if let Some(sl) = st.session.slices.get_mut(&sid_key) {
                        sl.search_open = false;
                    }
                    true
                }
                Key::Enter => {
                    let delta = if ev.mods.shift { -1 } else { 1 };
                    step_match(st, &sid_key, &skey_key, delta, tx);
                    true
                }
                _ => false,
            }
        });

    let mut input_box = row()
        .key(format!("session/{session_id}/search-box"))
        .min_w(160.0)
        .grow(1.0)
        .h(28.0)
        .px(8.0)
        .gap(6.0)
        .items_center()
        .radius(radius::SM)
        .fill(t.bg_page)
        .border(1.0, t.border_default)
        .child(icons::search(13.0, t.fg_tertiary))
        .child(field);

    if !slice.search_query.is_empty() {
        input_box = input_box.child(
            el()
                .key(format!("session/{session_id}/search-clear"))
                .role("button")
                .label("Clear search")
                .size(18.0, 18.0)
                .center()
                .radius(radius::FULL)
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .child(icons::x(11.0, t.fg_tertiary))
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    if let Some(sl) = st.session.slices.get_mut(&sid_clear) {
                        sl.search_query.clear();
                        sl.search_match_idx = 0;
                    }
                    if let Some(te) = st.session.editors.search.get_mut(&sid_clear) {
                        te.text.clear();
                        te.anchor = 0;
                        te.focus = 0;
                    }
                }),
        );
    }

    let mut bar = row()
        .key(format!("session/{session_id}/search-bar"))
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(6.0)
        .items_center()
        .gap(8.0)
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(input_box);

    if !count_text.is_empty() {
        bar = bar.child(
            text(count_text)
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(if match_count == 0 {
                    t.status_danger_fg
                } else {
                    t.fg_tertiary
                }),
        );
    }

    // Prev / Next match buttons
    bar = bar
        .child(nav_btn(
            &t,
            format!("session/{session_id}/search-prev"),
            "Previous match (Shift+Enter)",
            match_count > 0,
            icons::chevron_up(
                14.0,
                if match_count > 0 {
                    t.fg_secondary
                } else {
                    t.fg_tertiary.alpha(0.4)
                },
            ),
            move |st: &mut State, tx: &mut Tx| {
                step_match(st, &sid_prev, &skey_prev, -1, tx);
            },
        ))
        .child(nav_btn(
            &t,
            format!("session/{session_id}/search-next"),
            "Next match (Enter)",
            match_count > 0,
            icons::chevron_down(
                14.0,
                if match_count > 0 {
                    t.fg_secondary
                } else {
                    t.fg_tertiary.alpha(0.4)
                },
            ),
            move |st: &mut State, tx: &mut Tx| {
                step_match(st, &sid_next, &skey_next, 1, tx);
            },
        ))
        .child(nav_btn(
            &t,
            format!("session/{session_id}/search-close"),
            "Close find bar (Escape)",
            true,
            icons::x(14.0, t.fg_secondary),
            move |st: &mut State, _tx: &mut Tx| {
                if let Some(sl) = st.session.slices.get_mut(&sid_close) {
                    sl.search_open = false;
                }
            },
        ));

    bar
}

fn nav_btn(
    t: &Tok,
    key: String,
    tooltip: &str,
    enabled: bool,
    icon: El,
    handler: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let mut btn = el()
        .key(key)
        .role("button")
        .label(tooltip)
        .size(26.0, 26.0)
        .center()
        .radius(radius::SM)
        .help(tooltip)
        .child(icon);
    if enabled {
        btn = btn
            .hover_fill(t.bg_layer_2)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .on_press(handler);
    }
    btn
}

fn handle_search_key(
    s: &mut State,
    session_id: &str,
    scroll_key: &str,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    match &ev.key {
        Key::Escape => {
            if let Some(sl) = s.session.slices.get_mut(session_id) {
                sl.search_open = false;
            }
            true
        }
        Key::Enter => {
            let delta = if ev.mods.shift { -1 } else { 1 };
            step_match(s, session_id, scroll_key, delta, tx);
            true
        }
        Key::Backspace => {
            if let Some(sl) = s.session.slices.get_mut(session_id) {
                sl.search_query.pop();
                sl.search_match_idx = 0;
            }
            jump_to_current_match(s, session_id, scroll_key, tx);
            true
        }
        Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
            if let Some(sl) = s.session.slices.get_mut(session_id) {
                sl.search_query.push_str(ch);
                sl.search_match_idx = 0;
            }
            jump_to_current_match(s, session_id, scroll_key, tx);
            true
        }
        _ => false,
    }
}

pub(crate) fn step_match(
    s: &mut State,
    session_id: &str,
    scroll_key: &str,
    delta: isize,
    tx: &mut Tx,
) {
    let matches = {
        let Some(sl) = s.session.slices.get(session_id) else {
            return;
        };
        find_matches(sl)
    };
    if matches.is_empty() {
        return;
    }
    let len = matches.len() as isize;
    if let Some(sl) = s.session.slices.get_mut(session_id) {
        let cur = (sl.search_match_idx.min(matches.len() - 1)) as isize;
        let next = ((cur + delta).rem_euclid(len)) as usize;
        sl.search_match_idx = next;
    }
    jump_to_current_match(s, session_id, scroll_key, tx);
}

fn jump_to_current_match(s: &mut State, session_id: &str, scroll_key: &str, tx: &mut Tx) {
    let target = {
        let Some(sl) = s.session.slices.get(session_id) else {
            return;
        };
        let matches = find_matches(sl);
        if matches.is_empty() {
            return;
        }
        let idx = sl.search_match_idx.min(matches.len() - 1);
        matches[idx].clone()
    };

    tx.release_stick_bottom(scroll_key);
    if let Some(sl) = s.session.slices.get_mut(session_id) {
        sl.scroll.pinned_bottom = false;
        sl.scroll.active_row = target.row_index;
    }
    if let Some(eid) = target.entry_id.as_deref() {
        scroll::request_jump(s, session_id, eid.to_owned(), tx);
    }
    tx.scroll_key_center_at(target.row_key, 240.0);
}
