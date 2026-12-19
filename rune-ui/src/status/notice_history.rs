//! `NoticeHistory` popover: filter chips, timestamped (`HH:MM`) notice list, sticky
//! action/cancel buttons, per-row dismiss, and "Clear all".
//!
//! Lane: `status-bar`.
//! React source: `crates/desktop/ui/src/components/status/NoticeHistory.tsx`.

#![allow(dead_code)]

use rune::{Align, Color, Cursor, Cx, El, ScrollSpec, Side, TextStyle, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::status::model::hhmm;
use crate::status::parts::{
    act_notice, close_notice, icon_close_button, kind_tag, status_mono_style, status_text_style,
};
use crate::status::store::{self, NoticeFilter};
use crate::status::{NoticeItem, NoticeKind, StatusPopover};
use crate::theme::{font, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::popover::{PopoverAnchor, PopoverProps, popover_portal};

const POPOVER_KEY: &str = "status/notice-history";

/// Anchor element key on the `StatusBar` root that `NoticeHistory` attaches to.
pub const BAR_ANCHOR_KEY: &str = "status/bar";

/// Render the portaled `NoticeHistory` popover anchored above the bottom `StatusBar`.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let open = s.status.active_popover == Some(StatusPopover::NoticeHistory);
    if !open {
        return el().key("status/notice-history/host");
    }
    let (_, win_h) = cx.window_size();
    let max_h = (win_h * 0.7).min(420.0).max(160.0);

    let content = build_popover_body(s, cx, max_h);

    popover_portal(
        cx,
        POPOVER_KEY,
        open,
        content,
        PopoverProps::default()
            .anchor(PopoverAnchor::Key(BAR_ANCHOR_KEY.to_string()))
            .side(Side::Top)
            .align(Align::End)
            .side_offset(4.0)
            .width(Some(340.0))
            .max_height(max_h)
            .padding(0.0)
            .a11y_label("Recent notices")
            .on_close(|s, _tx| {
                store::close_all_status_popovers(s);
            }),
    )
}

fn build_popover_body(s: &State, cx: &Cx<State>, max_h: f32) -> El {
    let t = tok(cx);
    let total = s.status.notices.len();
    let filter = store::notice_filter();

    // Header: "Recent" + count + "Clear all"
    let header = row()
        .key("status/nh-header")
        .w_full()
        .min_w(0.0)
        .h(34.0)
        .px(12.0)
        .gap(6.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            text("Recent")
                .font(TextStyle::new(12.0, weight::SEMIBOLD).lh(16.0).family(font::SANS))
                .color(t.popover_foreground)
                .unselectable(),
        )
        .child(if total > 0 {
            text(total.to_string())
                .font(status_mono_style(weight::MEDIUM))
                .font_features([(*b"tnum", 1)])
                .color(t.muted_foreground)
                .unselectable()
        } else {
            el().size(0.0, 0.0).a11y_hidden()
        })
        .child(spacer())
        .child(clear_all_button(cx, total == 0));

    // Filter chips strip
    let filters = build_filter_bar(s, cx, filter);

    // Scrollable body
    let list_max_h = (max_h - 68.0).max(80.0);
    let list = notice_list(s, cx, filter, list_max_h);

    col()
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .children(vec![header, filters, list])
}

fn clear_all_button(cx: &Cx<State>, disabled: bool) -> El {
    let t = tok(cx);
    let mut btn = row()
        .key("status/nh-clear")
        .role("button")
        .label("Clear all notices")
        .h(20.0)
        .px(6.0)
        .items_center()
        .shrink_by(0.0)
        .radius(4.0)
        .focusable(!disabled)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .child(
            text("Clear all")
                .font(status_text_style(weight::MEDIUM))
                .color(if disabled {
                    t.muted_foreground.alpha(0.45)
                } else {
                    t.muted_foreground
                })
                .unselectable(),
        );

    if !disabled {
        btn = btn
            .hover_fill(t.accent)
            .press_fill(t.accent)
            .press_on_return()
            .focus_ring(1.5, 0.0, t.ring)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                store::clear_notices(s);
            });
    }
    btn
}

