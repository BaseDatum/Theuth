//! Unified route parser & dispatcher for every Library, Vault, and Viewer path, shared by:
//! - top-level `Route::View(path)` in `crate::app::view`
//! - per-tile memory router in `crate::panes::tiles::kinds::view`
//! - secondary pop-out windows (`PopoutTarget::Tile`)
//!
//! Ports the route table of `crates/desktop/ui/src/components/tiles/kinds/view.tsx` and
//! `routes/{library,artifacts*,notes*,knowledge*,notebooks*,sources_*,skills*,tools,archives*,
//! terminals*,terminal*,meetings*,secrets,vault*,whiteboards*,decks*,ask_*}.tsx`.
//!
//! Owned by lane `library-core`.

use rune::{Cx, El, Tx, col, text};

use crate::app::State;
use crate::panes::TileId;
use crate::theme::{text_sm, tok, weight};

/// Hosting context passed to every route renderer so a screen knows whether it owns the full
/// main window, lives inside a Trellis `TileFrame`, or is popped out alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewHost {
    FullWindow,
    Tile {
        tile_id: TileId,
        host_session: String,
        is_first_panel: bool,
        tiled: bool,
    },
}

impl ViewHost {
    pub fn is_tiled(&self) -> bool {
        matches!(self, Self::Tile { tiled: true, .. })
    }

    pub fn host_session(&self) -> Option<&str> {
        match self {
            Self::FullWindow => None,
            Self::Tile { host_session, .. } if !host_session.is_empty() => {
                Some(host_session.as_str())
            }
            Self::Tile { .. } => None,
        }
    }
}

/// Parsed typed route for every in-scope library and viewer path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LibraryRoute {
    Library { query: Option<String> },
    Tools { tab: Option<String>, session: Option<String> },
    Skills { name: Option<String>, session: Option<String> },
    Secrets { tab: String },
    ArtifactsList,
    ArtifactDetail { call_id: String },
    WebArchive { archive_id: String, snapshot_id: Option<String> },
    NotesList,
    NoteDetail { doc_id: String, edit: bool, notebook_id: Option<String> },
    Knowledge { path: Option<String> },
    NotebooksList,
    NotebookDetail { notebook_id: String },
    SourceDetail { source_id: String },
    AskSession { session_id: String },
    TerminalsList,
    TerminalHistory { record_id: String, hash: Option<String> },
    NodeTerminal { engine: String, shell: String },
    MeetingsList,
    MeetingDetail { meeting_id: String },
    MeetingNew,
    MeetingBriefs,
    WhiteboardsList,
    WhiteboardDetail { doc_id: String },
    DecksList,
    DeckDetail { deck_id: String, anchor: Option<String> },
    FrontPage { anchor: Option<String> },
    Unknown { path: String },
}

