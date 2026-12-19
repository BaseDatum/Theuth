//! Library return-origin banner & back navigation (`components/library/origin.ts`, `moved.ts`, `names.ts`).
//!
//! Owned by lane `library-core`.

use rune::{Cx, El, Tx};

use crate::app::State;
use crate::library::router::ViewHost;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryOrigin {
    pub path: String,
    pub label: String,
}

pub fn set_origin(s: &mut State, path: impl Into<String>, label: impl Into<String>) {
    s.library.origin = Some(LibraryOrigin {
        path: path.into(),
        label: label.into(),
    });
}

pub fn clear_origin(s: &mut State) {
    s.library.origin = None;
}

/// Render the compact `"← Back to Library"` band when a viewer was opened from `/library`.
pub fn origin_back_band(_s: &State, _cx: &mut Cx<State>, _host: &ViewHost) -> Option<El> {
    todo!("lane library-core: render origin back band matching origin.ts")
}

/// Redirect `/settings/<moved>` tabs (`skills`, `secrets`, `environments`) to their Library/Vault paths.
pub fn moved_tab(tab: &str) -> Option<&'static str> {
    match tab {
        "skills" => Some("/skills"),
        "secrets" => Some("/secrets"),
        "environments" => Some("/vault/environments"),
        _ => None,
    }
}

/// Split an MCP tool name after underscore runs for clean line-wrapping (`components/library/names.ts`).
pub fn mcp_name_segments(_name: &str) -> Vec<&str> {
    todo!("lane library-core: split name after underscore runs")
}
