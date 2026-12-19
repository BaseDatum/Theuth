//! Status bar store: notices ring buffer & expiry, 60 s event-rate buckets, pause-all state, desktop-viewing, public-shares, events-blip.
//! Lane: `status-bar`. React source: `crates/desktop/ui/src/store/{notices,event-rate,pause-all,events-status,desktop-viewing,public-shares}.ts`.

#![allow(dead_code, unused_variables)]

use rune::Tx;

use crate::app::State;
use crate::status::NoticeItem;
use crate::wire::Event;

pub fn start(s: &mut State) {
    todo!("status-bar: fetch PauseAllGet and initial status counters")
}

pub fn push_notice(s: &mut State, notice: NoticeItem) {
    todo!("status-bar: push notice, trigger Plucked-Cord snap (-1), set expiry")
}

pub fn dismiss_notice(s: &mut State, id: &str) {
    todo!("status-bar: dismiss active notice, hold 200 ms fade, trigger Plucked-Cord stretch (+1)")
}

pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    todo!("status-bar: increment event-rate bucket, update last_rx_ms, reduce PauseAll/Notice/DesktopViewing/PublicShare events")
}

pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let _ = (s, now, tx);
    false
}
