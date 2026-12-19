//! Port of `crates/desktop/ui/src/components/tiles/kinds/diff.tsx`:
//! renders a diff viewer inside [`TileFrame`] using [`crate::session::code_cards::view_diff_body`],
//! with unified/split layout toggle, live `DiffViewRead` refresh when a diff spec is attached,
//! and copy-patch header controls.

use rune::{Color, Cursor, Cx, El, Tx, el, row, text};

use crate::app::State;
use crate::icons;
use crate::panes::tiles::host;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, header_icon_button};
use crate::panes::TileRecord;
use crate::theme::{radius, text_xs, tok, weight};
use crate::wire::methods::DiffViewRead;
use crate::wire::types::ArtifactDiffSpecInput;

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let t = tok(cx);
    let tile_id = tile.id.clone();

    let path = tile
        .props
        .get("path")
        .or_else(|| tile.props.get("file"))
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| {
            if tile.title.trim().is_empty() {
                "diff"
            } else {
                tile.title.as_str()
            }
        });

    let before = tile
        .props
        .get("before")
        .or_else(|| tile.props.get("oldText"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let after = tile
        .props
        .get("after")
        .or_else(|| tile.props.get("newText"))
        .or_else(|| tile.props.get("text"))
        .or_else(|| tile.props.get("patch"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let split_key = format!("tile/{tile_id}/diff-split");
    let split = s.ui.is_open(&split_key);

    let mut actions = Vec::new();

    // Unified / Split segmented layout toggle
    let toggle_unified_key = split_key.clone();
    let toggle_split_key = split_key.clone();
    let layout_toggle = row()
        .key(format!("tile/{tile_id}/diff-mode"))
        .shrink_by(0.0)
        .padding(2.0)
        .gap(2.0)
        .radius(radius::MD)
        .fill(t.muted.alpha(0.6))
        .border(1.0, t.border_subtle)
        .items_center()
        .child(mode_pill(
            cx,
            format!("tile/{tile_id}/diff-unified"),
            "Unified",
            !split,
            move |s: &mut State, _tx: &mut Tx| {
                s.ui.close(&toggle_unified_key);
            },
        ))
        .child(mode_pill(
            cx,
            format!("tile/{tile_id}/diff-split-btn"),
            "Split",
            split,
            move |s: &mut State, _tx: &mut Tx| {
                s.ui.open(toggle_split_key.clone());
            },
        ));
    actions.push(layout_toggle);

    // Optional Refresh via DiffViewRead when tile carries a wire diff spec
    if let Some(spec_val) = tile.props.get("spec")
        && let Ok(spec) = serde_json::from_value::<ArtifactDiffSpecInput>(spec_val.clone())
        && let Some(host_session) = host::host_session_of(s, tile).map(str::to_owned)
    {
        let refresh_tile_id = tile_id.clone();
        actions.push(header_icon_button(
            cx,
            format!("tile/{tile_id}/diff-refresh"),
            "Refresh diff",
            icons::rotate_cw(15.0, t.fg_secondary).group_color(t.foreground),
            false,
            move |s: &mut State, _tx: &mut Tx| {
                let tid = refresh_tile_id.clone();
                s.rpc.call::<DiffViewRead>(
                    (host_session.clone(), spec.clone()),
                    move |s, res, _tx| {
                        if let Ok(diff_text) = res
                            && let Some(rec) = s.panes.tiles.get_mut(&tid)
                            && let Some(obj) = rec.props.as_object_mut()
                        {
                            obj.insert(
                                "text".to_string(),
                                serde_json::Value::String(diff_text.text),
                            );
                            obj.insert(
                                "added".to_string(),
                                serde_json::Value::from(diff_text.added),
                            );
                            obj.insert(
                                "removed".to_string(),
                                serde_json::Value::from(diff_text.removed),
                            );
                        }
                    },
                );
            },
        ));
    }

    // Copy patch / diff text
    let copy_text = after.to_string();
    actions.push(header_icon_button(
        cx,
        format!("tile/{tile_id}/diff-copy"),
        "Copy diff",
        icons::copy(15.0, t.fg_secondary).group_color(t.foreground),
        copy_text.is_empty(),
        move |_s: &mut State, tx: &mut Tx| {
            tx.copy(copy_text.clone());
        },
    ));

    let body_key = format!("tile/{tile_id}/diff-body");
    let body = crate::session::code_cards::view_diff_body(
        s, cx, &body_key, before, after, path, split,
    );

    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, actions, body)
}

fn mode_pill(
    cx: &mut Cx<State>,
    key: String,
    label: &'static str,
    active: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .cursor(Cursor::Pointer)
        .px(8.0)
        .py(3.0)
        .radius(radius::SM)
        .fill(if active { t.background } else { Color::TRANSPARENT })
        .on_press(on_press)
        .child(
            text(label)
                .font(text_xs(if active {
                    weight::MEDIUM
                } else {
                    weight::NORMAL
                }))
                .color(if active { t.foreground } else { t.fg_secondary }),
        )
}
