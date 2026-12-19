//! Sidebar activity glyphs ported from `crates/desktop/ui/src/components/chat/Indicators.tsx`
//! and `Pulse.tsx`: `ThinkingIndicator`, `HarvestIndicator`, `PtyIcon`, and `Pulse` dot.
//!
//! Owned by the `sidebar-item` lane.

use rune::{Color, El, FillRule, LineCap, LineJoin, Shape, StrokeStyle, canvas, el};

use crate::new_chat::pickers::harness_glyph::theta_glyph;

/// Full orbital halo ring (radius 9 centered at (12, 12)) for [`harvest_indicator`].
const ECLIPSE_HALO_SVG: &str = "M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18Z";

/// Eclipsed crescent (outer r=9 at (12, 12) punched by inner shadow r=7.4 at (14.2, 12),
/// rendered with `FillRule::EvenOdd`) matching `loading-dev`'s `<Eclipse />`.
const ECLIPSE_CRESCENT_SVG: &str =
    "M3 12a9 9 0 1 0 18 0a9 9 0 1 0 -18 0Z M6.8 12a7.4 7.4 0 1 0 14.8 0a7.4 7.4 0 1 0 -14.8 0Z";

/// Lucide `SquareTerminal` outer frame (`<rect width="18" height="18" x="3" y="3" rx="2" ry="2" />`).
const PTY_FRAME_SVG: &str =
    "M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2Z";

/// Lucide `SquareTerminal` prompt chevron at rest (`d="m7 11 2-2-2-2"`).
const PTY_PROMPT_IDLE_SVG: &str = "m7 11 2-2-2-2";

/// Prompt chevron nudged right (`+0.75` in 24×24 viewBox) to signal live PTY screen activity.
const PTY_PROMPT_LIVE_SVG: &str = "m7.75 11 2-2-2-2";

/// Lucide `SquareTerminal` cursor bar (`d="M11 13h4"`).
const PTY_CURSOR_SVG: &str = "M11 13h4";

/// Thinking/reasoning glyph (`ThetaGlyph` in a fixed `size × size` box).
pub fn thinking_indicator(size: f32, color: Color) -> El {
    el().size(size, size)
        .center()
        .a11y_hidden()
        .child(theta_glyph(size, color))
}

/// Knowledge harvest in-flight glyph (`Eclipse` crescent/circle canvas in a fixed `size × size` box).
pub fn harvest_indicator(size: f32, color: Color) -> El {
    let halo = color.alpha(color.a * 0.28);
    let shape = Shape::new()
        .view_box(24.0, 24.0)
        .stroke_svg(ECLIPSE_HALO_SVG, 1.25, LineCap::Round, halo)
        .fill_svg_with(ECLIPSE_CRESCENT_SVG, FillRule::EvenOdd, color);

    el().size(size, size)
        .center()
        .a11y_hidden()
        .child(canvas(shape).size(size, size).a11y_hidden())
}

/// Custom `SquareTerminal` vector glyph (`PtyIcon` in `Indicators.tsx`) with live prompt/cursor
/// emphasis when `live` is `true`.
pub fn pty_icon(live: bool, size: f32, color: Color) -> El {
    let stroke = StrokeStyle::new()
        .with_cap(LineCap::Round)
        .with_join(LineJoin::Round);
    let prompt_svg = if live {
        PTY_PROMPT_LIVE_SVG
    } else {
        PTY_PROMPT_IDLE_SVG
    };
    let cursor_color = if live {
        color
    } else {
        color.alpha(color.a * 0.65)
    };

    let shape = Shape::new()
        .view_box(24.0, 24.0)
        .stroke_svg_styled(PTY_FRAME_SVG, 2.0, &stroke, color)
        .stroke_svg_styled(prompt_svg, 2.0, &stroke, color)
        .stroke_svg_styled(PTY_CURSOR_SVG, 2.0, &stroke, cursor_color);

    el().size(size, size)
        .center()
        .a11y_hidden()
        .child(canvas(shape).size(size, size).a11y_hidden())
}

/// Compact circular live-activity dot (`Pulse.tsx`).
pub fn pulse_dot(size: f32, color: Color) -> El {
    el().size(size, size)
        .radius(size * 0.5)
        .fill(color)
        .a11y_hidden()
}
