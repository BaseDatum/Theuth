//! Move note to project dialog & mesh home-machine transfer menu
//! (`components/notes/MoveNote.tsx`).
//!
//! Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El>`.
//! - `view()` renders the Move-to-Project modal dialog (`DocSetProject`) when
//!   `ui.move_dialog_open` is `true` (used from both `NotesList` and `NotePage`).
//! - `view_mesh_move_button()` renders the mesh home-transfer dropdown (`DocMoveHome`)
//!   matching `MoveNote.tsx` when `mesh.docs_homes_on` is enabled.

use rune::{Align, Cursor, Cx, El, Key, ScrollSpec, Side, TextEdit, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{project_color, radius, text_sm, text_xs, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogFooterProps, DialogProps,
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, InputProps, TooltipOptions,
    button_with, dialog_description, dialog_footer, dialog_header, dialog_title, dialog_with,
    dropdown_menu_item, dropdown_menu_with, input_with, tooltip_with,
};
use crate::viewers::notes::server_chip::in_mesh;
use crate::wire::methods;
use crate::wire::types::{DocKind, MeshStatus};

/// Why a document cannot currently be moved to another mesh home machine (`MoveNote.tsx`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveRefusal {
    NotInMesh,
    HomesOff,
    NotNoteKind,
    OfflineOrPending,
    DualServed,
}

impl MoveRefusal {
    pub fn message(self) -> &'static str {
        match self {
            Self::NotInMesh => "Not connected to a mesh",
            Self::HomesOff => "Document homes are disabled on this mesh",
            Self::NotNoteKind => "Only notes and boards can be moved between machines",
            Self::OfflineOrPending => "Wait for unsaved edits to sync before moving",
            Self::DualServed => "Cannot move while two machines are serving this note",
        }
    }
}

/// Check whether `doc_id` may be moved between mesh machines (`MoveNote.tsx:moveRefusal`).
pub fn move_refusal(s: &State, doc_id: &str) -> Option<MoveRefusal> {
    let mesh = s.pickers.mesh.as_ref();
    if !in_mesh(mesh) {
        return Some(MoveRefusal::NotInMesh);
    }
    if !mesh.is_some_and(|m| m.docs_homes_on) {
        return Some(MoveRefusal::HomesOff);
    }
    if let Some(doc) = s.viewers.notes.docs.iter().find(|d| d.id == doc_id)
        && !matches!(doc.kind, DocKind::Note | DocKind::Board)
    {
        return Some(MoveRefusal::NotNoteKind);
    }
    if let Some(ch) = s.doc_sync.channels.get(doc_id)
        && !ch.pending.is_empty()
    {
        return Some(MoveRefusal::OfflineOrPending);
    }
    if s.viewers
        .notes
        .by_id
        .get(doc_id)
        .is_some_and(|u| u.dual_engine.is_some())
    {
        return Some(MoveRefusal::DualServed);
    }
    None
}

/// One machine option in the mesh "Move to machine" menu (`MoveNote.tsx:MoveRow`).
#[derive(Clone, Debug)]
pub struct MoveRow {
    pub engine_id: String,
    pub label: String,
    pub is_self: bool,
    pub is_current: bool,
    pub reachable: bool,
}

/// Build the ordered list of candidate target machines in the mesh.
pub fn move_rows(mesh: &MeshStatus, current_home: Option<&str>) -> Vec<MoveRow> {
    let mut rows = Vec::with_capacity(1 + mesh.peers.len());
    let self_label = if mesh.self_name.trim().is_empty() {
        "This machine".to_owned()
    } else {
        format!("{} (this machine)", mesh.self_name)
    };
    rows.push(MoveRow {
        engine_id: mesh.self_id.clone(),
        label: self_label,
        is_self: true,
        is_current: current_home == Some(mesh.self_id.as_str()),
        reachable: true,
    });
    for peer in &mesh.peers {
        let label = if peer.name.trim().is_empty() {
            peer.id.chars().take(8).collect()
        } else {
            peer.name.clone()
        };
        rows.push(MoveRow {
            engine_id: peer.id.clone(),
            label,
            is_self: false,
            is_current: current_home == Some(peer.id.as_str()),
            reachable: peer.reachable,
        });
    }
    rows
}

