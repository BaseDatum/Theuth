//! Simple transcript rows: MessageCompacted, MessageInfo, MessageVision, Interrupted, AdvisorNoteCard, StreamNoteRow, StreamDone, MeetingCard, LongText.
//! Lane: `session-messages`. React source: `crates/desktop/ui/src/components/chat/{MessageCompacted,MessageInfo,MessageVision,AdvisorNoteCard,StreamNoteRow,MeetingCard,LongText}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-messages: render MessageCompacted/Info/Vision/Interrupted/Advisory/SiblingNote/StreamDone/Meeting")
}
