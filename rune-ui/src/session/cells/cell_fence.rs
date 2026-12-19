//! Cell, CellFence, CellEditor (`rune_kit::CodeEditor`), CodeTokens (`rune_kit::CodeView`),
//! GuestCell, ExecutionCount, HistoryMenu, Snippet, and LineConfirm.
//! Lane: `session-cells`.
//! React sources: `crates/desktop/ui/src/components/cells/{Cell,CellFence,CellEditor,CodeTokens,GuestCell,LineConfirm}.tsx`
//! and `vendor/nteract/cell/ExecutionCount.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, LoopSpec, Side, TextEdit, TextStyle, Tx, col, el,
    row, spacer, text,
};
use rune_kit::{CodeEditor, CodeView};

use crate::app::State;
use crate::icons;
use crate::session::cells::store::{
    self, ActiveAsk, CellSpec, CellViewState, GateWarningEntry, Lang, LineGuard, LineMarkKind,
};
use crate::session::cells::{CellRunState, kernel_strip, live_terminal, outputs};
use crate::theme::{font, radius, text_px, text_xs, text_xs_mono, tok, weight};
use crate::theme_kit::kit;
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, DropdownEntry, DropdownMenuItemProps,
    DropdownMenuProps, button_with, dropdown_menu_item, dropdown_menu_with,
};
use crate::wire::types::{
    CellRef, CellRun, CellState, CellsRunMode, CellsRunState, ChipKind, ExitStatus, KernelSpec,
    Severity,
};

/// Frozen seam: render a markdown code fence inside a session transcript message.
///
/// Routes runnable `#|` cells (and fixture-backed cells in `s.session.cells.runs` /
/// `s.session.cells.confirm_line`) to the full interactive `Cell` card; plain code fences render
/// as a static `Snippet` card with Copy and optional `"Make runnable"` (`CellPromote`).
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    lang: &str,
    code: &str,
    session_id: &str,
) -> El {
    let spec = store::cell_of(lang, code);
    let cell_ref = store::chat_cell_ref(session_id, key);
    let rk = store::ref_key(&cell_ref);
    let sk = store::scope_key(&store::session_scope(session_id));

    let engine_state = s
        .session
        .cells
        .scopes
        .get(&sk)
        .and_then(|sl| sl.states.get(&rk));
    let fixture_run = s
        .session
        .cells
        .runs
        .get(key)
        .or_else(|| s.session.cells.runs.get(&rk));
    let has_confirm_fixture = s
        .session
        .cells
        .confirm_line
        .as_ref()
        .is_some_and(|(ck, _)| ck == key || ck == &rk);

    if spec.is_some() || engine_state.is_some() || fixture_run.is_some() || has_confirm_fixture {
        view_cell(
            s,
            cx,
            key,
            lang,
            code,
            session_id,
            spec.as_ref(),
            &cell_ref,
            engine_state,
            fixture_run,
            false,
        )
    } else {
        view_snippet(s, cx, key, lang, code, session_id)
    }
}

/// Read-only guest cell view (`GuestCell.tsx`): no Run / Stop / editor mutation controls,
/// shows language pill, `Guest` badge, bounded `CodeView`, and any existing outputs.
pub fn view_guest_cell(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    lang: &str,
    code: &str,
    session_id: &str,
) -> El {
    let spec = store::cell_of(lang, code);
    let cell_ref = store::chat_cell_ref(session_id, key);
    let rk = store::ref_key(&cell_ref);
    let sk = store::scope_key(&store::session_scope(session_id));
    let engine_state = s
        .session
        .cells
        .scopes
        .get(&sk)
        .and_then(|sl| sl.states.get(&rk));
    let fixture_run = s
        .session
        .cells
        .runs
        .get(key)
        .or_else(|| s.session.cells.runs.get(&rk));

    view_cell(
        s,
        cx,
        key,
        lang,
        code,
        session_id,
        spec.as_ref(),
        &cell_ref,
        engine_state,
        fixture_run,
        true,
    )
}

// ============================================================================
// Plain Code Fence Snippet (`CellFence.tsx` static fallback + `CellPromote`)
// ============================================================================

fn view_snippet(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    lang: &str,
    code: &str,
    session_id: &str,
) -> El {
    let t = tok(cx);
    let k = kit(cx);
    let copy_key = format!("{key}:snippet-copy");
    let copied = s.session.cells.is_copied(&copy_key);
    let copy_payload = store::copy_text(lang, code);
    let ck = copy_key.clone();

    let promotable = !session_id.is_empty() && store::lang_of(lang).is_some();
    let promoting = s.session.cells.promoting.contains(key);
    let display_lang = if lang.trim().is_empty() {
        "text"
    } else {
        lang.trim()
    };

    let mut header = row()
        .key(format!("{key}-snip-hdr"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(10.0)
        .py(5.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_1)
        .child(
            text(display_lang)
                .font(text_px(11.0, 15.0, weight::MEDIUM).family(font::MONO))
                .color(t.fg_tertiary)
                .shrink_by(0.0),
        )
        .child(spacer());

    if promotable {
        let fk = key.to_string();
        let sid = session_id.to_string();
        let body = code.to_string();
        header = header.child(
            button_with(
                cx,
                vec![
                    if promoting {
                        icons::loader_2(11.0, t.fg_accent)
                            .looping(LoopSpec::rotation(1.0).essential(true))
                    } else {
                        icons::play(10.0, t.fg_secondary)
                    },
                    text(if promoting {
                        "Converting…"
                    } else {
                        "Make runnable"
                    })
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
                ],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key}-promote-btn"))
                    .has_svg(true)
                    .disabled(promoting),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                store::promote_fence(s, fk.clone(), sid.clone(), 0, 0, body.clone());
            }),
        );
    }

    header = header.child(
        button_with(
            cx,
            vec![
                if copied {
                    icons::check(12.0, t.status_success_fg)
                } else {
                    icons::copy(12.0, t.fg_tertiary)
                },
                text(if copied { "Copied" } else { "Copy" })
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(if copied {
                        t.status_success_fg
                    } else {
                        t.fg_secondary
                    }),
            ],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("{key}-snip-copy-btn"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            tx.copy(copy_payload.clone());
            s.session.cells.mark_copied(ck.clone());
        }),
    );

    let code_style = TextStyle::new(12.5, weight::NORMAL)
        .lh(19.0)
        .family(font::MONO);
    let mut code_view = CodeView::new(code)
        .style(code_style)
        .line_numbers(true)
        .wrap(false)
        .selectable(true)
        .plain()
        .pad_y(8.0);
    if !lang.trim().is_empty() {
        code_view = code_view.language(lang.trim());
    }

    col()
        .key(format!("{key}-snippet"))
        .w_full()
        .min_w(0.0)
        .radius(radius::LG)
        .border(1.0, t.border_subtle)
        .fill(t.card)
        .clip_rounded(radius::LG)
        .child(header)
        .child(
            col()
                .key(format!("{key}-snip-body"))
                .w_full()
                .min_w(0.0)
                .child(code_view.build(&k)),
        )
}

