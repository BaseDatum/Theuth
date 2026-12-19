//! Port of `crates/desktop/ui/src/components/tiles/tile-context.tsx`:
//! ambient tile context passed down to tile bodies (`inside_tile`, `visible`, `tiled` / `alone`).

use crate::panes::TileId;

/// Context passed to every tile kind's `view()` function.
#[derive(Clone, Debug)]
pub struct TileContext {
    pub tile_id: TileId,
    pub host_session: String,
    pub inside_tile: bool,
    pub visible: bool,
    pub is_first_panel: bool,
    /// `true` when hosted in the main window's Trellis workspace; `false` when popped out alone
    /// into a secondary native window (`alone() == !tiled`).
    pub tiled: bool,
}

impl TileContext {
    /// Context for a tile rendered inside the main window's Trellis workspace.
    pub fn for_tile(
        tile_id: TileId,
        host_session: String,
        is_first_panel: bool,
        visible: bool,
    ) -> Self {
        Self {
            tile_id,
            host_session,
            inside_tile: true,
            visible,
            is_first_panel,
            tiled: true,
        }
    }

    /// Context for a tile rendered alone in a secondary pop-out window (`alone = true`).
    pub fn for_popout(tile_id: TileId, host_session: String) -> Self {
        Self {
            tile_id,
            host_session,
            inside_tile: true,
            visible: true,
            is_first_panel: true,
            tiled: false,
        }
    }

    /// True when the tile owns its entire secondary window (hides pop-out, close, and sidebar toggle).
    #[inline]
    pub fn alone(&self) -> bool {
        !self.tiled
    }
}
