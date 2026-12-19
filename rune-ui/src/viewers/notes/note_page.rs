//! Full Note & Board detail page (`routes/notes_.$id.tsx` + `components/notes/NotePage.tsx`).
//!
//! Frozen seam:
//! `pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str, edit: bool, notebook_id: Option<&str>, host: &ViewHost) -> El`.
//!
//! Layout & features:
//! - Optional `OriginBack` band above the header
//! - Sticky header: Back button (Notes or Notebook), inline editable title, Board Read/Edit
//!   toggle, clickable project chip, live sync/save status badge with Retry, `ServerChip`
//!   (mesh placement + connected live agents/peers), compact `NoteStats` pill, Outline toggle
//!   (`⇧⌘O`), `WideLayout` toggle (`⇧⌘U`), `ExportMenu`, Snapshots history drawer, Linked Chat
//!   panel toggle, mesh `MoveNote` dropdown, overflow menu (Rename, Move to project…, Attach
//!   to chat…, Copy link, Undo agent edit, Pop out window, Delete)
//! - Optional `ServerBanner` (mesh failover / split partition)
//! - Main split: board reader (`board::view_reader`) or width-constrained editor body
//!   (`editor::document_page::view`), footer word/char/reading-time stats bar, docked
//!   `NoteOutline` rail, docked `NoteChat` panel
//! - Modals: `ChatPicker`, `MoveNote`, 2-pane Snapshots History + Markdown Preview + Restore
//!   confirmation, and Delete confirmation dialog.

use rune::{Align, Color, Cursor, Cx, El, Key, ScrollSpec, Side, TextEdit, Tx, col, el, row, text};
use rune_kit::Markdown;

use crate::app::State;
use crate::composer_meta::money::{fmt_bytes, now_ms};
use crate::doc_sync::{DocConnectionState, SaveStatusKind};
use crate::icons;
use crate::library::origin::origin_back_band;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::panes::lib_popout::{can_popout, is_popout_window, open_popout};
use crate::panes::tiles::open::open_note_tile;
use crate::panes::PopoutTarget;
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{project_color, radius, text_px, text_sm, text_xs, tok, weight};
use crate::ui::{
    BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogFooterProps,
    DialogProps, DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, InputProps,
    TooltipOptions, badge, button_with, dialog_description, dialog_footer, dialog_header,
    dialog_title, dialog_with, dropdown_menu_item, dropdown_menu_with, input_with, tooltip_with,
};
use crate::viewers::notes::stats::{
    day_heading, fmt_count, format_badge_summary, format_reading_time, format_relative_edited,
    full_at, hhmm_local, stats_for_doc,
};
use crate::viewers::notes::{
    chat_picker, export_menu, move_note, note_chat, note_outline, server_chip, wide_layout,
};
use crate::wire::types::{DocKind, SnapshotInfo};

fn resolved_doc_title(s: &State, doc_id: &str) -> String {
    if let Some(d) = s.viewers.notes.docs.iter().find(|d| d.id == doc_id)
        && !d.title.trim().is_empty()
    {
        return d.title.clone();
    }
    if let Some(ch) = s.doc_sync.channels.get(doc_id)
        && let Some(ref meta) = ch.meta
        && !meta.title.trim().is_empty()
    {
        return meta.title.clone();
    }
    String::new()
}

fn resolved_doc_is_board(s: &State, doc_id: &str) -> bool {
    if let Some(d) = s.viewers.notes.docs.iter().find(|d| d.id == doc_id) {
        return matches!(d.kind, DocKind::Board);
    }
    if let Some(ch) = s.doc_sync.channels.get(doc_id)
        && let Some(ref meta) = ch.meta
    {
        return meta.kind == "board";
    }
    false
}

fn resolved_doc_project<'a>(s: &'a State, doc_id: &str) -> Option<&'a str> {
    if let Some(d) = s.viewers.notes.docs.iter().find(|d| d.id == doc_id)
        && let Some(ref p) = d.project
        && !p.trim().is_empty()
    {
        return Some(p.as_str());
    }
    s.doc_sync
        .channels
        .get(doc_id)
        .and_then(|c| c.meta.as_ref())
        .and_then(|m| m.project.as_deref())
        .filter(|p| !p.trim().is_empty())
}

fn resolved_updated_ms(s: &State, doc_id: &str) -> i64 {
    if let Some(ch) = s.doc_sync.channels.get(doc_id)
        && let Some(ref meta) = ch.meta
        && meta.updated_ms > 0
    {
        return meta.updated_ms as i64;
    }
    s.viewers
        .notes
        .docs
        .iter()
        .find(|d| d.id == doc_id)
        .map(|d| d.updated_ms)
        .unwrap_or(0)
}

fn start_title_edit(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let cur = resolved_doc_title(s, doc_id);
    let ui = s.viewers.notes.ui_mut(doc_id);
    ui.title_draft = Some(cur.clone());
    ui.title_edit = TextEdit::new(&cur);
    tx.focus_when_shown(format!("notes/{doc_id}/title-input"), true);
}

fn commit_title_edit(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let next = {
        let ui = s.viewers.notes.ui_mut(doc_id);
        let raw = ui.title_edit.text.trim().to_owned();
        ui.title_draft = None;
        raw
    };
    let cur = resolved_doc_title(s, doc_id);
    if !next.is_empty() && next != cur {
        crate::viewers::notes::rename_doc(s, doc_id, next, tx);
    }
}

fn cancel_title_edit(s: &mut State, doc_id: &str) {
    let ui = s.viewers.notes.ui_mut(doc_id);
    ui.title_draft = None;
}

