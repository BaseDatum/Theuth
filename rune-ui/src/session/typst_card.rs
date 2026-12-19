//! Typst fence & multi-page document viewer (`TypstBlock`, `TypstDocPane`, `TypstPage`, `PageStrip`, `Present`).
//! Lane: `session-artifacts`. React source: `crates/desktop/ui/src/components/chat/TypstBlock.tsx`, `components/typst/*`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(s: &State, cx: &mut Cx<State>, key: &str, source: &str, session_id: &str) -> El {
    todo!("session-artifacts: render TypstBlock pages with PageStrip and Present controls")
}
