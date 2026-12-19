//! Port of `crates/desktop/ui/src/components/tiles/*` (1 Rust file per React file).
//! Owned by lane `panes-adapter-tiles`.

pub mod host;
pub mod kinds;
pub mod open;
pub mod registry;
pub mod tile_context;
pub mod tile_frame;
pub mod types;

pub use open::{open_surface_tile, open_view_from_card, talk_pane_to_keep};
pub use registry::{
    render_tile, tile_dedupe_key, tile_icon, tile_icon_svg, tile_popout_url, tile_title,
    view_popped_tile, view_tile_leaf,
};
pub use tile_context::TileContext;
