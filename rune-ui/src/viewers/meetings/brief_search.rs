//! Searchable Briefs library view (`/meetings/briefs`).
//!
//! Direct port of `crates/desktop/ui/src/routes/meetings.briefs.tsx` and
//! `crates/desktop/ui/src/components/briefs/BriefSearch.tsx`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Color, Cursor, Cx, El, LoopSpec, ScrollSpec, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::theme::{radius, text_sm, text_xs, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, InputProps, button, button_with,
    input_with,
};
use crate::viewers::meetings::{brief_card, brief_editor, store};

/// Frozen seam signature: renders the `/meetings/briefs` searchable brief library.
pub fn view(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;
    let host_meetings = host.clone();

    // Shared Meetings / Briefs header with segmented tabs + "+ New brief" CTA.
    let header = row()
        .key("meetings/briefs/header")
        .w_full()
        .items_center()
        .gap(10.0)
        .px(16.0)
        .py(10.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .fill(t.background)
        .child(
            row()
                .items_center()
                .gap(2.0)
                .padding(2.0)
                .radius(radius::MD)
                .fill(t.bg_layer_2.alpha(0.5))
                .child(
                    row()
                        .key("meetings/tabs/meetings")
                        .items_center()
                        .px(10.0)
                        .h(26.0)
                        .radius(radius::SM)
                        .hover_fill(t.accent.alpha(0.5))
                        .cursor(Cursor::Pointer)
                        .press_on_return()
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            navigate_in_host(s, &host_meetings, "/meetings", tx);
                        })
                        .child(
                            text("Meetings")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.muted_foreground),
                        ),
                )
                .child(
                    row()
                        .key("meetings/tabs/briefs")
                        .items_center()
                        .px(10.0)
                        .h(26.0)
                        .radius(radius::SM)
                        .fill(t.bg_layer_1)
                        .child(
                            text("Briefs")
                                .font(text_xs(weight::SEMIBOLD))
                                .color(t.foreground),
                        ),
                ),
        )
        .child(spacer())
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::plus(13.0, t.primary_foreground),
                    text: "New brief".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm),
            )
            .key("meetings/briefs/new")
            .on_press(|s: &mut State, _tx: &mut Tx| {
                store::open_brief_editor(s, None);
            }),
        );

    // Search input row (≥ 2 chars runs `BriefSearch`, else `BriefList`).
    let has_query = !m.brief_query_edit.text.trim().is_empty();
    let search_input = input_with(
        cx,
        "meetings/briefs/search-input",
        &m.brief_query_edit,
        InputProps::default().placeholder("Search briefs by title, bullet, alias, or tag…"),
    )
    .on_edit(|s: &mut State| &mut s.viewers.meetings.brief_query_edit)
    .on_input_change(|s: &mut State, _tx: &mut Tx| {
        s.viewers.meetings.brief_query = s.viewers.meetings.brief_query_edit.text.clone();
        store::fetch_cached_briefs(s);
    });

    let mut search_row = row()
        .w_full()
        .items_center()
        .gap(8.0)
        .child(icons::search(14.0, t.muted_foreground))
        .child(search_input.grow(1.0).min_w(0.0));

    if has_query {
        search_row = search_row.child(
            button_with(
                cx,
                ButtonContent::Icon(icons::x(13.0, t.muted_foreground)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .a11y_label("Clear search"),
            )
            .key("meetings/briefs/clear-search")
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.brief_query.clear();
                s.viewers.meetings.brief_query_edit.clear();
                store::fetch_cached_briefs(s);
            }),
        );
    }

    // Tag filter strip (`all` + each tag).
    let mut tags_row = row().w_full().items_center().flex_wrap().gap(6.0);
    if !m.brief_tags.is_empty() {
        let all_active = m.brief_tag_filter.is_none();
        tags_row = tags_row.child(tag_chip(cx, "all", all_active, |s, _tx| {
            s.viewers.meetings.brief_tag_filter = None;
            store::fetch_cached_briefs(s);
        }));
        for tag in &m.brief_tags {
            let active = m.brief_tag_filter.as_deref() == Some(tag.as_str());
            let tv = tag.clone();
            tags_row = tags_row.child(tag_chip(cx, &format!("#{tag}"), active, move |s, _tx| {
                if s.viewers.meetings.brief_tag_filter.as_deref() == Some(tv.as_str()) {
                    s.viewers.meetings.brief_tag_filter = None;
                } else {
                    s.viewers.meetings.brief_tag_filter = Some(tv.clone());
                }
                store::fetch_cached_briefs(s);
            }));
        }
    }

    // Body grid (2 columns on wide viewports, 1 column on narrow).
    let (win_w, _) = cx.window_size();
    let two_cols = win_w >= 760.0;
    let highlight_id = m.brief_highlight_id.as_deref();

    let mut content = col()
        .w_full()
        .max_w(960.0)
        .gap(14.0)
        .padding(20.0)
        .child(search_row);

    if !m.brief_tags.is_empty() {
        content = content.child(tags_row);
    }

    if let Some(err) = &m.cached_briefs_error {
        content = content.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .padding(12.0)
                .radius(radius::MD)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border.alpha(0.5))
                .child(icons::circle_alert(14.0, t.status_danger_fg))
                .child(
                    text(err.clone())
                        .font(text_xs(weight::MEDIUM))
                        .color(t.status_danger_fg)
                        .grow(1.0),
                )
                .child(
                    button(cx, "Retry", ButtonVariant::Outline, ButtonSize::Xs)
                        .key("meetings/briefs/retry")
                        .on_press(|s: &mut State, _tx: &mut Tx| {
                            store::fetch_cached_briefs(s);
                        }),
                ),
        );
    } else if m.cached_briefs_loading && m.cached_briefs.is_empty() {
        content = content.child(
            row()
                .w_full()
                .items_center()
                .justify_center()
                .gap(8.0)
                .py(40.0)
                .child(
                    icons::loader_circle(16.0, t.muted_foreground)
                        .looping(LoopSpec::rotation(1.0).essential(true)),
                )
                .child(
                    text("Loading briefs…")
                        .font(text_sm(weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        );
    } else if m.cached_briefs.is_empty() {
        let empty_msg = if has_query || m.brief_tag_filter.is_some() {
            "No briefs match that filter."
        } else {
            "No cached briefs yet. Create one to surface key facts automatically during meetings."
        };
        content = content.child(
            col()
                .w_full()
                .items_center()
                .gap(10.0)
                .py(48.0)
                .child(
                    text(empty_msg)
                        .font(text_sm(weight::NORMAL))
                        .color(t.muted_foreground),
                )
                .child(
                    button(cx, "New brief", ButtonVariant::Outline, ButtonSize::Sm)
                        .key("meetings/briefs/empty-new")
                        .on_press(|s: &mut State, _tx: &mut Tx| {
                            store::open_brief_editor(s, None);
                        }),
                ),
        );
    } else if two_cols {
        let mut grid = col().w_full().gap(12.0);
        for chunk in m.cached_briefs.chunks(2) {
            let mut r = row().w_full().items_start().gap(12.0);
            for b in chunk {
                let hl = highlight_id == Some(b.id.as_str());
                r = r.child(
                    el().grow(1.0)
                        .min_w(0.0)
                        .child(brief_card::view_cached(s, cx, b, hl)),
                );
            }
            if chunk.len() == 1 {
                r = r.child(el().grow(1.0).min_w(0.0));
            }
            grid = grid.child(r);
        }
        content = content.child(grid);
    } else {
        let mut list = col().w_full().gap(10.0);
        for b in &m.cached_briefs {
            let hl = highlight_id == Some(b.id.as_str());
            list = list.child(brief_card::view_cached(s, cx, b, hl));
        }
        content = content.child(list);
    }

    col()
        .key("meetings/briefs/page")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.background)
        .child(header)
        .child(
            col()
                .key("meetings/briefs/scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .items_center()
                .scroll(ScrollSpec::vertical())
                .child(content),
        )
        .child(brief_editor::view_modal(s, cx))
}

fn tag_chip(
    cx: &Cx<State>,
    label: &str,
    active: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    row()
        .key(format!("meetings/briefs/tag/{label}"))
        .items_center()
        .px(9.0)
        .h(24.0)
        .radius(radius::FULL)
        .border(1.0, if active { t.primary } else { t.border })
        .fill(if active { t.primary } else { t.bg_layer_1 })
        .hover_fill(if active {
            t.primary.alpha(0.9)
        } else {
            t.accent.alpha(0.6)
        })
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(on_press)
        .child(
            text(label.to_owned())
                .font(text_xs(weight::MEDIUM))
                .color(if active {
                    t.primary_foreground
                } else {
                    t.muted_foreground
                }),
        )
}
