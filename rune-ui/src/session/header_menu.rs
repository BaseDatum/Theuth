//! Session `HeaderMenu` (compact chevron popover) and session-mode `SessionMenu` (`⋯` dropdown).
//!
//! Lane: `session-header`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/HeaderMenu.tsx`
//! - `crates/desktop/ui/src/components/chat/SessionMenu.tsx`

use std::collections::HashMap;
use std::f32::consts::PI;
use std::sync::{Mutex, OnceLock};

use rune::{
    Align, Color, Cursor, Cx, El, HasPopup, Key, KeyEvent, ScrollSpec, Side, TextStyle, Tx, col,
    el, row, spacer, text,
};

use crate::app::{Route, State};
use crate::icons;
use crate::new_chat::header::panel_geometry;
use crate::new_chat::pickers::is_harness_session;
use crate::session::{OpenSheet, banners, context_view, loadout, memory_panel, share_chat, sheets};
use crate::sidebar::open_in_cli::{can_open_in_cli, open_in_cli};
use crate::sidebar::session_menu::{
    archive_finished_subagents, delete_session_now, take_session, toggle_archive_session,
    toggle_pin_session,
};
use crate::sidebar::session_tree::finished_subagent_count;
use crate::sidebar::store::refresh_sessions;
use crate::theme::{self, Tok, tok, weight};
use crate::ui::button::{ButtonProps, ButtonVariant, button_with};
use crate::ui::dialog::{
    DialogFooterProps, DialogProps, dialog_description, dialog_footer, dialog_header,
    dialog_title, dialog_with,
};
use crate::ui::dropdown_menu::{
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, DropdownSubProps,
    dropdown_menu_checkbox_item, dropdown_menu_item, dropdown_menu_radio_item, dropdown_menu_sub,
    dropdown_menu_with,
};
use crate::ui::input::{InputProps, input_with};
use crate::ui::{OVERLAY_POPOVERS, apply_shadow_lg, popover_transition, radius_md, radius_sm};
use crate::wire::methods;
use crate::wire::types::{
    ApprovalsState, CommunicationState, CompactStyle, MeshStatus, SessionSummary,
};

// ---------------------------------------------------------------------------
// Module-local cache for frozen SessionState
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct MenuCacheEntry {
    approvals: Option<ApprovalsState>,
    approvals_loading: bool,
    approvals_old_owner: bool,
    approvals_offline: bool,
    communication: Option<CommunicationState>,
    communication_loading: bool,
    running_jobs: usize,
    pending_action: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct RenameUiState {
    /// Active inline rename inside a session header (`Some((session_id, pane_leaf))`).
    inline_target: Option<(String, String)>,
    /// Active `RenameDialog` session id.
    dialog_session: Option<String>,
    /// Active `Delete chat?` confirmation dialog session id.
    delete_session: Option<String>,
    /// Original title when rename began so unchanged commits exit cleanly.
    original_title: String,
}

static MENU_CACHE: OnceLock<Mutex<HashMap<String, MenuCacheEntry>>> = OnceLock::new();
static RENAME_STATE: OnceLock<Mutex<RenameUiState>> = OnceLock::new();

fn menu_cache() -> &'static Mutex<HashMap<String, MenuCacheEntry>> {
    MENU_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn rename_state() -> &'static Mutex<RenameUiState> {
    RENAME_STATE.get_or_init(|| Mutex::new(RenameUiState::default()))
}

fn menu_rev_key(session_id: &str) -> String {
    format!("session/header-menu/rev/{session_id}")
}

fn bump_menu_rev(s: &mut State, session_id: &str) {
    s.ui.toggle(menu_rev_key(session_id));
}

pub fn session_menu_key(session_id: &str) -> String {
    format!("session/menu/{session_id}")
}

pub fn compact_menu_key(session_id: &str, pane_leaf: &str) -> String {
    format!("session/header-menu/{pane_leaf}/{session_id}")
}

pub fn prompt_sheet_key(session_id: &str) -> String {
    format!("session/prompt-sheet/{session_id}")
}

pub fn rename_dialog_key(session_id: &str) -> String {
    format!("session/rename-dialog/{session_id}")
}

pub fn delete_dialog_key(session_id: &str) -> String {
    format!("session/delete-dialog/{session_id}")
}

pub fn header_inline_rename_key(session_id: &str, pane_leaf: &str) -> String {
    format!("session/header-rename/{pane_leaf}/{session_id}")
}

pub fn is_prompt_sheet_open(s: &State, session_id: &str) -> bool {
    s.ui.is_open(&prompt_sheet_key(session_id))
}

pub fn open_prompt_sheet(s: &mut State, session_id: &str) {
    s.session.open_sheet = None;
    s.ui.open(prompt_sheet_key(session_id));
    context_view::fetch_context(s, session_id, false);
}

pub fn close_prompt_sheet(s: &mut State, session_id: &str) {
    s.ui.close(&prompt_sheet_key(session_id));
}

/// Seed approvals state for headless scenes/tests.
pub fn seed_approvals(session_id: &str, state: ApprovalsState) {
    if let Ok(mut map) = menu_cache().lock() {
        let entry = map.entry(session_id.to_owned()).or_default();
        entry.approvals = Some(state);
        entry.approvals_loading = false;
        entry.approvals_old_owner = false;
        entry.approvals_offline = false;
    }
}

/// Seed communication state for headless scenes/tests.
pub fn seed_communication(session_id: &str, state: CommunicationState) {
    if let Ok(mut map) = menu_cache().lock() {
        let entry = map.entry(session_id.to_owned()).or_default();
        entry.communication = Some(state);
        entry.communication_loading = false;
    }
}

