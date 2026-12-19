//! Session chrome helpers: `ObservedBar`, `Stamp`, `BroadcastDialog`, `NextSteps`, `PendingNote`,
//! `ShakeFence` / remove controls, `Reserve`, `ForkDivider`, and time/metric formatters.
//!
//! Lane: `session-transcript-messages`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/ObservedBar.tsx`
//! - `crates/desktop/ui/src/components/chat/Stamp.tsx`
//! - `crates/desktop/ui/src/components/chat/BroadcastDialog.tsx`
//! - `crates/desktop/ui/src/components/chat/NextSteps.tsx`
//! - `crates/desktop/ui/src/components/chat/PendingNote.tsx`
//! - `crates/desktop/ui/src/components/chat/ShakeFence.tsx`
//! - `crates/desktop/ui/src/components/chat/Reserve.tsx`
//! - `crates/desktop/ui/src/components/chat/disclosure.tsx`

#![allow(dead_code, unused_variables)]

use rune::{Cursor, Cx, El, LoopSpec, Tx, col, el, row, spacer, text};

use crate::app::{Route, State};
use crate::icons;
use crate::session::{OpenSheet, SessionActivity, TurnUsage, store};
use crate::sidebar::indicators;
use crate::theme::{Tok, font, radius, text_px, text_sm, text_xs, tok, weight};
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, DialogFooterProps, DialogProps, button_with,
    dialog_description, dialog_footer, dialog_header, dialog_title, dialog_with,
};
use crate::wire::methods::{Broadcast, Cancel, RemoveContext, SendInput};
use crate::wire::types::{
    AgentContextTargetInput, BroadcastRequest, BroadcastTargets, CancelReason, CancelScope,
    ContextOwner, Delivery,
};

// ---------------------------------------------------------------------------
// Disclosure helper (`disclosure.tsx` backed by `SessionSlice::expanded_keys`)
// ---------------------------------------------------------------------------

pub(crate) fn is_expanded(s: &State, session_id: &str, key: &str) -> bool {
    s.session
        .slices
        .get(session_id)
        .is_some_and(|slice| slice.expanded_keys.contains(key))
}

pub(crate) fn toggle_key(s: &mut State, session_id: &str, key: &str) {
    store::toggle_expanded(s, session_id, key);
}

// ---------------------------------------------------------------------------
// Formatting helpers (`Stamp.tsx`, `MessageReasoning.tsx`, `MessageAssistant.tsx`)
// ---------------------------------------------------------------------------

/// Formats wall-clock timestamp `ts_ms` as `HH:MM`.
pub(crate) fn format_wall_time(ts_ms: u64) -> String {
    if ts_ms == 0 {
        return String::new();
    }
    let total_secs = ts_ms / 1000;
    let mins_of_day = (total_secs / 60) % (24 * 60);
    let hours = mins_of_day / 60;
    let mins = mins_of_day % 60;
    format!("{hours:02}:{mins:02}")
}

/// Formats reasoning duration matching `MessageReasoning.tsx` (`fmtThought`).
pub(crate) fn fmt_thought(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 1 {
        if ms >= 100 {
            format!("{:.1}s", ms as f64 / 1000.0)
        } else {
            String::new()
        }
    } else if secs < 60 {
        format!("{secs}s")
    } else {
        let m = secs / 60;
        let rem = secs % 60;
        if rem == 0 {
            format!("{m}m")
        } else {
            format!("{m}m {rem}s")
        }
    }
}

