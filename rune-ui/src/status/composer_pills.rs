//! Session composer small pills, popovers, inline banners, and split stop menu:
//! - `Pulse` indicator
//! - `AdvisorPill` (active dot + model/stats popover + `ModelMenu` Advisor level)
//! - `WebPill` (search toggle + provider popover + minimized web views)
//! - `DoubleChip` (double-check / learned-approvals toggle + explain popover)
//! - `ToolEnvChips` (attached environment pills + env popover)
//! - `ContactAllowStrip` (inline Allow/Deny contact request banner)
//! - `StopHoldMenu` (Stop vs Stop-and-hold-queue split dropdown)
//!
//! Ported from:
//! - `crates/desktop/ui/src/components/chat/{Pulse,AdvisorPill,WebPill,DoubleChip,ToolEnvChips,ContactAllowStrip,StopHoldMenu}.tsx`
//! - `crates/desktop/ui/src/components/chat/advisor.ts`
//! - `crates/desktop/ui/src/lib/advisor-format.ts`

use std::rc::Rc;

use rune::{Align, Color, Cursor, Cx, El, LoopSpec, Side, Tx, col, el, row, spacer, text};
use serde_json::json;

use crate::app::State;
use crate::composer_meta::money::cost_short;
use crate::icons;
use crate::panes::{self, TileKind};
use crate::status::StatusPopover;
use crate::theme::{text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    DropdownEntry, DropdownItemVariant, DropdownMenuItemProps, DropdownMenuProps, PopoverProps,
    dropdown_menu_item, dropdown_menu_with, popover_with, switch,
};
use crate::wire::methods;
use crate::wire::types::{AdvisorSeverity, AdvisorState, AdvisorStatus, CancelReason, CancelScope};

// ---------------------------------------------------------------------------
// Pulse.tsx
// ---------------------------------------------------------------------------

/// 10×10 pt pulsing indicator dot (`Pulse.tsx`).
pub fn pulse(cx: &Cx<State>, color: Color, active: bool) -> El {
    let _ = cx;
    let mut ring = el()
        .size(10.0, 10.0)
        .radius(999.0)
        .fill(color.alpha(0.24))
        .items_center()
        .justify_center()
        
        .a11y_hidden();
    if active {
        ring = ring.looping(LoopSpec::opacity(1.6, 0.0, 0.3, 1.0).essential(true));
    }
    ring.child(
        el().size(6.0, 6.0)
            .radius(999.0)
            .fill(color)
            .a11y_hidden(),
    )
}

// ---------------------------------------------------------------------------
// advisor.ts & lib/advisor-format.ts & AdvisorPill.tsx
// ---------------------------------------------------------------------------

/// Total emitted advisor notes (nits + concerns + blockers).
pub fn advisor_note_total(st: &AdvisorStatus) -> u32 {
    st.notes.nit + st.notes.concern + st.notes.blocker
}

/// Compact token count formatting (`"1.4k"`, `"420"`).
pub fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Short advisor model display name (`"anthropic/claude-opus-4-6"` -> `"claude-opus-4-6"`).
pub fn short_model_name(model: &str) -> &str {
    model.rsplit('/').next().unwrap_or(model)
}

/// Human status label for the Advisor pill (`AdvisorPill.tsx`).
pub fn advisor_pill_label(status: Option<&AdvisorStatus>, enabled: bool) -> String {
    if let Some(st) = status {
        match st.state {
            AdvisorState::Off => {
                if enabled {
                    "Advisor".to_string()
                } else {
                    String::new()
                }
            }
            AdvisorState::Reviewing => "Reviewing…".to_string(),
            AdvisorState::Paused => "Paused".to_string(),
            AdvisorState::Halted => "Halted".to_string(),
            AdvisorState::Idle => {
                let total = advisor_note_total(st);
                if total > 0 {
                    format!("{total} {}", if total == 1 { "note" } else { "notes" })
                } else {
                    "Advisor".to_string()
                }
            }
        }
    } else if enabled {
        "Advisor".to_string()
    } else {
        String::new()
    }
}

fn severity_label(sev: AdvisorSeverity) -> &'static str {
    match sev {
        AdvisorSeverity::Advice => "advice",
        AdvisorSeverity::Nit => "nit",
        AdvisorSeverity::Concern => "concern",
        AdvisorSeverity::Blocker => "blocker",
    }
}

