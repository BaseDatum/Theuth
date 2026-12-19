//! Whiteboard CardNode — full card chrome, LOD rendering, selection outline,
//! 8 resize handles, 4 hover/link port dots, double-click inline editing,
//! AgentUpdating shimmer pulse, dimmed reason tag, and floating CardToolbar.
//!
//! Ported from `crates/desktop/ui/src/components/whiteboard/canvas/CardNode.tsx`.
//! Owned by lane `whiteboard-canvas`.

use std::collections::BTreeSet;

use rune::{
    Color, Cursor, Cx, Drag, El, Phase, PointerButton, Tx, WheelEvent, col, el, row, text,
};

use crate::app::State;
use crate::icons;
use crate::theme::{tok, weight};

use super::cards;
use super::geom::screen_to_world;
use super::input::{
    ActiveGesture, CARD_MIN_H, CARD_MIN_W, DragFrom, DragIntent, InlineEditTarget, MIN_ZOOM,
    QuickConnectMenu, ResizeHandle, build_overlay_shape, commit_card_resize, compute_snap_guides,
    create_link_if_valid, drag_intent, find_nearest_port, frame_colour_token, start_inline_edit,
    view_inline_editor, with_runtime,
};
use super::link_edge::port_world_pos;
use super::lod::LodLevel;
use super::model::{Card, CardKind, CardState, FrameColour, Port};
use super::{WhiteboardTool, ops};

const PORTS: [Port; 4] = [Port::North, Port::East, Port::South, Port::West];