fn render_sync_badge(s: &State, cx: &mut Cx<State>, doc_id: &str, updated_ms: i64, now: u64) -> El {
    let t = tok(cx);
    let save_st = crate::doc_sync::save_status(s, doc_id);
    let conn_st = s
        .doc_sync
        .channels
        .get(doc_id)
        .map(|c| c.conn.clone())
        .unwrap_or(DocConnectionState::Idle);

    match (&conn_st, &save_st) {
        (DocConnectionState::Error(msg), _) | (_, SaveStatusKind::Error(msg)) => {
            let id_retry = doc_id.to_owned();
            tooltip_with(
                row()
                    .key(format!("notes/{doc_id}/sync-error"))
                    .items_center()
                    .gap(5.0)
                    .h(22.0)
                    .px(7.0)
                    .radius(radius::FULL)
                    .fill(t.status_danger_bg)
                    .border(1.0, t.status_danger_border.alpha(0.45))
                    .cursor(Cursor::Pointer)
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .on_press(move |st: &mut State, tx: &mut Tx| {
                        crate::doc_sync::ensure_open(st, &id_retry, tx);
                    })
                    .child(icons::alert_circle(12.0, t.status_danger_fg))
                    .child(
                        text("Sync error · Retry")
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.status_danger_fg),
                    ),
                msg.clone(),
                TooltipOptions::default().side(Side::Bottom),
            )
        }
        (_, SaveStatusKind::Offline(queued)) => {
            let label = if *queued > 0 {
                format!("Offline ({queued})")
            } else {
                "Offline".to_owned()
            };
            tooltip_with(
                row()
                    .key(format!("notes/{doc_id}/sync-offline"))
                    .items_center()
                    .gap(4.0)
                    .h(22.0)
                    .px(7.0)
                    .radius(radius::FULL)
                    .fill(t.status_warning_bg)
                    .border(1.0, t.status_warning_border.alpha(0.4))
                    .child(icons::cloud_off(12.0, t.status_warning_fg))
                    .child(
                        text(label)
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.status_warning_fg),
                    ),
                "Changes are queued locally and will sync when the engine reconnects.",
                TooltipOptions::default().side(Side::Bottom),
            )
        }
        (DocConnectionState::Opening, _) => row()
            .key(format!("notes/{doc_id}/sync-opening"))
            .items_center()
            .gap(4.0)
            .child(icons::loader_2(12.0, t.fg_tertiary))
            .child(
                text("Opening…")
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            ),
        (DocConnectionState::Reconnecting, _) => row()
            .key(format!("notes/{doc_id}/sync-reconnecting"))
            .items_center()
            .gap(4.0)
            .child(icons::loader_2(12.0, t.status_warning_fg))
            .child(
                text("Reconnecting…")
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.status_warning_fg),
            ),
        (_, SaveStatusKind::Saving) => row()
            .key(format!("notes/{doc_id}/sync-saving"))
            .items_center()
            .gap(4.0)
            .child(icons::loader_2(12.0, t.fg_tertiary))
            .child(
                text("Saving…")
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            ),
        (_, SaveStatusKind::Saved) => {
            let tip = if updated_ms > 0 {
                format!("Saved · {}", full_at(updated_ms))
            } else {
                "All changes saved".to_owned()
            };
            tooltip_with(
                row()
                    .key(format!("notes/{doc_id}/sync-saved"))
                    .items_center()
                    .gap(4.0)
                    .child(icons::check(12.0, t.status_success_fg))
                    .child(
                        text("Saved")
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
                tip,
                TooltipOptions::default().side(Side::Bottom),
            )
        }
        _ => {
            let rel = format_relative_edited(updated_ms, now);
            if rel.is_empty() {
                el().key(format!("notes/{doc_id}/sync-idle"))
            } else {
                tooltip_with(
                    row()
                        .key(format!("notes/{doc_id}/sync-idle"))
                        .items_center()
                        .gap(4.0)
                        .child(icons::clock(11.0, t.fg_tertiary))
                        .child(
                            text(rel)
                                .font(text_px(11.0, 14.0, weight::NORMAL))
                                .color(t.fg_tertiary),
                        ),
                    full_at(updated_ms),
                    TooltipOptions::default().side(Side::Bottom),
                )
            }
        }
    }
}

