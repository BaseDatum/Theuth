//! Tab bar, individual tabs, overflow scrolling, badge/dot/close hover rules, and tab keyboard
//! navigation mirroring `@danfessler/trellis` `workspace.ts` + `style.css` 1:1.
//! Owned by lane `trellis-tabs`.

use rune::{Cx, El, KeyEvent};

use crate::model::{PanelNode, Rect, ViewRenderer};
use crate::style::ThemeTokens;
use crate::workspace::{Workspace, WorkspaceAccess};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarMode {
    Normal,
    Overlay,
    Hidden,
}

/// Resolve the effective tab-bar mode for `panel` (`always` / `auto` / `never` / `overlay`).
pub fn bar_mode(ws: &Workspace, panel: &PanelNode) -> BarMode {
    todo!("trellis-tabs: bar_mode")
}

/// Height reserved above the panel surface (`tokens.tabbar_height` when `BarMode::Normal`, else `0`).
pub fn bar_height(ws: &Workspace, panel: &PanelNode, tokens: &ThemeTokens) -> f64 {
    match bar_mode(ws, panel) {
        BarMode::Normal => f64::from(tokens.tabbar_height),
        BarMode::Overlay | BarMode::Hidden => 0.0,
    }
}

/// Compute horizontal scroll offset needed to keep `tab_index` visible inside a tab strip of width
/// `strip_width` with 8 px reveal margin (`revealTab` in `workspace.ts:3435`).
pub fn reveal_tab(scroll_left: f32, strip_width: f32, tab_left: f32, tab_width: f32) -> f32 {
    todo!("trellis-tabs: reveal_tab")
}

/// Render a panel's tab bar (`data-trellis-part="tabbar"`):
/// scrollable tab list, active tab flared corners & focused 2 px top accent, badge pill / dot
/// yielding to close `×` on hover, middle-click close, drag-to-reorder & detach, right-click
/// context menu, double-click maximize, active view accessory slot, and panel menu `⋯` button.
pub fn view_tabbar<S: 'static, R: ViewRenderer<S>>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    renderer: &R,
    panel: &PanelNode,
    panel_rect: Rect,
    mode: BarMode,
    compact: bool,
    is_first_panel: bool,
    tokens: &ThemeTokens,
) -> El {
    todo!("trellis-tabs: view_tabbar")
}

/// Handle `ArrowLeft`, `ArrowRight`, `Home`, `End`, `Delete`, `Shift+F10` on a focused tab strip.
pub fn tab_keydown(ws: &mut Workspace, panel_id: &str, event: &KeyEvent) -> bool {
    todo!("trellis-tabs: tab_keydown")
}
