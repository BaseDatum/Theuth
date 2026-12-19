//! Whiteboard LinkEdge Bezier curve renderer, midpoint hit pills, labels, and floating toolbar.
//!
//! Ported from `crates/desktop/ui/src/components/whiteboard/canvas/LinkEdge.tsx`.
//! Owned by lane `whiteboard-canvas`.

use rune::{
    Color, Cursor, Cx, El, LineCap, LineJoin, Shape, StrokeStyle, Tx, canvas, el, row, text,
};
use rune_kit::node_graph::{PortSide, cubic_bezier_controls, eval_cubic};

use crate::app::State;
use crate::icons;
use crate::theme::{tok, weight};

use super::input::{
    InlineEditTarget, arrowhead_poly, sample_cubic, start_inline_edit, view_inline_editor,
    visible_world_rect, with_runtime,
};
use super::lasso::rect_intersects;
use super::model::{Card, Link, Port};
use super::ops;

/// World-space anchor coordinates of a card's port.
pub fn port_world_pos(card: &Card, port: Port) -> (f64, f64) {
    match port {
        Port::North => (card.x + card.w * 0.5, card.y),
        Port::East => (card.x + card.w, card.y + card.h * 0.5),
        Port::South => (card.x + card.w * 0.5, card.y + card.h),
        Port::West => (card.x, card.y + card.h * 0.5),
    }
}

/// Maps whiteboard `Port` to `rune_kit::node_graph::PortSide`.
pub fn port_to_side(port: Port) -> PortSide {
    match port {
        Port::North => PortSide::Top,
        Port::East => PortSide::Right,
        Port::South => PortSide::Bottom,
        Port::West => PortSide::Left,
    }
}

