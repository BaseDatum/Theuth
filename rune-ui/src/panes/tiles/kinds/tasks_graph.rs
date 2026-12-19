//! Port of `crates/desktop/ui/src/components/tiles/kinds/tasksGraph.tsx`:
//! placeholder Tasks Graph surface rendered inside a full [`TileFrame`].

use rune::{Cx, El};

use crate::app::State;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame;
use crate::panes::TileRecord;

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let project = tile
        .props
        .get("project")
        .or_else(|| tile.props.get("taskId"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .unwrap_or(tile.key.as_str());

    let summary = if project.is_empty() {
        "kind: tasksGraph".to_string()
    } else {
        format!("kind: tasksGraph · {project}")
    };

    let body = tile_frame::view_placeholder_body(s, cx, "Tasks Graph", &summary);
    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}
