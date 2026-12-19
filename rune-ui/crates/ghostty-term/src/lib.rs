//! Native Ghostty terminal core (`libghostty-vt` `v1.4.0`) vendored for theuth-rune.

// Unsafe FFI is confined to `ffi_fns` and `ghostty`; every other module declares
// `#![forbid(unsafe_code)]`.
#![deny(unsafe_code)]
#![deny(clippy::undocumented_unsafe_blocks)]

#[allow(dead_code)]
mod compress;
pub mod core;
pub mod ffi;
mod ffi_fns;
mod find;
mod ghostty;
mod grapheme;
mod input;
mod marks;
#[allow(dead_code)]
mod publish;
mod render_extract;
mod selection;
pub mod theme;
pub mod types;

pub use core::VtCore;
pub use ffi::GhosttyKey;
pub use grapheme::Grapheme;
pub use marks::CommandMark;
pub use theme::{Rgb, TerminalTheme};
pub use types::{
    BgSpan, CellFlags, CursorShape, CursorSnapshot, FindHit, FindView, GridPoint, KeyAction,
    KeyInput, MouseBtn, MouseInput, MouseKind, RenderedCell, ScrollOp, ScrollbarSnapshot,
    SelectionOp, TerminalRow, TerminalSnapshot, UnderlineKind, VtEvent,
};