fn cached_menu_entry(session_id: &str) -> MenuCacheEntry {
    menu_cache()
        .lock()
        .ok()
        .and_then(|m| m.get(session_id).cloned())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Rename helpers (shared by Header double-click and SessionMenu RenameDialog)
// ---------------------------------------------------------------------------

pub fn is_header_inline_renaming(session_id: &str, pane_leaf: &str) -> bool {
    rename_state()
        .lock()
        .ok()
        .and_then(|st| st.inline_target.clone())
        .is_some_and(|(sid, leaf)| sid == session_id && leaf == pane_leaf)
}

pub fn start_header_inline_rename(
    s: &mut State,
    session_id: &str,
    pane_leaf: &str,
    current_title: &str,
    tx: &mut Tx,
) {
    // Disengage sidebar inline rename so both don't bind `s.sidebar.item.edit_title` simultaneously.
    let initial = current_title.trim();
    s.sidebar.item.editing_id = None;
    s.sidebar.item.edit_title.replace_text(initial);
    let len = initial.len();
    s.sidebar.item.edit_title.set_selection(0, len);
    if let Ok(mut st) = rename_state().lock() {
        st.inline_target = Some((session_id.to_owned(), pane_leaf.to_owned()));
        st.dialog_session = None;
        st.original_title = initial.to_owned();
    }
    bump_menu_rev(s, session_id);
    tx.focus_when_shown(header_inline_rename_key(session_id, pane_leaf), true);
}

pub fn open_rename_dialog(s: &mut State, session_id: &str, current_title: &str, tx: &mut Tx) {
    let initial = current_title.trim();
    s.sidebar.item.editing_id = None;
    s.sidebar.item.edit_title.replace_text(initial);
    let len = initial.len();
    s.sidebar.item.edit_title.set_selection(0, len);
    if let Ok(mut st) = rename_state().lock() {
        st.inline_target = None;
        st.dialog_session = Some(session_id.to_owned());
        st.original_title = initial.to_owned();
    }
    bump_menu_rev(s, session_id);
    tx.focus_when_shown(format!("{}/input", rename_dialog_key(session_id)), true);
}

pub fn cancel_header_rename(s: &mut State, session_id: &str) {
    if let Ok(mut st) = rename_state().lock() {
        if st
            .inline_target
            .as_ref()
            .is_some_and(|(sid, _)| sid == session_id)
        {
            st.inline_target = None;
        }
        if st.dialog_session.as_deref() == Some(session_id) {
            st.dialog_session = None;
        }
    }
    bump_menu_rev(s, session_id);
}

pub fn commit_header_rename(s: &mut State, session_id: &str) {
    let trimmed = s.sidebar.item.edit_title.text.trim().to_owned();
    let original = rename_state()
        .lock()
        .ok()
        .map(|st| st.original_title.clone())
        .unwrap_or_default();

    cancel_header_rename(s, session_id);

    if trimmed.is_empty() || trimmed == original.trim() {
        return;
    }

    // Optimistic local update across slice + sidebar session list.
    if let Some(slice) = s.session.slices.get_mut(session_id) {
        slice.title = trimmed.clone();
    }
    if let Some(row) = s
        .sidebar
        .store
        .sessions
        .iter_mut()
        .find(|x| x.id == session_id)
    {
        row.title = trimmed.clone();
        s.sidebar.store.rows_version = s.sidebar.store.rows_version.wrapping_add(1);
    }

    let sid = session_id.to_owned();
    s.rpc.call::<methods::RenameSession>(
        (sid, trimmed),
        move |s, res, _tx| match res {
            Ok(()) => {
                refresh_sessions(s);
            }
            Err(err) => {
                s.new_chat.status_notice = Some(format!("Rename failed: {err}"));
                refresh_sessions(s);
            }
        },
    );
}

fn open_delete_dialog(s: &mut State, session_id: &str) {
    if let Ok(mut st) = rename_state().lock() {
        st.delete_session = Some(session_id.to_owned());
    }
    bump_menu_rev(s, session_id);
}

fn close_delete_dialog(s: &mut State, session_id: &str) {
    if let Ok(mut st) = rename_state().lock()
        && st.delete_session.as_deref() == Some(session_id)
    {
        st.delete_session = None;
    }
    bump_menu_rev(s, session_id);
}

fn is_rename_dialog_open(session_id: &str) -> bool {
    rename_state()
        .lock()
        .ok()
        .is_some_and(|st| st.dialog_session.as_deref() == Some(session_id))
}

fn is_delete_dialog_open(session_id: &str) -> bool {
    rename_state()
        .lock()
        .ok()
        .is_some_and(|st| st.delete_session.as_deref() == Some(session_id))
}

// ---------------------------------------------------------------------------
// Pure helpers mirroring `SessionMenu.tsx`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveTarget {
    pub id: String,
    pub name: String,
    pub online: bool,
    pub detail: String,
}

/// Every paired engine except this one (`moveTargets` in `SessionMenu.tsx`).
pub fn move_targets(mesh: Option<&MeshStatus>, running_jobs: usize, now_ms: u64) -> Vec<MoveTarget> {
    let Some(mesh) = mesh else {
        return Vec::new();
    };
    let jobs_note = if running_jobs == 0 {
        String::new()
    } else if running_jobs == 1 {
        "1 running job stays here".to_owned()
    } else {
        format!("{running_jobs} running jobs stay here")
    };
    mesh.peers
        .iter()
        .filter(|p| p.id != mesh.self_id)
        .map(|p| {
            let name = if p.name.trim().is_empty() {
                p.id.chars().take(8).collect::<String>()
            } else {
                p.name.clone()
            };
            let detail = if p.reachable {
                jobs_note.clone()
            } else if p.last_seen_ms > 0 {
                format!(
                    "offline {}",
                    banners::format_ago_ms(now_ms, p.last_seen_ms as i64)
                )
            } else {
                "offline".to_owned()
            };
            MoveTarget {
                id: p.id.clone(),
                name,
                online: p.reachable,
                detail,
            }
        })
        .collect()
}

/// Why this session cannot move, in the engine's words (`moveBlocked` in `SessionMenu.tsx`).
pub fn move_blocked(row: Option<&SessionSummary>) -> Option<String> {
    let row = row?;
    if let Some(ref agent) = row.agent
        && !agent.trim().is_empty()
    {
        return Some(format!(
            "runs the {agent} harness as a process here, so it cannot move"
        ));
    }
    if let Some(ref desk) = row.desk
        && !desk.trim().is_empty()
    {
        return Some(format!(
            "{desk}'s desk stays on the engine that runs its agent"
        ));
    }
    None
}

/// Resolve display name for a remote engine id from `MeshStatus`.
pub fn engine_label(engine_id: &str, mesh: Option<&MeshStatus>) -> String {
    if let Some(m) = mesh {
        if m.self_id == engine_id && !m.self_name.trim().is_empty() {
            return m.self_name.clone();
        }
        if let Some(peer) = m.peers.iter().find(|p| p.id == engine_id)
            && !peer.name.trim().is_empty()
        {
            return peer.name.clone();
        }
    }
    if engine_id.len() > 8 {
        engine_id[..8].to_owned()
    } else if engine_id.is_empty() {
        "remote engine".to_owned()
    } else {
        engine_id.to_owned()
    }
}

/// Approval level selection value (`"default"`, `"on"`, `"off"`).
pub fn approvals_value(state: Option<&ApprovalsState>) -> &'static str {
    match state.and_then(|a| a.pin) {
        None => "default",
        Some(true) => "on",
        Some(false) => "off",
    }
}

