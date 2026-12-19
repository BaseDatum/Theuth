//! Port of `crates/desktop/ui/src/components/tiles/kinds/media.tsx`:
//! renders a media / attachment viewer tile inside [`TileFrame`], displaying the media metadata,
//! caption, MIME/path details, `"Removed from context · archive only"` subtitle when removed,
//! and copy/open actions.

use rune::{Cx, El, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, TileFrameOptions, header_icon_button};
use crate::panes::TileRecord;
use crate::theme::{radius, text_base, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{ButtonSize, ButtonVariant, button};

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
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let path = item
        .get("path")
        .or_else(|| item.get("url"))
        .or_else(|| item.get("src"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let caption = item
        .get("caption")
        .or_else(|| item.get("alt"))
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

    let mut card = col()
        .key(format!("tile/{tile_id}/media-card"))
        .w(520.0)
        .max_w_full()
        .padding(24.0)
        .gap(12.0)
        .radius(t.radius)
        .fill(t.card)
        .border(1.0, t.border)
        .items_center()
        .child(
            el().size(48.0, 48.0)
                .radius(radius::LG)
                .fill(t.muted)
                .center()
                .child(icons::image(24.0, t.fg_secondary)),
        )
        .child(
            text(name)
                .font(text_base(weight::SEMIBOLD))
                .color(t.foreground)
                .truncate()
                .max_w_full(),
        );

    if removed {
        card = card.child(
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

    if !caption.is_empty() {
        card = card.child(
            text(caption)
                .font(text_sm(weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    }

    if !path.is_empty() {
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(8.0)
                .radius(radius::MD)
                .fill(t.bg_layer_2.alpha(0.45))
                .border(1.0, t.border_subtle)
                .child(
                    text(path)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    if !path.is_empty() {
        let copy_str = path.to_string();
        card = card.child(
            row()
                .gap(8.0)
                .mt(4.0)
                .items_center()
                .child(
                    button(cx, "Copy reference", ButtonVariant::Outline, ButtonSize::Sm)
                        .key(format!("tile/{tile_id}/media-copy-btn"))
                        .on_press(move |_s: &mut State, tx: &mut Tx| {
                            tx.copy(copy_str.clone());
                        }),
                ),
        );
    }

    let body = col()
        .key(format!("tile/{tile_id}/media-body"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .padding(24.0)
        .center()
        .child(card);

    tile_frame::view_with_options(
        s,
        cx,
        tile,
        ctx.is_first_panel,
        ctx.tiled,
        actions,
        body,
        TileFrameOptions {
            subtitle_override,
            ..Default::default()
        },
    )
}
