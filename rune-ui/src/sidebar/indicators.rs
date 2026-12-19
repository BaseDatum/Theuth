//! Sidebar activity glyphs ported from `crates/desktop/ui/src/components/chat/Indicators.tsx`
//! and `Pulse.tsx`: `ThinkingIndicator`, `HarvestIndicator`, `PtyIcon`, and `Pulse` dot.
//!
//! All live motion runs cleanly inside `El::virtual_rows` (where `&mut Cx` is unavailable):
//! - `pulse_dot`, `harvest_indicator`, and `pty_icon` use Rune's native `LoopSpec` / `Sequence`
//!   (GPU-composited on Rune's render clock, automatically pausing under Reduce Motion).
//! - `thinking_indicator` computes the exact boolean-difference crescent path `Moon \ Shadow`
//!   from a shared frame clock updated by `sidebar::poll` only while a thinking row is visible
//!   (and holds the calm `+1.2` crescent rest pose in headless mode for deterministic snapshots).
//!
//! Owned by the `sidebar-item` lane.

use std::sync::atomic::{AtomicU64, Ordering};

use rune::{
    Beat, Color, Easing, El, FillRule, LineCap, LineJoin, LoopSpec, Sequence, Shape, StrokeStyle,
    canvas, el,
};

/// Shared frame clock (ms since epoch / monotonic base) ticked by `sidebar::poll` ONLY while a
/// thinking indicator is visible in a non-headless window. `0` holds the calm rest pose (`+1.2`).
static ANIM_CLOCK_MS: AtomicU64 = AtomicU64::new(0);

/// Update the shared frame clock driving `thinking_indicator` eclipse motion.
pub(crate) fn set_anim_ms(ms: u64) {
    ANIM_CLOCK_MS.store(ms, Ordering::Relaxed);
}

/// Read the current frame clock value (`0` in headless mode or when idle).
pub(crate) fn anim_ms() -> u64 {
    if rune::is_headless() {
        0
    } else {
        ANIM_CLOCK_MS.load(Ordering::Relaxed)
    }
}

/// Apply Tailwind's `animate-pulse` (2 s opacity wave `1.0 -> 0.45 -> 1.0`) to any element.
pub(crate) fn animate_pulse(node: El) -> El {
    node.looping(LoopSpec::opacity(2.0, 0.0, 0.45, 1.0))
}

/// Reed-pen bar for `ThetaGlyph` (`GLYPH_BAR` in `Mark.tsx`, rendered at 0.55 alpha).
const GLYPH_BAR_SVG: &str = "M3.6 11.1 H18.4 L21.8 12 L18.4 12.9 H3.6 Z";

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
const PTY_PROMPT_SVG: &str = "m7 11 2-2-2-2";

/// Lucide `SquareTerminal` cursor bar (`d="M11 13h4"`).
const PTY_CURSOR_SVG: &str = "M11 13h4";

/// `.pty-live .pty-prompt`: `pty-nudge 1.2s ease-in-out infinite` (+1.5/24 * 12 = +0.75 pt).
const PTY_PROMPT_BEATS_12: &[Beat] = &[
    Beat::new(0.0).translate(0.0, 0.0),
    Beat::new(0.6).translate(0.75, 0.0).easing(Easing::EASE_IN_OUT),
    Beat::new(1.2).translate(0.0, 0.0).easing(Easing::EASE_IN_OUT),
];

/// `.pty-live .pty-prompt`: `pty-nudge 1.2s ease-in-out infinite` (+1.5/24 * 14 = +0.875 pt).
const PTY_PROMPT_BEATS_14: &[Beat] = &[
    Beat::new(0.0).translate(0.0, 0.0),
    Beat::new(0.6).translate(0.875, 0.0).easing(Easing::EASE_IN_OUT),
    Beat::new(1.2).translate(0.0, 0.0).easing(Easing::EASE_IN_OUT),
];

/// `.pty-live .pty-cursor`: `pty-blink 1s step-end infinite` (visible 0..0.5s, hidden 0.5..1.0s).
const PTY_CURSOR_BLINK: &[Beat] = &[
    Beat::new(0.0).opacity(1.0),
    Beat::new(0.49).opacity(1.0).easing(Easing::LINEAR),
    Beat::new(0.50).opacity(0.0).easing(Easing::LINEAR),
    Beat::new(0.99).opacity(0.0).easing(Easing::LINEAR),
    Beat::new(1.0).opacity(1.0).easing(Easing::LINEAR),
];

