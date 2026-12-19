//! MediaPlayerCard, VideoCard, and AudioCard (transport, scrub bar, waveform peaks, captions, thumbnails, speed/volume/mute).
//! Lane: `session-media`. React source: `crates/desktop/ui/src/components/media/player/*`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-media: render VideoCard / AudioCard / MediaPlayerCard")
}
