//! Outbound peer dispatch card (`SendCard`) and collapsible sent-results row (`SentResults`).
//!
//! Lane: `session-peers-harness`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/SendCard.tsx`
//! - `crates/desktop/ui/src/components/chat/SentResults.tsx`

#![allow(dead_code)]

use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, el, row, spacer, text};
use serde_json::Value;

use crate::app::{Route, State, navigate};
use crate::composer_meta::money::{ago, now_ms};
use crate::icons;
use crate::session::message_peer::{
    Directory, NIL, SentReceipt, Track, TrackTone, cached_peer_record, card_shell, chip, clock_el,
    fetch_peer_record, first_line, is_expanded, is_recently_copied, is_terminal, mark_copied,
    markdown_el, neutral_chip, parse_receipts, resolve_sender, sender_circle, sender_color,
    short_id, spinner, toggle_expanded, track_of,
};
use crate::session::{CardCtx, Entry, EntryKind, ToolStatus};
use crate::theme::{Tok, radius, text_px, text_xs_mono, tok, weight};
use crate::ui::{ButtonSize, ButtonVariant, button};
use crate::wire::types::{ContactFile, PeerMessageState};

/// Max recipient chips shown before collapsing behind `+N more` (`CHIPS = 6` in `SendCard.tsx`).
const CHIPS: usize = 6;

