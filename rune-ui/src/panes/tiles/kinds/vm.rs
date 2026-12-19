//! Port of `crates/desktop/ui/src/components/tiles/kinds/vm.tsx`:
//! placeholder Virtual Machine surface rendered inside a full [`TileFrame`].

use rune::{Cx, El};

use crate::app::State;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame;
use crate::panes::TileRecord;

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let vm_id = tile
        .props
        .get("vmId")
        .or_else(|| tile.props.get("id"))
        .or_else(|| tile.props.get("name"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .unwrap_or(tile.key.as_str());

    let summary = if vm_id.is_empty() {
        "kind: vm".to_string()
    } else {
        format!("kind: vm · {vm_id}")
    };

    let body = tile_frame::view_placeholder_body(s, cx, "Virtual Machine", &summary);
    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}
