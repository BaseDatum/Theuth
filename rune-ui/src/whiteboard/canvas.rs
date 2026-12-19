//! Whiteboard infinite dot-grid canvas, smooth zoom/pan, viewport culling,
//! 6-layer z-order composition, and tool gesture router.
//!
//! Ported from `crates/desktop/ui/src/components/whiteboard/canvas/Canvas.tsx`.
//! Owned by lane `whiteboard-canvas`.

use std::collections::BTreeSet;

use rune::{
    Cursor, Cx, Drag, El, GesturePhase, MagnifyEvent, Phase, PointerButton, PointerEvent, Shape,
    Tx, WheelEvent, el,
};
use rune_kit::zoom_pan::{magnify_zoom_factor, wheel_zoom_factor};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::theme::tok;

use super::fit;
use super::geom::screen_to_world;
use super::input::{
    ActiveGesture, DragFrom, DragIntent, ERASER_PX, FRAME_MIN_H, FRAME_MIN_W, InlineEditTarget,
    MIN_ZOOM, PointerKind, PointerRoute, RouteState, StrokeSamples, build_dot_grid_shape,
    build_hover_dot_shape, build_overlay_shape, build_wet_ink_shape, clear_all_selection,
    commit_inline_edit, drag_intent, next_id, route_pointer, set_active_doc, start_inline_edit,
    visible_world_rect, with_runtime, zoom_about_point,
};
use super::lasso::{
    card_inside_frame, lasso_select, marquee_select, normalize_world_rect, point_touches_stroke,
    rect_intersects,
};
use super::model::{
    Card, CardKind, CardState, Frame, FrameColour, InkStroke, InkTool, Viewport,
};
use super::{
    WhiteboardTool, card_node, frame_node, ink_layer, ink_pack, input, link_edge, lod, ops,
    overlays,
};

