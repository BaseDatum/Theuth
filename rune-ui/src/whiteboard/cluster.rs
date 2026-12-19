//! Floating right-edge tool cluster, ink palette popover, and auto-layout clustering.
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/Cluster.tsx` plus selection auto-layout
//! (`cluster_selection`).

#![allow(dead_code)]

use rune::{Color, Cursor, Cx, El, Side, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::library::router::ViewHost;
use crate::status::NoticeKind;
use crate::theme::{Tok, radius, text_px, text_xs, tok, weight};
use crate::ui::{PopoverProps, popover_with};

use super::model::{CardKind, FrameColour, InkColour};
use super::whiteboard_view::{
    ALL_INK_COLOURS, BoardBg, ChooserKind, board_chrome, close_whiteboard, commit_board_rename,
    do_redo, do_undo, editable_field, export_brief_as_note, fetch_artifacts_for_chooser,
    fit_all_board, get_draft, ink_colour_name, ink_colour_swatch, notify, resolved_board_title,
    set_present_mode, spawn_card, spawn_page_card, swallow_pointer, wb_glass,
    with_board_chrome_mut,
};
use super::{WhiteboardTool, ops, outline_view};

/// Width choices as factors of the active ink tool's base width (`Cluster.tsx::SIZES`).
const INK_SIZES: [(&str, f32, f32); 3] = [
    ("Thin", 0.6, 4.0),
    ("Medium", 1.0, 7.0),
    ("Thick", 1.8, 11.0),
];

fn base_width_for(tool: WhiteboardTool) -> f32 {
    match tool {
        WhiteboardTool::FineLiner => 2.4,
        WhiteboardTool::Marker => 6.0,
        _ => 2.8,
    }
}

// ---------------------------------------------------------------------------
// Frozen seam: Cluster auto-layout
// ---------------------------------------------------------------------------

/// Arrange the currently selected cards into a tidy reading-order grid using `ops::move_cards`.
pub fn cluster_selection(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let moves: Vec<(String, f64, f64)> = {
        let Some(ob) = s.whiteboard.open.get(doc_id) else {
            return;
        };
        let mut selected: Vec<_> = ob
            .selected_cards
            .iter()
            .filter_map(|id| ob.board.cards.get(id))
            .collect();
        if selected.len() < 2 {
            return;
        }
        // Sort in spatial reading order (top-to-bottom, left-to-right)
        selected.sort_by(|a, b| {
            let row_a = (a.y / 80.0).floor();
            let row_b = (b.y / 80.0).floor();
            row_a
                .partial_cmp(&row_b)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
        });

        let origin_x = selected
            .iter()
            .map(|c| c.x)
            .fold(f64::INFINITY, f64::min);
        let origin_y = selected
            .iter()
            .map(|c| c.y)
            .fold(f64::INFINITY, f64::min);
        let cols = (selected.len() as f64).sqrt().ceil().max(1.0) as usize;
        let gap = 24.0;

        let mut col_widths = vec![0.0_f64; cols];
        let num_rows = selected.len().div_ceil(cols);
        let mut row_heights = vec![0.0_f64; num_rows];
        for (i, c) in selected.iter().enumerate() {
            let col_i = i % cols;
            let row_i = i / cols;
            col_widths[col_i] = col_widths[col_i].max(c.w);
            row_heights[row_i] = row_heights[row_i].max(c.h);
        }

        let mut col_x = vec![origin_x; cols];
        for c_i in 1..cols {
            col_x[c_i] = col_x[c_i - 1] + col_widths[c_i - 1] + gap;
        }
        let mut row_y = vec![origin_y; num_rows];
        for r_i in 1..num_rows {
            row_y[r_i] = row_y[r_i - 1] + row_heights[r_i - 1] + gap;
        }

        selected
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let target_x = col_x[i % cols];
                let target_y = row_y[i / cols];
                (c.id.clone(), target_x - c.x, target_y - c.y)
            })
            .collect()
    };

    let count = moves.len();
    for (id, dx, dy) in moves {
        if dx.abs() > 0.5 || dy.abs() > 0.5 {
            ops::move_cards(s, doc_id, &[id], dx, dy, tx);
        }
    }
    notify(
        s,
        NoticeKind::Done,
        format!("Clustered {count} cards"),
        None,
    );
    tx.instant();
}

// ---------------------------------------------------------------------------
// Shared icon button + InkPanel + AddMenu + MoreMenu
// ---------------------------------------------------------------------------

fn dock_icon_btn(
    t: &Tok,
    key: String,
    label: &str,
    active: bool,
    disabled: bool,
    icon: El,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let mut btn = el()
        .key(key)
        .role("button")
        .label(label.to_string())
        .size(44.0, 44.0)
        .radius(14.0)
        .center()
        .fill(if active {
            t.primary.alpha(0.16)
        } else {
            Color::TRANSPARENT
        })
        .opacity(if disabled { 0.35 } else { 1.0 })
        .child(icon);

    if !disabled {
        btn = btn
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_fill(if active {
                t.primary.alpha(0.22)
            } else {
                t.accent.alpha(0.55)
            })
            .on_press(on_press);
    }
    btn
}

fn tool_label(tool: WhiteboardTool) -> &'static str {
    match tool {
        WhiteboardTool::Select => "Select",
        WhiteboardTool::Hand => "Hand",
        WhiteboardTool::Lasso => "Select",
        WhiteboardTool::Pen => "Pen",
        WhiteboardTool::FineLiner => "Fine liner",
        WhiteboardTool::Marker => "Marker",
        WhiteboardTool::Eraser => "Eraser",
        WhiteboardTool::Frame => "Frame",
        WhiteboardTool::Link => "Link",
    }
}

fn tool_icon(tool: WhiteboardTool, size: f32, col_fg: Color) -> El {
    match tool {
        WhiteboardTool::Select => icons::mouse_pointer_2(size, col_fg),
        WhiteboardTool::Hand => icons::hand(size, col_fg),
        WhiteboardTool::Lasso => icons::lasso_select(size, col_fg),
        WhiteboardTool::Pen => icons::pen(size, col_fg),
        WhiteboardTool::FineLiner => icons::spline(size, col_fg),
        WhiteboardTool::Marker => icons::highlighter(size, col_fg),
        WhiteboardTool::Eraser => icons::eraser(size, col_fg),
        WhiteboardTool::Frame => icons::frame(size, col_fg),
        WhiteboardTool::Link => icons::spline(size, col_fg),
    }
}

/// Ink colour + stroke width + ink tool selector panel (`Cluster.tsx::InkPanel`).
/// Exact tools: Hand · Pen · Fine liner · Marker · Eraser; widths: Thin · Medium · Thick.
pub(crate) fn ink_panel_content(s: &State, cx: &Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    let (active_tool, active_colour, active_size) = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|o| (o.tool, o.ink_colour, o.ink_size))
        .unwrap_or((WhiteboardTool::Select, InkColour::Ink, 2.8));

    let current_base = base_width_for(active_tool);
    let current_k = if active_size > 0.1 {
        active_size / current_base
    } else {
        1.0
    };
    let active_size_idx = INK_SIZES
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            (a.1 - current_k)
                .abs()
                .partial_cmp(&(b.1 - current_k).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(i, _)| i)
        .unwrap_or(1);
    let active_k = INK_SIZES[active_size_idx].1;

    let ink_tools = [
        (WhiteboardTool::Hand, "Hand"),
        (WhiteboardTool::Pen, "Pen"),
        (WhiteboardTool::FineLiner, "Fine liner"),
        (WhiteboardTool::Marker, "Marker"),
        (WhiteboardTool::Eraser, "Eraser"),
    ];

    let mut tools_row = row().w_full().items_center().gap(4.0);
    for (tool, lbl) in ink_tools {
        let is_on = active_tool == tool;
        let id_t = doc_id.to_string();
        let next_w = base_width_for(tool) * active_k;
        tools_row = tools_row.child(dock_icon_btn(
            t,
            format!("wb/{doc_id}/ink-panel/tool/{lbl}"),
            lbl,
            is_on,
            false,
            tool_icon(
                tool,
                18.0,
                if is_on { t.fg_accent } else { t.fg_secondary },
            ),
            move |s: &mut State, tx: &mut Tx| {
                if let Some(ob) = s.whiteboard.open.get_mut(&id_t) {
                    ob.tool = tool;
                    if matches!(
                        tool,
                        WhiteboardTool::Pen
                            | WhiteboardTool::FineLiner
                            | WhiteboardTool::Marker
                    ) {
                        ob.ink_size = next_w;
                    }
                }
                tx.instant();
            },
        ));
    }

    // 6 InkColour swatches
    let mut swatches = row().w_full().items_center().gap(4.0).px(4.0);
    for col_val in ALL_INK_COLOURS {
        let is_on = active_colour == col_val;
        let sw = ink_colour_swatch(t, col_val);
        let id_c = doc_id.to_string();
        let aria = if col_val == InkColour::Ink {
            "Ink (black or white with the theme)"
        } else {
            ink_colour_name(col_val)
        };
        swatches = swatches.child(
            el()
                .key(format!("wb/{doc_id}/ink-col/{}", ink_colour_name(col_val)))
                .role("button")
                .label(aria)
                .size(32.0, 32.0)
                .radius(radius::FULL)
                .center()
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if let Some(ob) = s.whiteboard.open.get_mut(&id_c) {
                        ob.ink_colour = col_val;
                        if !matches!(
                            ob.tool,
                            WhiteboardTool::Pen
                                | WhiteboardTool::FineLiner
                                | WhiteboardTool::Marker
                        ) {
                            ob.tool = WhiteboardTool::Pen;
                        }
                    }
                    tx.instant();
                })
                .child(
                    el()
                        .size(22.0, 22.0)
                        .radius(radius::FULL)
                        .fill(sw)
                        .border(
                            if is_on { 2.0 } else { 1.0 },
                            if is_on { t.fg_accent } else { t.border_subtle },
                        ),
                ),
        );
    }

    // 3 width choices: Thin · Medium · Thick
    let mut widths = row().w_full().items_center().gap(6.0).px(4.0);
    for (idx, (lbl, k, dot_d)) in INK_SIZES.iter().copied().enumerate() {
        let is_on = idx == active_size_idx;
        let id_w = doc_id.to_string();
        widths = widths.child(
            el()
                .key(format!("wb/{doc_id}/ink-w/{lbl}"))
                .role("button")
                .label(lbl)
                .size(34.0, 34.0)
                .radius(radius::FULL)
                .center()
                .border(
                    if is_on { 2.0 } else { 0.0 },
                    if is_on { t.fg_accent } else { Color::TRANSPARENT },
                )
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .hover_fill(t.accent.alpha(0.55))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if let Some(ob) = s.whiteboard.open.get_mut(&id_w) {
                        ob.ink_size = base_width_for(ob.tool) * k;
                    }
                    tx.instant();
                })
                .child(
                    el()
                        .size(dot_d, dot_d)
                        .radius(radius::FULL)
                        .fill(if is_on { t.fg_accent } else { t.fg_primary }),
                ),
        );
    }

    swallow_pointer(
        col()
            .gap(8.0)
            .child(tools_row)
            .child(el().w_full().h(1.0).fill(t.border_subtle))
            .child(swatches)
            .child(widths),
    )
}

/// Exact 11-item Add menu from `Cluster.tsx:92-104`, in that order and with those labels.
fn add_menu_content(cx: &Cx<State>, doc_id: &str, pop_key: &str) -> El {
    let t = tok(cx);
    let pk = pop_key.to_string();

    let item = |id_suffix: &str, label: &str, icon: El, action: Box<dyn Fn(&mut State, &mut Tx)>| {
        let pk_c = pk.clone();
        row()
            .key(format!("wb/{doc_id}/add/{id_suffix}"))
            .role("button")
            .w_full()
            .h(36.0)
            .px(10.0)
            .items_center()
            .gap(10.0)
            .radius(radius::MD)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_fill(t.accent.alpha(0.6))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.close(&pk_c);
                action(s, tx);
            })
            .child(icon)
            .child(
                text(label)
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_primary)
                    .single_line(),
            )
    };

    let d1 = doc_id.to_string();
    let d2 = doc_id.to_string();
    let d3 = doc_id.to_string();
    let d4 = doc_id.to_string();
    let d5 = doc_id.to_string();
    let d6 = doc_id.to_string();
    let d7 = doc_id.to_string();
    let d8 = doc_id.to_string();
    let d9 = doc_id.to_string();
    let d10 = doc_id.to_string();

    swallow_pointer(
        col()
            .w(232.0)
            .gap(2.0)
            .child(item(
                "sticky",
                "Sticky",
                icons::sticky_note(15.0, t.fg_secondary),
                Box::new(move |s, tx| {
                    spawn_card(
                        s,
                        &d1,
                        CardKind::Sticky,
                        "",
                        "",
                        240.0,
                        160.0,
                        Some(FrameColour::Amber),
                        tx,
                    );
                }),
            ))
            .child(item(
                "note",
                "Note",
                icons::file_text(15.0, t.fg_secondary),
                Box::new(move |s, tx| {
                    spawn_page_card(s, &d2, tx);
                }),
            ))
            .child(item(
                "artifact",
                "Artifact from the session",
                icons::presentation(15.0, t.fg_secondary),
                Box::new(move |s, tx| {
                    with_board_chrome_mut(&d3, |c| c.chooser = Some(ChooserKind::Artifact));
                    fetch_artifacts_for_chooser(s, &d3, tx);
                }),
            ))
            .child(item(
                "excerpt",
                "File excerpt",
                icons::file_code(15.0, t.fg_secondary),
                Box::new(move |_s, tx| {
                    with_board_chrome_mut(&d4, |c| c.chooser = Some(ChooserKind::File));
                    tx.instant();
                }),
            ))
            .child(item(
                "diff",
                "Diff of the working tree",
                icons::git_compare(15.0, t.fg_secondary),
                Box::new(move |s, tx| {
                    spawn_card(
                        s,
                        &d5,
                        CardKind::Diff {
                            path: None,
                            base: None,
                            head: None,
                        },
                        "Working tree diff",
                        "",
                        420.0,
                        280.0,
                        None,
                        tx,
                    );
                }),
            ))
            .child(item(
                "terminal",
                "Terminal",
                icons::square_terminal(15.0, t.fg_secondary),
                Box::new(move |_s, tx| {
                    with_board_chrome_mut(&d6, |c| c.chooser = Some(ChooserKind::Terminal));
                    tx.instant();
                }),
            ))
            .child(item(
                "web",
                "Web page",
                icons::globe(15.0, t.fg_secondary),
                Box::new(move |_s, tx| {
                    with_board_chrome_mut(&d7, |c| c.chooser = Some(ChooserKind::Web));
                    tx.instant();
                }),
            ))
            .child(item(
                "image",
                "Image",
                icons::image(15.0, t.fg_secondary),
                Box::new(move |s, tx| {
                    let cid = spawn_card(
                        s,
                        &d8,
                        CardKind::Image {
                            blob_id: None,
                            url: None,
                            caption: String::new(),
                        },
                        "Image",
                        "",
                        340.0,
                        240.0,
                        None,
                        tx,
                    );
                    if let Some(ob) = s.whiteboard.open.get_mut(&d8) {
                        ob.inspector_card = Some(cid);
                    }
                    tx.instant();
                }),
            ))
            .child(item(
                "view",
                "App view…",
                icons::layout_dashboard(15.0, t.fg_secondary),
                Box::new(move |s, tx| {
                    if let Some(ob) = s.whiteboard.open.get_mut(&d9) {
                        ob.view_picker_open = true;
                    }
                    tx.instant();
                }),
            ))
            .child(item(
                "tasks",
                "Tasks…",
                icons::list_todo(15.0, t.fg_secondary),
                Box::new(move |s, tx| {
                    if let Some(ob) = s.whiteboard.open.get_mut(&d10) {
                        ob.tasks_picker_open = true;
                    }
                    tx.instant();
                }),
            ))
            .child(item(
                "clipboard",
                "From clipboard",
                icons::clipboard(15.0, t.fg_secondary),
                Box::new(move |s, tx| {
                    notify(
                        s,
                        NoticeKind::Info,
                        "Press Cmd+V or Ctrl+V on the canvas to paste from clipboard",
                        None,
                    );
                    tx.instant();
                }),
            )),
    )
}

fn more_menu_content(s: &State, cx: &Cx<State>, doc_id: &str, host: &ViewHost, pop_key: &str) -> El {
    let t = tok(cx);
    let ch = board_chrome(doc_id);
    let title = resolved_board_title(s, doc_id);
    let dk = format!("wb/{doc_id}/more-title");
    let draft = {
        let cur = get_draft(&dk);
        if cur.is_empty() { title } else { cur }
    };
    let id_ren = doc_id.to_string();

    // Background radio row (synced through Yjs ops::set_bg)
    let mut bg_row = row().w_full().gap(4.0);
    for bg in [BoardBg::Dots, BoardBg::Paper, BoardBg::Grid, BoardBg::None] {
        let active = ch.background == bg;
        let id_bg = doc_id.to_string();
        bg_row = bg_row.child(
            el()
                .key(format!("wb/{doc_id}/bg/{}", bg.label()))
                .role("button")
                .grow(1.0)
                .h(26.0)
                .radius(radius::SM)
                .center()
                .fill(if active {
                    t.primary.alpha(0.16)
                } else {
                    t.bg_layer_2.alpha(0.5)
                })
                .border(1.0, if active { t.ring } else { t.border_subtle })
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    with_board_chrome_mut(&id_bg, |c| c.background = bg);
                    ops::set_bg(s, &id_bg, bg.to_canvas_bg(), tx);
                    tx.instant();
                })
                .child(
                    text(bg.label())
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(if active { t.fg_accent } else { t.fg_secondary })
                        .single_line(),
                ),
        );
    }

    let toggle_row = |key_s: &str, label: &str, on: bool, on_toggle: Box<dyn Fn(&mut State, &mut Tx)>| {
        row()
            .key(format!("wb/{doc_id}/more/{key_s}"))
            .role("button")
            .w_full()
            .h(28.0)
            .px(6.0)
            .items_center()
            .gap(8.0)
            .radius(radius::SM)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_fill(t.accent.alpha(0.5))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                on_toggle(s, tx);
            })
            .child(
                text(label)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_primary)
                    .grow(1.0)
                    .min_w(0.0)
                    .single_line(),
            )
            .child(
                el()
                    .size(16.0, 16.0)
                    .radius(4.0)
                    .center()
                    .fill(if on { t.primary } else { t.bg_layer_2 })
                    .border(1.0, if on { t.primary } else { t.border_default })
                    .child(if on {
                        icons::check(11.0, t.primary_foreground)
                    } else {
                        el().size(0.0, 0.0)
                    }),
            )
    };

    let d_m1 = doc_id.to_string();
    let d_m2 = doc_id.to_string();
    let d_m3 = doc_id.to_string();
    let d_cp = doc_id.to_string();
    let d_ex = doc_id.to_string();
    let pk_cp = pop_key.to_string();
    let pk_ex = pop_key.to_string();
    let pk_cl = pop_key.to_string();
    let host_cl = host.clone();

    swallow_pointer(
        col()
            .w(248.0)
            .gap(8.0)
            .child(
                text("Title")
                    .font(text_px(10.5, 13.0, weight::SEMIBOLD))
                    .color(t.fg_tertiary),
            )
            .child(editable_field(
                cx,
                dk,
                &draft,
                "Whiteboard title",
                false,
                true,
                None,
                Some(std::rc::Rc::new(
                    move |s: &mut State, val: String, tx: &mut Tx| {
                        commit_board_rename(s, &id_ren, &val, tx);
                    },
                )),
                None,
            ))
            .child(
                text("Background")
                    .font(text_px(10.5, 13.0, weight::SEMIBOLD))
                    .color(t.fg_tertiary),
            )
            .child(bg_row)
            .child(el().w_full().h(1.0).fill(t.border_subtle))
            .child(toggle_row(
                "marks",
                "Show answered marks",
                ch.show_answered_marks,
                Box::new(move |_s, tx| {
                    with_board_chrome_mut(&d_m1, |c| c.show_answered_marks = !c.show_answered_marks);
                    tx.instant();
                }),
            ))
            .child(toggle_row(
                "keep-open",
                "Keep controls open",
                ch.keep_controls_open,
                Box::new(move |_s, tx| {
                    with_board_chrome_mut(&d_m2, |c| c.keep_controls_open = !c.keep_controls_open);
                    tx.instant();
                }),
            ))
            .child(toggle_row(
                "finger-ink",
                "Draw with finger",
                ch.finger_ink,
                Box::new(move |_s, tx| {
                    with_board_chrome_mut(&d_m3, |c| c.finger_ink = !c.finger_ink);
                    tx.instant();
                }),
            ))
            .child(el().w_full().h(1.0).fill(t.border_subtle))
            .child(
                row()
                    .key(format!("wb/{doc_id}/more/copy-outline"))
                    .role("button")
                    .w_full()
                    .h(28.0)
                    .px(6.0)
                    .items_center()
                    .gap(8.0)
                    .radius(radius::SM)
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.accent.alpha(0.55))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.close(&pk_cp);
                        let t_str = resolved_board_title(s, &d_cp);
                        let md = s
                            .whiteboard
                            .open
                            .get(&d_cp)
                            .map(|o| outline_view::outline_text(&o.board, &t_str))
                            .unwrap_or_default();
                        tx.copy(md);
                        notify(s, NoticeKind::Done, "Outline copied", None);
                        tx.instant();
                    })
                    .child(icons::copy(13.0, t.fg_secondary))
                    .child(
                        text("Copy outline")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_primary),
                    ),
            )
            .child(
                row()
                    .key(format!("wb/{doc_id}/more/export"))
                    .role("button")
                    .w_full()
                    .h(28.0)
                    .px(6.0)
                    .items_center()
                    .gap(8.0)
                    .radius(radius::SM)
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.accent.alpha(0.55))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.close(&pk_ex);
                        export_brief_as_note(s, &d_ex, tx);
                    })
                    .child(icons::file_text(13.0, t.fg_secondary))
                    .child(
                        text("Export as a note")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_primary),
                    ),
            )
            .child(
                row()
                    .key(format!("wb/{doc_id}/more/close-wb"))
                    .role("button")
                    .w_full()
                    .h(28.0)
                    .px(6.0)
                    .items_center()
                    .gap(8.0)
                    .radius(radius::SM)
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.danger_bg)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.close(&pk_cl);
                        close_whiteboard(s, &host_cl, tx);
                    })
                    .child(icons::x(13.0, t.danger))
                    .child(
                        text("Close the whiteboard")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.danger),
                    ),
            ),
    )
}

// ---------------------------------------------------------------------------
// Single right-edge vertical glass Cluster (`Cluster.tsx`, 58px wide)
// ---------------------------------------------------------------------------

pub(crate) fn view_cluster(s: &State, cx: &Cx<State>, doc_id: &str, host: &ViewHost) -> El {
    let t = tok(cx);
    let ob = s.whiteboard.open.get(doc_id);
    let ch = board_chrome(doc_id);
    let tool = ob.map(|o| o.tool).unwrap_or(WhiteboardTool::Select);
    let ink_col = ob.map(|o| o.ink_colour).unwrap_or(InkColour::Ink);
    let outline_open = ob.is_some_and(|o| o.outline_open);
    let can_undo = ob.is_some_and(|o| o.undo_stack.can_undo());
    let can_redo = ob.is_some_and(|o| o.undo_stack.can_redo());

    // 1. Ink popover trigger
    let ink_key = format!("wb/{doc_id}/cluster-ink");
    let ink_open = s.ui.is_open(&ink_key);
    let ik_trig = ink_key.clone();
    let is_ink_active = matches!(
        tool,
        WhiteboardTool::Hand
            | WhiteboardTool::Pen
            | WhiteboardTool::FineLiner
            | WhiteboardTool::Marker
            | WhiteboardTool::Eraser
    );
    let ink_face_tool = if is_ink_active {
        tool
    } else {
        WhiteboardTool::Pen
    };
    let ink_trigger = dock_icon_btn(
        t,
        format!("{ink_key}/trig"),
        &format!("Ink tools: {}", tool_label(ink_face_tool)),
        is_ink_active,
        false,
        col()
            .center()
            .gap(2.0)
            .child(tool_icon(
                ink_face_tool,
                18.0,
                if is_ink_active {
                    t.fg_accent
                } else {
                    t.fg_secondary
                },
            ))
            .child(
                el()
                    .w(14.0)
                    .h(2.5)
                    .radius(radius::FULL)
                    .fill(ink_colour_swatch(t, ink_col)),
            ),
        move |s: &mut State, tx: &mut Tx| {
            s.ui.toggle(&ik_trig);
            tx.instant();
        },
    );
    let ink_pop = popover_with(
        cx,
        ink_key,
        ink_open,
        ink_trigger,
        ink_panel_content(s, cx, doc_id),
        PopoverProps::default()
            .side(Side::Left)
            .side_offset(10.0)
            .padding(10.0)
            .wire_trigger_toggle(false),
    );

    // 2. + Add menu popover
    let add_key = format!("wb/{doc_id}/cluster-add");
    let add_open = s.ui.is_open(&add_key);
    let ak_trig = add_key.clone();
    let add_trigger = dock_icon_btn(
        t,
        format!("{add_key}/trig"),
        "Add card",
        add_open,
        false,
        icons::plus(18.0, if add_open { t.fg_accent } else { t.fg_secondary }),
        move |s: &mut State, tx: &mut Tx| {
            s.ui.toggle(&ak_trig);
            tx.instant();
        },
    );
    let add_pop = popover_with(
        cx,
        add_key.clone(),
        add_open,
        add_trigger,
        add_menu_content(cx, doc_id, &add_key),
        PopoverProps::default()
            .side(Side::Left)
            .side_offset(10.0)
            .padding(6.0)
            .wire_trigger_toggle(false),
    );

    // 3. Link mode
    let id_lnk = doc_id.to_string();
    let link_btn = dock_icon_btn(
        t,
        format!("wb/{doc_id}/cluster/link"),
        "Link mode",
        tool == WhiteboardTool::Link,
        false,
        icons::spline(
            18.0,
            if tool == WhiteboardTool::Link {
                t.fg_accent
            } else {
                t.fg_secondary
            },
        ),
        move |s: &mut State, tx: &mut Tx| {
            if let Some(o) = s.whiteboard.open.get_mut(&id_lnk) {
                o.tool = if o.tool == WhiteboardTool::Link {
                    WhiteboardTool::Select
                } else {
                    WhiteboardTool::Link
                };
            }
            tx.instant();
        },
    );

    // 4. Frame mode
    let id_frm = doc_id.to_string();
    let frame_btn = dock_icon_btn(
        t,
        format!("wb/{doc_id}/cluster/frame"),
        "Frame",
        tool == WhiteboardTool::Frame,
        false,
        icons::frame(
            18.0,
            if tool == WhiteboardTool::Frame {
                t.fg_accent
            } else {
                t.fg_secondary
            },
        ),
        move |s: &mut State, tx: &mut Tx| {
            if let Some(o) = s.whiteboard.open.get_mut(&id_frm) {
                o.tool = if o.tool == WhiteboardTool::Frame {
                    WhiteboardTool::Select
                } else {
                    WhiteboardTool::Frame
                };
            }
            tx.instant();
        },
    );

    // 5. Select (Lasso)
    let id_sel = doc_id.to_string();
    let sel_btn = dock_icon_btn(
        t,
        format!("wb/{doc_id}/cluster/select"),
        "Select",
        tool == WhiteboardTool::Lasso,
        false,
        icons::lasso_select(
            18.0,
            if tool == WhiteboardTool::Lasso {
                t.fg_accent
            } else {
                t.fg_secondary
            },
        ),
        move |s: &mut State, tx: &mut Tx| {
            if let Some(o) = s.whiteboard.open.get_mut(&id_sel) {
                o.tool = if o.tool == WhiteboardTool::Lasso {
                    WhiteboardTool::Select
                } else {
                    WhiteboardTool::Lasso
                };
            }
            tx.instant();
        },
    );

    // 6. Fit · Outline view · Present (Shift+P) · Follow the agent · Undo · Redo · More
    let id_fit = doc_id.to_string();
    let fit_btn = dock_icon_btn(
        t,
        format!("wb/{doc_id}/cluster/fit"),
        "Fit",
        false,
        false,
        icons::scan(18.0, t.fg_secondary),
        move |s: &mut State, tx: &mut Tx| {
            if let Some(o) = s.whiteboard.open.get_mut(&id_fit) {
                fit_all_board(o, &id_fit);
            }
            tx.instant();
        },
    );

    let id_out = doc_id.to_string();
    let out_btn = dock_icon_btn(
        t,
        format!("wb/{doc_id}/cluster/outline"),
        "Outline view",
        outline_open,
        false,
        icons::list_tree(
            18.0,
            if outline_open {
                t.fg_accent
            } else {
                t.fg_secondary
            },
        ),
        move |s: &mut State, tx: &mut Tx| {
            if let Some(o) = s.whiteboard.open.get_mut(&id_out) {
                o.outline_open = !o.outline_open;
            }
            tx.instant();
        },
    );

    let id_pres = doc_id.to_string();
    let present_btn = dock_icon_btn(
        t,
        format!("wb/{doc_id}/cluster/present"),
        "Present (Shift+P)",
        false,
        false,
        icons::presentation(18.0, t.fg_secondary),
        move |_s: &mut State, tx: &mut Tx| {
            set_present_mode(&id_pres, true);
            tx.instant();
        },
    );

    let id_fol = doc_id.to_string();
    let follow_btn = dock_icon_btn(
        t,
        format!("wb/{doc_id}/cluster/follow"),
        "Follow the agent",
        ch.follow_agent,
        false,
        icons::crosshair(
            18.0,
            if ch.follow_agent {
                t.fg_accent
            } else {
                t.fg_secondary
            },
        ),
        move |_s: &mut State, tx: &mut Tx| {
            with_board_chrome_mut(&id_fol, |c| c.follow_agent = !c.follow_agent);
            tx.instant();
        },
    );

    let id_un = doc_id.to_string();
    let undo_btn = dock_icon_btn(
        t,
        format!("wb/{doc_id}/cluster/undo"),
        "Undo",
        false,
        !can_undo,
        icons::undo_2(17.0, t.fg_secondary),
        move |s: &mut State, tx: &mut Tx| {
            do_undo(s, &id_un, tx);
        },
    );

    let id_re = doc_id.to_string();
    let redo_btn = dock_icon_btn(
        t,
        format!("wb/{doc_id}/cluster/redo"),
        "Redo",
        false,
        !can_redo,
        icons::redo_2(17.0, t.fg_secondary),
        move |s: &mut State, tx: &mut Tx| {
            do_redo(s, &id_re, tx);
        },
    );

    let more_key = format!("wb/{doc_id}/cluster-more");
    let more_open = s.ui.is_open(&more_key);
    let mk_trig = more_key.clone();
    let more_trigger = dock_icon_btn(
        t,
        format!("{more_key}/trig"),
        "More",
        more_open,
        false,
        icons::ellipsis(18.0, if more_open { t.fg_accent } else { t.fg_secondary }),
        move |s: &mut State, tx: &mut Tx| {
            s.ui.toggle(&mk_trig);
            tx.instant();
        },
    );
    let more_pop = popover_with(
        cx,
        more_key.clone(),
        more_open,
        more_trigger,
        more_menu_content(s, cx, doc_id, host, &more_key),
        PopoverProps::default()
            .side(Side::Left)
            .side_offset(10.0)
            .padding(10.0)
            .wire_trigger_toggle(false),
    );

    let pill = col()
        .key(format!("wb/{doc_id}/cluster"))
        .w(58.0)
        .py(7.0)
        .items_center()
        .gap(3.0)
        .radius(22.0)
        .child(ink_pop)
        .child(add_pop)
        .child(link_btn)
        .child(frame_btn)
        .child(sel_btn)
        .child(el().w(28.0).h(1.0).my(2.0).fill(t.border_subtle))
        .child(fit_btn)
        .child(out_btn)
        .child(present_btn)
        .child(follow_btn)
        .child(undo_btn)
        .child(redo_btn)
        .child(more_pop);

    swallow_pointer(wb_glass(cx, pill)).pin(None, Some(64.0), Some(14.0), None)
}

// ---------------------------------------------------------------------------
// Compact ToolsMenu trigger embedded inside Floating Composer (`Cluster.tsx::ToolsMenu`)
// ---------------------------------------------------------------------------

pub(crate) fn view_tools_menu(s: &State, cx: &Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    let tool = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|o| o.tool)
        .unwrap_or(WhiteboardTool::Select);
    let pop_key = format!("wb/{doc_id}/composer-tools");
    let open = s.ui.is_open(&pop_key);
    let pk = pop_key.clone();

    let trigger = el()
        .key(format!("{pop_key}/trig"))
        .role("button")
        .label(format!("Active tool: {}", tool_label(tool)))
        .size(30.0, 30.0)
        .radius(radius::FULL)
        .center()
        .fill(if open {
            t.primary.alpha(0.16)
        } else {
            t.bg_layer_2.alpha(0.55)
        })
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.6))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.ui.toggle(&pk);
            tx.instant();
        })
        .child(tool_icon(
            tool,
            14.5,
            if open { t.fg_accent } else { t.fg_secondary },
        ));

    popover_with(
        cx,
        pop_key,
        open,
        trigger,
        ink_panel_content(s, cx, doc_id),
        PopoverProps::default()
            .side(Side::Top)
            .side_offset(8.0)
            .padding(10.0)
            .wire_trigger_toggle(false),
    )
}
