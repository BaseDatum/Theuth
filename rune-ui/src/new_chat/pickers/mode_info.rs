//! Collapsible context mode explanation and inline vector diagrams (`Epochs | Fractal | Log`).
//!
//! Direct port of `crates/desktop/ui/src/components/chat/ModeInfo.tsx`.

use std::f32::consts::PI;

use rune::{
    Color, Cursor, Cx, El, GridTrack, LineCap, Shape, Span, StrokeStyle, TextStyle, Tx, canvas,
    col, el, rich, row, text,
};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::defaults::{
    NativeOnlyAction, memory_mode_label, memory_mode_summary, session_caps,
};
use crate::theme::{self, Tok};
use crate::wire::types::MemoryMode;

/// Cross-lane entry point placed by `crate::new_chat` directly under the new-chat options row.
///
/// Starts collapsed; stays open across mode switches for the current session.
pub fn mode_info(s: &State, cx: &mut Cx<State>) -> El {
    let caps = session_caps(s.pickers.harness.as_deref());
    if !caps.can(NativeOnlyAction::SessionMemory) || !s.pickers.capabilities.endless_supported {
        return el().hidden(true);
    }

    let priv_on = s.pickers.effective_private();
    let active_mode = match (priv_on, s.pickers.effective_mode()) {
        (true, MemoryMode::Log) => MemoryMode::Epochs,
        (_, m) => m,
    };
    let compactor = s.pickers.compactor_label();
    let log_supported = s.pickers.capabilities.log_supported;

    mode_info_view(
        cx,
        active_mode,
        s.pickers.mode_info_open,
        compactor.as_deref(),
        log_supported,
    )
}

pub fn mode_info_view(
    cx: &mut Cx<State>,
    active_mode: MemoryMode,
    open: bool,
    compactor: Option<&str>,
    log_supported: bool,
) -> El {
    let t = theme::tok(cx);
    let r_md = (t.radius - 2.0).max(4.0);
    let r_xl = t.radius + 4.0;
    let label = memory_mode_label(active_mode);
    let summary = memory_mode_summary(active_mode);

    // Toggle row: `flex justify-center`
    // Button: `inline-flex cursor-pointer items-center justify-center gap-1.5 rounded-md
    //          px-1.5 py-1 text-center text-[12.5px] leading-snug text-fg-tertiary
    //          hover:text-fg-secondary`
    let toggle_btn = row()
        .key("new-chat/mode-info/toggle")
        .role("button")
        .expanded(open)
        .controls("new-chat/mode-info/panel")
        .focusable(true)
        .press_on_return()
        .focus_ring(2.0, 1.0, t.ring.alpha(0.5))
        .cursor(Cursor::Pointer)
        .w_fit()
        .items_center()
        .justify_center()
        .gap(6.0)
        .px(6.0)
        .py(4.0)
        .radius(r_md)
        .fill(Color::TRANSPARENT)
        .hover_group()
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.pickers.mode_info_open = !s.pickers.mode_info_open;
        })
        .child(icons::info(14.0, t.fg_tertiary).group_color(t.fg_secondary))
        .child(
            text(summary)
                .font(TextStyle::new(12.5, 400.0).lh(17.2))
                .color(t.fg_tertiary)
                .group_color(t.fg_secondary),
        )
        .child(
            icons::chevron_down(12.0, t.fg_tertiary)
                .group_color(t.fg_secondary)
                .rotate(if open { PI } else { 0.0 }),
        );

    let mut root = col()
        .key("new-chat/mode-info")
        .w_full()
        .mt(10.0)
        .items_center()
        .child(toggle_btn);

    if open {
        let (lead, body) = mode_description(active_mode);
        let full_desc = format!("{lead}{body}");
        let desc_el = rich(
            full_desc,
            vec![Span::new(0, lead.len()).weight(600.0).color(t.foreground)],
        )
        .font(TextStyle::new(13.0, 400.0).lh(21.1))
        .color(t.fg_secondary)
        .w_full()
        .wrap();

        let footer_text = mode_footer(active_mode, compactor, log_supported);
        let footer_el = text(footer_text)
            .font(TextStyle::new(12.0, 400.0).lh(16.0))
            .color(t.fg_tertiary)
            .w_full()
            .mt(8.0)
            .wrap();

        let left_col = col()
            .min_w(0.0)
            .w_full()
            .child(desc_el)
            .child(footer_el);

        let diagram = mode_diagram(active_mode, t);

        // `mt-2 rounded-xl border border-border-subtle bg-muted/40 p-3.5`
        // `grid grid-cols-[1fr_250px] items-center gap-4`
        let panel = el()
            .key("new-chat/mode-info/panel")
            .role("region")
            .label(format!("{label} mode details"))
            .w_full()
            .mt(8.0)
            .padding(14.0)
            .radius(r_xl)
            .fill(t.muted.alpha(0.4))
            .border(1.0, t.border_subtle)
            .child(
                el().key(format!("new-chat/mode-info/body/{label}"))
                    .w_full()
                    .grid_columns(&[GridTrack::new(0.0, 1.0), GridTrack::fixed(250.0)])
                    .items_center()
                    .gap(16.0)
                    .child(left_col)
                    .child(diagram),
            );

        root = root.child(panel);
    }

    root
}