/// Main interactive whiteboard canvas view.
///
/// Exact 6-layer z-order:
/// 1. Infinite dot-grid (`LiveShape`)
/// 2. Culled `FrameNode`s
/// 3. `LinkEdge` Bezier curves + arrowheads + labels
/// 4. Culled `CardNode`s
/// 5. `ink_layer::view`
/// 6. `overlays::view` (live marquee/lasso/snap/link/wet-ink, peer cursors, SelectionBar, etc.)
///
/// Frozen cross-lane seam signature — do not alter.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str, _host: &ViewHost) -> El {
    let t = tok(cx);
    let Some(ob) = s.whiteboard.open.get(doc_id) else {
        return el()
            .key(format!("wb:{doc_id}:canvas:empty"))
            .w_full()
            .h_full()
            .fill(t.bg_page);
    };

    set_active_doc(doc_id);

    // Sync theme palette & committed viewport into the per-board CanvasRuntime.
    let (live_pan, live_zoom, live_grid, view_size, space_held, is_panning, dragging_cards) =
        with_runtime(doc_id, ob.viewport, |rt| {
            rt.sync_theme(&t);
            rt.sync_from_committed_viewport(ob.viewport);
            (
                rt.live_pan.clone(),
                rt.live_zoom.clone(),
                rt.live_grid.clone(),
                rt.view_size,
                rt.space_held,
                matches!(rt.active_gesture, ActiveGesture::Pan { .. }),
                rt.dragging_cards.clone(),
            )
        });

    let vis_rect = visible_world_rect(ob.viewport, view_size);
    let current_lod = lod::lod_for_zoom(ob.viewport.zoom);

    // Sort & cull frames (always retain selected frames so handles/toolbar never disappear)
    let mut visible_frames: Vec<&Frame> = ob
        .board
        .frames
        .values()
        .filter(|f| {
            ob.selected_frames.contains(&f.id)
                || rect_intersects(vis_rect, [f.x, f.y, f.w, f.h])
        })
        .collect();
    visible_frames.sort_by(|a, b| a.z.cmp(&b.z).then_with(|| a.id.cmp(&b.id)));

    // Sort & cull cards (always retain selected, dragging, or editing cards)
    let mut visible_cards: Vec<&Card> = ob
        .board
        .cards
        .values()
        .filter(|c| {
            ob.selected_cards.contains(&c.id)
                || dragging_cards.contains(&c.id)
                || c.state == CardState::Editing
                || rect_intersects(vis_rect, [c.x, c.y, c.w, c.h])
        })
        .collect();
    visible_cards.sort_by(|a, b| a.z.cmp(&b.z).then_with(|| a.id.cmp(&b.id)));

    // World container driven by Live<[f32; 2]> + Live<f32> for 60-120fps pan/zoom without rebuilds
    let mut world = el()
        .key(format!("wb:{doc_id}:world"))
        .absolute(0.0, 0.0)
        .origin(0.0, 0.0)
        .live_offset(&live_pan)
        .live_scale(&live_zoom);

    // Layer 2: Frames
    let mut frames_layer = el()
        .key(format!("wb:{doc_id}:layer:frames"))
        .absolute(0.0, 0.0);
    for frame in visible_frames {
        frames_layer = frames_layer.child(frame_node::view(s, cx, doc_id, frame));
    }
    world = world.child(frames_layer);

    // Layer 3: Link edges (Bezier curves, arrowheads, midpoint labels, link toolbar)
    world = world.child(link_edge::view_links(s, cx, doc_id));

    // Layer 4: Cards
    let mut cards_layer = el()
        .key(format!("wb:{doc_id}:layer:cards"))
        .absolute(0.0, 0.0);
    for card in visible_cards {
        cards_layer = cards_layer.child(card_node::view(s, cx, doc_id, card, current_lod));
    }
    world = world.child(cards_layer);

    // Layer 5: Persistent ink layer
    let ink_el = el()
        .key(format!("wb:{doc_id}:layer:ink"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .child(ink_layer::view(s, cx, doc_id, ob.viewport));

    // Layer 1: Background infinite dot-grid + empty-canvas gesture capture
    let bg_doc_drag = doc_id.to_string();
    let bg_doc_dbl = doc_id.to_string();
    let bg_layer = el()
        .key(format!("wb:{doc_id}:layer:grid"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .live_shape(&live_grid)
        .pointer_buttons([PointerButton::Primary, PointerButton::Middle])
        .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
            handle_canvas_drag(s, &bg_doc_drag, d, tx);
        })
        .on_double_press(move |s: &mut State, tx: &mut Tx| {
            handle_background_double_click(s, &bg_doc_dbl, tx);
        });

    // Cursor for canvas surface based on Present mode, active tool, and Space override
    let present_hidden = super::whiteboard_view::present_cursor_hidden(doc_id);
    let canvas_cursor = if present_hidden {
        Cursor::Hidden
    } else if is_panning {
        Cursor::Grabbing
    } else if space_held || ob.tool == WhiteboardTool::Hand {
        Cursor::Grab
    } else {
        match ob.tool {
            WhiteboardTool::Select => Cursor::Default,
            WhiteboardTool::Hand => Cursor::Grab,
            WhiteboardTool::Pen
            | WhiteboardTool::FineLiner
            | WhiteboardTool::Marker
            | WhiteboardTool::Eraser
            | WhiteboardTool::Lasso
            | WhiteboardTool::Frame
            | WhiteboardTool::Link => Cursor::Crosshair,
        }
    };

    // Full-canvas tool capture shield above cards & ink when an ink/lasso/frame/hand tool is active
    // so users can draw, erase, lasso, frame, or hand-pan directly over existing cards.
    let tool_captures_over_cards = space_held
        || matches!(
            ob.tool,
            WhiteboardTool::Hand
                | WhiteboardTool::Pen
                | WhiteboardTool::FineLiner
                | WhiteboardTool::Marker
                | WhiteboardTool::Eraser
                | WhiteboardTool::Lasso
                | WhiteboardTool::Frame
        );

    let doc_layout = doc_id.to_string();
    let doc_wheel = doc_id.to_string();
    let doc_magnify = doc_id.to_string();
    let doc_move = doc_id.to_string();
    let doc_hover_leave = doc_id.to_string();

    let mut root = el()
        .key(format!("wb:{doc_id}:canvas"))
        .w_full()
        .h_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg_page)
        .clip_soft(0.0)
        .cursor(canvas_cursor)
        .focusable(true)
        .on_layout(move |s: &mut State, rect: [f32; 4]| {
            let vp = s
                .whiteboard
                .open
                .get(&doc_layout)
                .map(|o| o.viewport)
                .unwrap_or_default();
            with_runtime(&doc_layout, vp, |rt| {
                let next_origin = [rect[0], rect[1]];
                let next_size = [rect[2], rect[3]];
                let size_changed = (next_size[0] - rt.view_size[0]).abs() > 0.5
                    || (next_size[1] - rt.view_size[1]).abs() > 0.5;
                rt.canvas_origin = next_origin;
                rt.view_size = next_size;
                if size_changed {
                    let grid = build_dot_grid_shape(rt.live_vp, rt.view_size, rt.grid_dot_color);
                    rt.live_grid.set(grid);
                }
            });
        })
        .on_wheel(move |s: &mut State, ev: WheelEvent, tx: &mut Tx| {
            handle_wheel(s, &doc_wheel, ev, tx)
        })
        .on_magnify(move |s: &mut State, ev: MagnifyEvent, tx: &mut Tx| {
            handle_magnify(s, &doc_magnify, ev, tx)
        })
        .on_pointer_move_local(move |s: &mut State, ev: PointerEvent, tx: &mut Tx| {
            handle_pointer_move(s, &doc_move, ev, tx);
        })
        .on_hover_change(move |s: &mut State, hovered: bool, tx: &mut Tx| {
            if !hovered {
                let vp = s
                    .whiteboard
                    .open
                    .get(&doc_hover_leave)
                    .map(|o| o.viewport)
                    .unwrap_or_default();
                with_runtime(&doc_hover_leave, vp, |rt| {
                    rt.live_hover_dot.set(Shape::new());
                });
                tx.live_only();
            }
        })
        .on_key_preview(input::on_key)
        .on_key_up(input::on_key_up)
        // Layer 1: Infinite dot grid + empty-background drag/double-click
        .child(bg_layer)
        // Layers 2, 3, 4: World-transformed frames, links, and cards
        .child(world)
        // Layer 5: Ink strokes
        .child(ink_el);

    if tool_captures_over_cards {
        let cap_doc = doc_id.to_string();
        root = root.child(
            el()
                .key(format!("wb:{doc_id}:layer:toolshield"))
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .cursor(canvas_cursor)
                .pointer_buttons([PointerButton::Primary, PointerButton::Middle])
                .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
                    handle_canvas_drag(s, &cap_doc, d, tx);
                }),
        );
    }

    // Layer 6: Screen-space overlays (always on top so SelectionBar & QuickConnect are clickable)
    root = root.child(overlays::view(s, cx, doc_id));

    root
}

