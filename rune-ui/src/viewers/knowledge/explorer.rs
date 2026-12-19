//! Knowledge Explorer 2-pane screen (`/knowledge`, `/knowledge/*`).
//!
//! Ports `crates/desktop/ui/src/components/knowledge/Explorer.tsx`, `routes/knowledge.tsx`, and
//! `routes/knowledge.$.tsx`: renders the Library origin back band over a 300 px left rail
//! (`SearchBox` + `Tree` or FTS `Hit` list + bottom `Status` bar) and the right-hand `Document`
//! viewer (or `"Select a document"` empty state), plus portaled `NewDocDialog` and `History` sheet.
//!
//! Owned by lane `viewer-knowledge`.

use rune::{Cx, El, col, row, text};

use crate::app::State;
use crate::library::origin::{library_back_band, origin_back_band};
use crate::library::router::ViewHost;
use crate::theme::{text_sm, tok, weight};

use super::{document, history, new_doc_dialog, search_box, status, tree};

/// Renders the Knowledge Explorer 2-pane layout (`Explorer.tsx`).
///
/// Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>, path: Option<&str>, host: &ViewHost) -> El`.
pub fn view(s: &State, cx: &mut Cx<State>, path: Option<&str>, host: &ViewHost) -> El {
    let t = tok(cx);
    let k = &s.viewers.knowledge;
    let narrow = cx.window_width() < 768.0;

    let effective_path = path
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .or(k.selected_path.as_deref())
        .or_else(|| k.draft_mode.as_ref().map(|(id, _)| id.as_str()))
        .or_else(|| k.historical_mode.as_ref().map(|(id, _, _)| id.as_str()))
        .or_else(|| k.current_doc.as_ref().map(|c| c.meta.id.as_str()));
    let has_active = effective_path.is_some();

    let route_path = match effective_path {
        Some(p) => format!("/knowledge/{p}"),
        None => "/knowledge".to_owned(),
    };

    // Library back band (`SectionBand group="library"` in `Explorer.tsx:67`).
    let band = origin_back_band(s, cx, host)
        .unwrap_or_else(|| library_back_band(s, cx, host, &route_path, false));

    // Left rail (`300 px` on desktop, full width on narrow viewports when no document is active).
    let rail_middle = if search_box::is_searching(s) {
        search_box::view_results(s, cx, host)
    } else {
        tree::view(s, cx)
    };

    let mut left_rail = col()
        .key("knowledge/explorer/rail")
        .h_full()
        .min_h(0.0)
        .shrink_by(0.0)
        .border_sides([0.0, 1.0, 0.0, 0.0], t.border_subtle)
        .child(search_box::view(s, cx))
        .child(rail_middle)
        .child(status::view(s, cx));

    left_rail = if narrow {
        left_rail.w_full().min_w(0.0)
    } else {
        left_rail.w(300.0)
    };

    // Right pane: empty placeholder or active `Document`.
    let right_pane = if !has_active {
        col()
            .key("knowledge/explorer/empty")
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .h_full()
            .items_center()
            .justify_center()
            .child(
                text("Select a document")
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    } else {
        col()
            .key("knowledge/explorer/document")
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .h_full()
            .child(document::view(s, cx))
    };

    // Under `md` (`768 px`), show one pane at a time: the tree at `/knowledge`, the document at `/knowledge/$id`.
    let mut panes = row()
        .key("knowledge/explorer/panes")
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0);

    if narrow {
        panes = panes.child(if has_active { right_pane } else { left_rail });
    } else {
        panes = panes.child(left_rail).child(right_pane);
    }

    let mut root = col()
        .key("knowledge/explorer/root")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .grow(1.0)
        .fill(t.bg_page)
        .child(band)
        .child(panes);

    // Portaled NewDocDialog and History slide-over drawer (`Explorer.tsx:107-108`).
    if let Some(dlg) = new_doc_dialog::view(s, cx) {
        root = root.child(dlg);
    }
    if let Some(sheet) = history::view(s, cx) {
        root = root.child(sheet);
    }

    root
}
