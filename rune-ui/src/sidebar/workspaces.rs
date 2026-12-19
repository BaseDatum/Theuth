//! Spaces (Workspaces) lens selector row, collapsed rail trigger, popover body, and Space CRUD RPCs.
//!
//! Ports `components/sidebar/Workspaces.tsx` and `lib/lens.ts`.
//! Reads and mutates `s.pickers.lenses` / `s.pickers.active_lens_id` as the single source of truth.
//! Owned by the `sidebar-spaces` lane.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, PointerPress, ScrollSpec, Side, TextStyle, Tx,
    col, el, row, spacer, text,
};

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::new_chat::pickers::project_style::render_project_glyph;
use crate::new_chat::pickers::{
    Lens, MAIN_ID, ProjectColorKey, archived_project_names, bg_color_for, resolve_color_key,
    to_ordered_lenses,
};
use crate::sidebar::chrome::is_glass;
use crate::theme::{self, Tok, font, radius, tok, weight};
use crate::ui::popover::{PopoverProps, popover_with};
use crate::ui::tooltip::{TooltipOptions, tooltip_with};
use crate::wire::Event;
use crate::wire::methods::{
    ArchiveEnvironment, GetWorkspaceEnvironments, ListEnvironments, ProjectUpdate,
    SetWorkspaceEnvironments, WorkspaceArchive, WorkspaceCreate, WorkspaceDelete, WorkspaceFocus,
    WorkspaceRestore, WorkspaceSetProjects, WorkspaceUpdate, WorkspacesList,
};
use crate::wire::types::{EnvStatus, StreamControl, Workspace, WorkspaceEnvEntry};

/// Environment attached exclusively to a Space being archived (`ArchiveSpaceDialog.tsx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SoleEnvOffer {
    pub name: String,
    pub title: String,
    pub active_sessions: usize,
}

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
    pub(crate) hover_trigger: bool,
    pub(crate) hover_content: bool,
    pub(crate) hover_opened: bool,
    pub(crate) close_at_ms: Option<u64>,
    pub(crate) switcher_query: rune::TextEdit,
    pub(crate) switcher_highlight: usize,
    pub(crate) renaming_id: Option<String>,
    pub(crate) rename_edit: rune::TextEdit,
    /// Right-click context menu inside `WorkspaceSwitcherDialog`: `(space_id, anchor_rect)`.
    pub(crate) context_menu: Option<(String, [f32; 4])>,
    pub(crate) editor_project_filter: rune::TextEdit,
    /// Cached workspace environments keyed by space id (synced via `WorkspacesList` + RPCs).
    pub(crate) envs_by_space: BTreeMap<String, Vec<WorkspaceEnvEntry>>,
    pub(crate) editor_envs: Vec<WorkspaceEnvEntry>,
    pub(crate) editor_envs_loading: bool,
    pub(crate) editor_env_input: rune::TextEdit,
    /// `"on"` | `"available"` (empty defaults to `"on"`).
    pub(crate) editor_env_mode: String,
    pub(crate) editor_env_busy: bool,
    pub(crate) editor_env_error: Option<String>,
    pub(crate) archive_confirm_id: Option<String>,
    pub(crate) archive_sole_checked: BTreeSet<String>,
    pub(crate) archive_sole_envs: Vec<SoleEnvOffer>,
    pub(crate) archive_sole_envs_checked: BTreeSet<String>,
    pub(crate) archive_envs_loading: bool,
    pub(crate) archive_envs_epoch: u64,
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
    s.sidebar
        .spaces
        .envs_by_space
        .insert(ws.id.clone(), ws.environments.clone());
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

/// Close the Spaces popover and reset hover-dwell timers.
pub(crate) fn close_popover(s: &mut State) {
    s.sidebar.spaces.popover_open = false;
    s.sidebar.spaces.hover_trigger = false;
    s.sidebar.spaces.hover_content = false;
    s.sidebar.spaces.hover_opened = false;
    s.sidebar.spaces.close_at_ms = None;
}

/// Tick the 150 ms hover-dwell close grace timer for the Spaces popover (`CLOSE_DELAY_MS`).
pub(crate) fn poll(s: &mut State, now: u64) -> bool {
    if let Some(deadline) = s.sidebar.spaces.close_at_ms {
        if !s.sidebar.spaces.popover_open
            || s.sidebar.spaces.hover_trigger
            || s.sidebar.spaces.hover_content
        {
            s.sidebar.spaces.close_at_ms = None;
        } else if now >= deadline {
            s.sidebar.spaces.close_at_ms = None;
            s.sidebar.spaces.hover_opened = false;
            s.sidebar.spaces.popover_open = false;
            return true;
        }
    }
    false
}

/// Earliest millisecond delta until a pending Spaces hover-close grace timer fires,
/// or `None` when idle.
pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64> {
    if !s.sidebar.spaces.popover_open {
        return None;
    }
    s.sidebar
        .spaces
        .close_at_ms
        .map(|deadline| deadline.saturating_sub(now_ms).max(1))
}

