//! Port of `crates/desktop/ui/src/lib/tiles.ts`: deterministic `tile_id`, `open_tile`,
//! `close_tile`, and tile metadata updates on `State::panes.tiles`.
//! Owned by lane `panes-adapter-core`.

use rune::Tx;

use crate::app::State;
use crate::panes::{DropEdge, TileId, TileKind};

pub fn tile_id(kind: TileKind, host_session: &str, key: Option<&str>) -> TileId {
    todo!("panes-adapter-core: lib_tiles::tile_id")
}

pub fn open_tile(
    s: &mut State,
    kind: TileKind,
    host_session: String,
    key: Option<String>,
    title: String,
    props: serde_json::Value,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    todo!("panes-adapter-core: lib_tiles::open_tile")
}

pub fn close_tile(s: &mut State, id: &str) {
    todo!("panes-adapter-core: lib_tiles::close_tile")
}

pub fn set_tile_title(s: &mut State, id: &str, title: String) {
    todo!("panes-adapter-core: lib_tiles::set_tile_title")
}
