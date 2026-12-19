//! Port of `crates/desktop/ui/src/components/tiles/registry.tsx`:
//! maps every [`TileKind`] to its Lucide tab icon (`crate::icons::*`), default title, live
//! resolved title, dedupe key, popout URL, and body renderer in `kinds::*` (with native Surface 4
//! routing for `TileKind::Deck` -> `crate::deck::{view_detail, view_list, view_frontpage}`).

use rune::{Color, Cx, El, col, text};
use serde_json::Value;

use crate::app::State;
use crate::icons;
use crate::library::router::ViewHost;
use crate::panes::lib_tiles;
use crate::panes::tiles::host;
use crate::panes::tiles::kinds;
use crate::panes::tiles::open::normalize_view_path;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, TileFrameOptions};
use crate::panes::{TileId, TileKind, TileRecord};
use crate::theme::{text_sm, tok, weight};

/// SVG body string for the Trellis tab icon of each [`TileKind`].
pub fn tile_icon_svg(kind: TileKind) -> &'static str {
    match kind {
        TileKind::Archive => icons::raw::ARCHIVE.body,
        TileKind::Artifact => icons::raw::SPARKLES.body,
        TileKind::Browser => icons::raw::GLOBE.body,
        TileKind::Codemap => icons::raw::MAP.body,
        TileKind::Context => icons::raw::LAYERS.body,
        TileKind::Diagram => icons::raw::WORKFLOW.body,
        TileKind::Diff => icons::raw::FILE_DIFF.body,
        TileKind::File => icons::raw::FILE_TEXT.body,
        TileKind::Jobs => icons::raw::LIST_CHECKS.body,
        TileKind::Media => icons::raw::IMAGE.body,
        TileKind::Memory => icons::raw::BRAIN.body,
        TileKind::NewTask => icons::raw::PLUS.body,
        TileKind::Note => icons::raw::NOTEBOOK_TEXT.body,
        TileKind::Plugin => icons::raw::PUZZLE.body,
        TileKind::Prompt => icons::raw::SCROLL_TEXT.body,
        TileKind::Skill => icons::raw::BOOK_OPEN.body,
        TileKind::TasksGraph => icons::raw::NETWORK.body,
        TileKind::Terminals => icons::raw::SQUARE_TERMINAL.body,
        TileKind::View => icons::raw::PANELS_TOP_LEFT.body,
        TileKind::Vm => icons::raw::MONITOR.body,
        TileKind::Whiteboard => icons::raw::PRESENTATION.body,
        TileKind::Window => icons::raw::APP_WINDOW.body,
        TileKind::Deck => icons::raw::LAYOUT_DASHBOARD.body,
        TileKind::Settings => icons::raw::SETTINGS_2.body,
    }
}

/// Render the Rune `El` Lucide icon for a [`TileKind`].
pub fn tile_icon(kind: TileKind, size: f32, color: Color) -> El {
    match kind {
        TileKind::Archive => icons::archive(size, color),
        TileKind::Artifact => icons::sparkles(size, color),
        TileKind::Browser => icons::globe(size, color),
        TileKind::Codemap => icons::map(size, color),
        TileKind::Context => icons::layers(size, color),
        TileKind::Diagram => icons::workflow(size, color),
        TileKind::Diff => icons::file_diff(size, color),
        TileKind::File => icons::file_text(size, color),
        TileKind::Jobs => icons::list_checks(size, color),
        TileKind::Media => icons::image(size, color),
        TileKind::Memory => icons::brain(size, color),
        TileKind::NewTask => icons::plus(size, color),
        TileKind::Note => icons::notebook_text(size, color),
        TileKind::Plugin => icons::puzzle(size, color),
        TileKind::Prompt => icons::scroll_text(size, color),
        TileKind::Skill => icons::book_open(size, color),
        TileKind::TasksGraph => icons::network(size, color),
        TileKind::Terminals => icons::square_terminal(size, color),
        TileKind::View => icons::panels_top_left(size, color),
        TileKind::Vm => icons::monitor(size, color),
        TileKind::Whiteboard => icons::presentation(size, color),
        TileKind::Window => icons::app_window(size, color),
        TileKind::Deck => icons::layout_dashboard(size, color),
        TileKind::Settings => icons::settings_2(size, color),
    }
}