/// Render the `AdvisorPill` trigger + anchored status/controls popover.
pub fn advisor_pill(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let status = s
        .meta
        .sessions
        .get(session_id)
        .and_then(|m| m.advisor.as_ref());
    let tray = s.status.trays.get(session_id);
    let tray_enabled = tray.is_some_and(|tr| tr.advisor_enabled);
    let tray_model = tray.and_then(|tr| tr.advisor_model.as_deref());

    let is_active = tray_enabled
        || status.is_some_and(|st| !matches!(st.state, AdvisorState::Off));
    if !is_active {
        return el();
    }

    let t = tok(cx);
    let state = status
        .map(|st| st.state)
        .unwrap_or(AdvisorState::Idle);
    let is_reviewing = matches!(state, AdvisorState::Reviewing);
    let is_paused = matches!(state, AdvisorState::Paused);
    let is_halted = matches!(state, AdvisorState::Halted);

    let accent = if is_halted {
        t.danger
    } else if is_paused {
        t.warning
    } else {
        t.project_plum
    };
    let fg = if is_halted {
        t.status_danger_fg
    } else if is_paused {
        t.status_warning_fg
    } else {
        t.fg_primary
    };

    let pill_text = advisor_pill_label(status, tray_enabled);
    let model_text = status
        .and_then(|st| st.model.as_deref())
        .or(tray_model)
        .unwrap_or("default");

    let open = s.status.active_popover == Some(StatusPopover::Advisor);
    let pop_key = format!("status/popover/advisor/{session_id}");

    let trigger = row()
        .key(format!("status/advisor-pill/{session_id}"))
        .items_center()
        .gap(5.0)
        .h(22.0)
        .px(8.0)
        .radius(999.0)
        .fill(if open { t.bg_layer_3 } else { t.bg_layer_2 })
        .hover_fill(t.bg_layer_3)
        .border(1.0, if open { t.border_strong } else { t.border_subtle })
        .role("button")
        .label(format!("Advisor: {pill_text}"))
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(pulse(cx, accent, is_reviewing || tray_enabled))
        .child(if is_halted {
            icons::eye_off(11.0, fg)
        } else {
            icons::eye(11.0, fg)
        })
        .child(
            text(pill_text)
                .font(text_px(11.0, 15.0, weight::MEDIUM))
                .color(fg),
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.status.active_popover = if s.status.active_popover == Some(StatusPopover::Advisor) {
                None
            } else {
                Some(StatusPopover::Advisor)
            };
        });

    let state_text = match state {
        AdvisorState::Off => "off",
        AdvisorState::Idle => "idle",
        AdvisorState::Reviewing => "reviewing",
        AdvisorState::Paused => "paused",
        AdvisorState::Halted => "halted",
    };

    let content = if open {
    let mut content = col()
        .key(format!("status/advisor-pop-body/{session_id}"))
        .w_full()
        .min_w(0.0)
        .gap(8.0);

    // Header row
    content = content.child(
        row()
            .w_full()
            .items_center()
            .gap(6.0)
            .child(icons::eye(13.0, accent))
            .child(
                text("Advisor")
                    .font(text_xs(weight::SEMIBOLD))
                    .color(t.fg_primary),
            )
            .child(spacer())
            .child(
                el().px(6.0)
                    .py(1.0)
                    .radius(999.0)
                    .fill(if is_halted {
                        t.danger_bg
                    } else if is_paused {
                        t.warning_bg
                    } else {
                        t.bg_layer_2
                    })
                    .child(
                        text(state_text)
                            .font(text_px(10.0, 14.0, weight::MEDIUM))
                            .color(fg),
                    ),
            ),
    );

    // Details grid
    let mut details = col()
        .w_full()
        .gap(4.0)
        .padding(8.0)
        .radius(8.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(kv_row(cx, "Model", short_model_name(model_text)));

    if let Some(st) = status {
        if let Some(eff) = st.effort.as_deref() {
            details = details.child(kv_row(cx, "Effort", eff));
        }
        let consults = if st.consults.cap > 0 {
            format!("{} / {} turn ({} total)", st.consults.turn, st.consults.cap, st.consults.total)
        } else {
            format!("{} total", st.consults.total)
        };
        details = details.child(kv_row(cx, "Consults", &consults));

        if st.context_limit > 0 {
            let ctx = format!(
                "{} / {}",
                fmt_tokens(st.context_used as u64),
                fmt_tokens(st.context_limit as u64)
            );
            details = details.child(kv_row(cx, "Context", &ctx));
        }
        if st.tokens_in > 0 || st.tokens_out > 0 {
            let toks = format!(
                "{} in · {} out",
                fmt_tokens(st.tokens_in),
                fmt_tokens(st.tokens_out)
            );
            details = details.child(kv_row(cx, "Tokens", &toks));
        }
        if let Some(cost) = st.cost.as_ref() {
            details = details.child(kv_row(cx, "Cost", &cost_short(&[cost])));
        }
    }
    content = content.child(details);

    if let Some(st) = status {
        if let Some(detail) = st.detail.as_deref()
            && !detail.is_empty()
        {
            content = content.child(
                el().w_full()
                    .padding(7.0)
                    .radius(6.0)
                    .fill(t.warning_bg)
                    .border(1.0, t.warning_border)
                    .child(
                        text(detail.to_string())
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.status_warning_fg)
                            .w_full()
                            .wrap(),
                    ),
            );
        }
        if let Some(warn) = st.warning.as_deref()
            && !warn.is_empty()
        {
            content = content.child(
                el().w_full()
                    .padding(7.0)
                    .radius(6.0)
                    .fill(t.warning_bg)
                    .border(1.0, t.warning_border)
                    .child(
                        text(warn.to_string())
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.status_warning_fg)
                            .w_full()
                            .wrap(),
                    ),
            );
        }
        if let Some(note) = st.last_note.as_ref() {
            content = content.child(
                col()
                    .w_full()
                    .gap(3.0)
                    .padding(7.0)
                    .radius(6.0)
                    .fill(t.bg_layer_2)
                    .child(
                        text(format!("Last note ({})", severity_label(note.severity)))
                            .font(text_px(10.0, 14.0, weight::SEMIBOLD))
                            .color(t.fg_tertiary),
                    )
                    .child(
                        text(note.note.clone())
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.fg_secondary)
                            .w_full()
                            .wrap(),
                    ),
            );
        }
    }

    // Actions row
    let sid_off = session_id.to_string();
    let sid_refresh = session_id.to_string();
    let actions = row()
        .w_full()
        .items_center()
        .gap(6.0)
        .pt(2.0)
        .child(
            row()
                .key(format!("status/advisor-change-model/{session_id}"))
                .items_center()
                .h(26.0)
                .px(9.0)
                .radius(6.0)
                .fill(t.bg_layer_2)
                .hover_fill(t.bg_layer_3)
                .border(1.0, t.border_subtle)
                .role("button")
                .label("Change advisor model")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(
                    text("Change model…")
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(t.fg_primary),
                )
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.status.active_popover = None;
                    s.meta.open_model_menu(true);
                }),
        )
        .child(
            row()
                .key(format!("status/advisor-refresh/{session_id}"))
                .items_center()
                .justify_center()
                .size(26.0, 26.0)
                .radius(6.0)
                .hover_fill(t.bg_layer_2)
                .role("button")
                .label("Refresh advisor status")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(icons::rotate_cw(12.0, t.fg_secondary))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    let sid_cb = sid_refresh.clone();
                    s.rpc.call::<methods::AdvisorStatus>(
                        (sid_refresh.clone(),),
                        move |s, res, _tx| {
                            if let Ok(st) = res {
                                let enabled = !matches!(st.state, AdvisorState::Off);
                                let model = st.model.clone();
                                s.meta.sessions.entry(sid_cb.clone()).or_default().advisor =
                                    Some(st);
                                let tr = s.status.trays.entry(sid_cb.clone()).or_default();
                                tr.advisor_enabled = enabled;
                                tr.advisor_model = model;
                            }
                        },
                    );
                }),
        )
        .child(spacer())
        .child(
            row()
                .key(format!("status/advisor-off/{session_id}"))
                .items_center()
                .h(26.0)
                .px(9.0)
                .radius(6.0)
                .hover_fill(t.danger_bg)
                .role("button")
                .label("Turn advisor off")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(
                    text("Turn off")
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(t.status_danger_fg),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.status.active_popover = None;
                    if let Some(tr) = s.status.trays.get_mut(&sid_off) {
                        tr.advisor_enabled = false;
                    }
                    let sid_cb = sid_off.clone();
                    s.rpc.call::<methods::SetAdvisor>(
                        (sid_off.clone(), None, None),
                        move |s, res, _tx| {
                            if let Ok(st) = res {
                                s.meta.sessions.entry(sid_cb.clone()).or_default().advisor =
                                    Some(st);
                            }
                        },
                    );
                }),
        );
    content = content.child(actions);
    content
    } else {
        el()
    };

    popover_with(
        cx,
        pop_key,
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Top)
            .align(Align::End)
            .width(Some(288.0))
            .padding(12.0)
            .wire_trigger_toggle(false)
            .a11y_label("Advisor status")
            .on_close(|s: &mut State, _tx: &mut Tx| {
                if s.status.active_popover == Some(StatusPopover::Advisor) {
                    s.status.active_popover = None;
                }
            }),
    )
}