fn mode_description(mode: MemoryMode) -> (&'static str, &'static str) {
    match mode {
        MemoryMode::Epochs => (
            "Epochs",
            " works like a classic chat: every message goes straight into the model’s context window. When the window fills up, the whole conversation so far is folded into one summary, and a fresh window starts with that summary at its head. It’s simple and predictable, but detail from before each fold is gone for good.",
        ),
        MemoryMode::Endless => (
            "Fractal",
            " starts every turn from a compressed view of the whole chat. Recent turns stay word for word, older turns are summarised, and the oldest are summarised again in larger chunks. Nothing is deleted: the distant past just gets coarser, and the agent can zoom back in to any message.",
        ),
        MemoryMode::Log => (
            "Log",
            " keeps recent turns in the context word for word. Older turns move out to a local event log on this machine, and short markers stay behind as an index. When the agent needs something from earlier, it searches the log and reads the exact messages back. Nothing is summarised.",
        ),
    }
}

fn mode_footer(mode: MemoryMode, compactor: Option<&str>, log_supported: bool) -> String {
    match mode {
        MemoryMode::Epochs => "Best for short, focused chats.".to_string(),
        MemoryMode::Endless => match compactor {
            Some(c) if !c.is_empty() => format!("Best for long-running work. Compactor: {c}"),
            _ => "Best for long-running work.".to_string(),
        },
        MemoryMode::Log => {
            if !log_supported {
                "Best when exact wording matters. Not supported by this engine.".to_string()
            } else {
                "Best when exact wording matters. Not available in private chats.".to_string()
            }
        }
    }
}

fn diagram_label(s: &'static str, x: f32, y_baseline: f32, color: Color) -> El {
    // SVG `<text y=...>` places the alphabetic baseline; subtract ~9.5 pt for top-left placement
    // of 10 pt mono text (`lh(12.0)`).
    text(s)
        .font(TextStyle::new(10.0, 400.0).mono().lh(12.0))
        .color(color)
        .absolute(x, (y_baseline - 9.5).max(0.0))
}

fn stroked_rounded_rect_svg(x: f32, y: f32, w: f32, h: f32, r: f32) -> String {
    let x1 = x + r;
    let x2 = x + w - r;
    let x3 = x + w;
    let y1 = y + r;
    let y2 = y + h - r;
    let y3 = y + h;
    format!(
        "M {x1} {y} H {x2} A {r} {r} 0 0 1 {x3} {y1} V {y2} A {r} {r} 0 0 1 {x2} {y3} H {x1} A {r} {r} 0 0 1 {x} {y2} V {y1} A {r} {r} 0 0 1 {x1} {y} Z"
    )
}

fn mode_diagram(mode: MemoryMode, t: &Tok) -> El {
    match mode {
        MemoryMode::Epochs => epochs_diagram(t),
        MemoryMode::Endless => fractal_diagram(t),
        MemoryMode::Log => log_diagram(t),
    }
}

/// 250 × 120 vector port of `EpochsDiagram` in `ModeInfo.tsx`.
fn epochs_diagram(t: &Tok) -> El {
    let dashed = StrokeStyle::new().with_dash_array([3.0, 3.0]);
    let mut sh = Shape::new()
        .view_box(250.0, 120.0)
        // Window 1 frame: `<rect x=4 y=14 width=100 height=34 rx=5 stroke=--fg-tertiary>`
        .stroke_svg(
            &stroked_rounded_rect_svg(4.0, 14.0, 100.0, 34.0, 5.0),
            1.0,
            LineCap::Round,
            t.fg_tertiary,
        );

    // 7 window 1 turn slots
    for i in 0..7 {
        sh = sh.rounded_rect(
            [9.0 + i as f32 * 13.5, 20.0, 10.0, 22.0],
            2.0,
            t.chart_3.alpha(0.55),
        );
    }

    // Dashed fold curve: `M110 31 C135 31 130 85 150 85`
    sh = sh
        .stroke_svg_styled("M110 31 C135 31 130 85 150 85", 1.0, &dashed, t.chart_2)
        // Window 2 frame: `<rect x=146 y=70 width=100 height=34 rx=5>`
        .stroke_svg(
            &stroked_rounded_rect_svg(146.0, 70.0, 100.0, 34.0, 5.0),
            1.0,
            LineCap::Round,
            t.fg_tertiary,
        )
        // Summary block: `<rect x=151 y=76 width=22 height=22 rx=3 fill=--chart-2 opacity=0.75>`
        .rounded_rect([151.0, 76.0, 22.0, 22.0], 3.0, t.chart_2.alpha(0.75));

    // 2 window 2 turn slots
    for i in 0..2 {
        sh = sh.rounded_rect(
            [178.0 + i as f32 * 13.5, 76.0, 10.0, 22.0],
            2.0,
            t.chart_3.alpha(0.55),
        );
    }

    el().a11y_hidden()
        .size(250.0, 120.0)
        .child(canvas(sh).size(250.0, 120.0))
        .child(diagram_label("window 1 · full", 4.0, 62.0, t.fg_secondary))
        .child(diagram_label("fold", 114.0, 58.0, t.chart_2))
        .child(diagram_label("summary + window 2", 146.0, 117.0, t.fg_secondary))
}

