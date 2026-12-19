//! Global 22 px bottom StatusBar (`WorkspaceChip`, engine dot/name, `PauseAll`, `QueuedChip`, `NeedsYou`, notice slot, `DesktopViewingPill`, `PublicSharePill`, `EventsChip`, Plucked-Cord sparkline).
//! Lane: `status-bar`. React source: `crates/desktop/ui/src/components/status/StatusBar.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub const STATUS_BAR_HEIGHT: f32 = 22.0;

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    todo!("status-bar: render 22 px global bottom StatusBar")
}
