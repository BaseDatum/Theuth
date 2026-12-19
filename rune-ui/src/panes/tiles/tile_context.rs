//! Port of `crates/desktop/ui/src/components/tiles/tile-context.tsx`:
//! `TileContext` passed into tile bodies (`inside_tile`, `visible`, `tile_id`, `host_session`,
//! `is_first_panel`, `tiled`).
//! Owned by lane `panes-adapter-tiles`.

use crate::panes::TileId;

#[derive(Clone, Debug)]
pub struct TileContext {
    pub tile_id: TileId,
    pub host_session: String,
    pub inside_tile: bool,
    pub visible: bool,
    pub is_first_panel: bool,
    pub tiled: bool,
}