/// Compact right-hand label for the `Approvals` submenu row.
pub fn approvals_choice_label(
    state: Option<&ApprovalsState>,
    old_owner: bool,
    offline: bool,
) -> String {
    if old_owner {
        return "Older engine".to_owned();
    }
    if offline {
        return "Offline".to_owned();
    }
    let Some(a) = state else {
        return "Default".to_owned();
    };
    match a.pin {
        None => {
            if a.global {
                "Default (On)".to_owned()
            } else {
                "Default (Off)".to_owned()
            }
        }
        Some(true) => "On".to_owned(),
        Some(false) => "Off".to_owned(),
    }
}

// ---------------------------------------------------------------------------
// RPC fetch & mutation helpers
// ---------------------------------------------------------------------------

/// Fetch live settings shown inside `SessionMenu` (`get_approvals`, `get_communication`,
/// `list_jobs`, `mesh_status`).
pub fn fetch_menu_data(s: &mut State, session_id: &str) {
    if session_id.is_empty() {
        return;
    }

    let sid = session_id.to_owned();
    if let Ok(mut map) = menu_cache().lock() {
        let entry = map.entry(sid.clone()).or_default();
        entry.approvals_loading = true;
        entry.communication_loading = true;
    }

    // 1. GetApprovals
    {
        let sid_cb = sid.clone();
        s.rpc.call::<methods::GetApprovals>(
            (Some(sid.clone()),),
            move |s, res, _tx| {
                if let Ok(mut map) = menu_cache().lock() {
                    let entry = map.entry(sid_cb.clone()).or_default();
                    entry.approvals_loading = false;
                    match res {
                        Ok(st) => {
                            entry.approvals = Some(st);
                            entry.approvals_old_owner = false;
                            entry.approvals_offline = false;
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            if msg.contains("-32601") || msg.contains("Method not found") {
                                entry.approvals_old_owner = true;
                            } else if msg.contains("-32010") || msg.to_lowercase().contains("offline")
                            {
                                entry.approvals_offline = true;
                            }
                        }
                    }
                }
                bump_menu_rev(s, &sid_cb);
            },
        );
    }

    // 2. GetCommunication
    {
        let sid_cb = sid.clone();
        s.rpc.call::<methods::GetCommunication>(
            (Some(sid.clone()),),
            move |s, res, _tx| {
                if let Ok(mut map) = menu_cache().lock() {
                    let entry = map.entry(sid_cb.clone()).or_default();
                    entry.communication_loading = false;
                    if let Ok(st) = res {
                        entry.communication = Some(st);
                    }
                }
                bump_menu_rev(s, &sid_cb);
            },
        );
    }

    // 3. ListJobs (running count for Move to detail)
    {
        let sid_cb = sid.clone();
        s.rpc.call::<methods::ListJobs>(
            (sid.clone(),),
            move |s, res, _tx| {
                if let Ok(jobs) = res {
                    let running = jobs.iter().filter(|j| sheets::is_job_running(j)).count();
                    if let Ok(mut map) = menu_cache().lock() {
                        map.entry(sid_cb.clone()).or_default().running_jobs = running;
                    }
                    bump_menu_rev(s, &sid_cb);
                }
            },
        );
    }

    // 4. Refresh MeshStatus for Move to targets
    s.rpc.call::<methods::MeshStatus>((), |s, res, _tx| {
        if let Ok(mesh) = res {
            s.pickers.mesh = Some(mesh);
        }
    });
}

fn set_approvals_choice(s: &mut State, session_id: &str, level: &'static str) {
    let global = cached_menu_entry(session_id)
        .approvals
        .map(|a| a.global)
        .unwrap_or(true);
    let (enabled, pin) = match level {
        "on" => (true, Some(true)),
        "off" => (false, Some(false)),
        _ => (global, None),
    };
    let sid = session_id.to_owned();
    s.rpc.call::<methods::SetApprovals>(
        (Some(sid.clone()), enabled, pin),
        move |s, res, _tx| match res {
            Ok(st) => {
                if let Ok(mut map) = menu_cache().lock() {
                    map.entry(sid.clone()).or_default().approvals = Some(st);
                }
                bump_menu_rev(s, &sid);
            }
            Err(err) => {
                s.new_chat.status_notice = Some(format!("Failed to update approvals: {err}"));
            }
        },
    );
}

fn set_communication_choice(s: &mut State, session_id: &str, enabled: bool) {
    let sid = session_id.to_owned();
    s.rpc.call::<methods::SetCommunication>(
        (Some(sid.clone()), enabled),
        move |s, res, _tx| match res {
            Ok(st) => {
                if let Ok(mut map) = menu_cache().lock() {
                    map.entry(sid.clone()).or_default().communication = Some(st.clone());
                }
                sheets::seed_communication(&sid, st);
                bump_menu_rev(s, &sid);
            }
            Err(err) => {
                s.new_chat.status_notice = Some(format!("Failed to update messaging: {err}"));
            }
        },
    );
}

fn move_session_to_peer(s: &mut State, session_id: &str, peer_id: String, peer_name: String) {
    let sid = session_id.to_owned();
    s.rpc.call::<methods::SessionMove>(
        (sid, peer_id),
        move |s, res, _tx| match res {
            Ok(_) => {
                s.new_chat.status_notice = Some(format!("Moved to {peer_name}"));
                refresh_sessions(s);
            }
            Err(err) => {
                s.new_chat.status_notice = Some(format!("Move failed: {err}"));
                refresh_sessions(s);
            }
        },
    );
}

fn run_compact(s: &mut State, session_id: &str, style: CompactStyle, label: &'static str) {
    let sid = session_id.to_owned();
    s.rpc.call::<methods::Compact>(
        (sid.clone(), Some(style)),
        move |s, res, _tx| match res {
            Ok(n) => {
                s.new_chat.status_notice = Some(format!("Compacted ({label}): {n} entries folded"));
                crate::session::store::ensure_loaded(s, &sid);
            }
            Err(err) => {
                s.new_chat.status_notice = Some(format!("Compact failed: {err}"));
            }
        },
    );
}

fn run_undo(s: &mut State, session_id: &str) {
    let sid = session_id.to_owned();
    s.rpc.call::<methods::Undo>(
        (sid.clone(),),
        move |s, res, _tx| match res {
            Ok(msg) => {
                s.new_chat.status_notice = Some(if msg.trim().is_empty() {
                    "Undid last turn".to_owned()
                } else {
                    msg
                });
                crate::session::store::ensure_loaded(s, &sid);
            }
            Err(err) => {
                s.new_chat.status_notice = Some(format!("Undo failed: {err}"));
            }
        },
    );
}

