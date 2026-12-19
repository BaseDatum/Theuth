//! Reusable status bar atoms: StatusDot, KindTag, QueuedChip, NeedsYou badge, Reconnect countdown + Relaunch offer.
//! Lane: `status-bar`. React source: `crates/desktop/ui/src/components/status/parts.tsx`, `PhoneStatusLine.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::status::model::Dot;
use crate::status::NoticeKind;

pub fn status_dot(cx: &Cx<State>, dot: Dot, small: bool) -> El {
    todo!("status-bar: render StatusDot with 2.4 s LoopSpec pulse when dot.pulse")
}

pub fn kind_tag(cx: &Cx<State>, kind: NoticeKind) -> El {
    todo!("status-bar: render 14 px pill KindTag")
}

pub fn needs_you_count(s: &State) -> usize {
    todo!("status-bar: compute lane-1 needs-you count from pending approvals + asks + secrets")
}
