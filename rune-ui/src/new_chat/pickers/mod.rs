//! New-chat selectors and state management.
//!
//! Ports the new-chat option bar selectors from `crates/desktop/ui/src/components/chat/`:
//! - `ModePicker.tsx` (`mode_picker`)
//! - `ModeInfo.tsx` (`mode_info`)
//! - `NewChatPane.tsx` (`new_chat_profile_menu`, `machine_picker`, `project_picker`,
//!   `project_create_dialog`, `harness_picker`, `browse_dialog`, `private_toggle`,
//!   `create_options`, default-resolution & data fetching)
//! - `requirements.ts` (`requirements`)
//! - `sidebar/ProjectStyle.tsx` + `lib/project-style.ts` (`project_style`)
//! - `sidebar/harnessGlyph.tsx` (`harness_glyph`)

pub mod browse_dialog;
pub mod defaults;
pub mod harness_glyph;
pub mod harness_picker;
pub mod icon_picker_menu;
pub mod machine_picker;
pub mod mode_info;
pub mod mode_picker;
pub mod new_chat_profile_menu;
pub mod private_toggle;
pub mod project_create_dialog;
pub mod project_picker;
pub mod project_style;
pub mod requirements;

use std::collections::BTreeMap;

use rune::{TextEdit, Tx};

use crate::app::State;
use crate::wire::methods::{
    EndlessSettingsGet, EngineCall, ListAcp, ListProjectStyles, ListSessions, MemoryDefaultsGet,
    MeshStatus as MeshStatusMethod, PathComplete, ProfileMeasure, ProfilesList, ProjectCreate,
    ProjectsList, SessionsSync, SetProjectStyle, TitleModel, WorkspaceFocus, WorkspacesList,
};
use crate::wire::types::{
    EndlessConfig, EntryInfo, MemoryDefaults, MemoryMode, MeshStatus, ModelInfo, PathCompletion,
    PeerSync, ProfileMeasureResult, ProfileSummary, Project, ProjectStyle,
};

// Cross-lane entry points (exact names per CONTRACT.md) and public helpers.
pub use browse_dialog::browse_dialog;
pub use defaults::{
    BOOTSTRAPPING_HINT, BOOTSTRAPPING_LABEL, Lens, MAIN_ID, MEMORY_MODES, NativeOnlyAction,
    SessionCaps, active_space_default_project, age, archived_project_names, bootstrapping_label,
    default_memory_defaults, defaults_from_endless, format_tokens, is_harness_session,
    is_peer_bootstrapping, memory_mode_label, memory_mode_summary, merge_active_project_names,
    mint_view_id, not_available_reason, now_epoch_ms, peer_sync_by_id, profile_display_name,
    resolve_default_project, session_caps, tilde, to_ordered_lenses,
};
pub use harness_glyph::{HarnessKey, harness_glyph, harness_key, theta_glyph};
pub use harness_picker::{HARNESS_MENU_KEY, HarnessRow, harness_picker, harness_rows, pick_harness};
pub use machine_picker::{
    CLASS, FOLDER_MENU_KEY, MachineRow, NODE_MENU_KEY, class_word, machine_picker, machine_rows,
    pick_machine, syncing_target_note, vanished_target,
};
pub use mode_info::{mode_info, mode_info_view};
pub use mode_picker::{
    DisabledModes, ModePickerSize, ModePickerVariant, mode_picker, mode_picker_view,
};
pub use new_chat_profile_menu::{
    PROFILE_MENU_KEY, build_stacked_measure_profile, new_chat_profile_menu, profile_chip_label,
    toggle_profile_selection,
};
pub use private_toggle::{create_options, private_notice, private_toggle, syncing_note};
pub use project_create_dialog::project_create_dialog;
pub use project_picker::{PROJECT_MENU_KEY, project_picker};
pub use project_style::{
    PROJECT_COLOR_KEYS, PROJECT_ICON_NAMES, ProjectColorKey, ProjectColorPickerSize,
    ProjectIconPickerSize, bg_color_for, color_for, project_chip_preview, project_color_picker,
    project_icon, project_icon_picker, project_style_dialog, resolve_color_key,
};
pub use requirements::{PickerCapabilities, Requirements};

/// Async query status for list pickers (such as `profiles_list`).
#[derive(Debug, Clone, Default)]
pub enum LoadStatus<T> {
    #[default]
    Loading,
    Ready(T),
    Error(String),
}

/// Live `profile_measure` state for a multi-profile stacked selection (2+ profiles).
#[derive(Debug, Clone, Default)]
pub struct StackedMeasureState {
    /// Canonical key (`"a\0b"`) of the currently measured profile stack.
    pub key: String,
    pub loading: bool,
    pub result: Option<ProfileMeasureResult>,
}

