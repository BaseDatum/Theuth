//! Reusable document page shell (`origin_back_band`, header bar with back navigation,
//! editable title, `server_chip`, Find / Wide / Copy-link actions, loading skeleton, error
//! retry, and scrollable `editor::view` body).
//!
//! Ports `crates/desktop/ui/src/components/editor/DocumentPage.tsx`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use rune::{Cursor, Cx, El, Key, KeyEvent, Tx, col, el, row, text};

use crate::app::State;
use crate::doc_sync::{self, DocConnectionState};
use crate::icons;
use crate::library::origin::origin_back_band;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::theme::{radius, text_lg, text_sm, text_xs, tok, weight};
use crate::ui::{ButtonSize, ButtonVariant, TooltipOptions, button, tooltip_with};
use crate::viewers::editor::{editor, image_lightbox};
use crate::viewers::notes::server_chip;
use crate::wire::methods;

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
    /// Epoch secs until which Copy-link button displays checkmark feedback.
    static LINK_COPIED_UNTIL: RefCell<HashMap<String, f64>> = RefCell::new(HashMap::new());
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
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
        .bg(t.bg_page);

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
    page = page.child(el().w_full().h(1.0).bg(t.border_subtle));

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
        .scroll_y()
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

    page = page.child(scroll_body);

    // Ensure fullscreen lightbox renders above page shell when open
    if let Some(lb) = image_lightbox::view(s, cx) {
        page = page.child(lb);
    }

    page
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
    let link_copied = LINK_COPIED_UNTIL.with(|m| {
        m.borrow()
            .get(doc_id)
            .copied()
            .map(|u| now_secs() < u)
            .unwrap_or(false)
    });

    // Back button
    let host_back = host.clone();
    let target_back = notebook_back
        .map(|nb| format!("/notebooks/{}", nb.notebook_id))
        .unwrap_or_else(|| back_path.to_owned());
    let back_label = notebook_back
        .map(|nb| format!("Back to {}", nb.label))
        .unwrap_or_else(|| "Back".to_owned());

    let back_btn = action_button(
        cx,
        format!("doc-page-back-{doc_id}"),
        &back_label,
        icons::arrow_left(15.0, t.fg_secondary),
        false,
        move |s2, tx| {
            navigate_in_host(s2, &host_back, &target_back, tx);
        },
    );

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
            .bg(t.bg_layer_2)
            .border(1.0, t.ring)
            .focusable(true)
            .cursor(Cursor::Text)
            .child(
                text(
                    if title_state.draft.is_empty() {
                        "Untitled"
                    } else {
                        title_state.draft.as_str()
                    },
                    text_lg(weight::SEMIBOLD),
                    if title_state.draft.is_empty() {
                        t.fg_tertiary
                    } else {
                        t.fg_primary
                    },
                )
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
                text(title, text_lg(weight::SEMIBOLD), t.fg_primary)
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

    // Right actions: server_chip, Find (⌘F), Wide/Narrow toggle, Copy Link
    let find_active = s.viewers.editor.find.open;
    let find_btn = action_button(
        cx,
        format!("doc-page-find-{doc_id}"),
        "Find in document (⌘F)",
        icons::search(14.0, if find_active { t.fg_primary } else { t.fg_secondary }),
        find_active,
        |s2, tx| {
            s2.viewers.editor.find.open = !s2.viewers.editor.find.open;
            s2.viewers.editor.find.dirty = true;
            tx.instant();
        },
    );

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

    let d_copy = doc_id.to_owned();
    let copy_btn = action_button(
        cx,
        format!("doc-page-copy-link-{doc_id}"),
        if link_copied { "Link copied" } else { "Copy link" },
        if link_copied {
            icons::check(14.0, t.status_success_fg)
        } else {
            icons::link_2(14.0, t.fg_secondary)
        },
        false,
        move |s2, tx| {
            tx.copy(format!("/notes/{d_copy}"));
            LINK_COPIED_UNTIL.with(|m| {
                m.borrow_mut().insert(d_copy.clone(), now_secs() + 1.6);
            });
            let rev = s2.ui.highlighted_index("editor-docpage-rev");
            s2.ui
                .set_highlighted_index("editor-docpage-rev", rev.wrapping_add(1));
            tx.instant();
        },
    );

    row()
        .key(format!("doc-page-header-{doc_id}"))
        .w_full()
        .h(48.0)
        .px(16.0)
        .items_center()
        .justify_between()
        .gap(10.0)
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .child(back_btn)
                .child(title_el),
        )
        .child(
            row()
                .items_center()
                .gap(4.0)
                .child(server_chip::view(s, cx, doc_id))
                .child(find_btn)
                .child(wide_btn)
                .child(copy_btn),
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
        .child(el().w(240.0).h(24.0).radius(radius::MD).bg(t.bg_layer_2))
        .child(el().w_full().h(14.0).radius(radius::SM).bg(t.bg_layer_2))
        .child(el().w(420.0).h(14.0).radius(radius::SM).bg(t.bg_layer_2))
}

fn view_error_state(cx: &Cx<State>, doc_id: &str, err: &str) -> El {
    let t = tok(cx);
    let d_retry = doc_id.to_owned();
    col()
        .key(format!("doc-page-error-{doc_id}"))
        .w_full()
        .p(20.0)
        .radius(radius::LG)
        .bg(t.bg_layer_1)
        .border(1.0, t.border_default)
        .gap(10.0)
        .child(
            row()
                .items_center()
                .gap(8.0)
                .child(icons::cloud_off(16.0, t.status_danger_fg))
                .child(text(
                    "Unable to load document",
                    text_sm(weight::SEMIBOLD),
                    t.fg_primary,
                )),
        )
        .child(text(err, text_xs(weight::NORMAL), t.fg_secondary).w_full().wrap())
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
