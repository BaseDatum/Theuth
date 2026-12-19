//! Port of `crates/desktop/ui/src/components/tiles/kinds/archive.tsx`:
//! renders a saved Web Archive viewer (`crate::viewers::webarchive::view`) inside a
//! [`TileFrame`] with `ViewHost::Tile`.

use rune::{Cx, El, col, text};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::panes::tiles::host;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, TileFrameOptions};
use crate::panes::TileRecord;
use crate::theme::{text_sm, tok, weight};

/// Extract the web archive ID from `TileKind::Archive` props (`archiveId`, `archive_id`,
/// `id`, `path`) or fallback `tile.key` (stripping any `"archive:"` prefix).
pub fn archive_id_of(tile: &TileRecord) -> String {
    let raw = tile
        .props
        .get("archiveId")
        .or_else(|| tile.props.get("archive_id"))
        .or_else(|| tile.props.get("id"))
        .or_else(|| tile.props.get("path"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(tile.key.trim());

    let clean = raw.split(['?', '#']).next().unwrap_or(raw);
    let stripped = clean
        .strip_prefix("/archives/")
        .or_else(|| clean.strip_prefix("archive:"))
        .unwrap_or(clean);
    stripped.trim_matches('/').to_owned()
}

/// Extract optional snapshot ID from `TileKind::Archive` props (`snapshotId`, `snapshot_id`, `snapshot`).
pub fn snapshot_id_of(tile: &TileRecord) -> Option<String> {
    tile.props
        .get("snapshotId")
        .or_else(|| tile.props.get("snapshot_id"))
        .or_else(|| tile.props.get("snapshot"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// Resolve the display title for a `TileKind::Archive` tile.
pub fn resolved_title(s: &State, tile: &TileRecord) -> String {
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
    if !tile_trimmed.is_empty() && tile_trimmed != "Web archive" {
        return tile_trimmed.to_owned();
    }
    let archive_id = archive_id_of(tile);
    if !archive_id.is_empty()
        && let Some(rec) = s.viewers.webarchive.by_id.get(&archive_id)
        && let Some(detail) = rec.detail.as_ref()
        && !detail.item.title.trim().is_empty()
    {
        return detail.item.title.trim().to_owned();
    }
    if !tile_trimmed.is_empty() {
        tile_trimmed.to_owned()
    } else {
        "Web archive".to_owned()
    }
}

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let archive_id = archive_id_of(tile);
    let snapshot_id = snapshot_id_of(tile);

    let host_session = host::host_session_of(s, tile)
        .unwrap_or(tile.host_session.as_str())
        .to_owned();
    let view_host = ViewHost::Tile {
        tile_id: tile.id.clone(),
        host_session,
        is_first_panel: ctx.is_first_panel,
        tiled: ctx.tiled,
    };

    let content = if archive_id.is_empty() {
        let t = tok(cx);
        col()
            .key(format!("tile/{}/archive-empty", tile.id))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .padding(24.0)
            .child(
                text("No archive selected.")
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    } else {
        crate::viewers::webarchive::view(s, cx, &archive_id, snapshot_id.as_deref(), &view_host)
    };

    let body = col()
        .key(format!("tile/{}/archive-body", tile.id))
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
