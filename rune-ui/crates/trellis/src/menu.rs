//! Panel context menu, built-in menu actions, submenu support, and keyboard navigation
//! mirroring `@danfessler/trellis` `src/runtime/menu.ts` + `workspace.ts` 1:1.
//! Owned by lane `trellis-tabs`.

use std::time::Duration;

use rune::{
    Color, Cursor, Cx, El, HasPopup, Icon, Key, KeyEvent, Orientation, Shadow, Spring, SpringPair,
    TextStyle, Transition, Tx, col, el, icon, row, text,
};

use crate::keymap::{self, Command};
use crate::model::{
    Edge, FloatingLayer, PanelNode, Placement, Region, ViewInfo, ViewRenderer, WorkspaceEvent,
};
use crate::navigation::NavigationMode;
use crate::popout_hooks;
use crate::style::ThemeTokens;
use crate::tree;
use crate::workspace::{Workspace, WorkspaceAccess};

// ---------------------------------------------------------------------------
// Built-in 16×16 SVG icons mirroring `src/runtime/dom.ts` 1:1
// ---------------------------------------------------------------------------

pub(crate) static ICON_CLOSE: Icon = Icon {
    name: "trellis-close",
    view: 16.0,
    body: r#"<path d="M4.5 4.5l7 7m0-7l-7 7" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" fill="none"/>"#,
};

pub(crate) static ICON_MORE: Icon = Icon {
    name: "trellis-more",
    view: 16.0,
    body: r#"<circle cx="3.5" cy="8" r="1.25" fill="currentColor"/><circle cx="8" cy="8" r="1.25" fill="currentColor"/><circle cx="12.5" cy="8" r="1.25" fill="currentColor"/>"#,
};

