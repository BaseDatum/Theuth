//! Cross-notebook Ask run view (`/ask/$session`, `AskView.tsx`).
//!
//! Renders:
//! - `OriginBack` band (`crate::library::origin::origin_back_band`)
//! - Header bar: `← Notebooks` back button, question title, `{n} notebook(s) · {ago} · status`,
//!   and `Open in the chat list` (`ExternalLink`) button
//! - `AskStructure` live/settled streaming panel:
//!   - Numbered Plan steps
//!   - Collapsible Branch rows (`Branch N · query`, `searching…` / `N hit(s)`, hits markdown with
//!     clickable `theuth://` links, partial answer markdown or `answering…`)
//!   - Streaming synthesis answer markdown + `References` citation footer (until the assistant
//!     transcript entry lands)
//!   - Failure alert box (`CircleX`, error message, `Retry` button)
//! - Full session `Transcript` (`crate::session::transcript::view`)
//! - Follow-up inline composer (`PauseAllBanner`, multiline textarea, `Stop` / `Send`)
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::BTreeSet;

use rune::{Cursor, Cx, El, ScrollSpec, Side, Tx, col, el, row, text};
use rune_kit::Markdown;

use crate::app::{Route, State};
use crate::icons;
use crate::library::origin::origin_back_band;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::session::{CardCtx, EntryKind, citations, transcript};
use crate::theme::{Tok, radius, text_base, text_px, text_xs, tok, weight};
use crate::theme_kit::kit;
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::textarea::{TextareaProps, textarea_scroll_box, textarea_with};
use crate::ui::tooltip::{TooltipOptions, tooltip_with};
use crate::viewers::notebooks::store;

const FOLLOWUP_INPUT_KEY: &str = "notebooks/ask-view/followup-input";

