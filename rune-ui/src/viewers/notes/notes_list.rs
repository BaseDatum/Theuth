//! Notes & Boards index list (`routes/notes.tsx` + `components/notes/NotesList.tsx`).
//!
//! Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El`.
//! Supports:
//! - Search filter (title + project)
//! - Kind filter (`All` / `Notes` / `Boards`)
//! - Grouping toggle (`Project` vs `Recency`: `Today` / `Yesterday` / `Previous 7 days` / `Older`)
//! - `Pinned` section + collapsible project/recency sections + per-project `+` quick create
//! - `+ New note` & `+ New board`
//! - Row hover actions via `.hover_group()` + `.group_opacity(0.0, 1.0)` (split, popout, move, delete)
//! - Overflow `...` menu (Pin/Unpin, Rename inline, Move to project…, Copy link, Split, Popout, Delete)
//! - Loading skeletons, error + Retry, empty state, and filtered-empty state.

use rune::{Align, Color, Cursor, Cx, El, Key, ScrollSpec, Side, TextEdit, Tx, col, el, row, text};

use crate::app::State;
use crate::composer_meta::money::{ago, now_ms};
use crate::icons;
use crate::library::origin::origin_back_band;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::panes::lib_popout::{can_popout, is_popout_window, open_popout};
use crate::panes::tiles::open::open_note_tile;
use crate::panes::{DropEdge, PopoutTarget};
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{project_color, radius, text_lg, text_px, text_sm, text_xs, tok, weight};
use crate::ui::{
    BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogFooterProps,
    DialogProps, DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, InputProps,
    TooltipOptions, badge, button_with, dialog_description, dialog_footer, dialog_header,
    dialog_title, dialog_with, dropdown_menu_item, dropdown_menu_with, input_with, tooltip_with,
};
use crate::viewers::notes::create::create_doc_in_host;
use crate::viewers::notes::groups::{
    NotesGroupBy, NotesKindFilter, group_notes, new_note_label, new_note_project,
};
use crate::viewers::notes::move_note;
use crate::wire::types::{DocKind, DocSummary};

fn doc_is_note_or_board(d: &DocSummary) -> bool {
    matches!(d.kind, DocKind::Note | DocKind::Board)
}

fn find_project_color<'a>(s: &'a State, project_name: &str) -> Option<&'a str> {
    s.pickers
        .projects
        .iter()
        .find(|p| p.name == project_name)
        .and_then(|p| p.color.as_deref())
}

fn open_doc_in_split(s: &mut State, doc: &DocSummary, host: &ViewHost, tx: &mut Tx) {
    let host_sid = host
        .host_session()
        .map(str::to_owned)
        .or_else(|| match &s.route {
            crate::app::Route::Session(sid) => Some(sid.clone()),
            _ => None,
        })
        .or_else(|| {
            s.sidebar
                .store
                .sessions
                .first()
                .map(|sess| sess.id.clone())
        })
        .unwrap_or_else(|| "main".to_owned());

    let title = if doc.title.trim().is_empty() {
        "Untitled"
    } else {
        doc.title.as_str()
    };
    let _ = open_note_tile(s, &host_sid, &doc.id, Some(title), Some(DropEdge::Right), tx);
}

fn popout_doc(s: &mut State, doc: &DocSummary, host: &ViewHost, tx: &mut Tx) {
    let host_sid = host
        .host_session()
        .map(str::to_owned)
        .or_else(|| match &s.route {
            crate::app::Route::Session(sid) => Some(sid.clone()),
            _ => None,
        })
        .unwrap_or_else(|| "main".to_owned());
    let title = if doc.title.trim().is_empty() {
        "Untitled"
    } else {
        doc.title.as_str()
    };
    let tile_id = open_note_tile(s, &host_sid, &doc.id, Some(title), None, tx);
    let _ = open_popout(s, PopoutTarget::Tile(tile_id), tx);
}

fn start_inline_rename(s: &mut State, doc_id: &str, current_title: &str, tx: &mut Tx) {
    s.viewers.notes.list_renaming_id = Some(doc_id.to_owned());
    s.viewers.notes.list_rename_edit = TextEdit::new(current_title);
    tx.focus_when_shown(format!("notes/list/rename/{doc_id}"), true);
}

