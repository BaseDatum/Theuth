//! Port of `crates/desktop/ui/src/components/chat/WebFrame.tsx`: embedded web-view tile
//! chrome (URL bar, back/forward/reload, open-external, pop-out, close, and native webview
//! placeholder/host surface).
//! Owned by lane `panes-adapter-tiles`.

use rune::{Cx, El};

use crate::app::State;

pub fn view(s: &State, cx: &mut Cx<State>, web_id: &str, is_first_panel: bool) -> El {
    todo!("panes-adapter-tiles: web_frame::view")
}
