//! Port of `crates/desktop/ui/src/components/tiles/kinds/note.tsx`:
//! renders a Note document (via `crate::viewers::notes::view_detail`) or Board document (via
//! `crate::viewers::board::view_reader` when `kind == "board"` and not editing) inside a
//! [`TileFrame`] with `ViewHost::Tile`.

use rune::{Cx, El, col};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::panes::tiles::host;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, TileFrameOptions};
use crate::panes::TileRecord;
use crate::wire::types::DocKind;

/// Extract the document ID from `TileKind::Note` props (`doc`, `docId`, `doc_id`, `noteId`,
/// `id`, `path`) or fallback `tile.key`.
pub fn doc_id_of(tile: &TileRecord) -> String {
    let raw = tile
        .props
        .get("doc")
        .or_else(|| tile.props.get("docId"))
        .or_else(|| tile.props.get("doc_id"))
        .or_else(|| tile.props.get("noteId"))
        .or_else(|| tile.props.get("id"))
        .or_else(|| tile.props.get("path"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(tile.key.trim());

    let clean = raw.split(['?', '#']).next().unwrap_or(raw);
    let stripped = clean
        .strip_prefix("/notes/")
        .or_else(|| clean.strip_prefix("/docs/"))
        .or_else(|| clean.strip_prefix("/boards/"))
        .unwrap_or(clean);
    stripped.trim_matches('/').to_owned()
}

/// True when the tile targets a Board document (`props.kind == "board"` or known `DocKind::Board`).
pub fn is_board_tile(s: &State, tile: &TileRecord, doc_id: &str) -> bool {
    if let Some(kind) = tile.props.get("kind").and_then(|v| v.as_str()) {
        if kind.eq_ignore_ascii_case("board") {
            return true;
        }
        if kind.eq_ignore_ascii_case("note") {
            return false;
        }
    }
    if tile
        .props
        .get("path")
        .and_then(|v| v.as_str())
        .is_some_and(|p| p.trim().starts_with("/boards/"))
    {
        return true;
    }
    !doc_id.is_empty()
        && s.viewers
            .notes
            .docs
            .iter()
            .any(|d| d.id == doc_id && d.kind == DocKind::Board)
}

/// Resolve the display title for a `TileKind::Note` tile.
pub fn resolved_title(s: &State, tile: &TileRecord) -> String {
    if let Some(synced) = s.library.view_tile_titles.get(&tile.id)
        && !synced.trim().is_empty()
    {
        return synced.trim().to_owned();
    }
    if let Some(prop_title) = tile
        .props
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        return prop_title.to_owned();
    }
    let tile_trimmed = tile.title.trim();
    if !tile_trimmed.is_empty() && tile_trimmed != "Note" && tile_trimmed != "Board" {
        return tile_trimmed.to_owned();
    }
    let doc_id = doc_id_of(tile);
    if !doc_id.is_empty()
        && let Some(doc) = s.viewers.notes.docs.iter().find(|d| d.id == doc_id)
        && !doc.title.trim().is_empty()
    {
        return doc.title.trim().to_owned();
    }
    if !tile_trimmed.is_empty() {
        return tile_trimmed.to_owned();
    }
    if is_board_tile(s, tile, &doc_id) {
        "Board".to_owned()
    } else {
        "Note".to_owned()
    }
}

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let doc_id = doc_id_of(tile);
    let explicit_kind = tile
        .props
        .get("kind")
        .and_then(|v| v.as_str())
        .map(str::trim);
    let edit_prop = tile
        .props
        .get("edit")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let editing_board = s
        .viewers
        .notes
        .by_id
        .get(&doc_id)
        .is_some_and(|ui| ui.editing_board);
    let notebook_id = tile
        .props
        .get("notebookId")
        .or_else(|| tile.props.get("notebook_id"))
        .or_else(|| tile.props.get("nb"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty());

    let host_session = host::host_session_of(s, tile)
        .unwrap_or(tile.host_session.as_str())
        .to_owned();
    let view_host = ViewHost::Tile {
        tile_id: tile.id.clone(),
        host_session,
        is_first_panel: ctx.is_first_panel,
        tiled: ctx.tiled,
    };

    let content = if doc_id.is_empty() {
        crate::viewers::notes::view_list(s, cx, &view_host)
    } else if explicit_kind.is_some_and(|k| k.eq_ignore_ascii_case("board"))
        && !edit_prop
        && !editing_board
    {
        crate::viewers::board::view_reader(s, cx, &doc_id)
    } else {
        crate::viewers::notes::view_detail(
            s,
            cx,
            &doc_id,
            edit_prop || editing_board,
            notebook_id,
            &view_host,
        )
    };

    let body = col()
        .key(format!("tile/{}/note-body", tile.id))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(content);

    let title_override = Some(resolved_title(s, tile));

    tile_frame::view_with_options(
        s,
        cx,
        tile,
        ctx.is_first_panel,
        ctx.tiled,
        Vec::new(),
        body,
        TileFrameOptions {
            title_override,
            ..Default::default()
        },
    )
}