fn commit_inline_rename(s: &mut State, tx: &mut Tx) {
    let Some(doc_id) = s.viewers.notes.list_renaming_id.take() else {
        return;
    };
    let next = s.viewers.notes.list_rename_edit.text.trim().to_owned();
    s.viewers.notes.list_rename_edit = TextEdit::default();
    if !next.is_empty() {
        crate::viewers::notes::rename_doc(s, &doc_id, next, tx);
    }
}

fn render_note_row(
    s: &State,
    cx: &mut Cx<State>,
    doc: &DocSummary,
    show_project_pill: bool,
    host: &ViewHost,
    now: u64,
    section_key: &str,
) -> El {
    let t = tok(cx);
    let is_board = matches!(doc.kind, DocKind::Board);
    let is_pinned = s.viewers.notes.pinned_ids.contains(&doc.id);
    let is_renaming = s.viewers.notes.list_renaming_id.as_deref() == Some(doc.id.as_str());
    let title_display = if doc.title.trim().is_empty() {
        "Untitled"
    } else {
        doc.title.as_str()
    };
    let updated_label = if doc.updated_ms > 0 {
        ago(doc.updated_ms as u64, now)
    } else {
        String::new()
    };

    let row_icon = if is_board {
        icons::layout_panel_top(15.0, t.fg_accent)
    } else {
        icons::sticky_note(15.0, t.fg_secondary)
    };

    let doc_id = doc.id.clone();
    let doc_title_owned = title_display.to_owned();
    let host_nav = host.clone();
    let doc_for_split = doc.clone();
    let host_split = host.clone();
    let doc_for_pop = doc.clone();
    let host_pop = host.clone();

    let center_el = if is_renaming {
        let id_esc = doc.id.clone();
        input_with(
            cx,
            format!("notes/list/rename/{}", doc.id),
            &s.viewers.notes.list_rename_edit,
            InputProps::default()
                .autofocus(true)
                .a11y_label("Rename note"),
        )
        .h(26.0)
        .grow(1.0)
        .min_w(0.0)
        .on_edit(|st: &mut State| &mut st.viewers.notes.list_rename_edit)
        .on_input_key(move |st: &mut State, k, tx: &mut Tx| match k.key {
            Key::Enter => {
                commit_inline_rename(st, tx);
                true
            }
            Key::Escape => {
                if st.viewers.notes.list_renaming_id.as_deref() == Some(id_esc.as_str()) {
                    st.viewers.notes.list_renaming_id = None;
                    st.viewers.notes.list_rename_edit = TextEdit::default();
                }
                true
            }
            _ => false,
        })
    } else {
        let mut title_row = row()
            .items_center()
            .gap(6.0)
            .grow(1.0)
            .min_w(0.0)
            .child(
                text(title_display)
                    .font(text_sm(weight::MEDIUM))
                    .color(t.foreground)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
        if is_board {
            title_row = title_row.child(badge(cx, "Board", BadgeVariant::Secondary));
        }
        if is_pinned && section_key != "pinned" {
            title_row = title_row.child(icons::pin(11.0, t.fg_tertiary));
        }
        if show_project_pill
            && let Some(ref proj) = doc.project
            && !proj.trim().is_empty()
        {
            let dot = project_color(t, find_project_color(s, proj));
            title_row = title_row.child(
                row()
                    .items_center()
                    .gap(4.0)
                    .px(6.0)
                    .py(1.0)
                    .radius(radius::FULL)
                    .fill(t.muted.alpha(0.55))
                    .child(el().w(6.0).h(6.0).radius(radius::FULL).fill(dot))
                    .child(
                        text(proj.clone())
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_secondary),
                    ),
            );
        }
        title_row
    };

    // Quick hover action buttons (revealed purely via .hover_group() + .group_opacity)
    let mut hover_actions = row()
        .key(format!("notes/row/{section_key}/{}/actions", doc.id))
        .items_center()
        .gap(2.0)
        .group_opacity(0.0, 1.0);

    // Split pane action
    hover_actions = hover_actions.child(tooltip_with(
        button_with(
            cx,
            ButtonContent::Icon(icons::columns_2(13.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("notes/row/{section_key}/{}/split", doc.id))
                .a11y_label("Open in split pane"),
        )
        .press_on_return()
        .on_press(move |st: &mut State, tx: &mut Tx| {
            open_doc_in_split(st, &doc_for_split, &host_split, tx);
        }),
        "Open in split pane",
        TooltipOptions::default().side(Side::Top),
    ));

    // Popout window action
    if can_popout() && !is_popout_window(cx) {
        hover_actions = hover_actions.child(tooltip_with(
            button_with(
                cx,
                ButtonContent::Icon(icons::app_window(13.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("notes/row/{section_key}/{}/popout", doc.id))
                    .a11y_label("Pop out in new window"),
            )
            .press_on_return()
            .on_press(move |st: &mut State, tx: &mut Tx| {
                popout_doc(st, &doc_for_pop, &host_pop, tx);
            }),
            "Pop out window",
            TooltipOptions::default().side(Side::Top),
        ));
    }

    // Move to project action
    let id_move = doc.id.clone();
    hover_actions = hover_actions.child(tooltip_with(
        button_with(
            cx,
            ButtonContent::Icon(icons::folder_input(13.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("notes/row/{section_key}/{}/move", doc.id))
                .a11y_label("Move to project"),
        )
        .press_on_return()
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            st.viewers.notes.list_move_doc_id = Some(id_move.clone());
            move_note::open_move_dialog(st, &id_move);
        }),
        "Move to project",
        TooltipOptions::default().side(Side::Top),
    ));

    // Delete action
    let id_del = doc.id.clone();
    hover_actions = hover_actions.child(tooltip_with(
        button_with(
            cx,
            ButtonContent::Icon(icons::trash_2(13.0, t.destructive)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("notes/row/{section_key}/{}/delete", doc.id))
                .a11y_label("Delete note"),
        )
        .press_on_return()
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            st.viewers.notes.list_delete_doc_id = Some(id_del.clone());
        }),
        "Delete",
        TooltipOptions::default().side(Side::Top),
    ));

    // Overflow `...` menu
    let menu_key = format!("notes/row/{section_key}/{}/menu", doc.id);
    let menu_open = s.ui.is_open(&menu_key);
    let menu_trigger = button_with(
        cx,
        ButtonContent::Icon(icons::more_horizontal(14.0, t.fg_secondary)),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("notes/row/{section_key}/{}/menu-btn", doc.id))
            .a11y_label("Note actions"),
    )
    .press_on_return();

    let id_pin = doc.id.clone();
    let id_ren = doc.id.clone();
    let title_ren = doc_title_owned.clone();
    let id_mv2 = doc.id.clone();
    let id_link = doc.id.clone();
    let doc_split2 = doc.clone();
    let host_split2 = host.clone();
    let doc_pop2 = doc.clone();
    let host_pop2 = host.clone();
    let id_del2 = doc.id.clone();

    let mut entries = vec![
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/pin"),
            if is_pinned { "Unpin" } else { "Pin to top" },
            DropdownMenuItemProps::default().icon(if is_pinned {
                icons::pin_off(13.0, t.fg_secondary)
            } else {
                icons::pin(13.0, t.fg_secondary)
            }),
            move |st: &mut State, _tx: &mut Tx| {
                if !st.viewers.notes.pinned_ids.remove(&id_pin) {
                    st.viewers.notes.pinned_ids.insert(id_pin.clone());
                }
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/rename"),
            "Rename",
            DropdownMenuItemProps::default().icon(icons::pencil(13.0, t.fg_secondary)),
            move |st: &mut State, tx: &mut Tx| {
                start_inline_rename(st, &id_ren, &title_ren, tx);
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/move"),
            "Move to project…",
            DropdownMenuItemProps::default().icon(icons::folder_input(13.0, t.fg_secondary)),
            move |st: &mut State, _tx: &mut Tx| {
                st.viewers.notes.list_move_doc_id = Some(id_mv2.clone());
                move_note::open_move_dialog(st, &id_mv2);
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/copy-link"),
            "Copy link",
            DropdownMenuItemProps::default().icon(icons::link_2(13.0, t.fg_secondary)),
            move |st: &mut State, tx: &mut Tx| {
                tx.copy(format!("theuth://notes/{id_link}"));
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
        DropdownEntry::Separator,
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/split"),
            "Open in split pane",
            DropdownMenuItemProps::default().icon(icons::columns_2(13.0, t.fg_secondary)),
            move |st: &mut State, tx: &mut Tx| {
                open_doc_in_split(st, &doc_split2, &host_split2, tx);
            },
        )),
    ];

    if can_popout() && !is_popout_window(cx) {
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/popout"),
            "Pop out window",
            DropdownMenuItemProps::default().icon(icons::app_window(13.0, t.fg_secondary)),
            move |st: &mut State, tx: &mut Tx| {
                popout_doc(st, &doc_pop2, &host_pop2, tx);
            },
        )));
    }

    entries.push(DropdownEntry::Separator);
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        format!("{menu_key}/delete"),
        "Delete",
        DropdownMenuItemProps::default()
            .destructive()
            .icon(icons::trash_2(13.0, t.destructive)),
        move |st: &mut State, _tx: &mut Tx| {
            st.viewers.notes.list_delete_doc_id = Some(id_del2.clone());
        },
    )));

    let overflow_menu = dropdown_menu_with(
        cx,
        &menu_key,
        menu_open,
        menu_trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(184.0)
            .a11y_label("Note actions"),
    );

    let mut row_el = row()
        .key(format!("notes/row/{section_key}/{}", doc.id))
        .hover_group()
        .w_full()
        .h(40.0)
        .px(12.0)
        .gap(10.0)
        .items_center()
        .radius(radius::MD)
        .cursor(if is_renaming {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .hover_fill(t.accent.alpha(0.45))
        .child(row_icon)
        .child(center_el)
        .child(hover_actions)
        .child(
            text(updated_label)
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(overflow_menu);

    if !is_renaming {
        row_el = row_el
            .role("button")
            .focusable(true)
            .press_on_return()
            .on_press(move |st: &mut State, tx: &mut Tx| {
                crate::viewers::notes::ensure_loaded(st, &doc_id, tx);
                navigate_in_host(st, &host_nav, &format!("/notes/{doc_id}"), tx);
            });
    }

    row_el
}

fn render_loading_skeleton(cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let mut list = col().key("notes/list/skeleton").w_full().gap(6.0).py(8.0);
    for i in 0..6 {
        let title_w = match i % 3 {
            0 => 220.0,
            1 => 165.0,
            _ => 260.0,
        };
        list = list.child(
            row()
                .key(format!("notes/list/skel/{i}"))
                .w_full()
                .h(40.0)
                .px(12.0)
                .gap(10.0)
                .items_center()
                .radius(radius::MD)
                .fill(t.muted.alpha(0.28))
                .child(el().w(16.0).h(16.0).radius(radius::SM).fill(t.muted.alpha(0.6)))
                .child(el().w(title_w).h(12.0).radius(radius::SM).fill(t.muted.alpha(0.6)))
                .child(el().grow(1.0))
                .child(el().w(48.0).h(10.0).radius(radius::SM).fill(t.muted.alpha(0.45))),
        );
    }
    list
}

fn render_delete_confirm_dialog(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let doc_id = s.viewers.notes.list_delete_doc_id.as_deref()?;
    let title = s
        .viewers
        .notes
        .docs
        .iter()
        .find(|d| d.id == doc_id)
        .map(|d| d.title.as_str())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or("Untitled");

    let id_del = doc_id.to_owned();
    let content = col()
        .w_full()
        .gap(14.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some("notes/list/del-title"), "Delete note?"),
            dialog_description(
                cx,
                Some("notes/list/del-desc"),
                format!("Move \"{title}\" to trash? You can still recover snapshots from disk if needed."),
            ),
        ]))
        .child(dialog_footer(
            cx,
            vec![
                button_with(
                    cx,
                    ButtonContent::Text("Cancel".to_owned()),
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                        .key("notes/list/del-cancel"),
                )
                .press_on_return()
                .on_press(|st: &mut State, _tx: &mut Tx| {
                    st.viewers.notes.list_delete_doc_id = None;
                }),
                button_with(
                    cx,
                    ButtonContent::Text("Delete".to_owned()),
                    ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                        .key("notes/list/del-confirm"),
                )
                .press_on_return()
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    st.viewers.notes.list_delete_doc_id = None;
                    crate::viewers::notes::delete_doc(st, &id_del, None, tx);
                }),
            ],
            DialogFooterProps::default(),
        ));

    Some(dialog_with(
        cx,
        format!("notes/list/del-dialog/{doc_id}"),
        true,
        content,
        DialogProps::default()
            .max_width(400.0)
            .a11y_label("Confirm delete note")
            .on_close(|st: &mut State, _tx: &mut Tx| {
                st.viewers.notes.list_delete_doc_id = None;
            }),
    ))
}

