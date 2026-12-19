//! Reusable document page shell (`origin_back_band`, header bar with back navigation,
//! `in N notebook(s)` membership menu, editable title, `server_chip`, width toggle,
//! loading skeleton, error retry, and scrollable `editor::view` body).
//!
//! Ports `crates/desktop/ui/src/components/editor/DocumentPage.tsx`.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};

use rune::{Align, Cursor, Cx, El, Key, KeyEvent, ScrollSpec, Side, Tx, col, el, row, text};

use crate::app::State;
use crate::doc_sync::{self, DocConnectionState};
use crate::icons;
use crate::rpc::ConnState;
use crate::library::origin::origin_back_band;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::theme::{radius, text_lg, text_px, text_sm, text_xs, tok, weight};
use crate::ui::{
    ButtonSize, ButtonVariant, DropdownEntry, DropdownMenuItemProps, DropdownMenuProps,
    TooltipOptions, button, dropdown_menu_item, dropdown_menu_with, tooltip_with,
};
use crate::viewers::editor::editor;
use crate::viewers::notes::server_chip;
use crate::wire::methods;
use crate::wire::types::ItemKind;

/// Optional notebook back-link metadata (`NotebookBack` in `DocumentPage.tsx`).
#[derive(Clone, Debug)]
pub struct NotebookBack {
    pub notebook_id: String,
    pub label: String,
}

#[derive(Clone, Debug, Default)]
struct TitleEditState {
    editing: bool,
    draft: String,
}

thread_local! {
    /// Document IDs currently toggled to wide page layout (`1080px` vs default `768px`).
    static WIDE_DOCS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// Active inline title edit drafts keyed by `doc_id`.
    static TITLE_EDITS: RefCell<HashMap<String, TitleEditState>> = RefCell::new(HashMap::new());
    /// Cached notebook memberships (`(notebook_id, title)`) fetched via `NotebookList` + `NotebookItemsList`.
    static ITEM_NOTEBOOKS: RefCell<HashMap<String, Vec<(String, String)>>> = RefCell::new(HashMap::new());
    /// In-flight membership fetches keyed by `doc_id`.
    static ITEM_NOTEBOOKS_LOADING: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// Pending aggregation state `(remaining_notebooks, matches)` per `doc_id`.
    static ITEM_NOTEBOOKS_PENDING: RefCell<HashMap<String, (usize, Vec<(String, String)>)>> =
        RefCell::new(HashMap::new());
}

pub fn is_wide(doc_id: &str) -> bool {
    WIDE_DOCS.with(|w| w.borrow().contains(doc_id))
}

pub fn toggle_wide(s: &mut State, doc_id: &str, tx: &mut Tx) {
    WIDE_DOCS.with(|w| {
        let mut set = w.borrow_mut();
        if !set.remove(doc_id) {
            set.insert(doc_id.to_owned());
        }
    });
    let rev = s.ui.highlighted_index("editor-docpage-rev");
    s.ui.set_highlighted_index("editor-docpage-rev", rev.wrapping_add(1));
    tx.instant();
}

/// Helper matching `ownedByMeeting` in `DocumentPage.tsx`.
pub fn owned_by_meeting(kind: &str) -> bool {
    kind == "meeting_note"
}