/// Validate an environment slug (`^[a-z0-9][a-z0-9-]{0,47}$`, matching `SpaceEnvironmentsSection.tsx`).
pub(crate) fn is_valid_env_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 48 {
        return false;
    }
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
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
    close_popover(s);
    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_SPACES_HOVER);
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

            // Cache per-space default environments returned by the server.
            s.sidebar.spaces.envs_by_space.clear();
            for row in &rows {
                s.sidebar
                    .spaces
                    .envs_by_space
                    .insert(row.id.clone(), row.environments.clone());
            }

            // Preserve any local-only Main colour override if the server didn't send one.
            let prev_main_color = s
                .pickers
                .lenses
                .iter()
                .find(|l| l.id == MAIN_ID)
                .and_then(|l| l.color.clone());
            let mut next_lenses = to_ordered_lenses(&rows);
            if let Some(main_lens) = next_lenses.iter_mut().find(|l| l.id == MAIN_ID) {
                if main_lens.color.is_none() {
                    main_lens.color = prev_main_color;
                }
            }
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
    close_popover(s);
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
    close_popover(s);
    s.sidebar.spaces.switcher_open = false;
    s.sidebar.spaces.context_menu = None;
    s.sidebar.spaces.editor_id = None;
    s.sidebar.spaces.editor_name.replace_text(&suggested);
    s.sidebar.spaces.editor_color = None;
    s.sidebar.spaces.editor_icon = None;
    s.sidebar.spaces.editor_projects.clear();
    s.sidebar.spaces.editor_project_filter.clear();
    s.sidebar.spaces.editor_envs.clear();
    s.sidebar.spaces.editor_envs_loading = false;
    s.sidebar.spaces.editor_env_input.clear();
    s.sidebar.spaces.editor_env_mode = "on".to_string();
    s.sidebar.spaces.editor_env_busy = false;
    s.sidebar.spaces.editor_env_error = None;
    s.sidebar.spaces.editor_busy = false;
    s.sidebar.spaces.editor_error = None;
    s.sidebar.spaces.editor_open = true;
}

/// Open `SpaceEditorDialog` in Edit mode (`editor_id == Some(space_id)`) and fetch attached
/// default environments via `GetWorkspaceEnvironments`.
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
    let initial_envs = s
        .sidebar
        .spaces
        .envs_by_space
        .get(&lens.id)
        .cloned()
        .unwrap_or_default();
    close_popover(s);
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
    s.sidebar.spaces.editor_envs = initial_envs;
    s.sidebar.spaces.editor_envs_loading = true;
    s.sidebar.spaces.editor_env_input.clear();
    s.sidebar.spaces.editor_env_mode = "on".to_string();
    s.sidebar.spaces.editor_env_busy = false;
    s.sidebar.spaces.editor_env_error = None;
    s.sidebar.spaces.editor_busy = false;
    s.sidebar.spaces.editor_error = None;
    s.sidebar.spaces.editor_open = true;

    let fetch_id = lens.id.clone();
    let cb_id = lens.id;
    s.rpc
        .call::<GetWorkspaceEnvironments>((fetch_id,), move |s, res, _tx| {
            if s.sidebar.spaces.editor_id.as_deref() == Some(cb_id.as_str()) {
                s.sidebar.spaces.editor_envs_loading = false;
            }
            if let Ok(env_res) = res {
                s.sidebar
                    .spaces
                    .envs_by_space
                    .insert(cb_id.clone(), env_res.environments.clone());
                if s.sidebar.spaces.editor_id.as_deref() == Some(cb_id.as_str()) {
                    s.sidebar.spaces.editor_envs = env_res.environments;
                }
            }
        });
}

