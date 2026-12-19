//! In-document Find & Replace bar (`⌘F` / `⌘⌥F`).
//!
//! Owned by lane `viewer-editor-chrome`.
//! Port of `crates/desktop/ui/src/components/editor/FindBar.tsx` backed by
//! `super::find_plugin` and debounced via `crate::bg::wake_keys::EDITOR_FIND_DEBOUNCE` (120 ms).

#![allow(dead_code, unused_imports, unused_variables)]

use std::time::Duration;

use rune::{
    Align, Cursor, Cx, El, Key, KeyEvent, LiveRegion, Side, TextEdit, Tx, col, el, row, text,
    text_input,
};

use crate::app::State;
use crate::bg::wake_keys::EDITOR_FIND_DEBOUNCE;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::theme::{Tok, radius, text_xs, text_xs_mono, tok, weight};
use crate::ui::{TooltipOptions, apply_shadow_lg, tooltip_with};

use super::find_plugin::{
    FindMatch, extract_prefill_selection, find_block, find_matches, format_match_count,
    nearest_match_index, replace_all_in_blocks, replace_match_in_blocks, sync_blocks_text_to_yjs,
    wrap_index,
};
use super::formatting_toolbar::{self, ToolbarLocalState};

/// Debounce interval for typing in the Find input (matches `FIND_DEBOUNCE_MS = 120` in `FindBar.tsx`).
pub const FIND_DEBOUNCE_MS: u64 = 120;

// ---------------------------------------------------------------------------
// Frozen seam type: `FindBarState`
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct FindBarState {
    pub open: bool,
    pub replace_open: bool,
    pub query: String,
    pub replacement: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub matches: Vec<FindMatch>,
    pub active_index: usize,
    pub dirty: bool,

    // Internal helper state (all `Default`-initialized so `..Default::default()` works everywhere).
    pub active_doc_id: Option<String>,
    pub read_only: bool,
    pub find_edit: TextEdit,
    pub replace_edit: TextEdit,
    pub debounce_due_ms: Option<u64>,
    pub last_yjs_revision: u64,
    pub last_scanned_query: String,
    pub last_scanned_case: bool,
    pub last_scanned_word: bool,
    pub toolbar: ToolbarLocalState,
}

// ---------------------------------------------------------------------------
// Keys & document resolution helpers
// ---------------------------------------------------------------------------

fn find_input_key(doc_id: &str) -> String {
    format!("editor-find:{doc_id}/find-input")
}

fn replace_input_key(doc_id: &str) -> String {
    format!("editor-find:{doc_id}/replace-input")
}

fn block_scroll_key(doc_id: &str, block_id: &str) -> String {
    format!("editor-block-{doc_id}-{block_id}")
}

fn resolve_target_doc_id(s: &State) -> Option<String> {
    if let Some(ref did) = s.viewers.editor.find.active_doc_id {
        if s.viewers.editor.docs.contains_key(did) {
            return Some(did.clone());
        }
    }
    if let Some((did, _)) = s
        .viewers
        .editor
        .docs
        .iter()
        .find(|(_, d)| d.focused_block_id.is_some())
    {
        return Some(did.clone());
    }
    s.viewers.editor.docs.keys().next().cloned()
}

fn sync_edit_to_str(edit: &mut TextEdit, value: &str) {
    if edit.text != value {
        edit.text = value.to_owned();
        edit.anchor = edit.text.len();
        edit.focus = edit.text.len();
    }
}

fn snapshot_edit(edit: &TextEdit, value: &str) -> TextEdit {
    if edit.text == value {
        edit.clone()
    } else {
        let mut te = TextEdit::default();
        te.text = value.to_owned();
        te.anchor = te.text.len();
        te.focus = te.text.len();
        te
    }
}