pub(crate) fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 10_000 {
        format!("{}k", n / 1000)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

pub(crate) fn format_cost(cost_usd: f64) -> String {
    if cost_usd <= 0.0 || !cost_usd.is_finite() {
        return String::new();
    }
    if cost_usd < 0.01 {
        format!("${cost_usd:.4}")
    } else {
        format!("${cost_usd:.2}")
    }
}

/// Builds the footer stamp label for an assistant turn (model · tokens · cost · wall-clock).
pub(crate) fn assistant_stamp_label(
    model: Option<&str>,
    usage: Option<&TurnUsage>,
    stamp: Option<&str>,
    ts_ms: u64,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(m) = model.filter(|m| !m.trim().is_empty()) {
        let short = m.rsplit('/').next().unwrap_or(m);
        parts.push(short.to_string());
    }
    if let Some(u) = usage {
        let total = u.input_tokens + u.output_tokens;
        if total > 0 {
            parts.push(format!(
                "{} in / {} out",
                format_tokens(u.input_tokens),
                format_tokens(u.output_tokens)
            ));
        }
        let c = format_cost(u.cost_usd);
        if !c.is_empty() {
            parts.push(c);
        }
    }
    if let Some(st) = stamp.filter(|s| !s.trim().is_empty()) {
        let now_ms = crate::composer_meta::money::now_ms();
        let formatted = crate::session::describe::format_at(st, now_ms);
        parts.push(formatted);
    } else if ts_ms > 0 {
        let wall = format_wall_time(ts_ms);
        if !wall.is_empty() {
            parts.push(wall);
        }
    }
    parts.join(" · ")
}

// ---------------------------------------------------------------------------
// Frozen seam: `view_stamp` (`Stamp.tsx`)
// ---------------------------------------------------------------------------

/// Hover-revealed or quiet metadata stamp (`text-[11px] tabular-nums text-fg-tertiary`).
pub fn view_stamp(_s: &State, cx: &mut Cx<State>, label: &str) -> El {
    if label.trim().is_empty() {
        return el();
    }
    let t = tok(cx);
    text(label)
        .font(text_px(11.0, 14.0, weight::NORMAL))
        .color(t.fg_tertiary)
        .truncate()
}

// ---------------------------------------------------------------------------
// Frozen seam: `view_observed_bar` (`ObservedBar.tsx`)
// ---------------------------------------------------------------------------

/// Renders the read-only / observed footer bar in place of the composer when viewing a child
/// subagent, read-only session, or externally driven session (`ObservedBar.tsx`).
pub fn view_observed_bar(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let slice = s.session.slices.get(session_id);
    let running = slice.is_some_and(|sl| sl.running);
    let summary = s
        .sidebar
        .store
        .sessions
        .iter()
        .find(|sess| sess.id == session_id);
    let parent_id = summary.and_then(|sess| sess.parent.clone());
    let source_label = summary
        .and_then(|sess| sess.agent.as_deref())
        .or_else(|| summary.and_then(|sess| sess.desk.as_deref()))
        .or_else(|| summary.and_then(|sess| sess.name.as_deref()))
        .unwrap_or("observed");

    let dot = if running {
        let d = el()
            .key(format!("session/{session_id}/observed/dot"))
            .size(8.0, 8.0)
            .radius(radius::FULL)
            .fill(t.fg_accent);
        if rune::is_headless() {
            d
        } else {
            d.looping(LoopSpec::opacity(1.6, 0.0, 0.35, 1.0))
        }
    } else {
        el()
            .key(format!("session/{session_id}/observed/dot"))
            .size(8.0, 8.0)
            .radius(radius::FULL)
            .fill(t.fg_tertiary.alpha(0.5))
    };

    let status_copy = if running {
        if parent_id.is_some() {
            "Subagent running · watching live"
        } else {
            "Watching live · read-only"
        }
    } else if parent_id.is_some() {
        "Subagent session · read-only"
    } else {
        "Read-only session"
    };

    let mut bar = row()
        .key(format!("session/{session_id}/observed-bar"))
        .w_full()
        .min_w(0.0)
        .max_w(if slice.is_some_and(|sl| sl.wide) {
            1229.0
        } else {
            768.0
        })
        .self_center()
        .px(14.0)
        .py(10.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .items_center()
        .gap(10.0)
        .child(dot)
        .child(icons::eye(14.0, t.fg_tertiary))
        .child(
            text(status_copy)
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary)
                .truncate()
                .min_w(0.0),
        )
        .child(
            row()
                .px(6.0)
                .py(2.0)
                .radius(radius::SM)
                .fill(t.bg_layer_2.alpha(0.75))
                .child(
                    text(source_label)
                        .font(text_px(10.0, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary),
                ),
        )
        .child(spacer());

    if let Some(parent) = parent_id {
        let parent_for_click = parent.clone();
        bar = bar.child(
            button_with(
                cx,
                "Open parent",
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("session/{session_id}/observed/open-parent")),
            )
            .on_press(move |st: &mut State, tx: &mut Tx| {
                crate::app::navigate(st, Route::Session(parent_for_click.clone()), tx);
            }),
        );
    }

    if running {
        let sid_stop = session_id.to_string();
        bar = bar.child(
            button_with(
                cx,
                vec![
                    icons::square(10.0, t.status_danger_fg),
                    text("Stop")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.status_danger_fg),
                ],
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("session/{session_id}/observed/stop")),
            )
            .border(1.0, t.status_danger_border.alpha(0.5))
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                st.rpc.call::<Cancel>(
                    (
                        sid_stop.clone(),
                        Some(CancelScope::Root),
                        Some(CancelReason::Stop),
                        None,
                    ),
                    |_st, _res, _tx| {},
                );
            }),
        );
    }

    col()
        .key(format!("session/{session_id}/observed-bar-wrap"))
        .w_full()
        .px(16.0)
        .pb(12.0)
        .pt(4.0)
        .child(bar)
}

