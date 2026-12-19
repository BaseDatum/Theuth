//! RunbookBar (Run all, boundary label + `why?` disclosure, progress segments, kernel summary,
//! Promote to note via `CellReplyNoteGet`/`DocCreate`/`CellReplyNoteSet`).
//! Lane: `session-cells`. React source: `crates/desktop/ui/src/components/cells/RunbookBar.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Align, Cursor, Cx, El, LoopSpec, Side, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::session::cells::store::{self, CellViewState};
use crate::theme::{font, radius, text_px, tok, weight};
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, DropdownEntry, DropdownMenuItemProps,
    DropdownMenuProps, button_with, dropdown_menu_item, dropdown_menu_with,
};
use crate::wire::types::{CellRef, KernelPhase};

/// One step in a multi-cell runbook.
#[derive(Clone, Debug)]
pub struct RunbookStep {
    pub cell: CellRef,
    pub title: String,
    pub seen: String,
    pub state: CellViewState,
    pub danger: bool,
    pub stop_reason: Option<String>,
}

/// Frozen seam: render the multi-cell `RunbookBar` for `session_id`.
pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let scope = store::session_scope(session_id);
    let sk = store::scope_key(&scope);
    let mut steps: Vec<RunbookStep> = Vec::new();

    if let Some(slice) = s.session.cells.scopes.get(&sk) {
        for cell_ref in &slice.registered_refs {
            let rk = store::ref_key(cell_ref);
            let st = slice.states.get(&rk);
            let run = slice
                .live_runs
                .get(&rk)
                .or_else(|| st.and_then(|x| x.latest.as_ref()));
            let view_state = store::view_of(st, run, None, false);
            let mut stop_reason = None;
            let mut danger = false;
            if let Some(cs) = st {
                if let Some(err) = cs
                    .problems
                    .iter()
                    .find(|p| p.severity == crate::wire::types::Severity::Error)
                {
                    stop_reason = Some(err.message.clone());
                } else if let Some(d) = &cs.disarmed {
                    stop_reason = Some(d.clone());
                } else if let Some(ch) = cs.chips.iter().find(|c| c.stops_run_all) {
                    danger = true;
                    stop_reason = Some(ch.text.clone());
                }
            }
            steps.push(RunbookStep {
                cell: cell_ref.clone(),
                title: store::label_of(cell_ref),
                seen: st.map(|x| x.digest.clone()).unwrap_or_default(),
                state: view_state,
                danger,
                stop_reason,
            });
        }
    }

    // Fallback to frozen `s.session.cells.runs` (used by `s3-scenes` fixtures).
    if steps.is_empty() {
        for (idx, (k, run)) in s.session.cells.runs.iter().enumerate() {
            let cell_ref = store::chat_cell_ref(session_id, k);
            let st = CellViewState::from_status_str(&run.status);
            let title = if !run.lang.is_empty() {
                format!("{} #{}", store::short_label(&run.lang), idx + 1)
            } else {
                k.clone()
            };
            steps.push(RunbookStep {
                cell: cell_ref,
                title,
                seen: store::digest(&run.run_id),
                state: st,
                danger: false,
                stop_reason: None,
            });
        }
    }

    if steps.is_empty() {
        return el().key(format!("runbook-empty-{session_id}"));
    }

    view_for_steps(
        s,
        cx,
        &format!("runbook-{session_id}"),
        session_id,
        "latest",
        &steps,
    )
}

