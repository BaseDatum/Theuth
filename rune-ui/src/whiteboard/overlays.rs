//! Whiteboard screen-space overlays: live gesture vector shapes (marquee, lasso,
//! frame rubberband, resize preview, snap guides, live rubberband link), wet ink,
//! pen/eraser cursor ring, selected-ink halo, remote peer cursors from `doc_sync`,
//! floating SelectionBar, offscreen AgentUpdating chevrons, and Quick-Connect menu.
//!
//! Ported from `crates/desktop/ui/src/components/whiteboard/canvas/Overlays.tsx`.
//! Owned by lane `whiteboard-canvas`.

use rune::{
    Color, Cursor, Cx, El, LoopSpec, Shape, Tx, canvas, col, el, row, text,
};

use crate::app::State;
use crate::icons;
use crate::theme::{tok, weight};

use super::geom::world_to_screen;
use super::input::{
    InlineEditTarget, QuickConnectMenu, clear_all_selection, commit_inline_edit,
    delete_selected_all, duplicate_selection, exact_world_rect, pan_to_card,
    quick_connect_new_sticky, start_inline_edit, view_inline_editor, with_runtime,
};
use super::lasso::{rect_intersects, strokes_combined_bbox};
use super::model::{Card, CardState, Viewport};

/// Renders all screen-space whiteboard overlays (layer 6).
///
/// Frozen cross-lane seam signature — do not alter.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    let Some(ob) = s.whiteboard.open.get(doc_id) else {
        return el().key(format!("wb:{doc_id}:overlays:empty"));
    };

    let (
        live_overlay,
        live_wet_ink,
        live_hover_dot,
        view_size,
        selected_ink,
        quick_connect,
        link_click_from,
        editing_session,
    ) = with_runtime(doc_id, ob.viewport, |rt| {
        (
            rt.live_overlay.clone(),
            rt.live_wet_ink.clone(),
            rt.live_hover_dot.clone(),
            rt.view_size,
            rt.selected_ink.clone(),
            rt.quick_connect.clone(),
            rt.link_click_from.clone(),
            rt.inline_edit.clone(),
        )
    });

    let vp = ob.viewport;

    let mut root = el()
        .key(format!("wb:{doc_id}:overlays"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .clip_soft(0.0);

    // 1. Live vector overlay (marquee, lasso, frame rubberband, resize preview, snap guides, link rubberband)
    root = root.child(
        el()
            .key(format!("wb:{doc_id}:ov:live"))
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .live_shape(&live_overlay),
    );

    // 2. Live wet ink stroke preview
    root = root.child(
        el()
            .key(format!("wb:{doc_id}:ov:wetink"))
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .live_shape(&live_wet_ink),
    );

    // 3. Live pen / highlighter / eraser cursor indicator
    root = root.child(
        el()
            .key(format!("wb:{doc_id}:ov:hoverdot"))
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .live_shape(&live_hover_dot),
    );

    // 4. Selected-ink bounding halo (when ink strokes are lassoed/selected)
    if !selected_ink.is_empty() {
        let sel_strokes = selected_ink
            .iter()
            .filter_map(|id| ob.board.ink.get(id));
        if let Some([wx, wy, ww, wh]) = strokes_combined_bbox(sel_strokes) {
            let (sx0, sy0) = world_to_screen(vp, wx, wy);
            let (sx1, sy1) = world_to_screen(vp, wx + ww, wy + wh);
            let rx = (sx0.min(sx1) - 6.0) as f32;
            let ry = (sy0.min(sy1) - 6.0) as f32;
            let rw = ((sx1 - sx0).abs() + 12.0).max(16.0) as f32;
            let rh = ((sy1 - sy0).abs() + 12.0).max(16.0) as f32;
            root = root.child(
                el()
                    .key(format!("wb:{doc_id}:ov:inkhalo"))
                    .absolute(rx, ry)
                    .size(rw, rh)
                    .radius(8.0)
                    .fill(t.fg_accent.alpha(0.06))
                    .border(1.5, t.fg_accent.alpha(0.85))
                    .border_dash(5.0, 4.0),
            );
        }
    }

    // 5. Remote peer cursors from `doc_sync::PeerPresence`
    if let Some(ch) = s.doc_sync.channels.get(doc_id) {
        let palette = [t.wb_blue, t.wb_green, t.wb_amber, t.wb_red, t.wb_violet];
        let vw = view_size[0].max(320.0);
        let vh = view_size[1].max(240.0);

        for peer in ch.awareness.peers.values() {
            let Some((wx, wy)) = peer.cursor_xy else {
                continue;
            };
            let (sx, sy) = world_to_screen(vp, wx as f64, wy as f64);
            let sx = sx as f32;
            let sy = sy as f32;
            if sx < -48.0 || sy < -48.0 || sx > vw + 48.0 || sy > vh + 48.0 {
                continue;
            }
            let color = peer
                .color
                .as_deref()
                .and_then(rune::hex)
                .unwrap_or_else(|| {
                    let hash = peer
                        .client_id
                        .bytes()
                        .fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
                    palette[hash % palette.len()]
                });
            let label = if peer.name.is_empty() {
                "Peer"
            } else {
                peer.name.as_str()
            };

            let pointer_shape = Shape::new().fill(
                [[0.0, 0.0], [11.0, 9.5], [5.5, 10.5], [2.5, 15.0]],
                color,
            );

            root = root.child(
                el()
                    .key(format!("wb:{doc_id}:ov:peer:{}", peer.client_id))
                    .absolute(sx, sy)
                    .child(canvas(pointer_shape).size(14.0, 16.0))
                    .child(
                        el()
                            .absolute(11.0, 12.0)
                            .px(6.0)
                            .py(2.0)
                            .radius(999.0)
                            .fill(color)
                            .shadow(2.0, 6.0, t.fg_primary.alpha(0.18))
                            .child(
                                text(label).font(crate::theme::text_px(10.5, 13.0, weight::SEMIBOLD))
                                    .color(t.fg_inverse)
                                    .nowrap(),
                            ),
                    ),
            );
        }
    }

    // 6. Click-to-link active hint pill
    if link_click_from.is_some() {
        let doc_cancel = doc_id.to_string();
        root = root.child(
            row()
                .key(format!("wb:{doc_id}:ov:linkhint"))
                .pin(Some(0.0), Some(14.0), Some(0.0), None)
                .center()
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .px(12.0)
                        .py(6.0)
                        .radius(999.0)
                        .fill(t.bg_elevated)
                        .border(1.0, t.fg_accent.alpha(0.6))
                        .shadow(4.0, 14.0, t.fg_primary.alpha(0.14))
                        .child(
                            text("Click another card's port to connect").font(crate::theme::text_px(11.5, 15.0, weight::MEDIUM))
                            .color(t.fg_primary)
                            .nowrap(),
                        )
                        .child(
                            row()
                                .items_center()
                                .px(5.0)
                                .py(2.0)
                                .radius(4.0)
                                .hover_fill(t.bg_layer_2)
                                .cursor(Cursor::Pointer)
                                .on_press(move |s: &mut State| {
                                    let vp = s
                                        .whiteboard
                                        .open
                                        .get(&doc_cancel)
                                        .map(|o| o.viewport)
                                        .unwrap_or_default();
                                    with_runtime(&doc_cancel, vp, |rt| {
                                        rt.link_click_from = None;
                                    });
                                })
                                .child(icons::x(12.0, t.fg_secondary)),
                        ),
                ),
        );
    }

    // 7. Offscreen AgentUpdating chevron indicators pinned along viewport edges
    let tight_world = exact_world_rect(vp, view_size);
    for card in ob.board.cards.values() {
        if card.state != CardState::AgentUpdating {
            continue;
        }
        if rect_intersects(tight_world, [card.x, card.y, card.w, card.h]) {
            continue;
        }
        root = root.child(build_offscreen_agent_pill(doc_id, card, vp, view_size, &t));
    }

    // 8. Multi-selection (or ink-selection) floating SelectionBar at bottom-center
    let card_cnt = ob.selected_cards.len();
    let frame_cnt = ob.selected_frames.len();
    let link_cnt = ob.selected_links.len();
    let ink_cnt = selected_ink.len();
    let total_sel = card_cnt + frame_cnt + link_cnt + ink_cnt;
    if total_sel >= 2 || ink_cnt > 0 {
        let editing_multi_dim = editing_session.as_ref().and_then(|ed| {
            if matches!(ed.target, InlineEditTarget::DimSelection) {
                Some(ed)
            } else {
                None
            }
        });
        root = root.child(build_selection_bar(
            doc_id,
            card_cnt,
            frame_cnt,
            link_cnt,
            ink_cnt,
            editing_multi_dim,
            &t,
        ));
    }

    // 9. Quick-Connect floating popover when link drag is dropped on empty space
    if let Some(qc) = quick_connect {
        root = root.child(build_quick_connect_menu(doc_id, &qc, view_size, &t));
    }

    root
}

