//! Port of `crates/desktop/ui/src/components/tiles/kinds/skill.tsx`:
//! placeholder Skill surface rendered inside a full [`TileFrame`].

use rune::{Cx, El};

use crate::app::State;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame;
use crate::panes::TileRecord;

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let skill = tile
        .props
        .get("skill")
        .or_else(|| tile.props.get("name"))
        .or_else(|| tile.props.get("path"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .unwrap_or(tile.key.as_str());

    let summary = if skill.is_empty() {
        "kind: skill".to_string()
    } else {
        format!("kind: skill · {skill}")
    };

    let body = tile_frame::view_placeholder_body(s, cx, "Skill", &summary);
    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}
