//! Spaces (Workspaces) lens selector row, collapsed rail trigger, popover body, and Space CRUD RPCs.
//!
//! Ports `components/sidebar/Workspaces.tsx` and `lib/lens.ts`.
//! Reads and mutates `s.pickers.lenses` / `s.pickers.active_lens_id` as the single source of truth.
//! Owned by the `sidebar-spaces` lane.

#![allow(dead_code)]

use std::collections::BTreeSet;

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, PointerPress, ScrollSpec, Side, TextStyle, Tx,
    col, el, row, spacer, text,
};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::project_style::render_project_glyph;
use crate::new_chat::pickers::{
    Lens, MAIN_ID, ProjectColorKey, archived_project_names, bg_color_for, resolve_color_key,
    to_ordered_lenses,
};
use crate::theme::{self, Tok, font, radius, tok, weight};
use crate::ui::popover::{PopoverProps, popover_with};
use crate::ui::tooltip::{TooltipOptions, tooltip_with};
use crate::wire::Event;
use crate::wire::methods::{
    ProjectUpdate, WorkspaceArchive, WorkspaceCreate, WorkspaceDelete, WorkspaceFocus,
    WorkspaceRestore, WorkspaceSetProjects, WorkspaceUpdate, WorkspacesList,
};
use crate::wire::types::{StreamControl, Workspace};

/// State owned by the `sidebar-spaces` lane (`State::sidebar.spaces`).
#[derive(Default)]
pub struct SpacesState {
    pub popover_open: bool,
    pub switcher_open: bool,
    pub editor_open: bool,
    /// `None` = creating a new Space; `Some(id)` = editing an existing Space.
    pub editor_id: Option<String>,
    pub editor_name: rune::TextEdit,
    pub editor_color: Option<ProjectColorKey>,
    pub editor_icon: Option<String>,
    pub editor_projects: BTreeSet<String>,
    pub editor_busy: bool,
    pub editor_error: Option<String>,
    pub show_archived: bool,
    /// Non-`None` when the active space was archived remotely (`(id, name)`).
    pub remote_archived_banner: Option<(String, String)>,

    // --- Lane-internal helper state (non-breaking additions) ---
    pub(crate) sync_epoch: u64,
    pub(crate) switcher_query: rune::TextEdit,
    pub(crate) switcher_highlight: usize,
    pub(crate) renaming_id: Option<String>,
    pub(crate) rename_edit: rune::TextEdit,
    /// Right-click context menu inside `WorkspaceSwitcherDialog`: `(space_id, anchor_rect)`.
    pub(crate) context_menu: Option<(String, [f32; 4])>,
    pub(crate) editor_project_filter: rune::TextEdit,
    pub(crate) archive_confirm_id: Option<String>,
    pub(crate) archive_sole_checked: BTreeSet<String>,
    pub(crate) delete_confirm_id: Option<String>,
    pub(crate) lifecycle_busy: bool,
    pub(crate) lifecycle_error: Option<String>,
    /// Transient notice when the active space was deleted on another device.
    pub(crate) remote_notice: Option<String>,
}

// ---------------------------------------------------------------------------
// Pure lens helpers (ported from `lib/lens.ts`)
// ---------------------------------------------------------------------------

/// Return all known lenses in display order (Main first, then active custom spaces, then archived).
/// Always guarantees Main is first even before the initial `WorkspacesList` RPC resolves.
pub(crate) fn ordered_lenses(s: &State) -> Vec<Lens> {
    if s.pickers.lenses.is_empty() {
        return vec![Lens::main_lens()];
    }
    let has_main = s.pickers.lenses.iter().any(|l| l.id == MAIN_ID);
    let mut main = s
        .pickers
        .lenses
        .iter()
        .find(|l| l.id == MAIN_ID)
        .cloned()
        .unwrap_or_else(Lens::main_lens);
    main.archived = false;
    main.projects = None;

    let mut active = Vec::new();
    let mut archived = Vec::new();
    for lens in &s.pickers.lenses {
        if lens.id == MAIN_ID {
            continue;
        }
        if lens.archived {
            archived.push(lens.clone());
        } else {
            active.push(lens.clone());
        }
    }

    let mut out = Vec::with_capacity(1 + active.len() + archived.len());
    out.push(main);
    out.extend(active);
    out.extend(archived);
    let _ = has_main;
    out
}

/// Active (non-archived) lenses in display order (`Main` at index `0`, then custom active spaces).
pub(crate) fn active_lenses(s: &State) -> Vec<Lens> {
    ordered_lenses(s)
        .into_iter()
        .filter(|l| !l.archived)
        .collect()
}

/// Archived custom spaces in display order.
pub(crate) fn archived_lenses(s: &State) -> Vec<Lens> {
    ordered_lenses(s)
        .into_iter()
        .filter(|l| l.id != MAIN_ID && l.archived)
        .collect()
}

/// Pure membership test (`inLens` in `lib/lens.ts`).
///
/// Main (`projects == None`) matches every project including `None` (Unfiled).
/// A custom Space matches only projects explicitly listed in `lens.projects`.
pub(crate) fn in_lens(project: Option<&str>, lens: &Lens) -> bool {
    let Some(projects) = &lens.projects else {
        return true;
    };
    let Some(p) = project.map(str::trim).filter(|p| !p.is_empty()) else {
        return false;
    };
    projects.iter().any(|member| member == p)
}

/// Normalize a raw colour string to its canonical mineral palette key (`resolve_color_key`).
pub(crate) fn normalize_workspace_color(raw: Option<&str>) -> Option<ProjectColorKey> {
    resolve_color_key(raw)
}

/// Resolve the rendered mineral swatch colour for a Space lens, if any.
pub(crate) fn space_swatch_color(lens: &Lens, t: &Tok) -> Option<Color> {
    bg_color_for(lens.color.as_deref(), t)
}

/// Display-slot keyboard shortcut hint (`⌘1`..`⌘9`) for active space index `0..9`.
pub(crate) fn shortcut_hint(active_index: usize) -> Option<String> {
    if active_index < 9 {
        Some(format!("⌘{}", active_index + 1))
    } else {
        None
    }
}

/// Names of other active custom spaces that also contain `project` (for `"also in …"` badges).
pub(crate) fn other_spaces_for_project(
    lenses: &[Lens],
    exclude_space_id: Option<&str>,
    project: &str,
) -> Vec<String> {
    lenses
        .iter()
        .filter(|l| {
            l.id != MAIN_ID
                && !l.archived
                && exclude_space_id != Some(l.id.as_str())
                && l.projects
                    .as_ref()
                    .is_some_and(|ps| ps.iter().any(|p| p == project))
        })
        .map(|l| l.name.clone())
        .collect()
}

