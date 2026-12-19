//! Headless inspection scenes with deterministic fixture state (no live engine).
//!
//! Registered on `AppSpec::scenes` in `crate::app::spec` so Rune's headless tooling can render
//! every surface state deterministically via `--scene <name> --snap <out.png> --tree <out.json>`.
//!
//! Scenes:
//! - `new-chat` — default light new-chat screen with connected state and model catalog
//! - `new-chat-dark` — dark-mode new-chat screen (auto-selects `--theme dark` unless overridden)
//! - `new-chat-typing` — composer focused with multi-line draft text
//! - `new-chat-offline` — disconnected (`ConnState::Closed`) state
//! - `model-menu-open` — new-chat screen with the composer model picker popover open

use crate::app::{Route, State};
use crate::rpc::ConnState;
use crate::wire::types::{ApprovalsState, MemoryDefaults, MemoryMode, ModelInfo};

/// Scene table passed to `AppSpec::scenes`.
pub const SCENES: &[(&str, fn(&mut State))] = &[
    ("new-chat", scene_new_chat),
    ("new-chat-dark", scene_new_chat_dark),
    ("new-chat-typing", scene_new_chat_typing),
    ("new-chat-offline", scene_new_chat_offline),
    ("model-menu-open", scene_model_menu_open),
    ("sidebar-open", crate::sidebar::scenes::scene_sidebar_open),
    (
        "sidebar-open-dark",
        crate::sidebar::scenes::scene_sidebar_open_dark,
    ),
    (
        "sidebar-select-bar",
        crate::sidebar::scenes::scene_sidebar_select_bar,
    ),
    (
        "sidebar-session-menu",
        crate::sidebar::scenes::scene_sidebar_session_menu,
    ),
    ("sidebar-rail", crate::sidebar::scenes::scene_sidebar_rail),
    (
        "sidebar-rail-popover",
        crate::sidebar::scenes::scene_sidebar_rail_popover,
    ),
    (
        "sidebar-library",
        crate::sidebar::scenes::scene_sidebar_library,
    ),
    (
        "sidebar-spaces",
        crate::sidebar::scenes::scene_sidebar_spaces,
    ),
    (
        "sidebar-spaces-dark",
        crate::sidebar::scenes::scene_sidebar_spaces_dark,
    ),
    (
        "sidebar-spaces-editor",
        crate::sidebar::scenes::scene_sidebar_spaces_editor,
    ),
    (
        "sidebar-spaces-rail",
        crate::sidebar::scenes::scene_sidebar_spaces_rail,
    ),
    // Surface 3 — Session view, Panes/Tabs, Status Bar
    (
        "session-kitchen-sink",
        crate::session::scenes::scene_session_kitchen_sink,
    ),
    (
        "session-kitchen-sink-dark",
        crate::session::scenes::scene_session_kitchen_sink_dark,
    ),
    (
        "session-tools-family",
        crate::session::scenes::scene_session_tools_family,
    ),
    (
        "session-approvals-asks",
        crate::session::scenes::scene_session_approvals_asks,
    ),
    (
        "session-surface-core",
        crate::session::scenes::scene_session_surface_core,
    ),
    (
        "session-surface-diagrams",
        crate::session::scenes::scene_session_surface_diagrams,
    ),
    (
        "session-artifacts-media",
        crate::session::scenes::scene_session_artifacts_media,
    ),
    (
        "session-cells-peers",
        crate::session::scenes::scene_session_cells_peers,
    ),
    (
        "session-header-panels",
        crate::session::scenes::scene_session_header_panels,
    ),
    (
        "panes-split-2x2",
        crate::panes::scenes::scene_panes_split_2x2,
    ),
    (
        "panes-split-2x2-dark",
        crate::panes::scenes::scene_panes_split_2x2_dark,
    ),
    (
        "panes-drag-overlay",
        crate::panes::scenes::scene_panes_drag_overlay,
    ),
    ("panes-empty", crate::panes::scenes::scene_panes_empty),
    (
        "status-bar-full",
        crate::status::scenes::scene_status_bar_full,
    ),
    (
        "status-bar-menus",
        crate::status::scenes::scene_status_bar_menus,
    ),
    (
        "status-tray-expanded",
        crate::status::scenes::scene_status_tray_expanded,
    ),
    (
        "status-stream-drawer",
        crate::status::scenes::scene_status_stream_drawer,
    ),
    (
        "status-bar-dark",
        crate::status::scenes::scene_status_bar_dark,
    ),
    // GAPS pass verification scenes
    ("gaps-web", crate::gaps_scenes::scene_gaps_web),
    ("gaps-term", crate::gaps_scenes::scene_gaps_term),
    ("gaps-3d-glb", crate::gaps_scenes::scene_gaps_3d_glb),
    ("gaps-3d-stl", crate::gaps_scenes::scene_gaps_3d_stl),
    ("gaps-3d-scene3d", crate::gaps_scenes::scene_gaps_3d_scene3d),
    ("gaps-typst-edit", crate::gaps_scenes::scene_gaps_typst_edit),
    (
        "gaps-typst-error",
        crate::gaps_scenes::scene_gaps_typst_error,
    ),
    (
        "gaps-typst-present",
        crate::gaps_scenes::scene_gaps_typst_present,
    ),
    // Surface 4 — Library & Viewers (light & dark)
    ("library-home", crate::library::scenes::scene_library_home),
    ("library-home-dark", crate::library::scenes::scene_library_home_dark),
    ("library-omnibox", crate::library::scenes::scene_library_omnibox),
    ("library-archive-grid", crate::library::scenes::scene_library_archive_grid),
    ("library-tools", crate::library::scenes::scene_library_tools),
    ("library-tools-dark", crate::library::scenes::scene_library_tools_dark),
    ("library-skills", crate::library::scenes::scene_library_skills),
    ("library-skills-dark", crate::library::scenes::scene_library_skills_dark),
    ("viewer-secrets", crate::library::scenes::scene_viewer_secrets),
    ("viewer-secrets-dark", crate::library::scenes::scene_viewer_secrets_dark),
    ("viewer-artifact", crate::library::scenes::scene_viewer_artifact),
    ("viewer-artifact-dark", crate::library::scenes::scene_viewer_artifact_dark),
    ("viewer-webarchive", crate::library::scenes::scene_viewer_webarchive),
    ("viewer-webarchive-dark", crate::library::scenes::scene_viewer_webarchive_dark),
    ("viewer-note", crate::library::scenes::scene_viewer_note),
    ("viewer-note-dark", crate::library::scenes::scene_viewer_note_dark),
    ("viewer-board", crate::library::scenes::scene_viewer_board),
    ("viewer-board-dark", crate::library::scenes::scene_viewer_board_dark),
    ("viewer-knowledge", crate::library::scenes::scene_viewer_knowledge),
    ("viewer-knowledge-dark", crate::library::scenes::scene_viewer_knowledge_dark),
    ("viewer-notebook", crate::library::scenes::scene_viewer_notebook),
    ("viewer-notebook-dark", crate::library::scenes::scene_viewer_notebook_dark),
    ("viewer-terminals", crate::library::scenes::scene_viewer_terminals),
    ("viewer-terminals-dark", crate::library::scenes::scene_viewer_terminals_dark),
    ("viewer-meetings", crate::library::scenes::scene_viewer_meetings),
    ("viewer-meetings-dark", crate::library::scenes::scene_viewer_meetings_dark),
    ("viewer-whiteboard", crate::library::scenes::scene_viewer_whiteboard),
    ("viewer-whiteboard-dark", crate::library::scenes::scene_viewer_whiteboard_dark),
    ("viewer-deck", crate::library::scenes::scene_viewer_deck),
    ("viewer-deck-dark", crate::library::scenes::scene_viewer_deck_dark),
];