// ---------------------------------------------------------------------------
// Frozen seam: `view_broadcast_dialog` (`BroadcastDialog.tsx`)
// ---------------------------------------------------------------------------

/// Modal dialog for broadcasting a message to multiple sessions (`Broadcast` RPC).
pub fn view_broadcast_dialog(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let is_open = matches!(
        s.session.open_sheet,
        Some((ref sid, OpenSheet::Broadcast)) if sid == session_id
    );
    if !is_open {
        return el().key(format!("session/{session_id}/broadcast-closed"));
    }

    let t = tok(cx);
    let target_roots = is_expanded(s, session_id, "broadcast/target-roots");
    let next_turn = is_expanded(s, session_id, "broadcast/delivery-next-turn");
    let sending = is_expanded(s, session_id, "broadcast/sending");
    let draft_text = s.composer.editor.text.trim().to_string();

    let running_count = s
        .sidebar
        .store
        .sessions
        .iter()
        .filter(|sess| {
            sess.parent.is_none()
                && s.sidebar
                    .store
                    .activities
                    .get(&sess.id)
                    .is_some_and(|a| *a != crate::sidebar::store::LiveActivity::Idle)
        })
        .count();
    let roots_count = s
        .sidebar
        .store
        .sessions
        .iter()
        .filter(|sess| sess.parent.is_none())
        .count();

    let sid_t1 = session_id.to_string();
    let sid_t2 = session_id.to_string();
    let sid_d1 = session_id.to_string();
    let sid_d2 = session_id.to_string();
    let sid_send = session_id.to_string();
    let draft_for_send = draft_text.clone();
    let can_send = !draft_text.is_empty() && !sending;

    let body = col()
        .w_full()
        .gap(14.0)
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some(&format!("session/{session_id}/broadcast/title")),
                "Broadcast message",
            ),
            dialog_description(
                cx,
                Some(&format!("session/{session_id}/broadcast/desc")),
                "Send your current composer draft to multiple active sessions at once.",
            ),
        ]))
        .child(
            col()
                .gap(6.0)
                .child(
                    text("Recipients")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(
                    row()
                        .gap(8.0)
                        .child(
                            button_with(
                                cx,
                                format!("Running ({running_count})"),
                                ButtonProps::new(
                                    if !target_roots {
                                        ButtonVariant::Default
                                    } else {
                                        ButtonVariant::Outline
                                    },
                                    ButtonSize::Sm,
                                )
                                .key(format!("session/{session_id}/broadcast/tgt-running")),
                            )
                            .on_press(move |st: &mut State, _tx: &mut Tx| {
                                if let Some(sl) = st.session.slices.get_mut(&sid_t1) {
                                    sl.expanded_keys.remove("broadcast/target-roots");
                                }
                            }),
                        )
                        .child(
                            button_with(
                                cx,
                                format!("All roots ({roots_count})"),
                                ButtonProps::new(
                                    if target_roots {
                                        ButtonVariant::Default
                                    } else {
                                        ButtonVariant::Outline
                                    },
                                    ButtonSize::Sm,
                                )
                                .key(format!("session/{session_id}/broadcast/tgt-roots")),
                            )
                            .on_press(move |st: &mut State, _tx: &mut Tx| {
                                if let Some(sl) = st.session.slices.get_mut(&sid_t2) {
                                    sl.expanded_keys
                                        .insert("broadcast/target-roots".to_string());
                                }
                            }),
                        ),
                ),
        )
        .child(
            col()
                .gap(6.0)
                .child(
                    text("Delivery on busy sessions")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(
                    row()
                        .gap(8.0)
                        .child(
                            button_with(
                                cx,
                                "Steer immediately",
                                ButtonProps::new(
                                    if !next_turn {
                                        ButtonVariant::Default
                                    } else {
                                        ButtonVariant::Outline
                                    },
                                    ButtonSize::Sm,
                                )
                                .key(format!("session/{session_id}/broadcast/del-steer")),
                            )
                            .on_press(move |st: &mut State, _tx: &mut Tx| {
                                if let Some(sl) = st.session.slices.get_mut(&sid_d1) {
                                    sl.expanded_keys.remove("broadcast/delivery-next-turn");
                                }
                            }),
                        )
                        .child(
                            button_with(
                                cx,
                                "Queue for next turn",
                                ButtonProps::new(
                                    if next_turn {
                                        ButtonVariant::Default
                                    } else {
                                        ButtonVariant::Outline
                                    },
                                    ButtonSize::Sm,
                                )
                                .key(format!("session/{session_id}/broadcast/del-next")),
                            )
                            .on_press(move |st: &mut State, _tx: &mut Tx| {
                                if let Some(sl) = st.session.slices.get_mut(&sid_d2) {
                                    sl.expanded_keys
                                        .insert("broadcast/delivery-next-turn".to_string());
                                }
                            }),
                        ),
                ),
        )
        .child(
            col()
                .gap(4.0)
                .child(
                    text("Message preview")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(
                    el()
                        .w_full()
                        .min_h(56.0)
                        .max_h(160.0)
                        .padding(10.0)
                        .radius(radius::MD)
                        .fill(t.bg_layer_2.alpha(0.6))
                        .border(1.0, t.border_subtle)
                        .child(if draft_text.is_empty() {
                            text("Type your broadcast message in the composer first.")
                                .font(text_sm(weight::NORMAL))
                                .color(t.fg_tertiary)
                                .wrap()
                        } else {
                            text(draft_text)
                                .font(text_sm(weight::NORMAL))
                                .color(t.fg_primary)
                                .wrap()
                        }),
                ),
        )
        .child(dialog_footer(
            cx,
            vec![
                button_with(
                    cx,
                    "Cancel",
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                        .key(format!("session/{session_id}/broadcast/cancel")),
                )
                .on_press(|st: &mut State, _tx: &mut Tx| {
                    st.session.open_sheet = None;
                }),
                button_with(
                    cx,
                    if sending { "Sending…" } else { "Broadcast" },
                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                        .key(format!("session/{session_id}/broadcast/send"))
                        .disabled(!can_send)
                        .default_button(true),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    if draft_for_send.is_empty() {
                        return;
                    }
                    let targets = if target_roots {
                        BroadcastTargets::Roots
                    } else {
                        BroadcastTargets::Running
                    };
                    let delivery = if next_turn {
                        Delivery::NextTurn
                    } else {
                        Delivery::Steer
                    };
                    if let Some(sl) = st.session.slices.get_mut(&sid_send) {
                        sl.expanded_keys.insert("broadcast/sending".to_string());
                    }
                    let sid_done = sid_send.clone();
                    let req = BroadcastRequest {
                        delivery: Some(delivery),
                        dry_run: None,
                        files: None,
                        targets,
                        text: draft_for_send.clone(),
                    };
                    st.rpc.call::<Broadcast>((req,), move |st, _res, _tx| {
                        if let Some(sl) = st.session.slices.get_mut(&sid_done) {
                            sl.expanded_keys.remove("broadcast/sending");
                        }
                        st.session.open_sheet = None;
                    });
                }),
            ],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        format!("session/{session_id}/broadcast-dialog"),
        true,
        body,
        DialogProps::default()
            .max_width(480.0)
            .a11y_label("Broadcast message")
            .on_close(|st: &mut State, _tx: &mut Tx| {
                st.session.open_sheet = None;
            }),
    )
}

// ---------------------------------------------------------------------------
// ShakeFence & Remove from context (`ShakeFence.tsx`, `shake.ts`)
// ---------------------------------------------------------------------------

/// Sends `RemoveContext` for a single message row by store `seq`.
pub(crate) fn remove_message_from_context(s: &mut State, session_id: &str, seq: i64) {
    let sid = session_id.to_string();
    let targets = vec![AgentContextTargetInput::Message { seq }];
    s.rpc.call::<RemoveContext>(
        (sid.clone(), String::new(), targets),
        move |st, res, _tx| {
            if res.is_ok()
                && let Some(slice) = st.session.slices.get_mut(&sid)
            {
                for entry in &mut slice.entries {
                    if entry.seq == Some(seq) {
                        entry.removed = true;
                    }
                }
                slice.rows_version = slice.rows_version.wrapping_add(1);
            }
        },
    );
}

/// Sends `RemoveContext` for a single surface fence inside an assistant reply.
pub(crate) fn remove_fence_from_context(
    s: &mut State,
    session_id: &str,
    seq: i64,
    fence_index: u32,
) {
    let sid = session_id.to_string();
    let targets = vec![AgentContextTargetInput::Fence {
        index: fence_index,
        owner: ContextOwner::Message { seq },
        part: 0,
    }];
    s.rpc
        .call::<RemoveContext>((sid, String::new(), targets), |_st, _res, _tx| {});
}

/// Small icon button for removing a message or surface fence from context.
pub(crate) fn view_remove_button(
    t: &Tok,
    key: String,
    session_id: &str,
    seq: i64,
    tooltip: &str,
) -> El {
    let sid = session_id.to_string();
    el()
        .key(key)
        .role("button")
        .label(tooltip)
        .size(24.0, 24.0)
        .center()
        .radius(radius::SM)
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .help(tooltip)
        .child(icons::trash_2(13.0, t.fg_tertiary))
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            remove_message_from_context(st, &sid, seq);
        })
}

