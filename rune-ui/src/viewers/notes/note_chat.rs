//! Linked chat side panel embedded alongside a note (`components/notes/NoteChat.tsx`).
//!
//! Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El`.
//! Embeds the real virtualized session transcript via `crate::session::transcript::view`
//! and sends messages through `methods::CreateSession` / `methods::SendInput` / `methods::Steer`.

use rune::{Align, Cursor, Cx, El, Key, Side, TextEdit, Tx, col, el, row, text};

use crate::app::{Route, State};
use crate::composer::attach::{AttachKind, AttachRef};
use crate::icons;
use crate::session::CardCtx;
use crate::sidebar::session_tree::is_root_chat;
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{radius, text_px, text_sm, text_xs, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DropdownEntry, DropdownMenuItemProps,
    DropdownMenuProps, TextareaProps, TooltipOptions, button_with, dropdown_menu_item,
    dropdown_menu_with, textarea_with, tooltip_with,
};
use crate::wire::methods;
use crate::wire::types::{CreateSessionOptions, Delivery, Retention};

/// Width of the docked linked-chat panel (`w-[340px]`).
pub const NOTE_CHAT_WIDTH: f32 = 340.0;

fn note_title_for(s: &State, doc_id: &str) -> String {
    s.viewers
        .notes
        .docs
        .iter()
        .find(|d| d.id == doc_id)
        .map(|d| d.title.clone())
        .or_else(|| {
            s.doc_sync
                .channels
                .get(doc_id)
                .and_then(|c| c.meta.as_ref())
                .map(|m| m.title.clone())
        })
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "Untitled".to_owned())
}

fn note_project_for(s: &State, doc_id: &str) -> Option<String> {
    s.viewers
        .notes
        .docs
        .iter()
        .find(|d| d.id == doc_id)
        .and_then(|d| d.project.clone())
        .or_else(|| {
            s.doc_sync
                .channels
                .get(doc_id)
                .and_then(|c| c.meta.as_ref())
                .and_then(|m| m.project.clone())
        })
}

fn build_attached_message(s: &State, doc_id: &str, body: &str) -> String {
    let title = note_title_for(s, doc_id);
    let meta = note_project_for(s, doc_id).unwrap_or_else(|| "Note".to_owned());
    let marker = AttachRef {
        kind: AttachKind::Note,
        id: doc_id.to_owned(),
        title,
        meta,
    }
    .marker();
    format!("{marker}\n\n{body}")
}

