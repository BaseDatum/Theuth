//! Port of `crates/desktop/ui/src/components/tiles/kinds/diagram.tsx`:
//! renders a full-pane diagram inside [`TileFrame`] wrapped with
//! [`crate::session::diagram_frame::view_frame`], with header copy & reset controls.

use rune::{Cx, El, Tx, col, text};

use crate::app::State;
use crate::icons;
use crate::panes::tiles::host;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, header_icon_button};
use crate::panes::TileRecord;
use crate::theme::{radius, text_sm, text_xs_mono, tok, weight};

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let t = tok(cx);
    let tile_id = tile.id.clone();

    let label = tile
        .props
        .get("label")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if tile.title.trim().is_empty() {
                "Diagram"
            } else {
                tile.title.as_str()
            }
        });

    let svg_markup = tile
        .props
        .get("svg")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty());

    let source_text = tile
        .props
        .get("source")
        .or_else(|| tile.props.get("code"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty());

    let host_session = host::host_session_of(s, tile).unwrap_or(tile.host_session.as_str());

    let mut actions = Vec::new();
    if let Some(copy_payload) = svg_markup.or(source_text).map(str::to_owned) {
        actions.push(header_icon_button(
            cx,
            format!("tile/{tile_id}/diagram-copy"),
            "Copy source",
            icons::copy(15.0, t.fg_secondary).group_color(t.foreground),
            false,
            move |_s: &mut State, tx: &mut Tx| {
                tx.copy(copy_payload.clone());
            },
        ));
    }

    let reset_key = format!("tile/{tile_id}/diagram-reset");
    actions.push(header_icon_button(
        cx,
        format!("tile/{tile_id}/diagram-reset-btn"),
        "Reset view",
        icons::rotate_ccw(15.0, t.fg_secondary).group_color(t.foreground),
        false,
        move |s: &mut State, _tx: &mut Tx| {
            s.ui.toggle(&reset_key);
        },
    ));

    let inner = if let Some(src) = source_text.or(svg_markup) {
        col()
            .key(format!("tile/{tile_id}/diagram-inner"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .padding(16.0)
            .gap(8.0)
            .child(
                col()
                    .w_full()
                    .padding(12.0)
                    .radius(radius::MD)
                    .fill(t.card)
                    .border(1.0, t.border)
                    .child(
                        text(src)
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_secondary)
                            .w_full()
                            .wrap(),
                    ),
            )
    } else {
        col()
            .key(format!("tile/{tile_id}/diagram-empty"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .padding(24.0)
            .child(
                text("No diagram content available.")
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    };

    let frame_key = format!("tile/{tile_id}/diagram");
    let body =
        crate::session::diagram_frame::view_frame(s, cx, &frame_key, label, host_session, inner);

    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, actions, body)
}