fn build_filter_bar(s: &State, cx: &Cx<State>, active: NoticeFilter) -> El {
    let t = tok(cx);
    let specs: [(NoticeFilter, &'static str, Option<NoticeKind>); 6] = [
        (NoticeFilter::All, "All", None),
        (NoticeFilter::Error, "Errors", Some(NoticeKind::Error)),
        (NoticeFilter::Warn, "Warn", Some(NoticeKind::Warn)),
        (NoticeFilter::Done, "Done", Some(NoticeKind::Done)),
        (NoticeFilter::Info, "Info", Some(NoticeKind::Info)),
        (NoticeFilter::Progress, "Working", Some(NoticeKind::Progress)),
    ];

    let mut chips: Vec<El> = Vec::with_capacity(specs.len());
    for (f, label, kind_opt) in specs {
        let count = match kind_opt {
            None => s.status.notices.len(),
            Some(k) => s.status.notices.iter().filter(|n| n.kind == k).count(),
        };
        let is_active = active == f;
        let text_label = if count > 0 && kind_opt.is_some() {
            format!("{label} {count}")
        } else {
            label.to_string()
        };

        chips.push(
            row()
                .key(format!("status/nh-filter/{label}"))
                .role("button")
                .label(format!("Filter notices: {label}"))
                .h(20.0)
                .px(6.0)
                .items_center()
                .shrink_by(0.0)
                .radius(4.0)
                .fill(if is_active {
                    t.accent
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(t.accent.alpha(0.75))
                .press_fill(t.accent)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .focus_ring(1.5, 0.0, t.ring)
                .on_press(move |_s: &mut State, _tx: &mut Tx| {
                    store::set_notice_filter(f);
                })
                .child(
                    text(text_label)
                        .font(TextStyle::new(
                            10.5,
                            if is_active {
                                weight::SEMIBOLD
                            } else {
                                weight::NORMAL
                            },
                        )
                        .lh(14.0)
                        .family(font::SANS))
                        .font_features([(*b"tnum", 1)])
                        .color(if is_active {
                            t.popover_foreground
                        } else {
                            t.muted_foreground
                        })
                        .unselectable(),
                ),
        );
    }

    row()
        .key("status/nh-filters")
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(5.0)
        .gap(3.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .children(chips)
}

/// Render the scrollable list of notices (`NoticeHistory.tsx:NoticeList`).
pub fn notice_list(s: &State, cx: &Cx<State>, filter: NoticeFilter, max_h: f32) -> El {
    let t = tok(cx);
    let filtered: Vec<&NoticeItem> = s
        .status
        .notices
        .iter()
        .filter(|n| filter.matches(n.kind))
        .collect();

    if filtered.is_empty() {
        let empty_msg = if s.status.notices.is_empty() {
            "Nothing yet"
        } else {
            "No matching notices"
        };
        return col()
            .key("status/nh-empty")
            .w_full()
            .py(28.0)
            .px(12.0)
            .items_center()
            .justify_center()
            .child(
                text(empty_msg)
                    .font(TextStyle::new(12.0, weight::NORMAL).lh(16.0).family(font::SANS))
                    .color(t.muted_foreground)
                    .unselectable(),
            );
    }

    let count = filtered.len();
    let mut rows: Vec<El> = Vec::with_capacity(count);
    for (idx, item) in filtered.into_iter().enumerate() {
        rows.push(render_notice_row(s, cx, item, idx + 1 < count));
    }

    col()
        .key("status/nh-list")
        .w_full()
        .min_w(0.0)
        .max_h(max_h)
        .scroll(ScrollSpec { stick_bottom: false })
        .children(rows)
}

fn render_notice_row(s: &State, cx: &Cx<State>, item: &NoticeItem, has_divider: bool) -> El {
    let t = tok(cx);
    let active = store::is_notice_active(s, &item.id);
    let sticky = item.kind == NoticeKind::Progress
        || item.action_label.is_some()
        || item.cancel_label.is_some();

    let mut top_children: Vec<El> = Vec::with_capacity(4);
    top_children.push(kind_tag(cx, item.kind));
    top_children.push(
        text(hhmm(item.created_ms))
            .font(TextStyle::new(10.0, weight::NORMAL).lh(14.0).family(font::MONO))
            .font_features([(*b"tnum", 1)])
            .color(t.muted_foreground)
            .shrink_by(0.0)
            .unselectable(),
    );
    top_children.push(spacer());

    if active && sticky {
        let id_dismiss = item.id.clone();
        top_children.push(icon_close_button(
            cx,
            format!("status/nh-dismiss/{}", item.id),
            "Dismiss notice",
            16.0,
            move |s, tx| {
                close_notice(s, &id_dismiss, tx);
            },
        ));
    }

    let mut body_children: Vec<El> = Vec::with_capacity(4);
    body_children.push(
        row()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .items_center()
            .children(top_children),
    );
    body_children.push(
        text(item.text.clone())
            .font(TextStyle::new(12.0, weight::NORMAL).lh(16.5).family(font::SANS))
            .color(t.popover_foreground)
            .w_full()
            .wrap(),
    );

    if let Some(detail) = item.detail.as_deref().filter(|d| !d.is_empty()) {
        body_children.push(
            text(detail.to_owned())
                .font(TextStyle::new(11.0, weight::NORMAL).lh(15.0).family(font::SANS))
                .color(t.muted_foreground)
                .w_full()
                .wrap(),
        );
    }

    if active && (item.action_label.is_some() || item.cancel_label.is_some()) {
        let mut act_children: Vec<El> = Vec::with_capacity(2);
        if let Some(act_label) = &item.action_label {
            let id_act = item.id.clone();
            act_children.push(
                button_with(
                    cx,
                    ButtonContent::Text(act_label.clone()),
                    ButtonProps::default()
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .key(format!("status/nh-act/{}", item.id)),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    act_notice(s, &id_act, tx);
                }),
            );
        }
        if let Some(cancel_label) = &item.cancel_label {
            let id_cancel = item.id.clone();
            act_children.push(
                button_with(
                    cx,
                    ButtonContent::Text(cancel_label.clone()),
                    ButtonProps::default()
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .key(format!("status/nh-cancel/{}", item.id)),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    close_notice(s, &id_cancel, tx);
                }),
            );
        }
        body_children.push(
            row()
                .w_full()
                .pt(2.0)
                .gap(6.0)
                .items_center()
                .children(act_children),
        );
    }

    let mut row_el = col()
        .key(format!("status/nh-row/{}", item.id))
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .gap(4.0)
        .children(body_children);

    if has_divider {
        row_el = row_el.border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);
    }
    row_el
}
