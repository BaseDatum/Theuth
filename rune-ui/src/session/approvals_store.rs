//! Pending approvals, approval groups, secret batches, asks, and element forms store + RPC resolvers.
//! Lane: `session-store`. React source: `crates/desktop/ui/src/store/{approvals,approval-groups-core,approval-groups,secret-batch-core,secret-batch,element-forms}.ts`.

#![allow(dead_code, unused_variables)]

use rune::Tx;

use crate::app::State;
use crate::wire::Event;

pub fn start(s: &mut State) {
    todo!("session-store: hydrate pending approvals/asks/secrets")
}

pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    todo!("session-store: handle Approval/Ask/Secret/ElementForm events")
}

pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let _ = (s, now, tx);
    false
}