/// Human-readable default label for each [`TileKind`].
pub fn default_kind_title(kind: TileKind) -> &'static str {
    match kind {
        TileKind::Archive => "Web archive",
        TileKind::Artifact => "Artifact",
        TileKind::Browser => "Browser",
        TileKind::Codemap => "Code Map",
        TileKind::Context => "Context",
        TileKind::Diagram => "Diagram",
        TileKind::Diff => "Diff",
        TileKind::File => "File",
        TileKind::Jobs => "Jobs",
        TileKind::Media => "Media",
        TileKind::Memory => "Memory",
        TileKind::NewTask => "New task",
        TileKind::Note => "Note",
        TileKind::Plugin => "Plugin",
        TileKind::Prompt => "Prompt",
        TileKind::Skill => "Skill",
        TileKind::TasksGraph => "Tasks Graph",
        TileKind::Terminals => "Terminals",
        TileKind::View => "View",
        TileKind::Vm => "Virtual Machine",
        TileKind::Whiteboard => "Whiteboard",
        TileKind::Window => "Window",
        TileKind::Deck => "Deck",
        TileKind::Settings => "Settings",
    }
}

/// Resolve the display title for a `TileRecord`.
pub fn tile_title(s: &State, tile: &TileRecord) -> String {
    match tile.kind {
        TileKind::View => kinds::view::resolved_title(s, tile),
        TileKind::Note => kinds::note::resolved_title(s, tile),
        TileKind::Whiteboard => kinds::whiteboard::resolved_title(s, tile),
        TileKind::Skill => kinds::skill::resolved_title(s, tile),
        TileKind::Terminals => kinds::terminals::resolved_title(s, tile),
        TileKind::Archive => kinds::archive::resolved_title(s, tile),
        TileKind::Deck => deck_resolved_title(s, tile),
        _ => {
            let trimmed = tile.title.trim();
            if !trimmed.is_empty() {
                trimmed.to_owned()
            } else {
                default_kind_title(tile.kind).to_owned()
            }
        }
    }
}

