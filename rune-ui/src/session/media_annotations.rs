//! AnnotationLayer (draw/pin/text/eraser strokes over images and media frames, synced via `media_notes` RPC).
//! Lane: `session-media`. React source: `crates/desktop/ui/src/components/media/image/{AnnotationLayer,controlBus,notesAdapter}.*`, `player/AnnotationBridge.ts`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_toolbar(s: &State, cx: &mut Cx<State>, key: &str) -> El {
    todo!("session-media: render AnnotationLayer tool strip")
}
