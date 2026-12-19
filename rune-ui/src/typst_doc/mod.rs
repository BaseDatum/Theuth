//! Live Typst document model (`SEAM Y`), editor, and paged preview.
//!
//! Port of `crates/desktop/ui/src/components/typst/{doc.ts,rpc.ts,useTypstDoc.ts,
//! TypstDocPane.tsx,TypstEditor.tsx,TypstPage.tsx,PageStrip.tsx,Present.tsx}`.
//!
//! - [`session`] (owned by `gaps-typst-session`): [`TypstDoc`] state machine, debounced off-thread
//!   engine RPC / file worker, incremental page merging, versioning & conflict handling, save/export
//!   draining, diagnostic byte-range mapping, bidirectional click/cursor jumps, and completions.
//! - [`editor`] (owned by `gaps-typst-editor`): live Typst source editor & error bar.
//! - [`preview`] (owned by `gaps-typst-preview`): live paged SVG preview, thumbnail strip, and
//!   slide presentation mode.

#![allow(dead_code, unused_imports)]

pub mod complete;
pub mod editor;
pub mod preview;
pub mod session;
pub mod text;
pub mod worker;

pub use complete::{Completion, CompletionKind};
pub use session::{
    CompileStatus, DEBOUNCE_MS, DiagSeverity, DocTarget, ExportFormat, ExportState,
    PendingVersion, TypstDiag, TypstDoc, TypstNote, TypstPage, merge_pages, set_global_waker,
};
pub use text::{byte_to_line_col, line_col_to_byte, snap_char_boundary};