fn build_offscreen_agent_pill(
    doc_id: &str,
    card: &Card,
    vp: Viewport,
    view_size: [f32; 2],
    t: &crate::theme::Tok,
) -> El {
    let vw = view_size[0].max(320.0);
    let vh = view_size[1].max(240.0);
    let (sx, sy) = world_to_screen(vp, card.x + card.w * 0.5, card.y + card.h * 0.5);
    let sx = sx as f32;
    let sy = sy as f32;

    let pad_x = 18.0_f32;
    let pad_y = 24.0_f32;
    let cx = sx.clamp(pad_x, (vw - 150.0).max(pad_x));
    let cy = sy.clamp(pad_y, (vh - 44.0).max(pad_y));

    let chevron = if sx < 0.0 {
        icons::chevron_left(13.0, t.fg_accent)
    } else if sx > vw {
        icons::chevron_right(13.0, t.fg_accent)
    } else if sy < 0.0 {
        icons::chevron_up(13.0, t.fg_accent)
    } else {
        icons::chevron_down(13.0, t.fg_accent)
    };

    let title = if card.title.is_empty() {
        "Agent editing".to_string()
    } else {
        card.title.clone()
    };
    let doc_go = doc_id.to_string();
    let cid_go = card.id.clone();

    row()
        .key(format!("wb:{doc_id}:ov:offscreen:{}", card.id))
        .absolute(cx, cy)
        .items_center()
        .gap(5.0)
        .px(10.0)
        .py(5.0)
        .radius(999.0)
        .fill(t.bg_elevated)
        .border(1.0, t.fg_accent.alpha(0.65))
        .hover_fill(t.bg_layer_2)
        .shadow(4.0, 12.0, t.fg_primary.alpha(0.16))
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| {
            pan_to_card(s, &doc_go, &cid_go);
        })
        .child(
            el()
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(t.fg_accent)
                .looping(LoopSpec::opacity(1.2, 0.0, 0.25, 1.0)),
        )
        .child(chevron)
        .child(
            text(title).font(crate::theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_primary)
                .max_w(120.0)
                .nowrap()
                .truncate(),
        )
}

