//! User message bubble (`MessageUser.tsx`) with attachments, voice/spoken badge formatting,
//! `LongText` folding, `TaskKeyText`, hover action bar (Copy, Edit/Resend, Fork, Remove),
//! and `Stamp`.
//!
//! Lane: `session-transcript-messages`.
//! React source: `crates/desktop/ui/src/components/chat/MessageUser.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cursor, Cx, El, Tx, col, el, row, text};

use crate::app::{Route, State};
use crate::icons;
use crate::session::{CardCtx, Entry, EntryKind, chrome, citations, message_simple};
use crate::theme::{Tok, radius, text_px, text_xs, tok, weight};
use crate::wire::methods::ForkSession;

/// Detects `[voice note, 12 s]` or `[spoken, 8 s]` leading tag on voice user messages.
struct VoiceTag<'a> {
    spoken: bool,
    meta: &'a str,
    rest: &'a str,
}

fn parse_voice_tag(raw: &str) -> Option<VoiceTag<'_>> {
    let trimmed = raw.trim_start();
    if let Some(after) = trimmed.strip_prefix("[voice note")
        && let Some(close) = after.find(']')
    {
        let meta = after[..close].trim_start_matches([',', ' ', '·']).trim();
        let rest = after[close + 1..].trim();
        return Some(VoiceTag {
            spoken: false,
            meta,
            rest,
        });
    }
    if let Some(after) = trimmed.strip_prefix("[spoken")
        && let Some(close) = after.find(']')
    {
        let meta = after[..close].trim_start_matches([',', ' ', '·']).trim();
        let rest = after[close + 1..].trim();
        return Some(VoiceTag {
            spoken: true,
            meta,
            rest,
        });
    }
    None
}

