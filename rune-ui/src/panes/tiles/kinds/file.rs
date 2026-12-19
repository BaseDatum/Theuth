//! Port of `crates/desktop/ui/src/components/tiles/kinds/file.tsx`:
//! renders a syntax-highlighted file inside [`TileFrame`] using
//! [`crate::session::code_cards::view_file_body`], with `FileViewRead` refresh and Copy header
//! controls.

use rune::{Cx, El, Tx};

use crate::app::State;
use crate::icons;
use crate::panes::tiles::host;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, header_icon_button};
use crate::panes::TileRecord;
use crate::theme::tok;
use crate::wire::methods::FileViewRead;

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let t = tok(cx);
    let tile_id = tile.id.clone();

    let path = tile
        .props
        .get("path")
        .and_then(|v| v.as_str())
        .filter(|p| !p.is_empty())
        .unwrap_or(tile.key.as_str());

    let is_typst = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("typ"));
    if is_typst && !path.is_empty() {
        let host_session = host::host_session_of(s, tile);
        let body = crate::session::typst_card::view_file_doc_pane(
            s,
            cx,
            std::path::Path::new(path),
            &tile.title,
            host_session,
        );
        let subtitle_override = if tile.subtitle.is_none() {
            Some(path.to_string())
        } else {
            None
        };
        return tile_frame::view_with_options(
            s,
            cx,
            tile,
            ctx.is_first_panel,
            ctx.tiled,
            Vec::new(),
            body,
            tile_frame::TileFrameOptions {
                subtitle_override,
                ..Default::default()
            },
        );
    }

    let content = tile
        .props
        .get("content")
        .or_else(|| tile.props.get("text"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let lang = tile
        .props
        .get("lang")
        .and_then(|v| v.as_str())
        .filter(|l| !l.is_empty());

    let highlight_lines = match (
        tile.props.get("startLine").or_else(|| tile.props.get("line")).and_then(|v| v.as_u64()),
        tile.props.get("endLine").and_then(|v| v.as_u64()),
    ) {
        (Some(start), Some(end)) => Some((start as usize, end.max(start) as usize)),
        (Some(start), None) => Some((start as usize, start as usize)),
        _ => None,
    };

    let mut actions = Vec::new();

    if !path.is_empty()
        && let Some(host_session) = host::host_session_of(s, tile).map(str::to_owned)
    {
        let refresh_tile_id = tile_id.clone();
        let refresh_path = path.to_string();
        actions.push(header_icon_button(
            cx,
            format!("tile/{tile_id}/file-refresh"),
            "Refresh file",
            icons::rotate_cw(15.0, t.fg_secondary).group_color(t.foreground),
            false,
            move |s: &mut State, _tx: &mut Tx| {
                let tid = refresh_tile_id.clone();
                s.rpc.call::<FileViewRead>(
                    (host_session.clone(), refresh_path.clone(), None),
                    move |s, res, _tx| {
                        if let Ok(file_text) = res
                            && !file_text.unchanged
                            && let Some(rec) = s.panes.tiles.get_mut(&tid)
                            && let Some(obj) = rec.props.as_object_mut()
                        {
                            obj.insert(
                                "text".to_string(),
                                serde_json::Value::String(file_text.text),
                            );
                            obj.insert(
                                "lang".to_string(),
                                serde_json::Value::String(file_text.lang),
                            );
                            obj.insert(
                                "mtimeMs".to_string(),
                                serde_json::Value::from(file_text.mtime_ms),
                            );
                        }
                    },
                );
            },
        ));
    }

    let copy_text = content.to_string();
    actions.push(header_icon_button(
        cx,
        format!("tile/{tile_id}/file-copy"),
        "Copy file",
        icons::copy(15.0, t.fg_secondary).group_color(t.foreground),
        copy_text.is_empty(),
        move |_s: &mut State, tx: &mut Tx| {
            tx.copy(copy_text.clone());
        },
    ));

    let body_key = format!("tile/{tile_id}/file-body");
    let body = crate::session::code_cards::view_file_body(
        s,
        cx,
        &body_key,
        path,
        content,
        lang,
        highlight_lines,
    );

    let subtitle_override = if !path.is_empty() && tile.subtitle.is_none() {
        Some(path.to_string())
    } else {
        None
    };

    tile_frame::view_with_options(
        s,
        cx,
        tile,
        ctx.is_first_panel,
        ctx.tiled,
        actions,
        body,
        tile_frame::TileFrameOptions {
            subtitle_override,
            ..Default::default()
        },
    )
}