/// Active projects whose ONLY non-archived custom space is `space_id` (`ArchiveSpaceDialog`).
pub(crate) fn sole_projects_of_space(s: &State, space_id: &str) -> Vec<String> {
    let lenses = ordered_lenses(s);
    let Some(target) = lenses.iter().find(|l| l.id == space_id) else {
        return Vec::new();
    };
    let Some(projects) = &target.projects else {
        return Vec::new();
    };
    let archived_proj = archived_project_names(&s.pickers.projects);
    projects
        .iter()
        .filter(|p| {
            !archived_proj.contains(p.as_str())
                && other_spaces_for_project(&lenses, Some(space_id), p).is_empty()
        })
        .cloned()
        .collect()
}

/// Suggest the next non-colliding `"Space N"` name (`nextWorkspaceName` in `lib/lens.ts`).
pub(crate) fn next_workspace_name(lenses: &[Lens]) -> String {
    let used: BTreeSet<String> = lenses
        .iter()
        .map(|l| l.name.trim().to_ascii_lowercase())
        .collect();
    for n in 2..=999usize {
        let candidate = format!("Space {n}");
        if !used.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    "New space".to_string()
}

/// Resolve the active project count displayed for a lens.
pub(crate) fn lens_project_count(s: &State, lens: &Lens) -> usize {
    let archived = archived_project_names(&s.pickers.projects);
    match &lens.projects {
        None => s
            .pickers
            .projects
            .iter()
            .filter(|p| p.status != "archived")
            .count(),
        Some(list) => list.iter().filter(|p| !archived.contains(p.as_str())).count(),
    }
}

/// Normalize an incoming space id, accepting `"all"` or `""` as aliases for `MAIN_ID`
/// when no explicit space carries that id.
fn canonical_space_id(s: &State, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == MAIN_ID {
        return MAIN_ID.to_string();
    }
    if s.pickers.lenses.iter().any(|l| l.id == trimmed) {
        return trimmed.to_string();
    }
    if trimmed.eq_ignore_ascii_case("all") {
        return MAIN_ID.to_string();
    }
    trimmed.to_string()
}

/// Upsert a single `Workspace` returned by a mutation RPC into `s.pickers.lenses` immediately
/// so the UI reflects changes without waiting for the next `WorkspacesList` round-trip.
fn upsert_workspace_in_lenses(s: &mut State, ws: &Workspace) {
    let updated = Lens::from_workspace(ws);
    if let Some(existing) = s.pickers.lenses.iter_mut().find(|l| l.id == updated.id) {
        *existing = updated;
    } else {
        s.pickers.lenses.push(updated);
    }
    // Re-normalize order: Main -> active -> archived.
    let mut main = s
        .pickers
        .lenses
        .iter()
        .find(|l| l.id == MAIN_ID)
        .cloned()
        .unwrap_or_else(Lens::main_lens);
    main.archived = false;
    main.projects = None;
    let mut active = Vec::new();
    let mut archived = Vec::new();
    for lens in s.pickers.lenses.drain(..) {
        if lens.id == MAIN_ID {
            continue;
        }
        if lens.archived {
            archived.push(lens);
        } else {
            active.push(lens);
        }
    }
    s.pickers.lenses.push(main);
    s.pickers.lenses.extend(active);
    s.pickers.lenses.extend(archived);
}

// ---------------------------------------------------------------------------
// Frozen lifecycle & seam functions (`CONTRACT.md`)
// ---------------------------------------------------------------------------

/// Kick off initial `workspaces_list(Some(true))` sync if needed.
pub fn start(s: &mut State) {
    if s.pickers.active_lens_id.trim().is_empty() {
        s.pickers.active_lens_id = MAIN_ID.to_string();
    }
    if s.pickers.lenses.is_empty() {
        s.pickers.lenses.push(Lens::main_lens());
    }
    refresh_workspaces(s, true);
}

/// Handle `Event::AgentWorkspaces` live updates and remote-archived detection.
pub fn on_event(s: &mut State, ev: &Event, _tx: &mut Tx) {
    match ev {
        Event::AgentWorkspaces(_) => {
            refresh_workspaces(s, false);
        }
        Event::RpcStream(StreamControl::Lagged(_)) => {
            refresh_workspaces(s, true);
        }
        _ => {
            if ev.topic() == Some("agent.workspaces") {
                refresh_workspaces(s, false);
            }
        }
    }
}

/// Return the currently active `Lens` (falling back to synthesized `Main`).
pub fn active_lens(s: &State) -> Lens {
    let target = canonical_space_id(s, &s.pickers.active_lens_id);
    if let Some(found) = s.pickers.lenses.iter().find(|l| l.id == target) {
        return found.clone();
    }
    s.pickers
        .lenses
        .iter()
        .find(|l| l.id == MAIN_ID)
        .cloned()
        .unwrap_or_else(Lens::main_lens)
}

/// Switch active Space on this device, fire `methods::WorkspaceFocus`, rebuild session rows,
/// and restore remembered scroll offset for the target Space.
pub fn switch_space(s: &mut State, id: &str, tx: &mut Tx) {
    let requested = canonical_space_id(s, id);
    let target_lens = s
        .pickers
        .lenses
        .iter()
        .find(|l| l.id == requested)
        .cloned()
        .unwrap_or_else(|| {
            s.pickers
                .lenses
                .iter()
                .find(|l| l.id == MAIN_ID)
                .cloned()
                .unwrap_or_else(Lens::main_lens)
        });
    let target_id = target_lens.id.clone();

    s.pickers.active_lens_id = target_id.clone();
    s.sidebar.spaces.popover_open = false;
    s.sidebar.spaces.context_menu = None;
    s.sidebar.spaces.remote_notice = None;

    if target_lens.archived {
        s.sidebar.spaces.remote_archived_banner =
            Some((target_lens.id.clone(), target_lens.name.clone()));
    } else if s
        .sidebar
        .spaces
        .remote_archived_banner
        .as_ref()
        .is_some_and(|(bid, _)| bid != &target_id)
    {
        s.sidebar.spaces.remote_archived_banner = None;
    }

    // Mirror & validate device-local `last_project_by_lens` (as in `lib/lens.ts`).
    let archived_proj = archived_project_names(&s.pickers.projects);
    let remembered = s
        .pickers
        .last_project_by_lens
        .get(&target_id)
        .and_then(|v| v.clone())
        .filter(|proj| !archived_proj.contains(proj) && in_lens(Some(proj), &target_lens));

    let effective_last = if let Some(valid) = remembered {
        Some(valid)
    } else if target_id == MAIN_ID {
        None
    } else {
        target_lens
            .projects
            .as_ref()
            .and_then(|ps| ps.iter().find(|p| !archived_proj.contains(p.as_str())).cloned())
    };
    s.pickers
        .last_project_by_lens
        .insert(target_id.clone(), effective_last.clone());
    crate::sidebar::prefs::save_state(s);

    let rpc_workspace = if target_id == MAIN_ID {
        None
    } else {
        Some(target_id.clone())
    };
    s.rpc
        .call::<WorkspaceFocus>((rpc_workspace, effective_last), |_s, _res, _tx| {});

    crate::sidebar::store::rebuild_rows(s);
    crate::sidebar::session_list::restore_scroll_for_space(s, &target_id, tx);
}

/// Switch to active Space at `⌘1`..`⌘9` index (`0` = Main, `1..=8` = active custom spaces).
pub fn switch_space_by_index(s: &mut State, index: usize, tx: &mut Tx) -> bool {
    let active = active_lenses(s);
    let Some(target) = active.get(index) else {
        return false;
    };
    let id = target.id.clone();
    switch_space(s, &id, tx);
    true
}

// ---------------------------------------------------------------------------
// RPC sync & Space CRUD helpers (shared with `workspace_switcher.rs`)
// ---------------------------------------------------------------------------

/// Fetch `workspaces_list(Some(true))` (including archived spaces), apply monotonic epoch guard,
/// and detect remote archive / deletion of the currently active Space.
pub(crate) fn refresh_workspaces(s: &mut State, silent: bool) {
    s.sidebar.spaces.sync_epoch = s.sidebar.spaces.sync_epoch.wrapping_add(1);
    let epoch = s.sidebar.spaces.sync_epoch;

    s.rpc
        .call::<WorkspacesList>((Some(true),), move |s, res, tx| {
            if s.sidebar.spaces.sync_epoch != epoch {
                return;
            }
            let Ok(rows) = res else {
                return;
            };
            let prev_active_id = canonical_space_id(s, &s.pickers.active_lens_id);
            let prev_active = s
                .pickers
                .lenses
                .iter()
                .find(|l| l.id == prev_active_id)
                .cloned();

            let next_lenses = to_ordered_lenses(&rows);
            s.pickers.lenses = next_lenses;

            if prev_active_id != MAIN_ID {
                match s.pickers.lenses.iter().find(|l| l.id == prev_active_id) {
                    Some(now_lens) if now_lens.archived => {
                        let was_archived = prev_active.as_ref().is_some_and(|l| l.archived);
                        if !silent || !was_archived || s.sidebar.spaces.remote_archived_banner.is_none()
                        {
                            s.sidebar.spaces.remote_archived_banner =
                                Some((now_lens.id.clone(), now_lens.name.clone()));
                        }
                    }
                    Some(_) => {
                        // Space was restored remotely or still active -> clear stale banner.
                        if s.sidebar
                            .spaces
                            .remote_archived_banner
                            .as_ref()
                            .is_some_and(|(bid, _)| bid == &prev_active_id)
                        {
                            s.sidebar.spaces.remote_archived_banner = None;
                        }
                    }
                    None => {
                        // Active space was deleted remotely -> switch cleanly back to Main.
                        let old_name = prev_active
                            .as_ref()
                            .map(|l| l.name.clone())
                            .unwrap_or_else(|| "Space".to_string());
                        s.sidebar.spaces.remote_archived_banner = None;
                        switch_space(s, MAIN_ID, tx);
                        if !silent {
                            s.sidebar.spaces.remote_notice =
                                Some(format!("\"{old_name}\" was deleted on another device."));
                        }
                        return;
                    }
                }
            }

            crate::sidebar::store::rebuild_rows(s);
        });
}

/// Open `WorkspaceSwitcherDialog` with clean search and selection state.
pub(crate) fn open_switcher(s: &mut State) {
    s.sidebar.spaces.popover_open = false;
    s.sidebar.spaces.switcher_query.clear();
    s.sidebar.spaces.switcher_highlight = 0;
    s.sidebar.spaces.renaming_id = None;
    s.sidebar.spaces.rename_edit.clear();
    s.sidebar.spaces.context_menu = None;
    s.sidebar.spaces.lifecycle_error = None;
    s.sidebar.spaces.switcher_open = true;
}

/// Close `WorkspaceSwitcherDialog` and clear transient switcher UI state.
pub(crate) fn close_switcher(s: &mut State) {
    s.sidebar.spaces.switcher_open = false;
    s.sidebar.spaces.renaming_id = None;
    s.sidebar.spaces.rename_edit.clear();
    s.sidebar.spaces.context_menu = None;
    s.sidebar.spaces.lifecycle_error = None;
}

/// Open `SpaceEditorDialog` in Create mode (`editor_id == None`).
pub(crate) fn open_create_space_editor(s: &mut State) {
    let lenses = ordered_lenses(s);
    let suggested = next_workspace_name(&lenses);
    s.sidebar.spaces.popover_open = false;
    s.sidebar.spaces.switcher_open = false;
    s.sidebar.spaces.context_menu = None;
    s.sidebar.spaces.editor_id = None;
    s.sidebar.spaces.editor_name.replace_text(&suggested);
    s.sidebar.spaces.editor_color = None;
    s.sidebar.spaces.editor_icon = None;
    s.sidebar.spaces.editor_projects.clear();
    s.sidebar.spaces.editor_project_filter.clear();
    s.sidebar.spaces.editor_busy = false;
    s.sidebar.spaces.editor_error = None;
    s.sidebar.spaces.editor_open = true;
}

/// Open `SpaceEditorDialog` in Edit mode (`editor_id == Some(space_id)`).
pub(crate) fn open_edit_space_editor(s: &mut State, space_id: &str) {
    let Some(lens) = s
        .pickers
        .lenses
        .iter()
        .find(|l| l.id == space_id && l.id != MAIN_ID)
        .cloned()
    else {
        return;
    };
    s.sidebar.spaces.popover_open = false;
    s.sidebar.spaces.switcher_open = false;
    s.sidebar.spaces.context_menu = None;
    s.sidebar.spaces.editor_id = Some(lens.id.clone());
    s.sidebar.spaces.editor_name.replace_text(&lens.name);
    s.sidebar.spaces.editor_color = resolve_color_key(lens.color.as_deref());
    s.sidebar.spaces.editor_icon = lens.icon.clone();
    s.sidebar.spaces.editor_projects = lens
        .projects
        .unwrap_or_default()
        .into_iter()
        .collect();
    s.sidebar.spaces.editor_project_filter.clear();
    s.sidebar.spaces.editor_busy = false;
    s.sidebar.spaces.editor_error = None;
    s.sidebar.spaces.editor_open = true;
}

/// Close `SpaceEditorDialog` (no-op while a save request is in flight).
pub(crate) fn close_space_editor(s: &mut State) {
    if s.sidebar.spaces.editor_busy {
        return;
    }
    s.sidebar.spaces.editor_open = false;
    s.sidebar.spaces.editor_error = None;
}

/// Submit `SpaceEditorDialog` (`WorkspaceCreate` or `WorkspaceUpdate` + `WorkspaceSetProjects`).
pub(crate) fn submit_space_editor(s: &mut State, _tx: &mut Tx) {
    if s.sidebar.spaces.editor_busy {
        return;
    }
    let trimmed = s.sidebar.spaces.editor_name.text.trim().to_string();
    if trimmed.is_empty() {
        s.sidebar.spaces.editor_error = Some("Space name is required.".to_string());
        return;
    }

    let selected_projects: Vec<String> = s.sidebar.spaces.editor_projects.iter().cloned().collect();
    let chosen_color = s.sidebar.spaces.editor_color.map(|c| c.as_str().to_string());
    let chosen_icon = s.sidebar.spaces.editor_icon.clone();

    s.sidebar.spaces.editor_busy = true;
    s.sidebar.spaces.editor_error = None;

    match s.sidebar.spaces.editor_id.clone() {
        None => {
            let projects_param = if selected_projects.is_empty() {
                None
            } else {
                Some(selected_projects)
            };
            s.rpc.call::<WorkspaceCreate>(
                (trimmed, projects_param, chosen_color, chosen_icon, None, None),
                |s, res, tx| {
                    s.sidebar.spaces.editor_busy = false;
                    match res {
                        Ok(ws) => {
                            let new_id = ws.id.clone();
                            upsert_workspace_in_lenses(s, &ws);
                            s.sidebar.spaces.editor_open = false;
                            s.sidebar.spaces.editor_error = None;
                            switch_space(s, &new_id, tx);
                            refresh_workspaces(s, true);
                        }
                        Err(err) => {
                            s.sidebar.spaces.editor_error = Some(err.to_string());
                        }
                    }
                },
            );
        }
        Some(edit_id) => {
            let existing = s.pickers.lenses.iter().find(|l| l.id == edit_id).cloned();
            let prev_projects: BTreeSet<String> = existing
                .as_ref()
                .and_then(|l| l.projects.clone())
                .unwrap_or_default()
                .into_iter()
                .collect();
            let next_projects: BTreeSet<String> = selected_projects.into_iter().collect();

            let add: Vec<String> = next_projects.difference(&prev_projects).cloned().collect();
            let remove: Vec<String> = prev_projects.difference(&next_projects).cloned().collect();

            let prev_color = existing
                .as_ref()
                .and_then(|l| resolve_color_key(l.color.as_deref()))
                .map(|k| k.as_str().to_string());
            let prev_icon = existing.as_ref().and_then(|l| l.icon.clone());

            // `workspace_update` uses `Some("")` to clear colour/icon and `None` to leave unchanged.
            let color_param = if chosen_color == prev_color {
                None
            } else {
                Some(chosen_color.unwrap_or_default())
            };
            let icon_param = if chosen_icon == prev_icon {
                None
            } else {
                Some(chosen_icon.unwrap_or_default())
            };

            let id_for_cb = edit_id.clone();
            s.rpc.call::<WorkspaceUpdate>(
                (edit_id, Some(trimmed), color_param, icon_param, None, None),
                move |s, res, _tx| match res {
                    Ok(ws) => {
                        upsert_workspace_in_lenses(s, &ws);
                        if add.is_empty() && remove.is_empty() {
                            s.sidebar.spaces.editor_busy = false;
                            s.sidebar.spaces.editor_open = false;
                            s.sidebar.spaces.editor_error = None;
                            crate::sidebar::store::rebuild_rows(s);
                            refresh_workspaces(s, true);
                        } else {
                            let add_opt = if add.is_empty() { None } else { Some(add) };
                            let remove_opt = if remove.is_empty() { None } else { Some(remove) };
                            s.rpc.call::<WorkspaceSetProjects>(
                                (id_for_cb, add_opt, remove_opt),
                                |s, res2, _tx| {
                                    s.sidebar.spaces.editor_busy = false;
                                    match res2 {
                                        Ok(ws2) => {
                                            upsert_workspace_in_lenses(s, &ws2);
                                            s.sidebar.spaces.editor_open = false;
                                            s.sidebar.spaces.editor_error = None;
                                            crate::sidebar::store::rebuild_rows(s);
                                            refresh_workspaces(s, true);
                                        }
                                        Err(err) => {
                                            s.sidebar.spaces.editor_error = Some(err.to_string());
                                        }
                                    }
                                },
                            );
                        }
                    }
                    Err(err) => {
                        s.sidebar.spaces.editor_busy = false;
                        s.sidebar.spaces.editor_error = Some(err.to_string());
                    }
                },
            );
        }
    }
}

/// Inline update of a Space's name or colour (used by `WorkspaceSwitcherDialog` inline rename and
/// right-click colour picker). Pass `Some(String::new())` for `color` to clear colour.
pub(crate) fn update_space_inline(
    s: &mut State,
    id: String,
    name: Option<String>,
    color: Option<String>,
) {
    if id == MAIN_ID || s.sidebar.spaces.lifecycle_busy {
        return;
    }
    s.sidebar.spaces.lifecycle_busy = true;
    s.sidebar.spaces.lifecycle_error = None;

    s.rpc.call::<WorkspaceUpdate>(
        (id, name, color, None, None, None),
        |s, res, _tx| {
            s.sidebar.spaces.lifecycle_busy = false;
            match res {
                Ok(ws) => {
                    upsert_workspace_in_lenses(s, &ws);
                    s.sidebar.spaces.renaming_id = None;
                    s.sidebar.spaces.rename_edit.clear();
                    s.sidebar.spaces.context_menu = None;
                    refresh_workspaces(s, true);
                }
                Err(err) => {
                    s.sidebar.spaces.lifecycle_error = Some(err.to_string());
                }
            }
        },
    );
}

/// Open `ArchiveSpaceDialog` pre-checking every project exclusive to `space_id`.
pub(crate) fn open_archive_confirm(s: &mut State, space_id: &str) {
    if space_id == MAIN_ID {
        return;
    }
    let sole: BTreeSet<String> = sole_projects_of_space(s, space_id).into_iter().collect();
    s.sidebar.spaces.popover_open = false;
    s.sidebar.spaces.context_menu = None;
    s.sidebar.spaces.lifecycle_error = None;
    s.sidebar.spaces.archive_sole_checked = sole;
    s.sidebar.spaces.archive_confirm_id = Some(space_id.to_string());
}

/// Execute `WorkspaceArchive` (plus `ProjectUpdate` status `"archived"` for checked sole projects).
pub(crate) fn confirm_archive_space(s: &mut State) {
    if s.sidebar.spaces.lifecycle_busy {
        return;
    }
    let Some(id) = s.sidebar.spaces.archive_confirm_id.clone() else {
        return;
    };
    let checked_sole: BTreeSet<String> = s.sidebar.spaces.archive_sole_checked.clone();
    s.sidebar.spaces.lifecycle_busy = true;
    s.sidebar.spaces.lifecycle_error = None;

    let id_for_cb = id.clone();
    s.rpc.call::<WorkspaceArchive>((id,), move |s, res, tx| {
        s.sidebar.spaces.lifecycle_busy = false;
        match res {
            Ok(archived) => {
                // Archive every sole project that the user left checked.
                for proj in archived.projects_only_here {
                    if checked_sole.contains(&proj) {
                        s.rpc.call::<ProjectUpdate>(
                            (
                                proj,
                                None,
                                Some("archived".to_string()),
                                None,
                                None,
                                None,
                                None,
                            ),
                            |_s, _res, _tx| {},
                        );
                    }
                }
                if let Some(lens) = s.pickers.lenses.iter_mut().find(|l| l.id == id_for_cb) {
                    lens.archived = true;
                }
                s.sidebar.spaces.archive_confirm_id = None;
                s.sidebar.spaces.archive_sole_checked.clear();
                s.sidebar.spaces.editor_open = false;
                if s.pickers.active_lens_id == id_for_cb {
                    s.sidebar.spaces.remote_archived_banner = None;
                    switch_space(s, MAIN_ID, tx);
                } else {
                    crate::sidebar::store::rebuild_rows(s);
                }
                refresh_workspaces(s, true);
            }
            Err(err) => {
                s.sidebar.spaces.lifecycle_error = Some(err.to_string());
            }
        }
    });
}

/// Execute `WorkspaceRestore` and switch back into the restored space.
pub(crate) fn restore_space_rpc(s: &mut State, space_id: String, switch_after: bool) {
    if space_id == MAIN_ID || s.sidebar.spaces.lifecycle_busy {
        return;
    }
    s.sidebar.spaces.lifecycle_busy = true;
    s.sidebar.spaces.lifecycle_error = None;

    let id_for_cb = space_id.clone();
    s.rpc.call::<WorkspaceRestore>((space_id,), move |s, res, tx| {
        s.sidebar.spaces.lifecycle_busy = false;
        match res {
            Ok(ws) => {
                upsert_workspace_in_lenses(s, &ws);
                if s.sidebar
                    .spaces
                    .remote_archived_banner
                    .as_ref()
                    .is_some_and(|(bid, _)| bid == &id_for_cb)
                {
                    s.sidebar.spaces.remote_archived_banner = None;
                }
                if switch_after {
                    switch_space(s, &ws.id, tx);
                } else {
                    crate::sidebar::store::rebuild_rows(s);
                }
                refresh_workspaces(s, true);
            }
            Err(err) => {
                s.sidebar.spaces.lifecycle_error = Some(err.to_string());
            }
        }
    });
}

/// Open `DeleteSpaceDialog` for `space_id`.
pub(crate) fn open_delete_confirm(s: &mut State, space_id: &str) {
    if space_id == MAIN_ID {
        return;
    }
    s.sidebar.spaces.popover_open = false;
    s.sidebar.spaces.context_menu = None;
    s.sidebar.spaces.lifecycle_error = None;
    s.sidebar.spaces.delete_confirm_id = Some(space_id.to_string());
}

/// Execute `WorkspaceDelete` (projects and chats are preserved, only the Space lens is removed).
pub(crate) fn confirm_delete_space(s: &mut State) {
    if s.sidebar.spaces.lifecycle_busy {
        return;
    }
    let Some(id) = s.sidebar.spaces.delete_confirm_id.clone() else {
        return;
    };
    s.sidebar.spaces.lifecycle_busy = true;
    s.sidebar.spaces.lifecycle_error = None;

    let id_for_cb = id.clone();
    s.rpc.call::<WorkspaceDelete>((id,), move |s, res, tx| {
        s.sidebar.spaces.lifecycle_busy = false;
        match res {
            Ok(_) => {
                s.pickers.lenses.retain(|l| l.id != id_for_cb);
                s.pickers.last_project_by_lens.remove(&id_for_cb);
                s.sidebar.spaces.delete_confirm_id = None;
                s.sidebar.spaces.editor_open = false;
                if s.sidebar
                    .spaces
                    .remote_archived_banner
                    .as_ref()
                    .is_some_and(|(bid, _)| bid == &id_for_cb)
                {
                    s.sidebar.spaces.remote_archived_banner = None;
                }
                if s.pickers.active_lens_id == id_for_cb {
                    switch_space(s, MAIN_ID, tx);
                } else {
                    crate::sidebar::prefs::save_state(s);
                    crate::sidebar::store::rebuild_rows(s);
                }
                refresh_workspaces(s, true);
            }
            Err(err) => {
                s.sidebar.spaces.lifecycle_error = Some(err.to_string());
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Expanded sidebar row (`workspace_row`) & collapsed rail button (`workspace_rail`)
// ---------------------------------------------------------------------------

/// Render the Space's leading marker: allow-listed glyph when `lens.icon` is set, mineral dot when
/// `lens.color` is set, or a subtle neutral dot/ring otherwise.
pub(crate) fn space_marker(lens: &Lens, t: &Tok, size: f32) -> El {
    let swatch = space_swatch_color(lens, t);
    if let Some(icon_name) = lens.icon.as_deref().filter(|n| !n.trim().is_empty()) {
        let icon_color = swatch.unwrap_or(t.fg_secondary);
        return el()
            .size(size, size)
            
            .center()
            .a11y_hidden()
            .child(render_project_glyph(Some(icon_name), (size - 2.0).max(12.0), icon_color));
    }

    let dot = if let Some(fill) = swatch {
        el().size(8.0, 8.0).radius(4.0).fill(fill)
    } else if lens.id == MAIN_ID {
        el().size(8.0, 8.0)
            .radius(4.0)
            .border(1.5, t.fg_tertiary.alpha(0.65))
    } else {
        el().size(8.0, 8.0)
            .radius(4.0)
            .fill(t.fg_tertiary.alpha(0.5))
    };

    el().size(size, size)
        .center()
        .a11y_hidden()
        .child(dot)
}

/// Expanded sidebar Spaces row + `SpacesPopoverBody` popover (`Workspaces.tsx`).
///
/// Exact Tailwind metrics:
/// `h-9` (36 px) nav row with `Eye` (`16px`), `"Spaces"` label, right-aligned active space mineral
/// colour dot (when a non-Main space or coloured space is active) + truncated active space name +
/// trailing `ChevronRight` (`14px`). Clicking toggles `popover_open`; right-clicking opens
/// `WorkspaceSwitcherDialog`; `ArrowRight` opens the popover.
pub fn workspace_row(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let active = active_lens(s);
    let open = s.sidebar.spaces.popover_open && s.sidebar.shell.open;
    let is_custom = active.id != MAIN_ID;
    let active_swatch = space_swatch_color(&active, t);

    let bg = if open {
        t.sidebar_accent
    } else {
        Color::TRANSPARENT
    };

    let mut active_chip = row().items_center().gap(6.0).min_w(0.0).shrink();
    if is_custom || active_swatch.is_some() {
        if let Some(icon_name) = active.icon.as_deref().filter(|n| !n.trim().is_empty()) {
            let icon_col = active_swatch.unwrap_or(t.fg_secondary);
            active_chip = active_chip.child(
                el().size(14.0, 14.0)
                    
                    .center()
                    .a11y_hidden()
                    .child(render_project_glyph(Some(icon_name), 13.0, icon_col)),
            );
        } else {
            let dot_color = active_swatch.unwrap_or(t.fg_accent);
            active_chip = active_chip.child(
                el().size(8.0, 8.0)
                    
                    .radius(4.0)
                    .fill(dot_color)
                    .a11y_hidden(),
            );
        }
    }
    active_chip = active_chip.child(
        text(active.name.clone())
            .font(theme::text_xs(if is_custom {
                weight::MEDIUM
            } else {
                weight::NORMAL
            }))
            .color(if is_custom {
                t.sidebar_foreground
            } else {
                t.fg_tertiary
            })
            .max_w(108.0)
            .truncate(),
    );

    let trigger = row()
        .key("sidebar/spaces/row-trigger")
        .role("button")
        .label(format!("Spaces: {}", active.name))
        .w_full()
        .h(36.0)
        .min_w(0.0)
        .px(8.0)
        .gap(8.0)
        .items_center()
        .radius(radius::SM)
        .fill(bg)
        .hover_fill(t.sidebar_accent)
        .press_fill(t.bg_layer_3)
        .focusable(true)
        .press_on_return()
        .focus_ring(2.0, 0.0, t.sidebar_ring)
        .cursor(Cursor::Pointer)
        .unselectable()
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.sidebar.spaces.popover_open = !s.sidebar.spaces.popover_open;
        })
        .on_secondary_press(|s: &mut State, _pt: PointerPress, _tx: &mut Tx| {
            open_switcher(s);
        })
        .on_key(|s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
            if ev.key == Key::Right && !s.sidebar.spaces.popover_open {
                s.sidebar.spaces.popover_open = true;
                true
            } else {
                false
            }
        })
        .child(
            el().size(16.0, 16.0)
                
                .center()
                .a11y_hidden()
                .child(icons::eye(16.0, t.fg_secondary)),
        )
        .child(
            text("Spaces")
                .font(theme::text_px(13.5, 18.0, weight::NORMAL))
                .color(t.sidebar_foreground)
                ,
        )
        .child(spacer())
        .child(active_chip)
        .child(
            el().size(14.0, 14.0)
                
                .center()
                .a11y_hidden()
                .child(icons::chevron_right(14.0, t.fg_tertiary.alpha(0.75))),
        );

    let content = spaces_popover_body(s, cx);
    popover_with(
        cx,
        "sidebar/spaces/row-popover",
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Right)
            .align(Align::Start)
            .side_offset(8.0)
            .width(Some(240.0))
            .padding(4.0)
            .wire_trigger_toggle(false)
            .a11y_label("Spaces")
            .on_close(|s: &mut State, _tx: &mut Tx| {
                s.sidebar.spaces.popover_open = false;
            }),
    )
}

/// Collapsed 56 pt rail Spaces icon button + popover (`Rail.tsx` + `Workspaces.tsx`).
///
/// Exact metrics: `36×36` (`rounded-[10px]`) button with `Eye` (`18px`) + `8px` active space
/// mineral colour dot pinned bottom-right with a `2px` `t.sidebar` cutout ring when a custom
/// Space is active (or Main has a colour). Clicking toggles `popover_open` (`Side::Right`).
pub fn workspace_rail(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let active = active_lens(s);
    let open = s.sidebar.spaces.popover_open && !s.sidebar.shell.open;
    let is_custom = active.id != MAIN_ID;
    let active_swatch = space_swatch_color(&active, t);

    let bg = if open {
        t.sidebar_accent
    } else {
        Color::TRANSPARENT
    };

    let mut btn = el()
        .key("sidebar/spaces/rail-trigger")
        .role("button")
        .label(format!("Spaces — {}", active.name))
        .size(36.0, 36.0)
        .center()
        .radius(radius::MD)
        .fill(bg)
        .hover_fill(t.sidebar_accent)
        .press_fill(t.bg_layer_3)
        .focusable(true)
        .press_on_return()
        .focus_ring(2.0, 0.0, t.sidebar_ring)
        .cursor(Cursor::Pointer)
        .unselectable()
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.sidebar.spaces.popover_open = !s.sidebar.spaces.popover_open;
        })
        .on_secondary_press(|s: &mut State, _pt: PointerPress, _tx: &mut Tx| {
            open_switcher(s);
        })
        .child(icons::eye(
            18.0,
            if open || is_custom {
                t.sidebar_foreground
            } else {
                t.fg_secondary
            },
        ));

    if is_custom || active_swatch.is_some() {
        let dot_color = active_swatch.unwrap_or(t.fg_accent);
        btn = btn.child(
            el().key("sidebar/spaces/rail-dot")
                .pin(None, None, Some(4.0), Some(4.0))
                .size(10.0, 10.0)
                .radius(5.0)
                .fill(dot_color)
                .border(2.0, t.sidebar)
                .a11y_hidden(),
        );
    }

    let trigger = if open {
        btn
    } else {
        tooltip_with(
            btn,
            format!("Spaces — {}", active.name),
            TooltipOptions::default()
                .side(Side::Right)
                .side_offset(8.0)
                .keys(["⌘", "`"]),
        )
    };

    let content = spaces_popover_body(s, cx);
    popover_with(
        cx,
        "sidebar/spaces/rail-popover",
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Right)
            .align(Align::Start)
            .side_offset(8.0)
            .width(Some(240.0))
            .padding(4.0)
            .wire_trigger_toggle(false)
            .a11y_label("Spaces")
            .on_close(|s: &mut State, _tx: &mut Tx| {
                s.sidebar.spaces.popover_open = false;
            }),
    )
}