/// Resolve the deduplication key for opening a tile of `kind` with `props`.
pub fn tile_dedupe_key(kind: TileKind, props: &Value) -> Option<String> {
    let pick = |keys: &[&str]| -> Option<String> {
        for k in keys {
            if let Some(v) = props
                .get(*k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(v.to_owned());
            }
        }
        None
    };

    match kind {
        TileKind::View => {
            let path = pick(&["path"]).unwrap_or_else(|| "/library".to_owned());
            Some(normalize_view_path(&path))
        }
        TileKind::Note => {
            let raw = pick(&["doc", "docId", "doc_id", "noteId", "id", "path"]);
            let id = raw
                .as_deref()
                .map(|r| {
                    let clean = r.split(['?', '#']).next().unwrap_or(r);
                    clean
                        .strip_prefix("/notes/")
                        .or_else(|| clean.strip_prefix("/docs/"))
                        .or_else(|| clean.strip_prefix("/boards/"))
                        .unwrap_or(clean)
                        .trim_matches('/')
                })
                .filter(|s| !s.is_empty());
            Some(id.unwrap_or("list").to_owned())
        }
        TileKind::Whiteboard => {
            let raw = pick(&["doc", "docId", "doc_id", "boardId", "board_id", "id", "path"]);
            let id = raw
                .as_deref()
                .map(|r| {
                    let clean = r.split(['?', '#']).next().unwrap_or(r);
                    clean
                        .strip_prefix("/whiteboards/")
                        .or_else(|| clean.strip_prefix("/whiteboard/"))
                        .unwrap_or(clean)
                        .trim_matches('/')
                })
                .filter(|s| !s.is_empty());
            Some(id.unwrap_or("list").to_owned())
        }
        TileKind::Skill => {
            let raw = pick(&["name", "skill", "path"]);
            let name = raw
                .as_deref()
                .map(|r| {
                    let clean = r.split(['?', '#']).next().unwrap_or(r);
                    clean
                        .strip_prefix("/skills/")
                        .unwrap_or(clean)
                        .trim_matches('/')
                })
                .filter(|s| !s.is_empty() && *s != "skills");
            Some(name.unwrap_or("list").to_owned())
        }
        TileKind::Terminals => kinds::terminals::dedupe_key(props),
        TileKind::Archive => {
            let raw = pick(&["archiveId", "archive_id", "id", "path"]);
            raw.as_deref()
                .map(|r| {
                    let clean = r.split(['?', '#']).next().unwrap_or(r);
                    clean
                        .strip_prefix("/archives/")
                        .or_else(|| clean.strip_prefix("archive:"))
                        .unwrap_or(clean)
                        .trim_matches('/')
                        .to_owned()
                })
                .filter(|s| !s.is_empty())
        }
        TileKind::Deck => match resolve_deck_target(props, "") {
            DeckTarget::Frontpage { .. } => Some("frontpage".to_owned()),
            DeckTarget::Detail { deck_id, .. } => Some(deck_id),
            DeckTarget::List => Some("list".to_owned()),
        },
        TileKind::Artifact => pick(&["callId", "call_id", "id"]),
        TileKind::File | TileKind::Diff => pick(&["path", "title"]),
        TileKind::Jobs => pick(&["jobId", "job_id"]),
        TileKind::Diagram => pick(&["id", "label"]),
        TileKind::Plugin => pick(&["plugin", "id"]),
        TileKind::Vm => pick(&["name", "id"]),
        TileKind::Window => pick(&["id", "app", "title"]),
        TileKind::Settings => pick(&["section", "path"]).or_else(|| Some("/settings".to_owned())),
        _ => None,
    }
}

/// Resolve the popout / route URL for any `TileRecord` (Surface 4 kinds map to their canonical
/// library/viewer route paths; other tiles map to `/tile/<kind>/<session>`).
pub fn tile_popout_url(s: &State, tile: &TileRecord) -> String {
    match tile.kind {
        TileKind::View => kinds::view::active_path(s, tile),
        TileKind::Note => {
            let doc_id = kinds::note::doc_id_of(tile);
            if doc_id.is_empty() {
                "/notes".to_owned()
            } else {
                let mut url = format!("/notes/{}", lib_tiles::encode_uri_component(&doc_id));
                let mut params: Vec<String> = Vec::new();
                if tile
                    .props
                    .get("edit")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    params.push("edit=1".to_owned());
                }
                if let Some(nb) = tile
                    .props
                    .get("notebookId")
                    .or_else(|| tile.props.get("notebook_id"))
                    .or_else(|| tile.props.get("nb"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    params.push(format!("nb={}", lib_tiles::encode_uri_component(nb)));
                }
                if !params.is_empty() {
                    url.push('?');
                    url.push_str(&params.join("&"));
                }
                url
            }
        }
        TileKind::Whiteboard => {
            let board_id = kinds::whiteboard::board_id_of(tile);
            if board_id.is_empty() {
                "/whiteboards".to_owned()
            } else {
                format!("/whiteboards/{}", lib_tiles::encode_uri_component(&board_id))
            }
        }
        TileKind::Skill => match kinds::skill::skill_name_of(tile) {
            Some(name) => format!("/skills/{}", lib_tiles::encode_uri_component(&name)),
            None => "/skills".to_owned(),
        },
        TileKind::Terminals => kinds::terminals::popout_url(tile),
        TileKind::Archive => {
            let archive_id = kinds::archive::archive_id_of(tile);
            if archive_id.is_empty() {
                "/archives".to_owned()
            } else {
                let mut url = format!("/archives/{}", lib_tiles::encode_uri_component(&archive_id));
                if let Some(snap) = kinds::archive::snapshot_id_of(tile) {
                    url.push_str("?snapshot=");
                    url.push_str(&lib_tiles::encode_uri_component(&snap));
                }
                url
            }
        }
        TileKind::Deck => match resolve_deck_target(&tile.props, &tile.key) {
            DeckTarget::Frontpage { anchor } => match anchor {
                Some(a) if !a.is_empty() => {
                    format!("/frontpage#{}", lib_tiles::encode_uri_component(&a))
                }
                _ => "/frontpage".to_owned(),
            },
            DeckTarget::Detail { deck_id, anchor } => {
                let enc_id = lib_tiles::encode_uri_component(&deck_id);
                match anchor {
                    Some(a) if !a.is_empty() => {
                        format!("/decks/{enc_id}/{}", lib_tiles::encode_uri_component(&a))
                    }
                    _ => format!("/decks/{enc_id}"),
                }
            }
            DeckTarget::List => "/decks".to_owned(),
        },
        _ => format!(
            "/tile/{}/{}",
            lib_tiles::encode_uri_component(tile.kind.as_str()),
            lib_tiles::encode_uri_component(&tile.host_session),
        ),
    }
}