// ── Wheel pan / Ctrl+wheel zoom / Trackpad pinch-zoom ───────────────────────

fn handle_wheel(s: &mut State, doc_id: &str, ev: WheelEvent, tx: &mut Tx) -> bool {
    let Some(cur_committed) = s.whiteboard.open.get(doc_id).map(|ob| ob.viewport) else {
        return false;
    };
    set_active_doc(doc_id);

    let (next_vp, should_commit) = with_runtime(doc_id, cur_committed, |rt| {
        let next = if ev.mods.ctrl || ev.mods.cmd {
            let factor = wheel_zoom_factor(ev.dy) as f64;
            zoom_about_point(rt.live_vp, ev.x as f64, ev.y as f64, factor)
        } else {
            Viewport {
                x: rt.live_vp.x - ev.dx as f64,
                y: rt.live_vp.y - ev.dy as f64,
                zoom: rt.live_vp.zoom,
            }
        };
        rt.apply_live_viewport(next);
        let commit = ev.phase == GesturePhase::Ended || rt.needs_cull_or_lod_commit();
        if commit {
            rt.committed_vp = next;
        }
        (next, commit)
    });

    if should_commit {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            ob.viewport = next_vp;
        }
    } else {
        tx.live_only();
    }
    true
}

fn handle_magnify(s: &mut State, doc_id: &str, ev: MagnifyEvent, tx: &mut Tx) -> bool {
    let Some(cur_committed) = s.whiteboard.open.get(doc_id).map(|ob| ob.viewport) else {
        return false;
    };
    set_active_doc(doc_id);

    let (next_vp, should_commit) = with_runtime(doc_id, cur_committed, |rt| {
        let factor = magnify_zoom_factor(ev.delta) as f64;
        let next = zoom_about_point(rt.live_vp, ev.x as f64, ev.y as f64, factor);
        rt.apply_live_viewport(next);
        let commit = ev.phase == GesturePhase::Ended || rt.needs_cull_or_lod_commit();
        if commit {
            rt.committed_vp = next;
        }
        (next, commit)
    });

    if should_commit {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            ob.viewport = next_vp;
        }
    } else {
        tx.live_only();
    }
    true
}

