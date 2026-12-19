//! Knowledge document right-hand links rail (`Cited by` backlinks & outbound `Links`).
//!
//! Ports `crates/desktop/ui/src/components/knowledge/Backlinks.tsx`.
//!
//! Owned by lane `viewer-knowledge`.

use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::theme::{text_sm, text_xs, tok, weight};
use crate::ui::tooltip::tooltip;

use super::{open_doc, open_new_dialog};

/// Renders the `Cited by` (backlinks) and outbound `Links` rail beside the active document.
///
/// Returns `None` when the rail is hidden or no document is loaded.
///
/// Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El>`.
pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let k = &s.viewers.knowledge;
    if !k.rail_open {
        return None;
    }
    let concept = k.current_doc.as_ref()?;
    let t = tok(cx);
    let host = k.active_host.clone();

    let mut cited_children: Vec<El> = Vec::with_capacity(concept.cited_by.len());
    for id in &concept.cited_by {
        let id_c = id.clone();
        let host_c = host.clone();
        cited_children.push(
            el().key(format!("knowledge/backlink/{id}"))
                .role("button")
                .label(id.clone())
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .w_full()
                .px(8.0)
                .py(5.0)
                .radius(6.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(t.layer_2)
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    open_doc(st, &id_c, &host_c, tx);
                })
                .child(
                    text(id.clone())
                        .font(text_sm(weight::NORMAL))
                        .color(t.foreground)
                        .truncate()
                        .w_full(),
                ),
        );
    }

    let mut link_children: Vec<El> = Vec::with_capacity(concept.links.len());
    for (target, exists) in &concept.links {
        if *exists {
            let id_c = target.clone();
            let host_c = host.clone();
            link_children.push(
                el().key(format!("knowledge/link/{target}"))
                    .role("button")
                    .label(target.clone())
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .px(8.0)
                    .py(5.0)
                    .radius(6.0)
                    .fill(Color::TRANSPARENT)
                    .hover_fill(t.layer_2)
                    .on_press(move |st: &mut State, tx: &mut Tx| {
                        open_doc(st, &id_c, &host_c, tx);
                    })
                    .child(
                        text(target.clone())
                            .font(text_sm(weight::NORMAL))
                            .color(t.foreground)
                            .truncate()
                            .w_full(),
                    ),
            );
        } else {
            let id_c = target.clone();
            let missing_btn = row()
                .key(format!("knowledge/link-missing/{target}"))
                .role("button")
                .label(format!("Create {target}"))
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .w_full()
                .px(8.0)
                .py(5.0)
                .gap(4.0)
                .items_center()
                .radius(6.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(t.layer_2)
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    open_new_dialog(st, &id_c, &id_c, tx);
                })
                .child(
                    text(target.clone())
                        .font(text_sm(weight::NORMAL))
                        .color(t.danger)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text("→ missing")
                        .font(text_xs(weight::NORMAL))
                        .color(t.danger),
                );
            link_children.push(tooltip(missing_btn, "Create this document"));
        }
    }

    Some(
        col()
            .key("knowledge/links-rail")
            .w(240.0)
            .h_full()
            .min_h(0.0)
            .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
            .fill(t.bg_page)
            .scroll(ScrollSpec::default())
            .child(rail_section(
                cx,
                "knowledge/rail/cited-by",
                "CITED BY",
                "Nothing links here yet",
                cited_children,
            ))
            .child(rail_section(
                cx,
                "knowledge/rail/links",
                "LINKS",
                "No links",
                link_children,
            )),
    )
}

fn rail_section(
    cx: &Cx<State>,
    key: &str,
    title: &str,
    empty: &str,
    items: Vec<El>,
) -> El {
    let t = tok(cx);
    let mut section = col()
        .key(key)
        .w_full()
        .px(8.0)
        .py(12.0)
        .gap(2.0)
        .child(
            el().px(8.0).pb(4.0).child(
                text(title)
                    .font(text_xs(weight::SEMIBOLD))
                    .color(t.fg_tertiary),
            ),
        );

    if items.is_empty() {
        section = section.child(
            el().px(8.0).child(
                text(empty)
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            ),
        );
    } else {
        for item in items {
            section = section.child(item);
        }
    }
    section
}
