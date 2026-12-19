//! Port of `crates/desktop/ui/src/components/tiles/kinds/browser.tsx`:
//! placeholder Browser surface rendered inside a full [`TileFrame`].

use rune::{Cx, El};

use crate::app::State;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame;
use crate::panes::TileRecord;

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    if let Some(url) = tile
        .props
        .get("url")
        .and_then(|v| v.as_str())
        .filter(|v| !v.trim().is_empty())
    {
        let web_id = tile
            .props
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(tile.id.as_str());
        return crate::panes::web_frame::view_tile_url(
            s,
            cx,
            web_id,
            &tile.host_session,
            url,
            &tile.title,
            ctx.is_first_panel,
        );
    }
    let target = tile
        .props
        .get("profile")
        .or_else(|| tile.props.get("targetId"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .unwrap_or(tile.key.as_str());

    let summary = if target.is_empty() {
        "kind: browser".to_string()
    } else {
        format!("kind: browser · {target}")
    };

    let body = tile_frame::view_placeholder_body(s, cx, "Browser", &summary);
    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}
