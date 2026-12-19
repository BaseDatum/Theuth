//! Rune grid view (`term_view`) rendering a [`Term`] with zero VT extraction during `view`.

use std::cell::RefCell;
use std::rc::Rc;

use ghostty_term::{CursorShape, ScrollbarSnapshot, TerminalSnapshot};
use rune::{
    Anim, Cursor, Cx, Drag, El, KeyEvent, LineCap, PointerButton, PointerEvent, Shape, Transition,
    Tx, WheelEvent, canvas, el, grid, row,
};

use super::blink;
use super::input::{
    GridGeom, handle_drag, handle_key, handle_pointer_move, handle_scrollbar_drag,
    handle_secondary_press, handle_wheel,
};
use super::metrics::cell_metrics;
use super::rows::build_rows;
use super::theme::{
    PAD, SCROLLBAR_W, bg_color, fg_color, scrollbar_thumb_color, scrollbar_thumb_hover_color,
};
use super::{Term, TermInner, TermInput, TermViewOpts};

const INSTANT: Anim = Anim::INSTANT;

/// Renders a terminal grid with cursor overlay, scrollback thumb, keyboard/paste/mouse/selection
/// interaction, and box-measured resize reporting.
pub(crate) fn term_view<S: 'static>(
    term: &Term,
    opts: &TermViewOpts,
    cx: &mut Cx<S>,
    on_input: impl Fn(&mut S, TermInput, &mut Tx) + 'static,
) -> El {
    let scale = cx.env().scale;
    let metrics = cell_metrics(opts.font_size, scale);

    // Read cached snapshot and counters without invoking `VtCore::snapshot` during `view`.
    let (snap, snap_gen, peak_used_rows) = {
        let inner = term.inner.borrow();
        (
            std::sync::Arc::clone(&inner.snap),
            inner.generation,
            inner.peak_used_rows,
        )
    };

    blink::set_reduced_motion(cx.system_reduced_motion());
    blink::sync_focused(&opts.key, opts.focused);

    let cols = snap.cols.max(1);
    let visible_rows = if opts.fill {
        snap.rows.max(1)
    } else {
        let min_r = opts.min_rows.max(1);
        let max_r = opts.max_rows.unwrap_or(snap.rows).max(min_r).max(1);
        peak_used_rows.clamp(min_r, max_r).min(snap.rows.max(1))
    };

    let rows = build_rows(&opts.key, &snap, snap_gen, visible_rows, &metrics, scale);
    let grid_h = f32::from(visible_rows) * metrics.cell_h;

    let grid_el = grid(cols, metrics.cell_w, metrics.cell_h, rows)
        .key(format!("{}-grid", opts.key))
        .color(fg_color())
        .cursor(if snap.mouse_tracking {
            Cursor::Default
        } else {
            Cursor::Text
        });

    let mut stage = el()
        .key(format!("{}-stage", opts.key))
        .grow(1.0)
        .min_w(0.0)
        .h(grid_h)
        .clip_soft(0.0)
        .child(grid_el);

    if snap.cursor.visible && snap.cursor.in_viewport && snap.cursor.row < visible_rows {
        let lit = blink::is_cursor_lit(&opts.key, opts.focused, snap.cursor.blinking);
        stage = stage.child(render_cursor(
            &opts.key,
            &snap,
            metrics.cell_w,
            metrics.cell_h,
            opts.focused,
            lit,
        ));
    }

    let sb_slot = if snap.scrollbar.total > snap.scrollbar.len {
        render_scrollbar::<S>(&opts.key, &term.inner, &snap.scrollbar, grid_h)
    } else {
        el().key(format!("{}-scrollbar-empty", opts.key))
            .w(SCROLLBAR_W)
            .h(grid_h)
    };

    let body = row()
        .key(format!("{}-body", opts.key))
        .w_full()
        .min_w(0.0)
        .h(grid_h)
        .child(stage)
        .child(sb_slot);

    let on_input: Rc<dyn Fn(&mut S, TermInput, &mut Tx)> = Rc::new(on_input);
    let geom = GridGeom {
        cell_w: metrics.cell_w,
        cell_h: metrics.cell_h,
        cols_cap: cols,
        rows_cap: visible_rows,
        fill: opts.fill,
    };

    let inner_key = Rc::clone(&term.inner);
    let key_for_key = opts.key.clone();
    let cb_key = Rc::clone(&on_input);

    let inner_drag = Rc::clone(&term.inner);
    let key_for_drag = opts.key.clone();
    let cb_drag = Rc::clone(&on_input);
    let was_focused = opts.focused;

    let inner_wheel = Rc::clone(&term.inner);
    let cb_wheel = Rc::clone(&on_input);

    let inner_sec = Rc::clone(&term.inner);
    let cb_sec = Rc::clone(&on_input);

    let inner_move = Rc::clone(&term.inner);
    let cb_move = Rc::clone(&on_input);

    let key_for_focus = opts.key.clone();
    let key_for_unmount = opts.key.clone();
    let cb_focus = Rc::clone(&on_input);

    let inner_layout = Rc::clone(&term.inner);
    let cb_layout = Rc::clone(&on_input);
    let fill = opts.fill;
    let min_rows = opts.min_rows.max(1);
    let max_rows = opts.max_rows;
    let cell_w = metrics.cell_w;
    let cell_h = metrics.cell_h;
    let cell_w_px = metrics.cell_w_px;
    let cell_h_px = metrics.cell_h_px;

    let mut container = el()
        .key(opts.key.clone())
        .w_full()
        .min_w(0.0)
        .padding(PAD)
        .radius(crate::theme::radius::MD)
        .fill(bg_color())
        .clip_rounded(crate::theme::radius::MD)
        .cursor(if snap.mouse_tracking {
            Cursor::Default
        } else {
            Cursor::Text
        })
        .focusable(true)
        .pointer_buttons([PointerButton::Middle, PointerButton::Secondary])
        .child(body);

    if opts.fill {
        container = container.h_full().min_h(0.0);
    } else {
        container = container.h(grid_h + PAD * 2.0);
    }

    container
        .on_unmount_any(move |tx: &mut Tx| {
            blink::on_unmount(&key_for_unmount);
            tx.live_only();
        })
        .on_focus_change(move |s: &mut S, focused: bool, tx: &mut Tx| {
            blink::on_focus(&key_for_focus, focused, tx);
            cb_focus(s, TermInput::Focus(focused), tx);
        })
        .on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            handle_key(s, &inner_key, &key_for_key, ev, tx, &cb_key)
        })
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            handle_drag(
                s,
                &inner_drag,
                &key_for_drag,
                geom,
                was_focused,
                d,
                tx,
                &cb_drag,
            );
        })
        .on_wheel(move |s: &mut S, ev: WheelEvent, tx: &mut Tx| {
            handle_wheel(s, &inner_wheel, geom, ev, tx, &cb_wheel)
        })
        .on_secondary_press_local(move |s: &mut S, p: PointerEvent, tx: &mut Tx| {
            handle_secondary_press(s, &inner_sec, geom, p, tx, &cb_sec);
        })
        .on_pointer_move_local(move |s: &mut S, p: PointerEvent, tx: &mut Tx| {
            handle_pointer_move(s, &inner_move, geom, p, tx, &cb_move);
        })
        .on_layout_tx(move |s: &mut S, rect: [f32; 4], tx: &mut Tx| {
            let inner_w = (rect[2] - PAD * 2.0 - SCROLLBAR_W).max(0.0);
            let inner_h = (rect[3] - PAD * 2.0).max(0.0);
            if inner_w < cell_w * 2.0 {
                tx.live_only();
                return;
            }
            let next_cols = ((inner_w / cell_w).floor() as u16).clamp(10, 400);
            let next_rows = {
                let mut inner = inner_layout.borrow_mut();
                inner.sync_cell_px(cell_w_px, cell_h_px);
                let computed_rows = if fill {
                    if inner_h < cell_h {
                        tx.live_only();
                        return;
                    }
                    ((inner_h / cell_h).floor() as u16).clamp(2, 200)
                } else {
                    // Non-fill cells fix PTY height to `max_rows` (or initial rows) so vertical
                    // auto-growth never triggers a resize feedback loop (`TerminalViewer.tsx`).
                    max_rows.unwrap_or(inner.rows).max(min_rows).clamp(2, 200)
                };
                let target = (computed_rows, next_cols);
                let already_matches = inner.last_reported_size == Some(target)
                    || (inner.last_reported_size.is_none()
                        && inner.rows == computed_rows
                        && inner.cols == next_cols);
                if already_matches {
                    inner.last_reported_size = Some(target);
                    tx.live_only();
                    return;
                }
                inner.last_reported_size = Some(target);
                computed_rows
            };
            cb_layout(
                s,
                TermInput::Resize {
                    rows: next_rows,
                    cols: next_cols,
                },
                tx,
            );
        })
}

