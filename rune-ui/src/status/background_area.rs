//! BackgroundArea, BackgroundCard, and Folded Horizon drawer animation above the session composer.
//! Lane: `status-tray`. React source: `crates/desktop/ui/src/components/chat/{BackgroundArea.tsx,BackgroundCard.tsx,background.ts}`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El, Tx};

use crate::app::State;

pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let _ = (s, now, tx);
    false
}

pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    todo!("status-tray: render BackgroundArea compact tray + Folded Horizon drawer")
}