fn extract_doc_selection_prefill(doc: &super::DocEditorInstance) -> Option<String> {
    let bid = doc.focused_block_id.as_deref()?;
    let (raw_a, raw_b) = doc.selection_range?;
    let block = find_block(&doc.blocks, bid)?;
    let mut start = raw_a.min(raw_b).min(block.text.len());
    let mut end = raw_a.max(raw_b).min(block.text.len());
    while start > 0 && !block.text.is_char_boundary(start) {
        start -= 1;
    }
    while end < block.text.len() && !block.text.is_char_boundary(end) {
        end += 1;
    }
    if start >= end {
        return None;
    }
    extract_prefill_selection(&block.text[start..end])
}

// ---------------------------------------------------------------------------
// Core Find & Replace controller actions
// ---------------------------------------------------------------------------

/// Runs `find_matches` against `doc_id`, updates `FindBarState::{matches, active_index}`,
/// and optionally scrolls the active match's block into view.
pub fn recompute_matches(s: &mut State, doc_id: &str, scroll_to_active: bool, tx: &mut Tx) {
    let query = s.viewers.editor.find.query.clone();
    let case_sensitive = s.viewers.editor.find.case_sensitive;
    let whole_word = s.viewers.editor.find.whole_word;
    let prev_active = s
        .viewers
        .editor
        .find
        .matches
        .get(s.viewers.editor.find.active_index)
        .cloned();

    let (next_matches, next_index, yjs_rev) = if let Some(doc) = s.viewers.editor.docs.get(doc_id) {
        let matches = find_matches(&doc.blocks, &query, case_sensitive, whole_word);
        let cursor = doc.selection_range.map(|(a, _)| a).unwrap_or(0);
        let idx = if matches.is_empty() {
            0
        } else if let Some(prev) = prev_active {
            matches
                .iter()
                .position(|m| m.block_id == prev.block_id && m.start == prev.start)
                .unwrap_or_else(|| {
                    nearest_match_index(&matches, Some(&prev.block_id), prev.start, &doc.blocks)
                })
        } else {
            nearest_match_index(
                &matches,
                doc.focused_block_id.as_deref(),
                cursor,
                &doc.blocks,
            )
        };
        (matches, idx, doc.yjs_revision)
    } else {
        (Vec::new(), 0, 0)
    };

    let active_block_id = next_matches.get(next_index).map(|m| m.block_id.clone());

    let find = &mut s.viewers.editor.find;
    find.active_doc_id = Some(doc_id.to_owned());
    find.matches = next_matches;
    find.active_index = next_index;
    find.dirty = false;
    find.debounce_due_ms = None;
    find.last_yjs_revision = yjs_rev;
    find.last_scanned_query = query;
    find.last_scanned_case = case_sensitive;
    find.last_scanned_word = whole_word;

    if scroll_to_active {
        if let Some(bid) = active_block_id {
            tx.scroll_center(block_scroll_key(doc_id, &bid));
        }
    }
}

/// Schedules a debounced search after `FIND_DEBOUNCE_MS` (120 ms) using
/// `WakeKey::EDITOR_FIND_DEBOUNCE`.
fn schedule_debounced_search(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let find = &mut s.viewers.editor.find;
    find.active_doc_id = Some(doc_id.to_owned());
    find.dirty = true;
    if rune::is_headless() {
        recompute_matches(s, doc_id, false, tx);
        return;
    }
    find.debounce_due_ms = Some(now_ms().saturating_add(FIND_DEBOUNCE_MS));
    tx.wake_after_key(EDITOR_FIND_DEBOUNCE, Duration::from_millis(FIND_DEBOUNCE_MS));
}

