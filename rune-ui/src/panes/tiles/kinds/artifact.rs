//! Port of `crates/desktop/ui/src/components/tiles/kinds/artifact.tsx`:
//! renders an agent artifact panel inside a [`TileFrame`], delegating to
//! [`crate::session::artifact_panel::view_panel`].

use rune::{Cx, El, col, text};

use crate::app::State;
use crate::panes::tiles::host;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame;
use crate::panes::TileRecord;
use crate::theme::{text_sm, tok, weight};

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let call_id = tile
        .props
        .get("callId")
        .or_else(|| tile.props.get("call_id"))
        .or_else(|| tile.props.get("id"))
        .and_then(|v| v.as_str())
        .filter(|id| !id.is_empty())
        .unwrap_or(tile.key.as_str());

    let host_session = host::host_session_of(s, tile).unwrap_or(tile.host_session.as_str());

    let body = if call_id.is_empty() {
        let t = tok(cx);
        col()
            .key(format!("tile/{}/artifact-empty", tile.id))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .padding(24.0)
            .child(
                text("No artifact selected.")
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    } else {
        crate::session::artifact_panel::view_panel(s, cx, host_session, call_id)
    };

    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}
