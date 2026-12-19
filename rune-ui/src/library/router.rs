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

use crate::app::{Route, State};
use crate::library::filter::{LibrarySort, parse_filter_input};
use crate::library::origin::{
    clear_origin, has_library_origin_param, library_return_search, mark_library_opened, moved_tab,
    remember_library_return, set_origin, format_library_return_path,
};
use crate::library::sources_registry::resolve_type_alias;
use crate::panes::TileId;
use crate::panes::lib_tiles::{set_tile_props, set_tile_title as panes_set_tile_title};
use crate::panes::tiles::open::{normalize_view_path, open_view_from_card, talk_pane_to_keep};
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

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decode percent-encoded URL components (`plus_as_space = true` for query values, `false` for paths).
fn percent_decode(raw: &str, plus_as_space: bool) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if plus_as_space && bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

/// Extract a query parameter by key from a raw URL (decoded).
pub fn query_param(raw: &str, key: &str) -> Option<String> {
    let before_hash = raw.split('#').next().unwrap_or(raw);
    let (_, qs) = before_hash.split_once('?')?;
    for pair in qs.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == key && !v.is_empty() {
            return Some(percent_decode(v, true));
        }
    }
    None
}

/// Parse any normalized or raw route URL (including `?query` and `#hash`) into a [`LibraryRoute`].
pub fn parse_view_path(raw: &str) -> LibraryRoute {
    let trimmed = raw.trim();
    let (path_and_query, hash) = match trimmed.split_once('#') {
        Some((l, r)) => (l, Some(percent_decode(r, false))),
        None => (trimmed, None),
    };
    let (path_raw, query_str) = match path_and_query.split_once('?') {
        Some((l, r)) => (l, Some(r)),
        None => (path_and_query, None),
    };
    let path = normalize_view_path(path_raw);
    let q = |key: &str| -> Option<String> {
        let qs = query_str?;
        for pair in qs.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if k == key && !v.is_empty() {
                return Some(percent_decode(v, true));
            }
        }
        None
    };

    // Redirect `/settings/<moved>` tabs (`skills`, `secrets`, `environments`) per `moved.ts`.
    if let Some(tab) = path.strip_prefix("/settings/")
        && !tab.contains('/')
        && let Some(dest) = moved_tab(tab)
    {
        return match query_str {
            Some(qs) if !qs.is_empty() => parse_view_path(&format!("{dest}?{qs}")),
            _ => parse_view_path(dest),
        };
    }

    if path == "/library" {
        // Combine optional `?type=<kind>` (e.g. from `/artifacts` redirect) with `?q=`.
        // Secrets are strictly rejected by `resolve_type_alias`.
        let raw_q = q("q");
        let type_prefix = q("type")
            .and_then(|t| resolve_type_alias(&t))
            .map(|ty| format!("type:{}", ty.token()));
        let combined = match (type_prefix, raw_q) {
            (Some(tp), Some(existing)) => {
                if existing
                    .split_whitespace()
                    .any(|seg| seg.eq_ignore_ascii_case(&tp))
                {
                    Some(existing)
                } else {
                    Some(format!("{tp} {existing}"))
                }
            }
            (Some(tp), None) => Some(tp),
            (None, existing) => existing,
        };
        return LibraryRoute::Library { query: combined };
    }
    if path == "/tools" || path.starts_with("/tools/") {
        return LibraryRoute::Tools {
            tab: path
                .strip_prefix("/tools/")
                .map(|s| percent_decode(s, false))
                .or_else(|| q("tab")),
            session: q("session"),
        };
    }
    if path == "/skills" {
        return LibraryRoute::Skills {
            name: None,
            session: q("session"),
        };
    }
    if let Some(name) = path.strip_prefix("/skills/") {
        return LibraryRoute::Skills {
            name: Some(percent_decode(name, false)),
            session: q("session"),
        };
    }
    if path == "/secrets" || path == "/vault" {
        let tab = q("tab").unwrap_or_else(|| "secrets".into());
        return LibraryRoute::Secrets { tab };
    }
    if path == "/vault/environments" || path.starts_with("/vault/environments/") {
        return LibraryRoute::Secrets {
            tab: "environments".into(),
        };
    }
    if path == "/artifacts" {
        return LibraryRoute::ArtifactsList;
    }
    if let Some(call_id) = path.strip_prefix("/artifacts/") {
        return LibraryRoute::ArtifactDetail {
            call_id: percent_decode(call_id, false),
        };
    }
    if let Some(archive_id) = path.strip_prefix("/archives/") {
        return LibraryRoute::WebArchive {
            archive_id: percent_decode(archive_id, false),
            snapshot_id: q("snapshot"),
        };
    }
    if path == "/notes" || path == "/docs" || path == "/boards" {
        return LibraryRoute::NotesList;
    }
    if let Some(id) = path
        .strip_prefix("/notes/")
        .or_else(|| path.strip_prefix("/docs/"))
        .or_else(|| path.strip_prefix("/boards/"))
    {
        return LibraryRoute::NoteDetail {
            doc_id: percent_decode(id, false),
            edit: q("edit").as_deref() == Some("1") || q("edit").as_deref() == Some("true"),
            notebook_id: q("nb"),
        };
    }
    if path == "/knowledge" {
        return LibraryRoute::Knowledge { path: q("path") };
    }
    if let Some(kpath) = path.strip_prefix("/knowledge/") {
        return LibraryRoute::Knowledge {
            path: Some(percent_decode(kpath, false)),
        };
    }
    if path == "/notebooks" {
        return LibraryRoute::NotebooksList;
    }
    if let Some(rest) = path.strip_prefix("/notebooks/") {
        if let Some((_, ask_id)) = rest.split_once("/asks/")
            && !ask_id.is_empty()
        {
            return LibraryRoute::AskSession {
                session_id: percent_decode(ask_id, false),
            };
        }
        return LibraryRoute::NotebookDetail {
            notebook_id: percent_decode(rest, false),
        };
    }
    if let Some(id) = path.strip_prefix("/sources/") {
        return LibraryRoute::SourceDetail {
            source_id: percent_decode(id, false),
        };
    }
    if let Some(id) = path.strip_prefix("/ask/") {
        return LibraryRoute::AskSession {
            session_id: percent_decode(id, false),
        };
    }
    if path == "/terminals" {
        return LibraryRoute::TerminalsList;
    }
    if let Some(id) = path
        .strip_prefix("/terminals/")
        .or_else(|| path.strip_prefix("/terminal-history/"))
    {
        return LibraryRoute::TerminalHistory {
            record_id: percent_decode(id, false),
            hash: hash.or_else(|| q("anchor")),
        };
    }
    if let Some(rest) = path.strip_prefix("/terminal/")
        && let Some((engine, shell)) = rest.split_once('/')
    {
        return LibraryRoute::NodeTerminal {
            engine: percent_decode(engine, false),
            shell: percent_decode(shell, false),
        };
    }
    if path == "/meetings" {
        return LibraryRoute::MeetingsList;
    }
    if path == "/meetings/new" {
        return LibraryRoute::MeetingNew;
    }
    if path == "/meetings/briefs" || path == "/briefs" {
        return LibraryRoute::MeetingBriefs;
    }
    if let Some(id) = path.strip_prefix("/meetings/") {
        return LibraryRoute::MeetingDetail {
            meeting_id: percent_decode(id, false),
        };
    }
    if path == "/whiteboards" || path == "/whiteboard" {
        return LibraryRoute::WhiteboardsList;
    }
    if let Some(id) = path
        .strip_prefix("/whiteboards/")
        .or_else(|| path.strip_prefix("/whiteboard/"))
    {
        return LibraryRoute::WhiteboardDetail {
            doc_id: percent_decode(id, false),
        };
    }
    if path == "/decks" {
        return LibraryRoute::DecksList;
    }
    if path == "/frontpage" {
        return LibraryRoute::FrontPage {
            anchor: hash.or_else(|| q("anchor")).or_else(|| q("section")),
        };
    }
    if let Some(rest) = path.strip_prefix("/decks/") {
        let (deck_id, anchor) = match rest.split_once('/') {
            Some((id, a)) => (
                percent_decode(id, false),
                Some(percent_decode(a, false)),
            ),
            None => (
                percent_decode(rest, false),
                hash.or_else(|| q("anchor")).or_else(|| q("section")),
            ),
        };
        return LibraryRoute::DeckDetail { deck_id, anchor };
    }
    LibraryRoute::Unknown { path }
}