/// Opens the Find (or Find & Replace) bar for `doc_id`.
///
/// Mirrors `FindBar.tsx`: if the user has a non-empty single-line text selection in the
/// focused block, pre-fills the search input with that selection; selects all text in the
/// find input and focuses it.
pub fn open_find(s: &mut State, doc_id: &str, with_replace: bool, tx: &mut Tx) {
    let prefill = s
        .viewers
        .editor
        .docs
        .get(doc_id)
        .and_then(extract_doc_selection_prefill);

    {
        let find = &mut s.viewers.editor.find;
        find.open = true;
        find.active_doc_id = Some(doc_id.to_owned());
        if with_replace && !find.read_only {
            find.replace_open = true;
        }
        if let Some(selected) = prefill {
            find.query = selected;
        }
        sync_edit_to_str(&mut find.find_edit, &find.query);
        find.find_edit.anchor = 0;
        find.find_edit.focus = find.find_edit.text.len();
        sync_edit_to_str(&mut find.replace_edit, &find.replacement);
    }

    recompute_matches(s, doc_id, true, tx);
    tx.focus(find_input_key(doc_id), false);
    tx.instant();
}

/// Closes the Find bar, cancels any pending debounce timer, and clears match highlights.
pub fn close_find(s: &mut State, tx: &mut Tx) {
    let find = &mut s.viewers.editor.find;
    if !find.open {
        return;
    }
    find.open = false;
    find.dirty = false;
    find.debounce_due_ms = None;
    find.matches.clear();
    find.active_index = 0;
    tx.cancel_wake(EDITOR_FIND_DEBOUNCE);
    tx.instant();
}

/// Steps to the next (`delta = 1`) or previous (`delta = -1`) match with wrap-around,
/// scrolling the matched block into view.
pub fn step_match(s: &mut State, doc_id: &str, delta: isize, tx: &mut Tx) {
    if s.viewers.editor.find.dirty
        || s.viewers.editor.find.last_scanned_query != s.viewers.editor.find.query
    {
        recompute_matches(s, doc_id, false, tx);
    }
    let total = s.viewers.editor.find.matches.len();
    let Some(next_idx) = wrap_index(s.viewers.editor.find.active_index as isize + delta, total)
    else {
        return;
    };
    s.viewers.editor.find.active_index = next_idx;
    if let Some(m) = s.viewers.editor.find.matches.get(next_idx).cloned() {
        if let Some(doc) = s.viewers.editor.docs.get_mut(doc_id) {
            doc.focused_block_id = Some(m.block_id.clone());
            doc.selection_range = Some((m.start, m.end));
        }
        tx.scroll_center(block_scroll_key(doc_id, &m.block_id));
    }
    tx.instant();
}

/// Replaces the currently active match in `doc_id` with `replacement`, syncs to Yjs,
/// and advances to the next match.
pub fn replace_current(s: &mut State, doc_id: &str, tx: &mut Tx) {
    if s.viewers.editor.find.read_only {
        return;
    }
    if s.viewers.editor.find.dirty
        || s.viewers.editor.find.last_scanned_query != s.viewers.editor.find.query
    {
        recompute_matches(s, doc_id, false, tx);
    }
    let active_idx = s.viewers.editor.find.active_index;
    let Some(target) = s.viewers.editor.find.matches.get(active_idx).cloned() else {
        return;
    };
    let replacement = s.viewers.editor.find.replacement.clone();

    let updated_text = if let Some(doc) = s.viewers.editor.docs.get_mut(doc_id) {
        let res = replace_match_in_blocks(&mut doc.blocks, &target, &replacement);
        if res.is_some() {
            doc.yjs_revision = doc.yjs_revision.wrapping_add(1);
        }
        res
    } else {
        None
    };

    let Some(new_text) = updated_text else {
        return;
    };

    sync_blocks_text_to_yjs(s, doc_id, vec![(target.block_id.clone(), new_text)], tx);

    // Recompute matches after mutation and position cursor at the next match after the replacement.
    let query = s.viewers.editor.find.query.clone();
    let case_sensitive = s.viewers.editor.find.case_sensitive;
    let whole_word = s.viewers.editor.find.whole_word;
    let after_offset = target.start + replacement.len();
    let (next_matches, next_idx, yjs_rev) = if let Some(doc) = s.viewers.editor.docs.get(doc_id) {
        let matches = find_matches(&doc.blocks, &query, case_sensitive, whole_word);
        let idx = if matches.is_empty() {
            0
        } else {
            nearest_match_index(&matches, Some(&target.block_id), after_offset, &doc.blocks)
        };
        (matches, idx, doc.yjs_revision)
    } else {
        (Vec::new(), 0, 0)
    };

    let scroll_bid = next_matches.get(next_idx).map(|m| m.block_id.clone());

    let find = &mut s.viewers.editor.find;
    find.matches = next_matches;
    find.active_index = next_idx;
    find.dirty = false;
    find.debounce_due_ms = None;
    find.last_yjs_revision = yjs_rev;
    find.last_scanned_query = query;
    find.last_scanned_case = case_sensitive;
    find.last_scanned_word = whole_word;

    if let Some(bid) = scroll_bid {
        tx.scroll_center(block_scroll_key(doc_id, &bid));
    }
    tx.instant();
}

