//! The Library surface (`/library`, `/tools`, `/skills`), unified source registry, omnibox token
//! filter, route dispatcher for all library/viewer paths, and Surface 4 headless scenes.
//!
//! Ports `crates/desktop/ui/src/routes/library.tsx` and `components/library/*`.

#![allow(dead_code, unused_imports, unused_variables)]

// Owned by lane `library-core`
pub mod filter;
pub mod grouping;
pub mod items;
pub mod origin;
pub mod router;
pub mod sources_registry;

// Owned by lanes `library-sources-a` and `library-sources-b`
pub mod sources;

// Owned by lane `library-ui`
pub mod omnibox;
pub mod overview;
pub mod page;
pub mod scrollable_chip_row;
pub mod unified_library;
pub mod web_archive_grid;

// Owned by lane `library-tools`
pub mod add_mcp_dialog;
pub mod always_ask_select;
pub mod builtins;
pub mod mcp_home;
pub mod tool_categories;
pub mod tools;

// Owned by lane `library-skills`
pub mod skills;

// Owned by lane `library-scenes`
pub mod scenes;

use std::collections::{BTreeMap, HashMap};

use rune::{KeyEvent, Tx};

use crate::app::State;
use crate::panes::TileId;
use crate::wire;

pub use filter::{FilterToken, LibrarySort, ParsedFilter, UpdatedWindow};
pub use origin::LibraryOrigin;
pub use router::{LibraryRoute, ViewHost};
pub use sources_registry::{LibraryItemType, LibraryRow, LibrarySource, LibrarySourceState, RowAction, RowStatusTone};

/// Top-level Library state stored on `crate::app::State::library`.
#[derive(Default)]
pub struct LibraryState {
    pub items: items::LibraryItemsState,
    pub ui: unified_library::UnifiedLibraryUiState,
    pub omnibox: omnibox::OmniboxState,
    pub origin: Option<LibraryOrigin>,
    pub tools: tools::ToolsState,
    pub skills: skills::SkillsState,
    /// Per-`TileKind::View` navigation history stack (`panes/tiles/kinds/view.rs` memory router).
    pub view_tile_history: HashMap<TileId, Vec<String>>,
    /// Per-tile derived titles synced back by active viewers.
    pub view_tile_titles: BTreeMap<TileId, String>,
}

pub fn start(s: &mut State) {
    items::start(s);
    tools::start(s);
    skills::start(s);
}

pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    items::on_event(s, ev, tx);
    tools::on_event(s, ev, tx);
    skills::on_event(s, ev, tx);
}

pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    items::poll(s, now, tx) | tools::poll(s, now, tx) | skills::poll(s, now, tx)
}

pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    unified_library::on_key(s, k, tx)
        || tools::on_key(s, k, tx)
        || skills::on_key(s, k, tx)
}