/// Toggle a project inside `SpaceEditorDialog`.
///
/// Matches `SpaceEditorDialog.tsx` + `NewSpaceDialog.tsx`:
/// - In Create mode (`editor_id == None`): updates the local pending selection.
/// - In Edit mode (`editor_id == Some(id)`): fires `WorkspaceSetProjects` immediately with
///   optimistic update and rollback on error.
pub(crate) fn toggle_editor_project(s: &mut State, project: String) {
    let next_checked = !s.sidebar.spaces.editor_projects.contains(&project);
    if next_checked {
        s.sidebar.spaces.editor_projects.insert(project.clone());
    } else {
        s.sidebar.spaces.editor_projects.remove(&project);
    }

    let Some(space_id) = s.sidebar.spaces.editor_id.clone() else {
        return;
    };

    // Optimistically reflect membership in `s.pickers.lenses` immediately.
    if let Some(lens) = s.pickers.lenses.iter_mut().find(|l| l.id == space_id) {
        let list = lens.projects.get_or_insert_with(Vec::new);
        if next_checked {
            if !list.iter().any(|p| p == &project) {
                list.push(project.clone());
                list.sort();
            }
        } else {
            list.retain(|p| p != &project);
        }
        crate::sidebar::store::rebuild_rows(s);
    }

    let add = if next_checked {
        Some(vec![project.clone()])
    } else {
        None
    };
    let remove = if next_checked {
        None
    } else {
        Some(vec![project.clone()])
    };
    let cb_space_id = space_id.clone();
    let cb_project = project;
    s.rpc
        .call::<WorkspaceSetProjects>((space_id, add, remove), move |s, res, _tx| match res {
            Ok(ws) => {
                upsert_workspace_in_lenses(s, &ws);
                if s.sidebar.spaces.editor_id.as_deref() == Some(cb_space_id.as_str()) {
                    s.sidebar.spaces.editor_projects = ws.projects.into_iter().collect();
                }
                crate::sidebar::store::rebuild_rows(s);
                refresh_workspaces(s, true);
            }
            Err(err) => {
                // Roll back optimistic toggle on failure.
                if s.sidebar.spaces.editor_id.as_deref() == Some(cb_space_id.as_str()) {
                    if next_checked {
                        s.sidebar.spaces.editor_projects.remove(&cb_project);
                    } else {
                        s.sidebar.spaces.editor_projects.insert(cb_project.clone());
                    }
                    s.sidebar.spaces.editor_error = Some(err.to_string());
                }
                if let Some(lens) = s.pickers.lenses.iter_mut().find(|l| l.id == cb_space_id) {
                    let list = lens.projects.get_or_insert_with(Vec::new);
                    if next_checked {
                        list.retain(|p| p != &cb_project);
                    } else if !list.iter().any(|p| p == &cb_project) {
                        list.push(cb_project);
                        list.sort();
                    }
                    crate::sidebar::store::rebuild_rows(s);
                }
            }
        });
}

/// Apply `SetWorkspaceEnvironments` for the space currently open in `SpaceEditorDialog`.
pub(crate) fn apply_editor_env(
    s: &mut State,
    space_id: String,
    env: String,
    on: bool,
    mode: Option<String>,
) {
    if s.sidebar.spaces.editor_env_busy {
        return;
    }
    s.sidebar.spaces.editor_env_busy = true;
    s.sidebar.spaces.editor_env_error = None;

    let cb_space_id = space_id.clone();
    s.rpc.call::<SetWorkspaceEnvironments>(
        (space_id, env, on, mode),
        move |s, res, _tx| {
            s.sidebar.spaces.editor_env_busy = false;
            match res {
                Ok(env_res) => {
                    s.sidebar
                        .spaces
                        .envs_by_space
                        .insert(cb_space_id.clone(), env_res.environments.clone());
                    if s.sidebar.spaces.editor_id.as_deref() == Some(cb_space_id.as_str()) {
                        s.sidebar.spaces.editor_envs = env_res.environments;
                    }
                    refresh_workspaces(s, true);
                }
                Err(err) => {
                    s.sidebar.spaces.editor_env_error = Some(err.to_string());
                }
            }
        },
    );
}

/// Validate `editor_env_input` and attach the environment with `editor_env_mode`.
pub(crate) fn add_editor_env(s: &mut State) {
    let Some(space_id) = s.sidebar.spaces.editor_id.clone() else {
        return;
    };
    let clean = s.sidebar.spaces.editor_env_input.text.trim().to_ascii_lowercase();
    if clean.is_empty() {
        return;
    }
    if !is_valid_env_name(&clean) {
        s.sidebar.spaces.editor_env_error = Some(
            "Environment names use lowercase letters, digits, and hyphens (1–48 chars)."
                .to_string(),
        );
        return;
    }
    let mode = if s.sidebar.spaces.editor_env_mode == "available" {
        "available".to_string()
    } else {
        "on".to_string()
    };
    s.sidebar.spaces.editor_env_input.clear();
    apply_editor_env(s, space_id, clean, true, Some(mode));
}

/// Close `SpaceEditorDialog` (no-op while a save request is in flight).
pub(crate) fn close_space_editor(s: &mut State) {
    if s.sidebar.spaces.editor_busy {
        return;
    }
    s.sidebar.spaces.editor_open = false;
    s.sidebar.spaces.editor_error = None;
    s.sidebar.spaces.editor_env_error = None;
}