fn render_cursor(
    key: &str,
    snap: &TerminalSnapshot,
    cell_w: f32,
    cell_h: f32,
    focused: bool,
    lit: bool,
) -> El {
    let x = f32::from(snap.cursor.col) * cell_w;
    let y = f32::from(snap.cursor.row) * cell_h;
    let cur_w = if snap.cursor.wide_tail {
        cell_w * 2.0
    } else {
        cell_w
    };
    let color = snap.cursor_color.to_rune();

    let mut shape = Shape::new();
    if !focused || snap.cursor.shape == CursorShape::HollowBlock {
        if !focused || lit {
            let stroke = color.alpha(0.75);
            shape = shape.stroke_with(
                vec![
                    [0.5, 0.5],
                    [cur_w - 0.5, 0.5],
                    [cur_w - 0.5, cell_h - 0.5],
                    [0.5, cell_h - 0.5],
                ],
                true,
                1.0,
                LineCap::Butt,
                stroke,
            );
        }
    } else if lit {
        match snap.cursor.shape {
            CursorShape::Bar => {
                shape = shape.fill(
                    vec![[0.0, 0.0], [2.0, 0.0], [2.0, cell_h], [0.0, cell_h]],
                    color,
                );
            }
            CursorShape::Underline => {
                let uy = (cell_h - 2.0).max(0.0);
                shape = shape.fill(
                    vec![[0.0, uy], [cur_w, uy], [cur_w, cell_h], [0.0, cell_h]],
                    color,
                );
            }
            CursorShape::Block | CursorShape::HollowBlock => {
                shape = shape.fill(
                    vec![[0.0, 0.0], [cur_w, 0.0], [cur_w, cell_h], [0.0, cell_h]],
                    color.alpha(0.42),
                );
            }
        }
    }

    canvas(shape)
        .key(format!("{key}-cursor"))
        .a11y_hidden()
        .absolute(x, y)
        .size(cur_w, cell_h)
        .instant_changes()
        .transition(Transition::none())
        .inert()
}

