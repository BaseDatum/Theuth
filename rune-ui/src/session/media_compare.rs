//! ImageCompareCard (before/after wipe slider via `rune_kit::media_viewer::ViewerMode::Wipe`).
//! Lane: `session-media`. React source: `crates/desktop/ui/src/components/media/image/ImageCompareCard.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-media: render ImageCompareCard with wipe slider handle")
}
