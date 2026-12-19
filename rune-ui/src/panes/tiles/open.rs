//! Port of `crates/desktop/ui/src/components/tiles/open.ts`:
//! helper openers invoked by session cards, tray items, sidebar links, and agent `show_*` calls
//! (`open_view_from_card`, `open_artifact_tile`, `open_file_tile`, `open_diff_tile`,
//! `open_media_tile`, `open_diagram_tile`, `open_jobs_tile`, `open_context_tile`, `talk_pane_to_keep`).
//! Owned by lane `panes-adapter-tiles`.

use rune::Tx;

use crate::app::State;
use crate::panes::{DropEdge, TileId, TileKind};

pub fn open_view_from_card(
    s: &mut State,
    path: &str,
    title: Option<&str>,
    host_session: &str,
    tx: &mut Tx,
) -> TileId {
    todo!("panes-adapter-tiles: open::open_view_from_card")
}

pub fn open_surface_tile(
    s: &mut State,
    kind: TileKind,
    host_session: &str,
    key: Option<&str>,
    title: &str,
    props: serde_json::Value,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    todo!("panes-adapter-tiles: open::open_surface_tile")
}

pub fn talk_pane_to_keep(s: &State) -> Option<String> {
    todo!("panes-adapter-tiles: open::talk_pane_to_keep")
}
