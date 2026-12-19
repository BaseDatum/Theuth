//! Note & board creation helper (`components/notes/create.ts`).
//!
//! Frozen seam: `pub fn create_doc(s: &mut State, kind: &str, title: Option<&str>, tx: &mut Tx)`.
//! Calls `methods::DocCreate`, updates `NotesState::docs` immediately (tolerating races with
//! `Event::DocumentChanged`), applies fallback `DocSetProject` if the engine ignored the project
//! argument, marks the new document's title input for autofocus, and navigates to `/notes/<id>`.

use rune::Tx;

use crate::app::State;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::status::{NoticeItem, NoticeKind};
use crate::viewers::notes::groups::new_note_project;
use crate::wire::methods;

/// Frozen seam (`CONTRACT.md`): create a new note or board in the active lens's default project
/// and navigate to it in the full-window host.
pub fn create_doc(s: &mut State, kind: &str, title: Option<&str>, tx: &mut Tx) {
    let project = new_note_project(s);
    create_doc_in_host(s, kind, title, project, &ViewHost::FullWindow, tx);
}

/// Create a new note or board with an explicit project and target `ViewHost`.
pub fn create_doc_in_host(
    s: &mut State,
    kind: &str,
    title: Option<&str>,
    project: Option<String>,
    host: &ViewHost,
    tx: &mut Tx,
) {
    if s.viewers.notes.creating {
        return;
    }
    s.viewers.notes.creating = true;

    let kind_str = if kind.is_empty() {
        "note".to_owned()
    } else {
        kind.to_owned()
    };
    let title_opt = title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    let project_req = project
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned);
    let host_owned = host.clone();
    let project_fallback = project_req.clone();

    let _ = tx;
    s.rpc.call::<methods::DocCreate>(
        (kind_str.clone(), title_opt, project_req),
        move |st: &mut State, res, tx2: &mut Tx| {
            st.viewers.notes.creating = false;
            match res {
                Ok(mut summary) => {
                    let doc_id = summary.id.clone();

                    // Older engines may omit `project` on `doc_create`; follow up with
                    // `doc_set_project` so the note lands in the requested project.
                    if summary.project.is_none()
                        && let Some(ref proj) = project_fallback
                    {
                        summary.project = Some(proj.clone());
                        let id_for_proj = doc_id.clone();
                        let proj_val = proj.clone();
                        st.rpc.call::<methods::DocSetProject>(
                            (id_for_proj, Some(proj_val)),
                            move |st3: &mut State, res3, _tx3: &mut Tx| {
                                if let Ok(updated) = res3 {
                                    crate::viewers::notes::upsert_doc_summary(st3, updated);
                                }
                            },
                        );
                    }

                    crate::viewers::notes::upsert_doc_summary(st, summary);
                    st.viewers.notes.ui_mut(&doc_id).pending_title_focus = true;
                    crate::viewers::notes::ensure_loaded(st, &doc_id, tx2);

                    let path = format!("/notes/{doc_id}");
                    navigate_in_host(st, &host_owned, &path, tx2);
                }
                Err(err) => {
                    crate::status::store::push_notice(
                        st,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Error,
                            text: format!("Could not create {kind_str}"),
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
