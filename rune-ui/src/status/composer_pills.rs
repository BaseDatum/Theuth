//! Small pill ("tic tac") chips around the session composer: AdvisorPill, WebPill, DoubleChip, ToolEnvChips, ContactAllowStrip, Pulse, StopHoldMenu + popovers.
//! Lane: `status-tray`. React source: `crates/desktop/ui/src/components/chat/{AdvisorPill,WebPill,DoubleChip,ToolEnvChips,ContactAllowStrip,Pulse,StopHoldMenu}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_strip(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    todo!("status-tray: render AdvisorPill, WebPill, DoubleChip, ToolEnvChips, ContactAllowStrip")
}