/// Renders a single CardNode in world coordinates inside the transformed canvas layer.
///
/// Frozen cross-lane seam signature — do not alter.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str, card: &Card, lod: LodLevel) -> El {
    let t = tok(cx);
    let Some(ob) = s.whiteboard.open.get(doc_id) else {
        return el().key(format!("wb:{doc_id}:card:{}", card.id));
    };

    let is_selected = ob.selected_cards.contains(&card.id);
    let is_hovered = ob.hovered_card.as_deref() == Some(card.id.as_str());
    let single_card_selected = is_selected
        && ob.selected_cards.len() == 1
        && ob.selected_frames.is_empty()
        && ob.selected_links.is_empty();
    let suppress_chrome = super::whiteboard_view::board_chrome(doc_id).present_mode
        || ob.tool == WhiteboardTool::Hand;

    let (
        is_dragging_this,
        is_any_drag,
        live_drag_offset,
        editing_session,
        dimmed_reason,
        is_spotlight,
        link_active,
        link_origin_port,
    ) = with_runtime(doc_id, ob.viewport, |rt| {
        let link_drag = matches!(rt.active_gesture, ActiveGesture::LinkDrag { .. });
        let origin_port = match &rt.active_gesture {
            ActiveGesture::LinkDrag {
                from_card_id,
                from_port,
                ..
            } if from_card_id == &card.id => Some(*from_port),
            _ => rt.link_click_from.as_ref().and_then(|(cid, p)| {
                if cid == &card.id {
                    Some(*p)
                } else {
                    None
                }
            }),
        };
        (
            rt.dragging_cards.contains(&card.id),
            rt.is_dragging(),
            rt.live_drag_offset.clone(),
            rt.inline_edit.clone(),
            rt.dimmed_reasons.get(&card.id).cloned(),
            rt.spotlight_card.as_deref() == Some(card.id.as_str()),
            link_drag || rt.link_click_from.is_some() || ob.tool == WhiteboardTool::Link,
            origin_port,
        )
    });

    let editing_body = editing_session.as_ref().and_then(|ed| {
        if matches!(&ed.target, InlineEditTarget::CardBody { card_id } if card_id == &card.id) {
            Some(ed)
        } else {
            None
        }
    });
    let editing_title = editing_session.as_ref().and_then(|ed| {
        if matches!(&ed.target, InlineEditTarget::CardTitle { card_id } if card_id == &card.id) {
            Some(ed)
        } else {
            None
        }
    });
    let editing_dim = editing_session.as_ref().and_then(|ed| {
        if matches!(&ed.target, InlineEditTarget::DimCard { card_id } if card_id == &card.id) {
            Some(ed)
        } else {
            None
        }
    });

    let is_editing =
        card.state == CardState::Editing || editing_body.is_some() || editing_title.is_some();
    let is_agent_updating = card.state == CardState::AgentUpdating;
    let is_error = card.state == CardState::Error;
    let is_sticky = matches!(card.kind, CardKind::Sticky);

    // Surface fill & border derived strictly from theme tokens
    let (bg_fill, base_border, fg_color) = if is_sticky {
        (t.wb_sticky_bg, t.wb_sticky_border, t.wb_sticky_fg)
    } else if let Some(col_tok) = card.colour.filter(|&c| c != FrameColour::Neutral) {
        let accent = frame_colour_token(&t, col_tok);
        (
            t.bg_layer_1.mix(accent, 0.08),
            accent.alpha(0.45),
            t.fg_primary,
        )
    } else {
        (t.bg_layer_1, t.border_default, t.fg_primary)
    };

    let mut wrapper = el()
        .key(format!("wb:{doc_id}:card:{}", card.id))
        .absolute(card.x as f32, card.y as f32)
        .size(card.w as f32, card.h as f32)
        .hover_group_pointer();

    if is_dragging_this {
        wrapper = wrapper.live_offset(&live_drag_offset);
    }

    // Hover state sync for cross-card link highlighting
    let doc_hov = doc_id.to_string();
    let cid_hov = card.id.clone();
    wrapper = wrapper.on_hover_change(move |s: &mut State, hovered: bool, tx: &mut Tx| {
        if let Some(ob) = s.whiteboard.open.get_mut(&doc_hov) {
            if hovered {
                ob.hovered_card = Some(cid_hov.clone());
            } else if ob.hovered_card.as_deref() == Some(cid_hov.as_str()) {
                ob.hovered_card = None;
            }
            tx.local_only();
        }
    });

    // Card visual box
    let mut surface = col()
        .key(format!("wb:{doc_id}:card:{}:surface", card.id))
        .w_full()
        .h_full()
        .radius(if is_sticky { 8.0 } else { 12.0 })
        .clip_rounded(if is_sticky { 8.0 } else { 12.0 })
        .fill(bg_fill)
        .shadow(
            if is_selected { 6.0 } else { 2.0 },
            if is_selected { 18.0 } else { 8.0 },
            t.fg_primary.alpha(if is_selected { 0.16 } else { 0.08 }),
        );

    if is_error {
        surface = surface.border(1.5, t.destructive);
    } else if is_agent_updating {
        surface = surface
            .border(1.5, t.fg_accent.alpha(0.6))
            .border_dash(5.0, 4.0);
    } else {
        surface = surface
            .border(1.0, base_border)
            .hover_border(t.fg_accent.alpha(0.55));
    }

    if is_editing {
        surface = surface.outline(2.0, 2.0, t.fg_accent);
    } else if is_selected {
        surface = surface.outline(2.0, 1.0, t.fg_accent);
    } else if is_spotlight {
        surface = surface.outline(3.0, 3.0, t.fg_accent.alpha(0.6));
    } else if is_hovered && link_active {
        surface = surface.outline(1.5, 1.0, t.fg_accent.alpha(0.55));
    }

    if dimmed_reason.is_some() {
        surface = surface.opacity(0.42);
    }

    let editable_body = matches!(card.kind, CardKind::Sticky);
    let body_cursor = match ob.tool {
        WhiteboardTool::Hand => Cursor::Grab,
        WhiteboardTool::Link => Cursor::Crosshair,
        _ if is_selected => Cursor::Move,
        _ => Cursor::Grab,
    };
    let header_cursor = match ob.tool {
        WhiteboardTool::Hand => Cursor::Grab,
        WhiteboardTool::Link => Cursor::Crosshair,
        _ => Cursor::Move,
    };

    // Build interior content by LOD level
    match lod {
        LodLevel::Schematic => {
            let label = if !card.title.is_empty() {
                card.title.as_str()
            } else if !card.body.is_empty() {
                card.body.lines().next().unwrap_or(kind_label(&card.kind))
            } else {
                kind_label(&card.kind)
            };
            if !is_editing {
                let doc_drag = doc_id.to_string();
                let cid_drag = card.id.clone();
                surface = surface
                    .cursor(body_cursor)
                    .pointer_buttons([PointerButton::Primary, PointerButton::Middle])
                    .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
                        handle_card_drag(s, &doc_drag, &cid_drag, DragFrom::Body, d, tx);
                    });
            }
            surface = surface.center().padding(10.0).child(
                text(label)
                    .font(crate::theme::text_px(13.0, 17.0, weight::SEMIBOLD))
                    .color(fg_color)
                    .max_lines(2)
                    .truncate(),
            );
        }
        LodLevel::Compact | LodLevel::Full => {
            // Header bar (30px) — always rendered for non-sticky, or for sticky with title / editing title
            let show_header = !is_sticky || !card.title.is_empty() || editing_title.is_some();
            if show_header {
                let mut hdr = build_card_header(
                    doc_id,
                    card,
                    is_sticky,
                    is_error,
                    fg_color,
                    editing_title,
                    &t,
                );
                if !is_editing {
                    let doc_drag = doc_id.to_string();
                    let cid_drag = card.id.clone();
                    hdr = hdr
                        .cursor(header_cursor)
                        .pointer_buttons([PointerButton::Primary, PointerButton::Middle])
                        .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
                            handle_card_drag(s, &doc_drag, &cid_drag, DragFrom::Header, d, tx);
                        });
                }
                surface = surface.child(hdr);
            }

            // Body area — one wheel layer at a time: only entered cards consume wheel events;
            // un-entered card bodies pan when unselected and move when selected (`input.ts`).
            let mut body_wrap = col()
                .key(format!("wb:{doc_id}:card:{}:body", card.id))
                .grow(1.0)
                .min_h(0.0)
                .w_full()
                .clip_soft(0.0);

            if is_editing {
                body_wrap = body_wrap.on_wheel(|_s: &mut State, _ev: WheelEvent, _tx: &mut Tx| true);
            } else {
                let doc_drag = doc_id.to_string();
                let cid_drag = card.id.clone();
                let doc_dbl = doc_id.to_string();
                let cid_dbl = card.id.clone();
                let card_body_init = card.body.clone();
                let card_title_init = card.title.clone();
                body_wrap = body_wrap
                    .cursor(body_cursor)
                    .pointer_buttons([PointerButton::Primary, PointerButton::Middle])
                    .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
                        handle_card_drag(s, &doc_drag, &cid_drag, DragFrom::Body, d, tx);
                    })
                    .on_double_press(move |s: &mut State, tx: &mut Tx| {
                        if editable_body {
                            start_inline_edit(
                                s,
                                &doc_dbl,
                                InlineEditTarget::CardBody {
                                    card_id: cid_dbl.clone(),
                                },
                                card_body_init.clone(),
                                true,
                                tx,
                            );
                        } else if let Some(ob) = s.whiteboard.open.get_mut(&doc_dbl)
                            && let Some(c) = ob.board.cards.get_mut(&cid_dbl)
                        {
                            c.state = CardState::Editing;
                        } else {
                            start_inline_edit(
                                s,
                                &doc_dbl,
                                InlineEditTarget::CardTitle {
                                    card_id: cid_dbl.clone(),
                                },
                                card_title_init.clone(),
                                false,
                                tx,
                            );
                        }
                    });
            }

            if let Some(session) = editing_body {
                body_wrap = body_wrap.padding(10.0).child(view_inline_editor(
                    doc_id,
                    session,
                    "Write a note… (⌘↵ to save)",
                    crate::theme::text_px(13.0, 19.0, weight::NORMAL),
                    fg_color,
                    fg_color.alpha(0.45),
                    t.fg_accent,
                    t.fg_accent.alpha(0.22),
                ));
            } else {
                body_wrap = body_wrap.child(cards::view_card_body(s, cx, doc_id, card, lod));
            }
            surface = surface.child(body_wrap);
        }
    }

    wrapper = wrapper.child(surface);

    // 4 Port Dots (North / East / South / West) — ONLY in Link mode (always visible)
    // or on a hovered selected card edge (never on unselected hover, never in Hand/Present).
    if !is_editing && !suppress_chrome && lod != LodLevel::Schematic && (link_active || is_selected)
    {
        let always_show_ports = link_active;
        for port in PORTS {
            wrapper = wrapper.child(build_port_dot(
                doc_id,
                card,
                port,
                always_show_ports,
                link_origin_port == Some(port),
                &t,
            ));
        }
    }

    // 8 Resize Handles when selected (and not inline-editing / Hand / Present)
    if is_selected && !is_editing && !is_any_drag && !suppress_chrome {
        for handle in ResizeHandle::ALL {
            wrapper = wrapper.child(build_resize_handle(doc_id, card, handle, &t));
        }
    }

    // Floating CardToolbar when sole selected card (selection-driven only; never in Hand/Present)
    if single_card_selected && !is_any_drag && editing_body.is_none() && !suppress_chrome {
        wrapper = wrapper.child(build_card_toolbar(
            doc_id,
            card,
            dimmed_reason.is_some(),
            editing_dim,
            &t,
        ));
    }

    // Dimmed reason pill below card
    if let Some(reason) = dimmed_reason {
        let label = if reason.is_empty() {
            "Dimmed".to_string()
        } else {
            format!("Dimmed · {reason}")
        };
        let doc_undim = doc_id.to_string();
        let cid_undim = card.id.clone();
        wrapper = wrapper.child(
            row()
                .key(format!("wb:{doc_id}:card:{}:dimpill", card.id))
                .absolute(0.0, card.h as f32)
                .screen_box(true)
                .offset(0.0, 6.0)
                .items_center()
                .gap(4.0)
                .px(8.0)
                .py(2.5)
                .radius(999.0)
                .fill(t.bg_elevated)
                .border(1.0, t.border_default)
                .hover_border(t.fg_accent)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    ops::dim_cards(s, &doc_undim, std::slice::from_ref(&cid_undim), false, tx);
                    let vp = s
                        .whiteboard
                        .open
                        .get(&doc_undim)
                        .map(|ob| ob.viewport)
                        .unwrap_or_default();
                    with_runtime(&doc_undim, vp, |rt| {
                        rt.dimmed_reasons.remove(&cid_undim);
                    });
                })
                .child(icons::eye_off(11.0, t.fg_tertiary))
                .child(
                    text(label)
                        .font(crate::theme::text_px(10.5, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary)
                        .nowrap(),
                ),
        );
    }

    wrapper
}

