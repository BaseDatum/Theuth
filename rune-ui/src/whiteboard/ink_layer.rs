//! Whiteboard `rune::Canvas` ink layer (committed strokes + pinned mark badges + live transient
//! stroke & eraser overlay).
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/canvas/InkLayer.tsx`.
//! Owned by lane `whiteboard-ink-send`.

#![allow(dead_code)]

use rune::{
    Color, Cursor, Cx, Drag, El, Phase, PointerEvent, Shape, Tx, canvas_live, canvas_with, el, row,
    text,
};

use crate::app::State;
use crate::icons;
use crate::theme::{self, Tok};

use super::WhiteboardTool;
use super::geom::{screen_to_world, world_to_screen};
use super::ink::{
    self, StrokeMeta, cached_stroke_outline, card_transform_for_stroke, effective_width,
    eraser_preview_hits, ink_color, look_of, scrub_versions, show_answered, stroke_meta_snapshot,
    stroke_world_box, tool_alpha, whiteboard_to_ink_tool,
};
use super::ink_stroke::{
    box_intersects, box_union, card_outline_to_screen_path, outline_to_screen_path,
};
use super::model::{Board, InkColour, InkStroke, Viewport};

/// Pre-resolved committed stroke ready for fast culling & path painting inside `canvas_with`.
#[derive(Clone)]
struct PaintStroke {
    outline: Vec<(f64, f64)>,
    world_box: [f64; 4],
    card_tf: Option<(f64, f64, f64, f64)>,
    color: Color,
}

/// Collect and sort all visible committed strokes for `doc_id` (oldest first, matching
/// `InkLayer.tsx::inkList`).
fn collect_paint_strokes(
    doc_id: &str,
    board: &Board,
    t: &Tok,
    only_card: Option<&str>,
) -> Vec<PaintStroke> {
    let meta_map = stroke_meta_snapshot(doc_id);
    let show_ans = show_answered(doc_id);
    let scrubs = scrub_versions(doc_id);
    let erase_hits = eraser_preview_hits(doc_id);

    let mut ordered: Vec<(&InkStroke, Option<&StrokeMeta>, u64)> = board
        .ink
        .values()
        .filter_map(|st| {
            let meta = meta_map.get(&st.id);
            let card_id = meta.and_then(|m| m.card_id.as_deref());
            match only_card {
                Some(target) if card_id != Some(target) => return None,
                _ => {}
            }
            let at = meta.map(|m| m.at_ms).unwrap_or(0);
            Some((st, meta, at))
        })
        .collect();

    ordered.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.id.cmp(&b.0.id)));

    let mut out = Vec::with_capacity(ordered.len());
    for (st, meta, _) in ordered {
        let card_scrub = meta
            .and_then(|m| m.card_id.as_deref())
            .and_then(|cid| scrubs.get(cid).copied());
        let look = look_of(board, &st.id, meta, show_ans, card_scrub);
        if look.opacity <= 0.0 {
            continue;
        }
        let Some(world_box) = stroke_world_box(board, st, meta) else {
            continue;
        };
        let outline = cached_stroke_outline(doc_id, st);
        if outline.is_empty() {
            continue;
        }
        let card_tf = card_transform_for_stroke(board, meta);
        let base_alpha = look.opacity * tool_alpha(st.tool);
        let effective_alpha = if erase_hits.contains(&st.id) {
            base_alpha * 0.25
        } else {
            base_alpha
        };
        let color = ink_color(st.colour, t).alpha(effective_alpha);
        out.push(PaintStroke {
            outline,
            world_box,
            card_tf,
            color,
        });
    }
    out
}

/// Build `"pinned"` badge overlays for pinned marks (matching `InkLayer.tsx::PinnedLabels`).
fn pinned_mark_badges(doc_id: &str, board: &Board, vp: Viewport, t: &Tok) -> Vec<El> {
    let meta_map = stroke_meta_snapshot(doc_id);
    let mut badges = Vec::new();

    for (mark_id, mark) in &board.marks {
        if mark.get("state").and_then(|v| v.as_str()) != Some("pinned") {
            continue;
        }
        let Some(strokes_arr) = mark.get("strokes").and_then(|v| v.as_array()) else {
            continue;
        };
        let mut union_bb: Option<[f64; 4]> = None;
        for sid_val in strokes_arr {
            let Some(sid) = sid_val.as_str() else {
                continue;
            };
            let Some(st) = board.ink.get(sid) else {
                continue;
            };
            let Some(wb) = stroke_world_box(board, st, meta_map.get(sid)) else {
                continue;
            };
            union_bb = Some(match union_bb {
                Some(acc) => box_union(acc, wb),
                None => wb,
            });
        }
        let Some(bb) = union_bb else {
            continue;
        };
        let (sx, sy) = world_to_screen(vp, bb[0], bb[1]);
        if !sx.is_finite() || !sy.is_finite() {
            continue;
        }
        let badge = row()
            .key(format!("wb-pinned-{doc_id}-{mark_id}"))
            .absolute(sx as f32, (sy - 18.0) as f32)
            .items_center()
            .gap(3.0)
            .px(5.0)
            .py(1.5)
            .radius(theme::radius::SM)
            .fill(t.bg_layer_1.alpha(0.88))
            .border(1.0, t.border_subtle)
            .child(icons::pin(9.0, t.fg_tertiary))
            .child(
                text("pinned")
                    .font(theme::text_px(9.5, 12.0, theme::weight::MEDIUM))
                    .color(t.fg_tertiary)
                    .nowrap(),
            );
        badges.push(badge);
    }

    badges
}

/// Frozen seam: render the full-viewport Whiteboard ink layer (committed strokes + pinned mark
/// labels + live transient `LiveShape` stroke/eraser canvas + pointer capture when an ink tool is
/// active).
///
/// When `ob.tool` is NOT `Pen | Marker | Eraser`, no pointer handlers or background fills are
/// attached so mouse/touch events pass transparently through to the canvas, cards, and frames.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str, vp: Viewport) -> El {
    let t: &'static Tok = theme::tok(cx);

    let Some(ob) = s.whiteboard.open.get(doc_id) else {
        return el().key(format!("wb-ink-empty-{doc_id}"));
    };

    let strokes = collect_paint_strokes(doc_id, &ob.board, t, None);
    let pinned_badges = pinned_mark_badges(doc_id, &ob.board, vp, t);
    let live_handle = ink::live_shape_handle(doc_id);
    let tool = ob.tool;
    let is_ink_tool = matches!(
        tool,
        WhiteboardTool::Pen | WhiteboardTool::FineLiner | WhiteboardTool::Marker | WhiteboardTool::Eraser
    );

    // 1. Committed strokes canvas (culled to visible world rect).
    let committed_canvas = canvas_with(move |[w, h]: [f32; 2], _scale: f32| {
        let mut sh = Shape::new();
        if w <= 1.0 || h <= 1.0 || strokes.is_empty() {
            return sh;
        }
        let (wx0, wy0) = screen_to_world(vp, 0.0, 0.0);
        let (wx1, wy1) = screen_to_world(vp, w as f64, h as f64);
        let pad = 64.0 / vp.zoom.max(0.05);
        let view_world = [
            wx0.min(wx1) - pad,
            wy0.min(wy1) - pad,
            (wx1 - wx0).abs() + pad * 2.0,
            (wy1 - wy0).abs() + pad * 2.0,
        ];

        for ps in &strokes {
            if !box_intersects(ps.world_box, view_world) {
                continue;
            }
            let path = if let Some((cx0, cy0, sx, sy)) = ps.card_tf {
                card_outline_to_screen_path(&ps.outline, cx0, cy0, sx, sy, vp)
            } else {
                outline_to_screen_path(&ps.outline, vp)
            };
            if !path.is_empty() {
                sh = sh.fill_path(&path, ps.color);
            }
        }
        sh
    })
    .key(format!("wb-ink-committed-{doc_id}"))
    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));

    // 2. Live transient overlay (`Tx::live_only()` — active stroke + straight-line snap + eraser halo/ring).
    let live_canvas = canvas_live(&live_handle)
        .key(format!("wb-ink-live-{doc_id}"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));

    let mut layer = el()
        .key(format!("wb-ink-layer-{doc_id}"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .child(committed_canvas)
        .child(live_canvas);

    for badge in pinned_badges {
        layer = layer.child(badge);
    }

    // 3. Attach pointer handlers ONLY when an ink tool is active (passthrough otherwise).
    if is_ink_tool {
        let doc_move = doc_id.to_owned();
        let doc_leave = doc_id.to_owned();
        let doc_drag = doc_id.to_owned();

        layer = layer
            .cursor(Cursor::Crosshair)
            .touch_drags_at_once()
            .on_pointer_move_local(move |s: &mut State, ev: PointerEvent, tx: &mut Tx| {
                let Some(ob) = s.whiteboard.open.get(&doc_move) else {
                    tx.live_only();
                    return;
                };
                let inverted_eraser = ev.metrics().is_some_and(|m| m.eraser);
                if ob.tool == WhiteboardTool::Eraser || inverted_eraser {
                    ink::hover_eraser(&doc_move, ev.x, ev.y, ob.viewport, Some(&ob.board), t, tx);
                } else {
                    tx.live_only();
                }
            })
            .on_hover_change(move |_s: &mut State, entered: bool, tx: &mut Tx| {
                if !entered {
                    ink::leave_eraser(&doc_leave, tx);
                } else {
                    tx.live_only();
                }
            })
            .on_drag(move |s: &mut State, drag: &mut Drag, tx: &mut Tx| {
                let (cur_tool, cur_colour, cur_size, cur_vp) =
                    match s.whiteboard.open.get(&doc_drag) {
                        Some(ob) => (ob.tool, ob.ink_colour, ob.ink_size, ob.viewport),
                        None => {
                            tx.live_only();
                            return;
                        }
                    };

                let metrics = drag.metrics();
                let inverted_eraser = metrics.is_some_and(|m| m.eraser);

                if cur_tool == WhiteboardTool::Eraser || inverted_eraser {
                    if drag.phase == Phase::Up && (drag.cancelled() || drag.escaped()) {
                        ink::leave_eraser(&doc_drag, tx);
                    } else {
                        ink::drag_eraser(s, &doc_drag, drag.phase, drag.x, drag.y, cur_vp, t, tx);
                    }
                    return;
                }

                let Some(ink_tool) = whiteboard_to_ink_tool(cur_tool) else {
                    tx.live_only();
                    return;
                };
                let pressure = metrics.and_then(|m| m.pressure);

                match drag.phase {
                    Phase::Down => {
                        let width = effective_width(ink_tool, cur_size);
                        ink::begin_stroke(
                            &doc_drag,
                            ink_tool,
                            cur_colour,
                            width,
                            drag.x,
                            drag.y,
                            pressure,
                            cur_vp,
                            t,
                            tx,
                        );
                    }
                    Phase::Move => {
                        ink::extend_stroke(&doc_drag, drag.x, drag.y, pressure, cur_vp, tx);
                    }
                    Phase::Up => {
                        if drag.cancelled() || drag.escaped() {
                            ink::cancel_stroke(&doc_drag, tx);
                        } else {
                            ink::finish_stroke(s, &doc_drag, cur_vp, tx);
                        }
                    }
                }
            });
    }

    layer
}

/// Render committed ink strokes anchored to a single card in card-local space (matching React
/// `InkLayer.tsx::CardInk`).
pub fn view_card_ink(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    card_id: &str,
    _vp: Viewport,
) -> El {
    let t: &'static Tok = theme::tok(cx);
    let Some(ob) = s.whiteboard.open.get(doc_id) else {
        return el().key(format!("wb-card-ink-empty-{doc_id}-{card_id}"));
    };
    let Some(card) = ob.board.cards.get(card_id) else {
        return el().key(format!("wb-card-ink-missing-{doc_id}-{card_id}"));
    };

    let strokes = collect_paint_strokes(doc_id, &ob.board, t, Some(card_id));
    if strokes.is_empty() {
        return el().key(format!("wb-card-ink-none-{doc_id}-{card_id}"));
    }

    let card_w = card.w.max(1.0);
    let card_h = card.h.max(1.0);

    canvas_with(move |[w, h]: [f32; 2], _scale: f32| {
        let mut sh = Shape::new();
        if w <= 1.0 || h <= 1.0 {
            return sh;
        }
        let local_vp = Viewport {
            x: 0.0,
            y: 0.0,
            zoom: (w as f64) / card_w,
        };
        let scale_y_ratio = ((h as f64) / card_h) / local_vp.zoom.max(1e-6);

        for ps in &strokes {
            let (sx, sy) = ps.card_tf.map(|(_, _, sx, sy)| (sx, sy)).unwrap_or((1.0, 1.0));
            let path = card_outline_to_screen_path(
                &ps.outline,
                0.0,
                0.0,
                sx,
                sy * scale_y_ratio,
                local_vp,
            );
            if !path.is_empty() {
                sh = sh.fill_path(&path, ps.color);
            }
        }
        sh
    })
    .key(format!("wb-card-ink-{doc_id}-{card_id}"))
    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
}
