//! Port of `EngineSwitcher` (`crates/desktop/ui/src/components/link/EngineSwitcher.tsx`).
//!
//! Hidden on desktop when only the local engine is configured; shows a switcher dropdown when
//! multiple engines/peers are available.
//! Owned by the `sidebar-shell` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

/// Expanded or compact (rail) engine switcher control.
pub fn engine_switcher(s: &State, cx: &mut Cx<State>, compact: bool) -> El {
    todo!("sidebar-shell: engine_switcher")
}
