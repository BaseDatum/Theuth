//! OpenUI context & action provider for Deck sections.
//!
//! Owned by lane `deck-sections`.

#![allow(dead_code, unused_imports, unused_variables)]

#[derive(Clone, Debug, Default)]
pub struct OpenUiDeckCtx {
    pub deck_id: String,
    pub section_id: String,
}