/// Evaluate the exact 3 s `.theta-glyph-eclipse` keyframe curve (`styles.css:2152`):
/// - 0%   -> -26.0, cubic-bezier(0.3, 0, 0.6, 1)
/// - 38%  ->   0.0, cubic-bezier(0.4, 0, 0.6, 1)
/// - 46%  ->  +1.2, linear
/// - 70%  ->  +1.2, cubic-bezier(0.4, 0, 0.7, 1)
/// - 94%  -> +26.0
/// - 100% -> +26.0
fn theta_eclipse_dx(ms: u64) -> f32 {
    if ms == 0 {
        return 1.2;
    }
    let u = ((ms % 3_000) as f32) / 3_000.0;
    if u < 0.38 {
        let t = Easing::cubic(0.3, 0.0, 0.6, 1.0).eval(u / 0.38);
        -26.0 + 26.0 * t
    } else if u < 0.46 {
        let t = Easing::cubic(0.4, 0.0, 0.6, 1.0).eval((u - 0.38) / 0.08);
        1.2 * t
    } else if u < 0.70 {
        1.2
    } else if u < 0.94 {
        let t = Easing::cubic(0.4, 0.0, 0.7, 1.0).eval((u - 0.70) / 0.24);
        1.2 + (26.0 - 1.2) * t
    } else {
        26.0
    }
}

/// Build the exact SVG path for `Moon(12, 12, R=9.5) \ Shadow(12 + dx, 12, r=8.4)` with true
/// alpha cutout so the eclipse renders cleanly over any hover/active/vibrancy surface.
fn theta_eclipse_moon_path(dx: f32) -> (String, FillRule) {
    const CX: f32 = 12.0;
    const CY: f32 = 12.0;
    const R: f32 = 9.5;
    const SR: f32 = 8.4;

    let adx = dx.abs();
    if adx >= R + SR - 0.01 {
        // Shadow completely outside moon: full moon disc.
        return (
            format!(
                "M {:.3} {:.3} a {:.3} {:.3} 0 1 0 {:.3} 0 a {:.3} {:.3} 0 1 0 {:.3} 0 Z",
                CX - R,
                CY,
                R,
                R,
                2.0 * R,
                R,
                R,
                -2.0 * R
            ),
            FillRule::NonZero,
        );
    }

    if adx <= R - SR + 0.01 {
        // Shadow completely inside moon: annular ring punched with EvenOdd.
        return (
            format!(
                "M {:.3} {:.3} a {:.3} {:.3} 0 1 0 {:.3} 0 a {:.3} {:.3} 0 1 0 {:.3} 0 Z \
                 M {:.3} {:.3} a {:.3} {:.3} 0 1 0 {:.3} 0 a {:.3} {:.3} 0 1 0 {:.3} 0 Z",
                CX - R,
                CY,
                R,
                R,
                2.0 * R,
                R,
                R,
                -2.0 * R,
                CX + dx - SR,
                CY,
                SR,
                SR,
                2.0 * SR,
                SR,
                SR,
                -2.0 * SR,
            ),
            FillRule::EvenOdd,
        );
    }

    // Two circles intersect at (CX + x_rel, CY ± y_rel).
    let x_rel = (R * R - SR * SR + dx * dx) / (2.0 * dx);
    let y_rel = (R * R - x_rel * x_rel).max(0.0).sqrt();
    let ix = CX + x_rel;
    let y_top = CY - y_rel;
    let y_bot = CY + y_rel;

    if dx > 0.0 {
        let large_inner = if (x_rel - dx) > 0.0 { 1 } else { 0 };
        (
            format!(
                "M {ix:.3} {y_top:.3} A {R:.3} {R:.3} 0 1 0 {ix:.3} {y_bot:.3} \
                 A {SR:.3} {SR:.3} 0 {large_inner} 1 {ix:.3} {y_top:.3} Z"
            ),
            FillRule::NonZero,
        )
    } else {
        let large_inner = if (x_rel - dx) < 0.0 { 1 } else { 0 };
        (
            format!(
                "M {ix:.3} {y_top:.3} A {R:.3} {R:.3} 0 1 1 {ix:.3} {y_bot:.3} \
                 A {SR:.3} {SR:.3} 0 {large_inner} 0 {ix:.3} {y_top:.3} Z"
            ),
            FillRule::NonZero,
        )
    }
}