fn build_selection_bar(
    doc_id: &str,
    card_cnt: usize,
    frame_cnt: usize,
    link_cnt: usize,
    ink_cnt: usize,
    editing_multi_dim: Option<&super::input::InlineEditSession>,
    t: &crate::theme::Tok,
) -> El {
    let mut parts = Vec::new();
    if card_cnt > 0 {
        parts.push(if card_cnt == 1 {
            "1 card".to_string()
        } else {
            format!("{card_cnt} cards")
        });
    }
    if frame_cnt > 0 {
        parts.push(if frame_cnt == 1 {
            "1 frame".to_string()
        } else {
            format!("{frame_cnt} frames")
        });
    }
    if link_cnt > 0 {
        parts.push(if link_cnt == 1 {
            "1 link".to_string()
        } else {
            format!("{link_cnt} links")
        });
    }
    if ink_cnt > 0 {
        parts.push(if ink_cnt == 1 {
            "1 stroke".to_string()
        } else {
            format!("{ink_cnt} strokes")
        });
    }
    let summary = parts.join(" · ");

    let mut pill = row()
        .items_center()
        .gap(4.0)
        .px(10.0)
        .py(6.0)
        .radius(10.0)
        .fill(t.bg_elevated)
        .border(1.0, t.border_default)
        .shadow(6.0, 20.0, t.fg_primary.alpha(0.18))
        .child(
            text(summary).font(crate::theme::text_px(11.5, 15.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .px(4.0)
                .nowrap(),
        );

    if let Some(session) = editing_multi_dim {
        let doc_ok = doc_id.to_string();
        pill = pill
            .child(el().size(1.0, 14.0).fill(t.border_subtle))
            .child(
                el().min_w(140.0).max_w(220.0).child(view_inline_editor(
                    doc_id,
                    session,
                    "Dim reason (optional)…",
                    crate::theme::text_px(11.5, 15.0, weight::NORMAL),
                    t.fg_primary,
                    t.fg_tertiary,
                    t.fg_accent,
                    t.fg_accent.alpha(0.22),
                )),
            )
            .child(
                el()
                    .px(8.0)
                    .py(3.5)
                    .radius(6.0)
                    .fill(t.fg_accent)
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        commit_inline_edit(s, &doc_ok, tx);
                    })
                    .child(
                        text("Dim").font(crate::theme::text_px(11.0, 14.0, weight::SEMIBOLD))
                            .color(t.fg_inverse)
                            .nowrap(),
                    ),
            );
    } else {
        if card_cnt > 0 {
            let doc_dim = doc_id.to_string();
            let doc_dup = doc_id.to_string();
            pill = pill
                .child(el().size(1.0, 14.0).fill(t.border_subtle))
                .child(
                    row()
                        .key(format!("wb:{doc_id}:ov:sel:dim"))
                        .items_center()
                        .gap(4.0)
                        .px(7.0)
                        .py(4.0)
                        .radius(6.0)
                        .hover_fill(t.bg_layer_2)
                        .cursor(Cursor::Pointer)
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            start_inline_edit(
                                s,
                                &doc_dim,
                                InlineEditTarget::DimSelection,
                                String::new(),
                                false,
                                tx,
                            );
                        })
                        .child(icons::eye_off(12.0, t.fg_secondary))
                        .child(
                            text("Dim").font(crate::theme::text_px(11.0, 14.0, weight::MEDIUM))
                                .color(t.fg_primary)
                                .nowrap(),
                        ),
                )
                .child(
                    row()
                        .key(format!("wb:{doc_id}:ov:sel:dup"))
                        .items_center()
                        .gap(4.0)
                        .px(7.0)
                        .py(4.0)
                        .radius(6.0)
                        .hover_fill(t.bg_layer_2)
                        .cursor(Cursor::Pointer)
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            duplicate_selection(s, &doc_dup, tx);
                        })
                        .child(icons::plus(12.0, t.fg_secondary))
                        .child(
                            text("Duplicate").font(crate::theme::text_px(11.0, 14.0, weight::MEDIUM))
                                .color(t.fg_primary)
                                .nowrap(),
                        ),
                );
        }

        let doc_del = doc_id.to_string();
        let doc_clr = doc_id.to_string();
        pill = pill
            .child(el().size(1.0, 14.0).fill(t.border_subtle))
            .child(
                row()
                    .key(format!("wb:{doc_id}:ov:sel:del"))
                    .items_center()
                    .gap(4.0)
                    .px(7.0)
                    .py(4.0)
                    .radius(6.0)
                    .hover_fill(t.destructive.alpha(0.12))
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        delete_selected_all(s, &doc_del, tx);
                    })
                    .child(icons::trash_2(12.0, t.destructive))
                    .child(
                        text("Delete").font(crate::theme::text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.destructive)
                            .nowrap(),
                    ),
            )
            .child(
                row()
                    .key(format!("wb:{doc_id}:ov:sel:clear"))
                    .items_center()
                    .px(5.0)
                    .py(4.0)
                    .radius(6.0)
                    .hover_fill(t.bg_layer_2)
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State| {
                        clear_all_selection(s, &doc_clr);
                    })
                    .child(icons::x(12.0, t.fg_secondary)),
            );
    }

    row()
        .key(format!("wb:{doc_id}:ov:selbar"))
        .pin(Some(0.0), None, Some(0.0), Some(20.0))
        .center()
        .child(pill)
}