/// Submit `SpaceEditorDialog` (`WorkspaceCreate` or `WorkspaceUpdate` + any remaining project diff).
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
/// Supports local colour assignment on `MAIN_ID` (matching `WorkspaceSwitcher.tsx:610`).
pub(crate) fn update_space_inline(
    s: &mut State,
    id: String,
    name: Option<String>,
    color: Option<String>,
) {
    if id == MAIN_ID {
        if let Some(c) = color {
            let next_color = if c.trim().is_empty() { None } else { Some(c) };
            if let Some(main) = s.pickers.lenses.iter_mut().find(|l| l.id == MAIN_ID) {
                main.color = next_color;
            }
            s.sidebar.spaces.context_menu = None;
        }
        return;
    }
    if s.sidebar.spaces.lifecycle_busy {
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

/// Open `ArchiveSpaceDialog` pre-checking every project exclusive to `space_id` and fetching
/// non-archived environments exclusive to `space_id` (default unchecked, per `ArchiveSpaceDialog.tsx`).
pub(crate) fn open_archive_confirm(s: &mut State, space_id: &str) {
    if space_id == MAIN_ID {
        return;
    }
    let sole: BTreeSet<String> = sole_projects_of_space(s, space_id).into_iter().collect();
    close_popover(s);
    s.sidebar.spaces.context_menu = None;
    s.sidebar.spaces.lifecycle_error = None;
    s.sidebar.spaces.archive_sole_checked = sole;
    s.sidebar.spaces.archive_sole_envs.clear();
    s.sidebar.spaces.archive_sole_envs_checked.clear();
    s.sidebar.spaces.archive_envs_loading = true;
    s.sidebar.spaces.archive_envs_epoch = s.sidebar.spaces.archive_envs_epoch.wrapping_add(1);
    let epoch = s.sidebar.spaces.archive_envs_epoch;
    let target_id = space_id.to_string();
    s.sidebar.spaces.archive_confirm_id = Some(target_id.clone());

    s.rpc.call::<ListEnvironments>((), move |s, env_res, _tx| {
        if s.sidebar.spaces.archive_envs_epoch != epoch
            || s.sidebar.spaces.archive_confirm_id.as_deref() != Some(target_id.as_str())
        {
            return;
        }
        let Ok(all_envs) = env_res else {
            s.sidebar.spaces.archive_envs_loading = false;
            return;
        };
        let target_for_cb = target_id.clone();
        s.rpc
            .call::<GetWorkspaceEnvironments>((target_id,), move |s, ws_res, _tx| {
                if s.sidebar.spaces.archive_envs_epoch != epoch
                    || s.sidebar.spaces.archive_confirm_id.as_deref()
                        != Some(target_for_cb.as_str())
                {
                    return;
                }
                s.sidebar.spaces.archive_envs_loading = false;
                let Ok(target_ws) = ws_res else {
                    return;
                };
                s.sidebar
                    .spaces
                    .envs_by_space
                    .insert(target_for_cb.clone(), target_ws.environments.clone());

                let mut shared: BTreeSet<String> = BTreeSet::new();
                for lens in &s.pickers.lenses {
                    if lens.id == MAIN_ID || lens.id == target_for_cb || lens.archived {
                        continue;
                    }
                    if let Some(entries) = s.sidebar.spaces.envs_by_space.get(&lens.id) {
                        for entry in entries {
                            shared.insert(entry.env.clone());
                        }
                    }
                }

                let mut offers = Vec::new();
                let mut seen = BTreeSet::new();
                for entry in &target_ws.environments {
                    if !seen.insert(entry.env.clone()) || shared.contains(&entry.env) {
                        continue;
                    }
                    let Some(meta) = all_envs.iter().find(|e| e.name == entry.env) else {
                        continue;
                    };
                    if meta.archived || meta.status == EnvStatus::Archived {
                        continue;
                    }
                    offers.push(SoleEnvOffer {
                        name: entry.env.clone(),
                        title: if meta.title.trim().is_empty() {
                            entry.env.clone()
                        } else {
                            meta.title.clone()
                        },
                        active_sessions: meta.active_sessions.len(),
                    });
                }
                s.sidebar.spaces.archive_sole_envs = offers;
                s.sidebar.spaces.archive_sole_envs_checked.clear();
            });
    });
}

/// Execute `WorkspaceArchive` (plus `ProjectUpdate` status `"archived"` for checked sole projects
/// and `ArchiveEnvironment` for checked sole environments).
pub(crate) fn confirm_archive_space(s: &mut State) {
    if s.sidebar.spaces.lifecycle_busy {
        return;
    }
    let Some(id) = s.sidebar.spaces.archive_confirm_id.clone() else {
        return;
    };
    let checked_sole: BTreeSet<String> = s.sidebar.spaces.archive_sole_checked.clone();
    let checked_envs: Vec<String> = s
        .sidebar
        .spaces
        .archive_sole_envs
        .iter()
        .filter(|e| s.sidebar.spaces.archive_sole_envs_checked.contains(&e.name))
        .map(|e| e.name.clone())
        .collect();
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
                // Archive every sole environment that the user opted into archiving.
                for env_name in &checked_envs {
                    s.rpc
                        .call::<ArchiveEnvironment>((env_name.clone(),), |_s, _res, _tx| {});
                }
                if let Some(lens) = s.pickers.lenses.iter_mut().find(|l| l.id == id_for_cb) {
                    lens.archived = true;
                }
                s.sidebar.spaces.archive_confirm_id = None;
                s.sidebar.spaces.archive_sole_checked.clear();
                s.sidebar.spaces.archive_sole_envs.clear();
                s.sidebar.spaces.archive_sole_envs_checked.clear();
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
    close_popover(s);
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
                s.sidebar.spaces.envs_by_space.remove(&id_for_cb);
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

/// Render the Space's leading marker for the centered switcher dialog (`WorkspaceSwitcher.tsx`):
/// allow-listed glyph when `lens.icon` is set, mineral dot when `lens.color` is set, or a subtle
/// neutral dot/ring otherwise.
pub(crate) fn space_marker(lens: &Lens, t: &Tok, size: f32) -> El {
    let swatch = space_swatch_color(lens, t);
    if let Some(icon_name) = lens.icon.as_deref().filter(|n| !n.trim().is_empty()) {
        let icon_color = swatch.unwrap_or(t.fg_secondary);
        return el()
            .size(size, size)
            .center()
            .a11y_hidden()
            .child(render_project_glyph(
                Some(icon_name),
                (size - 2.0).max(12.0),
                icon_color,
            ));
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

/// Optional leading marker for a row inside `SpacesPopoverBody` (`Workspaces.tsx:344-349`):
/// renders an icon when `lens.icon` is set, a `size-2` (`8×8`) mineral dot when `lens.color` is
/// set, and `None` otherwise (no hollow ring on uncoloured Main).
fn popover_space_marker(lens: &Lens, t: &Tok) -> Option<El> {
    let swatch = space_swatch_color(lens, t);
    if let Some(icon_name) = lens.icon.as_deref().filter(|n| !n.trim().is_empty()) {
        let icon_color = swatch.unwrap_or(t.fg_secondary);
        return Some(
            el().size(14.0, 14.0)
                .center()
                .a11y_hidden()
                .child(render_project_glyph(Some(icon_name), 13.0, icon_color)),
        );
    }
    swatch.map(|fill| {
        el().size(8.0, 8.0)
            .radius(4.0)
            .fill(fill)
            .a11y_hidden()
    })
}

/// Shared hover-enter / hover-leave handler for both the expanded `WorkspaceRow` and collapsed
/// `WorkspaceRail` triggers (`useSpacesTrigger` in `Workspaces.tsx`).
///
/// Both triggers attach `.hover_delays(120 ms, 150 ms)`, so `inside == true` has already dwelled
/// 120 ms and `inside == false` has already stayed outside 150 ms.
fn on_trigger_hover(s: &mut State, inside: bool, tx: &mut Tx) {
    let prev_open = s.sidebar.spaces.popover_open;
    let prev_rail = s.sidebar.rail.open_popover.is_some();
    let prev_lib = s.sidebar.library.open;

    s.sidebar.spaces.hover_trigger = inside;
    if inside {
        s.sidebar.spaces.close_at_ms = None;
        tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_SPACES_HOVER);
        // Close competing rail/library popovers cleanly when hovering Spaces.
        crate::sidebar::rail::close_popover(s);
        tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
        s.sidebar.library.close_reset();
        tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);
        if !s.sidebar.spaces.popover_open {
            s.sidebar.spaces.popover_open = true;
            s.sidebar.spaces.hover_opened = true;
        }
    } else if s.sidebar.spaces.popover_open
        && s.sidebar.spaces.hover_opened
        && !s.sidebar.spaces.hover_content
    {
        close_popover(s);
        tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_SPACES_HOVER);
    }

    if s.sidebar.spaces.popover_open == prev_open
        && s.sidebar.rail.open_popover.is_some() == prev_rail
        && s.sidebar.library.open == prev_lib
    {
        tx.live_only();
    }
}

/// Shared press handler for Spaces triggers:
/// - If closed, opens the popover and pins it (`hover_opened = false`).
/// - If already opened by hover, pins it open instead of flickering shut on click.
/// - If already pinned open, toggles it closed.
fn on_trigger_press(s: &mut State, tx: &mut Tx) {
    let prev_open = s.sidebar.spaces.popover_open;
    let prev_rail = s.sidebar.rail.open_popover.is_some();
    let prev_lib = s.sidebar.library.open;

    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_SPACES_HOVER);
    if s.sidebar.spaces.popover_open && !s.sidebar.spaces.hover_opened {
        close_popover(s);
    } else {
        crate::sidebar::rail::close_popover(s);
        tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
        s.sidebar.library.close_reset();
        tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);
        s.sidebar.spaces.popover_open = true;
        s.sidebar.spaces.hover_opened = false;
        s.sidebar.spaces.close_at_ms = None;
    }

    if s.sidebar.spaces.popover_open == prev_open
        && s.sidebar.rail.open_popover.is_some() == prev_rail
        && s.sidebar.library.open == prev_lib
    {
        tx.live_only();
    }
}

