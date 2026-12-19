//! Port of `crates/desktop/ui/src/components/chat/composer-icons.ts`.
//!
//! Shared box dimensions and glyph metrics for composer toolbar icon buttons
//! (`+`, tools/MCP, context ring, approval shield, voice controls, send/stop),
//! so none reads larger than its neighbour. `36.0` (`size-9`) shrinks to `32.0`
//! (`size-8`) when the composer bar enters tight width (`< BAR_TIGHT_PX`).

/// Default composer icon button box diameter (`size-9` = 36 px).
pub const COMPOSER_ICON_BOX_PX: f32 = 36.0;

/// Tight-bar composer icon button box diameter (`size-8` = 32 px, under `BAR_TIGHT_PX`).
pub const COMPOSER_ICON_BOX_TIGHT_PX: f32 = 32.0;

/// Shared Lucide glyph size inside composer toolbar icon buttons (`size-[18px]`).
pub const COMPOSER_ICON_PX: f32 = 18.0;

/// Shared stroke width for composer toolbar icons (`strokeWidth={2}`).
pub const COMPOSER_ICON_STROKE: f32 = 2.0;

/// Width threshold (px) below which the composer toolbar tightens gaps and shrinks
/// `36.0` px icon buttons to `32.0` px (`Composer.tsx` `BAR_TIGHT_PX`).
pub const BAR_TIGHT_PX: f32 = 300.0;

/// Width threshold (px) below which the placeholder switches to its short form
/// (`Composer.tsx` `NARROW_BOX_PX`).
pub const NARROW_BOX_PX: f32 = 480.0;

/// Resolved icon button box size for the current bar width mode.
#[inline]
pub const fn icon_box_px(tight: bool) -> f32 {
    if tight {
        COMPOSER_ICON_BOX_TIGHT_PX
    } else {
        COMPOSER_ICON_BOX_PX
    }
}

/// Resolved toolbar horizontal gap (`gap-1` = 4 px, `gap-0.5` = 2 px when tight).
#[inline]
pub const fn bar_gap_px(tight: bool) -> f32 {
    if tight { 2.0 } else { 4.0 }
}