/// Convenience alias matching `CONTRACT.md` prose (`parse_route`).
pub fn parse_route(raw: &str) -> LibraryRoute {
    parse_view_path(raw)
}

/// Detect outer workspace routes (`/c/<session>`, `/new`, `/`) that must escape a nested
/// `TileKind::View` router rather than nesting a Trellis workspace inside a tile
/// (`isOuterRoute` in `components/tiles/kinds/view.tsx`).
fn parse_outer_route(raw: &str) -> Option<Route> {
    let norm = normalize_view_path(raw);
    let clean = norm.split(['?', '#']).next().unwrap_or(&norm);
    if clean == "/" || clean == "/new" {
        return Some(Route::NewChat);
    }
    if let Some(rest) = clean.strip_prefix("/c/") {
        let sid = rest.split('/').next().unwrap_or("");
        if !sid.is_empty() {
            return Some(Route::Session(percent_decode(sid, false)));
        }
    }
    None
}

/// Apply `/library?q=` query parameters (or default empty filter when absent) to
/// `UnifiedLibraryUiState` on route entry, matching React's `filterFromSearch`.
fn apply_library_query_on_enter(s: &mut State, query: Option<&str>) {
    match query {
        Some(q) => {
            let parsed = parse_filter_input(q);
            s.library.ui.tokens = parsed.tokens;
            crate::library::omnibox::set_draft(s, parsed.free_text.clone());
            s.library.ui.free_text = parsed.free_text;
        }
        None => {
            s.library.ui.tokens.clear();
            s.library.ui.free_text.clear();
            crate::library::omnibox::set_draft(s, String::new());
        }
    }
    s.library.ui.selected_index = None;
}

