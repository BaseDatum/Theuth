//! ArtifactCard (code, HTML, SVG, Mermaid, PDF, CSV, markdown, image preview, version switcher, export, open in tile/panel).
//! Lane: `session-artifacts`. React source: `crates/desktop/ui/src/components/chat/ArtifactCard.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-artifacts: render ArtifactCard")
}
