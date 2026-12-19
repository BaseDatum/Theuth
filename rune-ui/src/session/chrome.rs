//! Shared transcript chrome: ObservedBar, BroadcastDialog, Reserve, Stamp, disclosure wrapper, ShakeFence, subscription-limit notice.
//! Lane: `session-transcript`. React source: `crates/desktop/ui/src/components/chat/{ObservedBar,BroadcastDialog,Reserve,Stamp,disclosure,ShakeFence,shake,subscription-limit}.*`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_observed_bar(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    todo!("session-transcript: render ObservedBar")
}

pub fn view_stamp(s: &State, cx: &mut Cx<State>, label: &str) -> El {
    todo!("session-transcript: render assistant turn Stamp")
}

pub fn view_broadcast_dialog(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    todo!("session-transcript: render BroadcastDialog")
}