/// Thinking/reasoning glyph (`ThetaGlyph` with 3 s `.theta-glyph-eclipse` animation in a fixed
/// `size × size` box).
pub fn thinking_indicator(size: f32, color: Color) -> El {
    let dx = theta_eclipse_dx(anim_ms());
    let (moon_svg, rule) = theta_eclipse_moon_path(dx);
    let pen_color = color.alpha(color.a * 0.55);

    let shape = Shape::new()
        .view_box(24.0, 24.0)
        .fill_svg_with(&moon_svg, rule, color)
        .fill_svg(GLYPH_BAR_SVG, pen_color);

    el().size(size, size)
        .center()
        .a11y_hidden()
        .child(canvas(shape).size(size, size).a11y_hidden())
}

/// Knowledge harvest in-flight glyph (`Eclipse` crescent orbiting inside halo ring in a fixed
/// `size × size` box).
pub fn harvest_indicator(size: f32, color: Color) -> El {
    let halo_color = color.alpha(color.a * 0.28);
    let halo_shape = Shape::new()
        .view_box(24.0, 24.0)
        .stroke_svg(ECLIPSE_HALO_SVG, 1.25, LineCap::Round, halo_color);
    let crescent_shape = Shape::new()
        .view_box(24.0, 24.0)
        .fill_svg_with(ECLIPSE_CRESCENT_SVG, FillRule::EvenOdd, color);

    let crescent = canvas(crescent_shape)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .a11y_hidden()
        .looping(LoopSpec::rotation(1.2));

    el().size(size, size)
        .a11y_hidden()
        .child(
            canvas(halo_shape)
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .a11y_hidden(),
        )
        .child(crescent)
}

/// Custom `SquareTerminal` vector glyph (`PtyIcon` in `Indicators.tsx`): when `live` is `true`,
/// the prompt chevron nudges right (`1.2 s` ease-in-out) and the cursor bar blinks (`1 s`).
pub fn pty_icon(live: bool, size: f32, color: Color) -> El {
    let stroke = StrokeStyle::new()
        .with_cap(LineCap::Round)
        .with_join(LineJoin::Round);

    if !live {
        let cursor_color = color.alpha(color.a * 0.65);
        let shape = Shape::new()
            .view_box(24.0, 24.0)
            .stroke_svg_styled(PTY_FRAME_SVG, 2.0, &stroke, color)
            .stroke_svg_styled(PTY_PROMPT_SVG, 2.0, &stroke, color)
            .stroke_svg_styled(PTY_CURSOR_SVG, 2.0, &stroke, cursor_color);

        return el()
            .size(size, size)
            .center()
            .a11y_hidden()
            .child(canvas(shape).size(size, size).a11y_hidden());
    }

    let frame = canvas(
        Shape::new()
            .view_box(24.0, 24.0)
            .stroke_svg_styled(PTY_FRAME_SVG, 2.0, &stroke, color),
    )
    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
    .a11y_hidden();

    let prompt_beats = if size <= 12.5 {
        PTY_PROMPT_BEATS_12
    } else {
        PTY_PROMPT_BEATS_14
    };
    let prompt = canvas(
        Shape::new()
            .view_box(24.0, 24.0)
            .stroke_svg_styled(PTY_PROMPT_SVG, 2.0, &stroke, color),
    )
    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
    .a11y_hidden()
    .sequence(Sequence::new(prompt_beats).repeating());

    let cursor = canvas(
        Shape::new()
            .view_box(24.0, 24.0)
            .stroke_svg_styled(PTY_CURSOR_SVG, 2.0, &stroke, color),
    )
    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
    .a11y_hidden()
    .sequence(Sequence::new(PTY_CURSOR_BLINK).repeating());

    el().size(size, size)
        .a11y_hidden()
        .child(frame)
        .child(prompt)
        .child(cursor)
}

/// Compact circular live-activity dot (`Pulse.tsx` + Tailwind `animate-pulse`).
pub fn pulse_dot(size: f32, color: Color) -> El {
    animate_pulse(
        el().size(size, size)
            .radius(size * 0.5)
            .fill(color)
            .a11y_hidden(),
    )
}

