//! Whiteboard FrameNode — translucent coloured container frame, editable title pill,
//! drag-with-contained-cards, 8 resize handles, and floating FrameToolbar.
//!
//! Ported from `crates/desktop/ui/src/components/whiteboard/canvas/FrameNode.tsx`.
//! Owned by lane `whiteboard-canvas`.

use rune::{Color, Cursor, Cx, Drag, El, Phase, PointerButton, Tx, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{tok, weight};

use super::input::{
    ActiveGesture, FRAME_MIN_H, FRAME_MIN_W, InlineEditTarget, MIN_ZOOM, ResizeHandle,
    build_overlay_shape, commit_frame_move, commit_frame_resize, frame_colour_token,
    start_inline_edit, view_inline_editor, with_runtime,
};
use super::lasso::card_inside_frame;
use super::model::{Frame, FrameColour};
use super::ops;

const FRAME_COLOURS: [FrameColour; 6] = [
    FrameColour::Neutral,
    FrameColour::Blue,
    FrameColour::Green,
    FrameColour::Amber,
    FrameColour::Red,
    FrameColour::Violet,
];

/// Renders a single FrameNode in world coordinates inside the transformed canvas layer.
///
/// Frozen cross-lane seam signature — do not alter.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str, frame: &Frame) -> El {
    let t = tok(cx);
    let Some(ob) = s.whiteboard.open.get(doc_id) else {
        return el().key(format!("wb:{doc_id}:frame:{}", frame.id));
    };

    let is_selected = ob.selected_frames.contains(&frame.id);
    let single_frame_selected =
        is_selected && ob.selected_frames.len() == 1 && ob.selected_cards.is_empty();

    let (is_dragging_this, live_drag_offset, editing_session) =
        with_runtime(doc_id, ob.viewport, |rt| {
            (
                rt.dragging_frames.contains(&frame.id),
                rt.live_drag_offset.clone(),
                rt.inline_edit.clone(),
            )
        });

    let editing_title = editing_session.as_ref().and_then(|ed| {
        if matches!(&ed.target, InlineEditTarget::FrameTitle { frame_id } if frame_id == &frame.id)
        {
            Some(ed)
        } else {
            None
        }
    });

    let accent = frame_colour_token(&t, frame.colour);
    let contained_count = ob
        .board
        .cards
        .values()
        .filter(|c| c.frame_id.as_deref() == Some(frame.id.as_str()) || card_inside_frame(c, frame))
        .count();

    let bg_fill = if is_selected {
        accent.alpha(0.095)
    } else {
        accent.alpha(0.05)
    };

    let mut root = el()
        .key(format!("wb:{doc_id}:frame:{}", frame.id))
        .absolute(frame.x as f32, frame.y as f32)
        .size(frame.w as f32, frame.h as f32)
        .radius(18.0)
        .fill(bg_fill);

    if is_selected {
        root = root
            .border(2.0, t.fg_accent)
            .outline(2.0, 1.0, t.fg_accent.alpha(0.22));
    } else {
        root = root
            .border(1.5, accent.alpha(0.45))
            .border_dash(6.0, 5.0);
    }

    if is_dragging_this {
        root = root.live_offset(&live_drag_offset);
    }

    // Screen-constant 12px hit band divided by zoom in world space (`FrameNode.tsx`)
    let zoom = ob.viewport.zoom.max(MIN_ZOOM) as f32;
    let strip = (12.0 / zoom).clamp(6.0, 120.0);
    let w = frame.w as f32;
    let h = frame.h as f32;
    let border_strips: [(&str, f32, f32, f32, f32); 4] = [
        ("top", 0.0, -strip * 0.5, w, strip),
        ("bottom", 0.0, h - strip * 0.5, w, strip),
        ("left", -strip * 0.5, 0.0, strip, h),
        ("right", w - strip * 0.5, 0.0, strip, h),
    ];

    for (edge_name, ex, ey, ew, eh) in border_strips {
        let doc_d = doc_id.to_string();
        let fid_d = frame.id.clone();
        root = root.child(
            el()
                .key(format!("wb:{doc_id}:frame:{}:edge:{edge_name}", frame.id))
                .absolute(ex, ey)
                .size(ew.max(1.0), eh.max(1.0))
                .cursor(Cursor::Grab)
                .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
                    handle_frame_drag(s, &doc_d, &fid_d, d, tx);
                }),
        );
    }

    // Title pill at top-left (left: 14, top: -11)
    let title_pill = build_title_pill(
        doc_id,
        frame,
        accent,
        is_selected,
        contained_count,
        editing_title,
        &t,
    );
    root = root.child(title_pill);

    let suppress_chrome = super::whiteboard_view::board_chrome(doc_id).present_mode
        || ob.tool == super::WhiteboardTool::Hand;

    // 8 Resize handles when selected (suppressed in Hand / Present mode)
    if is_selected && !suppress_chrome {
        for handle in ResizeHandle::ALL {
            root = root.child(build_resize_handle(doc_id, frame, handle, &t));
        }
    }

    // Floating FrameToolbar when this is the sole selected frame (selection-driven only)
    if single_frame_selected && !suppress_chrome {
        root = root.child(build_frame_toolbar(doc_id, frame, &t));
    }

    root
}

