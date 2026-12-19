//! Port of `crates/desktop/ui/src/components/tiles/kinds/view.tsx`:
//! placeholder View route surface rendered inside a full [`TileFrame`], displaying the
//! normalized route title and path.

use rune::{Cx, El};

use crate::app::State;
use crate::panes::tiles::open::{normalize_view_path, view_title};
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, TileFrameOptions};
use crate::panes::TileRecord;

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let raw_path = tile
        .props
        .get("path")
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .unwrap_or(tile.key.as_str());

    let norm_path = normalize_view_path(raw_path);
    let derived_title = view_title(&norm_path);

    let title_override = if tile.title.trim().is_empty() {
        Some(derived_title.clone())
    } else {
        None
    };

    let subtitle_override = if tile.subtitle.is_none() && norm_path != "/" {
        Some(norm_path.clone())
    } else {
        None
    };

    let summary = format!("kind: view · {norm_path}");
    let body = tile_frame::view_placeholder_body(s, cx, &derived_title, &summary);

    tile_frame::view_with_options(
        s,
        cx,
        tile,
        ctx.is_first_panel,
        ctx.tiled,
        Vec::new(),
        body,
        TileFrameOptions {
            title_override,
            subtitle_override,
            ..Default::default()
        },
    )
}
