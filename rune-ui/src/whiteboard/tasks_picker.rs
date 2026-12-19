//! Tasks picker modal (`TasksPicker.tsx` + `task-cards.ts` blocker-layered layout).
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/TasksPicker.tsx` and
//! `crates/desktop/ui/src/components/whiteboard/task-cards.ts`.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use rune::{Color, Cursor, Cx, El, LoopSpec, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::status::NoticeKind;
use crate::theme::{radius, text_base, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{ButtonSize, ButtonVariant, DialogProps, button, dialog_with};
use crate::wire::methods::TasksList;
use crate::wire::types::{Owner, Task, TaskFilter, TaskState};

use super::model::{Card, CardKind, CardState, Frame, FrameColour, Link, Port};
use super::whiteboard_view::{
    board_chrome, editable_field, focus_box, free_spot, gen_id, get_draft, notify, set_draft,
    with_chrome, with_chrome_mut,
};
use super::ops;

const TASK_CARD_W: f64 = 248.0;
const TASK_CARD_H: f64 = 124.0;
const COL_GAP: f64 = 56.0;
const ROW_GAP: f64 = 24.0;

fn fetch_tasks(s: &mut State, tx: &mut Tx) {
    let busy = with_chrome(|c| c.tasks_loading);
    if busy {
        return;
    }
    with_chrome_mut(|c| {
        c.tasks_loading = true;
        c.tasks_error = None;
    });
    s.rpc
        .call::<TasksList>((TaskFilter::default(),), move |_s, res, tx| {
            with_chrome_mut(|c| {
                c.tasks_loading = false;
                c.tasks_loaded = true;
                match res {
                    Ok(list) => {
                        c.tasks = list;
                        c.tasks_error = None;
                    }
                    Err(err) => {
                        c.tasks_error = Some(err.message);
                    }
                }
            });
            tx.instant();
        });
    tx.instant();
}

fn task_state_label(st: TaskState) -> &'static str {
    match st {
        TaskState::Backlog => "Backlog",
        TaskState::Todo => "Todo",
        TaskState::Doing => "Doing",
        TaskState::Review => "Review",
        TaskState::Blocked => "Blocked",
        TaskState::Done => "Done",
        TaskState::Cancelled => "Cancelled",
    }
}

fn task_owner_label(owner: &Owner) -> String {
    match owner {
        Owner::Agent { name } => name.clone(),
        Owner::User => "You".to_string(),
        Owner::System => "System".to_string(),
    }
}

fn task_state_colour(st: TaskState) -> FrameColour {
    match st {
        TaskState::Done => FrameColour::Green,
        TaskState::Doing => FrameColour::Blue,
        TaskState::Review => FrameColour::Violet,
        TaskState::Blocked => FrameColour::Red,
        TaskState::Todo => FrameColour::Amber,
        TaskState::Backlog | TaskState::Cancelled => FrameColour::Neutral,
    }
}

/// Topological layer assignment by intra-set `blockers` (matching `task-cards.ts::taskLayers`).
fn task_layers(tasks: &[&Task]) -> Vec<Vec<usize>> {
    let id_to_idx: BTreeMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.as_str(), i))
        .collect();
    let n = tasks.len();
    let mut layer = vec![0usize; n];
    // Relax up to n passes to handle chains cleanly even if cyclic
    for _ in 0..n {
        let mut changed = false;
        for (i, t) in tasks.iter().enumerate() {
            for b in &t.blockers {
                if let Some(&bi) = id_to_idx.get(b.as_str())
                    && bi != i
                    && layer[bi] + 1 > layer[i]
                {
                    layer[i] = layer[bi] + 1;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    let max_l = layer.iter().copied().max().unwrap_or(0);
    let mut cols: Vec<Vec<usize>> = vec![Vec::new(); max_l + 1];
    for (i, &l) in layer.iter().enumerate() {
        cols[l].push(i);
    }
    cols
}

/// Place selected tasks on the board with blocker-layered layout, optional enclosing Frame, and blocker Links.
fn place_tasks_on_board(
    s: &mut State,
    doc_id: &str,
    picked: &[Task],
    frame_title: Option<&str>,
    tx: &mut Tx,
) {
    if picked.is_empty() {
        return;
    }
    let refs: Vec<&Task> = picked.iter().collect();
    let layers = task_layers(&refs);
    let num_cols = layers.len().max(1);
    let max_rows = layers.iter().map(Vec::len).max().unwrap_or(1);

    let grid_w = (num_cols as f64) * TASK_CARD_W + ((num_cols.saturating_sub(1)) as f64) * COL_GAP;
    let grid_h = (max_rows as f64) * TASK_CARD_H + ((max_rows.saturating_sub(1)) as f64) * ROW_GAP;
    let use_frame = picked.len() >= 2 || frame_title.is_some();
    let pad_x = if use_frame { 32.0 } else { 0.0 };
    let pad_top = if use_frame { 56.0 } else { 0.0 };
    let pad_bot = if use_frame { 32.0 } else { 0.0 };
    let total_w = grid_w + pad_x * 2.0;
    let total_h = grid_h + pad_top + pad_bot;

    let ch = board_chrome(doc_id);
    let (cw, ch_h) = ch.canvas_size;
    let (origin_x, origin_y, base_z, frame_z) = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|ob| {
            let (fx, fy) = free_spot(&ob.board, ob.viewport, cw, ch_h, total_w, total_h);
            let cz = ob.board.cards.values().map(|c| c.z).max().unwrap_or(0) + 1;
            let fz = ob.board.frames.values().map(|f| f.z).max().unwrap_or(0) + 1;
            (fx, fy, cz, fz)
        })
        .unwrap_or((120.0, 120.0, 1, 1));

    let frame_id = if use_frame {
        let fid = gen_id("frame");
        let title = frame_title
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("Tasks ({})", picked.len()));
        ops::add_frame(
            s,
            doc_id,
            Frame {
                id: fid.clone(),
                title,
                x: origin_x,
                y: origin_y,
                w: total_w,
                h: total_h,
                z: frame_z,
                colour: FrameColour::Violet,
            },
            tx,
        );
        Some(fid)
    } else {
        None
    };

    // Place cards in topological columns
    let mut task_to_card_id: BTreeMap<String, String> = BTreeMap::new();
    let mut placed_card_ids: Vec<String> = Vec::with_capacity(picked.len());
    let mut z_seq = base_z;
    for (col_idx, col_items) in layers.iter().enumerate() {
        for (row_idx, &task_idx) in col_items.iter().enumerate() {
            let task = &picked[task_idx];
            let card_id = gen_id("card");
            let x = origin_x + pad_x + (col_idx as f64) * (TASK_CARD_W + COL_GAP);
            let y = origin_y + pad_top + (row_idx as f64) * (TASK_CARD_H + ROW_GAP);
            let card_title = match &task.key {
                Some(k) if !k.is_empty() => format!("{k} · {}", task.title),
                _ => task.title.clone(),
            };
            let card = Card {
                id: card_id.clone(),
                kind: CardKind::Task {
                    task_id: task.id.clone(),
                },
                x,
                y,
                w: TASK_CARD_W,
                h: TASK_CARD_H,
                z: z_seq,
                title: card_title,
                body: task.brief.clone(),
                colour: Some(task_state_colour(task.state)),
                frame_id: frame_id.clone(),
                state: CardState::Idle,
            };
            z_seq += 1;
            task_to_card_id.insert(task.id.clone(), card_id.clone());
            placed_card_ids.push(card_id);
            ops::add_card(s, doc_id, card, tx);
        }
    }

    // Place blocker links between placed task cards
    for task in picked {
        let Some(to_cid) = task_to_card_id.get(&task.id) else {
            continue;
        };
        for blocker in &task.blockers {
            if let Some(from_cid) = task_to_card_id.get(blocker)
                && from_cid != to_cid
            {
                ops::add_link(
                    s,
                    doc_id,
                    Link {
                        id: gen_id("link"),
                        from_id: from_cid.clone(),
                        from_port: Port::East,
                        to_id: to_cid.clone(),
                        to_port: Port::West,
                        label: Some("blocks".to_string()),
                    },
                    tx,
                );
            }
        }
    }

    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.tasks_picker_open = false;
        ob.selected_cards.clear();
        ob.selected_frames.clear();
        ob.selected_links.clear();
        if let Some(fid) = frame_id {
            ob.selected_frames.insert(fid);
        } else {
            for cid in placed_card_ids {
                ob.selected_cards.insert(cid);
            }
        }
        focus_box(ob, doc_id, origin_x, origin_y, total_w, total_h);
    }

    with_chrome_mut(|c| c.tasks_selected.clear());
    notify(
        s,
        NoticeKind::Done,
        format!(
            "Added {} task{}",
            picked.len(),
            if picked.len() == 1 { "" } else { "s" }
        ),
        None,
    );
    tx.instant();
}

/// Frozen seam: Tasks picker modal (returns `None` when `tasks_picker_open` is false).
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let ob = s.whiteboard.open.get(doc_id)?;
    if !ob.tasks_picker_open {
        return None;
    }

    let t = tok(cx);
    let (tasks, loaded, loading, err, proj_filter, selected_ids) = with_chrome(|c| {
        (
            c.tasks.clone(),
            c.tasks_loaded,
            c.tasks_loading,
            c.tasks_error.clone(),
            c.tasks_project.clone(),
            c.tasks_selected.clone(),
        )
    });

    let search_key = format!("wb/{doc_id}/tasks-search");
    let search_val = get_draft(&search_key);
    let q = search_val.trim().to_lowercase();

    // Unique sorted projects
    let mut projects: Vec<String> = tasks
        .iter()
        .filter_map(|tk| tk.project.as_ref().map(|p| p.trim().to_string()))
        .filter(|p| !p.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    projects.sort();

    let filtered: Vec<&Task> = tasks
        .iter()
        .filter(|tk| {
            if let Some(pf) = &proj_filter {
                tk.project.as_deref() == Some(pf.as_str())
            } else {
                true
            }
        })
        .filter(|tk| {
            if q.is_empty() {
                true
            } else {
                tk.title.to_lowercase().contains(&q)
                    || tk
                        .key
                        .as_deref()
                        .is_some_and(|k| k.to_lowercase().contains(&q))
                    || task_owner_label(&tk.owner).to_lowercase().contains(&q)
            }
        })
        .collect();

    // Project filter pill strip
    let mut proj_bar = row().w_full().items_center().gap(4.0).flex_wrap();
    let all_on = proj_filter.is_none();
    proj_bar = proj_bar.child(
        el()
            .key(format!("wb/{doc_id}/tp/proj/all"))
            .role("button")
            .h(24.0)
            .px(8.0)
            .radius(radius::FULL)
            .center()
            .fill(if all_on {
                t.primary.alpha(0.16)
            } else {
                t.bg_layer_2.alpha(0.6)
            })
            .border(1.0, if all_on { t.ring } else { t.border_subtle })
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .on_press(|_s: &mut State, tx: &mut Tx| {
                with_chrome_mut(|c| c.tasks_project = None);
                tx.instant();
            })
            .child(
                text("All projects")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(if all_on { t.fg_accent } else { t.fg_secondary })
                    .single_line(),
            ),
    );
    for proj in &projects {
        let is_on = proj_filter.as_deref() == Some(proj.as_str());
        let p_set = proj.clone();
        proj_bar = proj_bar.child(
            el()
                .key(format!("wb/{doc_id}/tp/proj/{proj}"))
                .role("button")
                .h(24.0)
                .px(8.0)
                .radius(radius::FULL)
                .center()
                .fill(if is_on {
                    t.primary.alpha(0.16)
                } else {
                    t.bg_layer_2.alpha(0.6)
                })
                .border(1.0, if is_on { t.ring } else { t.border_subtle })
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    with_chrome_mut(|c| c.tasks_project = Some(p_set.clone()));
                    tx.instant();
                })
                .child(
                    text(proj.clone())
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(if is_on { t.fg_accent } else { t.fg_secondary })
                        .single_line(),
                ),
        );
    }

    // Task rows
    let mut rows_col = col().w_full().gap(4.0);
    if loading && !loaded {
        rows_col = rows_col.child(
            row()
                .w_full()
                .py(24.0)
                .center()
                .gap(8.0)
                .child(
                    icons::loader_circle(15.0, t.fg_tertiary)
                        .looping(LoopSpec::rotation(1.0).essential(true)),
                )
                .child(
                    text("Loading tasks…")
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        );
    } else if let Some(err_msg) = err {
        rows_col = rows_col.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .padding(10.0)
                .radius(radius::MD)
                .fill(t.danger_bg)
                .child(
                    text(err_msg)
                        .font(text_xs(weight::NORMAL))
                        .color(t.danger)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                )
                .child(
                    button(cx, "Retry", ButtonVariant::Outline, ButtonSize::Sm).on_press(
                        |s: &mut State, tx: &mut Tx| {
                            fetch_tasks(s, tx);
                        },
                    ),
                ),
        );
    } else if filtered.is_empty() {
        rows_col = rows_col.child(
            text("No matching tasks.")
                .font(text_sm(weight::NORMAL))
                .color(t.fg_tertiary)
                .py(20.0),
        );
    } else {
        for tk in &filtered {
            let tid = tk.id.clone();
            let checked = selected_ids.contains(&tid);
            let tid_tog = tid.clone();
            let key_badge = tk.key.clone().unwrap_or_default();
            let st_lbl = task_state_label(tk.state);
            let owner_lbl = task_owner_label(&tk.owner);

            let mut row_el = row()
                .key(format!("wb/{doc_id}/tp/row/{tid}"))
                .role("button")
                .w_full()
                .min_h(36.0)
                .px(8.0)
                .py(6.0)
                .items_center()
                .gap(8.0)
                .radius(radius::MD)
                .fill(if checked {
                    t.primary.alpha(0.12)
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(t.accent.alpha(0.5))
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    with_chrome_mut(|c| {
                        if !c.tasks_selected.remove(&tid_tog) {
                            c.tasks_selected.insert(tid_tog.clone());
                        }
                    });
                    tx.instant();
                })
                .child(if checked {
                    icons::check_square(14.5, t.fg_accent)
                } else {
                    icons::square(14.5, t.fg_tertiary)
                });

            if !key_badge.is_empty() {
                row_el = row_el.child(
                    text(key_badge)
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.fg_tertiary)
                        .single_line(),
                );
            }

            row_el = row_el
                .child(
                    text(tk.title.clone())
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_primary)
                        .single_line()
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text(owner_lbl)
                        .font(text_px(10.5, 13.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .single_line(),
                )
                .child(
                    el()
                        .px(6.0)
                        .py(1.5)
                        .radius(radius::FULL)
                        .fill(t.bg_layer_2)
                        .child(
                            text(st_lbl)
                                .font(text_px(10.0, 13.0, weight::MEDIUM))
                                .color(t.fg_secondary)
                                .single_line(),
                        ),
                );

            rows_col = rows_col.child(row_el);
        }
    }

    let needs_fetch = !loaded && !loading;
    let d_cancel = doc_id.to_string();
    let d_add = doc_id.to_string();
    let d_all_proj = doc_id.to_string();
    let sel_count = selected_ids.len();

    let mut content = col()
        .w_full()
        .gap(10.0)
        .on_layout_tx(move |s: &mut State, _rect: [f32; 4], tx: &mut Tx| {
            if needs_fetch {
                fetch_tasks(s, tx);
            }
        })
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(icons::list_todo(16.0, t.wb_violet))
                .child(
                    text("Add tasks to whiteboard")
                        .font(text_base(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    button(cx, "Refresh", ButtonVariant::Ghost, ButtonSize::Sm).on_press(
                        |s: &mut State, tx: &mut Tx| {
                            fetch_tasks(s, tx);
                        },
                    ),
                ),
        )
        .child(editable_field(
            cx,
            search_key,
            &search_val,
            "Filter tasks by title, key, or owner…",
            false,
            true,
            None,
            None,
            None,
        ))
        .child(proj_bar);

    // Quick "All of <project>" button when filtered to a single project
    if let Some(pf) = proj_filter.clone()
        && !filtered.is_empty()
    {
        let proj_tasks: Vec<Task> = filtered.iter().map(|&tk| tk.clone()).collect();
        let pf_label = format!("Add all {} tasks in \"{pf}\"", proj_tasks.len());
        content = content.child(
            row()
                .w_full()
                .justify_end()
                .child(
                    button(cx, pf_label, ButtonVariant::Outline, ButtonSize::Sm).on_press(
                        move |s: &mut State, tx: &mut Tx| {
                            place_tasks_on_board(s, &d_all_proj, &proj_tasks, Some(&pf), tx);
                        },
                    ),
                ),
        );
    }

    let picked_tasks: Vec<Task> = tasks
        .iter()
        .filter(|tk| selected_ids.contains(&tk.id))
        .cloned()
        .collect();
    let proj_for_frame = proj_filter;

    content = content
        .child(
            col()
                .key(format!("wb/{doc_id}/tp/scroll"))
                .w_full()
                .max_h(300.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(rows_col),
        )
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .pt(4.0)
                .child(
                    text(format!("{sel_count} selected"))
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    button(cx, "Cancel", ButtonVariant::Ghost, ButtonSize::Sm).on_press(
                        move |s: &mut State, tx: &mut Tx| {
                            if let Some(o) = s.whiteboard.open.get_mut(&d_cancel) {
                                o.tasks_picker_open = false;
                            }
                            with_chrome_mut(|c| c.tasks_selected.clear());
                            tx.instant();
                        },
                    ),
                )
                .child({
                    let lbl = if sel_count == 0 {
                        "Add tasks".to_string()
                    } else if sel_count == 1 {
                        "Add 1 task".to_string()
                    } else {
                        format!("Add {sel_count} tasks")
                    };
                    let mut btn = button(cx, lbl, ButtonVariant::Default, ButtonSize::Sm);
                    if sel_count > 0 {
                        btn = btn.on_press(move |s: &mut State, tx: &mut Tx| {
                            place_tasks_on_board(
                                s,
                                &d_add,
                                &picked_tasks,
                                proj_for_frame.as_deref(),
                                tx,
                            );
                        });
                    } else {
                        btn = btn.opacity(0.45);
                    }
                    btn
                }),
        );

    let d_close = doc_id.to_string();
    Some(dialog_with(
        cx,
        format!("wb/{doc_id}/tasks-picker"),
        true,
        content,
        DialogProps::default()
            .max_width(440.0)
            .padding(18.0)
            .on_close(move |s: &mut State, tx: &mut Tx| {
                if let Some(o) = s.whiteboard.open.get_mut(&d_close) {
                    o.tasks_picker_open = false;
                }
                with_chrome_mut(|c| c.tasks_selected.clear());
                tx.instant();
            }),
    ))
}
