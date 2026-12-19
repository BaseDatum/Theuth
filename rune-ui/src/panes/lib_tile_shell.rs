//! Port of `crates/desktop/ui/src/lib/tile-shell.ts`: shell chrome coordination (macOS
//! traffic-light `cornerPad` on the top-left `first` pane, sidebar toggle visibility rule).
//! Owned by lane `panes-adapter-core`.

use crate::app::State;

/// True when the pane at top-left (`first`) must reserve macOS traffic-light padding.
pub fn needs_corner_pad(s: &State, is_first_panel: bool) -> bool {
    todo!("panes-adapter-core: lib_tile_shell::needs_corner_pad")
}

/// Horizontal start inset (in points) for `CornerTabs` / top-left pane header:
/// `80.0` (5 rem) when sidebar is fully hidden; `24.0` (1.5 rem) beside the collapsed icon rail.
pub fn corner_tab_inset(s: &State) -> f32 {
    todo!("panes-adapter-core: lib_tile_shell::corner_tab_inset")
}
