//! Peers panel, RosterCard, PresenceChip, and ContactFiles transfer cards.
//! Lane: `session-peers-harness`. React source: `crates/desktop/ui/src/components/chat/{Peers,RosterCard,ContactFiles}.tsx`, `components/chatshare/PresenceChip.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view_roster_card(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-peers-harness: render RosterCard")
}

pub fn view_contact_file(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-peers-harness: render ContactFiles transfer card")
}

pub fn view_presence_chip(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    todo!("session-peers-harness: render PresenceChip")
}
