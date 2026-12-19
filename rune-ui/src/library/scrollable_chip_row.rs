//! Horizontal scrollable chip row with left/right fade masks and chevron buttons.
//!
//! Ports `crates/desktop/ui/src/components/library/ScrollableChipRow.tsx`.
//!
//! Owned by lane `library-ui`.

use std::collections::BTreeMap;
use std::f32::consts::FRAC_PI_2;
use std::sync::{Mutex, OnceLock};

use rune::{Color, Cursor, Cx, El, ScrollPos, Tx, el, row};

use crate::app::State;
use crate::icons;
use crate::theme::tok;
use crate::ui::shadow_xs;

/// Overflow visibility & scroll step metrics (`ScrollableChipRow.tsx:computeChipRowOverflow`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChipRowOverflow {
    pub can_scroll_left: bool,
    pub can_scroll_right: bool,
    pub step: f32,
}

/// Pure overflow calculator matching `computeChipRowOverflow` in `ScrollableChipRow.tsx`.
pub fn compute_chip_row_overflow(
    scroll_left: f32,
    viewport_width: f32,
    max_scroll: f32,
) -> ChipRowOverflow {
    let can_scroll_left = scroll_left > 1.0;
    let can_scroll_right = max_scroll > 1.0 && scroll_left < max_scroll - 1.0;
    let step = (viewport_width * 0.8).max(160.0);
    ChipRowOverflow {
        can_scroll_left,
        can_scroll_right,
        step,
    }
}

/// Visual options for [`view_with`].
#[derive(Clone, Copy, Debug)]
pub struct ChipRowOpts {
    /// Background color used for the edge fade masks (defaults to `bg_layer_0`).
    pub fade_color: Option<Color>,
    /// Optional fill applied to the outer container.
    pub bg: Option<Color>,
    /// Draw a 1 px bottom border (`border_subtle`).
    pub border_bottom: bool,
    /// Compact variant (20 px chevron buttons, 24 px edge fades) for the secondary sub-type bar.
    pub compact: bool,
    /// Horizontal gap between chips in points.
    pub gap: f32,
    /// Horizontal padding inside the scrollable chip strip.
    pub pad_x: f32,
    /// Vertical padding inside the scrollable chip strip.
    pub pad_y: f32,
    /// Optional accessible label for the chip strip.
    pub a11y_label: Option<&'static str>,
}

