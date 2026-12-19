//! Panel context menu, built-in menu actions, submenu support, and keyboard navigation
//! mirroring `@danfessler/trellis` `src/runtime/menu.ts` + `workspace.ts` 1:1.
//! Owned by lane `trellis-tabs`.

use rune::{Cx, El, KeyEvent};

use crate::model::{PanelNode, Region, ViewInfo};
use crate::style::ThemeTokens;
use crate::workspace::{Workspace, WorkspaceAccess};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BuiltInMenuId {
    Maximize,
    Float,
    Dock,
    Move,
    SplitRight,
    SplitBelow,
    Hide,
    Close,
    CloseOthers,
}

impl BuiltInMenuId {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Maximize => "maximize",
            Self::Float => "float",
            Self::Dock => "dock",
            Self::Move => "move",
            Self::SplitRight => "split-right",
            Self::SplitBelow => "split-below",
            Self::Hide => "hide",
            Self::Close => "close",
            Self::CloseOthers => "close-others",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuAction {
    BuiltIn { id: BuiltInMenuId, panel_id: String, view_id: String },
    MoveToPanel { view_id: String, target_panel_id: String },
    Custom(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    pub id: Option<String>,
    pub label: String,
    pub shortcut: Option<String>,
    pub disabled: bool,
    pub checked: Option<bool>,
    pub danger: bool,
    pub action: Option<MenuAction>,
    pub items: Option<Vec<MenuItem>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuEntry {
    Item(MenuItem),
    Separator,
}

#[derive(Clone, Debug)]
pub struct PanelMenuContext {
    pub panel_id: String,
    pub view: ViewInfo,
    pub region: Region,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAlign {
    Start,
    End,
}

#[derive(Clone, Debug)]
pub struct MenuRequest {
    pub entries: Vec<MenuEntry>,
    pub x: f64,
    pub y: f64,
    pub align: MenuAlign,
    pub panel_id: String,
}

#[derive(Clone, Debug, Default)]
pub struct MenuState {
    pub open_request: Option<MenuRequest>,
    pub focused_index: Option<usize>,
    pub open_submenu_index: Option<usize>,
    pub submenu_focused_index: Option<usize>,
}

/// Remove leading, trailing, and repeated consecutive separators (`tidyMenu`).
pub fn tidy_menu(entries: Vec<MenuEntry>) -> Vec<MenuEntry> {
    todo!("trellis-tabs: tidy_menu")
}

/// Build the default built-in panel menu items (`maximize`, `float`/`dock`, `move` submenu
/// with other panels + `split-right` + `split-below`, `hide`, separator, `close`, `close-others`).
pub fn built_in_menu(ws: &Workspace, panel: &PanelNode) -> Vec<MenuEntry> {
    todo!("trellis-tabs: built_in_menu")
}

/// Assemble and tidy the final panel menu entries (view type items + separator + built-ins).
pub fn panel_menu_entries(ws: &Workspace, panel: &PanelNode) -> Vec<MenuEntry> {
    todo!("trellis-tabs: panel_menu_entries")
}

pub fn execute_menu_action(ws: &mut Workspace, action: &MenuAction) {
    todo!("trellis-tabs: execute_menu_action")
}

pub fn menu_keydown(ws: &mut Workspace, event: &KeyEvent) -> bool {
    todo!("trellis-tabs: menu_keydown")
}

/// Render the open Trellis context menu + optional cascading submenu (120 ms open animation).
pub fn view_menu<S: 'static>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    tokens: &ThemeTokens,
) -> Option<El> {
    todo!("trellis-tabs: view_menu")
}