/// Enable the advisor on a session (`methods::AdvisorOn`) and refresh status.
pub fn enable_advisor(s: &mut State, session_id: String) {
    let sid_cb = session_id.clone();
    s.status
        .trays
        .entry(session_id.clone())
        .or_default()
        .advisor_enabled = true;
    s.rpc
        .call::<methods::AdvisorOn>((session_id,), move |s, res, _tx| {
            if let Ok(st) = res {
                let model = st.model.clone();
                s.meta.sessions.entry(sid_cb.clone()).or_default().advisor = Some(st);
                let tr = s.status.trays.entry(sid_cb.clone()).or_default();
                tr.advisor_enabled = true;
                tr.advisor_model = model;
            }
        });
}

// ---------------------------------------------------------------------------
// WebPill.tsx — Web search toggle + provider popover + minimized web views
// ---------------------------------------------------------------------------

const WEB_PROVIDERS: &[&str] = &["Auto", "Exa", "Brave", "Tavily", "Perplexity"];

pub fn web_pill(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let tray = s.status.trays.get(session_id);
    let enabled = tray.is_some_and(|tr| tr.web_enabled);
    let provider = tray.and_then(|tr| tr.web_provider.as_deref());

    let session_webs: Vec<(String, String, String)> = s
        .panes
        .web_views
        .values()
        .filter(|w| w.session == session_id)
        .map(|w| (w.id.clone(), w.title.clone(), w.url.clone()))
        .collect();

    if !enabled && provider.is_none() && session_webs.is_empty() {
        return el();
    }

    let t = tok(cx);
    let open = s.status.active_popover == Some(StatusPopover::Web);
    let pop_key = format!("status/popover/web/{session_id}");
    let pill_label = match provider {
        Some(p) if !p.is_empty() && enabled => format!("Web · {p}"),
        _ if enabled => "Web".to_string(),
        _ if !session_webs.is_empty() => format!("Web ({})", session_webs.len()),
        _ => "Web off".to_string(),
    };

    let trigger = row()
        .key(format!("status/web-pill/{session_id}"))
        .items_center()
        .gap(5.0)
        .h(22.0)
        .px(8.0)
        .radius(999.0)
        .fill(if open {
            t.bg_layer_3
        } else if enabled {
            t.info_bg
        } else {
            t.bg_layer_2
        })
        .hover_fill(t.bg_layer_3)
        .border(
            1.0,
            if enabled {
                t.info_border
            } else {
                t.border_subtle
            },
        )
        .role("button")
        .label(format!("Web search: {pill_label}"))
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(icons::globe(
            11.0,
            if enabled {
                t.status_info_fg
            } else {
                t.fg_secondary
            },
        ))
        .child(
            text(pill_label)
                .font(text_px(11.0, 15.0, weight::MEDIUM))
                .color(if enabled {
                    t.status_info_fg
                } else {
                    t.fg_secondary
                }),
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.status.active_popover = if s.status.active_popover == Some(StatusPopover::Web) {
                None
            } else {
                Some(StatusPopover::Web)
            };
        });

    let content = if open {
    let sid_toggle = session_id.to_string();
    let mut content = col()
        .key(format!("status/web-pop-body/{session_id}"))
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(icons::globe(13.0, t.fg_primary))
                .child(
                    text("Web search")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(spacer())
                .child(
                    switch(cx, format!("status/web-switch/{session_id}"), enabled).on_press(
                        move |s: &mut State, _tx: &mut Tx| {
                            let tr = s.status.trays.entry(sid_toggle.clone()).or_default();
                            tr.web_enabled = !tr.web_enabled;
                        },
                    ),
                ),
        );

    // Provider selector chips
    let mut providers_row = row().w_full().flex_wrap().gap(5.0);
    for &prov in WEB_PROVIDERS {
        let is_selected = match provider {
            None => prov == "Auto",
            Some(p) => p.eq_ignore_ascii_case(prov),
        };
        let sid_p = session_id.to_string();
        let prov_val = if prov == "Auto" {
            None
        } else {
            Some(prov.to_string())
        };
        providers_row = providers_row.child(
            row()
                .key(format!("status/web-prov/{session_id}/{prov}"))
                .items_center()
                .h(22.0)
                .px(8.0)
                .radius(999.0)
                .fill(if is_selected {
                    t.info_bg
                } else {
                    t.bg_layer_2
                })
                .hover_fill(t.bg_layer_3)
                .border(
                    1.0,
                    if is_selected {
                        t.info_border
                    } else {
                        t.border_subtle
                    },
                )
                .role("button")
                .label(format!("Use {prov} web provider"))
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(
                    text(prov)
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(if is_selected {
                            t.status_info_fg
                        } else {
                            t.fg_secondary
                        }),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    let tr = s.status.trays.entry(sid_p.clone()).or_default();
                    tr.web_provider = prov_val.clone();
                    tr.web_enabled = true;
                    if s.conn == crate::rpc::ConnState::Open {
                        let want = prov_val.clone().map(|p| p.to_ascii_lowercase());
                        s.rpc.call::<methods::SearchSettingsGet>((), move |s2, res, _tx2| {
                            if let Ok(settings) = res
                                && let Ok(mut val) = serde_json::to_value(&settings)
                            {
                                if let Some(provs) =
                                    val.get_mut("providers").and_then(|v| v.as_array_mut())
                                {
                                    for (idx, p) in provs.iter_mut().enumerate() {
                                        let name = p
                                            .get("name")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_ascii_lowercase();
                                        let matched = want.as_deref().is_some_and(|w| {
                                            name == w || name.contains(w) || w.contains(&name)
                                        });
                                        if matched {
                                            p["enabled"] = json!(true);
                                            p["priority"] = json!(0u32);
                                        } else {
                                            p["priority"] = json!((idx as u32) + 1);
                                        }
                                    }
                                }
                                if let Ok(input) = serde_json::from_value::<
                                    crate::wire::types::SearchProvidersSearchSettingsInput,
                                >(val)
                                {
                                    s2.rpc.fire::<methods::SearchSettingsSet>((input,));
                                }
                            }
                        });
                    }
                }),
        );
    }

    content = content.child(
        col()
            .w_full()
            .gap(5.0)
            .child(
                text("Provider")
                    .font(text_px(10.5, 14.5, weight::MEDIUM))
                    .color(t.fg_tertiary),
            )
            .child(providers_row),
    );

    if !session_webs.is_empty() {
        let mut views_col = col().w_full().gap(3.0).child(
            text("Open web views")
                .font(text_px(10.5, 14.5, weight::MEDIUM))
                .color(t.fg_tertiary),
        );
        for (wid, wtitle, wurl) in session_webs {
            let sid_open = session_id.to_string();
            let title_disp = if wtitle.is_empty() {
                wurl.clone()
            } else {
                wtitle.clone()
            };
            views_col = views_col.child(
                row()
                    .key(format!("status/web-view-item/{session_id}/{wid}"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .px(7.0)
                    .py(5.0)
                    .radius(6.0)
                    .hover_fill(t.bg_layer_2)
                    .role("button")
                    .label(format!("Restore web view {title_disp}"))
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .child(icons::external_link(11.0, t.fg_secondary))
                    .child(
                        text(title_disp.clone())
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_primary)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.status.active_popover = None;
                        panes::open_tile(
                            s,
                            TileKind::Browser,
                            sid_open.clone(),
                            Some(format!("web:{wid}")),
                            title_disp.clone(),
                            json!({ "webId": wid, "url": wurl, "title": title_disp }),
                            None,
                            tx,
                        );
                    }),
            );
        }
        content = content.child(views_col);
    }
    content
    } else {
        el()
    };

    popover_with(
        cx,
        pop_key,
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Top)
            .align(Align::Start)
            .width(Some(256.0))
            .padding(12.0)
            .wire_trigger_toggle(false)
            .a11y_label("Web search settings")
            .on_close(|s: &mut State, _tx: &mut Tx| {
                if s.status.active_popover == Some(StatusPopover::Web) {
                    s.status.active_popover = None;
                }
            }),
    )
}

