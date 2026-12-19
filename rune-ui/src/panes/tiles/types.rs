//! Port of `crates/desktop/ui/src/components/tiles/types.ts`: shared tile descriptor types.
//! Owned by lane `panes-adapter-tiles`.

use rune::{Cx, El};

use crate::app::State;
use crate::panes::TileRecord;
use crate::panes::tiles::tile_context::TileContext;

pub type TileBodyFn = fn(&State, &mut Cx<State>, &TileRecord, &TileContext) -> El;