fn kind_label(kind: &CardKind) -> &'static str {
    cards::bodies::kind_name(kind)
}

#[allow(clippy::too_many_arguments)]
fn build_card_header(
    doc_id: &str,
    card: &Card,
    is_sticky: bool,
    is_error: bool,
    fg_color: Color,
    editing_title: Option<&super::input::InlineEditSession>,
    t: &crate::theme::Tok,
) -> El {
    let mut header = row()
        .key(format!("wb:{doc_id}:card:{}:hdr", card.id))
        .w_full()
        .h(30.0)
        .px(10.0)
        .items_center()
        .justify_between()
        .gap(6.0)
        .border_sides(
            [0.0, 0.0, 1.0, 0.0],
            if is_sticky {
                t.wb_sticky_border.alpha(0.6)
            } else {
                t.border_subtle
            },
        );

    let title_area = if let Some(session) = editing_title {
        el().grow(1.0).min_w(0.0).child(view_inline_editor(
            doc_id,
            session,
            "Title…",
            crate::theme::text_px(12.0, 16.0, weight::SEMIBOLD),
            fg_color,
            fg_color.alpha(0.45),
            t.fg_accent,
            t.fg_accent.alpha(0.22),
        ))
    } else {
        let doc_t = doc_id.to_string();
        let cid_t = card.id.clone();
        let title_init = card.title.clone();
        let display = if card.title.is_empty() {
            kind_label(&card.kind)
        } else {
            card.title.as_str()
        };
        el()
            .grow(1.0)
            .min_w(0.0)
            .on_double_press(move |s: &mut State, tx: &mut Tx| {
                start_inline_edit(
                    s,
                    &doc_t,
                    InlineEditTarget::CardTitle {
                        card_id: cid_t.clone(),
                    },
                    title_init.clone(),
                    false,
                    tx,
                );
            })
            .child(
                text(display)
                    .font(crate::theme::text_px(12.0, 16.0, weight::SEMIBOLD))
                    .color(if card.title.is_empty() {
                        fg_color.alpha(0.55)
                    } else {
                        fg_color
                    })
                    .nowrap()
                    .truncate(),
            )
    };

    header = header.child(title_area);

    if is_error {
        header = header.child(
            el()
                .px(6.0)
                .py(1.5)
                .radius(999.0)
                .fill(t.destructive.alpha(0.14))
                .child(
                    text("Error")
                        .font(crate::theme::text_px(10.0, 13.0, weight::MEDIUM))
                        .color(t.destructive)
                        .nowrap(),
                ),
        );
    } else if !is_sticky {
        header = header.child(
            text(kind_label(&card.kind))
                .font(crate::theme::text_px(10.0, 13.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .nowrap(),
        );
    }

    header
}

fn handle_card_drag(
    s: &mut State,
    doc_id: &str,
    card_id: &str,
    from: DragFrom,
    d: &mut Drag,
    tx: &mut Tx,
) {
    let (tool, selected) = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|ob| (ob.tool, ob.selected_cards.contains(card_id)))
        .unwrap_or((WhiteboardTool::Select, false));
    let space_held = with_runtime(doc_id, Default::default(), |rt| rt.space_held);
    let btn: u8 = if tx.button() == PointerButton::Middle { 1 } else { 0 };

    // If Link tool is active (and not panning via Space/Middle), dragging connects cards
    if tool == WhiteboardTool::Link && !space_held && btn != 1 {
        handle_link_drag_from_port(s, doc_id, card_id, Port::East, d, tx);
        return;
    }

    // For Move/Up, continue whichever gesture Phase::Down initiated (Pan vs CardDrag)
    if d.phase != Phase::Down {
        let is_pan = with_runtime(doc_id, Default::default(), |rt| {
            matches!(rt.active_gesture, ActiveGesture::Pan { .. })
        });
        if is_pan {
            handle_pan_from_card(s, doc_id, Some(card_id), tool, space_held, btn, d, tx);
            return;
        }
    }

    match d.phase {
        Phase::Down => {
            let intent = drag_intent(from, tool, space_held, btn, tx.mods().shift, selected);
            if intent == DragIntent::Pan {
                handle_pan_from_card(s, doc_id, Some(card_id), tool, space_held, btn, d, tx);
                return;
            }

            let Some((vp, card_ids, frame_ids, orig_bounds)) =
                s.whiteboard.open.get_mut(doc_id).map(|ob| {
                    let shift = tx.mods().shift;
                    if shift {
                        if ob.selected_cards.contains(card_id) {
                            ob.selected_cards.remove(card_id);
                        } else {
                            ob.selected_cards.insert(card_id.to_string());
                        }
                    } else if !ob.selected_cards.contains(card_id) {
                        ob.selected_cards.clear();
                        ob.selected_frames.clear();
                        ob.selected_links.clear();
                        ob.selected_cards.insert(card_id.to_string());
                    }

                    let card_ids: Vec<String> = ob.selected_cards.iter().cloned().collect();
                    let frame_ids: Vec<String> = ob.selected_frames.iter().cloned().collect();

                    let mut min_x = f64::INFINITY;
                    let mut min_y = f64::INFINITY;
                    let mut max_x = f64::NEG_INFINITY;
                    let mut max_y = f64::NEG_INFINITY;
                    for cid in &card_ids {
                        if let Some(c) = ob.board.cards.get(cid) {
                            min_x = min_x.min(c.x);
                            min_y = min_y.min(c.y);
                            max_x = max_x.max(c.x + c.w);
                            max_y = max_y.max(c.y + c.h);
                        }
                    }
                    if !min_x.is_finite() {
                        min_x = 0.0;
                        min_y = 0.0;
                        max_x = 0.0;
                        max_y = 0.0;
                    }
                    (ob.viewport, card_ids, frame_ids, [min_x, min_y, max_x, max_y])
                })
            else {
                return;
            };

            with_runtime(doc_id, vp, |rt| {
                rt.quick_connect = None;
                rt.spotlight_card = None;
                rt.selected_ink.clear();
                rt.dragging_cards = card_ids.iter().cloned().collect();
                rt.dragging_frames = frame_ids.iter().cloned().collect();
                rt.live_drag_offset.set([0.0, 0.0]);
                rt.snap_guides.clear();
                rt.active_gesture = ActiveGesture::CardDrag {
                    card_ids,
                    frame_ids,
                    start_world: (0.0, 0.0),
                    orig_bounds,
                    last_delta: (0.0, 0.0),
                    moved: false,
                };
            });
        }
        Phase::Move => {
            let Some(ob) = s.whiteboard.open.get(doc_id) else {
                return;
            };
            let board = &ob.board;
            let bypass_snap = tx.mods().alt;
            with_runtime(doc_id, ob.viewport, |rt| {
                let zoom = rt.live_vp.zoom.max(MIN_ZOOM);
                let raw_dx = d.dx as f64 / zoom;
                let raw_dy = d.dy as f64 / zoom;
                let (snapped, guides) = if let ActiveGesture::CardDrag {
                    orig_bounds,
                    last_delta,
                    moved,
                    ..
                } = &mut rt.active_gesture
                {
                    if d.dx.hypot(d.dy) > 2.5 {
                        *moved = true;
                    }
                    let (snapped, guides) = compute_snap_guides(
                        board,
                        &rt.dragging_cards,
                        *orig_bounds,
                        raw_dx,
                        raw_dy,
                        zoom,
                        bypass_snap,
                    );
                    *last_delta = snapped;
                    (snapped, guides)
                } else {
                    ((raw_dx, raw_dy), Vec::new())
                };
                rt.snap_guides = guides;
                rt.live_drag_offset.set([snapped.0 as f32, snapped.1 as f32]);
                let shape = build_overlay_shape(rt, board);
                rt.live_overlay.set(shape);
            });
            tx.live_only();
        }
        Phase::Up => {
            let vp = s
                .whiteboard
                .open
                .get(doc_id)
                .map(|ob| ob.viewport)
                .unwrap_or_default();
            let finish = with_runtime(doc_id, vp, |rt| {
                let g = std::mem::take(&mut rt.active_gesture);
                rt.clear_live_overlays();
                g
            });
            if !d.cancelled() {
                if let ActiveGesture::CardDrag {
                    card_ids,
                    frame_ids,
                    last_delta,
                    moved,
                    ..
                } = finish
                {
                    if moved && (last_delta.0.abs() > 1e-4 || last_delta.1.abs() > 1e-4) {
                        let card_set: BTreeSet<String> = card_ids.into_iter().collect();
                        let frame_set: BTreeSet<String> = frame_ids.into_iter().collect();
                        ops::move_items(s, doc_id, &card_set, &frame_set, last_delta.0, last_delta.1, tx);
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_pan_from_card(
    s: &mut State,
    doc_id: &str,
    clicked_card_id: Option<&str>,
    tool: WhiteboardTool,
    space_held: bool,
    btn: u8,
    d: &mut Drag,
    tx: &mut Tx,
) {
    let vp = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|ob| ob.viewport)
        .unwrap_or_default();
    match d.phase {
        Phase::Down => {
            with_runtime(doc_id, vp, |rt| {
                rt.active_gesture = ActiveGesture::Pan {
                    start_vp: rt.live_vp,
                    start_screen: (0.0, 0.0),
                };
            });
            tx.live_only();
        }
        Phase::Move => {
            with_runtime(doc_id, vp, |rt| {
                if let ActiveGesture::Pan { start_vp, .. } = rt.active_gesture {
                    let next = super::model::Viewport {
                        x: start_vp.x + d.dx as f64,
                        y: start_vp.y + d.dy as f64,
                        zoom: start_vp.zoom,
                    };
                    rt.apply_live_viewport(next);
                }
            });
            tx.live_only();
        }
        Phase::Up => {
            let final_vp = with_runtime(doc_id, vp, |rt| {
                rt.active_gesture = ActiveGesture::None;
                rt.committed_vp = rt.live_vp;
                rt.live_vp
            });
            let moved = d.dx.hypot(d.dy) > 3.0;
            if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
                ob.viewport = final_vp;
                // A tap/click below drag threshold on an unselected card's body selects the card
                if !moved
                    && !d.cancelled()
                    && btn == 0
                    && !space_held
                    && tool != WhiteboardTool::Hand
                    && let Some(cid) = clicked_card_id
                {
                    if tx.mods().shift {
                        if ob.selected_cards.contains(cid) {
                            ob.selected_cards.remove(cid);
                        } else {
                            ob.selected_cards.insert(cid.to_string());
                        }
                    } else {
                        ob.selected_cards.clear();
                        ob.selected_frames.clear();
                        ob.selected_links.clear();
                        ob.selected_cards.insert(cid.to_string());
                    }
                }
            }
        }
    }
}

fn build_port_dot(
    doc_id: &str,
    card: &Card,
    port: Port,
    always_visible: bool,
    is_origin: bool,
    t: &crate::theme::Tok,
) -> El {
    let w = card.w as f32;
    let h = card.h as f32;
    let (px, py, suffix) = match port {
        Port::North => (w * 0.5, 0.0, "n"),
        Port::East => (w, h * 0.5, "e"),
        Port::South => (w * 0.5, h, "s"),
        Port::West => (0.0, h * 0.5, "w"),
    };

    let doc_p = doc_id.to_string();
    let cid_p = card.id.clone();

    let mut dot = el()
        .key(format!("wb:{doc_id}:card:{}:port:{suffix}", card.id))
        .absolute(px, py)
        .screen_box(true)
        .size(13.0, 13.0)
        .offset(-6.5, -6.5)
        .radius(6.5)
        .fill(if is_origin {
            t.fg_accent
        } else {
            t.bg_elevated
        })
        .border(1.75, t.fg_accent)
        .hover_fill(t.fg_accent)
        .cursor(Cursor::Crosshair)
        .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
            handle_link_drag_from_port(s, &doc_p, &cid_p, port, d, tx);
        });

    if !always_visible && !is_origin {
        dot = dot.group_opacity(0.0, 1.0);
    }
    dot
}

fn handle_link_drag_from_port(
    s: &mut State,
    doc_id: &str,
    card_id: &str,
    port: Port,
    d: &mut Drag,
    tx: &mut Tx,
) {
    let Some(vp) = s.whiteboard.open.get(doc_id).map(|ob| ob.viewport) else {
        return;
    };

    match d.phase {
        Phase::Down => {
            let start_world = s
                .whiteboard
                .open
                .get(doc_id)
                .and_then(|ob| ob.board.cards.get(card_id))
                .map(|c| port_world_pos(c, port))
                .unwrap_or((0.0, 0.0));
            with_runtime(doc_id, vp, |rt| {
                rt.quick_connect = None;
                rt.active_gesture = ActiveGesture::LinkDrag {
                    from_card_id: card_id.to_string(),
                    from_port: port,
                    current_world: start_world,
                    hover_target: None,
                };
            });
            tx.live_only();
        }
        Phase::Move => {
            let Some(ob) = s.whiteboard.open.get(doc_id) else {
                return;
            };
            let board = &ob.board;
            let [win_x, win_y] = d.window_point();
            with_runtime(doc_id, ob.viewport, |rt| {
                let sx = (win_x - rt.canvas_origin[0]) as f64;
                let sy = (win_y - rt.canvas_origin[1]) as f64;
                let world_xy = screen_to_world(rt.live_vp, sx, sy);
                let snapped = find_nearest_port(board, rt.live_vp, world_xy, card_id, 28.0);
                if let ActiveGesture::LinkDrag {
                    current_world,
                    hover_target,
                    ..
                } = &mut rt.active_gesture
                {
                    *current_world = world_xy;
                    *hover_target = snapped;
                }
                let shape = build_overlay_shape(rt, board);
                rt.live_overlay.set(shape);
            });
            tx.live_only();
        }
        Phase::Up => {
            let [win_x, win_y] = d.window_point();
            let (finish, screen_xy, prev_click_from) = with_runtime(doc_id, vp, |rt| {
                let g = std::mem::take(&mut rt.active_gesture);
                let sx = win_x - rt.canvas_origin[0];
                let sy = win_y - rt.canvas_origin[1];
                let prev = rt.link_click_from.clone();
                rt.clear_live_overlays();
                (g, (sx, sy), prev)
            });

            if d.cancelled() {
                return;
            }

            if let ActiveGesture::LinkDrag {
                from_card_id,
                from_port,
                current_world,
                hover_target,
            } = finish
            {
                let dragged = d.dx.hypot(d.dy) > 12.0;
                if let Some((to_id, to_port)) = hover_target {
                    with_runtime(doc_id, vp, |rt| rt.link_click_from = None);
                    create_link_if_valid(s, doc_id, &from_card_id, from_port, &to_id, to_port, tx);
                } else if dragged {
                    // Dropped on empty canvas -> open Quick-Connect menu ("New sticky linked here")
                    with_runtime(doc_id, vp, |rt| {
                        rt.link_click_from = None;
                        rt.quick_connect = Some(QuickConnectMenu {
                            from_card_id,
                            from_port,
                            world_xy: current_world,
                            screen_xy,
                        });
                    });
                } else {
                    // Click-to-link: click port A then click port B
                    if let Some((orig_id, orig_port)) = prev_click_from {
                        with_runtime(doc_id, vp, |rt| rt.link_click_from = None);
                        if orig_id != from_card_id {
                            create_link_if_valid(
                                s,
                                doc_id,
                                &orig_id,
                                orig_port,
                                &from_card_id,
                                from_port,
                                tx,
                            );
                        }
                    } else {
                        with_runtime(doc_id, vp, |rt| {
                            rt.link_click_from = Some((from_card_id, from_port));
                        });
                    }
                }
            }
        }
    }
}

fn build_resize_handle(
    doc_id: &str,
    card: &Card,
    handle: ResizeHandle,
    t: &crate::theme::Tok,
) -> El {
    let w = card.w as f32;
    let h = card.h as f32;
    let (ax, ay) = match handle {
        ResizeHandle::NW => (0.0, 0.0),
        ResizeHandle::N => (w * 0.5, 0.0),
        ResizeHandle::NE => (w, 0.0),
        ResizeHandle::E => (w, h * 0.5),
        ResizeHandle::SE => (w, h),
        ResizeHandle::S => (w * 0.5, h),
        ResizeHandle::SW => (0.0, h),
        ResizeHandle::W => (0.0, h * 0.5),
    };

    let doc_r = doc_id.to_string();
    let cid_r = card.id.clone();

    el()
        .key(format!(
            "wb:{doc_id}:card:{}:rh:{}",
            card.id,
            handle.key_suffix()
        ))
        .absolute(ax, ay)
        .screen_box(true)
        .size(11.0, 11.0)
        .offset(-5.5, -5.5)
        .radius(3.0)
        .fill(t.bg_elevated)
        .border(1.5, t.fg_accent)
        .hover_fill(t.fg_accent)
        .cursor(handle.cursor())
        .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
            handle_card_resize_drag(s, &doc_r, &cid_r, handle, d, tx);
        })
}

fn handle_card_resize_drag(
    s: &mut State,
    doc_id: &str,
    card_id: &str,
    handle: ResizeHandle,
    d: &mut Drag,
    tx: &mut Tx,
) {
    match d.phase {
        Phase::Down => {
            let Some((vp, orig)) = s.whiteboard.open.get(doc_id).and_then(|ob| {
                let c = ob.board.cards.get(card_id)?;
                Some((ob.viewport, [c.x, c.y, c.w, c.h]))
            }) else {
                return;
            };
            with_runtime(doc_id, vp, |rt| {
                rt.active_gesture = ActiveGesture::CardResize {
                    card_id: card_id.to_string(),
                    handle,
                    start_world: (0.0, 0.0),
                    orig,
                    current: orig,
                };
            });
            tx.live_only();
        }
        Phase::Move => {
            let Some(ob) = s.whiteboard.open.get(doc_id) else {
                return;
            };
            let board = &ob.board;
            with_runtime(doc_id, ob.viewport, |rt| {
                let zoom = rt.live_vp.zoom.max(MIN_ZOOM);
                let dx = d.dx as f64 / zoom;
                let dy = d.dy as f64 / zoom;
                if let ActiveGesture::CardResize {
                    handle: h,
                    orig,
                    current,
                    ..
                } = &mut rt.active_gesture
                {
                    *current = h.apply(*orig, dx, dy, CARD_MIN_W, CARD_MIN_H);
                }
                let shape = build_overlay_shape(rt, board);
                rt.live_overlay.set(shape);
            });
            tx.live_only();
        }
        Phase::Up => {
            let vp = s
                .whiteboard
                .open
                .get(doc_id)
                .map(|ob| ob.viewport)
                .unwrap_or_default();
            let finish = with_runtime(doc_id, vp, |rt| {
                let g = std::mem::take(&mut rt.active_gesture);
                rt.clear_live_overlays();
                g
            });
            if !d.cancelled() {
                if let ActiveGesture::CardResize {
                    card_id: cid,
                    current,
                    ..
                } = finish
                {
                    commit_card_resize(s, doc_id, &cid, current, tx);
                }
            }
        }
    }
}

fn build_card_toolbar(
    doc_id: &str,
    card: &Card,
    is_dimmed: bool,
    editing_dim: Option<&super::input::InlineEditSession>,
    t: &crate::theme::Tok,
) -> El {
    // If dimming reason editor is open, show inline dim prompt right in the toolbar
    if let Some(session) = editing_dim {
        let doc_ok = doc_id.to_string();
        return row()
            .key(format!("wb:{doc_id}:card:{}:tb", card.id))
            .absolute(0.0, 0.0)
            .screen_box(true)
            .offset(0.0, -44.0)
            .items_center()
            .gap(6.0)
            .px(8.0)
            .py(4.0)
            .radius(8.0)
            .fill(t.bg_elevated)
            .border(1.5, t.fg_accent)
            .shadow(4.0, 14.0, t.fg_primary.alpha(0.16))
            .child(icons::eye_off(12.0, t.fg_secondary))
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
                    .px(7.0)
                    .py(3.0)
                    .radius(5.0)
                    .fill(t.fg_accent)
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        super::input::commit_inline_edit(s, &doc_ok, tx);
                    })
                    .child(
                        text("Dim").font(crate::theme::text_px(11.0, 14.0, weight::SEMIBOLD))
                            .color(t.fg_inverse)
                            .nowrap(),
                    ),
            );
    }

    let doc_open = doc_id.to_string();
    let cid_open = card.id.clone();

    let doc_edit = doc_id.to_string();
    let cid_edit = card.id.clone();
    let body_init = card.body.clone();
    let title_init = card.title.clone();
    let editable_body = matches!(card.kind, CardKind::Sticky);

    let doc_dim = doc_id.to_string();
    let cid_dim = card.id.clone();

    let doc_del = doc_id.to_string();
    let cid_del = card.id.clone();

    let open_btn = toolbar_btn(
        format!("wb:{doc_id}:card:{}:tb:open", card.id),
        icons::maximize_2(12.0, t.fg_secondary),
        "Open",
        t,
    )
    .on_press(move |s: &mut State| {
        if let Some(ob) = s.whiteboard.open.get_mut(&doc_open) {
            ob.inspector_card = Some(cid_open.clone());
        }
    });

    let edit_btn = toolbar_btn(
        format!("wb:{doc_id}:card:{}:tb:edit", card.id),
        icons::pencil(12.0, t.fg_secondary),
        "Edit",
        t,
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        if editable_body {
            start_inline_edit(
                s,
                &doc_edit,
                InlineEditTarget::CardBody {
                    card_id: cid_edit.clone(),
                },
                body_init.clone(),
                true,
                tx,
            );
        } else {
            start_inline_edit(
                s,
                &doc_edit,
                InlineEditTarget::CardTitle {
                    card_id: cid_edit.clone(),
                },
                title_init.clone(),
                false,
                tx,
            );
        }
    });

    let mut bar = row()
        .key(format!("wb:{doc_id}:card:{}:tb", card.id))
        .absolute(0.0, 0.0)
        .screen_box(true)
        .offset(0.0, -44.0)
        .items_center()
        .gap(2.0)
        .padding(3.0)
        .radius(8.0)
        .fill(t.bg_elevated)
        .border(1.0, t.border_default)
        .shadow(4.0, 14.0, t.fg_primary.alpha(0.16))
        .child(open_btn)
        .child(edit_btn);

    // "Open in pane" button for navigable card kinds
    match &card.kind {
        CardKind::View { path, .. } if !path.is_empty() => {
            let nav_path = path.clone();
            bar = bar.child(
                toolbar_btn(
                    format!("wb:{doc_id}:card:{}:tb:pane", card.id),
                    icons::external_link(12.0, t.fg_secondary),
                    "Open in pane",
                    t,
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    crate::app::navigate_view(s, nav_path.clone(), tx);
                }),
            );
        }
        CardKind::Page { doc_id: page_doc } | CardKind::Note { doc_id: page_doc }
            if !page_doc.is_empty() =>
        {
            let nav_path = format!("/notes/{page_doc}");
            bar = bar.child(
                toolbar_btn(
                    format!("wb:{doc_id}:card:{}:tb:page", card.id),
                    icons::external_link(12.0, t.fg_secondary),
                    "Open page",
                    t,
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    crate::app::navigate_view(s, nav_path.clone(), tx);
                }),
            );
        }
        CardKind::Task { task_id } if !task_id.is_empty() => {
            let nav_path = format!("/tasks/{task_id}");
            bar = bar.child(
                toolbar_btn(
                    format!("wb:{doc_id}:card:{}:tb:task", card.id),
                    icons::external_link(12.0, t.fg_secondary),
                    "Open task",
                    t,
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    crate::app::navigate_view(s, nav_path.clone(), tx);
                }),
            );
        }
        CardKind::Session { session_id } if !session_id.is_empty() => {
            let nav_path = format!("/sessions/{session_id}");
            bar = bar.child(
                toolbar_btn(
                    format!("wb:{doc_id}:card:{}:tb:session", card.id),
                    icons::external_link(12.0, t.fg_secondary),
                    "Open session",
                    t,
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    crate::app::navigate_view(s, nav_path.clone(), tx);
                }),
            );
        }
        CardKind::Deck { doc_id: deck_doc, .. } if !deck_doc.is_empty() => {
            let nav_path = format!("/decks/{deck_doc}");
            bar = bar.child(
                toolbar_btn(
                    format!("wb:{doc_id}:card:{}:tb:deck", card.id),
                    icons::external_link(12.0, t.fg_secondary),
                    "Open deck",
                    t,
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    crate::app::navigate_view(s, nav_path.clone(), tx);
                }),
            );
        }
        _ => {}
    }

    let dim_btn = toolbar_btn(
        format!("wb:{doc_id}:card:{}:tb:dim", card.id),
        if is_dimmed {
            icons::eye(12.0, t.fg_accent)
        } else {
            icons::eye_off(12.0, t.fg_secondary)
        },
        if is_dimmed { "Undim" } else { "Dim" },
        t,
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        if is_dimmed {
            ops::dim_cards(s, &doc_dim, std::slice::from_ref(&cid_dim), false, tx);
            let vp = s
                .whiteboard
                .open
                .get(&doc_dim)
                .map(|ob| ob.viewport)
                .unwrap_or_default();
            with_runtime(&doc_dim, vp, |rt| {
                rt.dimmed_reasons.remove(&cid_dim);
            });
        } else {
            start_inline_edit(
                s,
                &doc_dim,
                InlineEditTarget::DimCard {
                    card_id: cid_dim.clone(),
                },
                String::new(),
                false,
                tx,
            );
        }
    });

    let del_btn = row()
        .key(format!("wb:{doc_id}:card:{}:tb:del", card.id))
        .items_center()
        .px(6.0)
        .py(4.0)
        .radius(6.0)
        .hover_fill(t.destructive.alpha(0.12))
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if let Some(ob) = s.whiteboard.open.get_mut(&doc_del) {
                ob.selected_cards = BTreeSet::from([cid_del.clone()]);
                ob.selected_frames.clear();
                ob.selected_links.clear();
            }
            ops::delete_selection(s, &doc_del, tx);
        })
        .child(icons::trash_2(12.0, t.destructive));

    bar.child(el().size(1.0, 14.0).fill(t.border_subtle))
        .child(dim_btn)
        .child(el().size(1.0, 14.0).fill(t.border_subtle))
        .child(del_btn)
}

fn toolbar_btn(key: String, icon: El, label: &str, t: &crate::theme::Tok) -> El {
    row()
        .key(key)
        .items_center()
        .gap(4.0)
        .px(7.0)
        .py(4.0)
        .radius(6.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .child(icon)
        .child(
            text(label).font(crate::theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_primary)
                .nowrap(),
        )
}