pub(crate) static ICON_CHEVRON: Icon = Icon {
    name: "trellis-chevron",
    view: 16.0,
    body: r#"<path d="M6 4l4 4-4 4" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

pub(crate) static ICON_CHECK: Icon = Icon {
    name: "trellis-check",
    view: 16.0,
    body: r#"<path d="M3.5 8.5l3 3 6-7" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

// ---------------------------------------------------------------------------
// Frozen public menu data model
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Menu construction & tidying
// ---------------------------------------------------------------------------

/// Remove leading, trailing, and repeated consecutive separators (`tidyMenu` in `menu.ts:2620`).
pub fn tidy_menu(entries: Vec<MenuEntry>) -> Vec<MenuEntry> {
    let mut out: Vec<MenuEntry> = Vec::with_capacity(entries.len());
    for entry in entries {
        if matches!(entry, MenuEntry::Separator)
            && (out.is_empty() || matches!(out.last(), Some(MenuEntry::Separator)))
        {
            continue;
        }
        out.push(entry);
    }
    while matches!(out.last(), Some(MenuEntry::Separator)) {
        out.pop();
    }
    out
}

fn is_view_closable(ws: &Workspace, view_id: &str) -> bool {
    let Some(record) = ws.doc.views.get(view_id) else {
        return true;
    };
    ws.options
        .types
        .get(&record.view_type)
        .map_or(true, |def| def.rules.closable)
}

fn shortcut_hint(ws: &Workspace, cmd: Command) -> Option<String> {
    let merged = keymap::merge_keymap(&ws.options.keymap);
    let combo = merged.get(&cmd).and_then(|opt| opt.as_deref())?;
    if combo.is_empty() {
        return None;
    }
    Some(keymap::format_combo(combo, cfg!(target_os = "macos")))
}

fn simple_item(
    id: impl Into<String>,
    label: impl Into<String>,
    shortcut: Option<String>,
    action: MenuAction,
) -> MenuItem {
    MenuItem {
        id: Some(id.into()),
        label: label.into(),
        shortcut,
        disabled: false,
        checked: None,
        danger: false,
        action: Some(action),
        items: None,
    }
}

/// Build the default built-in panel menu items (`maximize`, `float`/`dock`, optional `popout`,
/// `move` submenu with other panels + `split-right` + `split-below`, `hide`, separator, `close`,
/// `close-others`), mirroring `builtInMenu()` in `workspace.ts:4562`.
pub fn built_in_menu(ws: &Workspace, panel: &PanelNode) -> Vec<MenuEntry> {
    let panel_id = panel.id.clone();
    let view_id = panel.selected.clone();
    let region = ws.region_of(&panel_id);
    let mut items: Vec<MenuEntry> = Vec::new();

    if ws.options.navigation != NavigationMode::Off && region != Region::Floating {
        let is_framed = ws.nav.framed.as_deref() == Some(panel_id.as_str());
        items.push(MenuEntry::Item(simple_item(
            BuiltInMenuId::Maximize.as_str(),
            if is_framed { "Restore size" } else { "Maximize" },
            shortcut_hint(ws, Command::FrameToggle),
            MenuAction::BuiltIn {
                id: BuiltInMenuId::Maximize,
                panel_id: panel_id.clone(),
                view_id: view_id.clone(),
            },
        )));
    }

    if region == Region::Floating && ws.options.floating == Some(FloatingLayer::Stage) {
        items.push(MenuEntry::Item(simple_item(
            BuiltInMenuId::Dock.as_str(),
            "Dock beside stage",
            None,
            MenuAction::BuiltIn {
                id: BuiltInMenuId::Dock,
                panel_id: panel_id.clone(),
                view_id: view_id.clone(),
            },
        )));
    } else if region == Region::Floating {
        items.push(MenuEntry::Item(simple_item(
            BuiltInMenuId::Dock.as_str(),
            "Dock",
            None,
            MenuAction::BuiltIn {
                id: BuiltInMenuId::Dock,
                panel_id: panel_id.clone(),
                view_id: view_id.clone(),
            },
        )));
    } else if ws.options.floating.is_some() && ws.allowed(&panel.views, Region::Floating) {
        items.push(MenuEntry::Item(simple_item(
            BuiltInMenuId::Float.as_str(),
            "Float",
            shortcut_hint(ws, Command::PanelFloat),
            MenuAction::BuiltIn {
                id: BuiltInMenuId::Float,
                panel_id: panel_id.clone(),
                view_id: view_id.clone(),
            },
        )));
    }

    // Pop-out entry when the host has installed a pop-out hook.
    if ws.popout_hook.is_some() && !view_id.is_empty() {
        items.push(MenuEntry::Item(simple_item(
            "popout",
            "Pop out",
            None,
            MenuAction::Custom(format!("trellis:popout:{view_id}")),
        )));
    }

    // "Move <title> to" submenu: other allowed panels + New split right / below
    let mut candidate_panels = tree::panels_of(ws.doc.root.as_ref());
    candidate_panels.extend(ws.doc.floating.iter().map(|f| f.panel.clone()));
    let single_view = [view_id.clone()];
    let mut moves: Vec<MenuItem> = candidate_panels
        .into_iter()
        .filter(|p| p.id != panel_id && ws.allowed(&single_view, ws.region_of(&p.id)))
        .map(|p| {
            let label = if p.views.len() > 1 {
                format!("{} +{}", ws.title_of(&p.selected), p.views.len() - 1)
            } else {
                ws.title_of(&p.selected)
            };
            simple_item(
                format!("move:{}", p.id),
                label,
                None,
                MenuAction::MoveToPanel {
                    view_id: view_id.clone(),
                    target_panel_id: p.id,
                },
            )
        })
        .collect();

    if panel.views.len() > 1 && region != Region::Floating {
        moves.push(simple_item(
            BuiltInMenuId::SplitRight.as_str(),
            "New split right",
            None,
            MenuAction::BuiltIn {
                id: BuiltInMenuId::SplitRight,
                panel_id: panel_id.clone(),
                view_id: view_id.clone(),
            },
        ));
        moves.push(simple_item(
            BuiltInMenuId::SplitBelow.as_str(),
            "New split below",
            None,
            MenuAction::BuiltIn {
                id: BuiltInMenuId::SplitBelow,
                panel_id: panel_id.clone(),
                view_id: view_id.clone(),
            },
        ));
    }

    if !moves.is_empty() {
        items.push(MenuEntry::Item(MenuItem {
            id: Some(BuiltInMenuId::Move.as_str().to_owned()),
            label: format!("Move {} to", ws.title_of(&view_id)),
            shortcut: None,
            disabled: false,
            checked: None,
            danger: false,
            action: Some(MenuAction::BuiltIn {
                id: BuiltInMenuId::Move,
                panel_id: panel_id.clone(),
                view_id: view_id.clone(),
            }),
            items: Some(moves),
        }));
    }

    items.push(MenuEntry::Item(simple_item(
        BuiltInMenuId::Hide.as_str(),
        "Hide",
        shortcut_hint(ws, Command::PanelHide),
        MenuAction::BuiltIn {
            id: BuiltInMenuId::Hide,
            panel_id: panel_id.clone(),
            view_id: view_id.clone(),
        },
    )));

    let has_closable = panel.views.iter().any(|v| is_view_closable(ws, v));
    if has_closable {
        items.push(MenuEntry::Separator);
        if is_view_closable(ws, &view_id) {
            items.push(MenuEntry::Item(simple_item(
                BuiltInMenuId::Close.as_str(),
                format!("Close {}", ws.title_of(&view_id)),
                shortcut_hint(ws, Command::ViewClose),
                MenuAction::BuiltIn {
                    id: BuiltInMenuId::Close,
                    panel_id: panel_id.clone(),
                    view_id: view_id.clone(),
                },
            )));
        }
        if panel.views.len() > 1
            && panel
                .views
                .iter()
                .any(|v| v != &view_id && is_view_closable(ws, v))
        {
            items.push(MenuEntry::Item(simple_item(
                BuiltInMenuId::CloseOthers.as_str(),
                "Close other tabs",
                None,
                MenuAction::BuiltIn {
                    id: BuiltInMenuId::CloseOthers,
                    panel_id,
                    view_id,
                },
            )));
        }
    }

    items
}

/// Alias matching the seam name referenced in the lane specification.
pub fn build_panel_menu(ws: &Workspace, panel: &PanelNode) -> Vec<MenuEntry> {
    panel_menu_entries(ws, panel)
}

/// Assemble and tidy the final panel menu entries (view type items + separator + built-ins),
/// mirroring `panelMenuEntries()` in `workspace.ts:4637`.
pub fn panel_menu_entries(ws: &Workspace, panel: &PanelNode) -> Vec<MenuEntry> {
    let view_entries = ws
        .doc
        .views
        .get(&panel.selected)
        .and_then(|rec| ws.options.types.get(&rec.view_type))
        .map(|def| def.menu.clone())
        .unwrap_or_default();

    if !ws.options.panel_menu_enabled {
        return tidy_menu(view_entries);
    }

    let built_ins = built_in_menu(ws, panel);
    let mut all = Vec::with_capacity(view_entries.len() + built_ins.len() + 1);
    if !view_entries.is_empty() {
        all.extend(view_entries);
        all.push(MenuEntry::Separator);
    }
    all.extend(built_ins);
    tidy_menu(all)
}

/// Build customized entries via [`ViewRenderer::customize_panel_menu`] when the host provides one.
pub fn customize_panel_menu_entries<S: 'static, R: ViewRenderer<S>>(
    state: &S,
    ws: &Workspace,
    renderer: &R,
    panel: &PanelNode,
) -> Vec<MenuEntry> {
    let entries = panel_menu_entries(ws, panel);
    if !ws.options.panel_menu_enabled {
        return entries;
    }
    let Some(view) = ws.view_info(&panel.selected) else {
        return entries;
    };
    let ctx = PanelMenuContext {
        panel_id: panel.id.clone(),
        view,
        region: ws.region_of(&panel.id),
    };
    tidy_menu(renderer.customize_panel_menu(state, entries, &ctx))
}

/// Open a panel context menu with precomputed entries at workspace-local `(x, y)`.
pub fn open_menu_with_entries(
    ws: &mut Workspace,
    panel_id: String,
    entries: Vec<MenuEntry>,
    x: f64,
    y: f64,
    align: MenuAlign,
    focus_first: bool,
) {
    let entries = tidy_menu(entries);
    if entries.is_empty() {
        close_menu(ws);
        return;
    }

    let focused_index = if focus_first {
        first_enabled_entry(&entries)
    } else {
        None
    };

    let req = MenuRequest {
        entries,
        x,
        y,
        align,
        panel_id,
    };
    ws.menu = MenuState {
        open_request: Some(req.clone()),
        focused_index,
        open_submenu_index: None,
        submenu_focused_index: None,
    };
    ws.pending_events.push(WorkspaceEvent::MenuRequested(req));
}

/// Close the currently open menu and submenu.
pub fn close_menu(ws: &mut Workspace) {
    ws.menu.open_request = None;
    ws.menu.focused_index = None;
    ws.menu.open_submenu_index = None;
    ws.menu.submenu_focused_index = None;
}

// ---------------------------------------------------------------------------
// Action execution
// ---------------------------------------------------------------------------

pub fn execute_menu_action(ws: &mut Workspace, action: &MenuAction) {
    let fallback_panel_id = ws
        .menu
        .open_request
        .as_ref()
        .map(|r| r.panel_id.clone())
        .or_else(|| ws.focused_panel.clone());

    close_menu(ws);

    match action {
        MenuAction::BuiltIn { id, panel_id, view_id } => match id {
            BuiltInMenuId::Maximize => {
                ws.toggle_frame(panel_id);
            }
            BuiltInMenuId::Float => {
                if ws.options.floating == Some(FloatingLayer::Stage) {
                    ws.toggle_dock(panel_id);
                } else {
                    ws.float(panel_id, None);
                }
            }
            BuiltInMenuId::Dock => {
                if ws.options.floating == Some(FloatingLayer::Stage) {
                    ws.toggle_dock(panel_id);
                } else {
                    let target = if let Some(panel) = ws.find_panel(panel_id) {
                        if tree::find_stage(ws.doc.root.as_ref()).is_some()
                            && ws.allowed(&panel.views, Region::Stage)
                        {
                            Placement::Stage
                        } else {
                            Placement::Beside {
                                beside: ws
                                    .doc
                                    .root
                                    .as_ref()
                                    .map(|r| r.id().to_owned())
                                    .unwrap_or_default(),
                                edge: Edge::Right,
                                share: Some(0.3),
                            }
                        }
                    } else {
                        Placement::Stage
                    };
                    ws.dock(panel_id, target);
                }
            }
            BuiltInMenuId::Move => {}
            BuiltInMenuId::SplitRight => {
                ws.dock(
                    view_id,
                    Placement::Beside {
                        beside: panel_id.clone(),
                        edge: Edge::Right,
                        share: None,
                    },
                );
            }
            BuiltInMenuId::SplitBelow => {
                ws.dock(
                    view_id,
                    Placement::Beside {
                        beside: panel_id.clone(),
                        edge: Edge::Bottom,
                        share: None,
                    },
                );
            }
            BuiltInMenuId::Hide => {
                ws.hide(panel_id, None);
            }
            BuiltInMenuId::Close => {
                ws.close(view_id, false);
            }
            BuiltInMenuId::CloseOthers => {
                if let Some(panel) = ws.find_panel(panel_id) {
                    let others: Vec<String> = panel
                        .views
                        .into_iter()
                        .filter(|v| v != view_id)
                        .collect();
                    for other in others {
                        ws.close(&other, false);
                    }
                }
            }
        },
        MenuAction::MoveToPanel { view_id, target_panel_id } => {
            ws.dock(
                view_id,
                Placement::Into {
                    into: target_panel_id.clone(),
                    index: None,
                },
            );
            ws.focus(view_id);
        }
        MenuAction::Custom(cmd) => {
            if let Some(vid) = cmd.strip_prefix("trellis:popout:") {
                popout_hooks::request_popout(ws, vid);
            } else if cmd == "popout" {
                if let Some(pid) = fallback_panel_id {
                    popout_hooks::popout_panel(ws, &pid);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Keyboard navigation (`menu.ts:2720-2785`)
// ---------------------------------------------------------------------------

fn enabled_entry_indices(entries: &[MenuEntry]) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| match e {
            MenuEntry::Item(item) if !item.disabled => Some(i),
            _ => None,
        })
        .collect()
}

fn first_enabled_entry(entries: &[MenuEntry]) -> Option<usize> {
    enabled_entry_indices(entries).into_iter().next()
}

fn enabled_sub_indices(items: &[MenuItem]) -> Vec<usize> {
    items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| (!item.disabled).then_some(i))
        .collect()
}

fn step_enabled(enabled: &[usize], current: Option<usize>, delta: isize) -> Option<usize> {
    if enabled.is_empty() {
        return None;
    }
    let len = enabled.len() as isize;
    match current.and_then(|cur| enabled.iter().position(|&idx| idx == cur)) {
        Some(pos) => {
            let next = (pos as isize + delta).rem_euclid(len) as usize;
            Some(enabled[next])
        }
        None => {
            if delta >= 0 {
                enabled.first().copied()
            } else {
                enabled.last().copied()
            }
        }
    }
}

pub fn menu_keydown(ws: &mut Workspace, event: &KeyEvent) -> bool {
    let Some(req) = ws.menu.open_request.clone() else {
        return false;
    };

    // If a submenu is open, handle keys within the submenu first.
    if let Some(sub_parent_idx) = ws.menu.open_submenu_index {
        let sub_items = match req.entries.get(sub_parent_idx) {
            Some(MenuEntry::Item(item)) => item.items.as_deref().unwrap_or(&[]),
            _ => &[],
        };
        let enabled = enabled_sub_indices(sub_items);

        match &event.key {
            Key::Down => {
                ws.menu.submenu_focused_index =
                    step_enabled(&enabled, ws.menu.submenu_focused_index, 1);
                return true;
            }
            Key::Up => {
                ws.menu.submenu_focused_index =
                    step_enabled(&enabled, ws.menu.submenu_focused_index, -1);
                return true;
            }
            Key::Home => {
                ws.menu.submenu_focused_index = enabled.first().copied();
                return true;
            }
            Key::End => {
                ws.menu.submenu_focused_index = enabled.last().copied();
                return true;
            }
            Key::Left | Key::Escape => {
                ws.menu.open_submenu_index = None;
                ws.menu.submenu_focused_index = None;
                ws.menu.focused_index = Some(sub_parent_idx);
                return true;
            }
            Key::Tab => {
                close_menu(ws);
                return true;
            }
            Key::Enter => {
                if let Some(sub_idx) = ws.menu.submenu_focused_index {
                    if let Some(item) = sub_items.get(sub_idx) {
                        if !item.disabled {
                            if let Some(action) = item.action.clone() {
                                execute_menu_action(ws, &action);
                            } else {
                                close_menu(ws);
                            }
                        }
                    }
                }
                return true;
            }
            Key::Text(s) if s == " " => {
                if let Some(sub_idx) = ws.menu.submenu_focused_index {
                    if let Some(item) = sub_items.get(sub_idx) {
                        if !item.disabled {
                            if let Some(action) = item.action.clone() {
                                execute_menu_action(ws, &action);
                            } else {
                                close_menu(ws);
                            }
                        }
                    }
                }
                return true;
            }
            _ => return false,
        }
    }

    // Root menu keyboard navigation
    let enabled = enabled_entry_indices(&req.entries);
    match &event.key {
        Key::Down => {
            ws.menu.focused_index = step_enabled(&enabled, ws.menu.focused_index, 1);
            true
        }
        Key::Up => {
            ws.menu.focused_index = step_enabled(&enabled, ws.menu.focused_index, -1);
            true
        }
        Key::Home => {
            ws.menu.focused_index = enabled.first().copied();
            true
        }
        Key::End => {
            ws.menu.focused_index = enabled.last().copied();
            true
        }
        Key::Right => {
            if let Some(idx) = ws.menu.focused_index {
                if let Some(MenuEntry::Item(item)) = req.entries.get(idx) {
                    if !item.disabled {
                        if let Some(sub) = &item.items {
                            if !sub.is_empty() {
                                ws.menu.open_submenu_index = Some(idx);
                                ws.menu.submenu_focused_index =
                                    enabled_sub_indices(sub).into_iter().next();
                            }
                        }
                    }
                }
            }
            true
        }
        Key::Left => true,
        Key::Escape | Key::Tab => {
            close_menu(ws);
            true
        }
        Key::Enter => {
            activate_root_focused(ws, &req);
            true
        }
        Key::Text(s) if s == " " => {
            activate_root_focused(ws, &req);
            true
        }
        _ => false,
    }
}

fn activate_root_focused(ws: &mut Workspace, req: &MenuRequest) {
    let Some(idx) = ws.menu.focused_index else {
        return;
    };
    let Some(MenuEntry::Item(item)) = req.entries.get(idx) else {
        return;
    };
    if item.disabled {
        return;
    }
    if let Some(sub) = &item.items {
        if !sub.is_empty() {
            ws.menu.open_submenu_index = Some(idx);
            ws.menu.submenu_focused_index = enabled_sub_indices(sub).into_iter().next();
            return;
        }
    }
    if let Some(action) = item.action.clone() {
        execute_menu_action(ws, &action);
    } else {
        close_menu(ws);
    }
}

// ---------------------------------------------------------------------------
// Rendering (`menu.ts` + `style.css:845-922`)
// ---------------------------------------------------------------------------

const MENU_MIN_W: f32 = 190.0;
const MENU_MAX_W: f32 = 320.0;
const MENU_PAD: f32 = 5.0;
const MENU_ITEM_H: f32 = 28.0;
const MENU_SEP_H: f32 = 9.0; // 1px line + 4px top + 4px bottom margin
const MENU_EDGE_MARGIN: f64 = 4.0;

fn estimate_entries_height(entries: &[MenuEntry]) -> f64 {
    let mut h = f64::from(MENU_PAD * 2.0);
    for e in entries {
        match e {
            MenuEntry::Item(_) => h += f64::from(MENU_ITEM_H),
            MenuEntry::Separator => h += f64::from(MENU_SEP_H),
        }
    }
    h
}

fn estimate_items_height(items: &[MenuItem]) -> f64 {
    f64::from(MENU_PAD * 2.0) + items.len() as f64 * f64::from(MENU_ITEM_H)
}

fn menu_item_y_offset(entries: &[MenuEntry], target_index: usize) -> f64 {
    let mut y = f64::from(MENU_PAD);
    for (i, e) in entries.iter().enumerate() {
        if i == target_index {
            break;
        }
        match e {
            MenuEntry::Item(_) => y += f64::from(MENU_ITEM_H),
            MenuEntry::Separator => y += f64::from(MENU_SEP_H),
        }
    }
    y
}

fn clamp_menu_pos(
    anchor_x: f64,
    anchor_y: f64,
    align: MenuAlign,
    menu_w: f64,
    menu_h: f64,
    viewport_w: f64,
    viewport_h: f64,
) -> (f64, f64) {
    let mut x = match align {
        MenuAlign::End => anchor_x - menu_w,
        MenuAlign::Start => anchor_x,
    };
    let mut y = anchor_y;

    if viewport_w > 0.0 {
        let max_x = (viewport_w - menu_w - MENU_EDGE_MARGIN).max(MENU_EDGE_MARGIN);
        x = x.clamp(MENU_EDGE_MARGIN, max_x);
    } else {
        x = x.max(MENU_EDGE_MARGIN);
    }

    if viewport_h > 0.0 && y + menu_h > viewport_h - MENU_EDGE_MARGIN {
        y = (viewport_h - menu_h - MENU_EDGE_MARGIN).max(MENU_EDGE_MARGIN);
    } else {
        y = y.max(MENU_EDGE_MARGIN);
    }

    (x, y)
}

fn menu_open_transition(reduced: bool) -> Transition {
    if reduced {
        Transition::none()
    } else {
        Transition::offset(0.0, -3.0)
            .combined(Transition::opacity())
            .springs(SpringPair::new(
                Spring::new(0.12, 0.0),
                Spring::new(0.08, 0.0),
            ))
    }
}

fn menu_surface_chrome(surface: El, tokens: &ThemeTokens, reduced: bool) -> El {
    let border_color = if tokens.forced_colors {
        tokens.text
    } else {
        tokens.border
    };
    surface
        .min_w(MENU_MIN_W)
        .max_w(MENU_MAX_W)
        .padding(MENU_PAD)
        .radius(10.0)
        .fill(tokens.menu)
        .border(1.0, border_color)
        .box_shadow(Shadow {
            x: 0.0,
            y: 12.0,
            blur: 32.0,
            spread: -6.0,
            color: Color::BLACK.alpha(0.30),
            inset: false,
        })
        .transition(menu_open_transition(reduced))
}

fn render_separator(key: String, tokens: &ThemeTokens) -> El {
    let line_color = if tokens.forced_colors {
        tokens.text
    } else {
        tokens.border
    };
    el().key(key)
        .role("separator")
        .w_full()
        .px(6.0)
        .py(4.0)
        .child(el().w_full().h(1.0).fill(line_color))
}

#[allow(clippy::too_many_arguments)]
fn render_menu_item_row<S: 'static>(
    key: String,
    item: &MenuItem,
    is_focused: bool,
    is_submenu_open: bool,
    is_root_item: bool,
    entry_index: usize,
    access: WorkspaceAccess<S>,
    tokens: &ThemeTokens,
) -> El {
    let has_sub = item.items.as_ref().is_some_and(|v| !v.is_empty());
    let role = if item.checked.is_some() {
        "menuitemcheckbox"
    } else {
        "menuitem"
    };
    let ink = if item.danger {
        tokens.danger_text
    } else {
        tokens.text
    };
    let active_bg = if (is_focused || is_submenu_open) && !item.disabled {
        tokens.menu_hover
    } else {
        Color::TRANSPARENT
    };

    let mut check_slot = el()
        .size(16.0, 16.0)
        .items_center()
        .justify_center();
    if item.checked == Some(true) {
        check_slot = check_slot.child(icon(&ICON_CHECK, 14.0).color(ink));
    }

    let label_el = text(item.label.clone())
        .font(TextStyle::new(tokens.font_size, 400.0))
        .color(ink)
        .truncate()
        .grow(1.0)
        .min_w(0.0);

    let mut item_row = row()
        .key(key)
        .role(role)
        .label(item.label.clone())
        .w_full()
        .h(MENU_ITEM_H)
        .items_center()
        .gap(8.0)
        .pl(4.0)
        .pr(8.0)
        .radius(6.0)
        .fill(active_bg)
        .cursor(Cursor::Default)
        .unselectable()
        .child(check_slot)
        .child(label_el);

    if let Some(checked) = item.checked {
        item_row = item_row.checked(checked);
    }
    if has_sub {
        item_row = item_row
            .has_popup(HasPopup::Menu)
            .expanded(is_submenu_open);
    }

    if let Some(ref shortcut) = item.shortcut {
        item_row = item_row.child(
            text(shortcut.clone())
                .font(TextStyle::new(11.5, 400.0))
                .color(tokens.text_muted),
        );
    }

    if has_sub {
        item_row = item_row.child(
            el().size(16.0, 16.0)
                .items_center()
                .justify_center()
                .child(icon(&ICON_CHEVRON, 14.0).color(ink)),
        );
    }

    if item.disabled {
        item_row = item_row.disabled(true).aria_disabled(true).dim(0.4);
    } else {
        let action = item.action.clone();
        item_row = item_row
            .hover_fill(tokens.menu_hover)
            .focusable(true)
            .press_on_return();

        if is_root_item && has_sub {
            item_row = item_row
                .hover_delays(Duration::from_millis(80), Duration::from_millis(80))
                .on_hover_change(move |s: &mut S, hovered: bool, tx: &mut Tx| {
                    if !hovered {
                        tx.live_only();
                        return;
                    }
                    let ws = (access.get_mut)(s);
                    let changed = ws.menu.open_submenu_index != Some(entry_index)
                        || ws.menu.submenu_focused_index.is_some()
                        || ws.menu.focused_index.is_some();
                    if !changed {
                        tx.live_only();
                        return;
                    }
                    ws.menu.focused_index = None;
                    ws.menu.open_submenu_index = Some(entry_index);
                    ws.menu.submenu_focused_index = None;
                });
        } else if is_root_item {
            item_row = item_row.on_hover_change(move |s: &mut S, hovered: bool, tx: &mut Tx| {
                if !hovered {
                    tx.live_only();
                    return;
                }
                let ws = (access.get_mut)(s);
                let changed = ws.menu.open_submenu_index.is_some()
                    || ws.menu.submenu_focused_index.is_some()
                    || ws.menu.focused_index.is_some();
                if !changed {
                    tx.live_only();
                    return;
                }
                ws.menu.focused_index = None;
                ws.menu.open_submenu_index = None;
                ws.menu.submenu_focused_index = None;
            });
        } else {
            item_row = item_row.on_hover_change(move |s: &mut S, hovered: bool, tx: &mut Tx| {
                if !hovered {
                    tx.live_only();
                    return;
                }
                let ws = (access.get_mut)(s);
                if ws.menu.submenu_focused_index.is_none() {
                    tx.live_only();
                    return;
                }
                ws.menu.submenu_focused_index = None;
            });
        }

        item_row = item_row.on_press(move |s: &mut S, _tx: &mut Tx| {
            let ws = (access.get_mut)(s);
            if is_root_item && has_sub {
                ws.menu.open_submenu_index = Some(entry_index);
                let first_sub = ws
                    .menu
                    .open_request
                    .as_ref()
                    .and_then(|r| r.entries.get(entry_index))
                    .and_then(|e| match e {
                        MenuEntry::Item(it) => it.items.as_deref(),
                        MenuEntry::Separator => None,
                    })
                    .and_then(|subs| enabled_sub_indices(subs).into_iter().next());
                ws.menu.submenu_focused_index = first_sub;
                return;
            }
            if let Some(ref act) = action {
                execute_menu_action(ws, act);
            } else {
                close_menu(ws);
            }
        });
    }

    item_row
}

/// Render the open Trellis context menu + optional cascading submenu (120 ms open animation),
/// clamped inside the workspace viewport with outside-click dismissal.
pub fn view_menu<S: 'static>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    tokens: &ThemeTokens,
) -> Option<El> {
    let ws = (access.get)(state);
    let req = ws.menu.open_request.as_ref()?;
    if req.entries.is_empty() {
        return None;
    }

    let reduced = ws.reduced_motion || cx.system_reduced_motion() || rune::is_headless();
    let vp_w = ws.viewport.width;
    let vp_h = ws.viewport.height;

    let root_key = "trellis/menu/root";
    // Only reached while the root menu is open; size-only read never depends on scroll offset.
    let measured_root = cx.layout_size(root_key);
    let root_w = measured_root
        .map(|s| f64::from(s[0]))
        .filter(|&w| w >= f64::from(MENU_MIN_W))
        .unwrap_or(210.0);
    let root_h = measured_root
        .map(|s| f64::from(s[1]))
        .filter(|&h| h > 0.0)
        .unwrap_or_else(|| estimate_entries_height(&req.entries));

    let (menu_x, menu_y) = clamp_menu_pos(
        req.x,
        req.y,
        req.align,
        root_w,
        root_h,
        vp_w,
        vp_h,
    );

    let mut root_children = Vec::with_capacity(req.entries.len());
    for (idx, entry) in req.entries.iter().enumerate() {
        match entry {
            MenuEntry::Separator => {
                root_children.push(render_separator(
                    format!("trellis/menu/sep/{idx}"),
                    tokens,
                ));
            }
            MenuEntry::Item(item) => {
                let is_focused = ws.menu.focused_index == Some(idx);
                let is_sub_open = ws.menu.open_submenu_index == Some(idx);
                root_children.push(render_menu_item_row(
                    format!("trellis/menu/item/{idx}"),
                    item,
                    is_focused,
                    is_sub_open,
                    true,
                    idx,
                    access,
                    tokens,
                ));
            }
        }
    }

    let root_menu = menu_surface_chrome(
        col()
            .key(root_key)
            .role("menu")
            .orientation(Orientation::Vertical)
            .absolute(menu_x as f32, menu_y as f32)
            .focusable(true)
            .on_key(move |s: &mut S, ev: &KeyEvent, _tx: &mut Tx| {
                menu_keydown((access.get_mut)(s), ev)
            })
            .children(root_children),
        tokens,
        reduced,
    );

    // Optional cascading submenu
    let submenu_el = ws.menu.open_submenu_index.and_then(|parent_idx| {
        let MenuEntry::Item(parent_item) = req.entries.get(parent_idx)? else {
            return None;
        };
        let sub_items = parent_item.items.as_ref()?;
        if sub_items.is_empty() {
            return None;
        }

        let sub_key = format!("trellis/menu/sub/{parent_idx}");
        // Only reached while this submenu is open; size-only read never depends on scroll offset.
        let measured_sub = cx.layout_size(&sub_key);
        let sub_w = measured_sub
            .map(|s| f64::from(s[0]))
            .filter(|&w| w >= f64::from(MENU_MIN_W))
            .unwrap_or(200.0);
        let sub_h = measured_sub
            .map(|s| f64::from(s[1]))
            .filter(|&h| h > 0.0)
            .unwrap_or_else(|| estimate_items_height(sub_items));

        // Match upstream `menu.ts:2706`: x = parent right - 4, y = item top - 5.
        // Flip to the left of the parent menu if opening to the right would overflow.
        let right_x = menu_x + root_w - 4.0;
        let anchor_x = if vp_w > 0.0 && right_x + sub_w > vp_w - MENU_EDGE_MARGIN {
            (menu_x - sub_w + 4.0).max(MENU_EDGE_MARGIN)
        } else {
            right_x
        };
        let anchor_y = menu_y + menu_item_y_offset(&req.entries, parent_idx) - f64::from(MENU_PAD);
        let (sub_x, sub_y) = clamp_menu_pos(
            anchor_x,
            anchor_y,
            MenuAlign::Start,
            sub_w,
            sub_h,
            vp_w,
            vp_h,
        );

        let sub_children: Vec<El> = sub_items
            .iter()
            .enumerate()
            .map(|(sub_idx, sub_item)| {
                render_menu_item_row(
                    format!("trellis/menu/sub/{parent_idx}/item/{sub_idx}"),
                    sub_item,
                    ws.menu.submenu_focused_index == Some(sub_idx),
                    false,
                    false,
                    sub_idx,
                    access,
                    tokens,
                )
            })
            .collect();

        Some(menu_surface_chrome(
            col()
                .key(sub_key)
                .role("menu")
                .orientation(Orientation::Vertical)
                .absolute(sub_x as f32, sub_y as f32)
                .focusable(true)
                .on_key(move |s: &mut S, ev: &KeyEvent, _tx: &mut Tx| {
                    menu_keydown((access.get_mut)(s), ev)
                })
                .children(sub_children),
            tokens,
            reduced,
        ))
    });

    // Transparent full-workspace click-outside backdrop behind the menu popovers.
    let backdrop = el()
        .key("trellis/menu/backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .hit()
        .on_press(move |s: &mut S, _tx: &mut Tx| {
            close_menu((access.get_mut)(s));
        })
        .on_secondary_press(move |s: &mut S, _p: rune::PointerPress, _tx: &mut Tx| {
            close_menu((access.get_mut)(s));
        });

    let mut layer = el()
        .key("trellis/menu/layer")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .child(backdrop)
        .child(root_menu);

    if let Some(sub) = submenu_el {
        layer = layer.child(sub);
    }

    Some(layer)
}
