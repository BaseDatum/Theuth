//! All 39 core + deck `json-render` UI components (Card..ResultBanner, Excerpt, Tag) delegating diagram kinds to `surface::diagrams`.
//! Lane: `session-surface-core`. React source: `crates/desktop/ui/src/components/chat/surface/{registry,Excerpt,Tag}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::surface::SurfaceSpec;

pub fn render_node(
    s: &State,
    cx: &mut Cx<State>,
    spec: &SurfaceSpec,
    node_id: &str,
    key_prefix: &str,
    session_id: &str,
) -> El {
    todo!("session-surface-core: render SurfaceElement by kind and recurse over children")
}