// ============================================================================
// Full Interactive Runnable Cell (`Cell.tsx` + `CellEditor.tsx` + `LineConfirm.tsx`)
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn view_cell(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    lang: &str,
    raw_code: &str,
    session_id: &str,
    spec: Option<&CellSpec>,
    cell_ref: &CellRef,
    engine_state: Option<&CellState>,
    fixture_run: Option<&CellRunState>,
    guest: bool,
) -> El {
    let t = tok(cx);
    let k = kit(cx);
    let scope = store::session_scope(session_id);
    let sk = store::scope_key(&scope);
    let rk = store::ref_key(cell_ref);
    let slice = s.session.cells.scopes.get(&sk);

    let parsed_lang = spec
        .map(|sp| sp.lang)
        .or_else(|| store::lang_of(lang))
        .or_else(|| fixture_run.and_then(|fr| store::lang_of(&fr.lang)))
        .unwrap_or(Lang::Bash);

    let base_code = spec
        .map(|sp| sp.code.as_str())
        .unwrap_or(raw_code);
    let current_code = s
        .session
        .cells
        .edited_code
        .get(key)
        .map(String::as_str)
        .unwrap_or(base_code);
    let is_edited = s
        .session
        .cells
        .edited_code
        .get(key)
        .is_some_and(|e| e != base_code);

    // Resolve active/displayed run (picked history run > live run > engine latest).
    let picked_id = s.session.cells.picked_run.get(key);
    let picked_run: Option<&CellRun> = picked_id.and_then(|pid| {
        slice
            .and_then(|sl| sl.history.iter().find(|r| &r.id == pid))
            .or_else(|| {
                s.session
                    .cells
                    .run_outputs
                    .get(pid)
                    .and_then(|c| c.data.as_ref().map(|d| &d.run))
            })
    });
    let live_run: Option<&CellRun> = slice
        .and_then(|sl| sl.live_runs.get(&rk))
        .or_else(|| engine_state.and_then(|st| st.latest.as_ref()));
    let active_run: Option<&CellRun> = picked_run.or(live_run);

    let view_state = store::view_of(engine_state, active_run, fixture_run, is_edited);
    let is_running = matches!(view_state, CellViewState::Running | CellViewState::Queued);
    let is_danger = spec.is_some_and(|sp| sp.options.danger);
    let is_private = spec.is_some_and(|sp| sp.options.private)
        || active_run.is_some_and(|r| r.private);
    let title = store::title_of(spec, lang, key);
    let lang_badge = parsed_lang.short_label();

    let run_id_str = active_run
        .map(|r| r.id.as_str())
        .or_else(|| fixture_run.map(|fr| fr.run_id.as_str()))
        .unwrap_or("");

    // Folded disclosure (defaults to `#| folded` header option).
    let fold_key = format!("{key}:folded");
    let default_folded = spec.is_some_and(|sp| sp.options.folded);
    let folded = s.session.cells.disclosed(&fold_key, default_folded);

    // Raw `#|` header visibility toggle.
    let raw_hdr_key = format!("{key}:raw-hdr");
    let show_raw_hdr = s.session.cells.disclosed(&raw_hdr_key, false);
    let has_raw_hdr = spec.is_some_and(|sp| !sp.options.raw_header_lines.is_empty());

    // Output visibility toggle.
    let hide_out_key = format!("{key}:hide-out");
    let output_hidden = s.session.cells.disclosed(&hide_out_key, false);

    // 5s Stop -> Kill arming check.
    let now_ms = crate::composer_meta::money::now_ms();
    let kill_armed = !run_id_str.is_empty()
        && s.session
            .cells
            .stopped_at_ms
            .get(run_id_str)
            .is_some_and(|&ts| now_ms.saturating_sub(ts) >= 5_000);

    // Live elapsed timer when running.
    let elapsed_secs: Option<u64> = if is_running {
        active_run
            .and_then(|r| r.started_ms.or(Some(r.queued_ms)))
            .map(|start| {
                let s_u64 = start.max(0) as u64;
                now_ms.saturating_sub(s_u64) / 1_000
            })
            .or_else(|| fixture_run.and_then(|fr| fr.duration_ms.map(|ms| ms / 1000)))
            .or(Some(0))
    } else {
        None
    };

    // Execution count from execute_result or history length.
    let exec_count: Option<u32> = s
        .session
        .cells
        .run_outputs
        .get(run_id_str)
        .and_then(|c| c.data.as_ref())
        .and_then(|d| {
            d.outputs.iter().find_map(|o| match o {
                crate::wire::types::CellOutput::ExecuteResult {
                    execution_count, ..
                } => Some(*execution_count),
                _ => None,
            })
        })
        .or_else(|| {
            if matches!(
                view_state,
                CellViewState::Done | CellViewState::Failed | CellViewState::Stopped
            ) {
                Some(1)
            } else {
                None
            }
        });

    let card_border = if is_danger {
        t.danger_border.alpha(0.45)
    } else if matches!(view_state, CellViewState::Failed | CellViewState::Invalid) {
        t.danger_border.alpha(0.35)
    } else if is_running {
        t.fg_accent.alpha(0.50)
    } else {
        t.border_subtle
    };

    let card_width = cx
        .layout_size(&format!("{key}-cell-card"))
        .map(|[w, _]| w)
        .unwrap_or(0.0);
    let run_cols = live_terminal::estimate_cell_cols(card_width);

    // ---- Folded compact card ----
    if folded {
        let fk = fold_key.clone();
        let mut frow = row()
            .key(format!("{key}-folded"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(10.0)
            .py(7.0)
            .radius(radius::LG)
            .border(1.0, card_border)
            .fill(t.bg_layer_1)
            .child(state_dot(cx, view_state))
            .child(lang_pill(cx, lang_badge))
            .child(
                text(title.clone())
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_primary)
                    .truncate()
                    .min_w(0.0),
            );
        if !guest && !session_id.is_empty() {
            let sc_m = scope.clone();
            let cr_m = cell_ref.clone();
            frow = frow.on_mount(move |s: &mut State, _tx: &mut Tx| {
                store::register_and_refresh(s, sc_m.clone(), vec![cr_m.clone()]);
            });
        }
        if is_danger {
            frow = frow.child(danger_badge(cx));
        }
        if let Some(secs) = active_run
            .and_then(|r| r.secs)
            .or_else(|| fixture_run.and_then(|fr| fr.duration_ms.map(|m| m as f64 / 1000.0)))
        {
            frow = frow.child(
                text(store::duration(secs))
                    .font(text_px(11.0, 14.0, weight::NORMAL).family(font::MONO))
                    .color(t.fg_tertiary)
                    .shrink_by(0.0),
            );
        }
        frow = frow
            .child(spacer())
            .child(
                button_with(
                    cx,
                    icons::chevron_right(13.0, t.fg_tertiary),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                        .key(format!("{key}-unfold-btn"))
                        .a11y_label("Expand cell"),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.session.cells.set_disclosure(fk.clone(), false);
                }),
            );
        if !guest {
            frow = frow.child(primary_action_button(
                cx,
                key,
                view_state,
                is_danger,
                kill_armed,
                run_id_str,
                cell_ref,
                raw_code,
                is_edited.then(|| current_code.to_string()),
                run_cols,
            ));
        }
        return frow;
    }

    // ---- Header row ----
    let copy_key = format!("{key}:cell-copy");
    let copied = s.session.cells.is_copied(&copy_key);
    let copy_payload = store::copy_text(lang, current_code);
    let ck = copy_key.clone();

    let mut hdr = row()
        .key(format!("{key}-hdr"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .px(10.0)
        .py(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_1)
        .child(state_dot(cx, view_state))
        .child(lang_pill(cx, lang_badge))
        .child(
            text(title.clone())
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_primary)
                .truncate()
                .min_w(0.0),
        )
        .child(execution_count(cx, exec_count, is_running));

    if guest {
        hdr = hdr.child(meta_pill(cx, "Guest", t.fg_tertiary, t.bg_layer_2.alpha(0.6)));
    }
    if is_danger {
        hdr = hdr.child(danger_badge(cx));
    }
    if is_edited {
        hdr = hdr.child(meta_pill(
            cx,
            "edited",
            t.status_warning_fg,
            t.status_warning_bg,
        ));
    }
    if view_state == CellViewState::Stale {
        hdr = hdr.child(meta_pill(
            cx,
            "stale",
            t.status_warning_fg,
            t.status_warning_bg,
        ));
    }
    if is_private {
        hdr = hdr.child(
            row()
                .items_center()
                .gap(3.0)
                .px(5.0)
                .py(1.0)
                .radius(radius::SM)
                .fill(t.bg_layer_2.alpha(0.55))
                .child(icons::eye_off(10.0, t.fg_tertiary))
                .child(
                    text("private")
                        .font(text_px(10.5, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary),
                ),
        );
    }
    if let Some(secs) = elapsed_secs {
        hdr = hdr.child(
            text(store::clock(secs))
                .font(text_px(11.0, 14.0, weight::MEDIUM).family(font::MONO))
                .color(t.fg_accent)
                .shrink_by(0.0),
        );
    }

    hdr = hdr.child(spacer());

    // Header right actions: Copy, `#|` raw header toggle, Fold, Run/Stop/Kill.
    hdr = hdr.child(
        button_with(
            cx,
            if copied {
                icons::check(12.0, t.status_success_fg)
            } else {
                icons::copy(12.0, t.fg_tertiary)
            },
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("{key}-copy-btn"))
                .a11y_label("Copy cell code"),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            tx.copy(copy_payload.clone());
            s.session.cells.mark_copied(ck.clone());
        }),
    );

    if has_raw_hdr {
        let rhk = raw_hdr_key.clone();
        hdr = hdr.child(
            button_with(
                cx,
                text("#|")
                    .font(text_px(10.5, 14.0, weight::SEMIBOLD).family(font::MONO))
                    .color(if show_raw_hdr {
                        t.fg_accent
                    } else {
                        t.fg_tertiary
                    }),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key}-rawhdr-btn"))
                    .a11y_label("Toggle raw header"),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.session.cells.toggle_disclosure(rhk.clone(), false);
            }),
        );
    }

    let fk2 = fold_key.clone();
    hdr = hdr.child(
        button_with(
            cx,
            icons::chevron_down(13.0, t.fg_tertiary),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("{key}-fold-btn"))
                .a11y_label("Collapse cell"),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.session.cells.set_disclosure(fk2.clone(), true);
        }),
    );

    if !guest {
        hdr = hdr.child(primary_action_button(
            cx,
            key,
            view_state,
            is_danger,
            kill_armed,
            run_id_str,
            cell_ref,
            raw_code,
            is_edited.then(|| current_code.to_string()),
            run_cols,
        ));
    }

    let mut card = col()
        .key(format!("{key}-cell-card"))
        .w_full()
        .min_w(0.0)
        .radius(radius::LG)
        .border(1.0, card_border)
        .fill(t.card)
        .clip_rounded(radius::LG)
        .child(hdr);

    if !guest && !session_id.is_empty() {
        let sc_m = scope.clone();
        let cr_m = cell_ref.clone();
        card = card.on_mount(move |s: &mut State, _tx: &mut Tx| {
            store::register_and_refresh(s, sc_m.clone(), vec![cr_m.clone()]);
        });
    }

    // Mod+. stops (or kills once armed) a running cell (`Cell.tsx` lines 761-767).
    if !guest && is_running && !run_id_str.is_empty() {
        let rid_stop = run_id_str.to_string();
        card = card.on_key_preview(move |s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
            let is_mod_dot = ev.is_command('.')
                || (matches!(&ev.key, Key::Text(ch) if ch == ".")
                    && (ev.mods.cmd || ev.mods.ctrl)
                    && !ev.mods.alt);
            if is_mod_dot {
                store::stop_cell(s, rid_stop.clone(), kill_armed);
                return true;
            }
            false
        });
    }

    // ---- Secondary metadata chips row (cwd, interpreter, host, name, after, expect, lint chips) ----
    let chips_el = view_meta_chips(cx, key, spec, engine_state, active_run);
    if let Some(ch) = chips_el {
        card = card.child(ch);
    }

    // ---- Compact KernelStrip (interpreter selector, status dot, restart/close) ----
    if !guest {
        let ks = kernel_strip::view(
            s,
            cx,
            &format!("{key}-ks"),
            parsed_lang.as_str(),
            session_id,
        );
        card = card.child(ks);
    }

    // ---- Notices: validation problems, advisory `after:`, superseded, member_edit, cell error ----
    if let Some(st) = engine_state {
        for (pi, prob) in st.problems.iter().enumerate() {
            let is_err = prob.severity == Severity::Error;
            card = card.child(
                row()
                    .key(format!("{key}-prob-{pi}"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .px(10.0)
                    .py(5.0)
                    .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                    .fill(if is_err {
                        t.danger_bg.alpha(0.45)
                    } else {
                        t.status_warning_bg.alpha(0.55)
                    })
                    .child(icons::alert_triangle(
                        12.0,
                        if is_err {
                            t.danger
                        } else {
                            t.status_warning_fg
                        },
                    ))
                    .child(
                        text(prob.message.clone())
                            .font(text_px(11.5, 16.0, weight::NORMAL))
                            .color(if is_err {
                                t.danger
                            } else {
                                t.status_warning_fg
                            })
                            .wrap()
                            .min_w(0.0),
                    ),
            );
        }

        if let Some(sup) = &st.superseded_by {
            card = card.child(
                row()
                    .key(format!("{key}-superseded"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .px(10.0)
                    .py(5.0)
                    .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                    .fill(t.bg_layer_2.alpha(0.4))
                    .child(icons::history(12.0, t.fg_tertiary))
                    .child(
                        text(format!("Superseded by {}", store::label_of(sup)))
                            .font(text_px(11.5, 16.0, weight::NORMAL))
                            .color(t.fg_secondary)
                            .truncate()
                            .min_w(0.0),
                    ),
            );
        }

        if let Some(mem) = &st.member_edit {
            card = card.child(
                row()
                    .key(format!("{key}-member-edit"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .px(10.0)
                    .py(5.0)
                    .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                    .fill(t.status_warning_bg.alpha(0.45))
                    .child(icons::alert_triangle(12.0, t.status_warning_fg))
                    .child(
                        text(format!("Edited by collaborator ({mem}) since last run"))
                            .font(text_px(11.5, 16.0, weight::NORMAL))
                            .color(t.status_warning_fg)
                            .wrap()
                            .min_w(0.0),
                    ),
            );
        }
    }

    // Advisory `after:` inline confirmation strip ("Run anyway?").
    if !guest && s.session.cells.advisory_confirm.contains(key) {
        let reason = engine_state
            .and_then(|st| st.disarmed.as_deref())
            .unwrap_or("gating cell has not succeeded yet");
        let after_name = spec
            .and_then(|sp| sp.options.after.as_deref())
            .unwrap_or("previous step");
        let ck_cancel = key.to_string();
        let ck_go = key.to_string();
        let cref_go = cell_ref.clone();
        let raw_go = raw_code.to_string();
        let ed_go = is_edited.then(|| current_code.to_string());

        card = card.child(
            row()
                .key(format!("{key}-advisory-confirm"))
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .px(10.0)
                .py(6.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.status_warning_border.alpha(0.4))
                .fill(t.status_warning_bg.alpha(0.6))
                .child(icons::alert_triangle(13.0, t.status_warning_fg))
                .child(
                    text(format!("Waits on after: {after_name} — {reason}"))
                        .font(text_px(11.5, 16.0, weight::MEDIUM))
                        .color(t.status_warning_fg)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    button_with(
                        cx,
                        "Cancel",
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("{key}-adv-cancel")),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.session.cells.advisory_confirm.remove(&ck_cancel);
                    }),
                )
                .child(
                    button_with(
                        cx,
                        "Run anyway",
                        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Xs)
                            .key(format!("{key}-adv-run")),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        store::run_cell(
                            s,
                            ck_go.clone(),
                            cref_go.clone(),
                            &raw_go,
                            CellsRunMode::Cell,
                            ed_go.clone(),
                            Some(true),
                        );
                    }),
                ),
        );
    }

    // Inline `LineConfirm` destructive shell line confirmation strip (`LineConfirm.tsx`).
    if !guest {
        if let Some(ask) = s.session.cells.active_ask.get(key) {
            card = card.child(view_line_confirm(
                cx,
                key,
                ask.line,
                &ask.label,
                &ask.command,
                ask.skip_next,
                cell_ref.clone(),
                raw_code.to_string(),
                ask.mode.clone(),
                is_edited.then(|| current_code.to_string()),
            ));
        } else if let Some((ck_fix, line_num)) = &s.session.cells.confirm_line {
            if ck_fix == key || ck_fix == &rk {
                let label = store::unit_label(current_code, parsed_lang, *line_num);
                let cmd = current_code
                    .lines()
                    .nth(line_num.saturating_sub(1))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let mode = store::unit_mode(current_code, parsed_lang, *line_num);
                let skip = s.session.cells.skip_line_confirm.contains(key);
                card = card.child(view_line_confirm(
                    cx,
                    key,
                    *line_num,
                    &label,
                    &cmd,
                    skip,
                    cell_ref.clone(),
                    raw_code.to_string(),
                    mode,
                    is_edited.then(|| current_code.to_string()),
                ));
            }
        }
    }

    // Transient 5s gate warning if user tried line-run on a disarmed `after:` cell.
    if let Some(warn) = s.session.cells.line_gate_warning.get(key) {
        card = card.child(
            row()
                .key(format!("{key}-gate-warn"))
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(10.0)
                .py(5.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.status_warning_border.alpha(0.35))
                .fill(t.status_warning_bg.alpha(0.5))
                .child(icons::alert_triangle(12.0, t.status_warning_fg))
                .child(
                    text(warn.message.clone())
                        .font(text_px(11.5, 16.0, weight::NORMAL))
                        .color(t.status_warning_fg)
                        .wrap()
                        .min_w(0.0),
                ),
        );
    }

    // Inline RPC error banner.
    if let Some(err) = s.session.cells.cell_errors.get(key) {
        card = card.child(
            row()
                .key(format!("{key}-err-banner"))
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(10.0)
                .py(5.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.danger_border.alpha(0.35))
                .fill(t.danger_bg.alpha(0.45))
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

    // ---- Raw `#|` Header Drawer (`CodeTokens.tsx`) ----
    if has_raw_hdr && show_raw_hdr {
        if let Some(sp) = spec {
            let hdr_src = sp.options.raw_header_lines.join("\n");
            let hdr_style = TextStyle::new(11.5, weight::NORMAL)
                .lh(17.0)
                .family(font::MONO);
            let hdr_view = CodeView::new(&hdr_src)
                .language(parsed_lang.syntax_name())
                .style(hdr_style)
                .line_numbers(false)
                .wrap(false)
                .selectable(true)
                .plain()
                .pad_y(6.0)
                .build(&k);
            card = card.child(
                col()
                    .key(format!("{key}-rawhdr-drawer"))
                    .w_full()
                    .min_w(0.0)
                    .px(10.0)
                    .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                    .fill(t.bg_layer_2.alpha(0.30))
                    .child(hdr_view),
            );
        }
    }

    // ---- Code Body (`CellEditor.tsx`: bounded `CodeEditor` / `GuestCell` `CodeView`) ----
    let code_style = TextStyle::new(12.5, weight::NORMAL)
        .lh(19.0)
        .family(font::MONO);

    if guest {
        let cv = CodeView::new(current_code)
            .language(parsed_lang.syntax_name())
            .style(code_style)
            .line_numbers(true)
            .wrap(false)
            .selectable(true)
            .plain()
            .pad_y(8.0)
            .build(&k);
        card = card.child(
            col()
                .key(format!("{key}-guest-code"))
                .w_full()
                .min_w(0.0)
                .child(cv),
        );
    } else {
        let edit_snap = s
            .session
            .cells
            .editors
            .get(key)
            .cloned()
            .unwrap_or_else(|| TextEdit::new(current_code));
        let editable = !is_running && view_state != CellViewState::Superseded;
        let ck_edit = key.to_string();
        let base_edit = base_code.to_string();
        let ck_change = key.to_string();
        let base_change = base_code.to_string();
        let ck_submit = key.to_string();
        let cref_submit = cell_ref.clone();
        let raw_submit = raw_code.to_string();

        let editor_el = CodeEditor::new(&edit_snap)
            .language(parsed_lang.syntax_name())
            .style(code_style)
            .read_only(!editable)
            .line_numbers(true)
            .wrap(false)
            .plain()
            .pad_y(8.0)
            .max_height(360.0)
            .on_edit_opt(move |s: &mut State| {
                Some(s.session.cells.editor_mut(&ck_edit, &base_edit))
            })
            .on_change(move |s: &mut State, _tx: &mut Tx| {
                if let Some(ed) = s.session.cells.editors.get(&ck_change) {
                    if ed.text == base_change {
                        s.session.cells.edited_code.remove(&ck_change);
                    } else {
                        s.session
                            .cells
                            .edited_code
                            .insert(ck_change.clone(), ed.text.clone());
                    }
                }
            })
            .on_submit(move |s: &mut State, _tx: &mut Tx| {
                if view_state == CellViewState::Disarmed {
                    s.session.cells.advisory_confirm.insert(ck_submit.clone());
                } else if view_state != CellViewState::Invalid {
                    let ed = s.session.cells.edited_code.get(&ck_submit).cloned();
                    store::run_cell_with_size(
                        s,
                        ck_submit.clone(),
                        cref_submit.clone(),
                        &raw_submit,
                        CellsRunMode::Cell,
                        ed,
                        None,
                        Some(live_terminal::CELL_ROWS),
                        Some(run_cols),
                    );
                }
            })
            .build(&k);

        // CRITICAL LAYOUT BOUNDARY (`CONTRACT.md`): `w_full().min_w(0.0)` keeps `CodeEditor`
        // strictly bounded inside the transcript column with horizontal scroll.
        card = card.child(
            col()
                .key(format!("{key}-editor-wrap"))
                .w_full()
                .min_w(0.0)
                .child(editor_el),
        );

        // Per-line run & selection bar (`line-run.ts` + `units.ts`).
        let units = store::command_units(current_code, parsed_lang);
        let has_selection = edit_snap.anchor != edit_snap.focus;
        if !units.is_empty() || has_selection {
            card = card.child(view_line_run_strip(
                s,
                cx,
                key,
                parsed_lang,
                current_code,
                raw_code,
                &edit_snap,
                &units,
                view_state,
                is_danger,
                is_edited,
                cell_ref,
            ));
        }
    }

    // ---- Live `input()` / `getpass()` Prompt Bar ----
    if !guest && is_running {
        if let Some(prompt) = active_run.and_then(|r| r.input.as_ref()) {
            card = card.child(outputs::view_input_line(s, cx, run_id_str, prompt));
        }
    }

    // ---- Outputs Area (live PTY terminal, running notice, or finished outputs) ----
    let run_cache = if !run_id_str.is_empty() {
        s.session.cells.run_outputs.get(run_id_str)
    } else {
        None
    };
    let has_typed_outputs = run_cache
        .and_then(|c| c.data.as_ref())
        .is_some_and(|d| !d.outputs.is_empty());
    let has_fixture_outputs = fixture_run
        .is_some_and(|fr| !fr.outputs.is_empty() || !fr.ansi_output.is_empty());
    let has_any_output = has_typed_outputs || has_fixture_outputs;

    let is_live_shell = !guest
        && picked_run.is_none()
        && !run_id_str.is_empty()
        && active_run.is_some_and(|r| {
            r.state == CellsRunState::Running
                && matches!(r.kernel.spec, KernelSpec::Shell { .. })
        });
    let has_ending_live_term = !guest
        && picked_run.is_none()
        && !run_id_str.is_empty()
        && !has_any_output
        && s.session.cells.live_terms.contains_key(run_id_str);
    let host_elsewhere = engine_state.and_then(|st| st.host.clone());

    if !output_hidden {
        if is_live_shell || has_ending_live_term {
            let live_wrap = col()
                .key(format!("{key}-live-term-wrap"))
                .w_full()
                .min_w(0.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .fill(t.bg_layer_1.alpha(0.55))
                .child(live_terminal::view_live_terminal(
                    s,
                    cx,
                    key,
                    current_code,
                    lang_badge,
                    run_id_str,
                    scope.clone(),
                    host_elsewhere,
                ));
            card = card.child(live_wrap);
        } else if is_running && !has_any_output {
            let status_msg = if view_state == CellViewState::Queued {
                "waiting for the kernel…"
            } else {
                "running…"
            };
            card = card.child(
                row()
                    .key(format!("{key}-running-notice"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .px(10.0)
                    .py(8.0)
                    .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                    .fill(t.bg_layer_1.alpha(0.55))
                    .child(
                        text(status_msg)
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );
        } else if has_any_output {
            let mut out_wrap = col()
                .key(format!("{key}-out-area"))
                .w_full()
                .min_w(0.0)
                .py(6.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .fill(t.bg_layer_1.alpha(0.55));

            if let Some(got) = run_cache.and_then(|c| c.data.as_ref()) {
                if !got.outputs.is_empty() {
                    out_wrap = out_wrap.child(outputs::view_cell_outputs(
                        s,
                        cx,
                        &format!("{key}-out"),
                        run_id_str,
                        &got.outputs,
                        got.total_lines,
                        got.truncated,
                    ));
                }
            } else if let Some(fr) = fixture_run {
                if !fr.ansi_output.is_empty() {
                    out_wrap = out_wrap.child(outputs::view_ansi_block(
                        cx,
                        &format!("{key}-fx-ansi"),
                        &fr.ansi_output,
                        false,
                        Some(280.0),
                    ));
                }
                if !fr.outputs.is_empty() {
                    out_wrap = out_wrap.child(outputs::view_outputs(
                        s,
                        cx,
                        &format!("{key}-fx-out"),
                        &fr.outputs,
                    ));
                }
            }

            card = card.child(out_wrap);
        } else if active_run.is_some() && !is_running {
            if let Some(err) = run_cache.and_then(|c| c.error.as_deref()) {
                card = card.child(
                    row()
                        .key(format!("{key}-out-err"))
                        .w_full()
                        .min_w(0.0)
                        .px(10.0)
                        .py(6.0)
                        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                        .fill(t.bg_layer_1.alpha(0.55))
                        .child(
                            text(err.to_string())
                                .font(text_xs(weight::NORMAL))
                                .color(t.danger)
                                .wrap()
                                .min_w(0.0),
                        ),
                );
            } else if run_cache.is_some_and(|c| c.loading) {
                card = card.child(
                    row()
                        .key(format!("{key}-out-loading"))
                        .w_full()
                        .min_w(0.0)
                        .px(10.0)
                        .py(6.0)
                        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                        .fill(t.bg_layer_1.alpha(0.55))
                        .child(
                            text("loading output…")
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_tertiary),
                        ),
                );
            }
        }
    }

    // ---- Footer Row (exit badge, duration, expect, Ask theuth, Hide/Show output, Copy output, HistoryMenu) ----
    let show_output_toggle = has_any_output || is_live_shell || has_ending_live_term;
    if active_run.is_some() || fixture_run.is_some() || show_output_toggle {
        card = card.child(view_footer(
            s,
            cx,
            key,
            session_id,
            cell_ref,
            active_run,
            fixture_run,
            run_id_str,
            show_output_toggle,
            output_hidden,
            &hide_out_key,
            guest,
        ));
    }

    card
}

// ============================================================================
// Inline `LineConfirm` (`LineConfirm.tsx`)
// ============================================================================

/// Render the inline confirmation strip for destructive shell lines (`LineConfirm.tsx`).
#[allow(clippy::too_many_arguments)]
pub fn view_line_confirm(
    cx: &mut Cx<State>,
    cell_key: &str,
    line: usize,
    label: &str,
    command: &str,
    skip_next: bool,
    cell_ref: CellRef,
    source_text: String,
    mode: CellsRunMode,
    edited: Option<String>,
) -> El {
    let t = tok(cx);
    let ck_skip = cell_key.to_string();
    let ck_cancel = cell_key.to_string();
    let ck_run = cell_key.to_string();

    let display_cmd = if !command.is_empty() {
        format!("L{line}: {command}")
    } else {
        label.to_string()
    };

    col()
        .key(format!("{cell_key}-line-confirm"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .px(10.0)
        .py(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.danger_border.alpha(0.45))
        .fill(t.danger_bg.alpha(0.55))
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .child(icons::alert_triangle(13.0, t.danger))
                .child(
                    text("Confirm destructive line")
                        .font(text_px(11.5, 16.0, weight::SEMIBOLD))
                        .color(t.danger)
                        .shrink_by(0.0),
                )
                .child(
                    text(display_cmd)
                        .font(text_px(11.5, 16.0, weight::NORMAL).family(font::MONO))
                        .color(t.fg_primary)
                        .truncate()
                        .min_w(0.0),
                ),
        )
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .child(
                    row()
                        .key(format!("{cell_key}-lc-skip"))
                        .items_center()
                        .gap(5.0)
                        .cursor(Cursor::Pointer)
                        .child(if skip_next {
                            icons::square_check(13.0, t.danger)
                        } else {
                            icons::square(13.0, t.fg_tertiary)
                        })
                        .child(
                            text("Don't ask again for this cell")
                                .font(text_px(11.0, 15.0, weight::NORMAL))
                                .color(t.fg_secondary),
                        )
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            if let Some(ask) = s.session.cells.active_ask.get_mut(&ck_skip) {
                                ask.skip_next = !ask.skip_next;
                            } else if s.session.cells.skip_line_confirm.contains(&ck_skip) {
                                s.session.cells.skip_line_confirm.remove(&ck_skip);
                            } else {
                                s.session.cells.skip_line_confirm.insert(ck_skip.clone());
                            }
                        }),
                )
                .child(spacer())
                .child(
                    button_with(
                        cx,
                        "Cancel",
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("{cell_key}-lc-cancel")),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.session.cells.active_ask.remove(&ck_cancel);
                        if s.session
                            .cells
                            .confirm_line
                            .as_ref()
                            .is_some_and(|(k, _)| k == &ck_cancel)
                        {
                            s.session.cells.confirm_line = None;
                        }
                    }),
                )
                .child(
                    button_with(
                        cx,
                        vec![
                            icons::play(10.0, t.primary_foreground),
                            text("Run line")
                                .font(text_px(11.0, 14.0, weight::MEDIUM))
                                .color(t.primary_foreground),
                        ],
                        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Xs)
                            .key(format!("{cell_key}-lc-run"))
                            .has_svg(true),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        if let Some(ask) = s.session.cells.active_ask.remove(&ck_run) {
                            if ask.skip_next {
                                s.session.cells.skip_line_confirm.insert(ck_run.clone());
                            }
                        }
                        if s.session
                            .cells
                            .confirm_line
                            .as_ref()
                            .is_some_and(|(k, _)| k == &ck_run)
                        {
                            s.session.cells.confirm_line = None;
                        }
                        store::run_cell(
                            s,
                            ck_run.clone(),
                            cell_ref.clone(),
                            &source_text,
                            mode.clone(),
                            edited.clone(),
                            Some(true),
                        );
                    }),
                ),
        )
}

// ============================================================================
// Sub-components: StateDot, ExecutionCount, Chips, Primary Button, Line-Run Strip, Footer
// ============================================================================

fn state_dot(cx: &Cx<State>, st: CellViewState) -> El {
    let t = tok(cx);
    match st {
        CellViewState::Running | CellViewState::Queued => el()
            .w(7.0)
            .h(7.0)
            .radius(radius::FULL)
            .fill(t.fg_accent)
            .looping(LoopSpec::opacity(1.6, 0.0, 0.35, 1.0))
            .shrink_by(0.0),
        CellViewState::Done | CellViewState::Armed => el()
            .w(7.0)
            .h(7.0)
            .radius(radius::FULL)
            .fill(t.status_success_fg)
            .shrink_by(0.0),
        CellViewState::Failed | CellViewState::Invalid => el()
            .w(7.0)
            .h(7.0)
            .radius(radius::FULL)
            .fill(t.status_danger_fg)
            .shrink_by(0.0),
        CellViewState::Stopped
        | CellViewState::Lost
        | CellViewState::Stale
        | CellViewState::Edited
        | CellViewState::Disarmed => el()
            .w(7.0)
            .h(7.0)
            .radius(radius::FULL)
            .fill(t.status_warning_fg)
            .shrink_by(0.0),
        CellViewState::Superseded => el()
            .w(7.0)
            .h(7.0)
            .radius(radius::FULL)
            .fill(t.fg_tertiary.alpha(0.5))
            .shrink_by(0.0),
        CellViewState::Ready => el()
            .w(7.0)
            .h(7.0)
            .radius(radius::FULL)
            .border(1.5, t.fg_tertiary.alpha(0.65))
            .shrink_by(0.0),
    }
}

fn lang_pill(cx: &Cx<State>, label: &str) -> El {
    let t = tok(cx);
    text(label)
        .font(text_px(10.5, 14.0, weight::SEMIBOLD).family(font::MONO))
        .color(t.fg_secondary)
        .px(5.0)
        .py(1.0)
        .radius(radius::SM)
        .fill(t.bg_layer_2.alpha(0.65))
        .shrink_by(0.0)
}

fn danger_badge(cx: &Cx<State>) -> El {
    let t = tok(cx);
    row()
        .items_center()
        .gap(3.0)
        .px(5.0)
        .py(1.0)
        .radius(radius::SM)
        .fill(t.danger_bg)
        .border(1.0, t.danger_border.alpha(0.35))
        .shrink_by(0.0)
        .child(icons::alert_triangle(10.0, t.danger))
        .child(
            text("danger")
                .font(text_px(10.5, 14.0, weight::SEMIBOLD))
                .color(t.danger),
        )
}

fn meta_pill(cx: &Cx<State>, label: &str, fg: Color, bg: Color) -> El {
    text(label)
        .font(text_px(10.5, 14.0, weight::MEDIUM).family(font::MONO))
        .color(fg)
        .px(5.0)
        .py(1.0)
        .radius(radius::SM)
        .fill(bg)
        .shrink_by(0.0)
}

/// Port of `vendor/nteract/cell/ExecutionCount.tsx`: `[1]`, `[▪]` pulsing, or `[·]` idle.
fn execution_count(cx: &Cx<State>, count: Option<u32>, is_executing: bool) -> El {
    let t = tok(cx);
    let bracket_color = t.fg_tertiary.alpha(0.5);
    let mono = text_px(11.0, 14.0, weight::NORMAL).family(font::MONO);

    let inner = if is_executing {
        el()
            .w(7.0)
            .h(7.0)
            .radius(2.0)
            .fill(t.destructive)
            .looping(LoopSpec::opacity(1.4, 0.0, 0.35, 1.0))
    } else if let Some(n) = count {
        let s = if n > 999 {
            "999".to_string()
        } else {
            n.to_string()
        };
        text(s).font(mono).color(t.fg_tertiary.alpha(0.85))
    } else {
        el()
            .w(5.0)
            .h(5.0)
            .mx(1.0)
            .radius(radius::FULL)
            .fill(t.fg_tertiary.alpha(0.45))
    };

    row()
        .items_center()
        .gap(1.0)
        .shrink_by(0.0)
        .child(text("[").font(mono).color(bracket_color))
        .child(inner)
        .child(text("]").font(mono).color(bracket_color))
}

#[allow(clippy::too_many_arguments)]
fn primary_action_button(
    cx: &mut Cx<State>,
    key: &str,
    view_state: CellViewState,
    is_danger: bool,
    kill_armed: bool,
    run_id: &str,
    cell_ref: &CellRef,
    raw_code: &str,
    edited: Option<String>,
    run_cols: u16,
) -> El {
    let t = tok(cx);

    if view_state == CellViewState::Invalid {
        return button_with(
            cx,
            "Invalid",
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("{key}-invalid-btn"))
                .disabled(true),
        );
    }

    if matches!(view_state, CellViewState::Running | CellViewState::Queued) {
        let rid = run_id.to_string();
        if kill_armed {
            return button_with(
                cx,
                vec![
                    icons::x(11.0, t.primary_foreground),
                    text("Kill")
                        .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                        .color(t.primary_foreground),
                ],
                ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Xs)
                    .key(format!("{key}-kill-btn"))
                    .has_svg(true),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                store::stop_cell(s, rid.clone(), true);
            });
        }
        return button_with(
            cx,
            vec![
                icons::square(10.0, t.danger),
                text("Stop")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.danger),
            ],
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("{key}-stop-btn"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            store::stop_cell(s, rid.clone(), false);
        });
    }

    if view_state == CellViewState::Disarmed {
        let ck = key.to_string();
        return button_with(
            cx,
            vec![
                icons::play(10.0, t.status_warning_fg),
                text("Run anyway")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.status_warning_fg),
            ],
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("{key}-run-anyway-btn"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.session.cells.advisory_confirm.insert(ck.clone());
        });
    }

    let ck = key.to_string();
    let cref = cell_ref.clone();
    let raw = raw_code.to_string();
    let variant = if is_danger {
        ButtonVariant::Destructive
    } else {
        ButtonVariant::Default
    };
    let ink = t.primary_foreground;

    button_with(
        cx,
        vec![
            icons::play(10.0, ink),
            text("Run")
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(ink),
        ],
        ButtonProps::new(variant, ButtonSize::Xs)
            .key(format!("{key}-run-btn"))
            .has_svg(true),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        store::run_cell_with_size(
            s,
            ck.clone(),
            cref.clone(),
            &raw,
            CellsRunMode::Cell,
            edited.clone(),
            None,
            Some(live_terminal::CELL_ROWS),
            Some(run_cols),
        );
    })
}

