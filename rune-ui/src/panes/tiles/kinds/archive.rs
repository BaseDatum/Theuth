//! Port of `crates/desktop/ui/src/components/tiles/kinds/archive.tsx`:
//! renders an archived web page / snapshot inside a [`TileFrame`], delegating the body to
//! [`crate::session::artifact_panel::view_archive`].

use rune::{Cx, El, col, text};

use crate::app::State;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame;
use crate::panes::TileRecord;
use crate::theme::{text_sm, tok, weight};

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let archive_id = tile
        .props
        .get("archiveId")
        .or_else(|| tile.props.get("archive_id"))
        .or_else(|| tile.props.get("id"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(tile.key.as_str());

    let snapshot_id = tile
        .props
        .get("snapshotId")
        .or_else(|| tile.props.get("snapshot_id"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());

    let body = if archive_id.is_empty() {
        let t = tok(cx);
        col()
            .key(format!("tile/{}/archive-empty", tile.id))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .padding(24.0)
            .child(
                text("No archive selected.")
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    } else {
        crate::session::artifact_panel::view_archive(s, cx, archive_id, snapshot_id)
    };

    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}