// ---------------------------------------------------------------------------
// Shared `SpacesPopoverBody` (used by both `workspace_row` and `workspace_rail`)
// ---------------------------------------------------------------------------

fn spaces_popover_body(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let active = active_lens(s);
    let active_list = active_lenses(s);
    let archived_list = archived_lenses(s);
    let busy = s.sidebar.spaces.lifecycle_busy;

    // Header row: "SPACES" + manage button
    let header = row()
        .key("sidebar/spaces/pop-header")
        .w_full()
        .px(8.0)
        .py(4.0)
        .items_center()
        .justify_between()
        .child(
            text("SPACES")
                .font(
                    TextStyle::new(10.5, weight::SEMIBOLD)
                        .lh(14.0)
                        .family(font::SANS)
                        .tracking(0.6),
                )
                .color(t.fg_tertiary),
        )
        .child(tooltip_with(
            el().key("sidebar/spaces/pop-manage-icon")
                .role("button")
                .label("Manage spaces")
                .size(22.0, 22.0)
                .center()
                .radius(6.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(t.accent)
                .press_fill(t.bg_layer_3)
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    open_switcher(s);
                })
                .child(icons::sliders_horizontal(12.0, t.fg_tertiary)),
            "Manage spaces",
            TooltipOptions::default()
                .side(Side::Top)
                .keys(["⌘", "`"]),
        ));

    // Active spaces list
    let mut list_col = col()
        .key("sidebar/spaces/pop-active-list")
        .w_full()
        .min_h(0.0)
        .max_h(288.0)
        .gap(1.0)
        .scroll(ScrollSpec::default());

    for (idx, lens) in active_list.iter().enumerate() {
        list_col = list_col.child(popover_space_row(s, cx, lens, idx, lens.id == active.id));
    }

    let mut body = col()
        .key("sidebar/spaces/pop-body")
        .w_full()
        .min_h(0.0)
        .gap(2.0)
        .child(header)
        .child(list_col);

    // Optional collapsible Archived section
    if !archived_list.is_empty() {
        let show_arch = s.sidebar.spaces.show_archived;
        let arch_toggle = row()
            .key("sidebar/spaces/pop-archived-toggle")
            .role("button")
            .label(format!("Archived ({})", archived_list.len()))
            .expanded(show_arch)
            .w_full()
            .h(26.0)
            .px(8.0)
            .gap(6.0)
            .items_center()
            .radius(6.0)
            .fill(Color::TRANSPARENT)
            .hover_fill(t.accent)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .unselectable()
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.sidebar.spaces.show_archived = !s.sidebar.spaces.show_archived;
            })
            .child(if show_arch {
                icons::chevron_down(12.0, t.fg_tertiary)
            } else {
                icons::chevron_right(12.0, t.fg_tertiary)
            })
            .child(
                text(format!("Archived ({})", archived_list.len()))
                    .font(theme::text_xs(weight::MEDIUM))
                    .color(t.fg_tertiary),
            );

        body = body
            .child(popover_divider(t))
            .child(arch_toggle);

        if show_arch {
            let mut arch_col = col()
                .key("sidebar/spaces/pop-archived-list")
                .w_full()
                .min_h(0.0)
                .max_h(140.0)
                .gap(1.0)
                .scroll(ScrollSpec::default());

            for lens in &archived_list {
                let is_curr = lens.id == active.id;
                let lens_id_switch = lens.id.clone();
                let lens_id_restore = lens.id.clone();
                let lens_id_delete = lens.id.clone();

                let restore_btn = tooltip_with(
                    el().key(format!("sidebar/spaces/pop-restore/{}", lens.id))
                        .role("button")
                        .label(format!("Restore {}", lens.name))
                        .size(22.0, 22.0)
                        
                        .center()
                        .radius(5.0)
                        .fill(Color::TRANSPARENT)
                        .hover_fill(t.bg_layer_2)
                        .focusable(!busy)
                        .press_on_return()
                        .disabled(busy)
                        .cursor(if busy {
                            Cursor::Default
                        } else {
                            Cursor::Pointer
                        })
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            restore_space_rpc(s, lens_id_restore.clone(), true);
                        })
                        .child(icons::rotate_ccw(12.0, t.fg_secondary)),
                    "Restore space",
                    TooltipOptions::default().side(Side::Top),
                );

                let delete_btn = tooltip_with(
                    el().key(format!("sidebar/spaces/pop-delete/{}", lens.id))
                        .role("button")
                        .label(format!("Delete {}", lens.name))
                        .size(22.0, 22.0)
                        
                        .center()
                        .radius(5.0)
                        .fill(Color::TRANSPARENT)
                        .hover_fill(t.danger_bg)
                        .focusable(!busy)
                        .press_on_return()
                        .disabled(busy)
                        .cursor(if busy {
                            Cursor::Default
                        } else {
                            Cursor::Pointer
                        })
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            open_delete_confirm(s, &lens_id_delete);
                        })
                        .child(icons::trash_2(12.0, t.destructive)),
                    "Delete space",
                    TooltipOptions::default().side(Side::Top),
                );

                let arch_row = row()
                    .key(format!("sidebar/spaces/pop-arch/{}", lens.id))
                    .w_full()
                    .h(30.0)
                    .min_w(0.0)
                    .px(6.0)
                    .gap(6.0)
                    .items_center()
                    .radius(6.0)
                    .fill(if is_curr {
                        t.accent.alpha(0.6)
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover_fill(t.accent)
                    .hover_group()
                    .child(
                        row()
                            .key(format!("sidebar/spaces/pop-arch-btn/{}", lens.id))
                            .role("button")
                            .label(format!("View archived space {}", lens.name))
                            .grow(1.0)
                            .min_w(0.0)
                            .h_full()
                            .gap(6.0)
                            .items_center()
                            .focusable(true)
                            .press_on_return()
                            .cursor(Cursor::Pointer)
                            .dim(0.72)
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                switch_space(s, &lens_id_switch, tx);
                            })
                            .child(space_marker(lens, t, 14.0))
                            .child(
                                text(lens.name.clone())
                                    .font(theme::text_px(13.0, 18.0, weight::NORMAL))
                                    .color(t.fg_secondary)
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .truncate(),
                            ),
                    )
                    .child(
                        row()
                            .items_center()
                            .gap(2.0)
                            .group_opacity(0.0, 1.0)
                            .child(restore_btn)
                            .child(delete_btn),
                    );

                arch_col = arch_col.child(arch_row);
            }

            body = body.child(arch_col);
        }
    }

    // Divider + Footer actions
    body = body.child(popover_divider(t));

    if active.id != MAIN_ID {
        let edit_id = active.id.clone();
        body = body.child(
            popover_action_row(
                t,
                "sidebar/spaces/pop-edit-active",
                icons::pencil(14.0, t.fg_secondary),
                format!("Edit {}…", active.name),
                None,
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                open_edit_space_editor(s, &edit_id);
            }),
        );
    }

    body = body
        .child(
            popover_action_row(
                t,
                "sidebar/spaces/pop-new-space",
                icons::plus(14.0, t.fg_secondary),
                "New space…".to_string(),
                None,
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                open_create_space_editor(s);
            }),
        )
        .child(
            popover_action_row(
                t,
                "sidebar/spaces/pop-manage-spaces",
                icons::sliders_horizontal(14.0, t.fg_secondary),
                "Manage spaces…".to_string(),
                Some("⌘`"),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                open_switcher(s);
            }),
        );

    body
}

