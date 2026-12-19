//! Subagent dashes in the compact tray bar and expanded Subagents card body.
//!
//! Ported from `crates/desktop/ui/src/components/chat/SubagentStrip.tsx`.

use rune::{Color, Cursor, Cx, El, LoopSpec, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::panes::{self, DragPayload};
use crate::status::SubagentPill;
use crate::status::tray_items::attach_tray_drag;
use crate::theme::{Tok, text_px, text_xs, text_xs_mono, tok, weight};
use crate::wire::methods;

/// Maximum number of individual subagent dashes shown inline before collapsing into `+N`.
pub const STRIP_CAP: usize = 6;

/// Resolve the mineral status color for a subagent pill (`SubagentStrip.tsx`).
pub fn subagent_color(t: &Tok, pill: &SubagentPill) -> Color {
    let st = pill.status.to_ascii_lowercase();
    if st.contains("approval") || st.contains("waiting") || st.contains("ask") {
        t.warning
    } else if st.contains("error") || st.contains("fail") {
        t.danger
    } else if pill.running || st == "running" || st == "working" || st == "thinking" {
        t.project_malachite
    } else if pill.unread {
        t.fg_accent
    } else {
        t.project_malachite.alpha(0.55)
    }
}

/// Whether a subagent is waiting on user attention (approval / ask).
pub fn is_subagent_waiting(pill: &SubagentPill) -> bool {
    let st = pill.status.to_ascii_lowercase();
    st.contains("approval") || st.contains("waiting") || st.contains("ask")
}

/// Whether a subagent is finished and eligible for "Archive finished".
pub fn is_subagent_finished(pill: &SubagentPill) -> bool {
    !pill.running && !is_subagent_waiting(pill)
}

/// `ActivityDot` (8×8 pt indicator with subtle pulse while running or waiting).
pub fn activity_dot(cx: &Cx<State>, color: Color, running: bool, waiting: bool) -> El {
    let _ = cx;
    let mut dot = el()
        .size(7.0, 7.0)
        .radius(999.0)
        .fill(color)
        
        .a11y_hidden();
    if running || waiting {
        let period = if waiting { 1.1 } else { 1.8 };
        dot = dot.looping(LoopSpec::opacity(period, 0.0, 0.3, 1.0).essential(true));
    }
    dot
}

/// Single `SubagentDash` (`h-[5px] w-4 rounded-full`) with click-to-open-chat and drag-to-split.
pub fn subagent_dash(cx: &Cx<State>, parent_id: &str, pill: &SubagentPill) -> El {
    let t = tok(cx);
    let color = subagent_color(&t, pill);
    let waiting = is_subagent_waiting(pill);
    let child_id = pill.session_id.clone();
    let title = if pill.title.is_empty() {
        pill.session_id.clone()
    } else {
        pill.title.clone()
    };

    let mut bar = el()
        .size(16.0, 5.0)
        .radius(999.0)
        .fill(color)
        .a11y_hidden();
    if pill.running || waiting {
        let period = if waiting { 1.0 } else { 1.8 };
        bar = bar.looping(LoopSpec::opacity(period, 0.0, 0.35, 1.0).essential(true));
    }

    let mut hit = row()
        .key(format!("status/subagent-dash/{parent_id}/{}", pill.session_id))
        .items_center()
        .gap(3.0)
        .h(20.0)
        .px(3.0)
        .radius(999.0)
        .hover_fill(t.bg_layer_2)
        .role("button")
        .label(format!("Subagent: {title}"))
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(bar);

    if pill.unread {
        hit = hit.child(
            el().size(4.0, 4.0)
                .radius(999.0)
                .fill(t.fg_accent)
                .a11y_hidden(),
        );
    }

    let open_id = child_id.clone();
    let hit = hit.on_press(move |s: &mut State, tx: &mut Tx| {
        panes::open_chat(s, open_id.clone(), tx);
    });

    let payload = DragPayload::Session {
        session_id: child_id,
        title: title.clone(),
    };
    attach_tray_drag(hit, payload, title)
}

/// Compact `SubagentDashes` strip (`SubagentStrip.tsx`) placed left of the center grabber.
pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let subagents = s
        .status
        .trays
        .get(session_id)
        .map(|tr| tr.subagents.as_slice())
        .unwrap_or(&[]);
    if subagents.is_empty() {
        return el();
    }
    let t = tok(cx);
    let mut strip = row()
        .key(format!("status/subagent-strip/{session_id}"))
        .items_center()
        .gap(3.0)
        .min_w(0.0);

    for pill in subagents.iter().take(STRIP_CAP) {
        strip = strip.child(subagent_dash(cx, session_id, pill));
    }

    if subagents.len() > STRIP_CAP {
        let extra = subagents.len() - STRIP_CAP;
        let sid = session_id.to_string();
        strip = strip.child(
            row()
                .key(format!("status/subagent-overflow/{session_id}"))
                .items_center()
                .h(18.0)
                .px(5.0)
                .radius(999.0)
                .fill(t.bg_layer_2)
                .hover_fill(t.bg_layer_3)
                .role("button")
                .label(format!("{extra} more subagents"))
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(
                    text(format!("+{extra}"))
                        .font(text_px(10.0, 14.0, weight::MEDIUM).family(crate::theme::font::MONO))
                        .color(t.fg_secondary),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    let tr = s.status.trays.entry(sid.clone()).or_default();
                    tr.horizon_open = true;
                    if rune::is_headless() {
                        tr.horizon_anim = 1.0;
                    }
                }),
        );
    }

    strip
}

