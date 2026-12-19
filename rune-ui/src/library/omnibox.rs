//! Library search & filter omnibox (`type:`, `project:`, `updated:`, `sub:` token chips).
//!
//! Ports `crates/desktop/ui/src/components/library/LibraryOmnibox.tsx`.
//!
//! INVARIANT: Secrets NEVER appear as tokens, chips, or suggestions in the Library omnibox.
//!
//! Owned by lane `library-ui`.

use std::collections::BTreeSet;

use rune::{
    Align, Color, Cursor, Cx, El, EscapeBand, Key, KeyEvent, ScrollSpec, Side, TextEdit, Tx, col,
    el, row, spacer, text, text_input,
};

use crate::app::State;
use crate::icons;
use crate::library::filter::{self, FilterToken, OmniboxSuggestion};
use crate::library::sources_registry::{self, LibraryItemType};
use crate::theme::{text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::{OVERLAY_POPOVERS, apply_shadow_lg, control_ring_color, popover_transition};

pub const OMNIBOX_BOX_KEY: &str = "library/omnibox-box";
pub const OMNIBOX_INPUT_KEY: &str = "library/omnibox-input";
pub const OMNIBOX_DROPDOWN_KEY: &str = "library/omnibox-dropdown";

#[derive(Default)]
pub struct OmniboxState {
    pub draft: String,
    pub focused: bool,
    pub dropdown_open: bool,
    pub active_suggestion: usize,
    pub(crate) edit: TextEdit,
    pub(crate) dismissed: bool,
}

/// Set the omnibox input text & caret to `text`, keeping `draft`, `edit`, and `ui.free_text` in sync.
pub fn set_draft(s: &mut State, value: String) {
    let len = value.len();
    s.library.omnibox.edit.text = value.clone();
    s.library.omnibox.edit.anchor = len;
    s.library.omnibox.edit.focus = len;
    s.library.omnibox.draft = value.clone();
    s.library.ui.free_text = value;
}

/// Focus the omnibox input and open its suggestion dropdown.
pub fn focus_omnibox(s: &mut State, tx: &mut Tx) {
    s.library.omnibox.focused = true;
    s.library.omnibox.dismissed = false;
    s.library.omnibox.dropdown_open = true;
    s.library.omnibox.active_suggestion = 0;
    tx.focus(OMNIBOX_INPUT_KEY, false);
}

/// Clear all tokens and free text, resetting selection and refocusing the omnibox.
pub fn clear_all(s: &mut State, tx: &mut Tx) {
    s.library.ui.tokens.clear();
    s.library.ui.selected_index = None;
    set_draft(s, String::new());
    s.library.omnibox.active_suggestion = 0;
    s.library.omnibox.dismissed = false;
    tx.focus(OMNIBOX_INPUT_KEY, false);
}

/// Collect sorted unique project names from workspace projects and loaded library items.
pub(crate) fn collect_project_names(s: &State) -> Vec<String> {
    let mut set = BTreeSet::new();
    for p in &s.pickers.projects {
        if p.status != "archived" && !p.name.trim().is_empty() {
            set.insert(p.name.clone());
        }
    }
    for st in s.library.items.by_source.values() {
        for r in &st.rows {
            if let Some(proj) = &r.project {
                if !proj.trim().is_empty() {
                    set.insert(proj.clone());
                }
            }
        }
    }
    set.into_iter().collect()
}

/// Prune any `FilterToken::Sub` that no longer belongs to any currently active `FilterToken::Type`.
pub(crate) fn prune_orphan_sub_tokens(tokens: &mut Vec<FilterToken>) {
    let active_types: Vec<LibraryItemType> = tokens
        .iter()
        .filter_map(|t| match t {
            FilterToken::Type(ty) => Some(*ty),
            _ => None,
        })
        .collect();
    if active_types.is_empty() {
        tokens.retain(|t| !matches!(t, FilterToken::Sub(_)));
        return;
    }
    let valid_subs: BTreeSet<&'static str> = sources_registry::all_sources()
        .iter()
        .filter(|src| active_types.contains(&src.item_type()))
        .flat_map(|src| src.sub_types().iter().map(|st| st.value))
        .collect();
    tokens.retain(|t| match t {
        FilterToken::Sub(sub) => valid_subs.contains(sub.as_str()),
        _ => true,
    });
}

/// Toggle or replace a single [`FilterToken`] in `tokens`.
pub(crate) fn toggle_or_set_token(tokens: &mut Vec<FilterToken>, token: FilterToken) {
    match &token {
        FilterToken::Type(_) => {
            if let Some(idx) = tokens.iter().position(|t| t == &token) {
                tokens.remove(idx);
                prune_orphan_sub_tokens(tokens);
            } else {
                tokens.push(token);
            }
        }
        FilterToken::Sub(_) => {
            if let Some(idx) = tokens.iter().position(|t| t == &token) {
                tokens.remove(idx);
            } else {
                tokens.push(token);
            }
        }
        FilterToken::Project(_) => {
            if let Some(idx) = tokens.iter().position(|t| t == &token) {
                tokens.remove(idx);
            } else {
                tokens.retain(|t| !matches!(t, FilterToken::Project(_)));
                tokens.push(token);
            }
        }
        FilterToken::Updated(_) => {
            if let Some(idx) = tokens.iter().position(|t| t == &token) {
                tokens.remove(idx);
            } else {
                tokens.retain(|t| !matches!(t, FilterToken::Updated(_)));
                tokens.push(token);
            }
        }
    }
}

fn merge_parsed_tokens(tokens: &mut Vec<FilterToken>, parsed: Vec<FilterToken>) {
    for tok in parsed {
        match &tok {
            FilterToken::Type(_) | FilterToken::Sub(_) => {
                if !tokens.contains(&tok) {
                    tokens.push(tok);
                }
            }
            FilterToken::Project(_) => {
                tokens.retain(|t| !matches!(t, FilterToken::Project(_)));
                tokens.push(tok);
            }
            FilterToken::Updated(_) => {
                tokens.retain(|t| !matches!(t, FilterToken::Updated(_)));
                tokens.push(tok);
            }
        }
    }
}

/// Strip the trailing partial token word (e.g. `"foo type:no"` -> `"foo "`, `"type:no"` -> `""`).
fn strip_trailing_word(input: &str) -> String {
    let trimmed_end = input.trim_end();
    if trimmed_end.is_empty() {
        return String::new();
    }
    match trimmed_end.rfind(char::is_whitespace) {
        Some(idx) => trimmed_end[..=idx].to_owned(),
        None => String::new(),
    }
}

/// Replace the trailing partial word with `prefix` (e.g. `"foo ty"` + `"type:"` -> `"foo type:"`).
fn replace_trailing_word(input: &str, prefix: &str) -> String {
    if input.ends_with(char::is_whitespace) || input.is_empty() {
        format!("{input}{prefix}")
    } else {
        match input.rfind(char::is_whitespace) {
            Some(idx) => format!("{}{prefix}", &input[..=idx]),
            None => prefix.to_owned(),
        }
    }
}

fn current_suggestions(s: &State) -> Vec<OmniboxSuggestion> {
    let projects = collect_project_names(s);
    // Strict invariant: `LibraryItemType::ALL` never contains secrets.
    filter::get_omnibox_suggestions(
        &s.library.omnibox.draft,
        &s.library.ui.tokens,
        LibraryItemType::ALL,
        &projects,
    )
}

fn apply_suggestion(s: &mut State, suggestion: OmniboxSuggestion, tx: &mut Tx) {
    match suggestion {
        OmniboxSuggestion::Prefix { insert, .. } => {
            let next = replace_trailing_word(&s.library.omnibox.edit.text, insert);
            set_draft(s, next);
            s.library.omnibox.active_suggestion = 0;
            s.library.omnibox.dismissed = false;
            s.library.omnibox.dropdown_open = true;
        }
        OmniboxSuggestion::Token { token, .. } => {
            toggle_or_set_token(&mut s.library.ui.tokens, token);
            let remaining = strip_trailing_word(&s.library.omnibox.edit.text);
            set_draft(s, remaining);
            s.library.ui.selected_index = None;
            s.library.omnibox.active_suggestion = 0;
            s.library.omnibox.dismissed = false;
            s.library.omnibox.dropdown_open = true;
        }
    }
    tx.focus(OMNIBOX_INPUT_KEY, false);
}

fn handle_input_change(s: &mut State) {
    let next = s.library.omnibox.edit.text.clone();
    s.library.omnibox.dismissed = false;
    s.library.omnibox.dropdown_open = true;
    s.library.omnibox.active_suggestion = 0;
    s.library.ui.selected_index = None;

    // Space-triggered token completion: e.g. typing `type:note ` turns into a removable chip.
    if next.ends_with(' ') && next.trim().contains(':') {
        let parsed = filter::parse_filter_input(&next);
        if !parsed.tokens.is_empty() {
            merge_parsed_tokens(&mut s.library.ui.tokens, parsed.tokens);
            let rem = if parsed.free_text.is_empty() {
                String::new()
            } else {
                format!("{} ", parsed.free_text)
            };
            set_draft(s, rem);
            return;
        }
    }

    s.library.omnibox.draft = next.clone();
    s.library.ui.free_text = next;
}

/// Key handler for the omnibox input (invoked via `.on_input_key` and `unified_library::on_key`).
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    // Global `/` shortcut when no text input is focused: focus the omnibox.
    if !tx.text_focused()
        && !k.mods.cmd
        && !k.mods.ctrl
        && !k.mods.alt
        && matches!(&k.key, Key::Text(ch) if ch == "/")
    {
        focus_omnibox(s, tx);
        return true;
    }

    if !s.library.omnibox.focused {
        return false;
    }

    let suggestions = current_suggestions(s);
    let dropdown_visible =
        s.library.omnibox.dropdown_open && !s.library.omnibox.dismissed && !suggestions.is_empty();

    match &k.key {
        Key::Down if !k.mods.cmd && !k.mods.ctrl => {
            if !suggestions.is_empty() {
                if !dropdown_visible {
                    s.library.omnibox.dismissed = false;
                    s.library.omnibox.dropdown_open = true;
                    s.library.omnibox.active_suggestion = 0;
                } else {
                    s.library.omnibox.active_suggestion =
                        (s.library.omnibox.active_suggestion + 1) % suggestions.len();
                }
                return true;
            }
            false
        }
        Key::Up if !k.mods.cmd && !k.mods.ctrl => {
            if dropdown_visible {
                let len = suggestions.len();
                s.library.omnibox.active_suggestion =
                    (s.library.omnibox.active_suggestion + len - 1) % len;
                return true;
            }
            false
        }
        Key::Tab if !k.mods.shift && !k.mods.cmd && !k.mods.ctrl => {
            if dropdown_visible {
                let idx = s
                    .library
                    .omnibox
                    .active_suggestion
                    .min(suggestions.len() - 1);
                apply_suggestion(s, suggestions[idx].clone(), tx);
                return true;
            }
            false
        }
        Key::Enter if !k.mods.cmd && !k.mods.ctrl => {
            if dropdown_visible {
                let idx = s
                    .library
                    .omnibox
                    .active_suggestion
                    .min(suggestions.len() - 1);
                apply_suggestion(s, suggestions[idx].clone(), tx);
                return true;
            }
            // Commit any typed complete token like `type:deck` on Enter even if dropdown was dismissed.
            let raw = s.library.omnibox.edit.text.clone();
            if raw.contains(':') {
                let parsed = filter::parse_filter_input(&raw);
                if !parsed.tokens.is_empty() {
                    merge_parsed_tokens(&mut s.library.ui.tokens, parsed.tokens);
                    set_draft(s, parsed.free_text);
                    s.library.ui.selected_index = None;
                    return true;
                }
            }
            false
        }
        Key::Backspace if !k.mods.cmd && !k.mods.ctrl && !k.mods.alt => {
            if s.library.omnibox.edit.text.is_empty() && !s.library.ui.tokens.is_empty() {
                let popped = s.library.ui.tokens.pop();
                if matches!(popped, Some(FilterToken::Type(_))) {
                    prune_orphan_sub_tokens(&mut s.library.ui.tokens);
                }
                s.library.ui.selected_index = None;
                s.library.omnibox.active_suggestion = 0;
                return true;
            }
            false
        }
        Key::Escape => {
            if s.library.omnibox.dropdown_open && !s.library.omnibox.dismissed {
                s.library.omnibox.dropdown_open = false;
                s.library.omnibox.dismissed = true;
                return true;
            }
            if !s.library.omnibox.edit.text.is_empty() {
                set_draft(s, String::new());
                s.library.ui.selected_index = None;
                return true;
            }
            s.library.omnibox.focused = false;
            tx.blur();
            true
        }
        _ => false,
    }
}

