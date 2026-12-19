//! Data-binding health badge & inspect bar for Deck sections (`components/decks/DeckBindBadge.tsx`).
//!
//! Owned by lane `deck-view`.

use rune::{Color, Cx, El, Side, col, el, row, text};

use crate::app::State;
use crate::theme::{Tok, radius, text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::{TooltipOptions, tooltip, tooltip_rich};
use crate::wire::types::{BindStatus, SectionBindReport};

struct StatusStyle {
    label: &'static str,
    description: &'static str,
    dot_color: Color,
    fg_color: Color,
    bg_color: Color,
    border_color: Color,
}

fn status_style(t: &Tok, status: BindStatus) -> StatusStyle {
    match status {
        BindStatus::Bound => StatusStyle {
            label: "Bound",
            description: "Section is receiving live data from the latest frame.",
            dot_color: t.status_success_fg,
            fg_color: t.status_success_fg,
            bg_color: t.status_success_fg.alpha(0.10),
            border_color: t.status_success_fg.alpha(0.30),
        },
        BindStatus::NoFrame => StatusStyle {
            label: "Waiting for data",
            description: "No live frame has arrived yet from the Deck runtime.",
            dot_color: t.fg_tertiary,
            fg_color: t.fg_secondary,
            bg_color: t.bg_layer_2,
            border_color: t.border_subtle,
        },
        BindStatus::MissingKey => StatusStyle {
            label: "Key missing",
            description: "Bound data key was not found in the latest frame.",
            dot_color: t.share_amber,
            fg_color: t.share_amber,
            bg_color: t.share_amber.alpha(0.10),
            border_color: t.share_amber.alpha(0.30),
        },
        BindStatus::Unsupported => StatusStyle {
            label: "Unsupported",
            description: "Binding expression is not supported for this section kind.",
            dot_color: t.status_danger_fg,
            fg_color: t.status_danger_fg,
            bg_color: t.status_danger_fg.alpha(0.10),
            border_color: t.status_danger_fg.alpha(0.30),
        },
        BindStatus::Static => StatusStyle {
            label: "Static",
            description: "Static section not bound to live frame data.",
            dot_color: t.fg_tertiary,
            fg_color: t.fg_secondary,
            bg_color: t.bg_layer_2,
            border_color: t.border_subtle,
        },
    }
}

/// Frozen seam: compact status pill for a single [`BindStatus`] with descriptive hover tooltip.
pub fn view(_s: &State, cx: &mut Cx<State>, status: &BindStatus) -> El {
    let t = tok(cx);
    let st = status_style(t, *status);

    let pill = row()
        .key(format!("deck/bind-badge/{:?}", status))
        .items_center()
        .gap(5.0)
        .px(7.0)
        .py(2.0)
        .radius(radius::FULL)
        .fill(st.bg_color)
        .border(1.0, st.border_color)
        .child(
            el().w(6.0)
                .h(6.0)
                .radius(radius::FULL)
                .fill(st.dot_color),
        )
        .child(
            text(st.label)
                .font(text_px(10.5, 13.0, weight::MEDIUM))
                .color(st.fg_color),
        );

    tooltip(pill, st.description)
}

/// Full parity port of `DeckBindBadge`: quiet unless `inspect_mode` is active or the section has a
/// binding problem (`MissingKey` / `Unsupported`), and surfaces on parent card hover via
/// `group_opacity(0.0, 1.0)`.
pub fn view_report(
    s: &State,
    cx: &mut Cx<State>,
    report: &SectionBindReport,
    inspect_mode: bool,
) -> Option<El> {
    let is_problem = matches!(
        report.status,
        BindStatus::MissingKey | BindStatus::Unsupported
    );

    if report.status == BindStatus::Static && !inspect_mode {
        return None;
    }

    let t = tok(cx);
    let st = status_style(t, report.status);

    let mut pill = row()
        .key(format!("deck/bind-report-pill/{}", report.section_id))
        .items_center()
        .gap(5.0)
        .px(7.0)
        .py(2.0)
        .radius(radius::FULL)
        .fill(st.bg_color)
        .border(1.0, st.border_color)
        .child(
            el().w(6.0)
                .h(6.0)
                .radius(radius::FULL)
                .fill(st.dot_color),
        )
        .child(
            text(st.label)
                .font(text_px(10.5, 13.0, weight::MEDIUM))
                .color(st.fg_color),
        );

    if !inspect_mode && !is_problem {
        pill = pill.group_opacity(0.0, 1.0);
    }

    // Build rich hover tooltip matching DeckBindBadge.tsx tooltip body.
    let mut tip = col().gap(6.0).max_w(280.0);

    let mut header = row().w_full().items_center().justify_between().gap(8.0);
    header = header.child(
        row()
            .items_center()
            .gap(5.0)
            .child(
                el().w(6.0)
                    .h(6.0)
                    .radius(radius::FULL)
                    .fill(st.dot_color),
            )
            .child(
                text(st.label)
                    .font(text_xs(weight::SEMIBOLD))
                    .color(t.background),
            ),
    );
    if let Some(ref ts) = report.last_frame_at {
        let rel = crate::deck::deck_view::format_relative_iso(ts);
        header = header.child(
            text(format!("frame {rel}"))
                .font(text_px(10.0, 13.0, weight::NORMAL))
                .color(t.background.alpha(0.72)),
        );
    }
    tip = tip.child(header);

    if let Some(ref bind_path) = report.bind {
        if !bind_path.is_empty() {
            tip = tip.child(
                row()
                    .items_center()
                    .gap(4.0)
                    .flex_wrap()
                    .child(
                        text("Data:")
                            .font(text_px(10.5, 14.0, weight::NORMAL))
                            .color(t.background.alpha(0.75)),
                    )
                    .child(
                        text(bind_path.clone())
                            .font(text_xs_mono(weight::MEDIUM))
                            .color(t.background)
                            .px(4.0)
                            .py(1.0)
                            .radius(4.0)
                            .fill(t.background.alpha(0.14)),
                    ),
            );
        }
    }

    if let Some(ref binds) = report.binds {
        if !binds.is_empty() {
            let mut list = col().gap(3.0).w_full();
            for (i, entry) in binds.iter().take(8).enumerate() {
                let est = status_style(t, entry.status);
                list = list.child(
                    row()
                        .key(format!("deck/bind-tip-el/{}/{i}", report.section_id))
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(8.0)
                        .child(
                            text(format!("{} ← {}", entry.element, entry.path))
                                .font(text_px(10.5, 14.0, weight::NORMAL))
                                .color(t.background.alpha(0.9))
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0),
                        )
                        .child(
                            text(est.label)
                                .font(text_px(10.0, 13.0, weight::MEDIUM))
                                .color(est.dot_color),
                        ),
                );
            }
            if binds.len() > 8 {
                list = list.child(
                    text(format!("+{} more bindings", binds.len() - 8))
                        .font(text_px(10.0, 13.0, weight::NORMAL))
                        .color(t.background.alpha(0.65)),
                );
            }
            tip = tip.child(list);
        }
    }

    if let Some(ref detail) = report.detail {
        if !detail.is_empty() {
            tip = tip.child(
                text(detail.clone())
                    .font(text_px(10.5, 14.5, weight::NORMAL))
                    .color(t.background.alpha(0.82))
                    .wrap(),
            );
        }
    } else if report.bind.is_none() && report.binds.as_ref().is_none_or(Vec::is_empty) {
        tip = tip.child(
            text(st.description)
                .font(text_px(10.5, 14.5, weight::NORMAL))
                .color(t.background.alpha(0.82))
                .wrap(),
        );
    }

    Some(tooltip_rich(
        s,
        cx,
        format!("deck/bind-tooltip/{}", report.section_id),
        pill,
        tip,
        TooltipOptions::default().side(Side::Bottom),
    ))
}