/// Send the current draft (or an explicit prompt string) in `doc_id`'s linked chat panel.
pub fn send_note_chat(s: &mut State, doc_id: &str, prompt_override: Option<String>, tx: &mut Tx) {
    let raw = match prompt_override {
        Some(p) => p,
        None => s.viewers.notes.ui_mut(doc_id).chat_draft.text.clone(),
    };
    let trimmed = raw.trim().to_owned();
    if trimmed.is_empty() {
        return;
    }

    let (linked_sid, already_attached) = {
        let ui = s.viewers.notes.ui_mut(doc_id);
        if ui.chat_sending {
            return;
        }
        ui.chat_sending = true;
        ui.chat_draft.replace_text("");
        (
            ui.linked_session_id.clone(),
            ui.linked_session_attached.clone(),
        )
    };

    if let Some(sid) = linked_sid {
        let payload = if already_attached.as_deref() == Some(sid.as_str()) {
            trimmed
        } else {
            s.viewers.notes.ui_mut(doc_id).linked_session_attached = Some(sid.clone());
            build_attached_message(s, doc_id, &trimmed)
        };
        let running = s
            .session
            .slices
            .get(&sid)
            .is_some_and(|sl| sl.running);
        let id_done = doc_id.to_owned();
        if running {
            s.rpc.call::<methods::Steer>(
                (sid, payload, None, Vec::new(), Some(Delivery::Steer)),
                move |st: &mut State, res, tx2: &mut Tx| {
                    st.viewers.notes.ui_mut(&id_done).chat_sending = false;
                    if let Err(err) = res {
                        push_chat_error(st, "Could not send message", err.message);
                    }
                    tx2.instant();
                },
            );
        } else {
            s.rpc.call::<methods::SendInput>(
                (Some(sid), payload, Vec::new(), None, None),
                move |st: &mut State, res, tx2: &mut Tx| {
                    st.viewers.notes.ui_mut(&id_done).chat_sending = false;
                    if let Err(err) = res {
                        push_chat_error(st, "Could not send message", err.message);
                    }
                    tx2.instant();
                },
            );
        }
        let _ = tx;
        return;
    }

    // No linked session yet: create a new durable chat in the note's project, name it
    // after the note, link it, and send the grounded prompt.
    let project = note_project_for(s, doc_id);
    let title = note_title_for(s, doc_id);
    let payload = build_attached_message(s, doc_id, &trimmed);
    let mut opts = CreateSessionOptions::default();
    opts.project = project;
    opts.retention = Some(Retention::Durable);
    opts.model = s.meta.selected_model();

    let id_done = doc_id.to_owned();
    let title_for_rename = title.clone();

    s.rpc
        .call::<methods::CreateSession>((opts,), move |st: &mut State, res, _tx2: &mut Tx| {
            match res {
                Ok(opened) => {
                    let sid = opened.session;
                    {
                        let ui = st.viewers.notes.ui_mut(&id_done);
                        ui.linked_session_id = Some(sid.clone());
                        ui.linked_session_attached = Some(sid.clone());
                    }
                    crate::session::ensure_loaded(st, &sid);
                    if !title_for_rename.trim().is_empty() && title_for_rename != "Untitled" {
                        st.rpc
                            .fire::<methods::RenameSession>((sid.clone(), title_for_rename));
                    }
                    let id_sent = id_done.clone();
                    st.rpc.call::<methods::SendInput>(
                        (Some(sid), payload, Vec::new(), None, None),
                        move |st2: &mut State, send_res, tx3: &mut Tx| {
                            st2.viewers.notes.ui_mut(&id_sent).chat_sending = false;
                            if let Err(err) = send_res {
                                push_chat_error(st2, "Could not send message", err.message);
                            }
                            tx3.instant();
                        },
                    );
                }
                Err(err) => {
                    st.viewers.notes.ui_mut(&id_done).chat_sending = false;
                    push_chat_error(st, "Could not start chat", err.message);
                }
            }
        });
}

fn push_chat_error(s: &mut State, heading: &str, detail: String) {
    crate::status::store::push_notice(
        s,
        NoticeItem {
            id: String::new(),
            kind: NoticeKind::Error,
            text: heading.to_owned(),
            detail: Some(detail),
            created_ms: 0,
            expires_ms: None,
            action_label: None,
            cancel_label: None,
        },
    );
}

