//! Port of `crates/desktop/ui/src/components/chat/web-native-frame.ts`: bounds synchronization
//! and visibility gating for native embedded web views inside Trellis panes.
//! Owned by lane `panes-adapter-tiles`.

use trellis::Rect;

use crate::app::State;

pub fn sync_native_frame(s: &mut State, web_id: &str, bounds: Rect, visible: bool) {
    todo!("panes-adapter-tiles: web_native_frame::sync_native_frame")
}
