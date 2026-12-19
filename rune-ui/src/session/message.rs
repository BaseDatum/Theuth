//! Exhaustive `Entry` dispatcher across all 28 `EntryKind` variants + Tombstone + PromptCard + FormPromptCard.
//! Lane: `session-transcript`. React source: `crates/desktop/ui/src/components/chat/Message.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry, PromptRef};

pub fn view_entry(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    prompts: &[PromptRef],
) -> El {
    todo!("session-transcript: dispatch EntryKind to specialized card renderer")
}

pub fn view_prompt(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    prompt: &PromptRef,
    from: Option<&str>,
) -> El {
    todo!("session-transcript: dispatch loose/subagent PromptRef to ApprovalCard/AskCard/SecretRequestCard")
}