/// Wraps a custom surface fence (`json-render`, `openui`, `mermaid`, `typst`, `model3d`,
/// `widget`) with a hover-revealed corner remove-from-context control (`ShakeFence.tsx`).
pub(crate) fn view_shake_fence_wrapper(
    s: &State,
    cx: &mut Cx<State>,
    session_id: &str,
    entry_id: &str,
    seq: Option<i64>,
    fence_index: u32,
    label: &str,
    read_only: bool,
    streaming: bool,
    inner: El,
) -> El {
    let t = tok(cx);
    let removed_key = format!("fence-removed/{entry_id}/{fence_index}");
    if is_expanded(s, session_id, &removed_key) {
        return view_removed_fence(s, cx, session_id, entry_id, fence_index, label, inner);
    }

    let Some(msg_seq) = seq else {
        return inner;
    };
    if read_only || streaming {
        return inner;
    }

    let sid = session_id.to_string();
    let rm_key = removed_key.clone();
    el()
        .key(format!(
            "session/{session_id}/shake-fence/{entry_id}/{fence_index}"
        ))
        .w_full()
        .min_w(0.0)
        .hover_group()
        .child(inner)
        .child(
            el()
                .key(format!(
                    "session/{session_id}/shake-fence-btn/{entry_id}/{fence_index}"
                ))
                .role("button")
                .label(format!("Remove {label} from context"))
                .pin(Some(6.0), Some(6.0), None, None)
                .group_opacity(0.0, 1.0)
                .size(24.0, 24.0)
                .center()
                .radius(radius::SM)
                .fill(t.bg_layer_1.alpha(0.92))
                .hover_fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .help(format!("Remove {label} from context"))
                .child(icons::trash_2(12.0, t.fg_tertiary))
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    remove_fence_from_context(st, &sid, msg_seq, fence_index);
                    if let Some(sl) = st.session.slices.get_mut(&sid) {
                        sl.expanded_keys.insert(rm_key.clone());
                    }
                }),
        )
}