fn build_title_pill(
    doc_id: &str,
    frame: &Frame,
    accent: Color,
    is_selected: bool,
    contained_count: usize,
    editing_title: Option<&super::input::InlineEditSession>,
    t: &crate::theme::Tok,
) -> El {
    let pill_fg = if frame.colour == FrameColour::Neutral {
        t.fg_primary
    } else {
        accent
    };

    if let Some(session) = editing_title {
        return el()
            .key(format!("wb:{doc_id}:frame:{}:title", frame.id))
            .absolute(14.0, -11.0)
            .screen_box(true)
            .min_w(120.0)
            .max_w(260.0)
            .px(9.0)
            .py(3.0)
            .radius(999.0)
            .fill(t.bg_elevated)
            .border(1.5, t.fg_accent)
            .shadow(2.0, 8.0, t.fg_primary.alpha(0.14))
            .child(view_inline_editor(
                doc_id,
                session,
                "Frame title…",
                crate::theme::text_px(11.5, 15.0, weight::SEMIBOLD),
                t.fg_primary,
                t.fg_tertiary,
                t.fg_accent,
                t.fg_accent.alpha(0.22),
            ));
    }

    let doc_drag = doc_id.to_string();
    let fid_drag = frame.id.clone();
    let doc_dbl = doc_id.to_string();
    let fid_dbl = frame.id.clone();
    let title_init = frame.title.clone();

    let mut pill = row()
        .key(format!("wb:{doc_id}:frame:{}:title", frame.id))
        .absolute(14.0, -11.0)
        .screen_box(true)
        .items_center()
        .gap(5.0)
        .px(9.0)
        .py(2.5)
        .radius(999.0)
        .fill(t.bg_page)
        .border(
            1.0,
            if is_selected {
                t.fg_accent
            } else {
                accent.alpha(0.45)
            },
        )
        .hover_border(t.fg_accent)
        .cursor(Cursor::Grab)
        .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
            handle_frame_drag(s, &doc_drag, &fid_drag, d, tx);
        })
        .on_double_press(move |s: &mut State, tx: &mut Tx| {
            start_inline_edit(
                s,
                &doc_dbl,
                InlineEditTarget::FrameTitle {
                    frame_id: fid_dbl.clone(),
                },
                title_init.clone(),
                false,
                tx,
            );
        })
        .child(
            text(if frame.title.is_empty() {
                    "Frame"
                } else {
                    frame.title.as_str()
                }).font(crate::theme::text_px(11.5, 15.0, weight::SEMIBOLD))
            .color(pill_fg)
            .nowrap(),
        );

    if contained_count > 0 {
        pill = pill.child(
            el()
                .px(5.0)
                .py(0.5)
                .radius(999.0)
                .fill(accent.alpha(0.14))
                .child(
                    text(contained_count.to_string()).font(crate::theme::text_px(10.0, 13.0, weight::MEDIUM))
                    .color(pill_fg)
                    .nowrap(),
                ),
        );
    }

    pill
}

