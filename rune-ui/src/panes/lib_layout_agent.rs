//! Port of `crates/desktop/ui/src/lib/layout-agent.ts`, `lib/view-catalog.ts`,
//! `lib/view-title.ts`, and `lib/deep-links.ts`:
//! - `available_views` catalog for agent `pane_list` discovery
//! - `validate_view_path` & `parse_session_view_path` canonical route validator/normalizer
//! - `view_title` human-readable pane title derivation
//! - `on_event` handling `Event::ArtifactLayoutCommandRequested` / `Resolved` and replying via
//!   `wire::methods::AnswerLayoutCommand` (`answer_layout_command`).
//! Owned by lane `panes-adapter-core`.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use rune::Tx;
use serde::{Deserialize, Serialize};

use crate::app::{Route, State};
use crate::new_chat::pickers::MAIN_ID;
use crate::panes::{lib_panes, lib_tiles};
use crate::wire;
use crate::wire::methods::AnswerLayoutCommand;
use crate::wire::types::{
    LayoutCommandAnswer as WireAnswer, LayoutOp as WireLayoutOp, PaneEdge as WirePaneEdge,
    PanePlacement as WirePanePlacement,
};

/// Longest accepted route / deep-link string (matches Rust `artifact::layout::MAX_PATH_CHARS`).
pub const MAX_DEEP_LINK_CHARS: usize = 512;

const UNKNOWN_VIEW_HINT: &str = "call pane_list() for available_views (e.g. /projects, /tasks, /notebooks, /notes, /knowledge, /agents, /routines, /meetings, /whiteboards, /decks, /artifacts, /autoresearch, /skills, /attention, /costs, /search, /settings/appearance, /c/<session_id>)";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableView {
    pub path: String,
    pub title: String,
    pub detail_templates: Vec<String>,
}

/// Deduplication set of in-flight `LayoutCallId`s matching `handled` in `lib/layout-agent.ts`.
fn handled_calls() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Clear deduplication tracking (for deterministic headless tests).
#[cfg(test)]
pub fn reset_handled_calls() {
    if let Ok(mut set) = handled_calls().lock() {
        set.clear();
    }
}

