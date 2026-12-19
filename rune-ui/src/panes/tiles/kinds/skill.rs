//! Port of `crates/desktop/ui/src/components/tiles/kinds/skill.tsx`:
//! renders a Skill markdown viewer focused on `props["name"]` (`crate::library::skills::view`)
//! inside a [`TileFrame`] with `ViewHost::Tile`.

use rune::{Cx, El, col};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::panes::lib_tiles;
use crate::panes::tiles::host;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, TileFrameOptions};
use crate::panes::TileRecord;

/// Extract the focused skill name from `TileKind::Skill` props (`name`, `skill`, `path`)
/// or fallback `tile.key`.
pub fn skill_name_of(tile: &TileRecord) -> Option<String> {
    let raw = tile
        .props
        .get("name")
        .or_else(|| tile.props.get("skill"))
        .or_else(|| tile.props.get("path"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| {
            let k = tile.key.trim();
            if k.is_empty() { None } else { Some(k) }
        })?;

    let clean = raw.split(['?', '#']).next().unwrap_or(raw);
    let stripped = clean.strip_prefix("/skills/").unwrap_or(clean);
    let trimmed = stripped.trim_matches('/');
    if trimmed.is_empty() || trimmed == "skills" {
        None
    } else {
        Some(lib_tiles::decode_uri_component(trimmed))
    }
}

/// Resolve the display title for a `TileKind::Skill` tile.
pub fn resolved_title(_s: &State, tile: &TileRecord) -> String {
    if let Some(name) = skill_name_of(tile) {
        return name;
    }
    let trimmed = tile.title.trim();
    if !trimmed.is_empty() {
        trimmed.to_owned()
    } else {
        "Skill".to_owned()
    }
}

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let skill_name = skill_name_of(tile);
    let session = tile
        .props
        .get("session")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| host::host_session_of(s, tile));

    let host_session = session
        .unwrap_or(tile.host_session.as_str())
        .to_owned();
    let view_host = ViewHost::Tile {
        tile_id: tile.id.clone(),
        host_session,
        is_first_panel: ctx.is_first_panel,
        tiled: ctx.tiled,
    };

    let content = crate::library::skills::view(s, cx, skill_name.as_deref(), session, &view_host);

    let body = col()
        .key(format!("tile/{}/skill-body", tile.id))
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
