//! Port of `crates/desktop/ui/src/lib/tiles.ts`: deterministic `tile_id`, `open_tile`,
//! `close_tile`, `set_tile_title`, `set_tile_props`, `open_tile_of`, `tiles`,
//! `close_session_tiles`, `close_all_tiles`, `promote_draft`, and `tileable` on
//! `State::panes.tiles` + `State::panes.ws`.
//! Owned by lane `panes-adapter-core`.

use std::collections::HashMap;

use rune::Tx;
use serde_json::{Map, Value};
use trellis::ViewRecord;

use crate::app::State;
use crate::panes::{
    DropEdge, LeafId, TileId, TileKind, TileRecord, lib_panes, lib_tile_arrival,
};

/// A laid-out tile snapshot matching `Tile` in `lib/tiles.ts`.
#[derive(Clone, Debug, PartialEq)]
pub struct Tile {
    pub id: TileId,
    /// Raw tile kind string (`record.view_type` stripped of `"tile:"`), preserving exact
    /// string kinds such as `"job-terminal"` or `"tasks-graph"` as well as `TileKind::as_str()`.
    pub kind: String,
    /// The chat (or draft leaf) that opened this tile.
    pub session: String,
    pub props: Value,
}

/// Options for [`open_tile_opts`], mirroring `openTile({ kind, host, props, key, refresh })` in
/// `crates/desktop/ui/src/lib/tiles.ts`.
#[derive(Clone, Debug)]
pub struct OpenTileOpts {
    pub kind: String,
    pub host: String,
    pub props: Value,
    pub key: Option<String>,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub refresh: bool,
    pub edge: Option<DropEdge>,
}

impl OpenTileOpts {
    pub fn new(kind: impl Into<String>, host: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            host: host.into(),
            props: Value::Object(Map::new()),
            key: None,
            title: None,
            subtitle: None,
            refresh: false,
            edge: None,
        }
    }

    pub fn with_key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    pub fn with_props(mut self, props: Value) -> Self {
        self.props = props;
        self
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn with_refresh(mut self, refresh: bool) -> Self {
        self.refresh = refresh;
        self
    }

    pub fn with_edge(mut self, edge: DropEdge) -> Self {
        self.edge = Some(edge);
        self
    }
}

/// All 24 `TileKind` variants in canonical order.
pub const ALL_TILE_KINDS: [TileKind; 24] = [
    TileKind::Artifact,
    TileKind::Diff,
    TileKind::File,
    TileKind::Media,
    TileKind::Diagram,
    TileKind::Context,
    TileKind::Jobs,
    TileKind::View,
    TileKind::Note,
    TileKind::Whiteboard,
    TileKind::Terminals,
    TileKind::Browser,
    TileKind::Vm,
    TileKind::Codemap,
    TileKind::TasksGraph,
    TileKind::Archive,
    TileKind::Memory,
    TileKind::Plugin,
    TileKind::Prompt,
    TileKind::Skill,
    TileKind::Window,
    TileKind::NewTask,
    TileKind::Deck,
    TileKind::Settings,
];

/// Map a raw tile kind string (camelCase or kebab-case) to [`TileKind`].
pub fn parse_tile_kind(raw: &str) -> Option<TileKind> {
    match raw {
        "artifact" => Some(TileKind::Artifact),
        "diff" => Some(TileKind::Diff),
        "file" => Some(TileKind::File),
        "media" => Some(TileKind::Media),
        "diagram" => Some(TileKind::Diagram),
        "context" => Some(TileKind::Context),
        "jobs" | "job-log" => Some(TileKind::Jobs),
        "view" => Some(TileKind::View),
        "note" => Some(TileKind::Note),
        "whiteboard" => Some(TileKind::Whiteboard),
        "terminals" | "terminal" | "job-terminal" => Some(TileKind::Terminals),
        "browser" => Some(TileKind::Browser),
        "vm" => Some(TileKind::Vm),
        "codemap" => Some(TileKind::Codemap),
        "tasksGraph" | "tasks-graph" => Some(TileKind::TasksGraph),
        "archive" => Some(TileKind::Archive),
        "memory" => Some(TileKind::Memory),
        "plugin" => Some(TileKind::Plugin),
        "prompt" => Some(TileKind::Prompt),
        "skill" => Some(TileKind::Skill),
        "window" => Some(TileKind::Window),
        "newTask" | "new-task" => Some(TileKind::NewTask),
        "deck" => Some(TileKind::Deck),
        "settings" => Some(TileKind::Settings),
        _ => None,
    }
}

