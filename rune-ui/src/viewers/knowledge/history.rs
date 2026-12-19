//! Knowledge revision history slide-over sheet (`History.tsx`).
//!
//! Displays commits scoped to one concept or the entire bundle, drills into any changed concept's
//! own history with a Back chevron, renders per-file status badges and line-colored unified diffs,
//! and confirms restores via an AlertDialog before calling `knowledge_restore`.
//!
//! Owned by lane `viewer-knowledge`.

use std::rc::Rc;

use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{Tok, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button, button_with};
use crate::ui::dialog::{
    DialogFooterProps, DialogProps, dialog_description, dialog_footer, dialog_header, dialog_title,
    dialog_with,
};
use crate::ui::sheet::{
    SheetProps, SheetSide, sheet_description, sheet_header, sheet_title, sheet_with,
};
use crate::wire::types::{Change, ChangeStatus, ChangedFile, Revision};

use super::{
    HISTORY_PAGE_SIZE, RestoreTarget, close_restore_dialog, execute_restore, fetch_history,
    fetch_revision, same_commit, set_history_scope,
};

/// Renders the right-hand History slide-over sheet (`width: 560 px`) when `history_open` is true.
///
/// Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El>`.
pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let k = &s.viewers.knowledge;
    if !k.history_open {
        return None;
    }

    let t = tok(cx);
    let scope = k.history_scope.clone();
    let root_scope = k.history_root_scope.clone();
    let drilled_in = scope != root_scope;

    // Header: optional drill-in Back chevron + "History" title + monospace scope description.
    let mut title_row = row().items_center().gap(4.0);
    if drilled_in {
        let back_label = format!("Back to {}", root_scope.as_deref().unwrap_or("all documents"));
        let back_scope = root_scope.clone();
        title_row = title_row.child(
            button_with(
                cx,
                ButtonContent::El(icons::chevron_left(16.0, t.foreground)),
                ButtonProps::default()
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .key("knowledge/history/back")
                    .a11y_label(back_label),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                set_history_scope(st, back_scope.clone());
            }),
        );
    }
    title_row = title_row.child(sheet_title(cx, Some("knowledge/history/title"), "History"));

    let desc_text = scope.as_deref().unwrap_or("All documents");
    let header = sheet_header(vec![
        title_row,
        sheet_description(cx, Some("knowledge/history/desc"), desc_text),
    ])
    .pr(48.0);

    // Build effective commit list: live `history_changes`, falling back to frozen `history` for
    // headless scene fixtures that populate `s.viewers.knowledge.history` directly.
    let changes: Vec<Change> = if !k.history_changes.is_empty() {
        k.history_changes.clone()
    } else {
        k.history.iter().map(|r| r.change.clone()).collect()
    };

    let current: Option<String> = k
        .selected_revision
        .clone()
        .or_else(|| changes.first().map(|c| c.commit.clone()));
    let listed = match &current {
        None => true,
        Some(cur) => changes.iter().any(|c| same_commit(&c.commit, cur)),
    };

    // Resolve selected revision detail from live RPC result or seeded `k.history`.
    let detail: Option<&Revision> = current.as_deref().and_then(|cur| {
        k.revision_detail
            .as_ref()
            .filter(|r| same_commit(&r.change.commit, cur))
            .or_else(|| k.history.iter().find(|r| same_commit(&r.change.commit, cur)))
    });

    let mut body = col()
        .key("knowledge/history/body")
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .grow(1.0)
        .px(16.0)
        .pb(16.0)
        .scroll(ScrollSpec::vertical());

    if k.history_loading && changes.is_empty() {
        body = body.child(
            col()
                .w_full()
                .gap(8.0)
                .child(skeleton_bar(t, 44.0))
                .child(skeleton_bar(t, 44.0))
                .child(skeleton_bar(t, 44.0)),
        );
    } else if let Some(err) = &k.history_error
        && changes.is_empty()
    {
        body = body.child(failed_view(
            cx,
            "knowledge/history/retry",
            err,
            Rc::new(|st: &mut State, _tx: &mut Tx| {
                fetch_history(st);
            }),
        ));
    } else if changes.is_empty() && current.is_none() {
        body = body.child(
            text("No history yet.")
                .font(text_sm(weight::NORMAL))
                .color(t.fg_tertiary)
                .py(16.0),
        );
    } else {
        // Commit timeline list (capped at ~35% viewport height, independently scrollable).
        let list_max_h = (cx.window_height() * 0.35).clamp(160.0, 360.0);
        let mut commit_list = col()
            .key("knowledge/history/commits")
            .label("Commits")
            .w_full()
            .min_w(0.0)
            .max_h(list_max_h)
            .px(4.0)
            .scroll(ScrollSpec::vertical());

        for (idx, c) in changes.iter().enumerate() {
            let active = current
                .as_deref()
                .is_some_and(|cur| same_commit(&c.commit, cur));
            let commit_click = c.commit.clone();
            let scope_click = scope.clone();

            let mut item = col()
                .key(format!("knowledge/history/commit/{}", c.commit))
                .role("button")
                .label(format!("{} {}", c.commit, c.message))
                .focusable(true)
                .focus_on_press()
                .press_on_return()
                .cursor(Cursor::Pointer)
                .w_full()
                .min_w(0.0)
                .min_h(44.0)
                .px(8.0)
                .py(8.0)
                .gap(2.0)
                .radius(8.0)
                .fill(if active { t.layer_2 } else { Color::TRANSPARENT })
                .hover_fill(t.layer_2)
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    st.viewers.knowledge.selected_revision = Some(commit_click.clone());
                    fetch_revision(st, commit_click.clone(), scope_click.clone());
                })
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .gap(12.0)
                        .items_center()
                        .child(
                            text(short_commit(&c.commit))
                                .font(text_xs_mono(weight::NORMAL))
                                .color(t.fg_tertiary),
                        )
                        .child(
                            text(c.time.clone())
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_tertiary),
                        ),
                )
                .child(
                    text(c.message.clone())
                        .font(text_sm(weight::NORMAL))
                        .color(t.foreground)
                        .wrap(),
                );

            if idx > 0 {
                item = item.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
            }
            commit_list = commit_list.child(item);
        }

        body = body.child(commit_list);

        if k.history_has_more {
            let older_label = if k.history_loading { "Loading…" } else { "Older" };
            body = body.child(
                col()
                    .w_full()
                    .pt(4.0)
                    .child(
                        button_with(
                            cx,
                            older_label,
                            ButtonProps::default()
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .disabled(k.history_loading)
                                .key("knowledge/history/older"),
                        )
                        .w_full()
                        .on_press(|st: &mut State, _tx: &mut Tx| {
                            st.viewers.knowledge.history_limit =
                                st.viewers.knowledge.history_limit.saturating_add(HISTORY_PAGE_SIZE);
                            fetch_history(st);
                        }),
                    ),
            );
        }

        if !listed {
            body = body.child(
                text("The selected change is older than the listed ones.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .pt(8.0)
                    .wrap(),
            );
        }

        // Selected commit detail + unified diffs.
        if let Some(cur_commit) = &current {
            let mut detail_section = col()
                .key(format!("knowledge/history/detail/{cur_commit}"))
                .label("Selected commit")
                .w_full()
                .min_w(0.0)
                .mt(16.0)
                .pt(16.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);

            if k.revision_loading && detail.is_none() {
                detail_section = detail_section.child(
                    col()
                        .w_full()
                        .gap(8.0)
                        .child(skeleton_bar(t, 20.0))
                        .child(skeleton_bar(t, 96.0)),
                );
            } else if let Some(err) = &k.revision_error
                && detail.is_none()
            {
                let retry_commit = cur_commit.clone();
                let retry_scope = scope.clone();
                detail_section = detail_section.child(failed_view(
                    cx,
                    "knowledge/history/revision-retry",
                    err,
                    Rc::new(move |st: &mut State, _tx: &mut Tx| {
                        fetch_revision(st, retry_commit.clone(), retry_scope.clone());
                    }),
                ));
            } else if let Some(rev) = detail {
                detail_section = detail_section.child(revision_detail_view(cx, rev, scope.as_deref()));
            }

            body = body.child(detail_section);
        }
    }

    let mut panel = col()
        .key("knowledge/history/panel")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .child(header)
        .child(body);

    // Restore confirmation AlertDialog (`History.tsx:241-274`).
    if let Some(target) = &k.restoring {
        panel = panel.child(restore_dialog(cx, target, k.restore_pending, k.restore_error.as_deref()));
    }

    Some(sheet_with(
        cx,
        "knowledge/history-sheet",
        true,
        panel,
        SheetProps::default()
            .side(SheetSide::Right)
            .width(560.0)
            .gap(0.0)
            .title_key("knowledge/history/title")
            .description_key("knowledge/history/desc")
            .on_close(Rc::new(|st: &mut State, _tx: &mut Tx| {
                st.viewers.knowledge.history_open = false;
            })),
    ))
}

