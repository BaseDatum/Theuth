//! Port of `crates/desktop/ui/src/lib/popout.ts`: pop-out to secondary OS windows via
//! Rune multi-window (`Tx::open_window`), `can_popout`, `open_popout`, and `view_window`.
//! Owned by lane `panes-adapter-tiles`.

use rune::{Cx, El, Tx};

use crate::app::State;
use crate::panes::PopoutTarget;

pub fn can_popout() -> bool {
    true
}

pub fn open_popout(s: &mut State, target: PopoutTarget, tx: &mut Tx) -> String {
    todo!("panes-adapter-tiles: lib_popout::open_popout")
}

pub fn view_window(s: &State, cx: &mut Cx<State>, win_key: &str) -> El {
    todo!("panes-adapter-tiles: lib_popout::view_window")
}
