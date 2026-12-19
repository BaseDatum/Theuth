//! Cached monospace cell metrics for terminal grids.
//!
//! Rounds cell advance and line height to whole device pixels so every column boundary and
//! box-drawing seam stays crisp across 1x, 1.5x, and 2x displays, while setting `tracking` to
//! `cell_w - advance` so shaped narrow text aligns column-for-column with `rune::grid`.

use std::cell::RefCell;
use std::collections::HashMap;

use rune::TextStyle;

use super::theme::DEFAULT_FONT_SIZE;

/// Cached cell geometry and matching monospace `TextStyle`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CellMetrics {
    pub cell_w: f32,
    pub cell_h: f32,
    pub cell_w_px: u32,
    pub cell_h_px: u32,
    pub style: TextStyle,
}

thread_local! {
    static METRIC_CACHE: RefCell<HashMap<(u32, u32, u64), CellMetrics>> = RefCell::new(HashMap::new());
}

/// Measures and caches whole-device-pixel monospace cell geometry for `font_size` at `scale`.
pub(crate) fn cell_metrics(font_size: f32, scale: f32) -> CellMetrics {
    let size = if font_size.is_finite() && font_size >= 6.0 {
        font_size.clamp(6.0, 48.0)
    } else {
        DEFAULT_FONT_SIZE
    };
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let key = (size.to_bits(), scale.to_bits(), rune::text::font_epoch());

    METRIC_CACHE.with(|cache| {
        if let Some(&m) = cache.borrow().get(&key) {
            return m;
        }
        let mut base = TextStyle::new(size, 400.0).family(crate::theme::font::MONO);
        base.features = "'calt' 0, 'liga' 0";

        let raw_advance = rune::text::advance("MMMMMMMMMM", base.tracking(0.0)) / 10.0;
        let advance = if raw_advance > 1.0 {
            raw_advance
        } else {
            (size * 0.6).max(6.0)
        };

        let cw_px = (advance * scale).round().max(1.0);
        let cell_w = cw_px / scale;

        // Match xterm.js 12 pt monospace line box (~16 px at 12 pt, scaling proportionally).
        let raw_lh = (size * 1.35).ceil().max(size.ceil() + 2.0);
        let ch_px = (raw_lh * scale).round().max(1.0);
        let cell_h = ch_px / scale;

        let style = base.tracking(cell_w - advance).lh(cell_h);
        let metrics = CellMetrics {
            cell_w,
            cell_h,
            cell_w_px: cw_px as u32,
            cell_h_px: ch_px as u32,
            style,
        };

        let mut map = cache.borrow_mut();
        if map.len() >= 64 {
            map.clear();
        }
        map.insert(key, metrics);
        metrics
    })
}