fn popover_space_row(
    s: &State,
    _cx: &mut Cx<State>,
    lens: &Lens,
    active_index: usize,
    is_active: bool,
) -> El {
    let t = theme::tok(_cx);
    let is_main = lens.id == MAIN_ID;
    let project_count = lens_project_count(s, lens);
    let hint = shortcut_hint(active_index);

    let id_switch = lens.id.clone();
    let id_edit = lens.id.clone();
    let id_ctx = lens.id.clone();

    let mut main_btn = row()
        .key(format!("sidebar/spaces/pop-item-btn/{}", lens.id))
        .role("menuitemradio")
        .label(lens.name.clone())
        .checked(is_active)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .gap(8.0)
        .items_center()
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .unselectable()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            switch_space(s, &id_switch, tx);
        })
        .on_secondary_press(move |s: &mut State, _pt: PointerPress, _tx: &mut Tx| {
            if id_ctx == MAIN_ID {
                open_switcher(s);
            } else {
                open_edit_space_editor(s, &id_ctx);
            }
        })
        .child(space_marker(lens, t, 16.0))
        .child(
            text(lens.name.clone())
                .font(theme::text_px(
                    13.0,
                    18.0,
                    if is_active {
                        weight::MEDIUM
                    } else {
                        weight::NORMAL
                    },
                ))
                .color(t.popover_foreground)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );

    if project_count > 0 {
        main_btn = main_btn.child(
            text(format!("{project_count}"))
                .font(theme::text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
                ,
        );
    }

    if let Some(kbd) = hint {
        main_btn = main_btn.child(
            text(kbd)
                .font(TextStyle::new(10.5, weight::NORMAL).lh(14.0).family(font::MONO))
                .color(t.fg_tertiary.alpha(0.7))
                ,
        );
    }

    let mut item = row()
        .key(format!("sidebar/spaces/pop-item/{}", lens.id))
        .w_full()
        .h(32.0)
        .min_w(0.0)
        .px(8.0)
        .gap(4.0)
        .items_center()
        .radius(6.0)
        .fill(if is_active {
            t.accent.alpha(0.65)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.accent)
        .press_fill(t.bg_layer_3)
        .hover_group()
        .child(main_btn);

    if !is_main {
        let edit_btn = tooltip_with(
            el().key(format!("sidebar/spaces/pop-item-edit/{}", lens.id))
                .role("button")
                .label(format!("Edit {}", lens.name))
                .size(22.0, 22.0)
                
                .center()
                .radius(5.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(t.bg_layer_2)
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .group_opacity(0.0, 1.0)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    open_edit_space_editor(s, &id_edit);
                })
                .child(icons::pencil(12.0, t.fg_secondary)),
            "Edit space",
            TooltipOptions::default().side(Side::Top),
        );
        item = item.child(edit_btn);
    }

    if is_active {
        item = item.child(
            el().size(14.0, 14.0)
                
                .center()
                .a11y_hidden()
                .child(icons::check(14.0, t.fg_accent)),
        );
    } else if is_main {
        // Reserve check slot width so names align cleanly across rows.
        item = item.child(el().size(14.0, 14.0).a11y_hidden());
    }

    item
}

fn popover_action_row(
    t: &Tok,
    key: &'static str,
    icon: El,
    label: String,
    shortcut: Option<&'static str>,
) -> El {
    let mut r = row()
        .key(key)
        .role("menuitem")
        .label(label.clone())
        .w_full()
        .h(30.0)
        .min_w(0.0)
        .px(8.0)
        .gap(8.0)
        .items_center()
        .radius(6.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.accent)
        .press_fill(t.bg_layer_3)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .unselectable()
        .child(
            el().size(14.0, 14.0)
                
                .center()
                .a11y_hidden()
                .child(icon),
        )
        .child(
            text(label)
                .font(theme::text_px(13.0, 18.0, weight::NORMAL))
                .color(t.popover_foreground)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );

    if let Some(kbd) = shortcut {
        r = r.child(
            text(kbd)
                .font(TextStyle::new(10.5, weight::NORMAL).lh(14.0).family(font::MONO))
                .color(t.fg_tertiary.alpha(0.75))
                ,
        );
    }
    r
}

fn popover_divider(t: &Tok) -> El {
    el().w_full()
        .h(1.0)
        .my(2.0)
        .fill(t.border_subtle)
        .a11y_hidden()
}