/// Exact JavaScript `encodeURIComponent` encoder (RFC 3986 unreserved + `! ' ( ) * ~`).
pub fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let safe = matches!(
            b,
            b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'-'
                | b'_'
                | b'.'
                | b'!'
                | b'~'
                | b'*'
                | b'\''
                | b'('
                | b')'
        );
        if safe {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0f));
        }
    }
    out
}

/// Exact JavaScript `decodeURIComponent` decoder (falls back to raw input on malformed `%`).
pub fn decode_uri_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        _ => (b'A' + (nibble - 10)) as char,
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Deterministic tile ID matching `makeTileId(kind, session, key = '')` in `lib/panes.ts`:
/// `[kind, session, key].map(encodeURIComponent).join(':')`.
pub fn tile_id_str(kind: &str, host_session: &str, key: Option<&str>) -> TileId {
    format!(
        "{}:{}:{}",
        encode_uri_component(kind),
        encode_uri_component(host_session),
        encode_uri_component(key.unwrap_or("")),
    )
}

/// Deterministic tile ID for a typed [`TileKind`].
pub fn tile_id(kind: TileKind, host_session: &str, key: Option<&str>) -> TileId {
    tile_id_str(kind.as_str(), host_session, key)
}

/// Build standard Trellis `Params` for a tile (`{ session, props }`).
pub fn tile_params(host_session: &str, props: &Value) -> trellis::Params {
    let mut params = Map::new();
    params.insert("session".to_owned(), Value::String(host_session.to_owned()));
    params.insert("props".to_owned(), props.clone());
    params
}

/// Extract a [`Tile`] from a leaf id and its Trellis [`ViewRecord`], if it is a tile view.
pub fn tile_from(leaf: &str, record: Option<&ViewRecord>) -> Option<Tile> {
    let id = lib_panes::tile_of(leaf)?;
    let rec = record?;
    let kind = rec.view_type.strip_prefix("tile:")?;
    let session = lib_panes::owner_of(leaf, Some(rec));
    let props = rec
        .params
        .as_ref()
        .and_then(|p| p.get("props"))
        .cloned()
        .unwrap_or(Value::Null);
    Some(Tile {
        id: id.to_owned(),
        kind: kind.to_owned(),
        session,
        props,
    })
}

/// Every currently laid-out tile (`tiles()` in `lib/tiles.ts`).
pub fn tiles(s: &State) -> Vec<Tile> {
    let doc = s.panes.ws.get_document();
    s.panes
        .leaves
        .iter()
        .filter_map(|l| tile_from(l, doc.views.get(l)))
        .collect()
}

/// The open tile of `(kind, session, key)`, if currently laid out (`openTileOf` in `lib/tiles.ts`).
pub fn open_tile_of(s: &State, kind: &str, session: &str, key: Option<&str>) -> Option<Tile> {
    let leaf = lib_panes::tile_leaf(&tile_id_str(kind, session, key));
    if !s.panes.leaves.iter().any(|l| l == &leaf) {
        return None;
    }
    let doc = s.panes.ws.get_document();
    tile_from(&leaf, doc.views.get(&leaf))
}

/// Update props of an open tile (`setTileProps` in `lib/tiles.ts`).
pub fn set_tile_props(s: &mut State, id: &str, props: Value) {
    let leaf = lib_panes::tile_leaf(id);
    if let Some(rec) = s.panes.tiles.get_mut(id) {
        rec.props = props.clone();
    }
    let mut patch = Map::new();
    patch.insert("props".to_owned(), props);
    s.panes.ws.set_params(&leaf, patch);
    lib_panes::mirror_from_workspace(s);
}

