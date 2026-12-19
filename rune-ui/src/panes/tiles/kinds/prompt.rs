//! Port of `crates/desktop/ui/src/components/tiles/kinds/prompt.tsx`:
//! renders the session system prompt inspection view inside a [`TileFrame`], delegating to
//! [`crate::session::context_view::view_prompt`].

use rune::{Cx, El, col, text};

use crate::app::State;
use crate::panes::lib_panes::is_draft;
use crate::panes::tiles::host;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame;
use crate::panes::TileRecord;
use crate::theme::{text_sm, tok, weight};

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let host_session = host::host_session_of(s, tile);

    let body = match host_session {
        Some(session_id) if !session_id.is_empty() && !is_draft(session_id) => {
            crate::session::context_view::view_prompt(s, cx, session_id)
        }
        _ => {
            let t = tok(cx);
            col()
                .key(format!("tile/{}/prompt-draft", tile.id))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .center()
                .padding(24.0)
                .child(
                    text("Send a message first to inspect this session's rendered prompt.")
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .w_full()
                        .wrap(),
                )
        }
    };

    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}