/// Fetch live notebook memberships for `doc_id` (`useItemNotebooks` in `useNotebook.ts`),
/// storing results in `ITEM_NOTEBOOKS` so `DocumentPage`'s `in N notebook(s)` menu stays live.
pub fn ensure_item_notebooks(s: &mut State, doc_id: &str) {
    if rune::is_headless() || s.conn != ConnState::Open || doc_id.is_empty() {
        return;
    }
    let already = ITEM_NOTEBOOKS_LOADING.with(|l| l.borrow().contains(doc_id))
        || ITEM_NOTEBOOKS.with(|c| c.borrow().contains_key(doc_id));
    if already {
        return;
    }
    let id = doc_id.to_owned();
    ITEM_NOTEBOOKS_LOADING.with(|l| {
        l.borrow_mut().insert(id.clone());
    });
    s.rpc
        .call::<methods::NotebookList>((Some(false),), move |s2, res, tx2| {
            let Ok(notebooks) = res else {
                ITEM_NOTEBOOKS_LOADING.with(|l| {
                    l.borrow_mut().remove(&id);
                });
                return;
            };
            if notebooks.is_empty() {
                ITEM_NOTEBOOKS_LOADING.with(|l| {
                    l.borrow_mut().remove(&id);
                });
                ITEM_NOTEBOOKS.with(|c| {
                    c.borrow_mut().insert(id, Vec::new());
                });
                return;
            }
            let total = notebooks.len();
            ITEM_NOTEBOOKS_PENDING.with(|p| {
                p.borrow_mut().insert(id.clone(), (total, Vec::new()));
            });
            for nb in notebooks {
                let nb_id = nb.doc.id.clone();
                let nb_title = nb.doc.title.clone();
                let doc_inner = id.clone();
                s2.rpc.call::<methods::NotebookItemsList>(
                    (nb_id.clone(),),
                    move |s3, items_res, tx3| {
                        let holds = items_res.is_ok_and(|items| {
                            items.iter().any(|it| {
                                it.removed_ms.is_none()
                                    && matches!(it.kind, ItemKind::Note | ItemKind::Source)
                                    && it.item == doc_inner
                            })
                        });
                        let done = ITEM_NOTEBOOKS_PENDING.with(|p| {
                            let mut map = p.borrow_mut();
                            let Some((remaining, acc)) = map.get_mut(&doc_inner) else {
                                return None;
                            };
                            if holds {
                                acc.push((nb_id, nb_title));
                            }
                            *remaining = remaining.saturating_sub(1);
                            if *remaining == 0 {
                                map.remove(&doc_inner).map(|(_, found)| found)
                            } else {
                                None
                            }
                        });
                        if let Some(mut found) = done {
                            found.sort_by(|a, b| a.1.cmp(&b.1));
                            ITEM_NOTEBOOKS.with(|c| {
                                c.borrow_mut().insert(doc_inner.clone(), found);
                            });
                            ITEM_NOTEBOOKS_LOADING.with(|l| {
                                l.borrow_mut().remove(&doc_inner);
                            });
                            let rev = s3.ui.highlighted_index("editor-docpage-rev");
                            s3.ui
                                .set_highlighted_index("editor-docpage-rev", rev.wrapping_add(1));
                            tx3.instant();
                        }
                    },
                );
            }
            let _ = tx2;
        });
}

/// Resolve all live notebooks containing `doc_id` from `s.viewers.notebooks` and cached RPC results.
fn member_notebooks(s: &State, doc_id: &str) -> Vec<(String, String)> {
    let mut by_id: BTreeMap<String, String> = BTreeMap::new();

    let title_for = |nb_id: &str| -> String {
        s.viewers
            .notebooks
            .list
            .iter()
            .find(|n| n.doc.id == nb_id)
            .map(|n| n.doc.title.clone())
            .or_else(|| {
                s.viewers
                    .notebooks
                    .details
                    .get(nb_id)
                    .map(|d| d.notebook.doc.title.clone())
            })
            .unwrap_or_default()
    };

    for (nb_id, items) in &s.viewers.notebooks.items_by_notebook {
        if items.iter().any(|it| {
            it.removed_ms.is_none()
                && matches!(it.kind, ItemKind::Note | ItemKind::Source)
                && it.item == doc_id
        }) {
            by_id.insert(nb_id.clone(), title_for(nb_id));
        }
    }
    for (nb_id, detail) in &s.viewers.notebooks.details {
        if by_id.contains_key(nb_id) {
            continue;
        }
        if detail.items.iter().any(|it| {
            it.removed_ms.is_none()
                && matches!(it.kind, ItemKind::Note | ItemKind::Source)
                && it.item == doc_id
        }) {
            by_id.insert(nb_id.clone(), detail.notebook.doc.title.clone());
        }
    }
    ITEM_NOTEBOOKS.with(|c| {
        if let Some(cached) = c.borrow().get(doc_id) {
            for (nb_id, title) in cached {
                by_id.entry(nb_id.clone()).or_insert_with(|| title.clone());
            }
        }
    });

    let mut out: Vec<(String, String)> = by_id.into_iter().collect();
    out.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Composable icon action button for document page headers (`ActionButton` in `DocumentPage.tsx`).
pub fn action_button(
    cx: &Cx<State>,
    key: impl Into<String>,
    label: &str,
    icon: El,
    active: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let variant = if active {
        ButtonVariant::Secondary
    } else {
        ButtonVariant::Ghost
    };
    let btn = button(cx, icon, variant, ButtonSize::IconSm)
        .key(key.into())
        .on_press(on_press);
    tooltip_with(btn, label, TooltipOptions::default())
}

/// Frozen seam (`CONTRACT.md`): render a full document page (header + live editor body).
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str, host: &ViewHost) -> El {
    view_with_options(s, cx, doc_id, host, true, "/library", None)
}

