//! Second-line metadata chips rendered on 2-row `SessionItem`s (project, context mode,
//! relative last-active age, non-default runtime/harness).
//!
//! Ports `components/sidebar/SessionMetaChips.tsx`.
//! Owned by the `sidebar-item` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::El;

use crate::app::State;
use crate::theme::Tok;
use crate::wire::types::SessionSummary;

/// Render the `h-[18px]` metadata chip strip beneath a 2-row session title.
/// Returns `None` when no chips apply.
pub fn session_meta_chips(
    s: &State,
    t: Tok,
    sess: &SessionSummary,
    hide_project: bool,
) -> Option<El> {
    todo!("sidebar-item: session_meta_chips")
}