/// Apply optional `?sort=` query parameter when navigating to `/library` (defaults to `Updated`).
fn apply_library_sort_param(s: &mut State, raw: &str) {
    if !matches!(parse_view_path(raw), LibraryRoute::Library { .. }) {
        return;
    }
    s.library.ui.sort = match query_param(raw, "sort").as_deref() {
        Some("name") => LibrarySort::Name,
        Some("type") => LibrarySort::Type,
        _ => LibrarySort::Updated,
    };
}

/// Forward route-specific query/hash parameters (`?sort=`, `?q=`, `?section=`/`?anchor=`,
/// `?nb=`/`?tab=`) to the destination viewer without altering `LibraryRoute`'s public variants.
pub fn apply_route_query_params(
    s: &mut State,
    raw: &str,
    route: &LibraryRoute,
    tx: &mut Tx,
) {
    match route {
        LibraryRoute::Library { .. } => apply_library_sort_param(s, raw),
        LibraryRoute::ArtifactDetail { call_id } => {
            let q = query_param(raw, "q");
            s.viewers.artifacts.search_match_query = q.clone();
            if let Some(ref query) = q {
                crate::viewers::artifacts::ensure_search_match_loaded(s, call_id, query);
            }
        }
        LibraryRoute::NoteDetail { doc_id, .. } => {
            let hash = raw
                .split_once('#')
                .map(|(_, h)| percent_decode(h, false))
                .filter(|h| !h.is_empty());
            if let Some(anchor) = query_param(raw, "anchor")
                .or_else(|| query_param(raw, "section"))
                .or(hash)
            {
                crate::viewers::board::reveal::reveal_anchor(s, doc_id, &anchor, tx);
            }
        }
        LibraryRoute::SourceDetail { source_id } => {
            if let Some(nb) = query_param(raw, "nb") {
                s.viewers
                    .sources
                    .return_notebook
                    .insert(source_id.clone(), nb);
            }
            if let Some(tab_str) = query_param(raw, "tab") {
                let tab = match tab_str.as_str() {
                    "insights" => crate::viewers::sources::SourceTab::Insights,
                    "details" => crate::viewers::sources::SourceTab::Details,
                    _ => crate::viewers::sources::SourceTab::Content,
                };
                s.viewers
                    .sources
                    .active_tab
                    .insert(source_id.clone(), tab);
            }
        }
        _ => {}
    }
}