/// Expanded Subagents card body inside `BackgroundArea`, including per-subagent rows
/// (click-to-open-chat + drag-to-split) and the "Archive finished" action calling
/// `methods::ArchiveFinishedSubagents`.
pub fn view_card_body(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let subagents = s
        .status
        .trays
        .get(session_id)
        .map(|tr| tr.subagents.as_slice())
        .unwrap_or(&[]);
    let t = tok(cx);

    let mut body = col()
        .key(format!("status/subagents-body/{session_id}"))
        .w_full()
        .min_w(0.0)
        .gap(2.0);

    let finished_count = subagents.iter().filter(|p| is_subagent_finished(p)).count();

    for pill in subagents {
        let color = subagent_color(&t, pill);
        let waiting = is_subagent_waiting(pill);
        let child_id = pill.session_id.clone();
        let title = if pill.title.is_empty() {
            pill.session_id.clone()
        } else {
            pill.title.clone()
        };
        let status_label = if pill.status.is_empty() {
            if pill.running {
                "running".to_string()
            } else {
                "done".to_string()
            }
        } else {
            pill.status.clone()
        };

        let mut item = row()
            .key(format!("status/subagent-row/{session_id}/{}", pill.session_id))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(8.0)
            .py(5.0)
            .radius(8.0)
            .hover_fill(t.bg_layer_2)
            .role("button")
            .label(format!("Open subagent {title}"))
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .child(activity_dot(cx, color, pill.running, waiting))
            .child(
                text(title.clone())
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_primary)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            );

        if pill.unread {
            item = item.child(
                el().px(5.0)
                    .py(1.0)
                    .radius(999.0)
                    .fill(t.info_bg)
                    
                    .child(
                        text("new")
                            .font(text_px(10.0, 14.0, weight::MEDIUM))
                            .color(t.status_info_fg),
                    ),
            );
        }

        item = item
            .child(
                text(status_label)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(if waiting {
                        t.status_warning_fg
                    } else {
                        t.fg_tertiary
                    })
                    ,
            )
            .child(icons::chevron_right(12.0, t.fg_tertiary));

        let open_id = child_id.clone();
        let item = item.on_press(move |s: &mut State, tx: &mut Tx| {
            panes::open_chat(s, open_id.clone(), tx);
        });
        let payload = DragPayload::Session {
            session_id: child_id,
            title: title.clone(),
        };
        body = body.child(attach_tray_drag(item, payload, title));
    }

    if finished_count > 0 {
        let sid = session_id.to_string();
        let footer = row()
            .key(format!("status/subagents-archive-bar/{session_id}"))
            .w_full()
            .items_center()
            .pt(4.0)
            .px(4.0)
            .child(spacer())
            .child(
                row()
                    .key(format!("status/subagents-archive-btn/{session_id}"))
                    .items_center()
                    .gap(5.0)
                    .h(24.0)
                    .px(8.0)
                    .radius(6.0)
                    .fill(t.bg_layer_2)
                    .hover_fill(t.bg_layer_3)
                    .border(1.0, t.border_subtle)
                    .role("button")
                    .label("Archive finished subagents")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .child(icons::archive(11.0, t.fg_secondary))
                    .child(
                        text(format!("Archive finished ({finished_count})"))
                            .font(text_px(11.0, 15.0, weight::MEDIUM))
                            .color(t.fg_secondary),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        let sid_for_cb = sid.clone();
                        if let Some(tr) = s.status.trays.get_mut(&sid) {
                            tr.subagents.retain(|p| !is_subagent_finished(p));
                        }
                        s.rpc.call::<methods::ArchiveFinishedSubagents>(
                            (sid.clone(),),
                            move |s, res, _tx| {
                                if res.is_ok()
                                    && let Some(tr) = s.status.trays.get_mut(&sid_for_cb)
                                {
                                    tr.subagents.retain(|p| !is_subagent_finished(p));
                                }
                            },
                        );
                    }),
            );
        body = body.child(footer);
    }

    body
}