/// Canonical catalog of views an agent may open via `show_view` / `pane_manage`
/// (`VIEW_CATALOG` in `crates/desktop/ui/src/lib/view-catalog.ts`).
pub fn available_views() -> Vec<AvailableView> {
    vec![
        AvailableView {
            path: "/c/<session_id>".into(),
            title: "Chat".into(),
            detail_templates: vec!["/c/<session_id>".into()],
        },
        AvailableView {
            path: "/projects".into(),
            title: "Projects".into(),
            detail_templates: vec!["/projects/<name>".into()],
        },
        AvailableView {
            path: "/tasks".into(),
            title: "Tasks".into(),
            detail_templates: vec!["/tasks/<id>".into()],
        },
        AvailableView {
            path: "/tasks/graph".into(),
            title: "Task graph".into(),
            detail_templates: vec![],
        },
        AvailableView {
            path: "/notebooks".into(),
            title: "Notebooks".into(),
            detail_templates: vec!["/notebooks/<id>".into()],
        },
        AvailableView {
            path: "/notes".into(),
            title: "Notes".into(),
            detail_templates: vec!["/notes/<id>".into()],
        },
        AvailableView {
            path: "/knowledge".into(),
            title: "Knowledge".into(),
            detail_templates: vec!["/knowledge/<path>".into()],
        },
        AvailableView {
            path: "/agents".into(),
            title: "Agents".into(),
            detail_templates: vec!["/agents/<id>".into(), "/agents/new".into()],
        },
        AvailableView {
            path: "/routines".into(),
            title: "Routines".into(),
            detail_templates: vec!["/routines/<id>".into(), "/routines/new".into()],
        },
        AvailableView {
            path: "/graphs".into(),
            title: "Graphs".into(),
            detail_templates: vec!["/graphs/<id>".into()],
        },
        AvailableView {
            path: "/meetings".into(),
            title: "Meetings".into(),
            detail_templates: vec![
                "/meetings/<id>".into(),
                "/meetings/new".into(),
                "/meetings/briefs".into(),
            ],
        },
        AvailableView {
            path: "/meetings/new".into(),
            title: "Meeting".into(),
            detail_templates: vec![],
        },
        AvailableView {
            path: "/whiteboards".into(),
            title: "Whiteboards".into(),
            detail_templates: vec!["/whiteboards/<id>".into()],
        },
        AvailableView {
            path: "/decks".into(),
            title: "Decks".into(),
            detail_templates: vec![
                "/decks/<id>".into(),
                "/decks/<id>/editions/<n>".into(),
                "/decks/<id>/stories/<story_id>".into(),
                "/decks/<id>/items/<item_id>".into(),
            ],
        },
        AvailableView {
            path: "/terminals".into(),
            title: "Terminals".into(),
            detail_templates: vec![
                "/terminals/<id>".into(),
                "/terminal/<session>/<job>".into(),
            ],
        },
        AvailableView {
            path: "/library?type=artifact".into(),
            title: "Artifacts".into(),
            detail_templates: vec!["/artifacts/<id>".into()],
        },
        AvailableView {
            path: "/artifacts".into(),
            title: "Artifacts".into(),
            detail_templates: vec!["/artifacts/<id>".into()],
        },
        AvailableView {
            path: "/autoresearch".into(),
            title: "Autoresearch".into(),
            detail_templates: vec!["/autoresearch/<id>".into(), "/autoresearch/new".into()],
        },
        AvailableView {
            path: "/skills".into(),
            title: "Skills".into(),
            detail_templates: vec!["/skills/<name>".into()],
        },
        AvailableView {
            path: "/attention".into(),
            title: "Inbox".into(),
            detail_templates: vec!["/attention/<id>".into()],
        },
        AvailableView {
            path: "/activity".into(),
            title: "Activity".into(),
            detail_templates: vec![],
        },
        AvailableView {
            path: "/costs".into(),
            title: "Costs".into(),
            detail_templates: vec![],
        },
        AvailableView {
            path: "/search".into(),
            title: "Search".into(),
            detail_templates: vec![],
        },
        AvailableView {
            path: "/secrets".into(),
            title: "Vault".into(),
            detail_templates: vec![],
        },
        AvailableView {
            path: "/settings/appearance".into(),
            title: "Settings".into(),
            detail_templates: vec![
                "/settings/<section>".into(),
                "/settings/environments/<id>".into(),
            ],
        },
        AvailableView {
            path: "/vault/environments".into(),
            title: "Environments".into(),
            detail_templates: vec!["/vault/environments/<id>".into()],
        },
        AvailableView {
            path: "/vault".into(),
            title: "Vault".into(),
            detail_templates: vec![
                "/vault/environments".into(),
                "/vault/environments/<id>".into(),
            ],
        },
        AvailableView {
            path: "/c/<session_id>".into(),
            title: "Chat".into(),
            detail_templates: vec!["/c/<session_id>".into()],
        },
    ]
}

const VALID_EXACT_PATHS: &[&str] = &[
    "/new",
    "/attention",
    "/activity",
    "/agents",
    "/agents/new",
    "/projects",
    "/tasks",
    "/tasks/graph",
    "/routines",
    "/routines/new",
    "/graphs",
    "/autoresearch",
    "/autoresearch/new",
    "/artifacts",
    "/knowledge",
    "/skills",
    "/notes",
    "/whiteboards",
    "/decks",
    "/terminals",
    "/notebooks",
    "/meetings",
    "/meetings/new",
    "/meetings/briefs",
    "/secrets",
    "/vault",
    "/vault/environments",
    "/costs",
    "/search",
    "/settings",
    "/library",
    "/tools",
];

fn split_pathname_suffix(trimmed: &str) -> (&str, &str) {
    match trimmed.find(['?', '#']) {
        Some(idx) => {
            let raw = &trimmed[..idx];
            let clean = if raw.len() > 1 && raw.ends_with('/') {
                &raw[..raw.len() - 1]
            } else {
                raw
            };
            (clean, &trimmed[idx..])
        }
        None => {
            let clean = if trimmed.len() > 1 && trimmed.ends_with('/') {
                &trimmed[..trimmed.len() - 1]
            } else {
                trimmed
            };
            (clean, "")
        }
    }
}

