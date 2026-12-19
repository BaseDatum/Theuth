//! Sidebar activity glyphs ported from `crates/desktop/ui/src/components/chat/Indicators.tsx`:
//! `ThinkingIndicator`, `HarvestIndicator`, `PtyIcon`, and `Pulse` dot.
//!
//! Owned by the `sidebar-item` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Color, El};

/// Thinking/reasoning glyph (`ThetaGlyph` in a fixed `size × size` box).
pub fn thinking_indicator(size: f32, color: Color) -> El {
    todo!("sidebar-item: thinking_indicator")
}

/// Knowledge harvest in-flight glyph (`Eclipse` crescent/circle canvas in a fixed `size × size` box).
pub fn harvest_indicator(size: f32, color: Color) -> El {
    todo!("sidebar-item: harvest_indicator")
}

/// Custom `SquareTerminal` vector glyph (`PtyIcon.tsx`) with live prompt/cursor emphasis.
pub fn pty_icon(live: bool, size: f32, color: Color) -> El {
    todo!("sidebar-item: pty_icon")
}

/// Compact circular live-activity dot (`Pulse.tsx`).
pub fn pulse_dot(size: f32, color: Color) -> El {
    todo!("sidebar-item: pulse_dot")
}