/// Open (or retarget) a tile using the full `lib/tiles.ts` options (supports arbitrary string kinds,
/// `refresh` no-open retargeting, same-kind MRU grouping, selected-frame tabbing, and bottom/right
/// host anchoring). Returns `None` when `refresh` is true and the tile is not open, or when neither
/// the owner session nor `host` is laid out (unless an explicit `edge` override is given on an
/// empty workspace).
pub fn open_tile_opts(s: &mut State, opts: OpenTileOpts) -> Option<TileId> {
    let doc = s.panes.ws.get_document();
    let session = if lib_panes::is_tile(&opts.host) {
        let owner = lib_panes::owner_of(&opts.host, doc.views.get(&opts.host));
        if owner.is_empty() {
            opts.host.clone()
        } else {
            owner
        }
    } else {
        opts.host.clone()
    };

    let id = tile_id_str(&opts.kind, &session, opts.key.as_deref());
    let leaf = lib_panes::tile_leaf(&id);
    let now_ms = crate::composer_meta::money::now_ms() as f64;
    let parsed_kind = parse_tile_kind(&opts.kind).unwrap_or(TileKind::View);
    let resolved_title = opts
        .title
        .clone()
        .filter(|t| !t.is_empty())
        .or_else(|| {
            opts.props
                .get("title")
                .and_then(|v| v.as_str())
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| s.panes.tiles.get(&id).map(|t| t.title.clone()))
        .unwrap_or_else(|| opts.kind.clone());

    let laid_out = s.panes.leaves.iter().any(|l| l == &leaf);
    if laid_out {
        let prev_props = doc
            .views
            .get(&leaf)
            .and_then(|v| v.params.as_ref())
            .and_then(|p| p.get("props"));
        if prev_props != Some(&opts.props) {
            set_tile_props(s, &id, opts.props.clone());
        }
        if let Some(title) = opts.title.clone().filter(|t| !t.is_empty()) {
            set_tile_title(s, &id, title);
        }
        if !opts.refresh {
            lib_panes::reveal_view(s, &leaf);
            lib_tile_arrival::mark_arrived(s, &id, now_ms);
        }
        return Some(id);
    }

    let has_session = s.panes.leaves.iter().any(|l| l == &session);
    let has_host = s.panes.leaves.iter().any(|l| l == &opts.host);
    if opts.refresh || (!has_session && !has_host && opts.edge.is_none()) {
        return None;
    }

    let view_type = format!("tile:{}", opts.kind);
    let params = tile_params(&session, &opts.props);
    let arrived_at = lib_tile_arrival::take_pending_arrival(&id).unwrap_or(now_ms);
    s.panes.tiles.insert(
        id.clone(),
        TileRecord {
            id: id.clone(),
            kind: parsed_kind,
            host_session: session.clone(),
            key: opts.key.clone().unwrap_or_default(),
            title: resolved_title.clone(),
            subtitle: opts.subtitle.clone(),
            props: opts.props.clone(),
            arrived_at_ms: arrived_at,
        },
    );

    if let Some(explicit_edge) = opts.edge {
        let anchor = if has_session {
            session.clone()
        } else if has_host {
            opts.host.clone()
        } else {
            s.panes
                .focused
                .clone()
                .or_else(|| s.panes.selected.clone())
                .or_else(|| s.panes.leaves.first().cloned())
                .unwrap_or_default()
        };
        lib_panes::place_view(
            s,
            &anchor,
            leaf,
            explicit_edge,
            &view_type,
            params,
            Some(resolved_title),
        );
        return Some(id);
    }

    // 1. Join the most recently used panel holding a tile of the same kind.
    if lib_panes::group_view(
        s,
        leaf.clone(),
        &view_type,
        params.clone(),
        Some(resolved_title.clone()),
    ) {
        return Some(id);
    }

    // 2. Otherwise join the selected pane as a tab if it is a frame other than `host`.
    let selected = s.panes.selected.clone();
    if let Some(sel) = selected.filter(|sel| {
        sel != &opts.host
            && lib_panes::is_frame(sel)
            && s.panes.leaves.iter().any(|l| l == sel)
    }) {
        lib_panes::place_view(
            s,
            &sel,
            leaf,
            DropEdge::Tab,
            &view_type,
            params,
            Some(resolved_title),
        );
        return Some(id);
    }

    // 3. Otherwise split below the owner's last open frame, else right of owner (or host).
    let last_owner_frame = s
        .panes
        .leaves
        .iter()
        .rev()
        .find(|l| lib_panes::is_frame(l) && lib_panes::owner_of(l, doc.views.get(*l)) == session)
        .cloned();
    if let Some(anchor) = last_owner_frame {
        lib_panes::place_view(
            s,
            &anchor,
            leaf,
            DropEdge::Bottom,
            &view_type,
            params,
            Some(resolved_title),
        );
    } else {
        let anchor = if has_session { session } else { opts.host };
        lib_panes::place_view(
            s,
            &anchor,
            leaf,
            DropEdge::Right,
            &view_type,
            params,
            Some(resolved_title),
        );
    }

    Some(id)
}

/// Frozen adapter seam: open (or reuse) a typed tile for `host_session`.
pub fn open_tile(
    s: &mut State,
    kind: TileKind,
    host_session: String,
    key: Option<String>,
    title: String,
    props: Value,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    let fallback_id = tile_id(kind, &host_session, key.as_deref());
    let id = open_tile_opts(
        s,
        OpenTileOpts {
            kind: kind.as_str().to_owned(),
            host: host_session,
            props,
            key,
            title: if title.is_empty() { None } else { Some(title) },
            subtitle: None,
            refresh: false,
            edge,
        },
    )
    .unwrap_or(fallback_id);

    if let Some(tile) = s.panes.tiles.get(&id).cloned() {
        match tile.kind {
            TileKind::View => {
                let path = crate::panes::tiles::kinds::view::active_path(s, &tile);
                let parsed = crate::library::router::parse_view_path(&path);
                crate::library::router::on_route_enter(s, &parsed, tx);
            }
            TileKind::Note => {
                let doc_id = crate::panes::tiles::kinds::note::doc_id_of(&tile);
                if doc_id.is_empty() {
                    crate::viewers::notes::ensure_list_loaded(s);
                } else {
                    crate::viewers::notes::ensure_loaded(s, &doc_id, tx);
                }
            }
            TileKind::Whiteboard => {
                let board_id = crate::panes::tiles::kinds::whiteboard::board_id_of(&tile);
                if board_id.is_empty() {
                    crate::whiteboard::ensure_list_loaded(s);
                } else {
                    crate::whiteboard::ensure_loaded(s, &board_id, tx);
                }
            }
            TileKind::Skill => {
                let name = crate::panes::tiles::kinds::skill::skill_name_of(&tile);
                crate::library::skills::ensure_loaded(s, name.as_deref());
            }
            TileKind::Terminals => {
                match crate::panes::tiles::kinds::terminals::resolve_target(&tile) {
                    crate::panes::tiles::kinds::terminals::TerminalTarget::History {
                        record_id,
                        ..
                    } => {
                        crate::viewers::terminals::ensure_history_loaded(s, &record_id);
                    }
                    crate::panes::tiles::kinds::terminals::TerminalTarget::Node {
                        engine,
                        shell,
                        ..
                    } => {
                        crate::viewers::terminals::ensure_node_terminal(s, &engine, &shell, tx);
                    }
                    crate::panes::tiles::kinds::terminals::TerminalTarget::List
                    | crate::panes::tiles::kinds::terminals::TerminalTarget::LivePty { .. } => {
                        crate::viewers::terminals::ensure_list_loaded(s);
                    }
                }
            }
            TileKind::Archive => {
                let archive_id = crate::panes::tiles::kinds::archive::archive_id_of(&tile);
                let snap_id = crate::panes::tiles::kinds::archive::snapshot_id_of(&tile);
                if !archive_id.is_empty() {
                    crate::viewers::webarchive::ensure_loaded(s, &archive_id, snap_id.as_deref());
                }
            }
            TileKind::Deck => {
                let url = crate::panes::tiles::registry::tile_popout_url(s, &tile);
                let parsed = crate::library::router::parse_view_path(&url);
                crate::library::router::on_route_enter(s, &parsed, tx);
            }
            _ => {}
        }
    }

    id
}

/// Close tile `id` for good (`closeTile` in `lib/tiles.ts`).
pub fn close_tile(s: &mut State, id: &str) {
    let leaf = lib_panes::tile_leaf(id);
    lib_panes::close_leaves(s, &[leaf], true, false);
}

/// Update tile `id`'s display title in both `State::panes.tiles` and Trellis.
pub fn set_tile_title(s: &mut State, id: &str, title: String) {
    if let Some(rec) = s.panes.tiles.get_mut(id) {
        rec.title = title.clone();
    }
    let leaf = lib_panes::tile_leaf(id);
    s.panes.ws.set_title(&leaf, title);
    lib_panes::mirror_from_workspace(s);
}

/// Close every tile belonging to deleted `session` without recording them in Recently closed
/// (`closeSessionTiles` in `lib/tiles.ts`).
pub fn close_session_tiles(s: &mut State, session: &str) {
    let ids: Vec<LeafId> = tiles(s)
        .into_iter()
        .filter(|t| t.session == session)
        .map(|t| lib_panes::tile_leaf(&t.id))
        .collect();
    if !ids.is_empty() {
        lib_panes::close_leaves(s, &ids, false, false);
    }
    lib_panes::forget_closed(s, |c| {
        c.params
            .get("session")
            .and_then(|v| v.as_str())
            .is_some_and(|sess| sess == session)
    });
}

/// Close every tile due to layout teardown / mobile fallback (`by_layout = true`, never remembered
/// and does not fire user-close shell hooks). Mirrors `closeAllTiles` in `lib/tiles.ts`.
pub fn close_all_tiles(s: &mut State) {
    let ids: Vec<LeafId> = s
        .panes
        .leaves
        .iter()
        .filter(|l| lib_panes::is_tile(l))
        .cloned()
        .collect();
    if !ids.is_empty() {
        lib_panes::close_leaves(s, &ids, false, true);
    }
}

/// Promote a draft pane (`draft:<id>`) to its newly created real `session` id, retargeting all of
/// the draft's tiles in-place and closing any clashing twin tiles. Mirrors `promoteDraft` in
/// `lib/tiles.ts`.
pub fn promote_draft(s: &mut State, draft: &str, session: &str) {
    if !lib_panes::is_draft(draft) {
        return;
    }
    let current_tiles = tiles(s);
    let mut rename_map: HashMap<LeafId, (LeafId, String, trellis::Params, Option<String>)> =
        HashMap::new();
    let mut clashes: Vec<LeafId> = Vec::new();
    let mut tile_renames: Vec<(TileId, TileId)> = Vec::new();

    for t in current_tiles {
        if t.session != draft {
            continue;
        }
        let raw_key = t.id.split(':').nth(2).unwrap_or("");
        let decoded_key = decode_uri_component(raw_key);
        let next_id = tile_id_str(&t.kind, session, Some(&decoded_key));
        let old_leaf = lib_panes::tile_leaf(&t.id);
        let next_leaf = lib_panes::tile_leaf(&next_id);
        if s.panes.leaves.iter().any(|l| l == &next_leaf) {
            clashes.push(old_leaf);
        } else {
            let title = s.panes.tiles.get(&t.id).map(|rec| rec.title.clone());
            rename_map.insert(
                old_leaf,
                (
                    next_leaf,
                    format!("tile:{}", t.kind),
                    tile_params(session, &t.props),
                    title,
                ),
            );
            tile_renames.push((t.id, next_id));
        }
    }

    rename_map.insert(
        draft.to_owned(),
        (
            session.to_owned(),
            crate::panes::CHAT_TYPE.to_owned(),
            lib_panes::chat_params(session),
            None,
        ),
    );

    // Update tile metadata records in `s.panes.tiles` and per-tile view router state.
    for (old_id, next_id) in tile_renames {
        if let Some(mut rec) = s.panes.tiles.remove(&old_id) {
            rec.id = next_id.clone();
            rec.host_session = session.to_owned();
            s.panes.tiles.insert(next_id.clone(), rec);
        }
        if let Some(hist) = s.library.view_tile_history.remove(&old_id) {
            s.library.view_tile_history.insert(next_id.clone(), hist);
        }
        if let Some(title) = s.library.view_tile_titles.remove(&old_id) {
            s.library.view_tile_titles.insert(next_id, title);
        }
    }

    lib_panes::rename_leaves(s, &rename_map);
    if !clashes.is_empty() {
        lib_panes::close_leaves(s, &clashes, false, false);
    }
}

/// True when `session` is currently laid out in a desktop pane (not mobile) so surfaces open as
/// tiles instead of modal sheets. Mirrors `tileable` in `lib/tiles.ts`.
pub fn tileable(s: &State, session: &str) -> bool {
    !s.panes.is_mobile && s.panes.leaves.iter().any(|l| l == session)
}