impl StackedMeasureState {
    pub fn clear(&mut self) {
        self.key.clear();
        self.loading = false;
        self.result = None;
    }
}

/// Snapshot of the user's new-chat selector state, passed to session creation (`Composer`).
///
/// Mirrors `DraftCreate` in `crates/desktop/ui/src/components/chat/Composer.tsx` plus the
/// draft target (`targetEngine` / `targetCwd` / `waitingReason`) from `NewChatPane.tsx`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewChatSelection {
    /// Private session flag (`DraftCreate.private`).
    pub private: bool,
    /// Per-view retention id sent when `private == true` (`DraftCreate.view`).
    pub view: Option<String>,
    /// Resolved project label (`DraftCreate.project`), or `None` for unfiled/loose chats.
    pub project: Option<String>,
    /// Explicit memory mode to pass on `new_session` (`DraftCreate.memory`).
    /// `None` means use the server default (or external harness where memory does not apply).
    pub memory: Option<MemoryMode>,
    /// Effective resolved memory mode displayed in the UI (`Epochs` | `Fractal` | `Log`).
    pub effective_mode: MemoryMode,
    /// External ACP harness key (`DraftCreate.harness`), or `None` for the native theuth engine.
    pub harness: Option<String>,
    /// Active environments (`DraftCreate.environments`), if any.
    pub environments: Option<Vec<String>>,
    /// Selected tool/skill profiles (`DraftCreate.profiles`), if native & non-empty.
    pub profiles: Option<Vec<String>>,
    /// Target peer engine id (`None` = local engine or private chat).
    pub engine: Option<String>,
    /// Target working directory (`None` = engine default or private chat).
    pub cwd: Option<String>,
    /// Non-`None` when the chosen remote machine is still bootstrapping its first sync.
    /// Composer disables send with this message while present.
    pub waiting_reason: Option<String>,
}

/// Persistent state owned by the `pickers` lane inside `crate::app::State`.
pub struct PickersState {
    // --- Draft selection fields (mirrors NewChatPane.tsx state) ---
    /// User toggled Private on.
    pub private: bool,
    /// User checked the "I understand" acknowledgement in `PrivateNotice`.
    pub private_acknowledged: bool,
    /// Stable per-view identifier minted once per view (`usePrivateViewId`).
    pub view_id: String,
    /// Explicit project choice on this draft:
    /// - `None` = follow default-resolution (`resolveDefaultProject`)
    /// - `Some(None)` = user explicitly chose "None"
    /// - `Some(Some(p))` = user explicitly chose project `p`
    pub project_override: Option<Option<String>>,
    /// Optional preset project passed when navigating into NewChat (e.g. from a project view).
    pub preset_project: Option<String>,
    /// Explicit memory mode override (`None` = follow `memory_defaults`).
    pub memory_override: Option<MemoryMode>,
    /// Selected external ACP harness key (`None` = native theuth).
    pub harness: Option<String>,
    /// Optional environment names attached to the draft.
    pub environments: Option<Vec<String>>,
    /// Selected profile names (empty = Everything).
    pub profiles: Vec<String>,
    /// Selected remote peer engine id (`None` = local engine).
    pub engine: Option<String>,
    /// Selected working directory (`None` = default directory on chosen engine).
    pub cwd: Option<String>,
    /// True when the local engine is running in single-engine/local mode (hides remote machine choice).
    pub local_engine_mode: bool,
    /// True while a new session is being created (`opening` disables selector triggers).
    pub opening: bool,

    // --- Active space / lens & per-space remembered project ---
    /// Currently active workspace/lens id (`"main"` = default Main space).
    pub active_lens_id: String,
    /// Ordered workspaces/lenses fetched from `workspaces_list`.
    pub lenses: Vec<Lens>,
    /// Last explicitly picked project per lens id (`lastProject` / `rememberProject`).
    pub last_project_by_lens: BTreeMap<String, Option<String>>,

    // --- Server data snapshots ---
    pub projects: Vec<Project>,
    pub projects_loaded: bool,
    pub session_projects: Vec<Option<String>>,
    pub project_styles: BTreeMap<String, ProjectStyle>,
    pub profiles_list: LoadStatus<Vec<ProfileSummary>>,
    pub stacked_measure: StackedMeasureState,
    pub mesh: Option<MeshStatus>,
    pub mesh_loaded: bool,
    pub peer_sync: Vec<PeerSync>,
    pub acp_entries: Vec<EntryInfo>,
    pub memory_defaults: Option<MemoryDefaults>,
    pub memory_defaults_legacy: bool,
    pub endless_settings: Option<EndlessConfig>,
    pub title_model: Option<ModelInfo>,
    pub now_ms: u64,
    pub capabilities: PickerCapabilities,