/// If `raw` is a chat session route (`/c/<id>`, `/sessions/<id>`, or `/session/<id>`, with optional
/// trailing `/` and `?query`/`#hash`), returns the decoded session id; else `None`.
/// Mirrors `parseSessionViewPath` in `crates/desktop/ui/src/lib/deep-links.ts`.
pub fn parse_session_view_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let (pathname, _) = split_pathname_suffix(trimmed);
    let rest = pathname
        .strip_prefix("/c/")
        .or_else(|| pathname.strip_prefix("/sessions/"))
        .or_else(|| pathname.strip_prefix("/session/"))?;
    if rest.is_empty() || rest.contains('/') {
        return None;
    }
    Some(lib_tiles::decode_uri_component(rest))
}

fn is_story_segment(seg: &str) -> bool {
    let Some(rest) = seg.strip_prefix("st-") else {
        return false;
    };
    let (id_part, ed_part) = match rest.split_once('@') {
        Some((a, b)) => (a, Some(b)),
        None => (rest, None),
    };
    if id_part.is_empty()
        || !id_part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return false;
    }
    match ed_part {
        Some(ed) => !ed.is_empty() && ed.bytes().all(|b| b.is_ascii_digit()),
        None => true,
    }
}

fn is_item_segment(seg: &str) -> bool {
    let Some(rest) = seg.strip_prefix("it-") else {
        return false;
    };
    !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn matches_param_pattern(pathname: &str) -> bool {
    let Some(stripped) = pathname.strip_prefix('/') else {
        return false;
    };
    let parts: Vec<&str> = stripped.split('/').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return false;
    }
    match parts.as_slice() {
        // `/knowledge/.+` (one or more non-empty segments)
        ["knowledge", rest @ ..] if !rest.is_empty() => true,
        // Single-param routes `/<head>/<param>`
        [
            "projects"
            | "tasks"
            | "notebooks"
            | "notes"
            | "agents"
            | "routines"
            | "graphs"
            | "meetings"
            | "autoresearch"
            | "whiteboards"
            | "decks"
            | "terminals"
            | "artifacts"
            | "attention"
            | "skills"
            | "sources"
            | "settings",
            _,
        ] => true,
        // Two-segment nested routes
        ["agents" | "routines" | "terminal", _, _] => true,
        ["vault" | "settings", "environments", _] => true,
        ["tile", "plugin", _] => true,
        // Front-page deck subpaths: `/decks/<deck>/(editions|stories|items)/<target>`
        ["decks", _, "editions", n] => !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()),
        ["decks", _, "stories", st] => is_story_segment(st),
        ["decks", _, "items", it] => is_item_segment(it),
        _ => false,
    }
}

fn strip_citation_checksum(query: &str) -> &str {
    if let Some(hex) = query.strip_prefix("?s=")
        && hex.len() == 8
        && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        ""
    } else {
        query
    }
}

fn build_item_route(id: &str, raw_query: &str, raw_hash: &str) -> String {
    let cleaned = strip_citation_checksum(raw_query);
    let q_body = cleaned.strip_prefix('?').unwrap_or(cleaned);
    let mut explicit_view: Option<String> = None;
    let mut extras: Vec<(&str, &str)> = Vec::new();
    if !q_body.is_empty() {
        for pair in q_body.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if k == "view" {
                let decoded = lib_tiles::decode_uri_component(v);
                if !decoded.trim().is_empty() {
                    explicit_view = Some(decoded);
                }
            } else if k != "item" {
                extras.push((k, v));
            }
        }
    }
    let view = explicit_view.unwrap_or_else(|| "items".to_owned());
    let mut qs = format!(
        "view={}&item={}",
        lib_tiles::encode_uri_component(&view),
        lib_tiles::encode_uri_component(id)
    );
    for (k, v) in extras {
        qs.push('&');
        qs.push_str(k);
        qs.push('=');
        qs.push_str(v);
    }
    format!("/tasks?{qs}{raw_hash}")
}

