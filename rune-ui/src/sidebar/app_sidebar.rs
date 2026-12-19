//! Desktop left sidebar frame (expanded + 56 pt icon rail), drag-resize handle, and shortcuts.
//!
//! Ports `components/ui/sidebar.tsx`, `components/ui/resize-handle.tsx`, and
//! `components/sidebar/AppSidebar.tsx`.
//! Owned by the `sidebar-shell` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;

pub const SIDEBAR_WIDTH_DEFAULT: f32 = 256.0;
pub const SIDEBAR_WIDTH_MIN: f32 = 192.0;
pub const SIDEBAR_WIDTH_MAX: f32 = 448.0;
pub const SIDEBAR_WIDTH_ICON: f32 = 56.0;

/// State owned by the `sidebar-shell` lane (`State::sidebar.shell`).
pub struct ShellState {
    pub open: bool,
    pub rail_enabled: bool,
    pub width: f32,
    pub dragging: bool,
    pub new_chat_on_open: bool,
    pub engine_menu_open: bool,
    pub update_ready: bool,
    pub app_version: String,
    pub active_nav_stub: Option<String>,
}

impl Default for ShellState {
    fn default() -> Self {
        Self {
            open: true,
            rail_enabled: true,
            width: SIDEBAR_WIDTH_DEFAULT,
            dragging: false,
            new_chat_on_open: false,
            engine_menu_open: false,
            update_ready: false,
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            active_nav_stub: None,
        }
    }
}

/// Render the desktop sidebar (expanded or collapsed 56 pt rail) plus shared sidebar portals.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-shell: view")
}

/// Toggle expanded <-> collapsed icon rail (and sync `s.new_chat` header flags).
pub fn toggle(s: &mut State, tx: &mut Tx) {
    todo!("sidebar-shell: toggle")
}

/// Explicitly set open/collapsed state and sync `s.new_chat` header flags.
pub fn set_open(s: &mut State, open: bool) {
    s.sidebar.shell.open = open;
    crate::sidebar::sync_header_flags(s);
}

/// Window-level key preview handler (`⌘B` / `⇧⌘S` sidebar toggle, `⌘1`..`⌘9` space switching).
pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    todo!("sidebar-shell: on_key")
}
