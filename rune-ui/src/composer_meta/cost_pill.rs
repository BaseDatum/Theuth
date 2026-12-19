//! Port of `crates/desktop/ui/src/components/chat/CostPill.tsx`.
//!
//! Renders the session cost pill, header-menu cost row, and the `CostDialog` breakdown modal
//! (Direct / Descendants / Total buckets, coverage notes, ACP `HarnessTokens` table with
//! 5-row cap + Show more/less, and accounting children table).

use rune::{Color, Cursor, Cx, El, TextStyle, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::theme::tok;
use crate::ui;
use crate::wire::types::{
    AgentCoverage, CostBucket, CostScope, ObservedMeta, RemoteTokens, SessionCost,
};

use super::money::{cost_short, cost_title};

/// How many harness rows show before `Show more`.
const HARNESS_CAP: usize = 5;

/// 141 §7.6: the one-line rule a watch-only child's breakdown names — why its money is, or is not,
/// in the totals.
pub const COST_RULE: &[(&str, &str)] = &[
    (
        "counted",
        "counted — omp background subagent, not in the harness’s own total",
    ),
    (
        "inside_parent",
        "inside parent — omp sync subagent, already in the harness’s total",
    ),
    ("display_only", "reported by the harness, not counted"),
    ("unreported", "not reported by the harness"),
];

pub fn cost_rule_text(rule: &str) -> &'static str {
    COST_RULE
        .iter()
        .find(|(k, _)| *k == rule)
        .map_or("not reported by the harness", |(_, v)| *v)
}

/// `12.3k`, `200k`, `1.0M`: the TUI's `k`, so `/cost` reads the same on both surfaces.
pub fn k_tokens(n: u64) -> String {
    if n < 1000 {
        return n.to_string();
    }
    let t = (n as f64) / 1000.0;
    if t < 100.0 {
        format!("{t:.1}k")
    } else if t < 1000.0 {
        format!("{t:.0}k")
    } else {
        format!("{:.1}M", t / 1000.0)
    }
}

fn bucket_view(label: &'static str, bucket: &CostBucket, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let short = cost_short(&[bucket]);
    let tip = cost_title(bucket);

    let mut value_el = text(short)
        .font(TextStyle::new(14.0, 400.0).lh(20.0).features("'tnum' 1"))
        .color(t.fg_primary);
    if let Some(tip) = tip {
        value_el = value_el.help(tip);
    }

    let mut box_col = col().w_full().gap(2.0).child(
        row()
            .w_full()
            .justify_between()
            .gap(16.0)
            .child(
                text(label)
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .color(t.fg_secondary),
            )
            .child(value_el),
    );

    if bucket.unresolved > 0 {
        box_col = box_col.child(
            row().w_full().justify_end().child(
                text(format!("{} unresolved attempts", bucket.unresolved))
                    .font(TextStyle::new(12.0, 400.0).lh(16.0).features("'tnum' 1"))
                    .color(t.fg_tertiary),
            ),
        );
    }
    box_col
}