// ── Live pen/marker/eraser cursor hover dot ─────────────────────────────────

fn handle_pointer_move(s: &mut State, doc_id: &str, ev: PointerEvent, tx: &mut Tx) {
    let woke_present_cursor = super::whiteboard_view::note_present_pointer_move(doc_id);
    let Some((tool, ink_colour, ink_size, vp)) = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|ob| (ob.tool, ob.ink_colour, ob.ink_size, ob.viewport))
    else {
        return;
    };

    if matches!(
        tool,
        WhiteboardTool::Pen
            | WhiteboardTool::FineLiner
            | WhiteboardTool::Marker
            | WhiteboardTool::Eraser
    ) {
        with_runtime(doc_id, vp, |rt| {
            let dot = build_hover_dot_shape(
                tool,
                [ev.x, ev.y],
                ink_size,
                rt.live_vp.zoom,
                rt.ink_color(ink_colour),
                rt.danger_color,
            );
            rt.live_hover_dot.set(dot);
        });
        if !woke_present_cursor {
            tx.live_only();
        }
    } else if !woke_present_cursor {
        tx.live_only();
    }
}

// ── Empty background double-click -> create sticky card at center/cursor ────

fn handle_background_double_click(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let Some((tool, vp)) = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|ob| (ob.tool, ob.viewport))
    else {
        return;
    };
    if tool != WhiteboardTool::Select {
        return;
    }

    let (view_size, live_vp) = with_runtime(doc_id, vp, |rt| (rt.view_size, rt.live_vp));
    let (wx, wy) = screen_to_world(
        live_vp,
        view_size[0].max(320.0) as f64 * 0.5,
        view_size[1].max(240.0) as f64 * 0.5,
    );

    let max_z = s
        .whiteboard
        .open
        .get(doc_id)
        .and_then(|ob| ob.board.cards.values().map(|c| c.z).max())
        .unwrap_or(0);

    let w = fit::FIT_MIN_W;
    let h = fit::FIT_MIN_H;
    let card_id = next_id("card");
    let card = Card {
        id: card_id.clone(),
        kind: CardKind::Sticky,
        x: wx - w * 0.5,
        y: wy - h * 0.5,
        w,
        h,
        z: max_z + 1,
        title: String::new(),
        body: String::new(),
        colour: None,
        frame_id: None,
        state: CardState::Idle,
    };
    ops::add_card(s, doc_id, card, tx);
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.selected_cards.clear();
        ob.selected_frames.clear();
        ob.selected_links.clear();
        ob.selected_cards.insert(card_id.clone());
    }
    start_inline_edit(
        s,
        doc_id,
        InlineEditTarget::CardBody { card_id },
        String::new(),
        true,
        tx,
    );
}

// ── Background / tool-shield drag router ────────────────────────────────────