/// Collapsed marker for a fence removed from context (`RemovedFence` in `ShakeFence.tsx`).
pub(crate) fn view_removed_fence(
    s: &State,
    cx: &mut Cx<State>,
    session_id: &str,
    entry_id: &str,
    fence_index: u32,
    label: &str,
    inner: El,
) -> El {
    let t = tok(cx);
    let open_key = format!("removed-fence-open/{entry_id}/{fence_index}");
    let open = is_expanded(s, session_id, &open_key);
    let sid = session_id.to_string();
    let k_toggle = open_key.clone();

    let mut box_el = col()
        .key(format!(
            "session/{session_id}/removed-fence/{entry_id}/{fence_index}"
        ))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .px(12.0)
                .py(8.0)
                .radius(radius::SM)
                .border(1.0, t.border_subtle)
                .fill(t.bg_layer_1.alpha(0.5))
                .child(icons::trash_2(13.0, t.fg_tertiary))
                .child(
                    text(format!("Removed from context · {label}"))
                        .font(text_xs(weight::NORMAL).italic())
                        .color(t.fg_tertiary)
                        .truncate()
                        .min_w(0.0)
                        .grow(1.0),
                )
                .child(
                    el()
                        .key(format!(
                            "session/{session_id}/removed-fence-toggle/{entry_id}/{fence_index}"
                        ))
                        .role("button")
                        .label(if open { "Hide original" } else { "View original" })
                        .px(8.0)
                        .py(4.0)
                        .radius(radius::SM)
                        .hover_fill(t.bg_layer_2)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .child(
                            text(if open { "Hide original" } else { "View original" })
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_secondary),
                        )
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            toggle_key(st, &sid, &k_toggle);
                        }),
                ),
        );

    if open {
        box_el = box_el.child(el().w_full().min_w(0.0).opacity(0.7).child(inner));
    }
    box_el
}