/// Frozen contract signature: renders the `/ask/$session` view.
pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str, host: &ViewHost) -> El {
    let t = tok(cx);
    let nb = &s.viewers.notebooks;
    let sid = session_id.to_owned();

    let summary = nb.asks_list.iter().find(|a| a.session == session_id);
    let run = nb.ask_runs.get(session_id);
    let slice = s.session.slices.get(session_id);
    let is_running = slice.is_some_and(|sl| sl.running)
        || (summary.is_some_and(|a| !a.done) && run.is_none_or(|r| r.done.is_none()));

    let question = summary
        .map(|a| a.question.clone())
        .filter(|q| !q.trim().is_empty())
        .or_else(|| {
            slice
                .map(|sl| sl.title.clone())
                .filter(|t| !t.trim().is_empty())
        })
        .unwrap_or_else(|| "Ask across notebooks".to_owned());

    let nb_count = summary
        .map(|a| a.scope.len())
        .or_else(|| run.and_then(|r| r.plan.as_ref()).map(|p| p.len()))
        .unwrap_or(0);
    let ago_str = summary
        .map(|a| store::format_ago_ms(a.created_ms))
        .unwrap_or_else(|| "just now".to_owned());
    let status_label = match run.and_then(|r| r.done.as_ref()) {
        Some((true, _)) => "done",
        Some((false, _)) => "failed",
        None => {
            if summary.is_some_and(|a| a.done) {
                "done"
            } else {
                "running…"
            }
        }
    };
    let subtitle = if nb_count > 0 {
        format!(
            "{nb_count} {} · {ago_str} · {status_label}",
            if nb_count == 1 {
                "notebook"
            } else {
                "notebooks"
            }
        )
    } else {
        format!("{ago_str} · {status_label}")
    };

    // ---- Header row ----
    let host_back = host.clone();
    let back_btn = button_with(
        cx,
        ButtonContent::Children(vec![
            icons::arrow_left(14.0, t.fg_secondary),
            text("Notebooks").font(text_xs(crate::theme::weight::NORMAL)).color(t.fg_secondary),
        ]),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
            .key(format!("notebooks/ask-view/{session_id}/back"))
            .a11y_label("Back to notebooks"),
    )
    .on_press(move |st: &mut State, tx: &mut Tx| {
        navigate_in_host(st, &host_back, "/notebooks", tx);
    });

    let sid_chat = sid.clone();
    let open_chat_btn = tooltip_with(
        button_with(
            cx,
            icons::external_link(14.0, t.fg_secondary),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                .key(format!("notebooks/ask-view/{session_id}/open-chat"))
                .a11y_label("Open in the chat list"),
        )
        .on_press(move |st: &mut State, tx: &mut Tx| {
            crate::app::navigate(st, Route::Session(sid_chat.clone()), tx);
        }),
        "Open in the chat list",
        TooltipOptions::default().side(Side::Bottom),
    );

    let header = row()
        .key(format!("notebooks/ask-view/{session_id}/header"))
        .w_full()
        .min_h(52.0)
        .px(14.0)
        .py(8.0)
        .gap(10.0)
        .items_center()
        .shrink_by(0.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(back_btn)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(question.clone())
                        .font(text_base(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .truncate(),
                )
                .child(text(subtitle).font(text_px(11.0, 15.4, crate::theme::weight::NORMAL)).color(t.fg_tertiary)),
        )
        .child(open_chat_btn);

    let mut page = col()
        .key(format!("notebooks/ask-view/{session_id}/page"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.background);

    if let Some(band) = origin_back_band(s, cx, host) {
        page = page.child(band);
    }

    page = page.child(header);

    // ---- AskStructure panel (plan, parallel branches, synthesis answer, failure retry) ----
    if let Some(r) = run {
        let has_structure = r.plan.is_some() || r.answer.is_some() || r.done.is_some();
        if has_structure {
            let has_assistant_entry = slice.is_some_and(|sl| {
                sl.entries
                    .iter()
                    .any(|e| matches!(e.kind, EntryKind::Assistant { .. }))
            });
            let retry_scope = summary
                .map(|a| a.scope.clone())
                .unwrap_or_else(|| {
                    r.plan
                        .as_ref()
                        .map(|p| {
                            let mut set = BTreeSet::new();
                            for b in p {
                                for n in &b.notebooks {
                                    set.insert(n.clone());
                                }
                            }
                            set.into_iter().collect()
                        })
                        .unwrap_or_default()
                });
            let structure = render_ask_structure(
                s,
                cx,
                t,
                session_id,
                r,
                has_assistant_entry,
                retry_scope,
                question,
                host,
            );
            page = page.child(structure);
        }
    }

    // ---- Session Transcript ----
    let card_ctx = CardCtx {
        session_id,
        pane_leaf: "ask-view",
        read_only: false,
        compact: false,
        wide: true,
        pane_width: 720.0,
    };
    let transcript_col = col()
        .key(format!("notebooks/ask-view/{session_id}/transcript"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(transcript::view(s, cx, &card_ctx));
    page = page.child(transcript_col);

    // ---- Follow-up composer dock ----
    let mut dock = col()
        .key(format!("notebooks/ask-view/{session_id}/dock"))
        .w_full()
        .shrink_by(0.0)
        .px(16.0)
        .py(10.0)
        .gap(8.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);

    if s.status.pause_all {
        dock = dock.child(crate::session::banners::view_pause_all_banner(
            s, cx, session_id,
        ));
    }

    let sid_submit = sid.clone();
    let textarea_props = TextareaProps::default()
        .one_line(true)
        .plain(true)
        .return_inserts_newline(false)
        .min_height(32.0)
        .max_height(140.0)
        .placeholder("Ask a follow-up question…")
        .a11y_label("Follow-up question");

    let field = textarea_with(cx, FOLLOWUP_INPUT_KEY, &nb.chat_draft_edit, textarea_props.clone())
        .on_edit(|st: &mut State| &mut st.viewers.notebooks.chat_draft_edit)
        .on_input_change(|st: &mut State, _tx: &mut Tx| {
            st.viewers.notebooks.chat_draft = st.viewers.notebooks.chat_draft_edit.text.clone();
        })
        .on_submit(move |st: &mut State, _tx: &mut Tx| {
            store::submit_session_followup(st, sid_submit.clone());
        });

    let field_box = el()
        .grow(1.0)
        .min_w(0.0)
        .child(textarea_scroll_box(
            cx,
            "notebooks/ask-view/followup-scroll",
            field,
            &textarea_props,
        ));

    let action_btn = if is_running {
        let sid_stop = sid.clone();
        button_with(
            cx,
            "Stop",
            ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                .key(format!("notebooks/ask-view/{session_id}/stop"))
                .a11y_label("Stop"),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            store::cancel_session_turn(st, sid_stop.clone());
        })
    } else {
        let can_send = !nb.chat_draft_edit.text.trim().is_empty() && !nb.chat_sending;
        let sid_send = sid.clone();
        button_with(
            cx,
            icons::arrow_right(14.0, t.primary_foreground),
            ButtonProps::new(ButtonVariant::Default, ButtonSize::IconSm)
                .key(format!("notebooks/ask-view/{session_id}/send"))
                .disabled(!can_send)
                .a11y_label("Send follow-up"),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            store::submit_session_followup(st, sid_send.clone());
        })
    };

    let composer_box = row()
        .w_full()
        .items_end()
        .gap(8.0)
        .px(10.0)
        .py(6.0)
        .radius(radius::LG)
        .fill(t.layer_1)
        .border(1.0, t.border_default)
        .child(field_box)
        .child(action_btn);

    dock = dock.child(composer_box);
    page.child(dock)
}

#[allow(clippy::too_many_arguments)]
fn render_ask_structure(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    session_id: &str,
    run: &crate::viewers::notebooks::AskRunState,
    has_assistant_entry: bool,
    retry_scope: Vec<String>,
    retry_question: String,
    host: &ViewHost,
) -> El {
    let nb = &s.viewers.notebooks;
    let is_done = run.done.is_some();
    let k = kit(cx);
    let source_ids: BTreeSet<String> = nb.sources_all.iter().map(|x| x.doc.id.clone()).collect();

    let mut inner = col().w_full().max_w(820.0).gap(10.0);

    // ---- Plan steps & parallel Branches ----
    if let Some(plan) = run.plan.as_ref() {
        let steps = store::plan_steps(plan, &nb.list);
        if !steps.is_empty() {
            let mut plan_col = col().w_full().gap(4.0).child(
                text("Plan")
                    .font(text_xs(weight::SEMIBOLD))
                    .color(t.fg_secondary),
            );
            for (i, (nb_label, query)) in steps.iter().enumerate() {
                let line = if nb_label.is_empty() {
                    format!("{}. {query}", i + 1)
                } else {
                    format!("{}. {nb_label} — {query}", i + 1)
                };
                plan_col = plan_col.child(
                    text(line)
                        .font(text_xs(crate::theme::weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                );
            }
            inner = inner.child(plan_col);
        }

        let mut branches_col = col().w_full().gap(6.0);
        for (i, branch) in plan.iter().enumerate() {
            let idx = branch.n;
            let branch_key = format!("{session_id}:{idx}");
            let collapsed = nb.ask_collapsed_branches.contains(&branch_key);
            let hits = run.hits.get(&idx).map(Vec::as_slice).unwrap_or(&[]);
            let partial = run.partial.get(&idx);

            let status_txt = if !hits.is_empty() {
                format!(
                    "{} {}",
                    hits.len(),
                    if hits.len() == 1 { "hit" } else { "hits" }
                )
            } else if is_done {
                "0 hits".to_owned()
            } else {
                "searching…".to_owned()
            };

            let toggle_key = branch_key.clone();
            let branch_header = row()
                .key(format!("notebooks/ask-view/{session_id}/branch-hdr/{idx}"))
                .w_full()
                .items_center()
                .gap(6.0)
                .px(10.0)
                .py(7.0)
                .cursor(Cursor::Pointer)
                .hover_fill(t.layer_2)
                .child(if collapsed {
                    icons::chevron_right(13.0, t.fg_tertiary)
                } else {
                    icons::chevron_down(13.0, t.fg_tertiary)
                })
                .child(icons::arrow_right(12.0, t.fg_accent))
                .child(
                    text(format!("Branch {} · {}", i + 1, branch.query))
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_primary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text(status_txt)
                        .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                        .color(t.fg_tertiary)
                        .shrink_by(0.0),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    let set = &mut st.viewers.notebooks.ask_collapsed_branches;
                    if set.contains(&toggle_key) {
                        set.remove(&toggle_key);
                    } else {
                        set.insert(toggle_key.clone());
                    }
                });

            let mut card = col()
                .key(format!("notebooks/ask-view/{session_id}/branch/{idx}"))
                .w_full()
                .radius(radius::MD)
                .border(1.0, t.border_subtle)
                .fill(t.background)
                .child(branch_header);

            if !collapsed {
                let mut body = col()
                    .w_full()
                    .px(12.0)
                    .pb(10.0)
                    .pt(4.0)
                    .gap(8.0)
                    .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);

                if !hits.is_empty() {
                    let md_hits = store::hits_markdown(hits, &source_ids);
                    body = body.child(
                        Markdown::new(md_hits)
                            .key(format!("notebooks/ask-view/{session_id}/hits-md/{idx}"))
                            .selectable(true)
                            .scroll_wide(true)
                            .wrap_anywhere(true)
                            .on_link_key("theuth-href")
                            .on_link_tx::<State>(|st, href, tx| {
                                citations::open_theuth_href(st, href, tx);
                            })
                            .build(&k),
                    );
                }

                if let Some(p_ans) = partial.filter(|p| !p.trim().is_empty()) {
                    body = body.child(
                        Markdown::new(p_ans.clone())
                            .key(format!("notebooks/ask-view/{session_id}/partial-md/{idx}"))
                            .selectable(true)
                            .scroll_wide(true)
                            .wrap_anywhere(true)
                            .on_link_key("theuth-href")
                            .on_link_tx::<State>(|st, href, tx| {
                                citations::open_theuth_href(st, href, tx);
                            })
                            .build(&k),
                    );
                } else if !hits.is_empty() && !is_done {
                    body = body.child(text("answering…").font(text_xs(crate::theme::weight::NORMAL)).color(t.fg_tertiary));
                }

                card = card.child(body);
            }

            branches_col = branches_col.child(card);
        }

        inner = inner.child(branches_col);
    }

    // ---- Streaming synthesis answer (before final assistant entry lands in transcript) ----
    if !has_assistant_entry {
        if let Some(ans) = run.answer.as_ref().filter(|a| !a.trim().is_empty()) {
            let cites = citations::collect_citations(ans);
            let mut ans_box = col()
                .key(format!("notebooks/ask-view/{session_id}/synthesis"))
                .w_full()
                .padding(12.0)
                .gap(8.0)
                .radius(radius::MD)
                .border(1.0, t.border_subtle)
                .fill(t.background)
                .child(
                    text("Answer")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_secondary),
                )
                .child(
                    Markdown::new(ans.clone())
                        .key(format!("notebooks/ask-view/{session_id}/synthesis-md"))
                        .streaming(!is_done)
                        .selectable(true)
                        .scroll_wide(true)
                        .wrap_anywhere(true)
                        .on_link_key("theuth-href")
                        .on_link_tx::<State>(|st, href, tx| {
                            citations::open_theuth_href(st, href, tx);
                        })
                        .build(&k),
                );

            if !cites.is_empty() {
                ans_box = ans_box.child(citations::view_references_footer(
                    s,
                    cx,
                    &format!("notebooks/ask-view/{session_id}/refs"),
                    &cites,
                ));
            }

            inner = inner.child(ans_box);
        }
    }

    // ---- Error alert box with Retry button ----
    if let Some((false, err_opt)) = run.done.as_ref() {
        let msg = err_opt
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| "Ask failed before producing an answer.".to_owned());
        let host_retry = host.clone();
        let can_retry = !nb.ask_retrying && !retry_scope.is_empty() && !retry_question.is_empty();
        let retry_btn = button_with(
            cx,
            if nb.ask_retrying {
                "Retrying…"
            } else {
                "Retry"
            },
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("notebooks/ask-view/{session_id}/retry"))
                .disabled(!can_retry),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            store::retry_ask(
                st,
                retry_scope.clone(),
                retry_question.clone(),
                host_retry.clone(),
            );
        });

        inner = inner.child(
            row()
                .key(format!("notebooks/ask-view/{session_id}/error"))
                .w_full()
                .items_center()
                .gap(10.0)
                .px(12.0)
                .py(10.0)
                .radius(radius::MD)
                .fill(t.danger_bg)
                .border(1.0, t.danger_border)
                .child(icons::circle_x(16.0, t.danger))
                .child(
                    text(msg)
                        .font(text_xs(crate::theme::weight::NORMAL))
                        .color(t.danger)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(retry_btn),
        );
    }

    col()
        .key(format!("notebooks/ask-view/{session_id}/structure"))
        .w_full()
        .max_h(340.0)
        .shrink_by(0.0)
        .items_center()
        .px(16.0)
        .py(12.0)
        .fill(t.layer_1)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .scroll(ScrollSpec::default())
        .child(inner)
}