// ---------------------------------------------------------------------------
// DoubleChip.tsx — Double-check / learned approvals chip + explain popover
// ---------------------------------------------------------------------------

/// Rung glyph (`DoubleChip.tsx`): 0=watch, 1=hint, 2=suggest, 3=auto.
pub fn rung_glyph(rung: u8) -> &'static str {
    match rung {
        0 => "○",
        1 => "◔",
        2 => "◑",
        _ => "●",
    }
}

/// Parse an ISO-8601 / epoch `will_act_at` value into whole seconds remaining (`DoubleChip.tsx`).
fn seconds_until_val(val: Option<&serde_json::Value>) -> Option<u64> {
    let v = val?;
    let target_ms = if let Some(n) = v.as_u64() {
        n
    } else if let Some(s) = v.as_str() {
        // Basic RFC3339 parser via time/epoch fallback using crate::composer_meta::money::now_ms
        // or numeric string
        s.parse::<u64>().ok()?
    } else {
        return None;
    };
    let now = crate::composer_meta::money::now_ms();
    if target_ms <= now {
        Some(0)
    } else {
        Some((target_ms - now).div_ceil(1000))
    }
}

pub fn double_chip(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let active = s
        .status
        .trays
        .get(session_id)
        .is_some_and(|tr| tr.double_active);

    // Inspect any pending approval/ask for this session to surface live Double prediction & countdown.
    let active_pred = s
        .session
        .approvals
        .values()
        .find(|a| a.session_id == session_id)
        .and_then(|a| crate::session::approvals_store::get_double_prediction(&a.id))
        .or_else(|| {
            s.session
                .asks
                .values()
                .find(|a| a.session_id == session_id)
                .and_then(|a| crate::session::approvals_store::get_double_prediction(&a.id))
        });

    if !active && active_pred.is_none() {
        return el();
    }

    let t = tok(cx);
    let open = s.status.active_popover == Some(StatusPopover::Double);
    let pop_key = format!("status/popover/double/{session_id}");

    let pred_qid = active_pred
        .as_ref()
        .and_then(|v| v.get("question_id").and_then(|x| x.as_str()))
        .map(str::to_owned);
    let pred_choice = active_pred
        .as_ref()
        .and_then(|v| v.get("choice").and_then(|x| x.as_str()))
        .map(str::to_owned);
    let pred_rung = active_pred
        .as_ref()
        .and_then(|v| v.get("rung").and_then(|x| x.as_u64()))
        .map(|r| r as u8)
        .unwrap_or(3);
    let pred_p = active_pred
        .as_ref()
        .and_then(|v| v.get("p").and_then(|x| x.as_f64()));
    let grace_secs = active_pred
        .as_ref()
        .and_then(|v| seconds_until_val(v.get("will_act_at")));

    let chip_label = match (pred_choice.as_deref(), grace_secs) {
        (Some(ch), Some(secs)) if secs > 0 => format!("double answers {ch} in {secs}s"),
        (Some(ch), _) if pred_p.is_some() => {
            let pct = (pred_p.unwrap_or(0.0) * 100.0).round() as u64;
            format!("{} double · {ch} · {pct}%", rung_glyph(pred_rung))
        }
        _ => "Double".to_string(),
    };

    let trigger = row()
        .key(format!("status/double-chip/{session_id}"))
        .items_center()
        .gap(5.0)
        .h(22.0)
        .px(8.0)
        .radius(999.0)
        .fill(if open { t.bg_layer_3 } else { t.success_bg })
        .hover_fill(t.bg_layer_3)
        .border(1.0, t.success_border)
        .role("button")
        .label(format!("Double: {chip_label}"))
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(icons::sparkles(11.0, t.status_success_fg))
        .child(
            text(chip_label)
                .font(text_px(11.0, 15.0, weight::MEDIUM))
                .color(t.status_success_fg),
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.status.active_popover = if s.status.active_popover == Some(StatusPopover::Double) {
                None
            } else {
                Some(StatusPopover::Double)
            };
        });

    let sid_toggle = session_id.to_string();
    let takeover_id = pred_qid.clone().unwrap_or_else(|| session_id.to_string());
    let forget_qid = pred_qid.clone();
    let mut actions_row = row()
        .w_full()
        .items_center()
        .gap(6.0)
        .pt(2.0)
        .child(
            row()
                .key(format!("status/double-takeover/{session_id}"))
                .items_center()
                .h(24.0)
                .px(8.0)
                .radius(6.0)
                .fill(t.bg_layer_2)
                .hover_fill(t.bg_layer_3)
                .border(1.0, t.border_subtle)
                .role("button")
                .label("Take over manually")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(
                    text("Take over")
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(t.fg_primary),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.status.active_popover = None;
                    s.rpc.fire::<methods::DoubleTakeOver>((takeover_id.clone(),));
                }),
        );

    if let Some(qid) = forget_qid {
        actions_row = actions_row.child(
            row()
                .key(format!("status/double-forget/{session_id}"))
                .items_center()
                .h(24.0)
                .px(8.0)
                .radius(6.0)
                .fill(t.bg_layer_2)
                .hover_fill(t.bg_layer_3)
                .border(1.0, t.border_subtle)
                .role("button")
                .label("Don't learn from this one")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(
                    text("Don't learn")
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.status.active_popover = None;
                    s.rpc.fire::<methods::DoubleForget>((
                        crate::wire::types::ForgetTarget::Examples {
                            ids: vec![qid.clone()],
                        },
                    ));
                }),
        );
    }

    actions_row = actions_row
        .child(spacer())
        .child(
            row()
                .key(format!("status/double-off/{session_id}"))
                .items_center()
                .h(24.0)
                .px(8.0)
                .radius(6.0)
                .hover_fill(t.danger_bg)
                .role("button")
                .label("Pause double")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(
                    text("Pause")
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(t.status_danger_fg),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.status.active_popover = None;
                    if let Some(tr) = s.status.trays.get_mut(&sid_toggle) {
                        tr.double_active = false;
                    }
                    s.rpc.fire::<methods::DoublePause>((true,));
                }),
        );

    let content = if open {
        col()
            .key(format!("status/double-pop-body/{session_id}"))
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::sparkles(13.0, t.status_success_fg))
                    .child(
                        text("Double")
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary),
                    )
                    .child(spacer())
                    .child(
                        text(format!("{} L{pred_rung}", rung_glyph(pred_rung)))
                            .font(text_px(11.0, 15.0, weight::MEDIUM))
                            .color(t.status_success_fg),
                    ),
            )
            .child(
                text("Double-check mode monitors routine approval decisions and surfaces learned predictions before execution.")
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.fg_secondary)
                    .w_full()
                    .wrap(),
            )
            .child(actions_row)
    } else {
        el()
    };

    popover_with(
        cx,
        pop_key,
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Top)
            .align(Align::Start)
            .width(Some(272.0))
            .padding(12.0)
            .wire_trigger_toggle(false)
            .a11y_label("Double status")
            .on_close(|s: &mut State, _tx: &mut Tx| {
                if s.status.active_popover == Some(StatusPopover::Double) {
                    s.status.active_popover = None;
                }
            }),
    )
}