/// 250 × 120 vector port of `FractalDiagram` in `ModeInfo.tsx`.
fn fractal_diagram(t: &Tok) -> El {
    let mut sh = Shape::new()
        .view_box(250.0, 120.0)
        .rounded_rect([4.0, 30.0, 56.0, 40.0], 5.0, t.chart_5.alpha(0.35))
        .rounded_rect([66.0, 30.0, 30.0, 40.0], 4.0, t.chart_5.alpha(0.5))
        .rounded_rect([100.0, 30.0, 30.0, 40.0], 4.0, t.chart_5.alpha(0.5));

    for i in 0..4 {
        sh = sh.rounded_rect(
            [135.0 + i as f32 * 15.0, 30.0, 12.0, 40.0],
            3.0,
            t.chart_5.alpha(0.7),
        );
    }
    for i in 0..5 {
        sh = sh.rounded_rect(
            [197.0 + i as f32 * 10.0, 30.0, 7.0, 40.0],
            2.0,
            t.chart_3.alpha(0.8),
        );
    }

    sh = sh.stroke_svg(
        "M32 74 v8 M81 74 v8 M115 74 v8",
        1.0,
        LineCap::Butt,
        t.fg_tertiary,
    );

    el().a11y_hidden()
        .size(250.0, 120.0)
        .child(canvas(sh).size(250.0, 120.0))
        .child(diagram_label("coarse", 6.0, 24.0, t.fg_secondary))
        .child(diagram_label("finer", 104.0, 24.0, t.fg_secondary))
        .child(diagram_label("verbatim", 196.0, 24.0, t.fg_secondary))
        .child(diagram_label("↕ zoom any summary back", 4.0, 96.0, t.fg_secondary))
        .child(diagram_label("to the exact messages", 16.0, 110.0, t.fg_secondary))
}

/// 250 × 120 vector port of `LogDiagram` in `ModeInfo.tsx`.
fn log_diagram(t: &Tok) -> El {
    let dashed = StrokeStyle::new().with_dash_array([3.0, 3.0]);
    let mut sh = Shape::new()
        .view_box(250.0, 120.0)
        // Context window box: `<rect x=120 y=14 width=126 height=44 rx=5>`
        .stroke_svg(
            &stroked_rounded_rect_svg(120.0, 14.0, 126.0, 44.0, 5.0),
            1.0,
            LineCap::Round,
            t.fg_tertiary,
        );

    // 3 markers
    for i in 0..3 {
        sh = sh.rounded_rect(
            [126.0 + i as f32 * 9.0, 22.0, 5.0, 28.0],
            1.5,
            t.chart_2.alpha(0.8),
        );
    }
    // 6 verbatim slots
    for i in 0..6 {
        sh = sh.rounded_rect(
            [158.0 + i as f32 * 14.0, 22.0, 10.0, 28.0],
            2.0,
            t.chart_3.alpha(0.7),
        );
    }

    // Event log cylinder: top ellipse (`cx=44 cy=30 rx=34 ry=8`) + body (`M10 30 v44 a34 8 0 0 0 68 0 v-44`)
    let top_ellipse = "M10 30 A34 8 0 1 0 78 30 A34 8 0 1 0 10 30 Z";
    let cylinder_body = "M10 30 v44 a34 8 0 0 0 68 0 v-44 Z";
    let cylinder_outline = "M10 30 v44 a34 8 0 0 0 68 0 v-44";

    sh = sh
        .fill_svg(cylinder_body, t.chart_4.alpha(0.12))
        .stroke_svg(top_ellipse, 1.0, LineCap::Round, t.chart_4)
        .stroke_svg(cylinder_outline, 1.0, LineCap::Round, t.chart_4)
        // Move-out arrow: `M118 30 H84` with left-pointing arrowhead at (84, 30)
        .stroke_svg("M118 30 H85", 1.0, LineCap::Butt, t.fg_tertiary)
        .fill_svg("M83 30 L89 27 L89 33 Z", t.fg_tertiary)
        // Search/read dashed line: `M84 70 H130 V62`
        .stroke_svg_styled("M84 70 H130 V62", 1.0, &dashed, t.chart_4);

    el().a11y_hidden()
        .size(250.0, 120.0)
        .child(canvas(sh).size(250.0, 120.0))
        .child(diagram_label("markers + verbatim tail", 122.0, 72.0, t.fg_secondary))
        .child(diagram_label("event log", 22.0, 58.0, t.chart_4))
        .child(diagram_label("move out", 88.0, 24.0, t.fg_secondary))
        .child(diagram_label("search · read", 88.0, 84.0, t.chart_4))
}