/// Validate a candidate view path against the app's known routes so agents never open a 404 pane.
/// Normalizes chat session aliases (`/sessions/<id>`, `/session/<id>`) to canonical `/c/<id>`
/// and `/items/<id>` to `/tasks?view=items&item=<id>`.
/// Mirrors `validateViewPath` in `crates/desktop/ui/src/lib/deep-links.ts`.
pub fn validate_view_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let reject = || Err(format!("unknown view path '{raw}'; {UNKNOWN_VIEW_HINT}"));

    if trimmed.is_empty()
        || trimmed.len() > MAX_DEEP_LINK_CHARS
        || !trimmed.starts_with('/')
        || trimmed.starts_with("//")
        || trimmed.contains("..")
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return reject();
    }

    let (pathname, suffix) = split_pathname_suffix(trimmed);

    // Chat session routes (`/c/<id>`, `/sessions/<id>`, `/session/<id>`).
    if let Some(rest) = pathname
        .strip_prefix("/c/")
        .or_else(|| pathname.strip_prefix("/sessions/"))
        .or_else(|| pathname.strip_prefix("/session/"))
        && !rest.is_empty()
        && !rest.contains('/')
    {
        return Ok(format!("/c/{rest}{suffix}"));
    }

    // Item route (`/items/<id>`).
    if let Some(rest) = pathname.strip_prefix("/items/")
        && !rest.is_empty()
        && !rest.contains('/')
    {
        let id = lib_tiles::decode_uri_component(rest);
        let (raw_query, raw_hash) = match suffix.find('#') {
            Some(h) => (&suffix[..h], &suffix[h..]),
            None => (suffix, ""),
        };
        return Ok(build_item_route(&id, raw_query, raw_hash));
    }

    if VALID_EXACT_PATHS.contains(&pathname) || matches_param_pattern(pathname) {
        return Ok(format!("{pathname}{suffix}"));
    }

    reject()
}

/// Derive a human-readable pane title for an app route path (with optional explicit override).
/// Mirrors `viewTitle` in `crates/desktop/ui/src/lib/view-title.ts`.
pub fn view_title(path: &str, explicit: Option<&str>) -> String {
    if let Some(t) = explicit.map(str::trim).filter(|t| !t.is_empty()) {
        return t.to_owned();
    }
    let trimmed = path.trim();
    let normalized = if trimmed.is_empty() {
        "/".to_owned()
    } else if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("/{trimmed}")
    };
    let (pathname, _) = split_pathname_suffix(&normalized);
    let pathname = if pathname.is_empty() { "/" } else { pathname };

    // Exact table from `crates/desktop/ui/src/lib/view-title.ts` (`ROUTE_TITLES`).
    const ROUTE_TITLES: &[(&str, &str)] = &[
        ("/meetings/new", "Meeting"),
        ("/projects", "Projects"),
        ("/tasks", "Tasks"),
        ("/notebooks", "Notebooks"),
        ("/notes", "Notes"),
        ("/agents", "Agents"),
        ("/routines", "Routines"),
        ("/graphs", "Graphs"),
        ("/meetings", "Meetings"),
        ("/knowledge", "Knowledge"),
        ("/skills", "Skills"),
        ("/artifacts", "Artifacts"),
        ("/archives", "Web archive"),
        ("/whiteboards", "Whiteboards"),
        ("/decks", "Decks"),
        ("/terminals", "Terminals"),
        ("/terminal", "Terminal"),
        ("/autoresearch", "Autoresearch"),
        ("/attention", "Inbox"),
        ("/activity", "Activity"),
        ("/agent-graph", "Agent graph"),
        ("/costs", "Costs"),
        ("/settings", "Settings"),
        ("/secrets", "Vault"),
        ("/vault/environments", "Environments"),
        ("/vault", "Vault"),
        ("/search", "Search"),
        ("/library", "Library"),
        ("/tools", "Tools"),
        ("/sources", "Source"),
        ("/c", "Chat"),
        ("/sessions", "Chat"),
        ("/session", "Chat"),
    ];

    for (prefix, title) in ROUTE_TITLES {
        if pathname == *prefix || pathname.starts_with(&format!("{prefix}/")) {
            return (*title).to_owned();
        }
    }

    let Some(seg) = pathname.split('/').find(|s| !s.is_empty()) else {
        return "View".to_owned();
    };
    title_case_segment(seg)
}

