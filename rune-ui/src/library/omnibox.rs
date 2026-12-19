//! Tokenized omnibox search bar with removable filter chips and suggestion dropdown.
//!
//! Ports `crates/desktop/ui/src/components/library/LibraryOmnibox.tsx`.
//!
//! Owned by lane `library-ui`.

use rune::{Cx, El};

use crate::app::State;

#[derive(Default)]
pub struct OmniboxState {
    pub draft: String,
    pub focused: bool,
    pub dropdown_open: bool,
    pub active_suggestion: usize,
}

pub fn view(_s: &State, _cx: &mut Cx<State>) -> El {
    todo!("lane library-ui: render LibraryOmnibox with token chips + suggestion dropdown")
}
