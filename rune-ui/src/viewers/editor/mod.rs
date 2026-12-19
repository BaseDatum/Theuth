//! Rich block editor over `crate::doc_sync::EngineProvider` (`yrs` XML fragment `"document-store"`).
//!
//! Ports `crates/desktop/ui/src/components/editor/*`.
//! - `viewer-editor-core`: `document_page`, `editor`, `blocks`, `code_block`, `frontmatter_block`,
//!   `file_block`, `image_block`, `note_images`, `note_links`, `task_key_links`, `reveal`, `shortcuts`
//! - `viewer-editor-chrome`: `formatting_toolbar`, `find_bar`, `find_plugin`, `image_lightbox`, `guest_attachments`

#![allow(dead_code, unused_imports, unused_variables)]

// Owned by lane `viewer-editor-core`
pub mod blocks;
pub mod code_block;
pub mod document_page;
pub mod editor;
pub mod file_block;
pub mod frontmatter_block;
pub mod image_block;
pub mod note_images;
pub mod note_links;
pub mod reveal;
pub mod shortcuts;
pub mod task_key_links;

// Owned by lane `viewer-editor-chrome`
pub mod find_bar;
pub mod find_plugin;
pub mod formatting_toolbar;
pub mod guest_attachments;
pub mod image_lightbox;

use std::collections::BTreeMap;

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::viewers::editor::blocks::DocBlock;

#[derive(Clone, Debug, Default)]
pub struct DocEditorInstance {
    pub blocks: Vec<DocBlock>,
    pub yjs_revision: u64,
    pub focused_block_id: Option<String>,
    pub selection_range: Option<(usize, usize)>,
    pub slash_menu_open: bool,
    pub slash_query: String,
    pub slash_index: usize,
    pub active_marks: InlineMarks,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InlineMarks {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub highlight: bool,
}

#[derive(Default)]
pub struct EditorState {
    pub docs: BTreeMap<String, DocEditorInstance>,
    pub find: find_bar::FindBarState,
    pub lightbox: image_lightbox::ImageLightboxState,
}

pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let find_active = find_bar::poll(s, now, tx);
    let reveal_active = reveal::poll(s, now, tx);
    find_active || reveal_active
}

pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    find_bar::on_key(s, k, tx) || shortcuts::on_key(s, k, tx)
}

/// Primary block editor entry point called by `viewers::notes::note_page`.
pub fn view_editor(s: &State, cx: &mut Cx<State>, doc_id: &str, editable: bool) -> El {
    editor::view(s, cx, doc_id, editable)
}
