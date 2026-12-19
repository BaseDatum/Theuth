//! Port of `crates/desktop/ui/src/components/tiles/kinds/newTask.tsx`:
//! placeholder New Task surface rendered inside a full [`TileFrame`].

use rune::{Cx, El};

use crate::app::State;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame;
use crate::panes::TileRecord;

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let project = tile
        .props
        .get("project")
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty());

    let summary = match project {
        Some(p) => format!("kind: newTask · project: {p}"),
        None => "kind: newTask".to_string(),
    };

    let body = tile_frame::view_placeholder_body(s, cx, "New Task", &summary);
    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}
