//! ImageMediaCard (zoom/pan via `rune_kit::media_viewer`, caption, open MediaTile).
//! Lane: `session-media`. React source: `crates/desktop/ui/src/components/media/image/ImageMediaCard.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-media: render ImageMediaCard using rune_kit::media_viewer::MediaViewer")
}