    // --- Disclosure / dialog UI state ---
    /// Inline `ModeInfo` disclosure toggle.
    pub mode_info_open: bool,

    /// `NewProjectDialog` state.
    pub create_project_open: bool,
    pub create_project_name: TextEdit,
    pub create_project_icon: Option<String>,
    pub create_project_color: Option<ProjectColorKey>,
    pub create_project_pending: bool,
    pub create_project_error: Option<String>,

    /// `ProjectStyleDialog` state (for editing an existing project's style).
    pub style_dialog_project: Option<String>,
    pub style_dialog_busy: bool,
    pub style_dialog_error: Option<String>,

    /// `BrowseDialog` state (custom folder path picker with server `path_complete`).
    pub browse_open: bool,
    pub browse_path: TextEdit,
    pub browse_asked: String,
    pub browse_completion: Option<PathCompletion>,
    pub browse_loading: bool,

    // --- Request sequence fences (ignore stale out-of-order RPC replies) ---
    pub browse_req_seq: u64,
    pub profile_measure_seq: u64,
    pub acp_req_seq: u64,
}

impl Default for PickersState {
    fn default() -> Self {
        Self {
            private: false,
            private_acknowledged: false,
            view_id: mint_view_id(),
            project_override: None,
            preset_project: None,
            memory_override: None,
            harness: None,
            environments: None,
            profiles: Vec::new(),
            engine: None,
            cwd: None,
            local_engine_mode: false,
            opening: false,
            active_lens_id: MAIN_ID.to_string(),
            lenses: Vec::new(),
            last_project_by_lens: BTreeMap::new(),
            projects: Vec::new(),
            projects_loaded: false,
            session_projects: Vec::new(),
            project_styles: BTreeMap::new(),
            profiles_list: LoadStatus::Loading,
            stacked_measure: StackedMeasureState::default(),
            mesh: None,
            mesh_loaded: false,
            peer_sync: Vec::new(),
            acp_entries: Vec::new(),
            memory_defaults: None,
            memory_defaults_legacy: false,
            endless_settings: None,
            title_model: None,
            now_ms: now_epoch_ms(),
            capabilities: PickerCapabilities::default(),
            mode_info_open: false,
            create_project_open: false,
            create_project_name: TextEdit::new(""),
            create_project_icon: None,
            create_project_color: None,
            create_project_pending: false,
            create_project_error: None,
            style_dialog_project: None,
            style_dialog_busy: false,
            style_dialog_error: None,
            browse_open: false,
            browse_path: TextEdit::new("~/"),
            browse_asked: String::new(),
            browse_completion: None,
            browse_loading: false,
            browse_req_seq: 0,
            profile_measure_seq: 0,
            acp_req_seq: 0,
        }
    }
}

impl PickersState {
    /// Reset draft-scoped selections when entering a fresh NewChat route while keeping
    /// server caches and per-space remembered projects intact.
    pub fn reset_draft(&mut self, preset_project: Option<String>) {
        self.private = false;
        self.private_acknowledged = false;
        self.view_id = mint_view_id();
        self.project_override = None;
        self.preset_project = preset_project;
        self.memory_override = None;
        self.harness = None;
        self.environments = None;
        self.profiles.clear();
        self.stacked_measure.clear();
        self.engine = None;
        self.cwd = None;
        self.opening = false;
        self.mode_info_open = false;
        self.create_project_open = false;
        self.create_project_error = None;
        self.browse_open = false;
    }

