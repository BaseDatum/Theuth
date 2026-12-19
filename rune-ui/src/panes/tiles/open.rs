//! Port of `crates/desktop/ui/src/components/tiles/open.ts` and `lib/view-title.ts`:
//! typed tile openers invoked by session cards, tray items, sidebar links, and agent `show_*` calls.
//!
//! Grouping rule (matching `open.ts`):
//! - If an explicit `edge` is passed, use it.
//! - Otherwise, if the anchor pane is already a frame (`is_tile(leaf) || is_web(leaf)`), default
//!   placement is [`DropEdge::Tab`]; if the anchor is a chat (or absent), default is [`DropEdge::Right`].

use rune::Tx;
use serde_json::{Value, json};

use crate::app::State;
use crate::panes::lib_panes::{self, is_draft, is_tile, is_web, tile_leaf};
use crate::panes::lib_tiles;
use crate::panes::{DropEdge, TileId, TileKind};

/// True when `leaf` is a non-chat frame (tile or web view).
pub fn is_frame(leaf: &str) -> bool {
    is_tile(leaf) || is_web(leaf)
}

/// True when `tile_id` is currently mounted in the main window's pane leaves.
pub fn is_tile_open(s: &State, tile_id: &str) -> bool {
    let leaf = tile_leaf(tile_id);
    s.panes.leaves.iter().any(|l| l == &leaf)
}

/// Normalize a route/view path (leading `/`, no trailing `/` unless root).
pub fn normalize_view_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return "/".to_string();
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    };
    let no_trail = with_slash.trim_end_matches('/');
    if no_trail.is_empty() {
        "/".to_string()
    } else {
        no_trail.to_string()
    }
}

/// Human-readable title for a view route path (ported from `crates/desktop/ui/src/lib/view-title.ts`).
pub fn view_title(path: &str) -> String {
    let norm = normalize_view_path(path);
    let clean = norm.split(['?', '#']).next().unwrap_or(&norm);

    const ROUTE_TITLES: &[(&str, &str)] = &[
        ("/activity", "Activity"),
        ("/agents", "Agents"),
        ("/apps", "Apps"),
        ("/archives", "Archives"),
        ("/artifacts", "Artifacts"),
        ("/automations", "Automations"),
        ("/browser", "Browser"),
        ("/channels", "Channels"),
        ("/codemap", "Code Map"),
        ("/contacts", "Contacts"),
        ("/decks", "Decks"),
        ("/docs", "Notes"),
        ("/environments", "Environments"),
        ("/files", "Files"),
        ("/frontpage", "Frontpage"),
        ("/inbox", "Inbox"),
        ("/jobs", "Jobs"),
        ("/knowledge", "Knowledge"),
        ("/mail", "Mail"),
        ("/meetings", "Meetings"),
        ("/memory", "Memory"),
        ("/mesh", "Mesh"),
        ("/network", "Network"),
        ("/notebooks", "Notebooks"),
        ("/notes", "Notes"),
        ("/plugins", "Plugins"),
        ("/profiles", "Profiles"),
        ("/projects", "Projects"),
        ("/routines", "Routines"),
        ("/schedules", "Schedules"),
        ("/secrets", "Secrets"),
        ("/sessions", "Sessions"),
        ("/settings", "Settings"),
        ("/shares", "Shares"),
        ("/skills", "Skills"),
        ("/sources", "Sources"),
        ("/tasks", "Tasks"),
        ("/terminals", "Terminals"),
        ("/vm", "Virtual Machine"),
        ("/whiteboard", "Whiteboard"),
        ("/widgets", "Widgets"),
    ];

    for (prefix, label) in ROUTE_TITLES {
        if clean == *prefix || clean.starts_with(&format!("{prefix}/")) {
            return (*label).to_string();
        }
    }

    // Fall back to title-casing the last path segment.
    let seg = clean
        .rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or("View");
    let mut chars = seg.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str().replace('-', " ")),
        None => "View".to_string(),
    }
}

/// Resolve the preferred chat/talk pane to keep open when opening a view or closing secondary panes
/// (`talkPaneToKeep` in `components/tiles/open.ts`).
pub fn talk_pane_to_keep(s: &State) -> Option<String> {
    if let Some(ref focused) = s.panes.focused
        && !is_frame(focused)
    {
        return Some(focused.clone());
    }
    if let Some(ref first) = s.panes.first
        && !is_frame(first)
    {
        return Some(first.clone());
    }
    s.panes
        .leaves
        .iter()
        .find(|leaf| !is_frame(leaf) && !is_draft(leaf))
        .or_else(|| s.panes.leaves.iter().find(|leaf| !is_frame(leaf)))
        .cloned()
}

