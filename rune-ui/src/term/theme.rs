//! Theuth terminal palette matching `crates/desktop/ui/src/components/chat/TerminalViewer.tsx`
//! (`XTERM_THEME`).
//!
//! All terminal surfaces in Theuth (embedded cells, PTY jobs, standalone shells) intentionally
//! use the same warm soot canvas (`#12100e`) and parchment foreground (`#e8dcc8`) in both light
//! and dark app themes so ANSI 16-color output remains legible and visually identical to the
//! React xterm.js renderer.

use ghostty_term::{Rgb, TerminalTheme};
use rune::Color;

/// Scrollback line budget matching `TerminalViewer.tsx` (`scrollback: 5000`).
pub(crate) const SCROLLBACK_LINES: usize = 5000;

/// Container padding in points matching `TerminalViewer.tsx`'s `p-1` (`4 px`).
pub(crate) const PAD: f32 = 4.0;

/// Scrollbar track width in points.
pub(crate) const SCROLLBAR_W: f32 = 8.0;

/// Default monospace font size in points matching `TerminalViewer.tsx` (`fontSize: 12`).
pub(crate) const DEFAULT_FONT_SIZE: f32 = 12.0;

/// Soot terminal canvas background (`#12100e`).
pub(crate) const BG_RGB: Rgb = Rgb::new(0x12, 0x10, 0x0e);

/// Warm parchment foreground & cursor (`#e8dcc8`).
pub(crate) const FG_RGB: Rgb = Rgb::new(0xe8, 0xdc, 0xc8);

/// Selection highlight alpha matching `#e8dcc855` (`0x55 / 255.0`).
const SELECTION_ALPHA: f32 = 85.0 / 255.0;

/// Constructs the exact `TerminalTheme` matching React's `XTERM_THEME`.
pub(crate) fn xterm_theme() -> TerminalTheme {
    TerminalTheme {
        dark: true,
        bg: BG_RGB,
        fg: FG_RGB,
        cursor: FG_RGB,
        selection_alpha: SELECTION_ALPHA,
        ansi_base: [
            // Normal ANSI 0..7
            Rgb::new(0x4a, 0x41, 0x36), // black
            Rgb::new(0xd9, 0x50, 0x38), // red
            Rgb::new(0x4f, 0x9c, 0x7c), // green
            Rgb::new(0xd9, 0x9a, 0x2b), // yellow
            Rgb::new(0x6f, 0x8f, 0xc0), // blue
            Rgb::new(0xb0, 0x70, 0x8f), // magenta
            Rgb::new(0x5b, 0x8f, 0x8a), // cyan
            Rgb::new(0xc9, 0xb8, 0x9a), // white
            // Bright ANSI 8..15
            Rgb::new(0x8c, 0x7e, 0x6a), // brightBlack
            Rgb::new(0xe8, 0x73, 0x5e), // brightRed
            Rgb::new(0x6e, 0xc4, 0x9f), // brightGreen
            Rgb::new(0xe5, 0xb8, 0x69), // brightYellow
            Rgb::new(0x8e, 0xb0, 0xe0), // brightBlue
            Rgb::new(0xcc, 0x8e, 0xab), // brightMagenta
            Rgb::new(0x7a, 0xb8, 0xb2), // brightCyan
            Rgb::new(0xe8, 0xdc, 0xc8), // brightWhite
        ],
    }
}

#[inline]
pub(crate) fn bg_color() -> Color {
    BG_RGB.to_rune()
}

#[inline]
pub(crate) fn fg_color() -> Color {
    FG_RGB.to_rune()
}

#[inline]
pub(crate) fn selection_color() -> Color {
    FG_RGB.to_rune().alpha(SELECTION_ALPHA)
}

#[inline]
pub(crate) fn scrollbar_thumb_color() -> Color {
    FG_RGB.to_rune().alpha(0.28)
}

#[inline]
pub(crate) fn scrollbar_thumb_hover_color() -> Color {
    FG_RGB.to_rune().alpha(0.55)
}
