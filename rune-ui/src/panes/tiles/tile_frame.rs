//! Port of `crates/desktop/ui/src/components/tiles/TileFrame.tsx`:
//! 26 px tiled / 52 px standalone tile header with title, subtitle, arrival ring, custom actions,
//! pop-out button, close button, and drag-handle handoff to the enclosing Trellis tab.
//! Owned by lane `panes-adapter-tiles`.

use rune::{Cx, El};

use crate::app::State;
use crate::panes::TileRecord;

pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    tile: &TileRecord,
    is_first_panel: bool,
    tiled: bool,
    actions: Vec<El>,
    body: El,
) -> El {
    todo!("panes-adapter-tiles: tile_frame::view")
}

/// Clearly-marked placeholder body inside a real `TileFrame` for not-yet-ported surfaces
/// (notes editor, whiteboard, decks, settings, terminal, browser, vm, codemap, tasks graph…).
pub fn view_placeholder_body(
    s: &State,
    cx: &mut Cx<State>,
    surface_name: &str,
    summary: &str,
) -> El {
    todo!("panes-adapter-tiles: tile_frame::view_placeholder_body")
}