/// Inspect-mode bar rendered directly under a section header (`DeckBindInspectBar`).
pub fn inspect_bar(_s: &State, cx: &mut Cx<State>, report: &SectionBindReport) -> El {
    let t = tok(cx);
    let mut bar = row()
        .key(format!("deck/bind-inspect/{}", report.section_id))
        .w_full()
        .min_w(0.0)
        .items_center()
        .flex_wrap()
        .gap(6.0)
        .px(12.0)
        .py(5.0)
        .fill(t.bg_layer_1.alpha(0.85))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    let data_label = match report.bind.as_deref() {
        Some(p) if !p.is_empty() => p.to_string(),
        _ if report.status == BindStatus::Static => "static".to_string(),
        _ => "whole frame".to_string(),
    };

    bar = bar.child(
        row()
            .items_center()
            .gap(4.0)
            .child(
                text("Data")
                    .font(text_px(10.5, 14.0, weight::MEDIUM))
                    .color(t.fg_tertiary),
            )
            .child(
                text(data_label)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_primary)
                    .px(5.0)
                    .py(1.0)
                    .radius(4.0)
                    .fill(t.bg_layer_2)
                    .border(1.0, t.border_subtle),
            ),
    );

    if let Some(ref binds) = report.binds {
        for (i, entry) in binds.iter().enumerate() {
            let est = status_style(t, entry.status);
            bar = bar.child(
                row()
                    .key(format!("deck/bind-inspect-el/{}/{i}", report.section_id))
                    .items_center()
                    .gap(4.0)
                    .px(6.0)
                    .py(1.5)
                    .radius(4.0)
                    .fill(est.bg_color)
                    .border(1.0, est.border_color)
                    .child(
                        el().w(5.0)
                            .h(5.0)
                            .radius(radius::FULL)
                            .fill(est.dot_color),
                    )
                    .child(
                        text(format!("{} ← {}", entry.element, entry.path))
                            .font(text_xs_mono(weight::NORMAL))
                            .color(est.fg_color),
                    ),
            );
        }
    }

    if let Some(ref detail) = report.detail {
        if !detail.is_empty() {
            bar = bar.child(
                text(detail.clone())
                    .font(text_px(10.5, 14.0, weight::NORMAL))
                    .color(t.fg_secondary)
                    .truncate()
                    .min_w(0.0),
            );
        }
    }

    bar
}