/// Expanded sidebar Spaces row + `SpacesPopoverBody` popover (`WorkspaceRow` in `Workspaces.tsx`).
///
/// Exact React metrics:
/// `h-9` (36 px), `rounded-[10px]` (`8px` liquid-glass), `px-2.5` (10 px), `Eye` (`16px`),
/// `"Spaces"` (`text-sm`), right-aligned active space pill (`max-w-[5.5rem]` = `88px`, `gap-1`,
/// optional `size-1.5` = `6px` colour dot when coloured + truncated name in `text-xs text-fg-tertiary`).
/// Hover opens the popover after 120 ms dwell with a 150 ms cross-over close delay; right-click opens
/// `WorkspaceSwitcherDialog`; `ArrowRight` opens the popover.
pub fn workspace_row(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let glass = is_glass(cx);
    let active = active_lens(s);
    let open = s.sidebar.spaces.popover_open && s.sidebar.shell.open;
    let active_swatch = space_swatch_color(&active, t);
    let pill_bg = if glass { t.lg_pill } else { t.sidebar_accent };
    let row_radius = if glass { 8.0 } else { 10.0 };

    let mut active_pill = row()
        .items_center()
        .gap(4.0)
        .max_w(88.0)
        .min_w(0.0)
        .shrink();
    if let Some(dot_color) = active_swatch {
        active_pill = active_pill.child(
            el().size(6.0, 6.0)
                .radius(3.0)
                .fill(dot_color)
                .a11y_hidden(),
        );
    }
    active_pill = active_pill.child(
        text(active.name.clone())
            .font(theme::text_xs(weight::NORMAL))
            .color(t.fg_tertiary)
            .min_w(0.0)
            .shrink()
            .truncate(),
    );

    let icon_col = if open {
        t.sidebar_accent_foreground
    } else {
        t.fg_secondary
    };

    let trigger = row()
        .key("sidebar/spaces/row-trigger")
        .role("button")
        .label("Spaces")
        .w_full()
        .h(36.0)
        .min_w(0.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(row_radius)
        .fill(if open { pill_bg } else { Color::TRANSPARENT })
        .hover_fill(pill_bg)
        .press_fill(pill_bg)
        .focusable(true)
        .press_on_return()
        .focus_ring(2.0, 0.0, t.sidebar_ring)
        .cursor(Cursor::Pointer)
        .unselectable()
        .hover_delays(Duration::from_millis(120), Duration::from_millis(150))
        .on_hover_change(|s: &mut State, inside: bool, tx: &mut Tx| {
            on_trigger_hover(s, inside, tx);
        })
        .on_press(|s: &mut State, tx: &mut Tx| {
            on_trigger_press(s, tx);
        })
        .on_secondary_press(|s: &mut State, _pt: PointerPress, tx: &mut Tx| {
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_SPACES_HOVER);
            open_switcher(s);
        })
        .on_key(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Right && !s.sidebar.spaces.popover_open {
                crate::sidebar::rail::close_popover(s);
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
                s.sidebar.library.close_reset();
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);
                s.sidebar.spaces.popover_open = true;
                s.sidebar.spaces.hover_opened = false;
                s.sidebar.spaces.close_at_ms = None;
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_SPACES_HOVER);
                true
            } else {
                false
            }
        })
        .child(
            el().size(16.0, 16.0)
                .center()
                .a11y_hidden()
                .child(icons::eye(16.0, icon_col)),
        )
        .child(
            text("Spaces")
                .font(theme::text_sm(weight::NORMAL))
                .color(if open {
                    t.sidebar_accent_foreground
                } else {
                    t.sidebar_foreground
                }),
        )
        .child(spacer())
        .child(active_pill);

    let content = if open {
        spaces_popover_body(s, cx)
    } else {
        el()
    };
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
            .radius(12.0)
            .wire_trigger_toggle(false)
            .a11y_label("Spaces")
            .on_close(|s: &mut State, tx: &mut Tx| {
                close_popover(s);
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_SPACES_HOVER);
            }),
    )
}