fn title_case_segment(seg: &str) -> String {
    let decoded = lib_tiles::decode_uri_component(seg).replace(['-', '_'], " ");
    let mut chars = decoded.chars();
    match chars.next() {
        Some(first) => {
            let mut out = first.to_uppercase().to_string();
            out.push_str(chars.as_str());
            out
        }
        None => "View".into(),
    }
}

/// Format the currently active app route string for `serialize_layout`.
pub fn active_route_string(s: &State) -> String {
    match &s.route {
        Route::NewChat => "/new".into(),
        Route::Session(id) => format!("/c/{}", lib_tiles::encode_uri_component(id)),
        Route::View(path) => path.clone(),
    }
}

/// Convert a wire `PanePlacement` into the adapter's `lib_panes::PanePlacement`.
fn from_wire_placement(p: WirePanePlacement) -> lib_panes::PanePlacement {
    match p {
        WirePanePlacement::Beside => lib_panes::PanePlacement::Beside,
        WirePanePlacement::Left => lib_panes::PanePlacement::Left,
        WirePanePlacement::Right => lib_panes::PanePlacement::Right,
        WirePanePlacement::Top => lib_panes::PanePlacement::Top,
        WirePanePlacement::Bottom => lib_panes::PanePlacement::Bottom,
        WirePanePlacement::Tab => lib_panes::PanePlacement::Tab,
        WirePanePlacement::Replace => lib_panes::PanePlacement::Replace,
    }
}

/// Convert a wire `PaneEdge` into the adapter's `lib_panes::PanePlacement`.
fn from_wire_edge(e: WirePaneEdge) -> lib_panes::PanePlacement {
    match e {
        WirePaneEdge::Left => lib_panes::PanePlacement::Left,
        WirePaneEdge::Right => lib_panes::PanePlacement::Right,
        WirePaneEdge::Top => lib_panes::PanePlacement::Top,
        WirePaneEdge::Bottom => lib_panes::PanePlacement::Bottom,
        WirePaneEdge::Tab | WirePaneEdge::Center => lib_panes::PanePlacement::Tab,
    }
}

/// Check whether `session` is permitted to mutate panes in the currently active Space
/// (matching the Space boundary guard in `crates/desktop/ui/src/lib/layout-agent.ts`).
fn session_outside_active_space(s: &State, session: &str) -> Option<String> {
    if session.is_empty() || s.pickers.active_lens_id == MAIN_ID {
        return None;
    }
    let active_lens = s
        .pickers
        .lenses
        .iter()
        .find(|l| l.id == s.pickers.active_lens_id)?;
    let projects = active_lens.projects.as_ref()?;
    let sess = s
        .sidebar
        .store
        .index
        .get(session, &s.sidebar.store.sessions)
        .or_else(|| s.sidebar.store.sessions.iter().find(|row| row.id == session))?;
    let sess_project = sess
        .project
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let inside = match sess_project {
        Some(p) => projects.iter().any(|member| member == p),
        None => false,
    };
    if inside {
        None
    } else {
        Some(format!(
            "session '{session}' is outside active Space '{}'",
            active_lens.name
        ))
    }
}

fn is_harness_wide_path(path: &str) -> bool {
    let pathname = path.split(['?', '#']).next().unwrap_or("");
    const PREFIXES: &[&str] = &[
        "/settings",
        "/attention",
        "/costs",
        "/agents",
        "/routines",
        "/knowledge",
        "/skills",
        "/search",
        "/secrets",
        "/vault",
        "/activity",
        "/library",
        "/tools",
    ];
    PREFIXES
        .iter()
        .any(|p| pathname == *p || pathname.starts_with(&format!("{p}/")))
}

