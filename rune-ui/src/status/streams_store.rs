//! Parallel streams state, visible-row Y-offset map, docked vs overlay drawer toggle, and event reducer.
//! Lane: `status-streams`. React source: `crates/desktop/ui/src/lib/streams.ts`.

#![allow(dead_code, unused_variables)]

use rune::Tx;

use crate::app::State;
use crate::wire::Event;

pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    todo!("status-streams: reduce StreamStart/StreamDone/SiblingNote/StreamUpdated events")
}