fn render_snapshots_dialog(s: &State, cx: &mut Cx<State>, doc_id: &str, now: u64) -> Option<El> {
    let ui = s.viewers.notes.by_id.get(doc_id)?;
    if !ui.history_open {
        return None;
    }
    let t = tok(cx);

    // Group snapshots by local calendar day (preserving newest-first order)
    let mut grouped: Vec<(String, Vec<&SnapshotInfo>)> = Vec::new();
    for snap in &ui.snapshots {
        let day = day_heading(snap.at_ms, now as i64);
        if let Some((_, list)) = grouped.last_mut().filter(|(d, _)| d == &day) {
            list.push(snap);
        } else {
            grouped.push((day, vec![snap]));
        }
    }

    let selected_snap = ui
        .preview_snapshot_id
        .as_deref()
        .and_then(|name| ui.snapshots.iter().find(|sn| sn.name == name))
        .or_else(|| ui.snapshots.first());

    let id_refresh = doc_id.to_owned();
    let list_header = row()
        .w_full()
        .h(36.0)
        .px(12.0)
        .items_center()
        .justify_between()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(icons::history(13.0, t.fg_secondary))
                .child(
                    text("Snapshots")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.foreground),
                ),
        )
        .child(tooltip_with(
            button_with(
                cx,
                ButtonContent::Icon(if ui.snapshots_loading {
                    icons::loader_2(12.0, t.fg_tertiary)
                } else {
                    icons::rotate_cw(12.0, t.fg_secondary)
                }),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("notes/{doc_id}/snaps/refresh"))
                    .disabled(ui.snapshots_loading)
                    .a11y_label("Refresh snapshots"),
            )
            .press_on_return()
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                crate::viewers::notes::fetch_snapshots(st, &id_refresh);
            }),
            "Refresh snapshots",
            TooltipOptions::default().side(Side::Bottom),
        ));

    let list_body = if ui.snapshots_loading && ui.snapshots.is_empty() {
        col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .gap(6.0)
            .child(icons::loader_2(16.0, t.fg_tertiary))
            .child(
                text("Loading snapshots…")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    } else if let Some(ref err) = ui.snapshots_error
        && ui.snapshots.is_empty()
    {
        let id_retry = doc_id.to_owned();
        col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .px(14.0)
            .gap(8.0)
            .child(icons::alert_circle(18.0, t.destructive))
            .child(
                text(err.clone())
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_secondary),
            )
            .child(
                button_with(
                    cx,
                    ButtonContent::Text("Retry".to_owned()),
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("notes/{doc_id}/snaps/retry")),
                )
                .press_on_return()
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    crate::viewers::notes::fetch_snapshots(st, &id_retry);
                }),
            )
    } else if ui.snapshots.is_empty() {
        col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .px(16.0)
            .gap(6.0)
            .child(icons::history(20.0, t.fg_tertiary))
            .child(
                text("No snapshots yet")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                text("Snapshots are saved automatically before restores and major edits.")
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    } else {
        let mut sc = col()
            .key(format!("notes/{doc_id}/snaps/list"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .px(8.0)
            .py(8.0)
            .gap(10.0);

        for (day, items) in grouped {
            let mut grp = col().w_full().gap(2.0).child(
                text(day)
                    .font(text_px(10.5, 14.0, weight::SEMIBOLD))
                    .color(t.fg_tertiary)
                    .px(6.0)
                    .py(2.0),
            );
            for snap in items {
                let active = selected_snap.is_some_and(|cur| cur.name == snap.name);
                let id_doc = doc_id.to_owned();
                let snap_name = snap.name.clone();
                let time_str = hhmm_local(snap.at_ms);
                let size_str = fmt_bytes(snap.bytes.max(0) as u64);
                let lbl = if snap.label.trim().is_empty() {
                    "snapshot"
                } else {
                    snap.label.as_str()
                };

                grp = grp.child(
                    col()
                        .key(format!("notes/{doc_id}/snap/{}", snap.name))
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .gap(2.0)
                        .radius(radius::MD)
                        .cursor(Cursor::Pointer)
                        .fill(if active {
                            t.accent.alpha(0.65)
                        } else {
                            Color::TRANSPARENT
                        })
                        .hover_fill(t.accent.alpha(0.45))
                        .role("button")
                        .focusable(true)
                        .press_on_return()
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            crate::viewers::notes::select_snapshot(st, &id_doc, &snap_name);
                        })
                        .child(
                            row()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .child(
                                    text(time_str)
                                        .font(text_xs(weight::MEDIUM))
                                        .color(t.foreground),
                                )
                                .child(
                                    text(size_str)
                                        .font(text_px(10.5, 14.0, weight::NORMAL))
                                        .color(t.fg_tertiary),
                                ),
                        )
                        .child(
                            text(lbl)
                                .font(text_px(11.0, 14.0, weight::NORMAL))
                                .color(t.fg_secondary)
                                .truncate(),
                        ),
                );
            }
            sc = sc.child(grp);
        }
        sc
    };

    let left_pane = col()
        .w(240.0)
        .shrink_by(0.0)
        .h_full()
        .min_h(0.0)
        .border_sides([0.0, 1.0, 0.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_1.alpha(0.5))
        .child(list_header)
        .child(list_body);

    // Right pane: snapshot markdown preview + Restore bar
    let right_pane = if let Some(snap) = selected_snap {
        let confirming = ui.restore_confirm_name.as_deref() == Some(snap.name.as_str());
        let restoring = ui.restoring;
        let id_arm = doc_id.to_owned();
        let snap_arm = snap.name.clone();
        let id_exec = doc_id.to_owned();
        let snap_exec = snap.name.clone();
        let id_cancel = doc_id.to_owned();

        let preview_header = row()
            .w_full()
            .min_h(40.0)
            .px(14.0)
            .py(6.0)
            .items_center()
            .justify_between()
            .gap(10.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(1.0)
                    .child(
                        text(full_at(snap.at_ms))
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.foreground)
                            .truncate(),
                    )
                    .child(
                        text(format!(
                            "{} · {}",
                            if snap.label.trim().is_empty() {
                                "snapshot"
                            } else {
                                snap.label.as_str()
                            },
                            fmt_bytes(snap.bytes.max(0) as u64)
                        ))
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                    ),
            )
            .child(if confirming {
                row()
                    .items_center()
                    .gap(6.0)
                    .child(
                        text("Replace current content?")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.status_warning_fg),
                    )
                    .child(
                        button_with(
                            cx,
                            ButtonContent::Text("Cancel".to_owned()),
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                                .key(format!("notes/{doc_id}/snaps/restore-cancel"))
                                .disabled(restoring),
                        )
                        .press_on_return()
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            st.viewers.notes.ui_mut(&id_cancel).restore_confirm_name = None;
                        }),
                    )
                    .child(
                        button_with(
                            cx,
                            ButtonContent::Text(if restoring {
                                "Restoring…".to_owned()
                            } else {
                                "Confirm restore".to_owned()
                            }),
                            ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Xs)
                                .key(format!("notes/{doc_id}/snaps/restore-confirm"))
                                .disabled(restoring),
                        )
                        .press_on_return()
                        .on_press(move |st: &mut State, tx: &mut Tx| {
                            crate::viewers::notes::restore_snapshot(st, &id_exec, &snap_exec, tx);
                        }),
                    )
            } else {
                button_with(
                    cx,
                    ButtonContent::IconText {
                        icon: icons::rotate_ccw(12.0, t.foreground),
                        text: "Restore version".to_owned(),
                    },
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("notes/{doc_id}/snaps/restore-arm"))
                        .disabled(restoring),
                )
                .press_on_return()
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    st.viewers.notes.ui_mut(&id_arm).restore_confirm_name = Some(snap_arm.clone());
                })
            });

        let preview_body = if ui.preview_loading {
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .center()
                .gap(6.0)
                .child(icons::loader_2(16.0, t.fg_tertiary))
                .child(
                    text("Loading preview…")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                )
        } else if let Some(ref err) = ui.preview_error {
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .center()
                .px(20.0)
                .gap(6.0)
                .child(icons::alert_circle(18.0, t.destructive))
                .child(
                    text(err.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary),
                )
        } else if let Some(ref md) = ui.preview_markdown {
            if md.trim().is_empty() {
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .center()
                    .child(
                        text("(Empty document in this snapshot)")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    )
            } else {
                let kit = crate::theme_kit::kit(cx);
                col()
                    .key(format!("notes/{doc_id}/snaps/preview-scroll"))
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .padding(18.0)
                    .child(
                        Markdown::new(md.as_str())
                            .key(format!("notes/{doc_id}/snaps/md/{}", snap.name))
                            .build(&kit),
                    )
            }
        } else {
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .center()
                .child(
                    text("Select a snapshot to preview")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                )
        };

        col()
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .min_h(0.0)
            .child(preview_header)
            .child(preview_body)
    } else {
        col()
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .min_h(0.0)
            .center()
            .child(
                text("No snapshot selected")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    };

    let body = col()
        .w_full()
        .h(540.0)
        .min_h(0.0)
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .border(1.0, t.border_subtle)
                .radius(radius::MD)
                .child(left_pane)
                .child(right_pane),
        );

    let id_close = doc_id.to_owned();
    Some(dialog_with(
        cx,
        format!("notes/{doc_id}/history-dialog"),
        true,
        col()
            .w_full()
            .gap(10.0)
            .child(dialog_header(vec![
                dialog_title(
                    cx,
                    Some(&format!("notes/{doc_id}/history-title")),
                    "Version history",
                ),
                dialog_description(
                    cx,
                    Some(&format!("notes/{doc_id}/history-desc")),
                    "Inspect past snapshots and restore an earlier version. Use ↑/↓ to step through versions.",
                ),
            ]))
            .child(body),
        DialogProps::default()
            .max_width(860.0)
            .max_height(660.0)
            .a11y_label("Version history")
            .on_close(move |st: &mut State, _tx: &mut Tx| {
                let u = st.viewers.notes.ui_mut(&id_close);
                u.history_open = false;
                u.restore_confirm_name = None;
            }),
    ))
}

