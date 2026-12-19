//! Port of `crates/desktop/ui/src/components/tiles/kinds/whiteboard.tsx`:
//! placeholder Whiteboard surface rendered inside a full [`TileFrame`].

use rune::{Cx, El};

use crate::app::State;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame;
use crate::panes::TileRecord;

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let board_id = tile
        .props
        .get("boardId")
        .or_else(|| tile.props.get("id"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .unwrap_or(tile.key.as_str());

    let summary = if board_id.is_empty() {
        "kind: whiteboard".to_string()
    } else {
        format!("kind: whiteboard · {board_id}")
    };

    let body = tile_frame::view_placeholder_body(s, cx, "Whiteboard", &summary);
    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}
