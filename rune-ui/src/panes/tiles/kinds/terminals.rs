//! Port of `crates/desktop/ui/src/components/tiles/kinds/terminals.tsx` and
//! `crates/desktop/ui/src/components/chat/PoppedTerminalStub.tsx`:
//! placeholder Terminals surface rendered inside a full [`TileFrame`], plus the
//! `popped_terminal_stub` placeholder shown when a PTY terminal is open in a secondary window.

use rune::{Cx, El, Tx, col, el, text};

use crate::app::State;
use crate::icons;
use crate::panes::lib_popout;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame;
use crate::panes::{PopoutTarget, TileRecord};
use crate::theme::{radius, text_sm, text_xs, tok, weight};
use crate::ui::{ButtonSize, ButtonVariant, button};

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let pty_id = tile
        .props
        .get("ptyId")
        .or_else(|| tile.props.get("jobId"))
        .or_else(|| tile.props.get("id"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .unwrap_or(tile.key.as_str());

    // If this terminal tile is currently popped out into a secondary window, show the stub
    // matching `PoppedTerminalStub.tsx` inside the main-window pane.
    let pop_key = lib_popout::popout_label(&PopoutTarget::Tile(tile.id.clone()));
    if ctx.tiled && s.panes.popouts.contains_key(&pop_key) {
        let title = crate::panes::tiles::registry::tile_title(s, tile);
        let body = popped_terminal_stub(cx, &tile.id, &title, pop_key);
        return tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body);
    }

    let summary = if pty_id.is_empty() {
        "kind: terminals".to_string()
    } else {
        format!("kind: terminals · {pty_id}")
    };

    let body = tile_frame::view_placeholder_body(s, cx, "Terminals", &summary);
    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}

/// Port of `PoppedTerminalStub.tsx`: centered stub shown when a terminal is hosted in another
/// window, offering a button to bring that window to the front.
pub fn popped_terminal_stub(
    cx: &mut Cx<State>,
    tile_id: &str,
    title: &str,
    window_key: String,
) -> El {
    let t = tok(cx);
    col()
        .key(format!("tile/{tile_id}/popped-terminal-stub"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .padding(24.0)
        .gap(12.0)
        .child(
            el().size(40.0, 40.0)
                .radius(radius::LG)
                .fill(t.muted)
                .center()
                .child(icons::terminal(20.0, t.fg_secondary)),
        )
        .child(
            text(format!("{title} is open in another window"))
                .font(text_sm(weight::MEDIUM))
                .color(t.foreground),
        )
        .child(
            text("Only one window can attach to an interactive terminal at a time.")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(
            button(cx, "Bring to front", ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("tile/{tile_id}/focus-popped-terminal"))
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    tx.focus_window(window_key.clone());
                }),
        )
}