/// Header toolbar dropdown button for moving a note's mesh home machine (`DocMoveHome`).
/// Returns `None` when not in a mesh or when `docs_homes_on` is false.
pub fn view_mesh_move_button(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let mesh = s.pickers.mesh.as_ref()?;
    if !in_mesh(Some(mesh)) || !mesh.docs_homes_on {
        return None;
    }

    let t = tok(cx);
    let menu_key = format!("notes/{doc_id}/mesh-move-menu");
    let open = s.ui.is_open(&menu_key);
    let refusal = move_refusal(s, doc_id);
    let ui = s.viewers.notes.by_id.get(doc_id);
    let moving = ui.is_some_and(|u| u.mesh_moving);
    let current_home = ui
        .and_then(|u| u.home_engine.as_deref().or(u.server_engine.as_deref()));

    let trigger_icon = if moving {
        icons::loader_2(14.0, t.fg_tertiary)
    } else {
        icons::move_right(14.0, t.fg_secondary)
    };
    let tip = match refusal {
        Some(r) => r.message(),
        None => "Move note to another machine",
    };

    let trigger = tooltip_with(
        button_with(
            cx,
            ButtonContent::Icon(trigger_icon),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("notes/{doc_id}/mesh-move-trigger"))
                .disabled(refusal.is_some() || moving)
                .a11y_label("Move to machine"),
        )
        .press_on_return(),
        tip,
        TooltipOptions::default().side(Side::Bottom),
    );

    let rows = move_rows(mesh, current_home);
    let mut entries: Vec<DropdownEntry> = vec![DropdownEntry::Label(
        "Move home machine".to_owned(),
        false,
    )];

    for row_item in rows {
        let disabled = row_item.is_current || !row_item.reachable || moving;
        let icon = if row_item.is_current {
            icons::check(13.0, t.fg_accent)
        } else if row_item.is_self {
            icons::laptop(13.0, t.fg_secondary)
        } else {
            icons::server(13.0, t.fg_secondary)
        };
        let label = if !row_item.reachable {
            format!("{} (offline)", row_item.label)
        } else {
            row_item.label.clone()
        };
        let doc_owned = doc_id.to_owned();
        let target_engine = row_item.engine_id.clone();
        let target_name = row_item.label.clone();

        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("notes/{doc_id}/mesh-move/{}", row_item.engine_id),
            label,
            DropdownMenuItemProps::default()
                .icon(icon)
                .disabled(disabled),
            move |st: &mut State, _tx: &mut Tx| {
                move_note_home(st, &doc_owned, &target_engine, &target_name);
            },
        )));
    }

    Some(dropdown_menu_with(
        cx,
        &menu_key,
        open,
        trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(200.0)
            .a11y_label("Move note to machine"),
    ))
}

