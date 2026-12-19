//! Port of `crates/desktop/ui/src/components/tiles/kinds/media.tsx`:
//! renders a media / attachment viewer tile inside [`TileFrame`], displaying the media metadata,
//! caption, MIME/path details, `"Removed from context · archive only"` subtitle when removed,
//! and copy/open actions.

use rune::{Cx, El, ScrollSpec, Tx, col, row, text};
use serde_json::json;

use crate::app::State;
use crate::icons;
use crate::panes::tiles::host;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, TileFrameOptions, header_icon_button};
use crate::panes::TileRecord;
use crate::session::{CardCtx, Entry, EntryKind, ToolStatus};
use crate::theme::{radius, text_xs, tok, weight};

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let t = tok(cx);
    let tile_id = tile.id.clone();

    let item = tile.props.get("item").unwrap_or(&tile.props);

    let name = item
        .get("name")
        .or_else(|| item.get("filename"))
        .or_else(|| item.get("title"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if tile.title.trim().is_empty() {
                "Media"
            } else {
                tile.title.as_str()
            }
        });

    let mime = item
        .get("mime")
        .or_else(|| item.get("mimeType"))
        .or_else(|| item.get("mime_type"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let path = item
        .get("path")
        .or_else(|| item.get("url"))
        .or_else(|| item.get("src"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let removed = item
        .get("occurrence")
        .and_then(|o| o.get("removed"))
        .and_then(|v| v.as_bool())
        .or_else(|| item.get("removed").and_then(|v| v.as_bool()))
        .unwrap_or(false);

    let subtitle_override = if removed {
        Some("Removed from context · archive only".to_string())
    } else if !mime.is_empty() {
        Some(mime.to_string())
    } else {
        None
    };

    let mut actions = Vec::new();
    if !path.is_empty() {
        let copy_path = path.to_string();
        actions.push(header_icon_button(
            cx,
            format!("tile/{tile_id}/media-copy"),
            "Copy path",
            icons::copy(15.0, t.fg_secondary).group_color(t.foreground),
            false,
            move |_s: &mut State, tx: &mut Tx| {
                tx.copy(copy_path.clone());
            },
        ));
    }

    if path.starts_with("http://") || path.starts_with("https://") {
        let open_url = path.to_string();
        actions.push(header_icon_button(
            cx,
            format!("tile/{tile_id}/media-open"),
            "Open externally",
            icons::external_link(15.0, t.fg_secondary).group_color(t.foreground),
            false,
            move |_s: &mut State, tx: &mut Tx| {
                let _ = tx.open_url(&open_url);
            },
        ));
    }

    let host_session = host::host_session_of(s, tile).unwrap_or(tile.host_session.as_str());
    let mut output_obj = item.as_object().cloned().unwrap_or_default();
    output_obj
        .entry("title".to_string())
        .or_insert_with(|| json!(name));
    if !mime.is_empty() {
        output_obj
            .entry("mime".to_string())
            .or_insert_with(|| json!(mime));
    }
    if !path.is_empty() {
        output_obj
            .entry("path".to_string())
            .or_insert_with(|| json!(path));
    }

    let is_av = mime.starts_with("video/")
        || mime.starts_with("audio/")
        || path.ends_with(".mp4")
        || path.ends_with(".mov")
        || path.ends_with(".webm")
        || path.ends_with(".mp3")
        || path.ends_with(".wav")
        || path.ends_with(".m4a")
        || path.ends_with(".ogg")
        || matches!(
            item.get("media_kind")
                .or_else(|| item.get("mediaKind"))
                .and_then(|v| v.as_str()),
            Some("video" | "audio")
        );

    let synthetic = Entry {
        id: format!("tile-media-{tile_id}"),
        seq: None,
        ts_ms: 0,
        removed,
        kind: EntryKind::Tool {
            call_id: format!("tile-media-{tile_id}"),
            name: if is_av {
                "show_media".to_owned()
            } else {
                "show_image".to_owned()
            },
            input: json!({ "path": path, "mime": mime, "title": name }),
            output: Some(serde_json::Value::Object(output_obj)),
            status: ToolStatus::Done,
            started_ms: 0,
            ended_ms: None,
            meta: item.clone(),
        },
    };

    let card_ctx = CardCtx {
        session_id: host_session,
        pane_leaf: &tile_id,
        read_only: removed,
        compact: false,
        wide: true,
        pane_width: 680.0,
    };

    let media_card = if is_av {
        crate::session::media_player::view(s, cx, &card_ctx, &synthetic)
    } else {
        crate::session::media_image::view(s, cx, &card_ctx, &synthetic)
    };

    let mut body_col = col()
        .key(format!("tile/{tile_id}/media-body"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .padding(16.0)
        .gap(10.0)
        .scroll(ScrollSpec { stick_bottom: false });

    if removed {
        body_col = body_col.child(
            row()
                .px(8.0)
                .py(3.0)
                .radius(radius::FULL)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border.alpha(0.4))
                .child(
                    text("Removed from context · archive only")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.status_warning_fg),
                ),
        );
    }

    body_col = body_col.child(media_card);

    tile_frame::view_with_options(
        s,
        cx,
        tile,
        ctx.is_first_panel,
        ctx.tiled,
        actions,
        body_col,
        TileFrameOptions {
            subtitle_override,
            ..Default::default()
        },
    )
}