/// Default colour polarity for each scene when `--theme` is not passed on the command line.
///
/// Headless Rune defaults to dark when `--theme` is omitted; returning `Some("light")` for light
/// scenes and `Some("dark")` for dark scenes lets `app::scene_theme_argv` match each scene's
/// intended theme while still respecting any explicit `--theme light|dark` flag.
pub fn default_theme_for_scene(name: &str) -> Option<&'static str> {
    match name {
        "new-chat-dark"
        | "sidebar-open-dark"
        | "sidebar-spaces-dark"
        | "session-kitchen-sink-dark"
        | "panes-split-2x2-dark"
        | "status-bar-dark"
        | "gaps-typst-present"
        | "library-home-dark"
        | "library-tools-dark"
        | "library-skills-dark"
        | "viewer-secrets-dark"
        | "viewer-artifact-dark"
        | "viewer-webarchive-dark"
        | "viewer-note-dark"
        | "viewer-board-dark"
        | "viewer-knowledge-dark"
        | "viewer-notebook-dark"
        | "viewer-terminals-dark"
        | "viewer-meetings-dark"
        | "viewer-whiteboard-dark"
        | "viewer-deck-dark" => Some("dark"),
        "new-chat"
        | "new-chat-typing"
        | "new-chat-offline"
        | "model-menu-open"
        | "sidebar-open"
        | "sidebar-select-bar"
        | "sidebar-session-menu"
        | "sidebar-rail"
        | "sidebar-rail-popover"
        | "sidebar-library"
        | "sidebar-spaces"
        | "sidebar-spaces-editor"
        | "sidebar-spaces-rail"
        | "session-kitchen-sink"
        | "session-tools-family"
        | "session-approvals-asks"
        | "session-surface-core"
        | "session-surface-diagrams"
        | "session-artifacts-media"
        | "session-cells-peers"
        | "session-header-panels"
        | "panes-split-2x2"
        | "panes-drag-overlay"
        | "panes-empty"
        | "status-bar-full"
        | "status-bar-menus"
        | "status-tray-expanded"
        | "status-stream-drawer"
        | "gaps-web"
        | "gaps-term"
        | "gaps-3d-glb"
        | "gaps-3d-stl"
        | "gaps-3d-scene3d"
        | "gaps-typst-edit"
        | "gaps-typst-error"
        | "library-home"
        | "library-omnibox"
        | "library-archive-grid"
        | "library-tools"
        | "library-skills"
        | "viewer-secrets"
        | "viewer-artifact"
        | "viewer-webarchive"
        | "viewer-note"
        | "viewer-board"
        | "viewer-knowledge"
        | "viewer-notebook"
        | "viewer-terminals"
        | "viewer-meetings"
        | "viewer-whiteboard"
        | "viewer-deck" => Some("light"),
        _ => None,
    }
}

