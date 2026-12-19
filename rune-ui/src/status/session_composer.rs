//! Session-mode ComposerRow wrapping `crate::composer` & `crate::composer_meta` with wide toggle, queued sends, stop/hold, held deadline, and composer pill strip.
//! Lane: `status-tray`. React source: `crates/desktop/ui/src/components/chat/{Composer,LiveSession}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str, wide: bool) -> El {
    todo!("status-tray: render session-mode ComposerRow with HeldStrip, composer pills, ContextMeter, CostPill, and wide toggle")
}