/// Resolve the default placement edge for a new surface tile:
/// - Explicit `edge` wins.
/// - If the anchor pane (`focused` or `first`) is already a frame (`is_frame`), tab alongside it (`DropEdge::Tab`).
/// - Otherwise (chat anchor or empty workspace), split to the right (`DropEdge::Right`).
pub fn default_surface_edge(s: &State, explicit: Option<DropEdge>) -> DropEdge {
    if let Some(e) = explicit {
        return e;
    }
    let anchor = s.panes.focused.as_deref().or(s.panes.first.as_deref());
    match anchor {
        Some(leaf) if is_frame(leaf) => DropEdge::Tab,
        _ => DropEdge::Right,
    }
}

/// Open (or focus/update if already open) any surface tile using the standard grouping rule.
#[allow(clippy::too_many_arguments)]
pub fn open_surface_tile(
    s: &mut State,
    kind: TileKind,
    host_session: &str,
    key: Option<&str>,
    title: &str,
    props: Value,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    let resolved_edge = default_surface_edge(s, edge);
    let id = lib_tiles::open_tile(
        s,
        kind,
        host_session.to_string(),
        key.map(str::to_owned),
        title.to_string(),
        props,
        Some(resolved_edge),
        tx,
    );
    let leaf = tile_leaf(&id);
    if s.panes.leaves.iter().any(|l| l == &leaf) {
        lib_panes::reveal_view(s, &leaf);
    }
    id
}

/// Open a view route tile from a transcript card or sidebar link (`openViewFromCard`).
pub fn open_view_from_card(
    s: &mut State,
    path: &str,
    title: Option<&str>,
    host_session: &str,
    tx: &mut Tx,
) -> TileId {
    let norm = normalize_view_path(path);
    let resolved_title = title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| view_title(&norm));

    // Route dedicated `/settings` and `/decks/...` paths to their native kinds when appropriate.
    let (kind, props) = if norm == "/settings" || norm.starts_with("/settings/") {
        (TileKind::Settings, json!({ "path": norm }))
    } else if norm == "/decks" || norm.starts_with("/decks/") {
        (TileKind::Deck, json!({ "path": norm }))
    } else {
        (TileKind::View, json!({ "path": norm }))
    };

    open_surface_tile(
        s,
        kind,
        host_session,
        Some(&norm),
        &resolved_title,
        props,
        None,
        tx,
    )
}

// ---------------------------------------------------------------------------
// Typed convenience openers mirroring `components/tiles/open.ts`
// ---------------------------------------------------------------------------

pub fn open_artifact_tile(
    s: &mut State,
    host_session: &str,
    call_id: &str,
    title: Option<&str>,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    let label = title.unwrap_or("Artifact");
    open_surface_tile(
        s,
        TileKind::Artifact,
        host_session,
        Some(call_id),
        label,
        json!({ "callId": call_id }),
        edge,
        tx,
    )
}

pub fn open_archive_tile(
    s: &mut State,
    host_session: &str,
    archive_id: &str,
    snapshot_id: Option<&str>,
    title: Option<&str>,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    let label = title.unwrap_or("Web archive");
    open_surface_tile(
        s,
        TileKind::Archive,
        host_session,
        Some(archive_id),
        label,
        json!({
            "archiveId": archive_id,
            "snapshotId": snapshot_id,
        }),
        edge,
        tx,
    )
}

pub fn open_file_tile(
    s: &mut State,
    host_session: &str,
    path: &str,
    title: Option<&str>,
    props: Value,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    let fallback = path.rsplit('/').next().unwrap_or(path);
    let label = title.unwrap_or(fallback);
    let mut merged = match props {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    merged
        .entry("path".to_string())
        .or_insert_with(|| Value::String(path.to_string()));
    open_surface_tile(
        s,
        TileKind::File,
        host_session,
        Some(path),
        label,
        Value::Object(merged),
        edge,
        tx,
    )
}

pub fn open_diff_tile(
    s: &mut State,
    host_session: &str,
    key: &str,
    title: Option<&str>,
    props: Value,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    let label = title.unwrap_or("Diff");
    open_surface_tile(
        s,
        TileKind::Diff,
        host_session,
        Some(key),
        label,
        props,
        edge,
        tx,
    )
}

pub fn open_media_tile(
    s: &mut State,
    host_session: &str,
    key: &str,
    title: Option<&str>,
    item: Value,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    let label = title.unwrap_or("Media");
    open_surface_tile(
        s,
        TileKind::Media,
        host_session,
        Some(key),
        label,
        json!({ "item": item }),
        edge,
        tx,
    )
}

pub fn open_diagram_tile(
    s: &mut State,
    host_session: &str,
    key: &str,
    label: &str,
    svg: Option<&str>,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::Diagram,
        host_session,
        Some(key),
        label,
        json!({
            "label": label,
            "svg": svg,
        }),
        edge,
        tx,
    )
}

