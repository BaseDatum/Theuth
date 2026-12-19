//! Port of `crates/desktop/ui/src/components/chat/pane-leaf.tsx`:
//! dispatches every Trellis view leaf to `WebFrame`, `TileLeaf`, `NewChatPane` (`crate::new_chat`),
//! or the Session View (`crate::session::view`).
//!
//! Notice the one-way dependency: `pane_leaf` calls `crate::session::view` passing plain session
//! parameters (`session_id`, `is_first_panel`, `tiled`), so `crate::session` NEVER imports `trellis`.
//! Owned by lane `panes-adapter-core`.

use rune::{Cx, El};
use trellis::ViewRenderCtx;

use crate::app::State;

pub fn render_pane_leaf(s: &State, cx: &mut Cx<State>, ctx: &ViewRenderCtx) -> El {
    todo!("panes-adapter-core: pane_leaf::render_pane_leaf")
}

pub fn render_tab_icon(s: &State, cx: &mut Cx<State>, ctx: &ViewRenderCtx) -> Option<El> {
    todo!("panes-adapter-core: pane_leaf::render_tab_icon")
}

pub fn register_theuth_view_types(opts: &mut trellis::WorkspaceOptions) {
    todo!("panes-adapter-core: pane_leaf::register_theuth_view_types")
}
