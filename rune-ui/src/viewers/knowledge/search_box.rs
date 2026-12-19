//! Knowledge debounced search box (`WakeKey::KNOWLEDGE_SEARCH`) + rail action toolbar
//! (Sync from disk, Changed by dreaming, History, New document) and FTS hit results list.
//!
//! Ports `crates/desktop/ui/src/components/knowledge/SearchBox.tsx` and the rail actions from
//! `Explorer.tsx`.
//!
//! Owned by lane `viewer-knowledge`.

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, ScrollSpec, Tx, col, el, row, text, text_input,
};

use crate::app::State;
use crate::icons;
use crate::library::router::ViewHost;
use crate::theme::{text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::tooltip::tooltip;

use super::status::{status_badge, type_badge};
use super::{SEARCH_MIN_LEN, clear_search, on_search_input_changed, open_doc, open_history_sheet, open_new_dialog, run_sync};

/// True when the debounced query has reached `SEARCH_MIN_LEN` (3+ chars), replacing the tree
/// with search results (`SearchBox.tsx:29`).
pub fn is_searching(s: &State) -> bool {
    s.viewers.knowledge.search_debounced.len() >= SEARCH_MIN_LEN
}

/// Renders the rail's 44 px `SectionRow` containing the rounded search input and the four
/// Explorer actions (`Sync from disk`, `Changed by dreaming`, `History`, `New document`),
/// plus the `"3+ characters"` hint when the user has typed 1–2 chars.
///
/// Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>) -> El`.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let k = &s.viewers.knowledge;
    let trimmed_len = k.search_query.trim().len();
    let short_hint = trimmed_len > 0 && trimmed_len < SEARCH_MIN_LEN;
    let has_text = !k.search_query.is_empty();

    let mut search_field = text_input(&k.search_edit, text_sm(weight::NORMAL))
        .key("knowledge/search/input")
        .single_line()
        .align_y(Align::Center)
        .grow(1.0)
        .min_w(0.0)
        .h(36.0)
        .color(t.foreground)
        .placeholder("Search", t.fg_tertiary)
        .caret(t.foreground, t.primary.alpha(0.25))
        .label("Search knowledge documents")
        .on_edit(|st: &mut State| &mut st.viewers.knowledge.search_edit)
        .on_input_change(|st: &mut State, tx: &mut Tx| {
            on_search_input_changed(st, tx);
        })
        .on_submit(|st: &mut State, tx: &mut Tx| {
            if let Some(first) = st.viewers.knowledge.search_hits.first() {
                let id = first.meta.id.clone();
                let host = st.viewers.knowledge.active_host.clone();
                open_doc(st, &id, &host, tx);
            }
        })
        .on_input_key(|st: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Escape {
                clear_search(st, tx);
                true
            } else {
                false
            }
        });

    if !has_text {
        search_field = search_field.pr(8.0);
    }

    let mut input_box = row()
        .key("knowledge/search/box")
        .grow(1.0)
        .min_w(0.0)
        .h(36.0)
        .pl(8.0)
        .pr(4.0)
        .gap(6.0)
        .items_center()
        .radius(10.0)
        .fill(t.layer_2)
        .child(icons::search(15.0, t.fg_tertiary))
        .child(search_field);

    if has_text {
        input_box = input_box.child(
            el().key("knowledge/search/clear")
                .role("button")
                .label("Clear search")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .size(22.0, 22.0)
                .center()
                .radius(6.0)
                .hover_fill(t.layer_3)
                .on_press(|st: &mut State, tx: &mut Tx| clear_search(st, tx))
                .child(icons::x(12.0, t.fg_tertiary)),
        );
    }

    let sync_btn = rail_action_btn(
        cx,
        "knowledge/rail/sync",
        "Sync from disk",
        icons::refresh_cw(15.0, if k.syncing { t.fg_accent } else { t.foreground }),
        k.syncing,
        false,
        |st: &mut State, _tx: &mut Tx| run_sync(st, true),
    );

    let dreaming_btn = rail_action_btn(
        cx,
        "knowledge/rail/dreaming",
        "Changed by dreaming",
        icons::moon(15.0, t.foreground),
        false,
        k.dreaming_only,
        |st: &mut State, _tx: &mut Tx| {
            st.viewers.knowledge.dreaming_only = !st.viewers.knowledge.dreaming_only;
            super::rebuild_tree_rows(&mut st.viewers.knowledge);
        },
    );

    let history_btn = rail_action_btn(
        cx,
        "knowledge/rail/history",
        "History",
        icons::history(15.0, t.foreground),
        false,
        k.history_open && k.history_scope.is_none(),
        |st: &mut State, _tx: &mut Tx| {
            open_history_sheet(st, None, None);
        },
    );

    let new_btn = rail_action_btn(
        cx,
        "knowledge/rail/new",
        "New document",
        icons::plus(15.0, t.foreground),
        false,
        false,
        |st: &mut State, tx: &mut Tx| {
            open_new_dialog(st, "", "", tx);
        },
    );

    let header_row = row()
        .key("knowledge/search/row")
        .w_full()
        .h(44.0)
        .px(12.0)
        .gap(4.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(input_box)
        .child(sync_btn)
        .child(dreaming_btn)
        .child(history_btn)
        .child(new_btn);

    let mut out = col().key("knowledge/search").w_full();
    out = out.child(header_row);
    if short_hint {
        out = out.child(
            el().key("knowledge/search/short-hint")
                .w_full()
                .px(16.0)
                .pt(4.0)
                .child(
                    text("3+ characters")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    }
    out
}

/// Renders the scrollable FTS search hit list when `is_searching(s)` is true (`SearchBox.tsx:61-90`).
pub fn view_results(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let t = tok(cx);
    let k = &s.viewers.knowledge;

    if let Some(ref err) = k.search_error {
        return col()
            .key("knowledge/search/error")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(12.0)
            .py(8.0)
            .child(
                text(err.as_str())
                    .font(text_sm(weight::NORMAL))
                    .color(t.danger)
                    .wrap(),
            );
    }

    if k.searching && k.search_hits.is_empty() {
        return col()
            .key("knowledge/search/loading")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(12.0)
            .py(10.0)
            .child(
                text("Searching…")
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
    }

    if k.search_hits.is_empty() {
        return col()
            .key("knowledge/search/empty")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(12.0)
            .py(10.0)
            .child(
                text("No matches")
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
    }

    let mut list = col()
        .key("knowledge/search/results")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(6.0)
        .py(4.0)
        .gap(2.0)
        .scroll(ScrollSpec::default());

    for hit in &k.search_hits {
        let id = hit.meta.id.clone();
        let active = k.selected_path.as_deref() == Some(id.as_str());
        let title = if hit.meta.title.trim().is_empty() {
            id.clone()
        } else {
            hit.meta.title.clone()
        };

        let mut top_row = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .child(
                text(title)
                    .font(text_sm(weight::NORMAL))
                    .color(t.foreground)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
        if let Some(sb) = status_badge(cx, &hit.meta) {
            top_row = top_row.child(sb);
        }
        top_row = top_row.child(type_badge(cx, &hit.meta.r#type));

        let host_c = host.clone();
        let id_press = id.clone();
        let mut item = col()
            .key(format!("knowledge/hit/{id}"))
            .role("button")
            .label(id.clone())
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .w_full()
            .px(10.0)
            .py(8.0)
            .gap(2.0)
            .radius(10.0)
            .fill(if active { t.layer_3 } else { Color::TRANSPARENT })
            .hover_fill(if active { t.layer_3 } else { t.layer_2 })
            .on_press(move |st: &mut State, tx: &mut Tx| {
                open_doc(st, &id_press, &host_c, tx);
            })
            .child(top_row)
            .child(
                text(id)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .truncate()
                    .w_full(),
            );

        if !hit.snippet.trim().is_empty() {
            item = item.child(
                text(hit.snippet.trim().to_owned())
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap()
                    .w_full(),
            );
        }

        list = list.child(item);
    }

    list
}

fn rail_action_btn(
    cx: &Cx<State>,
    key: &str,
    label: &str,
    icon: El,
    disabled: bool,
    pressed: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let mut btn = button_with(
        cx,
        ButtonContent::Icon(icon),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
            .key(key)
            .disabled(disabled)
            .a11y_label(label),
    )
    .on_press(on_press);

    if pressed {
        btn = btn.fill(t.layer_3);
    }

    tooltip(btn, label)
}