/// Replaces every match across all blocks in `doc_id` with `replacement`, syncs to Yjs,
/// and recomputes remaining matches.
pub fn replace_all(s: &mut State, doc_id: &str, tx: &mut Tx) {
    if s.viewers.editor.find.read_only {
        return;
    }
    if s.viewers.editor.find.dirty
        || s.viewers.editor.find.last_scanned_query != s.viewers.editor.find.query
    {
        recompute_matches(s, doc_id, false, tx);
    }
    let matches = s.viewers.editor.find.matches.clone();
    if matches.is_empty() {
        return;
    }
    let replacement = s.viewers.editor.find.replacement.clone();

    let (count, updates) = if let Some(doc) = s.viewers.editor.docs.get_mut(doc_id) {
        let res = replace_all_in_blocks(&mut doc.blocks, &matches, &replacement);
        if res.0 > 0 {
            doc.yjs_revision = doc.yjs_revision.wrapping_add(1);
        }
        res
    } else {
        (0, Vec::new())
    };

    if count == 0 {
        return;
    }

    sync_blocks_text_to_yjs(s, doc_id, updates, tx);
    recompute_matches(s, doc_id, false, tx);
    tx.announce(
        format!(
            "Replaced {count} {}",
            if count == 1 { "match" } else { "matches" }
        ),
        LiveRegion::Polite,
    );
    tx.instant();
}

// ---------------------------------------------------------------------------
// Frozen seam: `find_bar::poll`
// ---------------------------------------------------------------------------

/// Runs debounced search updates (`WakeKey::EDITOR_FIND_DEBOUNCE`, 120 ms) and keeps
/// matches synchronized when the active document's `yjs_revision` changes.
pub fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    if !s.viewers.editor.find.open {
        return false;
    }
    let Some(doc_id) = resolve_target_doc_id(s) else {
        return false;
    };

    // 1. Debounced search firing.
    if s.viewers.editor.find.dirty {
        let ready = rune::is_headless()
            || s.viewers
                .editor
                .find
                .debounce_due_ms
                .is_none_or(|due| now_ms() >= due);
        if ready {
            recompute_matches(s, &doc_id, true, tx);
            return true;
        }
        return false;
    }

    // 2. Live document edit / external query state change resync.
    let yjs_rev = s
        .viewers
        .editor
        .docs
        .get(&doc_id)
        .map(|d| d.yjs_revision)
        .unwrap_or(0);
    let find = &s.viewers.editor.find;
    let params_changed = find.query != find.last_scanned_query
        || find.case_sensitive != find.last_scanned_case
        || find.whole_word != find.last_scanned_word
        || (!find.query.is_empty() && yjs_rev != find.last_yjs_revision);

    if params_changed {
        recompute_matches(s, &doc_id, false, tx);
        return true;
    }

    false
}

// ---------------------------------------------------------------------------
// Frozen seam: `find_bar::on_key`
// ---------------------------------------------------------------------------