fn view_meta_chips(
    cx: &Cx<State>,
    key: &str,
    spec: Option<&CellSpec>,
    engine_state: Option<&CellState>,
    active_run: Option<&CellRun>,
) -> Option<El> {
    let t = tok(cx);
    let mut chips: Vec<El> = Vec::new();

    if let Some(interp) = engine_state.and_then(|st| st.interpreter.as_ref()) {
        chips.push(meta_pill(
            cx,
            &store::interpreter_text(interp),
            t.fg_secondary,
            t.bg_layer_2.alpha(0.5),
        ));
    } else if let Some(sp) = spec {
        if let Some(py) = &sp.options.python {
            let label = match py {
                store::PythonChoice::Auto => "python: auto".to_string(),
                store::PythonChoice::Monty => "monty".to_string(),
                store::PythonChoice::Path(p) => store::middle_ellipsis(p, 24),
            };
            chips.push(meta_pill(cx, &label, t.fg_secondary, t.bg_layer_2.alpha(0.5)));
        }
    }

    if let Some(cwd) = spec
        .and_then(|sp| sp.options.cwd.as_deref())
        .or_else(|| active_run.map(|r| r.cwd.as_str()).filter(|s| !s.is_empty()))
    {
        let missing = engine_state
            .is_some_and(|st| st.problems.iter().any(|p| p.code == "cwd_missing"));
        chips.push(meta_pill(
            cx,
            &store::middle_ellipsis(cwd, 30),
            if missing {
                t.status_warning_fg
            } else {
                t.fg_tertiary
            },
            if missing {
                t.status_warning_bg
            } else {
                t.bg_layer_2.alpha(0.45)
            },
        ));
    }

    if let Some(host) = engine_state.and_then(|st| st.host.as_deref()) {
        chips.push(meta_pill(cx, host, t.status_info_fg, t.status_info_bg));
    }

    if let Some(name) = spec.and_then(|sp| sp.options.name.as_deref()) {
        chips.push(meta_pill(
            cx,
            &format!("#{name}"),
            t.fg_secondary,
            t.bg_layer_2.alpha(0.5),
        ));
    }

    if let Some(after) = spec.and_then(|sp| sp.options.after.as_deref()) {
        let armed = engine_state.is_some_and(|st| st.armed.is_some());
        let disarmed = engine_state.is_some_and(|st| st.disarmed.is_some());
        let (fg, bg) = if armed {
            (t.status_success_fg, t.status_success_bg)
        } else if disarmed {
            (t.status_warning_fg, t.status_warning_bg)
        } else {
            (t.fg_tertiary, t.bg_layer_2.alpha(0.45))
        };
        chips.push(meta_pill(cx, &format!("after: {after}"), fg, bg));
    }

    if let Some(sp) = spec {
        if !sp.options.expect.is_empty() {
            chips.push(meta_pill(
                cx,
                &format!("expect: {}", sp.options.expect.len()),
                t.fg_tertiary,
                t.bg_layer_2.alpha(0.45),
            ));
        }
    }

    if let Some(st) = engine_state {
        for ch in &st.chips {
            let (fg, bg) = match ch.kind {
                ChipKind::Invisible
                | ChipKind::PipeToShell
                | ChipKind::DecodedBase64
                | ChipKind::SkipsPrompt
                | ChipKind::Sudo => (t.danger, t.danger_bg),
                ChipKind::EditedScript => (t.status_warning_fg, t.status_warning_bg),
                ChipKind::Secret => (t.status_info_fg, t.status_info_bg),
            };
            chips.push(meta_pill(cx, &ch.text, fg, bg));
        }
    }

    if chips.is_empty() {
        return None;
    }

    let mut strip = row()
        .key(format!("{key}-meta-chips"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(5.0)
        .px(10.0)
        .py(4.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_1.alpha(0.6))
        .scroll_x();
    for ch in chips {
        strip = strip.child(ch);
    }
    Some(strip)
}

#[allow(clippy::too_many_arguments)]
fn view_line_run_strip(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    lang: Lang,
    current_code: &str,
    raw_code: &str,
    edit_snap: &TextEdit,
    units: &[store::CommandUnit],
    view_state: CellViewState,
    is_danger: bool,
    is_edited: bool,
    cell_ref: &CellRef,
) -> El {
    let t = tok(cx);
    let guard = store::line_guard(view_state);

    let mut strip = row()
        .key(format!("{key}-line-run-strip"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(5.0)
        .px(10.0)
        .py(4.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_1.alpha(0.5))
        .scroll_x()
        .child(
            text("Run line:")
                .font(text_px(10.5, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .shrink_by(0.0),
        );

    // Up to 6 compact clickable command-unit buttons (`L1`, `L3–5`, etc.).
    for unit in units.iter().take(6) {
        let line_num = unit.start_line;
        let mark_key = format!("{key}:{line_num}");
        let mark = s.session.cells.line_marks.get(&mark_key).map(|m| m.kind);
        let btn_label = if unit.end_line > unit.start_line {
            format!("L{}–{}", unit.start_line, unit.end_line)
        } else {
            format!("L{line_num}")
        };
        let ck = key.to_string();
        let cref = cell_ref.clone();
        let raw = raw_code.to_string();
        let ed = is_edited.then(|| current_code.to_string());
        let mode = store::unit_mode(current_code, lang, line_num);
        let unit_lbl = store::unit_label(current_code, lang, line_num);
        let unit_cmd = unit.text.clone();

        let icon = match mark {
            Some(LineMarkKind::Ran) => icons::check(10.0, t.status_success_fg),
            Some(LineMarkKind::Failed) => icons::x(10.0, t.danger),
            Some(LineMarkKind::Queued) => icons::loader_2(10.0, t.fg_accent)
                .looping(LoopSpec::rotation(1.0).essential(true)),
            None => icons::play(9.0, t.fg_tertiary),
        };

        strip = strip.child(
            button_with(
                cx,
                vec![
                    icon,
                    text(btn_label)
                        .font(text_px(10.5, 14.0, weight::MEDIUM).family(font::MONO))
                        .color(t.fg_secondary),
                ],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key}-run-l-{line_num}"))
                    .has_svg(true)
                    .disabled(guard == LineGuard::Disabled),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                if guard == LineGuard::GateBlocked {
                    let now = crate::composer_meta::money::now_ms();
                    s.session.cells.line_gate_warning.insert(
                        ck.clone(),
                        GateWarningEntry {
                            message: "Line run blocked: cell waits on an unarmed after: gate. Use \"Run anyway\" first.".to_string(),
                            until_ms: now.saturating_add(5_000),
                        },
                    );
                    return;
                }
                if is_danger && !s.session.cells.skip_line_confirm.contains(&ck) {
                    s.session.cells.active_ask.insert(
                        ck.clone(),
                        ActiveAsk {
                            cell_key: ck.clone(),
                            line: line_num,
                            label: unit_lbl.clone(),
                            command: unit_cmd.clone(),
                            mode: mode.clone(),
                            skip_next: false,
                        },
                    );
                    return;
                }
                store::run_cell(
                    s,
                    ck.clone(),
                    cref.clone(),
                    &raw,
                    mode.clone(),
                    ed.clone(),
                    None,
                );
            }),
        );
    }

    // Selection "Run selection" pill whenever editor has an active range.
    if edit_snap.anchor != edit_snap.focus {
        let from = edit_snap.anchor.min(edit_snap.focus);
        let to = edit_snap.anchor.max(edit_snap.focus);
        let ck = key.to_string();
        let cref = cell_ref.clone();
        let raw = raw_code.to_string();
        let ed = is_edited.then(|| current_code.to_string());
        let sel_text = edit_snap
            .text
            .get(from..to)
            .unwrap_or("")
            .trim()
            .to_string();

        strip = strip.child(spacer()).child(
            button_with(
                cx,
                vec![
                    icons::play(10.0, t.fg_accent),
                    text("Run selection")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_accent),
                ],
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("{key}-run-sel"))
                    .has_svg(true)
                    .disabled(guard == LineGuard::Disabled),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let mode = CellsRunMode::Selection {
                    from: from as u32,
                    to: to as u32,
                };
                if is_danger && !s.session.cells.skip_line_confirm.contains(&ck) {
                    s.session.cells.active_ask.insert(
                        ck.clone(),
                        ActiveAsk {
                            cell_key: ck.clone(),
                            line: 1,
                            label: "selection".to_string(),
                            command: sel_text.clone(),
                            mode,
                            skip_next: false,
                        },
                    );
                    return;
                }
                store::run_cell(s, ck.clone(), cref.clone(), &raw, mode, ed.clone(), None);
            }),
        );
    }

    strip
}

#[allow(clippy::too_many_arguments)]
fn view_footer(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    session_id: &str,
    cell_ref: &CellRef,
    active_run: Option<&CellRun>,
    fixture_run: Option<&CellRunState>,
    run_id: &str,
    has_any_output: bool,
    output_hidden: bool,
    hide_out_key: &str,
    guest: bool,
) -> El {
    let t = tok(cx);
    let scope = store::session_scope(session_id);
    let sk = store::scope_key(&scope);

    let mut frow = row()
        .key(format!("{key}-footer"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(10.0)
        .py(5.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_1);

    // Exit code badge.
    if let Some(exit) = active_run.and_then(|r| r.exit.as_ref()) {
        let ok = matches!(exit, ExitStatus::Code { value: 0 });
        frow = frow.child(meta_pill(
            cx,
            &store::exit_text(exit),
            if ok { t.status_success_fg } else { t.danger },
            if ok { t.status_success_bg } else { t.danger_bg },
        ));
    } else if let Some(fr) = fixture_run {
        let st = CellViewState::from_status_str(&fr.status);
        let (lbl, fg, bg) = match st {
            CellViewState::Done => ("exit 0", t.status_success_fg, t.status_success_bg),
            CellViewState::Failed => ("exit 1", t.danger, t.danger_bg),
            CellViewState::Running => ("running", t.fg_accent, t.bg_layer_2.alpha(0.6)),
            _ => (st.label(), t.fg_tertiary, t.bg_layer_2.alpha(0.5)),
        };
        frow = frow.child(meta_pill(cx, lbl, fg, bg));
    }

    // Duration badge.
    if let Some(secs) = active_run
        .and_then(|r| r.secs)
        .or_else(|| fixture_run.and_then(|fr| fr.duration_ms.map(|m| m as f64 / 1000.0)))
    {
        frow = frow.child(
            text(store::duration(secs))
                .font(text_px(11.0, 14.0, weight::NORMAL).family(font::MONO))
                .color(t.fg_tertiary)
                .shrink_by(0.0),
        );
    }

    // Expect pass/fail summary.
    if let Some(run) = active_run {
        if !run.expect.is_empty() {
            let met = run.expect.iter().filter(|e| e.met).count();
            let total = run.expect.len();
            let all_met = met == total;
            frow = frow.child(meta_pill(
                cx,
                &format!("expect {met}/{total}"),
                if all_met {
                    t.status_success_fg
                } else {
                    t.danger
                },
                if all_met {
                    t.status_success_bg
                } else {
                    t.danger_bg
                },
            ));
        }
        if run.masked > 0 {
            frow = frow.child(meta_pill(
                cx,
                &format!("{} masked", run.masked),
                t.status_info_fg,
                t.status_info_bg,
            ));
        }
    }

    frow = frow.child(spacer());

    // Show / Hide output toggle.
    if has_any_output {
        let hok = hide_out_key.to_string();
        frow = frow.child(
            button_with(
                cx,
                vec![
                    if output_hidden {
                        icons::eye(11.0, t.fg_tertiary)
                    } else {
                        icons::eye_off(11.0, t.fg_tertiary)
                    },
                    text(if output_hidden {
                        "Show output"
                    } else {
                        "Hide output"
                    })
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_tertiary),
                ],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key}-toggle-out-btn"))
                    .has_svg(true),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.session.cells.toggle_disclosure(hok.clone(), false);
            }),
        );

        // Copy output button.
        let out_copy_key = format!("{key}:out-copy");
        let out_copied = s.session.cells.is_copied(&out_copy_key);
        let copy_str = collect_plain_output(s, run_id, fixture_run);
        let ock = out_copy_key.clone();
        frow = frow.child(
            button_with(
                cx,
                if out_copied {
                    icons::check(11.0, t.status_success_fg)
                } else {
                    icons::copy(11.0, t.fg_tertiary)
                },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("{key}-copy-out-btn"))
                    .a11y_label("Copy output"),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.copy(copy_str.clone());
                s.session.cells.mark_copied(ock.clone());
            }),
        );
    }

    // "Ask theuth" button (`CellAsk` + `icons::theta_glyph`).
    if !guest && !run_id.is_empty() && !active_run.is_some_and(|r| r.private) {
        let asked = s.session.cells.asked_runs.contains(run_id);
        let rid = run_id.to_string();
        frow = frow.child(
            button_with(
                cx,
                vec![
                    icons::theta_glyph(12.0, if asked { t.status_success_fg } else { t.fg_accent }),
                    text(if asked { "Sent" } else { "Ask theuth" })
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(if asked { t.status_success_fg } else { t.fg_accent }),
                ],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key}-ask-btn"))
                    .has_svg(true)
                    .disabled(asked),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                store::ask_cell(s, rid.clone());
            }),
        );
    }

    // History menu (`CellRuns`).
    if !guest {
        let hist_key = format!("{key}:history-menu");
        let hist_open = s.ui.is_open(&hist_key);
        let scope_h = scope.clone();
        let hk = hist_key.clone();
        let hist_trigger = button_with(
            cx,
            icons::history(12.0, t.fg_tertiary),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("{key}-hist-btn"))
                .a11y_label("Run history"),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            let open = s.ui.toggle(&hk);
            if open {
                store::fetch_runs_history(s, scope_h.clone(), 20);
            }
        });

        let rk = store::ref_key(cell_ref);
        let cell_runs: Vec<&CellRun> = s
            .session
            .cells
            .scopes
            .get(&sk)
            .map(|sl| {
                sl.history
                    .iter()
                    .filter(|r| store::ref_key(&r.cell) == rk)
                    .collect()
            })
            .unwrap_or_default();

        let mut entries: Vec<DropdownEntry> = Vec::new();
        if cell_runs.is_empty() {
            entries.push(DropdownEntry::Label("No previous runs".to_string(), false));
        } else {
            entries.push(DropdownEntry::Label("Run history".to_string(), false));
            for (idx, r) in cell_runs.iter().enumerate() {
                let is_cur = r.id == run_id;
                let lbl = format!(
                    "#{} · {:?}{}",
                    cell_runs.len() - idx,
                    r.state,
                    r.secs
                        .map(|sec| format!(" · {}", store::duration(sec)))
                        .unwrap_or_default()
                );
                let ck = key.to_string();
                let rid = r.id.clone();
                let mut props = DropdownMenuItemProps::default();
                if is_cur {
                    props = props.trailing(icons::check(12.0, t.fg_accent));
                }
                entries.push(DropdownEntry::Item(dropdown_menu_item(
                    cx,
                    &hist_key,
                    format!("hist-{idx}"),
                    lbl,
                    props,
                    move |s: &mut State, _tx: &mut Tx| {
                        s.session.cells.picked_run.insert(ck.clone(), rid.clone());
                        store::fetch_run_output(s, rid.clone());
                    },
                )));
            }
        }

        frow = frow.child(dropdown_menu_with(
            cx,
            hist_key,
            hist_open,
            hist_trigger,
            entries,
            DropdownMenuProps::default()
                .side(Side::Top)
                .align(Align::End)
                .min_width(180.0)
                .wire_trigger_toggle(false)
                .a11y_label("Run history menu"),
        ));
    }

    frow
}