/// ACP children's tokens per harness model (75 §7, §13 row 6).
pub fn harness_tokens(s: &State, cx: &mut Cx<State>, rows: &[RemoteTokens]) -> El {
    if rows.is_empty() {
        return col().hidden(true);
    }
    let t = tok(cx);
    let expanded = s.meta.cost_harness_expanded;
    let shown = if expanded {
        rows
    } else {
        &rows[..rows.len().min(HARNESS_CAP)]
    };
    let hidden = rows.len().saturating_sub(shown.len());

    let head_style = TextStyle::new(12.0, 400.0).lh(16.0).features("'tnum' 1");
    let cell_style = TextStyle::new(12.0, 400.0).lh(16.0).features("'tnum' 1");

    let mut table = col().w_full().gap(2.0).child(
        row()
            .w_full()
            .gap(8.0)
            .child(
                text("Model")
                    .font(head_style)
                    .color(t.fg_tertiary)
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(text("Turns").font(head_style).color(t.fg_tertiary).w(40.0))
            .child(text("In").font(head_style).color(t.fg_tertiary).w(44.0))
            .child(text("Out").font(head_style).color(t.fg_tertiary).w(44.0))
            .child(
                text("Cache read")
                    .font(head_style)
                    .color(t.fg_tertiary)
                    .w(64.0),
            )
            .child(
                text("Cache write")
                    .font(head_style)
                    .color(t.fg_tertiary)
                    .w(66.0),
            ),
    );

    for (idx, r) in shown.iter().enumerate() {
        let mut model_label = r.harness.clone();
        if let Some(m) = r.model.as_deref() {
            model_label.push_str(&format!(" · {m}"));
        }
        if r.lower_bound {
            model_label.push_str(" (last request only)");
        }
        table = table.child(
            row()
                .key(format!("composer-meta/cost-harness-{idx}"))
                .w_full()
                .py(2.0)
                .gap(8.0)
                .items_center()
                .child(
                    text(model_label)
                        .font(cell_style)
                        .color(t.fg_primary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    row()
                        .w(40.0)
                        .justify_end()
                        .child(text(r.turns.to_string()).font(cell_style).color(t.fg_primary)),
                )
                .child(
                    row().w(44.0).justify_end().child(
                        text(k_tokens(r.tokens.input))
                            .font(cell_style)
                            .color(t.fg_primary),
                    ),
                )
                .child(
                    row().w(44.0).justify_end().child(
                        text(k_tokens(r.tokens.output))
                            .font(cell_style)
                            .color(t.fg_primary),
                    ),
                )
                .child(
                    row().w(64.0).justify_end().child(
                        text(k_tokens(r.tokens.cache_read))
                            .font(cell_style)
                            .color(t.fg_primary),
                    ),
                )
                .child(
                    row().w(66.0).justify_end().child(
                        text(k_tokens(r.tokens.cache_write))
                            .font(cell_style)
                            .color(t.fg_primary),
                    ),
                ),
        );
    }

    let mut wrap = col()
        .w_full()
        .gap(4.0)
        .child(
            text("Harness tokens")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(t.fg_secondary),
        )
        .child(table);

    if hidden > 0 || expanded {
        let toggle_label = if expanded {
            "Show less".to_owned()
        } else {
            format!("Show more ({hidden})")
        };
        wrap = wrap.child(
            el().key("composer-meta/cost-harness-toggle")
                .role("button")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .self_start()
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.meta.cost_harness_expanded = !s.meta.cost_harness_expanded;
                })
                .child(
                    text(toggle_label)
                        .font(TextStyle::new(12.0, 400.0).lh(16.0))
                        .color(t.fg_tertiary),
                ),
        );
    }

    wrap
}