/// Frozen seam (`CONTRACT.md`): docked right-hand linked chat panel (`340 px`).
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    let ui = s.viewers.notes.by_id.get(doc_id);
    let linked_sid = ui.and_then(|u| u.linked_session_id.as_deref());
    let sending = ui.is_some_and(|u| u.chat_sending);
    let fallback_edit = TextEdit::default();
    let draft_edit = ui.map(|u| &u.chat_draft).unwrap_or(&fallback_edit);
    let has_draft = !draft_edit.text.trim().is_empty();

    let note_title = note_title_for(s, doc_id);
    let linked_title = linked_sid
        .and_then(|sid| s.sidebar.store.sessions.iter().find(|x| x.id == sid))
        .map(|sess| {
            if sess.title.trim().is_empty() {
                "Untitled chat".to_owned()
            } else {
                sess.title.clone()
            }
        })
        .unwrap_or_else(|| {
            if linked_sid.is_some() {
                "Linked chat".to_owned()
            } else {
                "New chat".to_owned()
            }
        });

    // Session switcher dropdown
    let menu_key = format!("notes/{doc_id}/chat-session-menu");
    let menu_open = s.ui.is_open(&menu_key);
    let switcher_trigger = row()
        .key(format!("notes/{doc_id}/chat-session-trigger"))
        .items_center()
        .gap(5.0)
        .h(26.0)
        .px(7.0)
        .max_w(210.0)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.55))
        .role("button")
        .focusable(true)
        .press_on_return()
        .child(icons::message_square(13.0, t.fg_accent))
        .child(
            text(linked_title)
                .font(text_xs(weight::SEMIBOLD))
                .color(t.foreground)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(icons::chevron_down(12.0, t.fg_tertiary));

    let id_new = doc_id.to_owned();
    let mut entries: Vec<DropdownEntry> = vec![DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        format!("notes/{doc_id}/chat-session/new"),
        "New chat",
        DropdownMenuItemProps::default().icon(icons::message_square_plus(13.0, t.fg_accent)),
        move |st: &mut State, _tx: &mut Tx| {
            let u = st.viewers.notes.ui_mut(&id_new);
            u.linked_session_id = None;
            u.linked_session_attached = None;
        },
    ))];

    let sessions = &s.sidebar.store.sessions;
    let roots: Vec<&crate::wire::types::SessionSummary> = sessions
        .iter()
        .filter(|sess| is_root_chat(sess, sessions))
        .take(20)
        .collect();

    if !roots.is_empty() {
        entries.push(DropdownEntry::Separator);
        entries.push(DropdownEntry::Label("Recent chats".to_owned(), false));
        for sess in roots {
            let is_cur = linked_sid == Some(sess.id.as_str());
            let label = if sess.title.trim().is_empty() {
                "Untitled chat".to_owned()
            } else {
                sess.title.clone()
            };
            let id_doc = doc_id.to_owned();
            let sid_c = sess.id.clone();
            entries.push(DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("notes/{doc_id}/chat-session/{}", sess.id),
                label,
                DropdownMenuItemProps::default().icon(if is_cur {
                    icons::check(13.0, t.fg_accent)
                } else {
                    icons::message_square(13.0, t.fg_tertiary)
                }),
                move |st: &mut State, _tx: &mut Tx| {
                    let u = st.viewers.notes.ui_mut(&id_doc);
                    u.linked_session_id = Some(sid_c.clone());
                    crate::session::ensure_loaded(st, &sid_c);
                },
            )));
        }
    }

    let switcher = dropdown_menu_with(
        cx,
        &menu_key,
        menu_open,
        switcher_trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::Start)
            .min_width(220.0)
            .max_height(320.0)
            .a11y_label("Switch linked chat"),
    );

    let mut header_actions = row().items_center().gap(2.0);
    if let Some(sid) = linked_sid {
        let sid_open = sid.to_owned();
        header_actions = header_actions.child(tooltip_with(
            button_with(
                cx,
                ButtonContent::Icon(icons::external_link(13.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("notes/{doc_id}/chat-open-full"))
                    .a11y_label("Open in full chat"),
            )
            .press_on_return()
            .on_press(move |st: &mut State, tx: &mut Tx| {
                crate::session::ensure_loaded(st, &sid_open);
                crate::app::navigate(st, Route::Session(sid_open.clone()), tx);
            }),
            "Open in full chat",
            TooltipOptions::default().side(Side::Bottom),
        ));
    }
    let id_close = doc_id.to_owned();
    header_actions = header_actions.child(
        button_with(
            cx,
            ButtonContent::Icon(icons::x(13.0, t.fg_tertiary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("notes/{doc_id}/chat-close"))
                .a11y_label("Close note chat"),
        )
        .press_on_return()
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            st.viewers.notes.ui_mut(&id_close).chat_open = false;
        }),
    );

    let header = row()
        .key(format!("notes/{doc_id}/chat/header"))
        .w_full()
        .h(38.0)
        .px(8.0)
        .items_center()
        .justify_between()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(switcher)
        .child(header_actions);

    let context_strip = row()
        .key(format!("notes/{doc_id}/chat/context"))
        .w_full()
        .px(10.0)
        .py(5.0)
        .items_center()
        .gap(5.0)
        .fill(t.muted.alpha(0.35))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icons::sticky_note(11.0, t.fg_tertiary))
        .child(
            text(format!("Attached: {note_title}"))
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    let body = if let Some(sid) = linked_sid {
        let pane_leaf = format!("note-chat:{doc_id}");
        let ctx = CardCtx {
            session_id: sid,
            pane_leaf: &pane_leaf,
            read_only: false,
            compact: true,
            wide: false,
            pane_width: NOTE_CHAT_WIDTH,
        };
        col()
            .key(format!("notes/{doc_id}/chat/transcript/{sid}"))
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .child(crate::session::transcript::view(s, cx, &ctx))
    } else {
        let starters = [
            "Summarize the key points of this note",
            "Find gaps or open questions in this note",
            "Tighten the structure and wording",
        ];
        let mut starter_col = col().w_full().gap(6.0).pt(8.0);
        for (idx, prompt) in starters.iter().enumerate() {
            let id_p = doc_id.to_owned();
            let prompt_owned = (*prompt).to_owned();
            starter_col = starter_col.child(
                row()
                    .key(format!("notes/{doc_id}/chat/starter/{idx}"))
                    .w_full()
                    .px(10.0)
                    .py(7.0)
                    .radius(radius::MD)
                    .border(1.0, t.border_subtle)
                    .fill(t.card.alpha(0.65))
                    .hover_fill(t.accent.alpha(0.55))
                    .cursor(Cursor::Pointer)
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .on_press(move |st: &mut State, tx: &mut Tx| {
                        send_note_chat(st, &id_p, Some(prompt_owned.clone()), tx);
                    })
                    .child(
                        text(*prompt)
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_secondary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
        }

        col()
            .key(format!("notes/{doc_id}/chat/empty"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(16.0)
            .py(28.0)
            .gap(8.0)
            .items_center()
            .child(
                el().w(36.0)
                    .h(36.0)
                    .radius(radius::FULL)
                    .fill(t.muted.alpha(0.6))
                    .center()
                    .child(icons::message_square(16.0, t.fg_secondary)),
            )
            .child(
                text("Ask about this note")
                    .font(text_sm(weight::SEMIBOLD))
                    .color(t.foreground),
            )
            .child(
                text("Messages here stay linked to this note, or switch to an existing chat above.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
            .child(starter_col)
    };

    let id_edit = doc_id.to_owned();
    let id_key = doc_id.to_owned();
    let id_send = doc_id.to_owned();

    let input_el = textarea_with(
        cx,
        format!("notes/{doc_id}/chat/input"),
        draft_edit,
        TextareaProps::default()
            .one_line(true)
            .plain(true)
            .min_height(32.0)
            .max_height(120.0)
            .placeholder("Ask about this note…")
            .disabled(sending)
            .a11y_label("Message linked chat"),
    )
    .grow(1.0)
    .min_w(0.0)
    .on_edit(move |st: &mut State| &mut st.viewers.notes.ui_mut(&id_edit).chat_draft)
    .on_input_key(move |st: &mut State, k, tx: &mut Tx| {
        if k.key == Key::Enter && !k.mods.shift {
            send_note_chat(st, &id_key, None, tx);
            return true;
        }
        false
    });

    let send_btn = button_with(
        cx,
        ButtonContent::Icon(if sending {
            icons::loader_2(13.0, t.primary_foreground)
        } else {
            icons::arrow_up(13.0, t.primary_foreground)
        }),
        ButtonProps::new(ButtonVariant::Default, ButtonSize::IconXs)
            .key(format!("notes/{doc_id}/chat/send"))
            .disabled(sending || !has_draft)
            .a11y_label("Send message"),
    )
    .press_on_return()
    .on_press(move |st: &mut State, tx: &mut Tx| {
        send_note_chat(st, &id_send, None, tx);
    });

    let composer = row()
        .key(format!("notes/{doc_id}/chat/composer"))
        .w_full()
        .px(10.0)
        .py(8.0)
        .items_end()
        .gap(6.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_1)
        .child(
            row()
                .w_full()
                .items_end()
                .gap(6.0)
                .px(8.0)
                .py(4.0)
                .radius(radius::MD)
                .border(1.0, t.border_default)
                .fill(t.card)
                .child(input_el)
                .child(send_btn),
        );

    col()
        .key(format!("notes/{doc_id}/chat-panel"))
        .w(NOTE_CHAT_WIDTH)
        .shrink_by(0.0)
        .h_full()
        .min_h(0.0)
        .fill(t.bg_layer_1.alpha(0.75))
        .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
        .child(header)
        .child(context_strip)
        .child(body)
        .child(composer)
}