// ---------------------------------------------------------------------------
// Reserve helper (`Reserve.tsx`)
// ---------------------------------------------------------------------------

/// Reserves a minimum height for async cards while loading so the virtualized transcript stays
/// height-stable without layout jumps (`Reserve.tsx`).
pub(crate) fn view_reserve(key: String, min_height: Option<f32>, child: El) -> El {
    let mut wrap = el().key(key).w_full().min_w(0.0);
    if let Some(h) = min_height.filter(|h| *h > 0.0) {
        wrap = wrap.min_h(h);
    }
    wrap.child(child)
}

// ---------------------------------------------------------------------------
// Transcript tail widgets: `PendingNote`, `NextSteps`, `ActivityLine`, `ForkDivider`
// ---------------------------------------------------------------------------

/// Subtle bubble showing an optimistic queued / pending note at the bottom of the transcript
/// (`PendingNote.tsx`).
pub(crate) fn view_pending_note(
    cx: &mut Cx<State>,
    session_id: &str,
    idx: usize,
    text_body: &str,
) -> El {
    let t = tok(cx);
    row()
        .key(format!("session/{session_id}/pending-note/{idx}"))
        .w_full()
        .min_w(0.0)
        .justify_end()
        .py(4.0)
        .child(
            row()
                .max_w(520.0)
                .px(14.0)
                .py(8.0)
                .radius(18.0)
                .fill(t.bg_layer_2.alpha(0.65))
                .border(1.0, t.border_subtle)
                .items_center()
                .gap(8.0)
                .child(icons::clock(12.0, t.fg_tertiary))
                .child(
                    text(text_body)
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                ),
        )
}