/// Full breakdown content inside `CostDialog`.
pub fn breakdown(
    s: &State,
    cx: &mut Cx<State>,
    cost: &SessionCost,
    observed: Option<&ObservedMeta>,
) -> El {
    let t = tok(cx);
    let mut coverage_line = if matches!(cost.history_coverage, AgentCoverage::Complete) {
        "Complete since creation".to_owned()
    } else {
        "Historical cost unknown".to_owned()
    };
    if matches!(cost.scope, CostScope::OpaqueRemoteInclusive) {
        coverage_line.push_str(" · includes hidden remote descendants");
    }
    if cost.remote_meter_gaps > 0 {
        coverage_line.push_str(&format!(" · {} remote meter gaps", cost.remote_meter_gaps));
    }

    let mut root = col()
        .w_full()
        .gap(12.0)
        .child(bucket_view("Direct", &cost.direct, cx))
        .child(bucket_view("Descendants", &cost.descendants, cx))
        .child(bucket_view("Total", &cost.total, cx))
        .child(
            text(coverage_line)
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
        );

    if cost.delta_suspected {
        root = root.child(
            text("harness may report per-turn cost — totals may be low")
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
        );
    }

    if let Some(obs) = observed {
        let rule_str = serde_json::to_value(&obs.cost_rule)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        root = root.child(
            text(format!("watch-only: {}", cost_rule_text(&rule_str)))
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
        );
    }

    if !cost.remote_tokens.is_empty() {
        root = root.child(harness_tokens(s, cx, &cost.remote_tokens));
    }

    if !cost.children.is_empty() {
        let xs = TextStyle::new(12.0, 400.0).lh(16.0);
        let xs_num = TextStyle::new(12.0, 400.0).lh(16.0).features("'tnum' 1");
        let mut children_col = col().w_full().gap(2.0).child(
            row()
                .w_full()
                .justify_between()
                .gap(12.0)
                .child(text("Child").font(xs).color(t.fg_tertiary))
                .child(text("Inclusive total").font(xs).color(t.fg_tertiary)),
        );
        for c in &cost.children {
            let mut left = row().items_center().gap(4.0).grow(1.0).min_w(0.0);
            if matches!(c.scope, CostScope::Observed) {
                left = left.child(icons::eye(12.0, t.fg_secondary.alpha(0.7)));
            }
            let mut label = c.name.clone().unwrap_or_else(|| c.session.clone());
            if c.deleted {
                label.push_str(" (deleted)");
            }
            if matches!(c.scope, CostScope::OpaqueRemoteInclusive) {
                label.push_str(" (remote)");
            }
            left = left.child(
                text(label)
                    .font(xs)
                    .color(t.fg_primary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );

            let mut total_text = text(cost_short(&[&c.total]))
                .font(xs_num)
                .color(t.fg_primary);
            if let Some(tip) = cost_title(&c.total) {
                total_text = total_text.help(tip);
            }
            children_col = children_col.child(
                row()
                    .key(format!("composer-meta/cost-child-{}", c.session))
                    .w_full()
                    .py(2.0)
                    .items_center()
                    .justify_between()
                    .gap(12.0)
                    .child(left)
                    .child(total_text),
            );
        }
        root = root.child(children_col);
    }

    root
}

/// Header pill with the session's total as one ballpark figure; `as_row`: compact menu's line.
/// Clicking opens `cost_dialog`.
pub fn cost_pill(s: &State, cx: &mut Cx<State>, session: &str, as_row: bool) -> El {
    let Some(cost) = s.meta.sessions.get(session).and_then(|sm| sm.cost.as_ref()) else {
        return row().hidden(true);
    };
    let t = tok(cx);
    let label = cost_short(&[&cost.total]);
    let tip = cost_title(&cost.total);

    if as_row {
        return row()
            .key(format!("composer-meta/cost-pill-row-{session}"))
            .role("button")
            .label("Cost")
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .w_full()
            .h(40.0)
            .items_center()
            .gap(12.0)
            .px(8.0)
            .radius(t.radius - 2.0)
            .hover_fill(t.accent)
            .press_fill(t.accent)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.meta.cost_dialog_open = true;
            })
            .child(icons::coins(16.0, t.fg_secondary))
            .child(
                text("Cost")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .color(t.fg_primary),
            )
            .child(spacer())
            .child(
                text(label)
                    .font(TextStyle::new(12.0, 400.0).lh(16.0).features("'tnum' 1"))
                    .color(t.fg_tertiary),
            );
    }

    // `rounded-full border border-border-subtle px-2.5 py-0.5 text-xs whitespace-nowrap text-fg-secondary tabular-nums`
    let mut pill = row()
        .key(format!("composer-meta/cost-pill-{session}"))
        .role("button")
        .label("Cost")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .items_center()
        .px(10.0)
        .py(2.0)
        .radius(999.0)
        .fill(Color::TRANSPARENT)
        .border(1.0, t.border_subtle)
        .hover_fill(t.bg_layer_2)
        .press_fill(t.bg_layer_2)
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.meta.cost_dialog_open = true;
        })
        .child(
            text(label)
                .font(TextStyle::new(12.0, 400.0).lh(16.0).features("'tnum' 1"))
                .color(t.fg_secondary),
        );
    if let Some(tip) = tip {
        pill = pill.help(tip);
    }
    pill
}

/// The breakdown modal dialog (`CostDialog` in `CostPill.tsx`).
pub fn cost_dialog(s: &State, cx: &mut Cx<State>, session: &str) -> El {
    if !s.meta.cost_dialog_open {
        return el().hidden(true);
    }
    let Some(sm) = s.meta.sessions.get(session) else {
        return el().hidden(true);
    };
    let Some(cost) = sm.cost.as_ref() else {
        return el().hidden(true);
    };
    let t = tok(cx);

    let header = row()
        .w_full()
        .items_center()
        .justify_between()
        .child(
            text("Cost")
                .key("composer-meta/cost-dialog-title")
                .role("heading")
                .level(2)
                .font(TextStyle::new(18.0, 600.0).lh(18.0))
                .color(t.fg_primary),
        )
        .child(
            el().key("composer-meta/cost-dialog-close")
                .role("button")
                .label("Close")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .size(28.0, 28.0)
                .center()
                .radius(t.radius - 4.0)
                .hover_fill(t.accent)
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.meta.cost_dialog_open = false;
                })
                .child(icons::x(16.0, t.fg_secondary)),
        );

    let content = col()
        .w(448.0) // `max-w-md` = 28rem = 448px
        .max_w_full()
        .gap(16.0)
        .padding(24.0)
        .radius(t.radius)
        .fill(t.background)
        .border(1.0, t.border)
        .modal_tx(true, |s: &mut State, _tx: &mut Tx| {
            s.meta.cost_dialog_open = false;
        })
        .on_escape(|s: &mut State, _tx: &mut Tx| {
            s.meta.cost_dialog_open = false;
        })
        .child(header)
        .child(breakdown(s, cx, cost, sm.observed.as_ref()));

    ui::dialog(cx, "composer-meta/cost-dialog", true, content)
}