fn revision_detail_view(cx: &mut Cx<State>, rev: &Revision, scope: Option<&str>) -> El {
    let t = tok(cx);
    let change = &rev.change;

    let parent_line = match &rev.parent {
        None => text("Root commit (compared with an empty bundle)")
            .font(text_xs(weight::NORMAL))
            .color(t.fg_tertiary)
            .wrap(),
        Some(parent) => row()
            .items_center()
            .gap(4.0)
            .child(
                text("Parent")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
            .child(
                text(short_commit(parent))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            ),
    };

    let mut out = col()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(
            row()
                .w_full()
                .gap(12.0)
                .items_center()
                .child(
                    text(short_commit(&change.commit))
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .child(
                    text(change.time.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        )
        .child(
            text(change.message.clone())
                .font(text_sm(weight::NORMAL))
                .color(t.foreground)
                .wrap(),
        )
        .child(parent_line);

    if rev.files.is_empty() {
        out = out.child(
            text("No documents changed in this commit.")
                .font(text_sm(weight::NORMAL))
                .color(t.fg_tertiary)
                .pt(8.0),
        );
    } else {
        let mut files_col = col()
            .key("knowledge/history/files")
            .label("Changed documents")
            .w_full()
            .min_w(0.0)
            .pt(12.0)
            .gap(16.0);

        for f in &rev.files {
            files_col = files_col.child(changed_file_row(cx, rev, f, scope));
        }
        out = out.child(files_col);
    }

    out
}

fn changed_file_row(cx: &mut Cx<State>, rev: &Revision, file: &ChangedFile, scope: Option<&str>) -> El {
    let t = tok(cx);
    let (status_label, fg, bg, border) = match file.status {
        ChangeStatus::Added => ("added", t.success, t.success_bg, t.success_border),
        ChangeStatus::Modified => ("modified", t.info, t.info_bg, t.info_border),
        ChangeStatus::Deleted => ("deleted", t.danger, t.danger_bg, t.danger_border),
    };

    let status_pill = el()
        .px(8.0)
        .py(2.0)
        .radius(9999.0)
        .fill(bg)
        .border(1.0, border)
        .child(
            text(status_label)
                .font(text_xs(weight::MEDIUM))
                .color(fg),
        );

    let id_el = if scope == Some(file.id.as_str()) {
        text(file.id.clone())
            .font(text_xs_mono(weight::NORMAL))
            .color(t.foreground)
            .wrap()
            .min_w(0.0)
            .grow(1.0)
    } else {
        let drill_id = file.id.clone();
        row()
            .key(format!("knowledge/history/drill/{}", file.id))
            .role("button")
            .label(format!("History of {}", file.id))
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .cursor(Cursor::Pointer)
            .min_w(0.0)
            .grow(1.0)
            .py(2.0)
            .radius(4.0)
            .hover_fill(t.layer_2)
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                set_history_scope(st, Some(drill_id.clone()));
            })
            .child(
                text(file.id.clone())
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap(),
            )
    };

    let restore_from = if file.status == ChangeStatus::Deleted {
        rev.parent.clone()
    } else {
        Some(rev.change.commit.clone())
    };

    let mut header = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .child(status_pill)
        .child(id_el);

    if let Some(from) = restore_from {
        let target_id = file.id.clone();
        let target_commit = from.clone();
        let target_change = rev.change.clone();
        header = header.child(
            button_with(
                cx,
                "Restore",
                ButtonProps::default()
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .key(format!("knowledge/history/restore/{}/{}", file.id, from))
                    .a11y_label(format!("Restore {} from {}", file.id, from)),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                st.viewers.knowledge.restore_error = None;
                st.viewers.knowledge.restore_pending = false;
                st.viewers.knowledge.restoring = Some(RestoreTarget {
                    id: target_id.clone(),
                    commit: target_commit.clone(),
                    change: target_change.clone(),
                });
            }),
        );
    }

    let mut item = col()
        .key(format!("knowledge/history/file/{}", file.id))
        .w_full()
        .min_w(0.0)
        .child(header);

    if let Some(diff_el) = unified_diff(cx, &file.id, &file.diff) {
        item = item.child(diff_el);
    }

    item
}

/// Line-colored unified diff box (`History.tsx:379-400`). Wraps lines so narrow sheets never clip.
fn unified_diff(cx: &mut Cx<State>, file_id: &str, diff: &str) -> Option<El> {
    if diff.is_empty() {
        return None;
    }
    let t = tok(cx);
    let trimmed = diff.strip_suffix('\n').unwrap_or(diff);

    let mut box_el = col()
        .key(format!("knowledge/history/diff/{file_id}"))
        .w_full()
        .min_w(0.0)
        .mt(8.0)
        .py(8.0)
        .radius(12.0)
        .fill(t.layer_2);

    for (idx, line) in trimmed.split('\n').enumerate() {
        let (fg, bg) = if line.starts_with("+++") || line.starts_with("---") {
            (t.fg_tertiary, Color::TRANSPARENT)
        } else if line.starts_with("@@") {
            (t.info, Color::TRANSPARENT)
        } else if line.starts_with('+') {
            (t.success, t.success_bg)
        } else if line.starts_with('-') {
            (t.danger, t.danger_bg)
        } else {
            (t.fg_secondary, Color::TRANSPARENT)
        };

        let display = if line.is_empty() { " " } else { line };
        let mut row_el = col()
            .key(format!("knowledge/history/diff/{file_id}/{idx}"))
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .py(1.0);
        if bg != Color::TRANSPARENT {
            row_el = row_el.fill(bg);
        }
        row_el = row_el.child(
            text(display)
                .font(text_xs_mono(weight::NORMAL))
                .color(fg)
                .wrap(),
        );
        box_el = box_el.child(row_el);
    }

    Some(box_el)
}

fn restore_dialog(
    cx: &mut Cx<State>,
    target: &RestoreTarget,
    pending: bool,
    error: Option<&str>,
) -> El {
    let t = tok(cx);
    let lead = if same_commit(&target.commit, &target.change.commit) {
        format!(
            "Rewritten as of {} ({}).",
            target.change.time, target.change.message
        )
    } else {
        format!(
            "Rewritten as it was before {} deleted it ({}, {}).",
            target.change.commit, target.change.time, target.change.message
        )
    };
    let desc = format!("{lead} The current version stays in history.");

    let mut content = col()
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some("knowledge/restore-dialog/title"),
                format!("Restore {} from {}?", target.id, short_commit(&target.commit)),
            ),
            dialog_description(cx, Some("knowledge/restore-dialog/desc"), desc),
        ]));

    if let Some(err) = error {
        content = content.child(
            text(err)
                .font(text_sm(weight::NORMAL))
                .color(t.danger)
                .wrap(),
        );
    }

    let action_label = if pending {
        "Restoring…"
    } else if error.is_some() {
        "Retry"
    } else {
        "Restore"
    };

    let restore_id = target.id.clone();
    let restore_commit = target.commit.clone();

    content = content.child(dialog_footer(
        cx,
        vec![
            button_with(
                cx,
                "Cancel",
                ButtonProps::default()
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Default)
                    .disabled(pending)
                    .key("knowledge/restore-dialog/cancel"),
            )
            .on_press(|st: &mut State, _tx: &mut Tx| {
                close_restore_dialog(st);
            }),
            button_with(
                cx,
                action_label,
                ButtonProps::default()
                    .variant(ButtonVariant::Default)
                    .size(ButtonSize::Default)
                    .disabled(pending)
                    .key("knowledge/restore-dialog/confirm"),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                execute_restore(st, restore_id.clone(), restore_commit.clone());
            }),
        ],
        DialogFooterProps::default(),
    ));

    dialog_with(
        cx,
        "knowledge/restore-dialog",
        true,
        content,
        DialogProps::default()
            .max_width(448.0)
            .show_close_button(false)
            .title_key("knowledge/restore-dialog/title")
            .description_key("knowledge/restore-dialog/desc")
            .on_close(Rc::new(|st: &mut State, _tx: &mut Tx| {
                if !st.viewers.knowledge.restore_pending {
                    close_restore_dialog(st);
                }
            })),
    )
}

fn failed_view(
    cx: &mut Cx<State>,
    key: &str,
    message: &str,
    on_retry: Rc<dyn Fn(&mut State, &mut Tx)>,
) -> El {
    let t = tok(cx);
    col()
        .w_full()
        .py(16.0)
        .gap(8.0)
        .child(
            text(message)
                .font(text_sm(weight::NORMAL))
                .color(t.danger)
                .wrap(),
        )
        .child(
            button(cx, "Retry", ButtonVariant::Outline, ButtonSize::Sm)
                .key(key)
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    on_retry(st, tx);
                }),
        )
}

fn skeleton_bar(t: &Tok, h: f32) -> El {
    el().w_full().h(h).radius(8.0).fill(t.layer_2)
}

fn short_commit(commit: &str) -> String {
    commit.chars().take(7).collect()
}