// ---------------------------------------------------------------------------
// ToolEnvChips.tsx — Attached environment pills + env popover
// ---------------------------------------------------------------------------

pub fn tool_env_chips(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let envs = s
        .status
        .trays
        .get(session_id)
        .map(|tr| tr.tool_envs.as_slice())
        .unwrap_or(&[]);
    if envs.is_empty() {
        return el();
    }

    let t = tok(cx);
    let open = s.status.active_popover == Some(StatusPopover::ToolEnv);
    let pop_key = format!("status/popover/tool-env/{session_id}");

    let mut trigger_row = row()
        .key(format!("status/tool-env-chips/{session_id}"))
        .items_center()
        .gap(5.0)
        .min_w(0.0);

    for (idx, (name, mode)) in envs.iter().enumerate() {
        let mode_lc = mode.to_ascii_lowercase();
        let is_ask = mode_lc.contains("ask") || mode_lc.contains("prod") || mode_lc.contains("warn");
        let is_active = mode_lc.contains("auto") || mode_lc.contains("allow") || mode_lc.contains("active");

        let dot_col = if is_ask {
            t.warning
        } else if is_active {
            t.success
        } else {
            t.project_nile
        };
        let bg = if is_ask {
            t.warning_bg
        } else {
            t.bg_layer_2
        };
        let border_col = if is_ask {
            t.warning_border
        } else {
            t.border_subtle
        };

        let mut chip = row()
            .key(format!("status/tool-env-chip/{session_id}/{idx}"))
            .items_center()
            .gap(5.0)
            .h(22.0)
            .px(7.0)
            .radius(999.0)
            .fill(bg)
            .hover_fill(t.bg_layer_3)
            .border(1.0, border_col)
            .role("button")
            .label(format!("Environment: {name}"))
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .child(
                el().size(6.0, 6.0)
                    .radius(999.0)
                    .fill(dot_col)
                    
                    .a11y_hidden(),
            )
            .child(
                text(name.clone())
                    .font(text_px(11.0, 15.0, weight::MEDIUM))
                    .color(t.fg_primary)
                    .truncate(),
            );

        if !mode.is_empty() {
            chip = chip.child(
                text(mode.clone())
                    .font(text_px(10.0, 14.0, weight::NORMAL).family(crate::theme::font::MONO))
                    .color(if is_ask {
                        t.status_warning_fg
                    } else {
                        t.fg_tertiary
                    })
                    ,
            );
        }

        chip = chip.on_press(|s: &mut State, _tx: &mut Tx| {
            s.status.active_popover = if s.status.active_popover == Some(StatusPopover::ToolEnv) {
                None
            } else {
                Some(StatusPopover::ToolEnv)
            };
        });

        trigger_row = trigger_row.child(chip);
    }

    // Popover listing attached environments with detach action
    let pop_body = if open {
    let mut pop_body = col()
        .key(format!("status/tool-env-pop-body/{session_id}"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .child(icons::layers(13.0, t.fg_primary))
                .child(
                    text("Attached environments")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_primary),
                ),
        );

    for (idx, (name, mode)) in envs.iter().enumerate() {
        let sid_rm = session_id.to_string();
        let env_name = name.clone();
        pop_body = pop_body.child(
            row()
                .key(format!("status/tool-env-pop-row/{session_id}/{idx}"))
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .px(8.0)
                .py(5.0)
                .radius(6.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(
                    text(name.clone())
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_primary)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    text(if mode.is_empty() {
                        "attached".to_string()
                    } else {
                        mode.clone()
                    })
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary)
                    ,
                )
                .child(
                    row()
                        .key(format!("status/tool-env-detach/{session_id}/{idx}"))
                        .items_center()
                        .justify_center()
                        .size(20.0, 20.0)
                        .radius(4.0)
                        .hover_fill(t.danger_bg)
                        .role("button")
                        .label(format!("Detach {env_name}"))
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .child(icons::x(11.0, t.fg_secondary))
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            if let Some(tr) = s.status.trays.get_mut(&sid_rm) {
                                tr.tool_envs.retain(|(n, _)| n != &env_name);
                                if tr.tool_envs.is_empty() {
                                    s.status.active_popover = None;
                                }
                            }
                            if s.conn == crate::rpc::ConnState::Open {
                                s.rpc.fire::<methods::SetSessionEnvironments>((
                                    sid_rm.clone(),
                                    env_name.clone(),
                                    false,
                                    None,
                                ));
                            }
                        }),
                ),
        );
    }
    pop_body
    } else {
        el()
    };

    popover_with(
        cx,
        pop_key,
        open,
        trigger_row,
        pop_body,
        PopoverProps::default()
            .side(Side::Top)
            .align(Align::Start)
            .width(Some(256.0))
            .padding(12.0)
            .wire_trigger_toggle(false)
            .a11y_label("Tool environments")
            .on_close(|s: &mut State, _tx: &mut Tx| {
                if s.status.active_popover == Some(StatusPopover::ToolEnv) {
                    s.status.active_popover = None;
                }
            }),
    )
}