/// Renders an `EntryKind::User` message row (`MessageUser.tsx`).
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let EntryKind::User {
        text: raw_text,
        attachments,
        channel,
        edited,
    } = &entry.kind
    else {
        return el().key(format!(
            "session/{}/user-wrong/{}",
            ctx.session_id, entry.id
        ));
    };

    // `[meeting …]` user transcript batches render as a full-width `MeetingCard`.
    if message_simple::is_meeting_message(raw_text) {
        return message_simple::view_meeting_card(s, cx, ctx, entry, raw_text);
    }

    let t = tok(cx);
    let max_bubble_w = (ctx.pane_width * 0.78)
        .min((ctx.pane_width - 28.0).max(160.0))
        .clamp(160.0, 560.0);
    let voice = parse_voice_tag(raw_text);
    let body_text = voice.as_ref().map(|v| v.rest).unwrap_or(raw_text.as_str());

    let mut bubble = col()
        .key(format!("session/{}/user-bubble/{}", ctx.session_id, entry.id))
        .max_w(max_bubble_w)
        .min_w(0.0)
        .shrink()
        .px(16.0)
        .py(10.0)
        .radius(22.0)
        .fill(t.bg_layer_3);

    // Optional channel origin tag (e.g. Telegram / Signal / Slack / WhatsApp)
    if let Some(ch) = channel.as_deref().filter(|c| !c.trim().is_empty()) {
        bubble = bubble.child(
            row()
                .items_center()
                .gap(4.0)
                .mb(4.0)
                .child(icons::message_square(11.0, t.fg_tertiary))
                .child(
                    text(ch)
                        .font(text_px(10.0, 14.0, weight::SEMIBOLD))
                        .color(t.fg_tertiary),
                ),
        );
    }

    // Optional voice note / spoken pill
    if let Some(v) = &voice {
        let badge_label = if v.meta.is_empty() {
            if v.spoken {
                "Spoken".to_string()
            } else {
                "Voice note".to_string()
            }
        } else if v.spoken {
            format!("Spoken · {}", v.meta)
        } else {
            format!("Voice note · {}", v.meta)
        };
        bubble = bubble.child(
            row()
                .items_center()
                .gap(5.0)
                .mb(if body_text.is_empty() { 0.0 } else { 6.0 })
                .px(8.0)
                .py(3.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2.alpha(0.75))
                .child(if v.spoken {
                    icons::audio_lines(12.0, t.fg_accent)
                } else {
                    icons::mic(12.0, t.fg_accent)
                })
                .child(
                    text(badge_label)
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        );
    }

    // Attachments strip (`Attachments.tsx` + `AttachChip.tsx`)
    if !attachments.is_empty() {
        bubble = bubble.child(citations::view_attachments(
            &t,
            &format!("session/{}/user/{}", ctx.session_id, entry.id),
            attachments,
        ));
    }

    // Main message text (`LongText` + `TaskKeyText`)
    if !body_text.trim().is_empty() {
        bubble = bubble.child(message_simple::view_long_text(
            s,
            cx,
            ctx.session_id,
            &entry.id,
            body_text,
        ));
    }

    let editing = !ctx.read_only
        && s.session
            .editors
            .user_edit
            .get(ctx.session_id)
            .is_some_and(|d| d.entry_id == entry.id);

    if editing {
        let sid_edit = ctx.session_id.to_string();
        let sid_cancel = ctx.session_id.to_string();
        let sid_send = ctx.session_id.to_string();
        let sid_key = ctx.session_id.to_string();
        let turn_seq = entry.seq;
        let edit_ref = s
            .session
            .editors
            .user_edit
            .get(ctx.session_id)
            .map(|d| &d.edit)
            .unwrap_or(&s.session.editors.empty_edit);

        let editor = rune::text_input(edit_ref, text_px(14.0, 21.0, weight::NORMAL))
            .key(format!("session/{}/user-edit-input/{}", ctx.session_id, entry.id))
            .label("Edit message")
            .autofocus()
            .w(max_bubble_w)
            .min_h(44.0)
            .max_h(260.0)
            .px(16.0)
            .py(10.0)
            .radius(22.0)
            .fill(t.bg_layer_3)
            .border(1.0, t.ring)
            .color(t.fg_primary)
            .caret(t.fg_primary, t.fg_accent.alpha(0.25))
            .on_edit(move |st: &mut State| {
                &mut st
                    .session
                    .editors
                    .user_edit
                    .entry(sid_edit.clone())
                    .or_default()
                    .edit
            })
            .on_input_key(move |st: &mut State, ev: &rune::KeyEvent, tx: &mut Tx| {
                if ev.key == rune::Key::Escape {
                    st.session.editors.user_edit.remove(&sid_key);
                    tx.instant();
                    return true;
                }
                if ev.key == rune::Key::Enter && !ev.mods.shift {
                    commit_inline_user_edit(st, &sid_key, turn_seq, tx);
                    return true;
                }
                false
            });

        let edit_actions = row()
            .items_center()
            .gap(8.0)
            .mt(6.0)
            .child(
                crate::ui::button(
                    cx,
                    "Cancel",
                    crate::ui::ButtonVariant::Ghost,
                    crate::ui::ButtonSize::Sm,
                )
                .key(format!("session/{}/user-edit-cancel/{}", ctx.session_id, entry.id))
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    st.session.editors.user_edit.remove(&sid_cancel);
                    tx.instant();
                }),
            )
            .child(
                crate::ui::button(
                    cx,
                    "Send",
                    crate::ui::ButtonVariant::Default,
                    crate::ui::ButtonSize::Sm,
                )
                .key(format!("session/{}/user-edit-send/{}", ctx.session_id, entry.id))
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    commit_inline_user_edit(st, &sid_send, turn_seq, tx);
                }),
            );

        return col()
            .key(format!("session/{}/user-msg/{}", ctx.session_id, entry.id))
            .w_full()
            .min_w(0.0)
            .py(4.0)
            .child(row().w_full().min_w(0.0).justify_end().child(editor))
            .child(row().w_full().min_w(0.0).justify_end().child(edit_actions));
    }

    // Hover action bar + edited badge + wall-clock stamp
    let copy_text = raw_text.clone();
    let edit_text = raw_text.clone();
    let edit_entry_id = entry.id.clone();
    let sid_edit = ctx.session_id.to_string();
    let sid_regen = ctx.session_id.to_string();
    let sid_fork = ctx.session_id.to_string();
    let seq = entry.seq;
    let running = s
        .session
        .slices
        .get(ctx.session_id)
        .is_some_and(|sl| sl.running);

    let mut actions = row()
        .key(format!(
            "session/{}/user-actions/{}",
            ctx.session_id, entry.id
        ))
        .items_center()
        .gap(4.0)
        .mt(3.0)
        .group_opacity(0.0, 1.0);

    if *edited {
        actions = actions.child(
            text("edited")
                .font(text_px(10.0, 14.0, weight::NORMAL).italic())
                .color(t.fg_tertiary)
                .mr(4.0),
        );
    }

    let stamp_str = chrome::format_wall_time(entry.ts_ms);
    if !stamp_str.is_empty() {
        actions = actions.child(chrome::view_stamp(s, cx, &stamp_str)).child(el().w(4.0));
    }

    // Copy action
    actions = actions.child(action_icon_btn(
        &t,
        format!("session/{}/user-copy/{}", ctx.session_id, entry.id),
        "Copy message",
        icons::copy(12.0, t.fg_tertiary),
        move |_st: &mut State, tx: &mut Tx| {
            tx.copy(copy_text.clone());
        },
    ));

    if !ctx.read_only {
        if !running {
            // Inline edit inside the user bubble (`MessageUser.tsx` EditBubble)
            actions = actions.child(action_icon_btn(
                &t,
                format!("session/{}/user-edit/{}", ctx.session_id, entry.id),
                "Edit",
                icons::pencil(12.0, t.fg_tertiary),
                move |st: &mut State, tx: &mut Tx| {
                    let mut te = rune::TextEdit::default();
                    te.text = edit_text.clone();
                    te.anchor = te.text.len();
                    te.focus = te.text.len();
                    st.session.editors.user_edit.insert(
                        sid_edit.clone(),
                        crate::session::UserEditDraft {
                            entry_id: edit_entry_id.clone(),
                            turn: seq,
                            edit: te,
                        },
                    );
                    tx.instant();
                },
            ));

            // Regenerate from this turn (`Regenerate` RPC)
            if let Some(msg_seq) = seq {
                actions = actions.child(action_icon_btn(
                    &t,
                    format!("session/{}/user-regen/{}", ctx.session_id, entry.id),
                    "Regenerate with current model",
                    icons::refresh_cw(12.0, t.fg_tertiary),
                    move |st: &mut State, _tx: &mut Tx| {
                        st.rpc.call::<crate::wire::methods::Regenerate>(
                            (sid_regen.clone(), msg_seq),
                            |_st, _res, tx| {
                                tx.instant();
                            },
                        );
                    },
                ));
            }
        }

        // Fork session from this turn (`ForkSession` RPC)
        if let Some(msg_seq) = seq {
            actions = actions.child(action_icon_btn(
                &t,
                format!("session/{}/user-fork/{}", ctx.session_id, entry.id),
                "Fork conversation here",
                icons::git_fork(12.0, t.fg_tertiary),
                move |st: &mut State, _tx: &mut Tx| {
                    st.rpc.call::<ForkSession>(
                        (sid_fork.clone(), Some(msg_seq), None),
                        |st, res, tx| {
                            if let Ok(new_id) = res {
                                crate::app::navigate(st, Route::Session(new_id), tx);
                            }
                        },
                    );
                },
            ));

            // Remove from context (`RemoveContext` RPC)
            actions = actions.child(chrome::view_remove_button(
                &t,
                format!("session/{}/user-rm/{}", ctx.session_id, entry.id),
                ctx.session_id,
                msg_seq,
                "Remove message from context",
            ));
        }
    }

    col()
        .key(format!("session/{}/user-msg/{}", ctx.session_id, entry.id))
        .w_full()
        .min_w(0.0)
        .py(4.0)
        .hover_group()
        .child(row().w_full().min_w(0.0).justify_end().child(bubble))
        .child(row().w_full().min_w(0.0).justify_end().child(actions))
}

fn commit_inline_user_edit(s: &mut State, session_id: &str, turn_seq: Option<i64>, tx: &mut Tx) {
    let Some(draft) = s.session.editors.user_edit.remove(session_id) else {
        return;
    };
    let trimmed = draft.edit.text.trim().to_owned();
    if trimmed.is_empty() {
        tx.instant();
        return;
    }
    if let Some(turn) = turn_seq.or(draft.turn) {
        s.rpc.call::<crate::wire::methods::EditTurn>(
            (session_id.to_owned(), turn, trimmed, Vec::new()),
            |_st, _res, tx2| {
                tx2.instant();
            },
        );
    } else {
        // Fallback when entry has no turn seq: load into composer.
        s.composer.clear_editor_to(session_id, &trimmed);
    }
    tx.instant();
}

fn action_icon_btn(
    t: &Tok,
    key: String,
    tooltip: &str,
    icon: El,
    handler: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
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
        .child(icon)
        .on_press(handler)
}