/// Parse any normalized or raw route URL (including `?query` and `#hash`) into a [`LibraryRoute`].
pub fn parse_view_path(raw: &str) -> LibraryRoute {
    let trimmed = raw.trim();
    let (path_and_query, hash) = match trimmed.split_once('#') {
        Some((l, r)) => (l, Some(r.to_string())),
        None => (trimmed, None),
    };
    let (path_raw, query_str) = match path_and_query.split_once('?') {
        Some((l, r)) => (l, Some(r)),
        None => (path_and_query, None),
    };
    let path = crate::panes::tiles::open::normalize_view_path(path_raw);
    let q = |key: &str| -> Option<String> {
        let qs = query_str?;
        for pair in qs.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if k == key && !v.is_empty() {
                return Some(v.to_string());
            }
        }
        None
    };

    if path == "/library" {
        return LibraryRoute::Library { query: q("q") };
    }
    if path == "/tools" || path.starts_with("/tools/") {
        return LibraryRoute::Tools {
            tab: path.strip_prefix("/tools/").map(str::to_owned).or_else(|| q("tab")),
            session: q("session"),
        };
    }
    if path == "/skills" {
        return LibraryRoute::Skills { name: None, session: q("session") };
    }
    if let Some(name) = path.strip_prefix("/skills/") {
        return LibraryRoute::Skills {
            name: Some(name.to_owned()),
            session: q("session"),
        };
    }
    if path == "/secrets" || path == "/vault" {
        return LibraryRoute::Secrets { tab: "secrets".into() };
    }
    if path == "/vault/environments" {
        return LibraryRoute::Secrets { tab: "environments".into() };
    }
    if path == "/artifacts" {
        return LibraryRoute::ArtifactsList;
    }
    if let Some(call_id) = path.strip_prefix("/artifacts/") {
        return LibraryRoute::ArtifactDetail { call_id: call_id.to_owned() };
    }
    if let Some(archive_id) = path.strip_prefix("/archives/") {
        return LibraryRoute::WebArchive {
            archive_id: archive_id.to_owned(),
            snapshot_id: q("snapshot"),
        };
    }
    if path == "/notes" || path == "/docs" {
        return LibraryRoute::NotesList;
    }
    if let Some(id) = path.strip_prefix("/notes/").or_else(|| path.strip_prefix("/docs/")) {
        return LibraryRoute::NoteDetail {
            doc_id: id.to_owned(),
            edit: q("edit").as_deref() == Some("1") || q("edit").as_deref() == Some("true"),
            notebook_id: q("nb"),
        };
    }
    if path == "/knowledge" {
        return LibraryRoute::Knowledge { path: None };
    }
    if let Some(kpath) = path.strip_prefix("/knowledge/") {
        return LibraryRoute::Knowledge { path: Some(kpath.to_owned()) };
    }
    if path == "/notebooks" {
        return LibraryRoute::NotebooksList;
    }
    if let Some(id) = path.strip_prefix("/notebooks/") {
        return LibraryRoute::NotebookDetail { notebook_id: id.to_owned() };
    }
    if let Some(id) = path.strip_prefix("/sources/") {
        return LibraryRoute::SourceDetail { source_id: id.to_owned() };
    }
    if let Some(id) = path.strip_prefix("/ask/") {
        return LibraryRoute::AskSession { session_id: id.to_owned() };
    }
    if path == "/terminals" {
        return LibraryRoute::TerminalsList;
    }
    if let Some(id) = path.strip_prefix("/terminals/") {
        return LibraryRoute::TerminalHistory { record_id: id.to_owned(), hash };
    }
    if let Some(rest) = path.strip_prefix("/terminal/")
        && let Some((engine, shell)) = rest.split_once('/')
    {
        return LibraryRoute::NodeTerminal {
            engine: engine.to_owned(),
            shell: shell.to_owned(),
        };
    }
    if path == "/meetings" {
        return LibraryRoute::MeetingsList;
    }
    if path == "/meetings/new" {
        return LibraryRoute::MeetingNew;
    }
    if path == "/meetings/briefs" {
        return LibraryRoute::MeetingBriefs;
    }
    if let Some(id) = path.strip_prefix("/meetings/") {
        return LibraryRoute::MeetingDetail { meeting_id: id.to_owned() };
    }
    if path == "/whiteboards" || path == "/whiteboard" {
        return LibraryRoute::WhiteboardsList;
    }
    if let Some(id) = path
        .strip_prefix("/whiteboards/")
        .or_else(|| path.strip_prefix("/whiteboard/"))
    {
        return LibraryRoute::WhiteboardDetail { doc_id: id.to_owned() };
    }
    if path == "/decks" {
        return LibraryRoute::DecksList;
    }
    if path == "/frontpage" {
        return LibraryRoute::FrontPage { anchor: hash };
    }
    if let Some(rest) = path.strip_prefix("/decks/") {
        let (deck_id, anchor) = match rest.split_once('/') {
            Some((id, a)) => (id.to_owned(), Some(a.to_owned())),
            None => (rest.to_owned(), hash),
        };
        return LibraryRoute::DeckDetail { deck_id, anchor };
    }
    LibraryRoute::Unknown { path }
}