fn build_quick_connect_menu(
    doc_id: &str,
    qc: &QuickConnectMenu,
    view_size: [f32; 2],
    t: &crate::theme::Tok,
) -> El {
    let vw = view_size[0].max(320.0);
    let vh = view_size[1].max(240.0);
    let x = qc.screen_xy.0.clamp(12.0, (vw - 210.0).max(12.0));
    let y = qc.screen_xy.1.clamp(12.0, (vh - 96.0).max(12.0));

    let doc_add = doc_id.to_string();
    let from_id = qc.from_card_id.clone();
    let from_port = qc.from_port;
    let world_xy = qc.world_xy;

    let doc_cancel = doc_id.to_string();

    col()
        .key(format!("wb:{doc_id}:ov:qc"))
        .absolute(x, y)
        .min_w(190.0)
        .padding(4.0)
        .gap(2.0)
        .radius(10.0)
        .fill(t.bg_elevated)
        .border(1.0, t.border_default)
        .shadow(6.0, 20.0, t.fg_primary.alpha(0.18))
        .child(
            row()
                .key(format!("wb:{doc_id}:ov:qc:sticky"))
                .items_center()
                .gap(7.0)
                .px(8.0)
                .py(6.0)
                .radius(6.0)
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    quick_connect_new_sticky(s, &doc_add, &from_id, from_port, world_xy, tx);
                })
                .child(icons::plus(13.0, t.fg_accent))
                .child(
                    text("New sticky linked here").font(crate::theme::text_px(12.0, 16.0, weight::MEDIUM))
                    .color(t.fg_primary)
                    .nowrap(),
                ),
        )
        .child(
            row()
                .key(format!("wb:{doc_id}:ov:qc:cancel"))
                .items_center()
                .gap(7.0)
                .px(8.0)
                .py(6.0)
                .radius(6.0)
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State| {
                    let vp = s
                        .whiteboard
                        .open
                        .get(&doc_cancel)
                        .map(|o| o.viewport)
                        .unwrap_or_default();
                    with_runtime(&doc_cancel, vp, |rt| {
                        rt.quick_connect = None;
                    });
                })
                .child(icons::x(13.0, t.fg_secondary))
                .child(
                    text("Cancel").font(crate::theme::text_px(12.0, 16.0, weight::NORMAL))
                        .color(t.fg_secondary)
                        .nowrap(),
                ),
        )
}