/// Frozen seam (`CONTRACT.md`): Notes & Boards index list page (`/notes` and `/boards`).
pub fn view(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let t = tok(cx);
    let now = now_ms();
    let notes = &s.viewers.notes;

    let query = notes.list_search_edit.text.trim().to_lowercase();
    let kind_filter = notes.list_kind_filter;
    let group_by = notes.list_group_by;
    let default_proj = new_note_project(s);

    let all_docs: Vec<&DocSummary> = notes
        .docs
        .iter()
        .filter(|d| doc_is_note_or_board(d))
        .collect();

    let filtered: Vec<&DocSummary> = all_docs
        .iter()
        .copied()
        .filter(|d| match kind_filter {
            NotesKindFilter::All => true,
            NotesKindFilter::Notes => matches!(d.kind, DocKind::Note),
            NotesKindFilter::Boards => matches!(d.kind, DocKind::Board),
        })
        .filter(|d| {
            if query.is_empty() {
                return true;
            }
            d.title.to_lowercase().contains(&query)
                || d.project
                    .as_deref()
                    .is_some_and(|p| p.to_lowercase().contains(&query))
        })
        .collect();

    let heading_text = match kind_filter {
        NotesKindFilter::Boards => "Boards",
        _ => "Notes",
    };

    let host_new_note = host.clone();
    let proj_new_note = default_proj.clone();
    let new_note_btn_label = new_note_label("note", default_proj.as_deref());

    let host_new_board = host.clone();
    let proj_new_board = default_proj.clone();

    let header = row()
        .key("notes/list/header")
        .w_full()
        .items_center()
        .justify_between()
        .gap(12.0)
        .pb(12.0)
        .child(
            row()
                .items_center()
                .gap(8.0)
                .child(
                    text(heading_text)
                        .font(text_lg(weight::SEMIBOLD))
                        .color(t.foreground),
                )
                .child(badge(
                    cx,
                    filtered.len().to_string(),
                    BadgeVariant::Secondary,
                )),
        )
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(
                    button_with(
                        cx,
                        ButtonContent::IconText {
                            icon: icons::layout_panel_top(14.0, t.foreground),
                            text: "New board".to_owned(),
                        },
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                            .key("notes/list/new-board")
                            .disabled(notes.creating),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, tx: &mut Tx| {
                        create_doc_in_host(
                            st,
                            "board",
                            None,
                            proj_new_board.clone(),
                            &host_new_board,
                            tx,
                        );
                    }),
                )
                .child(tooltip_with(
                    button_with(
                        cx,
                        ButtonContent::IconText {
                            icon: icons::plus(14.0, t.primary_foreground),
                            text: "New note".to_owned(),
                        },
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                            .key("notes/list/new-note")
                            .disabled(notes.creating),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, tx: &mut Tx| {
                        create_doc_in_host(
                            st,
                            "note",
                            None,
                            proj_new_note.clone(),
                            &host_new_note,
                            tx,
                        );
                    }),
                    new_note_btn_label,
                    TooltipOptions::default().side(Side::Bottom),
                )),
        );

    // Search + Kind filter + Grouping controls row
    let search_box = row()
        .key("notes/list/search-wrap")
        .items_center()
        .gap(6.0)
        .h(32.0)
        .px(10.0)
        .grow(1.0)
        .min_w(160.0)
        .max_w(340.0)
        .radius(radius::MD)
        .border(1.0, t.border_default)
        .fill(t.card.alpha(0.65))
        .child(icons::search(13.0, t.fg_tertiary))
        .child(
            input_with(
                cx,
                "notes/list/search-input",
                &notes.list_search_edit,
                InputProps::default()
                    .placeholder("Filter notes and boards…")
                    .a11y_label("Filter notes"),
            )
            .h(28.0)
            .border(0.0, Color::TRANSPARENT)
            .fill(Color::TRANSPARENT)
            .px(0.0)
            .grow(1.0)
            .min_w(0.0)
            .on_edit(|st: &mut State| &mut st.viewers.notes.list_search_edit)
            .on_input_change(|st: &mut State, _tx: &mut Tx| {
                st.viewers.notes.list_query = st.viewers.notes.list_search_edit.text.clone();
            }),
        )
        .child(if !notes.list_search_edit.text.is_empty() {
            button_with(
                cx,
                ButtonContent::Icon(icons::x(12.0, t.fg_tertiary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key("notes/list/search-clear")
                    .a11y_label("Clear filter"),
            )
            .press_on_return()
            .on_press(|st: &mut State, _tx: &mut Tx| {
                st.viewers.notes.list_search_edit.replace_text("");
                st.viewers.notes.list_query.clear();
            })
        } else {
            el()
        });

    let kind_pills = row()
        .key("notes/list/kind-filter")
        .items_center()
        .gap(2.0)
        .padding(2.0)
        .radius(radius::MD)
        .fill(t.muted.alpha(0.45))
        .children([
            (NotesKindFilter::All, "All", "all"),
            (NotesKindFilter::Notes, "Notes", "notes"),
            (NotesKindFilter::Boards, "Boards", "boards"),
        ]
        .into_iter()
        .map(|(kf, label, slug)| {
            let active = kind_filter == kf;
            row()
                .key(format!("notes/list/kind/{slug}"))
                .h(26.0)
                .px(9.0)
                .items_center()
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .fill(if active { t.card } else { Color::TRANSPARENT })
                .hover_fill(if active { t.card } else { t.accent.alpha(0.45) })
                .role("button")
                .focusable(true)
                .press_on_return()
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    st.viewers.notes.list_kind_filter = kf;
                })
                .child(
                    text(label)
                        .font(text_xs(if active {
                            weight::MEDIUM
                        } else {
                            weight::NORMAL
                        }))
                        .color(if active {
                            t.foreground
                        } else {
                            t.fg_secondary
                        }),
                )
        }));

    let group_pills = row()
        .key("notes/list/group-by")
        .items_center()
        .gap(2.0)
        .padding(2.0)
        .radius(radius::MD)
        .fill(t.muted.alpha(0.45))
        .children([
            (NotesGroupBy::Project, "By project", "project"),
            (NotesGroupBy::Recency, "Recent", "recency"),
        ]
        .into_iter()
        .map(|(gb, label, slug)| {
            let active = group_by == gb;
            row()
                .key(format!("notes/list/group/{slug}"))
                .h(26.0)
                .px(9.0)
                .items_center()
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .fill(if active { t.card } else { Color::TRANSPARENT })
                .hover_fill(if active { t.card } else { t.accent.alpha(0.45) })
                .role("button")
                .focusable(true)
                .press_on_return()
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    st.viewers.notes.list_group_by = gb;
                })
                .child(
                    text(label)
                        .font(text_xs(if active {
                            weight::MEDIUM
                        } else {
                            weight::NORMAL
                        }))
                        .color(if active {
                            t.foreground
                        } else {
                            t.fg_secondary
                        }),
                )
        }));

    let controls = row()
        .key("notes/list/controls")
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .pb(12.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(search_box)
        .child(
            row()
                .items_center()
                .gap(8.0)
                .child(kind_pills)
                .child(group_pills),
        );

    // Body content across loading / error / empty / filtered-empty / populated
    let content = if notes.list_loading && !notes.list_loaded && all_docs.is_empty() {
        render_loading_skeleton(cx)
    } else if let Some(ref err) = notes.list_error
        && all_docs.is_empty()
    {
        col()
            .key("notes/list/error")
            .w_full()
            .py(48.0)
            .gap(10.0)
            .items_center()
            .child(icons::alert_circle(24.0, t.destructive))
            .child(
                text("Could not load notes")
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
                        .key("notes/list/retry"),
                )
                .press_on_return()
                .on_press(|st: &mut State, _tx: &mut Tx| {
                    crate::viewers::notes::reload_list(st);
                }),
            )
    } else if all_docs.is_empty() {
        let host_e1 = host.clone();
        let host_e2 = host.clone();
        let proj_e1 = default_proj.clone();
        let proj_e2 = default_proj.clone();
        col()
            .key("notes/list/empty")
            .w_full()
            .py(56.0)
            .gap(10.0)
            .items_center()
            .child(
                el().w(44.0)
                    .h(44.0)
                    .radius(radius::FULL)
                    .fill(t.muted.alpha(0.55))
                    .center()
                    .child(icons::sticky_note(20.0, t.fg_secondary)),
            )
            .child(
                text("No notes yet")
                    .font(text_sm(weight::SEMIBOLD))
                    .color(t.foreground),
            )
            .child(
                text("Capture ideas, drafts, and agent boards that stay live across your workspace.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
            .child(
                row()
                    .pt(4.0)
                    .gap(8.0)
                    .child(
                        button_with(
                            cx,
                            ButtonContent::IconText {
                                icon: icons::plus(14.0, t.primary_foreground),
                                text: "New note".to_owned(),
                            },
                            ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                                .key("notes/list/empty-new-note"),
                        )
                        .press_on_return()
                        .on_press(move |st: &mut State, tx: &mut Tx| {
                            create_doc_in_host(st, "note", None, proj_e1.clone(), &host_e1, tx);
                        }),
                    )
                    .child(
                        button_with(
                            cx,
                            ButtonContent::IconText {
                                icon: icons::layout_panel_top(14.0, t.foreground),
                                text: "New board".to_owned(),
                            },
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                                .key("notes/list/empty-new-board"),
                        )
                        .press_on_return()
                        .on_press(move |st: &mut State, tx: &mut Tx| {
                            create_doc_in_host(st, "board", None, proj_e2.clone(), &host_e2, tx);
                        }),
                    ),
            )
    } else if filtered.is_empty() {
        col()
            .key("notes/list/filtered-empty")
            .w_full()
            .py(48.0)
            .gap(10.0)
            .items_center()
            .child(
                text("No matching notes")
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                button_with(
                    cx,
                    ButtonContent::Text("Clear filters".to_owned()),
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                        .key("notes/list/clear-filters"),
                )
                .press_on_return()
                .on_press(|st: &mut State, _tx: &mut Tx| {
                    st.viewers.notes.list_search_edit.replace_text("");
                    st.viewers.notes.list_query.clear();
                    st.viewers.notes.list_kind_filter = NotesKindFilter::All;
                }),
            )
    } else {
        let mut sections = col()
            .key("notes/list/sections")
            .w_full()
            .py(10.0)
            .gap(14.0);

        // Pinned section
        let pinned_docs: Vec<&DocSummary> = filtered
            .iter()
            .copied()
            .filter(|d| notes.pinned_ids.contains(&d.id))
            .collect();
        if !pinned_docs.is_empty() {
            let mut pin_col = col().key("notes/section/pinned").w_full().gap(2.0);
            pin_col = pin_col.child(
                row()
                    .w_full()
                    .px(8.0)
                    .py(4.0)
                    .items_center()
                    .gap(6.0)
                    .child(icons::pin(11.0, t.fg_tertiary))
                    .child(
                        text("Pinned")
                            .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                            .color(t.fg_tertiary),
                    )
                    .child(
                        text(pinned_docs.len().to_string())
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );
            for doc in pinned_docs {
                pin_col = pin_col.child(render_note_row(s, cx, doc, true, host, now, "pinned"));
            }
            sections = sections.child(pin_col);
        }

        // Grouped sections (Project or Recency)
        let unpinned: Vec<&DocSummary> = filtered
            .iter()
            .copied()
            .filter(|d| !notes.pinned_ids.contains(&d.id))
            .collect();
        let groups = group_notes(&unpinned, group_by, now as i64);

        for g in groups {
            let collapsed = notes.collapsed_groups.contains(&g.key);
            let group_key_toggle = g.key.clone();
            let mut hdr = row()
                .key(format!("notes/group/hdr/{}", g.key))
                .hover_group()
                .w_full()
                .h(28.0)
                .px(8.0)
                .gap(6.0)
                .items_center()
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .hover_fill(t.muted.alpha(0.35))
                .role("button")
                .focusable(true)
                .press_on_return()
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    if !st.viewers.notes.collapsed_groups.remove(&group_key_toggle) {
                        st.viewers
                            .notes
                            .collapsed_groups
                            .insert(group_key_toggle.clone());
                    }
                })
                .child(if collapsed {
                    icons::chevron_right(12.0, t.fg_tertiary)
                } else {
                    icons::chevron_down(12.0, t.fg_tertiary)
                });

            if let Some(ref proj_name) = g.project {
                let dot = project_color(t, find_project_color(s, proj_name));
                hdr = hdr.child(el().w(7.0).h(7.0).radius(radius::FULL).fill(dot));
            }

            hdr = hdr
                .child(
                    text(g.label.clone())
                        .font(text_px(11.5, 16.0, weight::SEMIBOLD))
                        .color(t.fg_secondary)
                        .truncate()
                        .min_w(0.0),
                )
                .child(
                    text(g.docs.len().to_string())
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .child(el().grow(1.0));

            if let Some(ref proj_name) = g.project {
                let proj_c = proj_name.clone();
                let host_c = host.clone();
                hdr = hdr.child(
                    tooltip_with(
                        button_with(
                            cx,
                            ButtonContent::Icon(icons::plus(12.0, t.fg_secondary)),
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                                .key(format!("notes/group/add/{}", g.key))
                                .a11y_label(format!("New note in {proj_name}")),
                        )
                        .group_opacity(0.0, 1.0)
                        .press_on_return()
                        .on_press(move |st: &mut State, tx: &mut Tx| {
                            create_doc_in_host(
                                st,
                                "note",
                                None,
                                Some(proj_c.clone()),
                                &host_c,
                                tx,
                            );
                        }),
                        format!("New note in {proj_name}"),
                        TooltipOptions::default().side(Side::Top),
                    ),
                );
            }

            let mut sec_col = col()
                .key(format!("notes/group/{}", g.key))
                .w_full()
                .gap(2.0)
                .child(hdr);

            if !collapsed {
                let show_proj_pill = matches!(group_by, NotesGroupBy::Recency);
                for doc in g.docs {
                    sec_col = sec_col.child(render_note_row(
                        s,
                        cx,
                        doc,
                        show_proj_pill,
                        host,
                        now,
                        &g.key,
                    ));
                }
            }

            sections = sections.child(sec_col);
        }

        sections
    };

    let page_inner = col()
        .key("notes/list/inner")
        .w_full()
        .max_w(920.0)
        .px(24.0)
        .py(20.0)
        .child(header)
        .child(controls)
        .child(content);

    let scroll_area = col()
        .key("notes/list/scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .items_center()
        .child(page_inner);

    let mut root = col()
        .key("notes/list/root")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.background);

    if let Some(band) = origin_back_band(s, cx, host) {
        root = root.child(band);
    }
    root = root.child(scroll_area);

    if let Some(ref move_id) = notes.list_move_doc_id
        && let Some(dlg) = move_note::view(s, cx, move_id)
    {
        root = root.child(dlg);
    }
    if let Some(del_dlg) = render_delete_confirm_dialog(s, cx) {
        root = root.child(del_dlg);
    }

    root
}