/// Collapsed 56 pt rail Spaces icon button + popover (`WorkspaceRail` in `Workspaces.tsx`).
///
/// Exact React metrics: `36×36` (`rounded-[10px]`, `8px` liquid-glass) button with `Eye` (`18px`)
/// + `8px` (`size-2`) mineral colour dot with `2px` `t.sidebar` ring pinned top-right of the icon
/// ONLY when `active.color` is set. Hover opens the popover after 120 ms dwell with a 150 ms
/// cross-over close delay; right-click opens `WorkspaceSwitcherDialog`; `ArrowRight` opens the popover.
pub fn workspace_rail(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let glass = is_glass(cx);
    let active = active_lens(s);
    let open = s.sidebar.spaces.popover_open && !s.sidebar.shell.open;
    let active_swatch = space_swatch_color(&active, t);
    let pill_bg = if glass { t.lg_pill } else { t.sidebar_accent };
    let btn_radius = if glass { 8.0 } else { 10.0 };

    let mut btn = el()
        .key("sidebar/spaces/rail-trigger")
        .role("button")
        .label("Spaces")
        .size(36.0, 36.0)
        .center()
        .radius(btn_radius)
        .fill(if open { pill_bg } else { Color::TRANSPARENT })
        .hover_fill(pill_bg)
        .press_fill(pill_bg)
        .focusable(true)
        .press_on_return()
        .focus_ring(2.0, 0.0, t.sidebar_ring)
        .cursor(Cursor::Pointer)
        .unselectable()
        .hover_delays(Duration::from_millis(120), Duration::from_millis(150))
        .on_hover_change(|s: &mut State, inside: bool, tx: &mut Tx| {
            on_trigger_hover(s, inside, tx);
        })
        .on_press(|s: &mut State, tx: &mut Tx| {
            on_trigger_press(s, tx);
        })
        .on_secondary_press(|s: &mut State, _pt: PointerPress, tx: &mut Tx| {
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_SPACES_HOVER);
            open_switcher(s);
        })
        .on_key(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Right && !s.sidebar.spaces.popover_open {
                crate::sidebar::rail::close_popover(s);
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
                s.sidebar.library.close_reset();
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);
                s.sidebar.spaces.popover_open = true;
                s.sidebar.spaces.hover_opened = false;
                s.sidebar.spaces.close_at_ms = None;
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_SPACES_HOVER);
                true
            } else {
                false
            }
        })
        .child(icons::eye(
            18.0,
            if open {
                t.sidebar_accent_foreground
            } else {
                t.fg_secondary
            },
        ));

    if let Some(dot_color) = active_swatch {
        // Equivalent to `-top-1 -right-1 size-2 ring-2 ring-sidebar` around the centered 18px icon,
        // kept strictly inside the 36×36 button bounds (x=19..31, y=5..17).
        btn = btn.child(
            el().key("sidebar/spaces/rail-dot")
                .pin(None, Some(5.0), Some(5.0), None)
                .size(12.0, 12.0)
                .radius(6.0)
                .fill(dot_color)
                .border(2.0, t.sidebar)
                .inert()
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

    let content = if open {
        spaces_popover_body(s, cx)
    } else {
        el()
    };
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
            .radius(12.0)
            .wire_trigger_toggle(false)
            .a11y_label("Spaces")
            .on_close(|s: &mut State, tx: &mut Tx| {
                close_popover(s);
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_SPACES_HOVER);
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

    // Sentence-case header (`px-2 py-1 text-[11px] font-medium text-fg-tertiary`)
    let header = el()
        .key("sidebar/spaces/pop-header")
        .w_full()
        .px(8.0)
        .py(4.0)
        .child(
            text("Spaces")
                .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary),
        );

    // Scrollable active spaces list (`max-h-72` = 288px)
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
        .focus_group()
        .on_hover_change(|s: &mut State, inside: bool, tx: &mut Tx| {
            s.sidebar.spaces.hover_content = inside;
            if inside {
                s.sidebar.spaces.close_at_ms = None;
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_SPACES_HOVER);
            } else if s.sidebar.spaces.popover_open
                && s.sidebar.spaces.hover_opened
                && !s.sidebar.spaces.hover_trigger
            {
                s.sidebar.spaces.close_at_ms =
                    Some(now_ms().saturating_add(crate::sidebar::rail::CLOSE_DELAY_MS));
                tx.wake_after_key(
                    crate::bg::wake_keys::SIDEBAR_SPACES_HOVER,
                    Duration::from_millis(crate::sidebar::rail::CLOSE_DELAY_MS),
                );
            }
            tx.live_only();
        })
        .child(header)
        .child(list_col);

    // Always-visible Archived section whenever archived spaces exist (`Workspaces.tsx:376-402`)
    if !archived_list.is_empty() {
        let mut arch_col = col()
            .key("sidebar/spaces/pop-archived-list")
            .w_full()
            .min_h(0.0)
            .max_h(140.0)
            .gap(1.0)
            .scroll(ScrollSpec::default());

        for lens in &archived_list {
            let lens_id_switch = lens.id.clone();
            let lens_id_restore = lens.id.clone();

            let restore_btn = row()
                .key(format!("sidebar/spaces/pop-restore/{}", lens.id))
                .role("button")
                .label(format!("Restore {}", lens.name))
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(t.accent)
                .focusable(!busy)
                .press_on_return()
                .disabled(busy)
                .cursor(if busy {
                    Cursor::Default
                } else {
                    Cursor::Pointer
                })
                .unselectable()
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    restore_space_rpc(s, lens_id_restore.clone(), true);
                })
                .child(icons::rotate_ccw(12.0, t.fg_secondary))
                .child(
                    text("Restore")
                        .font(theme::text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_secondary),
                );

            let arch_row = row()
                .key(format!("sidebar/spaces/pop-arch/{}", lens.id))
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(4.0)
                .gap(4.0)
                .items_center()
                .child(
                    el().key(format!("sidebar/spaces/pop-arch-btn/{}", lens.id))
                        .role("button")
                        .label(format!("View archived space {}", lens.name))
                        .grow(1.0)
                        .min_w(0.0)
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            switch_space(s, &lens_id_switch, tx);
                        })
                        .child(
                            text(lens.name.clone())
                                .font(theme::text_xs(weight::NORMAL))
                                .color(t.fg_tertiary)
                                .truncate(),
                        ),
                )
                .child(restore_btn);

            arch_col = arch_col.child(arch_row);
        }

        body = body
            .child(popover_divider(t))
            .child(
                el().key("sidebar/spaces/pop-archived-heading")
                    .w_full()
                    .px(8.0)
                    .py(2.0)
                    .child(
                        text("Archived")
                            .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_tertiary),
                    ),
            )
            .child(arch_col);
    }

    // Divider + Footer actions (`Workspaces.tsx:403-419`)
    body = body.child(popover_divider(t));

    if active.id != MAIN_ID {
        let edit_id = active.id.clone();
        body = body.child(
            popover_action_row(
                t,
                "sidebar/spaces/pop-edit-active",
                icons::sliders_horizontal(16.0, t.fg_secondary),
                format!("Edit {}…", active.name),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                open_edit_space_editor(s, &edit_id);
            }),
        );
    }

    body = body.child(
        popover_action_row(
            t,
            "sidebar/spaces/pop-new-space",
            icons::plus(16.0, t.fg_secondary),
            "New space…".to_string(),
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            open_create_space_editor(s);
        }),
    );

    body
}