fn move_note_home(s: &mut State, doc_id: &str, target_engine: &str, target_name: &str) {
    s.viewers.notes.ui_mut(doc_id).mesh_moving = true;
    let id = doc_id.to_owned();
    let target = target_engine.to_owned();
    let label = target_name.to_owned();

    s.rpc.call::<methods::DocMoveHome>(
        (id.clone(), target.clone()),
        move |st: &mut State, res, _tx: &mut Tx| {
            let ui = st.viewers.notes.ui_mut(&id);
            ui.mesh_moving = false;
            match res {
                Ok(summary) => {
                    ui.home_engine = Some(target.clone());
                    ui.server_engine = Some(target);
                    ui.dual_engine = None;
                    crate::viewers::notes::upsert_doc_summary(st, summary);
                    crate::status::store::push_notice(
                        st,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Done,
                            text: format!("Moved note to {label}"),
                            detail: None,
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                }
                Err(err) => {
                    crate::status::store::push_notice(
                        st,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Error,
                            text: "Could not move note".to_owned(),
                            detail: Some(err.message),
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                }
            }
        },
    );
}

/// Apply `DocSetProject` for `doc_id`, updating `NotesState::docs` and pushing a notice.
pub fn set_note_project(s: &mut State, doc_id: &str, project: Option<String>) {
    let clean = project
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned);
    {
        let ui = s.viewers.notes.ui_mut(doc_id);
        ui.move_saving = true;
        ui.move_error = None;
    }

    let id = doc_id.to_owned();
    let chosen_label = clean.clone();

    s.rpc.call::<methods::DocSetProject>(
        (id.clone(), clean),
        move |st: &mut State, res, _tx: &mut Tx| {
            let ui = st.viewers.notes.ui_mut(&id);
            ui.move_saving = false;
            match res {
                Ok(summary) => {
                    ui.move_dialog_open = false;
                    ui.move_query = TextEdit::default();
                    ui.move_error = None;
                    if st.viewers.notes.list_move_doc_id.as_deref() == Some(id.as_str()) {
                        st.viewers.notes.list_move_doc_id = None;
                    }
                    crate::viewers::notes::upsert_doc_summary(st, summary);
                    let msg = match chosen_label {
                        Some(ref p) => format!("Moved to {p}"),
                        None => "Removed from project".to_owned(),
                    };
                    crate::status::store::push_notice(
                        st,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Done,
                            text: msg,
                            detail: None,
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                }
                Err(err) => {
                    ui.move_error = Some(err.message);
                }
            }
        },
    );
}

/// Open the Move-to-Project modal dialog for `doc_id`.
pub fn open_move_dialog(s: &mut State, doc_id: &str) {
    let ui = s.viewers.notes.ui_mut(doc_id);
    ui.move_dialog_open = true;
    ui.move_query = TextEdit::default();
    ui.move_error = None;
    ui.move_saving = false;
}

/// Frozen seam (`CONTRACT.md`): Move-to-Project modal dialog for `doc_id`.
/// Returns `None` when `move_dialog_open` is `false`.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let ui = s.viewers.notes.by_id.get(doc_id)?;
    if !ui.move_dialog_open {
        return None;
    }

    let t = tok(cx);
    let doc_summary = s.viewers.notes.docs.iter().find(|d| d.id == doc_id);
    let doc_title = doc_summary
        .map(|d| d.title.as_str())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or("Untitled");
    let current_project = doc_summary.and_then(|d| d.project.as_deref());

    let query = ui.move_query.text.trim().to_owned();
    let query_lower = query.to_lowercase();

    // Gather unique active project names from `s.pickers.projects` plus any implicit
    // project names present on loaded notes.
    let mut projects: Vec<(String, Option<String>)> = Vec::new();
    for p in &s.pickers.projects {
        if p.status != "archived" {
            projects.push((p.name.clone(), p.color.clone()));
        }
    }
    for d in &s.viewers.notes.docs {
        if let Some(ref p) = d.project {
            let trimmed = p.trim();
            if !trimmed.is_empty() && !projects.iter().any(|(n, _)| n == trimmed) {
                projects.push((trimmed.to_owned(), None));
            }
        }
    }
    projects.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));

    let filtered: Vec<(String, Option<String>)> = projects
        .into_iter()
        .filter(|(name, _)| query_lower.is_empty() || name.to_lowercase().contains(&query_lower))
        .collect();

    let exact_exists = !query.is_empty()
        && filtered
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(&query));

    let id_for_edit = doc_id.to_owned();
    let id_for_submit = doc_id.to_owned();
    let query_for_submit = query.clone();
    let saving = ui.move_saving;

    let search_field = input_with(
        cx,
        format!("notes/{doc_id}/move-input"),
        &ui.move_query,
        InputProps::default()
            .placeholder("Filter or enter a new project name…")
            .autofocus(true)
            .disabled(saving)
            .a11y_label("Project name"),
    )
    .on_edit(move |st: &mut State| &mut st.viewers.notes.ui_mut(&id_for_edit).move_query)
    .on_input_key(move |st: &mut State, k, _tx: &mut Tx| {
        if k.key == Key::Enter && !query_for_submit.is_empty() {
            set_note_project(st, &id_for_submit, Some(query_for_submit.clone()));
            return true;
        }
        false
    });

    let mut list = col()
        .key(format!("notes/{doc_id}/move-list"))
        .w_full()
        .max_h(260.0)
        .scroll(ScrollSpec::default())
        .gap(2.0);

    // "No project (Ungrouped)" row
    {
        let selected = current_project.is_none();
        let id_c = doc_id.to_owned();
        list = list.child(
            row()
                .key(format!("notes/{doc_id}/move-row/__none__"))
                .w_full()
                .h(34.0)
                .px(10.0)
                .gap(8.0)
                .items_center()
                .radius(radius::MD)
                .cursor(Cursor::Pointer)
                .fill(if selected {
                    t.accent.alpha(0.55)
                } else {
                    rune::Color::TRANSPARENT
                })
                .hover_fill(t.accent.alpha(0.75))
                .role("button")
                .focusable(true)
                .press_on_return()
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    if !st.viewers.notes.ui_mut(&id_c).move_saving {
                        set_note_project(st, &id_c, None);
                    }
                })
                .child(icons::folder(14.0, t.fg_tertiary))
                .child(
                    text("Ungrouped (no project)")
                        .font(text_sm(if selected {
                            weight::MEDIUM
                        } else {
                            weight::NORMAL
                        }))
                        .color(t.fg_secondary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(if selected {
                    icons::check(14.0, t.fg_accent)
                } else {
                    el().w(14.0).h(14.0)
                }),
        );
    }

    for (name, color_key) in &filtered {
        let selected = current_project == Some(name.as_str());
        let dot_color = project_color(t, color_key.as_deref());
        let id_c = doc_id.to_owned();
        let proj_c = name.clone();
        list = list.child(
            row()
                .key(format!("notes/{doc_id}/move-row/{name}"))
                .w_full()
                .h(34.0)
                .px(10.0)
                .gap(8.0)
                .items_center()
                .radius(radius::MD)
                .cursor(Cursor::Pointer)
                .fill(if selected {
                    t.accent.alpha(0.55)
                } else {
                    rune::Color::TRANSPARENT
                })
                .hover_fill(t.accent.alpha(0.75))
                .role("button")
                .focusable(true)
                .press_on_return()
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    if !st.viewers.notes.ui_mut(&id_c).move_saving {
                        set_note_project(st, &id_c, Some(proj_c.clone()));
                    }
                })
                .child(el().w(8.0).h(8.0).radius(radius::FULL).fill(dot_color))
                .child(
                    text(name.clone())
                        .font(text_sm(if selected {
                            weight::MEDIUM
                        } else {
                            weight::NORMAL
                        }))
                        .color(t.foreground)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(if selected {
                    icons::check(14.0, t.fg_accent)
                } else {
                    el().w(14.0).h(14.0)
                }),
        );
    }

    if !query.is_empty() && !exact_exists {
        let id_c = doc_id.to_owned();
        let new_proj = query.clone();
        list = list.child(
            row()
                .key(format!("notes/{doc_id}/move-row/__create__"))
                .w_full()
                .h(34.0)
                .px(10.0)
                .gap(8.0)
                .items_center()
                .radius(radius::MD)
                .cursor(Cursor::Pointer)
                .fill(t.muted.alpha(0.4))
                .hover_fill(t.accent.alpha(0.75))
                .role("button")
                .focusable(true)
                .press_on_return()
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    if !st.viewers.notes.ui_mut(&id_c).move_saving {
                        set_note_project(st, &id_c, Some(new_proj.clone()));
                    }
                })
                .child(icons::plus(14.0, t.fg_accent))
                .child(
                    text(format!("Move to new project \"{query}\""))
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_accent)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }

    let id_close_btn = doc_id.to_owned();
    let id_close_dlg = doc_id.to_owned();

    let mut body = col()
        .w_full()
        .gap(12.0)
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some(&format!("notes/{doc_id}/move-title")),
                "Move to project",
            ),
            dialog_description(
                cx,
                Some(&format!("notes/{doc_id}/move-desc")),
                format!("Choose a project for \"{doc_title}\"."),
            ),
        ]))
        .child(search_field)
        .child(list);

    if let Some(ref err) = ui.move_error {
        body = body.child(
            text(err.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.destructive),
        );
    }

    body = body.child(dialog_footer(
        cx,
        vec![
            button_with(
                cx,
                ButtonContent::Text("Cancel".to_owned()),
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("notes/{doc_id}/move-cancel"))
                    .disabled(saving),
            )
            .press_on_return()
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                let u = st.viewers.notes.ui_mut(&id_close_btn);
                u.move_dialog_open = false;
                u.move_error = None;
                if st.viewers.notes.list_move_doc_id.as_deref() == Some(id_close_btn.as_str()) {
                    st.viewers.notes.list_move_doc_id = None;
                }
            }),
        ],
        DialogFooterProps::default(),
    ));

    Some(dialog_with(
        cx,
        format!("notes/{doc_id}/move-dialog"),
        true,
        body,
        DialogProps::default()
            .max_width(420.0)
            .a11y_label("Move note to project")
            .on_close(move |st: &mut State, _tx: &mut Tx| {
                let u = st.viewers.notes.ui_mut(&id_close_dlg);
                u.move_dialog_open = false;
                u.move_error = None;
                if st.viewers.notes.list_move_doc_id.as_deref() == Some(id_close_dlg.as_str()) {
                    st.viewers.notes.list_move_doc_id = None;
                }
            }),
    ))
}