/// Clickable suggested follow-up pills rendered after an idle assistant turn (`NextSteps.tsx`).
pub(crate) fn view_next_steps(
    cx: &mut Cx<State>,
    session_id: &str,
    steps: &[String],
    read_only: bool,
) -> El {
    if steps.is_empty() || read_only {
        return el().key(format!("session/{session_id}/next-steps-empty"));
    }
    let t = tok(cx);
    let mut wrap = row()
        .key(format!("session/{session_id}/next-steps"))
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gap(8.0)
        .pt(8.0)
        .pb(4.0);

    for (idx, step) in steps.iter().enumerate() {
        let sid = session_id.to_string();
        let prompt = step.clone();
        wrap = wrap.child(
            row()
                .key(format!("session/{session_id}/next-step/{idx}"))
                .role("button")
                .label(format!("Send follow-up: {step}"))
                .items_center()
                .gap(6.0)
                .px(12.0)
                .py(7.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_1)
                .hover_fill(t.bg_layer_2)
                .border(1.0, t.border_default)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .child(icons::sparkles(12.0, t.fg_accent))
                .child(
                    text(step.clone())
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_primary)
                        .wrap(),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    if let Some(sl) = st.session.slices.get_mut(&sid) {
                        sl.next_steps.clear();
                    }
                    st.rpc.call::<SendInput>(
                        (Some(sid.clone()), prompt.clone(), Vec::new(), None, None),
                        |_st, _res, _tx| {},
                    );
                }),
        );
    }

    wrap
}

/// Live activity line at the bottom of the transcript while the session is working
/// (`Transcript.tsx`).
pub(crate) fn view_activity_line(
    cx: &mut Cx<State>,
    session_id: &str,
    activity: SessionActivity,
    status_text: Option<&str>,
) -> El {
    let t = tok(cx);
    let label = status_text
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match activity {
            SessionActivity::Thinking => "Thinking…".to_string(),
            SessionActivity::Streaming => "Writing…".to_string(),
            SessionActivity::ToolRunning => "Working…".to_string(),
            SessionActivity::WaitingApproval => "Waiting for approval…".to_string(),
            SessionActivity::WaitingAsk => "Waiting for your answer…".to_string(),
            SessionActivity::Compacting => "Compacting context…".to_string(),
            SessionActivity::Idle => "Working…".to_string(),
        });

    row()
        .key(format!("session/{session_id}/activity-line"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .py(8.0)
        .child(indicators::thinking_indicator(14.0, t.fg_accent))
        .child(
            text(label)
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_tertiary)
                .truncate()
                .min_w(0.0),
        )
}

/// Hairline fork divider rendered at the fork point (`Forked from s0 · seq N`).
pub(crate) fn view_fork_divider(
    cx: &mut Cx<State>,
    session_id: &str,
    parent_label: &str,
    fork_seq: i64,
) -> El {
    let t = tok(cx);
    let label = format!("Forked from {parent_label} · seq {fork_seq}");
    row()
        .key(format!("session/{session_id}/fork-divider/{fork_seq}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(10.0)
        .py(10.0)
        .child(el().h(1.0).grow(1.0).fill(t.border_subtle))
        .child(
            row()
                .items_center()
                .gap(5.0)
                .px(8.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(icons::git_fork(11.0, t.fg_tertiary))
                .child(
                    text(label)
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary),
                ),
        )
        .child(el().h(1.0).grow(1.0).fill(t.border_subtle))
}

/// Small serif editorial accent helper.
pub(crate) fn serif_style(size: f32, lh: f32) -> rune::TextStyle {
    rune::TextStyle::new(size, weight::NORMAL)
        .lh(lh)
        .family(font::SERIF)
}