/// Fixture model catalog used across headless scenes (no live RPC daemon).
fn fixture_models() -> Vec<ModelInfo> {
    vec![
        ModelInfo {
            id: "anthropic/claude-sonnet-4-6".to_owned(),
            name: "Claude Sonnet 4.6".to_owned(),
            provider: "anthropic".to_owned(),
            context: 200_000,
            reasoning: true,
            image: true,
            efforts: vec![
                "low".to_owned(),
                "medium".to_owned(),
                "high".to_owned(),
                "max".to_owned(),
            ],
            local: false,
            budget_min: None,
            budget_max: None,
        },
        ModelInfo {
            id: "anthropic/claude-opus-4-6".to_owned(),
            name: "Claude Opus 4.6".to_owned(),
            provider: "anthropic".to_owned(),
            context: 200_000,
            reasoning: true,
            image: true,
            efforts: vec![
                "low".to_owned(),
                "medium".to_owned(),
                "high".to_owned(),
                "max".to_owned(),
            ],
            local: false,
            budget_min: None,
            budget_max: None,
        },
        ModelInfo {
            id: "openai/gpt-5.4".to_owned(),
            name: "GPT-5.4".to_owned(),
            provider: "openai".to_owned(),
            context: 400_000,
            reasoning: true,
            image: true,
            efforts: vec!["low".to_owned(), "medium".to_owned(), "high".to_owned()],
            local: false,
            budget_min: None,
            budget_max: None,
        },
        ModelInfo {
            id: "openai/o4-mini".to_owned(),
            name: "o4-mini".to_owned(),
            provider: "openai".to_owned(),
            context: 200_000,
            reasoning: true,
            image: true,
            efforts: vec!["low".to_owned(), "medium".to_owned(), "high".to_owned()],
            local: false,
            budget_min: None,
            budget_max: None,
        },
        ModelInfo {
            id: "google/gemini-2.5-pro".to_owned(),
            name: "Gemini 2.5 Pro".to_owned(),
            provider: "google".to_owned(),
            context: 1_000_000,
            reasoning: true,
            image: true,
            efforts: vec!["low".to_owned(), "medium".to_owned(), "high".to_owned()],
            local: false,
            budget_min: None,
            budget_max: None,
        },
        ModelInfo {
            id: "ollama/qwen3:32b".to_owned(),
            name: "Qwen 3 32B".to_owned(),
            provider: "ollama".to_owned(),
            context: 131_072,
            reasoning: true,
            image: false,
            efforts: Vec::new(),
            local: true,
            budget_min: None,
            budget_max: None,
        },
    ]
}

