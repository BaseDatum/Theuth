//! Attach-to-chat picker modal (`components/notes/ChatPicker.tsx`).
//!
//! Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El`.
//! Opens a `CommandDialog` letting the user attach the current note (as an `AttachRef`)
//! to a new chat or any existing root chat session, then navigates to that chat.

use rune::{Cx, El, TextEdit, Tx, el, row, text};

use crate::app::{Route, State};
use crate::composer::attach::{AttachKind, AttachRef};
use crate::icons;
use crate::sidebar::session_tree::is_root_chat;
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{text_sm, text_xs, tok, weight};
use crate::ui::{
    CommandDialogProps, CommandGroupProps, CommandInputProps, CommandItemProps, CommandListProps,
    CommandProps, command, command_dialog, command_empty, command_group, command_input,
    command_item, command_list, command_score, command_separator,
};

/// Open the Attach-to-Chat command dialog for `doc_id`.
pub fn open_chat_picker(s: &mut State, doc_id: &str) {
    let ui = s.viewers.notes.ui_mut(doc_id);
    ui.chat_picker_open = true;
    ui.chat_picker_query = TextEdit::default();
}

fn attach_note_to_route(s: &mut State, doc_id: &str, target_session: Option<&str>, tx: &mut Tx) {
    let doc_title = s
        .viewers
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
        .unwrap_or_else(|| "Untitled".to_owned());

    let meta = s
        .viewers
        .notes
        .docs
        .iter()
        .find(|d| d.id == doc_id)
        .and_then(|d| d.project.clone())
        .unwrap_or_else(|| "Note".to_owned());

    s.attach.add_ref(AttachRef {
        kind: AttachKind::Note,
        id: doc_id.to_owned(),
        title: doc_title.clone(),
        meta,
    });

    {
        let ui = s.viewers.notes.ui_mut(doc_id);
        ui.chat_picker_open = false;
        ui.chat_picker_query = TextEdit::default();
    }

    let route = match target_session {
        Some(sid) => {
            crate::session::ensure_loaded(s, sid);
            Route::Session(sid.to_owned())
        }
        None => Route::NewChat,
    };
    crate::app::navigate(s, route, tx);

    crate::status::store::push_notice(
        s,
        NoticeItem {
            id: String::new(),
            kind: NoticeKind::Info,
            text: format!("Attached \"{doc_title}\" to chat"),
            detail: None,
            created_ms: 0,
            expires_ms: None,
            action_label: None,
            cancel_label: None,
        },
    );
}