fn popover_space_row(
    s: &State,
    cx: &mut Cx<State>,
    lens: &Lens,
    active_index: usize,
    is_active: bool,
) -> El {
    let t = theme::tok(cx);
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
        .h(32.0)
        .px(8.0)
        .gap(8.0)
        .items_center()
        .radius(6.0)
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
        });

    if let Some(marker) = popover_space_marker(lens, t) {
        main_btn = main_btn.child(marker);
    }

    main_btn = main_btn.child(
        text(lens.name.clone())
            .font(theme::text_sm(weight::NORMAL))
            .color(t.popover_foreground)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
    );

    if is_active {
        main_btn = main_btn.child(
            el().size(14.0, 14.0)
                .center()
                .a11y_hidden()
                .child(icons::check(14.0, t.fg_secondary)),
        );
    }

    // Always show count (including `0`) matching `Workspaces.tsx:352`.
    main_btn = main_btn.child(
        text(format!("{project_count}"))
            .font(theme::text_px(11.0, 14.0, weight::NORMAL))
            .color(t.fg_tertiary),
    );

    if let Some(kbd) = hint {
        main_btn = main_btn.child(
            text(kbd)
                .font(TextStyle::new(10.0, weight::NORMAL).lh(14.0).family(font::MONO))
                .color(t.fg_tertiary),
        );
    }

    let mut item = row()
        .key(format!("sidebar/spaces/pop-item/{}", lens.id))
        .w_full()
        .min_w(0.0)
        .items_center()
        .radius(6.0)
        .fill(if is_active {
            t.accent
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.accent)
        .press_fill(t.bg_layer_3)
        .hover_group()
        .child(main_btn);

    if !is_main {
        // Always visible at 60% opacity, 100% on row hover (`opacity-60 group-hover/space-row:opacity-100`).
        let edit_btn = tooltip_with(
            el().key(format!("sidebar/spaces/pop-item-edit/{}", lens.id))
                .role("button")
                .label(format!("Edit {}", lens.name))
                .mr(4.0)
                .size(24.0, 24.0)
                .center()
                .radius(4.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(t.background.alpha(0.7))
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .group_opacity(0.60, 1.0)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    open_edit_space_editor(s, &id_edit);
                })
                .child(icons::sliders_horizontal(14.0, t.fg_tertiary)),
            "Edit space",
            TooltipOptions::default().side(Side::Top),
        );
        item = item.child(edit_btn);
    }

    item
}

fn popover_action_row(t: &Tok, key: &'static str, icon: El, label: String) -> El {
    row()
        .key(key)
        .role("menuitem")
        .label(label.clone())
        .w_full()
        .h(32.0)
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
            el().size(16.0, 16.0)
                .center()
                .a11y_hidden()
                .child(icon),
        )
        .child(
            text(label)
                .font(theme::text_sm(weight::NORMAL))
                .color(t.popover_foreground)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
}

fn popover_divider(t: &Tok) -> El {
    el().w_full()
        .h(1.0)
        .my(4.0)
        .fill(t.border)
        .a11y_hidden()
}