pub fn open_jobs_tile(
    s: &mut State,
    host_session: &str,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::Jobs,
        host_session,
        Some("jobs"),
        "Jobs",
        json!({}),
        edge,
        tx,
    )
}

pub fn open_job_log_tile(
    s: &mut State,
    host_session: &str,
    job_id: &str,
    title: Option<&str>,
    ansi_text: &str,
    running: bool,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    let label = title.unwrap_or("Job log");
    open_surface_tile(
        s,
        TileKind::Jobs,
        host_session,
        Some(job_id),
        label,
        json!({
            "jobId": job_id,
            "ansi": ansi_text,
            "running": running,
        }),
        edge,
        tx,
    )
}

pub fn open_context_tile(
    s: &mut State,
    host_session: &str,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::Context,
        host_session,
        Some("context"),
        "Context",
        json!({}),
        edge,
        tx,
    )
}

pub fn open_memory_tile(
    s: &mut State,
    host_session: &str,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::Memory,
        host_session,
        Some("memory"),
        "Memory",
        json!({}),
        edge,
        tx,
    )
}

pub fn open_prompt_tile(
    s: &mut State,
    host_session: &str,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::Prompt,
        host_session,
        Some("prompt"),
        "Prompt",
        json!({}),
        edge,
        tx,
    )
}

pub fn open_browser_tile(
    s: &mut State,
    host_session: &str,
    profile: Option<&str>,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::Browser,
        host_session,
        profile.or(Some("browser")),
        "Browser",
        json!({ "profile": profile }),
        edge,
        tx,
    )
}

pub fn open_codemap_tile(
    s: &mut State,
    host_session: &str,
    root: Option<&str>,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::Codemap,
        host_session,
        root.or(Some("codemap")),
        "Code Map",
        json!({ "root": root }),
        edge,
        tx,
    )
}

pub fn open_note_tile(
    s: &mut State,
    host_session: &str,
    doc_id: &str,
    title: Option<&str>,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::Note,
        host_session,
        Some(doc_id),
        title.unwrap_or("Note"),
        json!({ "docId": doc_id }),
        edge,
        tx,
    )
}

pub fn open_whiteboard_tile(
    s: &mut State,
    host_session: &str,
    board_id: &str,
    title: Option<&str>,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::Whiteboard,
        host_session,
        Some(board_id),
        title.unwrap_or("Whiteboard"),
        json!({ "boardId": board_id }),
        edge,
        tx,
    )
}

pub fn open_vm_tile(
    s: &mut State,
    host_session: &str,
    vm_id: Option<&str>,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::Vm,
        host_session,
        vm_id.or(Some("vm")),
        "Virtual Machine",
        json!({ "vmId": vm_id }),
        edge,
        tx,
    )
}

pub fn open_window_tile(
    s: &mut State,
    host_session: &str,
    window_id: &str,
    title: Option<&str>,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::Window,
        host_session,
        Some(window_id),
        title.unwrap_or("Window"),
        json!({ "windowId": window_id }),
        edge,
        tx,
    )
}

pub fn open_tasks_graph_tile(
    s: &mut State,
    host_session: &str,
    project: Option<&str>,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::TasksGraph,
        host_session,
        project.or(Some("tasks-graph")),
        "Tasks Graph",
        json!({ "project": project }),
        edge,
        tx,
    )
}

pub fn open_terminals_tile(
    s: &mut State,
    host_session: &str,
    pty_id: Option<&str>,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::Terminals,
        host_session,
        pty_id.or(Some("terminals")),
        "Terminals",
        json!({ "ptyId": pty_id }),
        edge,
        tx,
    )
}

pub fn open_plugin_tile(
    s: &mut State,
    host_session: &str,
    plugin_id: &str,
    title: Option<&str>,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::Plugin,
        host_session,
        Some(plugin_id),
        title.unwrap_or(plugin_id),
        json!({ "pluginId": plugin_id }),
        edge,
        tx,
    )
}

pub fn open_skill_tile(
    s: &mut State,
    host_session: &str,
    skill_name: &str,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::Skill,
        host_session,
        Some(skill_name),
        skill_name,
        json!({ "skill": skill_name }),
        edge,
        tx,
    )
}

pub fn open_new_task_tile(
    s: &mut State,
    host_session: &str,
    project: Option<&str>,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    open_surface_tile(
        s,
        TileKind::NewTask,
        host_session,
        Some("new-task"),
        "New task",
        json!({ "project": project }),
        edge,
        tx,
    )
}