fn handle_frame_drag(s: &mut State, doc_id: &str, frame_id: &str, d: &mut Drag, tx: &mut Tx) {
    if tx.button() == PointerButton::Middle {
        return;
    }
    match d.phase {
        Phase::Down => {
            let Some((vp, contained)) = s.whiteboard.open.get_mut(doc_id).map(|ob| {
                let shift = tx.mods().shift;
                if shift {
                    if ob.selected_frames.contains(frame_id) {
                        ob.selected_frames.remove(frame_id);
                    } else {
                        ob.selected_frames.insert(frame_id.to_string());
                    }
                } else if !ob.selected_frames.contains(frame_id) {
                    ob.selected_cards.clear();
                    ob.selected_frames.clear();
                    ob.selected_links.clear();
                    ob.selected_frames.insert(frame_id.to_string());
                }
                let contained: Vec<String> = ob
                    .board
                    .frames
                    .get(frame_id)
                    .map(|frame| {
                        ob.board
                            .cards
                            .values()
                            .filter(|c| {
                                c.frame_id.as_deref() == Some(frame_id)
                                    || card_inside_frame(c, frame)
                            })
                            .map(|c| c.id.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                (ob.viewport, contained)
            }) else {
                return;
            };

            with_runtime(doc_id, vp, |rt| {
                rt.quick_connect = None;
                rt.selected_ink.clear();
                rt.dragging_frames.clear();
                rt.dragging_frames.insert(frame_id.to_string());
                rt.dragging_cards = contained.iter().cloned().collect();
                rt.live_drag_offset.set([0.0, 0.0]);
                rt.active_gesture = ActiveGesture::FrameDrag {
                    frame_id: frame_id.to_string(),
                    contained_cards: contained,
                    start_world: (0.0, 0.0),
                    last_delta: (0.0, 0.0),
                    moved: false,
                };
            });
        }
        Phase::Move => {
            let Some(vp) = s.whiteboard.open.get(doc_id).map(|ob| ob.viewport) else {
                return;
            };
            with_runtime(doc_id, vp, |rt| {
                let zoom = rt.live_vp.zoom.max(MIN_ZOOM);
                let dx = d.dx as f64 / zoom;
                let dy = d.dy as f64 / zoom;
                if let ActiveGesture::FrameDrag {
                    last_delta, moved, ..
                } = &mut rt.active_gesture
                {
                    *last_delta = (dx, dy);
                    if d.dx.hypot(d.dy) > 2.5 {
                        *moved = true;
                    }
                }
                rt.live_drag_offset.set([dx as f32, dy as f32]);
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
                if let ActiveGesture::FrameDrag {
                    frame_id: fid,
                    contained_cards,
                    last_delta,
                    moved,
                    ..
                } = finish
                {
                    if moved {
                        commit_frame_move(
                            s,
                            doc_id,
                            &fid,
                            &contained_cards,
                            last_delta.0,
                            last_delta.1,
                            tx,
                        );
                    }
                }
            }
        }
    }
}

fn build_resize_handle(
    doc_id: &str,
    frame: &Frame,
    handle: ResizeHandle,
    t: &crate::theme::Tok,
) -> El {
    let w = frame.w as f32;
    let h = frame.h as f32;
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
    let fid_r = frame.id.clone();

    el()
        .key(format!(
            "wb:{doc_id}:frame:{}:rh:{}",
            frame.id,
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
            handle_frame_resize_drag(s, &doc_r, &fid_r, handle, d, tx);
        })
}

fn handle_frame_resize_drag(
    s: &mut State,
    doc_id: &str,
    frame_id: &str,
    handle: ResizeHandle,
    d: &mut Drag,
    tx: &mut Tx,
) {
    match d.phase {
        Phase::Down => {
            let Some((vp, orig)) = s.whiteboard.open.get(doc_id).and_then(|ob| {
                let f = ob.board.frames.get(frame_id)?;
                Some((ob.viewport, [f.x, f.y, f.w, f.h]))
            }) else {
                return;
            };
            with_runtime(doc_id, vp, |rt| {
                rt.active_gesture = ActiveGesture::FrameResize {
                    frame_id: frame_id.to_string(),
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
                if let ActiveGesture::FrameResize {
                    handle: h,
                    orig,
                    current,
                    ..
                } = &mut rt.active_gesture
                {
                    *current = h.apply(*orig, dx, dy, FRAME_MIN_W, FRAME_MIN_H);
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
                if let ActiveGesture::FrameResize {
                    frame_id: fid,
                    current,
                    ..
                } = finish
                {
                    commit_frame_resize(s, doc_id, &fid, current, tx);
                }
            }
        }
    }
}

fn build_frame_toolbar(doc_id: &str, frame: &Frame, t: &crate::theme::Tok) -> El {
    let doc_ren = doc_id.to_string();
    let fid_ren = frame.id.clone();
    let title_init = frame.title.clone();

    let doc_fit = doc_id.to_string();
    let fid_fit = frame.id.clone();

    let doc_del = doc_id.to_string();
    let fid_del = frame.id.clone();

    let rename_btn = row()
        .key(format!("wb:{doc_id}:frame:{}:tb:rename", frame.id))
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
                &doc_ren,
                InlineEditTarget::FrameTitle {
                    frame_id: fid_ren.clone(),
                },
                title_init.clone(),
                false,
                tx,
            );
        })
        .child(icons::pencil(12.0, t.fg_secondary))
        .child(
            text("Rename").font(crate::theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_primary)
                .nowrap(),
        );

    let fit_btn = row()
        .key(format!("wb:{doc_id}:frame:{}:tb:fit", frame.id))
        .items_center()
        .gap(4.0)
        .px(7.0)
        .py(4.0)
        .radius(6.0)
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            fit_frame_to_cards(s, &doc_fit, &fid_fit, tx);
        })
        .child(icons::maximize_2(12.0, t.fg_secondary))
        .child(
            text("Fit").font(crate::theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_primary)
                .nowrap(),
        );

    let mut swatches = row()
        .key(format!("wb:{doc_id}:frame:{}:tb:colours", frame.id))
        .items_center()
        .gap(4.0)
        .px(4.0);

    for (idx, colour) in FRAME_COLOURS.iter().copied().enumerate() {
        let dot_color = frame_colour_token(t, colour);
        let active = frame.colour == colour;
        let doc_c = doc_id.to_string();
        let fid_c = frame.id.clone();
        let mut sw = el()
            .key(format!("wb:{doc_id}:frame:{}:tb:col:{idx}", frame.id))
            .size(14.0, 14.0)
            .radius(7.0)
            .fill(dot_color)
            .border(1.0, t.bg_elevated)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                ops::patch_frame(s, &doc_c, &fid_c, None, Some(colour), tx);
            });
        if active {
            sw = sw.outline(1.5, 1.5, t.fg_accent);
        }
        swatches = swatches.child(sw);
    }

    let del_btn = row()
        .key(format!("wb:{doc_id}:frame:{}:tb:del", frame.id))
        .items_center()
        .px(6.0)
        .py(4.0)
        .radius(6.0)
        .hover_fill(t.destructive.alpha(0.12))
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            // Delete frame ONLY — keep all contained cards intact on the board
            ops::remove_frame(s, &doc_del, &fid_del, tx);
            if let Some(ob) = s.whiteboard.open.get_mut(&doc_del) {
                ob.selected_frames.remove(&fid_del);
            }
        })
        .child(icons::trash_2(12.0, t.destructive));

    row()
        .key(format!("wb:{doc_id}:frame:{}:tb", frame.id))
        .absolute(0.0, 0.0)
        .screen_box(true)
        .offset(0.0, -48.0)
        .items_center()
        .gap(2.0)
        .padding(3.0)
        .radius(8.0)
        .fill(t.bg_elevated)
        .border(1.0, t.border_default)
        .shadow(4.0, 14.0, t.fg_primary.alpha(0.16))
        .child(rename_btn)
        .child(fit_btn)
        .child(el().size(1.0, 14.0).fill(t.border_subtle))
        .child(swatches)
        .child(el().size(1.0, 14.0).fill(t.border_subtle))
        .child(del_btn)
}

fn fit_frame_to_cards(s: &mut State, doc_id: &str, frame_id: &str, tx: &mut Tx) {
    let Some(ob) = s.whiteboard.open.get(doc_id) else {
        return;
    };
    let Some(frame) = ob.board.frames.get(frame_id).cloned() else {
        return;
    };
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut any = false;
    for c in ob.board.cards.values() {
        if c.frame_id.as_deref() == Some(frame_id) || card_inside_frame(c, &frame) {
            min_x = min_x.min(c.x);
            min_y = min_y.min(c.y);
            max_x = max_x.max(c.x + c.w);
            max_y = max_y.max(c.y + c.h);
            any = true;
        }
    }
    if !any {
        return;
    }
    let pad_x = 28.0;
    let pad_top = 36.0;
    let pad_bottom = 28.0;
    let next_rect = [
        min_x - pad_x,
        min_y - pad_top,
        ((max_x - min_x) + pad_x * 2.0).max(FRAME_MIN_W),
        ((max_y - min_y) + pad_top + pad_bottom).max(FRAME_MIN_H),
    ];
    commit_frame_resize(s, doc_id, frame_id, next_rect, tx);
}