fn collect_plain_output(s: &State, run_id: &str, fixture_run: Option<&CellRunState>) -> String {
    if let Some(cache) = s.session.cells.run_outputs.get(run_id) {
        if let Some(full) = &cache.full_text {
            return full.clone();
        }
        if let Some(got) = &cache.data {
            let mut parts = Vec::new();
            for o in &got.outputs {
                match o {
                    crate::wire::types::CellOutput::Stream { text, .. } => parts.push(text.clone()),
                    crate::wire::types::CellOutput::Error {
                        ename,
                        evalue,
                        traceback,
                    } => {
                        if traceback.is_empty() {
                            parts.push(format!("{ename}: {evalue}"));
                        } else {
                            parts.push(traceback.join("\n"));
                        }
                    }
                    crate::wire::types::CellOutput::DisplayData { data, .. }
                    | crate::wire::types::CellOutput::ExecuteResult { data, .. } => {
                        if let Some(v) = data.get("text/plain") {
                            parts.push(v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()));
                        } else if let Some(v) = data.get("application/json") {
                            parts.push(serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()));
                        }
                    }
                }
            }
            if !parts.is_empty() {
                return parts.join("\n");
            }
        }
    }
    if let Some(live) = s.session.cells.live_terms.get(run_id) {
        let plain = live.term.with_term(|term| term.plain_text());
        if !plain.trim().is_empty() {
            return plain;
        }
    }
    if let Some(fr) = fixture_run {
        if !fr.ansi_output.is_empty() {
            return fr.ansi_output.clone();
        }
        if !fr.outputs.is_empty() {
            return serde_json::to_string_pretty(&fr.outputs).unwrap_or_default();
        }
    }
    String::new()
}
