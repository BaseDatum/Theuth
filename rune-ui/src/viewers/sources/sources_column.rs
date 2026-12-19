//! Notebook Sources left column (`280px`).
//!
//! Ports `crates/desktop/ui/src/components/sources/SourcesColumn.tsx`.
//!
//! Owned by lane `viewer-sources`.

#![allow(dead_code)]

use rune::{Cx, El, ScrollSpec, col, el, row, spacer, text};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::theme::{radius, text_xs, tok, weight};
use crate::ui::button::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::viewers::sources::{
    add_source_menu, ensure_notebook_loaded, fetch_notebook_sources, source_card,
};
use crate::wire::types::{ContextItem2, ItemKind};

/// Render the Sources column for `notebook_id` (`SourcesColumn.tsx`).
pub fn view(s: &State, cx: &mut Cx<State>, notebook_id: &str, host: &ViewHost) -> El {
    let t = tok(cx);
    let loaded = s.viewers.sources.notebook_loaded.contains(notebook_id);
    let loading = s.viewers.sources.notebook_loading.contains(notebook_id);
    let error = s.viewers.sources.notebook_errors.get(notebook_id);
    let sources = s
        .viewers
        .sources
        .sources_by_notebook
        .get(notebook_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let estimate = s.viewers.sources.estimates.get(notebook_id);

    // ---- Header: "Sources · N" + "+ Add ▾" ----
    let mut title_group = row().items_center().gap(4.0).child(
        text("Sources")
            .text_style(text_xs(weight::SEMIBOLD))
            .color(t.fg_primary),
    );
    if loaded {
        title_group = title_group.child(
            text(format!("\u{00b7} {}", sources.len()))
                .text_style(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    let mut header = row()
        .key(format!("sources-col/hdr/{notebook_id}"))
        .w_full()
        .h(40.0)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(title_group)
        .child(spacer());

    if let Some(add_el) = add_source_menu::view(s, cx, notebook_id) {
        header = header.child(add_el);
    }

    // ---- BulkRow (shown whenever the notebook has at least one source) ----
    let bulk_el = if !sources.is_empty() {
        let item_ids: Vec<String> = sources.iter().map(|src| src.doc.id.clone()).collect();
        let source_tokens = estimate.map(|est| {
            est.items
                .iter()
                .filter(|it| it.kind == ItemKind::Source)
                .map(|it| it.tokens)
                .sum::<u32>()
        });
        Some(source_card::bulk_row(
            cx,
            notebook_id,
            "all sources:",
            ItemKind::Source,
            &item_ids,
            source_tokens,
        ))
    } else {
        None
    };

    // ---- Scrollable body ----
    let mut body = col()
        .key(format!("sources-col/body/{notebook_id}"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .padding(8.0)
        .gap(6.0);

    if let Some(err) = error {
        let nb_retry = notebook_id.to_owned();
        let retry_btn = button_with(
            cx,
            "Retry",
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("sources-col/retry/{notebook_id}")),
        )
        .on_press(move |s: &mut State, _tx| {
            fetch_notebook_sources(s, &nb_retry);
        });
        body = body.child(
            col()
                .w_full()
                .padding(10.0)
                .gap(8.0)
                .radius(radius::SM)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border)
                .child(
                    text(err)
                        .text_style(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .wrap(),
                )
                .child(row().child(retry_btn)),
        );
    } else if !loaded && loading {
        for idx in 0..2 {
            body = body.child(
                el().key(format!("sources-col/skel/{notebook_id}/{idx}"))
                    .w_full()
                    .h(64.0)
                    .radius(radius::SM)
                    .fill(t.muted.alpha(0.35))
                    .border(1.0, t.border_subtle.alpha(0.5)),
            );
        }
    } else if sources.is_empty() {
        body = body.child(
            el().key(format!("sources-col/empty/{notebook_id}"))
                .w_full()
                .padding(14.0)
                .radius(radius::SM)
                .border(1.0, t.border_subtle)
                .border_dash(4.0, 3.0)
                .child(
                    text("No sources yet. Add a file, a link, a meeting, a chat or paste text \u{2014} the agent\u{2019}s source_add lands here too.")
                        .text_style(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                ),
        );
    } else {
        for src in sources {
            let ctx_item: Option<&ContextItem2> = estimate.and_then(|est| {
                est.items
                    .iter()
                    .find(|it| it.kind == ItemKind::Source && it.id == src.doc.id)
            });
            body = body.child(source_card::view_source(
                s,
                cx,
                src,
                Some(notebook_id),
                ctx_item,
                false,
                host,
            ));
        }
    }

    let nb_mount = notebook_id.to_owned();
    let mut root = col()
        .key(format!("sources-col/{notebook_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .on_mount(move |s: &mut State, _tx| {
            ensure_notebook_loaded(s, &nb_mount);
        })
        .child(header);

    if let Some(b) = bulk_el {
        root = root.child(b);
    }

    root.child(body)
}