fn run_redo(s: &mut State, session_id: &str) {
    let sid = session_id.to_owned();
    s.rpc.call::<methods::Redo>(
        (sid.clone(),),
        move |s, res, _tx| match res {
            Ok(msg) => {
                s.new_chat.status_notice = Some(if msg.trim().is_empty() {
                    "Redid turn".to_owned()
                } else {
                    msg
                });
                crate::session::store::ensure_loaded(s, &sid);
            }
            Err(err) => {
                s.new_chat.status_notice = Some(format!("Redo failed: {err}"));
            }
        },
    );
}

fn run_harvest(s: &mut State, session_id: &str) {
    let sid = session_id.to_owned();
    s.rpc.call::<methods::KnowledgeHarvest>((sid,), |s, res, _tx| match res {
        Ok(_) => {
            s.new_chat.status_notice = Some("Knowledge harvest started".to_owned());
        }
        Err(err) => {
            s.new_chat.status_notice = Some(format!("Harvest failed: {err}"));
        }
    });
}

fn close_session_menu(s: &mut State, session_id: &str) {
    let key = session_menu_key(session_id);
    s.ui.close(&key);
    s.ui.clear_submenu(&key);
    if matches!(
        s.session.open_sheet,
        Some((ref sid, OpenSheet::HeaderMenu)) if sid == session_id
    ) {
        s.session.open_sheet = None;
    }
}

// ---------------------------------------------------------------------------
// Compact `HeaderMenu` & `MenuRow` (`HeaderMenu.tsx`)
// ---------------------------------------------------------------------------

/// One line of the compact header chevron menu: icon · label · optional right-aligned detail.
/// Mirrors `MenuRow` (`flex h-10 w-full items-center gap-3 rounded-md px-2 text-sm`).
pub fn menu_row(
    cx: &Cx<State>,
    key: impl Into<String>,
    icon: Option<El>,
    label: impl Into<String>,
    detail: Option<String>,
    label_color: Option<Color>,
    popover_key: impl Into<String>,
    on_select: Option<Box<dyn Fn(&mut State, &mut Tx) + 'static>>,
) -> El {
    let t = tok(cx);
    let label_str = label.into();
    let pk = popover_key.into();

    let mut line = row()
        .key(key.into())
        .w_full()
        .min_w(0.0)
        .h(40.0)
        .items_center()
        .gap(12.0)
        .radius(radius_md(t))
        .px(8.0)
        .child(icon.unwrap_or_else(|| el().size(16.0, 16.0).a11y_hidden()))
        .child(
            text(label_str.clone())
                .font(theme::text_sm(weight::NORMAL))
                .color(label_color.unwrap_or(t.foreground))
                .shrink_by(0.0),
        );

    if let Some(detail_text) = detail {
        line = line.child(spacer()).child(
            text(detail_text)
                .font(TextStyle::new(12.0, 400.0).lh(16.0).features("'tnum' 1"))
                .color(t.fg_tertiary)
                .truncate()
                .min_w(0.0)
                .shrink(),
        );
    }

    if let Some(cb) = on_select {
        line.role("button")
            .label(label_str)
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .cursor(Cursor::Pointer)
            .fill(Color::TRANSPARENT)
            .hover_fill(t.accent)
            .press_fill(t.accent)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.close(&pk);
                cb(s, tx);
            })
    } else {
        line
    }
}

/// Compact header chevron button (`HeaderMenu.tsx`) with floating non-modal popover panel
/// anchored beneath `header_key`.
pub fn view_compact_header_menu(
    s: &State,
    cx: &mut Cx<State>,
    session_id: &str,
    pane_leaf: &str,
    header_key: &str,
    badge: bool,
    rows: Vec<El>,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };
    let pop_key = compact_menu_key(session_id, pane_leaf);
    let trig_key = format!("{pop_key}/trigger");
    let open = s.ui.is_open(&pop_key);

    let pk_toggle = pop_key.clone();
    let sid_toggle = session_id.to_owned();
    let mut btn = el()
        .key(trig_key.clone())
        .role("button")
        .label(if open {
            "Hide header controls"
        } else {
            "More header controls"
        })
        .has_popup(HasPopup::Dialog)
        .expanded(open)
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .size(36.0, 36.0)
        .shrink_by(0.0)
        .center()
        .radius(t.radius)
        .fill(Color::TRANSPARENT)
        .hover_fill(hover_bg)
        .press_fill(t.accent)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            let next = !s.ui.is_open(&pk_toggle);
            if next {
                close_session_menu(s, &sid_toggle);
                s.ui.open(pk_toggle.clone());
            } else {
                s.ui.close(&pk_toggle);
            }
        })
        .child(
            icons::chevron_down(20.0, t.fg_secondary)
                .group_color(t.foreground)
                .rotate(if open { PI } else { 0.0 }),
        );

    if badge {
        btn = btn.child(
            el().key(format!("{pop_key}/badge"))
                .pin(None, Some(6.0), Some(6.0), None)
                .size(8.0, 8.0)
                .radius(4.0)
                .fill(t.status_warning_fg)
                .a11y_hidden(),
        );
    }

    if !open {
        return btn;
    }

    let (win_w, win_h) = cx.window_size();
    let (_, width) = panel_geometry(0.0, win_w, win_w);
    let max_h = (win_h * 0.7).max(180.0);

    let mut content = col().w_full().min_w(0.0).gap(2.0);
    if rows.is_empty() {
        content = content.child(
            row()
                .key(format!("{pop_key}/empty"))
                .w_full()
                .h(36.0)
                .items_center()
                .px(8.0)
                .child(
                    text("No additional controls")
                        .font(theme::text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    } else {
        content = content.children(rows);
    }

    let pk_close1 = pop_key.clone();
    let pk_close2 = pop_key.clone();
    let panel = apply_shadow_lg(
        col()
            .key(format!("{pop_key}/popover"))
            .role("dialog")
            .label("Header controls")
            .anchored(header_key.to_owned(), Side::Bottom, Align::Center, 2.0)
            .w(width.max(200.0))
            .max_h(max_h)
            .padding(6.0)
            .radius(radius_md(t))
            .fill(t.popover)
            .border(1.0, t.border)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .modal_tx(false, move |s: &mut State, _tx: &mut Tx| {
                s.ui.close(&pk_close1);
            })
            .on_escape(move |s: &mut State, _tx: &mut Tx| {
                s.ui.close(&pk_close2);
            })
            .focus_return(trig_key)
            .transition(popover_transition(Side::Bottom))
            .child(content),
    );

    btn.portal(OVERLAY_POPOVERS, panel)
}

// ---------------------------------------------------------------------------
// Dialogs (`RenameDialog` and `DeleteDialog`)
// ---------------------------------------------------------------------------

fn view_rename_dialog(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let key = rename_dialog_key(session_id);
    let open = is_rename_dialog_open(session_id);
    if !open {
        return dialog_with(cx, key, false, el(), DialogProps::default());
    }

    let title_key = format!("{key}/title");
    let input_key = format!("{key}/input");
    let trimmed_empty = s.sidebar.item.edit_title.text.trim().is_empty();

    let sid_submit = session_id.to_owned();
    let sid_esc = session_id.to_owned();
    let sid_cancel = session_id.to_owned();
    let sid_save = session_id.to_owned();
    let sid_close = session_id.to_owned();

    let field = input_with(
        cx,
        input_key,
        &s.sidebar.item.edit_title,
        InputProps::default()
            .placeholder("Chat title")
            .a11y_label("Rename chat")
            .autofocus(true),
    )
    .on_edit(|s: &mut State| &mut s.sidebar.item.edit_title)
    .on_submit(move |s: &mut State, _tx: &mut Tx| {
        commit_header_rename(s, &sid_submit);
    })
    .on_input_key(move |s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
        if ev.key == Key::Escape {
            cancel_header_rename(s, &sid_esc);
            true
        } else {
            false
        }
    });

    let footer = dialog_footer(
        cx,
        vec![
            button_with(
                cx,
                "Cancel",
                ButtonProps::default()
                    .key(format!("{key}/cancel"))
                    .variant(ButtonVariant::Outline),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                cancel_header_rename(s, &sid_cancel);
            }),
            button_with(
                cx,
                "Save",
                ButtonProps::default()
                    .key(format!("{key}/save"))
                    .variant(ButtonVariant::Default)
                    .disabled(trimmed_empty),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                commit_header_rename(s, &sid_save);
            }),
        ],
        DialogFooterProps::default(),
    );

    let body = col()
        .w_full()
        .min_w(0.0)
        .gap(16.0)
        .child(dialog_header(vec![dialog_title(
            cx,
            Some(&title_key),
            "Rename chat",
        )]))
        .child(field)
        .child(footer);

    dialog_with(
        cx,
        key,
        true,
        body,
        DialogProps::default()
            .max_width(384.0)
            .title_key(title_key)
            .a11y_label("Rename chat")
            .on_close(move |s: &mut State, _tx: &mut Tx| {
                cancel_header_rename(s, &sid_close);
            }),
    )
}