fn handle_canvas_drag(s: &mut State, doc_id: &str, d: &mut Drag, tx: &mut Tx) {
    set_active_doc(doc_id);

    let Some((tool, ink_colour, ink_size, vp)) = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|ob| (ob.tool, ob.ink_colour, ob.ink_size, ob.viewport))
    else {
        return;
    };

    let [win_x, win_y] = d.window_point();
    let ptr_kind = PointerKind::from(d.telemetry.kind);
    let barrel_eraser = d.telemetry.metrics.as_ref().map_or(false, |m| m.eraser);
    let pressure = d
        .telemetry
        .metrics
        .as_ref()
        .and_then(|m| m.pressure)
        .map(f64::from)
        .unwrap_or(0.5);

    match d.phase {
        Phase::Down => {
            // Commit any open inline edit when clicking background
            let had_inline = with_runtime(doc_id, vp, |rt| rt.inline_edit.is_some());
            if had_inline {
                commit_inline_edit(s, doc_id, tx);
            }

            // Focus canvas for keyboard shortcuts
            tx.focus(format!("wb:{doc_id}:canvas"), false);

            let (route, space_held) = with_runtime(doc_id, vp, |rt| {
                rt.quick_connect = None;
                rt.spotlight_card = None;
                if ptr_kind == PointerKind::Pen {
                    rt.pen_active = true;
                }
                let st = RouteState {
                    tool,
                    hand_override: rt.space_held,
                    pen_active: rt.pen_active,
                    last_pen_up_ms: rt.last_pen_up_ms,
                };
                (
                    route_pointer(ptr_kind, tx.button(), barrel_eraser, 0.0, &st),
                    rt.space_held,
                )
            });

            if route == PointerRoute::Ignore {
                tx.live_only();
                return;
            }

            let additive = tx.mods().shift;
            let button_num: u8 = if tx.button() == PointerButton::Middle { 1 } else { 0 };

            // Start the appropriate transient gesture inside CanvasRuntime (zero Yjs/view churn)
            let start_world = with_runtime(doc_id, vp, |rt| {
                let sx = (win_x - rt.canvas_origin[0]) as f64;
                let sy = (win_y - rt.canvas_origin[1]) as f64;
                let world = screen_to_world(rt.live_vp, sx, sy);

                match route {
                    PointerRoute::Ink => {
                        let ink_tool = match tool {
                            WhiteboardTool::FineLiner => InkTool::Monoline,
                            WhiteboardTool::Marker => InkTool::Highlighter,
                            _ => InkTool::Pen,
                        };
                        let mut samples = StrokeSamples::new();
                        samples.push(world.0, world.1, pressure);
                        rt.active_gesture = ActiveGesture::InkDraw {
                            tool: ink_tool,
                            colour: ink_colour,
                            width: (ink_size as f64).max(1.5),
                            samples,
                        };
                        let wet = build_wet_ink_shape(rt);
                        rt.live_wet_ink.set(wet);
                    }
                    PointerRoute::Erase => {
                        rt.active_gesture = ActiveGesture::InkErase {
                            erased_ids: BTreeSet::new(),
                        };
                    }
                    PointerRoute::Pan | PointerRoute::Lasso | PointerRoute::Select => {
                        match drag_intent(
                            DragFrom::Pane,
                            tool,
                            space_held,
                            button_num,
                            additive,
                            false,
                        ) {
                            DragIntent::Pan | DragIntent::Move => {
                                rt.active_gesture = ActiveGesture::Pan {
                                    start_vp: rt.live_vp,
                                    start_screen: (sx, sy),
                                };
                            }
                            DragIntent::Lasso => {
                                rt.active_gesture = ActiveGesture::Lasso {
                                    points: vec![world],
                                    additive,
                                };
                            }
                            DragIntent::Frame => {
                                rt.active_gesture = ActiveGesture::FrameCreate {
                                    start_world: world,
                                    current_world: world,
                                };
                            }
                            DragIntent::Marquee => {
                                rt.active_gesture = ActiveGesture::Marquee {
                                    start_world: world,
                                    current_world: world,
                                    additive,
                                };
                            }
                        }
                    }
                    PointerRoute::Ignore => {}
                }
                world
            });

            // Immediate hit-erase on pointer down if eraser touched a stroke
            if route == PointerRoute::Erase {
                erase_strokes_at(s, doc_id, start_world, tx);
                return;
            }

            tx.live_only();
        }
        Phase::Move => {
            let is_erasing = with_runtime(doc_id, vp, |rt| {
                matches!(rt.active_gesture, ActiveGesture::InkErase { .. })
            });
            if is_erasing {
                let world = with_runtime(doc_id, vp, |rt| {
                    let sx = (win_x - rt.canvas_origin[0]) as f64;
                    let sy = (win_y - rt.canvas_origin[1]) as f64;
                    screen_to_world(rt.live_vp, sx, sy)
                });
                if !erase_strokes_at(s, doc_id, world, tx) {
                    tx.live_only();
                }
                return;
            }

            let Some(ob) = s.whiteboard.open.get(doc_id) else {
                return;
            };
            let board = &ob.board;

            with_runtime(doc_id, ob.viewport, |rt| {
                let sx = (win_x - rt.canvas_origin[0]) as f64;
                let sy = (win_y - rt.canvas_origin[1]) as f64;
                let world = screen_to_world(rt.live_vp, sx, sy);

                match &mut rt.active_gesture {
                    ActiveGesture::Pan { start_vp, .. } => {
                        let next = Viewport {
                            x: start_vp.x + d.dx as f64,
                            y: start_vp.y + d.dy as f64,
                            zoom: start_vp.zoom,
                        };
                        rt.apply_live_viewport(next);
                    }
                    ActiveGesture::Marquee { current_world, .. } => {
                        *current_world = world;
                        let shape = build_overlay_shape(rt, board);
                        rt.live_overlay.set(shape);
                    }
                    ActiveGesture::Lasso { points, .. } => {
                        let push_it = points.last().map_or(true, |&(lx, ly)| {
                            let dx = (world.0 - lx) * rt.live_vp.zoom;
                            let dy = (world.1 - ly) * rt.live_vp.zoom;
                            dx * dx + dy * dy >= 9.0
                        });
                        if push_it {
                            points.push(world);
                            let shape = build_overlay_shape(rt, board);
                            rt.live_overlay.set(shape);
                        }
                    }
                    ActiveGesture::FrameCreate { current_world, .. } => {
                        *current_world = world;
                        let shape = build_overlay_shape(rt, board);
                        rt.live_overlay.set(shape);
                    }
                    ActiveGesture::InkDraw { samples, .. } => {
                        samples.push(world.0, world.1, pressure);
                        let wet = build_wet_ink_shape(rt);
                        rt.live_wet_ink.set(wet);
                    }
                    _ => {}
                }
            });
            tx.live_only();
        }
        Phase::Up => {
            let (finish, final_vp) = with_runtime(doc_id, vp, |rt| {
                if ptr_kind == PointerKind::Pen {
                    rt.pen_active = false;
                }
                let g = std::mem::take(&mut rt.active_gesture);
                let live_vp = rt.live_vp;
                rt.clear_live_overlays();
                (g, live_vp)
            });

            if d.cancelled() {
                return;
            }

            let moved = d.dx.hypot(d.dy) > 3.0;

            match finish {
                ActiveGesture::Pan { .. } => {
                    with_runtime(doc_id, final_vp, |rt| {
                        rt.committed_vp = final_vp;
                    });
                    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
                        ob.viewport = final_vp;
                    }
                    if !moved && !tx.mods().shift && tx.button() != PointerButton::Middle {
                        clear_all_selection(s, doc_id);
                    }
                }
                ActiveGesture::Marquee {
                    start_world,
                    current_world,
                    additive,
                } => {
                    if !moved {
                        if !additive {
                            clear_all_selection(s, doc_id);
                        }
                        return;
                    }
                    let rect = normalize_world_rect(start_world, current_world);
                    let hit = s.whiteboard.open.get(doc_id).map(|ob| {
                        marquee_select(
                            rect,
                            ob.board.cards.values(),
                            ob.board.frames.values(),
                            ob.board.ink.values(),
                        )
                    });
                    if let Some(hit) = hit {
                        apply_lasso_hit(s, doc_id, hit, additive);
                    }
                }
                ActiveGesture::Lasso { points, additive } => {
                    if points.len() < 3 {
                        if !additive {
                            clear_all_selection(s, doc_id);
                        }
                        return;
                    }
                    let hit = s.whiteboard.open.get(doc_id).map(|ob| {
                        lasso_select(
                            &points,
                            ob.board.cards.values(),
                            ob.board.frames.values(),
                            ob.board.ink.values(),
                        )
                    });
                    if let Some(hit) = hit {
                        apply_lasso_hit(s, doc_id, hit, additive);
                    }
                    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
                        ob.lasso_points.clear();
                    }
                }
                ActiveGesture::FrameCreate {
                    start_world,
                    current_world,
                } => {
                    let mut rect = normalize_world_rect(start_world, current_world);
                    if rect[2] < 24.0 && rect[3] < 24.0 {
                        // Click-to-place default frame
                        rect = [start_world.0, start_world.1, 420.0, 280.0];
                    } else {
                        rect[2] = rect[2].max(FRAME_MIN_W);
                        rect[3] = rect[3].max(FRAME_MIN_H);
                    }
                    let max_z = s
                        .whiteboard
                        .open
                        .get(doc_id)
                        .and_then(|ob| ob.board.frames.values().map(|f| f.z).max())
                        .unwrap_or(0);
                    let frame_num = s
                        .whiteboard
                        .open
                        .get(doc_id)
                        .map(|ob| ob.board.frames.len() + 1)
                        .unwrap_or(1);
                    let frame_id = next_id("frame");
                    let frame = Frame {
                        id: frame_id.clone(),
                        title: format!("Frame {frame_num}"),
                        x: rect[0],
                        y: rect[1],
                        w: rect[2],
                        h: rect[3],
                        z: max_z + 1,
                        colour: FrameColour::Neutral,
                    };
                    let frame_copy = frame.clone();
                    ops::add_frame(s, doc_id, frame, tx);
                    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
                        for card in ob.board.cards.values_mut() {
                            if card_inside_frame(card, &frame_copy) {
                                card.frame_id = Some(frame_id.clone());
                            }
                        }
                        ob.selected_cards.clear();
                        ob.selected_links.clear();
                        ob.selected_frames.clear();
                        ob.selected_frames.insert(frame_id);
                        ob.tool = WhiteboardTool::Select;
                    }
                }
                ActiveGesture::InkDraw {
                    tool: ink_tool,
                    colour,
                    width,
                    samples,
                } => {
                    let raw = samples.into_points();
                    if raw.is_empty() {
                        return;
                    }
                    let eps = ink_pack::RDP_SCREEN_PX / final_vp.zoom.max(MIN_ZOOM);
                    let simplified = if raw.len() > 2 {
                        ink_pack::rdp3(&raw, eps)
                    } else {
                        raw
                    };
                    let stroke = InkStroke {
                        id: next_id("ink"),
                        tool: ink_tool,
                        colour,
                        width,
                        points: simplified,
                    };
                    ops::add_ink_stroke(s, doc_id, stroke, tx);
                }
                ActiveGesture::InkErase { .. } => {}
                _ => {}
            }
        }
    }
}