fn is_key_char(k: &KeyEvent, target: char) -> bool {
    if k.is_command(target) {
        return true;
    }
    match &k.key {
        Key::Text(ch) => ch.eq_ignore_ascii_case(&target.to_string()),
        Key::Command(c) => c.eq_ignore_ascii_case(&target),
        _ => false,
    }
}

/// Handles global editor chrome shortcuts:
/// - Delegates first to `image_lightbox::on_key` when the fullscreen lightbox is open
/// - `Escape` closes the Link popover or Find bar
/// - `⌘F` opens Find (prefilling single-line selection)
/// - `⌘⌥F` opens Find & Replace (including macOS `⌥F` -> `ƒ`)
/// - `⌘G` / `⌘⇧G` steps next / previous match while Find has a query
/// - `⌘K` opens the FormattingToolbar link popover when text is selected
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    // Lightbox modal takes priority over editor chrome shortcuts.
    if s.viewers.editor.lightbox.open {
        return super::image_lightbox::on_key(s, k, tx);
    }

    // Close open Link popover on Escape before touching Find bar.
    if matches!(k.key, Key::Escape) && s.viewers.editor.find.toolbar.link_popover_doc.is_some() {
        formatting_toolbar::close_link_popover(s, tx);
        return true;
    }

    let Some(doc_id) = resolve_target_doc_id(s) else {
        return false;
    };

    let primary = k.mods.cmd || k.mods.ctrl;

    // ⌘⌥F (or macOS option-F producing 'ƒ') -> Find & Replace
    let is_opt_f = primary
        && k.mods.alt
        && !k.mods.shift
        && (is_key_char(k, 'f') || matches!(&k.key, Key::Text(ch) if ch == "ƒ"));
    if is_opt_f {
        open_find(s, &doc_id, true, tx);
        return true;
    }

    // ⌘F -> Find
    if primary && !k.mods.alt && !k.mods.shift && is_key_char(k, 'f') {
        open_find(s, &doc_id, false, tx);
        return true;
    }

    // ⌘G / ⌘⇧G -> Find Next / Previous (when Find bar is open or has a query)
    if primary
        && !k.mods.alt
        && is_key_char(k, 'g')
        && (s.viewers.editor.find.open || !s.viewers.editor.find.query.is_empty())
    {
        if !s.viewers.editor.find.open {
            s.viewers.editor.find.open = true;
        }
        let delta = if k.mods.shift { -1 } else { 1 };
        step_match(s, &doc_id, delta, tx);
        return true;
    }

    // ⌘K -> Link popover when focused block has a non-empty text selection
    if primary && !k.mods.alt && !k.mods.shift && is_key_char(k, 'k') {
        let has_sel = s
            .viewers
            .editor
            .docs
            .get(&doc_id)
            .and_then(|d| d.selection_range)
            .is_some_and(|(a, b)| a != b);
        if has_sel {
            formatting_toolbar::open_link_popover(s, &doc_id, tx);
            return true;
        }
    }

    // Escape closes the Find bar when open
    if matches!(k.key, Key::Escape) && s.viewers.editor.find.open {
        close_find(s, tx);
        return true;
    }

    false
}

// ---------------------------------------------------------------------------
// Compact chrome button helpers
// ---------------------------------------------------------------------------

fn find_icon_btn(
    t: &'static Tok,
    key: String,
    tip: &str,
    icon: El,
    active: bool,
    disabled: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let fill = if active {
        t.fg_accent.alpha(0.16)
    } else {
        rune::Color::TRANSPARENT
    };
    let mut btn = el()
        .key(key)
        .role("button")
        .label(tip.to_owned())
        .size(24.0, 24.0)
        .center()
        .radius(radius::MD)
        .fill(fill)
        .disabled(disabled)
        .opacity(if disabled { 0.38 } else { 1.0 });

    if !disabled {
        btn = btn
            .hover(if active {
                t.fg_accent.alpha(0.24)
            } else {
                t.bg_layer_3
            })
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(on_press);
    }

    tooltip_with(
        btn.child(icon),
        tip,
        TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
    )
}

