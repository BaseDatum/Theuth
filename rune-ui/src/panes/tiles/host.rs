//! Port of `crates/desktop/ui/src/components/tiles/host.ts`: host session lookup & tile host traits.
//! Owned by lane `panes-adapter-tiles`.

use crate::app::State;
use crate::panes::TileRecord;

pub fn host_session_of<'a>(s: &'a State, tile: &'a TileRecord) -> Option<&'a str> {
    if !tile.host_session.is_empty() {
        Some(&tile.host_session)
    } else {
        s.panes.focused.as_deref()
    }
}
