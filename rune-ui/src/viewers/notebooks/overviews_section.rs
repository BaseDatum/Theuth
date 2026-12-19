//! Overviews section under the notes list (`OverviewsSection.tsx`).
//!
//! Renders the latest generated overview for each kind (Briefing, FAQ, Timeline, Mind map, Audio
//! overview), status badges (`running…`, `failed`, `ready`), `Open` artifact link, `Regenerate`
//! action, inline audio overview card + `overview-script.md` link, and collapsible older versions.
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cursor, Cx, El, Side, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::theme::{radius, text_px, text_xs, tok, weight};
use crate::ui::button::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::tooltip::{TooltipOptions, tooltip_with};
use crate::viewers::notebooks::header_actions::overview_kind_icon;
use crate::viewers::notebooks::store;
use crate::wire::types::{Overview, OverviewKind, OverviewStatus};

/// Frozen contract signature: renders the Overviews section for `notebook_id`.
pub fn view(s: &State, cx: &mut Cx<State>, notebook_id: &str) -> El {
    view_with_host(s, cx, notebook_id, &ViewHost::FullWindow)
}

/// Renders the Overviews section with explicit `ViewHost` for artifact navigation.
pub fn view_with_host(
    s: &State,
    cx: &mut Cx<State>,
    notebook_id: &str,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let nb = &s.viewers.notebooks;
    let list = nb
        .overviews_by_notebook
        .get(notebook_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let err = nb.overviews_error.get(notebook_id);

    let scripts: Vec<&Overview> = list
        .iter()
        .filter(|o| store::is_overview_script(o))
        .collect();

    let has_any = store::ALL_OVERVIEW_KINDS
        .iter()
        .any(|k| !store::versions_of(list, *k).is_empty());

    let header = row()
        .key(format!("notebooks/{notebook_id}/overviews/header"))
        .w_full()
        .h(40.0)
        .px(12.0)
        .items_center()
        .justify_between()
        .child(
            text("Overviews")
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_secondary),
        );

    let mut section = col()
        .key(format!("notebooks/{notebook_id}/overviews"))
        .w_full()
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(header);

    if let Some(err_msg) = err {
        section = section.child(
            col().w_full().px(12.0).pb(10.0).child(
                text(err_msg.clone())
                    .font(text_xs(crate::theme::weight::NORMAL))
                    .color(t.danger)
                    .wrap(),
            ),
        );
    }

    if !has_any && err.is_none() {
        return section.child(
            col().w_full().px(12.0).pb(12.0).child(
                text("Generate a briefing, FAQ, timeline, mind map, or audio overview from the Overviews menu above.")
                    .font(text_xs(crate::theme::weight::NORMAL))
                    .color(t.fg_tertiary)
                    .wrap(),
            ),
        );
    }

    let mut cards = col().w_full().px(8.0).pb(12.0).gap(6.0);

    for kind in store::ALL_OVERVIEW_KINDS {
        let versions = store::versions_of(list, kind);
        let Some(&latest) = versions.first() else {
            continue;
        };
        let older = &versions[1..];

        let latest_art_id = latest.artifact.clone();
        let is_running = latest.status == OverviewStatus::Running;
        let ago_str = store::format_ago_ms(latest.created_ms);
        let subtitle = format!("{} · v{} · {}", latest.name, latest.version, ago_str);

        let status_pill = match latest.status {
            OverviewStatus::Running => Some(
                row()
                    .px(6.0)
                    .py(1.0)
                    .radius(radius::FULL)
                    .fill(t.warning_bg)
                    .border(1.0, t.warning_border)
                    .child(text("running…").font(text_px(10.5, 14.7, crate::theme::weight::NORMAL)).color(t.warning)),
            ),
            OverviewStatus::Failed => Some(
                row()
                    .px(6.0)
                    .py(1.0)
                    .radius(radius::FULL)
                    .fill(t.danger_bg)
                    .border(1.0, t.danger_border)
                    .child(text("failed").font(text_px(10.5, 14.7, crate::theme::weight::NORMAL)).color(t.danger)),
            ),
            OverviewStatus::Ready => None,
        };

        let mut actions = row().items_center().gap(2.0).shrink_by(0.0);
        if let Some(ref call_id) = latest_art_id {
            if !call_id.is_empty() && latest.status == OverviewStatus::Ready {
                let href = format!("/artifacts/{call_id}");
                let host_open = host.clone();
                actions = actions.child(
                    button_with(
                        cx,
                        "Open",
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!(
                                "notebooks/{notebook_id}/overviews/{kind:?}/open/{call_id}"
                            ))
                            .a11y_label(format!("Open {}", store::overview_label(kind))),
                    )
                    .on_press(move |st: &mut State, tx: &mut Tx| {
                        navigate_in_host(st, &host_open, &href, tx);
                    }),
                );
            }
        }

        let nb_id_regen = notebook_id.to_owned();
        let regen_btn = tooltip_with(
            button_with(
                cx,
                icons::refresh_cw(12.5, t.fg_secondary),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("notebooks/{notebook_id}/overviews/{kind:?}/regen"))
                    .disabled(is_running || nb.overviews_running_mut)
                    .a11y_label(format!("Regenerate {}", store::overview_label(kind))),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                store::run_overview(st, nb_id_regen.clone(), kind);
            }),
            "Regenerate",
            TooltipOptions::default().side(Side::Top),
        );
        actions = actions.child(regen_btn);

        let mut title_row = row().w_full().items_center().gap(6.0).child(
            text(store::overview_label(kind))
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .truncate(),
        );
        if let Some(pill) = status_pill {
            title_row = title_row.child(pill);
        }

        let top_row = row()
            .w_full()
            .items_start()
            .gap(8.0)
            .child(
                el().pt(2.0)
                    .shrink_by(0.0)
                    .child(overview_kind_icon(kind, t.fg_secondary)),
            )
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(title_row)
                    .child(
                        text(subtitle)
                            .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                            .color(t.fg_tertiary)
                            .truncate(),
                    ),
            )
            .child(actions);

        let mut card = col()
            .key(format!("notebooks/{notebook_id}/overviews/card/{kind:?}"))
            .w_full()
            .px(10.0)
            .py(8.0)
            .gap(6.0)
            .radius(radius::MD)
            .border(1.0, t.border_subtle)
            .fill(t.layer_1)
            .child(top_row);

        // Failure detail
        if latest.status == OverviewStatus::Failed {
            if let Some(err_txt) = latest.error.as_deref().filter(|e| !e.trim().is_empty()) {
                card = card.child(
                    text(err_txt.to_owned())
                        .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                        .color(t.danger)
                        .wrap(),
                );
            }
        }

        // Audio overview inline player metadata + note + overview-script.md link
        if kind == OverviewKind::Audio && latest.status == OverviewStatus::Ready {
            if let Some(ref call_id) = latest_art_id {
                let artifact = nb.overview_artifacts.get(call_id);
                let audio_label = if let Some(art) = artifact {
                    let kb = (art.bytes / 1024).max(1);
                    format!("{} · {} KB", art.name, kb)
                } else {
                    "Audio overview ready — open artifact to play".to_owned()
                };
                let href_audio = format!("/artifacts/{call_id}");
                let host_audio = host.clone();
                let call_id_nonempty = !call_id.is_empty();
                let audio_bar = row()
                    .key(format!(
                        "notebooks/{notebook_id}/overviews/audio/{call_id}"
                    ))
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(radius::SM)
                    .fill(t.layer_2)
                    .border(1.0, t.border_subtle)
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.layer_3)
                    .child(icons::audio_lines(14.0, t.fg_accent))
                    .child(
                        text(audio_label)
                            .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(icons::external_link(12.0, t.fg_tertiary))
                    .on_press(move |st: &mut State, tx: &mut Tx| {
                        if call_id_nonempty {
                            navigate_in_host(st, &host_audio, &href_audio, tx);
                        }
                    });
                card = card.child(audio_bar);
            }

            if let Some(note_txt) = latest.note.as_deref().filter(|n| !n.trim().is_empty()) {
                card = card.child(
                    text(note_txt.to_owned())
                        .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                );
            }

            // Matching script artifact (`overview-script.md`)
            if let Some(script) = scripts
                .iter()
                .find(|sc| sc.version == latest.version)
                .or_else(|| scripts.first())
            {
                if let Some(ref sc_call) = script.artifact {
                    if !sc_call.is_empty() {
                        let href_sc = format!("/artifacts/{sc_call}");
                        let host_sc = host.clone();
                        card = card.child(
                            row()
                                .key(format!(
                                    "notebooks/{notebook_id}/overviews/audio-script/{sc_call}"
                                ))
                                .items_center()
                                .gap(6.0)
                                .px(4.0)
                                .py(2.0)
                                .radius(radius::SM)
                                .cursor(Cursor::Pointer)
                                .hover_fill(t.layer_2)
                                .child(icons::file_text(12.0, t.fg_tertiary))
                                .child(
                                    text(store::OVERVIEW_SCRIPT_NAME)
                                        .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                                        .color(t.fg_secondary)
                                        .truncate(),
                                )
                                .on_press(move |st: &mut State, tx: &mut Tx| {
                                    navigate_in_host(st, &host_sc, &href_sc, tx);
                                }),
                        );
                    }
                }
            }
        }

        // Collapsible older versions (`versions · N`)
        if !older.is_empty() {
            let toggle_key = format!("{notebook_id}:{kind:?}");
            let expanded = nb.overviews_expanded_versions.contains(&toggle_key);
            let toggle_key_cb = toggle_key.clone();
            let toggle_row = row()
                .key(format!(
                    "notebooks/{notebook_id}/overviews/versions-btn/{kind:?}"
                ))
                .items_center()
                .gap(4.0)
                .px(2.0)
                .py(2.0)
                .cursor(Cursor::Pointer)
                .child(if expanded {
                    icons::chevron_down(12.0, t.fg_tertiary)
                } else {
                    icons::chevron_right(12.0, t.fg_tertiary)
                })
                .child(
                    text(format!("versions · {}", older.len()))
                        .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    let set = &mut st.viewers.notebooks.overviews_expanded_versions;
                    if set.contains(&toggle_key_cb) {
                        set.remove(&toggle_key_cb);
                    } else {
                        set.insert(toggle_key_cb.clone());
                    }
                });

            card = card.child(toggle_row);

            if expanded {
                let mut older_col = col()
                    .w_full()
                    .pl(14.0)
                    .gap(3.0)
                    .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle);
                for ov in older {
                    let ov_ago = store::format_ago_ms(ov.created_ms);
                    let ov_label = format!("v{} · {}", ov.version, ov_ago);
                    let mut ov_row = row()
                        .key(format!(
                            "notebooks/{notebook_id}/overviews/older/{kind:?}/v{}",
                            ov.version
                        ))
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(6.0)
                        .child(
                            text(ov_label)
                                .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                                .color(t.fg_tertiary)
                                .truncate(),
                        );
                    if let Some(ref ov_call) = ov.artifact {
                        if !ov_call.is_empty() && ov.status == OverviewStatus::Ready {
                            let href_ov = format!("/artifacts/{ov_call}");
                            let host_ov = host.clone();
                            ov_row = ov_row.child(
                                button_with(
                                    cx,
                                    "Open",
                                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                                        .key(format!(
                                            "notebooks/{notebook_id}/overviews/older-open/{ov_call}"
                                        )),
                                )
                                .on_press(move |st: &mut State, tx: &mut Tx| {
                                    navigate_in_host(st, &host_ov, &href_ov, tx);
                                }),
                            );
                        }
                    }
                    older_col = older_col.child(ov_row);
                }
                card = card.child(older_col);
            }
        }

        cards = cards.child(card);
    }

    section.child(cards)
}