/// Frozen seam (`CONTRACT.md`): renders the Attach-to-Chat `CommandDialog` for `doc_id`.
/// Renders an empty element when `chat_picker_open` is `false`.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    let Some(ui) = s.viewers.notes.by_id.get(doc_id) else {
        return el().key(format!("notes/{doc_id}/chat-picker-closed"));
    };
    if !ui.chat_picker_open {
        return el().key(format!("notes/{doc_id}/chat-picker-closed"));
    }

    let t = tok(cx);
    let cmd_key = format!("notes/{doc_id}/chat-picker-cmd");
    let query = ui.chat_picker_query.text.trim().to_owned();

    // Filter root chat sessions matching query, ranked by `command_score`.
    let sessions = &s.sidebar.store.sessions;
    let mut ranked: Vec<(&crate::wire::types::SessionSummary, f32)> = sessions
        .iter()
        .filter(|sess| is_root_chat(sess, sessions))
        .filter_map(|sess| {
            let label = if sess.title.trim().is_empty() {
                "Untitled chat"
            } else {
                sess.title.as_str()
            };
            if query.is_empty() {
                Some((sess, 1.0))
            } else {
                let score_title = command_score(label, &query);
                let score_proj = sess
                    .project
                    .as_deref()
                    .map(|p| command_score(p, &query))
                    .unwrap_or(0.0);
                let best = score_title.max(score_proj);
                if best > 0.0 {
                    Some((sess, best))
                } else {
                    None
                }
            }
        })
        .collect();
    if !query.is_empty() {
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    }
    ranked.truncate(40);

    let mut item_values: Vec<String> = vec!["__new_chat__".to_owned()];
    for (sess, _) in &ranked {
        item_values.push(sess.id.clone());
    }

    let id_for_select = doc_id.to_owned();
    let id_for_edit = doc_id.to_owned();
    let id_for_new = doc_id.to_owned();
    let id_for_close = doc_id.to_owned();

    let new_chat_row = row()
        .w_full()
        .items_center()
        .gap(8.0)
        .child(icons::message_square_plus(14.0, t.fg_accent))
        .child(
            text("New chat")
                .font(text_sm(weight::MEDIUM))
                .color(t.foreground)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    let mut list_children: Vec<El> = vec![command_group(
        cx,
        CommandGroupProps::default(),
        vec![command_item(
            s,
            cx,
            &cmd_key,
            "__new_chat__",
            new_chat_row,
            CommandItemProps::default().default_selected(true),
            move |st: &mut State, tx: &mut Tx| {
                attach_note_to_route(st, &id_for_new, None, tx);
            },
        )],
    )];

    if !ranked.is_empty() {
        list_children.push(command_separator(cx));
        let mut chat_items: Vec<El> = Vec::with_capacity(ranked.len());
        for (sess, _) in &ranked {
            let title = if sess.title.trim().is_empty() {
                "Untitled chat".to_owned()
            } else {
                sess.title.clone()
            };
            let proj = sess.project.clone();
            let sid = sess.id.clone();
            let id_c = doc_id.to_owned();

            let mut item_row = row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(icons::message_square(13.0, t.fg_tertiary))
                .child(
                    text(title)
                        .font(text_sm(weight::NORMAL))
                        .color(t.foreground)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                );
            if let Some(p) = proj {
                item_row = item_row.child(
                    text(p)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                );
            }

            chat_items.push(command_item(
                s,
                cx,
                &cmd_key,
                sess.id.clone(),
                item_row,
                CommandItemProps::default(),
                move |st: &mut State, tx: &mut Tx| {
                    attach_note_to_route(st, &id_c, Some(&sid), tx);
                },
            ));
        }
        list_children.push(command_group(
            cx,
            CommandGroupProps::default().heading("Recent chats"),
            chat_items,
        ));
    } else if !query.is_empty() {
        list_children.push(command_empty(cx, "No matching chats"));
    }

    let cmd_el = command(
        cx,
        &cmd_key,
        CommandProps::default()
            .item_values(item_values)
            .on_select(move |st: &mut State, val: &str, tx: &mut Tx| {
                if val == "__new_chat__" {
                    attach_note_to_route(st, &id_for_select, None, tx);
                } else {
                    attach_note_to_route(st, &id_for_select, Some(val), tx);
                }
            }),
        vec![
            command_input(
                cx,
                &cmd_key,
                &ui.chat_picker_query,
                CommandInputProps::default()
                    .placeholder("Search chats to attach note…")
                    .autofocus(true)
                    .height(44.0)
                    .a11y_label("Search chats"),
                move |st: &mut State| &mut st.viewers.notes.ui_mut(&id_for_edit).chat_picker_query,
            ),
            command_list(
                &cmd_key,
                CommandListProps::default().max_height(Some(320.0)),
                list_children,
            ),
        ],
    );

    command_dialog(
        cx,
        format!("notes/{doc_id}/chat-picker-dialog"),
        true,
        cmd_el,
        CommandDialogProps::default()
            .title("Attach to chat")
            .description("Choose a chat to attach this note to.")
            .max_width(480.0)
            .on_close(move |st: &mut State, _tx: &mut Tx| {
                let u = st.viewers.notes.ui_mut(&id_for_close);
                u.chat_picker_open = false;
                u.chat_picker_query = TextEdit::default();
            }),
    )
}