// ---------------------------------------------------------------------------
// ContactAllowStrip.tsx — Inline one-click Allow/Deny contact request banner
// ---------------------------------------------------------------------------

pub fn contact_allow_strip(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let Some((req_id, contact_label)) = s
        .status
        .trays
        .get(session_id)
        .and_then(|tr| tr.contact_allow_pending.as_ref())
    else {
        return el();
    };

    let t = tok(cx);
    let sid_allow = session_id.to_string();
    let sid_deny = session_id.to_string();
    let req_allow = req_id.clone();
    let req_deny = req_id.clone();

    row()
        .key(format!("status/contact-allow/{session_id}/{req_id}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(10.0)
        .py(7.0)
        .mb(6.0)
        .radius(10.0)
        .fill(t.info_bg)
        .border(1.0, t.info_border)
        .child(icons::shield(14.0, t.status_info_fg))
        .child(
            text(format!("Allow contact request from {contact_label}?"))
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            row()
                .key(format!("status/contact-allow-yes/{session_id}"))
                .items_center()
                .gap(4.0)
                .h(24.0)
                .px(10.0)
                .radius(6.0)
                .fill(t.success_bg)
                .hover_fill(t.bg_elevated)
                .border(1.0, t.success_border)
                
                .role("button")
                .label("Allow contact")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(icons::check(11.0, t.status_success_fg))
                .child(
                    text("Allow")
                        .font(text_px(11.0, 15.0, weight::SEMIBOLD))
                        .color(t.status_success_fg),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    if let Some(tr) = s.status.trays.get_mut(&sid_allow) {
                        tr.contact_allow_pending = None;
                    }
                    s.rpc
                        .fire::<methods::ContactAnswer>((req_allow.clone(), true));
                }),
        )
        .child(
            row()
                .key(format!("status/contact-allow-no/{session_id}"))
                .items_center()
                .gap(4.0)
                .h(24.0)
                .px(9.0)
                .radius(6.0)
                .fill(t.danger_bg)
                .hover_fill(t.bg_elevated)
                .border(1.0, t.danger_border)
                
                .role("button")
                .label("Deny contact")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(icons::x(11.0, t.status_danger_fg))
                .child(
                    text("Deny")
                        .font(text_px(11.0, 15.0, weight::SEMIBOLD))
                        .color(t.status_danger_fg),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    if let Some(tr) = s.status.trays.get_mut(&sid_deny) {
                        tr.contact_allow_pending = None;
                    }
                    s.rpc
                        .fire::<methods::ContactAnswer>((req_deny.clone(), false));
                }),
        )
}

