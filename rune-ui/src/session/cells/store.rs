//! Cell run/kernel store and live `subscribe_events` cell reducer (`cell_run`, `cell_stop`, `cell_output`, `cell_kernel_*`).
//! Lane: `session-cells`. React source: `crates/desktop/ui/src/components/cells/store.ts`.

#![allow(dead_code, unused_variables)]

use rune::Tx;

use crate::app::State;
use crate::wire::Event;

pub fn start(s: &mut State) {
    todo!("session-cells: hydrate live cell runs via CellLive RPC")
}

pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    todo!("session-cells: reduce cell run and output events")
}