fn parse_recipients(input: &Value) -> Vec<String> {
    let Some(obj) = input.as_object() else {
        return Vec::new();
    };
    let field = obj
        .get("to")
        .or_else(|| obj.get("recipients"))
        .or_else(|| obj.get("recipient"));
    match field {
        Some(Value::String(s)) if !s.trim().is_empty() => vec![s.trim().to_string()],
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_message(input: &Value) -> String {
    let Some(obj) = input.as_object() else {
        return String::new();
    };
    obj.get("message")
        .or_else(|| obj.get("text"))
        .or_else(|| obj.get("body"))
        .or_else(|| obj.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn parse_input_files(input: &Value) -> Vec<String> {
    let Some(arr) = input.get("files").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| {
            v.as_str()
                .map(String::from)
                .or_else(|| v.get("path").and_then(Value::as_str).map(String::from))
                .or_else(|| v.get("name").and_then(Value::as_str).map(String::from))
        })
        .collect()
}

fn parse_awaited(input: &Value, meta: &Value) -> bool {
    let check = |v: &Value| {
        v.get("await_reply")
            .or_else(|| v.get("wait"))
            .or_else(|| v.get("expect_reply"))
            .or_else(|| v.get("awaited"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    check(input) || check(meta)
}

/// Find the transcript entry ID corresponding to a reply to `exchange_id` (if already in slice),
/// otherwise fall back to `exchange_id` so `scroll::request_jump` can still locate it.
fn find_reply_target_id(s: &State, session_id: &str, receipt: &SentReceipt) -> String {
    if let Some(slice) = s.session.slices.get(session_id) {
        for e in &slice.entries {
            if let EntryKind::Peer { origin_id, .. } = &e.kind {
                if origin_id == &receipt.id {
                    return e.id.clone();
                }
                if let Some(rt) = &receipt.reply_to
                    && origin_id == rt
                {
                    return e.id.clone();
                }
            }
        }
    }
    if !receipt.id.is_empty() && receipt.id != NIL {
        receipt.id.clone()
    } else {
        receipt.to.clone()
    }
}

/// Visual 3-step delivery track (`Sent` -> `Read` -> `Answered`) matching `TrackLine` in `SendCard.tsx`.
fn track_line(t: &Tok, track: &Track, running: bool) -> El {
    let accent = match track.tone {
        TrackTone::Success => t.success,
        TrackTone::Warning => t.warning,
        TrackTone::Danger => t.danger,
        TrackTone::Muted => t.fg_accent,
    };

    let steps: [(u8, &str); 3] = [(1, "Sent"), (2, "Read"), (3, "Answered")];
    let mut line = row().items_center().gap(6.0).flex_wrap();

    for (i, (step_num, label)) in steps.iter().enumerate() {
        let reached = track.step >= *step_num;
        let is_current = track.step == *step_num;
        let dot_color = if is_current {
            accent
        } else if reached {
            t.fg_secondary
        } else {
            t.border_strong
        };
        let lbl_color = if is_current {
            if track.tone == TrackTone::Muted {
                t.fg_primary
            } else {
                accent
            }
        } else if reached {
            t.fg_secondary
        } else {
            t.fg_tertiary
        };

        if i > 0 {
            let conn_color = if track.step >= *step_num {
                t.border_strong
            } else {
                t.border_subtle
            };
            line = line.child(el().w(16.0).h(1.0).fill(conn_color));
        }

        let dot = if running && is_current {
            spinner(10.0, accent)
        } else {
            el().size(6.0, 6.0)
                .radius(radius::FULL)
                .fill(dot_color)
        };

        let display_label = if is_current { track.label } else { *label };
        line = line.child(
            row()
                .items_center()
                .gap(4.0)
                .child(dot)
                .child(
                    text(display_label)
                        .font(text_px(
                            11.0,
                            14.0,
                            if is_current {
                                weight::SEMIBOLD
                            } else {
                                weight::NORMAL
                            },
                        ))
                        .color(lbl_color)
                        .single_line(),
                ),
        );
    }

    line
}

/// Status note row (`Note` in `SendCard.tsx`) with semantic icon (`Hourglass`, `X`, `CircleHelp`).
fn track_note(t: &Tok, state: PeerMessageState, tone: TrackTone, note: &str) -> El {
    let (fg, bg, border) = match tone {
        TrackTone::Danger => (t.danger, t.danger_bg, t.danger_border.alpha(0.35)),
        TrackTone::Warning => (t.warning, t.warning_bg, t.warning_border.alpha(0.35)),
        TrackTone::Success => (t.success, t.success_bg, t.success_border.alpha(0.35)),
        TrackTone::Muted => (t.fg_secondary, t.bg_layer_1, t.border_subtle),
    };

    let icon = match state {
        PeerMessageState::Held | PeerMessageState::Accepted | PeerMessageState::Consumed => {
            icons::hourglass(12.0, fg)
        }
        PeerMessageState::Failed | PeerMessageState::Suppressed => icons::x(12.0, fg),
        PeerMessageState::Unknown => icons::circle_help(12.0, fg),
        PeerMessageState::Replied => icons::check(12.0, fg),
    };

    row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .px(8.0)
        .py(5.0)
        .radius(radius::SM)
        .fill(bg)
        .border(1.0, border)
        .child(icon)
        .child(
            text(note.to_string())
                .font(text_px(11.5, 15.0, weight::NORMAL))
                .color(fg)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
}

/// Recipient chip (clickable when local session, shows mineral dot + display name + status dot).
fn recipient_chip(
    s: &State,
    t: &Tok,
    key: String,
    to: &str,
    state: Option<PeerMessageState>,
) -> El {
    let resolved = resolve_sender(s, to, None, &Directory::default());
    let dot_col = match state {
        Some(PeerMessageState::Replied) => Some(t.success),
        Some(PeerMessageState::Failed) => Some(t.danger),
        Some(PeerMessageState::Held | PeerMessageState::Suppressed | PeerMessageState::Unknown) => {
            Some(t.warning)
        }
        Some(PeerMessageState::Consumed) => Some(t.info),
        Some(PeerMessageState::Accepted) => Some(t.fg_tertiary),
        None => None,
    };

    let mut pill = row()
        .key(key)
        .items_center()
        .gap(5.0)
        .px(6.0)
        .py(2.0)
        .radius(radius::FULL)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(sender_circle(t, &resolved.address, &resolved.name, 16.0))
        .child(
            text(resolved.name)
                .font(text_px(12.0, 15.0, weight::MEDIUM))
                .color(t.fg_primary)
                .single_line()
                .truncate(),
        );

    if let Some(dc) = dot_col {
        pill = pill.child(el().size(6.0, 6.0).radius(radius::FULL).fill(dc));
    }

    if let Some(sid) = resolved.session_id {
        pill = pill
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                navigate(s, Route::Session(sid.clone()), tx);
            });
    }

    pill
}

/// Reply block (`Answer` in `SendCard.tsx`) with `"· jump to message ↓"` calling
/// `crate::session::scroll::request_jump`.
fn answer_block(
    s: &State,
    cx: &Cx<State>,
    session_id: &str,
    key_prefix: &str,
    receipt: &SentReceipt,
) -> El {
    let t = tok(cx);
    let replier_addr = receipt
        .answered_by
        .as_deref()
        .filter(|v| !v.is_empty())
        .unwrap_or(receipt.to.as_str());
    let replier = resolve_sender(s, replier_addr, None, &Directory::default());
    let accent = sender_color(t, &replier.address);

    let target_id = find_reply_target_id(s, session_id, receipt);
    let sid_jump = session_id.to_string();

    let mut header = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(sender_circle(t, &replier.address, &replier.name, 18.0))
        .child(
            text(replier.name)
                .font(text_px(12.0, 16.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .single_line(),
        )
        .child(
            text("answered")
                .font(text_px(11.5, 16.0, weight::NORMAL))
                .color(t.success)
                .single_line(),
        );

    header = header.child(spacer()).child(
        row()
            .key(format!("{key_prefix}/jump-{}", receipt.id))
            .items_center()
            .gap(3.0)
            .px(6.0)
            .py(2.0)
            .radius(radius::SM)
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                crate::session::scroll::request_jump(s, &sid_jump, target_id.clone(), tx);
            })
            .child(
                text("· jump to message ↓")
                    .font(text_px(11.5, 15.0, weight::MEDIUM))
                    .color(t.fg_accent)
                    .single_line(),
            ),
    );

    let mut inner = col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .px(10.0)
        .py(8.0)
        .radius(radius::SM)
        .border_sides([0.0, 0.0, 0.0, 2.5], accent)
        .child(header);

    if let Some(reply_body) = receipt.reply.as_deref().filter(|v| !v.trim().is_empty()) {
        inner = inner.child(markdown_el(
            cx,
            format!("{key_prefix}/answer-md-{}", receipt.id),
            reply_body,
        ));
    }

    col()
        .key(format!("{key_prefix}/answer-{}", receipt.id))
        .w_full()
        .min_w(0.0)
        .radius(radius::SM)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(inner)
}

/// Frozen skeleton entry point for outbound peer dispatch (`SendCard`).
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let EntryKind::Tool {
        call_id,
        name: _tool_name,
        input,
        output,
        status,
        started_ms,
        ended_ms,
        meta,
    } = &entry.kind
    else {
        return el();
    };

    let t = tok(cx);
    let key_prefix = format!("send-card/{}/{}", ctx.pane_leaf, entry.id);
    let details_key = format!("send-details:{}", entry.id);
    let more_chips_key = format!("send-chips:{}", entry.id);
    let full_msg_key = format!("send-msg-full:{}", entry.id);

    let details_open = is_expanded(s, ctx.session_id, &details_key);
    let all_chips = is_expanded(s, ctx.session_id, &more_chips_key);
    let full_msg = is_expanded(s, ctx.session_id, &full_msg_key);

    let recipients = parse_recipients(input);
    let message = parse_message(input);
    let input_files = parse_input_files(input);
    let awaited = parse_awaited(input, meta);
    let parsed = parse_receipts(output.as_ref());

    // Merge parsed receipts with any hydrated live `PeerRecord` from cache
    let mut receipts: Vec<SentReceipt> = parsed.receipts;
    let mut live_files: Vec<ContactFile> = Vec::new();
    for r in &mut receipts {
        if !r.id.is_empty()
            && r.id != NIL
            && let Some(rec) = cached_peer_record(ctx.session_id, &r.id)
        {
            r.state = rec.receipt.state;
            if rec.receipt.reply.is_some() {
                r.reply = rec.receipt.reply;
            }
            if rec.receipt.answered_by.is_some() {
                r.answered_by = rec.receipt.answered_by;
            }
            if rec.receipt.error.is_some() {
                r.error = rec.receipt.error;
            }
            if rec.receipt.reply_to.is_some() {
                r.reply_to = rec.receipt.reply_to;
            }
            live_files.extend(rec.files);
        }
    }

    // Build effective recipient list (prefer receipts when present, fallback to input `to`)
    let chip_targets: Vec<(String, Option<PeerMessageState>)> = if !receipts.is_empty() {
        receipts
            .iter()
            .map(|r| {
                let addr = if r.to.is_empty() {
                    recipients.first().cloned().unwrap_or_default()
                } else {
                    r.to.clone()
                };
                (addr, Some(r.state))
            })
            .collect()
    } else {
        recipients.iter().map(|r| (r.clone(), None)).collect()
    };

    let running = matches!(status, ToolStatus::Running);
    let ts_ms = ended_ms.unwrap_or(if *started_ms > 0 {
        *started_ms
    } else {
        entry.ts_ms
    });
    let clock = if ts_ms > 0 {
        ago(ts_ms, now_ms())
    } else {
        String::new()
    };

    // Overall status pill
    let status_pill: Option<El> = if running {
        Some(chip(
            if awaited { "Waiting…" } else { "Sending…" },
            t.info,
            t.info_bg,
            Some(t.info_border.alpha(0.4)),
        ))
    } else if matches!(status, ToolStatus::Interrupted) {
        Some(chip(
            "Interrupted",
            t.warning,
            t.warning_bg,
            Some(t.warning_border.alpha(0.45)),
        ))
    } else if matches!(status, ToolStatus::Error) && receipts.is_empty() {
        Some(chip(
            "Failed",
            t.danger,
            t.danger_bg,
            Some(t.danger_border.alpha(0.45)),
        ))
    } else if receipts.len() == 1 {
        let tr = track_of(receipts[0].state, receipts[0].error.as_deref(), awaited);
        let (fg, bg, brd) = match tr.tone {
            TrackTone::Success => (t.success, t.success_bg, t.success_border.alpha(0.4)),
            TrackTone::Warning => (t.warning, t.warning_bg, t.warning_border.alpha(0.4)),
            TrackTone::Danger => (t.danger, t.danger_bg, t.danger_border.alpha(0.4)),
            TrackTone::Muted => (t.fg_secondary, t.bg_layer_2, t.border_subtle),
        };
        Some(chip(tr.label, fg, bg, Some(brd)))
    } else if receipts.len() > 1 {
        let answered = receipts
            .iter()
            .filter(|r| r.state == PeerMessageState::Replied)
            .count();
        let failed = receipts
            .iter()
            .filter(|r| matches!(r.state, PeerMessageState::Failed | PeerMessageState::Suppressed))
            .count();
        if failed > 0 {
            Some(chip(
                format!("{failed}/{} failed", receipts.len()),
                t.danger,
                t.danger_bg,
                Some(t.danger_border.alpha(0.4)),
            ))
        } else if answered == receipts.len() {
            Some(chip(
                format!("{answered} answered"),
                t.success,
                t.success_bg,
                Some(t.success_border.alpha(0.4)),
            ))
        } else {
            Some(neutral_chip(
                t,
                format!("{}/{} delivered", receipts.len() - failed, receipts.len()),
            ))
        }
    } else {
        None
    };

    let mut card = card_shell(t, key_prefix.clone()).px(12.0).py(10.0).gap(8.0);

    // Header row: send icon + "Sent to" + recipient chips + status pill + clock + Details toggle
    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap();

    hdr = hdr.child(if running {
        spinner(13.0, t.info)
    } else {
        icons::send(13.0, t.fg_secondary)
    });

    hdr = hdr.child(
        text(if running { "Sending to" } else { "Sent to" })
            .font(text_px(12.0, 16.0, weight::MEDIUM))
            .color(t.fg_secondary)
            .single_line(),
    );

    let visible_count = if all_chips || chip_targets.len() <= CHIPS {
        chip_targets.len()
    } else {
        CHIPS
    };
    for (idx, (addr, st)) in chip_targets.iter().take(visible_count).enumerate() {
        hdr = hdr.child(recipient_chip(
            s,
            t,
            format!("{key_prefix}/rcpt/{idx}"),
            addr,
            *st,
        ));
    }

    if chip_targets.len() > CHIPS {
        let extra = chip_targets.len() - CHIPS;
        let sid_m = ctx.session_id.to_string();
        let mk = more_chips_key.clone();
        hdr = hdr.child(
            button(
                cx,
                if all_chips {
                    "Show fewer".to_string()
                } else {
                    format!("+{extra} more")
                },
                ButtonVariant::Ghost,
                ButtonSize::Xs,
            )
            .key(format!("{key_prefix}/more-chips"))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                toggle_expanded(s, &sid_m, &mk);
                tx.instant();
            }),
        );
    }

    if let Some(pill) = status_pill {
        hdr = hdr.child(pill);
    }

    hdr = hdr.child(spacer());
    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    let sid_det = ctx.session_id.to_string();
    let dk = details_key.clone();
    let hydrate_ids: Vec<String> = receipts
        .iter()
        .filter(|r| !r.id.is_empty() && r.id != NIL && !is_terminal(r.state))
        .map(|r| r.id.clone())
        .collect();
    hdr = hdr.child(
        button(
            cx,
            if details_open { "Hide" } else { "Details" },
            ButtonVariant::Ghost,
            ButtonSize::Xs,
        )
        .key(format!("{key_prefix}/toggle-details"))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let now_open = toggle_expanded(s, &sid_det, &dk);
            if now_open {
                for id in &hydrate_ids {
                    fetch_peer_record(s, sid_det.clone(), id.clone());
                }
            }
            tx.instant();
        }),
    );

    card = card.child(hdr);

    // Outbound message body (collapsible when long)
    if !message.trim().is_empty() {
        let is_long = message.len() > 480 || message.lines().count() > 6;
        let shown = if is_long && !full_msg {
            let mut out = String::new();
            for (i, line) in message.lines().enumerate() {
                if i >= 6 || out.len() + line.len() > 480 {
                    out.push_str("\n…");
                    break;
                }
                if i > 0 {
                    out.push('\n');
                }
                out.push_str(line);
            }
            out
        } else {
            message.clone()
        };

        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .px(9.0)
                .py(7.0)
                .radius(radius::SM)
                .fill(t.bg_layer_1)
                .child(markdown_el(cx, format!("{key_prefix}/msg-md"), &shown)),
        );

        if is_long {
            let sid_f = ctx.session_id.to_string();
            let fmk = full_msg_key.clone();
            card = card.child(
                row().items_center().child(
                    button(
                        cx,
                        if full_msg { "Show less" } else { "Show all" },
                        ButtonVariant::Ghost,
                        ButtonSize::Xs,
                    )
                    .key(format!("{key_prefix}/msg-more"))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        toggle_expanded(s, &sid_f, &fmk);
                        tx.instant();
                    }),
                ),
            );
        }
    }

    // Sent files row
    if !live_files.is_empty() || !input_files.is_empty() {
        card = card.child(crate::session::peers::view_sent_files(
            s,
            cx,
            ctx.session_id,
            &key_prefix,
            &input_files,
            &live_files,
        ));
    }

    // Delivery receipt track (single recipient) OR problem lines (multi-recipient)
    if receipts.len() == 1 {
        let r = &receipts[0];
        let tr = track_of(r.state, r.error.as_deref(), awaited);
        card = card.child(track_line(t, &tr, running));
        if let Some(note) = &tr.note {
            card = card.child(track_note(t, r.state, tr.tone, note));
        }
        if r.state == PeerMessageState::Replied || r.reply.is_some() {
            card = card.child(answer_block(s, cx, ctx.session_id, &key_prefix, r));
        }
    } else if receipts.len() > 1 {
        // Problem lines stay surfaced even when Details is collapsed
        for (idx, r) in receipts.iter().enumerate() {
            let tr = track_of(r.state, r.error.as_deref(), awaited);
            if matches!(tr.tone, TrackTone::Danger | TrackTone::Warning) {
                let lbl = resolve_sender(s, &r.to, None, &Directory::default()).name;
                let msg = tr
                    .note
                    .as_deref()
                    .map(|n| format!("{lbl}: {} — {n}", tr.label))
                    .unwrap_or_else(|| format!("{lbl}: {}", tr.label));
                card = card.child(
                    col()
                        .key(format!("{key_prefix}/prob/{idx}"))
                        .w_full()
                        .min_w(0.0)
                        .child(track_note(t, r.state, tr.tone, &msg)),
                );
            }
        }
        // Any replies received across recipients
        for r in &receipts {
            if r.state == PeerMessageState::Replied || r.reply.is_some() {
                card = card.child(answer_block(s, cx, ctx.session_id, &key_prefix, r));
            }
        }
    } else if matches!(status, ToolStatus::Error) {
        let err_text = parsed
            .summary
            .as_deref()
            .unwrap_or("Message delivery failed");
        card = card.child(track_note(
            t,
            PeerMessageState::Failed,
            TrackTone::Danger,
            err_text,
        ));
    } else if matches!(status, ToolStatus::Interrupted) {
        card = card.child(track_note(
            t,
            PeerMessageState::Unknown,
            TrackTone::Warning,
            "Interrupted before confirmation; remote delivery may be unresolved.",
        ));
    } else if let Some(summary) = &parsed.summary {
        card = card.child(
            text(summary.clone())
                .font(text_px(11.5, 15.0, weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    }

    // Details drawer (Sent / Recipients / Output)
    if details_open {
        let mut drawer = col()
            .key(format!("{key_prefix}/details"))
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .px(10.0)
            .py(8.0)
            .radius(radius::SM)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle);

        // Call id row
        let copy_call_key = format!("{key_prefix}/copy-call");
        let copied = is_recently_copied(&copy_call_key);
        let cid_copy = call_id.clone();
        let cck = copy_call_key.clone();
        drawer = drawer.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .child(
                    text("Call")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary)
                        .w(74.0),
                )
                .child(
                    text(call_id.clone())
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .grow(1.0)
                        .min_w(0.0)
                        .single_line()
                        .truncate(),
                )
                .child(
                    button(
                        cx,
                        if copied { "Copied" } else { "Copy" },
                        ButtonVariant::Ghost,
                        ButtonSize::Xs,
                    )
                    .key(copy_call_key)
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        tx.copy(cid_copy.clone());
                        mark_copied(&cck, tx);
                    }),
                ),
        );

        // Recipients table
        if !receipts.is_empty() {
            let mut rlist = col().w_full().min_w(0.0).gap(6.0);
            rlist = rlist.child(
                text("Recipients")
                    .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                    .color(t.fg_tertiary),
            );
            for (idx, r) in receipts.iter().enumerate() {
                let tr = track_of(r.state, r.error.as_deref(), awaited);
                let target_id = find_reply_target_id(s, ctx.session_id, r);
                let sid_j = ctx.session_id.to_string();
                let mut rrow = row()
                    .key(format!("{key_prefix}/det-r/{idx}"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .flex_wrap()
                    .child(
                        text(r.to.clone())
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_primary)
                            .single_line()
                            .truncate(),
                    )
                    .child(neutral_chip(t, tr.label));

                if !r.id.is_empty() && r.id != NIL {
                    rrow = rrow.child(
                        text(short_id(&r.id))
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_tertiary)
                            .single_line(),
                    );
                }
                if r.state == PeerMessageState::Replied {
                    rrow = rrow.child(spacer()).child(
                        button(cx, "Jump to reply ↓", ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("{key_prefix}/det-jump/{idx}"))
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                crate::session::scroll::request_jump(
                                    s,
                                    &sid_j,
                                    target_id.clone(),
                                    tx,
                                );
                            }),
                    );
                }
                rlist = rlist.child(rrow);
                if let Some(err) = &r.error {
                    rlist = rlist.child(
                        text(err.clone())
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.danger)
                            .w_full()
                            .wrap(),
                    );
                }
            }
            drawer = drawer.child(rlist);
        }

        // Raw output JSON preview
        if let Some(out_val) = output {
            let pretty = serde_json::to_string_pretty(out_val).unwrap_or_default();
            if !pretty.is_empty() {
                drawer = drawer.child(
                    col()
                        .w_full()
                        .min_w(0.0)
                        .gap(4.0)
                        .child(
                            text("Output")
                                .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                                .color(t.fg_tertiary),
                        )
                        .child(
                            col()
                                .key(format!("{key_prefix}/det-out-scroll"))
                                .w_full()
                                .min_w(0.0)
                                .max_h(180.0)
                                .padding(6.0)
                                .radius(radius::SM)
                                .fill(t.background)
                                .border(1.0, t.border_subtle)
                                .scroll(ScrollSpec::default())
                                .child(
                                    text(pretty)
                                        .font(text_xs_mono(weight::NORMAL))
                                        .color(t.fg_secondary)
                                        .w_full()
                                        .wrap(),
                                ),
                        ),
                );
            }
        }

        card = card.child(drawer);
    }

    card
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chat/SentResults.tsx`
// ---------------------------------------------------------------------------

/// Collapsible cell/tool sent-results row (`SentResults.tsx`).
pub fn view_sent_results(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
) -> El {
    let t = tok(cx);
    let key_prefix = format!("sent-results/{}/{}", ctx.pane_leaf, entry.id);
    let exp_key = format!("sent-results-open:{}", entry.id);
    let open = is_expanded(s, ctx.session_id, &exp_key);

    let (title, meta_pill, body_lines) = match &entry.kind {
        EntryKind::CellResult {
            run_id,
            lang,
            status,
            outputs,
            duration_ms,
        } => {
            let dur = duration_ms
                .map(|ms| format!(" · {ms} ms"))
                .unwrap_or_default();
            let title = format!(
                "Sent cell output ({lang}) · {} item{}{dur}",
                outputs.len(),
                if outputs.len() == 1 { "" } else { "s" }
            );
            let lines: Vec<String> = outputs
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(String::from)
                        .or_else(|| {
                            v.get("text")
                                .or_else(|| v.get("content"))
                                .and_then(Value::as_str)
                                .map(String::from)
                        })
                        .unwrap_or_else(|| {
                            serde_json::to_string_pretty(v).unwrap_or_else(|_| run_id.clone())
                        })
                })
                .collect();
            (title, Some(status.clone()), lines)
        }
        EntryKind::User { text: body, .. } => {
            let count = body.lines().filter(|l| !l.trim().is_empty()).count();
            (
                format!("Sent results · {}", first_line(body)),
                Some(format!("{count} lines")),
                vec![body.clone()],
            )
        }
        _ => return el(),
    };

    let sid = ctx.session_id.to_string();
    let ek = exp_key.clone();

    let mut card = card_shell(t, key_prefix.clone());
    let mut header = row()
        .key(format!("{key_prefix}/hdr"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(7.0)
        .px(10.0)
        .py(7.0)
        .hover_fill(t.bg_layer_1)
        .press_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            toggle_expanded(s, &sid, &ek);
            tx.instant();
        })
        .child(if open {
            icons::chevron_down(12.0, t.fg_tertiary)
        } else {
            icons::chevron_right(12.0, t.fg_tertiary)
        })
        .child(icons::square_terminal(13.0, t.fg_secondary))
        .child(
            text(title)
                .font(text_px(12.0, 16.0, weight::MEDIUM))
                .color(t.fg_primary)
                .grow(1.0)
                .min_w(0.0)
                .single_line()
                .truncate(),
        );

    if let Some(pill) = meta_pill {
        let is_err = pill.eq_ignore_ascii_case("error") || pill.eq_ignore_ascii_case("failed");
        header = header.child(if is_err {
            chip(pill, t.danger, t.danger_bg, Some(t.danger_border.alpha(0.4)))
        } else {
            neutral_chip(t, pill)
        });
    }

    card = card.child(header);

    if open {
        let mut body = col()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .px(10.0)
            .py(8.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
        for (i, line) in body_lines.iter().enumerate() {
            body = body.child(
                col()
                    .key(format!("{key_prefix}/out/{i}"))
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(radius::SM)
                    .fill(t.bg_layer_1)
                    .child(
                        text(line.clone())
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_primary)
                            .w_full()
                            .wrap(),
                    ),
            );
        }
        card = card.child(body);
    }

    card
}