// ---------------------------------------------------------------------------
// StopHoldMenu.tsx — Stop vs Stop-and-hold-queue split button menu
// ---------------------------------------------------------------------------

pub fn stop_hold_menu(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let open = s.status.active_popover == Some(StatusPopover::StopHold);
    let menu_key = format!("status/menu/stop-hold/{session_id}");

    let sid_stop = session_id.to_string();
    let sid_hold = session_id.to_string();
    let sid_tree = session_id.to_string();

    let trigger = row()
        .key(format!("status/stop-hold-trigger/{session_id}"))
        .items_center()
        .gap(4.0)
        .h(22.0)
        .px(7.0)
        .radius(999.0)
        .fill(if open { t.danger_bg } else { t.bg_layer_2 })
        .hover_fill(t.danger_bg)
        .border(1.0, if open { t.danger_border } else { t.border_subtle })
        .role("button")
        .label("Stop or hold queue options")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(icons::square(10.0, t.status_danger_fg))
        .child(
            text("Stop")
                .font(text_px(11.0, 15.0, weight::MEDIUM))
                .color(t.status_danger_fg),
        )
        .child(icons::chevron_down(11.0, t.fg_tertiary))
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.status.active_popover = if s.status.active_popover == Some(StatusPopover::StopHold) {
                None
            } else {
                Some(StatusPopover::StopHold)
            };
        });

    let entries = if open {
        vec![
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                "stop-root",
                "Stop turn",
                DropdownMenuItemProps::default().icon(icons::square(12.0, t.fg_secondary)),
                move |s: &mut State, _tx: &mut Tx| {
                    s.status.active_popover = None;
                    s.rpc.fire::<methods::Cancel>((
                        sid_stop.clone(),
                        Some(CancelScope::Root),
                        Some(CancelReason::Stop),
                        Some(false),
                    ));
                },
            )),
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                "stop-hold-queue",
                "Stop and hold queue",
                DropdownMenuItemProps::default().icon(icons::clock(12.0, t.status_warning_fg)),
                move |s: &mut State, _tx: &mut Tx| {
                    s.status.active_popover = None;
                    s.rpc.fire::<methods::Cancel>((
                        sid_hold.clone(),
                        Some(CancelScope::Root),
                        Some(CancelReason::Stop),
                        Some(true),
                    ));
                },
            )),
            DropdownEntry::Separator,
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                "stop-tree",
                "Stop agent tree",
                DropdownMenuItemProps {
                    variant: DropdownItemVariant::Destructive,
                    icon: Some(icons::alert_circle(12.0, t.status_danger_fg)),
                    ..DropdownMenuItemProps::default()
                },
                move |s: &mut State, _tx: &mut Tx| {
                    s.status.active_popover = None;
                    s.rpc.fire::<methods::Cancel>((
                        sid_tree.clone(),
                        Some(CancelScope::Tree),
                        Some(CancelReason::Stop),
                        Some(false),
                    ));
                },
            )),
        ]
    } else {
        Vec::new()
    };

    dropdown_menu_with(
        cx,
        menu_key,
        open,
        trigger,
        entries,
        DropdownMenuProps {
            side: Side::Top,
            align: Align::End,
            side_offset: 6.0,
            min_width: 184.0,
            wire_trigger_toggle: false,
            on_close: Some(Rc::new(|s: &mut State, _tx: &mut Tx| {
                if s.status.active_popover == Some(StatusPopover::StopHold) {
                    s.status.active_popover = None;
                }
            })),
            ..DropdownMenuProps::default()
        },
    )
}