/// Renders all visible link Bezier curves, arrowheads, midpoint labels, and selected link toolbar.
///
/// Frozen cross-lane seam signature — do not alter.
pub fn view_links(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    let Some(ob) = s.whiteboard.open.get(doc_id) else {
        return el().key(format!("wb:{doc_id}:links:empty"));
    };

    let (view_size, editing_session) = with_runtime(doc_id, ob.viewport, |rt| {
        (rt.view_size, rt.inline_edit.clone())
    });
    let vis_rect = visible_world_rect(ob.viewport, view_size);
    let zoom = ob.viewport.zoom.max(0.08) as f32;

    let mut layer = el()
        .key(format!("wb:{doc_id}:links"))
        .absolute(0.0, 0.0);

    for link in ob.board.links.values() {
        let (Some(from_card), Some(to_card)) = (
            ob.board.cards.get(&link.from_id),
            ob.board.cards.get(&link.to_id),
        ) else {
            continue;
        };

        let is_selected = ob.selected_links.contains(&link.id);
        let is_endpoint_selected = ob.selected_cards.contains(&link.from_id)
            || ob.selected_cards.contains(&link.to_id);
        let is_endpoint_hovered = ob.hovered_card.as_deref() == Some(link.from_id.as_str())
            || ob.hovered_card.as_deref() == Some(link.to_id.as_str());

        let (fx, fy) = port_world_pos(from_card, link.from_port);
        let (tx_w, ty_w) = port_world_pos(to_card, link.to_port);
        let p0 = [fx as f32, fy as f32];
        let p3 = [tx_w as f32, ty_w as f32];
        let (c1, c2) = cubic_bezier_controls(
            p0,
            port_to_side(link.from_port),
            p3,
            port_to_side(link.to_port),
        );

        let pad = 28.0_f32;
        let min_x = p0[0].min(p3[0]).min(c1[0]).min(c2[0]) - pad;
        let min_y = p0[1].min(p3[1]).min(c1[1]).min(c2[1]) - pad;
        let max_x = p0[0].max(p3[0]).max(c1[0]).max(c2[0]) + pad;
        let max_y = p0[1].max(p3[1]).max(c1[1]).max(c2[1]) + pad;
        let bw = (max_x - min_x).max(4.0);
        let bh = (max_y - min_y).max(4.0);

        // Viewport culling (always keep selected links)
        if !is_selected
            && !rect_intersects(
                vis_rect,
                [min_x as f64, min_y as f64, bw as f64, bh as f64],
            )
        {
            continue;
        }

        let lp0 = [p0[0] - min_x, p0[1] - min_y];
        let lc1 = [c1[0] - min_x, c1[1] - min_y];
        let lc2 = [c2[0] - min_x, c2[1] - min_y];
        let lp3 = [p3[0] - min_x, p3[1] - min_y];

        let (stroke_color, stroke_w) = if is_selected {
            (t.fg_accent, 2.25_f32)
        } else if is_endpoint_hovered || is_endpoint_selected {
            (t.fg_accent.mix(t.fg_secondary, 0.35), 2.0_f32)
        } else {
            (t.fg_tertiary.alpha(0.85), 1.65_f32)
        };

        let samples = sample_cubic(lp0, lc1, lc2, lp3, 30);
        let style = StrokeStyle::new()
            .with_cap(LineCap::Round)
            .with_join(LineJoin::Round);

        let mut shape = Shape::new();
        if is_selected {
            // Soft outer halo behind selected link
            shape = shape.stroke_styled(
                samples.clone(),
                false,
                (stroke_w + 5.0) / zoom.clamp(0.45, 2.5),
                style.clone(),
                t.fg_accent.alpha(0.18),
            );
        }
        shape = shape.stroke_styled(samples, false, stroke_w, style, stroke_color);

        // Arrowhead pointing into target port
        let arrow_scale = (1.0 / zoom.clamp(0.55, 2.0)).clamp(0.6, 1.5);
        let arrow = arrowhead_poly(lc2, lp3, 9.5 * arrow_scale, 5.2 * arrow_scale);
        shape = shape.fill(arrow, stroke_color);

        // Subtle origin port dot when selected
        if is_selected {
            let r = 3.5 * arrow_scale;
            shape = shape.rounded_rect([lp0[0] - r, lp0[1] - r, r * 2.0, r * 2.0], r, stroke_color);
        }

        layer = layer.child(
            canvas(shape)
                .key(format!("wb:{doc_id}:link:path:{}", link.id))
                .absolute(min_x, min_y)
                .size(bw, bh)
                .non_scaling_strokes(true),
        );

        // Screen-constant 12px half-width (24px band) hit targets sampled along the Bezier curve
        // so clicking anywhere within 12 screen px of the link selects it at any zoom level.
        let suppress_chrome = super::whiteboard_view::board_chrome(doc_id).present_mode
            || ob.tool == super::WhiteboardTool::Hand;
        let mid = eval_cubic(p0, c1, c2, p3, 0.5);
        let approx_screen_len = ((p3[0] - p0[0]).hypot(p3[1] - p0[1]) * zoom).max(24.0);
        let hit_steps = ((approx_screen_len / 18.0).ceil() as usize).clamp(4, 24);
        let hit_d_world = (24.0 / zoom).clamp(10.0, 240.0);
        let hit_r_world = hit_d_world * 0.5;
        for idx in 1..hit_steps {
            let t_param = idx as f32 / hit_steps as f32;
            if (t_param - 0.5).abs() < 0.04 {
                continue;
            }
            let pt = eval_cubic(p0, c1, c2, p3, t_param);
            let doc_sel = doc_id.to_string();
            let lid_sel = link.id.clone();
            layer = layer.child(
                el()
                    .key(format!("wb:{doc_id}:link:hit:{}:{idx}", link.id))
                    .absolute(pt[0] - hit_r_world, pt[1] - hit_r_world)
                    .size(hit_d_world, hit_d_world)
                    .radius(hit_r_world)
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        select_link(s, &doc_sel, &lid_sel, tx.mods().shift);
                    }),
            );
        }

        // Midpoint label pill (or transparent 24px screen-constant hit disc when unlabelled)
        let editing_this_label = editing_session.as_ref().and_then(|ed| {
            if matches!(&ed.target, InlineEditTarget::LinkLabel { link_id } if link_id == &link.id)
            {
                Some(ed)
            } else {
                None
            }
        });

        let label_el = build_link_midpoint(
            doc_id,
            link,
            mid,
            is_selected,
            editing_this_label,
            &t,
        );
        layer = layer.child(label_el);

        // Floating LinkToolbar when selected (selection-driven only; suppressed in Hand/Present)
        if is_selected && !suppress_chrome {
            let toolbar = build_link_toolbar(doc_id, link, mid, editing_this_label.is_some(), &t);
            layer = layer.child(toolbar);
        }
    }

    layer
}