/// Dispatch a `TileRecord` + `TileContext` to its concrete kind renderer (all 24 kinds).
pub fn render_tile(
    s: &State,
    cx: &mut Cx<State>,
    tile: &TileRecord,
    ctx: &TileContext,
) -> El {
    match tile.kind {
        // Surface 3 + Surface 4 real tile bodies
        TileKind::Archive => kinds::archive::view(s, cx, tile, ctx),
        TileKind::Artifact => kinds::artifact::view(s, cx, tile, ctx),
        TileKind::Context => kinds::context::view(s, cx, tile, ctx),
        TileKind::Diagram => kinds::diagram::view(s, cx, tile, ctx),
        TileKind::Diff => kinds::diff::view(s, cx, tile, ctx),
        TileKind::File => kinds::file::view(s, cx, tile, ctx),
        TileKind::Jobs => kinds::jobs::view(s, cx, tile, ctx),
        TileKind::Media => kinds::media::view(s, cx, tile, ctx),
        TileKind::Memory => kinds::memory::view(s, cx, tile, ctx),
        TileKind::Note => kinds::note::view(s, cx, tile, ctx),
        TileKind::Prompt => kinds::prompt::view(s, cx, tile, ctx),
        TileKind::Skill => kinds::skill::view(s, cx, tile, ctx),
        TileKind::Terminals => kinds::terminals::view(s, cx, tile, ctx),
        TileKind::View => kinds::view::view(s, cx, tile, ctx),
        TileKind::Whiteboard => kinds::whiteboard::view(s, cx, tile, ctx),
        TileKind::Deck => render_deck(s, cx, tile, ctx),

        // Remaining surface placeholder kinds (owned by future surfaces)
        TileKind::Browser => kinds::browser::view(s, cx, tile, ctx),
        TileKind::Codemap => kinds::codemap::view(s, cx, tile, ctx),
        TileKind::NewTask => kinds::new_task::view(s, cx, tile, ctx),
        TileKind::Plugin => kinds::plugin::view(s, cx, tile, ctx),
        TileKind::TasksGraph => kinds::tasks_graph::view(s, cx, tile, ctx),
        TileKind::Vm => kinds::vm::view(s, cx, tile, ctx),
        TileKind::Window => kinds::window::view(s, cx, tile, ctx),
        TileKind::Settings => render_settings_placeholder(s, cx, tile, ctx),
    }
}

/// Render a tile hosted inside a main-window Trellis pane leaf (`TileLeaf`).
pub fn view_tile_leaf(
    s: &State,
    cx: &mut Cx<State>,
    tile_id: &TileId,
    is_first_panel: bool,
    visible: bool,
) -> El {
    let Some(tile) = s.panes.tiles.get(tile_id) else {
        return view_closed_tile(cx, tile_id);
    };
    let ctx = TileContext::for_tile(
        tile.id.clone(),
        tile.host_session.clone(),
        is_first_panel,
        visible,
    );
    render_tile(s, cx, tile, &ctx)
}