/// Render a `RunbookBar` for an explicit list of steps (e.g. all runnable cells in one reply).
pub fn view_for_steps(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    session_id: &str,
    entry_id: &str,
    steps: &[RunbookStep],
) -> El {
    let t = tok(cx);
    if steps.is_empty() {
        return el().key(format!("{key}-empty"));
    }

    let scope = store::session_scope(session_id);
    let sk = store::scope_key(&scope);
    let slice = s.session.cells.scopes.get(&sk);

    let total = steps.len();
    let done_count = steps
        .iter()
        .filter(|st| st.state == CellViewState::Done)
        .count();
    let running = steps
        .iter()
        .any(|st| matches!(st.state, CellViewState::Running | CellViewState::Queued));

    // Find first Run-all boundary (danger / invalid / disarmed / lint stops_run_all).
    let boundary = steps
        .iter()
        .find(|st| st.danger || st.stop_reason.is_some() || st.state == CellViewState::Invalid);

    let pass_stop_text = slice
        .and_then(|sl| sl.pass.as_ref())
        .and_then(store::pass_line);

    let run_label = if running {
        "Running…".to_string()
    } else if let Some(b) = boundary {
        format!("Run all · stops before {}", b.title)
    } else {
        "Run all".to_string()
    };

    let why_key = format!("{key}:why");
    let why_open = s.session.cells.disclosed(&why_key, false);
    let has_why = boundary.is_some() || pass_stop_text.is_some();

    let run_pairs: Vec<(CellRef, String)> = steps
        .iter()
        .map(|st| (st.cell.clone(), st.seen.clone()))
        .collect();
    let scope_run = scope.clone();
    let sid_run = session_id.to_string();

    let play_icon = if running {
        icons::loader_2(12.0, t.fg_accent).looping(LoopSpec::rotation(1.0).essential(true))
    } else {
        icons::play(11.0, t.fg_accent)
    };

    let run_all_btn = button_with(
        cx,
        vec![
            play_icon,
            text(run_label)
                .font(text_px(12.0, 16.0, weight::MEDIUM))
                .color(t.fg_accent)
                .truncate()
                .max_w(260.0),
        ],
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
            .key(format!("{key}-run-all"))
            .has_svg(true)
            .disabled(running),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        store::run_all(s, scope_run.clone(), run_pairs.clone(), sid_run.clone());
    });

    // Progress segments (`h-1.5 flex-1 rounded-full`).
    let mut progress_row = row()
        .key(format!("{key}-progress"))
        .items_center()
        .gap(3.0)
        .grow(1.0)
        .min_w(48.0)
        .max_w(160.0);

    for (idx, step) in steps.iter().enumerate() {
        let seg_color = match step.state {
            CellViewState::Done => t.status_success_fg,
            CellViewState::Failed | CellViewState::Invalid => t.status_danger_fg,
            CellViewState::Running | CellViewState::Queued => t.fg_accent,
            CellViewState::Stopped
            | CellViewState::Lost
            | CellViewState::Disarmed
            | CellViewState::Stale => t.status_warning_fg,
            _ if step.danger => t.status_danger_fg.alpha(0.55),
            _ => t.border_strong.alpha(0.65),
        };
        let mut seg = el()
            .key(format!("{key}-seg-{idx}"))
            .h(5.0)
            .grow(1.0)
            .min_w(8.0)
            .radius(radius::FULL)
            .fill(seg_color);
        if matches!(step.state, CellViewState::Running | CellViewState::Queued) {
            seg = seg.looping(LoopSpec::opacity(1.6, 0.0, 0.4, 1.0));
        }
        progress_row = progress_row.child(seg);
    }

    // Kernel summary string (`bash + python · idle`).
    let kernel_summary = kernel_summary_text(s, slice);

    // Overflow `⋯` menu (`Promote to note`, `Refresh`).
    let menu_key = format!("{key}:menu");
    let menu_open = s.ui.is_open(&menu_key);
    let sid_note = session_id.to_string();
    let eid_note = entry_id.to_string();
    let note_title = steps
        .first()
        .map(|st| format!("Runbook: {}", st.title))
        .unwrap_or_else(|| "Runbook".to_string());
    let has_note = s
        .session
        .cells
        .reply_notes
        .contains_key(&format!("{session_id}:{entry_id}"));
    let scope_refresh = scope.clone();

    let more_trigger = button_with(
        cx,
        icons::more_horizontal(14.0, t.fg_tertiary),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("{key}-more-btn"))
            .a11y_label("Runbook menu"),
    );

    let more_entries = vec![
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            "promote-note",
            if has_note {
                "Open linked note"
            } else {
                "Promote to note"
            },
            DropdownMenuItemProps::default().icon(icons::file_text(13.0, t.fg_secondary)),
            move |s: &mut State, _tx: &mut Tx| {
                store::open_as_note(s, sid_note.clone(), eid_note.clone(), note_title.clone());
            },
        )),
        DropdownEntry::Separator,
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            "refresh-scope",
            "Refresh cell states",
            DropdownMenuItemProps::default().icon(icons::refresh_cw(13.0, t.fg_secondary)),
            move |s: &mut State, _tx: &mut Tx| {
                store::refresh_scope(s, scope_refresh.clone());
            },
        )),
    ];

    let more_menu = dropdown_menu_with(
        cx,
        menu_key,
        menu_open,
        more_trigger,
        more_entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(172.0)
            .a11y_label("Runbook actions"),
    );

    let mut top_row = row()
        .key(format!("{key}-bar-row"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .child(run_all_btn);

    if has_why {
        let wk = why_key.clone();
        top_row = top_row.child(
            text(if why_open { "hide" } else { "why?" })
                .font(text_px(11.0, 15.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .px(4.0)
                .py(1.0)
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2.alpha(0.5))
                .shrink_by(0.0)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.session.cells.toggle_disclosure(wk.clone(), false);
                }),
        );
    }

    top_row = top_row
        .child(progress_row)
        .child(
            text(format!("{done_count}/{total}"))
                .font(text_px(11.0, 15.0, weight::MEDIUM).family(font::MONO))
                .color(t.fg_tertiary)
                .shrink_by(0.0),
        )
        .child(spacer());

    if !kernel_summary.is_empty() {
        top_row = top_row.child(
            text(kernel_summary)
                .font(text_px(11.0, 15.0, weight::NORMAL).family(font::MONO))
                .color(t.fg_tertiary)
                .truncate()
                .max_w(180.0),
        );
    }

    // Quick "Promote to note" ghost pill beside the overflow menu.
    let sid_btn = session_id.to_string();
    let eid_btn = entry_id.to_string();
    let title_btn = steps
        .first()
        .map(|st| format!("Runbook: {}", st.title))
        .unwrap_or_else(|| "Runbook".to_string());
    top_row = top_row
        .child(
            button_with(
                cx,
                vec![
                    icons::file_text(11.0, t.fg_secondary),
                    text(if has_note { "Open note" } else { "Promote to note" })
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                ],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key}-note-btn"))
                    .has_svg(true),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                store::open_as_note(s, sid_btn.clone(), eid_btn.clone(), title_btn.clone());
            }),
        )
        .child(more_menu);

    let mut card = col()
        .key(format!("{key}-bar"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .px(10.0)
        .py(6.0)
        .radius(radius::LG)
        .border(1.0, t.border_subtle)
        .fill(t.bg_layer_1)
        .child(top_row);

    if why_open {
        let mut msg = String::new();
        if let Some(ps) = &pass_stop_text {
            msg.push_str(ps);
        } else if let Some(b) = boundary {
            let reason = b
                .stop_reason
                .as_deref()
                .unwrap_or(if b.danger { "marked danger" } else { "cannot auto-run" });
            msg = format!("Run all stops before \"{}\": {reason}", b.title);
        }
        if !msg.is_empty() {
            card = card.child(
                row()
                    .key(format!("{key}-why-box"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .px(6.0)
                    .py(4.0)
                    .radius(radius::SM)
                    .fill(t.bg_layer_2.alpha(0.4))
                    .child(icons::alert_triangle(12.0, t.status_warning_fg))
                    .child(
                        text(msg)
                            .font(text_px(11.5, 16.0, weight::NORMAL))
                            .color(t.fg_secondary)
                            .wrap()
                            .min_w(0.0),
                    ),
            );
        }
    }

    if let Some(err) = s.session.cells.runbook_error.get(session_id) {
        card = card.child(
            row()
                .key(format!("{key}-err-box"))
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(6.0)
                .py(4.0)
                .radius(radius::SM)
                .border(1.0, t.danger_border.alpha(0.35))
                .fill(t.danger_bg.alpha(0.35))
                .child(icons::alert_triangle(12.0, t.danger))
                .child(
                    text(err.clone())
                        .font(text_px(11.5, 16.0, weight::NORMAL))
                        .color(t.danger)
                        .wrap()
                        .min_w(0.0),
                ),
        );
    }

    card
}

fn kernel_summary_text(s: &State, slice: Option<&store::ScopeSlice>) -> String {
    if let Some(sl) = slice {
        let live = store::live_kernels(&sl.kernels);
        if !live.is_empty() {
            let names: Vec<String> = live.iter().map(|k| store::kernel_name(k)).collect();
            let any_busy = live
                .iter()
                .any(|k| matches!(k.phase, KernelPhase::Busy | KernelPhase::Starting));
            let phase = if any_busy { "busy" } else { "idle" };
            return format!("{} · {phase}", names.join(" + "));
        }
    }
    if !s.session.cells.kernels.is_empty() {
        let names: Vec<String> = s.session.cells.kernels.keys().cloned().collect();
        let any_busy = s
            .session
            .cells
            .kernels
            .values()
            .any(|v| matches!(v.as_str(), "busy" | "running" | "starting"));
        let phase = if any_busy { "busy" } else { "idle" };
        return format!("{} · {phase}", names.join(" + "));
    }
    String::new()
}