fn render_delete_dialog(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    notebook_id: Option<&str>,
    host: &ViewHost,
) -> Option<El> {
    let ui = s.viewers.notes.by_id.get(doc_id)?;
    if !ui.delete_confirm {
        return None;
    }

    let title = {
        let raw = resolved_doc_title(s, doc_id);
        if raw.is_empty() {
            "Untitled".to_owned()
        } else {
            raw
        }
    };
    let id_cancel = doc_id.to_owned();
    let id_close = doc_id.to_owned();
    let id_del = doc_id.to_owned();
    let back_path = match notebook_id {
        Some(nb) => format!("/notebooks/{nb}"),
        None => "/notes".to_owned(),
    };
    let host_del = host.clone();

    let content = col()
        .w_full()
        .gap(14.0)
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some(&format!("notes/{doc_id}/del-title")),
                "Delete note?",
            ),
            dialog_description(
                cx,
                Some(&format!("notes/{doc_id}/del-desc")),
                format!("Move \"{title}\" to trash?"),
            ),
        ]))
        .child(dialog_footer(
            cx,
            vec![
                button_with(
                    cx,
                    ButtonContent::Text("Cancel".to_owned()),
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                        .key(format!("notes/{doc_id}/del-cancel")),
                )
                .press_on_return()
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    st.viewers.notes.ui_mut(&id_cancel).delete_confirm = false;
                }),
                button_with(
                    cx,
                    ButtonContent::Text("Delete".to_owned()),
                    ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                        .key(format!("notes/{doc_id}/del-confirm")),
                )
                .press_on_return()
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    st.viewers.notes.ui_mut(&id_del).delete_confirm = false;
                    crate::viewers::notes::delete_doc(
                        st,
                        &id_del,
                        Some((host_del.clone(), back_path.clone())),
                        tx,
                    );
                }),
            ],
            DialogFooterProps::default(),
        ));

    Some(dialog_with(
        cx,
        format!("notes/{doc_id}/del-dialog"),
        true,
        content,
        DialogProps::default()
            .max_width(400.0)
            .a11y_label("Delete note")
            .on_close(move |st: &mut State, _tx: &mut Tx| {
                st.viewers.notes.ui_mut(&id_close).delete_confirm = false;
            }),
    ))
}

/// Frozen seam (`CONTRACT.md`): full Note & Board page (`/notes/:id`).
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    edit: bool,
    notebook_id: Option<&str>,
    host: &ViewHost,
) -> El {
    view_inner(s, cx, doc_id, edit, notebook_id, false, None, host)
}

/// Embedded Note pane (e.g., meeting control center right-hand pane: `<NoteView embedded meeting />`).
/// Omits back link, origin back-band, wide/chat toggles, and Delete when owned by a meeting.
pub fn view_embedded(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    meeting_id: Option<&str>,
    host: &ViewHost,
) -> El {
    view_inner(s, cx, doc_id, false, None, true, meeting_id, host)
}

