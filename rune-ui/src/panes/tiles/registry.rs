//! Port of `crates/desktop/ui/src/components/tiles/registry.tsx`:
//! maps every [`TileKind`] to its tab icon (`crate::icons::*`) and body renderer in `kinds::*`,
//! rendering `TileLeaf` inside its Trellis pane.
//! Owned by lane `panes-adapter-tiles`.

use rune::{Cx, El};

use crate::app::State;
use crate::panes::{TileId, TileKind};

pub fn tile_icon_svg(kind: TileKind) -> &'static str {
    todo!("panes-adapter-tiles: registry::tile_icon_svg")
}

pub fn view_tile_leaf(
    s: &State,
    cx: &mut Cx<State>,
    tile_id: &TileId,
    is_first_panel: bool,
    visible: bool,
) -> El {
    todo!("panes-adapter-tiles: registry::view_tile_leaf")
}