fn resolve_target_project(s: &State, path: &str, calling_session: &str) -> Option<String> {
    if let Some(sid) = parse_session_view_path(path) {
        if let Some(sess) = s
            .sidebar
            .store
            .index
            .get(&sid, &s.sidebar.store.sessions)
            .or_else(|| s.sidebar.store.sessions.iter().find(|row| row.id == sid))
        {
            return sess
                .project
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_owned);
        }
    }
    if !calling_session.is_empty() {
        if let Some(sess) = s
            .sidebar
            .store
            .index
            .get(calling_session, &s.sidebar.store.sessions)
            .or_else(|| {
                s.sidebar
                    .store
                    .sessions
                    .iter()
                    .find(|row| row.id == calling_session)
            })
        {
            return sess
                .project
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_owned);
        }
    }
    None
}

/// Execute a wire [`WireLayoutOp`] on `s` and return a wire [`WireAnswer`].
pub fn apply_wire_layout_op(
    s: &mut State,
    op: &WireLayoutOp,
    calling_session: &str,
    tx: &mut Tx,
) -> WireAnswer {
    let route = active_route_string(s);

    // `OpenView` follows `executeOpenView` cross-space semantics from `lib/layout-agent.ts`:
    // 1. Harness-wide paths open directly in the active Space even if caller is in another Space.
    // 2. If target is outside the active Space:
    //    - uniquely owned by another active Space -> switch to that Space and open there (`switched_space`)
    //    - otherwise -> Peek in the current workspace without failing `not_in_active_space`.
    if let WireLayoutOp::OpenView {
        focus,
        path,
        placement,
        target,
        title,
    } = op
    {
        let normalized_path = match validate_view_path(path) {
            Ok(p) => p,
            Err(reason) => return WireAnswer::Failed { reason },
        };
        let resolved_title = view_title(&normalized_path, title.as_deref());
        let caller_outside = session_outside_active_space(s, calling_session).is_some();

        if is_harness_wide_path(&normalized_path) {
            let anchor = if caller_outside || calling_session.is_empty() {
                None
            } else {
                Some(calling_session)
            };
            let ans = lib_panes::apply_open_view_op(
                s,
                &normalized_path,
                Some(&resolved_title),
                placement.map(from_wire_placement),
                target.as_deref(),
                focus.unwrap_or(false),
                anchor,
                tx,
            );
            return if ans.ok {
                WireAnswer::Done { result: ans.layout }
            } else {
                WireAnswer::Failed {
                    reason: ans.error.unwrap_or_else(|| "open_view failed".into()),
                }
            };
        }

        if caller_outside {
            let proj = resolve_target_project(s, &normalized_path, calling_session);
            let matching_spaces: Vec<String> = if let Some(ref p) = proj {
                s.pickers
                    .lenses
                    .iter()
                    .filter(|l| {
                        !l.archived
                            && l.id != MAIN_ID
                            && l.projects
                                .as_ref()
                                .is_some_and(|ps| ps.iter().any(|m| m == p))
                    })
                    .map(|l| l.id.clone())
                    .collect()
            } else {
                Vec::new()
            };

            if matching_spaces.len() == 1 {
                let target_space = matching_spaces[0].clone();
                crate::sidebar::workspaces::switch_space(s, &target_space, tx);
                let ans = lib_panes::apply_open_view_op(
                    s,
                    &normalized_path,
                    Some(&resolved_title),
                    placement.map(from_wire_placement),
                    target.as_deref(),
                    focus.unwrap_or(false),
                    None,
                    tx,
                );
                if ans.ok {
                    let mut res_val = ans.layout;
                    if let Some(obj) = res_val.as_object_mut() {
                        obj.insert(
                            "switched_space".into(),
                            serde_json::Value::String(target_space),
                        );
                    }
                    return WireAnswer::Done { result: res_val };
                }
                return WireAnswer::Failed {
                    reason: ans.error.unwrap_or_else(|| "open_view failed".into()),
                };
            }

            // Cross-space Peek: open in active workspace without switching Spaces and report `peeked: true`.
            let _ = lib_panes::apply_open_view_op(
                s,
                &normalized_path,
                Some(&resolved_title),
                placement.map(from_wire_placement),
                target.as_deref(),
                focus.unwrap_or(false),
                None,
                tx,
            );
            return WireAnswer::Done {
                result: serde_json::json!({
                    "pane": "peek",
                    "path": normalized_path,
                    "title": resolved_title,
                    "reused": false,
                    "peeked": true,
                }),
            };
        }

        let ans = lib_panes::apply_open_view_op(
            s,
            &normalized_path,
            Some(&resolved_title),
            placement.map(from_wire_placement),
            target.as_deref(),
            focus.unwrap_or(false),
            if calling_session.is_empty() {
                None
            } else {
                Some(calling_session)
            },
            tx,
        );
        return if ans.ok {
            WireAnswer::Done { result: ans.layout }
        } else {
            WireAnswer::Failed {
                reason: ans.error.unwrap_or_else(|| "open_view failed".into()),
            }
        };
    }

    if !matches!(op, WireLayoutOp::List)
        && let Some(_reason) = session_outside_active_space(s, calling_session)
    {
        return WireAnswer::Failed {
            reason: "not_in_active_space".into(),
        };
    }

    match op {
        WireLayoutOp::List => WireAnswer::Done {
            result: lib_panes::serialize_layout(s, &route),
        },
        WireLayoutOp::OpenView { .. } => unreachable!(),
        WireLayoutOp::Close { pane } => {
            let ans = lib_panes::apply_layout_op(
                s,
                lib_panes::LayoutOp::Close {
                    pane_id: pane.clone(),
                },
                tx,
            );
            if ans.ok {
                WireAnswer::Done { result: ans.layout }
            } else {
                WireAnswer::Failed {
                    reason: ans.error.unwrap_or_else(|| "close failed".into()),
                }
            }
        }
        WireLayoutOp::Focus { pane } => {
            let ans = lib_panes::apply_layout_op(
                s,
                lib_panes::LayoutOp::Focus {
                    pane_id: pane.clone(),
                },
                tx,
            );
            if ans.ok {
                WireAnswer::Done { result: ans.layout }
            } else {
                WireAnswer::Failed {
                    reason: ans.error.unwrap_or_else(|| "focus failed".into()),
                }
            }
        }
        WireLayoutOp::Move { edge, pane, target } => {
            let ans = lib_panes::apply_layout_op(
                s,
                lib_panes::LayoutOp::Move {
                    pane_id: pane.clone(),
                    target_pane_id: target.clone(),
                    edge: from_wire_edge(*edge),
                },
                tx,
            );
            if ans.ok {
                WireAnswer::Done { result: ans.layout }
            } else {
                WireAnswer::Failed {
                    reason: ans.error.unwrap_or_else(|| "move failed".into()),
                }
            }
        }
        WireLayoutOp::Resize { pane, share } => {
            let ans = lib_panes::apply_layout_op(
                s,
                lib_panes::LayoutOp::Resize {
                    pane_id: pane.clone(),
                    share: *share,
                },
                tx,
            );
            if ans.ok {
                WireAnswer::Done { result: ans.layout }
            } else {
                WireAnswer::Failed {
                    reason: ans.error.unwrap_or_else(|| "resize failed".into()),
                }
            }
        }
    }
}

/// Top-level event handler called from `crate::panes::on_event` for every incoming
/// `subscribe_events` notification. Handles `ArtifactLayoutCommandRequested` and
/// `ArtifactLayoutCommandResolved` (answering via `answer_layout_command`).
pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    match ev {
        wire::Event::ArtifactLayoutCommandResolved(resolved) => {
            if let Ok(mut set) = handled_calls().lock() {
                set.remove(&resolved.id);
            }
        }
        wire::Event::ArtifactLayoutCommandRequested(req) => {
            let should_handle = if let Ok(mut set) = handled_calls().lock() {
                set.insert(req.id.clone())
            } else {
                true
            };
            if !should_handle {
                return;
            }
            let answer = apply_wire_layout_op(s, &req.op, &req.session, tx);
            s.rpc.fire::<AnswerLayoutCommand>((
                req.id.clone(),
                answer,
                if req.session.is_empty() {
                    None
                } else {
                    Some(req.session.clone())
                },
            ));
        }
        _ => {}
    }
}
