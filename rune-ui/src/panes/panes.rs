//! Port of `crates/desktop/ui/src/components/chat/Panes.tsx`:
//! mounts the standalone `trellis::workspace_view` via [`TheuthViewRenderer`], configures
//! `floating: None`, `navigation: Focus`, `keymap: { FrameToggle: "Mod+Alt+Enter" }`, custom
//! panel menu (filtering unused float/hide + appending "Reopen closed" submenu), `CornerTabs`
//! macOS traffic-light start inset, `EmptyWorkspace`, sidebar drag drop-zone overlay, and
//! phone single-pane fallback.
//! Owned by lane `panes-adapter-core`.

use rune::{Cx, El};
use trellis::{MenuEntry, PanelMenuContext, ViewRenderCtx, ViewRenderer, WorkspaceAccess};

use crate::app::State;

pub struct TheuthViewRenderer;

impl ViewRenderer<State> for TheuthViewRenderer {
    fn render_content(&self, state: &State, cx: &mut Cx<State>, ctx: &ViewRenderCtx) -> El {
        crate::panes::pane_leaf::render_pane_leaf(state, cx, ctx)
    }

    fn render_tab_icon(&self, state: &State, cx: &mut Cx<State>, ctx: &ViewRenderCtx) -> Option<El> {
        crate::panes::pane_leaf::render_tab_icon(state, cx, ctx)
    }

    fn render_empty(&self, state: &State, cx: &mut Cx<State>) -> Option<El> {
        Some(view_empty_workspace(state, cx))
    }

    fn customize_panel_menu(
        &self,
        state: &State,
        entries: Vec<MenuEntry>,
        ctx: &PanelMenuContext,
    ) -> Vec<MenuEntry> {
        customize_panel_menu(state, entries, ctx)
    }
}

pub fn workspace_access() -> WorkspaceAccess<State> {
    WorkspaceAccess {
        get: |s| &s.panes.ws,
        get_mut: |s| &mut s.panes.ws,
    }
}

pub fn customize_panel_menu(
    s: &State,
    entries: Vec<MenuEntry>,
    ctx: &PanelMenuContext,
) -> Vec<MenuEntry> {
    todo!("panes-adapter-core: panes::customize_panel_menu")
}

pub fn view_empty_workspace(s: &State, cx: &mut Cx<State>) -> El {
    todo!("panes-adapter-core: panes::view_empty_workspace")
}

pub fn view_sidebar_drag_overlay(s: &State, cx: &mut Cx<State>) -> Option<El> {
    todo!("panes-adapter-core: panes::view_sidebar_drag_overlay")
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    todo!("panes-adapter-core: panes::view")
}