fn view_delete_dialog(s: &State, cx: &mut Cx<State>, session_id: &str, title: &str) -> El {
    let key = delete_dialog_key(session_id);
    let open = is_delete_dialog_open(session_id);
    if !open {
        return dialog_with(cx, key, false, el(), DialogProps::default());
    }

    let title_key = format!("{key}/title");
    let desc_key = format!("{key}/desc");
    let sid_cancel = session_id.to_owned();
    let sid_delete = session_id.to_owned();
    let sid_close = session_id.to_owned();

    let shown = if title.trim().is_empty() {
        "Untitled chat"
    } else {
        title.trim()
    };

    let footer = dialog_footer(
        cx,
        vec![
            button_with(
                cx,
                "Cancel",
                ButtonProps::default()
                    .key(format!("{key}/cancel"))
                    .variant(ButtonVariant::Outline),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                close_delete_dialog(s, &sid_cancel);
            }),
            button_with(
                cx,
                "Delete",
                ButtonProps::default()
                    .key(format!("{key}/confirm"))
                    .variant(ButtonVariant::Destructive),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                close_delete_dialog(s, &sid_delete);
                delete_session_now(s, sid_delete.clone(), tx);
            }),
        ],
        DialogFooterProps::default(),
    );

    let body = col()
        .w_full()
        .min_w(0.0)
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some(&title_key), "Delete chat?"),
            dialog_description(
                cx,
                Some(&desc_key),
                format!("\u{201c}{shown}\u{201d} and its transcript will be permanently removed."),
            ),
        ]))
        .child(footer);

    dialog_with(
        cx,
        key,
        true,
        body,
        DialogProps::default()
            .max_width(420.0)
            .show_close_button(false)
            .close_on_outside_click(false)
            .title_key(title_key)
            .description_key(desc_key)
            .a11y_label("Delete chat?")
            .on_close(move |s: &mut State, _tx: &mut Tx| {
                close_delete_dialog(s, &sid_close);
            }),
    )
}

// ---------------------------------------------------------------------------
// Frozen seam: `header_menu::view` (`SessionMenu.tsx`)
// ---------------------------------------------------------------------------