fn select_link(s: &mut State, doc_id: &str, link_id: &str, additive: bool) {
    let Some(ob) = s.whiteboard.open.get_mut(doc_id) else {
        return;
    };
    if additive {
        if ob.selected_links.contains(link_id) {
            ob.selected_links.remove(link_id);
        } else {
            ob.selected_links.insert(link_id.to_string());
        }
    } else {
        ob.selected_cards.clear();
        ob.selected_frames.clear();
        ob.selected_links.clear();
        ob.selected_links.insert(link_id.to_string());
    }
    with_runtime(doc_id, ob.viewport, |rt| {
        rt.selected_ink.clear();
        rt.quick_connect = None;
    });
}

fn build_link_midpoint(
    doc_id: &str,
    link: &Link,
    mid: [f32; 2],
    is_selected: bool,
    editing_session: Option<&super::input::InlineEditSession>,
    t: &crate::theme::Tok,
) -> El {
    let doc_sel = doc_id.to_string();
    let lid_sel = link.id.clone();
    let doc_dbl = doc_id.to_string();
    let lid_dbl = link.id.clone();
    let initial_label = link.label.clone().unwrap_or_default();

    if let Some(session) = editing_session {
        return el()
            .key(format!("wb:{doc_id}:link:lbl:{}", link.id))
            .absolute(mid[0], mid[1])
            .screen_box(true)
            .offset(-64.0, -13.0)
            .min_w(128.0)
            .max_w(220.0)
            .px(8.0)
            .py(3.0)
            .radius(999.0)
            .fill(t.bg_elevated)
            .border(1.5, t.fg_accent)
            .shadow(2.0, 8.0, t.fg_primary.alpha(0.14))
            .child(view_inline_editor(
                doc_id,
                session,
                "Label…",
                crate::theme::text_px(11.0, 15.0, weight::MEDIUM),
                t.fg_primary,
                t.fg_tertiary,
                t.fg_accent,
                t.fg_accent.alpha(0.22),
            ));
    }

    if let Some(lbl) = link.label.as_deref().filter(|s| !s.is_empty()) {
        let approx_half_w = ((lbl.len() as f32 * 6.2) + 18.0).clamp(36.0, 160.0) * 0.5;
        el()
            .key(format!("wb:{doc_id}:link:lbl:{}", link.id))
            .absolute(mid[0], mid[1])
            .screen_box(true)
            .offset(-approx_half_w, -11.0)
            .px(8.0)
            .py(2.0)
            .radius(999.0)
            .fill(if is_selected {
                t.fg_accent.alpha(0.12)
            } else {
                t.bg_elevated.alpha(0.96)
            })
            .border(
                1.0,
                if is_selected {
                    t.fg_accent
                } else {
                    t.border_default
                },
            )
            .hover_border(t.fg_accent)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                select_link(s, &doc_sel, &lid_sel, tx.mods().shift);
            })
            .on_double_press(move |s: &mut State, tx: &mut Tx| {
                start_inline_edit(
                    s,
                    &doc_dbl,
                    InlineEditTarget::LinkLabel {
                        link_id: lid_dbl.clone(),
                    },
                    initial_label.clone(),
                    false,
                    tx,
                );
            })
            .child(
                text(lbl).font(crate::theme::text_px(11.0, 15.0, weight::MEDIUM))
                    .color(if is_selected {
                        t.fg_accent
                    } else {
                        t.fg_secondary
                    })
                    .nowrap(),
            )
    } else {
        // Transparent midpoint hit disc; hover reveals subtle circle so users can click/double-click
        el()
            .key(format!("wb:{doc_id}:link:lbl:{}", link.id))
            .absolute(mid[0], mid[1])
            .screen_box(true)
            .size(22.0, 22.0)
            .offset(-11.0, -11.0)
            .radius(11.0)
            .fill(if is_selected {
                t.fg_accent.alpha(0.16)
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(t.fg_accent.alpha(0.16))
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                select_link(s, &doc_sel, &lid_sel, tx.mods().shift);
            })
            .on_double_press(move |s: &mut State, tx: &mut Tx| {
                start_inline_edit(
                    s,
                    &doc_dbl,
                    InlineEditTarget::LinkLabel {
                        link_id: lid_dbl.clone(),
                    },
                    String::new(),
                    false,
                    tx,
                );
            })
    }
}

