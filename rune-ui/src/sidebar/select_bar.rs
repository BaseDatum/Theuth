//! Multi-select action bar pinned below `SessionList` and bulk-delete confirmation dialog.
//!
//! Ports `SelectBar` and bulk archive/delete confirm dialog from `SessionList.tsx`.
//! Owned by the `sidebar-list` lane.

use rune::{Cx, El, Tx, col, row, text};

use crate::app::{Route, State, navigate};
use crate::icons;
use crate::sidebar::store::{rebuild_rows, refresh_sessions};
use crate::theme::{text_xs, tok, weight};
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, DialogFooterProps, DialogProps, button_with,
    dialog_description, dialog_footer, dialog_header, dialog_title, dialog_with,
};
use crate::wire::methods::{ArchiveSession, DeleteSession};

const SELECT_BAR_KEY: &str = "sidebar/select-bar";
const BULK_DELETE_DIALOG_KEY: &str = "sidebar/bulk-delete";

/// Clear the multi-selection and dismiss the bulk-delete confirmation dialog.
pub fn clear_selection(s: &mut State) {
    s.sidebar.list.selected_ids.clear();
    s.sidebar.list.anchor_id = None;
    s.sidebar.list.bulk_delete_open = false;
}

/// Complete one in-flight bulk RPC item and finalize selection when all have settled
/// (retaining only the failed subset, matching React's `Promise.allSettled`).
fn finish_bulk_item(s: &mut State, failed_id: Option<String>) {
    if let Some(id) = failed_id {
        s.sidebar.list.bulk_failed.insert(id);
    }
    s.sidebar.list.bulk_pending = s.sidebar.list.bulk_pending.saturating_sub(1);
    if s.sidebar.list.bulk_pending == 0 {
        s.sidebar.list.bulk_busy = false;
        let failed = std::mem::take(&mut s.sidebar.list.bulk_failed);
        let op = s.sidebar.list.bulk_op.take().unwrap_or("update");
        if failed.is_empty() {
            clear_selection(s);
        } else {
            let n = failed.len();
            s.sidebar.list.selected_ids = failed;
            s.sidebar.list.anchor_id = s.sidebar.list.selected_ids.iter().next().cloned();
            s.new_chat.status_notice = Some(format!(
                "Could not {op} {n} chat{}",
                if n == 1 { "" } else { "s" }
            ));
        }
        rebuild_rows(s);
        refresh_sessions(s);
    }
}

/// Bulk archive or unarchive all currently selected sessions, keeping only failures selected.
fn run_bulk_archive(s: &mut State, target_archived: bool) {
    if s.sidebar.list.bulk_busy || s.sidebar.list.selected_ids.is_empty() {
        return;
    }
    let ids: Vec<String> = s.sidebar.list.selected_ids.iter().cloned().collect();
    s.sidebar.list.bulk_busy = true;
    s.sidebar.list.bulk_pending = ids.len();
    s.sidebar.list.bulk_failed.clear();
    s.sidebar.list.bulk_op = Some(if target_archived {
        "archive"
    } else {
        "unarchive"
    });

    for id in ids {
        let id_cb = id.clone();
        s.rpc
            .call::<ArchiveSession>((id, target_archived), move |s, res, _tx| match res {
                Ok(()) => {
                    if let Some(sess) = s
                        .sidebar
                        .store
                        .sessions
                        .iter_mut()
                        .find(|x| x.id == id_cb)
                    {
                        sess.archived = target_archived;
                    }
                    finish_bulk_item(s, None);
                }
                Err(_) => {
                    finish_bulk_item(s, Some(id_cb));
                }
            });
    }
}

/// Bulk delete all currently selected sessions, keeping only failures selected.
fn run_bulk_delete(s: &mut State) {
    if s.sidebar.list.bulk_busy || s.sidebar.list.selected_ids.is_empty() {
        return;
    }
    let ids: Vec<String> = s.sidebar.list.selected_ids.iter().cloned().collect();
    s.sidebar.list.bulk_delete_open = false;
    s.sidebar.list.bulk_busy = true;
    s.sidebar.list.bulk_pending = ids.len();
    s.sidebar.list.bulk_failed.clear();
    s.sidebar.list.bulk_op = Some("delete");

    for id in ids {
        let id_cb = id.clone();
        s.rpc
            .call::<DeleteSession>((id,), move |s, res, tx| match res {
                Ok(()) => {
                    s.sidebar.store.sessions.retain(|x| x.id != id_cb);
                    if matches!(&s.route, Route::Session(cur) if cur == &id_cb) {
                        navigate(s, Route::NewChat, tx);
                    }
                    finish_bulk_item(s, None);
                }
                Err(_) => {
                    finish_bulk_item(s, Some(id_cb));
                }
            });
    }
}

