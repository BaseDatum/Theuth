//! Port of `crates/desktop/ui/src/components/tiles/TileHost.tsx`:
//! resolves the active or owning chat session for a tile.

use crate::app::{Route, State};
use crate::panes::lib_panes::{is_draft, is_tile, is_web};
use crate::panes::TileRecord;

/// Returns the host session ID associated with `tile`, falling back to the currently focused
/// chat leaf or active session route when `tile.host_session` is empty.
pub fn host_session_of<'a>(s: &'a State, tile: &'a TileRecord) -> Option<&'a str> {
    if !tile.host_session.is_empty() {
        return Some(tile.host_session.as_str());
    }
    active_host_session(s)
}

/// Resolves the best active chat session in the current workspace (focused leaf if chat,
/// else first chat leaf, else active `Route::Session`).
pub fn active_host_session(s: &State) -> Option<&str> {
    if let Some(ref focused) = s.panes.focused
        && !is_tile(focused)
        && !is_web(focused)
        && !is_draft(focused)
    {
        return Some(focused.as_str());
    }
    if let Some(first_chat) = s
        .panes
        .leaves
        .iter()
        .find(|leaf| !is_tile(leaf) && !is_web(leaf) && !is_draft(leaf))
    {
        return Some(first_chat.as_str());
    }
    match &s.route {
        Route::Session(id) => Some(id.as_str()),
        Route::NewChat | Route::View(_) => None,
    }
}
