//! Port of `crates/desktop/ui/src/components/tiles/kinds/whiteboard.tsx`:
//! renders an interactive Whiteboard canvas (`crate::whiteboard::view_detail`, or
//! `crate::whiteboard::view_list` when no board ID is set) inside a [`TileFrame`] with
//! `ViewHost::Tile`.

use rune::{Cx, El, col};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::panes::tiles::host;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, TileFrameOptions};
use crate::panes::TileRecord;

/// Extract the whiteboard document ID from `TileKind::Whiteboard` props (`doc`, `docId`,
/// `doc_id`, `boardId`, `board_id`, `id`, `path`) or fallback `tile.key`.
pub fn board_id_of(tile: &TileRecord) -> String {
    let raw = tile
        .props
        .get("doc")
        .or_else(|| tile.props.get("docId"))
        .or_else(|| tile.props.get("doc_id"))
        .or_else(|| tile.props.get("boardId"))
        .or_else(|| tile.props.get("board_id"))
        .or_else(|| tile.props.get("id"))
        .or_else(|| tile.props.get("path"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(tile.key.trim());

    let clean = raw.split(['?', '#']).next().unwrap_or(raw);
    let stripped = clean
        .strip_prefix("/whiteboards/")
        .or_else(|| clean.strip_prefix("/whiteboard/"))
        .unwrap_or(clean);
    stripped.trim_matches('/').to_owned()
}

/// Resolve the display title for a `TileKind::Whiteboard` tile.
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
    if !tile_trimmed.is_empty() && tile_trimmed != "Whiteboard" {
        return tile_trimmed.to_owned();
    }
    let board_id = board_id_of(tile);
    if !board_id.is_empty()
        && let Some(doc) = s.whiteboard.list.iter().find(|d| d.id == board_id)
        && !doc.title.trim().is_empty()
    {
        return doc.title.trim().to_owned();
    }
    if !tile_trimmed.is_empty() {
        tile_trimmed.to_owned()
    } else {
        "Whiteboard".to_owned()
    }
}

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let board_id = board_id_of(tile);
    let host_session = host::host_session_of(s, tile)
        .unwrap_or(tile.host_session.as_str())
        .to_owned();
    let view_host = ViewHost::Tile {
        tile_id: tile.id.clone(),
        host_session,
        is_first_panel: ctx.is_first_panel,
        tiled: ctx.tiled,
    };

    let content = if board_id.is_empty() {
        crate::whiteboard::view_list(s, cx, &view_host)
    } else {
        crate::whiteboard::view_detail(s, cx, &board_id, &view_host)
    };

    let body = col()
        .key(format!("tile/{}/whiteboard-body", tile.id))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(content);

    tile_frame::view_with_options(
        s,
        cx,
        tile,
        ctx.is_first_panel,
        ctx.tiled,
        Vec::new(),
        body,
        TileFrameOptions {
            title_override: Some(resolved_title(s, tile)),
            ..Default::default()
        },
    )
}