    /// Trimmed non-empty harness key, or `None` for the native theuth engine.
    pub fn normalized_harness(&self) -> Option<String> {
        self.harness
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    /// Private flag gated by harness capability (external harnesses cannot be private).
    pub fn effective_private(&self) -> bool {
        let caps = session_caps(self.harness.as_deref());
        self.private && caps.can(NativeOnlyAction::PrivateRetention) && self.capabilities.private_supported
    }

    /// Toggle Private retention mode, matching `NewChatPane.tsx`'s `togglePrivate`:
    /// - Mints a `view_id` if missing.
    /// - Downgrades `Log` -> `Epochs` because private sessions cannot use the full log.
    /// - Resets remote `engine` and custom `cwd` to local defaults when turning Private on.
    pub fn set_private(&mut self, on: bool) {
        self.private = on;
        if on {
            if self.view_id.is_empty() {
                self.view_id = mint_view_id();
            }
            if self.memory_override == Some(MemoryMode::Log) {
                self.memory_override = Some(MemoryMode::Epochs);
            }
            self.engine = None;
            self.cwd = None;
        }
    }

    /// Resolved server memory default for the current project/loose context.
    pub fn default_mode(&self) -> MemoryMode {
        let defaults = self
            .memory_defaults
            .clone()
            .or_else(|| self.endless_settings.as_ref().map(defaults_from_endless))
            .unwrap_or_else(default_memory_defaults);
        if self.effective_project().is_some() {
            defaults.group
        } else {
            defaults.loose
        }
    }

    /// Effective memory mode shown in `ModePicker` and `ModeInfo`.
    pub fn effective_mode(&self) -> MemoryMode {
        let base = self.default_mode();
        if self.effective_private() {
            match self.memory_override {
                Some(m) if m != MemoryMode::Log => m,
                _ => {
                    if base == MemoryMode::Log {
                        MemoryMode::Epochs
                    } else {
                        base
                    }
                }
            }
        } else {
            self.memory_override.unwrap_or(base)
        }
    }

    /// Explicit memory override sent on `new_session` (`draftMemory` in `NewChatPane.tsx`).
    fn draft_memory(&self) -> Option<MemoryMode> {
        let caps = session_caps(self.harness.as_deref());
        if !caps.can(NativeOnlyAction::SessionMemory) {
            return None;
        }
        if self.effective_private() {
            if let Some(m) = self.memory_override {
                if m != MemoryMode::Log {
                    return Some(m);
                }
            }
            if self.default_mode() == MemoryMode::Log {
                return Some(MemoryMode::Epochs);
            }
            return None;
        }
        self.memory_override
    }

    /// Select a memory mode (ignores `Log` while Private is active).
    pub fn set_memory(&mut self, mode: MemoryMode) {
        if self.effective_private() && mode == MemoryMode::Log {
            return;
        }
        self.memory_override = Some(mode);
    }

    /// Model label displayed in `ModeInfo`'s compactor footnote (`title_model`).
    pub fn compactor_label(&self) -> Option<String> {
        self.title_model.as_ref().map(|m| {
            if !m.id.is_empty() {
                m.id.clone()
            } else {
                m.name.clone()
            }
        })
    }

    /// Active, sorted list of selectable project names (`knownProjects`).
    pub fn known_projects(&self) -> Vec<String> {
        merge_active_project_names(&self.projects, &self.session_projects)
    }

    /// Resolved project label following `NewChatPane.tsx`'s precedence:
    /// explicit override -> preset -> active space default -> remembered project (filtered by archived).
    pub fn effective_project(&self) -> Option<String> {
        let archived = archived_project_names(&self.projects);
        let space_default = active_space_default_project(&self.lenses, &self.active_lens_id);
        let remembered = self
            .last_project_by_lens
            .get(&self.active_lens_id)
            .and_then(|v| v.as_deref());
        resolve_default_project(
            self.project_override.as_ref().map(|o| o.as_deref()),
            self.preset_project.as_deref(),
            space_default,
            remembered,
            &archived,
        )
    }

    /// Peer-sync bootstrapping warning note for the currently selected machine, if any.
    pub fn syncing_note(&self) -> Option<String> {
        if self.effective_private() {
            return None;
        }
        let by_peer = peer_sync_by_id(&self.peer_sync);
        let rows = machine_rows(self.mesh.as_ref(), self.now_ms, &by_peer);
        let chosen = rows
            .iter()
            .find(|r| r.id == self.engine)
            .or_else(|| rows.first());
        syncing_target_note(chosen, &by_peer)
    }

    /// Build the cross-lane `NewChatSelection` consumed by `crate::composer` on send.
    pub fn selection(&self) -> NewChatSelection {
        let caps = session_caps(self.harness.as_deref());
        let priv_on = self.effective_private();
        let harness = self.normalized_harness();
        let profiles = if caps.can(NativeOnlyAction::Toolset) && !self.profiles.is_empty() {
            Some(self.profiles.clone())
        } else {
            None
        };
        let environments = self
            .environments
            .as_ref()
            .filter(|v| !v.is_empty())
            .cloned();
        let (engine, cwd) = if priv_on {
            (None, None)
        } else {
            (self.engine.clone(), self.cwd.clone())
        };

        NewChatSelection {
            private: priv_on,
            view: if priv_on {
                Some(self.view_id.clone())
            } else {
                None
            },
            project: self.effective_project(),
            memory: self.draft_memory(),
            effective_mode: self.effective_mode(),
            harness,
            environments,
            profiles,
            engine,
            cwd,
            waiting_reason: self.syncing_note(),
        }
    }

    /// Open `NewProjectDialog` with clean form fields.
    pub fn open_new_project_dialog(&mut self) {
        self.create_project_name.replace_text("");
        self.create_project_icon = None;
        self.create_project_color = None;
        self.create_project_pending = false;
        self.create_project_error = None;
        self.create_project_open = true;
    }

    /// Close `NewProjectDialog` (no-op while create request is in flight).
    pub fn close_new_project_dialog(&mut self, _tx: &mut Tx) {
        if self.create_project_pending {
            return;
        }
        self.create_project_open = false;
        self.create_project_error = None;
    }

    /// Open `BrowseDialog` seeded with the current `cwd` or `"~/"`.
    pub fn open_browse_dialog(&mut self) {
        let initial = self.cwd.as_deref().unwrap_or("~/");
        self.browse_path.replace_text(initial);
        self.browse_asked.clear();
        self.browse_completion = None;
        self.browse_loading = false;
        self.browse_open = true;
    }

    /// Close `BrowseDialog` without changing `cwd`.
    pub fn close_browse_dialog(&mut self, _tx: &mut Tx) {
        self.browse_open = false;
    }

    /// Commit the trimmed path from `BrowseDialog` into `cwd` and close the dialog.
    pub fn accept_browse_dialog(&mut self, _tx: &mut Tx) {
        let trimmed = self.browse_path.text.trim().to_string();
        if !trimmed.is_empty() {
            self.cwd = Some(trimmed);
            self.browse_open = false;
        }
    }
}

// ---------------------------------------------------------------------------
// Lane lifecycle hooks (CONTRACT.md)
// ---------------------------------------------------------------------------

/// Kick off all initial RPC fetches needed by the new-chat selectors.
/// Called once from `on_ready` (and on reconnect / `Lagged` resync).
pub fn start(s: &mut State) {
    s.pickers.now_ms = now_epoch_ms();
    if s.pickers.view_id.is_empty() {
        s.pickers.view_id = mint_view_id();
    }
    refresh_projects(s);
    refresh_sessions(s);
    refresh_project_styles(s);
    refresh_profiles(s);
    refresh_mesh(s);
    refresh_peer_sync(s);
    let eng = s.pickers.engine.clone();
    refresh_acp_for_engine(s, eng);
    refresh_memory_defaults(s);
    refresh_endless_settings(s);
    refresh_title_model(s);
    refresh_workspaces(s);
}

/// React to server events from `subscribe_events` by refreshing affected selector caches.
pub fn on_event(s: &mut State, ev: &crate::wire::Event, _tx: &mut Tx) {
    s.pickers.now_ms = now_epoch_ms();

    let Ok(val) = serde_json::to_value(ev) else {
        return;
    };

    let topic = val.get("topic").and_then(|v| v.as_str()).unwrap_or("");
    let ev_type = val
        .get("type")
        .and_then(|v| v.as_str())
        .or_else(|| {
            val.get("event")
                .and_then(|e| e.get("type"))
                .and_then(|v| v.as_str())
        })
        .or_else(|| {
            val.get("kind")
                .and_then(|v| v.as_str())
        })
        .unwrap_or("");

    if ev_type.eq_ignore_ascii_case("lagged") {
        start(s);
        return;
    }

    if topic == "mesh.events" || topic == "sessions.sync" {
        refresh_mesh(s);
        refresh_peer_sync(s);
        return;
    }

    match ev_type {
        "ProjectsChanged"
        | "ProjectCreated"
        | "ProjectUpdated"
        | "ProjectDeleted"
        | "ProjectStyleChanged"
        | "projects_changed"
        | "project_style_changed" => {
            refresh_projects(s);
            refresh_project_styles(s);
        }
        "WorkspacesChanged"
        | "WorkspaceCreated"
        | "WorkspaceUpdated"
        | "WorkspaceDeleted"
        | "WorkspaceFocused"
        | "workspaces_changed" => {
            refresh_workspaces(s);
        }
        "SessionCreated"
        | "SessionDeleted"
        | "SessionMoved"
        | "SessionProjectChanged"
        | "SessionArchived"
        | "session_created"
        | "session_deleted"
        | "session_moved"
        | "session_project_changed" => {
            refresh_sessions(s);
        }
        "ProfilesChanged"
        | "ProfileCreated"
        | "ProfileUpdated"
        | "ProfileDeleted"
        | "profiles_changed" => {
            refresh_profiles(s);
        }
        "MemoryDefaultsChanged"
        | "EndlessSettingsChanged"
        | "memory_defaults_changed"
        | "endless_settings_changed" => {
            refresh_memory_defaults(s);
            refresh_endless_settings(s);
        }
        "ModelsChanged" | "TitleModelChanged" | "models_changed" | "title_model_changed" => {
            refresh_title_model(s);
        }
        "AcpChanged" | "AgentsChanged" | "acp_changed" | "agents_changed" => {
            let eng = s.pickers.engine.clone();
            refresh_acp_for_engine(s, eng);
        }
        "PeerJoined"
        | "PeerLeft"
        | "PeerUpdated"
        | "MeshChanged"
        | "LeaseChanged"
        | "PeerSyncChanged"
        | "SyncProgress"
        | "mesh_changed"
        | "peer_sync_changed" => {
            refresh_mesh(s);
            refresh_peer_sync(s);
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Selector action helpers (called from UI handlers)
// ---------------------------------------------------------------------------

/// Choose a project in `NewChatProjectMenu` (or `None` for unfiled), remembering it
/// per active space and persisting `workspace_focus` when the workspace supports it.
pub fn select_project(s: &mut State, project: Option<String>) {
    s.pickers.project_override = Some(project.clone());
    remember_project(s, project);
}

/// Record the last-chosen project on the active lens and fire `workspace_focus`.
pub fn remember_project(s: &mut State, project: Option<String>) {
    let lens_id = s.pickers.active_lens_id.clone();
    s.pickers
        .last_project_by_lens
        .insert(lens_id.clone(), project.clone());
    let ws_param = if lens_id == MAIN_ID {
        None
    } else {
        Some(lens_id)
    };
    s.rpc.fire::<WorkspaceFocus>((ws_param, project));
}

/// Submit `NewProjectDialog`: creates a real project via `project_create` when supported
/// and not already present, then selects it and closes the dialog.
pub fn submit_new_project_dialog(s: &mut State, tx: &mut Tx) {
    if s.pickers.create_project_pending {
        return;
    }
    let trimmed = s.pickers.create_project_name.text.trim().to_string();
    if trimmed.is_empty() {
        return;
    }

    let already_exists = s
        .pickers
        .projects
        .iter()
        .any(|p| p.name == trimmed);

    if !s.pickers.capabilities.project_create_supported || already_exists {
        select_project(s, Some(trimmed));
        s.pickers.close_new_project_dialog(tx);
        return;
    }

    let icon = s.pickers.create_project_icon.clone();
    let color = s
        .pickers
        .create_project_color
        .map(|k| k.as_str().to_string());

    s.pickers.create_project_pending = true;
    s.pickers.create_project_error = None;

    let name_for_cb = trimmed.clone();
    let icon_for_cb = icon.clone();
    let color_for_cb = color.clone();

    s.rpc.call::<ProjectCreate>(
        (trimmed, None, icon, color, None, None),
        move |s, res, tx| {
            s.pickers.create_project_pending = false;
            match res {
                Ok(created) => {
                    let chosen_name = created.name.clone();
                    if let Some(slot) = s
                        .pickers
                        .projects
                        .iter_mut()
                        .find(|p| p.name == created.name)
                    {
                        *slot = created;
                    } else {
                        s.pickers.projects.push(created);
                    }
                    if icon_for_cb.is_some() || color_for_cb.is_some() {
                        s.pickers.project_styles.insert(
                            chosen_name.clone(),
                            ProjectStyle {
                                name: chosen_name.clone(),
                                icon: icon_for_cb,
                                color: color_for_cb,
                            },
                        );
                    }
                    select_project(s, Some(chosen_name));
                    s.pickers.close_new_project_dialog(tx);
                    refresh_projects(s);
                    refresh_project_styles(s);
                }
                Err(err) => {
                    let msg = err.to_string();
                    s.pickers.create_project_error = Some(if msg.is_empty() {
                        format!("Could not create project \"{name_for_cb}\".")
                    } else {
                        msg
                    });
                }
            }
        },
    );
}

/// Optimistically update `project_styles` and persist via `set_project_style`.
pub fn apply_project_style(
    s: &mut State,
    project: String,
    icon: Option<String>,
    color: Option<String>,
) {
    let prev = s.pickers.project_styles.get(&project).cloned();
    if icon.is_none() && color.is_none() {
        s.pickers.project_styles.remove(&project);
    } else {
        s.pickers.project_styles.insert(
            project.clone(),
            ProjectStyle {
                name: project.clone(),
                icon: icon.clone(),
                color: color.clone(),
            },
        );
    }

    s.pickers.style_dialog_busy = true;
    s.pickers.style_dialog_error = None;

    let proj_for_cb = project.clone();
    s.rpc.call::<SetProjectStyle>(
        (project, icon, color),
        move |s, res, _tx| {
            s.pickers.style_dialog_busy = false;
            match res {
                Ok(_) => {
                    refresh_project_styles(s);
                }
                Err(err) => {
                    // Roll back optimistic edit on failure.
                    if let Some(old) = prev {
                        s.pickers.project_styles.insert(proj_for_cb, old);
                    } else {
                        s.pickers.project_styles.remove(&proj_for_cb);
                    }
                    s.pickers.style_dialog_error = Some(err.to_string());
                }
            }
        },
    );
}

/// Update the selected profile list and trigger a live `profile_measure` call when
/// 2 or more known profiles are stacked (mirroring `NewChatProfileMenu` in `NewChatPane.tsx`).
pub fn set_profiles(s: &mut State, next: Option<Vec<String>>) {
    let list = next.unwrap_or_default();
    s.pickers.profiles = list.clone();

    if list.len() < 2 || !s.pickers.capabilities.profile_measure_supported {
        s.pickers.stacked_measure.clear();
        return;
    }

    let key = list.join("\0");
    if s.pickers.stacked_measure.key == key && s.pickers.stacked_measure.result.is_some() {
        return;
    }

    let profiles_slice: &[ProfileSummary] = match &s.pickers.profiles_list {
        LoadStatus::Ready(rows) => rows.as_slice(),
        _ => &[],
    };
    let selected_summaries: Vec<&ProfileSummary> = list
        .iter()
        .filter_map(|name| profiles_slice.iter().find(|p| &p.name == name))
        .collect();

    if selected_summaries.len() < 2 {
        s.pickers.stacked_measure.clear();
        return;
    }

    let stacked_profile = build_stacked_measure_profile(&selected_summaries);
    s.pickers.profile_measure_seq = s.pickers.profile_measure_seq.wrapping_add(1);
    let seq = s.pickers.profile_measure_seq;
    s.pickers.stacked_measure.key = key.clone();
    s.pickers.stacked_measure.loading = true;
    s.pickers.stacked_measure.result = None;

    s.rpc.call::<ProfileMeasure>((stacked_profile,), move |s, res, _tx| {
        if s.pickers.profile_measure_seq != seq || s.pickers.stacked_measure.key != key {
            return;
        }
        s.pickers.stacked_measure.loading = false;
        match res {
            Ok(measured) => {
                s.pickers.stacked_measure.result = Some(measured);
            }
            Err(_) => {
                s.pickers.stacked_measure.result = None;
            }
        }
    });
}

/// Fetch external ACP harnesses (`list_acp`) on the chosen engine (local or remote via `engine_call`).
pub fn refresh_acp_for_engine(s: &mut State, engine: Option<String>) {
    s.pickers.acp_req_seq = s.pickers.acp_req_seq.wrapping_add(1);
    let seq = s.pickers.acp_req_seq;

    match engine {
        None => {
            s.rpc.call::<ListAcp>((false,), move |s, res, _tx| {
                if s.pickers.acp_req_seq != seq {
                    return;
                }
                if let Ok(entries) = res {
                    s.pickers.acp_entries = entries;
                }
            });
        }
        Some(peer_id) => {
            s.rpc.call::<EngineCall>(
                (peer_id, "list_acp".to_string(), serde_json::json!([false])),
                move |s, res, _tx| {
                    if s.pickers.acp_req_seq != seq {
                        return;
                    }
                    if let Ok(val) = res {
                        if let Ok(entries) = serde_json::from_value::<Vec<EntryInfo>>(val) {
                            s.pickers.acp_entries = entries;
                        }
                    }
                },
            );
        }
    }
}

/// Request directory completions for `BrowseDialog` (`path_complete`).
pub fn request_path_complete(s: &mut State, engine: Option<String>) {
    let input = s.pickers.browse_path.text.clone();
    if input.is_empty() {
        s.pickers.browse_asked.clear();
        s.pickers.browse_completion = None;
        s.pickers.browse_loading = false;
        return;
    }

    s.pickers.browse_req_seq = s.pickers.browse_req_seq.wrapping_add(1);
    let seq = s.pickers.browse_req_seq;
    s.pickers.browse_loading = true;
    let asked = input.clone();
    let cursor = input.len() as _;

    s.rpc.call::<PathComplete>((None, input, cursor, engine), move |s, res, _tx| {
        if s.pickers.browse_req_seq != seq {
            return;
        }
        s.pickers.browse_loading = false;
        match res {
            Ok(completion) => {
                s.pickers.browse_asked = asked;
                s.pickers.browse_completion = Some(completion);
            }
            Err(_) => {
                s.pickers.browse_asked = asked;
                s.pickers.browse_completion = None;
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Internal RPC refresh helpers
// ---------------------------------------------------------------------------

fn refresh_projects(s: &mut State) {
    s.rpc.call::<ProjectsList>((), |s, res, _tx| {
        if let Ok(list) = res {
            s.pickers.projects = list;
            s.pickers.projects_loaded = true;
        }
    });
}

fn refresh_sessions(s: &mut State) {
    s.rpc.call::<ListSessions>((), |s, res, _tx| {
        if let Ok(rows) = res {
            s.pickers.session_projects = rows.into_iter().map(|r| r.project).collect();
        }
    });
}

fn refresh_project_styles(s: &mut State) {
    s.rpc.call::<ListProjectStyles>((), |s, res, _tx| {
        if let Ok(rows) = res {
            s.pickers.project_styles = rows.into_iter().map(|r| (r.name.clone(), r)).collect();
        }
    });
}

fn refresh_profiles(s: &mut State) {
    s.rpc.call::<ProfilesList>((), |s, res, _tx| {
        match res {
            Ok(rows) => {
                s.pickers.profiles_list = LoadStatus::Ready(rows);
                // Re-trigger stacked measure if 2+ profiles were already selected.
                if s.pickers.profiles.len() >= 2 {
                    let current = s.pickers.profiles.clone();
                    s.pickers.stacked_measure.clear();
                    set_profiles(s, Some(current));
                }
            }
            Err(err) => {
                let msg = err.to_string();
                if msg.contains("Method not found") || msg.contains("-32601") {
                    s.pickers.capabilities.profiles_supported = false;
                }
                s.pickers.profiles_list = LoadStatus::Error(msg);
            }
        }
    });
}

fn refresh_mesh(s: &mut State) {
    s.rpc.call::<MeshStatusMethod>((), |s, res, _tx| {
        s.pickers.now_ms = now_epoch_ms();
        match res {
            Ok(status) => {
                let by_peer = peer_sync_by_id(&s.pickers.peer_sync);
                let rows = machine_rows(Some(&status), s.pickers.now_ms, &by_peer);
                // If the chosen remote machine vanished from the mesh, reset back to local
                // (mirrors `NewChatPane.tsx` vanished-target effect).
                if vanished_target(s.pickers.engine.as_deref(), &rows, true) {
                    s.pickers.engine = None;
                    s.pickers.cwd = None;
                    s.pickers.harness = None;
                    s.pickers.profiles.clear();
                    s.pickers.stacked_measure.clear();
                    refresh_acp_for_engine(s, None);
                }
                s.pickers.mesh = Some(status);
                s.pickers.mesh_loaded = true;
            }
            Err(_) => {
                s.pickers.mesh_loaded = true;
            }
        }
    });
}

fn refresh_peer_sync(s: &mut State) {
    s.rpc.call::<SessionsSync>((), |s, res, _tx| {
        s.pickers.now_ms = now_epoch_ms();
        if let Ok(rows) = res {
            s.pickers.peer_sync = rows;
        }
    });
}

fn refresh_memory_defaults(s: &mut State) {
    s.rpc.call::<MemoryDefaultsGet>((), |s, res, _tx| {
        match res {
            Ok(defaults) => {
                s.pickers.memory_defaults = Some(defaults);
                s.pickers.memory_defaults_legacy = false;
                s.pickers.capabilities.log_supported = true;
            }
            Err(err) => {
                let msg = err.to_string();
                if msg.contains("Method not found") || msg.contains("-32601") {
                    s.pickers.memory_defaults_legacy = true;
                    s.pickers.capabilities.log_supported = false;
                }
            }
        }
    });
}

fn refresh_endless_settings(s: &mut State) {
    s.rpc.call::<EndlessSettingsGet>((), |s, res, _tx| {
        match res {
            Ok(cfg) => {
                s.pickers.endless_settings = Some(cfg);
                s.pickers.capabilities.endless_supported = true;
            }
            Err(err) => {
                let msg = err.to_string();
                if msg.contains("Method not found") || msg.contains("-32601") {
                    s.pickers.capabilities.endless_supported = false;
                }
            }
        }
    });
}

fn refresh_title_model(s: &mut State) {
    s.rpc.call::<TitleModel>((), |s, res, _tx| {
        if let Ok(model) = res {
            s.pickers.title_model = model;
        }
    });
}

fn refresh_workspaces(s: &mut State) {
    s.rpc.call::<WorkspacesList>((Some(false),), |s, res, _tx| {
        if let Ok(ws) = res {
            s.pickers.lenses = to_ordered_lenses(&ws);
        }
    });
}
