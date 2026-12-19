//! Unified `/library` page (`crates/desktop/ui/src/components/library/UnifiedLibrary.tsx`).
//!
//! Dense virtualized list (newest first), omnibox token search, multi-select type chips with live
//! counts, project/updated/sort filter row, WebArchiveGrid card mode when exclusively filtering
//! `type:archive`, `New` menu, archive-URL prompt, row overflow menus, and hover actions.
//!
//! Owned by lane `library-ui`.

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::filter::{FilterToken, LibrarySort};
use crate::library::router::ViewHost;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArchiveLayoutMode {
    #[default]
    Grid,
    List,
}

#[derive(Default)]
pub struct UnifiedLibraryUiState {
    pub tokens: Vec<FilterToken>,
    pub free_text: String,
    pub sort: LibrarySort,
    pub archive_layout: ArchiveLayoutMode,
    pub selected_index: Option<usize>,
    pub new_menu_open: bool,
    pub archive_url_open: bool,
    pub archive_url_draft: String,
    pub archive_url_busy: bool,
    pub row_menu_key: Option<String>,
    pub delete_confirm_key: Option<String>,
    pub space_lens_bypassed: bool,
}

pub fn view(_s: &State, _cx: &mut Cx<State>, _host: &ViewHost) -> El {
    todo!("lane library-ui: render UnifiedLibrary page")
}

pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}