fn inline_toggle_btn(
    t: &'static Tok,
    key: String,
    tip: &str,
    icon: El,
    active: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let fill = if active {
        t.fg_accent.alpha(0.18)
    } else {
        rune::Color::TRANSPARENT
    };
    let btn = el()
        .key(key)
        .role("button")
        .label(tip.to_owned())
        .size(22.0, 22.0)
        .center()
        .radius(radius::SM)
        .fill(fill)
        .hover(if active {
            t.fg_accent.alpha(0.26)
        } else {
            t.bg_layer_2
        })
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(on_press)
        .child(icon);

    tooltip_with(
        btn,
        tip,
        TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
    )
}

// ---------------------------------------------------------------------------
// Frozen seam: `find_bar::view`
// ---------------------------------------------------------------------------

/// Renders the floating top-right Find & Replace bar when `s.viewers.editor.find.open` is true.
///
/// Exact parity with `FindBar.tsx`:
/// - Collapsible Replace row chevron (`⌘⌥F`) when document is editable
/// - Find input with inline Case-sensitive (`Aa`) and Whole-word (`ab`) toggles
/// - Danger border & `"No results"` feedback when query has 0 matches
/// - Monospace `N of M` match counter
/// - Prev (`⇧Enter`), Next (`Enter`), Close (`Esc`) icon buttons
/// - Replace input + `Replace` (`Enter`) and `Replace All` (`⌘Enter`) actions
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let find = &s.viewers.editor.find;
    if !find.open {
        return None;
    }
    if let Some(ref active) = find.active_doc_id {
        if active != doc_id {
            return None;
        }
    }

    let t = tok(cx);
    let base_key = format!("editor-find:{doc_id}");
    let editable = !find.read_only;

    // Derive live count even before `poll` runs (e.g. headless scenes mutating `find.query`).
    let (total_matches, active_index) = if find.dirty || find.query != find.last_scanned_query {
        if let Some(doc) = s.viewers.editor.docs.get(doc_id) {
            let computed = find_matches(
                &doc.blocks,
                &find.query,
                find.case_sensitive,
                find.whole_word,
            );
            let total = computed.len();
            let idx = if total == 0 {
                0
            } else {
                find.active_index.min(total - 1)
            };
            (total, idx)
        } else {
            (0, 0)
        }
    } else {
        (find.matches.len(), find.active_index)
    };

    let has_query = !find.query.is_empty();
    let has_matches = total_matches > 0;
    let no_matches = has_query && !has_matches;
    let counter_text = format_match_count(&find.query, total_matches, active_index);

    let find_snap = snapshot_edit(&find.find_edit, &find.query);
    let replace_snap = snapshot_edit(&find.replace_edit, &find.replacement);

    // ---- Row 1: Find ----
    let mut find_row = row()
        .key(format!("{base_key}/find-row"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(4.0);

    if editable {
        let replace_open = find.replace_open;
        let doc_toggle = doc_id.to_owned();
        find_row = find_row.child(find_icon_btn(
            t,
            format!("{base_key}/toggle-replace"),
            if replace_open {
                "Hide Replace (⌘⌥F)"
            } else {
                "Show Replace (⌘⌥F)"
            },
            if replace_open {
                icons::chevron_down(13.0, t.fg_secondary)
            } else {
                icons::chevron_right(13.0, t.fg_secondary)
            },
            false,
            false,
            move |s, tx| {
                let next = !s.viewers.editor.find.replace_open;
                s.viewers.editor.find.replace_open = next;
                if next {
                    let rep = s.viewers.editor.find.replacement.clone();
                    sync_edit_to_str(&mut s.viewers.editor.find.replace_edit, &rep);
                    tx.focus(replace_input_key(&doc_toggle), false);
                }
                tx.instant();
            },
        ));
    }

    let doc_change = doc_id.to_owned();
    let doc_key = doc_id.to_owned();
    let find_field = text_input(&find_snap, text_xs(weight::NORMAL))
        .key(find_input_key(doc_id))
        .label("Find in document")
        .placeholder("Find", t.fg_tertiary)
        .single_line()
        .align_y(Align::Center)
        .select_all_on_focus(true)
        .grow(1.0)
        .min_w(48.0)
        .h(26.0)
        .color(t.fg_primary)
        .caret(t.fg_primary, t.fg_accent.alpha(0.25))
        .on_edit(|st: &mut State| {
            let q = st.viewers.editor.find.query.clone();
            sync_edit_to_str(&mut st.viewers.editor.find.find_edit, &q);
            &mut st.viewers.editor.find.find_edit
        })
        .on_input_change(move |st: &mut State, tx: &mut Tx| {
            let next = st.viewers.editor.find.find_edit.text.clone();
            if st.viewers.editor.find.query != next {
                st.viewers.editor.find.query = next;
                schedule_debounced_search(st, &doc_change, tx);
            }
        })
        .on_input_key(move |st: &mut State, ev: &KeyEvent, tx: &mut Tx| match ev.key {
            Key::Enter => {
                let delta = if ev.mods.shift { -1 } else { 1 };
                step_match(st, &doc_key, delta, tx);
                true
            }
            Key::Escape => {
                close_find(st, tx);
                true
            }
            _ => false,
        });

    let doc_case = doc_id.to_owned();
    let case_btn = inline_toggle_btn(
        t,
        format!("{base_key}/case-sensitive"),
        "Match Case",
        icons::case_sensitive(
            13.0,
            if find.case_sensitive {
                t.fg_accent
            } else {
                t.fg_tertiary
            },
        ),
        find.case_sensitive,
        move |s, tx| {
            s.viewers.editor.find.case_sensitive = !s.viewers.editor.find.case_sensitive;
            recompute_matches(s, &doc_case, true, tx);
            tx.instant();
        },
    );

    let doc_word = doc_id.to_owned();
    let word_btn = inline_toggle_btn(
        t,
        format!("{base_key}/whole-word"),
        "Match Whole Word",
        icons::whole_word(
            13.0,
            if find.whole_word {
                t.fg_accent
            } else {
                t.fg_tertiary
            },
        ),
        find.whole_word,
        move |s, tx| {
            s.viewers.editor.find.whole_word = !s.viewers.editor.find.whole_word;
            recompute_matches(s, &doc_word, true, tx);
            tx.instant();
        },
    );

    let find_input_box = row()
        .key(format!("{base_key}/find-box"))
        .grow(1.0)
        .min_w(0.0)
        .h(28.0)
        .px(6.0)
        .gap(4.0)
        .items_center()
        .radius(radius::MD)
        .fill(t.bg_page)
        .border(
            1.0,
            if no_matches {
                t.status_danger_border
            } else {
                t.border_default
            },
        )
        .child(icons::search(13.0, t.fg_tertiary))
        .child(find_field)
        .child(case_btn)
        .child(word_btn);

    let counter_el = row()
        .key(format!("{base_key}/counter"))
        .min_w(54.0)
        .shrink_by(0.0)
        .justify_end()
        .items_center()
        .px(2.0)
        .child(
            text(counter_text)
                .font(text_xs_mono(weight::NORMAL))
                .color(if no_matches {
                    t.status_danger_fg
                } else {
                    t.fg_tertiary
                }),
        );

    let doc_prev = doc_id.to_owned();
    let prev_btn = find_icon_btn(
        t,
        format!("{base_key}/prev"),
        "Previous Match (⇧Enter)",
        icons::chevron_up(14.0, t.fg_secondary),
        false,
        !has_matches,
        move |s, tx| step_match(s, &doc_prev, -1, tx),
    );

    let doc_next = doc_id.to_owned();
    let next_btn = find_icon_btn(
        t,
        format!("{base_key}/next"),
        "Next Match (Enter)",
        icons::chevron_down(14.0, t.fg_secondary),
        false,
        !has_matches,
        move |s, tx| step_match(s, &doc_next, 1, tx),
    );

    let close_btn = find_icon_btn(
        t,
        format!("{base_key}/close"),
        "Close (Esc)",
        icons::x(14.0, t.fg_secondary),
        false,
        false,
        close_find,
    );

    find_row = find_row
        .child(find_input_box)
        .child(counter_el)
        .child(prev_btn)
        .child(next_btn)
        .child(close_btn);

    let mut card = col()
        .key(format!("{base_key}/card"))
        .role("search")
        .label("Find and replace in document")
        .w(364.0)
        .px(8.0)
        .py(6.0)
        .gap(6.0)
        .radius(12.0)
        .fill(t.bg_elevated.alpha(0.95))
        .border(1.0, t.border_default)
        .backdrop_blur(8.0)
        .hit()
        .wheel_passes_below()
        .child(find_row);

    // ---- Row 2: Replace (collapsible, editable docs only) ----
    if editable && find.replace_open {
        let doc_rep_key = doc_id.to_owned();
        let replace_field = text_input(&replace_snap, text_xs(weight::NORMAL))
            .key(replace_input_key(doc_id))
            .label("Replace with")
            .placeholder("Replace", t.fg_tertiary)
            .single_line()
            .align_y(Align::Center)
            .grow(1.0)
            .min_w(48.0)
            .h(26.0)
            .color(t.fg_primary)
            .caret(t.fg_primary, t.fg_accent.alpha(0.25))
            .on_edit(|st: &mut State| {
                let r = st.viewers.editor.find.replacement.clone();
                sync_edit_to_str(&mut st.viewers.editor.find.replace_edit, &r);
                &mut st.viewers.editor.find.replace_edit
            })
            .on_input_change(|st: &mut State, _tx: &mut Tx| {
                st.viewers.editor.find.replacement =
                    st.viewers.editor.find.replace_edit.text.clone();
            })
            .on_input_key(move |st: &mut State, ev: &KeyEvent, tx: &mut Tx| match ev.key {
                Key::Enter if ev.mods.cmd || ev.mods.ctrl => {
                    replace_all(st, &doc_rep_key, tx);
                    true
                }
                Key::Enter => {
                    replace_current(st, &doc_rep_key, tx);
                    true
                }
                Key::Escape => {
                    close_find(st, tx);
                    true
                }
                _ => false,
            });

        let replace_box = row()
            .key(format!("{base_key}/replace-box"))
            .grow(1.0)
            .min_w(0.0)
            .h(28.0)
            .px(8.0)
            .items_center()
            .radius(radius::MD)
            .fill(t.bg_page)
            .border(1.0, t.border_default)
            .child(replace_field);

        let doc_rep_one = doc_id.to_owned();
        let replace_one_btn = find_icon_btn(
            t,
            format!("{base_key}/replace-one"),
            "Replace (Enter)",
            icons::replace(14.0, t.fg_secondary),
            false,
            !has_matches,
            move |s, tx| replace_current(s, &doc_rep_one, tx),
        );

        let doc_rep_all = doc_id.to_owned();
        let replace_all_btn = find_icon_btn(
            t,
            format!("{base_key}/replace-all"),
            "Replace All (⌘Enter)",
            icons::replace_all(14.0, t.fg_secondary),
            false,
            !has_matches,
            move |s, tx| replace_all(s, &doc_rep_all, tx),
        );

        let replace_row = row()
            .key(format!("{base_key}/replace-row"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(4.0)
            .child(el().size(24.0, 24.0).shrink_by(0.0))
            .child(replace_box)
            .child(replace_one_btn)
            .child(replace_all_btn);

        card = card.child(replace_row);
    }

    Some(
        el().key(format!("{base_key}/host"))
            .pin(Some(10.0), Some(14.0), None, None)
            .paint_order(30)
            .child(apply_shadow_lg(card)),
    )
}