fn build_link_toolbar(
    doc_id: &str,
    link: &Link,
    mid: [f32; 2],
    is_editing_label: bool,
    t: &crate::theme::Tok,
) -> El {
    let doc_edit = doc_id.to_string();
    let lid_edit = link.id.clone();
    let label_init = link.label.clone().unwrap_or_default();

    let doc_flip = doc_id.to_string();
    let lid_flip = link.id.clone();

    let doc_del = doc_id.to_string();
    let lid_del = link.id.clone();

    let edit_btn = row()
        .key(format!("wb:{doc_id}:link:tb:edit:{}", link.id))
        .items_center()
        .gap(4.0)
        .px(7.0)
        .py(4.0)
        .radius(6.0)
        .fill(if is_editing_label {
            t.fg_accent.alpha(0.14)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            start_inline_edit(
                s,
                &doc_edit,
                InlineEditTarget::LinkLabel {
                    link_id: lid_edit.clone(),
                },
                label_init.clone(),
                false,
                tx,
            );
        })
        .child(icons::pencil(12.0, t.fg_secondary))
        .child(
            text(if link.label.as_deref().map_or(true, str::is_empty) {
                    "Label"
                } else {
                    "Edit"
                }).font(crate::theme::text_px(11.0, 14.0, weight::MEDIUM))
            .color(t.fg_primary)
            .nowrap(),
        );

    let flip_btn = row()
        .key(format!("wb:{doc_id}:link:tb:flip:{}", link.id))
        .items_center()
        .gap(4.0)
        .px(7.0)
        .py(4.0)
        .radius(6.0)
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let flipped = s
                .whiteboard
                .open
                .get(&doc_flip)
                .and_then(|ob| ob.board.links.get(&lid_flip))
                .map(|l| Link {
                    id: l.id.clone(),
                    from_id: l.to_id.clone(),
                    from_port: l.to_port,
                    to_id: l.from_id.clone(),
                    to_port: l.from_port,
                    label: l.label.clone(),
                });
            if let Some(next_link) = flipped {
                let lid = next_link.id.clone();
                ops::delete_link(s, &doc_flip, &lid_flip, tx);
                ops::add_link(s, &doc_flip, next_link, tx);
                if let Some(ob) = s.whiteboard.open.get_mut(&doc_flip) {
                    ob.selected_links.insert(lid);
                }
            }
        })
        .child(icons::arrow_left_right(12.0, t.fg_secondary))
        .child(
            text("Flip").font(crate::theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_primary)
                .nowrap(),
        );

    let del_btn = row()
        .key(format!("wb:{doc_id}:link:tb:del:{}", link.id))
        .items_center()
        .justify_end()
        .px(6.0)
        .py(4.0)
        .radius(6.0)
        .hover_fill(t.destructive.alpha(0.12))
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            ops::delete_link(s, &doc_del, &lid_del, tx);
            if let Some(ob) = s.whiteboard.open.get_mut(&doc_del) {
                ob.selected_links.remove(&lid_del);
            }
        })
        .child(icons::trash_2(12.0, t.destructive));

    row()
        .key(format!("wb:{doc_id}:link:tb:{}", link.id))
        .absolute(mid[0], mid[1])
        .screen_box(true)
        .offset(-82.0, -48.0)
        .items_center()
        .gap(2.0)
        .padding(3.0)
        .radius(8.0)
        .fill(t.bg_elevated)
        .border(1.0, t.border_default)
        .shadow(4.0, 14.0, t.fg_primary.alpha(0.16))
        .child(edit_btn)
        .child(el().size(1.0, 14.0).fill(t.border_subtle))
        .child(flip_btn)
        .child(el().size(1.0, 14.0).fill(t.border_subtle))
        .child(del_btn)
}