/// Trigger lazy data loads / subscriptions when entering `route`.
pub fn on_route_enter(s: &mut State, route: &LibraryRoute, tx: &mut Tx) {
    match route {
        LibraryRoute::Library { .. } => crate::library::items::ensure_loaded(s),
        LibraryRoute::Tools { .. } => crate::library::tools::ensure_loaded(s),
        LibraryRoute::Skills { name, .. } => crate::library::skills::ensure_loaded(s, name.as_deref()),
        LibraryRoute::Secrets { .. } => crate::viewers::secrets::ensure_loaded(s),
        LibraryRoute::ArtifactsList => crate::viewers::artifacts::ensure_list_loaded(s),
        LibraryRoute::ArtifactDetail { call_id } => crate::viewers::artifacts::ensure_loaded(s, call_id),
        LibraryRoute::WebArchive { archive_id, snapshot_id } => {
            crate::viewers::webarchive::ensure_loaded(s, archive_id, snapshot_id.as_deref())
        }
        LibraryRoute::NotesList => crate::viewers::notes::ensure_list_loaded(s),
        LibraryRoute::NoteDetail { doc_id, .. } => crate::viewers::notes::ensure_loaded(s, doc_id, tx),
        LibraryRoute::Knowledge { path } => crate::viewers::knowledge::ensure_loaded(s, path.as_deref()),
        LibraryRoute::NotebooksList => crate::viewers::notebooks::ensure_list_loaded(s),
        LibraryRoute::NotebookDetail { notebook_id } => {
            crate::viewers::notebooks::ensure_loaded(s, notebook_id)
        }
        LibraryRoute::SourceDetail { source_id } => crate::viewers::sources::ensure_loaded(s, source_id),
        LibraryRoute::AskSession { session_id } => crate::viewers::notebooks::ensure_ask_loaded(s, session_id),
        LibraryRoute::TerminalsList => crate::viewers::terminals::ensure_list_loaded(s),
        LibraryRoute::TerminalHistory { record_id, .. } => {
            crate::viewers::terminals::ensure_history_loaded(s, record_id)
        }
        LibraryRoute::NodeTerminal { engine, shell } => {
            crate::viewers::terminals::ensure_node_terminal(s, engine, shell, tx)
        }
        LibraryRoute::MeetingsList | LibraryRoute::MeetingNew | LibraryRoute::MeetingBriefs => {
            crate::viewers::meetings::ensure_list_loaded(s)
        }
        LibraryRoute::MeetingDetail { meeting_id } => {
            crate::viewers::meetings::ensure_loaded(s, meeting_id)
        }
        LibraryRoute::WhiteboardsList => crate::whiteboard::ensure_list_loaded(s),
        LibraryRoute::WhiteboardDetail { doc_id } => crate::whiteboard::ensure_loaded(s, doc_id, tx),
        LibraryRoute::DecksList => crate::deck::ensure_list_loaded(s),
        LibraryRoute::DeckDetail { deck_id, .. } => crate::deck::ensure_loaded(s, deck_id, tx),
        LibraryRoute::FrontPage { .. } => crate::deck::ensure_frontpage_loaded(s, tx),
        LibraryRoute::Unknown { .. } => {}
    }
}