/// Populate deterministic connected new-chat fixture state with zero network I/O.
pub(crate) fn seed_connected_new_chat(s: &mut State) {
    s.conn = ConnState::Open;
    s.route = Route::NewChat;
    // Surface 1 & 2 scenes were captured prior to the Surface 3 global bottom StatusBar.
    s.status.bar_hidden = true;

    // Surface 1 scenes render full-window with sidebar closed and rail disabled.
    s.sidebar.shell.open = false;
    s.sidebar.shell.rail_enabled = false;
    s.new_chat.sidebar_open = false;
    s.new_chat.sidebar_rail = false;
    s.new_chat.endless_settings_loaded = true;
    s.new_chat.memory_defaults = Some(MemoryDefaults {
        chat: MemoryMode::Epochs,
        desk: MemoryMode::Epochs,
        meeting: MemoryMode::Epochs,
        subagent: None,
    });
    let approvals = ApprovalsState {
        global: true,
        pin: None,
        session: true,
    };
    s.new_chat.approvals = Some(approvals.clone());

    s.meta.default_model = Some("anthropic/claude-sonnet-4-6".to_owned());
    s.meta.default_effort = Some("medium".to_owned());
    s.meta.favorite_models = vec![
        "anthropic/claude-sonnet-4-6".to_owned(),
        "openai/gpt-5.4".to_owned(),
    ];
    s.meta.models = fixture_models();
    s.meta.models_loading = false;
    s.meta.models_error = None;
    s.meta.own_approvals = Some(approvals.clone());
    s.meta.draft_approvals = Some(approvals);

    s.slash.skills = Some(vec![
        "commit".to_owned(),
        "review".to_owned(),
        "explain".to_owned(),
    ]);
}

/// Default new-chat scene (light mode, connected, idle composer).
fn scene_new_chat(s: &mut State) {
    seed_connected_new_chat(s);
}

/// Dark-mode new-chat scene (connected, idle composer).
fn scene_new_chat_dark(s: &mut State) {
    seed_connected_new_chat(s);
}

/// New-chat scene with multi-line draft text in the composer and the editor focused.
fn scene_new_chat_typing(s: &mut State) {
    seed_connected_new_chat(s);
    let draft = "Compare the Tauri composer layout against the Rune port:\n\
                 - Check header traffic-light clearance and top drag strip\n\
                 - Verify multi-line textarea growth, pill spacing, and footer controls";
    s.composer.editor.replace_text(draft);
    s.composer.editor.set_caret(draft.len());
    rune::scene_focus("composer/editor", false);
}

/// Offline / disconnected new-chat scene (`conn = ConnState::Closed`).
fn scene_new_chat_offline(s: &mut State) {
    seed_connected_new_chat(s);
    s.conn = ConnState::Closed;
}

/// New-chat scene with the composer model picker popover open.
fn scene_model_menu_open(s: &mut State) {
    seed_connected_new_chat(s);
    s.meta.open_model_menu(false);
}