impl Default for ChipRowOpts {
    fn default() -> Self {
        Self {
            fade_color: None,
            bg: None,
            border_bottom: false,
            compact: false,
            gap: 6.0,
            pad_x: 12.0,
            pad_y: 8.0,
            a11y_label: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ChipRowMetrics {
    scroll_left: f32,
    max_scroll: f32,
    viewport_w: f32,
    can_left: bool,
    can_right: bool,
}

fn metrics_store() -> &'static Mutex<BTreeMap<String, ChipRowMetrics>> {
    static STORE: OnceLock<Mutex<BTreeMap<String, ChipRowMetrics>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn read_metrics(scroll_key: &str) -> ChipRowMetrics {
    metrics_store()
        .lock()
        .ok()
        .and_then(|map| map.get(scroll_key).copied())
        .unwrap_or_default()
}

/// Frozen seam: render a horizontally scrollable row of chips with overflow fades & chevrons.
pub fn view(cx: &mut Cx<State>, key: &str, chips: Vec<El>) -> El {
    view_with(cx, key, ChipRowOpts::default(), chips)
}

/// Extended entry point supporting compact secondary bars and custom edge fade backgrounds.
pub fn view_with(cx: &mut Cx<State>, key: &str, opts: ChipRowOpts, chips: Vec<El>) -> El {
    let t = tok(cx);
    let fade_color = opts.fade_color.unwrap_or(t.bg_page);
    let scroll_key = format!("{key}/scroll");
    let metrics = read_metrics(&scroll_key);

    let scroll_key_obs = scroll_key.clone();
    let mut strip = row()
        .key(&scroll_key)
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(opts.gap)
        .px(opts.pad_x)
        .py(opts.pad_y)
        .scroll_x()
        .scroll_x_wheel(true)
        .on_scroll_offset_state(move |_s: &mut State, pos: ScrollPos, tx: &mut Tx| {
            let overflow = compute_chip_row_overflow(pos.offset[0], pos.viewport[0], pos.max[0]);
            let mut visibility_changed = false;
            if let Ok(mut map) = metrics_store().lock() {
                let entry = map.entry(scroll_key_obs.clone()).or_default();
                visibility_changed = entry.can_left != overflow.can_scroll_left
                    || entry.can_right != overflow.can_scroll_right;
                entry.scroll_left = pos.offset[0];
                entry.max_scroll = pos.max[0];
                entry.viewport_w = pos.viewport[0];
                entry.can_left = overflow.can_scroll_left;
                entry.can_right = overflow.can_scroll_right;
            }
            if !visibility_changed {
                tx.live_only();
            }
        });

    if let Some(label) = opts.a11y_label {
        strip = strip.label(label);
    }

    for chip in chips {
        strip = strip.child(chip);
    }

    let fade_w = if opts.compact { 24.0 } else { 36.0 };
    let btn_size = if opts.compact { 20.0 } else { 24.0 };
    let icon_size = if opts.compact { 12.0 } else { 14.0 };
    let btn_inset = if opts.compact { 2.0 } else { 4.0 };

    let mut wrapper = el()
        .key(key)
        .w_full()
        .min_w(0.0)
        .shrink_by(0.0)
        .child(strip);

    if let Some(bg) = opts.bg {
        wrapper = wrapper.fill(bg);
    }
    if opts.border_bottom {
        wrapper = wrapper.border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);
    }

    if metrics.can_left {
        // Left gradient fade mask (pointer/keyboard pass through via `.inert()`).
        let left_fade = el()
            .key(format!("{key}/fade-left"))
            .pin(Some(0.0), Some(0.0), None, Some(0.0))
            .w(fade_w)
            .linear_gradient(
                FRAC_PI_2,
                &[
                    (0.0, fade_color),
                    (0.65, fade_color.alpha(0.92)),
                    (1.0, fade_color.alpha(0.0)),
                ],
            )
            .inert();

        let scroll_key_left = scroll_key.clone();
        let left_btn = el()
            .key(format!("{key}/btn-left"))
            .w(btn_size)
            .h(btn_size)
            .center()
            .radius(999.0)
            .fill(t.bg_page.alpha(0.94))
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_2)
            .border(1.0, t.border_default)
            .box_shadow(shadow_xs())
            .cursor(Cursor::Pointer)
            .label("Scroll filters left")
            .help("Scroll filters left")
            .child(icons::chevron_left(icon_size, t.fg_secondary))
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                let cur = read_metrics(&scroll_key_left);
                let step = compute_chip_row_overflow(
                    cur.scroll_left,
                    cur.viewport_w,
                    cur.max_scroll,
                )
                .step;
                let target = (cur.scroll_left - step).max(0.0);
                tx.scroll_to_x(&scroll_key_left, target);
            });

        let left_btn_wrap = row()
            .key(format!("{key}/btn-left-wrap"))
            .pin(Some(btn_inset), Some(0.0), None, Some(0.0))
            .items_center()
            .child(left_btn);

        wrapper = wrapper.child(left_fade).child(left_btn_wrap);
    }

    if metrics.can_right {
        // Right gradient fade mask (pointer/keyboard pass through via `.inert()`).
        let right_fade = el()
            .key(format!("{key}/fade-right"))
            .pin(None, Some(0.0), Some(0.0), Some(0.0))
            .w(fade_w)
            .linear_gradient(
                3.0 * FRAC_PI_2,
                &[
                    (0.0, fade_color),
                    (0.65, fade_color.alpha(0.92)),
                    (1.0, fade_color.alpha(0.0)),
                ],
            )
            .inert();

        let scroll_key_right = scroll_key.clone();
        let right_btn = el()
            .key(format!("{key}/btn-right"))
            .w(btn_size)
            .h(btn_size)
            .center()
            .radius(999.0)
            .fill(t.bg_page.alpha(0.94))
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_2)
            .border(1.0, t.border_default)
            .box_shadow(shadow_xs())
            .cursor(Cursor::Pointer)
            .label("Scroll filters right")
            .help("Scroll filters right")
            .child(icons::chevron_right(icon_size, t.fg_secondary))
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                let cur = read_metrics(&scroll_key_right);
                let step = compute_chip_row_overflow(
                    cur.scroll_left,
                    cur.viewport_w,
                    cur.max_scroll,
                )
                .step;
                let target = (cur.scroll_left + step).min(cur.max_scroll.max(0.0));
                tx.scroll_to_x(&scroll_key_right, target);
            });

        let right_btn_wrap = row()
            .key(format!("{key}/btn-right-wrap"))
            .pin(None, Some(0.0), Some(btn_inset), Some(0.0))
            .items_center()
            .child(right_btn);

        wrapper = wrapper.child(right_fade).child(right_btn_wrap);
    }

    wrapper
}