fn apply_lasso_hit(s: &mut State, doc_id: &str, hit: super::lasso::LassoHit, additive: bool) {
    let vp = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|ob| ob.viewport)
        .unwrap_or_default();

    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        if !additive {
            ob.selected_cards.clear();
            ob.selected_frames.clear();
            ob.selected_links.clear();
        }
        for id in hit.card_ids {
            ob.selected_cards.insert(id);
        }
        for id in hit.frame_ids {
            ob.selected_frames.insert(id);
        }
    }
    with_runtime(doc_id, vp, |rt| {
        if !additive {
            rt.selected_ink.clear();
        }
        for id in hit.ink_ids {
            rt.selected_ink.insert(id);
        }
    });
}

/// Erases any ink strokes touched by `(wx, wy)` within `ERASER_PX / zoom`.
/// Returns `true` if at least one stroke was removed (so Rune commits the view).
fn erase_strokes_at(s: &mut State, doc_id: &str, world_xy: (f64, f64), tx: &mut Tx) -> bool {
    let Some((vp, to_remove)) = s.whiteboard.open.get(doc_id).map(|ob| {
        let radius_world = ERASER_PX / ob.viewport.zoom.max(MIN_ZOOM);
        let ids: Vec<String> = ob
            .board
            .ink
            .values()
            .filter(|st| point_touches_stroke(world_xy.0, world_xy.1, st, radius_world))
            .map(|st| st.id.clone())
            .collect();
        (ob.viewport, ids)
    }) else {
        return false;
    };
    if to_remove.is_empty() {
        return false;
    }
    ops::erase_ink_strokes(s, doc_id, &to_remove, tx);
    with_runtime(doc_id, vp, |rt| {
        for id in &to_remove {
            rt.selected_ink.remove(id);
        }
    });
    true
}