/// Render a tile popped out into its own secondary native window (`alone = true`).
pub fn view_popped_tile(s: &State, cx: &mut Cx<State>, tile_id: &TileId) -> El {
    let Some(tile) = s.panes.tiles.get(tile_id) else {
        return view_closed_tile(cx, tile_id);
    };
    let ctx = TileContext::for_popout(tile.id.clone(), tile.host_session.clone());
    render_tile(s, cx, tile, &ctx)
}

fn view_closed_tile(cx: &mut Cx<State>, tile_id: &str) -> El {
    let t = tok(cx);
    col()
        .key(format!("tile/{tile_id}/closed"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .center()
        .padding(24.0)
        .fill(t.background)
        .child(
            text("This tile is closed.")
                .font(text_sm(weight::NORMAL))
                .color(t.fg_tertiary),
        )
}

/// Resolved target for a `TileKind::Deck` tile.
#[derive(Clone, Debug, PartialEq, Eq)]
enum DeckTarget {
    Frontpage {
        anchor: Option<String>,
    },
    Detail {
        deck_id: String,
        anchor: Option<String>,
    },
    List,
}

fn resolve_deck_target(props: &Value, key: &str) -> DeckTarget {
    let explicit_anchor = props
        .get("anchor")
        .or_else(|| props.get("section"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if props
        .get("frontpage")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return DeckTarget::Frontpage {
            anchor: explicit_anchor,
        };
    }

    // Check path-like values in `props["path"]` or `props["deckId"]` (e.g. `job_card.rs` passes
    // `/decks/<id>` as `deckId` or `path`).
    let path_candidate = props
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            props
                .get("deckId")
                .or_else(|| props.get("deck_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| s.starts_with('/'))
        });

    if let Some(raw_path) = path_candidate {
        let (path_only, frag) = match raw_path.split_once('#') {
            Some((p, f)) if !f.trim().is_empty() => (p, Some(f.trim().to_owned())),
            Some((p, _)) => (p, None),
            None => (raw_path, None),
        };
        let norm = normalize_view_path(path_only);
        let clean = norm.split('?').next().unwrap_or(&norm);
        if clean == "/frontpage" {
            return DeckTarget::Frontpage {
                anchor: explicit_anchor.or(frag),
            };
        }
        if let Some(rest) = clean.strip_prefix("/frontpage/") {
            let seg = rest.trim_matches('/');
            let anchor = if seg.is_empty() {
                explicit_anchor.or(frag)
            } else {
                Some(lib_tiles::decode_uri_component(seg))
            };
            return DeckTarget::Frontpage { anchor };
        }
        if clean == "/decks" {
            return DeckTarget::List;
        }
        if let Some(rest) = clean.strip_prefix("/decks/") {
            let mut parts = rest.splitn(2, '/');
            let id_seg = parts.next().unwrap_or("").trim();
            if !id_seg.is_empty() {
                let anchor_seg = parts
                    .next()
                    .map(|s| s.trim_matches('/'))
                    .filter(|s| !s.is_empty())
                    .map(lib_tiles::decode_uri_component);
                return DeckTarget::Detail {
                    deck_id: lib_tiles::decode_uri_component(id_seg),
                    anchor: explicit_anchor.or(anchor_seg).or(frag),
                };
            }
        }
    }

    // Direct ID props (`deckId`, `deck_id`, `id`) or tile key.
    let direct_id = props
        .get("deckId")
        .or_else(|| props.get("deck_id"))
        .or_else(|| props.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let k = key.trim();
            if k.is_empty() { None } else { Some(k) }
        });

    if let Some(raw_id) = direct_id {
        let stripped = raw_id
            .strip_prefix("/decks/")
            .unwrap_or(raw_id)
            .trim_matches('/');
        if stripped.is_empty() || stripped == "decks" || stripped == "list" {
            return DeckTarget::List;
        }
        if stripped == "frontpage" {
            return DeckTarget::Frontpage {
                anchor: explicit_anchor,
            };
        }
        return DeckTarget::Detail {
            deck_id: lib_tiles::decode_uri_component(stripped),
            anchor: explicit_anchor,
        };
    }

    DeckTarget::List
}

fn deck_resolved_title(s: &State, tile: &TileRecord) -> String {
    if let Some(synced) = s
        .library
        .view_tile_titles
        .get(&tile.id)
        .map(String::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        return synced.to_owned();
    }

    let prop_title = tile
        .props
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty());

    let tile_trimmed = tile.title.trim();
    let custom_tile_title = if tile_trimmed.is_empty()
        || tile_trimmed.eq_ignore_ascii_case("deck")
        || tile_trimmed.eq_ignore_ascii_case("decks")
    {
        None
    } else {
        Some(tile_trimmed)
    };

    match resolve_deck_target(&tile.props, &tile.key) {
        DeckTarget::Frontpage { .. } => prop_title
            .or(custom_tile_title)
            .map(str::to_owned)
            .unwrap_or_else(|| "Frontpage".to_owned()),
        DeckTarget::Detail { deck_id, .. } => s
            .deck
            .open
            .get(&deck_id)
            .and_then(|entry| entry.detail.as_ref())
            .map(|detail| detail.doc.title.trim())
            .filter(|t| !t.is_empty())
            .or_else(|| {
                s.deck
                    .list
                    .iter()
                    .find(|d| d.id == deck_id)
                    .map(|d| d.title.trim())
                    .filter(|t| !t.is_empty())
            })
            .or(prop_title)
            .or(custom_tile_title)
            .map(str::to_owned)
            .unwrap_or_else(|| "Deck".to_owned()),
        DeckTarget::List => prop_title
            .or(custom_tile_title)
            .map(str::to_owned)
            .unwrap_or_else(|| "Decks".to_owned()),
    }
}

fn render_deck(
    s: &State,
    cx: &mut Cx<State>,
    tile: &TileRecord,
    ctx: &TileContext,
) -> El {
    let target = resolve_deck_target(&tile.props, &tile.key);
    let title = deck_resolved_title(s, tile);
    let host_session = host::host_session_of(s, tile)
        .unwrap_or(tile.host_session.as_str())
        .to_owned();

    let view_host = ViewHost::Tile {
        tile_id: tile.id.clone(),
        host_session,
        is_first_panel: ctx.is_first_panel,
        tiled: ctx.tiled,
    };

    let viewer_body = match &target {
        DeckTarget::Frontpage { anchor } => {
            crate::deck::view_frontpage(s, cx, anchor.as_deref(), &view_host)
        }
        DeckTarget::Detail { deck_id, anchor } => {
            crate::deck::view_detail(s, cx, deck_id, anchor.as_deref(), &view_host)
        }
        DeckTarget::List => crate::deck::view_list(s, cx, &view_host),
    };

    let body = col()
        .key(format!("tile/{}/deck-body", tile.id))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(viewer_body);

    tile_frame::view_with_options(
        s,
        cx,
        tile,
        ctx.is_first_panel,
        ctx.tiled,
        Vec::new(),
        body,
        TileFrameOptions {
            title_override: Some(title),
            ..Default::default()
        },
    )
}

fn render_settings_placeholder(
    s: &State,
    cx: &mut Cx<State>,
    tile: &TileRecord,
    ctx: &TileContext,
) -> El {
    let target = tile
        .props
        .get("section")
        .or_else(|| tile.props.get("path"))
        .and_then(|v| v.as_str())
        .unwrap_or("/settings");
    let summary = format!("kind: settings · {target}");
    let body = tile_frame::view_placeholder_body(s, cx, "Settings", &summary);
    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}