fn render_scrollbar<S: 'static>(
    key: &str,
    inner_rc: &Rc<RefCell<TermInner>>,
    sb: &ScrollbarSnapshot,
    track_h: f32,
) -> El {
    let track_h = track_h.max(1.0);
    let total = (sb.total as f32).max(1.0);
    let len = (sb.len as f32).min(total);
    let min_thumb = 20.0_f32.min(track_h);
    let thumb_h = ((len / total) * track_h).clamp(min_thumb, track_h);
    let max_offset = sb.total.saturating_sub(sb.len).max(1) as f32;
    let travel = (track_h - thumb_h).max(0.0);
    let thumb_y = ((sb.offset as f32 / max_offset) * travel).clamp(0.0, travel);
    let max_row = sb.total.saturating_sub(sb.len);

    let inner_sb = Rc::clone(inner_rc);
    el().key(format!("{key}-scrollbar"))
        .w(SCROLLBAR_W)
        .h(track_h)
        .cursor(Cursor::Default)
        .child(
            el().key(format!("{key}-scrollbar-thumb"))
                .absolute(2.0, thumb_y)
                .size(4.0, thumb_h)
                .radius(2.0)
                .fill(scrollbar_thumb_color())
                .hover(scrollbar_thumb_hover_color())
                .hover_motion(INSTANT, INSTANT),
        )
        .on_drag(move |_s: &mut S, d: &mut Drag, tx: &mut Tx| {
            handle_scrollbar_drag(&inner_sb, thumb_h, travel, max_row, d, tx);
        })
}