/// Session `⋯` dropdown menu (`SessionMenu.tsx`) with grouped controls, submenus, and dialogs.
///
/// Frozen signature matching `rune-ui/CONTRACT.md`.
pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    // Read hidden rev key so async RPC updates trigger repaint immediately.
    let _rev = s.ui.is_open(&menu_rev_key(session_id));

    let menu_key = session_menu_key(session_id);
    let sheet_forces_open = matches!(
        s.session.open_sheet,
        Some((ref sid, OpenSheet::HeaderMenu)) if sid == session_id
    );
    let open = s.ui.is_open(&menu_key) || sheet_forces_open;

    let slice = s.session.slices.get(session_id);
    let row_summary = if s.sidebar.store.index.len() == s.sidebar.store.sessions.len() {
        s.sidebar
            .store
            .index
            .get(session_id, &s.sidebar.store.sessions)
    } else {
        s.sidebar
            .store
            .sessions
            .iter()
            .find(|x| x.id == session_id)
    };

    let title = slice
        .map(|sl| sl.title.as_str())
        .filter(|v| !v.trim().is_empty())
        .or_else(|| row_summary.map(|r| r.title.as_str()).filter(|v| !v.trim().is_empty()))
        .unwrap_or("Untitled chat")
        .to_owned();

    let tags: Vec<String> = row_summary.map(|r| r.tags.clone()).unwrap_or_default();
    let pinned = row_summary.is_some_and(|r| r.pinned);
    let archived = row_summary.is_some_and(|r| r.archived);
    let here = row_summary.map(|r| r.here).unwrap_or(true);
    let wide = slice.is_some_and(|sl| sl.wide);
    let parent_id = row_summary.and_then(|r| r.parent.clone());
    let agent = row_summary.and_then(|r| r.agent.as_deref());
    let harness_session = is_harness_session(agent);

    let mesh = s.pickers.mesh.as_ref();
    let self_name = mesh
        .map(|m| m.self_name.as_str())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or("this machine")
        .to_owned();
    let owner_label = (!here)
        .then(|| row_summary.map(|r| engine_label(&r.owner, mesh)))
        .flatten();
    let owner_unreachable = row_summary.is_some_and(|r| {
        !r.here
            && mesh
                .and_then(|m| m.peers.iter().find(|p| p.id == r.owner))
                .is_some_and(|p| !p.reachable)
    });
    let parked_offline = slice.is_some_and(|sl| sl.owner_offline.is_some());

    let cache = cached_menu_entry(session_id);
    let offline = (parked_offline || owner_unreachable || cache.approvals_offline)
        && owner_label.is_some();

    let finished_subs = if open {
        finished_subagent_count(
            session_id,
            &s.sidebar.store.sessions,
            &s.sidebar.store.activities,
            &s.sidebar.store.pending,
        )
    } else {
        0
    };
    let show_cli = can_open_in_cli(s) && here;

    // Trigger button (`size-9 rounded-lg text-fg-secondary`)
    let mk_trig = menu_key.clone();
    let sid_trig = session_id.to_owned();
    let trigger = el()
        .key(format!("{menu_key}/trigger"))
        .role("button")
        .label("Session menu")
        .help("Session menu")
        .has_popup(HasPopup::Menu)
        .expanded(open)
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .size(36.0, 36.0)
        .shrink_by(0.0)
        .center()
        .radius(t.radius)
        .fill(if open { hover_bg } else { Color::TRANSPARENT })
        .hover_fill(hover_bg)
        .press_fill(t.accent)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            let currently_open = s.ui.is_open(&mk_trig)
                || matches!(
                    s.session.open_sheet,
                    Some((ref sid, OpenSheet::HeaderMenu)) if sid == &sid_trig
                );
            if currently_open {
                close_session_menu(s, &sid_trig);
            } else {
                s.ui.open(mk_trig.clone());
                fetch_menu_data(s, &sid_trig);
            }
        })
        .child(icons::more_horizontal(20.0, t.fg_secondary).group_color(t.foreground));

    let mut entries: Vec<DropdownEntry> = if open {
        Vec::with_capacity(32)
    } else {
        Vec::new()
    };

    if open {
    // -----------------------------------------------------------------------
    // 0. Optional tags chip strip
    // -----------------------------------------------------------------------
    if !tags.is_empty() {
        let mut chip_row = row().w_full().min_w(0.0).flex_wrap().gap(4.0).px(8.0).py(6.0);
        for tag in &tags {
            chip_row = chip_row.child(
                el().key(format!("{menu_key}/tag/{tag}"))
                    .px(6.0)
                    .py(1.0)
                    .radius(theme::radius::FULL)
                    .border(1.0, t.border_subtle)
                    .child(
                        text(tag.clone())
                            .font(theme::text_px(10.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );
        }
        entries.push(DropdownEntry::Custom(chip_row));
        entries.push(DropdownEntry::Separator);
    }

    // -----------------------------------------------------------------------
    // 1. Primary actions: Rename, Pin, Search, Share chat, Copy id
    // -----------------------------------------------------------------------
    {
        let sid = session_id.to_owned();
        let cur_title = title.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/rename"),
            "Rename",
            DropdownMenuItemProps::default().icon(icons::pencil(15.0, t.muted_foreground)),
            move |s: &mut State, tx: &mut Tx| {
                close_session_menu(s, &sid);
                open_rename_dialog(s, &sid, &cur_title, tx);
            },
        )));
    }

    {
        let sid = session_id.to_owned();
        let next_pinned = !pinned;
        let pin_icon = if pinned {
            icons::pin_off(15.0, t.muted_foreground)
        } else {
            icons::pin(15.0, t.muted_foreground)
        };
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/pin"),
            if pinned { "Unpin" } else { "Pin" },
            DropdownMenuItemProps::default().icon(pin_icon),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                toggle_pin_session(s, sid.clone(), next_pinned);
            },
        )));
    }

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/search"),
            "Search in chat",
            DropdownMenuItemProps::default()
                .icon(icons::search(15.0, t.muted_foreground))
                .shortcut("\u{2318}F"),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                let sl = s.session.slices.entry(sid.clone()).or_default();
                if sl.id.is_empty() {
                    sl.id = sid.clone();
                }
                sl.search_open = !sl.search_open;
            },
        )));
    }

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/share"),
            "Share chat\u{2026}",
            DropdownMenuItemProps::default().icon(icons::share_2(15.0, t.muted_foreground)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                s.session.open_sheet = Some((sid.clone(), OpenSheet::ShareChat));
                share_chat::refresh_shares(s, sid.clone());
            },
        )));
    }

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/copy-id"),
            "Copy id",
            DropdownMenuItemProps::default().icon(icons::copy(15.0, t.muted_foreground)),
            move |s: &mut State, tx: &mut Tx| {
                close_session_menu(s, &sid);
                tx.copy(sid.clone());
                s.new_chat.status_notice = Some("Copied session ID".to_owned());
            },
        )));
    }

    if let Some(pid) = parent_id {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/open-parent"),
            "Open parent",
            DropdownMenuItemProps::default().icon(icons::external_link(15.0, t.muted_foreground)),
            move |s: &mut State, tx: &mut Tx| {
                close_session_menu(s, &sid);
                s.route = Route::Session(pid.clone());
                crate::panes::open_chat(s, pid.clone(), tx);
            },
        )));
    }

    // -----------------------------------------------------------------------
    // 2. Panels & Inspectors: Memory, Context view, System prompt, Loadout, Tools, Messaging, Jobs
    // -----------------------------------------------------------------------
    entries.push(DropdownEntry::Separator);

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/memory"),
            "Memory",
            DropdownMenuItemProps::default()
                .icon(icons::brain(15.0, t.muted_foreground))
                .disabled(harness_session),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                s.session.open_sheet = Some((sid.clone(), OpenSheet::Memory));
                memory_panel::fetch_memory(s, &sid, false);
            },
        )));
    }

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/context"),
            "Context view",
            DropdownMenuItemProps::default().icon(icons::layers(15.0, t.muted_foreground)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                s.session.open_sheet = Some((sid.clone(), OpenSheet::ContextView));
                context_view::fetch_context(s, &sid, false);
            },
        )));
    }

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/prompt"),
            "System prompt",
            DropdownMenuItemProps::default().icon(icons::file_text(15.0, t.muted_foreground)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                open_prompt_sheet(s, &sid);
            },
        )));
    }

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/loadout"),
            "Loadout",
            DropdownMenuItemProps::default()
                .icon(icons::sliders_horizontal(15.0, t.muted_foreground)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                s.session.open_sheet = Some((sid.clone(), OpenSheet::Loadout));
                loadout::fetch_loadout(s, &sid, false);
                loadout::fetch_profiles(s, false);
            },
        )));
    }

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/tools"),
            "Tools\u{2026}",
            DropdownMenuItemProps::default().icon(icons::wrench(15.0, t.muted_foreground)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                s.session.open_sheet = Some((sid.clone(), OpenSheet::Tools));
                sheets::fetch_tools(s, &sid, false);
            },
        )));
    }

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/messaging"),
            "Messaging\u{2026}",
            DropdownMenuItemProps::default().icon(icons::message_square(15.0, t.muted_foreground)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                s.session.open_sheet = Some((sid.clone(), OpenSheet::Messaging));
                sheets::fetch_messaging(s, &sid, false);
            },
        )));
    }

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/jobs"),
            "Jobs",
            DropdownMenuItemProps::default().icon(icons::briefcase(15.0, t.muted_foreground)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                s.session.open_sheet = Some((sid.clone(), OpenSheet::Jobs));
                sheets::fetch_jobs(s, &sid, false);
            },
        )));
    }

    // -----------------------------------------------------------------------
    // 3. Session Settings & Placement (`settingsRows` in `SessionMenu.tsx`)
    // -----------------------------------------------------------------------
    entries.push(DropdownEntry::Separator);

    if let Some(ref owner) = owner_label {
        entries.push(DropdownEntry::Label(
            format!("Settings for this session on {owner}"),
            false,
        ));
        if offline {
            let sid = session_id.to_owned();
            entries.push(DropdownEntry::Custom(
                row()
                    .key(format!("{menu_key}/offline-take"))
                    .role("menuitem")
                    .w_full()
                    .items_center()
                    .px(8.0)
                    .py(6.0)
                    .radius(radius_sm(t))
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.accent)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        close_session_menu(s, &sid);
                        take_session(s, sid.clone());
                    })
                    .child(
                        text(format!("{owner} is offline \u{00b7} Continue here"))
                            .font(theme::text_xs(weight::MEDIUM))
                            .color(t.status_warning_fg)
                            .w_full()
                            .wrap(),
                    ),
            ));
        }
    }

    // Approvals submenu
    {
        let cur_val = approvals_value(cache.approvals.as_ref());
        let note = approvals_choice_label(
            cache.approvals.as_ref(),
            cache.approvals_old_owner,
            offline,
        );
        let default_label = match cache.approvals.as_ref().map(|a| a.global) {
            Some(true) => "Default (On)",
            Some(false) => "Default (Off)",
            None => "Default",
        };
        let sid_def = session_id.to_owned();
        let sid_on = session_id.to_owned();
        let sid_off = session_id.to_owned();
        let sid_always = session_id.to_owned();
        let sub_entries = vec![
            DropdownEntry::Item(dropdown_menu_radio_item(
                cx,
                &menu_key,
                format!("{menu_key}/approvals/default"),
                default_label,
                cur_val == "default",
                offline || cache.approvals_old_owner,
                move |s: &mut State, _tx: &mut Tx| {
                    close_session_menu(s, &sid_def);
                    set_approvals_choice(s, &sid_def, "default");
                },
            )),
            DropdownEntry::Item(dropdown_menu_radio_item(
                cx,
                &menu_key,
                format!("{menu_key}/approvals/on"),
                "On",
                cur_val == "on",
                offline || cache.approvals_old_owner,
                move |s: &mut State, _tx: &mut Tx| {
                    close_session_menu(s, &sid_on);
                    set_approvals_choice(s, &sid_on, "on");
                },
            )),
            DropdownEntry::Item(dropdown_menu_radio_item(
                cx,
                &menu_key,
                format!("{menu_key}/approvals/off"),
                "Off",
                cur_val == "off",
                offline || cache.approvals_old_owner,
                move |s: &mut State, _tx: &mut Tx| {
                    close_session_menu(s, &sid_off);
                    set_approvals_choice(s, &sid_off, "off");
                },
            )),
            DropdownEntry::Separator,
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("{menu_key}/approvals/always-ask"),
                "Always ask\u{2026}",
                DropdownMenuItemProps::default(),
                move |s: &mut State, _tx: &mut Tx| {
                    close_session_menu(s, &sid_always);
                    s.session.open_sheet = Some((sid_always.clone(), OpenSheet::Tools));
                    sheets::fetch_tools(s, &sid_always, false);
                },
            )),
        ];
        entries.push(DropdownEntry::Item(dropdown_menu_sub(
            s,
            cx,
            &menu_key,
            "approvals",
            format!("Approvals \u{00b7} {note}"),
            sub_entries,
            DropdownSubProps::default()
                .icon(icons::shield_alert(15.0, t.muted_foreground))
                .min_width(196.0),
        )));
    }

    // Agent messaging checkbox
    {
        let checked = cache
            .communication
            .as_ref()
            .map(|c| c.effective)
            .unwrap_or(false);
        let disabled = offline || cache.communication_loading;
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_checkbox_item(
            cx,
            &menu_key,
            format!("{menu_key}/agent-messaging"),
            "Agent messaging",
            checked,
            disabled,
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                set_communication_choice(s, &sid, !checked);
            },
        )));
    }

    // Continue here (remote owned sessions)
    if !here {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/continue-here"),
            format!("Continue here (move to {self_name})"),
            DropdownMenuItemProps::default().icon(icons::laptop(15.0, t.muted_foreground)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                take_session(s, sid.clone());
            },
        )));
    }

    // Move to submenu (when paired mesh peers exist)
    {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let remote_owner_id = row_summary.map(|r| r.owner.as_str()).unwrap_or("");
        let targets: Vec<MoveTarget> = move_targets(mesh, if here { cache.running_jobs } else { 0 }, now_ms)
            .into_iter()
            .filter(|tgt| here || tgt.id != remote_owner_id)
            .collect();
        let blocked = move_blocked(row_summary).or_else(|| {
            owner_label
                .as_ref()
                .filter(|_| offline)
                .map(|o| format!("{o} is offline \u{2014} Continue here first"))
        });

        if !targets.is_empty() {
            if let Some(why) = blocked {
                entries.push(DropdownEntry::Item(dropdown_menu_item(
                    cx,
                    &menu_key,
                    format!("{menu_key}/move-blocked"),
                    format!("Move to ({why})"),
                    DropdownMenuItemProps::default()
                        .icon(icons::network(15.0, t.muted_foreground))
                        .disabled(true),
                    |_s: &mut State, _tx: &mut Tx| {},
                )));
            } else {
                let mut move_entries = Vec::with_capacity(targets.len());
                for target in targets {
                    let dot = el()
                        .size(6.0, 6.0)
                        .radius(3.0)
                        .fill(if target.online {
                            t.status_success_fg
                        } else {
                            t.fg_tertiary
                        })
                        .a11y_hidden();
                    let mut props = DropdownMenuItemProps::default()
                        .icon(dot)
                        .disabled(!target.online);
                    if !target.detail.is_empty() {
                        props = props.trailing(
                            text(target.detail.clone())
                                .font(theme::text_px(11.0, 14.0, weight::NORMAL))
                                .color(t.fg_tertiary)
                                .max_w(120.0)
                                .truncate(),
                        );
                    }
                    let sid = session_id.to_owned();
                    let pid = target.id.clone();
                    let pname = target.name.clone();
                    move_entries.push(DropdownEntry::Item(dropdown_menu_item(
                        cx,
                        &menu_key,
                        format!("{menu_key}/move/{}", target.id),
                        format!("Move to {}", target.name),
                        props,
                        move |s: &mut State, _tx: &mut Tx| {
                            close_session_menu(s, &sid);
                            move_session_to_peer(s, &sid, pid.clone(), pname.clone());
                        },
                    )));
                }
                entries.push(DropdownEntry::Item(dropdown_menu_sub(
                    s,
                    cx,
                    &menu_key,
                    "move",
                    "Move to",
                    move_entries,
                    DropdownSubProps::default()
                        .icon(icons::network(15.0, t.muted_foreground))
                        .min_width(220.0),
                )));
            }
        }
    }

    // -----------------------------------------------------------------------
    // 4. Layout & History: Wide layout toggle, Compact, Undo, Redo, Harvest, CLI
    // -----------------------------------------------------------------------
    entries.push(DropdownEntry::Separator);

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_checkbox_item(
            cx,
            &menu_key,
            format!("{menu_key}/wide"),
            "Wide layout",
            wide,
            false,
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                let sl = s.session.slices.entry(sid.clone()).or_default();
                if sl.id.is_empty() {
                    sl.id = sid.clone();
                }
                sl.wide = !sl.wide;
            },
        )));
    }

    // Compact submenu (Summary / Cut / Clear)
    if !harness_session {
        let sid_sum = session_id.to_owned();
        let sid_cut = session_id.to_owned();
        let sid_clr = session_id.to_owned();
        let compact_entries = vec![
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("{menu_key}/compact/summary"),
                "Summary",
                DropdownMenuItemProps::default(),
                move |s: &mut State, _tx: &mut Tx| {
                    close_session_menu(s, &sid_sum);
                    run_compact(s, &sid_sum, CompactStyle::Summary, "summary");
                },
            )),
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("{menu_key}/compact/cut"),
                "Cut",
                DropdownMenuItemProps::default(),
                move |s: &mut State, _tx: &mut Tx| {
                    close_session_menu(s, &sid_cut);
                    run_compact(s, &sid_cut, CompactStyle::Cut, "cut");
                },
            )),
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("{menu_key}/compact/clear"),
                "Clear",
                DropdownMenuItemProps::default(),
                move |s: &mut State, _tx: &mut Tx| {
                    close_session_menu(s, &sid_clr);
                    run_compact(s, &sid_clr, CompactStyle::Clear, "clear");
                },
            )),
        ];
        entries.push(DropdownEntry::Item(dropdown_menu_sub(
            s,
            cx,
            &menu_key,
            "compact",
            "Compact",
            compact_entries,
            DropdownSubProps::default()
                .icon(icons::scissors(15.0, t.muted_foreground))
                .min_width(148.0),
        )));
    }

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/undo"),
            "Undo",
            DropdownMenuItemProps::default()
                .icon(icons::history(15.0, t.muted_foreground))
                .disabled(harness_session),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                run_undo(s, &sid);
            },
        )));
    }

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/redo"),
            "Redo",
            DropdownMenuItemProps::default()
                .icon(icons::refresh_cw(15.0, t.muted_foreground))
                .disabled(harness_session),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                run_redo(s, &sid);
            },
        )));
    }

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/harvest"),
            "Harvest knowledge",
            DropdownMenuItemProps::default()
                .icon(icons::sparkles(15.0, t.muted_foreground))
                .disabled(harness_session),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                run_harvest(s, &sid);
            },
        )));
    }

    if show_cli {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/open-cli"),
            "Open in CLI",
            DropdownMenuItemProps::default().icon(icons::terminal(15.0, t.muted_foreground)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                open_in_cli(s, Some(sid.clone()));
            },
        )));
    }

    // -----------------------------------------------------------------------
    // 5. Archive / Archive finished subagents / Delete
    // -----------------------------------------------------------------------
    entries.push(DropdownEntry::Separator);

    {
        let sid = session_id.to_owned();
        let next_archived = !archived;
        let arch_icon = if archived {
            icons::archive_restore(15.0, t.muted_foreground)
        } else {
            icons::archive(15.0, t.muted_foreground)
        };
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/archive"),
            if archived { "Unarchive" } else { "Archive" },
            DropdownMenuItemProps::default().icon(arch_icon),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                toggle_archive_session(s, sid.clone(), next_archived);
            },
        )));
    }

    if finished_subs > 0 {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/archive-subagents"),
            format!("Archive finished subagents ({finished_subs})"),
            DropdownMenuItemProps::default().icon(icons::network(15.0, t.muted_foreground)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                archive_finished_subagents(s, sid.clone());
            },
        )));
    }

    {
        let sid = session_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/delete"),
            "Delete",
            DropdownMenuItemProps::default()
                .destructive()
                .icon(icons::trash_2(15.0, t.destructive)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid);
                open_delete_dialog(s, &sid);
            },
        )));
    }
    } // end if open

    let sid_close = session_id.to_owned();
    let dropdown = dropdown_menu_with(
        cx,
        menu_key.clone(),
        open,
        trigger,
        entries,
        DropdownMenuProps::default()
            .align(Align::End)
            .min_width(272.0)
            .max_height(560.0)
            .a11y_label("Session menu")
            .on_close(move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s, &sid_close);
            }),
    );

    let rename_dialog = view_rename_dialog(s, cx, session_id);
    let delete_dialog = view_delete_dialog(s, cx, session_id, &title);

    row()
        .key(format!("{menu_key}/host"))
        .items_center()
        .shrink_by(0.0)
        .child(dropdown)
        .child(rename_dialog)
        .child(delete_dialog)
}
