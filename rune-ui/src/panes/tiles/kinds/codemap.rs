//! Port of `crates/desktop/ui/src/components/tiles/kinds/codemap.tsx`:
//! placeholder Code Map surface rendered inside a full [`TileFrame`].

use rune::{Cx, El};

use crate::app::State;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame;
use crate::panes::TileRecord;

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let root = tile
        .props
        .get("root")
        .or_else(|| tile.props.get("path"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .unwrap_or(tile.key.as_str());

    let summary = if root.is_empty() {
        "kind: codemap".to_string()
    } else {
        format!("kind: codemap · {root}")
    };

    let body = tile_frame::view_placeholder_body(s, cx, "Code Map", &summary);
    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}
