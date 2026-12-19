//! Inline environment (`env_draft`, `env_request`, `env_login`) and profile draft (`profile_draft`) tool cards.
//! Lane: `session-tools-rich`. React source: `crates/desktop/ui/src/components/chat/MessageTool.tsx` (env/profile branches).

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-tools-rich: render inline Env* and ProfileDraft tool cards")
}
