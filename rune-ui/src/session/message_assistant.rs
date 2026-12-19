//! Assistant message with streaming `rune_kit::Markdown`, blinking caret, custom fence dispatch (`json-render`, `openui`, `mermaid`, `typst`, `model3d`, `cell`, `widget`), action bar, and Stamp.
//! Lane: `session-messages`. React source: `crates/desktop/ui/src/components/chat/MessageAssistant.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-messages: render MessageAssistant markdown, custom fences, streaming caret, and Stamp")
}