/// Render any [`LibraryRoute`] in either full-window or Trellis-tile host context.
pub fn view_route(s: &State, cx: &mut Cx<State>, route: &LibraryRoute, host: &ViewHost) -> El {
    match route {
        LibraryRoute::Library { .. } => crate::library::unified_library::view(s, cx, host),
        LibraryRoute::Tools { tab, session } => {
            crate::library::tools::view(s, cx, tab.as_deref(), session.as_deref(), host)
        }
        LibraryRoute::Skills { name, session } => {
            crate::library::skills::view(s, cx, name.as_deref(), session.as_deref(), host)
        }
        LibraryRoute::Secrets { tab } => crate::viewers::secrets::view(s, cx, tab, host),
        LibraryRoute::ArtifactsList => crate::viewers::artifacts::view_list(s, cx, host),
        LibraryRoute::ArtifactDetail { call_id } => {
            crate::viewers::artifacts::view_detail(s, cx, call_id, host)
        }
        LibraryRoute::WebArchive { archive_id, snapshot_id } => {
            crate::viewers::webarchive::view(s, cx, archive_id, snapshot_id.as_deref(), host)
        }
        LibraryRoute::NotesList => crate::viewers::notes::view_list(s, cx, host),
        LibraryRoute::NoteDetail { doc_id, edit, notebook_id } => {
            crate::viewers::notes::view_detail(s, cx, doc_id, *edit, notebook_id.as_deref(), host)
        }
        LibraryRoute::Knowledge { path } => {
            crate::viewers::knowledge::view(s, cx, path.as_deref(), host)
        }
        LibraryRoute::NotebooksList => crate::viewers::notebooks::view_list(s, cx, host),
        LibraryRoute::NotebookDetail { notebook_id } => {
            crate::viewers::notebooks::view_detail(s, cx, notebook_id, host)
        }
        LibraryRoute::SourceDetail { source_id } => {
            crate::viewers::sources::view_detail(s, cx, source_id, host)
        }
        LibraryRoute::AskSession { session_id } => {
            crate::viewers::notebooks::view_ask(s, cx, session_id, host)
        }
        LibraryRoute::TerminalsList => crate::viewers::terminals::view_list(s, cx, host),
        LibraryRoute::TerminalHistory { record_id, hash } => {
            crate::viewers::terminals::view_history(s, cx, record_id, hash.as_deref(), host)
        }
        LibraryRoute::NodeTerminal { engine, shell } => {
            crate::viewers::terminals::view_node_terminal(s, cx, engine, shell, host)
        }
        LibraryRoute::MeetingsList => crate::viewers::meetings::view_list(s, cx, host),
        LibraryRoute::MeetingDetail { meeting_id } => {
            crate::viewers::meetings::view_detail(s, cx, meeting_id, host)
        }
        LibraryRoute::MeetingNew => crate::viewers::meetings::view_new(s, cx, host),
        LibraryRoute::MeetingBriefs => crate::viewers::meetings::view_briefs(s, cx, host),
        LibraryRoute::WhiteboardsList => crate::whiteboard::view_list(s, cx, host),
        LibraryRoute::WhiteboardDetail { doc_id } => {
            crate::whiteboard::view_detail(s, cx, doc_id, host)
        }
        LibraryRoute::DecksList => crate::deck::view_list(s, cx, host),
        LibraryRoute::DeckDetail { deck_id, anchor } => {
            crate::deck::view_detail(s, cx, deck_id, anchor.as_deref(), host)
        }
        LibraryRoute::FrontPage { anchor } => {
            crate::deck::view_frontpage(s, cx, anchor.as_deref(), host)
        }
        LibraryRoute::Unknown { path } => {
            let t = tok(cx);
            col()
                .key(format!("library/unknown/{path}"))
                .w_full()
                .h_full()
                .center()
                .padding(24.0)
                .child(
                    text(format!("Unknown route: {path}"))
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_tertiary),
                )
        }
    }
}

/// Open a library/viewer route either in a Trellis pane (`open_in_pane = true`), inside the
/// current `ViewHost::Tile`'s navigation stack, or as `Route::View(path)` in the main window.
pub fn navigate_in_host(s: &mut State, host: &ViewHost, path: &str, tx: &mut Tx) {
    let norm = crate::panes::tiles::open::normalize_view_path(path);
    match host {
        ViewHost::FullWindow => crate::app::navigate_view(s, norm, tx),
        ViewHost::Tile { tile_id, .. } => {
            let stack = s.library.view_tile_history.entry(tile_id.clone()).or_default();
            if stack.last().map(String::as_str) != Some(norm.as_str()) {
                stack.push(norm.clone());
            }
            if let Some(tile) = s.panes.tiles.get_mut(tile_id) {
                tile.props = serde_json::json!({ "path": norm });
            }
            let parsed = parse_view_path(&norm);
            on_route_enter(s, &parsed, tx);
        }
    }
}