#[allow(clippy::too_many_arguments)]
fn view_inner(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    edit: bool,
    notebook_id: Option<&str>,
    embedded: bool,
    meeting_id: Option<&str>,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let now = now_ms();
    let ui = s.viewers.notes.by_id.get(doc_id);

    let is_board = resolved_doc_is_board(s, doc_id);
    let editing_board = edit || ui.is_some_and(|u| u.editing_board);
    let show_board_reader = is_board && !editing_board;

    let outline_open = !embedded && ui.is_some_and(|u| u.outline_open) && !show_board_reader;
    let chat_open = ui.is_some_and(|u| u.chat_open);
    let wide = ui
        .map(|u| u.wide_layout)
        .unwrap_or(s.viewers.notes.default_wide_layout);

    let title = resolved_doc_title(s, doc_id);
    let display_title = if title.is_empty() {
        "Untitled".to_owned()
    } else {
        title.clone()
    };
    let project = resolved_doc_project(s, doc_id);
    let updated_ms = resolved_updated_ms(s, doc_id);
    let doc_stats = stats_for_doc(s, doc_id);

    // Back button
    let back_path = match notebook_id {
        Some(nb) => format!("/notebooks/{nb}"),
        None => "/notes".to_owned(),
    };
    let back_tip = if notebook_id.is_some() {
        "Back to notebook"
    } else {
        "All notes"
    };
    let host_back = host.clone();

    let back_btn = tooltip_with(
        button_with(
            cx,
            ButtonContent::Icon(icons::chevron_left(15.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("notes/{doc_id}/back"))
                .a11y_label(back_tip),
        )
        .press_on_return()
        .on_press(move |st: &mut State, tx: &mut Tx| {
            navigate_in_host(st, &host_back, &back_path, tx);
        }),
        back_tip,
        TooltipOptions::default().side(Side::Bottom),
    );

    // Inline editable title
    let editing_title = ui.is_some_and(|u| u.title_draft.is_some());
    let fallback_title_edit = TextEdit::default();
    let title_edit_ref = ui.map(|u| &u.title_edit).unwrap_or(&fallback_title_edit);

    let title_el = if editing_title {
        let id_e = doc_id.to_owned();
        let id_k = doc_id.to_owned();
        let id_done = doc_id.to_owned();
        row()
            .key(format!("notes/{doc_id}/title-edit-wrap"))
            .items_center()
            .gap(4.0)
            .max_w(320.0)
            .min_w(140.0)
            .child(
                input_with(
                    cx,
                    format!("notes/{doc_id}/title-input"),
                    title_edit_ref,
                    InputProps::default()
                        .placeholder("Untitled")
                        .autofocus(true)
                        .a11y_label("Note title"),
                )
                .h(26.0)
                .grow(1.0)
                .min_w(0.0)
                .on_edit(move |st: &mut State| &mut st.viewers.notes.ui_mut(&id_e).title_edit)
                .on_input_key(move |st: &mut State, k, tx: &mut Tx| match k.key {
                    Key::Enter => {
                        commit_title_edit(st, &id_k, tx);
                        true
                    }
                    Key::Escape => {
                        cancel_title_edit(st, &id_k);
                        true
                    }
                    _ => false,
                }),
            )
            .child(
                button_with(
                    cx,
                    ButtonContent::Icon(icons::check(12.0, t.fg_accent)),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                        .key(format!("notes/{doc_id}/title-commit"))
                        .a11y_label("Save title"),
                )
                .press_on_return()
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    commit_title_edit(st, &id_done, tx);
                }),
            )
    } else {
        let id_start = doc_id.to_owned();
        let title_text = {
            let t_el = text(display_title.clone())
                .font(text_sm(weight::SEMIBOLD))
                .color(if title.is_empty() {
                    t.fg_tertiary
                } else {
                    t.foreground
                })
                .truncate()
                .shrink()
                .min_w(0.0);
            if embedded { t_el.grow(1.0) } else { t_el }
        };
        let btn = row()
            .key(format!("notes/{doc_id}/title-btn"))
            .items_center()
            .gap(4.0)
            .h(26.0)
            .px(6.0)
            .max_w(300.0)
            .min_w(0.0)
            .shrink()
            .radius(radius::SM)
            .cursor(Cursor::Pointer)
            .hover_fill(t.accent.alpha(0.45))
            .role("button")
            .focusable(true)
            .press_on_return()
            .on_press(move |st: &mut State, tx: &mut Tx| {
                start_title_edit(st, &id_start, tx);
            })
            .child(title_text);
        if embedded { btn.grow(1.0) } else { btn }
    };

    // Left cluster: Back + Title + Board Read/Edit toggle + Project chip + Sync badge + ServerChip
    let mut left_cluster = row()
        .key(format!("notes/{doc_id}/hdr-left"))
        .items_center()
        .gap(6.0)
        .grow(1.0)
        .min_w(0.0);
    if !embedded {
        left_cluster = left_cluster.child(back_btn);
    }
    left_cluster = left_cluster.child(title_el);

    if is_board && !embedded {
        let id_read = doc_id.to_owned();
        let id_edit = doc_id.to_owned();
        left_cluster = left_cluster
            .child(badge(cx, "Board", BadgeVariant::Secondary))
            .child(
                row()
                    .key(format!("notes/{doc_id}/board-mode"))
                    .items_center()
                    .gap(2.0)
                    .padding(2.0)
                    .radius(radius::SM)
                    .fill(t.muted.alpha(0.5))
                    .child(
                        row()
                            .key(format!("notes/{doc_id}/board-mode-read"))
                            .h(20.0)
                            .px(6.0)
                            .gap(4.0)
                            .items_center()
                            .radius(radius::SM)
                            .cursor(Cursor::Pointer)
                            .fill(if !editing_board {
                                t.card
                            } else {
                                Color::TRANSPARENT
                            })
                            .role("button")
                            .focusable(true)
                            .press_on_return()
                            .on_press(move |st: &mut State, _tx: &mut Tx| {
                                st.viewers.notes.ui_mut(&id_read).editing_board = false;
                            })
                            .child(icons::book_open(11.0, t.fg_secondary))
                            .child(
                                text("Read")
                                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                                    .color(if !editing_board {
                                        t.foreground
                                    } else {
                                        t.fg_secondary
                                    }),
                            ),
                    )
                    .child(
                        row()
                            .key(format!("notes/{doc_id}/board-mode-edit"))
                            .h(20.0)
                            .px(6.0)
                            .gap(4.0)
                            .items_center()
                            .radius(radius::SM)
                            .cursor(Cursor::Pointer)
                            .fill(if editing_board {
                                t.card
                            } else {
                                Color::TRANSPARENT
                            })
                            .role("button")
                            .focusable(true)
                            .press_on_return()
                            .on_press(move |st: &mut State, _tx: &mut Tx| {
                                st.viewers.notes.ui_mut(&id_edit).editing_board = true;
                            })
                            .child(icons::pencil(11.0, t.fg_secondary))
                            .child(
                                text("Edit")
                                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                                    .color(if editing_board {
                                        t.foreground
                                    } else {
                                        t.fg_secondary
                                    }),
                            ),
                    ),
            );
    }

    if !embedded {
        if let Some(proj) = project {
            let color_key = s
                .pickers
                .projects
                .iter()
                .find(|p| p.name == proj)
                .and_then(|p| p.color.as_deref());
            let dot = project_color(t, color_key);
            let id_proj = doc_id.to_owned();
            left_cluster = left_cluster.child(tooltip_with(
                row()
                    .key(format!("notes/{doc_id}/project-chip"))
                    .items_center()
                    .gap(4.0)
                    .h(22.0)
                    .px(7.0)
                    .radius(radius::FULL)
                    .fill(t.muted.alpha(0.55))
                    .hover_fill(t.accent.alpha(0.65))
                    .cursor(Cursor::Pointer)
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        move_note::open_move_dialog(st, &id_proj);
                    })
                    .child(el().w(6.0).h(6.0).radius(radius::FULL).fill(dot))
                    .child(
                        text(proj)
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_secondary),
                    ),
                "Move to another project",
                TooltipOptions::default().side(Side::Bottom),
            ));
        }

        left_cluster = left_cluster
            .child(render_sync_badge(s, cx, doc_id, updated_ms, now))
            .child(server_chip::view(s, cx, doc_id));
    }

    // Right cluster: Stats pill + Outline + Wide + Export + Snapshots + Chat + Mesh Move + Overflow
    let mut right_cluster = row()
        .key(format!("notes/{doc_id}/hdr-right"))
        .items_center()
        .gap(4.0)
        .shrink_by(0.0);

    // Compact stats badge (full page only)
    if !embedded {
        let stats_tip = format!(
            "{} words · {} chars ({} without spaces) · {} paragraphs · {}",
            fmt_count(doc_stats.words),
            fmt_count(doc_stats.chars),
            fmt_count(doc_stats.chars_no_spaces),
            fmt_count(doc_stats.paragraphs),
            format_reading_time(doc_stats),
        );
        right_cluster = right_cluster.child(tooltip_with(
            row()
                .key(format!("notes/{doc_id}/stats-pill"))
                .items_center()
                .h(22.0)
                .px(7.0)
                .radius(radius::SM)
                .fill(t.muted.alpha(0.35))
                .child(
                    text(format_badge_summary(doc_stats))
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
            stats_tip,
            TooltipOptions::default().side(Side::Bottom),
        ));
    }

    // Outline & Wide/Narrow toggles (full page only)
    if !embedded && !show_board_reader {
        let id_out = doc_id.to_owned();
        let out_btn = button_with(
            cx,
            ButtonContent::Icon(icons::table_of_contents(
                14.0,
                if outline_open {
                    t.fg_accent
                } else {
                    t.fg_secondary
                },
            )),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("notes/{doc_id}/outline-toggle"))
                .a11y_label("Toggle outline"),
        )
        .fill(if outline_open {
            t.accent.alpha(0.55)
        } else {
            Color::TRANSPARENT
        })
        .press_on_return()
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            let u = st.viewers.notes.ui_mut(&id_out);
            u.outline_open = !u.outline_open;
        });

        right_cluster = right_cluster.child(tooltip_with(
            out_btn,
            "Outline",
            TooltipOptions::default()
                .side(Side::Bottom)
                .keys([note_outline::outline_shortcut_label()]),
        ));

        // Wide/Narrow layout toggle
        right_cluster = right_cluster.child(wide_layout::view_action(s, cx, doc_id));
    }

    // Export menu
    right_cluster = right_cluster.child(export_menu::view(s, cx, doc_id));

    // Snapshots history drawer trigger
    let id_hist = doc_id.to_owned();
    right_cluster = right_cluster.child(tooltip_with(
        button_with(
            cx,
            ButtonContent::Icon(icons::history(14.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("notes/{doc_id}/history-btn"))
                .a11y_label("Version history"),
        )
        .press_on_return()
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            crate::viewers::notes::open_history(st, &id_hist);
        }),
        "Version history",
        TooltipOptions::default().side(Side::Bottom),
    ));

    // Linked Chat toggle (omitted when embedded in a meeting that already renders its own chat)
    if !embedded {
        let id_chat = doc_id.to_owned();
        right_cluster = right_cluster.child(tooltip_with(
            button_with(
                cx,
                ButtonContent::Icon(icons::message_square(
                    14.0,
                    if chat_open {
                        t.fg_accent
                    } else {
                        t.fg_secondary
                    },
                )),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("notes/{doc_id}/chat-toggle"))
                    .a11y_label("Linked chat"),
            )
            .fill(if chat_open {
                t.accent.alpha(0.55)
            } else {
                Color::TRANSPARENT
            })
            .press_on_return()
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                let next = {
                    let u = st.viewers.notes.ui_mut(&id_chat);
                    u.chat_open = !u.chat_open;
                    (u.chat_open, u.linked_session_id.clone())
                };
                if next.0
                    && let Some(sid) = next.1
                {
                    crate::session::ensure_loaded(st, &sid);
                }
            }),
            "Linked chat",
            TooltipOptions::default().side(Side::Bottom),
        ));
    }

    // Optional Mesh MoveNote dropdown
    if let Some(mesh_btn) = move_note::view_mesh_move_button(s, cx, doc_id) {
        right_cluster = right_cluster.child(mesh_btn);
    }

    // Overflow actions menu (`...`)
    let more_key = format!("notes/{doc_id}/more-menu");
    let more_open = s.ui.is_open(&more_key);
    let more_trigger = button_with(
        cx,
        ButtonContent::Icon(icons::more_horizontal(14.0, t.fg_secondary)),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("notes/{doc_id}/more-btn"))
            .a11y_label("More actions"),
    )
    .press_on_return();

    let id_ren = doc_id.to_owned();
    let id_mv = doc_id.to_owned();
    let id_attach = doc_id.to_owned();
    let id_copy = doc_id.to_owned();
    let id_undo = doc_id.to_owned();
    let id_pop = doc_id.to_owned();
    let title_pop = display_title.clone();
    let host_pop = host.clone();
    let id_del = doc_id.to_owned();

    let mut more_entries = vec![
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &more_key,
            format!("{more_key}/rename"),
            "Rename",
            DropdownMenuItemProps::default().icon(icons::pencil(13.0, t.fg_secondary)),
            move |st: &mut State, tx: &mut Tx| {
                start_title_edit(st, &id_ren, tx);
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &more_key,
            format!("{more_key}/move-project"),
            "Move to project…",
            DropdownMenuItemProps::default().icon(icons::folder_input(13.0, t.fg_secondary)),
            move |st: &mut State, _tx: &mut Tx| {
                move_note::open_move_dialog(st, &id_mv);
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &more_key,
            format!("{more_key}/attach-chat"),
            "Attach to chat…",
            DropdownMenuItemProps::default()
                .icon(icons::message_square_plus(13.0, t.fg_secondary)),
            move |st: &mut State, _tx: &mut Tx| {
                chat_picker::open_chat_picker(st, &id_attach);
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &more_key,
            format!("{more_key}/copy-link"),
            "Copy link",
            DropdownMenuItemProps::default().icon(icons::link_2(13.0, t.fg_secondary)),
            move |st: &mut State, tx: &mut Tx| {
                tx.copy(format!("theuth://notes/{id_copy}"));
                crate::status::store::push_notice(
                    st,
                    NoticeItem {
                        id: String::new(),
                        kind: NoticeKind::Done,
                        text: "Copied note link".to_owned(),
                        detail: None,
                        created_ms: 0,
                        expires_ms: None,
                        action_label: None,
                        cancel_label: None,
                    },
                );
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &more_key,
            format!("{more_key}/undo-agent"),
            "Undo last agent edit",
            DropdownMenuItemProps::default().icon(icons::rotate_ccw(13.0, t.fg_secondary)),
            move |st: &mut State, _tx: &mut Tx| {
                crate::viewers::notes::undo_agent_edit(st, &id_undo);
            },
        )),
    ];

    if can_popout() && !is_popout_window(cx) {
        more_entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &more_key,
            format!("{more_key}/popout"),
            "Pop out window",
            DropdownMenuItemProps::default().icon(icons::app_window(13.0, t.fg_secondary)),
            move |st: &mut State, tx: &mut Tx| {
                let host_sid = host_pop
                    .host_session()
                    .map(str::to_owned)
                    .or_else(|| match &st.route {
                        crate::app::Route::Session(sid) => Some(sid.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "main".to_owned());
                let tile_id = open_note_tile(st, &host_sid, &id_pop, Some(&title_pop), None, tx);
                let _ = open_popout(st, PopoutTarget::Tile(tile_id), tx);
            },
        )));
    }

    if meeting_id.is_none() {
        more_entries.push(DropdownEntry::Separator);
        more_entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &more_key,
            format!("{more_key}/delete"),
            "Delete note",
            DropdownMenuItemProps::default()
                .destructive()
                .icon(icons::trash_2(13.0, t.destructive)),
            move |st: &mut State, _tx: &mut Tx| {
                st.viewers.notes.ui_mut(&id_del).delete_confirm = true;
            },
        )));
    }

    right_cluster = right_cluster.child(dropdown_menu_with(
        cx,
        &more_key,
        more_open,
        more_trigger,
        more_entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(196.0)
            .a11y_label("More note actions"),
    ));

    let sticky_header = row()
        .key(format!("notes/{doc_id}/header"))
        .w_full()
        .h(44.0)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .justify_between()
        .fill(t.bg_layer_1.alpha(0.92))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(left_cluster)
        .child(right_cluster);

    // Document body: Board reader OR width-constrained live block editor (`editor::view_editor`).
    // Using `editor::view_editor` avoids duplicating `document_page`'s own `origin_back_band` + header bar.
    let body_el = if show_board_reader {
        col()
            .key(format!("notes/{doc_id}/board-body"))
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .child(crate::viewers::board::view_reader(s, cx, doc_id))
    } else {
        let paper_w = wide_layout::paper_max_width(wide);
        let conn = s
            .doc_sync
            .channels
            .get(doc_id)
            .map(|c| c.conn.clone())
            .unwrap_or(DocConnectionState::Idle);
        let has_local_blocks = s
            .viewers
            .editor
            .docs
            .get(doc_id)
            .is_some_and(|d| !d.blocks.is_empty());

        let inner_body = match &conn {
            DocConnectionState::Opening if !has_local_blocks => col()
                .key(format!("notes/{doc_id}/loading-skeleton"))
                .w_full()
                .gap(12.0)
                .py(12.0)
                .child(el().w(240.0).h(22.0).radius(radius::SM).fill(t.muted.alpha(0.55)))
                .child(el().w_full().h(14.0).radius(radius::SM).fill(t.muted.alpha(0.4)))
                .child(el().w(420.0).h(14.0).radius(radius::SM).fill(t.muted.alpha(0.35)))
                .child(el().w(340.0).h(14.0).radius(radius::SM).fill(t.muted.alpha(0.3))),
            DocConnectionState::Error(err) if !has_local_blocks => {
                let id_retry = doc_id.to_owned();
                col()
                    .key(format!("notes/{doc_id}/load-error"))
                    .w_full()
                    .py(48.0)
                    .gap(10.0)
                    .items_center()
                    .child(icons::alert_circle(24.0, t.destructive))
                    .child(
                        text("Could not open note")
                            .font(text_sm(weight::SEMIBOLD))
                            .color(t.foreground),
                    )
                    .child(
                        text(err.clone())
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    )
                    .child(
                        button_with(
                            cx,
                            ButtonContent::Text("Retry".to_owned()),
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                                .key(format!("notes/{doc_id}/load-retry")),
                        )
                        .press_on_return()
                        .on_press(move |st: &mut State, tx: &mut Tx| {
                            crate::doc_sync::ensure_open(st, &id_retry, tx);
                        }),
                    )
            }
            _ => crate::viewers::editor::view_editor(s, cx, doc_id, true),
        };

        let scroll_host = col()
            .key(format!("notes/{doc_id}/editor-host"))
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .items_center()
            .px(24.0)
            .py(24.0)
            .child(
                col()
                    .key(format!("notes/{doc_id}/paper"))
                    .w_full()
                    .max_w(paper_w)
                    .min_w(0.0)
                    .child(inner_body),
            );
        let mut viewport = col()
            .key(format!("notes/{doc_id}/editor-viewport"))
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .child(scroll_host);
        if let Some(find_el) = crate::viewers::editor::find_bar::view(s, cx, doc_id) {
            viewport = viewport.child(find_el);
        }
        viewport
    };

    // Footer stats bar (words / chars / reading time / edited / layout width toggle)
    let id_footer_wide = doc_id.to_owned();
    let footer_bar = row()
        .key(format!("notes/{doc_id}/footer"))
        .w_full()
        .min_w(0.0)
        .h(28.0)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .justify_between()
        .fill(t.bg_layer_1.alpha(0.65))
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(
            row()
                .items_center()
                .gap(8.0)
                .min_w(0.0)
                .grow(1.0)
                .child(
                    text(format!(
                        "{} words · {} chars · {}",
                        fmt_count(doc_stats.words),
                        fmt_count(doc_stats.chars),
                        format_reading_time(doc_stats)
                    ))
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .min_w(0.0)
                    .truncate(),
                ),
        )
        .child(
            row()
                .items_center()
                .gap(8.0)
                .shrink_by(0.0)
                .child(if updated_ms > 0 {
                    text(format_relative_edited(updated_ms, now))
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                } else {
                    el()
                })
                .child(if show_board_reader {
                    el()
                } else {
                    row()
                        .key(format!("notes/{doc_id}/footer-width"))
                        .px(6.0)
                        .py(2.0)
                        .radius(radius::SM)
                        .cursor(Cursor::Pointer)
                        .hover_fill(t.accent.alpha(0.45))
                        .role("button")
                        .focusable(true)
                        .press_on_return()
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            let next = {
                                let u = st.viewers.notes.ui_mut(&id_footer_wide);
                                u.wide_layout = !u.wide_layout;
                                u.wide_layout
                            };
                            st.viewers.notes.default_wide_layout = next;
                        })
                        .child(
                            text(if wide {
                                "Wide · 1040px"
                            } else {
                                "Standard · 680px"
                            })
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                        )
                }),
        );

    let center_col = col()
        .key(format!("notes/{doc_id}/center"))
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .child(body_el)
        .child(footer_bar);

    let mut workspace = row()
        .key(format!("notes/{doc_id}/workspace"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(center_col);

    if outline_open {
        workspace = workspace.child(note_outline::view(s, cx, doc_id));
    }
    if chat_open {
        workspace = workspace.child(note_chat::view(s, cx, doc_id));
    }

    let mut root = col()
        .key(format!("notes/{doc_id}/page"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.background);

    if !embedded {
        if let Some(band) = origin_back_band(s, cx, host) {
            root = root.child(band);
        }
    }
    root = root.child(sticky_header);
    if let Some(banner) = server_chip::view_banner(s, cx, doc_id) {
        root = root.child(banner);
    }
    root = root.child(workspace);

    // Mount overlays
    root = root.child(chat_picker::view(s, cx, doc_id));
    if let Some(move_dlg) = move_note::view(s, cx, doc_id) {
        root = root.child(move_dlg);
    }
    if let Some(snaps_dlg) = render_snapshots_dialog(s, cx, doc_id, now) {
        root = root.child(snaps_dlg);
    }
    if let Some(del_dlg) = render_delete_dialog(s, cx, doc_id, notebook_id, host) {
        root = root.child(del_dlg);
    }

    root
}