// ---------------------------------------------------------------------------
// Frozen entrypoint: view_strip
// ---------------------------------------------------------------------------

/// Render the horizontal strip of active composer pills (`AdvisorPill`, `WebPill`,
/// `DoubleChip`, `ToolEnvChips`). Returns an empty element when none are active.
pub fn view_strip(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let tray = s.status.trays.get(session_id);
    let has_advisor = tray.is_some_and(|tr| tr.advisor_enabled)
        || s.meta
            .sessions
            .get(session_id)
            .and_then(|m| m.advisor.as_ref())
            .is_some_and(|st| !matches!(st.state, AdvisorState::Off));
    let has_web = tray.is_some_and(|tr| tr.web_enabled || tr.web_provider.is_some())
        || s.panes
            .web_views
            .values()
            .any(|w| w.session == session_id);
    let has_double = tray.is_some_and(|tr| tr.double_active);
    let has_envs = tray.is_some_and(|tr| !tr.tool_envs.is_empty());

    if !has_advisor && !has_web && !has_double && !has_envs {
        return el();
    }

    let mut strip = row()
        .key(format!("status/composer-pills/{session_id}"))
        .items_center()
        .flex_wrap()
        .gap(5.0)
        .min_w(0.0);

    if has_advisor {
        strip = strip.child(advisor_pill(s, cx, session_id));
    }
    if has_web {
        strip = strip.child(web_pill(s, cx, session_id));
    }
    if has_double {
        strip = strip.child(double_chip(s, cx, session_id));
    }
    if has_envs {
        strip = strip.child(tool_env_chips(s, cx, session_id));
    }

    strip
}

// ---------------------------------------------------------------------------
// Small internal helpers
// ---------------------------------------------------------------------------

fn kv_row(cx: &Cx<State>, label: &str, value: &str) -> El {
    let t = tok(cx);
    row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .child(
            text(label.to_string())
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_tertiary)
                ,
        )
        .child(spacer())
        .child(
            text(value.to_string())
                .font(text_xs_mono(weight::MEDIUM))
                .color(t.fg_primary)
                .truncate(),
        )
}
