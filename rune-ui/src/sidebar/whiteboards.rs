//! Whiteboard row helpers, `WhiteboardsMenu`, and `methods::WhiteboardCreate` action for
//! `LibraryPopover`.
//!
//! Ports `components/sidebar/Whiteboards.tsx`.
//! Owned by the `sidebar-library` lane.

#![allow(dead_code)]

use rune::{Color, Cursor, Cx, El, LoopSpec, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::sidebar::library_popover::{
    LibraryItemKind, OpenMode, default_project_for_new, open_unported_notice, refresh_docs,
};
use crate::theme::{self, radius, tok, weight};
use crate::wire::methods;
use crate::wire::types::{DocKind, DocSummary};

/// Re-export `create_note` from `library_popover` so callers importing it from either module resolve
/// cleanly.
pub use crate::sidebar::library_popover::create_note;

/// Create a new whiteboard via `methods::WhiteboardCreate` and record a status notice
/// (Whiteboard canvas view is unported).
pub fn create_whiteboard(s: &mut State, project: Option<String>, tx: &mut Tx) {
    create_whiteboard_with_mode(s, project, OpenMode::Tab, tx);
}

/// Create a new whiteboard with an explicit target [`OpenMode`].
pub fn create_whiteboard_with_mode(
    s: &mut State,
    project: Option<String>,
    mode: OpenMode,
    _tx: &mut Tx,
) {
    if s.sidebar.library.creating {
        return;
    }
    let resolved_project = project.or_else(|| default_project_for_new(s));
    s.sidebar.library.creating = true;
    s.sidebar.library.error = None;
    s.sidebar
        .library
        .set_pending_new(Some(LibraryItemKind::Whiteboard));

    s.rpc.call::<methods::WhiteboardCreate>(
        (None, resolved_project),
        move |s, res, _tx| {
            s.sidebar.library.creating = false;
            s.sidebar.library.set_pending_new(None);
            match res {
                Ok(created) => {
                    s.sidebar.library.error = None;
                    refresh_docs(s);
                    s.sidebar.library.close_reset();
                    let label = if created.title.trim().is_empty() {
                        "Untitled whiteboard".to_owned()
                    } else {
                        created.title.clone()
                    };
                    open_unported_notice(s, "whiteboard", &created.doc, Some(&label), mode);
                }
                Err(err) => {
                    s.sidebar.library.error = Some(if err.message.is_empty() {
                        "Failed to create whiteboard".to_owned()
                    } else {
                        err.message
                    });
                }
            }
        },
    );
}

/// Single whiteboard row item (`Whiteboards.tsx` `WhiteboardMenuItem`).
pub fn whiteboard_menu_item(
    cx: &Cx<State>,
    key_prefix: &str,
    doc: &DocSummary,
    active: bool,
    on_close_menu: bool,
) -> El {
    let t = tok(cx);
    let title = if doc.title.trim().is_empty() {
        "Untitled whiteboard"
    } else {
        doc.title.as_str()
    };
    let doc_id = doc.id.clone();
    let doc_title = title.to_owned();

    row()
        .key(key_prefix.to_owned())
        .role("button")
        .w_full()
        .items_center()
        .gap(8.0)
        .radius(radius::SM)
        .px(8.0)
        .py(6.0)
        .fill(if active {
            t.sidebar_accent
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.sidebar_accent.alpha(0.6))
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .child(icons::presentation(
            14.0,
            if active {
                t.sidebar_accent_foreground
            } else {
                t.fg_tertiary
            },
        ))
        .child(
            text(title)
                .key(format!("{key_prefix}/title"))
                .font(theme::text_sm(weight::NORMAL))
                .color(if active {
                    t.sidebar_accent_foreground
                } else {
                    t.fg_primary
                })
                .truncate()
                .grow(1.0)
                .min_w(0.0)
                .help_when_truncated(title),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            if on_close_menu {
                s.sidebar.library.close_reset();
            }
            open_unported_notice(s, "whiteboard", &doc_id, Some(&doc_title), OpenMode::Tab);
        })
}

/// Standalone `WhiteboardsMenu` popover body (`Whiteboards.tsx` `WhiteboardsMenu`).
pub fn whiteboards_menu(s: &State, cx: &Cx<State>, active_whiteboard_id: Option<&str>) -> El {
    let t = tok(cx);
    let creating = s.sidebar.library.creating;
    let pending_wb = s.sidebar.library.pending_new() == Some(LibraryItemKind::Whiteboard);

    let boards: Vec<&DocSummary> = s
        .sidebar
        .library
        .docs
        .iter()
        .filter(|d| d.kind == DocKind::Whiteboard)
        .collect();

    let mut list_col = col()
        .key("sidebar/whiteboards/list")
        .w_full()
        .max_h(288.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .gap(2.0);

    if boards.is_empty() {
        list_col = list_col.child(
            text("No whiteboards yet.")
                .key("sidebar/whiteboards/empty")
                .font(theme::text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .px(8.0)
                .py(12.0),
        );
    } else {
        for (idx, doc) in boards.iter().enumerate() {
            let is_active = active_whiteboard_id == Some(doc.id.as_str());
            list_col = list_col.child(whiteboard_menu_item(
                cx,
                &format!("sidebar/whiteboards/item/{idx}/{}", doc.id),
                doc,
                is_active,
                true,
            ));
        }
    }

    let new_btn = row()
        .key("sidebar/whiteboards/new")
        .role("button")
        .w_full()
        .items_center()
        .gap(8.0)
        .px(8.0)
        .py(6.0)
        .radius(radius::SM)
        .cursor(if creating {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .disabled(creating)
        .dim(if creating { 0.5 } else { 1.0 })
        .focusable(!creating)
        .press_on_return()
        .hover_fill(t.sidebar_accent.alpha(0.6))
        .child(if pending_wb {
            icons::loader_2(14.0, t.fg_tertiary)
                .looping(LoopSpec::rotation(1.0).essential(true))
        } else {
            icons::plus(14.0, t.fg_tertiary)
        })
        .child(
            text("New whiteboard")
                .font(theme::text_sm(weight::NORMAL))
                .color(t.fg_primary),
        )
        .on_press(|s: &mut State, tx: &mut Tx| {
            create_whiteboard_with_mode(s, None, OpenMode::Tab, tx);
        });

    let all_btn = row()
        .key("sidebar/whiteboards/all")
        .role("button")
        .w_full()
        .items_center()
        .gap(8.0)
        .px(8.0)
        .py(6.0)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .hover_fill(t.sidebar_accent.alpha(0.6))
        .child(icons::presentation(14.0, t.fg_tertiary))
        .child(
            text("All whiteboards")
                .font(theme::text_sm(weight::NORMAL))
                .color(t.fg_secondary),
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.sidebar.library.close_reset();
            s.new_chat.status_notice = Some("TODO: open /whiteboards".to_owned());
        });

    col()
        .key("sidebar/whiteboards/menu")
        .w_full()
        .gap(4.0)
        .child(list_col)
        .child(
            el().key("sidebar/whiteboards/sep")
                .w_full()
                .h(1.0)
                .fill(t.border_subtle),
        )
        .child(new_btn)
        .child(all_btn)
}
