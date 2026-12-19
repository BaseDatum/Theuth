//! Port of `components/tiles/kinds/view.tsx`: renders embedded app routes (`/decks`, `/notes`,
//! `/tasks`, `/costs`, `/settings/*`, etc.) inside a real `TileFrame` (using clearly-marked
//! placeholder bodies for not-yet-ported surfaces).
//! Owned by lane `panes-adapter-tiles`.

use rune::{Cx, El};
use crate::app::State;
use crate::panes::TileRecord;
use crate::panes::tiles::tile_context::TileContext;

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    todo!("panes-adapter-tiles: kinds::view::view")
}