/// True when every currently selected session is archived (`SessionList.tsx` `allArchived`).
fn all_selected_archived(s: &State) -> bool {
    let selected = &s.sidebar.list.selected_ids;
    if selected.is_empty() {
        return false;
    }
    selected.iter().all(|id| {
        s.sidebar
            .store
            .sessions
            .iter()
            .find(|sess| sess.id == *id)
            .is_some_and(|sess| sess.archived)
    })
}

/// Pinned footer bar shown when `s.sidebar.list.selected_ids` is non-empty (`N selected`, Clear, Archive/Unarchive, Delete).
pub fn select_bar(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let count = s.sidebar.list.selected_ids.len();
    if count == 0 {
        return None;
    }

    let t = *tok(cx);
    let busy = s.sidebar.list.bulk_busy;
    let all_archived = all_selected_archived(s);
    let archive_label = if all_archived { "Unarchive" } else { "Archive" };

    let clear_btn = button_with(
        cx,
        icons::x(16.0, t.foreground),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
            .key(format!("{SELECT_BAR_KEY}/clear"))
            .a11y_label("Clear selection")
            .disabled(busy),
    )
    .help("Clear selection")
    .on_press(|s: &mut State, _tx: &mut Tx| {
        clear_selection(s);
    });

    let target_archived = !all_archived;
    let archive_btn = button_with(
        cx,
        archive_label,
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
            .key(format!("{SELECT_BAR_KEY}/archive"))
            .disabled(busy),
    )
    .px(8.0)
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        run_bulk_archive(s, target_archived);
    });

    let delete_btn = button_with(
        cx,
        "Delete",
        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
            .key(format!("{SELECT_BAR_KEY}/delete"))
            .disabled(busy),
    )
    .px(8.0)
    .on_press(|s: &mut State, _tx: &mut Tx| {
        s.sidebar.list.bulk_delete_open = true;
    });

    Some(
        row()
            .key(SELECT_BAR_KEY)
            .role("toolbar")
            .label("Selected chats actions")
            .w_full()
            .h(40.0)
            .px(8.0)
            .gap(2.0)
            .items_center()
            .fill(t.sidebar)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.sidebar_border)
            .child(
                text(format!("{count} selected"))
                    .font(text_xs(weight::MEDIUM))
                    .color(t.sidebar_foreground)
                    .pl(2.0)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(clear_btn)
            .child(archive_btn)
            .child(delete_btn),
    )
}

/// Confirmation dialog for bulk-deleting `selected_ids` (`AlertDialog` in `SessionList.tsx`).
pub fn bulk_delete_dialog(s: &State, cx: &mut Cx<State>) -> El {
    let count = s.sidebar.list.selected_ids.len();
    let open = s.sidebar.list.bulk_delete_open && count > 0;
    if !open {
        return dialog_with(cx, BULK_DELETE_DIALOG_KEY, false, rune::el(), DialogProps::default());
    }
    let busy = s.sidebar.list.bulk_busy;

    let title_key = format!("{BULK_DELETE_DIALOG_KEY}/title");
    let desc_key = format!("{BULK_DELETE_DIALOG_KEY}/desc");

    let title_text = if count == 1 {
        "Delete this chat?".to_string()
    } else {
        format!("Delete {count} chats?")
    };

    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Default)
            .key(format!("{BULK_DELETE_DIALOG_KEY}/cancel"))
            .disabled(busy),
    )
    .on_press(|s: &mut State, _tx: &mut Tx| {
        s.sidebar.list.bulk_delete_open = false;
    });

    let confirm_btn = button_with(
        cx,
        "Delete",
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Default)
            .key(format!("{BULK_DELETE_DIALOG_KEY}/confirm"))
            .default_button(true)
            .disabled(busy),
    )
    .on_press(|s: &mut State, _tx: &mut Tx| {
        run_bulk_delete(s);
    });

    let content = col()
        .key(format!("{BULK_DELETE_DIALOG_KEY}/body"))
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some(&title_key), title_text),
            dialog_description(
                cx,
                Some(&desc_key),
                "Any subagent chats under them go too. This cannot be undone.",
            ),
        ]))
        .child(dialog_footer(
            cx,
            vec![cancel_btn, confirm_btn],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        BULK_DELETE_DIALOG_KEY,
        open,
        content,
        DialogProps::default()
            .max_width(512.0)
            .padding(24.0)
            .gap(16.0)
            .show_close_button(false)
            .close_on_outside_click(false)
            .trigger_key(format!("{SELECT_BAR_KEY}/delete"))
            .title_key(title_key)
            .description_key(desc_key)
            .on_close(|s: &mut State, _tx: &mut Tx| {
                s.sidebar.list.bulk_delete_open = false;
            }),
    )
}
