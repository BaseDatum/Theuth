//! Live `subscribe_events` reducer updating `SessionSlice` entries, streaming deltas, tools, todos, and next steps.
//! Lane: `session-store`. React source: `crates/desktop/ui/src/store/reduce.ts`.

#![allow(dead_code, unused_variables)]

use rune::Tx;

use crate::app::State;
use crate::wire::Event;

pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    todo!("session-store: reduce wire::Event into SessionSlice entries and rebuild rows")
}
