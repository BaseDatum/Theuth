//! Port of `crates/desktop/ui/src/components/chat/floating/openSession.ts`:
//! promotes the floating dock's active session into a full tiled pane (or opens it in a pop-out
//! / focuses the main window when called from a secondary window).

use rune::Tx;

use crate::app::{Route, State};
use crate::panes::lib_panes::{self, is_tile, is_web};
use crate::panes::lib_popout;
use crate::panes::{CHAT_TYPE, DropEdge, PopoutTarget};

/// Open the floating dock's currently attached session in a full chat pane.
pub fn open_floating_session_in_pane(s: &mut State, tx: &mut Tx) {
    let Some(session_id) = s.panes.floating_dock.session_id.clone() else {
        return;
    };
    open_session_in_pane(s, &session_id, tx);
}

/// Promote `session_id` into a pane (or pop-out when called from a secondary window), matching
/// `openSession.ts`.
pub fn open_session_in_pane(s: &mut State, session_id: &str, tx: &mut Tx) {
    let id = session_id.trim();
    if id.is_empty() {
        return;
    }

    // In a secondary pop-out window, open the session as a sibling pop-out window instead of
    // mutating the main window's persisted layout.
    if tx.window_key().is_some_and(|k| k != "main") {
        lib_popout::open_popout(s, PopoutTarget::Session(id.to_string()), tx);
        return;
    }

    s.ui.close("floating/session-chip");
    crate::session::ensure_loaded(s, id);
    crate::composer_meta::fetch_for_session(s, id.to_string());

    // If the session is already open in the workspace, reveal it; otherwise split beside an
    // active frame or open as a chat pane.
    if s.panes.leaves.iter().any(|l| l == id) {
        lib_panes::reveal_view(s, id);
    } else if let Some(anchor) = s
        .panes
        .focused
        .clone()
        .or_else(|| s.panes.first.clone())
        .filter(|l| is_tile(l) || is_web(l))
    {
        let title = s
            .sidebar
            .store
            .sessions
            .iter()
            .find(|sess| sess.id == id)
            .map(|sess| sess.title.clone())
            .filter(|t| !t.trim().is_empty());
        let placed = lib_panes::place_view(
            s,
            &anchor,
            id.to_string(),
            DropEdge::Right,
            CHAT_TYPE,
            trellis::Params::default(),
            title,
        );
        if !placed {
            lib_panes::open_chat(s, id.to_string(), tx);
        }
    } else {
        lib_panes::open_chat(s, id.to_string(), tx);
    }

    crate::app::navigate(s, Route::Session(id.to_string()), tx);
}