fn split_token_display(token: &FilterToken) -> (&'static str, String) {
    match token {
        FilterToken::Type(ty) => ("type:", ty.token().to_owned()),
        FilterToken::Sub(sub) => ("sub:", sub.clone()),
        FilterToken::Project(p) => {
            let val = if p.contains(' ') {
                format!("\"{p}\"")
            } else {
                p.clone()
            };
            ("project:", val)
        }
        FilterToken::Updated(win) => ("updated:", win.label()),
    }
}

/// Frozen seam: render the Library omnibox (token chips, search input, clear button, portaled suggestions).
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let ring = control_ring_color(t, dark, false);
    let tokens = &s.library.ui.tokens;
    let focused = s.library.omnibox.focused;
    let has_content = !tokens.is_empty() || !s.library.omnibox.edit.text.is_empty();

    let mut box_row = row()
        .key(OMNIBOX_BOX_KEY)
        .w_full()
        .min_w(0.0)
        .min_h(36.0)
        .flex_wrap()
        .items_center()
        .gap(6.0)
        .px(10.0)
        .py(4.0)
        .radius(10.0)
        .fill(t.bg_layer_1)
        .border(
            1.0,
            if focused {
                t.border_strong
            } else {
                t.border_default
            },
        )
        .hover_border(t.border_strong)
        .cursor(Cursor::Text)
        .on_press(|s: &mut State, tx: &mut Tx| {
            focus_omnibox(s, tx);
        })
        .child(icons::search(14.0, t.fg_tertiary).shrink_by(0.0));

    if focused {
        box_row = box_row.box_shadow(rune::Shadow {
            x: 0.0,
            y: 0.0,
            blur: 0.0,
            spread: 2.0,
            color: ring.alpha(0.35),
            inset: false,
        });
    }

    // Removable token chips (`type:`, `sub:`, `project:`, `updated:`)
    for (idx, token) in tokens.iter().enumerate() {
        let (prefix, value) = split_token_display(token);
        let formatted = filter::format_token(token);
        let remove_idx = idx;
        let remove_btn = el()
            .key(format!("library/omnibox-chip-rm/{idx}"))
            .w(16.0)
            .h(16.0)
            .center()
            .radius(4.0)
            .hover_fill(t.fg_accent.alpha(0.20))
            .press_fill(t.fg_accent.alpha(0.30))
            .cursor(Cursor::Pointer)
            .label(format!("Remove {formatted}"))
            .child(icons::x(11.0, t.fg_accent.alpha(0.85)))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if remove_idx < s.library.ui.tokens.len() {
                    let removed = s.library.ui.tokens.remove(remove_idx);
                    if matches!(removed, FilterToken::Type(_)) {
                        prune_orphan_sub_tokens(&mut s.library.ui.tokens);
                    }
                    s.library.ui.selected_index = None;
                }
                tx.focus(OMNIBOX_INPUT_KEY, false);
            });

        let chip = row()
            .key(format!("library/omnibox-chip/{idx}/{prefix}{value}"))
            .h(24.0)
            .shrink_by(0.0)
            .items_center()
            .gap(2.0)
            .px(6.0)
            .radius(6.0)
            .fill(t.fg_accent.alpha(0.10))
            .border(1.0, t.fg_accent.alpha(0.30))
            .child(
                text(prefix)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_secondary)
                    .shrink_by(0.0),
            )
            .child(
                text(value)
                    .font(text_xs_mono(weight::MEDIUM))
                    .color(t.fg_accent)
                    .shrink_by(0.0),
            )
            .child(remove_btn);

        box_row = box_row.child(chip);
    }

    let placeholder_text = if tokens.is_empty() {
        "Search library or type: / project: / updated:…"
    } else {
        "Add filter or search…"
    };

    let input = text_input(
        &s.library.omnibox.edit,
        text_px(13.0, 18.0, weight::NORMAL),
    )
    .key(OMNIBOX_INPUT_KEY)
    .single_line()
    .align_y(Align::Center)
    .grow(1.0)
    .min_w(120.0)
    .h(26.0)
    .fill(Color::TRANSPARENT)
    .color(t.fg_primary)
    .caret(t.fg_primary, t.fg_accent.alpha(0.25))
    .placeholder(placeholder_text, t.fg_tertiary)
    .label("Search and filter library")
    .on_edit(|s: &mut State| &mut s.library.omnibox.edit)
    .on_focus_change(|s: &mut State, is_focused: bool, _tx: &mut Tx| {
        s.library.omnibox.focused = is_focused;
        if is_focused {
            s.library.omnibox.dismissed = false;
            s.library.omnibox.dropdown_open = true;
        } else {
            s.library.omnibox.dropdown_open = false;
        }
    })
    .on_input_change(|s: &mut State, _tx: &mut Tx| {
        handle_input_change(s);
    })
    .on_input_key(|s: &mut State, k: &KeyEvent, tx: &mut Tx| on_key(s, k, tx));

    box_row = box_row.child(input);

    if has_content {
        let clear_btn = el()
            .key("library/omnibox-clear")
            .w(22.0)
            .h(22.0)
            .shrink_by(0.0)
            .center()
            .radius(6.0)
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_2)
            .cursor(Cursor::Pointer)
            .label("Clear filters")
            .help("Clear filters")
            .child(icons::x(13.0, t.fg_tertiary))
            .on_press(|s: &mut State, tx: &mut Tx| {
                clear_all(s, tx);
            });
        box_row = box_row.child(clear_btn);
    }

    let root = el()
        .key("library/omnibox-root")
        .grow(1.0)
        .min_w(160.0)
        .child(box_row);

    // Floating suggestion dropdown portaled into OVERLAY_POPOVERS while focused & open.
    let suggestions = if focused && s.library.omnibox.dropdown_open && !s.library.omnibox.dismissed
    {
        current_suggestions(s)
    } else {
        Vec::new()
    };

    if suggestions.is_empty() {
        return root;
    }

    let active_idx = s
        .library
        .omnibox
        .active_suggestion
        .min(suggestions.len().saturating_sub(1));

    let mut list = col()
        .key("library/omnibox-suggestions")
        .w_full()
        .max_h(232.0)
        .py(4.0)
        .px(4.0)
        .gap(2.0)
        .scroll(ScrollSpec::default());

    for (idx, suggestion) in suggestions.into_iter().enumerate() {
        let is_active = idx == active_idx;
        let (key_id, primary_label, secondary_hint, checked) = match &suggestion {
            OmniboxSuggestion::Prefix {
                key, label, hint, ..
            } => (
                format!("prefix/{key}"),
                (*label).to_owned(),
                (*hint).to_owned(),
                false,
            ),
            OmniboxSuggestion::Token {
                label,
                description,
                active,
                ..
            } => (
                format!("token/{idx}/{label}"),
                label.clone(),
                description.clone(),
                *active,
            ),
        };

        let mut item = row()
            .key(format!("library/omnibox-sug/{key_id}"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(8.0)
            .py(6.0)
            .radius(7.0)
            .fill(if is_active {
                t.bg_layer_2
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_2)
            .cursor(Cursor::Pointer)
            .child(
                text(primary_label)
                    .font(text_xs_mono(weight::MEDIUM))
                    .color(t.fg_primary)
                    .truncate()
                    .min_w(0.0),
            )
            .child(spacer())
            .child(
                text(secondary_hint)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .truncate()
                    .shrink_by(0.0),
            );

        if checked {
            item = item.child(icons::check(13.0, t.fg_accent).shrink_by(0.0));
        }

        let sug_clone = suggestion.clone();
        item = item.on_press(move |s: &mut State, tx: &mut Tx| {
            apply_suggestion(s, sug_clone.clone(), tx);
        });

        list = list.child(item);
    }

    let footer = row()
        .key("library/omnibox-footer")
        .w_full()
        .items_center()
        .gap(10.0)
        .px(10.0)
        .py(6.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(
            text("↑↓ navigate")
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(
            text("Tab / Enter accept")
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(
            text("Backspace remove")
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(
            text("Esc close")
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );

    let dropdown_surface = apply_shadow_lg(
        col()
            .key(OMNIBOX_DROPDOWN_KEY)
            .min_w(320.0)
            .max_w(480.0)
            .radius(12.0)
            .fill(t.bg_elevated)
            .border(1.0, t.border_default)
            .escape_band(EscapeBand::POPOVER)
            .anchored(OMNIBOX_BOX_KEY, Side::Bottom, Align::Start, 6.0)
            .transition(popover_transition(Side::Bottom))
            .child(list)
            .child(footer),
    );

    root.portal(OVERLAY_POPOVERS, dropdown_surface)
}
