//! Port of `crates/desktop/ui/src/components/tiles/types.ts`:
//! shared tile body function pointer type and kind descriptor metadata.

use rune::{Cx, El};

use crate::app::State;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::{TileKind, TileRecord};

/// Uniform render function for every tile kind body.
pub type TileBodyFn = fn(&State, &mut Cx<State>, &TileRecord, &TileContext) -> El;

/// Static metadata describing a registered [`TileKind`].
#[derive(Clone, Copy, Debug)]
pub struct TileDescriptor {
    pub kind: TileKind,
    pub default_title: &'static str,
    pub real_body: bool,
}
