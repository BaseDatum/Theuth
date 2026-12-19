//! Port of `Mark` and `EclipseMark` from `crates/desktop/ui/src/components/Mark.tsx`.
//!
//! Geometry comes directly from `Mark.tsx` (`viewBox="14 14 92 92"`), shifted by `(-14, -14)`
//! into Rune's `(0, 0) .. (92, 92)` `Shape::view_box` coordinate space.
//! Motion keyframes match `.theta-eclipse` in `crates/desktop/ui/src/styles.css`.

use rune::{Beat, Cx, Easing, El, FillRule, Sequence, Shape, canvas, el};

use crate::app::State;
use crate::theme::{mark_pen, tok};

/// Crescent ring (outer moon r=42 at (46,46), inner shadow r=37 at (50,46), even-odd rule).
/// Shifted from `M18 60 a42 42 ... M27 60 a37 37 ...` by (-14, -14).
const RING_SVG: &str =
    "M4 46 a42 42 0 1 0 84 0 a42 42 0 1 0 -84 0 Z M13 46 a37 37 0 1 0 74 0 a37 37 0 1 0 -74 0 Z";

/// Reed pen bar (`M24 56.5 H86 L101 60 L86 63.5 H24 Z` shifted by (-14, -14)).
const BAR_SVG: &str = "M10 42.5 H72 L87 46 L72 49.5 H10 Z";

/// CSS `.theta-eclipse` keyframes scaled for `size = 64.0` (`64 / 92`) and `duration = 24.0` s
/// (as used by `NewChatPane`: `<EclipseMark className="mx-auto mb-5 size-16" duration={24} />`).
///
/// CSS keyframes:
/// - 0%   -> translateX(-90px), cubic-bezier(0.3, 0, 0.6, 1)
/// - 38%  -> translateX(0),     cubic-bezier(0.4, 0, 0.6, 1)
/// - 46%  -> translateX(4px),   linear
/// - 70%  -> translateX(4px),   cubic-bezier(0.4, 0, 0.7, 1)
/// - 94%  -> translateX(90px)
/// - 100% -> translateX(90px)
const SCALE_64: f32 = 64.0 / 92.0;
const ECLIPSE_64_24: &[Beat] = &[
    Beat::new(0.0).translate(-90.0 * SCALE_64, 0.0),
    Beat::new(24.0 * 0.38)
        .translate(0.0, 0.0)
        .easing(Easing::cubic(0.3, 0.0, 0.6, 1.0)),
    Beat::new(24.0 * 0.46)
        .translate(4.0 * SCALE_64, 0.0)
        .easing(Easing::cubic(0.4, 0.0, 0.6, 1.0)),
    Beat::new(24.0 * 0.70)
        .translate(4.0 * SCALE_64, 0.0)
        .easing(Easing::LINEAR),
    Beat::new(24.0 * 0.94)
        .translate(90.0 * SCALE_64, 0.0)
        .easing(Easing::cubic(0.4, 0.0, 0.7, 1.0)),
    Beat::new(24.0)
        .translate(90.0 * SCALE_64, 0.0)
        .easing(Easing::LINEAR),
];

/// CSS `.theta-eclipse` keyframes for `size = 64.0` and default `duration = 8.0` s.
const ECLIPSE_64_8: &[Beat] = &[
    Beat::new(0.0).translate(-90.0 * SCALE_64, 0.0),
    Beat::new(8.0 * 0.38)
        .translate(0.0, 0.0)
        .easing(Easing::cubic(0.3, 0.0, 0.6, 1.0)),
    Beat::new(8.0 * 0.46)
        .translate(4.0 * SCALE_64, 0.0)
        .easing(Easing::cubic(0.4, 0.0, 0.6, 1.0)),
    Beat::new(8.0 * 0.70)
        .translate(4.0 * SCALE_64, 0.0)
        .easing(Easing::LINEAR),
    Beat::new(8.0 * 0.94)
        .translate(90.0 * SCALE_64, 0.0)
        .easing(Easing::cubic(0.4, 0.0, 0.7, 1.0)),
    Beat::new(8.0)
        .translate(90.0 * SCALE_64, 0.0)
        .easing(Easing::LINEAR),
];

/// Static theuth mark (`Mark` in `Mark.tsx`): crescent moon in `t.foreground` + reed pen bar.
pub fn mark(cx: &Cx<State>, size: f32) -> El {
    let t = tok(cx);
    let shape = Shape::new()
        .view_box(92.0, 92.0)
        .fill_svg_with(RING_SVG, FillRule::EvenOdd, t.foreground)
        .fill_svg(BAR_SVG, mark_pen());
    canvas(shape).size(size, size).a11y_hidden()
}

/// Animated eclipse mark (`EclipseMark` in `Mark.tsx`): a shadow disc (r=37) slides across the
/// full moon (r=42), pauses on the logo's crescent (+4), and slides off while the reed pen stays
/// still. Under Reduce Motion it renders the calm crescent rest pose directly.
pub fn eclipse_mark(cx: &Cx<State>, size: f32, duration: f64) -> El {
    let t = tok(cx);

    let frames: Option<&'static [Beat]> = if cx.is_reduced_motion() {
        None
    } else if (size - 64.0).abs() < 0.01 && (duration - 24.0).abs() < 0.01 {
        Some(ECLIPSE_64_24)
    } else if (size - 64.0).abs() < 0.01 && (duration - 8.0).abs() < 0.01 {
        Some(ECLIPSE_64_8)
    } else {
        None
    };

    let Some(beats) = frames else {
        return mark(cx, size).key("new-chat/eclipse-mark");
    };

    let scale = size / 92.0;
    let moon_d = 84.0 * scale;
    let moon_r = 42.0 * scale;
    let moon_inset = 4.0 * scale;
    let shadow_d = 74.0 * scale;
    let shadow_r = 37.0 * scale;
    let shadow_inset = 5.0 * scale;

    let moon_clipped = el()
        .key("new-chat/eclipse-moon")
        .pin(Some(moon_inset), Some(moon_inset), None, None)
        .size(moon_d, moon_d)
        .radius(moon_r)
        .clip_rounded(moon_r)
        .fill(t.foreground)
        .child(
            el().key("new-chat/eclipse-shadow")
                .pin(Some(shadow_inset), Some(shadow_inset), None, None)
                .size(shadow_d, shadow_d)
                .radius(shadow_r)
                .fill(t.background)
                .sequence(Sequence::new(beats).repeating()),
        );

    let pen = canvas(
        Shape::new()
            .view_box(92.0, 92.0)
            .fill_svg(BAR_SVG, mark_pen()),
    )
    .key("new-chat/eclipse-pen")
    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));

    el().key("new-chat/eclipse-mark")
        .size(size, size)
        .a11y_hidden()
        .child(moon_clipped)
        .child(pen)
}