/// Trigger lazy data loads / subscriptions when entering `route`.
pub fn on_route_enter(s: &mut State, route: &LibraryRoute, tx: &mut Tx) {
    match route {
        LibraryRoute::Library { query } => {
            clear_origin(s);
            apply_library_query_on_enter(s, query.as_deref());
            crate::library::items::ensure_loaded(s);
        }
        LibraryRoute::Tools { .. } => crate::library::tools::ensure_loaded(s),
        LibraryRoute::Skills { name, .. } => {
            crate::library::skills::ensure_loaded(s, name.as_deref())
        }
        LibraryRoute::Secrets { .. } => {
            // Secrets live strictly outside Library origin context.
            clear_origin(s);
            crate::viewers::secrets::ensure_loaded(s);
        }
        LibraryRoute::ArtifactsList => crate::viewers::artifacts::ensure_list_loaded(s),
        LibraryRoute::ArtifactDetail { call_id } => {
            crate::viewers::artifacts::ensure_loaded(s, call_id)
        }
        LibraryRoute::WebArchive {
            archive_id,
            snapshot_id,
        } => crate::viewers::webarchive::ensure_loaded(s, archive_id, snapshot_id.as_deref()),
        LibraryRoute::NotesList => crate::viewers::notes::ensure_list_loaded(s),
        LibraryRoute::NoteDetail { doc_id, .. } => {
            crate::viewers::notes::ensure_loaded(s, doc_id, tx)
        }
        LibraryRoute::Knowledge { path } => {
            crate::viewers::knowledge::ensure_loaded(s, path.as_deref())
        }
        LibraryRoute::NotebooksList => crate::viewers::notebooks::ensure_list_loaded(s),
        LibraryRoute::NotebookDetail { notebook_id } => {
            crate::viewers::notebooks::ensure_loaded(s, notebook_id)
        }
        LibraryRoute::SourceDetail { source_id } => {
            crate::viewers::sources::ensure_loaded(s, source_id)
        }
        LibraryRoute::AskSession { session_id } => {
            crate::viewers::notebooks::ensure_ask_loaded(s, session_id)
        }
        LibraryRoute::TerminalsList => crate::viewers::terminals::ensure_list_loaded(s),
        LibraryRoute::TerminalHistory { record_id, .. } => {
            crate::viewers::terminals::ensure_history_loaded(s, record_id)
        }
        LibraryRoute::NodeTerminal { engine, shell } => {
            crate::viewers::terminals::ensure_node_terminal(s, engine, shell, tx)
        }
        LibraryRoute::MeetingsList | LibraryRoute::MeetingBriefs => {
            crate::viewers::meetings::ensure_list_loaded(s)
        }
        LibraryRoute::MeetingNew => {
            crate::viewers::meetings::ensure_list_loaded(s);
            crate::viewers::meetings::ensure_start_form_loaded(s);
        }
        LibraryRoute::MeetingDetail { meeting_id } => {
            crate::viewers::meetings::ensure_loaded(s, meeting_id)
        }
        LibraryRoute::WhiteboardsList => crate::whiteboard::ensure_list_loaded(s),
        LibraryRoute::WhiteboardDetail { doc_id } => {
            crate::whiteboard::ensure_loaded(s, doc_id, tx)
        }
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
        LibraryRoute::WebArchive {
            archive_id,
            snapshot_id,
        } => crate::viewers::webarchive::view(s, cx, archive_id, snapshot_id.as_deref(), host),
        LibraryRoute::NotesList => crate::viewers::notes::view_list(s, cx, host),
        LibraryRoute::NoteDetail {
            doc_id,
            edit,
            notebook_id,
        } => crate::viewers::notes::view_detail(
            s,
            cx,
            doc_id,
            *edit,
            notebook_id.as_deref(),
            host,
        ),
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

/// Update `tile_id`'s `props["path"]` in both `State::panes.tiles` and Trellis while preserving
/// auxiliary props (such as `endsOnClose`).
fn sync_tile_path_props(s: &mut State, tile_id: &TileId, next_path: &str) {
    let mut map = s
        .panes
        .tiles
        .get(tile_id)
        .and_then(|t| t.props.as_object().cloned())
        .unwrap_or_default();
    map.insert(
        "path".to_string(),
        serde_json::Value::String(next_path.to_string()),
    );
    set_tile_props(s, tile_id, serde_json::Value::Object(map));
}

/// Navigate a `TileKind::View` tile to `path`, pushing onto its per-tile history stack and
/// firing `on_route_enter`. Outer chat/new routes escape to the main window.
pub fn navigate_tile(
    s: &mut State,
    tile_id: &TileId,
    path: &str,
    title: Option<&str>,
    tx: &mut Tx,
) {
    let norm = normalize_view_path(path);
    if let Some(outer) = parse_outer_route(&norm) {
        crate::app::navigate(s, outer, tx);
        return;
    }

    // Seed the tile's initial path onto history before pushing the first navigation so Back works.
    let initial_path = s
        .panes
        .tiles
        .get(tile_id)
        .and_then(|t| {
            t.props
                .get("path")
                .and_then(|v| v.as_str())
                .filter(|p| !p.is_empty())
                .or(Some(t.key.as_str()))
        })
        .map(normalize_view_path);

    let stack = s
        .library
        .view_tile_history
        .entry(tile_id.clone())
        .or_default();
    if stack.is_empty()
        && let Some(init) = initial_path
        && init != norm
    {
        stack.push(init);
    }
    if stack.last().map(String::as_str) != Some(norm.as_str()) {
        stack.push(norm.clone());
    }

    sync_tile_path_props(s, tile_id, &norm);
    if let Some(t) = title.map(str::trim).filter(|t| !t.is_empty()) {
        set_tile_title(s, tile_id, t);
    } else {
        s.library.view_tile_titles.remove(tile_id);
    }
    let parsed = parse_view_path(&norm);
    on_route_enter(s, &parsed, tx);
    apply_route_query_params(s, &norm, &parsed, tx);
}

/// True when `tile_id` has a prior page in its per-tile navigation history.
pub fn tile_can_go_back(s: &State, tile_id: &TileId) -> bool {
    s.library
        .view_tile_history
        .get(tile_id)
        .is_some_and(|stack| stack.len() > 1)
}

/// Pop the top entry from `tile_id`'s history stack and navigate back to the previous page.
/// Returns `true` if the tile navigated back.
pub fn tile_go_back(s: &mut State, tile_id: &TileId, tx: &mut Tx) -> bool {
    let prev = {
        let Some(stack) = s.library.view_tile_history.get_mut(tile_id) else {
            return false;
        };
        if stack.len() <= 1 {
            return false;
        }
        stack.pop();
        stack.last().cloned()
    };

    let Some(prev_path) = prev else {
        return false;
    };

    sync_tile_path_props(s, tile_id, &prev_path);
    s.library.view_tile_titles.remove(tile_id);
    let parsed = parse_view_path(&prev_path);
    on_route_enter(s, &parsed, tx);
    apply_route_query_params(s, &prev_path, &parsed, tx);
    true
}

/// Sync a viewer-derived title back to both `LibraryState::view_tile_titles` and Trellis.
pub fn set_tile_title(s: &mut State, tile_id: &TileId, title: impl Into<String>) {
    let trimmed = title.into().trim().to_string();
    if trimmed.is_empty() {
        return;
    }
    s.library
        .view_tile_titles
        .insert(tile_id.clone(), trimmed.clone());
    panes_set_tile_title(s, tile_id, trimmed);
}

/// Open a library/viewer route inside the current `ViewHost::Tile`'s navigation stack, or as
/// `Route::View(path)` in the main window.
pub fn navigate_in_host(s: &mut State, host: &ViewHost, path: &str, tx: &mut Tx) {
    let norm = normalize_view_path(path);
    if let Some(outer) = parse_outer_route(&norm) {
        crate::app::navigate(s, outer, tx);
        return;
    }

    match host {
        ViewHost::FullWindow => {
            let target_is_secret = matches!(parse_view_path(&norm), LibraryRoute::Secrets { .. });
            if has_library_origin_param(&norm) && !target_is_secret {
                let return_path = format_library_return_path(&library_return_search());
                set_origin(s, return_path, "Library");
                mark_library_opened();
            }
            apply_library_sort_param(s, &norm);
            crate::app::navigate_view(s, norm, tx);
        }
        ViewHost::Tile { tile_id, .. } => {
            navigate_tile(s, tile_id, &norm, None, tx);
        }
    }
}

/// Open a Library target honoring `split` (`⌘+Click` / middle-click):
/// - `split = true`: opens a Trellis pane via `open_view_from_card`, triggers `on_route_enter`,
///   and reveals the Trellis pane workspace when launched from `Route::NewChat` / `Route::View`.
/// - `split = false` in `ViewHost::FullWindow`: when currently on `/library`, remembers the
///   active Library filter and sets `LibraryOrigin` (`"Library"`) so the destination shows the
///   return band, then navigates via `app::navigate_view`.
/// - `split = false` in `ViewHost::Tile`: pushes onto the tile's navigation stack via
///   `navigate_tile`.
pub fn open_library_target(
    s: &mut State,
    path: &str,
    title: Option<&str>,
    host: &ViewHost,
    split: bool,
    tx: &mut Tx,
) {
    let norm = normalize_view_path(path);
    if let Some(outer) = parse_outer_route(&norm) {
        crate::app::navigate(s, outer, tx);
        return;
    }

    if split {
        let host_session = host
            .host_session()
            .map(str::to_owned)
            .or_else(|| talk_pane_to_keep(s))
            .or_else(|| s.panes.focused.clone())
            .unwrap_or_default();
        open_view_from_card(s, &norm, title, &host_session, tx);
        apply_library_sort_param(s, &norm);
        let parsed = parse_view_path(&norm);
        on_route_enter(s, &parsed, tx);
        if matches!(s.route, Route::NewChat | Route::View(_)) && !s.panes.leaves.is_empty() {
            s.route = Route::Session(host_session);
        }
        return;
    }

    match host {
        ViewHost::FullWindow => {
            let currently_on_library = matches!(
                &s.route,
                Route::View(cur) if matches!(parse_view_path(cur), LibraryRoute::Library { .. })
            );
            let target_is_secret = matches!(parse_view_path(&norm), LibraryRoute::Secrets { .. });

            if currently_on_library && !target_is_secret {
                remember_library_return(
                    &s.library.ui.tokens,
                    &s.library.ui.free_text,
                    s.library.ui.sort,
                );
                mark_library_opened();
                let return_path = format_library_return_path(&library_return_search());
                set_origin(s, return_path, "Library");
            } else if has_library_origin_param(&norm) && !target_is_secret {
                mark_library_opened();
                let return_path = format_library_return_path(&library_return_search());
                set_origin(s, return_path, "Library");
            }

            apply_library_sort_param(s, &norm);
            crate::app::navigate_view(s, norm, tx);
        }
        ViewHost::Tile { tile_id, .. } => {
            navigate_tile(s, tile_id, &norm, title, tx);
        }
    }
}