/// Extended entry point used by specialized document pages (notes, artifacts, meeting notes,
/// notebooks) with custom back destination and editability.
pub fn view_with_options(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    host: &ViewHost,
    editable: bool,
    back_path: &str,
    notebook_back: Option<&NotebookBack>,
) -> El {
    let _rev = s.ui.highlighted_index("editor-docpage-rev");
    let t = tok(cx);
    let channel = s.doc_sync.channels.get(doc_id);
    let meta = channel.and_then(|c| c.meta.as_ref());
    let conn = channel
        .map(|c| c.conn.clone())
        .unwrap_or(DocConnectionState::Idle);
    let has_local_blocks = s
        .viewers
        .editor
        .docs
        .get(doc_id)
        .map(|d| !d.blocks.is_empty())
        .unwrap_or(false);

    let title = meta
        .map(|m| m.title.clone())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "Untitled".to_owned());

    let wide = is_wide(doc_id);
    let max_body_w = if wide { 1080.0 } else { 768.0 };

    let mut page = col()
        .key(format!("doc-page-{doc_id}"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .fill(t.bg_page);

    // Optional origin back-band when navigated from Library / another surface
    if let Some(band) = origin_back_band(s, cx, host) {
        page = page.child(band);
    }

    // Header bar
    page = page.child(view_header(
        s,
        cx,
        doc_id,
        host,
        &title,
        editable,
        wide,
        back_path,
        notebook_back,
    ));

    // Subtle 1px header divider
    page = page.child(el().w_full().h(1.0).fill(t.border_subtle));

    // Scrollable body
    let body_content = match &conn {
        DocConnectionState::Opening if !has_local_blocks => view_loading_skeleton(cx, doc_id),
        DocConnectionState::Error(err) if !has_local_blocks => view_error_state(cx, doc_id, err),
        _ => editor::view(s, cx, doc_id, editable),
    };

    let scroll_body = col()
        .key(format!("doc-page-scroll-{doc_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .scroll(ScrollSpec::default())
        .items_center()
        .px(24.0)
        .py(28.0)
        .child(
            col()
                .w_full()
                .max_w(max_body_w)
                .min_w(0.0)
                .child(body_content),
        );

    let mut viewport = col()
        .key(format!("doc-page-viewport-{doc_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(scroll_body);
    if let Some(find_el) = crate::viewers::editor::find_bar::view(s, cx, doc_id) {
        viewport = viewport.child(find_el);
    }

    page = page.child(viewport);

    page
}

/// Embedded live editor body without the full `DocumentPage` header or origin back-band.
///
/// Mirrors React's `<Live />` mount inside `NotePane.tsx`, where the notebook pane already
/// provides its own compact `h-10` header (`← Notes`, inline title, popout button).
pub fn view_embedded_body(s: &State, cx: &mut Cx<State>, doc_id: &str, editable: bool) -> El {
    let _rev = s.ui.highlighted_index("editor-docpage-rev");
    let t = tok(cx);
    let channel = s.doc_sync.channels.get(doc_id);
    let conn = channel
        .map(|c| c.conn.clone())
        .unwrap_or(DocConnectionState::Idle);
    let has_local_blocks = s
        .viewers
        .editor
        .docs
        .get(doc_id)
        .map(|d| !d.blocks.is_empty())
        .unwrap_or(false);

    let body_content = match &conn {
        DocConnectionState::Opening if !has_local_blocks => view_loading_skeleton(cx, doc_id),
        DocConnectionState::Error(err) if !has_local_blocks => view_error_state(cx, doc_id, err),
        _ => editor::view(s, cx, doc_id, editable),
    };

    let scroll = col()
        .key(format!("doc-page-embedded-scroll-{doc_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .fill(t.bg_page)
        .scroll(ScrollSpec::default())
        .px(16.0)
        .py(16.0)
        .child(col().w_full().min_w(0.0).child(body_content));

    let mut viewport = col()
        .key(format!("doc-page-embedded-viewport-{doc_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(scroll);
    if let Some(find_el) = crate::viewers::editor::find_bar::view(s, cx, doc_id) {
        viewport = viewport.child(find_el);
    }
    viewport
}

#[allow(clippy::too_many_arguments)]
fn view_header(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    host: &ViewHost,
    title: &str,
    editable: bool,
    wide: bool,
    back_path: &str,
    notebook_back: Option<&NotebookBack>,
) -> El {
    let t = tok(cx);
    let title_state = TITLE_EDITS.with(|m| m.borrow().get(doc_id).cloned().unwrap_or_default());
    let members = member_notebooks(s, doc_id);

    // Effective notebook back (`useNotebookBack` in `DocumentPage.tsx`):
    // explicit `notebook_back` wins; otherwise the first member notebook becomes the back target
    // and the `in N notebook(s)` menu lists all of them.
    let effective_nb: Option<(String, String)> = if let Some(nb) = notebook_back {
        Some((nb.notebook_id.clone(), nb.label.clone()))
    } else {
        members.first().cloned()
    };

    let host_back = host.clone();
    let back_control = if let Some((nb_id, nb_title)) = effective_nb {
        let label = if nb_title.trim().is_empty() {
            "Back to notebook".to_owned()
        } else {
            format!("Back to {nb_title}")
        };
        let target_back = format!("/notebooks/{nb_id}");
        row()
            .key(format!("doc-page-nb-back-{doc_id}"))
            .role("button")
            .label(label.clone())
            .min_w(28.0)
            .max_w(180.0)
            .items_center()
            .gap(4.0)
            .h(28.0)
            .px(6.0)
            .radius(radius::MD)
            .hover(t.bg_layer_2)
            .cursor(Cursor::Pointer)
            .press_on_return()
            .child(icons::chevron_left(14.0, t.fg_secondary).shrink_by(0.0))
            .child(
                text(label)
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary)
                    .min_w(0.0)
                    .truncate(),
            )
            .on_press(move |s2: &mut State, tx: &mut Tx| {
                navigate_in_host(s2, &host_back, &target_back, tx);
            })
    } else {
        let target_back = back_path.to_owned();
        action_button(
            cx,
            format!("doc-page-back-{doc_id}"),
            "Back",
            icons::chevron_left(15.0, t.fg_secondary),
            false,
            move |s2, tx| {
                navigate_in_host(s2, &host_back, &target_back, tx);
            },
        )
    };

    // `in N notebook(s) ▾` membership chip + dropdown menu (`DocumentPage.tsx` lines 142-160).
    let membership_chip: Option<El> = if notebook_back.is_none() && !members.is_empty() {
        let menu_key = format!("doc-page-nb-menu-{doc_id}");
        let menu_open = s.ui.is_open(&menu_key);
        let count = members.len();
        let noun = if count == 1 { "notebook" } else { "notebooks" };
        let chip_label = format!("in {count} {noun}");
        let aria_label = format!("In {count} {noun}");

        let trigger = row()
            .key(format!("doc-page-nb-chip-{doc_id}"))
            .role("button")
            .label(aria_label)
            .shrink_by(0.0)
            .items_center()
            .gap(4.0)
            .h(22.0)
            .px(8.0)
            .radius(radius::FULL)
            .fill(if menu_open {
                t.bg_layer_2
            } else {
                rune::Color::TRANSPARENT
            })
            .border(1.0, t.border_default)
            .hover(t.bg_layer_2)
            .cursor(Cursor::Pointer)
            .press_on_return()
            .child(
                text(chip_label)
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            )
            .child(icons::chevron_down(11.0, t.fg_tertiary));

        let entries: Vec<DropdownEntry> = members
            .iter()
            .map(|(nb_id, nb_title)| {
                let nb_label = if nb_title.trim().is_empty() {
                    "Untitled".to_owned()
                } else {
                    nb_title.clone()
                };
                let target = format!("/notebooks/{nb_id}");
                let host_item = host.clone();
                dropdown_menu_item(
                    cx,
                    &menu_key,
                    format!("doc-page-nb-item-{doc_id}-{nb_id}"),
                    nb_label,
                    DropdownMenuItemProps::default(),
                    move |s2, tx| {
                        navigate_in_host(s2, &host_item, &target, tx);
                    },
                )
                .into()
            })
            .collect();

        Some(dropdown_menu_with(
            cx,
            menu_key,
            menu_open,
            trigger,
            entries,
            DropdownMenuProps::default()
                .side(Side::Bottom)
                .align(Align::Start)
                .side_offset(6.0)
                .min_width(180.0)
                .a11y_label("Notebooks containing this document"),
        ))
    } else {
        None
    };

    // Title (inline-editable on click when `editable`)
    let title_el = if editable && title_state.editing {
        let title_key = format!("doc-page-title-in-{doc_id}");
        let d_k = doc_id.to_owned();
        let d_p = doc_id.to_owned();
        row()
            .key(title_key)
            .grow(1.0)
            .min_w(0.0)
            .px(8.0)
            .py(3.0)
            .radius(radius::SM)
            .fill(t.bg_layer_2)
            .border(1.0, t.ring)
            .focusable(true)
            .cursor(Cursor::Text)
            .child(
                text(if title_state.draft.is_empty() {
                    "Untitled"
                } else {
                    title_state.draft.as_str()
                })
                .font(text_lg(weight::SEMIBOLD))
                .color(if title_state.draft.is_empty() {
                    t.fg_tertiary
                } else {
                    t.fg_primary
                })
                .truncate()
                .grow(1.0)
                .min_w(0.0),
            )
            .on_paste(move |s2: &mut State, pasted: &str, tx: &mut Tx| {
                let clean = pasted.replace(['\r', '\n'], " ");
                TITLE_EDITS.with(|m| {
                    if let Some(st) = m.borrow_mut().get_mut(&d_p) {
                        st.draft.push_str(&clean);
                    }
                });
                let rev = s2.ui.highlighted_index("editor-docpage-rev");
                s2.ui
                    .set_highlighted_index("editor-docpage-rev", rev.wrapping_add(1));
                tx.instant();
            })
            .on_key(move |s2: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
                Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                    TITLE_EDITS.with(|m| {
                        if let Some(st) = m.borrow_mut().get_mut(&d_k) {
                            st.draft.push_str(ch);
                        }
                    });
                    let rev = s2.ui.highlighted_index("editor-docpage-rev");
                    s2.ui
                        .set_highlighted_index("editor-docpage-rev", rev.wrapping_add(1));
                    tx.instant();
                    true
                }
                Key::Backspace => {
                    TITLE_EDITS.with(|m| {
                        if let Some(st) = m.borrow_mut().get_mut(&d_k) {
                            st.draft.pop();
                        }
                    });
                    let rev = s2.ui.highlighted_index("editor-docpage-rev");
                    s2.ui
                        .set_highlighted_index("editor-docpage-rev", rev.wrapping_add(1));
                    tx.instant();
                    true
                }
                Key::Enter => {
                    let final_title = TITLE_EDITS.with(|m| {
                        let mut map = m.borrow_mut();
                        let st = map.entry(d_k.clone()).or_default();
                        st.editing = false;
                        st.draft.trim().to_owned()
                    });
                    if !final_title.is_empty() {
                        if let Some(ch) = s2.doc_sync.channels.get_mut(&d_k) {
                            if let Some(ref mut meta) = ch.meta {
                                meta.title = final_title.clone();
                            }
                        }
                        s2.rpc
                            .call::<methods::DocRename>((d_k.clone(), final_title), |_, _, _| {});
                    }
                    let rev = s2.ui.highlighted_index("editor-docpage-rev");
                    s2.ui
                        .set_highlighted_index("editor-docpage-rev", rev.wrapping_add(1));
                    tx.blur();
                    true
                }
                Key::Escape => {
                    TITLE_EDITS.with(|m| {
                        if let Some(st) = m.borrow_mut().get_mut(&d_k) {
                            st.editing = false;
                        }
                    });
                    let rev = s2.ui.highlighted_index("editor-docpage-rev");
                    s2.ui
                        .set_highlighted_index("editor-docpage-rev", rev.wrapping_add(1));
                    tx.blur();
                    true
                }
                _ => false,
            })
    } else {
        let mut t_row = row()
            .key(format!("doc-page-title-{doc_id}"))
            .grow(1.0)
            .min_w(0.0)
            .px(6.0)
            .py(3.0)
            .radius(radius::SM)
            .child(
                text(title)
                    .font(text_lg(weight::SEMIBOLD))
                    .color(t.fg_primary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
        if editable {
            let d_ed = doc_id.to_owned();
            let cur_title = title.to_owned();
            let focus_k = format!("doc-page-title-in-{doc_id}");
            t_row = t_row
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Text)
                .on_press(move |s2: &mut State, tx: &mut Tx| {
                    TITLE_EDITS.with(|m| {
                        m.borrow_mut().insert(
                            d_ed.clone(),
                            TitleEditState {
                                editing: true,
                                draft: cur_title.clone(),
                            },
                        );
                    });
                    let rev = s2.ui.highlighted_index("editor-docpage-rev");
                    s2.ui
                        .set_highlighted_index("editor-docpage-rev", rev.wrapping_add(1));
                    tx.focus(focus_k.clone(), true);
                });
        }
        t_row
    };

    // Right actions: server_chip + Wide/Narrow page width toggle (`DocumentPage.tsx`).
    // Find is opened strictly via `⌘F` / menu-edit (`find_bar::on_key`), never a header button.
    let d_wide = doc_id.to_owned();
    let wide_btn = action_button(
        cx,
        format!("doc-page-wide-{doc_id}"),
        if wide { "Standard width" } else { "Wide page" },
        if wide {
            icons::minimize_2(14.0, t.fg_primary)
        } else {
            icons::expand(14.0, t.fg_secondary)
        },
        wide,
        move |s2, tx| {
            toggle_wide(s2, &d_wide, tx);
        },
    );

    let mut left_group = row()
        .grow(1.0)
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .child(back_control)
        .child(title_el);
    if let Some(chip) = membership_chip {
        left_group = left_group.child(chip);
    }

    row()
        .key(format!("doc-page-header-{doc_id}"))
        .w_full()
        .h(48.0)
        .px(16.0)
        .items_center()
        .justify_between()
        .gap(10.0)
        .child(left_group)
        .child(
            row()
                .items_center()
                .gap(4.0)
                .child(server_chip::view(s, cx, doc_id))
                .child(wide_btn),
        )
}

/// 3-bar loading skeleton matching `DocumentPage.tsx`.
fn view_loading_skeleton(cx: &Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    col()
        .key(format!("doc-page-skeleton-{doc_id}"))
        .w_full()
        .gap(12.0)
        .py(12.0)
        .child(el().w(240.0).h(24.0).radius(radius::MD).fill(t.bg_layer_2))
        .child(el().w_full().h(14.0).radius(radius::SM).fill(t.bg_layer_2))
        .child(el().w(420.0).h(14.0).radius(radius::SM).fill(t.bg_layer_2))
}

fn view_error_state(cx: &Cx<State>, doc_id: &str, err: &str) -> El {
    let t = tok(cx);
    let d_retry = doc_id.to_owned();
    col()
        .key(format!("doc-page-error-{doc_id}"))
        .w_full()
        .padding(20.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .gap(10.0)
        .child(
            row()
                .items_center()
                .gap(8.0)
                .child(icons::cloud_off(16.0, t.status_danger_fg))
                .child(text("Unable to load document").font(text_sm(weight::SEMIBOLD)).color(t.fg_primary)),
        )
        .child(text(err).font(text_xs(weight::NORMAL)).color(t.fg_secondary).w_full().wrap())
        .child(
            row().child(
                button(cx, "Retry", ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("doc-page-retry-{doc_id}"))
                    .on_press(move |s2: &mut State, tx: &mut Tx| {
                        doc_sync::ensure_open(s2, &d_retry, tx);
                    }),
            ),
        )
}
