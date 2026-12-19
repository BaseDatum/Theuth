//! ImageGalleryLightbox (grid, filmstrip, keyboard nav, zoom/pan, MediaTile body).
//! Lane: `session-media`. React source: `crates/desktop/ui/src/components/media/image/ImageGalleryLightbox.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LightboxState {
    pub open: bool,
    pub active_index: usize,
    pub items: Vec<String>,
}

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-media: render ImageGallery grid and Lightbox overlay")
}
